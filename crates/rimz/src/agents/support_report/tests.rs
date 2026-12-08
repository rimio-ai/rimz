use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::path::{Path, PathBuf};

use serde_json::{Value, json};
use tempfile::TempDir;

use super::collector::admit_decoded_hook;
use super::{
    AcceptedBaseline, ElementOutcome, REPORT_SCHEMA_VERSION, build_report,
    build_report_with_elements, first_diff_summary, parse_baseline, read_baseline, render_baseline,
    render_report_json, replayed_keys, report_dir, update_checked_in, verify_drift,
    verify_no_losses,
};
use crate::agents::registry::definition_by_kind;
use crate::agents::samples::{Step, corpus, corpus_from};
use crate::agents::state::AgentStatus;
use crate::agents::support_catalog::{
    Area, CheckWitness, ObservationElement, ObservationUnsupportedReason,
};
use crate::agents::{AgentHookClass, PROVIDER_REST_EVENT};

const UPDATE_ENV: &str = "RIMZ_SUPPORT_REPORT";

/// Drift gate for the checked-in support report and accepted baseline.
///
/// Leaf name is kept unique in the workspace because `cargo xtask support-report` selects it by
/// exact name with `RIMZ_SUPPORT_REPORT=update` in its task-scoped sandbox environment.
#[test]
fn checked_in_support_report_matches_replay() {
    let loaded = corpus().expect("checked-in sample corpus loads");
    let report = build_report(&loaded).expect("sample corpus replays");
    let rendered = render_report_json(&report).expect("support report serializes");
    let keys = replayed_keys(&report);

    let dir = report_dir();
    let report_path = dir.join("report.json");
    let baseline_path = dir.join("accepted.txt");

    if std::env::var(UPDATE_ENV).as_deref() == Ok("update") {
        update_checked_in(&rendered, &keys, &report_path, &baseline_path)
            .expect("updating checked-in support report and baseline");
    }

    verify_drift(&rendered, &keys, &report_path, &baseline_path)
        .unwrap_or_else(|err| panic!("{err}"));
}

#[test]
fn checked_in_accepted_baseline_has_no_lost_observations() {
    let loaded = corpus().expect("checked-in sample corpus loads");
    let report = build_report(&loaded).expect("sample corpus replays");
    let keys = replayed_keys(&report);

    let baseline_path = report_dir().join("accepted.txt");
    let baseline = read_baseline(&baseline_path).unwrap_or_else(|err| panic!("{err}"));
    verify_no_losses(&keys, &baseline, &baseline_path).unwrap_or_else(|err| panic!("{err}"));
}

#[test]
fn replay_is_deterministic_across_repeated_renders() {
    let loaded = corpus().expect("checked-in sample corpus loads");
    let first =
        render_report_json(&build_report(&loaded).expect("first replay")).expect("first render");
    let second =
        render_report_json(&build_report(&loaded).expect("second replay")).expect("second render");
    assert_eq!(
        first, second,
        "repeated replay renders must be byte-identical"
    );
}

#[test]
fn native_ask_ui_gate_drops_awaiting_user_for_unsupported_adapter() {
    let claude = definition_by_kind("claude").expect("claude built-in exists");
    let permission_payload = json!({
        "session_id": "00000000-0000-4000-8000-000000000003",
        "cwd": "/workspace/sample",
        "hook_event_name": "PermissionRequest",
        "tool_name": "Bash",
        "tool_input": {"command": "cargo test"}
    });
    let ask_decoded = claude
        .decode_hook("PermissionRequest", &permission_payload, &BTreeMap::new())
        .expect("permission hook decodes");
    assert_eq!(ask_decoded.class(), AgentHookClass::AwaitingUser);
    assert!(admit_decoded_hook(true, &ask_decoded));
    assert!(
        !admit_decoded_hook(false, &ask_decoded),
        "AwaitingUser decode must be dropped when native_ask_ui is false"
    );

    let prompt_payload = json!({
        "session_id": "00000000-0000-4000-8000-000000000001",
        "cwd": "/workspace/sample",
        "hook_event_name": "UserPromptSubmit",
        "prompt": "Summarize layout."
    });
    let lifecycle_decoded = claude
        .decode_hook("UserPromptSubmit", &prompt_payload, &BTreeMap::new())
        .expect("prompt hook decodes");
    assert_eq!(lifecycle_decoded.class(), AgentHookClass::Lifecycle);
    assert!(admit_decoded_hook(false, &lifecycle_decoded));
    assert!(admit_decoded_hook(true, &lifecycle_decoded));
}

