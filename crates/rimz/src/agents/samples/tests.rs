use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::path::Path;

use serde_json::{Value, json};

use super::{
    CapturedProbe, ChannelInput, FileRoot, HOME_TOKEN, PROVIDER_HOME_TOKEN, Provenance, Sample,
    Step, WORKSPACE_TOKEN, corpus, corpus_from, load_sample, parse_sample, resolve_sample_tokens,
};
use crate::agents::account::AccountProbe;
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

fn strip_serde_framing(err: &str) -> Result<&str, String> {
    let reason = err
        .strip_prefix("invalid sample: ")
        .ok_or_else(|| format!("expected `invalid sample: ` prefix, got: {err}"))?;
    let (head, _) = reason
        .split_once(" at line ")
        .ok_or_else(|| format!("expected serde line location suffix, got: {err}"))?;
    Ok(head)
}

#[track_caller]
fn assert_serde_reason(err: &str, expected: &str) {
    let head = strip_serde_framing(err).unwrap_or_else(|msg| panic!("{msg}"));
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
        "unknown field `element_id`, expected one of `adapter`, `version`, `scenario`, `provenance`, `citation`, `clock_epoch`, `workspace`, `permission_mode`, `trim_stamp`, `steps`",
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
        err.contains("step 0") && err.contains("must stay relative to its root"),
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
        err.contains("step 0") && err.contains("must stay relative to its root"),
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
fn claude_2_1_345_subagent_stop_may_name_an_unwritten_agent_transcript() {
    let session = "projects/-workspace-sample/00000000-0000-4000-8000-000000008001";
    let mut doc = valid_sample_json();
    doc["version"] = json!("2.1.345");
    doc["steps"] = json!([
        {
            "kind": "input",
            "offset_ms": 0,
            "channel": {
                "type": "transcript",
                "path": format!("{session}.jsonl"),
                "rows": [{ "type": "assistant" }]
            }
        },
        {
            "kind": "input",
            "offset_ms": 1000,
            "channel": {
                "type": "hook",
                "event": "SubagentStop",
                "payload": {
                    "session_id": "00000000-0000-4000-8000-000000008001",
                    "transcript_path": format!("{PROVIDER_HOME_TOKEN}/{session}.jsonl"),
                    "cwd": "/workspace/sample",
                    "scratchpad_dir": "/scratch/claude-1000/s/000000000001/scratchpad",
                    "prompt_id": "00000000-0000-4000-8000-000000008002",
                    "permission_mode": "acceptEdits",
                    "agent_id": "a3ef64409573c0ab5",
                    "agent_type": "",
                    "effort": { "level": "medium" },
                    "model": "claude-haiku-5-5",
                    "context_window": { "context_window_size": 1000000 },
                    "hook_event_name": "SubagentStop",
                    "stop_hook_active": false,
                    "agent_transcript_path": format!(
                        "{PROVIDER_HOME_TOKEN}/{session}/subagents/agent-a3ef64409573c0ab5.jsonl"
                    ),
                    "background_tasks": [],
                    "session_crons": []
                }
            }
        },
        { "kind": "checkpoint", "status": "success" }
    ]);
    parse_value(&doc).expect("an agent transcript no step stages validates");

    let mut dotted = doc.clone();
    dotted["steps"][0]["channel"]["path"] = json!(format!("./{session}.jsonl"));
    parse_value(&dotted).expect("a leading `./` names the same staged file");

    for suffix in ["", "../x.jsonl"] {
        let mut escaping = doc.clone();
        escaping["steps"][1]["channel"]["payload"]["agent_transcript_path"] =
            json!(format!("{PROVIDER_HOME_TOKEN}/{suffix}"));
        let err = parse_value(&escaping)
            .expect_err("an agent transcript outside provider home must fail");
        assert_eq!(
            err,
            format!(
                "invalid sample: step 1: `agent_transcript_path` staged file path `{suffix}` must stay relative to its root"
            )
        );
    }

    doc["steps"][0]["channel"]["path"] = json!("projects/-workspace-sample/other.jsonl");
    let err = parse_value(&doc).expect_err("an unstaged transcript_path must fail");
    assert_eq!(
        err,
        format!(
            "invalid sample: step 1: `transcript_path` references `{session}.jsonl`, which no file step materializes"
        )
    );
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

    for (ordinal, event) in [
        (0, json!("retired_other")),
        (1, json!(null)),
        (1, json!("none")),
        (1, json!("kept_other")),
    ] {
        let mut invalid = valid_sample_json();
        invalid["steps"] = json!([
            { "kind": "checkpoint", "retired_ask_ordinal": ordinal, "open_ask_event": event }
        ]);
        let err = parse_value(&invalid).expect_err("a retired ordinal needs a retired ask");
        assert!(err.contains("`retired_ask_ordinal`"), "{event}: {err}");
    }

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
            "must stay relative to its root",
        ),
        (
            "absolute file path",
            json!({ "type": "file", "path": "/etc/passwd", "content": "{}" }),
            "must stay relative to its root",
        ),
        (
            "parent traversal file path",
            json!({ "type": "file", "path": "../escape.json", "content": "{}" }),
            "must stay relative to its root",
        ),
        (
            "dot-only file path",
            json!({ "type": "file", "path": ".", "content": "{}" }),
            "must stay relative to its root",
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
        ("claude", "2.1.345"),
        ("codex", "0.177.1"),
        ("antigravity", "1.5.29"),
        ("grok", "2.0.15"),
        ("opencode", "2.5.1"),
        ("deepseek", "0.20.2"),
    ] {
        let versions = by_adapter
            .get(adapter)
            .unwrap_or_else(|| panic!("missing samples for adapter `{adapter}`"));
        let (version, scenarios) = super::newest_by_semver(versions, |(version, _)| version)
            .unwrap_or_else(|| panic!("empty version set for adapter `{adapter}`"));
        assert_eq!(
            version, expected_version,
            "adapter `{adapter}` newest version"
        );
        let missing: Vec<&String> = expected_scenarios.difference(scenarios).collect();
        assert!(
            missing.is_empty(),
            "adapter `{adapter}` {version} missing core scenarios {missing:?}; found {scenarios:?}"
        );
    }
}

#[test]
fn checked_in_antigravity_samples_stage_transcript_rows_by_initial_num_steps() {
    let loaded = corpus().expect("checked-in sample corpus loads");
    let exempt: BTreeSet<&str> = super::ANTIGRAVITY_STEP_COUNT_EXEMPTIONS
        .iter()
        .map(|(scenario, _)| *scenario)
        .collect();
    let mut failures = Vec::new();
    for entry in loaded
        .iter()
        .filter(|entry| entry.sample.adapter == "antigravity")
    {
        let mismatches = super::antigravity_step_count_mismatches(&entry.sample);
        let scenario = entry.sample.scenario.as_str();
        let version = entry.sample.version.as_str();
        if version == "1.5.29" && exempt.contains(scenario) {
            if mismatches.is_empty() {
                failures.push(format!(
                    "{}: exempt as {scenario} but every PreInvocation matches; drop the exemption",
                    entry.path.display()
                ));
            }
        } else if !mismatches.is_empty() {
            failures.push(format!(
                "{}: {}",
                entry.path.display(),
                mismatches.join("; ")
            ));
        }
    }
    assert!(
        failures.is_empty(),
        "each PreInvocation must see transcript rows 0..initialNumSteps staged:\n{}",
        failures.join("\n")
    );
}

#[test]
fn validate_sample_enforces_antigravity_initial_num_steps_for_captured_samples() {
    let matching = json!({
        "adapter": "antigravity",
        "version": "1.5.29",
        "scenario": "turn_starts",
        "provenance": "captured",
        "citation": "docs/externals/agent-adapter/antigravity-reference.md",
        "clock_epoch": "2026-10-09T12:00:00Z",
        "workspace": "/workspace/sample",
        "steps": [
            {
                "kind": "input",
                "offset_ms": 0,
                "channel": {
                    "type": "transcript",
                    "path": "conversations/s1.jsonl",
                    "rows": [{ "step_index": 0 }]
                }
            },
            {
                "kind": "input",
                "offset_ms": 100,
                "channel": {
                    "type": "hook",
                    "event": "PreInvocation",
                    "payload": {
                        "transcriptPath": "{{provider_home}}/conversations/s1.jsonl",
                        "initialNumSteps": 1
                    }
                }
            },
            { "kind": "checkpoint", "status": "running" }
        ]
    });
    assert!(parse_value(&matching).is_ok());

    let mut missing_row = matching.clone();
    missing_row["steps"][0]["channel"]["rows"] = json!([]);
    let err = parse_value(&missing_row).expect_err("missing transcript row must fail validation");
    assert!(err.to_string().contains("initialNumSteps 1"));

    let mut exempt_matching = matching;
    exempt_matching["scenario"] = json!("conversation_rewind");
    let err = parse_value(&exempt_matching)
        .expect_err("exempt 1.5.29 scenario whose PreInvocation matches must fail validation");
    assert!(err.to_string().contains("drop the exemption"));
}

