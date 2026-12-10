use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::path::{Path, PathBuf};

use serde_json::{Value, json};
use tempfile::TempDir;

use super::collector::{admit_decoded_hook, normalize_hook_turn_error};
use super::{
    AcceptedBaseline, ElementOutcome, REPORT_SCHEMA_VERSION, baseline_path, build_report,
    build_report_with_elements, first_diff_summary, parse_baseline, read_baseline, render_baseline,
    render_report_json, replayed_keys, report_path, summarize_adapter_support, update_checked_in,
    verify_drift, verify_no_losses,
};
use crate::agents::action_report::{ActionSupport, ActionVariant, UnsupportedReason};
use crate::agents::registry::definition_by_kind;
use crate::agents::samples::{Step, corpus, corpus_from};
use crate::agents::state::AgentStatus;
use crate::agents::support_catalog::{
    Area, CheckWitness, OBSERVATION_ELEMENTS, ObservationElement, ObservationUnsupportedReason,
    USABLE,
};
use crate::agents::support_levels::{AreaProgress, MissingElement, MissingOutcome, SupportLevel};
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

    let report_path = report_path();
    let baseline_path = baseline_path();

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

    let baseline_path = baseline_path();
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
                        adapter.summary.kind.as_str(),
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
                ((adapter.summary.kind.as_str(), version.version.as_str())
                    != (target_adapter, target_version))
                    .then_some((adapter.summary.kind.as_str(), version.version.as_str()))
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
        .find(|adapter| adapter.summary.kind == target_adapter)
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
    let version = find_adapter(&report, "antigravity")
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
        .find(|adapter| adapter.summary.kind == adapter_kind)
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

    let loaded = corpus_from(dir.path()).expect("v3 fixture corpus loads");
    let report = build_report(&loaded).expect("v3 fixture corpus replays");
    assert_eq!(report.schema_version, 3);

    // Sample-less adapters keep versions empty.
    let grok = report
        .adapters
        .iter()
        .find(|adapter| adapter.summary.kind == "grok")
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
    .with_check("turn_starts", &[CheckWitness::Status(AgentStatus::Running)])];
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
    .with_check("turn_starts", &[CheckWitness::Status(AgentStatus::Running)])];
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
        .find(|adapter| adapter.summary.kind == "codex")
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

fn find_adapter<'a>(report: &'a super::SupportReport, kind: &str) -> &'a super::AdapterReport {
    report
        .adapters
        .iter()
        .find(|adapter| adapter.summary.kind == kind)
        .unwrap_or_else(|| panic!("adapter `{kind}` missing"))
}

fn observation_by_id(id: &str) -> ObservationElement {
    *OBSERVATION_ELEMENTS
        .iter()
        .find(|element| element.id == id)
        .unwrap_or_else(|| panic!("observation element `{id}` missing"))
}

fn claude_turn_ends_steps(session_id: &str) -> Value {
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
        {
            "kind": "input",
            "offset_ms": 2000,
            "channel": {
                "type": "hook",
                "event": "Stop",
                "payload": {
                    "session_id": session_id,
                    "cwd": "/workspace/sample",
                    "permission_mode": "default",
                    "hook_event_name": "Stop",
                    "stop_hook_active": false,
                    "last_assistant_message": "Done."
                }
            }
        },
        { "kind": "checkpoint", "status": "success" }
    ])
}

#[test]
fn support_levels_classify_not_yet_usable_usable_and_full() {
    let checked_in = corpus().expect("checked-in sample corpus loads");
    let claude_samples: Vec<_> = checked_in
        .into_iter()
        .filter(|entry| entry.sample.adapter == "claude")
        .collect();

    // 1. Full: all 5 Usable observations observed + 1 typed-unsupported + 1 excepted observation,
    //    and Claude's actions have zero unverified_fallback entries.
    let full_elements = [
        observation_by_id("state.turn_starts"),
        observation_by_id("state.turn_ends"),
        observation_by_id("asks.permission_waiting"),
        observation_by_id("asks.question_waiting"),
        observation_by_id("live_figures.context_fill"),
        observation_by_id("state.no_request_alert"),
        observation_by_id("asks.auto_review_settles"),
    ];
    let full_report =
        build_report_with_elements(&claude_samples, &full_elements).expect("full report builds");
    let claude_full = find_adapter(&full_report, "claude");
    assert_eq!(
        claude_full.summary.tested_version.as_deref(),
        Some("2.1.296")
    );
    assert_eq!(claude_full.summary.level, SupportLevel::Full);
    assert!(claude_full.summary.missing.is_empty());
    // state has 2 observed + 1 unsupported = 2/3 (unsupported stays in denominator).
    assert_eq!(
        claude_full.summary.progress.state,
        AreaProgress {
            supplied: 2,
            applicable: 3,
        }
    );
    // asks has 2 observed + 1 excepted observation + 3 available answer actions = 5/5.
    assert_eq!(
        claude_full.summary.progress.asks,
        AreaProgress {
            supplied: 5,
            applicable: 5,
        }
    );

    // 2. Usable: adding one untested applicable observation drops Full to Usable.
    let mut usable_elements = full_elements.to_vec();
    usable_elements.push(observation_by_id("state.card_before_first_prompt"));
    let usable_report = build_report_with_elements(&claude_samples, &usable_elements)
        .expect("usable report builds");
    let claude_usable = find_adapter(&usable_report, "claude");
    assert_eq!(claude_usable.summary.level, SupportLevel::Usable);
    assert!(claude_usable.summary.missing.is_empty());
    assert_eq!(
        claude_usable.summary.progress.state,
        AreaProgress {
            supplied: 2,
            applicable: 4,
        }
    );

    // 3. NotYetUsable with both Unsupported and Untested missing Usable elements.
    let dir = TempDir::new().unwrap();
    write_fixture_sample(
        dir.path(),
        "claude",
        "2.1.296",
        "turn_starts",
        claude_turn_starts_steps("00000000-0000-4000-8000-000000000401"),
    );
    let partial_loaded = corpus_from(dir.path()).expect("partial fixture loads");
    let mixed_missing_elements = [
        observation_by_id("state.turn_starts"),
        observation_by_id("state.turn_ends")
            .unsupported_if(ObservationUnsupportedReason::RequestStartsUnrecorded),
        observation_by_id("asks.permission_waiting"),
        observation_by_id("asks.question_waiting"),
        observation_by_id("live_figures.context_fill"),
    ];
    let not_yet_report = build_report_with_elements(&partial_loaded, &mixed_missing_elements)
        .expect("not-yet-usable report builds");
    let claude_not_yet = find_adapter(&not_yet_report, "claude");
    assert_eq!(claude_not_yet.summary.level, SupportLevel::NotYetUsable);
    assert_eq!(
        claude_not_yet.summary.missing,
        vec![
            MissingElement {
                id: "state.turn_ends".to_owned(),
                outcome: MissingOutcome::Unsupported,
            },
            MissingElement {
                id: "asks.permission_waiting".to_owned(),
                outcome: MissingOutcome::Untested,
            },
            MissingElement {
                id: "asks.question_waiting".to_owned(),
                outcome: MissingOutcome::Untested,
            },
            MissingElement {
                id: "live_figures.context_fill".to_owned(),
                outcome: MissingOutcome::Untested,
            },
        ]
    );
}

#[test]
fn progress_excludes_not_applicable_and_treats_unverified_fallback_as_untested() {
    let loaded = corpus().expect("checked-in sample corpus loads");
    let report = build_report(&loaded).expect("full corpus replays");

    let claude = find_adapter(&report, "claude");
    let codex = find_adapter(&report, "codex");
    let antigravity = find_adapter(&report, "antigravity");
    let amp = find_adapter(&report, "amp");

    // Excepted observations shrink the applicable denominator.
    assert_eq!(codex.summary.progress.state.applicable, 39);
    assert_eq!(antigravity.summary.progress.state.applicable, 38);
    assert_eq!(codex.summary.progress.asks.applicable, 27);
    assert_eq!(claude.summary.progress.asks.applicable, 25);
    assert_eq!(antigravity.summary.progress.asks.applicable, 25);

    // All 5 subagent actions report no_request_path, leaving only the 22 observations applicable.
    let subagent_observations = OBSERVATION_ELEMENTS
        .iter()
        .filter(|element| element.area == Area::Subagents)
        .count();
    assert_eq!(subagent_observations, 22);
    assert_eq!(
        claude.summary.progress.subagents.applicable,
        subagent_observations
    );
    assert_eq!(
        codex.summary.progress.subagents.applicable,
        subagent_observations
    );
    assert_eq!(
        amp.summary.progress.subagents.applicable,
        subagent_observations
    );

    // unverified_fallback deliver actions on Amp count as untested: in missing (Untested) and in
    // control's applicable denominator, not supplied.
    assert_eq!(amp.summary.level, SupportLevel::NotYetUsable);
    assert_eq!(
        amp.summary.missing,
        USABLE
            .iter()
            .map(|id| MissingElement {
                id: (*id).to_owned(),
                outcome: MissingOutcome::Untested,
            })
            .collect::<Vec<_>>()
    );
    assert_eq!(
        amp.summary.progress.control,
        AreaProgress {
            supplied: 0,
            applicable: 10,
        }
    );

    // A non-Usable unverified_fallback action keeps an otherwise complete adapter at Usable,
    // whereas adapter_unsupported allows Full.
    let claude_spec = definition_by_kind("claude")
        .expect("claude built-in")
        .spec();
    let claude_samples: Vec<_> = loaded
        .into_iter()
        .filter(|entry| entry.sample.adapter == "claude")
        .collect();
    let usable_obs = [
        observation_by_id("state.turn_starts"),
        observation_by_id("state.turn_ends"),
        observation_by_id("asks.permission_waiting"),
        observation_by_id("asks.question_waiting"),
        observation_by_id("live_figures.context_fill"),
    ];
    let claude_usable_report =
        build_report_with_elements(&claude_samples, &usable_obs).expect("claude usable report");
    let claude_versions = &find_adapter(&claude_usable_report, "claude").versions;

    let actions_with_fallback: Vec<(ActionVariant, ActionSupport)> = ActionVariant::ALL
        .into_iter()
        .map(|variant| {
            let support = match variant {
                ActionVariant::DeliverInterrupt
                | ActionVariant::DeliverSendNow
                | ActionVariant::DeliverQueue => ActionSupport::Available,
                ActionVariant::DeliverSlashCommand => {
                    ActionSupport::Unsupported(UnsupportedReason::UnverifiedFallback)
                }
                _ => ActionSupport::Unsupported(UnsupportedReason::AdapterUnsupported),
            };
            (variant, support)
        })
        .collect();
    let with_fallback = summarize_adapter_support(
        claude_spec,
        &usable_obs,
        &actions_with_fallback,
        claude_versions,
    )
    .expect("summary with unverified_fallback");
    assert_eq!(with_fallback.level, SupportLevel::Usable);
    assert!(with_fallback.missing.is_empty());

    let actions_all_resolved: Vec<(ActionVariant, ActionSupport)> = actions_with_fallback
        .into_iter()
        .map(|(variant, support)| match variant {
            ActionVariant::DeliverSlashCommand => (
                variant,
                ActionSupport::Unsupported(UnsupportedReason::AdapterUnsupported),
            ),
            _ => (variant, support),
        })
        .collect();
    let all_resolved = summarize_adapter_support(
        claude_spec,
        &usable_obs,
        &actions_all_resolved,
        claude_versions,
    )
    .expect("summary with adapter_unsupported");
    assert_eq!(all_resolved.level, SupportLevel::Full);
}