#[test]
fn update_refuses_when_baseline_is_missing_and_never_removes_existing_keys() {
    let dir = TempDir::new().unwrap();
    let report_path = dir.path().join("report.json");
    let baseline_path = dir.path().join("accepted.txt");

    let loaded = corpus().expect("checked-in sample corpus loads");
    let report = build_report(&loaded).expect("sample corpus replays");
    let rendered = render_report_json(&report).expect("support report serializes");
    let keys = replayed_keys(&report);

    let err = update_checked_in(&rendered, &keys, &report_path, &baseline_path)
        .expect_err("update must refuse when accepted.txt is missing");
    assert!(
        err.contains("refusing to regenerate without a readable baseline"),
        "unexpected error: {err}"
    );
    assert!(!report_path.exists());

    fs::write(
        &baseline_path,
        "# Header comment\nclaude 2.1.296 scenario extra_hand_kept\n",
    )
    .unwrap();
    update_checked_in(&rendered, &keys, &report_path, &baseline_path)
        .expect("update succeeds when baseline exists");
    let merged = read_baseline(&baseline_path).expect("merged baseline parses");
    assert_eq!(merged.header_comments, vec!["# Header comment"]);
    assert!(
        merged
            .keys
            .contains("claude 2.1.296 scenario extra_hand_kept"),
        "update must never remove an existing key"
    );
    for key in &keys {
        assert!(merged.keys.contains(key), "missing appended key `{key}`");
    }
}

fn write_fixture_sample(
    root: &Path,
    adapter: &str,
    version: &str,
    scenario: &str,
    steps: Value,
) -> PathBuf {
    let path = root
        .join(adapter)
        .join(version)
        .join(format!("{scenario}.json"));
    fs::create_dir_all(path.parent().unwrap()).unwrap();
    let doc = json!({
        "adapter": adapter,
        "version": version,
        "scenario": scenario,
        "provenance": "synthetic",
        "citation": "synthetic test fixture",
        "clock_epoch": "2026-10-09T12:00:00Z",
        "workspace": "/workspace/sample",
        "steps": steps,
    });
    fs::write(&path, serde_json::to_string_pretty(&doc).unwrap()).unwrap();
    path
}

fn seed_hermetic_loss_corpus(root: &Path) {
    let turn_starts_steps = |session_id: &str| {
        json!([
            {
                "kind": "input",
                "offset_ms": 0,
                "channel": {
                    "type": "hook",
                    "event": "UserPromptSubmit",
                    "payload": {
                        "session_id": session_id,
                        "cwd": "/workspace/sample",
                        "permission_mode": "default",
                        "hook_event_name": "UserPromptSubmit",
                        "prompt": "Summarize layout."
                    }
                }
            },
            { "kind": "checkpoint", "status": "running" }
        ])
    };
    write_fixture_sample(
        root,
        "claude",
        "0.0.1-fixture",
        "turn_starts",
        turn_starts_steps("00000000-0000-4000-8000-000000000101"),
    );
    write_fixture_sample(
        root,
        "claude",
        "0.0.1-fixture",
        "turn_ends",
        json!([
            {
                "kind": "input",
                "offset_ms": 0,
                "channel": {
                    "type": "hook",
                    "event": "UserPromptSubmit",
                    "payload": {
                        "session_id": "00000000-0000-4000-8000-000000000102",
                        "cwd": "/workspace/sample",
                        "permission_mode": "default",
                        "hook_event_name": "UserPromptSubmit",
                        "prompt": "Summarize layout."
                    }
                }
            },
            {
                "kind": "input",
                "offset_ms": 2000,
                "channel": {
                    "type": "hook",
                    "event": "Stop",
                    "payload": {
                        "session_id": "00000000-0000-4000-8000-000000000102",
                        "cwd": "/workspace/sample",
                        "permission_mode": "default",
                        "hook_event_name": "Stop",
                        "stop_hook_active": false,
                        "last_assistant_message": "Done."
                    }
                }
            },
            { "kind": "checkpoint", "status": "success" }
        ]),
    );
    write_fixture_sample(
        root,
        "claude",
        "0.0.2-fixture",
        "turn_starts",
        turn_starts_steps("00000000-0000-4000-8000-000000000103"),
    );
}