const ALLOWED_LS_OWNERS: &[&str] = &["user", "root"];

fn strip_diff_range(input: &str, sign: char) -> Option<&str> {
    let rest = input.strip_prefix(sign)?;
    let digits_len = rest.bytes().take_while(u8::is_ascii_digit).count();
    if digits_len == 0 {
        return None;
    }
    let rest = &rest[digits_len..];
    if let Some(after_comma) = rest.strip_prefix(',') {
        let count_len = after_comma.bytes().take_while(u8::is_ascii_digit).count();
        if count_len == 0 {
            return None;
        }
        Some(&after_comma[count_len..])
    } else {
        Some(rest)
    }
}

fn strip_unified_diff_hunk_header(line: &str) -> Option<&str> {
    let rest = line.strip_prefix("@@ ")?;
    let rest = strip_diff_range(rest, '-')?;
    let rest = rest.strip_prefix(' ')?;
    let rest = strip_diff_range(rest, '+')?;
    let rest = rest.strip_prefix(" @@")?;
    if rest.is_empty() || rest.starts_with(' ') {
        Some(rest)
    } else {
        None
    }
}

fn contains_forbidden_at(text: &str) -> bool {
    text.split('\n').any(|raw_line| {
        let line = raw_line.strip_suffix('\r').unwrap_or(raw_line);
        let check = strip_unified_diff_hunk_header(line).unwrap_or(line);
        check.contains('@')
    })
}

fn is_ls_mode(token: &str) -> bool {
    let bytes = token.as_bytes();
    let core = match bytes.len() {
        10 => bytes,
        11 if matches!(bytes[10], b'+' | b'.') => &bytes[..10],
        _ => return false,
    };
    matches!(core[0], b'-' | b'd' | b'l' | b'b' | b'c' | b'p' | b's')
        && matches!(core[1], b'r' | b'-')
        && matches!(core[2], b'w' | b'-')
        && matches!(core[3], b'x' | b's' | b'S' | b'-')
        && matches!(core[4], b'r' | b'-')
        && matches!(core[5], b'w' | b'-')
        && matches!(core[6], b'x' | b's' | b'S' | b'-')
        && matches!(core[7], b'r' | b'-')
        && matches!(core[8], b'w' | b'-')
        && matches!(core[9], b'x' | b't' | b'T' | b'-')
}

fn is_ls_size(token: &str) -> bool {
    let body = token
        .strip_suffix(|ch: char| matches!(ch, 'B' | 'K' | 'M' | 'G' | 'T' | 'P' | 'E'))
        .unwrap_or(token);
    let mut parts = body.split('.');
    let Some(whole) = parts.next() else {
        return false;
    };
    if whole.is_empty() || !whole.bytes().all(|b| b.is_ascii_digit()) {
        return false;
    }
    match (parts.next(), parts.next()) {
        (None, None) => true,
        (Some(frac), None) => !frac.is_empty() && frac.bytes().all(|b| b.is_ascii_digit()),
        _ => false,
    }
}

fn contains_unsanitized_ls_long_line(text: &str) -> bool {
    text.split('\n').any(|raw_line| {
        let mut tokens = raw_line.split_ascii_whitespace();
        let (Some(mode), Some(links), Some(owner), Some(group), Some(size)) = (
            tokens.next(),
            tokens.next(),
            tokens.next(),
            tokens.next(),
            tokens.next(),
        ) else {
            return false;
        };
        if !is_ls_mode(mode) || !links.bytes().all(|b| b.is_ascii_digit()) || !is_ls_size(size) {
            return false;
        }
        !ALLOWED_LS_OWNERS.contains(&owner) || !ALLOWED_LS_OWNERS.contains(&group)
    })
}

fn find_forbidden_marker(text: &str) -> Option<&'static str> {
    const MARKERS: [&str; 6] = ["/home/", "/Users/", "C:\\", "/tmp/", "Bearer ", "ghp_"];
    if contains_forbidden_at(text) {
        return Some("@");
    }
    if let Some(marker) = MARKERS.into_iter().find(|marker| text.contains(marker)) {
        return Some(marker);
    }
    let bytes = text.as_bytes();
    let has_sk_token = bytes.windows(3).enumerate().any(|(idx, window)| {
        window == b"sk-"
            && (idx == 0 || (!bytes[idx - 1].is_ascii_alphanumeric() && bytes[idx - 1] != b'_'))
    });
    if has_sk_token {
        return Some("sk-");
    }
    if contains_unsanitized_ls_long_line(text) {
        return Some("ls -l owner/group");
    }
    None
}

#[test]
fn sanitization_scan_matches_sk_only_at_token_start() {
    assert_eq!(find_forbidden_marker("task-1"), None);
    assert_eq!(find_forbidden_marker("ask-user"), None);
    assert_eq!(find_forbidden_marker("my_sk-1"), None);
    assert_eq!(find_forbidden_marker("sk-test-123"), Some("sk-"));
    assert_eq!(find_forbidden_marker("api_key=sk-test"), Some("sk-"));
    assert_eq!(find_forbidden_marker("token sk-1"), Some("sk-"));

    assert_eq!(find_forbidden_marker("@@ -1,2 +1,3 @@"), None);
    assert_eq!(find_forbidden_marker("@@ -1 +1 @@"), None);
    assert_eq!(
        find_forbidden_marker("@@ -1,2 +1,3 @@\n+line three\n"),
        None
    );
    assert_eq!(find_forbidden_marker("@@ -10,5 +12,0 @@ fn demo()"), None);
    assert_eq!(find_forbidden_marker("user@host"), Some("@"));
    assert_eq!(find_forbidden_marker("alice@example.com"), Some("@"));
    assert_eq!(find_forbidden_marker("@scope/pkg"), Some("@"));
    assert_eq!(find_forbidden_marker("pkg@1.2.3"), Some("@"));
    assert_eq!(
        find_forbidden_marker("@@ -1,2 +1,3 @@ user@host"),
        Some("@")
    );
    assert_eq!(find_forbidden_marker("@@ not a hunk @@"), Some("@"));
    assert_eq!(find_forbidden_marker("prefix @@ -1,2 +1,3 @@"), Some("@"));

    assert_eq!(
        find_forbidden_marker("drwxrwxr-x 2 user user 4096 Dec 12 00:04 ."),
        None
    );
    assert_eq!(
        find_forbidden_marker("-rw-r--r-- 1 root root 17 Dec 11 12:09 note.txt"),
        None
    );
    assert_eq!(
        find_forbidden_marker("-rw-r--r-- 1 user root 4.0K Dec 11 12:09 note.txt"),
        None
    );
    assert_eq!(
        find_forbidden_marker("-rw-rw-r-- 1 alice staff 17 Dec 11 12:09 note.txt"),
        Some("ls -l owner/group")
    );
    assert_eq!(
        find_forbidden_marker("drwxrwxr-x 2 bob devs 4096 Dec 12 00:04 ."),
        Some("ls -l owner/group")
    );
    assert_eq!(
        find_forbidden_marker("-rw-r--r-- 1 user staff 17 Dec 11 12:09 note.txt"),
        Some("ls -l owner/group")
    );
    assert_eq!(
        find_forbidden_marker("-rw-r--r-- 1 alice user 17 Dec 11 12:09 note.txt"),
        Some("ls -l owner/group")
    );
    assert_eq!(
        find_forbidden_marker("-rwxr-xr-x. 1 alice wheel 4.0K Dec 11 12:09 run.sh"),
        Some("ls -l owner/group")
    );
}

pub(in crate::agents) fn check_sample_sanitization(sample: &Sample) -> Result<(), String> {
    fn walk_strings(value: &Value, visit: &mut impl FnMut(&str)) {
        match value {
            Value::String(text) => visit(text),
            Value::Array(items) => {
                if items.len() >= 2 && items.iter().all(Value::is_string) {
                    let mut joined = String::new();
                    for item in items {
                        if let Some(text) = item.as_str() {
                            joined.push_str(text);
                        }
                    }
                    visit(&joined);
                }
                for item in items {
                    walk_strings(item, visit);
                }
            }
            Value::Object(map) => {
                for (key, item) in map {
                    visit(key);
                    walk_strings(item, visit);
                }
            }
            Value::Null | Value::Bool(_) | Value::Number(_) => {}
        }
    }

    for step in &sample.steps {
        let Step::Input(input) = step else {
            continue;
        };
        let mut violation: Option<String> = None;
        let mut check_text = |text: &str| {
            if violation.is_none()
                && let Some(marker) = find_forbidden_marker(text)
            {
                violation = Some(format!(
                    "payload contains forbidden marker {marker:?}: {text:?}"
                ));
            }
        };
        match &input.channel {
            ChannelInput::Hook { event, payload } => {
                check_text(event);
                walk_strings(payload, &mut check_text);
            }
            ChannelInput::Statusline { payload } | ChannelInput::Mod { payload } => {
                walk_strings(payload, &mut check_text);
            }
            ChannelInput::Transcript { path, rows } | ChannelInput::SessionFile { path, rows } => {
                check_text(path);
                for value in rows {
                    walk_strings(value, &mut check_text);
                }
            }
            ChannelInput::File {
                root: _,
                path,
                content,
            } => {
                check_text(path);
                check_text(content);
            }
            ChannelInput::Sqlite {
                root: _,
                path,
                tables,
            } => {
                check_text(path);
                for (table_name, table) in tables {
                    check_text(table_name);
                    check_text(&table.ddl);
                    for row in &table.rows {
                        for (column, value) in row {
                            check_text(column);
                            walk_strings(value, &mut check_text);
                        }
                    }
                }
            }
            ChannelInput::ProbeResponse { response } => match response {
                CapturedProbe::Subprocess {
                    program,
                    args,
                    exit_code: _,
                    stdout,
                    stderr,
                } => {
                    check_text(program);
                    for arg in args {
                        check_text(arg);
                    }
                    check_text(stdout);
                    check_text(stderr);
                }
                CapturedProbe::Http {
                    url,
                    status: _,
                    body,
                } => {
                    check_text(url);
                    check_text(body);
                }
            },
        }
        if let Some(reason) = violation {
            return Err(reason);
        }
    }
    Ok(())
}