#[test]
fn tested_version_picks_newest_by_semver_not_lexical_order() {
    let dir = TempDir::new().unwrap();
    // Lexically "1.5.9" > "1.5.14", but semver puts 1.5.14 newer. Give them disjoint observations
    // so the test proves both tested_version and outcomes come from 1.5.14.
    write_fixture_sample(
        dir.path(),
        "claude",
        "1.5.9",
        "turn_starts",
        claude_turn_starts_steps("00000000-0000-4000-8000-000000000501"),
    );
    write_fixture_sample(
        dir.path(),
        "claude",
        "1.5.14",
        "turn_ends",
        claude_turn_ends_steps("00000000-0000-4000-8000-000000000502"),
    );
    let loaded = corpus_from(dir.path()).expect("semver fixture loads");
    let report = build_report(&loaded).expect("semver fixture replays");
    let claude = find_adapter(&report, "claude");

    assert_eq!(claude.summary.tested_version.as_deref(), Some("1.5.14"));
    assert_eq!(claude.summary.level, SupportLevel::NotYetUsable);
    assert!(
        claude
            .summary
            .missing
            .iter()
            .any(|item| item.id == "state.turn_starts" && item.outcome == MissingOutcome::Untested),
        "turn_starts was only observed at older 1.5.9: {:?}",
        claude.summary.missing
    );
    assert!(
        !claude
            .summary
            .missing
            .iter()
            .any(|item| item.id == "state.turn_ends"),
        "turn_ends was observed at newest 1.5.14: {:?}",
        claude.summary.missing
    );
}

#[test]
fn sampleless_adapter_resolves_typed_unsupported_and_not_applicable() {
    // 1. Full catalog with zero samples: Antigravity still excludes excepted elements and keeps its
    //    available deliver actions while missing the 5 untested observation Usable elements.
    let empty_report = build_report(&[]).expect("empty corpus builds");
    let antigravity = find_adapter(&empty_report, "antigravity");
    assert_eq!(antigravity.summary.tested_version, None);
    assert_eq!(antigravity.summary.level, SupportLevel::NotYetUsable);
    assert_eq!(antigravity.summary.progress.state.applicable, 38);
    assert_eq!(antigravity.summary.progress.asks.applicable, 25);
    assert_eq!(
        antigravity.summary.missing,
        vec![
            MissingElement {
                id: "state.turn_starts".to_owned(),
                outcome: MissingOutcome::Untested,
            },
            MissingElement {
                id: "state.turn_ends".to_owned(),
                outcome: MissingOutcome::Untested,
            },
            MissingElement {
                id: "asks.permission_waiting".to_owned(),
                outcome: MissingOutcome::Untested,
            },
            MissingElement {
                id: "asks.question_waiting".to_owned(),
                outcome: MissingOutcome::Untested,
            },
            MissingElement {
                id: "live_figures.context_fill".to_owned(),
                outcome: MissingOutcome::Untested,
            },
        ]
    );

    // 2. Typed unsupported facts still resolve on sample-less adapters, while version-floored
    //    RequestStartRecord::Recorded { since: Some(_) } stays untested without a version.
    let custom_elements = [
        observation_by_id("state.turn_starts")
            .unsupported_if(ObservationUnsupportedReason::RequestStartsUnrecorded),
        observation_by_id("state.turn_ends")
            .unsupported_if(ObservationUnsupportedReason::NoToolInputKey),
        observation_by_id("state.follows_compact_rotation"),
    ];
    let custom_report =
        build_report_with_elements(&[], &custom_elements).expect("custom empty report builds");

    let codex = find_adapter(&custom_report, "codex");
    assert!(codex.summary.missing.contains(&MissingElement {
        id: "state.turn_starts".to_owned(),
        outcome: MissingOutcome::Unsupported,
    }));
    assert!(codex.summary.missing.contains(&MissingElement {
        id: "state.turn_ends".to_owned(),
        outcome: MissingOutcome::Untested,
    }));
    assert_eq!(codex.summary.progress.state.applicable, 3);

    let claude = find_adapter(&custom_report, "claude");
    assert!(claude.summary.missing.contains(&MissingElement {
        id: "state.turn_starts".to_owned(),
        outcome: MissingOutcome::Untested,
    }));

    let muse = find_adapter(&custom_report, "muse");
    assert!(muse.summary.missing.contains(&MissingElement {
        id: "state.turn_ends".to_owned(),
        outcome: MissingOutcome::Unsupported,
    }));

    let antigravity_custom = find_adapter(&custom_report, "antigravity");
    assert_eq!(antigravity_custom.summary.progress.state.applicable, 2);
}

struct WitnessFixtureCase {
    adapter: &'static str,
    version: &'static str,
    scenario: &'static str,
    expected_observed: &'static [&'static str],
    steps: Value,
}