#[test]
fn loss_check_rejects_deleted_scenario_version_and_unmet_checkpoint_until_baseline_drops_key() {
    let base_dir = TempDir::new().unwrap();
    seed_hermetic_loss_corpus(base_dir.path());
    let base_loaded = corpus_from(base_dir.path()).expect("fixture corpus loads");
    let full_report = build_report(&base_loaded).expect("fixture corpus replays");
    let full_keys = replayed_keys(&full_report);
    let temp = TempDir::new().unwrap();
    let baseline_path = temp.path().join("accepted.txt");
    let full_baseline = AcceptedBaseline {
        header_comments: vec!["# Temp baseline".to_owned()],
        keys: full_keys.clone(),
    };
    fs::write(&baseline_path, render_baseline(&full_baseline)).unwrap();

    // Pick a scenario target from the fixture corpus's own replay whose version has a sibling
    // scenario and whose replay observed an element.
    let (target_adapter, target_version, target_scenario, target_element_id) = full_report
        .adapters
        .iter()
        .find_map(|adapter| {
            adapter.versions.iter().find_map(|version| {
                if version.scenarios.len() < 2 {
                    return None;
                }
                version.elements.0.iter().find_map(|(element_id, outcome)| {
                    let ElementOutcome::Observed { scenario, .. } = outcome else {
                        return None;
                    };
                    Some((
                        adapter.kind,
                        version.version.as_str(),
                        *scenario,
                        *element_id,
                    ))
                })
            })
        })
        .expect("fixture replay has a multi-scenario version with an observed element");
    let target_entry = base_loaded
        .iter()
        .find(|entry| {
            entry.sample.adapter == target_adapter
                && entry.sample.version == target_version
                && entry.sample.scenario == target_scenario
        })
        .expect("target sample exists in loaded corpus");
    let target_rel_path = target_entry
        .path
        .strip_prefix(base_dir.path())
        .expect("target path lives under base_dir");
    let target_scenario_key =
        format!("{target_adapter} {target_version} scenario {target_scenario}");
    let target_element_key =
        format!("{target_adapter} {target_version} element {target_element_id}");

    // 1. Deleted scenario file fails naming both scenario and element keys; dropping them passes.
    let missing_scenario_dir = TempDir::new().unwrap();
    seed_hermetic_loss_corpus(missing_scenario_dir.path());
    fs::remove_file(missing_scenario_dir.path().join(target_rel_path)).unwrap();
    let keys_after_scenario_delete =
        replayed_keys(&build_report(&corpus_from(missing_scenario_dir.path()).unwrap()).unwrap());
    let err = verify_no_losses(&keys_after_scenario_delete, &full_baseline, &baseline_path)
        .expect_err("deleted scenario file must fail loss check");
    assert!(
        err.contains(&target_scenario_key),
        "missing scenario key `{target_scenario_key}` in error: {err}"
    );
    assert!(
        err.contains(&target_element_key),
        "missing element key `{target_element_key}` in error: {err}"
    );
    assert!(
        err.contains("delete the lost line(s)"),
        "missing hand-delete instruction: {err}"
    );
    let mut trimmed = full_baseline.clone();
    trimmed.keys.remove(&target_scenario_key);
    trimmed.keys.remove(&target_element_key);
    verify_no_losses(&keys_after_scenario_delete, &trimmed, &baseline_path)
        .expect("removing deleted scenario keys from baseline accepts the loss");

    // 2. Deleted version directory fails naming the version's keys; dropping them passes.
    let (drop_adapter, drop_version) = full_report
        .adapters
        .iter()
        .find_map(|adapter| {
            adapter.versions.iter().find_map(|version| {
                ((adapter.kind, version.version.as_str()) != (target_adapter, target_version))
                    .then_some((adapter.kind, version.version.as_str()))
            })
        })
        .expect("fixture replay has a second version to delete");
    let drop_prefix = format!("{drop_adapter} {drop_version} ");
    let drop_keys: Vec<&String> = full_keys
        .iter()
        .filter(|key| key.starts_with(&drop_prefix))
        .collect();
    assert!(
        drop_keys.iter().any(|key| key.contains(" scenario "))
            && drop_keys.iter().any(|key| key.contains(" element ")),
        "deleted version must own both scenario and element keys: {drop_keys:?}"
    );

    let missing_version_dir = TempDir::new().unwrap();
    seed_hermetic_loss_corpus(missing_version_dir.path());
    fs::remove_dir_all(
        missing_version_dir
            .path()
            .join(drop_adapter)
            .join(drop_version),
    )
    .unwrap();
    let keys_after_version_delete =
        replayed_keys(&build_report(&corpus_from(missing_version_dir.path()).unwrap()).unwrap());
    let err = verify_no_losses(&keys_after_version_delete, &full_baseline, &baseline_path)
        .expect_err("deleted version directory must fail loss check");
    for lost_key in &drop_keys {
        assert!(
            err.contains(lost_key.as_str()),
            "missing deleted version key `{lost_key}` in error: {err}"
        );
    }
    let mut trimmed_version = full_baseline.clone();
    trimmed_version
        .keys
        .retain(|key| !key.starts_with(&drop_prefix));
    verify_no_losses(&keys_after_version_delete, &trimmed_version, &baseline_path)
        .expect("removing deleted version keys from baseline accepts the loss");

    // 3. Unmet checkpoint fails naming the lost element key while keeping the scenario key;
    //    dropping that element key from the baseline passes.
    let prior_checkpoints = target_entry
        .sample
        .steps
        .iter()
        .filter(|step| matches!(step, Step::Checkpoint(_)))
        .count();
    let met_status = target_entry
        .sample
        .steps
        .iter()
        .rev()
        .find_map(|step| match step {
            Step::Checkpoint(cp) => cp.status,
            Step::Input(_) => None,
        })
        .expect("target sample asserts a status checkpoint");
    let wrong_status = if met_status == AgentStatus::Waiting {
        AgentStatus::Running
    } else {
        AgentStatus::Waiting
    };

    let unmet_dir = TempDir::new().unwrap();
    seed_hermetic_loss_corpus(unmet_dir.path());
    let sample_path = unmet_dir.path().join(target_rel_path);
    let mut doc: Value = serde_json::from_str(&fs::read_to_string(&sample_path).unwrap()).unwrap();
    doc["steps"]
        .as_array_mut()
        .unwrap()
        .push(json!({ "kind": "checkpoint", "status": wrong_status }));
    fs::write(&sample_path, serde_json::to_string_pretty(&doc).unwrap()).unwrap();
    let unmet_report = build_report(&corpus_from(unmet_dir.path()).unwrap()).unwrap();
    let unmet_version = unmet_report
        .adapters
        .iter()
        .find(|adapter| adapter.kind == target_adapter)
        .unwrap()
        .versions
        .iter()
        .find(|version| version.version == target_version)
        .unwrap();
    let unmet_scenario = unmet_version
        .scenarios
        .iter()
        .find(|scenario| scenario.scenario == target_scenario)
        .unwrap();
    assert_eq!(unmet_scenario.unmet.len(), 1);
    assert_eq!(unmet_scenario.unmet[0].checkpoint, prior_checkpoints);
    assert_eq!(unmet_scenario.unmet[0].expected.status, Some(wrong_status));
    assert_eq!(unmet_scenario.unmet[0].projected.status, Some(met_status));

    let keys_after_unmet = replayed_keys(&unmet_report);
    assert!(keys_after_unmet.contains(&target_scenario_key));
    let err = verify_no_losses(&keys_after_unmet, &full_baseline, &baseline_path)
        .expect_err("unmet checkpoint must fail loss check");
    assert!(
        err.contains(&target_element_key),
        "missing unmet element key `{target_element_key}` in error: {err}"
    );
    let mut trimmed_unmet = full_baseline.clone();
    trimmed_unmet.keys.remove(&target_element_key);
    verify_no_losses(&keys_after_unmet, &trimmed_unmet, &baseline_path)
        .expect("removing lost element key from baseline accepts the loss");
}