#[test]
fn checked_in_corpus_payloads_contain_no_unsanitized_paths_emails_or_tokens() {
    for entry in corpus().expect("checked-in sample corpus loads") {
        if let Err(reason) = check_sample_sanitization(&entry.sample) {
            panic!("{} {reason}", entry.path.display());
        }
    }
}

#[test]
fn file_channel_accepts_text_and_rejects_non_string_content() {
    let mut valid = valid_sample_json();
    valid["steps"] = json!([
        {
            "kind": "input",
            "offset_ms": 0,
            "channel": {
                "type": "file",
                "root": "home",
                "path": ".config/app/empty.txt",
                "content": ""
            }
        },
        {
            "kind": "input",
            "offset_ms": 100,
            "channel": {
                "type": "file",
                "path": "note.txt",
                "content": "plain"
            }
        },
        { "kind": "checkpoint", "status": "running" }
    ]);
    let sample = parse_value(&valid).expect("text file steps parse");
    let contents: Vec<&str> = sample
        .steps
        .iter()
        .filter_map(|step| match step {
            Step::Input(input) => match &input.channel {
                ChannelInput::File { content, .. } => Some(content.as_str()),
                _ => None,
            },
            Step::Checkpoint(_) => None,
        })
        .collect();
    assert_eq!(contents, vec!["", "plain"]);

    let sample_with_content = |bad_content: &Value| {
        let mut doc = valid_sample_json();
        doc["steps"] = json!([
            doc["steps"][0],
            {
                "kind": "input",
                "offset_ms": 100,
                "channel": {
                    "type": "file",
                    "path": "note.txt",
                    "content": bad_content
                }
            },
            { "kind": "checkpoint", "status": "running" }
        ]);
        doc
    };

    let bad_shape_cases = [
        (
            "removed base64 object",
            json!({ "base64": "AQID" }),
            "invalid type: map, expected a string",
        ),
        (
            "empty object",
            json!({}),
            "invalid type: map, expected a string",
        ),
        (
            "integer content",
            json!(42),
            "invalid type: integer `42`, expected a string",
        ),
        (
            "null content",
            json!(null),
            "invalid type: null, expected a string",
        ),
        (
            "bool content",
            json!(true),
            "invalid type: boolean `true`, expected a string",
        ),
        (
            "array content",
            json!([1, 2]),
            "invalid type: sequence, expected a string",
        ),
    ];
    let shape_actual: Vec<(&str, Result<String, String>)> = bad_shape_cases
        .iter()
        .map(|(label, bad_content, _)| {
            let outcome = match parse_value(&sample_with_content(bad_content)) {
                Ok(_) => Err("unexpectedly parsed".to_owned()),
                Err(err) => strip_serde_framing(&err).map(str::to_owned),
            };
            (*label, outcome)
        })
        .collect();
    let shape_expected: Vec<(&str, Result<String, String>)> = bad_shape_cases
        .iter()
        .map(|(label, _, expected_reason)| (*label, Ok((*expected_reason).to_owned())))
        .collect();
    assert_eq!(shape_actual, shape_expected);
}