fn state_witness_fixture_cases() -> Vec<WitnessFixtureCase> {
    let claude_hook = |offset_ms: u32, event: &str, payload: Value| {
        json!({
            "kind": "input",
            "offset_ms": offset_ms,
            "channel": { "type": "hook", "event": event, "payload": payload }
        })
    };
    let claude_statusline = |offset_ms: u32, payload: Value| {
        json!({
            "kind": "input",
            "offset_ms": offset_ms,
            "channel": { "type": "statusline", "payload": payload }
        })
    };

    vec![
        // S1: Status(Idle) + RowId
        WitnessFixtureCase {
            adapter: "claude",
            version: "2.1.300",
            scenario: "session_startup",
            expected_observed: &["state.card_before_first_prompt"],
            steps: json!([
                claude_hook(0, "SessionStart", json!({
                    "session_id": "00000000-0000-4000-8000-000000001001",
                    "cwd": "/workspace/sample",
                    "hook_event_name": "SessionStart",
                    "source": "startup"
                })),
                {
                    "kind": "checkpoint",
                    "status": "idle",
                    "row_id": "00000000-0000-4000-8000-000000001001"
                }
            ]),
        },
        // S4: Status(Idle) + RowId + PaneId
        WitnessFixtureCase {
            adapter: "claude",
            version: "2.1.300",
            scenario: "resume_session",
            expected_observed: &["state.resumed_session_attaches"],
            steps: json!([
                claude_hook(0, "SessionStart", json!({
                    "session_id": "00000000-0000-4000-8000-000000001002",
                    "cwd": "/workspace/sample",
                    "hook_event_name": "SessionStart",
                    "source": "startup"
                })),
                claude_hook(1000, "SessionEnd", json!({
                    "session_id": "00000000-0000-4000-8000-000000001002",
                    "cwd": "/workspace/sample",
                    "hook_event_name": "SessionEnd"
                })),
                claude_hook(2000, "SessionStart", json!({
                    "session_id": "00000000-0000-4000-8000-000000001002",
                    "cwd": "/workspace/sample",
                    "hook_event_name": "SessionStart",
                    "source": "resume"
                })),
                {
                    "kind": "checkpoint",
                    "status": "idle",
                    "row_id": "00000000-0000-4000-8000-000000001002",
                    "pane_id": "tmux:%1"
                }
            ]),
        },
        // S7 + S8: FirstPrompt + Prompt + ActivityDescription
        WitnessFixtureCase {
            adapter: "claude",
            version: "2.1.300",
            scenario: "turn_starts",
            expected_observed: &["state.turn_starts", "state.prompt_shown"],
            steps: json!([
                claude_hook(0, "UserPromptSubmit", json!({
                    "session_id": "00000000-0000-4000-8000-000000001003",
                    "cwd": "/workspace/sample",
                    "hook_event_name": "UserPromptSubmit",
                    "prompt": "Explain the collector pipeline."
                })),
                {
                    "kind": "checkpoint",
                    "status": "running",
                    "first_prompt": "Explain the collector pipeline.",
                    "prompt": "Explain the collector pipeline.",
                    "activity_description": "Explain the collector pipeline."
                }
            ]),
        },
        // S11: StatusIn([Failed, Paused]) + TurnErrorLabel via hook turn_error merge (StopFailure)
        WitnessFixtureCase {
            adapter: "claude",
            version: "2.1.300",
            scenario: "turn_error",
            expected_observed: &["state.turn_error_label"],
            steps: json!([
                claude_hook(0, "UserPromptSubmit", json!({
                    "session_id": "00000000-0000-4000-8000-000000001004",
                    "cwd": "/workspace/sample",
                    "hook_event_name": "UserPromptSubmit",
                    "prompt": "Run the check."
                })),
                claude_hook(1000, "StopFailure", json!({
                    "session_id": "00000000-0000-4000-8000-000000001004",
                    "cwd": "/workspace/sample",
                    "hook_event_name": "StopFailure",
                    "error": "api_error",
                    "last_assistant_message": "API Error: Bad Request"
                })),
                {
                    "kind": "checkpoint",
                    "status": "failed",
                    "turn_error_label": "API Error: Bad Request"
                }
            ]),
        },
        // S50: Status(Paused) + TurnErrorLabel via Antigravity Stop.error quota merge
        WitnessFixtureCase {
            adapter: "antigravity",
            version: "1.5.25",
            scenario: "usage_limit_pause",
            expected_observed: &["state.usage_limit_pauses"],
            steps: json!([
                {
                    "kind": "input",
                    "offset_ms": 0,
                    "channel": {
                        "type": "hook",
                        "event": "PreInvocation",
                        "payload": {
                            "conversationId": "00000000-0000-4000-8000-000000001005",
                            "workspacePaths": ["/workspace/sample"],
                            "modelName": "gemini-4-neon-high",
                            "lastUserInput": "Run the check.",
                            "hookEventName": "PreInvocation",
                            "cwd": "/workspace/sample",
                            "invocationNum": 0,
                            "initialNumSteps": 1
                        }
                    }
                },
                {
                    "kind": "input",
                    "offset_ms": 1500,
                    "channel": {
                        "type": "hook",
                        "event": "Stop",
                        "payload": {
                            "conversationId": "00000000-0000-4000-8000-000000001005",
                            "workspacePaths": ["/workspace/sample"],
                            "modelName": "gemini-4-neon-high",
                            "lastUserInput": "Run the check.",
                            "hookEventName": "Stop",
                            "cwd": "/workspace/sample",
                            "terminationReason": "ERROR",
                            "error": "generating and executing: transport error (ResourceExhausted, HTTP 429): Individual quota reached. Please upgrade your subscription to increase your limits. Resets in 1h26m55s.",
                            "fullyIdle": true,
                            "continuationActive": false
                        }
                    }
                },
                {
                    "kind": "checkpoint",
                    "status": "paused",
                    "turn_error_label": "Individual quota reached. Please upgrade your subscription to increase your limits."
                }
            ]),
        },
        // S18 + S20 + S62 + S63: Claude plain PreToolUse is dropped by the store writer (so
        // last_activity stays at 0); PostToolUse advances activity, ToolCalls, and
        // Phase(Reasoning/Acting).
        WitnessFixtureCase {
            adapter: "claude",
            version: "2.1.300",
            scenario: "tool_progress",
            expected_observed: &[
                "state.tool_call_counted",
                "state.tool_effect_phase",
                "state.editing_phase",
                "state.non_edit_progress",
            ],
            steps: json!([
                claude_hook(0, "UserPromptSubmit", json!({
                    "session_id": "00000000-0000-4000-8000-000000001006",
                    "cwd": "/workspace/sample",
                    "hook_event_name": "UserPromptSubmit",
                    "prompt": "Read then edit README."
                })),
                claude_hook(500, "PreToolUse", json!({
                    "session_id": "00000000-0000-4000-8000-000000001006",
                    "cwd": "/workspace/sample",
                    "hook_event_name": "PreToolUse",
                    "tool_name": "Read",
                    "tool_input": { "file_path": "/workspace/sample/README.md" }
                })),
                {
                    "kind": "checkpoint",
                    "status": "running",
                    "phase": "reasoning",
                    "last_activity_offset_ms": 0
                },
                claude_hook(1000, "PostToolUse", json!({
                    "session_id": "00000000-0000-4000-8000-000000001006",
                    "cwd": "/workspace/sample",
                    "hook_event_name": "PostToolUse",
                    "tool_name": "Read",
                    "tool_input": { "file_path": "/workspace/sample/README.md" }
                })),
                {
                    "kind": "checkpoint",
                    "status": "running",
                    "phase": "reasoning",
                    "last_activity_offset_ms": 1000,
                    "tool_calls": { "Read": 1 }
                },
                claude_hook(2000, "PostToolUse", json!({
                    "session_id": "00000000-0000-4000-8000-000000001006",
                    "cwd": "/workspace/sample",
                    "hook_event_name": "PostToolUse",
                    "tool_name": "Edit",
                    "tool_input": { "file_path": "/workspace/sample/README.md" }
                })),
                {
                    "kind": "checkpoint",
                    "status": "running",
                    "phase": "acting",
                    "tool_calls": { "Edit": 1, "Read": 1 }
                }
            ]),
        },
        // S17: DeepSeek tool_start carries .progress(), moving last_activity before tool_end even
        // while the store writer drops plain observed ToolUsed.
        WitnessFixtureCase {
            adapter: "deepseek",
            version: "0.2.2",
            scenario: "pre_tool_progress",
            expected_observed: &["state.pre_tool_activity"],
            steps: json!([
                {
                    "kind": "input",
                    "offset_ms": 0,
                    "channel": {
                        "type": "hook",
                        "event": "turn_start",
                        "payload": {
                            "session_id": "deepseek-1006",
                            "cwd": "/workspace/sample",
                            "turn": 1,
                            "prompt": "Read README."
                        }
                    }
                },
                {
                    "kind": "input",
                    "offset_ms": 500,
                    "channel": {
                        "type": "hook",
                        "event": "tool_start",
                        "payload": {
                            "session_id": "deepseek-1006",
                            "cwd": "/workspace/sample",
                            "tool_name": "read_file",
                            "call_id": "call-1"
                        }
                    }
                },
                {
                    "kind": "checkpoint",
                    "status": "running",
                    "phase": "reasoning",
                    "last_activity_offset_ms": 500
                }
            ]),
        },
        // S19: ToolRepeat via agent_activity join
        WitnessFixtureCase {
            adapter: "claude",
            version: "2.1.300",
            scenario: "tool_loop",
            expected_observed: &["state.tool_loop_warning"],
            steps: json!([
                claude_hook(0, "UserPromptSubmit", json!({
                    "session_id": "00000000-0000-4000-8000-000000001007",
                    "cwd": "/workspace/sample",
                    "hook_event_name": "UserPromptSubmit",
                    "prompt": "Repeat a read."
                })),
                claude_hook(500, "PostToolUse", json!({
                    "session_id": "00000000-0000-4000-8000-000000001007",
                    "cwd": "/workspace/sample",
                    "hook_event_name": "PostToolUse",
                    "tool_name": "Read",
                    "tool_input": { "file_path": "/workspace/sample/README.md" }
                })),
                claude_hook(1000, "PostToolUse", json!({
                    "session_id": "00000000-0000-4000-8000-000000001007",
                    "cwd": "/workspace/sample",
                    "hook_event_name": "PostToolUse",
                    "tool_name": "Read",
                    "tool_input": { "file_path": "/workspace/sample/README.md" }
                })),
                {
                    "kind": "checkpoint",
                    "tool_repeat": { "tool": "Read", "count": 2 }
                }
            ]),
        },
        // S25 + S26 + S66: Compacting(true/false) + CompactionCount + Status(Idle)
        WitnessFixtureCase {
            adapter: "claude",
            version: "2.1.300",
            scenario: "manual_compact",
            expected_observed: &[
                "state.manual_compact_starts",
                "state.compaction_finishes",
                "state.manual_compact_releases",
            ],
            steps: json!([
                claude_hook(0, "UserPromptSubmit", json!({
                    "session_id": "00000000-0000-4000-8000-000000001008",
                    "cwd": "/workspace/sample",
                    "hook_event_name": "UserPromptSubmit",
                    "prompt": "Compact this session."
                })),
                claude_hook(500, "PreCompact", json!({
                    "session_id": "00000000-0000-4000-8000-000000001008",
                    "cwd": "/workspace/sample",
                    "hook_event_name": "PreCompact",
                    "trigger": "manual"
                })),
                {
                    "kind": "checkpoint",
                    "compacting": true
                },
                claude_hook(1500, "PostCompact", json!({
                    "session_id": "00000000-0000-4000-8000-000000001008",
                    "cwd": "/workspace/sample",
                    "hook_event_name": "PostCompact",
                    "trigger": "manual"
                })),
                {
                    "kind": "checkpoint",
                    "status": "idle",
                    "compacting": false,
                    "compaction_count": 1
                }
            ]),
        },
        // S29: CardPresent(true/false) via RuntimeProjection::runtime_from_refs
        WitnessFixtureCase {
            adapter: "claude",
            version: "2.1.300",
            scenario: "clean_exit",
            expected_observed: &["state.clean_session_exit"],
            steps: json!([
                claude_hook(0, "SessionStart", json!({
                    "session_id": "00000000-0000-4000-8000-000000001009",
                    "cwd": "/workspace/sample",
                    "hook_event_name": "SessionStart",
                    "source": "startup"
                })),
                {
                    "kind": "checkpoint",
                    "card_present": true,
                    "agent_row_count": 1
                },
                claude_hook(1000, "SessionEnd", json!({
                    "session_id": "00000000-0000-4000-8000-000000001009",
                    "cwd": "/workspace/sample",
                    "hook_event_name": "SessionEnd"
                })),
                {
                    "kind": "checkpoint",
                    "card_present": false,
                    "agent_row_count": 0
                }
            ]),
        },
        // S36: RowId + AgentRowCount(1) after /clear via synthetic pane row + reap_stale_sessions
        WitnessFixtureCase {
            adapter: "claude",
            version: "2.1.300",
            scenario: "fresh_clear",
            expected_observed: &["state.follows_fresh_clear"],
            steps: json!([
                claude_hook(0, "SessionStart", json!({
                    "session_id": "00000000-0000-4000-8000-000000001010",
                    "cwd": "/workspace/sample",
                    "hook_event_name": "SessionStart",
                    "source": "startup"
                })),
                {
                    "kind": "checkpoint",
                    "row_id": "00000000-0000-4000-8000-000000001010",
                    "agent_row_count": 1
                },
                claude_hook(1000, "SessionStart", json!({
                    "session_id": "00000000-0000-4000-8000-000000001011",
                    "cwd": "/workspace/sample",
                    "hook_event_name": "SessionStart",
                    "source": "clear"
                })),
                {
                    "kind": "checkpoint",
                    "row_id": "00000000-0000-4000-8000-000000001011",
                    "agent_row_count": 1
                }
            ]),
        },
        // S39: RowId + RegisteredAtOffsetMs across Codex compact rotation
        WitnessFixtureCase {
            adapter: "codex",
            version: "0.163.0",
            scenario: "compact_rotation",
            expected_observed: &["state.follows_compact_rotation"],
            steps: json!([
                {
                    "kind": "input",
                    "offset_ms": 0,
                    "channel": {
                        "type": "hook",
                        "event": "SessionStart",
                        "payload": {
                            "session_id": "019a0000-0000-7000-8000-000000001012",
                            "cwd": "/workspace/sample",
                            "hook_event_name": "SessionStart",
                            "source": "startup"
                        }
                    }
                },
                {
                    "kind": "input",
                    "offset_ms": 5000,
                    "channel": {
                        "type": "session_file",
                        "path": "sessions/2026/10/09/rollout-2026-10-09T12-00-05-019a0000-0000-7000-8000-000000001013.jsonl",
                        "rows": [{
                            "timestamp": "2026-10-09T12:00:05.000Z",
                            "ordinal": 0,
                            "type": "session_meta",
                            "payload": {
                                "id": "019a0000-0000-7000-8000-000000001013",
                                "forked_from_id": "019a0000-0000-7000-8000-000000001012",
                                "cwd": "/workspace/sample"
                            }
                        }]
                    }
                },
                {
                    "kind": "input",
                    "offset_ms": 5000,
                    "channel": {
                        "type": "hook",
                        "event": "SessionStart",
                        "payload": {
                            "session_id": "019a0000-0000-7000-8000-000000001013",
                            "transcript_path": "{{provider_home}}/sessions/2026/10/09/rollout-2026-10-09T12-00-05-019a0000-0000-7000-8000-000000001013.jsonl",
                            "cwd": "/workspace/sample",
                            "hook_event_name": "SessionStart",
                            "source": "compact"
                        }
                    }
                },
                {
                    "kind": "checkpoint",
                    "row_id": "019a0000-0000-7000-8000-000000001013",
                    "registered_at_offset_ms": 0
                }
            ]),
        },
        // S41: Model live switch
        WitnessFixtureCase {
            adapter: "claude",
            version: "2.1.300",
            scenario: "model_switch",
            expected_observed: &["state.model_live_switches"],
            steps: json!([
                claude_hook(0, "SessionStart", json!({
                    "session_id": "00000000-0000-4000-8000-000000001014",
                    "cwd": "/workspace/sample",
                    "hook_event_name": "SessionStart",
                    "source": "startup"
                })),
                claude_statusline(500, json!({
                    "session_id": "00000000-0000-4000-8000-000000001014",
                    "cwd": "/workspace/sample",
                    "model": { "id": "claude-sonnet-4-6", "display_name": "Sonnet" }
                })),
                {
                    "kind": "checkpoint",
                    "model": "claude-sonnet-4-6"
                },
                claude_statusline(1000, json!({
                    "session_id": "00000000-0000-4000-8000-000000001014",
                    "cwd": "/workspace/sample",
                    "model": { "id": "claude-opus-4-8", "display_name": "Opus" }
                })),
                {
                    "kind": "checkpoint",
                    "model": "claude-opus-4-8"
                }
            ]),
        },
        // S10 + S42: Effort
        WitnessFixtureCase {
            adapter: "claude",
            version: "2.1.300",
            scenario: "turn_ends",
            expected_observed: &["state.turn_ends", "state.reasoning_effort"],
            steps: json!([
                claude_hook(0, "UserPromptSubmit", json!({
                    "session_id": "00000000-0000-4000-8000-000000001015",
                    "cwd": "/workspace/sample",
                    "hook_event_name": "UserPromptSubmit",
                    "prompt": "Summarize layout."
                })),
                claude_statusline(500, json!({
                    "session_id": "00000000-0000-4000-8000-000000001015",
                    "cwd": "/workspace/sample",
                    "effort": { "level": "high" }
                })),
                claude_hook(1000, "Stop", json!({
                    "session_id": "00000000-0000-4000-8000-000000001015",
                    "cwd": "/workspace/sample",
                    "hook_event_name": "Stop",
                    "stop_hook_active": false,
                    "last_assistant_message": "Done."
                })),
                {
                    "kind": "checkpoint",
                    "status": "success",
                    "effort": "high"
                }
            ]),
        },
        // S43: ThinkingEnabled(true)
        WitnessFixtureCase {
            adapter: "claude",
            version: "2.1.300",
            scenario: "thinking_mode",
            expected_observed: &["state.thinking_label"],
            steps: json!([
                claude_hook(0, "SessionStart", json!({
                    "session_id": "00000000-0000-4000-8000-000000001016",
                    "cwd": "/workspace/sample",
                    "hook_event_name": "SessionStart",
                    "source": "startup"
                })),
                claude_statusline(500, json!({
                    "session_id": "00000000-0000-4000-8000-000000001016",
                    "cwd": "/workspace/sample",
                    "thinking": { "enabled": true }
                })),
                {
                    "kind": "checkpoint",
                    "thinking_enabled": true
                }
            ]),
        },
        // S44: Fast(true) + Fast(false)
        WitnessFixtureCase {
            adapter: "claude",
            version: "2.1.300",
            scenario: "fast_mode_toggle",
            expected_observed: &["state.fast_mode_live"],
            steps: json!([
                claude_hook(0, "SessionStart", json!({
                    "session_id": "00000000-0000-4000-8000-000000001017",
                    "cwd": "/workspace/sample",
                    "hook_event_name": "SessionStart",
                    "source": "startup"
                })),
                claude_statusline(500, json!({
                    "session_id": "00000000-0000-4000-8000-000000001017",
                    "cwd": "/workspace/sample",
                    "fast_mode": true
                })),
                {
                    "kind": "checkpoint",
                    "fast": true
                },
                claude_statusline(1000, json!({
                    "session_id": "00000000-0000-4000-8000-000000001017",
                    "cwd": "/workspace/sample",
                    "fast_mode": false
                })),
                {
                    "kind": "checkpoint",
                    "fast": false
                }
            ]),
        },
        // S47: ActivityDescription from session_name
        WitnessFixtureCase {
            adapter: "claude",
            version: "2.1.300",
            scenario: "session_title",
            expected_observed: &["state.session_title_description"],
            steps: json!([
                claude_hook(0, "UserPromptSubmit", json!({
                    "session_id": "00000000-0000-4000-8000-000000001018",
                    "cwd": "/workspace/sample",
                    "hook_event_name": "UserPromptSubmit",
                    "prompt": "Refactor the store."
                })),
                claude_statusline(500, json!({
                    "session_id": "00000000-0000-4000-8000-000000001018",
                    "cwd": "/workspace/sample",
                    "session_name": "store-refactor"
                })),
                {
                    "kind": "checkpoint",
                    "activity_description": "store-refactor"
                }
            ]),
        },
        // S35: Checkpoint offset_ms past default 60s window -> Waiting + TurnErrorLabel
        WitnessFixtureCase {
            adapter: "claude",
            version: "2.1.300",
            scenario: "no_request_alert",
            expected_observed: &["state.no_request_alert"],
            steps: json!([
                claude_hook(0, "UserPromptSubmit", json!({
                    "session_id": "00000000-0000-4000-8000-000000001019",
                    "cwd": "/workspace/sample",
                    "hook_event_name": "UserPromptSubmit",
                    "prompt": "Wait with no API request."
                })),
                claude_statusline(1000, json!({
                    "session_id": "00000000-0000-4000-8000-000000001019",
                    "cwd": "/workspace/sample",
                    "version": "2.1.300"
                })),
                {
                    "kind": "checkpoint",
                    "offset_ms": 61000,
                    "status": "waiting",
                    "turn_error_label": "sent no request to the model 1m after the prompt; look at its pane"
                }
            ]),
        },
        // S70: SideConversation leaves synthetic pane card untouched
        WitnessFixtureCase {
            adapter: "codex",
            version: "0.163.0",
            scenario: "side_question",
            expected_observed: &["state.side_question_isolated"],
            steps: json!([
                {
                    "kind": "input",
                    "offset_ms": 0,
                    "channel": {
                        "type": "hook",
                        "event": "UserPromptSubmit",
                        "payload": {
                            "session_id": "019a0000-0000-7000-8000-000000001020",
                            "turn_id": "turn-main",
                            "transcript_path": null,
                            "cwd": "/workspace/sample",
                            "hook_event_name": "UserPromptSubmit",
                            "model": "gpt-5.5-codex",
                            "permission_mode": "default",
                            "prompt": "Main task prompt."
                        }
                    }
                },
                {
                    "kind": "input",
                    "offset_ms": 1000,
                    "channel": {
                        "type": "hook",
                        "event": "SessionStart",
                        "payload": {
                            "session_id": "019a0000-0000-7000-8000-000000001021",
                            "transcript_path": null,
                            "cwd": "/workspace/sample",
                            "hook_event_name": "SessionStart",
                            "source": "fork"
                        }
                    }
                },
                {
                    "kind": "input",
                    "offset_ms": 1500,
                    "channel": {
                        "type": "hook",
                        "event": "UserPromptSubmit",
                        "payload": {
                            "session_id": "019a0000-0000-7000-8000-000000001021",
                            "turn_id": "turn-side",
                            "transcript_path": null,
                            "cwd": "/workspace/sample",
                            "hook_event_name": "UserPromptSubmit",
                            "model": "gpt-5.5-codex",
                            "permission_mode": "default",
                            "prompt": "Quick side question."
                        }
                    }
                },
                {
                    "kind": "checkpoint",
                    "status": "running",
                    "row_id": "019a0000-0000-7000-8000-000000001020",
                    "prompt": "Main task prompt.",
                    "agent_row_count": 1
                }
            ]),
        },
    ]
}