#[test]
fn replay_applies_provider_rest_on_statusline_and_hook_channels() {
    let dir = TempDir::new().unwrap();
    let pre_invocation = |id: &str| {
        json!({
            "kind": "input",
            "offset_ms": 0,
            "channel": {
                "type": "hook",
                "event": "PreInvocation",
                "payload": {
                    "conversationId": id,
                    "workspacePaths": ["/workspace/sample"],
                    "modelName": "gemini-4-neon-high",
                    "lastUserInput": "Run the smoke check.",
                    "hookEventName": "PreInvocation",
                    "cwd": "/workspace/sample",
                    "invocationNum": 0,
                    "initialNumSteps": 1
                }
            }
        })
    };
    let clean_stop = |id: &str, offset_ms: u32| {
        json!({
            "kind": "input",
            "offset_ms": offset_ms,
            "channel": {
                "type": "hook",
                "event": "Stop",
                "payload": {
                    "conversationId": id,
                    "workspacePaths": ["/workspace/sample"],
                    "modelName": "gemini-4-neon-high",
                    "lastUserInput": "Run the smoke check.",
                    "hookEventName": "Stop",
                    "cwd": "/workspace/sample",
                    "terminationReason": "NO_TOOL_CALL",
                    "error": "",
                    "fullyIdle": true,
                    "continuationActive": false
                }
            }
        })
    };
    let idle_payload = |id: &str| {
        json!({
            "cwd": "/workspace/sample",
            "session_id": id,
            "conversation_id": id,
            "version": "1.5.25",
            "product": "antigravity",
            "agent_state": "idle",
            "task_count": 0,
            "tool_confirmation_pending": false,
            "context_window": {
                "context_window_size": 1_048_576,
                "used_percentage": 14.0,
                "remaining_percentage": 86.0
            }
        })
    };

    // 1. Mid-turn statusline rest records context first, then interrupts the open turn.
    let s1 = "00000000-0000-4000-8000-000000000201";
    write_fixture_sample(
        dir.path(),
        "antigravity",
        "1.5.25-fixture",
        "rest_statusline_mid_turn",
        json!([
            pre_invocation(s1),
            { "kind": "checkpoint", "status": "running" },
            {
                "kind": "input",
                "offset_ms": 1000,
                "channel": { "type": "statusline", "payload": idle_payload(s1) }
            },
            { "kind": "checkpoint", "status": "idle", "context_fill_pct": 14 }
        ]),
    );

    // 2. Post-Stop statusline rest keeps Success while still recording its context reading.
    let s2 = "00000000-0000-4000-8000-000000000202";
    write_fixture_sample(
        dir.path(),
        "antigravity",
        "1.5.25-fixture",
        "rest_statusline_post_stop",
        json!([
            pre_invocation(s2),
            clean_stop(s2, 1000),
            { "kind": "checkpoint", "status": "success" },
            {
                "kind": "input",
                "offset_ms": 2000,
                "channel": { "type": "statusline", "payload": idle_payload(s2) }
            },
            { "kind": "checkpoint", "status": "success", "context_fill_pct": 14 }
        ]),
    );

    // 3. Mid-turn PROVIDER_REST_EVENT hook interrupts the open turn.
    let s3 = "00000000-0000-4000-8000-000000000203";
    write_fixture_sample(
        dir.path(),
        "antigravity",
        "1.5.25-fixture",
        "rest_hook_mid_turn",
        json!([
            pre_invocation(s3),
            {
                "kind": "input",
                "offset_ms": 1000,
                "channel": {
                    "type": "hook",
                    "event": PROVIDER_REST_EVENT,
                    "payload": idle_payload(s3)
                }
            },
            { "kind": "checkpoint", "status": "idle" }
        ]),
    );

    // 4. Post-Stop PROVIDER_REST_EVENT hook changes nothing.
    let s4 = "00000000-0000-4000-8000-000000000204";
    write_fixture_sample(
        dir.path(),
        "antigravity",
        "1.5.25-fixture",
        "rest_hook_post_stop",
        json!([
            pre_invocation(s4),
            clean_stop(s4, 1000),
            {
                "kind": "input",
                "offset_ms": 2000,
                "channel": {
                    "type": "hook",
                    "event": PROVIDER_REST_EVENT,
                    "payload": idle_payload(s4)
                }
            },
            { "kind": "checkpoint", "status": "success" }
        ]),
    );

    // 5. Strict timestamp order: a rest at the same instant as the hook leaves the turn open.
    let s5 = "00000000-0000-4000-8000-000000000205";
    write_fixture_sample(
        dir.path(),
        "antigravity",
        "1.5.25-fixture",
        "rest_same_timestamp_ignored",
        json!([
            pre_invocation(s5),
            {
                "kind": "input",
                "offset_ms": 0,
                "channel": { "type": "statusline", "payload": idle_payload(s5) }
            },
            { "kind": "checkpoint", "status": "running", "context_fill_pct": 14 }
        ]),
    );

    let loaded = corpus_from(dir.path()).expect("rest fixture corpus loads");
    let report = build_report(&loaded).expect("provider rest samples replay cleanly");
    let version = report
        .adapters
        .iter()
        .find(|adapter| adapter.kind == "antigravity")
        .expect("antigravity adapter present")
        .versions
        .iter()
        .find(|entry| entry.version == "1.5.25-fixture")
        .expect("fixture version present");
    assert_eq!(version.scenarios.len(), 5);
    for scenario in &version.scenarios {
        assert!(
            scenario.unmet.is_empty(),
            "scenario `{}` had unmet checkpoints: {:?}",
            scenario.scenario,
            scenario.unmet
        );
    }
}