#[test]
fn sanitization_scan_checks_sqlite_opencode_dbs_and_tmp_paths() {
    let sqlite_sample = |sessions: Value, messages: Value, credentials: Value| -> Sample {
        let mut doc = valid_sample_json();
        doc["steps"] = json!([
            {
                "kind": "input",
                "offset_ms": 0,
                "channel": {
                    "type": "sqlite",
                    "root": "home",
                    "path": ".local/share/opencode/opencode.db",
                    "tables": {
                        "session_v2": {
                            "ddl": "CREATE TABLE session_v2 (id TEXT PRIMARY KEY, directory TEXT NOT NULL, title TEXT)",
                            "rows": sessions
                        },
                        "session_message": {
                            "ddl": "CREATE TABLE session_message (id TEXT PRIMARY KEY, session_id TEXT NOT NULL, data TEXT NOT NULL)",
                            "rows": messages
                        },
                        "credential": {
                            "ddl": "CREATE TABLE credential (id TEXT PRIMARY KEY, value TEXT NOT NULL)",
                            "rows": credentials
                        }
                    }
                }
            },
            { "kind": "checkpoint", "status": "running" }
        ]);
        parse_value(&doc).expect("sqlite sample parses")
    };

    let clean_session =
        json!([{ "id": "ses-clean", "directory": "/workspace/sample", "title": "clean" }]);
    let clean_db = sqlite_sample(
        clean_session.clone(),
        json!([{
            "id": "msg-1",
            "session_id": "ses-clean",
            "data": {
                "model": { "providerID": "anthropic", "modelID": "claude-sonnet-4-6" },
                "text": "task-1 ok"
            }
        }]),
        json!([{
            "id": "cred-1",
            "value": { "type": "oauth", "access": "tok-sample-1" }
        }]),
    );
    let diff_hunk_db = sqlite_sample(
        clean_session.clone(),
        json!([{
            "id": "msg-diff",
            "session_id": "ses-clean",
            "data": { "patch": "@@ -1,2 +1,3 @@\n+added line\n" }
        }]),
        json!([]),
    );
    let non_email_at_db = sqlite_sample(
        clean_session.clone(),
        json!([{
            "id": "msg-at",
            "session_id": "ses-clean",
            "data": { "text": "foo@bar pkg@1.2.3 @scope/pkg a@b.c @@ -1,2 +1,3 @@" }
        }]),
        json!([]),
    );
    let host_path_db = sqlite_sample(
        json!([{ "id": "ses-host", "directory": "/home/alice/project", "title": null }]),
        json!([]),
        json!([]),
    );
    let tmp_path_db = sqlite_sample(
        json!([{ "id": "ses-tmp", "directory": "/tmp/capture-home/project", "title": null }]),
        json!([]),
        json!([]),
    );
    let email_msg_db = sqlite_sample(
        clean_session.clone(),
        json!([{
            "id": "msg-email",
            "session_id": "ses-clean",
            "data": { "text": "contact alice@example.com" }
        }]),
        json!([]),
    );
    let email_title_db = sqlite_sample(
        json!([{ "id": "ses-title", "directory": "/workspace/sample", "title": "owner alice@example.com" }]),
        json!([]),
        json!([]),
    );
    let bearer_db = sqlite_sample(
        clean_session.clone(),
        json!([]),
        json!([{
            "id": "cred-bearer",
            "value": { "type": "oauth", "access": "Bearer live-secret-1" }
        }]),
    );
    let api_key_db = sqlite_sample(
        clean_session.clone(),
        json!([]),
        json!([{
            "id": "cred-sk",
            "value": { "type": "api", "key": "sk-live-123456" }
        }]),
    );
    let ls_long_db = sqlite_sample(
        clean_session,
        json!([{
            "id": "msg-ls",
            "session_id": "ses-clean",
            "data": { "output": "total 8\n-rw-rw-r-- 1 alice staff 17 Dec 11 12:09 note.txt" }
        }]),
        json!([]),
    );

    let mut text_tmp = valid_sample_json();
    text_tmp["steps"][0]["channel"]["payload"]["cwd"] = json!("/tmp/scratch-home/project");
    let text_tmp_sample = parse_value(&text_tmp).expect("text tmp sample parses");

    let mut text_ls_clean = valid_sample_json();
    text_ls_clean["steps"][0]["channel"]["payload"]["output"] = json!(
        "drwxrwxr-x 2 user user 4096 Dec 12 00:04 .\n-rw-r--r-- 1 root root 17 Dec 11 12:09 note.txt"
    );
    let text_ls_clean_sample = parse_value(&text_ls_clean).expect("text ls clean sample parses");

    let mut text_ls_dirty = valid_sample_json();
    text_ls_dirty["steps"][0]["channel"]["payload"]["output"] =
        json!("drwxrwxr-x 2 alice staff 4096 Dec 12 00:04 .");
    let text_ls_dirty_sample = parse_value(&text_ls_dirty).expect("text ls dirty sample parses");

    let mut split_chunks = valid_sample_json();
    split_chunks["steps"][0]["channel"]["payload"]["stream"] = json!([
        { "kind": "text-chunks", "texts": ["run in ", "/ho", "me/alice/project"] }
    ]);
    let split_chunks_sample = parse_value(&split_chunks).expect("split chunks sample parses");

    let mut split_tmp_chunks = valid_sample_json();
    split_tmp_chunks["steps"][0]["channel"]["payload"]["args"] = json!(["/t", "mp/scratch/run"]);
    let split_tmp_chunks_sample =
        parse_value(&split_tmp_chunks).expect("split tmp chunks sample parses");

    let mut hook_event_dirty = valid_sample_json();
    hook_event_dirty["steps"][0]["channel"]["event"] = json!("user@host");
    let hook_event_dirty_sample =
        parse_value(&hook_event_dirty).expect("dirty hook event sample parses");

    let mut transcript_path_dirty = valid_sample_json();
    transcript_path_dirty["steps"] = json!([
        {
            "kind": "input",
            "offset_ms": 0,
            "channel": {
                "type": "transcript",
                "path": "projects/home/alice/session.jsonl",
                "rows": [{ "type": "user" }]
            }
        },
        { "kind": "checkpoint", "status": "running" }
    ]);
    let transcript_path_dirty_sample =
        parse_value(&transcript_path_dirty).expect("dirty transcript path sample parses");

    let mut session_file_path_dirty = valid_sample_json();
    session_file_path_dirty["steps"] = json!([
        {
            "kind": "input",
            "offset_ms": 0,
            "channel": {
                "type": "session_file",
                "path": "sessions/tmp/scratch/session.jsonl",
                "rows": [{ "type": "user" }]
            }
        },
        { "kind": "checkpoint", "status": "running" }
    ]);
    let session_file_path_dirty_sample =
        parse_value(&session_file_path_dirty).expect("dirty session_file path sample parses");

    let cases: Vec<(&str, Option<&str>, Result<(), String>)> = vec![
        (
            "clean opencode db",
            None,
            check_sample_sanitization(&clean_db),
        ),
        (
            "sqlite text with unified-diff hunk header",
            None,
            check_sample_sanitization(&diff_hunk_db),
        ),
        (
            "sqlite text with non-email @ tokens",
            Some("@"),
            check_sample_sanitization(&non_email_at_db),
        ),
        (
            "opencode db with /home/ path",
            Some("/home/"),
            check_sample_sanitization(&host_path_db),
        ),
        (
            "opencode db with /tmp/ path",
            Some("/tmp/"),
            check_sample_sanitization(&tmp_path_db),
        ),
        (
            "opencode db with email in message",
            Some("@"),
            check_sample_sanitization(&email_msg_db),
        ),
        (
            "opencode db with email in session title",
            Some("@"),
            check_sample_sanitization(&email_title_db),
        ),
        (
            "opencode db with Bearer token",
            Some("Bearer "),
            check_sample_sanitization(&bearer_db),
        ),
        (
            "opencode db with sk- API key",
            Some("sk-"),
            check_sample_sanitization(&api_key_db),
        ),
        (
            "opencode db with unsanitized ls -l line",
            Some("ls -l owner/group"),
            check_sample_sanitization(&ls_long_db),
        ),
        (
            "text payload with /tmp/ path",
            Some("/tmp/"),
            check_sample_sanitization(&text_tmp_sample),
        ),
        (
            "text payload with sanitized ls -l placeholders",
            None,
            check_sample_sanitization(&text_ls_clean_sample),
        ),
        (
            "text payload with unsanitized ls -l owner/group",
            Some("ls -l owner/group"),
            check_sample_sanitization(&text_ls_dirty_sample),
        ),
        (
            "text payload with /home/ split across string array chunks",
            Some("/home/"),
            check_sample_sanitization(&split_chunks_sample),
        ),
        (
            "text payload with /tmp/ split across string array chunks",
            Some("/tmp/"),
            check_sample_sanitization(&split_tmp_chunks_sample),
        ),
        (
            "hook event field with @ marker",
            Some("@"),
            check_sample_sanitization(&hook_event_dirty_sample),
        ),
        (
            "transcript path field with /home/ marker",
            Some("/home/"),
            check_sample_sanitization(&transcript_path_dirty_sample),
        ),
        (
            "session_file path field with /tmp/ marker",
            Some("/tmp/"),
            check_sample_sanitization(&session_file_path_dirty_sample),
        ),
    ];

    let outcomes: Vec<(&str, Result<(), String>)> = cases
        .into_iter()
        .map(
            |(label, expected_marker, result)| match (expected_marker, result) {
                (None, Ok(())) => (label, Ok(())),
                (None, Err(err)) => (label, Err(format!("expected clean, got: {err}"))),
                (Some(marker), Ok(())) => {
                    (label, Err(format!("expected `{marker}` failure, got Ok")))
                }
                (Some(marker), Err(err)) if err.contains(marker) => (label, Ok(())),
                (Some(marker), Err(err)) => (
                    label,
                    Err(format!("expected `{marker}` in error, got: {err}")),
                ),
            },
        )
        .collect();
    let expected: Vec<(&str, Result<(), String>)> =
        outcomes.iter().map(|(label, _)| (*label, Ok(()))).collect();
    assert_eq!(outcomes, expected);
}