#[test]
fn state_witness_kinds_observe_through_fixture_replay() {
    let dir = TempDir::new().unwrap();
    let cases = state_witness_fixture_cases();
    for case in &cases {
        write_fixture_sample(
            dir.path(),
            case.adapter,
            case.version,
            case.scenario,
            case.steps.clone(),
        );
    }

    let loaded = corpus_from(dir.path()).expect("witness fixture corpus loads");
    let report = build_report(&loaded).expect("witness fixture corpus replays");

    for case in &cases {
        let version = find_adapter(&report, case.adapter)
            .versions
            .iter()
            .find(|entry| entry.version == case.version)
            .unwrap_or_else(|| panic!("missing version {} {}", case.adapter, case.version));
        let scenario = version
            .scenarios
            .iter()
            .find(|entry| entry.scenario == case.scenario)
            .unwrap_or_else(|| panic!("missing scenario {}", case.scenario));
        assert!(
            scenario.unmet.is_empty(),
            "fixture `{} {} {}` had unmet checkpoints: {:#?}",
            case.adapter,
            case.version,
            case.scenario,
            scenario.unmet
        );
        for &element_id in case.expected_observed {
            assert!(
                matches!(
                    find_outcome(&report, case.adapter, case.version, element_id),
                    ElementOutcome::Observed { scenario, .. } if *scenario == case.scenario
                ),
                "expected `{element_id}` to be observed via `{}` on {} {}, got {:?}",
                case.scenario,
                case.adapter,
                case.version,
                find_outcome(&report, case.adapter, case.version, element_id)
            );
        }
    }
}

#[test]
fn wrong_witness_checkpoint_value_leaves_element_untested_with_unmet_record() {
    let dir = TempDir::new().unwrap();
    write_fixture_sample(
        dir.path(),
        "claude",
        "2.1.300",
        "model_switch",
        json!([
            {
                "kind": "input",
                "offset_ms": 0,
                "channel": {
                    "type": "hook",
                    "event": "SessionStart",
                    "payload": {
                        "session_id": "00000000-0000-4000-8000-000000001099",
                        "cwd": "/workspace/sample",
                        "hook_event_name": "SessionStart",
                        "source": "startup"
                    }
                }
            },
            {
                "kind": "input",
                "offset_ms": 500,
                "channel": {
                    "type": "statusline",
                    "payload": {
                        "session_id": "00000000-0000-4000-8000-000000001099",
                        "cwd": "/workspace/sample",
                        "model": { "id": "claude-sonnet-4-6", "display_name": "Sonnet" }
                    }
                }
            },
            {
                "kind": "checkpoint",
                "model": "claude-opus-4-8"
            }
        ]),
    );

    let loaded = corpus_from(dir.path()).expect("negative fixture loads");
    let report = build_report(&loaded).expect("negative fixture replays");
    let scenario = find_adapter(&report, "claude")
        .versions
        .iter()
        .find(|entry| entry.version == "2.1.300")
        .unwrap()
        .scenarios
        .iter()
        .find(|entry| entry.scenario == "model_switch")
        .unwrap();
    assert_eq!(scenario.unmet.len(), 1);
    assert_eq!(scenario.unmet[0].checkpoint, 0);
    assert_eq!(
        scenario.unmet[0].expected.model.as_deref(),
        Some("claude-opus-4-8")
    );
    assert_eq!(
        scenario.unmet[0].projected.model.as_deref(),
        Some("claude-sonnet-4-6")
    );
    assert_eq!(
        *find_outcome(&report, "claude", "2.1.300", "state.model_live_switches"),
        ElementOutcome::Untested
    );
}

#[test]
fn with_scenario_empty_witnesses_never_observes_even_when_sample_replays_cleanly() {
    let dir = TempDir::new().unwrap();
    write_fixture_sample(
        dir.path(),
        "claude",
        "2.1.300",
        "turn_starts",
        claude_turn_starts_steps("00000000-0000-4000-8000-000000001098"),
    );
    let loaded = corpus_from(dir.path()).expect("with_scenario fixture loads");
    let elements = [ObservationElement::new(
        "live_figures.pending_witness",
        "T99",
        Area::LiveFigures,
        "Element wired with_scenario awaits later witness kinds.",
    )
    .with_scenario("turn_starts")];
    let report =
        build_report_with_elements(&loaded, &elements).expect("with_scenario report builds");
    let scenario = find_adapter(&report, "claude")
        .versions
        .iter()
        .find(|entry| entry.version == "2.1.300")
        .unwrap()
        .scenarios
        .iter()
        .find(|entry| entry.scenario == "turn_starts")
        .unwrap();
    assert!(scenario.unmet.is_empty());
    assert_eq!(
        *find_outcome(&report, "claude", "2.1.300", "live_figures.pending_witness"),
        ElementOutcome::Untested
    );
}

#[test]
fn offset_witnesses_are_stable_under_clock_shift() {
    let cases: Vec<_> = state_witness_fixture_cases()
        .into_iter()
        .filter(|case| {
            matches!(
                case.scenario,
                "pre_tool_progress"
                    | "tool_progress"
                    | "compact_rotation"
                    | "no_request_alert"
                    | "usage_limit_pause"
            )
        })
        .collect();
    assert_eq!(cases.len(), 5);

    let render_for_year = |year: u16| {
        let dir = TempDir::new().unwrap();
        let new_date = format!("{year:04}-10-09");
        let new_slash = format!("{year:04}/10/09");
        for case in &cases {
            let mut steps = case.steps.clone();
            shift_json_date_strings(
                &mut steps,
                "2026-10-09",
                &new_date,
                "2026/10/09",
                &new_slash,
            );
            let path = dir
                .path()
                .join(case.adapter)
                .join(case.version)
                .join(format!("{}.json", case.scenario));
            fs::create_dir_all(path.parent().unwrap()).unwrap();
            let doc = json!({
                "adapter": case.adapter,
                "version": case.version,
                "scenario": case.scenario,
                "provenance": "synthetic",
                "citation": "synthetic clock-shift test fixture",
                "clock_epoch": format!("{new_date}T12:00:00Z"),
                "workspace": "/workspace/sample",
                "steps": steps,
            });
            fs::write(&path, serde_json::to_string_pretty(&doc).unwrap()).unwrap();
        }
        let loaded = corpus_from(dir.path()).expect("clock-shifted fixture corpus loads");
        build_report(&loaded).expect("clock-shifted fixture corpus replays")
    };

    let baseline = render_for_year(2026);
    for year in [2016u16, 2036u16] {
        assert_eq!(
            render_for_year(year),
            baseline,
            "offset-based witnesses must replay identically when shifted to {year}"
        );
    }
}

#[test]
fn offsetless_checkpoint_after_timed_checkpoint_uses_preceding_step_time() {
    let dir = TempDir::new().unwrap();
    write_fixture_sample(
        dir.path(),
        "claude",
        "2.1.300",
        "no_request_alert",
        json!([
            {
                "kind": "input",
                "offset_ms": 0,
                "channel": {
                    "type": "hook",
                    "event": "UserPromptSubmit",
                    "payload": {
                        "session_id": "00000000-0000-4000-8000-000000001097",
                        "cwd": "/workspace/sample",
                        "hook_event_name": "UserPromptSubmit",
                        "prompt": "Wait with no API request."
                    }
                }
            },
            {
                "kind": "input",
                "offset_ms": 1000,
                "channel": {
                    "type": "statusline",
                    "payload": {
                        "session_id": "00000000-0000-4000-8000-000000001097",
                        "cwd": "/workspace/sample",
                        "version": "2.1.300"
                    }
                }
            },
            {
                "kind": "checkpoint",
                "offset_ms": 61000,
                "status": "waiting",
                "turn_error_label": "sent no request to the model 1m after the prompt; look at its pane"
            },
            {
                "kind": "checkpoint",
                "status": "waiting",
                "turn_error_label": "sent no request to the model 1m after the prompt; look at its pane"
            }
        ]),
    );

    let loaded = corpus_from(dir.path()).expect("offset-less checkpoint fixture loads");
    let report = build_report(&loaded).expect("offset-less checkpoint fixture replays");
    let scenario = find_adapter(&report, "claude")
        .versions
        .iter()
        .find(|entry| entry.version == "2.1.300")
        .unwrap()
        .scenarios
        .iter()
        .find(|entry| entry.scenario == "no_request_alert")
        .unwrap();
    assert!(
        scenario.unmet.is_empty(),
        "offset-less checkpoint after timed checkpoint must stay at 61000ms: {:#?}",
        scenario.unmet
    );
}