#[test]
fn parse_baseline_rejects_interior_comment_with_line_number() {
    let valid = "# Header 1\n# Header 2\nclaude 1.0.0 scenario turn_starts\n";
    let parsed = parse_baseline(valid).expect("header comments are accepted");
    assert_eq!(parsed.header_comments, vec!["# Header 1", "# Header 2"]);
    assert_eq!(render_baseline(&parsed), valid);

    let interior = "# Header\nclaude 1.0.0 scenario turn_starts\n# interior comment\n";
    let err = parse_baseline(interior).expect_err("interior comment must be rejected");
    assert!(
        err.contains("line 3") && err.contains("header"),
        "unexpected interior-comment error: {err}"
    );
}

#[test]
fn verify_drift_rejects_missing_report_mutated_report_and_missing_baseline_key() {
    let dir = TempDir::new().unwrap();
    let report_path = dir.path().join("report.json");
    let baseline_path = dir.path().join("accepted.txt");
    let rendered = format!("{{\n  \"schema_version\": {REPORT_SCHEMA_VERSION}\n}}\n");
    let keys = BTreeSet::from([
        "claude 1.0.0 element state.turn_starts".to_owned(),
        "claude 1.0.0 scenario turn_starts".to_owned(),
    ]);

    // 1. Missing report file.
    fs::write(
        &baseline_path,
        "# Header\nclaude 1.0.0 element state.turn_starts\nclaude 1.0.0 scenario turn_starts\n",
    )
    .unwrap();
    let err = verify_drift(&rendered, &keys, &report_path, &baseline_path)
        .expect_err("missing report must fail drift check");
    assert!(
        err.contains("cannot read support report") && err.contains("cargo xtask support-report"),
        "unexpected missing-report error: {err}"
    );

    // 2. Mutated report file.
    let mutated = format!(
        "{{\n  \"schema_version\": {}\n}}\n",
        REPORT_SCHEMA_VERSION + 1
    );
    fs::write(&report_path, &mutated).unwrap();
    let err = verify_drift(&rendered, &keys, &report_path, &baseline_path)
        .expect_err("mutated report must fail drift check");
    assert!(
        err.contains("differs from replay")
            && err.contains("first difference at line 2")
            && err.contains("cargo xtask support-report"),
        "unexpected mutated-report error: {err}"
    );

    // 3. Baseline lacking a replayed key.
    fs::write(&report_path, &rendered).unwrap();
    fs::write(
        &baseline_path,
        "# Header\nclaude 1.0.0 scenario turn_starts\n",
    )
    .unwrap();
    let err = verify_drift(&rendered, &keys, &report_path, &baseline_path)
        .expect_err("baseline lacking a replayed key must fail drift check");
    assert!(
        err.contains("is missing 1 replayed key(s)")
            && err.contains("claude 1.0.0 element state.turn_starts")
            && err.contains("cargo xtask support-report"),
        "unexpected missing-key error: {err}"
    );

    // Clean pair succeeds.
    fs::write(
        &baseline_path,
        "# Header\nclaude 1.0.0 element state.turn_starts\nclaude 1.0.0 scenario turn_starts\n",
    )
    .unwrap();
    verify_drift(&rendered, &keys, &report_path, &baseline_path).expect("clean pair passes");
}