#[test]
fn validate_sample_enforces_pi_parent_session_token_rule() {
    let pi_row_sample = |channel_type: &str, row: Value| {
        let mut doc = valid_sample_json();
        doc["adapter"] = json!("pi");
        doc["version"] = json!("1.8.0");
        doc["steps"] = json!([
            {
                "kind": "input",
                "offset_ms": 0,
                "channel": {
                    "type": channel_type,
                    "path": "sessions/--workspace-sample--/child.jsonl",
                    "rows": [row]
                }
            },
            { "kind": "checkpoint", "status": "running" }
        ]);
        doc
    };

    for channel_type in ["transcript", "session_file"] {
        parse_value(&pi_row_sample(
            channel_type,
            json!({
                "type": "session",
                "version": 3,
                "id": "pi-child-1",
                "cwd": "/workspace/sample",
                "parentSession": format!("{PROVIDER_HOME_TOKEN}/sessions/--workspace-sample--/parent.jsonl")
            }),
        ))
        .expect("pi tokenized parentSession parses");

        parse_value(&pi_row_sample(
            channel_type,
            json!({
                "type": "session",
                "version": 3,
                "id": "pi-child-2",
                "cwd": "/workspace/sample",
                "parentSession": null
            }),
        ))
        .expect("pi null parentSession parses");
    }

    let bad_pi_parents = [
        (
            "host home path",
            "/home/alice/.pi/agent/sessions/parent.jsonl",
            "invalid sample: step 0: row 0: `parentSession` must be under `{{provider_home}}/`, got `/home/alice/.pi/agent/sessions/parent.jsonl`",
        ),
        (
            "tmp capture path",
            "/tmp/pi-capture/sessions/parent.jsonl",
            "invalid sample: step 0: row 0: `parentSession` must be under `{{provider_home}}/`, got `/tmp/pi-capture/sessions/parent.jsonl`",
        ),
        (
            "relative path",
            "sessions/parent.jsonl",
            "invalid sample: step 0: row 0: `parentSession` must be under `{{provider_home}}/`, got `sessions/parent.jsonl`",
        ),
        (
            "bare id",
            "parent-uuid-1",
            "invalid sample: step 0: row 0: `parentSession` must be under `{{provider_home}}/`, got `parent-uuid-1`",
        ),
        (
            "empty string",
            "",
            "invalid sample: step 0: row 0: `parentSession` must be under `{{provider_home}}/`, got ``",
        ),
        (
            "missing slash after token",
            "{{provider_home}}sessions/parent.jsonl",
            "invalid sample: step 0: row 0: `parentSession` placeholder must be followed by `/`",
        ),
        (
            "empty path after token",
            "{{provider_home}}/",
            "invalid sample: step 0: row 0: `parentSession` staged file path `` must stay relative to its root",
        ),
        (
            "parent dir escape",
            "{{provider_home}}/../escape.jsonl",
            "invalid sample: step 0: row 0: `parentSession` staged file path `../escape.jsonl` must stay relative to its root",
        ),
    ];
    let mut actual_outcomes = Vec::new();
    let mut expected_outcomes = Vec::new();
    for channel_type in ["transcript", "session_file"] {
        for (label, bad_parent, expected_err) in bad_pi_parents {
            let doc = pi_row_sample(
                channel_type,
                json!({
                    "type": "session",
                    "version": 3,
                    "id": "pi-child-bad",
                    "parentSession": bad_parent
                }),
            );
            let actual = match parse_value(&doc) {
                Ok(_) => Ok(()),
                Err(err) => Err(err),
            };
            actual_outcomes.push((channel_type, label, actual));
            expected_outcomes.push((channel_type, label, Err(expected_err.to_owned())));
        }
    }
    assert_eq!(actual_outcomes, expected_outcomes);

    let file_step_sample =
        |adapter: &str, version: &str, root: &str, path: &str, content: Value| {
            let mut doc = valid_sample_json();
            doc["adapter"] = json!(adapter);
            doc["version"] = json!(version);
            doc["steps"] = json!([
                {
                    "kind": "input",
                    "offset_ms": 0,
                    "channel": {
                        "type": "file",
                        "root": root,
                        "path": path,
                        "content": content
                    }
                },
                { "kind": "checkpoint", "status": "running" }
            ]);
            doc
        };

    let raw_session =
        r#"{"type":"session","version":3,"id":"pi-child","parentSession":"/var/pi/parent.jsonl"}"#;
    let bad_pi_files = [
        (
            "pi text file under sessions/",
            "sessions/--workspace-sample--/child.jsonl",
            json!(raw_session),
            "invalid sample: step 0: Pi `file` step `sessions/--workspace-sample--/child.jsonl` under `sessions/` is rejected; use `session_file` or `transcript` so `parentSession` validation runs",
        ),
        (
            "pi cur-dir sessions/ file",
            "./sessions/child.jsonl",
            json!(raw_session),
            "invalid sample: step 0: Pi `file` step `./sessions/child.jsonl` under `sessions/` is rejected; use `session_file` or `transcript` so `parentSession` validation runs",
        ),
    ];
    let file_actual: Vec<(&str, Result<(), String>)> = bad_pi_files
        .iter()
        .map(|(label, path, content, _)| {
            let doc = file_step_sample("pi", "1.8.0", "provider_home", path, content.clone());
            let outcome = parse_value(&doc).map(|_| ());
            (*label, outcome)
        })
        .collect();
    let file_expected: Vec<(&str, Result<(), String>)> = bad_pi_files
        .iter()
        .map(|(label, _, _, expected_err)| (*label, Err((*expected_err).to_owned())))
        .collect();
    assert_eq!(file_actual, file_expected);

    let mut pi_sqlite_under_sessions = valid_sample_json();
    pi_sqlite_under_sessions["adapter"] = json!("pi");
    pi_sqlite_under_sessions["version"] = json!("1.8.0");
    pi_sqlite_under_sessions["steps"] = json!([
        {
            "kind": "input",
            "offset_ms": 0,
            "channel": {
                "type": "sqlite",
                "root": "provider_home",
                "path": "sessions/--workspace-sample--/child.db",
                "tables": {
                    "t": { "ddl": "CREATE TABLE t (x TEXT)", "rows": [] }
                }
            }
        },
        { "kind": "checkpoint", "status": "running" }
    ]);
    assert_eq!(
        parse_value(&pi_sqlite_under_sessions).map(|_| ()),
        Err(
            "invalid sample: step 0: Pi `sqlite` step `sessions/--workspace-sample--/child.db` under `sessions/` is rejected; use `session_file` or `transcript` so `parentSession` validation runs"
                .to_owned()
        )
    );

    parse_value(&file_step_sample(
        "pi",
        "1.8.0",
        "provider_home",
        "auth.json",
        json!("{}"),
    ))
    .expect("pi file step outside sessions/ stays accepted");
    parse_value(&file_step_sample(
        "pi",
        "1.8.0",
        "provider_home",
        "sessions_other/note.txt",
        json!("ok"),
    ))
    .expect("pi file step under sibling sessions_other/ stays accepted");
    parse_value(&file_step_sample(
        "pi",
        "1.8.0",
        "home",
        "sessions/child.jsonl",
        json!(raw_session),
    ))
    .expect("pi file step under home root stays accepted");
    parse_value(&file_step_sample(
        "codex",
        "0.163.0",
        "provider_home",
        "sessions/2026/10/15/rollout.jsonl",
        json!("{}"),
    ))
    .expect("non-pi adapter file step under sessions/ stays accepted");

    let mut deepseek_id = valid_sample_json();
    deepseek_id["adapter"] = json!("deepseek");
    deepseek_id["version"] = json!("0.2.2");
    deepseek_id["steps"] = json!([
        {
            "kind": "input",
            "offset_ms": 0,
            "channel": {
                "type": "session_file",
                "path": "sessions/bucket/fork/session.v4.jsonl",
                "rows": [{
                    "type": "session",
                    "version": 4,
                    "id": "sess-fork",
                    "parentSession": "00000000-0000-4000-8000-000000000001"
                }]
            }
        },
        { "kind": "checkpoint", "status": "running" }
    ]);
    parse_value(&deepseek_id).expect("deepseek uuid parentSession stays accepted");

    let mut deepseek_abs = deepseek_id;
    deepseek_abs["steps"][0]["channel"]["rows"][0]["parentSession"] =
        json!("/tmp/host/parent.jsonl");
    let err = parse_value(&deepseek_abs)
        .expect_err("non-pi absolute parentSession path must be rejected");
    assert_eq!(
        err,
        "invalid sample: step 0: row 0: `parentSession` must use `{{provider_home}}/` instead of an absolute path"
    );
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
fn mod_channel_validates_payload_and_provider_paths() {
    let valid = json!({
        "adapter": "claude",
        "version": "2.1.362",
        "scenario": "native_subagent",
        "provenance": "synthetic",
        "citation": "synthetic mod schema test",
        "clock_epoch": "2026-10-09T12:00:00Z",
        "workspace": "/workspace/sample",
        "steps": [
            {
                "kind": "input",
                "offset_ms": 0,
                "channel": {
                    "type": "mod",
                    "payload": {
                        "v": "1.2.0",
                        "event": "agent.spawn",
                        "session_id": "00000000-0000-4000-8000-000000004103",
                        "agent_id": "child-1",
                        "agents": [{
                            "id": "child-1",
                            "type": "Explore",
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
    parse_value(&valid).expect("valid mod sample parses");

    let mut bad_path = valid.clone();
    bad_path["steps"][0]["channel"]["payload"]["transcript_path"] =
        json!("/abs/host/transcript.jsonl");
    let err = parse_value(&bad_path).expect_err("literal absolute transcript_path must fail");
    assert!(
        err.contains(PROVIDER_HOME_TOKEN),
        "expected provider_home rejection, got: {err}"
    );

    let mut retired = valid;
    retired["steps"][0]["channel"]["type"] = json!("subagent_statusline");
    let err = parse_value(&retired).expect_err("retired subagent_statusline channel must fail");
    assert!(
        err.contains("unknown variant `subagent_statusline`"),
        "expected unknown variant rejection, got: {err}"
    );
}

#[test]
fn sqlite_channel_validates_schema_and_rejects_unbuildable_shapes() {
    let valid = json!({
        "adapter": "opencode",
        "version": "2.5.1",
        "scenario": "account_status",
        "provenance": "synthetic",
        "citation": "synthetic sqlite schema validation test",
        "clock_epoch": "2026-10-09T12:00:00Z",
        "workspace": "/workspace/sample",
        "steps": [
            {
                "kind": "input",
                "offset_ms": 0,
                "channel": {
                    "type": "sqlite",
                    "root": "home",
                    "path": ".local/share/opencode/opencode.db",
                    "tables": {
                        "items": {
                            "ddl": "CREATE TABLE items (id TEXT PRIMARY KEY, count INTEGER, ratio REAL, note TEXT, data BLOB)",
                            "rows": [
                                {
                                    "rowid": 5,
                                    "id": "a",
                                    "count": 42,
                                    "ratio": 1.5,
                                    "note": null,
                                    "data": { "path": "{{workspace}}/file.rs", "tags": ["x"] }
                                }
                            ]
                        },
                        "empty_table": {
                            "ddl": "CREATE TABLE empty_table (k TEXT PRIMARY KEY)",
                            "rows": []
                        }
                    }
                }
            },
            {
                "kind": "checkpoint",
                "card_present": false
            }
        ]
    });
    parse_value(&valid).expect("valid sqlite sample parses");

    let mut default_root = valid.clone();
    default_root["steps"][0]["channel"]
        .as_object_mut()
        .unwrap()
        .remove("root");
    let parsed_default = parse_value(&default_root).expect("sqlite step defaults root");
    let Step::Input(input) = &parsed_default.steps[0] else {
        panic!("expected input step");
    };
    assert!(matches!(
        &input.channel,
        ChannelInput::Sqlite {
            root: FileRoot::ProviderHome,
            ..
        }
    ));

    let mut empty_tables = valid.clone();
    empty_tables["steps"][0]["channel"]["tables"] = json!({});
    parse_value(&empty_tables).expect("empty sqlite tables map is valid");

    let invalid_cases = [
        (
            "parent traversal path",
            json!({
                "type": "sqlite",
                "root": "home",
                "path": "../escape.sqlite",
                "tables": {
                    "t": { "ddl": "CREATE TABLE t (a TEXT)", "rows": [] }
                }
            }),
        ),
        (
            "empty ddl",
            json!({
                "type": "sqlite",
                "root": "home",
                "path": "db.sqlite",
                "tables": {
                    "t": { "ddl": "   ", "rows": [] }
                }
            }),
        ),
        (
            "bad ddl syntax",
            json!({
                "type": "sqlite",
                "root": "home",
                "path": "db.sqlite",
                "tables": {
                    "t": { "ddl": "NOT VALID SQL", "rows": [] }
                }
            }),
        ),
        (
            "ddl table name mismatch",
            json!({
                "type": "sqlite",
                "root": "home",
                "path": "db.sqlite",
                "tables": {
                    "expected_name": { "ddl": "CREATE TABLE other_name (a TEXT)", "rows": [] }
                }
            }),
        ),
        (
            "multiple statements in ddl",
            json!({
                "type": "sqlite",
                "root": "home",
                "path": "db.sqlite",
                "tables": {
                    "t": { "ddl": "CREATE TABLE t (a TEXT); CREATE TABLE extra (b TEXT)", "rows": [] }
                }
            }),
        ),
        (
            "unknown column in row",
            json!({
                "type": "sqlite",
                "root": "home",
                "path": "db.sqlite",
                "tables": {
                    "t": {
                        "ddl": "CREATE TABLE t (a TEXT)",
                        "rows": [{ "missing_col": "x" }]
                    }
                }
            }),
        ),
        (
            "boolean value in row",
            json!({
                "type": "sqlite",
                "root": "home",
                "path": "db.sqlite",
                "tables": {
                    "t": {
                        "ddl": "CREATE TABLE t (a INTEGER)",
                        "rows": [{ "a": true }]
                    }
                }
            }),
        ),
        (
            "non-integer rowid",
            json!({
                "type": "sqlite",
                "root": "home",
                "path": "db.sqlite",
                "tables": {
                    "t": {
                        "ddl": "CREATE TABLE t (a TEXT)",
                        "rows": [{ "rowid": "bad", "a": "x" }]
                    }
                }
            }),
        ),
        (
            "non-object row",
            json!({
                "type": "sqlite",
                "root": "home",
                "path": "db.sqlite",
                "tables": {
                    "t": {
                        "ddl": "CREATE TABLE t (a TEXT)",
                        "rows": [["not", "an", "object"]]
                    }
                }
            }),
        ),
        (
            "overflowing unsigned integer",
            json!({
                "type": "sqlite",
                "root": "home",
                "path": "db.sqlite",
                "tables": {
                    "t": {
                        "ddl": "CREATE TABLE t (a INTEGER)",
                        "rows": [{ "a": 18446744073709551615_u64 }]
                    }
                }
            }),
        ),
    ];

    for (label, channel) in invalid_cases {
        let mut doc = valid.clone();
        doc["steps"][0]["channel"] = channel;
        assert!(
            parse_value(&doc).is_err(),
            "sqlite invalid case `{label}` must be rejected"
        );
    }
}

#[test]
fn sanitization_scan_checks_sqlite_path_ddl_keys_and_nested_values() {
    let base = json!({
        "adapter": "opencode",
        "version": "2.5.1",
        "scenario": "account_status",
        "provenance": "synthetic",
        "citation": "synthetic sqlite sanitization test",
        "clock_epoch": "2026-10-09T12:00:00Z",
        "workspace": "/workspace/sample",
        "steps": [
            {
                "kind": "input",
                "offset_ms": 0,
                "channel": {
                    "type": "sqlite",
                    "root": "home",
                    "path": "state/opencode.db",
                    "tables": {
                        "items": {
                            "ddl": "CREATE TABLE items (k TEXT, v TEXT)",
                            "rows": [
                                {
                                    "k": "ok",
                                    "v": {
                                        "nested": "clean",
                                        "patch": "@@ -1,2 +1,3 @@\n+line three\n"
                                    }
                                }
                            ]
                        }
                    }
                }
            },
            {
                "kind": "checkpoint",
                "card_present": false
            }
        ]
    });
    let clean = parse_value(&base).expect("clean sqlite sample parses");
    check_sample_sanitization(&clean).expect("clean sqlite sample passes sanitization");

    let dirty_cases = [
        (
            "path",
            json!({
                "type": "sqlite",
                "root": "home",
                "path": "tmp/Users/alice/opencode.db",
                "tables": {
                    "items": { "ddl": "CREATE TABLE items (k TEXT)", "rows": [] }
                }
            }),
            "/Users/",
        ),
        (
            "ddl",
            json!({
                "type": "sqlite",
                "root": "home",
                "path": "opencode.db",
                "tables": {
                    "items": {
                        "ddl": "CREATE TABLE items (k TEXT DEFAULT '/home/alice/x')",
                        "rows": []
                    }
                }
            }),
            "/home/",
        ),
        (
            "string value",
            json!({
                "type": "sqlite",
                "root": "home",
                "path": "opencode.db",
                "tables": {
                    "items": {
                        "ddl": "CREATE TABLE items (k TEXT)",
                        "rows": [{ "k": "alice@example.com" }]
                    }
                }
            }),
            "@",
        ),
        (
            "non-email @ token",
            json!({
                "type": "sqlite",
                "root": "home",
                "path": "opencode.db",
                "tables": {
                    "items": {
                        "ddl": "CREATE TABLE items (k TEXT)",
                        "rows": [{ "k": "user@host" }]
                    }
                }
            }),
            "@",
        ),
        (
            "ls -l line",
            json!({
                "type": "sqlite",
                "root": "home",
                "path": "opencode.db",
                "tables": {
                    "items": {
                        "ddl": "CREATE TABLE items (k TEXT)",
                        "rows": [{ "k": "-rw-r--r-- 1 alice staff 17 Dec 11 12:09 note.txt" }]
                    }
                }
            }),
            "ls -l owner/group",
        ),
        (
            "split marker array",
            json!({
                "type": "sqlite",
                "root": "home",
                "path": "opencode.db",
                "tables": {
                    "items": {
                        "ddl": "CREATE TABLE items (v TEXT)",
                        "rows": [{ "v": { "chunks": ["/ho", "me/alice/project"] } }]
                    }
                }
            }),
            "/home/",
        ),
        (
            "nested json value",
            json!({
                "type": "sqlite",
                "root": "home",
                "path": "opencode.db",
                "tables": {
                    "items": {
                        "ddl": "CREATE TABLE items (v TEXT)",
                        "rows": [{ "v": { "auth": { "header": "Bearer secret-token" } } }]
                    }
                }
            }),
            "Bearer ",
        ),
        (
            "nested json key",
            json!({
                "type": "sqlite",
                "root": "home",
                "path": "opencode.db",
                "tables": {
                    "items": {
                        "ddl": "CREATE TABLE items (v TEXT)",
                        "rows": [{ "v": { "/home/alice/project": 1 } }]
                    }
                }
            }),
            "/home/",
        ),
    ];

    for (label, channel, expected_marker) in dirty_cases {
        let mut doc = base.clone();
        doc["steps"][0]["channel"] = channel;
        let sample = parse_value(&doc).unwrap_or_else(|err| panic!("{label}: {err}"));
        let err = check_sample_sanitization(&sample)
            .expect_err(&format!("dirty sqlite `{label}` must fail sanitization"));
        assert!(
            err.contains(expected_marker),
            "{label}: expected `{expected_marker}` in `{err}`"
        );
    }

    let mut dirty_row_key_doc = base;
    dirty_row_key_doc["steps"][0]["channel"] = json!({
        "type": "sqlite",
        "root": "home",
        "path": "opencode.db",
        "tables": {
            "items": {
                "ddl": "CREATE TABLE items (k TEXT)",
                "rows": [{ "/tmp/col": "ok" }]
            }
        }
    });
    let dirty_row_key_sample: Sample =
        serde_json::from_value(dirty_row_key_doc).expect("row-key sample deserializes");
    let err = check_sample_sanitization(&dirty_row_key_sample)
        .expect_err("dirty sqlite row key alone must fail sanitization");
    assert!(
        err.contains("/tmp/") && err.contains("/tmp/col") && !err.contains("CREATE TABLE"),
        "row key case must trip on row key alone, got `{err}`"
    );
}

#[test]
fn validate_sample_checks_trim_stamp_format() {
    let mut doc = valid_sample_json();
    let sample = parse_value(&doc).expect("missing trim_stamp is allowed");
    assert_eq!(sample.trim_stamp, None);

    doc["trim_stamp"] = json!("0123456789abcdef");
    let sample = parse_value(&doc).expect("16-char lowercase hex trim_stamp is allowed");
    assert_eq!(sample.trim_stamp.as_deref(), Some("0123456789abcdef"));

    for bad in [
        "",
        "0123456789abcde",
        "0123456789abcdef0",
        "0123456789ABCDEF",
        "0123456789abcdeg",
    ] {
        doc["trim_stamp"] = json!(bad);
        let err = parse_value(&doc)
            .expect_err(&format!("invalid trim_stamp `{bad}` must fail validation"));
        assert!(
            err.to_string().contains("trim_stamp"),
            "expected trim_stamp error for `{bad}`, got `{err}`"
        );
    }
}

#[test]
fn capture_recipes_name_only_known_scenarios() {
    let recipes_dir = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../xtask/recipes");
    let entries = fs::read_dir(&recipes_dir).unwrap_or_else(|err| {
        panic!(
            "capture recipes directory `{}` must exist: {err}",
            recipes_dir.display()
        )
    });
    let mut recipe_files: Vec<_> = entries
        .map(|entry| entry.expect("read recipe entry").path())
        .filter(|path| path.extension().and_then(|ext| ext.to_str()) == Some("toml"))
        .collect();
    recipe_files.sort();
    assert_eq!(
        recipe_files.len(),
        7,
        "expected all 7 adapter recipes in {}",
        recipes_dir.display()
    );

    let known_slugs: BTreeSet<&str> = super::scenarios::SCENARIOS
        .iter()
        .map(|spec| spec.slug)
        .collect();

    let mut adapters_seen: BTreeMap<String, BTreeSet<String>> = BTreeMap::new();
    for path in recipe_files {
        let raw = fs::read_to_string(&path).expect("read capture recipe");
        let parsed: toml::Table = raw
            .parse()
            .unwrap_or_else(|err| panic!("failed to parse {}: {err}", path.display()));
        let adapter = parsed
            .get("adapter")
            .and_then(toml::Value::as_str)
            .unwrap_or_else(|| panic!("{}: missing string `adapter`", path.display()))
            .to_owned();
        let mut seen_in_file = BTreeSet::new();
        let mut active_slugs = BTreeSet::new();
        for section in ["scenarios", "skip"] {
            let Some(entries) = parsed.get(section).and_then(toml::Value::as_array) else {
                continue;
            };
            for item in entries {
                let slug = item
                    .get("slug")
                    .and_then(toml::Value::as_str)
                    .unwrap_or_else(|| {
                        panic!("{}: `{section}` entry missing `slug`", path.display())
                    });
                assert!(
                    known_slugs.contains(slug),
                    "{}: `{section}` references unknown scenario slug `{slug}`",
                    path.display()
                );
                assert!(
                    seen_in_file.insert(slug.to_owned()),
                    "{}: duplicate scenario slug `{slug}`",
                    path.display()
                );
                if section == "scenarios" {
                    active_slugs.insert(slug.to_owned());
                }
            }
        }
        assert!(
            !active_slugs.is_empty(),
            "{}: recipe must declare at least one active scenario",
            path.display()
        );
        let missing_from_recipe: Vec<&str> = known_slugs
            .iter()
            .copied()
            .filter(|slug| !seen_in_file.contains(*slug))
            .collect();
        assert!(
            missing_from_recipe.is_empty(),
            "{}: recipe must list every known scenario in `scenarios` or `skip`; missing {missing_from_recipe:?}",
            path.display()
        );
        adapters_seen.insert(adapter, active_slugs);
    }

    for adapter in [
        "grok",
        "opencode",
        "claude",
        "antigravity",
        "pi",
        "deepseek",
    ] {
        let active = adapters_seen
            .get(adapter)
            .unwrap_or_else(|| panic!("missing checked-in recipe for `{adapter}`"));
        let adapter_dir = super::corpus_dir().join(adapter);
        let versions: Vec<String> = fs::read_dir(&adapter_dir)
            .unwrap_or_else(|err| {
                panic!("read corpus adapter dir `{}`: {err}", adapter_dir.display())
            })
            .filter_map(|entry| {
                let entry = entry.expect("read corpus version entry");
                entry
                    .file_type()
                    .expect("read corpus version file type")
                    .is_dir()
                    .then(|| entry.file_name().to_string_lossy().into_owned())
            })
            .collect();
        let version = super::newest_by_semver(versions, String::as_str)
            .unwrap_or_else(|| panic!("no checked-in version dir for adapter `{adapter}`"));
        let version_dir = adapter_dir.join(&version);
        for entry in fs::read_dir(&version_dir).expect("read corpus version dir") {
            let path = entry.expect("read corpus entry").path();
            if path.extension().and_then(|ext| ext.to_str()) != Some("json") {
                continue;
            }
            let sample = super::load_sample(&path)
                .unwrap_or_else(|err| panic!("load corpus sample `{}`: {err}", path.display()));
            if sample.provenance != Provenance::Captured {
                continue;
            }
            let slug = path
                .file_stem()
                .and_then(|stem| stem.to_str())
                .expect("valid sample filename");
            assert!(
                active.contains(slug),
                "recipe `{adapter}.toml` is missing corpus scenario `{slug}` from {adapter}/{version}"
            );
        }
    }

    let codex_active = adapters_seen
        .get("codex")
        .expect("missing checked-in recipe for `codex`");
    for slug in [
        "hookless_turn_error",
        "signed_out",
        "untrusted_folder",
        "untrusted_hooks",
    ] {
        assert!(
            codex_active.contains(slug),
            "recipe `codex.toml` is missing m6-driven scenario `{slug}`"
        );
    }
}

fn markdown_heading_slugs(text: &str) -> BTreeSet<String> {
    let mut slugs = BTreeSet::new();
    let mut seen: BTreeMap<String, usize> = BTreeMap::new();
    let mut in_fence = false;
    for line in text.lines() {
        let trimmed = line.trim_start();
        if trimmed.starts_with("```") || trimmed.starts_with("~~~") {
            in_fence = !in_fence;
            continue;
        }
        if in_fence {
            continue;
        }
        let hashes = trimmed.chars().take_while(|&c| c == '#').count();
        if !(1..=6).contains(&hashes) || !trimmed[hashes..].starts_with([' ', '\t']) {
            continue;
        }
        let title = trimmed[hashes..]
            .trim_start()
            .trim_end_matches('#')
            .trim_end();
        let mut stripped = String::with_capacity(title.len());
        let mut rest = title;
        while let Some(open) = rest.find('[') {
            let (before, tail) = rest.split_at(open);
            stripped.push_str(before);
            if let Some(close) = tail.find(']')
                && tail[close + 1..].starts_with('(')
                && let Some(paren) = tail[close + 2..].find(')')
            {
                stripped.push_str(&tail[1..close]);
                rest = &tail[close + 2 + paren + 1..];
                continue;
            }
            stripped.push('[');
            rest = &tail[1..];
        }
        stripped.push_str(rest);
        let lowered = stripped.to_lowercase();
        let mut base = String::with_capacity(lowered.len());
        for ch in lowered.chars() {
            if matches!(ch, '`' | '*' | '_' | '~') {
                continue;
            }
            if ch == ' ' {
                base.push('-');
            } else if ch.is_alphanumeric() || ch == '-' {
                base.push(ch);
            }
        }
        if base.is_empty() {
            continue;
        }
        let repeats = seen.entry(base.clone()).or_insert(0);
        let slug = if *repeats == 0 {
            base
        } else {
            format!("{base}-{repeats}")
        };
        *repeats += 1;
        slugs.insert(slug);
    }
    slugs
}

#[test]
fn markdown_heading_slugs_need_a_space_after_the_hashes() {
    assert_eq!(
        markdown_heading_slugs("#tag\n## Real Heading\n"),
        BTreeSet::from(["real-heading".to_owned()])
    );
}

fn checked_in_recipe_paths() -> Vec<std::path::PathBuf> {
    let recipes_dir = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../xtask/recipes");
    let mut recipe_files: Vec<_> = fs::read_dir(&recipes_dir)
        .unwrap_or_else(|err| {
            panic!(
                "capture recipes directory `{}` must exist: {err}",
                recipes_dir.display()
            )
        })
        .map(|entry| entry.expect("read recipe entry").path())
        .filter(|path| path.extension().and_then(|ext| ext.to_str()) == Some("toml"))
        .collect();
    recipe_files.sort();
    recipe_files
}

#[test]
fn capture_recipes_have_existing_citation_docs_and_valid_heading_anchors() {
    let repo_root = Path::new(env!("CARGO_MANIFEST_DIR")).join("../..");
    let mut violations = Vec::new();
    for path in checked_in_recipe_paths() {
        let raw = fs::read_to_string(&path).expect("read capture recipe");
        let parsed: toml::Table = raw
            .parse()
            .unwrap_or_else(|err| panic!("failed to parse {}: {err}", path.display()));
        let citation_doc = parsed
            .get("citation_doc")
            .and_then(toml::Value::as_str)
            .unwrap_or_else(|| panic!("{}: missing `citation_doc`", path.display()));
        let doc_path = repo_root.join(citation_doc);
        if !doc_path.is_file() {
            violations.push(format!(
                "{}: missing citation_doc `{citation_doc}`",
                path.display()
            ));
            continue;
        }
        let doc_text = fs::read_to_string(&doc_path)
            .unwrap_or_else(|err| panic!("read `{}`: {err}", doc_path.display()));
        let slugs = markdown_heading_slugs(&doc_text);

        let mut check_anchor = |ctx: &str, anchor: &str| {
            let Some(frag) = anchor.strip_prefix('#') else {
                violations.push(format!(
                    "{}: {ctx} anchor `{anchor}` must start with `#`",
                    path.display()
                ));
                return;
            };
            if !slugs.contains(&frag.to_lowercase()) {
                violations.push(format!(
                    "{}: {ctx} anchor `{anchor}` not found in `{citation_doc}`",
                    path.display()
                ));
            }
        };

        if let Some(defaults) = parsed
            .get("default_citation_anchors")
            .and_then(toml::Value::as_array)
        {
            for anchor in defaults {
                if let Some(a) = anchor.as_str() {
                    check_anchor("default_citation_anchors", a);
                }
            }
        }
        if let Some(scenarios) = parsed.get("scenarios").and_then(toml::Value::as_array) {
            for scenario in scenarios {
                let slug = scenario
                    .get("slug")
                    .and_then(toml::Value::as_str)
                    .unwrap_or("<unknown>");
                if let Some(anchors) = scenario
                    .get("citation_anchors")
                    .and_then(toml::Value::as_array)
                {
                    for anchor in anchors {
                        if let Some(a) = anchor.as_str() {
                            check_anchor(&format!("scenario `{slug}`"), a);
                        }
                    }
                }
            }
        }
    }
    assert!(
        violations.is_empty(),
        "capture recipe citation violations:\n{}",
        violations.join("\n")
    );
}

#[test]
fn capture_recipes_use_valid_hook_events_and_statusline_waits() {
    let mut corpus_statuslines: BTreeMap<String, Vec<String>> = BTreeMap::new();
    let mut corpus_hooks: BTreeMap<String, BTreeSet<String>> = BTreeMap::new();
    for loaded in corpus().expect("load checked-in sample corpus") {
        for step in &loaded.sample.steps {
            if let Step::Input(input) = step {
                match &input.channel {
                    ChannelInput::Statusline { payload } => {
                        corpus_statuslines
                            .entry(loaded.sample.adapter.clone())
                            .or_default()
                            .push(payload.to_string());
                    }
                    ChannelInput::Hook { event, .. } => {
                        corpus_hooks
                            .entry(loaded.sample.adapter.clone())
                            .or_default()
                            .insert(event.clone());
                    }
                    _ => {}
                }
            }
        }
    }

    let mut violations = Vec::new();
    for path in checked_in_recipe_paths() {
        let raw = fs::read_to_string(&path).expect("read capture recipe");
        let parsed: toml::Table = raw
            .parse()
            .unwrap_or_else(|err| panic!("failed to parse {}: {err}", path.display()));
        let adapter_name = parsed
            .get("adapter")
            .and_then(toml::Value::as_str)
            .unwrap_or_else(|| panic!("{}: missing `adapter`", path.display()));
        let adapter = crate::agents::registry::BUILTINS
            .iter()
            .copied()
            .find(|a| a.spec().kind == adapter_name)
            .unwrap_or_else(|| {
                panic!(
                    "{}: unknown built-in adapter `{adapter_name}`",
                    path.display()
                )
            });
        let mut native_events: BTreeSet<String> = adapter
            .conformance()
            .native_event_names()
            .into_iter()
            .map(str::to_owned)
            .collect();
        if let Some(observed) = corpus_hooks.get(adapter_name) {
            native_events.extend(observed.iter().cloned());
        }

        if let Some(ready_hook) = parsed
            .get("drive")
            .and_then(|d| d.get("ready_hook"))
            .and_then(toml::Value::as_str)
            && !native_events.contains(ready_hook)
        {
            violations.push(format!(
                "{}: drive.ready_hook `{ready_hook}` not in adapter `{adapter_name}` native events {native_events:?}",
                path.display()
            ));
        }

        let statuslines = corpus_statuslines
            .get(adapter_name)
            .map(Vec::as_slice)
            .unwrap_or(&[]);

        if let Some(scenarios) = parsed.get("scenarios").and_then(toml::Value::as_array) {
            for scenario in scenarios {
                let slug = scenario
                    .get("slug")
                    .and_then(toml::Value::as_str)
                    .unwrap_or("<unknown>");
                let Some(steps) = scenario.get("steps").and_then(toml::Value::as_array) else {
                    continue;
                };
                let mut rename_targets: Vec<String> = Vec::new();
                for step in steps {
                    let action = step
                        .get("action")
                        .and_then(toml::Value::as_str)
                        .unwrap_or("");
                    if action == "send_text"
                        && let Some(text) = step.get("text").and_then(toml::Value::as_str)
                        && let Some(title) = text.strip_prefix("/rename ")
                    {
                        rename_targets.push(title.trim().to_owned());
                    }
                    if action == "wait_hook"
                        && let Some(event) = step.get("event").and_then(toml::Value::as_str)
                        && !native_events.contains(event)
                    {
                        violations.push(format!(
                            "{}: scenario `{slug}` wait_hook event `{event}` not in adapter `{adapter_name}` native events {native_events:?}",
                            path.display()
                        ));
                    }
                    if action == "wait_statusline"
                        && let Some(needle) = step.get("contains").and_then(toml::Value::as_str)
                    {
                        let in_corpus = statuslines.iter().any(|frame| frame.contains(needle));
                        let in_rename = rename_targets.iter().any(|title| title.contains(needle));
                        if !in_corpus && !in_rename {
                            violations.push(format!(
                                "{}: scenario `{slug}` wait_statusline needle `{needle}` never appears in `{adapter_name}` corpus statusline frames",
                                path.display()
                            ));
                        }
                    }
                }
            }
        }
    }
    assert!(
        violations.is_empty(),
        "capture recipe wait-string violations:\n{}",
        violations.join("\n")
    );
}

#[test]
fn capture_recipe_deepseek_signed_out_yaml_loads_as_logged_in() {
    let recipe_path =
        Path::new(env!("CARGO_MANIFEST_DIR")).join("../../xtask/recipes/deepseek.toml");
    let raw = fs::read_to_string(&recipe_path).expect("read deepseek recipe");
    let parsed: toml::Table = raw.parse().expect("parse deepseek recipe");
    let scenarios = parsed
        .get("scenarios")
        .and_then(toml::Value::as_array)
        .expect("deepseek scenarios");
    let signed_out = scenarios
        .iter()
        .find(|s| s.get("slug").and_then(toml::Value::as_str) == Some("signed_out"))
        .expect("deepseek signed_out scenario");
    let yaml_content = signed_out
        .get("steps")
        .and_then(toml::Value::as_array)
        .expect("signed_out steps")
        .iter()
        .find(|st| {
            st.get("action").and_then(toml::Value::as_str) == Some("write_file")
                && st.get("path").and_then(toml::Value::as_str) == Some(".credentials.yaml")
        })
        .and_then(|st| st.get("content"))
        .and_then(toml::Value::as_str)
        .expect("signed_out write_file .credentials.yaml content");

    let dir = tempfile::tempdir().expect("tempdir");
    fs::write(dir.path().join(".credentials.yaml"), yaml_content).expect("write credentials yaml");
    let adapter = crate::agents::registry::BUILTINS
        .iter()
        .copied()
        .find(|a| a.spec().kind == "deepseek")
        .expect("deepseek builtin adapter");
    let env = BTreeMap::from([(
        "DSH_HOME".to_owned(),
        dir.path().to_string_lossy().into_owned(),
    )]);
    let probe = adapter.probe_account(&env);
    assert!(
        matches!(probe, AccountProbe::Found(_)),
        "deepseek.toml signed_out .credentials.yaml must parse as AccountProbe::Found, got {probe:?}"
    );
}

#[test]
fn rejects_blank_checkpoint_tool_and_plan_fields() {
    for (field, value, expected) in [
        (
            "current_tool",
            json!({ "state": "present", "name": "  " }),
            "invalid sample: step 1: checkpoint `current_tool.name` must not be empty".to_owned(),
        ),
        (
            "current_tool",
            json!({ "state": "present", "name": "Bash", "target": "  " }),
            "invalid sample: step 1: checkpoint `current_tool.target` must not be empty".to_owned(),
        ),
        (
            "permission_tool",
            json!({ "state": "present", "name": "  " }),
            "invalid sample: step 1: checkpoint `permission_tool.name` must not be empty"
                .to_owned(),
        ),
        (
            "permission_tool",
            json!({ "state": "present", "name": "Bash", "target": "  " }),
            "invalid sample: step 1: checkpoint `permission_tool.target` must not be empty"
                .to_owned(),
        ),
        (
            "plan_body",
            json!({ "state": "present", "excerpt": "  " }),
            "invalid sample: step 1: checkpoint `plan_body.excerpt` must not be empty".to_owned(),
        ),
        (
            "plan_body",
            json!({
                "state": "present",
                "excerpt": "x".repeat(crate::agents::question::PLAN_EXCERPT_CHARS + 1),
            }),
            format!(
                "invalid sample: step 1: checkpoint `plan_body.excerpt` exceeds {} chars",
                crate::agents::question::PLAN_EXCERPT_CHARS
            ),
        ),
    ] {
        let mut doc = valid_sample_json();
        doc["steps"][1][field] = value;
        let err = parse_value(&doc).expect_err(&format!("blank `{field}` must fail"));
        assert_eq!(err, expected);
    }
}