#[test]
fn hook_turn_error_clock_normalization_shifts_refill_at_by_same_delta() {
    let antigravity = definition_by_kind("antigravity").expect("antigravity adapter present");
    let payload = json!({
        "conversationId": "00000000-0000-4000-8000-000000001096",
        "workspacePaths": ["/workspace/sample"],
        "modelName": "gemini-4-neon-high",
        "lastUserInput": "Run the check.",
        "hookEventName": "Stop",
        "cwd": "/workspace/sample",
        "terminationReason": "ERROR",
        "error": "generating and executing: transport error (ResourceExhausted, HTTP 429): Individual quota reached. Please upgrade your subscription to increase your limits. Resets in 1h26m55s.",
        "fullyIdle": true,
        "continuationActive": false
    });
    let wall_before = jiff::Timestamp::now();
    let decoded = antigravity
        .decode_hook("Stop", &payload, &BTreeMap::new())
        .expect("antigravity Stop quota payload decodes");
    let wall_after = jiff::Timestamp::now();
    let mut marker = decoded
        .turn_error()
        .expect("quota Stop decodes turn_error")
        .clone();
    let expected_refill_span = jiff::SignedDuration::from_secs(3600 + 26 * 60 + 55);
    let step_time: jiff::Timestamp = "2026-10-09T12:00:01.5Z".parse().unwrap();

    normalize_hook_turn_error(&mut marker, wall_before, wall_after, step_time);

    assert_eq!(marker.at, step_time);
    assert_eq!(
        marker.refill_at,
        Some(step_time.checked_add(expected_refill_span).unwrap())
    );

    // Payload-sourced timestamps outside [wall_before, wall_after] stay untouched.
    let mut payload_marker = marker.clone();
    let unrelated_step: jiff::Timestamp = "2030-01-01T00:00:00Z".parse().unwrap();
    normalize_hook_turn_error(&mut payload_marker, wall_before, wall_after, unrelated_step);
    assert_eq!(payload_marker.at, marker.at);
    assert_eq!(payload_marker.refill_at, marker.refill_at);
}

#[test]
fn claude_pre_tool_progress_without_activity_advance_leaves_s17_untested() {
    let dir = TempDir::new().unwrap();
    write_fixture_sample(
        dir.path(),
        "claude",
        "2.1.300",
        "pre_tool_progress",
        json!([
            {
                "kind": "input",
                "offset_ms": 0,
                "channel": {
                    "type": "hook",
                    "event": "UserPromptSubmit",
                    "payload": {
                        "session_id": "00000000-0000-4000-8000-000000001095",
                        "cwd": "/workspace/sample",
                        "hook_event_name": "UserPromptSubmit",
                        "prompt": "Read README."
                    }
                }
            },
            {
                "kind": "input",
                "offset_ms": 500,
                "channel": {
                    "type": "hook",
                    "event": "PreToolUse",
                    "payload": {
                        "session_id": "00000000-0000-4000-8000-000000001095",
                        "cwd": "/workspace/sample",
                        "hook_event_name": "PreToolUse",
                        "tool_name": "Read",
                        "tool_input": { "file_path": "/workspace/sample/README.md" }
                    }
                }
            },
            {
                "kind": "checkpoint",
                "status": "running",
                "phase": "reasoning",
                "last_activity_offset_ms": 0
            }
        ]),
    );
    // Pairing with a full `tool_progress` sample at the same version proves S63 still observes
    // from `PostToolUse` while S17 stays untested.
    let tool_progress = state_witness_fixture_cases()
        .into_iter()
        .find(|case| case.adapter == "claude" && case.scenario == "tool_progress")
        .expect("claude tool_progress fixture present");
    write_fixture_sample(
        dir.path(),
        tool_progress.adapter,
        tool_progress.version,
        tool_progress.scenario,
        tool_progress.steps,
    );
    // A single-input `pre_tool_progress` capture has fewer than two inputs before the checkpoint,
    // so `LastActivityOffsetMs` must not match even when `last_activity_offset_ms` is nonzero.
    write_fixture_sample(
        dir.path(),
        "deepseek",
        "0.2.2",
        "pre_tool_progress",
        json!([
            {
                "kind": "input",
                "offset_ms": 500,
                "channel": {
                    "type": "hook",
                    "event": "turn_start",
                    "payload": {
                        "session_id": "deepseek-1095",
                        "cwd": "/workspace/sample",
                        "turn": 1,
                        "prompt": "Read README."
                    }
                }
            },
            {
                "kind": "checkpoint",
                "status": "running",
                "last_activity_offset_ms": 500
            }
        ]),
    );

    let loaded = corpus_from(dir.path()).expect("pre_tool_progress negative corpus loads");
    let report = build_report(&loaded).expect("pre_tool_progress negative corpus replays");

    let claude_version = find_adapter(&report, "claude")
        .versions
        .iter()
        .find(|entry| entry.version == "2.1.300")
        .expect("claude 2.1.300 present");
    for scenario in &claude_version.scenarios {
        assert!(
            scenario.unmet.is_empty(),
            "claude `{}` had unmet checkpoints: {:#?}",
            scenario.scenario,
            scenario.unmet
        );
    }
    assert_eq!(
        *find_outcome(&report, "claude", "2.1.300", "state.pre_tool_activity"),
        ElementOutcome::Untested,
        "Claude plain PreToolUse leaves last_activity at prompt time so S17 must stay untested"
    );
    assert!(
        matches!(
            find_outcome(&report, "claude", "2.1.300", "state.non_edit_progress"),
            ElementOutcome::Observed {
                scenario: "tool_progress",
                ..
            }
        ),
        "S63 must still observe from Claude PostToolUse in tool_progress"
    );

    let deepseek_pre_tool = find_adapter(&report, "deepseek")
        .versions
        .iter()
        .find(|entry| entry.version == "0.2.2")
        .expect("deepseek 0.2.2 present")
        .scenarios
        .iter()
        .find(|entry| entry.scenario == "pre_tool_progress")
        .expect("deepseek pre_tool_progress present");
    assert!(
        deepseek_pre_tool.unmet.is_empty(),
        "single-input deepseek fixture had unmet checkpoints: {:#?}",
        deepseek_pre_tool.unmet
    );
    assert_eq!(
        *find_outcome(&report, "deepseek", "0.2.2", "state.pre_tool_activity"),
        ElementOutcome::Untested,
        "LastActivityOffsetMs must not match with fewer than two inputs before the checkpoint"
    );
}