#[test]
fn first_diff_summary_reports_line_ending_or_trailing_newline_drift() {
    let missing_newline = first_diff_summary("{\n  \"a\": 1\n}", "{\n  \"a\": 1\n}\n");
    assert!(
        !missing_newline.contains("<eof>"),
        "trailing-newline diff must not report <eof> vs <eof>: {missing_newline}"
    );
    assert!(
        missing_newline.contains("line ending") || missing_newline.contains("trailing newline"),
        "expected line-ending or trailing-newline summary, got: {missing_newline}"
    );

    let crlf_diff = first_diff_summary("{\r\n  \"a\": 1\r\n}\r\n", "{\n  \"a\": 1\n}\n");
    assert!(
        !crlf_diff.contains("<eof>"),
        "CRLF diff must not report <eof> vs <eof>: {crlf_diff}"
    );
    assert!(
        crlf_diff.contains("line ending") || crlf_diff.contains("trailing newline"),
        "expected line-ending or trailing-newline summary, got: {crlf_diff}"
    );
}

fn find_outcome<'a>(
    report: &'a super::SupportReport,
    adapter_kind: &str,
    version: &str,
    element_id: &str,
) -> &'a ElementOutcome {
    report
        .adapters
        .iter()
        .find(|adapter| adapter.kind == adapter_kind)
        .unwrap_or_else(|| panic!("adapter `{adapter_kind}` missing"))
        .versions
        .iter()
        .find(|entry| entry.version == version)
        .unwrap_or_else(|| panic!("version `{adapter_kind} {version}` missing"))
        .elements
        .0
        .iter()
        .find_map(|(id, outcome)| (*id == element_id).then_some(outcome))
        .unwrap_or_else(|| panic!("element `{element_id}` missing"))
}

fn claude_turn_starts_steps(session_id: &str) -> Value {
    json!([
        {
            "kind": "input",
            "offset_ms": 0,
            "channel": {
                "type": "hook",
                "event": "UserPromptSubmit",
                "payload": {
                    "session_id": session_id,
                    "cwd": "/workspace/sample",
                    "permission_mode": "default",
                    "hook_event_name": "UserPromptSubmit",
                    "prompt": "Summarize layout."
                }
            }
        },
        { "kind": "checkpoint", "status": "running" }
    ])
}