fn live_figures_witness_fixture_cases() -> Vec<WitnessFixtureCase> {
    let claude_hook = |offset_ms: u32, event: &str, payload: serde_json::Value| {
        json!({
            "kind": "input",
            "offset_ms": offset_ms,
            "channel": {
                "type": "hook",
                "event": event,
                "payload": payload,
            }
        })
    };
    let claude_statusline = |offset_ms: u32, payload: serde_json::Value| {
        json!({
            "kind": "input",
            "offset_ms": offset_ms,
            "channel": {
                "type": "statusline",
                "payload": payload,
            }
        })
    };
    vec![
        // Context fill, reported window, latest token split, elapsed times, and native statusline
        // cost while Running on Claude.
        WitnessFixtureCase {
            adapter: "claude",
            version: "2.1.300",
            scenario: "context_fill",
            expected_observed: &[
                "live_figures.context_fill",
                "live_figures.context_window_size",
                "live_figures.latest_fresh_input",
                "live_figures.latest_output_tokens",
                "live_figures.latest_cache_read",
                "live_figures.latest_cache_write",
                "live_figures.session_elapsed_times",
                "live_figures.live_session_cost",
            ],
            steps: json!([
                claude_hook(0, "UserPromptSubmit", json!({
                    "session_id": "00000000-0000-4000-8000-000000002001",
                    "cwd": "/workspace/sample",
                    "hook_event_name": "UserPromptSubmit",
                    "prompt": "Measure live figures."
                })),
                claude_statusline(1000, json!({
                    "cwd": "/workspace/sample",
                    "session_id": "00000000-0000-4000-8000-000000002001",
                    "version": "2.1.300",
                    "cost": {
                        "total_cost_usd": 0.0425,
                        "total_duration_ms": 4200,
                        "total_api_duration_ms": 1800
                    },
                    "context_window": {
                        "total_input_tokens": 16000,
                        "total_output_tokens": 1200,
                        "context_window_size": 200000,
                        "used_percentage": 8,
                        "remaining_percentage": 92,
                        "current_usage": {
                            "input_tokens": 9000,
                            "output_tokens": 1200,
                            "cache_creation_input_tokens": 5000,
                            "cache_read_input_tokens": 2000
                        }
                    }
                })),
                {
                    "kind": "checkpoint",
                    "status": "running",
                    "context_fill_pct": 8,
                    "reported_context_window": {
                        "size": 200000,
                        "capacity": 200000
                    },
                    "latest_fresh_input_tokens": 9000,
                    "latest_output_tokens": 1200,
                    "latest_cache_read_tokens": 2000,
                    "latest_cache_write_tokens": 5000,
                    "session_elapsed": {
                        "total_duration_ms": 4200,
                        "total_api_duration_ms": 1800
                    },
                    "cost_usd_micros": 42500
                }
            ]),
        },
        // Context fill, reported window, compaction-point scale, latest token split, session
        // totals/cache hit, and pinned-book rollout pricing while Running on Codex.
        WitnessFixtureCase {
            adapter: "codex",
            version: "0.163.0",
            scenario: "context_fill",
            expected_observed: &[
                "live_figures.context_fill",
                "live_figures.context_window_size",
                "live_figures.compaction_point_scale",
                "live_figures.latest_fresh_input",
                "live_figures.latest_output_tokens",
                "live_figures.latest_cache_read",
                "live_figures.session_token_totals",
                "live_figures.session_cache_hit",
                "live_figures.live_session_cost",
            ],
            steps: json!([
                {
                    "kind": "input",
                    "offset_ms": 0,
                    "channel": {
                        "type": "session_file",
                        "path": "sessions/2026/10/15/rollout-2026-10-15T12-00-00-019a0000-0000-7000-8000-000000002002.jsonl",
                        "rows": [{
                            "timestamp": "2026-10-15T12:00:00.000Z",
                            "ordinal": 0,
                            "type": "session_meta",
                            "payload": {
                                "session_id": "019a0000-0000-7000-8000-000000002002",
                                "id": "019a0000-0000-7000-8000-000000002002",
                                "timestamp": "2026-10-15T12:00:00.000Z",
                                "cwd": "/workspace/sample",
                                "originator": "codex_cli_rs",
                                "cli_version": "0.163.0",
                                "source": "cli",
                                "model_provider": "openai",
                                "base_instructions": { "text": "You are a coding assistant." },
                                "history_mode": "paginated"
                            }
                        }]
                    }
                },
                {
                    "kind": "input",
                    "offset_ms": 0,
                    "channel": {
                        "type": "hook",
                        "event": "UserPromptSubmit",
                        "payload": {
                            "session_id": "019a0000-0000-7000-8000-000000002002",
                            "turn_id": "turn-2002",
                            "transcript_path": "{{provider_home}}/sessions/2026/10/15/rollout-2026-10-15T12-00-00-019a0000-0000-7000-8000-000000002002.jsonl",
                            "cwd": "/workspace/sample",
                            "hook_event_name": "UserPromptSubmit",
                            "model": "gpt-5.5-codex",
                            "permission_mode": "default",
                            "prompt": "Measure live figures."
                        }
                    }
                },
                {
                    "kind": "input",
                    "offset_ms": 2000,
                    "channel": {
                        "type": "session_file",
                        "path": "sessions/2026/10/15/rollout-2026-10-15T12-00-00-019a0000-0000-7000-8000-000000002002.jsonl",
                        "rows": [{
                            "timestamp": "2026-10-15T12:00:02.000Z",
                            "ordinal": 1,
                            "type": "event_msg",
                            "payload": {
                                "type": "token_count",
                                "info": {
                                    "total_token_usage": {
                                        "input_tokens": 20000,
                                        "cached_input_tokens": 5000,
                                        "cache_write_input_tokens": 0,
                                        "output_tokens": 1000,
                                        "reasoning_output_tokens": 200,
                                        "total_tokens": 21000
                                    },
                                    "last_token_usage": {
                                        "input_tokens": 20000,
                                        "cached_input_tokens": 5000,
                                        "cache_write_input_tokens": 0,
                                        "output_tokens": 1000,
                                        "reasoning_output_tokens": 200,
                                        "total_tokens": 21000
                                    },
                                    "model_context_window": 200000
                                },
                                "rate_limits": null
                            }
                        }]
                    }
                },
                {
                    "kind": "checkpoint",
                    "status": "running",
                    "context_fill_pct": 10,
                    "reported_context_window": {
                        "size": 200000,
                        "capacity": 210526
                    },
                    "compaction_scale": {
                        "compact_at": 189473,
                        "percent": 10,
                        "precise_percent_bps": 1056,
                        "window_percent": 10,
                        "window_precise_percent_bps": 1000
                    },
                    "latest_fresh_input_tokens": 15000,
                    "latest_output_tokens": 1000,
                    "latest_cache_read_tokens": 5000,
                    "session_usage": {
                        "input_tokens": 15000,
                        "output_tokens": 1000,
                        "cache_creation_input_tokens": 0,
                        "cache_read_input_tokens": 5000
                    },
                    "session_cache_hit_pct": 25,
                    "cost_usd_micros": 29375
                }
            ]),
        },
        // Context fill, reported window, session totals/cache hit, elapsed times, and pinned-book
        // statusline context_cost on Copilot.
        WitnessFixtureCase {
            adapter: "copilot",
            version: "0.0.420",
            scenario: "context_fill",
            expected_observed: &[
                "live_figures.context_fill",
                "live_figures.context_window_size",
                "live_figures.session_token_totals",
                "live_figures.session_cache_hit",
                "live_figures.session_elapsed_times",
                "live_figures.live_session_cost",
            ],
            steps: json!([
                {
                    "kind": "input",
                    "offset_ms": 0,
                    "channel": {
                        "type": "hook",
                        "event": "userPromptSubmitted",
                        "payload": {
                            "sessionId": "copilot-2003",
                            "cwd": "/workspace/sample",
                            "prompt": "Measure statusline cost."
                        }
                    }
                },
                {
                    "kind": "input",
                    "offset_ms": 1000,
                    "channel": {
                        "type": "statusline",
                        "payload": {
                            "session_id": "copilot-2003",
                            "model": { "id": "claude-sonnet-4-6" },
                            "context_window": {
                                "context_window_size": 200000,
                                "current_context_tokens": 20000,
                                "total_input_tokens": 20000,
                                "total_output_tokens": 1000,
                                "total_cache_write_tokens": 2000,
                                "total_cache_read_tokens": 8000
                            },
                            "cost": {
                                "total_duration_ms": 3000,
                                "total_api_duration_ms": 1200
                            }
                        }
                    }
                },
                {
                    "kind": "checkpoint",
                    "status": "running",
                    "context_fill_pct": 10,
                    "reported_context_window": {
                        "size": 200000,
                        "capacity": 200000
                    },
                    "session_usage": {
                        "input_tokens": 10000,
                        "output_tokens": 1000,
                        "cache_creation_input_tokens": 2000,
                        "cache_read_input_tokens": 8000
                    },
                    "session_cache_hit_pct": 40,
                    "session_elapsed": {
                        "total_duration_ms": 3000,
                        "total_api_duration_ms": 1200
                    },
                    "cost_usd_micros": 54900
                }
            ]),
        },
        // PostCompactionEstimate on Claude manual_compact.
        WitnessFixtureCase {
            adapter: "claude",
            version: "2.1.300",
            scenario: "manual_compact",
            expected_observed: &["live_figures.post_compaction_estimate"],
            steps: json!([
                {
                    "kind": "input",
                    "offset_ms": 0,
                    "channel": {
                        "type": "transcript",
                        "path": "projects/sample/00000000-0000-4000-8000-000000002004.jsonl",
                        "rows": [{
                            "type": "assistant",
                            "message": {
                                "model": "claude-sonnet-4-6",
                                "usage": { "input_tokens": 120000, "output_tokens": 400 }
                            }
                        }]
                    }
                },
                claude_hook(0, "UserPromptSubmit", json!({
                    "session_id": "00000000-0000-4000-8000-000000002004",
                    "transcript_path": "{{provider_home}}/projects/sample/00000000-0000-4000-8000-000000002004.jsonl",
                    "cwd": "/workspace/sample",
                    "hook_event_name": "UserPromptSubmit",
                    "prompt": "Compact context."
                })),
                claude_hook(500, "PreCompact", json!({
                    "session_id": "00000000-0000-4000-8000-000000002004",
                    "transcript_path": "{{provider_home}}/projects/sample/00000000-0000-4000-8000-000000002004.jsonl",
                    "cwd": "/workspace/sample",
                    "hook_event_name": "PreCompact",
                    "trigger": "manual"
                })),
                {
                    "kind": "input",
                    "offset_ms": 1000,
                    "channel": {
                        "type": "transcript",
                        "path": "projects/sample/00000000-0000-4000-8000-000000002004.jsonl",
                        "rows": [{
                            "subtype": "compact_boundary",
                            "compactMetadata": { "postTokens": 14786 }
                        }]
                    }
                },
                claude_hook(1000, "PostCompact", json!({
                    "session_id": "00000000-0000-4000-8000-000000002004",
                    "transcript_path": "{{provider_home}}/projects/sample/00000000-0000-4000-8000-000000002004.jsonl",
                    "cwd": "/workspace/sample",
                    "hook_event_name": "PostCompact",
                    "trigger": "manual"
                })),
                {
                    "kind": "checkpoint",
                    "status": "idle",
                    "compacting": false,
                    "compaction_count": 1,
                    "post_compaction_estimate": {
                        "compacted_unmeasured": true,
                        "total_tokens": 14786,
                        "estimated_percent_bps": 148
                    }
                }
            ]),
        },
        // SessionLinesChanged on Claude tool_progress (added and removed).
        WitnessFixtureCase {
            adapter: "claude",
            version: "2.1.300",
            scenario: "tool_progress",
            expected_observed: &["live_figures.session_lines_changed"],
            steps: json!([
                claude_hook(0, "UserPromptSubmit", json!({
                    "session_id": "00000000-0000-4000-8000-000000002005",
                    "cwd": "/workspace/sample",
                    "hook_event_name": "UserPromptSubmit",
                    "prompt": "Edit README."
                })),
                claude_hook(500, "PostToolUse", json!({
                    "session_id": "00000000-0000-4000-8000-000000002005",
                    "cwd": "/workspace/sample",
                    "hook_event_name": "PostToolUse",
                    "tool_name": "Edit",
                    "tool_input": { "file_path": "/workspace/sample/README.md" }
                })),
                claude_statusline(1000, json!({
                    "cwd": "/workspace/sample",
                    "session_id": "00000000-0000-4000-8000-000000002005",
                    "cost": {
                        "total_lines_added": 12,
                        "total_lines_removed": 3
                    }
                })),
                {
                    "kind": "checkpoint",
                    "status": "running",
                    "session_lines_changed": {
                        "total_lines_added": 12,
                        "total_lines_removed": 3
                    }
                }
            ]),
        },
        // SessionLinesChanged on Copilot tool_progress (addition-only edit).
        WitnessFixtureCase {
            adapter: "copilot",
            version: "0.0.420",
            scenario: "tool_progress",
            expected_observed: &["live_figures.session_lines_changed"],
            steps: json!([
                {
                    "kind": "input",
                    "offset_ms": 0,
                    "channel": {
                        "type": "hook",
                        "event": "userPromptSubmitted",
                        "payload": {
                            "sessionId": "copilot-2006",
                            "cwd": "/workspace/sample",
                            "prompt": "Create helper file."
                        }
                    }
                },
                {
                    "kind": "input",
                    "offset_ms": 1000,
                    "channel": {
                        "type": "statusline",
                        "payload": {
                            "session_id": "copilot-2006",
                            "cost": {
                                "total_lines_added": 7,
                                "total_lines_removed": 0
                            }
                        }
                    }
                },
                {
                    "kind": "checkpoint",
                    "status": "running",
                    "session_lines_changed": {
                        "total_lines_added": 7,
                        "total_lines_removed": 0
                    }
                }
            ]),
        },
        // DefaultWindowFill on Claude before any window is reported.
        WitnessFixtureCase {
            adapter: "claude",
            version: "2.1.300",
            scenario: "default_window_fill",
            expected_observed: &["live_figures.default_window_fill"],
            steps: json!([
                {
                    "kind": "input",
                    "offset_ms": 0,
                    "channel": {
                        "type": "transcript",
                        "path": "projects/sample/00000000-0000-4000-8000-000000002007.jsonl",
                        "rows": [{
                            "type": "assistant",
                            "message": {
                                "usage": { "input_tokens": 100000, "output_tokens": 500 }
                            }
                        }]
                    }
                },
                claude_hook(0, "UserPromptSubmit", json!({
                    "session_id": "00000000-0000-4000-8000-000000002007",
                    "transcript_path": "{{provider_home}}/projects/sample/00000000-0000-4000-8000-000000002007.jsonl",
                    "cwd": "/workspace/sample",
                    "hook_event_name": "UserPromptSubmit",
                    "prompt": "Derive fill from default window."
                })),
                {
                    "kind": "checkpoint",
                    "status": "running",
                    "context_fill_pct": 50,
                    "default_context_window": 200000
                }
            ]),
        },
    ]
}

#[test]
fn live_figures_witness_kinds_observe_through_fixture_replay() {
    let dir = TempDir::new().unwrap();
    let cases = live_figures_witness_fixture_cases();
    for case in &cases {
        write_fixture_sample(
            dir.path(),
            case.adapter,
            case.version,
            case.scenario,
            case.steps.clone(),
        );
    }

    let loaded = corpus_from(dir.path()).expect("live-figures witness fixture corpus loads");
    let report = build_report(&loaded).expect("live-figures witness fixture corpus replays");

    for case in &cases {
        let version = find_adapter(&report, case.adapter)
            .versions
            .iter()
            .find(|entry| entry.version == case.version)
            .unwrap_or_else(|| panic!("missing version {} {}", case.adapter, case.version));
        let scenario = version
            .scenarios
            .iter()
            .find(|entry| entry.scenario == case.scenario)
            .unwrap_or_else(|| panic!("missing scenario {}", case.scenario));
        assert!(
            scenario.unmet.is_empty(),
            "fixture `{} {} {}` had unmet checkpoints: {:#?}",
            case.adapter,
            case.version,
            case.scenario,
            scenario.unmet
        );
        for &element_id in case.expected_observed {
            assert!(
                matches!(
                    find_outcome(&report, case.adapter, case.version, element_id),
                    ElementOutcome::Observed { scenario, .. } if *scenario == case.scenario
                ),
                "expected `{element_id}` to be observed via `{}` on {} {}, got {:?}",
                case.scenario,
                case.adapter,
                case.version,
                find_outcome(&report, case.adapter, case.version, element_id)
            );
        }
    }
}