#[test]
fn v2_outcomes_classify_not_applicable_unsupported_and_untested() {
    let dir = TempDir::new().unwrap();
    write_fixture_sample(
        dir.path(),
        "claude",
        "2.1.296",
        "turn_starts",
        claude_turn_starts_steps("00000000-0000-4000-8000-000000000301"),
    );
    write_fixture_sample(
        dir.path(),
        "claude",
        "2.1.300",
        "turn_starts",
        claude_turn_starts_steps("00000000-0000-4000-8000-000000000302"),
    );
    write_fixture_sample(
        dir.path(),
        "codex",
        "0.163.0",
        "turn_starts",
        json!([
            {
                "kind": "input",
                "offset_ms": 0,
                "channel": {
                    "type": "hook",
                    "event": "UserPromptSubmit",
                    "payload": {
                        "session_id": "019a0000-0000-7000-8000-000000000303",
                        "turn_id": "turn-0303",
                        "transcript_path": null,
                        "cwd": "/workspace/sample",
                        "hook_event_name": "UserPromptSubmit",
                        "model": "gpt-5.5-codex",
                        "permission_mode": "default",
                        "prompt": "Summarize layout."
                    }
                }
            },
            { "kind": "checkpoint", "status": "running" }
        ]),
    );
    write_fixture_sample(
        dir.path(),
        "antigravity",
        "1.5.14",
        "turn_starts",
        json!([
            {
                "kind": "input",
                "offset_ms": 0,
                "channel": {
                    "type": "hook",
                    "event": "PreInvocation",
                    "payload": {
                        "conversationId": "00000000-0000-4000-8000-000000000304",
                        "workspacePaths": ["/workspace/sample"],
                        "modelName": "gemini-4-neon-high",
                        "lastUserInput": "Summarize layout.",
                        "hookEventName": "PreInvocation",
                        "cwd": "/workspace/sample",
                        "invocationNum": 0,
                        "initialNumSteps": 1
                    }
                }
            },
            { "kind": "checkpoint", "status": "running" }
        ]),
    );
    write_fixture_sample(
        dir.path(),
        "muse",
        "1.4.9",
        "turn_starts",
        json!([
            {
                "kind": "input",
                "offset_ms": 0,
                "channel": {
                    "type": "hook",
                    "event": "UserPromptSubmit",
                    "payload": {
                        "session_id": "01a14099-c659-78d2-bf18-e77de8ed4305",
                        "turn_id": "01a14099-c8a5-7443-a8fd-66fd3e3f8305",
                        "transcript_path": null,
                        "cwd": "/workspace/sample",
                        "hook_event_name": "UserPromptSubmit",
                        "model": "unknown",
                        "permission_mode": "default",
                        "prompt": "Summarize layout."
                    }
                }
            },
            { "kind": "checkpoint", "status": "running" }
        ]),
    );

    let loaded = corpus_from(dir.path()).expect("v2 fixture corpus loads");
    let report = build_report(&loaded).expect("v2 fixture corpus replays");
    assert_eq!(report.schema_version, 2);

    // Sample-less adapters keep versions empty.
    let grok = report
        .adapters
        .iter()
        .find(|adapter| adapter.kind == "grok")
        .expect("grok adapter present");
    assert!(grok.versions.is_empty());

    // Excepted elements read `not_applicable` and serialize as `{"state": "not_applicable"}`.
    for (adapter, version, element) in [
        ("claude", "2.1.296", "asks.auto_review_settles"),
        ("claude", "2.1.296", "asks.hook_trust_consent"),
        ("antigravity", "1.5.14", "state.follows_compact_rotation"),
        ("antigravity", "1.5.14", "asks.auto_review_settles"),
        ("antigravity", "1.5.14", "asks.hook_trust_consent"),
    ] {
        let outcome = find_outcome(&report, adapter, version, element);
        assert_eq!(
            *outcome,
            ElementOutcome::NotApplicable,
            "{adapter} {version} {element}"
        );
        assert_eq!(
            serde_json::to_value(outcome).unwrap(),
            json!({"state": "not_applicable"})
        );
    }

    // Typed-unsupported elements read `unsupported` with the fact id, version-aware where needed.
    for (adapter, version, element, reason) in [
        (
            "claude",
            "2.1.296",
            "state.no_request_alert",
            "request_starts_unrecorded",
        ),
        (
            "claude",
            "2.1.296",
            "state.closed_daemon_reaped",
            "no_daemon_hooked_sessions",
        ),
        (
            "codex",
            "0.163.0",
            "state.no_request_alert",
            "request_starts_unrecorded",
        ),
        (
            "codex",
            "0.163.0",
            "live_figures.default_window_fill",
            "no_default_context_window",
        ),
        (
            "antigravity",
            "1.5.14",
            "state.tool_loop_warning",
            "no_tool_input_key",
        ),
        (
            "antigravity",
            "1.5.14",
            "state.closed_daemon_reaped",
            "no_daemon_hooked_sessions",
        ),
        (
            "antigravity",
            "1.5.14",
            "state.no_request_alert",
            "request_starts_unrecorded",
        ),
        (
            "antigravity",
            "1.5.14",
            "live_figures.default_window_fill",
            "no_default_context_window",
        ),
        (
            "muse",
            "1.4.9",
            "account.weekly_allowance_size",
            "no_plan_capacities",
        ),
        (
            "muse",
            "1.4.9",
            "state.tool_loop_warning",
            "no_tool_input_key",
        ),
        (
            "muse",
            "1.4.9",
            "asks.auto_review_settles",
            "no_auto_review_permission",
        ),
    ] {
        let outcome = find_outcome(&report, adapter, version, element);
        assert_eq!(
            *outcome,
            ElementOutcome::Unsupported { reason },
            "{adapter} {version} {element}"
        );
        assert_eq!(
            serde_json::to_value(outcome).unwrap(),
            json!({"state": "unsupported", "reason": reason})
        );
    }

    // Version floor met, missing samples, and elements without an exact fact stay `untested`.
    for (adapter, version, element) in [
        ("claude", "2.1.300", "state.no_request_alert"),
        ("claude", "2.1.296", "state.turn_ends"),
        ("claude", "2.1.296", "live_figures.default_window_fill"),
        ("claude", "2.1.296", "state.tool_loop_warning"),
        ("claude", "2.1.296", "account.weekly_allowance_size"),
        ("codex", "0.163.0", "state.closed_daemon_reaped"),
        ("codex", "0.163.0", "asks.auto_review_settles"),
        ("codex", "0.163.0", "asks.hook_trust_consent"),
    ] {
        assert_eq!(
            *find_outcome(&report, adapter, version, element),
            ElementOutcome::Untested,
            "{adapter} {version} {element}"
        );
    }

    // Observed sample still yields Observed.
    assert!(matches!(
        find_outcome(&report, "claude", "2.1.296", "state.turn_starts"),
        ElementOutcome::Observed {
            scenario: "turn_starts",
            ..
        }
    ));
}

#[test]
fn v2_precedence_and_contradiction_errors() {
    let dir = TempDir::new().unwrap();
    write_fixture_sample(
        dir.path(),
        "claude",
        "2.1.296",
        "turn_starts",
        claude_turn_starts_steps("00000000-0000-4000-8000-000000000309"),
    );
    let loaded = corpus_from(dir.path()).expect("contradiction fixture loads");

    // 1. Precedence: not_applicable beats unsupported when both apply and no sample observes it.
    let precedence_elements = [ObservationElement::new(
        "state.both_except_and_unsupported",
        "T1",
        Area::State,
        "Test precedence between except and unsupported.",
    )
    .except(&["claude"])
    .unsupported_if(ObservationUnsupportedReason::RequestStartsUnrecorded)];
    let precedence_report = build_report_with_elements(&loaded, &precedence_elements)
        .expect("non-observed element with both except and unsupported builds");
    assert_eq!(
        *find_outcome(
            &precedence_report,
            "claude",
            "2.1.296",
            "state.both_except_and_unsupported"
        ),
        ElementOutcome::NotApplicable
    );

    // 2. Contradiction: sample observes an element excepted by the catalog.
    let excepted_observed = [ObservationElement::new(
        "state.turn_starts",
        "S7",
        Area::State,
        "Test contradiction against except.",
    )
    .except(&["claude"])
    .with_check("turn_starts", CheckWitness::Status(AgentStatus::Running))];
    let err = build_report_with_elements(&loaded, &excepted_observed)
        .expect_err("observing an excepted element must fail build_report");
    assert!(
        err.contains("claude")
            && err.contains("2.1.296")
            && err.contains("state.turn_starts")
            && err.contains("except"),
        "unexpected except contradiction error: {err}"
    );

    // 3. Contradiction: sample observes an element proven unsupported by a typed fact.
    let unsupported_observed = [ObservationElement::new(
        "state.turn_starts",
        "S7",
        Area::State,
        "Test contradiction against typed fact.",
    )
    .unsupported_if(ObservationUnsupportedReason::RequestStartsUnrecorded)
    .with_check("turn_starts", CheckWitness::Status(AgentStatus::Running))];
    let err = build_report_with_elements(&loaded, &unsupported_observed)
        .expect_err("observing a typed-unsupported element must fail build_report");
    assert!(
        err.contains("claude")
            && err.contains("2.1.296")
            && err.contains("state.turn_starts")
            && err.contains("request_starts_unrecorded"),
        "unexpected unsupported contradiction error: {err}"
    );
}

fn shift_json_date_strings(
    value: &mut Value,
    from_dash: &str,
    to_dash: &str,
    from_slash: &str,
    to_slash: &str,
) {
    match value {
        Value::String(text) => {
            if text.contains(from_dash) || text.contains(from_slash) {
                *text = text
                    .replace(from_dash, to_dash)
                    .replace(from_slash, to_slash);
            }
        }
        Value::Array(items) => {
            for item in items {
                shift_json_date_strings(item, from_dash, to_dash, from_slash, to_slash);
            }
        }
        Value::Object(map) => {
            for entry in map.values_mut() {
                shift_json_date_strings(entry, from_dash, to_dash, from_slash, to_slash);
            }
        }
        Value::Null | Value::Bool(_) | Value::Number(_) => {}
    }
}

/// Pins wall-clock independence of today's checked-in Codex corpus.
///
/// Replay cannot reach `enumerate_window_rollouts` while `synthetic_live_pane` sets no process
/// start; the adapter pane-level test
/// (`pane_discovery_uses_caller_clock_for_date_window_far_from_wall_clock`) guards the
/// `discover_pane_sessions` clock seam directly.
#[test]
fn codex_samples_replay_identically_with_timestamps_shifted_years_away() {
    let checked_in = corpus().expect("checked-in corpus loads");
    let codex_samples: Vec<_> = checked_in
        .into_iter()
        .filter(|entry| entry.sample.adapter == "codex")
        .collect();
    assert!(
        !codex_samples.is_empty(),
        "checked-in corpus must include codex samples"
    );

    let baseline = build_report(&codex_samples).expect("checked-in codex samples replay");
    let baseline_codex = baseline
        .adapters
        .iter()
        .find(|adapter| adapter.kind == "codex")
        .expect("codex adapter in baseline report");
    assert!(
        !baseline_codex.versions.is_empty(),
        "codex baseline has tested versions"
    );
    for version in &baseline_codex.versions {
        for scenario in &version.scenarios {
            assert!(
                scenario.unmet.is_empty(),
                "baseline codex {} {} had unmet checkpoints: {:?}",
                version.version,
                scenario.scenario,
                scenario.unmet
            );
        }
    }

    let samples_root = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/samples");
    // Both target years are leap years so any future Feb 29 sample date stays valid.
    for target_year in [2016u16, 2036u16] {
        let shifted_dir = TempDir::new().unwrap();
        let mut shifted_count = 0usize;
        for entry in &codex_samples {
            let rel = entry
                .path
                .strip_prefix(&samples_root)
                .expect("checked-in sample lives under tests/samples");
            let dest = shifted_dir.path().join(rel);
            fs::create_dir_all(dest.parent().unwrap()).unwrap();

            let mut doc: Value =
                serde_json::from_str(&fs::read_to_string(&entry.path).unwrap()).unwrap();
            let epoch = doc["clock_epoch"]
                .as_str()
                .expect("sample has clock_epoch")
                .to_owned();
            let orig_date = &epoch[..10];
            let orig_slash = orig_date.replace('-', "/");
            let new_date = format!("{target_year:04}{}", &orig_date[4..]);
            let new_slash = new_date.replace('-', "/");
            assert_ne!(orig_date, new_date, "target year must shift sample date");

            doc["clock_epoch"] = Value::String(epoch.replace(orig_date, &new_date));
            if let Some(steps) = doc.get_mut("steps") {
                shift_json_date_strings(steps, orig_date, &new_date, &orig_slash, &new_slash);
            }
            fs::write(&dest, serde_json::to_string_pretty(&doc).unwrap()).unwrap();
            shifted_count += 1;
        }
        assert_eq!(shifted_count, codex_samples.len());

        let shifted_loaded = corpus_from(shifted_dir.path()).expect("shifted codex corpus loads");
        let shifted_report =
            build_report(&shifted_loaded).expect("shifted codex corpus replays cleanly");
        assert_eq!(
            shifted_report, baseline,
            "codex samples shifted to {target_year} must replay identically to checked-in baseline"
        );
    }
}