#[test]
fn live_figures_negative_witness_cases_leave_elements_untested() {
    // 1. Baseline zero/non-differing/split-checkpoint values match projection cleanly yet leave
    //    their respective LiveFigures elements Untested.
    let dir = TempDir::new().unwrap();
    // Codex: 100%-clamped compaction scale equals Window, zero cache write, and uncached session
    // 0% cache hit.
    write_fixture_sample(
        dir.path(),
        "codex",
        "0.163.0",
        "context_fill",
        json!([
            {
                "kind": "input",
                "offset_ms": 0,
                "channel": {
                    "type": "session_file",
                    "path": "sessions/2026/10/15/rollout-2026-10-15T12-00-00-019a0000-0000-7000-8000-000000002101.jsonl",
                    "rows": [{
                        "timestamp": "2026-10-15T12:00:00.000Z",
                        "ordinal": 0,
                        "type": "session_meta",
                        "payload": {
                            "session_id": "019a0000-0000-7000-8000-000000002101",
                            "id": "019a0000-0000-7000-8000-000000002101",
                            "timestamp": "2026-10-15T12:00:00.000Z",
                            "cwd": "/workspace/sample",
                            "originator": "codex_cli_rs",
                            "cli_version": "0.163.0",
                            "source": "cli",
                            "model_provider": "openai",
                            "base_instructions": { "text": "You are a coding assistant." },
                            "history_mode": "paginated"
                        }
                    }]
                }
            },
            {
                "kind": "input",
                "offset_ms": 0,
                "channel": {
                    "type": "hook",
                    "event": "UserPromptSubmit",
                    "payload": {
                        "session_id": "019a0000-0000-7000-8000-000000002101",
                        "turn_id": "turn-2101",
                        "transcript_path": "{{provider_home}}/sessions/2026/10/15/rollout-2026-10-15T12-00-00-019a0000-0000-7000-8000-000000002101.jsonl",
                        "cwd": "/workspace/sample",
                        "hook_event_name": "UserPromptSubmit",
                        "model": "gpt-5.5-codex",
                        "permission_mode": "default",
                        "prompt": "Clamped and uncached."
                    }
                }
            },
            {
                "kind": "input",
                "offset_ms": 1000,
                "channel": {
                    "type": "session_file",
                    "path": "sessions/2026/10/15/rollout-2026-10-15T12-00-00-019a0000-0000-7000-8000-000000002101.jsonl",
                    "rows": [{
                        "timestamp": "2026-10-15T12:00:01.000Z",
                        "ordinal": 1,
                        "type": "event_msg",
                        "payload": {
                            "type": "token_count",
                            "info": {
                                "total_token_usage": {
                                    "input_tokens": 200000,
                                    "cached_input_tokens": 0,
                                    "cache_write_input_tokens": 0,
                                    "output_tokens": 0,
                                    "reasoning_output_tokens": 0,
                                    "total_tokens": 200000
                                },
                                "last_token_usage": {
                                    "input_tokens": 200000,
                                    "cached_input_tokens": 0,
                                    "cache_write_input_tokens": 0,
                                    "output_tokens": 0,
                                    "reasoning_output_tokens": 0,
                                    "total_tokens": 200000
                                },
                                "model_context_window": 200000
                            },
                            "rate_limits": null
                        }
                    }]
                }
            },
            {
                "kind": "checkpoint",
                "status": "running",
                "compaction_scale": {
                    "compact_at": 189473,
                    "percent": 100,
                    "precise_percent_bps": 10000,
                    "window_percent": 100,
                    "window_precise_percent_bps": 10000
                },
                "latest_output_tokens": 0,
                "latest_cache_read_tokens": 0,
                "latest_cache_write_tokens": 0,
                "session_cache_hit_pct": 0
            }
        ]),
    );
    // Claude context_fill: zero api duration, cost only after Stop, and zero fresh input.
    write_fixture_sample(
        dir.path(),
        "claude",
        "2.1.300",
        "context_fill",
        json!([
            {
                "kind": "input",
                "offset_ms": 0,
                "channel": {
                    "type": "hook",
                    "event": "UserPromptSubmit",
                    "payload": {
                        "session_id": "00000000-0000-4000-8000-000000002102",
                        "cwd": "/workspace/sample",
                        "hook_event_name": "UserPromptSubmit",
                        "prompt": "Check negative witnesses."
                    }
                }
            },
            {
                "kind": "checkpoint",
                "status": "running"
            },
            {
                "kind": "input",
                "offset_ms": 500,
                "channel": {
                    "type": "hook",
                    "event": "Stop",
                    "payload": {
                        "session_id": "00000000-0000-4000-8000-000000002102",
                        "cwd": "/workspace/sample",
                        "hook_event_name": "Stop",
                        "stop_hook_active": false,
                        "last_assistant_message": "Done."
                    }
                }
            },
            {
                "kind": "input",
                "offset_ms": 1000,
                "channel": {
                    "type": "statusline",
                    "payload": {
                        "cwd": "/workspace/sample",
                        "session_id": "00000000-0000-4000-8000-000000002102",
                        "cost": {
                            "total_cost_usd": 0.05,
                            "total_duration_ms": 4000,
                            "total_api_duration_ms": 0
                        },
                        "context_window": {
                            "context_window_size": 200000,
                            "used_percentage": 2,
                            "current_usage": {
                                "input_tokens": 0,
                                "output_tokens": 100,
                                "cache_creation_input_tokens": 0,
                                "cache_read_input_tokens": 4000
                            }
                        }
                    }
                }
            },
            {
                "kind": "checkpoint",
                "status": "success",
                "latest_fresh_input_tokens": 0,
                "session_elapsed": {
                    "total_duration_ms": 4000,
                    "total_api_duration_ms": 0
                },
                "cost_usd_micros": 50000
            }
        ]),
    );
    // Claude tool_progress: baseline 0/0 lines changed.
    write_fixture_sample(
        dir.path(),
        "claude",
        "2.1.300",
        "tool_progress",
        json!([
            {
                "kind": "input",
                "offset_ms": 0,
                "channel": {
                    "type": "hook",
                    "event": "UserPromptSubmit",
                    "payload": {
                        "session_id": "00000000-0000-4000-8000-000000002103",
                        "cwd": "/workspace/sample",
                        "hook_event_name": "UserPromptSubmit",
                        "prompt": "Read file without edits."
                    }
                }
            },
            {
                "kind": "input",
                "offset_ms": 500,
                "channel": {
                    "type": "statusline",
                    "payload": {
                        "cwd": "/workspace/sample",
                        "session_id": "00000000-0000-4000-8000-000000002103",
                        "cost": {
                            "total_lines_added": 0,
                            "total_lines_removed": 0
                        }
                    }
                }
            },
            {
                "kind": "checkpoint",
                "status": "running",
                "session_lines_changed": {
                    "total_lines_added": 0,
                    "total_lines_removed": 0
                }
            }
        ]),
    );
    // Copilot context_fill: zero session usage and zero cost while running.
    write_fixture_sample(
        dir.path(),
        "copilot",
        "0.0.420",
        "context_fill",
        json!([
            {
                "kind": "input",
                "offset_ms": 0,
                "channel": {
                    "type": "hook",
                    "event": "userPromptSubmitted",
                    "payload": {
                        "sessionId": "copilot-2104",
                        "cwd": "/workspace/sample",
                        "prompt": "Fresh session."
                    }
                }
            },
            {
                "kind": "input",
                "offset_ms": 500,
                "channel": {
                    "type": "statusline",
                    "payload": {
                        "session_id": "copilot-2104",
                        "context_window": {
                            "total_input_tokens": 0,
                            "total_output_tokens": 0,
                            "total_cache_write_tokens": 0,
                            "total_cache_read_tokens": 0
                        }
                    }
                }
            },
            {
                "kind": "checkpoint",
                "status": "running",
                "session_usage": {
                    "input_tokens": 0,
                    "output_tokens": 0,
                    "cache_creation_input_tokens": 0,
                    "cache_read_input_tokens": 0
                }
            }
        ]),
    );

    let loaded = corpus_from(dir.path()).expect("negative baseline corpus loads");
    let report = build_report(&loaded).expect("negative baseline corpus replays");

    for (adapter, version, scenario_name) in [
        ("codex", "0.163.0", "context_fill"),
        ("claude", "2.1.300", "context_fill"),
        ("claude", "2.1.300", "tool_progress"),
        ("copilot", "0.0.420", "context_fill"),
    ] {
        let scenario = find_adapter(&report, adapter)
            .versions
            .iter()
            .find(|entry| entry.version == version)
            .unwrap()
            .scenarios
            .iter()
            .find(|entry| entry.scenario == scenario_name)
            .unwrap();
        assert!(
            scenario.unmet.is_empty(),
            "baseline negative fixture `{adapter} {version} {scenario_name}` should replay cleanly: {:#?}",
            scenario.unmet
        );
    }

    for (adapter, version, element_id) in [
        ("codex", "0.163.0", "live_figures.compaction_point_scale"),
        ("codex", "0.163.0", "live_figures.latest_output_tokens"),
        ("codex", "0.163.0", "live_figures.latest_cache_read"),
        ("codex", "0.163.0", "live_figures.latest_cache_write"),
        ("codex", "0.163.0", "live_figures.session_cache_hit"),
        ("claude", "2.1.300", "live_figures.latest_fresh_input"),
        ("claude", "2.1.300", "live_figures.session_elapsed_times"),
        ("claude", "2.1.300", "live_figures.live_session_cost"),
        ("claude", "2.1.300", "live_figures.session_lines_changed"),
        ("copilot", "0.0.420", "live_figures.session_token_totals"),
        ("copilot", "0.0.420", "live_figures.live_session_cost"),
    ] {
        assert_eq!(
            *find_outcome(&report, adapter, version, element_id),
            ElementOutcome::Untested,
            "baseline negative fixture must leave `{element_id}` untested on {adapter} {version}"
        );
    }

    // 2. Fallback / contradiction guards: reported context window cannot be met by descriptor
    //    fallback, post-compaction estimate requires a boundary estimate, and default-window fill
    //    cannot be met once a window is reported (either via statusline or via lifecycle `[1m]`).
    let guard_dir = TempDir::new().unwrap();
    // ReportedContextWindow negative: Claude with descriptor fallback only (no statusline window).
    write_fixture_sample(
        guard_dir.path(),
        "claude",
        "2.1.300",
        "context_fill",
        json!([
            {
                "kind": "input",
                "offset_ms": 0,
                "channel": {
                    "type": "hook",
                    "event": "UserPromptSubmit",
                    "payload": {
                        "session_id": "00000000-0000-4000-8000-000000002105",
                        "cwd": "/workspace/sample",
                        "hook_event_name": "UserPromptSubmit",
                        "prompt": "No statusline window."
                    }
                }
            },
            {
                "kind": "checkpoint",
                "reported_context_window": {
                    "size": 200000,
                    "capacity": 200000
                }
            }
        ]),
    );
    // PostCompactionEstimate negative: Claude manual_compact without a postTokens compact_boundary.
    write_fixture_sample(
        guard_dir.path(),
        "claude",
        "2.1.300",
        "manual_compact",
        json!([
            {
                "kind": "input",
                "offset_ms": 0,
                "channel": {
                    "type": "hook",
                    "event": "UserPromptSubmit",
                    "payload": {
                        "session_id": "00000000-0000-4000-8000-000000002106",
                        "cwd": "/workspace/sample",
                        "hook_event_name": "UserPromptSubmit",
                        "prompt": "Compact without boundary estimate."
                    }
                }
            },
            {
                "kind": "input",
                "offset_ms": 500,
                "channel": {
                    "type": "hook",
                    "event": "PreCompact",
                    "payload": {
                        "session_id": "00000000-0000-4000-8000-000000002106",
                        "cwd": "/workspace/sample",
                        "hook_event_name": "PreCompact",
                        "trigger": "manual"
                    }
                }
            },
            {
                "kind": "input",
                "offset_ms": 1000,
                "channel": {
                    "type": "hook",
                    "event": "PostCompact",
                    "payload": {
                        "session_id": "00000000-0000-4000-8000-000000002106",
                        "cwd": "/workspace/sample",
                        "hook_event_name": "PostCompact",
                        "trigger": "manual"
                    }
                }
            },
            {
                "kind": "checkpoint",
                "post_compaction_estimate": {
                    "compacted_unmeasured": true,
                    "total_tokens": 14786,
                    "estimated_percent_bps": 739
                }
            }
        ]),
    );
    // DefaultWindowFill negative: statusline reported 200k window matching default.
    write_fixture_sample(
        guard_dir.path(),
        "claude",
        "2.1.300",
        "default_window_fill",
        json!([
            {
                "kind": "input",
                "offset_ms": 0,
                "channel": {
                    "type": "hook",
                    "event": "UserPromptSubmit",
                    "payload": {
                        "session_id": "00000000-0000-4000-8000-000000002107",
                        "cwd": "/workspace/sample",
                        "hook_event_name": "UserPromptSubmit",
                        "prompt": "Statusline reports 200k window."
                    }
                }
            },
            {
                "kind": "input",
                "offset_ms": 500,
                "channel": {
                    "type": "statusline",
                    "payload": {
                        "cwd": "/workspace/sample",
                        "session_id": "00000000-0000-4000-8000-000000002107",
                        "context_window": {
                            "context_window_size": 200000,
                            "used_percentage": 50
                        }
                    }
                }
            },
            {
                "kind": "checkpoint",
                "context_fill_pct": 50,
                "default_context_window": 200000
            }
        ]),
    );
    // DefaultWindowFill negative: lifecycle `[1m]` reported 1M window, no statusline.
    write_fixture_sample(
        guard_dir.path(),
        "claude",
        "2.1.301",
        "default_window_fill",
        json!([
            {
                "kind": "input",
                "offset_ms": 0,
                "channel": {
                    "type": "transcript",
                    "path": "projects/sample/00000000-0000-4000-8000-000000002108.jsonl",
                    "rows": [{
                        "type": "assistant",
                        "message": {
                            "model": "claude-opus-4-8[1m]",
                            "usage": { "input_tokens": 100000, "output_tokens": 500 }
                        }
                    }]
                }
            },
            {
                "kind": "input",
                "offset_ms": 0,
                "channel": {
                    "type": "hook",
                    "event": "UserPromptSubmit",
                    "payload": {
                        "session_id": "00000000-0000-4000-8000-000000002108",
                        "transcript_path": "{{provider_home}}/projects/sample/00000000-0000-4000-8000-000000002108.jsonl",
                        "cwd": "/workspace/sample",
                        "hook_event_name": "UserPromptSubmit",
                        "prompt": "Lifecycle reports 1M window."
                    }
                }
            },
            {
                "kind": "checkpoint",
                "context_fill_pct": 10,
                "default_context_window": 1000000
            }
        ]),
    );
    // DefaultWindowFill negative: lifecycle price-book `max_input_tokens: 1_000_000` via
    // `attach_model_context_window`, no statusline.
    write_fixture_sample(
        guard_dir.path(),
        "claude",
        "2.1.302",
        "default_window_fill",
        json!([
            {
                "kind": "input",
                "offset_ms": 0,
                "channel": {
                    "type": "transcript",
                    "path": "projects/sample/00000000-0000-4000-8000-000000002109.jsonl",
                    "rows": [{
                        "type": "assistant",
                        "message": {
                            "model": "claude-sonnet-4-6",
                            "usage": { "input_tokens": 100000, "output_tokens": 500 }
                        }
                    }]
                }
            },
            {
                "kind": "input",
                "offset_ms": 0,
                "channel": {
                    "type": "hook",
                    "event": "UserPromptSubmit",
                    "payload": {
                        "session_id": "00000000-0000-4000-8000-000000002109",
                        "transcript_path": "{{provider_home}}/projects/sample/00000000-0000-4000-8000-000000002109.jsonl",
                        "cwd": "/workspace/sample",
                        "hook_event_name": "UserPromptSubmit",
                        "prompt": "Price book reports 1M window."
                    }
                }
            },
            {
                "kind": "checkpoint",
                "context_fill_pct": 10,
                "default_context_window": 1000000
            }
        ]),
    );

    let guard_loaded = corpus_from(guard_dir.path()).expect("guard negative corpus loads");
    let guard_report = build_report(&guard_loaded).expect("guard negative corpus replays");

    for (version, scenario_name, element_id) in [
        (
            "2.1.300",
            "context_fill",
            "live_figures.context_window_size",
        ),
        (
            "2.1.300",
            "manual_compact",
            "live_figures.post_compaction_estimate",
        ),
        (
            "2.1.300",
            "default_window_fill",
            "live_figures.default_window_fill",
        ),
        (
            "2.1.301",
            "default_window_fill",
            "live_figures.default_window_fill",
        ),
        (
            "2.1.302",
            "default_window_fill",
            "live_figures.default_window_fill",
        ),
    ] {
        let scenario = find_adapter(&guard_report, "claude")
            .versions
            .iter()
            .find(|entry| entry.version == version)
            .unwrap()
            .scenarios
            .iter()
            .find(|entry| entry.scenario == scenario_name)
            .unwrap();
        assert_eq!(
            scenario.unmet.len(),
            1,
            "guard fixture `claude {version} {scenario_name}` must reject unmet assertion"
        );
        assert_eq!(
            *find_outcome(&guard_report, "claude", version, element_id),
            ElementOutcome::Untested,
            "guard fixture must leave `{element_id}` untested on claude {version}"
        );
    }
}

#[test]
fn lagging_compaction_retires_stale_sidecar_occupancy_in_replay() {
    let dir = TempDir::new().unwrap();
    write_fixture_sample(
        dir.path(),
        "antigravity",
        "1.5.25",
        "manual_compact",
        json!([
            {
                "kind": "input",
                "offset_ms": 0,
                "channel": {
                    "type": "hook",
                    "event": "PreInvocation",
                    "payload": {
                        "conversationId": "00000000-0000-4000-8000-000000002201",
                        "workspacePaths": ["/workspace/sample"],
                        "modelName": "gemini-4-neon-low",
                        "lastUserInput": "Do work before compact.",
                        "hookEventName": "PreInvocation",
                        "cwd": "/workspace/sample",
                        "invocationNum": 0,
                        "initialNumSteps": 1
                    }
                }
            },
            {
                "kind": "input",
                "offset_ms": 500,
                "channel": {
                    "type": "statusline",
                    "payload": {
                        "cwd": "/workspace/sample",
                        "session_id": "00000000-0000-4000-8000-000000002201",
                        "conversation_id": "00000000-0000-4000-8000-000000002201",
                        "version": "1.5.25",
                        "context_window": {
                            "total_input_tokens": 14383,
                            "total_output_tokens": 14,
                            "context_window_size": 1048576,
                            "used_percentage": 1.3716697692871094
                        },
                        "agent_state": "working"
                    }
                }
            },
            {
                "kind": "checkpoint",
                "status": "running",
                "context_fill_pct": 1
            },
            {
                "kind": "input",
                "offset_ms": 1000,
                "channel": {
                    "type": "hook",
                    "event": "PreInvocation",
                    "payload": {
                        "conversationId": "00000000-0000-4000-8000-000000002201",
                        "workspacePaths": ["/workspace/sample"],
                        "modelName": "gemini-4-neon-low",
                        "lastUserInput": "/compact",
                        "hookEventName": "PreInvocation",
                        "cwd": "/workspace/sample",
                        "invocationNum": 0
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
                        "conversationId": "00000000-0000-4000-8000-000000002201",
                        "workspacePaths": ["/workspace/sample"],
                        "modelName": "gemini-4-neon-low",
                        "lastUserInput": "/compact",
                        "hookEventName": "Stop",
                        "cwd": "/workspace/sample",
                        "terminationReason": "TERMINAL_CUSTOM_HOOK",
                        "error": "",
                        "fullyIdle": true,
                        "continuationActive": false
                    }
                }
            },
            {
                "kind": "checkpoint",
                "status": "idle",
                "compacting": false,
                "compaction_count": 1,
                "context_fill_pct": 1
            }
        ]),
    );

    let loaded = corpus_from(dir.path()).expect("lagging compaction fixture loads");
    let replayed =
        super::replay_sample(&loaded[0].sample).expect("lagging compaction fixture replays");
    assert_eq!(
        replayed.unmet.len(),
        1,
        "stale pre-compaction sidecar occupancy (1%) must be retired at CompactionEnded, making checkpoint 1 unmet"
    );
    assert_eq!(replayed.unmet[0].checkpoint, 1);
    assert_eq!(replayed.unmet[0].projected.status, Some(AgentStatus::Idle));
    assert_eq!(replayed.unmet[0].projected.compaction_count, Some(1));
    assert_eq!(
        replayed.unmet[0].projected.context_fill_pct, None,
        "retired lagging sidecar must clear projected context_fill_pct until a new post-compaction reading arrives"
    );
}

#[test]
fn replay_normalizes_unnormalized_antigravity_sample_workspace() {
    let dir = TempDir::new().unwrap();
    let id = "00000000-0000-4000-8000-000000002301";
    let workspace = "/workspace/tmp/../sample";
    let transcript = format!("brain/{id}/.system_generated/logs/transcript_full.jsonl");
    let path = dir
        .path()
        .join("antigravity")
        .join("1.5.25-fixture")
        .join("question_waiting.json");
    fs::create_dir_all(path.parent().unwrap()).unwrap();
    let doc = json!({
        "adapter": "antigravity",
        "version": "1.5.25-fixture",
        "scenario": "question_waiting",
        "provenance": "synthetic",
        "citation": "synthetic test fixture",
        "clock_epoch": "2026-12-06T00:00:00Z",
        "workspace": workspace,
        "steps": [
            {
                "kind": "input",
                "offset_ms": 0,
                "channel": {
                    "type": "transcript",
                    "path": transcript,
                    "rows": [
                        {
                            "step_index": 0,
                            "source": "USER_EXPLICIT",
                            "type": "USER_INPUT",
                            "status": "DONE",
                            "created_at": "2026-12-06T00:00:00Z",
                            "content": "Pick one."
                        },
                        {
                            "step_index": 1,
                            "source": "MODEL",
                            "type": "PLANNER_RESPONSE",
                            "status": "DONE",
                            "created_at": "2026-12-06T00:00:02Z",
                            "tool_calls": [
                                {
                                    "name": "ask_question",
                                    "args": {
                                        "questions": [
                                            { "question": "Which option?" }
                                        ]
                                    }
                                }
                            ]
                        }
                    ]
                }
            },
            {
                "kind": "input",
                "offset_ms": 1000,
                "channel": {
                    "type": "hook",
                    "event": "PreInvocation",
                    "payload": {
                        "conversationId": id,
                        "workspacePaths": [workspace],
                        "modelName": "gemini-4-neon-low",
                        "lastUserInput": "Pick one.",
                        "hookEventName": "PreInvocation",
                        "cwd": workspace,
                        "invocationNum": 0,
                        "initialNumSteps": 1,
                        "transcriptPath": format!("{{{{provider_home}}}}/brain/{id}/.system_generated/logs/transcript_full.jsonl")
                    }
                }
            },
            {
                "kind": "checkpoint",
                "offset_ms": 2000,
                "status": "waiting"
            }
        ]
    });
    fs::write(&path, serde_json::to_string_pretty(&doc).unwrap()).unwrap();

    let loaded = corpus_from(dir.path()).expect("unnormalized workspace fixture loads");
    let replayed =
        super::replay_sample(&loaded[0].sample).expect("unnormalized workspace fixture replays");
    assert!(
        replayed.unmet.is_empty(),
        "unnormalized Antigravity workspace must replay transcript wait: {:?}",
        replayed.unmet
    );
}
