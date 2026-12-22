use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::path::{Path, PathBuf};

use serde_json::{Value, json};
use tempfile::TempDir;

use super::collector::{admit_decoded_hook, normalize_hook_turn_error, normalize_lifecycle_clocks};
use super::{
    AcceptedBaseline, ElementOutcome, REPORT_SCHEMA_VERSION, baseline_path, build_report,
    build_report_with_elements, first_diff_summary, parse_baseline, read_baseline, render_baseline,
    render_report_json, replayed_keys, report_path, summarize_adapter_support, update_checked_in,
    verify_drift, verify_no_losses,
};
use crate::agents::action_report::{ActionSupport, ActionVariant, UnsupportedReason};
use crate::agents::context::reading::{
    ChannelReadingShape, OccupancyMeasure, ReadingChannel, ReadingShapeMarker,
};
use crate::agents::registry::definition_by_kind;
use crate::agents::samples::{Step, corpus, corpus_from, parse_sample};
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
    write_fixture_sample_with_mode(root, adapter, version, scenario, None, steps)
}

fn write_fixture_sample_with_mode(
    root: &Path,
    adapter: &str,
    version: &str,
    scenario: &str,
    permission_mode: Option<&str>,
    steps: Value,
) -> PathBuf {
    let path = root
        .join(adapter)
        .join(version)
        .join(format!("{scenario}.json"));
    assert!(
        !path.exists(),
        "fixture path already exists (overwrite collision): {}",
        path.display()
    );
    fs::create_dir_all(path.parent().unwrap()).unwrap();
    let mut doc = json!({
        "adapter": adapter,
        "version": version,
        "scenario": scenario,
        "provenance": "synthetic",
        "citation": "synthetic test fixture",
        "clock_epoch": "2026-10-09T12:00:00Z",
        "workspace": "/workspace/sample",
        "steps": steps,
    });
    if let Some(mode) = permission_mode {
        doc["permission_mode"] = json!(mode);
    }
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
                "total_input_tokens": 146_801,
                "context_window_size": 1_048_576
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

fn shift_epoch_seconds(value: &mut Value, delta_secs: i64) {
    match value {
        Value::Array(items) => {
            for item in items {
                shift_epoch_seconds(item, delta_secs);
            }
        }
        Value::Object(map) => {
            for (key, entry) in map.iter_mut() {
                if matches!(key.as_str(), "reset_at" | "resets_at")
                    && let Some(secs) = entry.as_i64()
                {
                    *entry = Value::from(secs + delta_secs);
                } else {
                    shift_epoch_seconds(entry, delta_secs);
                }
            }
        }
        Value::String(text) if text.starts_with('{') => {
            if let Ok(original) = serde_json::from_str::<Value>(text) {
                let mut shifted = original.clone();
                shift_epoch_seconds(&mut shifted, delta_secs);
                if shifted != original {
                    *text = shifted.to_string();
                }
            }
        }
        Value::Null | Value::Bool(_) | Value::Number(_) | Value::String(_) => {}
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

            let new_epoch = epoch.replace(orig_date, &new_date);
            let orig_ts: jiff::Timestamp = epoch.parse().expect("orig clock_epoch parses");
            let new_ts: jiff::Timestamp = new_epoch.parse().expect("new clock_epoch parses");
            let delta_secs = new_ts.as_second() - orig_ts.as_second();

            doc["clock_epoch"] = Value::String(new_epoch);
            if let Some(steps) = doc.get_mut("steps") {
                shift_json_date_strings(steps, orig_date, &new_date, &orig_slash, &new_slash);
                shift_epoch_seconds(steps, delta_secs);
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
        observation_by_id("state.closed_daemon_reaped"),
        observation_by_id("asks.auto_review_settles"),
    ];
    let full_report =
        build_report_with_elements(&claude_samples, &full_elements).expect("full report builds");
    let claude_full = find_adapter(&full_report, "claude");
    assert_eq!(
        claude_full.summary.tested_version.as_deref(),
        Some("2.1.345")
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
    usable_elements.push(observation_by_id("state.hand_started_session"));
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
    assert_eq!(codex.summary.progress.state.applicable, 43);
    assert_eq!(antigravity.summary.progress.state.applicable, 42);
    assert_eq!(codex.summary.progress.asks.applicable, 29);
    assert_eq!(claude.summary.progress.asks.applicable, 27);
    assert_eq!(antigravity.summary.progress.asks.applicable, 27);

    let subagent_observations = OBSERVATION_ELEMENTS
        .iter()
        .filter(|element| element.area == Area::Subagents)
        .count();
    assert_eq!(subagent_observations, 23);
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
                outcome: match *id {
                    "asks.question_waiting" | "live_figures.context_fill" => {
                        MissingOutcome::Unsupported
                    }
                    _ => MissingOutcome::Untested,
                },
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
    assert_eq!(antigravity.summary.progress.state.applicable, 42);
    assert_eq!(antigravity.summary.progress.asks.applicable, 27);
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
        WitnessFixtureCase {
            adapter: "claude",
            version: "2.1.345",
            scenario: "turn_ends",
            expected_observed: &["state.live_permission_mode"],
            steps: json!([
                claude_hook(0, "SessionStart", json!({
                    "session_id": "00000000-0000-4000-8000-000000001071",
                    "cwd": "/workspace/sample",
                    "hook_event_name": "SessionStart",
                    "source": "startup",
                    "permission_mode": "default"
                })),
                {
                    "kind": "checkpoint",
                    "permission_mode": "ask"
                },
                claude_hook(500, "UserPromptSubmit", json!({
                    "session_id": "00000000-0000-4000-8000-000000001071",
                    "cwd": "/workspace/sample",
                    "hook_event_name": "UserPromptSubmit",
                    "prompt": "Switch live mode.",
                    "permission_mode": "plan"
                })),
                {
                    "kind": "checkpoint",
                    "permission_mode": "plan"
                },
                claude_hook(1000, "Stop", json!({
                    "session_id": "00000000-0000-4000-8000-000000001071",
                    "cwd": "/workspace/sample",
                    "hook_event_name": "Stop",
                    "permission_mode": "acceptEdits"
                })),
                claude_statusline(1500, json!({
                    "session_id": "00000000-0000-4000-8000-000000001071",
                    "cwd": "/workspace/sample",
                    "model": { "id": "claude-haiku-5-5" }
                })),
                {
                    "kind": "checkpoint",
                    "status": "success",
                    "permission_mode": "accept-edits"
                }
            ]),
        },
        WitnessFixtureCase {
            adapter: "claude",
            version: "2.1.345",
            scenario: "clean_exit",
            expected_observed: &["state.clean_session_exit", "state.session_end_reason"],
            steps: json!([
                claude_hook(0, "SessionStart", json!({
                    "session_id": "00000000-0000-4000-8000-000000001072",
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
                    "session_id": "00000000-0000-4000-8000-000000001072",
                    "cwd": "/workspace/sample",
                    "hook_event_name": "SessionEnd",
                    "reason": "prompt_input_exit"
                })),
                {
                    "kind": "checkpoint",
                    "card_present": false,
                    "agent_row_count": 0,
                    "session_end_reason": "user_exit"
                }
            ]),
        },
        WitnessFixtureCase {
            adapter: "claude",
            version: "2.1.345",
            scenario: "fresh_clear",
            expected_observed: &["state.follows_fresh_clear"],
            steps: json!([
                claude_hook(0, "SessionStart", json!({
                    "session_id": "00000000-0000-4000-8000-000000001073",
                    "cwd": "/workspace/sample",
                    "hook_event_name": "SessionStart",
                    "source": "startup"
                })),
                {
                    "kind": "checkpoint",
                    "row_id": "00000000-0000-4000-8000-000000001073",
                    "agent_row_count": 1
                },
                claude_hook(900, "SessionEnd", json!({
                    "session_id": "00000000-0000-4000-8000-000000001073",
                    "cwd": "/workspace/sample",
                    "hook_event_name": "SessionEnd",
                    "reason": "clear"
                })),
                claude_hook(1000, "SessionStart", json!({
                    "session_id": "00000000-0000-4000-8000-000000001074",
                    "cwd": "/workspace/sample",
                    "hook_event_name": "SessionStart",
                    "source": "clear"
                })),
                {
                    "kind": "checkpoint",
                    "row_id": "00000000-0000-4000-8000-000000001074",
                    "agent_row_count": 1,
                    "session_end_reason": "cleared",
                    "predecessor_end_reason": "cleared"
                }
            ]),
        },
        WitnessFixtureCase {
            adapter: "opencode",
            version: "2.5.1",
            scenario: "request_retry",
            expected_observed: &["state.request_retry"],
            steps: json!([
                {
                    "kind": "input",
                    "offset_ms": 0,
                    "channel": {
                        "type": "hook",
                        "event": "session_created",
                        "payload": {
                            "hook_event_name": "session_created",
                            "session_id": "ses_retry_fixture",
                            "cwd": "/workspace/sample"
                        }
                    }
                },
                {
                    "kind": "input",
                    "offset_ms": 200,
                    "channel": {
                        "type": "hook",
                        "event": "chat_message",
                        "payload": {
                            "hook_event_name": "chat_message",
                            "session_id": "ses_retry_fixture",
                            "cwd": "/workspace/sample",
                            "prompt": "Reply with OK."
                        }
                    }
                },
                {
                    "kind": "input",
                    "offset_ms": 400,
                    "channel": {
                        "type": "hook",
                        "event": "session_retry",
                        "payload": {
                            "hook_event_name": "session_retry",
                            "session_id": "ses_retry_fixture",
                            "cwd": "/workspace/sample",
                            "retry_attempt": 2,
                            "retry_wait_ms": 1691
                        }
                    }
                },
                {
                    "kind": "checkpoint",
                    "status": "running",
                    "request_retry": { "attempt": 2, "wait_ms": 1691 }
                },
                {
                    "kind": "input",
                    "offset_ms": 2100,
                    "channel": {
                        "type": "hook",
                        "event": "session_retry_cleared",
                        "payload": {
                            "hook_event_name": "session_retry_cleared",
                            "session_id": "ses_retry_fixture",
                            "cwd": "/workspace/sample"
                        }
                    }
                },
                {
                    "kind": "input",
                    "offset_ms": 2600,
                    "channel": {
                        "type": "hook",
                        "event": "session_idle",
                        "payload": {
                            "hook_event_name": "session_idle",
                            "session_id": "ses_retry_fixture",
                            "cwd": "/workspace/sample",
                            "is_error": false
                        }
                    }
                },
                {
                    "kind": "checkpoint",
                    "status": "success"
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
fn empty_witness_slice_never_observes_even_when_sample_replays_cleanly() {
    let dir = TempDir::new().unwrap();
    write_fixture_sample(
        dir.path(),
        "claude",
        "2.1.300",
        "turn_starts",
        claude_turn_starts_steps("00000000-0000-4000-8000-000000001098"),
    );
    let loaded = corpus_from(dir.path()).expect("empty-witness fixture loads");
    let elements = [ObservationElement::new(
        "live_figures.pending_witness",
        "T99",
        Area::LiveFigures,
        "Element carrying an empty witness slice must never observe.",
    )
    .with_check("turn_starts", &[])];
    let report =
        build_report_with_elements(&loaded, &elements).expect("empty-witness report builds");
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

struct AskWitnessFixtureCase {
    adapter: &'static str,
    version: &'static str,
    scenario: &'static str,
    permission_mode: Option<&'static str>,
    expected_observed: &'static [&'static str],
    steps: Value,
}

fn codex_untrusted_hooks_toml() -> String {
    let mut out = String::new();
    for (event, matcher) in [
        ("SessionStart", Some("startup|resume|clear|compact")),
        ("UserPromptSubmit", None),
        ("SubagentStart", Some(".*")),
        ("SubagentStop", Some(".*")),
        ("Stop", None),
        ("Interrupt", None),
        ("PermissionRequest", Some(".*")),
        ("PreToolUse", Some(".*")),
        ("PostToolUse", Some(".*")),
        ("PreCompact", Some(".*")),
        ("PostCompact", Some(".*")),
    ] {
        out.push_str(&format!("[[hooks.{event}]]\n"));
        if let Some(matcher) = matcher {
            out.push_str(&format!("matcher = \"{matcher}\"\n"));
        }
        out.push_str(
            "hooks = [{ type = \"command\", command = \"RIMZ_AGENT_PID=$PPID exec rimz hooks feed --source codex\", timeout = 10 }]\n\n",
        );
    }
    out
}

fn hermes_installed_hooks_yaml() -> String {
    let mut out = String::from("hooks:\n");
    for event in [
        "on_session_start",
        "on_session_reset",
        "pre_llm_call",
        "post_tool_call",
        "on_session_end",
        "post_api_request",
        "on_human_input_request",
        "on_human_input_resolved",
        "subagent_start",
        "subagent_stop",
    ] {
        out.push_str(&format!(
            "  {event}:\n    - command: rimz hooks feed --source hermes\n      timeout: 10\n"
        ));
    }
    out
}

fn hermes_trusted_allowlist_json() -> String {
    let approvals: Vec<Value> = [
        "on_session_start",
        "on_session_reset",
        "pre_llm_call",
        "post_tool_call",
        "on_session_end",
        "post_api_request",
        "on_human_input_request",
        "on_human_input_resolved",
        "subagent_start",
        "subagent_stop",
    ]
    .into_iter()
    .map(|event| {
        json!({
            "event": event,
            "command": "rimz hooks feed --source hermes"
        })
    })
    .collect();
    json!({ "approvals": approvals }).to_string()
}

fn ask_witness_fixture_cases() -> Vec<AskWitnessFixtureCase> {
    let claude_hook = |offset_ms: u32, event: &str, payload: Value| {
        json!({
            "kind": "input",
            "offset_ms": offset_ms,
            "channel": { "type": "hook", "event": event, "payload": payload }
        })
    };
    let codex_hook = |offset_ms: u32, event: &str, payload: Value| {
        json!({
            "kind": "input",
            "offset_ms": offset_ms,
            "channel": { "type": "hook", "event": event, "payload": payload }
        })
    };
    let staged_file = |offset_ms: u32, root: Option<&str>, path: &str, content: &str| {
        let mut channel = json!({
            "type": "file",
            "path": path,
            "content": content
        });
        if let Some(root) = root {
            channel["root"] = json!(root);
        }
        json!({
            "kind": "input",
            "offset_ms": offset_ms,
            "channel": channel
        })
    };

    vec![
        AskWitnessFixtureCase {
            adapter: "claude",
            version: "2.1.300",
            scenario: "ask_answered",
            permission_mode: None,
            expected_observed: &["asks.waiting_clears", "asks.pane_answers_recorded"],
            steps: json!([
                claude_hook(0, "UserPromptSubmit", json!({
                    "session_id": "00000000-0000-4000-8000-000000002001",
                    "cwd": "/workspace/sample",
                    "hook_event_name": "UserPromptSubmit",
                    "prompt": "Ask before proceeding."
                })),
                claude_hook(500, "PreToolUse", json!({
                    "session_id": "00000000-0000-4000-8000-000000002001",
                    "cwd": "/workspace/sample",
                    "hook_event_name": "PreToolUse",
                    "tool_name": "AskUserQuestion",
                    "tool_use_id": "toolu_ask_s64",
                    "tool_input": {
                        "questions": [{
                            "question": "Proceed with migration?",
                            "options": [{ "label": "Yes" }, { "label": "No" }]
                        }]
                    }
                })),
                {
                    "kind": "checkpoint",
                    "status": "waiting",
                    "open_ask": { "state": "present", "kind": "question", "ordinal": 1 },
                    "open_ask_event": "none"
                },
                claude_hook(1500, "PostToolUse", json!({
                    "session_id": "00000000-0000-4000-8000-000000002001",
                    "cwd": "/workspace/sample",
                    "hook_event_name": "PostToolUse",
                    "tool_name": "AskUserQuestion",
                    "tool_use_id": "toolu_ask_s64",
                    "tool_response": {
                        "answers": { "Proceed with migration?": "Yes" }
                    }
                })),
                {
                    "kind": "checkpoint",
                    "status": "running",
                    "open_ask": { "state": "absent" },
                    "open_ask_event": "retired_other",
                    "retired_ask_ordinal": 1,
                    "recorded_answers": [{
                        "ask_ordinal": 1,
                        "answers": [{
                            "question": "Proceed with migration?",
                            "chosen": ["Yes"]
                        }]
                    }]
                }
            ]),
        },
        AskWitnessFixtureCase {
            adapter: "claude",
            version: "2.1.316",
            scenario: "ask_answered",
            permission_mode: None,
            expected_observed: &["asks.waiting_clears"],
            steps: json!([
                claude_hook(0, "UserPromptSubmit", json!({
                    "session_id": "00000000-0000-4000-8000-000000002316",
                    "cwd": "/workspace/sample",
                    "hook_event_name": "UserPromptSubmit",
                    "prompt": "Derived AskCallResolved followed by sibling PostToolUse keeps retired_other."
                })),
                claude_hook(500, "PreToolUse", json!({
                    "session_id": "00000000-0000-4000-8000-000000002316",
                    "cwd": "/workspace/sample",
                    "hook_event_name": "PreToolUse",
                    "tool_name": "AskUserQuestion",
                    "tool_use_id": "toolu_ask_s64_derived",
                    "tool_input": {
                        "questions": [{ "question": "Ship?", "options": [{ "label": "Yes" }] }]
                    }
                })),
                {
                    "kind": "checkpoint",
                    "status": "waiting",
                    "open_ask": { "state": "present", "kind": "question", "ordinal": 1 },
                    "open_ask_event": "none"
                },
                {
                    "kind": "input",
                    "offset_ms": 1000,
                    "channel": {
                        "type": "transcript",
                        "path": "projects/sample/00000000-0000-4000-8000-000000002316.jsonl",
                        "rows": [{
                            "type": "user",
                            "message": {
                                "role": "user",
                                "content": [{
                                    "type": "tool_result",
                                    "tool_use_id": "toolu_ask_s64_derived",
                                    "content": "Yes"
                                }]
                            }
                        }]
                    }
                },
                claude_hook(1500, "PostToolUse", json!({
                    "session_id": "00000000-0000-4000-8000-000000002316",
                    "cwd": "/workspace/sample",
                    "hook_event_name": "PostToolUse",
                    "tool_name": "Read",
                    "tool_use_id": "toolu_sibling_after_s64_resolve",
                    "transcript_path": "{{provider_home}}/projects/sample/00000000-0000-4000-8000-000000002316.jsonl",
                    "tool_input": { "file_path": "/workspace/sample/README.md" }
                })),
                {
                    "kind": "checkpoint",
                    "status": "running",
                    "open_ask": { "state": "absent" },
                    "open_ask_event": "retired_other",
                    "retired_ask_ordinal": 1
                }
            ]),
        },
        AskWitnessFixtureCase {
            adapter: "claude",
            version: "2.1.305",
            scenario: "ask_answered",
            permission_mode: None,
            expected_observed: &["asks.waiting_clears", "asks.pane_answers_recorded"],
            steps: json!([
                claude_hook(0, "UserPromptSubmit", json!({
                    "session_id": "00000000-0000-4000-8000-000000002021",
                    "cwd": "/workspace/sample",
                    "hook_event_name": "UserPromptSubmit",
                    "prompt": "Ask a clarifying question."
                })),
                claude_hook(500, "PreToolUse", json!({
                    "session_id": "00000000-0000-4000-8000-000000002021",
                    "cwd": "/workspace/sample",
                    "hook_event_name": "PreToolUse",
                    "tool_name": "AskUserQuestion",
                    "tool_use_id": "toolu_ask_a47_prompt",
                    "tool_input": {
                        "questions": [{
                            "question": "Which branch should I target?"
                        }]
                    }
                })),
                {
                    "kind": "checkpoint",
                    "status": "waiting",
                    "open_ask": { "state": "present", "kind": "question", "ordinal": 1 },
                    "open_ask_event": "none"
                },
                claude_hook(1500, "UserPromptSubmit", json!({
                    "session_id": "00000000-0000-4000-8000-000000002021",
                    "cwd": "/workspace/sample",
                    "hook_event_name": "UserPromptSubmit",
                    "prompt": "Target main."
                })),
                {
                    "kind": "checkpoint",
                    "status": "running",
                    "open_ask": { "state": "absent" },
                    "open_ask_event": "retired_other",
                    "retired_ask_ordinal": 1,
                    "recorded_answers": [{
                        "ask_ordinal": 1,
                        "answers": [{
                            "chosen": ["Target main."]
                        }]
                    }]
                }
            ]),
        },
        AskWitnessFixtureCase {
            adapter: "claude",
            version: "2.1.300",
            scenario: "permission_waiting",
            permission_mode: None,
            expected_observed: &["asks.permission_waiting", "asks.shell_permission_listed"],
            steps: json!([
                claude_hook(0, "UserPromptSubmit", json!({
                    "session_id": "00000000-0000-4000-8000-000000002002",
                    "cwd": "/workspace/sample",
                    "hook_event_name": "UserPromptSubmit",
                    "prompt": "Run the smoke check."
                })),
                claude_hook(1000, "PermissionRequest", json!({
                    "session_id": "00000000-0000-4000-8000-000000002002",
                    "cwd": "/workspace/sample",
                    "hook_event_name": "PermissionRequest",
                    "tool_name": "Bash",
                    "tool_input": { "command": "echo ok" }
                })),
                {
                    "kind": "checkpoint",
                    "status": "waiting",
                    "open_ask": { "state": "present", "kind": "permission", "ordinal": 1 },
                    "listed_asks": [{
                        "ordinal": 1,
                        "kind": "permission",
                        "delivery": "blocking",
                        "detail": "Bash: echo ok"
                    }]
                }
            ]),
        },
        AskWitnessFixtureCase {
            adapter: "claude",
            version: "2.1.309",
            scenario: "permission_waiting",
            permission_mode: None,
            expected_observed: &["asks.permission_waiting", "asks.shell_permission_listed"],
            steps: json!([
                claude_hook(0, "UserPromptSubmit", json!({
                    "session_id": "00000000-0000-4000-8000-000000002099",
                    "cwd": "/workspace/sample",
                    "hook_event_name": "UserPromptSubmit",
                    "prompt": "Read the workspace README."
                })),
                claude_hook(1000, "PermissionRequest", json!({
                    "session_id": "00000000-0000-4000-8000-000000002099",
                    "cwd": "/workspace/sample",
                    "hook_event_name": "PermissionRequest",
                    "tool_name": "Bash",
                    "tool_input": { "command": "cat {{workspace}}/README.md" }
                })),
                {
                    "kind": "checkpoint",
                    "status": "waiting",
                    "open_ask": { "state": "present", "kind": "permission", "ordinal": 1 },
                    "listed_asks": [{
                        "ordinal": 1,
                        "kind": "permission",
                        "delivery": "blocking",
                        "detail": "Bash: cat {{workspace}}/README.md"
                    }]
                }
            ]),
        },
        AskWitnessFixtureCase {
            adapter: "codex",
            version: "0.163.0",
            scenario: "permission_waiting",
            permission_mode: None,
            expected_observed: &["asks.permission_waiting", "asks.shell_permission_listed"],
            steps: json!([
                codex_hook(0, "UserPromptSubmit", json!({
                    "session_id": "019a0000-0000-7000-8000-000000002014",
                    "turn_id": "turn-perm-codex",
                    "transcript_path": null,
                    "cwd": "/workspace/sample",
                    "hook_event_name": "UserPromptSubmit",
                    "model": "gpt-5.5-codex",
                    "permission_mode": "default",
                    "prompt": "Run the smoke check."
                })),
                codex_hook(1000, "PermissionRequest", json!({
                    "session_id": "019a0000-0000-7000-8000-000000002014",
                    "turn_id": "turn-perm-codex",
                    "transcript_path": null,
                    "cwd": "/workspace/sample",
                    "hook_event_name": "PermissionRequest",
                    "model": "gpt-5.5-codex",
                    "permission_mode": "default",
                    "tool_name": "Bash",
                    "tool_input": { "command": "echo ok" }
                })),
                {
                    "kind": "checkpoint",
                    "status": "waiting",
                    "open_ask": { "state": "present", "kind": "permission", "ordinal": 1 },
                    "listed_asks": [{
                        "ordinal": 1,
                        "kind": "permission",
                        "delivery": "blocking"
                    }]
                }
            ]),
        },
        AskWitnessFixtureCase {
            adapter: "claude",
            version: "2.1.300",
            scenario: "edit_permission",
            permission_mode: None,
            expected_observed: &["asks.edit_permission_listed"],
            steps: json!([
                claude_hook(0, "UserPromptSubmit", json!({
                    "session_id": "00000000-0000-4000-8000-000000002003",
                    "cwd": "/workspace/sample",
                    "hook_event_name": "UserPromptSubmit",
                    "prompt": "Edit README."
                })),
                claude_hook(1000, "PermissionRequest", json!({
                    "session_id": "00000000-0000-4000-8000-000000002003",
                    "cwd": "/workspace/sample",
                    "hook_event_name": "PermissionRequest",
                    "tool_name": "Edit",
                    "tool_input": {
                        "file_path": "/workspace/sample/README.md",
                        "old_string": "old",
                        "new_string": "new"
                    }
                })),
                {
                    "kind": "checkpoint",
                    "status": "waiting",
                    "listed_asks": [{
                        "ordinal": 1,
                        "kind": "permission",
                        "delivery": "blocking",
                        "detail": "Edit: README.md"
                    }]
                }
            ]),
        },
        AskWitnessFixtureCase {
            adapter: "claude",
            version: "2.1.300",
            scenario: "network_permission",
            permission_mode: None,
            expected_observed: &["asks.network_permission_listed"],
            steps: json!([
                claude_hook(0, "UserPromptSubmit", json!({
                    "session_id": "00000000-0000-4000-8000-000000002004",
                    "cwd": "/workspace/sample",
                    "hook_event_name": "UserPromptSubmit",
                    "prompt": "Fetch the spec."
                })),
                claude_hook(1000, "PermissionRequest", json!({
                    "session_id": "00000000-0000-4000-8000-000000002004",
                    "cwd": "/workspace/sample",
                    "hook_event_name": "PermissionRequest",
                    "tool_name": "WebFetch",
                    "tool_input": { "url": "https://example.com/spec" }
                })),
                {
                    "kind": "checkpoint",
                    "status": "waiting",
                    "listed_asks": [{
                        "ordinal": 1,
                        "kind": "permission",
                        "delivery": "blocking",
                        "detail": "WebFetch: https://example.com/spec"
                    }]
                }
            ]),
        },
        AskWitnessFixtureCase {
            adapter: "claude",
            version: "2.1.300",
            scenario: "plan_approval",
            permission_mode: None,
            expected_observed: &["asks.plan_approval_waiting"],
            steps: json!([
                claude_hook(0, "UserPromptSubmit", json!({
                    "session_id": "00000000-0000-4000-8000-000000002005",
                    "cwd": "/workspace/sample",
                    "hook_event_name": "UserPromptSubmit",
                    "prompt": "Draft the migration plan."
                })),
                claude_hook(1000, "PreToolUse", json!({
                    "session_id": "00000000-0000-4000-8000-000000002005",
                    "cwd": "/workspace/sample",
                    "hook_event_name": "PreToolUse",
                    "tool_name": "ExitPlanMode",
                    "tool_use_id": "toolu_plan_a14",
                    "tool_input": { "plan": "1. Extract helper\n2. Add tests" }
                })),
                {
                    "kind": "checkpoint",
                    "status": "waiting",
                    "open_ask": { "state": "present", "kind": "plan_approval", "ordinal": 1 },
                    "listed_asks": [{
                        "ordinal": 1,
                        "kind": "plan_approval",
                        "delivery": "blocking",
                        "detail": "Requesting plan approval:"
                    }]
                }
            ]),
        },
        AskWitnessFixtureCase {
            adapter: "claude",
            version: "2.1.300",
            scenario: "multi_question",
            permission_mode: None,
            expected_observed: &["asks.multi_select_marked", "asks.extra_questions_count"],
            steps: json!([
                claude_hook(0, "UserPromptSubmit", json!({
                    "session_id": "00000000-0000-4000-8000-000000002006",
                    "cwd": "/workspace/sample",
                    "hook_event_name": "UserPromptSubmit",
                    "prompt": "Ask two clarifying questions."
                })),
                claude_hook(1000, "PreToolUse", json!({
                    "session_id": "00000000-0000-4000-8000-000000002006",
                    "cwd": "/workspace/sample",
                    "hook_event_name": "PreToolUse",
                    "tool_name": "AskUserQuestion",
                    "tool_use_id": "toolu_multi_a22",
                    "tool_input": {
                        "questions": [
                            {
                                "question": "Which targets?",
                                "multiSelect": true,
                                "options": [{ "label": "Linux" }, { "label": "macOS" }]
                            },
                            {
                                "question": "Include benchmarks?",
                                "options": [{ "label": "Yes" }, { "label": "No" }]
                            }
                        ]
                    }
                })),
                {
                    "kind": "checkpoint",
                    "status": "waiting",
                    "open_ask": { "state": "present", "kind": "question", "ordinal": 1 },
                    "extra_questions": 1,
                    "ask_detail_present": true,
                    "listed_asks": [{
                        "ordinal": 1,
                        "kind": "question",
                        "delivery": "blocking",
                        "detail": "Which targets?",
                        "questions": [
                            {
                                "question": "Which targets?",
                                "options": [{ "label": "Linux" }, { "label": "macOS" }],
                                "multi_select": true
                            },
                            {
                                "question": "Include benchmarks?",
                                "options": [{ "label": "Yes" }, { "label": "No" }]
                            }
                        ]
                    }]
                }
            ]),
        },
        AskWitnessFixtureCase {
            adapter: "codex",
            version: "0.163.0",
            scenario: "queued_questions",
            permission_mode: None,
            expected_observed: &["asks.queued_questions_listed"],
            steps: json!([
                codex_hook(0, "UserPromptSubmit", json!({
                    "session_id": "019a0000-0000-7000-8000-000000002007",
                    "turn_id": "turn-async-1",
                    "transcript_path": null,
                    "cwd": "/workspace/sample",
                    "hook_event_name": "UserPromptSubmit",
                    "model": "gpt-5.5-codex",
                    "permission_mode": "default",
                    "prompt": "Continue while queueing questions."
                })),
                codex_hook(1000, "PostToolUse", json!({
                    "session_id": "019a0000-0000-7000-8000-000000002007",
                    "turn_id": "turn-async-1",
                    "transcript_path": null,
                    "cwd": "/workspace/sample",
                    "hook_event_name": "PostToolUse",
                    "model": "gpt-5.5-codex",
                    "permission_mode": "default",
                    "tool_name": "request_user_input_async",
                    "tool_use_id": "call_async_a23",
                    "tool_input": {
                        "questions": [
                            { "title": "Prefer staged rollout?", "options": ["Yes", "No"] },
                            { "title": "Notify channel?", "options": ["Yes", "No"] }
                        ]
                    },
                    "tool_response": "{\"accepted\":true}"
                })),
                {
                    "kind": "checkpoint",
                    "status": "running",
                    "open_ask": { "state": "absent" },
                    "open_ask_event": "none",
                    "queued_asks": [
                        { "ordinal": 1, "detail": "Prefer staged rollout?" },
                        { "ordinal": 2, "detail": "Notify channel?" }
                    ],
                    "listed_asks": [
                        {
                            "ordinal": 1,
                            "kind": "question",
                            "delivery": "async",
                            "detail": "Prefer staged rollout?"
                        },
                        {
                            "ordinal": 2,
                            "kind": "question",
                            "delivery": "async",
                            "detail": "Notify channel?"
                        }
                    ]
                }
            ]),
        },
        AskWitnessFixtureCase {
            adapter: "claude",
            version: "2.1.300",
            scenario: "turn_ends",
            permission_mode: None,
            expected_observed: &["state.turn_ends", "asks.plain_reply_not_ask"],
            steps: json!([
                claude_hook(0, "UserPromptSubmit", json!({
                    "session_id": "00000000-0000-4000-8000-000000002008",
                    "cwd": "/workspace/sample",
                    "hook_event_name": "UserPromptSubmit",
                    "prompt": "Summarize layout."
                })),
                claude_hook(1500, "Stop", json!({
                    "session_id": "00000000-0000-4000-8000-000000002008",
                    "cwd": "/workspace/sample",
                    "hook_event_name": "Stop",
                    "stop_hook_active": false,
                    "last_assistant_message": "Done."
                })),
                {
                    "kind": "checkpoint",
                    "status": "success",
                    "open_ask": { "state": "absent" },
                    "open_ask_event": "none"
                }
            ]),
        },
        AskWitnessFixtureCase {
            adapter: "claude",
            version: "2.1.300",
            scenario: "unrelated_tool_wait",
            permission_mode: None,
            expected_observed: &["asks.unrelated_tool_keeps_ask"],
            steps: json!([
                claude_hook(0, "UserPromptSubmit", json!({
                    "session_id": "00000000-0000-4000-8000-000000002009",
                    "cwd": "/workspace/sample",
                    "hook_event_name": "UserPromptSubmit",
                    "prompt": "Read while asking."
                })),
                claude_hook(500, "PreToolUse", json!({
                    "session_id": "00000000-0000-4000-8000-000000002009",
                    "cwd": "/workspace/sample",
                    "hook_event_name": "PreToolUse",
                    "tool_name": "AskUserQuestion",
                    "tool_use_id": "toolu_ask_a45",
                    "tool_input": {
                        "questions": [{ "question": "Keep waiting?", "options": [{ "label": "Yes" }] }]
                    }
                })),
                claude_hook(1500, "PostToolUse", json!({
                    "session_id": "00000000-0000-4000-8000-000000002009",
                    "cwd": "/workspace/sample",
                    "hook_event_name": "PostToolUse",
                    "tool_name": "Read",
                    "tool_use_id": "toolu_sibling_a45",
                    "tool_input": { "file_path": "/workspace/sample/README.md" }
                })),
                {
                    "kind": "checkpoint",
                    "status": "waiting",
                    "open_ask": { "state": "present", "kind": "question", "ordinal": 1 },
                    "open_ask_event": "kept_unrelated_tool"
                }
            ]),
        },
        AskWitnessFixtureCase {
            adapter: "claude",
            version: "2.1.300",
            scenario: "error_retires_ask",
            permission_mode: None,
            expected_observed: &["asks.error_retires_ask"],
            steps: json!([
                claude_hook(0, "UserPromptSubmit", json!({
                    "session_id": "00000000-0000-4000-8000-000000002010",
                    "cwd": "/workspace/sample",
                    "hook_event_name": "UserPromptSubmit",
                    "prompt": "Ask then hit API error."
                })),
                claude_hook(500, "PreToolUse", json!({
                    "session_id": "00000000-0000-4000-8000-000000002010",
                    "cwd": "/workspace/sample",
                    "hook_event_name": "PreToolUse",
                    "tool_name": "AskUserQuestion",
                    "tool_use_id": "toolu_ask_a50",
                    "tool_input": {
                        "questions": [{ "question": "Approve step?", "options": [{ "label": "Yes" }] }]
                    }
                })),
                claude_hook(1500, "StopFailure", json!({
                    "session_id": "00000000-0000-4000-8000-000000002010",
                    "cwd": "/workspace/sample",
                    "hook_event_name": "StopFailure",
                    "error": "api_error",
                    "last_assistant_message": "API Error: Bad Request"
                })),
                {
                    "kind": "checkpoint",
                    "status": "failed",
                    "open_ask": { "state": "absent" },
                    "open_ask_event": "retired_error_turn_end"
                }
            ]),
        },
        AskWitnessFixtureCase {
            adapter: "claude",
            version: "2.1.300",
            scenario: "parked_keeps_ask",
            permission_mode: None,
            expected_observed: &["asks.parked_keeps_ask"],
            steps: json!([
                claude_hook(0, "UserPromptSubmit", json!({
                    "session_id": "00000000-0000-4000-8000-000000002011",
                    "cwd": "/workspace/sample",
                    "hook_event_name": "UserPromptSubmit",
                    "prompt": "Ask while background task runs."
                })),
                claude_hook(500, "PreToolUse", json!({
                    "session_id": "00000000-0000-4000-8000-000000002011",
                    "cwd": "/workspace/sample",
                    "hook_event_name": "PreToolUse",
                    "tool_name": "AskUserQuestion",
                    "tool_use_id": "toolu_ask_a51",
                    "tool_input": {
                        "questions": [{ "question": "Continue after build?", "options": [{ "label": "Yes" }] }]
                    }
                })),
                claude_hook(1500, "Stop", json!({
                    "session_id": "00000000-0000-4000-8000-000000002011",
                    "cwd": "/workspace/sample",
                    "hook_event_name": "Stop",
                    "stop_hook_active": false,
                    "background_tasks": [{
                        "id": "bg-1",
                        "type": "shell",
                        "status": "running",
                        "description": "cargo check"
                    }]
                })),
                {
                    "kind": "checkpoint",
                    "status": "waiting",
                    "open_ask": { "state": "present", "kind": "question", "ordinal": 1 },
                    "open_ask_event": "kept_parked_turn_end"
                }
            ]),
        },
        AskWitnessFixtureCase {
            adapter: "claude",
            version: "2.1.300",
            scenario: "resume_clears_ask",
            permission_mode: None,
            expected_observed: &["asks.resume_clears_stale_ask"],
            steps: json!([
                claude_hook(0, "UserPromptSubmit", json!({
                    "session_id": "00000000-0000-4000-8000-000000002012",
                    "cwd": "/workspace/sample",
                    "hook_event_name": "UserPromptSubmit",
                    "prompt": "Open ask before detach."
                })),
                claude_hook(500, "PreToolUse", json!({
                    "session_id": "00000000-0000-4000-8000-000000002012",
                    "cwd": "/workspace/sample",
                    "hook_event_name": "PreToolUse",
                    "tool_name": "AskUserQuestion",
                    "tool_use_id": "toolu_ask_a55",
                    "tool_input": {
                        "questions": [{ "question": "Resume later?", "options": [{ "label": "Yes" }] }]
                    }
                })),
                claude_hook(2000, "SessionStart", json!({
                    "session_id": "00000000-0000-4000-8000-000000002012",
                    "cwd": "/workspace/sample",
                    "hook_event_name": "SessionStart",
                    "source": "resume"
                })),
                {
                    "kind": "checkpoint",
                    "status": "idle",
                    "open_ask": { "state": "absent" },
                    "open_ask_event": "retired_resume"
                }
            ]),
        },
        AskWitnessFixtureCase {
            adapter: "pi",
            version: "0.84.0",
            scenario: "resume_clears_ask",
            permission_mode: None,
            expected_observed: &["asks.resume_clears_stale_ask"],
            steps: json!([
                {
                    "kind": "input",
                    "offset_ms": 0,
                    "channel": {
                        "type": "hook",
                        "event": "before_agent_start",
                        "payload": {
                            "session_id": "pi-sess-a55-resume",
                            "cwd": "/workspace/sample",
                            "prompt": "Open Pi ask before resume."
                        }
                    }
                },
                {
                    "kind": "input",
                    "offset_ms": 500,
                    "channel": {
                        "type": "hook",
                        "event": "tool_call",
                        "payload": {
                            "session_id": "pi-sess-a55-resume",
                            "cwd": "/workspace/sample",
                            "tool_name": "ask_user_question",
                            "tool_call_id": "pi-call-a55-resume",
                            "tool_input": {
                                "questions": [{ "question": "Resume Pi later?" }]
                            }
                        }
                    }
                },
                {
                    "kind": "input",
                    "offset_ms": 2000,
                    "channel": {
                        "type": "hook",
                        "event": "session_start",
                        "payload": {
                            "session_id": "pi-sess-a55-resume",
                            "cwd": "/workspace/sample",
                            "reason": "resume"
                        }
                    }
                },
                {
                    "kind": "checkpoint",
                    "status": "idle",
                    "open_ask": { "state": "absent" },
                    "open_ask_event": "retired_resume"
                }
            ]),
        },
        AskWitnessFixtureCase {
            adapter: "grok",
            version: "0.3.69",
            scenario: "resume_clears_ask",
            permission_mode: None,
            expected_observed: &["asks.resume_clears_stale_ask"],
            steps: json!([
                {
                    "kind": "input",
                    "offset_ms": 0,
                    "channel": {
                        "type": "hook",
                        "event": "UserPromptSubmit",
                        "payload": {
                            "sessionId": "grok-sess-a55-load",
                            "cwd": "/workspace/sample",
                            "prompt": "Open Grok ask before source=load resume."
                        }
                    }
                },
                {
                    "kind": "input",
                    "offset_ms": 500,
                    "channel": {
                        "type": "hook",
                        "event": "Notification",
                        "payload": {
                            "sessionId": "grok-sess-a55-load",
                            "cwd": "/workspace/sample",
                            "notificationType": "permission_prompt",
                            "message": "Tool permission requested",
                            "promptId": "grok-p-load"
                        }
                    }
                },
                {
                    "kind": "input",
                    "offset_ms": 2000,
                    "channel": {
                        "type": "hook",
                        "event": "SessionStart",
                        "payload": {
                            "sessionId": "grok-sess-a55-load",
                            "cwd": "/workspace/sample",
                            "source": "load"
                        }
                    }
                },
                {
                    "kind": "checkpoint",
                    "status": "idle",
                    "open_ask": { "state": "absent" },
                    "open_ask_event": "retired_resume"
                }
            ]),
        },
        AskWitnessFixtureCase {
            adapter: "claude",
            version: "2.1.300",
            scenario: "detail_free_question",
            permission_mode: None,
            expected_observed: &["asks.detail_free_question_waits"],
            steps: json!([
                claude_hook(0, "UserPromptSubmit", json!({
                    "session_id": "00000000-0000-4000-8000-000000002013",
                    "cwd": "/workspace/sample",
                    "hook_event_name": "UserPromptSubmit",
                    "prompt": "Open a detail-free question."
                })),
                claude_hook(1000, "PreToolUse", json!({
                    "session_id": "00000000-0000-4000-8000-000000002013",
                    "cwd": "/workspace/sample",
                    "hook_event_name": "PreToolUse",
                    "tool_name": "AskUserQuestion",
                    "tool_use_id": "toolu_bare_a72",
                    "tool_input": {}
                })),
                {
                    "kind": "checkpoint",
                    "status": "waiting",
                    "open_ask": { "state": "present", "kind": "question", "ordinal": 1 },
                    "ask_detail_present": false
                }
            ]),
        },
        AskWitnessFixtureCase {
            adapter: "claude",
            version: "2.1.300",
            scenario: "question_waiting",
            permission_mode: None,
            expected_observed: &[
                "asks.question_waiting",
                "asks.question_context_shown",
                "asks.question_options_shown",
            ],
            steps: json!([
                claude_hook(0, "UserPromptSubmit", json!({
                    "session_id": "00000000-0000-4000-8000-000000002022",
                    "cwd": "/workspace/sample",
                    "hook_event_name": "UserPromptSubmit",
                    "prompt": "Pick a layout."
                })),
                {
                    "kind": "input",
                    "offset_ms": 500,
                    "channel": {
                        "type": "transcript",
                        "path": "projects/sample/00000000-0000-4000-8000-000000002022.jsonl",
                        "rows": [{
                            "type": "assistant",
                            "message": {
                                "role": "assistant",
                                "content": [{
                                    "type": "text",
                                    "text": "I compared the current and flat layouts."
                                }]
                            }
                        }]
                    }
                },
                claude_hook(1000, "PreToolUse", json!({
                    "session_id": "00000000-0000-4000-8000-000000002022",
                    "cwd": "/workspace/sample",
                    "hook_event_name": "PreToolUse",
                    "transcript_path": "{{provider_home}}/projects/sample/00000000-0000-4000-8000-000000002022.jsonl",
                    "tool_name": "AskUserQuestion",
                    "tool_use_id": "toolu_ask_a18_a19",
                    "tool_input": {
                        "questions": [{
                            "question": "Which layout should I use?",
                            "options": [
                                { "label": "Alpha", "description": "Keep current layout." },
                                { "label": "Beta", "description": "Use flat layout." }
                            ]
                        }]
                    }
                })),
                {
                    "kind": "checkpoint",
                    "status": "waiting",
                    "listed_asks": [{
                        "ordinal": 1,
                        "kind": "question",
                        "delivery": "blocking",
                        "detail": "Which layout should I use?",
                        "context": "I compared the current and flat layouts.",
                        "questions": [{
                            "question": "Which layout should I use?",
                            "options": [
                                { "label": "Alpha", "description": "Keep current layout." },
                                { "label": "Beta", "description": "Use flat layout." }
                            ]
                        }]
                    }]
                }
            ]),
        },
        AskWitnessFixtureCase {
            adapter: "codex",
            version: "0.163.0",
            scenario: "question_waiting",
            permission_mode: None,
            expected_observed: &["asks.question_waiting", "asks.question_options_shown"],
            steps: json!([
                codex_hook(0, "UserPromptSubmit", json!({
                    "session_id": "019a0000-0000-7000-8000-000000002023",
                    "turn_id": "turn-q-codex",
                    "transcript_path": null,
                    "cwd": "/workspace/sample",
                    "hook_event_name": "UserPromptSubmit",
                    "model": "gpt-5.5-codex",
                    "permission_mode": "default",
                    "prompt": "Pick a route."
                })),
                codex_hook(1000, "PreToolUse", json!({
                    "session_id": "019a0000-0000-7000-8000-000000002023",
                    "turn_id": "turn-q-codex",
                    "transcript_path": null,
                    "cwd": "/workspace/sample",
                    "hook_event_name": "PreToolUse",
                    "model": "gpt-5.5-codex",
                    "permission_mode": "default",
                    "tool_name": "request_user_input",
                    "tool_use_id": "call_q_a19_codex",
                    "tool_input": {
                        "questions": [{
                            "id": "route",
                            "header": "Route",
                            "question": "Pick a path?",
                            "options": [
                                { "label": "Blue", "description": "Safer rollout." },
                                { "label": "Green", "description": "Faster rollout." }
                            ]
                        }]
                    }
                })),
                {
                    "kind": "checkpoint",
                    "status": "waiting",
                    "listed_asks": [{
                        "ordinal": 1,
                        "kind": "question",
                        "delivery": "blocking",
                        "detail": "Pick a path?",
                        "questions": [{
                            "question": "Pick a path?",
                            "options": [
                                { "label": "Blue", "description": "Safer rollout." },
                                { "label": "Green", "description": "Faster rollout." }
                            ]
                        }]
                    }]
                }
            ]),
        },
        AskWitnessFixtureCase {
            adapter: "codex",
            version: "0.163.0",
            scenario: "auto_review_permission",
            permission_mode: Some("auto"),
            expected_observed: &["asks.auto_review_settles"],
            steps: json!([
                {
                    "kind": "input",
                    "offset_ms": 0,
                    "channel": {
                        "type": "session_file",
                        "path": "sessions/2026/10/09/rollout-2026-10-09T12-00-00-019a0000-0000-7000-8000-000000002024.jsonl",
                        "rows": [{
                            "timestamp": "2026-10-09T12:00:01Z",
                            "type": "response_item",
                            "payload": {
                                "type": "custom_tool_call",
                                "name": "exec",
                                "call_id": "call_auto_a11",
                                "input": "echo ok"
                            }
                        }]
                    }
                },
                codex_hook(0, "UserPromptSubmit", json!({
                    "session_id": "019a0000-0000-7000-8000-000000002024",
                    "turn_id": "turn-auto-1",
                    "transcript_path": "{{provider_home}}/sessions/2026/10/09/rollout-2026-10-09T12-00-00-019a0000-0000-7000-8000-000000002024.jsonl",
                    "cwd": "/workspace/sample",
                    "hook_event_name": "UserPromptSubmit",
                    "model": "gpt-5.5-codex",
                    "permission_mode": "auto",
                    "prompt": "Run the auto-reviewed script."
                })),
                codex_hook(1000, "PermissionRequest", json!({
                    "session_id": "019a0000-0000-7000-8000-000000002024",
                    "turn_id": "turn-auto-1",
                    "transcript_path": "{{provider_home}}/sessions/2026/10/09/rollout-2026-10-09T12-00-00-019a0000-0000-7000-8000-000000002024.jsonl",
                    "cwd": "/workspace/sample",
                    "hook_event_name": "PermissionRequest",
                    "model": "gpt-5.5-codex",
                    "permission_mode": "auto",
                    "tool_name": "Bash",
                    "tool_input": { "command": "echo ok" }
                })),
                {
                    "kind": "input",
                    "offset_ms": 2000,
                    "channel": {
                        "type": "session_file",
                        "path": "sessions/2026/10/09/rollout-2026-10-09T12-00-00-019a0000-0000-7000-8000-000000002024.jsonl",
                        "rows": [{
                            "timestamp": "2026-10-09T12:00:02Z",
                            "type": "response_item",
                            "payload": {
                                "type": "custom_tool_call_output",
                                "call_id": "call_auto_a11",
                                "output": "Script completed\nWall time 0.1s\nOutput:\nok"
                            }
                        }]
                    }
                },
                {
                    "kind": "checkpoint",
                    "offset_ms": 65000,
                    "status": "running",
                    "permission_settled": true
                }
            ]),
        },
        AskWitnessFixtureCase {
            adapter: "claude",
            version: "2.1.300",
            scenario: "untrusted_folder",
            permission_mode: None,
            expected_observed: &["asks.untrusted_folder_guidance"],
            steps: json!([
                staged_file(0, None, ".claude.json", "{}\n"),
                {
                    "kind": "checkpoint",
                    "folder_trust": {
                        "state": "undecided",
                        "answer_location": "/workspace/sample"
                    }
                }
            ]),
        },
        AskWitnessFixtureCase {
            adapter: "codex",
            version: "0.163.0",
            scenario: "untrusted_folder",
            permission_mode: None,
            expected_observed: &["asks.untrusted_folder_guidance"],
            steps: json!([
                staged_file(
                    0,
                    None,
                    "config.toml",
                    "[projects.\"{{workspace}}\"]\ntrust_level = \"untrusted\"\n",
                ),
                {
                    "kind": "checkpoint",
                    "folder_trust": {
                        "state": "restricted",
                        "answer_location": "/workspace/sample"
                    }
                }
            ]),
        },
        AskWitnessFixtureCase {
            adapter: "codex",
            version: "0.163.1",
            scenario: "untrusted_folder",
            permission_mode: None,
            expected_observed: &["asks.untrusted_folder_guidance"],
            steps: json!([
                staged_file(0, Some("workspace"), ".git/HEAD", "ref: refs/heads/main\n"),
                staged_file(0, None, "config.toml", ""),
                {
                    "kind": "checkpoint",
                    "folder_trust": {
                        "state": "undecided",
                        "answer_location": "/workspace/sample"
                    }
                }
            ]),
        },
        AskWitnessFixtureCase {
            adapter: "antigravity",
            version: "1.5.25",
            scenario: "untrusted_folder",
            permission_mode: None,
            expected_observed: &["asks.untrusted_folder_guidance"],
            steps: json!([
                staged_file(0, None, "settings.json", "{\"trustedWorkspaces\": []}\n"),
                {
                    "kind": "checkpoint",
                    "folder_trust": {
                        "state": "undecided",
                        "answer_location": "/workspace/sample"
                    }
                }
            ]),
        },
        AskWitnessFixtureCase {
            adapter: "antigravity",
            version: "1.5.25",
            scenario: "permission_waiting",
            permission_mode: None,
            expected_observed: &["asks.shell_permission_listed"],
            steps: json!([
                {
                    "kind": "input",
                    "offset_ms": 0,
                    "channel": {
                        "type": "hook",
                        "event": "PreInvocation",
                        "payload": {
                            "conversationId": "00000000-0000-4000-8000-000000003103",
                            "workspacePaths": ["/workspace/sample"],
                            "modelName": "gemini-4-neon-low",
                            "lastUserInput": "Run echo ok.",
                            "hookEventName": "PreInvocation",
                            "cwd": "/workspace/sample",
                            "invocationNum": 0,
                            "initialNumSteps": 1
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
                            "session_id": "00000000-0000-4000-8000-000000003103",
                            "conversation_id": "00000000-0000-4000-8000-000000003103",
                            "model": {
                                "id": "Gemini 4 Neon (Low)",
                                "display_name": "Gemini 4 Neon (Low)",
                                "effort": "low"
                            },
                            "workspace": {
                                "current_dir": "/workspace/sample",
                                "project_dir": "/workspace/sample"
                            },
                            "version": "1.5.25",
                            "product": "antigravity",
                            "agent_state": "tool_use",
                            "tool_confirmation_pending": true
                        }
                    }
                },
                {
                    "kind": "checkpoint",
                    "status": "waiting",
                    "open_ask": { "state": "present", "kind": "permission", "ordinal": 1 },
                    "listed_asks": [{
                        "ordinal": 1,
                        "kind": "permission",
                        "delivery": "blocking"
                    }]
                }
            ]),
        },
        AskWitnessFixtureCase {
            adapter: "grok",
            version: "2.0.7",
            scenario: "untrusted_folder",
            permission_mode: None,
            expected_observed: &["asks.untrusted_folder_guidance"],
            steps: json!([
                staged_file(0, None, "trusted_folders.toml", ""),
                {
                    "kind": "checkpoint",
                    "folder_trust": {
                        "state": "undecided",
                        "answer_location": "/workspace/sample"
                    }
                }
            ]),
        },
        AskWitnessFixtureCase {
            adapter: "qoder",
            version: "0.1.33",
            scenario: "untrusted_folder",
            permission_mode: None,
            expected_observed: &["asks.untrusted_folder_guidance"],
            steps: json!([
                staged_file(0, None, "settings.json", "{}\n"),
                {
                    "kind": "checkpoint",
                    "folder_trust": {
                        "state": "undecided",
                        "answer_location": "/workspace/sample"
                    }
                }
            ]),
        },
        AskWitnessFixtureCase {
            adapter: "codex",
            version: "0.163.0",
            scenario: "untrusted_hooks",
            permission_mode: None,
            expected_observed: &["asks.hook_trust_consent"],
            steps: json!([
                staged_file(0, None, "config.toml", &codex_untrusted_hooks_toml()),
                {
                    "kind": "checkpoint",
                    "hook_trust": {
                        "state": "hooks_untrusted",
                        "hooks": "SessionStart, UserPromptSubmit, SubagentStart, SubagentStop, Stop, PermissionRequest, PreToolUse, PostToolUse, PreCompact, PostCompact",
                        "fix": "run /hooks inside codex and trust the RimZ hooks",
                        "choice": "choose \"Trust all and continue\""
                    }
                }
            ]),
        },
        AskWitnessFixtureCase {
            adapter: "hermes",
            version: "0.22.2",
            scenario: "untrusted_hooks",
            permission_mode: None,
            expected_observed: &["asks.hook_trust_consent"],
            steps: json!([
                staged_file(0, None, "config.yaml", &hermes_installed_hooks_yaml()),
                {
                    "kind": "checkpoint",
                    "hook_trust": {
                        "state": "hooks_untrusted",
                        "hooks": "on_session_start, on_session_reset, pre_llm_call, post_tool_call, on_session_end, post_api_request, on_human_input_request, on_human_input_resolved, subagent_start, subagent_stop",
                        "fix": "launch hermes in a terminal and answer y to each RimZ hook prompt",
                        "choice": "answer y to each RimZ hook prompt"
                    }
                }
            ]),
        },
    ]
}

#[test]
fn ask_witness_kinds_observe_through_fixture_replay() {
    let dir = TempDir::new().unwrap();
    let cases = ask_witness_fixture_cases();
    for case in &cases {
        write_fixture_sample_with_mode(
            dir.path(),
            case.adapter,
            case.version,
            case.scenario,
            case.permission_mode,
            case.steps.clone(),
        );
    }

    let loaded = corpus_from(dir.path()).expect("ask witness fixture corpus loads");
    let report = build_report(&loaded).expect("ask witness fixture corpus replays");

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
            "ask fixture `{} {} {}` had unmet checkpoints: {:#?}",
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
fn ask_witness_failing_evidence_leaves_elements_untested() {
    let claude_hook = |offset_ms: u32, event: &str, payload: Value| {
        json!({
            "kind": "input",
            "offset_ms": offset_ms,
            "channel": { "type": "hook", "event": event, "payload": payload }
        })
    };
    let codex_hook = |offset_ms: u32, event: &str, payload: Value| {
        json!({
            "kind": "input",
            "offset_ms": offset_ms,
            "channel": { "type": "hook", "event": event, "payload": payload }
        })
    };
    let staged_file = |offset_ms: u32, root: Option<&str>, path: &str, content: &str| {
        let mut channel = json!({
            "type": "file",
            "path": path,
            "content": content
        });
        if let Some(root) = root {
            channel["root"] = json!(root);
        }
        json!({
            "kind": "input",
            "offset_ms": offset_ms,
            "channel": channel
        })
    };

    let cases: Vec<(&str, &str, &str, &str, Value)> = vec![
        (
            "claude",
            "2.1.301",
            "ask_answered",
            "asks.waiting_clears",
            json!([
                claude_hook(0, "UserPromptSubmit", json!({
                    "session_id": "00000000-0000-4000-8000-000000003001",
                    "cwd": "/workspace/sample",
                    "hook_event_name": "UserPromptSubmit",
                    "prompt": "No ask opened."
                })),
                claude_hook(1000, "Stop", json!({
                    "session_id": "00000000-0000-4000-8000-000000003001",
                    "cwd": "/workspace/sample",
                    "hook_event_name": "Stop",
                    "stop_hook_active": false,
                    "last_assistant_message": "Done."
                })),
                {
                    "kind": "checkpoint",
                    "status": "success",
                    "open_ask": { "state": "absent" },
                    "open_ask_event": "none"
                }
            ]),
        ),
        (
            "claude",
            "2.1.302",
            "ask_answered",
            "asks.waiting_clears",
            json!([
                claude_hook(0, "UserPromptSubmit", json!({
                    "session_id": "00000000-0000-4000-8000-000000003002",
                    "cwd": "/workspace/sample",
                    "hook_event_name": "UserPromptSubmit",
                    "prompt": "Open ask and never answer."
                })),
                claude_hook(500, "PreToolUse", json!({
                    "session_id": "00000000-0000-4000-8000-000000003002",
                    "cwd": "/workspace/sample",
                    "hook_event_name": "PreToolUse",
                    "tool_name": "AskUserQuestion",
                    "tool_use_id": "toolu_unanswered",
                    "tool_input": { "questions": [{ "question": "Proceed?" }] }
                })),
                {
                    "kind": "checkpoint",
                    "status": "waiting",
                    "open_ask": { "state": "present", "kind": "question", "ordinal": 1 },
                    "open_ask_event": "none"
                }
            ]),
        ),
        (
            "claude",
            "2.1.317",
            "ask_answered",
            "asks.waiting_clears",
            json!([
                claude_hook(0, "UserPromptSubmit", json!({
                    "session_id": "00000000-0000-4000-8000-000000006317",
                    "cwd": "/workspace/sample",
                    "hook_event_name": "UserPromptSubmit",
                    "prompt": "Ask 1 retires before ask 2 waits."
                })),
                claude_hook(500, "PreToolUse", json!({
                    "session_id": "00000000-0000-4000-8000-000000006317",
                    "cwd": "/workspace/sample",
                    "hook_event_name": "PreToolUse",
                    "tool_name": "AskUserQuestion",
                    "tool_use_id": "toolu_early_cleared_1",
                    "tool_input": { "questions": [{ "question": "Early?" }] }
                })),
                claude_hook(1000, "PostToolUse", json!({
                    "session_id": "00000000-0000-4000-8000-000000006317",
                    "cwd": "/workspace/sample",
                    "hook_event_name": "PostToolUse",
                    "tool_name": "AskUserQuestion",
                    "tool_use_id": "toolu_early_cleared_1",
                    "tool_response": { "answers": { "Early?": "Yes" } }
                })),
                {
                    "kind": "checkpoint",
                    "status": "running",
                    "open_ask": { "state": "absent" },
                    "open_ask_event": "retired_other",
                    "retired_ask_ordinal": 1
                },
                claude_hook(1500, "PreToolUse", json!({
                    "session_id": "00000000-0000-4000-8000-000000006317",
                    "cwd": "/workspace/sample",
                    "hook_event_name": "PreToolUse",
                    "tool_name": "AskUserQuestion",
                    "tool_use_id": "toolu_late_waiting_2",
                    "tool_input": { "questions": [{ "question": "Still waiting?" }] }
                })),
                {
                    "kind": "checkpoint",
                    "status": "waiting",
                    "open_ask": { "state": "present", "kind": "question", "ordinal": 2 },
                    "open_ask_event": "none"
                }
            ]),
        ),
        (
            "claude",
            "2.1.321",
            "ask_answered",
            "asks.waiting_clears",
            json!([
                claude_hook(0, "UserPromptSubmit", json!({
                    "session_id": "00000000-0000-4000-8000-000000006321",
                    "cwd": "/workspace/sample",
                    "hook_event_name": "UserPromptSubmit",
                    "prompt": "Wait checkpoint for ask 1 then cleared checkpoint for unwaited ask 2."
                })),
                claude_hook(500, "PreToolUse", json!({
                    "session_id": "00000000-0000-4000-8000-000000006321",
                    "cwd": "/workspace/sample",
                    "hook_event_name": "PreToolUse",
                    "tool_name": "AskUserQuestion",
                    "tool_use_id": "toolu_waited_1",
                    "tool_input": { "questions": [{ "question": "First?" }] }
                })),
                {
                    "kind": "checkpoint",
                    "status": "waiting",
                    "open_ask": { "state": "present", "kind": "question", "ordinal": 1 },
                    "open_ask_event": "none"
                },
                claude_hook(1000, "PostToolUse", json!({
                    "session_id": "00000000-0000-4000-8000-000000006321",
                    "cwd": "/workspace/sample",
                    "hook_event_name": "PostToolUse",
                    "tool_name": "AskUserQuestion",
                    "tool_use_id": "toolu_waited_1",
                    "tool_response": { "answers": { "First?": "Yes" } }
                })),
                claude_hook(1500, "PreToolUse", json!({
                    "session_id": "00000000-0000-4000-8000-000000006321",
                    "cwd": "/workspace/sample",
                    "hook_event_name": "PreToolUse",
                    "tool_name": "AskUserQuestion",
                    "tool_use_id": "toolu_unwaited_2",
                    "tool_input": { "questions": [{ "question": "Second?" }] }
                })),
                claude_hook(2000, "PostToolUse", json!({
                    "session_id": "00000000-0000-4000-8000-000000006321",
                    "cwd": "/workspace/sample",
                    "hook_event_name": "PostToolUse",
                    "tool_name": "AskUserQuestion",
                    "tool_use_id": "toolu_unwaited_2",
                    "tool_response": { "answers": { "Second?": "Yes" } }
                })),
                {
                    "kind": "checkpoint",
                    "status": "running",
                    "open_ask": { "state": "absent" },
                    "open_ask_event": "retired_other",
                    "retired_ask_ordinal": 2
                }
            ]),
        ),
        (
            "codex",
            "0.163.6",
            "ask_answered",
            "asks.waiting_clears",
            json!([
                codex_hook(0, "UserPromptSubmit", json!({
                    "session_id": "019a0000-0000-7000-8000-000000006008",
                    "turn_id": "turn-1",
                    "transcript_path": null,
                    "cwd": "/workspace/sample",
                    "hook_event_name": "UserPromptSubmit",
                    "model": "gpt-5.5-codex",
                    "permission_mode": "default",
                    "prompt": "Queue async question then block."
                })),
                codex_hook(500, "PostToolUse", json!({
                    "session_id": "019a0000-0000-7000-8000-000000006008",
                    "turn_id": "turn-1",
                    "transcript_path": null,
                    "cwd": "/workspace/sample",
                    "hook_event_name": "PostToolUse",
                    "model": "gpt-5.5-codex",
                    "permission_mode": "default",
                    "tool_name": "request_user_input_async",
                    "tool_use_id": "call_async_s64",
                    "tool_input": {
                        "questions": [{ "title": "Async question?", "options": ["Yes", "No"] }]
                    },
                    "tool_response": "{\"accepted\":true}"
                })),
                {
                    "kind": "checkpoint",
                    "status": "running",
                    "open_ask": { "state": "absent" },
                    "open_ask_event": "none"
                },
                codex_hook(1000, "PermissionRequest", json!({
                    "session_id": "019a0000-0000-7000-8000-000000006008",
                    "turn_id": "turn-1",
                    "transcript_path": null,
                    "cwd": "/workspace/sample",
                    "hook_event_name": "PermissionRequest",
                    "model": "gpt-5.5-codex",
                    "permission_mode": "default",
                    "tool_name": "Bash",
                    "tool_input": { "command": "echo hi" }
                })),
                {
                    "kind": "checkpoint",
                    "status": "waiting",
                    "open_ask": { "state": "present", "kind": "permission", "ordinal": 2 },
                    "open_ask_event": "none"
                }
            ]),
        ),
        (
            "antigravity",
            "1.5.25",
            "permission_waiting",
            "asks.shell_permission_listed",
            json!([
                {
                    "kind": "input",
                    "offset_ms": 0,
                    "channel": {
                        "type": "hook",
                        "event": "PreInvocation",
                        "payload": {
                            "conversationId": "00000000-0000-4000-8000-000000003003",
                            "workspacePaths": ["/workspace/sample"],
                            "modelName": "gemini-4-neon-low",
                            "lastUserInput": "Run echo ok.",
                            "hookEventName": "PreInvocation",
                            "cwd": "/workspace/sample",
                            "invocationNum": 0,
                            "initialNumSteps": 1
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
                            "session_id": "00000000-0000-4000-8000-000000003003",
                            "conversation_id": "00000000-0000-4000-8000-000000003003",
                            "model": {
                                "id": "Gemini 4 Neon (Low)",
                                "display_name": "Gemini 4 Neon (Low)",
                                "effort": "low"
                            },
                            "workspace": {
                                "current_dir": "/workspace/sample",
                                "project_dir": "/workspace/sample"
                            },
                            "version": "1.5.25",
                            "product": "antigravity",
                            "agent_state": "idle",
                            "tool_confirmation_pending": true
                        }
                    }
                },
                {
                    "kind": "checkpoint",
                    "status": "waiting",
                    "open_ask": { "state": "absent" },
                    "listed_asks": []
                }
            ]),
        ),
        (
            "antigravity",
            "1.5.26",
            "permission_waiting",
            "asks.shell_permission_listed",
            json!([
                {
                    "kind": "input",
                    "offset_ms": 0,
                    "channel": {
                        "type": "hook",
                        "event": "PreInvocation",
                        "payload": {
                            "conversationId": "00000000-0000-4000-8000-000000003026",
                            "workspacePaths": ["/workspace/sample"],
                            "modelName": "gemini-4-neon-low",
                            "lastUserInput": "Finish before statusline confirmation.",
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
                        "type": "hook",
                        "event": "Stop",
                        "payload": {
                            "conversationId": "00000000-0000-4000-8000-000000003026",
                            "workspacePaths": ["/workspace/sample"],
                            "hookEventName": "Stop",
                            "cwd": "/workspace/sample",
                            "fullyIdle": true,
                            "terminationReason": "NO_TOOL_CALL"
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
                            "session_id": "00000000-0000-4000-8000-000000003026",
                            "conversation_id": "00000000-0000-4000-8000-000000003026",
                            "model": {
                                "id": "Gemini 4 Neon (Low)",
                                "display_name": "Gemini 4 Neon (Low)",
                                "effort": "low"
                            },
                            "workspace": {
                                "current_dir": "/workspace/sample",
                                "project_dir": "/workspace/sample"
                            },
                            "version": "1.5.26",
                            "product": "antigravity",
                            "agent_state": "tool_use",
                            "tool_confirmation_pending": true
                        }
                    }
                },
                {
                    "kind": "checkpoint",
                    "status": "success",
                    "open_ask": { "state": "absent" },
                    "listed_asks": []
                }
            ]),
        ),
        (
            "claude",
            "2.1.301",
            "edit_permission",
            "asks.edit_permission_listed",
            json!([
                claude_hook(0, "UserPromptSubmit", json!({
                    "session_id": "00000000-0000-4000-8000-000000003004",
                    "cwd": "/workspace/sample",
                    "hook_event_name": "UserPromptSubmit",
                    "prompt": "Question instead of edit permission."
                })),
                claude_hook(500, "PreToolUse", json!({
                    "session_id": "00000000-0000-4000-8000-000000003004",
                    "cwd": "/workspace/sample",
                    "hook_event_name": "PreToolUse",
                    "tool_name": "AskUserQuestion",
                    "tool_use_id": "toolu_wrong_kind",
                    "tool_input": { "questions": [{ "question": "Edit README?" }] }
                })),
                {
                    "kind": "checkpoint",
                    "status": "waiting",
                    "listed_asks": [{
                        "ordinal": 1,
                        "kind": "question",
                        "delivery": "blocking",
                        "detail": "Edit README?"
                    }]
                }
            ]),
        ),
        (
            "claude",
            "2.1.301",
            "network_permission",
            "asks.network_permission_listed",
            json!([
                claude_hook(0, "UserPromptSubmit", json!({
                    "session_id": "00000000-0000-4000-8000-000000003005",
                    "cwd": "/workspace/sample",
                    "hook_event_name": "UserPromptSubmit",
                    "prompt": "Plan approval instead of network permission."
                })),
                claude_hook(1000, "PreToolUse", json!({
                    "session_id": "00000000-0000-4000-8000-000000003005",
                    "cwd": "/workspace/sample",
                    "hook_event_name": "PreToolUse",
                    "tool_name": "ExitPlanMode",
                    "tool_use_id": "toolu_plan_wrong_a4",
                    "tool_input": { "plan": "1. Check URL" }
                })),
                {
                    "kind": "checkpoint",
                    "status": "waiting",
                    "listed_asks": [{
                        "ordinal": 1,
                        "kind": "plan_approval",
                        "delivery": "blocking",
                        "detail": "Requesting plan approval:"
                    }]
                }
            ]),
        ),
        (
            "claude",
            "2.1.301",
            "plan_approval",
            "asks.plan_approval_waiting",
            json!([
                claude_hook(0, "UserPromptSubmit", json!({
                    "session_id": "00000000-0000-4000-8000-000000003006",
                    "cwd": "/workspace/sample",
                    "hook_event_name": "UserPromptSubmit",
                    "prompt": "Permission instead of plan."
                })),
                claude_hook(500, "PermissionRequest", json!({
                    "session_id": "00000000-0000-4000-8000-000000003006",
                    "cwd": "/workspace/sample",
                    "hook_event_name": "PermissionRequest",
                    "tool_name": "Bash",
                    "tool_input": { "command": "echo plan" }
                })),
                {
                    "kind": "checkpoint",
                    "status": "waiting",
                    "listed_asks": [{
                        "ordinal": 1,
                        "kind": "permission",
                        "delivery": "blocking",
                        "detail": "Bash: echo plan"
                    }]
                }
            ]),
        ),
        (
            "claude",
            "2.1.301",
            "multi_question",
            "asks.extra_questions_count",
            json!([
                claude_hook(0, "UserPromptSubmit", json!({
                    "session_id": "00000000-0000-4000-8000-000000003007",
                    "cwd": "/workspace/sample",
                    "hook_event_name": "UserPromptSubmit",
                    "prompt": "Single question only."
                })),
                claude_hook(500, "PreToolUse", json!({
                    "session_id": "00000000-0000-4000-8000-000000003007",
                    "cwd": "/workspace/sample",
                    "hook_event_name": "PreToolUse",
                    "tool_name": "AskUserQuestion",
                    "tool_use_id": "toolu_single_q",
                    "tool_input": {
                        "questions": [{ "question": "Only one?", "options": [{ "label": "Yes" }] }]
                    }
                })),
                {
                    "kind": "checkpoint",
                    "status": "waiting",
                    "open_ask": { "state": "present", "kind": "question", "ordinal": 1 },
                    "extra_questions": 0
                }
            ]),
        ),
        (
            "codex",
            "0.163.1",
            "queued_questions",
            "asks.queued_questions_listed",
            json!([
                codex_hook(0, "UserPromptSubmit", json!({
                    "session_id": "019a0000-0000-7000-8000-000000003008",
                    "turn_id": "turn-async-neg",
                    "transcript_path": null,
                    "cwd": "/workspace/sample",
                    "hook_event_name": "UserPromptSubmit",
                    "model": "gpt-5.5-codex",
                    "permission_mode": "default",
                    "prompt": "Async question rejected."
                })),
                codex_hook(1000, "PostToolUse", json!({
                    "session_id": "019a0000-0000-7000-8000-000000003008",
                    "turn_id": "turn-async-neg",
                    "transcript_path": null,
                    "cwd": "/workspace/sample",
                    "hook_event_name": "PostToolUse",
                    "model": "gpt-5.5-codex",
                    "permission_mode": "default",
                    "tool_name": "request_user_input_async",
                    "tool_use_id": "call_async_neg",
                    "tool_input": {
                        "questions": [{ "title": "Not accepted?", "options": ["Yes"] }]
                    },
                    "tool_response": "{\"accepted\":false}"
                })),
                {
                    "kind": "checkpoint",
                    "status": "running",
                    "queued_asks": [],
                    "listed_asks": []
                }
            ]),
        ),
        (
            "claude",
            "2.1.301",
            "turn_ends",
            "asks.plain_reply_not_ask",
            json!([
                claude_hook(0, "UserPromptSubmit", json!({
                    "session_id": "00000000-0000-4000-8000-000000003009",
                    "cwd": "/workspace/sample",
                    "hook_event_name": "UserPromptSubmit",
                    "prompt": "Ends in a question."
                })),
                claude_hook(500, "PreToolUse", json!({
                    "session_id": "00000000-0000-4000-8000-000000003009",
                    "cwd": "/workspace/sample",
                    "hook_event_name": "PreToolUse",
                    "tool_name": "AskUserQuestion",
                    "tool_use_id": "toolu_a25_neg",
                    "tool_input": { "questions": [{ "question": "Need more info?" }] }
                })),
                {
                    "kind": "checkpoint",
                    "status": "waiting",
                    "open_ask": { "state": "present", "kind": "question", "ordinal": 1 }
                }
            ]),
        ),
        (
            "claude",
            "2.1.301",
            "unrelated_tool_wait",
            "asks.unrelated_tool_keeps_ask",
            json!([
                claude_hook(0, "UserPromptSubmit", json!({
                    "session_id": "00000000-0000-4000-8000-000000003010",
                    "cwd": "/workspace/sample",
                    "hook_event_name": "UserPromptSubmit",
                    "prompt": "No later input after ask."
                })),
                claude_hook(500, "PreToolUse", json!({
                    "session_id": "00000000-0000-4000-8000-000000003010",
                    "cwd": "/workspace/sample",
                    "hook_event_name": "PreToolUse",
                    "tool_name": "AskUserQuestion",
                    "tool_use_id": "toolu_a45_no_input",
                    "tool_input": { "questions": [{ "question": "Wait?" }] }
                })),
                {
                    "kind": "checkpoint",
                    "status": "waiting",
                    "open_ask": { "state": "present", "kind": "question", "ordinal": 1 },
                    "open_ask_event": "none"
                }
            ]),
        ),
        (
            "claude",
            "2.1.302",
            "unrelated_tool_wait",
            "asks.unrelated_tool_keeps_ask",
            json!([
                claude_hook(0, "UserPromptSubmit", json!({
                    "session_id": "00000000-0000-4000-8000-000000003011",
                    "cwd": "/workspace/sample",
                    "hook_event_name": "UserPromptSubmit",
                    "prompt": "Keyless ask cleared by tool."
                })),
                claude_hook(500, "PermissionRequest", json!({
                    "session_id": "00000000-0000-4000-8000-000000003011",
                    "cwd": "/workspace/sample",
                    "hook_event_name": "PermissionRequest",
                    "tool_name": "Bash",
                    "tool_input": { "command": "echo hi" }
                })),
                claude_hook(1500, "PostToolUse", json!({
                    "session_id": "00000000-0000-4000-8000-000000003011",
                    "cwd": "/workspace/sample",
                    "hook_event_name": "PostToolUse",
                    "tool_name": "Read",
                    "tool_use_id": "toolu_read_keyless",
                    "tool_input": { "file_path": "/workspace/sample/README.md" }
                })),
                {
                    "kind": "checkpoint",
                    "status": "running",
                    "open_ask": { "state": "absent" },
                    "open_ask_event": "retired_other"
                }
            ]),
        ),
        (
            "claude",
            "2.1.303",
            "unrelated_tool_wait",
            "asks.unrelated_tool_keeps_ask",
            json!([
                claude_hook(0, "UserPromptSubmit", json!({
                    "session_id": "00000000-0000-4000-8000-000000003012",
                    "cwd": "/workspace/sample",
                    "hook_event_name": "UserPromptSubmit",
                    "prompt": "Ask resolved in transcript."
                })),
                claude_hook(500, "PreToolUse", json!({
                    "session_id": "00000000-0000-4000-8000-000000003012",
                    "cwd": "/workspace/sample",
                    "hook_event_name": "PreToolUse",
                    "tool_name": "AskUserQuestion",
                    "tool_use_id": "toolu_resolved_a45",
                    "tool_input": { "questions": [{ "question": "Proceed?" }] }
                })),
                {
                    "kind": "input",
                    "offset_ms": 1000,
                    "channel": {
                        "type": "transcript",
                        "path": "projects/sample/00000000-0000-4000-8000-000000003012.jsonl",
                        "rows": [{
                            "type": "user",
                            "message": {
                                "role": "user",
                                "content": [{
                                    "type": "tool_result",
                                    "tool_use_id": "toolu_resolved_a45",
                                    "content": "Yes"
                                }]
                            }
                        }]
                    }
                },
                claude_hook(1500, "PostToolUse", json!({
                    "session_id": "00000000-0000-4000-8000-000000003012",
                    "cwd": "/workspace/sample",
                    "hook_event_name": "PostToolUse",
                    "tool_name": "Read",
                    "tool_use_id": "toolu_sibling_after_resolve",
                    "transcript_path": "{{provider_home}}/projects/sample/00000000-0000-4000-8000-000000003012.jsonl",
                    "tool_input": { "file_path": "/workspace/sample/README.md" }
                })),
                {
                    "kind": "checkpoint",
                    "status": "running",
                    "open_ask": { "state": "absent" },
                    "open_ask_event": "retired_other",
                    "retired_ask_ordinal": 1
                }
            ]),
        ),
        (
            "claude",
            "2.1.304",
            "unrelated_tool_wait",
            "asks.unrelated_tool_keeps_ask",
            json!([
                claude_hook(0, "UserPromptSubmit", json!({
                    "session_id": "00000000-0000-4000-8000-000000006004",
                    "cwd": "/workspace/sample",
                    "hook_event_name": "UserPromptSubmit",
                    "prompt": "Keyless permission then compaction."
                })),
                claude_hook(500, "PermissionRequest", json!({
                    "session_id": "00000000-0000-4000-8000-000000006004",
                    "cwd": "/workspace/sample",
                    "hook_event_name": "PermissionRequest",
                    "tool_name": "Bash",
                    "tool_input": { "command": "echo hi" }
                })),
                claude_hook(1500, "PreCompact", json!({
                    "session_id": "00000000-0000-4000-8000-000000006004",
                    "cwd": "/workspace/sample",
                    "hook_event_name": "PreCompact",
                    "trigger": "auto"
                })),
                {
                    "kind": "checkpoint",
                    "status": "running",
                    "compacting": true,
                    "open_ask": { "state": "absent" },
                    "open_ask_event": "retired_other"
                }
            ]),
        ),
        (
            "claude",
            "2.1.305",
            "unrelated_tool_wait",
            "asks.unrelated_tool_keeps_ask",
            json!([
                claude_hook(0, "UserPromptSubmit", json!({
                    "session_id": "00000000-0000-4000-8000-000000006005",
                    "cwd": "/workspace/sample",
                    "hook_event_name": "UserPromptSubmit",
                    "prompt": "Parked stop is not an unrelated tool."
                })),
                claude_hook(500, "PreToolUse", json!({
                    "session_id": "00000000-0000-4000-8000-000000006005",
                    "cwd": "/workspace/sample",
                    "hook_event_name": "PreToolUse",
                    "tool_name": "AskUserQuestion",
                    "tool_use_id": "toolu_ask_b3_parked",
                    "tool_input": {
                        "questions": [{ "question": "Continue?", "options": [{ "label": "Yes" }] }]
                    }
                })),
                claude_hook(1500, "Stop", json!({
                    "session_id": "00000000-0000-4000-8000-000000006005",
                    "cwd": "/workspace/sample",
                    "hook_event_name": "Stop",
                    "stop_hook_active": false,
                    "background_tasks": [{
                        "id": "bg-1",
                        "type": "shell",
                        "status": "running",
                        "description": "cargo check"
                    }]
                })),
                {
                    "kind": "checkpoint",
                    "status": "waiting",
                    "open_ask": { "state": "present", "kind": "question", "ordinal": 1 },
                    "open_ask_event": "kept_parked_turn_end"
                }
            ]),
        ),
        (
            "claude",
            "2.1.306",
            "unrelated_tool_wait",
            "asks.unrelated_tool_keeps_ask",
            json!([
                claude_hook(0, "UserPromptSubmit", json!({
                    "session_id": "00000000-0000-4000-8000-000000006006",
                    "cwd": "/workspace/sample",
                    "hook_event_name": "UserPromptSubmit",
                    "prompt": "Dropped pre-tool hook must not count."
                })),
                claude_hook(500, "PreToolUse", json!({
                    "session_id": "00000000-0000-4000-8000-000000006006",
                    "cwd": "/workspace/sample",
                    "hook_event_name": "PreToolUse",
                    "tool_name": "AskUserQuestion",
                    "tool_use_id": "toolu_ask_b3_dropped",
                    "tool_input": {
                        "questions": [{ "question": "Wait?", "options": [{ "label": "Yes" }] }]
                    }
                })),
                claude_hook(1500, "PreToolUse", json!({
                    "session_id": "00000000-0000-4000-8000-000000006006",
                    "cwd": "/workspace/sample",
                    "hook_event_name": "PreToolUse",
                    "tool_name": "Read",
                    "tool_use_id": "toolu_pre_read_dropped",
                    "tool_input": { "file_path": "/workspace/sample/README.md" }
                })),
                {
                    "kind": "checkpoint",
                    "status": "waiting",
                    "open_ask": { "state": "present", "kind": "question", "ordinal": 1 },
                    "open_ask_event": "none"
                }
            ]),
        ),
        (
            "claude",
            "2.1.314",
            "unrelated_tool_wait",
            "asks.unrelated_tool_keeps_ask",
            json!([
                claude_hook(0, "UserPromptSubmit", json!({
                    "session_id": "00000000-0000-4000-8000-000000006314",
                    "cwd": "/workspace/sample",
                    "hook_event_name": "UserPromptSubmit",
                    "prompt": "Kept PreToolUse REPL start must not satisfy unrelated tool completion."
                })),
                claude_hook(500, "PreToolUse", json!({
                    "session_id": "00000000-0000-4000-8000-000000006314",
                    "cwd": "/workspace/sample",
                    "hook_event_name": "PreToolUse",
                    "tool_name": "AskUserQuestion",
                    "tool_use_id": "toolu_ask_a45_repl",
                    "tool_input": { "questions": [{ "question": "Proceed?" }] }
                })),
                claude_hook(1500, "PreToolUse", json!({
                    "session_id": "00000000-0000-4000-8000-000000006314",
                    "cwd": "/workspace/sample",
                    "hook_event_name": "PreToolUse",
                    "tool_name": "REPL",
                    "tool_use_id": "toolu_repl_not_completion",
                    "tool_input": { "description": "index repo" }
                })),
                {
                    "kind": "checkpoint",
                    "status": "waiting",
                    "open_ask": { "state": "present", "kind": "question", "ordinal": 1 },
                    "open_ask_event": "kept_other"
                }
            ]),
        ),
        (
            "claude",
            "2.1.315",
            "unrelated_tool_wait",
            "asks.unrelated_tool_keeps_ask",
            json!([
                claude_hook(0, "UserPromptSubmit", json!({
                    "session_id": "00000000-0000-4000-8000-000000006315",
                    "cwd": "/workspace/sample",
                    "hook_event_name": "UserPromptSubmit",
                    "prompt": "Keyless PostToolUse must not satisfy unrelated tool completion."
                })),
                claude_hook(500, "PreToolUse", json!({
                    "session_id": "00000000-0000-4000-8000-000000006315",
                    "cwd": "/workspace/sample",
                    "hook_event_name": "PreToolUse",
                    "tool_name": "AskUserQuestion",
                    "tool_use_id": "toolu_ask_a45_keyless_post",
                    "tool_input": { "questions": [{ "question": "Proceed?" }] }
                })),
                claude_hook(1500, "PostToolUse", json!({
                    "session_id": "00000000-0000-4000-8000-000000006315",
                    "cwd": "/workspace/sample",
                    "hook_event_name": "PostToolUse",
                    "tool_name": "Read",
                    "tool_input": { "file_path": "/workspace/sample/README.md" }
                })),
                {
                    "kind": "checkpoint",
                    "status": "waiting",
                    "open_ask": { "state": "present", "kind": "question", "ordinal": 1 },
                    "open_ask_event": "kept_other"
                }
            ]),
        ),
        (
            "deepseek",
            "0.2.2",
            "unrelated_tool_wait",
            "asks.unrelated_tool_keeps_ask",
            json!([
                {
                    "kind": "input",
                    "offset_ms": 0,
                    "channel": {
                        "type": "hook",
                        "event": "turn_start",
                        "payload": {
                            "session_id": "ds-sess-a45-placeholder",
                            "cwd": "/workspace/sample",
                            "turn": 1,
                            "prompt": "DeepSeek tool_end without call_id takes placeholder key."
                        }
                    }
                },
                {
                    "kind": "input",
                    "offset_ms": 500,
                    "channel": {
                        "type": "hook",
                        "event": "approval_request",
                        "payload": {
                            "session_id": "ds-sess-a45-placeholder",
                            "cwd": "/workspace/sample",
                            "tool_name": "run_shell",
                            "call_id": "call-ds-ask-a45",
                            "reason": "Run command"
                        }
                    }
                },
                {
                    "kind": "input",
                    "offset_ms": 1500,
                    "channel": {
                        "type": "hook",
                        "event": "tool_end",
                        "payload": {
                            "session_id": "ds-sess-a45-placeholder",
                            "cwd": "/workspace/sample",
                            "tool_name": "read_file"
                        }
                    }
                },
                {
                    "kind": "checkpoint",
                    "status": "waiting",
                    "open_ask": { "state": "present", "kind": "permission", "ordinal": 1 },
                    "open_ask_event": "kept_other"
                }
            ]),
        ),
        (
            "claude",
            "2.1.301",
            "error_retires_ask",
            "asks.error_retires_ask",
            json!([
                claude_hook(0, "UserPromptSubmit", json!({
                    "session_id": "00000000-0000-4000-8000-000000003013",
                    "cwd": "/workspace/sample",
                    "hook_event_name": "UserPromptSubmit",
                    "prompt": "Fail without opening ask."
                })),
                claude_hook(1000, "StopFailure", json!({
                    "session_id": "00000000-0000-4000-8000-000000003013",
                    "cwd": "/workspace/sample",
                    "hook_event_name": "StopFailure",
                    "error": "api_error",
                    "last_assistant_message": "API Error: Bad Request"
                })),
                {
                    "kind": "checkpoint",
                    "status": "failed",
                    "open_ask": { "state": "absent" },
                    "open_ask_event": "none"
                }
            ]),
        ),
        (
            "claude",
            "2.1.307",
            "error_retires_ask",
            "asks.error_retires_ask",
            json!([
                claude_hook(0, "UserPromptSubmit", json!({
                    "session_id": "00000000-0000-4000-8000-000000006009",
                    "cwd": "/workspace/sample",
                    "hook_event_name": "UserPromptSubmit",
                    "prompt": "Answer ask then hit error later."
                })),
                claude_hook(500, "PreToolUse", json!({
                    "session_id": "00000000-0000-4000-8000-000000006009",
                    "cwd": "/workspace/sample",
                    "hook_event_name": "PreToolUse",
                    "tool_name": "AskUserQuestion",
                    "tool_use_id": "toolu_b5_answered_first",
                    "tool_input": { "questions": [{ "question": "Proceed?" }] }
                })),
                claude_hook(1000, "PostToolUse", json!({
                    "session_id": "00000000-0000-4000-8000-000000006009",
                    "cwd": "/workspace/sample",
                    "hook_event_name": "PostToolUse",
                    "tool_name": "AskUserQuestion",
                    "tool_use_id": "toolu_b5_answered_first",
                    "tool_response": { "answers": { "Proceed?": "Yes" } }
                })),
                claude_hook(2000, "StopFailure", json!({
                    "session_id": "00000000-0000-4000-8000-000000006009",
                    "cwd": "/workspace/sample",
                    "hook_event_name": "StopFailure",
                    "error": "api_error",
                    "last_assistant_message": "API Error: Bad Request"
                })),
                {
                    "kind": "checkpoint",
                    "status": "failed",
                    "open_ask": { "state": "absent" },
                    "open_ask_event": "none"
                }
            ]),
        ),
        (
            "claude",
            "2.1.309",
            "error_retires_ask",
            "asks.error_retires_ask",
            json!([
                claude_hook(0, "UserPromptSubmit", json!({
                    "session_id": "00000000-0000-4000-8000-000000006011",
                    "cwd": "/workspace/sample",
                    "hook_event_name": "UserPromptSubmit",
                    "prompt": "Child asks, parent fails."
                })),
                claude_hook(500, "SubagentStart", json!({
                    "session_id": "00000000-0000-4000-8000-000000006011",
                    "agent_id": "child-b5-a50",
                    "subagent_type": "Explore",
                    "cwd": "/workspace/sample",
                    "hook_event_name": "SubagentStart"
                })),
                claude_hook(1000, "PreToolUse", json!({
                    "session_id": "00000000-0000-4000-8000-000000006011",
                    "agent_id": "child-b5-a50",
                    "cwd": "/workspace/sample",
                    "hook_event_name": "PreToolUse",
                    "tool_name": "AskUserQuestion",
                    "tool_use_id": "toolu_child_b5_a50",
                    "tool_input": { "questions": [{ "question": "Child?" }] }
                })),
                claude_hook(1500, "PostToolUse", json!({
                    "session_id": "00000000-0000-4000-8000-000000006011",
                    "agent_id": "child-b5-a50",
                    "cwd": "/workspace/sample",
                    "hook_event_name": "PostToolUse",
                    "tool_name": "AskUserQuestion",
                    "tool_use_id": "toolu_child_b5_a50"
                })),
                claude_hook(2000, "StopFailure", json!({
                    "session_id": "00000000-0000-4000-8000-000000006011",
                    "cwd": "/workspace/sample",
                    "hook_event_name": "StopFailure",
                    "error": "api_error",
                    "last_assistant_message": "API Error: Bad Request"
                })),
                {
                    "kind": "checkpoint",
                    "status": "failed",
                    "open_ask": { "state": "absent" },
                    "open_ask_event": "none"
                }
            ]),
        ),
        (
            "claude",
            "2.1.301",
            "parked_keeps_ask",
            "asks.parked_keeps_ask",
            json!([
                claude_hook(0, "UserPromptSubmit", json!({
                    "session_id": "00000000-0000-4000-8000-000000003014",
                    "cwd": "/workspace/sample",
                    "hook_event_name": "UserPromptSubmit",
                    "prompt": "Sibling tool is not a parked turn end."
                })),
                claude_hook(500, "PreToolUse", json!({
                    "session_id": "00000000-0000-4000-8000-000000003014",
                    "cwd": "/workspace/sample",
                    "hook_event_name": "PreToolUse",
                    "tool_name": "AskUserQuestion",
                    "tool_use_id": "toolu_a51_sibling",
                    "tool_input": { "questions": [{ "question": "Wait?" }] }
                })),
                claude_hook(1500, "PostToolUse", json!({
                    "session_id": "00000000-0000-4000-8000-000000003014",
                    "cwd": "/workspace/sample",
                    "hook_event_name": "PostToolUse",
                    "tool_name": "Read",
                    "tool_use_id": "toolu_other_a51",
                    "tool_input": { "file_path": "/workspace/sample/README.md" }
                })),
                {
                    "kind": "checkpoint",
                    "status": "waiting",
                    "open_ask": { "state": "present", "kind": "question", "ordinal": 1 },
                    "open_ask_event": "kept_unrelated_tool"
                }
            ]),
        ),
        (
            "claude",
            "2.1.302",
            "parked_keeps_ask",
            "asks.parked_keeps_ask",
            json!([
                claude_hook(0, "UserPromptSubmit", json!({
                    "session_id": "00000000-0000-4000-8000-000000003015",
                    "cwd": "/workspace/sample",
                    "hook_event_name": "UserPromptSubmit",
                    "prompt": "Resolved ask before parked Stop."
                })),
                claude_hook(500, "PreToolUse", json!({
                    "session_id": "00000000-0000-4000-8000-000000003015",
                    "cwd": "/workspace/sample",
                    "hook_event_name": "PreToolUse",
                    "tool_name": "AskUserQuestion",
                    "tool_use_id": "toolu_resolved_a51",
                    "tool_input": { "questions": [{ "question": "Continue?" }] }
                })),
                {
                    "kind": "input",
                    "offset_ms": 1000,
                    "channel": {
                        "type": "transcript",
                        "path": "projects/sample/00000000-0000-4000-8000-000000003015.jsonl",
                        "rows": [{
                            "type": "user",
                            "message": {
                                "role": "user",
                                "content": [{
                                    "type": "tool_result",
                                    "tool_use_id": "toolu_resolved_a51",
                                    "content": "Yes"
                                }]
                            }
                        }]
                    }
                },
                claude_hook(1500, "Stop", json!({
                    "session_id": "00000000-0000-4000-8000-000000003015",
                    "cwd": "/workspace/sample",
                    "hook_event_name": "Stop",
                    "stop_hook_active": false,
                    "transcript_path": "{{provider_home}}/projects/sample/00000000-0000-4000-8000-000000003015.jsonl",
                    "background_tasks": [{
                        "id": "bg-1",
                        "type": "shell",
                        "status": "running",
                        "command": "cargo check",
                        "description": "cargo check"
                    }]
                })),
                {
                    "kind": "checkpoint",
                    "status": "running",
                    "phase": "parked",
                    "open_ask": { "state": "absent" },
                    "open_ask_event": "retired_other",
                    "retired_ask_ordinal": 1
                }
            ]),
        ),
        (
            "claude",
            "2.1.301",
            "resume_clears_ask",
            "asks.resume_clears_stale_ask",
            json!([
                claude_hook(0, "SessionStart", json!({
                    "session_id": "00000000-0000-4000-8000-000000003016",
                    "cwd": "/workspace/sample",
                    "hook_event_name": "SessionStart",
                    "source": "startup"
                })),
                claude_hook(1000, "SessionStart", json!({
                    "session_id": "00000000-0000-4000-8000-000000003016",
                    "cwd": "/workspace/sample",
                    "hook_event_name": "SessionStart",
                    "source": "resume"
                })),
                {
                    "kind": "checkpoint",
                    "status": "idle",
                    "open_ask": { "state": "absent" },
                    "open_ask_event": "none"
                }
            ]),
        ),
        (
            "claude",
            "2.1.308",
            "resume_clears_ask",
            "asks.resume_clears_stale_ask",
            json!([
                claude_hook(0, "UserPromptSubmit", json!({
                    "session_id": "00000000-0000-4000-8000-000000006010",
                    "cwd": "/workspace/sample",
                    "hook_event_name": "UserPromptSubmit",
                    "prompt": "Answer ask then resume later."
                })),
                claude_hook(500, "PreToolUse", json!({
                    "session_id": "00000000-0000-4000-8000-000000006010",
                    "cwd": "/workspace/sample",
                    "hook_event_name": "PreToolUse",
                    "tool_name": "AskUserQuestion",
                    "tool_use_id": "toolu_b5_answered_resume",
                    "tool_input": { "questions": [{ "question": "Proceed?" }] }
                })),
                claude_hook(1000, "PostToolUse", json!({
                    "session_id": "00000000-0000-4000-8000-000000006010",
                    "cwd": "/workspace/sample",
                    "hook_event_name": "PostToolUse",
                    "tool_name": "AskUserQuestion",
                    "tool_use_id": "toolu_b5_answered_resume",
                    "tool_response": { "answers": { "Proceed?": "Yes" } }
                })),
                claude_hook(2000, "SessionStart", json!({
                    "session_id": "00000000-0000-4000-8000-000000006010",
                    "cwd": "/workspace/sample",
                    "hook_event_name": "SessionStart",
                    "source": "resume"
                })),
                {
                    "kind": "checkpoint",
                    "status": "idle",
                    "open_ask": { "state": "absent" },
                    "open_ask_event": "none"
                }
            ]),
        ),
        (
            "claude",
            "2.1.310",
            "resume_clears_ask",
            "asks.resume_clears_stale_ask",
            json!([
                claude_hook(0, "UserPromptSubmit", json!({
                    "session_id": "00000000-0000-4000-8000-000000006012",
                    "cwd": "/workspace/sample",
                    "hook_event_name": "UserPromptSubmit",
                    "prompt": "Child asks, parent resumes."
                })),
                claude_hook(500, "SubagentStart", json!({
                    "session_id": "00000000-0000-4000-8000-000000006012",
                    "agent_id": "child-b5-a55",
                    "subagent_type": "Explore",
                    "cwd": "/workspace/sample",
                    "hook_event_name": "SubagentStart"
                })),
                claude_hook(1000, "PreToolUse", json!({
                    "session_id": "00000000-0000-4000-8000-000000006012",
                    "agent_id": "child-b5-a55",
                    "cwd": "/workspace/sample",
                    "hook_event_name": "PreToolUse",
                    "tool_name": "AskUserQuestion",
                    "tool_use_id": "toolu_child_b5_a55",
                    "tool_input": { "questions": [{ "question": "Child?" }] }
                })),
                claude_hook(1500, "PostToolUse", json!({
                    "session_id": "00000000-0000-4000-8000-000000006012",
                    "agent_id": "child-b5-a55",
                    "cwd": "/workspace/sample",
                    "hook_event_name": "PostToolUse",
                    "tool_name": "AskUserQuestion",
                    "tool_use_id": "toolu_child_b5_a55"
                })),
                claude_hook(2000, "SessionStart", json!({
                    "session_id": "00000000-0000-4000-8000-000000006012",
                    "cwd": "/workspace/sample",
                    "hook_event_name": "SessionStart",
                    "source": "resume"
                })),
                {
                    "kind": "checkpoint",
                    "status": "idle",
                    "open_ask": { "state": "absent" },
                    "open_ask_event": "none"
                }
            ]),
        ),
        (
            "claude",
            "2.1.313",
            "resume_clears_ask",
            "asks.resume_clears_stale_ask",
            json!([
                claude_hook(0, "UserPromptSubmit", json!({
                    "session_id": "00000000-0000-4000-8000-000000006113",
                    "cwd": "/workspace/sample",
                    "hook_event_name": "UserPromptSubmit",
                    "prompt": "Open ask before SessionStart clear."
                })),
                claude_hook(500, "PreToolUse", json!({
                    "session_id": "00000000-0000-4000-8000-000000006113",
                    "cwd": "/workspace/sample",
                    "hook_event_name": "PreToolUse",
                    "tool_name": "AskUserQuestion",
                    "tool_use_id": "toolu_ask_a55_clear",
                    "tool_input": {
                        "questions": [{ "question": "Clear later?", "options": [{ "label": "Yes" }] }]
                    }
                })),
                claude_hook(2000, "SessionStart", json!({
                    "session_id": "00000000-0000-4000-8000-000000006113",
                    "cwd": "/workspace/sample",
                    "hook_event_name": "SessionStart",
                    "source": "clear"
                })),
                {
                    "kind": "checkpoint",
                    "status": "idle",
                    "open_ask": { "state": "absent" },
                    "open_ask_event": "retired_other"
                }
            ]),
        ),
        (
            "claude",
            "2.1.319",
            "resume_clears_ask",
            "asks.resume_clears_stale_ask",
            json!([
                claude_hook(0, "UserPromptSubmit", json!({
                    "session_id": "00000000-0000-4000-8000-000000006119",
                    "cwd": "/workspace/sample",
                    "hook_event_name": "UserPromptSubmit",
                    "prompt": "Open ask before SessionStart startup."
                })),
                claude_hook(500, "PreToolUse", json!({
                    "session_id": "00000000-0000-4000-8000-000000006119",
                    "cwd": "/workspace/sample",
                    "hook_event_name": "PreToolUse",
                    "tool_name": "AskUserQuestion",
                    "tool_use_id": "toolu_ask_a55_startup",
                    "tool_input": {
                        "questions": [{ "question": "Startup later?", "options": [{ "label": "Yes" }] }]
                    }
                })),
                claude_hook(2000, "SessionStart", json!({
                    "session_id": "00000000-0000-4000-8000-000000006119",
                    "cwd": "/workspace/sample",
                    "hook_event_name": "SessionStart",
                    "source": "startup"
                })),
                {
                    "kind": "checkpoint",
                    "status": "idle",
                    "open_ask": { "state": "absent" },
                    "open_ask_event": "retired_other"
                }
            ]),
        ),
        (
            "claude",
            "2.1.320",
            "resume_clears_ask",
            "asks.resume_clears_stale_ask",
            json!([
                claude_hook(0, "UserPromptSubmit", json!({
                    "session_id": "00000000-0000-4000-8000-000000006120",
                    "cwd": "/workspace/sample",
                    "hook_event_name": "UserPromptSubmit",
                    "prompt": "Open ask before SessionStart fork."
                })),
                claude_hook(500, "PreToolUse", json!({
                    "session_id": "00000000-0000-4000-8000-000000006120",
                    "cwd": "/workspace/sample",
                    "hook_event_name": "PreToolUse",
                    "tool_name": "AskUserQuestion",
                    "tool_use_id": "toolu_ask_a55_fork",
                    "tool_input": {
                        "questions": [{ "question": "Fork later?", "options": [{ "label": "Yes" }] }]
                    }
                })),
                claude_hook(2000, "SessionStart", json!({
                    "session_id": "00000000-0000-4000-8000-000000006120",
                    "cwd": "/workspace/sample",
                    "hook_event_name": "SessionStart",
                    "source": "fork"
                })),
                {
                    "kind": "checkpoint",
                    "status": "idle",
                    "open_ask": { "state": "absent" },
                    "open_ask_event": "retired_other"
                }
            ]),
        ),
        (
            "pi",
            "0.84.4",
            "resume_clears_ask",
            "asks.resume_clears_stale_ask",
            json!([
                {
                    "kind": "input",
                    "offset_ms": 0,
                    "channel": {
                        "type": "hook",
                        "event": "before_agent_start",
                        "payload": {
                            "session_id": "pi-sess-a55-reload",
                            "cwd": "/workspace/sample",
                            "prompt": "Open Pi ask before session_start reload."
                        }
                    }
                },
                {
                    "kind": "input",
                    "offset_ms": 500,
                    "channel": {
                        "type": "hook",
                        "event": "tool_call",
                        "payload": {
                            "session_id": "pi-sess-a55-reload",
                            "cwd": "/workspace/sample",
                            "tool_name": "ask_user_question",
                            "tool_call_id": "pi-call-a55-reload",
                            "tool_input": {
                                "questions": [{ "question": "Reload later?" }]
                            }
                        }
                    }
                },
                {
                    "kind": "input",
                    "offset_ms": 2000,
                    "channel": {
                        "type": "hook",
                        "event": "session_start",
                        "payload": {
                            "session_id": "pi-sess-a55-reload",
                            "cwd": "/workspace/sample",
                            "reason": "reload"
                        }
                    }
                },
                {
                    "kind": "checkpoint",
                    "status": "idle",
                    "open_ask": { "state": "absent" },
                    "open_ask_event": "retired_other"
                }
            ]),
        ),
        (
            "claude",
            "2.1.322",
            "resume_clears_ask",
            "asks.resume_clears_stale_ask",
            json!([
                claude_hook(0, "UserPromptSubmit", json!({
                    "session_id": "00000000-0000-4000-8000-000000006122",
                    "cwd": "/workspace/sample",
                    "hook_event_name": "UserPromptSubmit",
                    "prompt": "Open ask before source-less SessionStart."
                })),
                claude_hook(500, "PreToolUse", json!({
                    "session_id": "00000000-0000-4000-8000-000000006122",
                    "cwd": "/workspace/sample",
                    "hook_event_name": "PreToolUse",
                    "tool_name": "AskUserQuestion",
                    "tool_use_id": "toolu_ask_a55_no_source",
                    "tool_input": {
                        "questions": [{ "question": "Proceed?" }]
                    }
                })),
                claude_hook(2000, "SessionStart", json!({
                    "session_id": "00000000-0000-4000-8000-000000006122",
                    "cwd": "/workspace/sample",
                    "hook_event_name": "SessionStart"
                })),
                {
                    "kind": "checkpoint",
                    "status": "idle",
                    "open_ask": { "state": "absent" },
                    "open_ask_event": "retired_other"
                }
            ]),
        ),
        (
            "claude",
            "2.1.323",
            "resume_clears_ask",
            "asks.resume_clears_stale_ask",
            json!([
                claude_hook(0, "UserPromptSubmit", json!({
                    "session_id": "00000000-0000-4000-8000-000000006123",
                    "cwd": "/workspace/sample",
                    "hook_event_name": "UserPromptSubmit",
                    "prompt": "Open ask before non-string source SessionStart."
                })),
                claude_hook(500, "PreToolUse", json!({
                    "session_id": "00000000-0000-4000-8000-000000006123",
                    "cwd": "/workspace/sample",
                    "hook_event_name": "PreToolUse",
                    "tool_name": "AskUserQuestion",
                    "tool_use_id": "toolu_ask_a55_non_string_source",
                    "tool_input": {
                        "questions": [{ "question": "Proceed?" }]
                    }
                })),
                claude_hook(2000, "SessionStart", json!({
                    "session_id": "00000000-0000-4000-8000-000000006123",
                    "cwd": "/workspace/sample",
                    "hook_event_name": "SessionStart",
                    "source": 42
                })),
                {
                    "kind": "checkpoint",
                    "status": "idle",
                    "open_ask": { "state": "absent" },
                    "open_ask_event": "retired_other"
                }
            ]),
        ),
        (
            "grok",
            "0.3.64",
            "resume_clears_ask",
            "asks.resume_clears_stale_ask",
            json!([
                {
                    "kind": "input",
                    "offset_ms": 0,
                    "channel": {
                        "type": "hook",
                        "event": "UserPromptSubmit",
                        "payload": {
                            "sessionId": "grok-sess-a55-no-source",
                            "cwd": "/workspace/sample",
                            "prompt": "Open ask before source-less Grok SessionStart."
                        }
                    }
                },
                {
                    "kind": "input",
                    "offset_ms": 500,
                    "channel": {
                        "type": "hook",
                        "event": "Notification",
                        "payload": {
                            "sessionId": "grok-sess-a55-no-source",
                            "cwd": "/workspace/sample",
                            "notificationType": "permission_prompt",
                            "message": "Tool permission requested",
                            "promptId": "grok-p-nosrc"
                        }
                    }
                },
                {
                    "kind": "input",
                    "offset_ms": 2000,
                    "channel": {
                        "type": "hook",
                        "event": "SessionStart",
                        "payload": {
                            "sessionId": "grok-sess-a55-no-source",
                            "cwd": "/workspace/sample"
                        }
                    }
                },
                {
                    "kind": "checkpoint",
                    "status": "idle",
                    "open_ask": { "state": "absent" },
                    "open_ask_event": "retired_other"
                }
            ]),
        ),
        (
            "grok",
            "0.3.66",
            "resume_clears_ask",
            "asks.resume_clears_stale_ask",
            json!([
                {
                    "kind": "input",
                    "offset_ms": 0,
                    "channel": {
                        "type": "hook",
                        "event": "UserPromptSubmit",
                        "payload": {
                            "sessionId": "grok-sess-a55-pi-reason",
                            "cwd": "/workspace/sample",
                            "prompt": "Non-Pi adapter reason=resume must not count."
                        }
                    }
                },
                {
                    "kind": "input",
                    "offset_ms": 500,
                    "channel": {
                        "type": "hook",
                        "event": "Notification",
                        "payload": {
                            "sessionId": "grok-sess-a55-pi-reason",
                            "cwd": "/workspace/sample",
                            "notificationType": "permission_prompt",
                            "message": "Tool permission requested",
                            "promptId": "grok-p-reason"
                        }
                    }
                },
                {
                    "kind": "input",
                    "offset_ms": 2000,
                    "channel": {
                        "type": "hook",
                        "event": "SessionStart",
                        "payload": {
                            "sessionId": "grok-sess-a55-pi-reason",
                            "cwd": "/workspace/sample",
                            "reason": "resume"
                        }
                    }
                },
                {
                    "kind": "checkpoint",
                    "status": "idle",
                    "open_ask": { "state": "absent" },
                    "open_ask_event": "retired_other"
                }
            ]),
        ),
        (
            "claude",
            "2.1.324",
            "resume_clears_ask",
            "asks.resume_clears_stale_ask",
            json!([
                claude_hook(0, "UserPromptSubmit", json!({
                    "session_id": "00000000-0000-4000-8000-000000006124",
                    "cwd": "/workspace/sample",
                    "hook_event_name": "UserPromptSubmit",
                    "prompt": "Open ask before non-Grok source=load SessionStart."
                })),
                claude_hook(500, "PreToolUse", json!({
                    "session_id": "00000000-0000-4000-8000-000000006124",
                    "cwd": "/workspace/sample",
                    "hook_event_name": "PreToolUse",
                    "tool_name": "AskUserQuestion",
                    "tool_use_id": "toolu_ask_a55_claude_load",
                    "tool_input": {
                        "questions": [{ "question": "Proceed?" }]
                    }
                })),
                claude_hook(2000, "SessionStart", json!({
                    "session_id": "00000000-0000-4000-8000-000000006124",
                    "cwd": "/workspace/sample",
                    "hook_event_name": "SessionStart",
                    "source": "load"
                })),
                {
                    "kind": "checkpoint",
                    "status": "idle",
                    "open_ask": { "state": "absent" },
                    "open_ask_event": "retired_other"
                }
            ]),
        ),
        (
            "pi",
            "0.84.5",
            "resume_clears_ask",
            "asks.resume_clears_stale_ask",
            json!([
                {
                    "kind": "input",
                    "offset_ms": 0,
                    "channel": {
                        "type": "hook",
                        "event": "before_agent_start",
                        "payload": {
                            "session_id": "pi-sess-a55-reload-stray-source",
                            "cwd": "/workspace/sample",
                            "prompt": "Open Pi ask before reload with stray source=resume."
                        }
                    }
                },
                {
                    "kind": "input",
                    "offset_ms": 500,
                    "channel": {
                        "type": "hook",
                        "event": "tool_call",
                        "payload": {
                            "session_id": "pi-sess-a55-reload-stray-source",
                            "cwd": "/workspace/sample",
                            "tool_name": "ask_user_question",
                            "tool_call_id": "pi-call-a55-reload-stray-source",
                            "tool_input": {
                                "questions": [{ "question": "Reload with stray source?" }]
                            }
                        }
                    }
                },
                {
                    "kind": "input",
                    "offset_ms": 2000,
                    "channel": {
                        "type": "hook",
                        "event": "session_start",
                        "payload": {
                            "session_id": "pi-sess-a55-reload-stray-source",
                            "cwd": "/workspace/sample",
                            "reason": "reload",
                            "source": "resume"
                        }
                    }
                },
                {
                    "kind": "checkpoint",
                    "status": "idle",
                    "open_ask": { "state": "absent" },
                    "open_ask_event": "retired_other"
                }
            ]),
        ),
        (
            "claude",
            "2.1.301",
            "detail_free_question",
            "asks.detail_free_question_waits",
            json!([
                claude_hook(0, "UserPromptSubmit", json!({
                    "session_id": "00000000-0000-4000-8000-000000003017",
                    "cwd": "/workspace/sample",
                    "hook_event_name": "UserPromptSubmit",
                    "prompt": "Question with detail."
                })),
                claude_hook(500, "PreToolUse", json!({
                    "session_id": "00000000-0000-4000-8000-000000003017",
                    "cwd": "/workspace/sample",
                    "hook_event_name": "PreToolUse",
                    "tool_name": "AskUserQuestion",
                    "tool_use_id": "toolu_detailed_a72",
                    "tool_input": { "questions": [{ "question": "Has detail?" }] }
                })),
                {
                    "kind": "checkpoint",
                    "status": "waiting",
                    "open_ask": { "state": "present", "kind": "question", "ordinal": 1 },
                    "ask_detail_present": true
                }
            ]),
        ),
        (
            "claude",
            "2.1.301",
            "question_waiting",
            "asks.question_context_shown",
            json!([
                claude_hook(0, "UserPromptSubmit", json!({
                    "session_id": "00000000-0000-4000-8000-000000003020",
                    "cwd": "/workspace/sample",
                    "hook_event_name": "UserPromptSubmit",
                    "prompt": "Ask without context."
                })),
                claude_hook(500, "PreToolUse", json!({
                    "session_id": "00000000-0000-4000-8000-000000003020",
                    "cwd": "/workspace/sample",
                    "hook_event_name": "PreToolUse",
                    "tool_name": "AskUserQuestion",
                    "tool_use_id": "toolu_a18_no_ctx",
                    "tool_input": {
                        "questions": [{
                            "question": "Pick one?",
                            "options": [{ "label": "A" }, { "label": "B" }]
                        }]
                    }
                })),
                {
                    "kind": "checkpoint",
                    "status": "waiting",
                    "listed_asks": [{
                        "ordinal": 1,
                        "kind": "question",
                        "delivery": "blocking",
                        "detail": "Pick one?",
                        "questions": [{
                            "question": "Pick one?",
                            "options": [{ "label": "A" }, { "label": "B" }]
                        }]
                    }]
                }
            ]),
        ),
        (
            "claude",
            "2.1.302",
            "question_waiting",
            "asks.question_context_shown",
            json!([
                claude_hook(0, "UserPromptSubmit", json!({
                    "session_id": "00000000-0000-4000-8000-000000003021",
                    "cwd": "/workspace/sample",
                    "hook_event_name": "UserPromptSubmit",
                    "prompt": "Bare question fallback."
                })),
                claude_hook(500, "PreToolUse", json!({
                    "session_id": "00000000-0000-4000-8000-000000003021",
                    "cwd": "/workspace/sample",
                    "hook_event_name": "PreToolUse",
                    "tool_name": "AskUserQuestion",
                    "tool_use_id": "toolu_a18_fallback",
                    "tool_input": {}
                })),
                {
                    "kind": "checkpoint",
                    "status": "waiting",
                    "listed_asks": [{
                        "ordinal": 1,
                        "kind": "question",
                        "delivery": "blocking",
                        "questions": [{ "question": "question" }]
                    }]
                }
            ]),
        ),
        (
            "claude",
            "2.1.303",
            "question_waiting",
            "asks.question_options_shown",
            json!([
                claude_hook(0, "UserPromptSubmit", json!({
                    "session_id": "00000000-0000-4000-8000-000000003022",
                    "cwd": "/workspace/sample",
                    "hook_event_name": "UserPromptSubmit",
                    "prompt": "Options without descriptions."
                })),
                claude_hook(500, "PreToolUse", json!({
                    "session_id": "00000000-0000-4000-8000-000000003022",
                    "cwd": "/workspace/sample",
                    "hook_event_name": "PreToolUse",
                    "tool_name": "AskUserQuestion",
                    "tool_use_id": "toolu_a19_no_desc",
                    "tool_input": {
                        "questions": [{
                            "question": "Continue?",
                            "options": [{ "label": "Yes" }, { "label": "No" }]
                        }]
                    }
                })),
                {
                    "kind": "checkpoint",
                    "status": "waiting",
                    "listed_asks": [{
                        "ordinal": 1,
                        "kind": "question",
                        "delivery": "blocking",
                        "detail": "Continue?",
                        "questions": [{
                            "question": "Continue?",
                            "options": [{ "label": "Yes" }, { "label": "No" }]
                        }]
                    }]
                }
            ]),
        ),
        (
            "claude",
            "2.1.304",
            "question_waiting",
            "asks.question_options_shown",
            json!([
                claude_hook(0, "UserPromptSubmit", json!({
                    "session_id": "00000000-0000-4000-8000-000000003023",
                    "cwd": "/workspace/sample",
                    "hook_event_name": "UserPromptSubmit",
                    "prompt": "Permission static option fallback."
                })),
                claude_hook(500, "PermissionRequest", json!({
                    "session_id": "00000000-0000-4000-8000-000000003023",
                    "cwd": "/workspace/sample",
                    "hook_event_name": "PermissionRequest",
                    "tool_name": "Bash",
                    "tool_input": { "command": "echo hi" }
                })),
                {
                    "kind": "checkpoint",
                    "status": "waiting",
                    "listed_asks": [{
                        "ordinal": 1,
                        "kind": "permission",
                        "delivery": "blocking",
                        "detail": "Bash: echo hi"
                    }]
                }
            ]),
        ),
        (
            "claude",
            "2.1.302",
            "multi_question",
            "asks.multi_select_marked",
            json!([
                claude_hook(0, "UserPromptSubmit", json!({
                    "session_id": "00000000-0000-4000-8000-000000003024",
                    "cwd": "/workspace/sample",
                    "hook_event_name": "UserPromptSubmit",
                    "prompt": "Two single-select questions."
                })),
                claude_hook(500, "PreToolUse", json!({
                    "session_id": "00000000-0000-4000-8000-000000003024",
                    "cwd": "/workspace/sample",
                    "hook_event_name": "PreToolUse",
                    "tool_name": "AskUserQuestion",
                    "tool_use_id": "toolu_a21_single",
                    "tool_input": {
                        "questions": [
                            {
                                "question": "Primary target?",
                                "multiSelect": false,
                                "options": [{ "label": "Linux" }, { "label": "macOS" }]
                            },
                            {
                                "question": "Include tests?",
                                "multiSelect": false,
                                "options": [{ "label": "Yes" }, { "label": "No" }]
                            }
                        ]
                    }
                })),
                {
                    "kind": "checkpoint",
                    "status": "waiting",
                    "listed_asks": [{
                        "ordinal": 1,
                        "kind": "question",
                        "delivery": "blocking",
                        "detail": "Primary target?",
                        "questions": [
                            {
                                "question": "Primary target?",
                                "options": [{ "label": "Linux" }, { "label": "macOS" }]
                            },
                            {
                                "question": "Include tests?",
                                "options": [{ "label": "Yes" }, { "label": "No" }]
                            }
                        ]
                    }]
                }
            ]),
        ),
        (
            "claude",
            "2.1.303",
            "ask_answered",
            "asks.pane_answers_recorded",
            json!([
                claude_hook(0, "UserPromptSubmit", json!({
                    "session_id": "00000000-0000-4000-8000-000000003025",
                    "cwd": "/workspace/sample",
                    "hook_event_name": "UserPromptSubmit",
                    "prompt": "Clear ask without answer."
                })),
                claude_hook(500, "PreToolUse", json!({
                    "session_id": "00000000-0000-4000-8000-000000003025",
                    "cwd": "/workspace/sample",
                    "hook_event_name": "PreToolUse",
                    "tool_name": "AskUserQuestion",
                    "tool_use_id": "toolu_a47_no_ans",
                    "tool_input": { "questions": [{ "question": "Proceed?" }] }
                })),
                claude_hook(1500, "PostToolUse", json!({
                    "session_id": "00000000-0000-4000-8000-000000003025",
                    "cwd": "/workspace/sample",
                    "hook_event_name": "PostToolUse",
                    "tool_name": "AskUserQuestion",
                    "tool_use_id": "toolu_a47_no_ans"
                })),
                {
                    "kind": "checkpoint",
                    "status": "running",
                    "open_ask": { "state": "absent" },
                    "open_ask_event": "retired_other",
                    "recorded_answers": []
                }
            ]),
        ),
        (
            "claude",
            "2.1.304",
            "ask_answered",
            "asks.pane_answers_recorded",
            json!([
                claude_hook(0, "UserPromptSubmit", json!({
                    "session_id": "00000000-0000-4000-8000-000000003026",
                    "cwd": "/workspace/sample",
                    "hook_event_name": "UserPromptSubmit",
                    "prompt": "Answer without prior ask."
                })),
                claude_hook(1000, "PostToolUse", json!({
                    "session_id": "00000000-0000-4000-8000-000000003026",
                    "cwd": "/workspace/sample",
                    "hook_event_name": "PostToolUse",
                    "tool_name": "AskUserQuestion",
                    "tool_use_id": "toolu_a47_orphan",
                    "tool_response": {
                        "answers": { "Orphan?": "Yes" }
                    }
                })),
                {
                    "kind": "checkpoint",
                    "status": "running",
                    "open_ask_event": "none",
                    "recorded_answers": []
                }
            ]),
        ),
        (
            "claude",
            "2.1.311",
            "ask_answered",
            "asks.pane_answers_recorded",
            json!([
                claude_hook(0, "UserPromptSubmit", json!({
                    "session_id": "00000000-0000-4000-8000-000000006020",
                    "cwd": "/workspace/sample",
                    "hook_event_name": "UserPromptSubmit",
                    "prompt": "Ask a clarifying question."
                })),
                claude_hook(500, "PreToolUse", json!({
                    "session_id": "00000000-0000-4000-8000-000000006020",
                    "cwd": "/workspace/sample",
                    "hook_event_name": "PreToolUse",
                    "tool_name": "AskUserQuestion",
                    "tool_use_id": "toolu_b7_notice",
                    "tool_input": {
                        "questions": [{ "question": "Which branch?" }]
                    }
                })),
                claude_hook(1500, "UserPromptSubmit", json!({
                    "session_id": "00000000-0000-4000-8000-000000006020",
                    "cwd": "/workspace/sample",
                    "hook_event_name": "UserPromptSubmit",
                    "prompt": "Type: NOTICE\nFrom: @rimz\nContent:\nDeadline approaching."
                })),
                {
                    "kind": "checkpoint",
                    "status": "running",
                    "open_ask": { "state": "absent" },
                    "open_ask_event": "retired_other",
                    "recorded_answers": []
                }
            ]),
        ),
        (
            "claude",
            "2.1.312",
            "ask_answered",
            "asks.pane_answers_recorded",
            json!([
                claude_hook(0, "UserPromptSubmit", json!({
                    "session_id": "00000000-0000-4000-8000-000000006021",
                    "cwd": "/workspace/sample",
                    "hook_event_name": "UserPromptSubmit",
                    "prompt": "Ask a clarifying question."
                })),
                claude_hook(500, "PreToolUse", json!({
                    "session_id": "00000000-0000-4000-8000-000000006021",
                    "cwd": "/workspace/sample",
                    "hook_event_name": "PreToolUse",
                    "tool_name": "AskUserQuestion",
                    "tool_use_id": "toolu_b7_agent_msg",
                    "tool_input": {
                        "questions": [{ "question": "Which branch?" }]
                    }
                })),
                claude_hook(1500, "UserPromptSubmit", json!({
                    "session_id": "00000000-0000-4000-8000-000000006021",
                    "cwd": "/workspace/sample",
                    "hook_event_name": "UserPromptSubmit",
                    "prompt": "Type: AGENT_MESSAGE\nFrom: @lead\nContent:\nPlease rebase onto main."
                })),
                {
                    "kind": "checkpoint",
                    "status": "running",
                    "open_ask": { "state": "absent" },
                    "open_ask_event": "retired_other",
                    "recorded_answers": []
                }
            ]),
        ),
        (
            "claude",
            "2.1.301",
            "untrusted_folder",
            "asks.untrusted_folder_guidance",
            json!([
                claude_hook(0, "SessionStart", json!({
                    "session_id": "00000000-0000-4000-8000-000000003027",
                    "cwd": "/workspace/sample",
                    "hook_event_name": "SessionStart",
                    "source": "startup"
                })),
                {
                    "kind": "checkpoint",
                    "status": "idle",
                    "folder_trust": { "state": "absent" }
                }
            ]),
        ),
        (
            "claude",
            "2.1.302",
            "untrusted_folder",
            "asks.untrusted_folder_guidance",
            json!([
                staged_file(
                    0,
                    None,
                    ".claude.json",
                    "{\"projects\": {\"{{workspace}}\": {\"hasTrustDialogAccepted\": true}}}\n",
                ),
                {
                    "kind": "checkpoint",
                    "folder_trust": { "state": "decided" }
                }
            ]),
        ),
        (
            "pi",
            "0.58.0",
            "untrusted_folder",
            "asks.untrusted_folder_guidance",
            json!([
                staged_file(0, None, "settings.json", "{}\n"),
                {
                    "kind": "checkpoint",
                    "folder_trust": { "state": "absent" }
                }
            ]),
        ),
        (
            "codex",
            "0.163.15",
            "untrusted_folder",
            "asks.untrusted_folder_guidance",
            json!([
                staged_file(0, Some("workspace"), ".git/HEAD", "ref: refs/heads/main\n"),
                {
                    "kind": "checkpoint",
                    "folder_trust": { "state": "absent" }
                }
            ]),
        ),
        (
            "codex",
            "0.163.2",
            "untrusted_hooks",
            "asks.hook_trust_consent",
            json!([
                staged_file(0, None, "config.toml", ""),
                {
                    "kind": "checkpoint",
                    "hook_trust": { "state": "hooks_missing" }
                }
            ]),
        ),
        (
            "hermes",
            "0.22.3",
            "untrusted_hooks",
            "asks.hook_trust_consent",
            json!([
                staged_file(0, None, "config.yaml", &hermes_installed_hooks_yaml()),
                staged_file(
                    0,
                    None,
                    "shell-hooks-allowlist.json",
                    &hermes_trusted_allowlist_json(),
                ),
                {
                    "kind": "checkpoint",
                    "hook_trust": { "state": "trusted" }
                }
            ]),
        ),
    ];

    struct ModeFailingCase {
        adapter: &'static str,
        version: &'static str,
        scenario: &'static str,
        mode: Option<&'static str>,
        element_id: &'static str,
        steps: Value,
    }

    let mode_cases = vec![
        ModeFailingCase {
            adapter: "codex",
            version: "0.163.2",
            scenario: "auto_review_permission",
            mode: Some("auto"),
            element_id: "asks.auto_review_settles",
            steps: json!([
                {
                    "kind": "input",
                    "offset_ms": 0,
                    "channel": {
                        "type": "session_file",
                        "path": "sessions/2026/10/09/rollout-2026-10-09T12-00-00-019a0000-0000-7000-8000-000000003028.jsonl",
                        "rows": [{
                            "timestamp": "2026-10-09T12:00:01Z",
                            "type": "response_item",
                            "payload": {
                                "type": "custom_tool_call",
                                "name": "exec",
                                "call_id": "call_in_review",
                                "input": "echo pending"
                            }
                        }]
                    }
                },
                codex_hook(0, "UserPromptSubmit", json!({
                    "session_id": "019a0000-0000-7000-8000-000000003028",
                    "turn_id": "turn-in-review",
                    "transcript_path": "{{provider_home}}/sessions/2026/10/09/rollout-2026-10-09T12-00-00-019a0000-0000-7000-8000-000000003028.jsonl",
                    "cwd": "/workspace/sample",
                    "hook_event_name": "UserPromptSubmit",
                    "model": "gpt-5.5-codex",
                    "permission_mode": "auto",
                    "prompt": "Still under auto review."
                })),
                codex_hook(1000, "PermissionRequest", json!({
                    "session_id": "019a0000-0000-7000-8000-000000003028",
                    "turn_id": "turn-in-review",
                    "transcript_path": "{{provider_home}}/sessions/2026/10/09/rollout-2026-10-09T12-00-00-019a0000-0000-7000-8000-000000003028.jsonl",
                    "cwd": "/workspace/sample",
                    "hook_event_name": "PermissionRequest",
                    "model": "gpt-5.5-codex",
                    "permission_mode": "auto",
                    "tool_name": "Bash",
                    "tool_input": { "command": "echo pending" }
                })),
                {
                    "kind": "checkpoint",
                    "offset_ms": 1500,
                    "status": "running",
                    "permission_settled": false
                }
            ]),
        },
        ModeFailingCase {
            adapter: "codex",
            version: "0.163.3",
            scenario: "auto_review_permission",
            mode: Some("ask"),
            element_id: "asks.auto_review_settles",
            steps: json!([
                {
                    "kind": "input",
                    "offset_ms": 0,
                    "channel": {
                        "type": "session_file",
                        "path": "sessions/2026/10/09/rollout-2026-10-09T12-00-00-019a0000-0000-7000-8000-000000003029.jsonl",
                        "rows": [{
                            "timestamp": "2026-10-09T12:00:01Z",
                            "type": "response_item",
                            "payload": {
                                "type": "custom_tool_call",
                                "name": "exec",
                                "call_id": "call_non_auto",
                                "input": "echo ok"
                            }
                        }]
                    }
                },
                codex_hook(0, "UserPromptSubmit", json!({
                    "session_id": "019a0000-0000-7000-8000-000000003029",
                    "turn_id": "turn-non-auto",
                    "transcript_path": "{{provider_home}}/sessions/2026/10/09/rollout-2026-10-09T12-00-00-019a0000-0000-7000-8000-000000003029.jsonl",
                    "cwd": "/workspace/sample",
                    "hook_event_name": "UserPromptSubmit",
                    "model": "gpt-5.5-codex",
                    "permission_mode": "default",
                    "prompt": "Manual approval launch."
                })),
                codex_hook(1000, "PermissionRequest", json!({
                    "session_id": "019a0000-0000-7000-8000-000000003029",
                    "turn_id": "turn-non-auto",
                    "transcript_path": "{{provider_home}}/sessions/2026/10/09/rollout-2026-10-09T12-00-00-019a0000-0000-7000-8000-000000003029.jsonl",
                    "cwd": "/workspace/sample",
                    "hook_event_name": "PermissionRequest",
                    "model": "gpt-5.5-codex",
                    "permission_mode": "default",
                    "tool_name": "Bash",
                    "tool_input": { "command": "echo ok" }
                })),
                {
                    "kind": "input",
                    "offset_ms": 2000,
                    "channel": {
                        "type": "session_file",
                        "path": "sessions/2026/10/09/rollout-2026-10-09T12-00-00-019a0000-0000-7000-8000-000000003029.jsonl",
                        "rows": [{
                            "timestamp": "2026-10-09T12:00:02Z",
                            "type": "response_item",
                            "payload": {
                                "type": "custom_tool_call_output",
                                "call_id": "call_non_auto",
                                "output": "Script completed\nWall time 0.1s\nOutput:\nok"
                            }
                        }]
                    }
                },
                {
                    "kind": "checkpoint",
                    "offset_ms": 65000,
                    "status": "waiting",
                    "permission_settled": false
                }
            ]),
        },
        ModeFailingCase {
            adapter: "codex",
            version: "0.163.4",
            scenario: "auto_review_permission",
            mode: Some("auto"),
            element_id: "asks.auto_review_settles",
            steps: json!([
                {
                    "kind": "input",
                    "offset_ms": 0,
                    "channel": {
                        "type": "session_file",
                        "path": "sessions/2026/10/09/rollout-2026-10-09T12-00-00-019a0000-0000-7000-8000-000000006002.jsonl",
                        "rows": [{
                            "timestamp": "2026-10-09T12:00:01Z",
                            "type": "response_item",
                            "payload": {
                                "type": "custom_tool_call",
                                "name": "exec",
                                "call_id": "call_b2_first",
                                "input": "echo first"
                            }
                        }]
                    }
                },
                codex_hook(0, "UserPromptSubmit", json!({
                    "session_id": "019a0000-0000-7000-8000-000000006002",
                    "turn_id": "turn-b2-1",
                    "transcript_path": "{{provider_home}}/sessions/2026/10/09/rollout-2026-10-09T12-00-00-019a0000-0000-7000-8000-000000006002.jsonl",
                    "cwd": "/workspace/sample",
                    "hook_event_name": "UserPromptSubmit",
                    "model": "gpt-5.5-codex",
                    "permission_mode": "auto",
                    "prompt": "Run two commands."
                })),
                codex_hook(1000, "PermissionRequest", json!({
                    "session_id": "019a0000-0000-7000-8000-000000006002",
                    "turn_id": "turn-b2-1",
                    "transcript_path": "{{provider_home}}/sessions/2026/10/09/rollout-2026-10-09T12-00-00-019a0000-0000-7000-8000-000000006002.jsonl",
                    "cwd": "/workspace/sample",
                    "hook_event_name": "PermissionRequest",
                    "model": "gpt-5.5-codex",
                    "permission_mode": "auto",
                    "tool_name": "Bash",
                    "tool_input": { "command": "echo first" }
                })),
                {
                    "kind": "input",
                    "offset_ms": 2000,
                    "channel": {
                        "type": "session_file",
                        "path": "sessions/2026/10/09/rollout-2026-10-09T12-00-00-019a0000-0000-7000-8000-000000006002.jsonl",
                        "rows": [{
                            "timestamp": "2026-10-09T12:00:02Z",
                            "type": "response_item",
                            "payload": {
                                "type": "custom_tool_call_output",
                                "call_id": "call_b2_first",
                                "output": "Script completed\nWall time 0.1s\nOutput:\nfirst"
                            }
                        }]
                    }
                },
                {
                    "kind": "checkpoint",
                    "offset_ms": 2500,
                    "status": "running"
                },
                codex_hook(5000, "PermissionRequest", json!({
                    "session_id": "019a0000-0000-7000-8000-000000006002",
                    "turn_id": "turn-b2-1",
                    "transcript_path": "{{provider_home}}/sessions/2026/10/09/rollout-2026-10-09T12-00-00-019a0000-0000-7000-8000-000000006002.jsonl",
                    "cwd": "/workspace/sample",
                    "hook_event_name": "PermissionRequest",
                    "model": "gpt-5.5-codex",
                    "permission_mode": "auto",
                    "tool_name": "Bash",
                    "tool_input": { "command": "echo second" }
                })),
                {
                    "kind": "checkpoint",
                    "offset_ms": 6000,
                    "status": "running",
                    "permission_settled": false
                }
            ]),
        },
        ModeFailingCase {
            adapter: "codex",
            version: "0.163.5",
            scenario: "auto_review_permission",
            mode: Some("auto"),
            element_id: "asks.auto_review_settles",
            steps: json!([
                {
                    "kind": "input",
                    "offset_ms": 0,
                    "channel": {
                        "type": "session_file",
                        "path": "sessions/2026/10/09/rollout-2026-10-09T12-00-00-019a0000-0000-7000-8000-000000006003.jsonl",
                        "rows": [{
                            "timestamp": "2026-10-09T12:00:01Z",
                            "type": "response_item",
                            "payload": {
                                "type": "custom_tool_call",
                                "name": "exec",
                                "call_id": "call_b2_turn1",
                                "input": "echo turn1"
                            }
                        }]
                    }
                },
                codex_hook(0, "UserPromptSubmit", json!({
                    "session_id": "019a0000-0000-7000-8000-000000006003",
                    "turn_id": "turn-b2-a",
                    "transcript_path": "{{provider_home}}/sessions/2026/10/09/rollout-2026-10-09T12-00-00-019a0000-0000-7000-8000-000000006003.jsonl",
                    "cwd": "/workspace/sample",
                    "hook_event_name": "UserPromptSubmit",
                    "model": "gpt-5.5-codex",
                    "permission_mode": "auto",
                    "prompt": "Turn 1."
                })),
                codex_hook(1000, "PermissionRequest", json!({
                    "session_id": "019a0000-0000-7000-8000-000000006003",
                    "turn_id": "turn-b2-a",
                    "transcript_path": "{{provider_home}}/sessions/2026/10/09/rollout-2026-10-09T12-00-00-019a0000-0000-7000-8000-000000006003.jsonl",
                    "cwd": "/workspace/sample",
                    "hook_event_name": "PermissionRequest",
                    "model": "gpt-5.5-codex",
                    "permission_mode": "auto",
                    "tool_name": "Bash",
                    "tool_input": { "command": "echo turn1" }
                })),
                {
                    "kind": "input",
                    "offset_ms": 2000,
                    "channel": {
                        "type": "session_file",
                        "path": "sessions/2026/10/09/rollout-2026-10-09T12-00-00-019a0000-0000-7000-8000-000000006003.jsonl",
                        "rows": [{
                            "timestamp": "2026-10-09T12:00:02Z",
                            "type": "response_item",
                            "payload": {
                                "type": "custom_tool_call_output",
                                "call_id": "call_b2_turn1",
                                "output": "Script completed\nWall time 0.1s\nOutput:\nturn1"
                            }
                        }]
                    }
                },
                {
                    "kind": "checkpoint",
                    "offset_ms": 2500,
                    "status": "running"
                },
                codex_hook(3000, "Stop", json!({
                    "session_id": "019a0000-0000-7000-8000-000000006003",
                    "turn_id": "turn-b2-a",
                    "transcript_path": "{{provider_home}}/sessions/2026/10/09/rollout-2026-10-09T12-00-00-019a0000-0000-7000-8000-000000006003.jsonl",
                    "cwd": "/workspace/sample",
                    "hook_event_name": "Stop",
                    "last_assistant_message": "Done."
                })),
                codex_hook(4000, "UserPromptSubmit", json!({
                    "session_id": "019a0000-0000-7000-8000-000000006003",
                    "turn_id": "turn-b2-b",
                    "transcript_path": "{{provider_home}}/sessions/2026/10/09/rollout-2026-10-09T12-00-00-019a0000-0000-7000-8000-000000006003.jsonl",
                    "cwd": "/workspace/sample",
                    "hook_event_name": "UserPromptSubmit",
                    "model": "gpt-5.5-codex",
                    "permission_mode": "auto",
                    "prompt": "Turn 2 ordinary running."
                })),
                {
                    "kind": "checkpoint",
                    "offset_ms": 5000,
                    "status": "running",
                    "permission_settled": false
                }
            ]),
        },
    ];

    let dir = TempDir::new().unwrap();
    for (adapter, version, scenario, _, steps) in &cases {
        write_fixture_sample(dir.path(), adapter, version, scenario, steps.clone());
    }
    for case in &mode_cases {
        write_fixture_sample_with_mode(
            dir.path(),
            case.adapter,
            case.version,
            case.scenario,
            case.mode,
            case.steps.clone(),
        );
    }
    let loaded = corpus_from(dir.path()).expect("failing-evidence ask corpus loads");
    let report = build_report(&loaded).expect("failing-evidence ask corpus replays");

    for (adapter, version, scenario, element_id) in
        cases.iter().map(|(a, v, s, e, _)| (*a, *v, *s, *e)).chain(
            mode_cases
                .iter()
                .map(|c| (c.adapter, c.version, c.scenario, c.element_id)),
        )
    {
        let scenario_report = find_adapter(&report, adapter)
            .versions
            .iter()
            .find(|entry| entry.version == version)
            .unwrap_or_else(|| panic!("missing version {adapter} {version}"))
            .scenarios
            .iter()
            .find(|entry| entry.scenario == scenario)
            .unwrap_or_else(|| panic!("missing scenario {scenario}"));
        assert!(
            scenario_report.unmet.is_empty(),
            "failing-evidence fixture `{adapter} {version} {scenario}` had unmet checkpoints: {:#?}",
            scenario_report.unmet
        );
        assert_eq!(
            *find_outcome(&report, adapter, version, element_id),
            ElementOutcome::Untested,
            "failing-evidence fixture `{adapter} {version} {scenario}` must leave `{element_id}` untested"
        );
    }
}

#[test]
fn ask_witness_fixtures_are_deterministic_and_stable_under_clock_shift() {
    let cases = ask_witness_fixture_cases();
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
            let mut doc = json!({
                "adapter": case.adapter,
                "version": case.version,
                "scenario": case.scenario,
                "provenance": "synthetic",
                "citation": "synthetic ask clock-shift test fixture",
                "clock_epoch": format!("{new_date}T12:00:00Z"),
                "workspace": "/workspace/sample",
                "steps": steps,
            });
            if let Some(mode) = case.permission_mode {
                doc["permission_mode"] = json!(mode);
            }
            fs::write(&path, serde_json::to_string_pretty(&doc).unwrap()).unwrap();
        }
        let loaded = corpus_from(dir.path()).expect("clock-shifted ask fixture corpus loads");
        build_report(&loaded).expect("clock-shifted ask fixture corpus replays")
    };

    let baseline = render_for_year(2026);
    assert_eq!(
        render_for_year(2026),
        baseline,
        "repeated ask replay must be deterministic despite random AskId minting"
    );
    for year in [2016u16, 2036u16] {
        assert_eq!(
            render_for_year(year),
            baseline,
            "ask witness fixtures must replay identically when shifted to {year}"
        );
    }
}

fn subagent_witness_fixture_cases() -> Vec<WitnessFixtureCase> {
    let claude_hook = |offset_ms: u32, event: &str, payload: Value| {
        json!({
            "kind": "input",
            "offset_ms": offset_ms,
            "channel": { "type": "hook", "event": event, "payload": payload }
        })
    };
    let codex_hook = |offset_ms: u32, event: &str, payload: Value| {
        json!({
            "kind": "input",
            "offset_ms": offset_ms,
            "channel": { "type": "hook", "event": event, "payload": payload }
        })
    };

    vec![
        WitnessFixtureCase {
            adapter: "codex",
            version: "0.163.50",
            scenario: "native_subagent",
            expected_observed: &[
                "subagents.child_appears_at_start",
                "subagents.child_settles_on_stop",
                "subagents.child_name_or_type",
                "subagents.child_model",
                "subagents.child_effort",
                "subagents.child_own_tokens",
                "subagents.child_tool_credit",
            ],
            steps: json!([
                {
                    "kind": "input",
                    "offset_ms": 0,
                    "channel": {
                        "type": "session_file",
                        "path": "sessions/2026/10/09/rollout-2026-10-09T12-00-00-019a0000-0000-7000-8000-000000004001.jsonl",
                        "rows": [
                            {
                                "timestamp": "2026-10-09T12:00:00Z",
                                "type": "session_meta",
                                "payload": {
                                    "id": "019a0000-0000-7000-8000-000000004001",
                                    "thread_source": "user",
                                    "cwd": "/workspace/sample"
                                }
                            }
                        ]
                    }
                },
                {
                    "kind": "input",
                    "offset_ms": 0,
                    "channel": {
                        "type": "session_file",
                        "path": "sessions/2026/10/09/rollout-2026-10-09T12-00-01-019a0000-0000-7000-8000-000000004002.jsonl",
                        "rows": [
                            {
                                "timestamp": "2026-10-09T12:00:00.5Z",
                                "type": "session_meta",
                                "payload": {
                                    "id": "019a0000-0000-7000-8000-000000004002",
                                    "thread_source": "subagent",
                                    "parent_thread_id": "019a0000-0000-7000-8000-000000004001",
                                    "agent_nickname": "Atlas",
                                    "agent_path": "//root//research/explore/",
                                    "agent_role": "explorer",
                                    "multi_agent_version": "v2",
                                    "source": {
                                        "subagent": {
                                            "thread_spawn": {
                                                "parent_thread_id": "019a0000-0000-7000-8000-000000004001",
                                                "depth": 1
                                            }
                                        }
                                    }
                                }
                            },
                            {
                                "timestamp": "2026-10-09T12:00:00.5Z",
                                "type": "turn_context",
                                "payload": {
                                    "model": "gpt-5.5-codex-mini",
                                    "effort": "high"
                                }
                            },
                            {
                                "timestamp": "2026-10-09T12:00:00.5Z",
                                "type": "event_msg",
                                "payload": {
                                    "type": "token_count",
                                    "info": {
                                        "last_token_usage": {
                                            "input_tokens": 300,
                                            "cached_input_tokens": 200,
                                            "cache_write_input_tokens": 50,
                                            "output_tokens": 21,
                                            "total_tokens": 321
                                        },
                                        "model_context_window": 1000
                                    }
                                }
                            }
                        ]
                    }
                },
                codex_hook(0, "UserPromptSubmit", json!({
                    "session_id": "019a0000-0000-7000-8000-000000004001",
                    "turn_id": "turn-parent",
                    "transcript_path": "{{provider_home}}/sessions/2026/10/09/rollout-2026-10-09T12-00-00-019a0000-0000-7000-8000-000000004001.jsonl",
                    "cwd": "/workspace/sample",
                    "hook_event_name": "UserPromptSubmit",
                    "prompt": "Delegate search to a subagent."
                })),
                codex_hook(500, "SubagentStart", json!({
                    "session_id": "019a0000-0000-7000-8000-000000004001",
                    "agent_id": "019a0000-0000-7000-8000-000000004002",
                    "agent_type": "default",
                    "transcript_path": "{{provider_home}}/sessions/2026/10/09/rollout-2026-10-09T12-00-00-019a0000-0000-7000-8000-000000004001.jsonl",
                    "agent_transcript_path": "{{provider_home}}/sessions/2026/10/09/rollout-2026-10-09T12-00-01-019a0000-0000-7000-8000-000000004002.jsonl",
                    "cwd": "/workspace/sample"
                })),
                codex_hook(1000, "PostToolUse", json!({
                    "session_id": "019a0000-0000-7000-8000-000000004001",
                    "agent_id": "019a0000-0000-7000-8000-000000004002",
                    "agent_type": "default",
                    "transcript_path": "{{provider_home}}/sessions/2026/10/09/rollout-2026-10-09T12-00-00-019a0000-0000-7000-8000-000000004001.jsonl",
                    "agent_transcript_path": "{{provider_home}}/sessions/2026/10/09/rollout-2026-10-09T12-00-01-019a0000-0000-7000-8000-000000004002.jsonl",
                    "cwd": "/workspace/sample",
                    "tool_name": "Grep"
                })),
                {
                    "kind": "checkpoint",
                    "tool_calls": {},
                    "child_tool_calls": { "Grep": 1 },
                    "sub_agents": [{
                        "id": "019a0000-0000-7000-8000-000000004002",
                        "provider_native": true,
                        "name": "Atlas",
                        "model": "gpt-5.5-codex-mini",
                        "effort": "high",
                        "tokens": { "kind": "window", "count": 300 },
                        "status": "running",
                        "phase": "reasoning",
                        "last_activity_offset_ms": 1000
                    }]
                },
                codex_hook(2000, "SubagentStop", json!({
                    "session_id": "019a0000-0000-7000-8000-000000004001",
                    "agent_id": "019a0000-0000-7000-8000-000000004002",
                    "agent_type": "default",
                    "transcript_path": "{{provider_home}}/sessions/2026/10/09/rollout-2026-10-09T12-00-00-019a0000-0000-7000-8000-000000004001.jsonl",
                    "agent_transcript_path": "{{provider_home}}/sessions/2026/10/09/rollout-2026-10-09T12-00-01-019a0000-0000-7000-8000-000000004002.jsonl",
                    "cwd": "/workspace/sample"
                })),
                {
                    "kind": "checkpoint",
                    "sub_agents": [{
                        "id": "019a0000-0000-7000-8000-000000004002",
                        "provider_native": true,
                        "name": "Atlas",
                        "status": "success",
                        "phase": "idle"
                    }]
                }
            ]),
        },
        WitnessFixtureCase {
            adapter: "claude",
            version: "2.1.350",
            scenario: "child_lifecycle_states",
            expected_observed: &["subagents.child_lifecycle_states"],
            steps: json!([
                claude_hook(0, "UserPromptSubmit", json!({
                    "session_id": "00000000-0000-4000-8000-000000004010",
                    "cwd": "/workspace/sample",
                    "hook_event_name": "UserPromptSubmit",
                    "prompt": "Run child through all lifecycle states."
                })),
                claude_hook(500, "SubagentStart", json!({
                    "session_id": "00000000-0000-4000-8000-000000004010",
                    "agent_id": "child-b12",
                    "subagent_type": "Explore",
                    "cwd": "/workspace/sample",
                    "hook_event_name": "SubagentStart"
                })),
                claude_hook(1000, "PostToolUse", json!({
                    "session_id": "00000000-0000-4000-8000-000000004010",
                    "agent_id": "child-b12",
                    "cwd": "/workspace/sample",
                    "hook_event_name": "PostToolUse",
                    "tool_name": "Read",
                    "tool_input": { "file_path": "/workspace/sample/README.md" }
                })),
                {
                    "kind": "checkpoint",
                    "sub_agents": [{
                        "id": "child-b12",
                        "provider_native": true,
                        "name": "Explore",
                        "status": "running",
                        "phase": "reasoning"
                    }]
                },
                claude_hook(1500, "PermissionRequest", json!({
                    "session_id": "00000000-0000-4000-8000-000000004010",
                    "agent_id": "child-b12",
                    "cwd": "/workspace/sample",
                    "hook_event_name": "PermissionRequest",
                    "tool_name": "Bash",
                    "tool_input": { "command": "ls" }
                })),
                {
                    "kind": "checkpoint",
                    "sub_agents": [{
                        "id": "child-b12",
                        "provider_native": true,
                        "name": "Explore",
                        "status": "waiting"
                    }]
                },
                claude_hook(2000, "PreCompact", json!({
                    "session_id": "00000000-0000-4000-8000-000000004010",
                    "agent_id": "child-b12",
                    "cwd": "/workspace/sample",
                    "hook_event_name": "PreCompact",
                    "trigger": "auto"
                })),
                {
                    "kind": "checkpoint",
                    "sub_agents": [{
                        "id": "child-b12",
                        "provider_native": true,
                        "name": "Explore",
                        "status": "running",
                        "phase": "reasoning",
                        "compacting": true
                    }]
                },
                claude_hook(2500, "PostCompact", json!({
                    "session_id": "00000000-0000-4000-8000-000000004010",
                    "agent_id": "child-b12",
                    "cwd": "/workspace/sample",
                    "hook_event_name": "PostCompact",
                    "trigger": "auto"
                })),
                claude_hook(3000, "Stop", json!({
                    "session_id": "00000000-0000-4000-8000-000000004010",
                    "agent_id": "child-b12",
                    "cwd": "/workspace/sample",
                    "hook_event_name": "Stop",
                    "stop_hook_active": false,
                    "background_tasks": [{
                        "id": "bg-c1",
                        "type": "shell",
                        "status": "running",
                        "description": "watch"
                    }]
                })),
                {
                    "kind": "checkpoint",
                    "sub_agents": [{
                        "id": "child-b12",
                        "provider_native": true,
                        "name": "Explore",
                        "status": "running",
                        "phase": "parked",
                        "compaction_count": 1
                    }]
                },
                claude_hook(3500, "SubagentStop", json!({
                    "session_id": "00000000-0000-4000-8000-000000004010",
                    "agent_id": "child-b12",
                    "subagent_type": "Explore",
                    "cwd": "/workspace/sample",
                    "hook_event_name": "SubagentStop"
                })),
                {
                    "kind": "checkpoint",
                    "sub_agents": [{
                        "id": "child-b12",
                        "provider_native": true,
                        "name": "Explore",
                        "status": "success",
                        "compaction_count": 1
                    }]
                }
            ]),
        },
        WitnessFixtureCase {
            adapter: "codex",
            version: "0.163.50",
            scenario: "child_stop_outcome",
            expected_observed: &["subagents.child_stop_outcome"],
            steps: json!([
                {
                    "kind": "input",
                    "offset_ms": 0,
                    "channel": {
                        "type": "session_file",
                        "path": "sessions/2026/10/09/rollout-2026-10-09T12-00-02-019a0000-0000-7000-8000-000000004012.jsonl",
                        "rows": [
                            {
                                "timestamp": "2026-10-09T12:00:01Z",
                                "type": "session_meta",
                                "payload": {
                                    "id": "019a0000-0000-7000-8000-000000004012",
                                    "thread_source": "subagent"
                                }
                            },
                            {
                                "timestamp": "2026-10-09T12:00:02Z",
                                "type": "event_msg",
                                "payload": {
                                    "type": "stream_error",
                                    "message": "child tool crashed"
                                }
                            }
                        ]
                    }
                },
                codex_hook(0, "UserPromptSubmit", json!({
                    "session_id": "019a0000-0000-7000-8000-000000004011",
                    "cwd": "/workspace/sample",
                    "hook_event_name": "UserPromptSubmit",
                    "prompt": "Run two children."
                })),
                codex_hook(500, "SubagentStart", json!({
                    "session_id": "019a0000-0000-7000-8000-000000004011",
                    "agent_id": "child-ok",
                    "agent_type": "review",
                    "cwd": "/workspace/sample"
                })),
                codex_hook(1000, "SubagentStop", json!({
                    "session_id": "019a0000-0000-7000-8000-000000004011",
                    "agent_id": "child-ok",
                    "agent_type": "review",
                    "cwd": "/workspace/sample"
                })),
                codex_hook(1500, "SubagentStart", json!({
                    "session_id": "019a0000-0000-7000-8000-000000004011",
                    "agent_id": "019a0000-0000-7000-8000-000000004012",
                    "agent_type": "explorer",
                    "cwd": "/workspace/sample"
                })),
                codex_hook(2000, "SubagentStop", json!({
                    "session_id": "019a0000-0000-7000-8000-000000004011",
                    "agent_id": "019a0000-0000-7000-8000-000000004012",
                    "agent_type": "explorer",
                    "agent_transcript_path": "{{provider_home}}/sessions/2026/10/09/rollout-2026-10-09T12-00-02-019a0000-0000-7000-8000-000000004012.jsonl",
                    "cwd": "/workspace/sample"
                })),
                {
                    "kind": "checkpoint",
                    "sub_agents": [
                        {
                            "id": "child-ok",
                            "provider_native": true,
                            "name": "review",
                            "status": "success"
                        },
                        {
                            "id": "019a0000-0000-7000-8000-000000004012",
                            "provider_native": true,
                            "name": "explorer",
                            "status": "failed"
                        }
                    ]
                }
            ]),
        },
        WitnessFixtureCase {
            adapter: "claude",
            version: "2.1.350",
            scenario: "child_compaction",
            expected_observed: &[
                "subagents.child_compacting_isolated",
                "subagents.child_compaction_count",
            ],
            steps: json!([
                claude_hook(0, "UserPromptSubmit", json!({
                    "session_id": "00000000-0000-4000-8000-000000004020",
                    "cwd": "/workspace/sample",
                    "hook_event_name": "UserPromptSubmit",
                    "prompt": "Compact only inside the child."
                })),
                claude_hook(500, "SubagentStart", json!({
                    "session_id": "00000000-0000-4000-8000-000000004020",
                    "agent_id": "child-compact",
                    "subagent_type": "Explore",
                    "cwd": "/workspace/sample",
                    "hook_event_name": "SubagentStart"
                })),
                claude_hook(1000, "PreCompact", json!({
                    "session_id": "00000000-0000-4000-8000-000000004020",
                    "agent_id": "child-compact",
                    "cwd": "/workspace/sample",
                    "hook_event_name": "PreCompact",
                    "trigger": "auto"
                })),
                {
                    "kind": "checkpoint",
                    "compacting": false,
                    "sub_agents": [{
                        "id": "child-compact",
                        "provider_native": true,
                        "name": "Explore",
                        "status": "running",
                        "phase": "reasoning",
                        "compacting": true
                    }]
                },
                claude_hook(1500, "PostCompact", json!({
                    "session_id": "00000000-0000-4000-8000-000000004020",
                    "agent_id": "child-compact",
                    "cwd": "/workspace/sample",
                    "hook_event_name": "PostCompact",
                    "trigger": "auto"
                })),
                {
                    "kind": "checkpoint",
                    "compacting": false,
                    "sub_agents": [{
                        "id": "child-compact",
                        "provider_native": true,
                        "name": "Explore",
                        "status": "running",
                        "phase": "reasoning",
                        "compacting": false,
                        "compaction_count": 1
                    }]
                }
            ]),
        },
        WitnessFixtureCase {
            adapter: "claude",
            version: "2.1.350",
            scenario: "parent_parked_child",
            expected_observed: &[
                "subagents.parent_parked_on_child",
                "subagents.parked_parent_settles",
            ],
            steps: json!([
                claude_hook(0, "UserPromptSubmit", json!({
                    "session_id": "00000000-0000-4000-8000-000000004030",
                    "cwd": "/workspace/sample",
                    "hook_event_name": "UserPromptSubmit",
                    "prompt": "Park on async subagent."
                })),
                claude_hook(500, "SubagentStart", json!({
                    "session_id": "00000000-0000-4000-8000-000000004030",
                    "agent_id": "child-bg",
                    "subagent_type": "Explore",
                    "cwd": "/workspace/sample",
                    "hook_event_name": "SubagentStart"
                })),
                claude_hook(1000, "Stop", json!({
                    "session_id": "00000000-0000-4000-8000-000000004030",
                    "cwd": "/workspace/sample",
                    "hook_event_name": "Stop",
                    "stop_hook_active": false,
                    "background_tasks": [{
                        "id": "child-bg",
                        "type": "agent",
                        "status": "running",
                        "description": "Explore"
                    }]
                })),
                {
                    "kind": "checkpoint",
                    "status": "running",
                    "phase": "parked",
                    "parent_left_parked": false
                },
                claude_hook(1500, "SubagentStop", json!({
                    "session_id": "00000000-0000-4000-8000-000000004030",
                    "agent_id": "child-bg",
                    "subagent_type": "Explore",
                    "cwd": "/workspace/sample",
                    "hook_event_name": "SubagentStop"
                })),
                claude_hook(2000, "Stop", json!({
                    "session_id": "00000000-0000-4000-8000-000000004030",
                    "cwd": "/workspace/sample",
                    "hook_event_name": "Stop",
                    "stop_hook_active": false,
                    "background_tasks": [],
                    "last_assistant_message": "Subagent completed."
                })),
                {
                    "kind": "checkpoint",
                    "status": "success",
                    "phase": "idle",
                    "parent_left_parked": true
                }
            ]),
        },
        WitnessFixtureCase {
            adapter: "claude",
            version: "2.1.367",
            scenario: "parent_parked_child",
            expected_observed: &[
                "subagents.parent_parked_on_child",
                "subagents.parked_parent_settles",
            ],
            steps: json!([
                claude_hook(0, "UserPromptSubmit", json!({
                    "session_id": "00000000-0000-4000-8000-000000004067",
                    "cwd": "/workspace/sample",
                    "hook_event_name": "UserPromptSubmit",
                    "prompt": "Park on async subagent and resume via task-notification."
                })),
                claude_hook(500, "SubagentStart", json!({
                    "session_id": "00000000-0000-4000-8000-000000004067",
                    "agent_id": "child-bg-tn",
                    "subagent_type": "Explore",
                    "cwd": "/workspace/sample",
                    "hook_event_name": "SubagentStart"
                })),
                claude_hook(1000, "Stop", json!({
                    "session_id": "00000000-0000-4000-8000-000000004067",
                    "cwd": "/workspace/sample",
                    "hook_event_name": "Stop",
                    "stop_hook_active": false,
                    "background_tasks": [{
                        "id": "child-bg-tn",
                        "type": "agent",
                        "status": "running",
                        "description": "Explore"
                    }]
                })),
                {
                    "kind": "checkpoint",
                    "status": "running",
                    "phase": "parked",
                    "parent_left_parked": false
                },
                claude_hook(1500, "SubagentStop", json!({
                    "session_id": "00000000-0000-4000-8000-000000004067",
                    "agent_id": "child-bg-tn",
                    "subagent_type": "Explore",
                    "cwd": "/workspace/sample",
                    "hook_event_name": "SubagentStop"
                })),
                claude_hook(2000, "UserPromptSubmit", json!({
                    "session_id": "00000000-0000-4000-8000-000000004067",
                    "cwd": "/workspace/sample",
                    "hook_event_name": "UserPromptSubmit",
                    "prompt": "<task-notification>\n<task-id>child-bg-tn</task-id>\n<status>completed</status>\n</task-notification>"
                })),
                {
                    "kind": "checkpoint",
                    "status": "running",
                    "phase": "reasoning",
                    "parent_left_parked": true
                }
            ]),
        },
        WitnessFixtureCase {
            adapter: "claude",
            version: "2.1.368",
            scenario: "parent_parked_child",
            expected_observed: &[
                "subagents.parent_parked_on_child",
                "subagents.parked_parent_settles",
            ],
            steps: json!([
                claude_hook(0, "UserPromptSubmit", json!({
                    "session_id": "00000000-0000-4000-8000-000000004068",
                    "cwd": "/workspace/sample",
                    "hook_event_name": "UserPromptSubmit",
                    "prompt": "Park on background REPL script then settle on later Stop."
                })),
                claude_hook(500, "PreToolUse", json!({
                    "session_id": "00000000-0000-4000-8000-000000004068",
                    "cwd": "/workspace/sample",
                    "hook_event_name": "PreToolUse",
                    "tool_name": "REPL",
                    "tool_use_id": "toolu_repl_b27_stop",
                    "tool_input": {
                        "code": "await $`sleep 75`; 'slept'",
                        "description": "long sleep"
                    }
                })),
                claude_hook(1000, "Stop", json!({
                    "session_id": "00000000-0000-4000-8000-000000004068",
                    "cwd": "/workspace/sample",
                    "hook_event_name": "Stop",
                    "stop_hook_active": false,
                    "background_tasks": [{
                        "id": "code-b27-stop",
                        "type": "code",
                        "status": "running",
                        "description": "long sleep"
                    }]
                })),
                {
                    "kind": "checkpoint",
                    "status": "running",
                    "phase": "parked",
                    "parent_left_parked": false
                },
                claude_hook(2000, "Stop", json!({
                    "session_id": "00000000-0000-4000-8000-000000004068",
                    "cwd": "/workspace/sample",
                    "hook_event_name": "Stop",
                    "stop_hook_active": false,
                    "background_tasks": [],
                    "last_assistant_message": "Script finished."
                })),
                {
                    "kind": "checkpoint",
                    "status": "success",
                    "phase": "idle",
                    "parent_left_parked": true
                }
            ]),
        },
        WitnessFixtureCase {
            adapter: "claude",
            version: "2.1.369",
            scenario: "parent_parked_child",
            expected_observed: &[
                "subagents.parent_parked_on_child",
                "subagents.parked_parent_settles",
            ],
            steps: json!([
                claude_hook(0, "UserPromptSubmit", json!({
                    "session_id": "00000000-0000-4000-8000-000000004069",
                    "cwd": "/workspace/sample",
                    "hook_event_name": "UserPromptSubmit",
                    "prompt": "Park on background REPL script then settle on REPL PostToolUse."
                })),
                claude_hook(500, "PreToolUse", json!({
                    "session_id": "00000000-0000-4000-8000-000000004069",
                    "cwd": "/workspace/sample",
                    "hook_event_name": "PreToolUse",
                    "tool_name": "REPL",
                    "tool_use_id": "toolu_repl_b27_post",
                    "tool_input": {
                        "code": "await $`sleep 75`; 'slept'",
                        "description": "long sleep"
                    }
                })),
                claude_hook(1000, "Stop", json!({
                    "session_id": "00000000-0000-4000-8000-000000004069",
                    "cwd": "/workspace/sample",
                    "hook_event_name": "Stop",
                    "stop_hook_active": false,
                    "background_tasks": [{
                        "id": "code-b27-post",
                        "type": "code",
                        "status": "running",
                        "description": "long sleep"
                    }]
                })),
                {
                    "kind": "checkpoint",
                    "status": "running",
                    "phase": "parked",
                    "parent_left_parked": false
                },
                claude_hook(2000, "PostToolUse", json!({
                    "session_id": "00000000-0000-4000-8000-000000004069",
                    "cwd": "/workspace/sample",
                    "hook_event_name": "PostToolUse",
                    "tool_name": "REPL",
                    "tool_use_id": "toolu_repl_b27_post",
                    "tool_input": {
                        "code": "await $`sleep 75`; 'slept'",
                        "description": "long sleep"
                    },
                    "tool_response": {
                        "code": "await",
                        "result": "slept",
                        "stdout": "",
                        "stderr": ""
                    }
                })),
                {
                    "kind": "checkpoint",
                    "status": "running",
                    "phase": "acting",
                    "parent_left_parked": true
                }
            ]),
        },
        WitnessFixtureCase {
            adapter: "claude",
            version: "2.1.350",
            scenario: "background_shells",
            expected_observed: &[
                "subagents.background_shells_listed",
                "subagents.background_shell_removed",
            ],
            steps: json!([
                claude_hook(0, "UserPromptSubmit", json!({
                    "session_id": "00000000-0000-4000-8000-000000004040",
                    "cwd": "/workspace/sample",
                    "hook_event_name": "UserPromptSubmit",
                    "prompt": "Run background cargo check."
                })),
                claude_hook(500, "PostToolUse", json!({
                    "session_id": "00000000-0000-4000-8000-000000004040",
                    "cwd": "/workspace/sample",
                    "hook_event_name": "PostToolUse",
                    "tool_name": "Bash",
                    "tool_input": {
                        "command": "cargo check",
                        "description": "Check build"
                    },
                    "tool_response": {
                        "stdout": "",
                        "stderr": "",
                        "backgroundTaskId": "bg-shell-1"
                    }
                })),
                {
                    "kind": "checkpoint",
                    "background_shells": [{
                        "label": "Check build",
                        "started_at_offset_ms": 500
                    }],
                    "background_shell_removed_by_report": false
                },
                claude_hook(2000, "Stop", json!({
                    "session_id": "00000000-0000-4000-8000-000000004040",
                    "cwd": "/workspace/sample",
                    "hook_event_name": "Stop",
                    "stop_hook_active": false,
                    "background_tasks": [],
                    "last_assistant_message": "Build finished."
                })),
                {
                    "kind": "checkpoint",
                    "background_shells": [],
                    "background_shell_removed_by_report": true
                }
            ]),
        },
        WitnessFixtureCase {
            adapter: "claude",
            version: "2.1.350",
            scenario: "background_script",
            expected_observed: &["subagents.background_script_shown"],
            steps: json!([
                claude_hook(0, "UserPromptSubmit", json!({
                    "session_id": "00000000-0000-4000-8000-000000004050",
                    "cwd": "/workspace/sample",
                    "hook_event_name": "UserPromptSubmit",
                    "prompt": "Run indexing script."
                })),
                claude_hook(500, "PreToolUse", json!({
                    "session_id": "00000000-0000-4000-8000-000000004050",
                    "cwd": "/workspace/sample",
                    "hook_event_name": "PreToolUse",
                    "tool_name": "REPL",
                    "tool_use_id": "toolu_repl_b35",
                    "tool_input": { "description": "index repo" }
                })),
                {
                    "kind": "checkpoint",
                    "offset_ms": 31000,
                    "shown_scripts": [{
                        "label": "index repo",
                        "started_at_offset_ms": 500
                    }],
                    "yielding_scripts": 0
                },
                claude_hook(32000, "PreToolUse", json!({
                    "session_id": "00000000-0000-4000-8000-000000004050",
                    "cwd": "/workspace/sample",
                    "hook_event_name": "PreToolUse",
                    "tool_name": "AskUserQuestion",
                    "tool_use_id": "repl_ask_b35",
                    "tool_input": {
                        "questions": [{ "question": "Continue indexing?" }]
                    }
                })),
                {
                    "kind": "checkpoint",
                    "status": "waiting",
                    "open_ask": { "state": "present", "kind": "question", "ordinal": 1 },
                    "shown_scripts": [],
                    "yielding_scripts": 1
                }
            ]),
        },
        WitnessFixtureCase {
            adapter: "claude",
            version: "2.1.350",
            scenario: "child_permission",
            expected_observed: &["asks.child_permission_attributed"],
            steps: json!([
                claude_hook(0, "UserPromptSubmit", json!({
                    "session_id": "00000000-0000-4000-8000-000000004060",
                    "cwd": "/workspace/sample",
                    "hook_event_name": "UserPromptSubmit",
                    "prompt": "Spawn child that asks for permission."
                })),
                claude_hook(500, "SubagentStart", json!({
                    "session_id": "00000000-0000-4000-8000-000000004060",
                    "agent_id": "child-a57",
                    "subagent_type": "Explore",
                    "cwd": "/workspace/sample",
                    "hook_event_name": "SubagentStart"
                })),
                claude_hook(1000, "PermissionRequest", json!({
                    "session_id": "00000000-0000-4000-8000-000000004060",
                    "agent_id": "child-a57",
                    "cwd": "/workspace/sample",
                    "hook_event_name": "PermissionRequest",
                    "tool_name": "Bash",
                    "tool_input": { "command": "ls -la" }
                })),
                {
                    "kind": "checkpoint",
                    "status": "waiting",
                    "sub_agents": [{
                        "id": "child-a57",
                        "provider_native": true,
                        "name": "Explore",
                        "status": "waiting"
                    }],
                    "delegated_wait": {
                        "state": "present",
                        "child_id": "child-a57",
                        "handle": "Explore",
                        "detail": "Bash: ls -la"
                    },
                    "listed_asks": [{
                        "owner": { "scope": "child", "child_id": "child-a57" },
                        "ordinal": 1,
                        "kind": "permission",
                        "delivery": "blocking",
                        "detail": "Bash: ls -la"
                    }]
                }
            ]),
        },
        WitnessFixtureCase {
            adapter: "claude",
            version: "2.1.350",
            scenario: "child_question",
            expected_observed: &["asks.child_question_ask_id"],
            steps: json!([
                claude_hook(0, "UserPromptSubmit", json!({
                    "session_id": "00000000-0000-4000-8000-000000004070",
                    "cwd": "/workspace/sample",
                    "hook_event_name": "UserPromptSubmit",
                    "prompt": "Spawn child that asks a question."
                })),
                claude_hook(500, "SubagentStart", json!({
                    "session_id": "00000000-0000-4000-8000-000000004070",
                    "agent_id": "child-a58",
                    "subagent_type": "Explore",
                    "cwd": "/workspace/sample",
                    "hook_event_name": "SubagentStart"
                })),
                claude_hook(1000, "PreToolUse", json!({
                    "session_id": "00000000-0000-4000-8000-000000004070",
                    "agent_id": "child-a58",
                    "cwd": "/workspace/sample",
                    "hook_event_name": "PreToolUse",
                    "tool_name": "AskUserQuestion",
                    "tool_use_id": "toolu_child_a58",
                    "tool_input": {
                        "questions": [{ "question": "Which branch?" }]
                    }
                })),
                {
                    "kind": "checkpoint",
                    "status": "waiting",
                    "listed_asks": [{
                        "owner": { "scope": "child", "child_id": "child-a58" },
                        "ordinal": 1,
                        "kind": "question",
                        "delivery": "blocking",
                        "detail": "Which branch?"
                    }]
                }
            ]),
        },
        WitnessFixtureCase {
            adapter: "codex",
            version: "0.163.50",
            scenario: "denial_vs_interrupt",
            expected_observed: &["control.interrupt_confirmed", "state.denial_vs_interrupt"],
            steps: json!([
                codex_hook(0, "UserPromptSubmit", json!({
                    "session_id": "019a0000-0000-7000-8000-000000004080",
                    "turn_id": "turn-1",
                    "cwd": "/workspace/sample",
                    "hook_event_name": "UserPromptSubmit",
                    "prompt": "Start turn to interrupt."
                })),
                {
                    "kind": "checkpoint",
                    "status": "running"
                },
                codex_hook(500, "Interrupt", json!({
                    "session_id": "019a0000-0000-7000-8000-000000004080",
                    "turn_id": "turn-1",
                    "cwd": "/workspace/sample",
                    "hook_event_name": "Interrupt"
                })),
                {
                    "kind": "checkpoint",
                    "status": "idle",
                    "turn_interrupted": true
                },
                codex_hook(1000, "UserPromptSubmit", json!({
                    "session_id": "019a0000-0000-7000-8000-000000004080",
                    "turn_id": "turn-2",
                    "cwd": "/workspace/sample",
                    "hook_event_name": "UserPromptSubmit",
                    "prompt": "Trigger refusal."
                })),
                {
                    "kind": "input",
                    "offset_ms": 1400,
                    "channel": {
                        "type": "session_file",
                        "path": "sessions/2026/10/09/rollout-2026-10-09T12-00-00-019a0000-0000-7000-8000-000000004080.jsonl",
                        "rows": [
                            {
                                "timestamp": "2026-10-09T12:00:01Z",
                                "type": "event_msg",
                                "payload": { "type": "task_started", "turn_id": "turn-2" }
                            },
                            {
                                "timestamp": "2026-10-09T12:00:01.400Z",
                                "type": "event_msg",
                                "payload": {
                                    "type": "stream_error",
                                    "message": "Request refused by policy"
                                }
                            }
                        ]
                    }
                },
                codex_hook(1500, "Stop", json!({
                    "session_id": "019a0000-0000-7000-8000-000000004080",
                    "turn_id": "turn-2",
                    "cwd": "/workspace/sample",
                    "transcript_path": "{{provider_home}}/sessions/2026/10/09/rollout-2026-10-09T12-00-00-019a0000-0000-7000-8000-000000004080.jsonl",
                    "hook_event_name": "Stop"
                })),
                {
                    "kind": "checkpoint",
                    "status": "failed",
                    "turn_error_label": "Request refused by policy"
                }
            ]),
        },
        WitnessFixtureCase {
            adapter: "grok",
            version: "0.3.68",
            scenario: "denial_vs_interrupt",
            expected_observed: &["control.interrupt_confirmed"],
            steps: json!([
                {
                    "kind": "input",
                    "offset_ms": 0,
                    "channel": {
                        "type": "hook",
                        "event": "UserPromptSubmit",
                        "payload": {
                            "sessionId": "grok-sess-c14-user-int",
                            "cwd": "/workspace/sample",
                            "prompt": "Start turn to interrupt."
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
                        "event": "StopCancelled",
                        "payload": {
                            "sessionId": "grok-sess-c14-user-int",
                            "cwd": "/workspace/sample",
                            "reason": "user_interrupt",
                            "cancelledBy": "user"
                        }
                    }
                },
                {
                    "kind": "checkpoint",
                    "status": "idle",
                    "turn_interrupted": true
                }
            ]),
        },
        WitnessFixtureCase {
            adapter: "grok",
            version: "0.3.50",
            scenario: "native_subagent",
            expected_observed: &[
                "subagents.child_appears_at_start",
                "subagents.child_settles_on_stop",
                "subagents.child_name_or_type",
                "subagents.child_tool_credit",
            ],
            steps: json!([
                {
                    "kind": "input",
                    "offset_ms": 0,
                    "channel": {
                        "type": "hook",
                        "event": "UserPromptSubmit",
                        "payload": {
                            "sessionId": "grok-parent-1",
                            "cwd": "/workspace/sample",
                            "prompt": "Run grok child."
                        }
                    }
                },
                {
                    "kind": "input",
                    "offset_ms": 500,
                    "channel": {
                        "type": "hook",
                        "event": "SubagentStart",
                        "payload": {
                            "sessionId": "grok-parent-1",
                            "subagentId": "grok-child-1",
                            "subagentType": "researcher",
                            "cwd": "/workspace/sample"
                        }
                    }
                },
                {
                    "kind": "input",
                    "offset_ms": 1000,
                    "channel": {
                        "type": "hook",
                        "event": "PostToolUse",
                        "payload": {
                            "sessionId": "grok-child-1",
                            "subagentType": "researcher",
                            "toolName": "grep_search",
                            "cwd": "/workspace/sample"
                        }
                    }
                },
                {
                    "kind": "checkpoint",
                    "tool_calls": {},
                    "child_tool_calls": { "grep_search": 1 },
                    "sub_agents": [{
                        "id": "grok-child-1",
                        "provider_native": true,
                        "name": "researcher",
                        "status": "running",
                        "phase": "reasoning",
                        "last_activity_offset_ms": 1000
                    }]
                },
                {
                    "kind": "input",
                    "offset_ms": 1500,
                    "channel": {
                        "type": "hook",
                        "event": "Stop",
                        "payload": {
                            "sessionId": "grok-child-1",
                            "subagentType": "researcher",
                            "reason": "end_turn",
                            "cwd": "/workspace/sample"
                        }
                    }
                },
                {
                    "kind": "checkpoint",
                    "sub_agents": [{
                        "id": "grok-child-1",
                        "provider_native": true,
                        "name": "researcher",
                        "status": "success"
                    }]
                }
            ]),
        },
        WitnessFixtureCase {
            adapter: "opencode",
            version: "1.2.50",
            scenario: "native_subagent",
            expected_observed: &[
                "subagents.child_appears_at_start",
                "subagents.child_settles_on_stop",
                "subagents.child_name_or_type",
                "subagents.child_model",
                "subagents.child_effort",
                "subagents.child_own_tokens",
                "subagents.child_tool_credit",
            ],
            steps: json!([
                {
                    "kind": "input",
                    "offset_ms": 0,
                    "channel": {
                        "type": "hook",
                        "event": "chat_message",
                        "payload": {
                            "session_id": "ses_parent_oc",
                            "cwd": "/workspace/sample",
                            "prompt": "Run opencode child."
                        }
                    }
                },
                {
                    "kind": "input",
                    "offset_ms": 500,
                    "channel": {
                        "type": "hook",
                        "event": "SubagentStart",
                        "payload": {
                            "session_id": "ses_child_oc",
                            "parent_session_id": "ses_parent_oc",
                            "cwd": "/workspace/sample",
                            "prompt": "review auth",
                            "model": "claude-sonnet-4-6",
                            "effort": "medium",
                            "input_tokens": 600,
                            "cache_read_input_tokens": 400
                        }
                    }
                },
                {
                    "kind": "input",
                    "offset_ms": 1000,
                    "channel": {
                        "type": "hook",
                        "event": "tool_after",
                        "payload": {
                            "session_id": "ses_child_oc",
                            "cwd": "/workspace/sample",
                            "tool_name": "grep"
                        }
                    }
                },
                {
                    "kind": "checkpoint",
                    "tool_calls": {},
                    "child_tool_calls": { "grep": 1 },
                    "sub_agents": [{
                        "id": "ses_child_oc",
                        "provider_native": true,
                        "name": "review auth",
                        "model": "claude-sonnet-4-6",
                        "effort": "medium",
                        "tokens": { "kind": "window", "count": 1000 },
                        "status": "running",
                        "phase": "reasoning",
                        "last_activity_offset_ms": 1000
                    }]
                },
                {
                    "kind": "input",
                    "offset_ms": 1500,
                    "channel": {
                        "type": "hook",
                        "event": "SubagentStop",
                        "payload": {
                            "session_id": "ses_child_oc",
                            "parent_session_id": "ses_parent_oc",
                            "cwd": "/workspace/sample"
                        }
                    }
                },
                {
                    "kind": "checkpoint",
                    "sub_agents": [{
                        "id": "ses_child_oc",
                        "provider_native": true,
                        "name": "review auth",
                        "status": "success"
                    }]
                }
            ]),
        },
        WitnessFixtureCase {
            adapter: "deepseek",
            version: "0.2.50",
            scenario: "native_subagent",
            expected_observed: &[
                "subagents.child_appears_at_start",
                "subagents.child_settles_on_stop",
                "subagents.child_tool_credit",
            ],
            steps: json!([
                {
                    "kind": "input",
                    "offset_ms": 0,
                    "channel": {
                        "type": "hook",
                        "event": "turn_start",
                        "payload": {
                            "session_id": "ds-parent-1",
                            "cwd": "/workspace/sample",
                            "turn": 1,
                            "prompt": "Run deepseek child."
                        }
                    }
                },
                {
                    "kind": "input",
                    "offset_ms": 500,
                    "channel": {
                        "type": "hook",
                        "event": "subagent_start",
                        "payload": {
                            "session_id": "ds-parent-1",
                            "parent_session_id": "ds-parent-1",
                            "child_id": "ds-child-1",
                            "cwd": "/workspace/sample"
                        }
                    }
                },
                {
                    "kind": "input",
                    "offset_ms": 1000,
                    "channel": {
                        "type": "hook",
                        "event": "tool_end",
                        "payload": {
                            "session_id": "ds-child-1",
                            "cwd": "/workspace/sample",
                            "tool_name": "read_file",
                            "call_id": "call-ds-1"
                        }
                    }
                },
                {
                    "kind": "checkpoint",
                    "tool_calls": {},
                    "child_tool_calls": { "read_file": 1 },
                    "sub_agents": [{
                        "id": "ds-child-1",
                        "provider_native": true,
                        "name": "subagent ds",
                        "status": "running",
                        "phase": "reasoning",
                        "last_activity_offset_ms": 1000
                    }]
                },
                {
                    "kind": "input",
                    "offset_ms": 1500,
                    "channel": {
                        "type": "hook",
                        "event": "subagent_end",
                        "payload": {
                            "session_id": "ds-parent-1",
                            "parent_session_id": "ds-parent-1",
                            "child_id": "ds-child-1",
                            "cwd": "/workspace/sample"
                        }
                    }
                },
                {
                    "kind": "checkpoint",
                    "sub_agents": [{
                        "id": "ds-child-1",
                        "provider_native": true,
                        "name": "subagent ds",
                        "status": "success"
                    }]
                }
            ]),
        },
        WitnessFixtureCase {
            adapter: "antigravity",
            version: "1.5.50",
            scenario: "native_subagent",
            expected_observed: &[
                "subagents.child_appears_at_start",
                "subagents.child_settles_on_stop",
                "subagents.child_model",
                "subagents.child_effort",
                "subagents.child_tool_credit",
            ],
            steps: json!([
                {
                    "kind": "input",
                    "offset_ms": 0,
                    "channel": {
                        "type": "hook",
                        "event": "PreInvocation",
                        "payload": {
                            "conversationId": "00000000-0000-4000-8000-000000004090",
                            "workspacePaths": ["{{workspace}}"],
                            "invocationNum": 0,
                            "initialNumSteps": 1,
                            "lastUserInput": "Run antigravity child.",
                            "modelName": "claude-sonnet-4-6-medium"
                        }
                    }
                },
                {
                    "kind": "input",
                    "offset_ms": 500,
                    "channel": {
                        "type": "hook",
                        "event": "PreInvocation",
                        "payload": {
                            "conversationId": "00000000-0000-4000-8000-000000004091",
                            "workspacePaths": ["{{workspace}}"],
                            "invocationNum": 0,
                            "initialNumSteps": 0,
                            "lastUserInput": "",
                            "modelName": "gemini-3-flash-high"
                        }
                    }
                },
                {
                    "kind": "input",
                    "offset_ms": 1000,
                    "channel": {
                        "type": "hook",
                        "event": "PostToolUse:observed",
                        "payload": {
                            "conversationId": "00000000-0000-4000-8000-000000004091",
                            "workspacePaths": ["{{workspace}}"],
                            "toolCall": { "name": "grep_search" },
                            "modelName": "gemini-3-flash-high"
                        }
                    }
                },
                {
                    "kind": "checkpoint",
                    "tool_calls": {},
                    "child_tool_calls": { "grep_search": 1 },
                    "sub_agents": [{
                        "id": "00000000-0000-4000-8000-000000004091",
                        "provider_native": true,
                        "name": "subagent 00000000",
                        "model": "gemini-3-flash",
                        "effort": "high",
                        "status": "running",
                        "phase": "reasoning",
                        "last_activity_offset_ms": 1000
                    }]
                },
                {
                    "kind": "input",
                    "offset_ms": 1500,
                    "channel": {
                        "type": "hook",
                        "event": "Stop",
                        "payload": {
                            "conversationId": "00000000-0000-4000-8000-000000004091",
                            "workspacePaths": ["{{workspace}}"],
                            "fullyIdle": true,
                            "terminationReason": "NO_TOOL_CALL"
                        }
                    }
                },
                {
                    "kind": "checkpoint",
                    "sub_agents": [{
                        "id": "00000000-0000-4000-8000-000000004091",
                        "provider_native": true,
                        "name": "subagent 00000000",
                        "status": "success"
                    }]
                }
            ]),
        },
        WitnessFixtureCase {
            adapter: "claude",
            version: "2.1.360",
            scenario: "child_clears_wait",
            expected_observed: &["subagents.child_clears_parent_wait"],
            steps: json!([
                claude_hook(0, "UserPromptSubmit", json!({
                    "session_id": "00000000-0000-4000-8000-000000004100",
                    "cwd": "/workspace/sample",
                    "hook_event_name": "UserPromptSubmit",
                    "prompt": "Wait on child tool."
                })),
                claude_hook(500, "PreToolUse", json!({
                    "session_id": "00000000-0000-4000-8000-000000004100",
                    "cwd": "/workspace/sample",
                    "hook_event_name": "PreToolUse",
                    "tool_name": "AskUserQuestion",
                    "tool_use_id": "toolu_b48_shared",
                    "tool_input": {
                        "questions": [{ "question": "Proceed with child edit?" }]
                    }
                })),
                claude_hook(800, "SubagentStart", json!({
                    "session_id": "00000000-0000-4000-8000-000000004100",
                    "agent_id": "child-b48",
                    "subagent_type": "Explore",
                    "cwd": "/workspace/sample",
                    "hook_event_name": "SubagentStart"
                })),
                {
                    "kind": "checkpoint",
                    "status": "waiting",
                    "open_ask": { "state": "present", "kind": "question", "ordinal": 1 },
                    "open_ask_event": "none"
                },
                claude_hook(1200, "PostToolUse", json!({
                    "session_id": "00000000-0000-4000-8000-000000004100",
                    "agent_id": "child-b48",
                    "cwd": "/workspace/sample",
                    "hook_event_name": "PostToolUse",
                    "tool_name": "AskUserQuestion",
                    "tool_use_id": "toolu_b48_shared",
                    "tool_response": {
                        "answers": { "Proceed with child edit?": "Yes" }
                    }
                })),
                {
                    "kind": "checkpoint",
                    "status": "running",
                    "open_ask": { "state": "absent" },
                    "open_ask_event": "retired_subagent_ask_answered",
                    "sub_agents": [{
                        "id": "child-b48",
                        "provider_native": true,
                        "name": "Explore",
                        "status": "running",
                        "phase": "reasoning"
                    }]
                }
            ]),
        },
        WitnessFixtureCase {
            adapter: "claude",
            version: "2.1.361",
            scenario: "interrupted_subagent",
            expected_observed: &["subagents.interrupted_child_stops"],
            steps: json!([
                {
                    "kind": "input",
                    "offset_ms": 0,
                    "channel": {
                        "type": "transcript",
                        "path": "projects/sample/00000000-0000-4000-8000-000000004101.jsonl",
                        "rows": [{
                            "type": "user",
                            "timestamp": "2026-10-09T12:00:00Z",
                            "message": { "role": "user", "content": "Spawn then interrupt child." }
                        }]
                    }
                },
                claude_hook(0, "UserPromptSubmit", json!({
                    "session_id": "00000000-0000-4000-8000-000000004101",
                    "transcript_path": "{{provider_home}}/projects/sample/00000000-0000-4000-8000-000000004101.jsonl",
                    "cwd": "/workspace/sample",
                    "hook_event_name": "UserPromptSubmit",
                    "prompt": "Spawn then interrupt child."
                })),
                claude_hook(500, "SubagentStart", json!({
                    "session_id": "00000000-0000-4000-8000-000000004101",
                    "agent_id": "child-b3-esc",
                    "subagent_type": "Explore",
                    "transcript_path": "{{provider_home}}/projects/sample/00000000-0000-4000-8000-000000004101.jsonl",
                    "cwd": "/workspace/sample",
                    "hook_event_name": "SubagentStart"
                })),
                {
                    "kind": "checkpoint",
                    "interrupted_native_children": [],
                    "sub_agents": [{
                        "id": "child-b3-esc",
                        "provider_native": true,
                        "name": "Explore",
                        "status": "running",
                        "phase": "reasoning"
                    }]
                },
                {
                    "kind": "input",
                    "offset_ms": 1000,
                    "channel": {
                        "type": "transcript",
                        "path": "projects/sample/00000000-0000-4000-8000-000000004101/subagents/agent-child-b3-esc.jsonl",
                        "rows": [{
                            "type": "user",
                            "agentId": "child-b3-esc",
                            "isSidechain": true,
                            "timestamp": "2026-10-09T12:00:01Z",
                            "message": {
                                "role": "user",
                                "content": "[Request interrupted by user for tool use]"
                            }
                        }]
                    }
                },
                claude_hook(1500, "PostToolUse", json!({
                    "session_id": "00000000-0000-4000-8000-000000004101",
                    "transcript_path": "{{provider_home}}/projects/sample/00000000-0000-4000-8000-000000004101.jsonl",
                    "cwd": "/workspace/sample",
                    "hook_event_name": "PostToolUse",
                    "tool_name": "Read"
                })),
                {
                    "kind": "checkpoint",
                    "interrupted_native_children": ["child-b3-esc"],
                    "sub_agents": [{
                        "id": "child-b3-esc",
                        "provider_native": true,
                        "name": "Explore",
                        "status": "success"
                    }]
                }
            ]),
        },
        WitnessFixtureCase {
            adapter: "claude",
            version: "2.1.363",
            scenario: "interrupted_subagent",
            expected_observed: &["subagents.interrupted_child_stops"],
            steps: json!([
                {
                    "kind": "input",
                    "offset_ms": 0,
                    "channel": {
                        "type": "transcript",
                        "path": "projects/sample/00000000-0000-4000-8000-000000006018.jsonl",
                        "rows": [{
                            "type": "user",
                            "timestamp": "2026-10-09T12:00:00Z",
                            "message": { "role": "user", "content": "Two children." }
                        }]
                    }
                },
                claude_hook(0, "UserPromptSubmit", json!({
                    "session_id": "00000000-0000-4000-8000-000000006018",
                    "transcript_path": "{{provider_home}}/projects/sample/00000000-0000-4000-8000-000000006018.jsonl",
                    "cwd": "/workspace/sample",
                    "hook_event_name": "UserPromptSubmit",
                    "prompt": "Two children."
                })),
                claude_hook(500, "SubagentStart", json!({
                    "session_id": "00000000-0000-4000-8000-000000006018",
                    "agent_id": "child-first-normal",
                    "subagent_type": "Explore",
                    "transcript_path": "{{provider_home}}/projects/sample/00000000-0000-4000-8000-000000006018.jsonl",
                    "cwd": "/workspace/sample",
                    "hook_event_name": "SubagentStart"
                })),
                claude_hook(1000, "SubagentStop", json!({
                    "session_id": "00000000-0000-4000-8000-000000006018",
                    "agent_id": "child-first-normal",
                    "subagent_type": "Explore",
                    "cwd": "/workspace/sample",
                    "hook_event_name": "SubagentStop"
                })),
                claude_hook(1500, "SubagentStart", json!({
                    "session_id": "00000000-0000-4000-8000-000000006018",
                    "agent_id": "child-second-interrupted",
                    "subagent_type": "Explore",
                    "transcript_path": "{{provider_home}}/projects/sample/00000000-0000-4000-8000-000000006018.jsonl",
                    "cwd": "/workspace/sample",
                    "hook_event_name": "SubagentStart"
                })),
                {
                    "kind": "input",
                    "offset_ms": 2000,
                    "channel": {
                        "type": "transcript",
                        "path": "projects/sample/00000000-0000-4000-8000-000000006018/subagents/agent-child-second-interrupted.jsonl",
                        "rows": [{
                            "type": "user",
                            "agentId": "child-second-interrupted",
                            "isSidechain": true,
                            "timestamp": "2026-10-09T12:00:02Z",
                            "message": {
                                "role": "user",
                                "content": "[Request interrupted by user for tool use]"
                            }
                        }]
                    }
                },
                claude_hook(2500, "PostToolUse", json!({
                    "session_id": "00000000-0000-4000-8000-000000006018",
                    "transcript_path": "{{provider_home}}/projects/sample/00000000-0000-4000-8000-000000006018.jsonl",
                    "cwd": "/workspace/sample",
                    "hook_event_name": "PostToolUse",
                    "tool_name": "Read"
                })),
                {
                    "kind": "checkpoint",
                    "interrupted_native_children": ["child-second-interrupted"],
                    "sub_agents": [
                        {
                            "id": "child-first-normal",
                            "provider_native": true,
                            "name": "Explore",
                            "status": "success"
                        },
                        {
                            "id": "child-second-interrupted",
                            "provider_native": true,
                            "name": "Explore",
                            "status": "success"
                        }
                    ]
                }
            ]),
        },
        WitnessFixtureCase {
            adapter: "codex",
            version: "0.163.60",
            scenario: "interrupted_subagent",
            expected_observed: &["subagents.interrupted_child_stops"],
            steps: json!([
                codex_hook(0, "UserPromptSubmit", json!({
                    "session_id": "019a0000-0000-7000-8000-000000004102",
                    "turn_id": "turn-1",
                    "cwd": "/workspace/sample",
                    "hook_event_name": "UserPromptSubmit",
                    "prompt": "Spawn codex child."
                })),
                codex_hook(500, "SubagentStart", json!({
                    "session_id": "019a0000-0000-7000-8000-000000004102",
                    "agent_id": "child-codex-esc",
                    "agent_type": "explorer",
                    "cwd": "/workspace/sample"
                })),
                {
                    "kind": "checkpoint",
                    "interrupted_native_children": [],
                    "sub_agents": [{
                        "id": "child-codex-esc",
                        "provider_native": true,
                        "name": "explorer",
                        "status": "running",
                        "phase": "reasoning"
                    }]
                },
                codex_hook(1000, "Interrupt", json!({
                    "session_id": "child-codex-esc",
                    "turn_id": "turn-child-1",
                    "cwd": "/workspace/sample",
                    "hook_event_name": "Interrupt"
                })),
                {
                    "kind": "checkpoint",
                    "interrupted_native_children": ["child-codex-esc"],
                    "sub_agents": [{
                        "id": "child-codex-esc",
                        "provider_native": true,
                        "name": "explorer",
                        "status": "idle"
                    }]
                }
            ]),
        },
        WitnessFixtureCase {
            adapter: "grok",
            version: "0.3.60",
            scenario: "interrupted_subagent",
            expected_observed: &["subagents.interrupted_child_stops"],
            steps: json!([
                {
                    "kind": "input",
                    "offset_ms": 0,
                    "channel": {
                        "type": "hook",
                        "event": "UserPromptSubmit",
                        "payload": {
                            "sessionId": "grok-parent-b3",
                            "cwd": "/workspace/sample",
                            "prompt": "Spawn grok child then cancel."
                        }
                    }
                },
                {
                    "kind": "input",
                    "offset_ms": 500,
                    "channel": {
                        "type": "hook",
                        "event": "SubagentStart",
                        "payload": {
                            "sessionId": "grok-parent-b3",
                            "subagentId": "grok-child-b3",
                            "subagentType": "researcher",
                            "cwd": "/workspace/sample"
                        }
                    }
                },
                {
                    "kind": "checkpoint",
                    "interrupted_native_children": [],
                    "sub_agents": [{
                        "id": "grok-child-b3",
                        "provider_native": true,
                        "name": "researcher",
                        "status": "running",
                        "phase": "reasoning"
                    }]
                },
                {
                    "kind": "input",
                    "offset_ms": 1000,
                    "channel": {
                        "type": "hook",
                        "event": "StopCancelled",
                        "payload": {
                            "sessionId": "grok-child-b3",
                            "subagentType": "researcher",
                            "reason": "user_interrupt",
                            "cancelledBy": "user",
                            "cwd": "/workspace/sample"
                        }
                    }
                },
                {
                    "kind": "input",
                    "offset_ms": 1100,
                    "channel": {
                        "type": "hook",
                        "event": "StopCancelled",
                        "payload": {
                            "sessionId": "grok-parent-b3",
                            "reason": "user_interrupt",
                            "cancelledBy": "user",
                            "cwd": "/workspace/sample"
                        }
                    }
                },
                {
                    "kind": "checkpoint",
                    "status": "idle",
                    "interrupted_native_children": ["grok-child-b3"],
                    "sub_agents": [{
                        "id": "grok-child-b3",
                        "provider_native": true,
                        "name": "researcher",
                        "status": "success"
                    }]
                }
            ]),
        },
        WitnessFixtureCase {
            adapter: "deepseek",
            version: "0.2.51",
            scenario: "interrupted_subagent",
            expected_observed: &["subagents.interrupted_child_stops"],
            steps: json!([
                {
                    "kind": "input",
                    "offset_ms": 0,
                    "channel": {
                        "type": "hook",
                        "event": "turn_start",
                        "payload": {
                            "session_id": "ds-parent-b3-pos",
                            "cwd": "/workspace/sample",
                            "turn": 1,
                            "prompt": "Spawn DeepSeek child then interrupt child turn."
                        }
                    }
                },
                {
                    "kind": "input",
                    "offset_ms": 500,
                    "channel": {
                        "type": "hook",
                        "event": "subagent_start",
                        "payload": {
                            "session_id": "ds-parent-b3-pos",
                            "parent_session_id": "ds-parent-b3-pos",
                            "child_id": "ds-child-b3-pos",
                            "cwd": "/workspace/sample"
                        }
                    }
                },
                {
                    "kind": "input",
                    "offset_ms": 1000,
                    "channel": {
                        "type": "hook",
                        "event": "subagent_end",
                        "payload": {
                            "session_id": "ds-parent-b3-pos",
                            "parent_session_id": "ds-parent-b3-pos",
                            "child_id": "ds-child-b3-pos",
                            "stop_reason": "aborted",
                            "cwd": "/workspace/sample"
                        }
                    }
                },
                {
                    "kind": "checkpoint",
                    "interrupted_native_children": ["ds-child-b3-pos"],
                    "sub_agents": [{
                        "id": "ds-child-b3-pos",
                        "provider_native": true,
                        "name": "subagent ds",
                        "status": "success"
                    }]
                }
            ]),
        },
        WitnessFixtureCase {
            adapter: "claude",
            version: "2.1.362",
            scenario: "native_subagent",
            expected_observed: &[
                "subagents.child_appears_at_start",
                "subagents.child_name_or_type",
                "subagents.child_task_description",
                "subagents.child_model",
                "subagents.child_effort",
            ],
            steps: json!([
                claude_hook(0, "UserPromptSubmit", json!({
                    "session_id": "00000000-0000-4000-8000-000000004103",
                    "cwd": "/workspace/sample",
                    "hook_event_name": "UserPromptSubmit",
                    "prompt": "Spawn described child."
                })),
                claude_hook(500, "SubagentStart", json!({
                    "session_id": "00000000-0000-4000-8000-000000004103",
                    "agent_id": "child-b5",
                    "subagent_type": "Explore",
                    "cwd": "/workspace/sample",
                    "hook_event_name": "SubagentStart"
                })),
                {
                    "kind": "input",
                    "offset_ms": 1000,
                    "channel": {
                        "type": "mod",
                        "payload": {
                            "v": "1.2.0",
                            "event": "agent.spawn",
                            "session_id": "00000000-0000-4000-8000-000000004103",
                            "agent_id": "child-b5",
                            "agents": [{
                                "id": "child-b5",
                                "type": "Explore",
                                "model": "claude-haiku-4-5",
                                "effort": "medium",
                                "description": "Audit store lifecycle parity",
                                "startTime": "2026-10-09T12:00:00.5Z"
                            }]
                        }
                    }
                },
                {
                    "kind": "checkpoint",
                    "sub_agents": [{
                        "id": "child-b5",
                        "provider_native": true,
                        "name": "Explore",
                        "description": "Audit store lifecycle parity",
                        "model": "claude-haiku-4-5",
                        "effort": "medium",
                        "status": "running",
                        "phase": "reasoning"
                    }]
                }
            ]),
        },
        WitnessFixtureCase {
            adapter: "claude",
            version: "2.1.364",
            scenario: "native_subagent",
            expected_observed: &[
                "subagents.child_appears_at_start",
                "subagents.child_name_or_type",
                "subagents.child_task_description",
                "subagents.child_model",
                "subagents.child_effort",
                "subagents.child_own_tokens",
                "subagents.child_dollar_cost",
                "subagents.heading_count_and_cost",
            ],
            steps: json!([
                {
                    "kind": "input",
                    "offset_ms": 0,
                    "channel": {
                        "type": "transcript",
                        "path": "projects/sample/00000000-0000-4000-8000-000000004104.jsonl",
                        "rows": [{
                            "type": "user",
                            "timestamp": "2026-10-09T12:00:00Z",
                            "message": { "role": "user", "content": "Run two priced children." }
                        }]
                    }
                },
                claude_hook(0, "UserPromptSubmit", json!({
                    "session_id": "00000000-0000-4000-8000-000000004104",
                    "transcript_path": "{{provider_home}}/projects/sample/00000000-0000-4000-8000-000000004104.jsonl",
                    "cwd": "/workspace/sample",
                    "hook_event_name": "UserPromptSubmit",
                    "prompt": "Run two priced children."
                })),
                claude_hook(500, "SubagentStart", json!({
                    "session_id": "00000000-0000-4000-8000-000000004104",
                    "agent_id": "child-cost-1",
                    "subagent_type": "Explore",
                    "cwd": "/workspace/sample",
                    "hook_event_name": "SubagentStart"
                })),
                claude_hook(600, "SubagentStart", json!({
                    "session_id": "00000000-0000-4000-8000-000000004104",
                    "agent_id": "child-cost-2",
                    "subagent_type": "Plan",
                    "cwd": "/workspace/sample",
                    "hook_event_name": "SubagentStart"
                })),
                {
                    "kind": "input",
                    "offset_ms": 800,
                    "channel": {
                        "type": "transcript",
                        "path": "projects/sample/00000000-0000-4000-8000-000000004104/subagents/agent-child-cost-1.jsonl",
                        "rows": [{
                            "type": "assistant",
                            "agentId": "child-cost-1",
                            "isSidechain": true,
                            "timestamp": "2026-10-09T12:00:00.8Z",
                            "requestId": "req_child_cost_1a",
                            "message": {
                                "id": "msg_child_cost_1a",
                                "role": "assistant",
                                "model": "claude-sonnet-4-6",
                                "content": [{ "type": "text", "text": "First child turn." }],
                                "usage": { "input_tokens": 1000, "output_tokens": 200 }
                            }
                        }]
                    }
                },
                {
                    "kind": "input",
                    "offset_ms": 900,
                    "channel": {
                        "type": "transcript",
                        "path": "projects/sample/00000000-0000-4000-8000-000000004104/subagents/agent-child-cost-2.jsonl",
                        "rows": [{
                            "type": "assistant",
                            "agentId": "child-cost-2",
                            "isSidechain": true,
                            "timestamp": "2026-10-09T12:00:00.9Z",
                            "requestId": "req_child_cost_2a",
                            "message": {
                                "id": "msg_child_cost_2a",
                                "role": "assistant",
                                "model": "claude-sonnet-4-6",
                                "content": [{ "type": "text", "text": "Second child turn." }],
                                "usage": { "input_tokens": 1500, "output_tokens": 300 }
                            }
                        }]
                    }
                },
                {
                    "kind": "input",
                    "offset_ms": 1000,
                    "channel": {
                        "type": "mod",
                        "payload": {
                            "v": "1.2.0",
                            "event": "tool.call",
                            "session_id": "00000000-0000-4000-8000-000000004104",
                            "transcript_path": "{{provider_home}}/projects/sample/00000000-0000-4000-8000-000000004104.jsonl",
                            "agents": [
                                {
                                    "id": "child-cost-1",
                                    "type": "Explore",
                                    "effort": "medium",
                                    "description": "Audit cost cursor advance",
                                    "startTime": "2026-10-09T12:00:00.5Z"
                                },
                                {
                                    "id": "child-cost-2",
                                    "type": "Plan",
                                    "effort": "high",
                                    "description": "Sum heading spend",
                                    "startTime": "2026-10-09T12:00:00.6Z"
                                }
                            ]
                        }
                    }
                },
                {
                    "kind": "input",
                    "offset_ms": 1400,
                    "channel": {
                        "type": "transcript",
                        "path": "projects/sample/00000000-0000-4000-8000-000000004104/subagents/agent-child-cost-1.jsonl",
                        "rows": [{
                            "type": "assistant",
                            "agentId": "child-cost-1",
                            "isSidechain": true,
                            "timestamp": "2026-10-09T12:00:01.4Z",
                            "requestId": "req_child_cost_1b",
                            "message": {
                                "id": "msg_child_cost_1b",
                                "role": "assistant",
                                "model": "claude-sonnet-4-6",
                                "content": [{ "type": "text", "text": "Incremental child turn." }],
                                "usage": { "input_tokens": 500, "output_tokens": 100 }
                            }
                        }]
                    }
                },
                {
                    "kind": "input",
                    "offset_ms": 1500,
                    "channel": {
                        "type": "mod",
                        "payload": {
                            "v": "1.2.0",
                            "event": "tool.call",
                            "session_id": "00000000-0000-4000-8000-000000004104",
                            "transcript_path": "{{provider_home}}/projects/sample/00000000-0000-4000-8000-000000004104.jsonl",
                            "agents": [
                                {
                                    "id": "child-cost-1",
                                    "type": "Explore",
                                    "effort": "medium",
                                    "description": "Audit cost cursor advance",
                                    "startTime": "2026-10-09T12:00:00.5Z"
                                },
                                {
                                    "id": "child-cost-2",
                                    "type": "Plan",
                                    "effort": "high",
                                    "description": "Sum heading spend",
                                    "startTime": "2026-10-09T12:00:00.6Z"
                                }
                            ]
                        }
                    }
                },
                {
                    "kind": "checkpoint",
                    "subagent_heading": {
                        "count": 2,
                        "cost_micro_usd": 18000
                    },
                    "sub_agents": [
                        {
                            "id": "child-cost-1",
                            "provider_native": true,
                            "name": "Explore",
                            "description": "Audit cost cursor advance",
                            "model": "claude-sonnet-4-6",
                            "effort": "medium",
                            "tokens": { "kind": "window", "count": 500 },
                            "status": "running",
                            "phase": "reasoning",
                            "cost_micro_usd": 9000
                        },
                        {
                            "id": "child-cost-2",
                            "provider_native": true,
                            "name": "Plan",
                            "description": "Sum heading spend",
                            "model": "claude-sonnet-4-6",
                            "effort": "high",
                            "tokens": { "kind": "window", "count": 1500 },
                            "status": "running",
                            "phase": "reasoning",
                            "cost_micro_usd": 9000
                        }
                    ]
                }
            ]),
        },
        WitnessFixtureCase {
            adapter: "claude",
            version: "2.1.365",
            scenario: "subagent_turn_dedup",
            expected_observed: &["subagents.replayed_turn_deduped"],
            steps: json!([
                claude_hook(0, "SessionStart", json!({
                    "session_id": "00000000-0000-4000-8000-000000004105",
                    "transcript_path": "{{provider_home}}/projects/sample/00000000-0000-4000-8000-000000004105.jsonl",
                    "cwd": "/workspace/sample",
                    "source": "startup"
                })),
                claude_hook(100, "UserPromptSubmit", json!({
                    "session_id": "00000000-0000-4000-8000-000000004105",
                    "transcript_path": "{{provider_home}}/projects/sample/00000000-0000-4000-8000-000000004105.jsonl",
                    "cwd": "/workspace/sample",
                    "hook_event_name": "UserPromptSubmit",
                    "prompt": "Delegate to context-inheriting child."
                })),
                {
                    "kind": "input",
                    "offset_ms": 400,
                    "channel": {
                        "type": "transcript",
                        "path": "projects/sample/00000000-0000-4000-8000-000000004105.jsonl",
                        "rows": [{
                            "type": "assistant",
                            "timestamp": "2026-10-09T12:00:00.4Z",
                            "cwd": "/workspace/sample",
                            "requestId": "req_parent_dedup",
                            "message": {
                                "id": "msg_parent_dedup",
                                "role": "assistant",
                                "model": "claude-sonnet-4-6",
                                "content": [{ "type": "text", "text": "Parent turn." }],
                                "usage": { "input_tokens": 1000, "output_tokens": 200 }
                            }
                        }]
                    }
                },
                claude_hook(500, "SubagentStart", json!({
                    "session_id": "00000000-0000-4000-8000-000000004105",
                    "agent_id": "child-dedup",
                    "subagent_type": "Explore",
                    "cwd": "/workspace/sample",
                    "hook_event_name": "SubagentStart"
                })),
                {
                    "kind": "input",
                    "offset_ms": 800,
                    "channel": {
                        "type": "transcript",
                        "path": "projects/sample/00000000-0000-4000-8000-000000004105/subagents/agent-child-dedup.jsonl",
                        "rows": [
                            {
                                "type": "assistant",
                                "agentId": "child-dedup",
                                "isSidechain": true,
                                "timestamp": "2026-10-09T12:00:00.4Z",
                                "cwd": "/workspace/sample",
                                "requestId": "req_parent_dedup",
                                "message": {
                                    "id": "msg_parent_dedup",
                                    "role": "assistant",
                                    "model": "claude-sonnet-4-6",
                                    "content": [{ "type": "text", "text": "Parent turn." }],
                                    "usage": { "input_tokens": 1000, "output_tokens": 200 }
                                }
                            },
                            {
                                "type": "assistant",
                                "agentId": "child-dedup",
                                "isSidechain": true,
                                "timestamp": "2026-10-09T12:00:00.8Z",
                                "cwd": "/workspace/sample",
                                "requestId": "req_child_own",
                                "message": {
                                    "id": "msg_child_own",
                                    "role": "assistant",
                                    "model": "claude-sonnet-4-6",
                                    "content": [{ "type": "text", "text": "Child turn." }],
                                    "usage": { "input_tokens": 500, "output_tokens": 100 }
                                }
                            }
                        ]
                    }
                },
                claude_hook(1000, "SubagentStop", json!({
                    "session_id": "00000000-0000-4000-8000-000000004105",
                    "agent_id": "child-dedup",
                    "subagent_type": "Explore",
                    "cwd": "/workspace/sample",
                    "hook_event_name": "SubagentStop"
                })),
                {
                    "kind": "checkpoint",
                    "subagent_turn_dedup": {
                        "raw_tokens": 3000,
                        "raw_usd_micros": 15000,
                        "raw_child_tokens": 1800,
                        "raw_child_usd_micros": 9000,
                        "stats_tokens": 1800,
                        "stats_usd_micros": 9000,
                        "stats_child_tokens": 600,
                        "stats_child_usd_micros": 3000,
                        "effort_tokens": 1800,
                        "effort_usd_micros": 9000,
                        "effort_subagent_tokens": 600,
                        "effort_subagent_usd_micros": 3000
                    }
                }
            ]),
        },
        WitnessFixtureCase {
            adapter: "claude",
            version: "2.1.366",
            scenario: "subagent_turn_dedup",
            expected_observed: &["subagents.replayed_turn_deduped"],
            steps: json!([
                {
                    "kind": "input",
                    "offset_ms": 0,
                    "channel": {
                        "type": "transcript",
                        "path": "projects/sample/00000000-0000-4000-8000-000000004199.jsonl",
                        "rows": [{
                            "type": "assistant",
                            "timestamp": "2026-10-09T12:00:00.1Z",
                            "cwd": "/workspace/sample",
                            "requestId": "req_unrelated_login_session",
                            "message": {
                                "id": "msg_unrelated_login_session",
                                "role": "assistant",
                                "model": "claude-sonnet-4-6",
                                "content": [{ "type": "text", "text": "Unrelated session in same login." }],
                                "usage": { "input_tokens": 4000, "output_tokens": 1000 }
                            }
                        }]
                    }
                },
                claude_hook(0, "SessionStart", json!({
                    "session_id": "00000000-0000-4000-8000-000000004106",
                    "transcript_path": "{{provider_home}}/projects/sample/00000000-0000-4000-8000-000000004106.jsonl",
                    "cwd": "/workspace/sample",
                    "source": "startup"
                })),
                claude_hook(100, "UserPromptSubmit", json!({
                    "session_id": "00000000-0000-4000-8000-000000004106",
                    "transcript_path": "{{provider_home}}/projects/sample/00000000-0000-4000-8000-000000004106.jsonl",
                    "cwd": "/workspace/sample",
                    "hook_event_name": "UserPromptSubmit",
                    "prompt": "Unrelated session in same login must not hide real dedup."
                })),
                {
                    "kind": "input",
                    "offset_ms": 400,
                    "channel": {
                        "type": "transcript",
                        "path": "projects/sample/00000000-0000-4000-8000-000000004106.jsonl",
                        "rows": [{
                            "type": "assistant",
                            "timestamp": "2026-10-09T12:00:00.4Z",
                            "cwd": "/workspace/sample",
                            "requestId": "req_parent_with_unrelated",
                            "message": {
                                "id": "msg_parent_with_unrelated",
                                "role": "assistant",
                                "model": "claude-sonnet-4-6",
                                "content": [{ "type": "text", "text": "Parent turn." }],
                                "usage": { "input_tokens": 1000, "output_tokens": 200 }
                            }
                        }]
                    }
                },
                claude_hook(500, "SubagentStart", json!({
                    "session_id": "00000000-0000-4000-8000-000000004106",
                    "agent_id": "child-dedup-unrelated",
                    "subagent_type": "Explore",
                    "cwd": "/workspace/sample",
                    "hook_event_name": "SubagentStart"
                })),
                {
                    "kind": "input",
                    "offset_ms": 800,
                    "channel": {
                        "type": "transcript",
                        "path": "projects/sample/00000000-0000-4000-8000-000000004106/subagents/agent-child-dedup-unrelated.jsonl",
                        "rows": [
                            {
                                "type": "assistant",
                                "agentId": "child-dedup-unrelated",
                                "isSidechain": true,
                                "timestamp": "2026-10-09T12:00:00.4Z",
                                "cwd": "/workspace/sample",
                                "requestId": "req_parent_with_unrelated",
                                "message": {
                                    "id": "msg_parent_with_unrelated",
                                    "role": "assistant",
                                    "model": "claude-sonnet-4-6",
                                    "content": [{ "type": "text", "text": "Parent turn." }],
                                    "usage": { "input_tokens": 1000, "output_tokens": 200 }
                                }
                            },
                            {
                                "type": "assistant",
                                "agentId": "child-dedup-unrelated",
                                "isSidechain": true,
                                "timestamp": "2026-10-09T12:00:00.8Z",
                                "cwd": "/workspace/sample",
                                "requestId": "req_child_with_unrelated",
                                "message": {
                                    "id": "msg_child_with_unrelated",
                                    "role": "assistant",
                                    "model": "claude-sonnet-4-6",
                                    "content": [{ "type": "text", "text": "Child turn." }],
                                    "usage": { "input_tokens": 500, "output_tokens": 100 }
                                }
                            }
                        ]
                    }
                },
                claude_hook(1000, "SubagentStop", json!({
                    "session_id": "00000000-0000-4000-8000-000000004106",
                    "agent_id": "child-dedup-unrelated",
                    "subagent_type": "Explore",
                    "cwd": "/workspace/sample",
                    "hook_event_name": "SubagentStop"
                })),
                {
                    "kind": "checkpoint",
                    "subagent_turn_dedup": {
                        "raw_tokens": 3000,
                        "raw_usd_micros": 15000,
                        "raw_child_tokens": 1800,
                        "raw_child_usd_micros": 9000,
                        "stats_tokens": 1800,
                        "stats_usd_micros": 9000,
                        "stats_child_tokens": 600,
                        "stats_child_usd_micros": 3000,
                        "effort_tokens": 1800,
                        "effort_usd_micros": 9000,
                        "effort_subagent_tokens": 600,
                        "effort_subagent_usd_micros": 3000
                    }
                }
            ]),
        },
    ]
}

#[test]
fn subagent_witness_kinds_observe_through_fixture_replay() {
    let dir = TempDir::new().unwrap();
    let cases = subagent_witness_fixture_cases();
    for case in &cases {
        write_fixture_sample(
            dir.path(),
            case.adapter,
            case.version,
            case.scenario,
            case.steps.clone(),
        );
    }

    let loaded = corpus_from(dir.path()).expect("subagent witness fixture corpus loads");
    let report = build_report(&loaded).expect("subagent witness fixture corpus replays");

    for case in &cases {
        let scenario = find_adapter(&report, case.adapter)
            .versions
            .iter()
            .find(|entry| entry.version == case.version)
            .unwrap_or_else(|| panic!("missing version {} {}", case.adapter, case.version))
            .scenarios
            .iter()
            .find(|entry| entry.scenario == case.scenario)
            .unwrap_or_else(|| panic!("missing scenario {}", case.scenario));
        assert!(
            scenario.unmet.is_empty(),
            "subagent fixture `{} {} {}` had unmet checkpoints: {:#?}",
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
fn subagent_witness_failing_evidence_leaves_elements_untested() {
    let claude_hook = |offset_ms: u32, event: &str, payload: Value| {
        json!({
            "kind": "input",
            "offset_ms": offset_ms,
            "channel": { "type": "hook", "event": event, "payload": payload }
        })
    };
    let codex_hook = |offset_ms: u32, event: &str, payload: Value| {
        json!({
            "kind": "input",
            "offset_ms": offset_ms,
            "channel": { "type": "hook", "event": event, "payload": payload }
        })
    };

    let cases: Vec<(&str, &str, &str, &[&str], Value)> = vec![
        (
            "claude",
            "2.1.351",
            "native_subagent",
            &[
                "subagents.child_appears_at_start",
                "subagents.child_settles_on_stop",
                "subagents.child_name_or_type",
                "subagents.child_model",
                "subagents.child_effort",
                "subagents.child_own_tokens",
                "subagents.child_tool_credit",
            ],
            json!([
                claude_hook(0, "UserPromptSubmit", json!({
                    "session_id": "00000000-0000-4000-8000-000000005001",
                    "cwd": "/workspace/sample",
                    "hook_event_name": "UserPromptSubmit",
                    "prompt": "No child spawned."
                })),
                {
                    "kind": "checkpoint",
                    "status": "running",
                    "sub_agents": [],
                    "tool_calls": {},
                    "child_tool_calls": {}
                }
            ]),
        ),
        (
            "claude",
            "2.1.352",
            "native_subagent",
            &[
                "subagents.child_settles_on_stop",
                "subagents.child_name_or_type",
                "subagents.child_model",
                "subagents.child_effort",
                "subagents.child_own_tokens",
                "subagents.child_tool_credit",
            ],
            json!([
                claude_hook(0, "UserPromptSubmit", json!({
                    "session_id": "00000000-0000-4000-8000-000000005002",
                    "cwd": "/workspace/sample",
                    "hook_event_name": "UserPromptSubmit",
                    "prompt": "Minimal untyped child."
                })),
                claude_hook(500, "SubagentStart", json!({
                    "session_id": "00000000-0000-4000-8000-000000005002",
                    "agent_id": "abcdef12-3456",
                    "cwd": "/workspace/sample",
                    "hook_event_name": "SubagentStart"
                })),
                {
                    "kind": "checkpoint",
                    "tool_calls": {},
                    "child_tool_calls": {},
                    "sub_agents": [{
                        "id": "abcdef12-3456",
                        "provider_native": true,
                        "name": "subagent abcdef12",
                        "status": "running",
                        "phase": "reasoning",
                        "last_activity_offset_ms": 500
                    }]
                }
            ]),
        ),
        (
            "claude",
            "2.1.353",
            "native_subagent",
            &["subagents.child_tool_credit"],
            json!([
                claude_hook(0, "UserPromptSubmit", json!({
                    "session_id": "00000000-0000-4000-8000-000000005003",
                    "cwd": "/workspace/sample",
                    "hook_event_name": "UserPromptSubmit",
                    "prompt": "Parent runs tool instead of child."
                })),
                claude_hook(500, "SubagentStart", json!({
                    "session_id": "00000000-0000-4000-8000-000000005003",
                    "agent_id": "child-b18-neg",
                    "subagent_type": "Explore",
                    "cwd": "/workspace/sample",
                    "hook_event_name": "SubagentStart"
                })),
                claude_hook(1000, "PostToolUse", json!({
                    "session_id": "00000000-0000-4000-8000-000000005003",
                    "cwd": "/workspace/sample",
                    "hook_event_name": "PostToolUse",
                    "tool_name": "Grep"
                })),
                {
                    "kind": "checkpoint",
                    "tool_calls": { "Grep": 1 },
                    "child_tool_calls": {},
                    "sub_agents": [{
                        "id": "child-b18-neg",
                        "provider_native": true,
                        "name": "Explore",
                        "status": "running",
                        "phase": "reasoning",
                        "last_activity_offset_ms": 500
                    }]
                }
            ]),
        ),
        (
            "claude",
            "2.1.351",
            "child_lifecycle_states",
            &["subagents.child_lifecycle_states"],
            json!([
                claude_hook(0, "UserPromptSubmit", json!({
                    "session_id": "00000000-0000-4000-8000-000000005010",
                    "cwd": "/workspace/sample",
                    "hook_event_name": "UserPromptSubmit",
                    "prompt": "Only four of five states."
                })),
                claude_hook(500, "SubagentStart", json!({
                    "session_id": "00000000-0000-4000-8000-000000005010",
                    "agent_id": "child-4-of-5",
                    "subagent_type": "Explore",
                    "cwd": "/workspace/sample",
                    "hook_event_name": "SubagentStart"
                })),
                {
                    "kind": "checkpoint",
                    "sub_agents": [{
                        "id": "child-4-of-5",
                        "provider_native": true,
                        "name": "Explore",
                        "status": "running",
                        "phase": "reasoning"
                    }]
                },
                claude_hook(1000, "PermissionRequest", json!({
                    "session_id": "00000000-0000-4000-8000-000000005010",
                    "agent_id": "child-4-of-5",
                    "cwd": "/workspace/sample",
                    "hook_event_name": "PermissionRequest",
                    "tool_name": "Bash",
                    "tool_input": { "command": "ls" }
                })),
                {
                    "kind": "checkpoint",
                    "sub_agents": [{
                        "id": "child-4-of-5",
                        "provider_native": true,
                        "name": "Explore",
                        "status": "waiting"
                    }]
                },
                claude_hook(1500, "PreCompact", json!({
                    "session_id": "00000000-0000-4000-8000-000000005010",
                    "agent_id": "child-4-of-5",
                    "cwd": "/workspace/sample",
                    "hook_event_name": "PreCompact",
                    "trigger": "auto"
                })),
                {
                    "kind": "checkpoint",
                    "sub_agents": [{
                        "id": "child-4-of-5",
                        "provider_native": true,
                        "name": "Explore",
                        "status": "running",
                        "phase": "reasoning",
                        "compacting": true
                    }]
                },
                claude_hook(2000, "SubagentStop", json!({
                    "session_id": "00000000-0000-4000-8000-000000005010",
                    "agent_id": "child-4-of-5",
                    "subagent_type": "Explore",
                    "cwd": "/workspace/sample",
                    "hook_event_name": "SubagentStop"
                })),
                {
                    "kind": "checkpoint",
                    "sub_agents": [{
                        "id": "child-4-of-5",
                        "provider_native": true,
                        "name": "Explore",
                        "status": "success"
                    }]
                }
            ]),
        ),
        (
            "codex",
            "0.163.51",
            "child_stop_outcome",
            &["subagents.child_stop_outcome"],
            json!([
                codex_hook(0, "UserPromptSubmit", json!({
                    "session_id": "019a0000-0000-7000-8000-000000005011",
                    "cwd": "/workspace/sample",
                    "hook_event_name": "UserPromptSubmit",
                    "prompt": "Only succeeding child."
                })),
                codex_hook(500, "SubagentStart", json!({
                    "session_id": "019a0000-0000-7000-8000-000000005011",
                    "agent_id": "child-only-ok",
                    "agent_type": "review",
                    "cwd": "/workspace/sample"
                })),
                codex_hook(1000, "SubagentStop", json!({
                    "session_id": "019a0000-0000-7000-8000-000000005011",
                    "agent_id": "child-only-ok",
                    "agent_type": "review",
                    "cwd": "/workspace/sample"
                })),
                {
                    "kind": "checkpoint",
                    "sub_agents": [{
                        "id": "child-only-ok",
                        "provider_native": true,
                        "name": "review",
                        "status": "success"
                    }]
                }
            ]),
        ),
        (
            "claude",
            "2.1.351",
            "child_compaction",
            &[
                "subagents.child_compacting_isolated",
                "subagents.child_compaction_count",
            ],
            json!([
                claude_hook(0, "UserPromptSubmit", json!({
                    "session_id": "00000000-0000-4000-8000-000000005020",
                    "cwd": "/workspace/sample",
                    "hook_event_name": "UserPromptSubmit",
                    "prompt": "Both parent and child compact."
                })),
                claude_hook(500, "SubagentStart", json!({
                    "session_id": "00000000-0000-4000-8000-000000005020",
                    "agent_id": "child-both-compact",
                    "subagent_type": "Explore",
                    "cwd": "/workspace/sample",
                    "hook_event_name": "SubagentStart"
                })),
                claude_hook(1000, "PreCompact", json!({
                    "session_id": "00000000-0000-4000-8000-000000005020",
                    "cwd": "/workspace/sample",
                    "hook_event_name": "PreCompact",
                    "trigger": "auto"
                })),
                claude_hook(1500, "PreCompact", json!({
                    "session_id": "00000000-0000-4000-8000-000000005020",
                    "agent_id": "child-both-compact",
                    "cwd": "/workspace/sample",
                    "hook_event_name": "PreCompact",
                    "trigger": "auto"
                })),
                {
                    "kind": "checkpoint",
                    "compacting": true,
                    "sub_agents": [{
                        "id": "child-both-compact",
                        "provider_native": true,
                        "name": "Explore",
                        "status": "running",
                        "phase": "reasoning",
                        "compacting": true,
                        "compaction_count": 0
                    }]
                }
            ]),
        ),
        (
            "claude",
            "2.1.351",
            "parent_parked_child",
            &[
                "subagents.parent_parked_on_child",
                "subagents.parked_parent_settles",
            ],
            json!([
                claude_hook(0, "UserPromptSubmit", json!({
                    "session_id": "00000000-0000-4000-8000-000000005030",
                    "cwd": "/workspace/sample",
                    "hook_event_name": "UserPromptSubmit",
                    "prompt": "Normal turn never parks."
                })),
                claude_hook(1000, "Stop", json!({
                    "session_id": "00000000-0000-4000-8000-000000005030",
                    "cwd": "/workspace/sample",
                    "hook_event_name": "Stop",
                    "stop_hook_active": false,
                    "last_assistant_message": "Done without parking."
                })),
                {
                    "kind": "checkpoint",
                    "status": "success",
                    "phase": "idle",
                    "parent_left_parked": false
                }
            ]),
        ),
        (
            "claude",
            "2.1.397",
            "parent_parked_child",
            &["subagents.parked_parent_settles"],
            json!([
                claude_hook(0, "UserPromptSubmit", json!({
                    "session_id": "00000000-0000-4000-8000-000000006097",
                    "cwd": "/workspace/sample",
                    "hook_event_name": "UserPromptSubmit",
                    "prompt": "Park then SessionStart resume."
                })),
                claude_hook(500, "SubagentStart", json!({
                    "session_id": "00000000-0000-4000-8000-000000006097",
                    "agent_id": "child-bg-resume",
                    "subagent_type": "Explore",
                    "cwd": "/workspace/sample",
                    "hook_event_name": "SubagentStart"
                })),
                claude_hook(1000, "Stop", json!({
                    "session_id": "00000000-0000-4000-8000-000000006097",
                    "cwd": "/workspace/sample",
                    "hook_event_name": "Stop",
                    "stop_hook_active": false,
                    "background_tasks": [{
                        "id": "child-bg-resume",
                        "type": "agent",
                        "status": "running",
                        "description": "Explore"
                    }]
                })),
                claude_hook(2000, "SessionStart", json!({
                    "session_id": "00000000-0000-4000-8000-000000006097",
                    "cwd": "/workspace/sample",
                    "hook_event_name": "SessionStart",
                    "source": "resume"
                })),
                {
                    "kind": "checkpoint",
                    "status": "idle",
                    "phase": "idle",
                    "parent_left_parked": false
                }
            ]),
        ),
        (
            "claude",
            "2.1.398",
            "parent_parked_child",
            &["subagents.parked_parent_settles"],
            json!([
                claude_hook(0, "UserPromptSubmit", json!({
                    "session_id": "00000000-0000-4000-8000-000000006098",
                    "cwd": "/workspace/sample",
                    "hook_event_name": "UserPromptSubmit",
                    "prompt": "Park then SessionStart clear."
                })),
                claude_hook(500, "SubagentStart", json!({
                    "session_id": "00000000-0000-4000-8000-000000006098",
                    "agent_id": "child-bg-clear",
                    "subagent_type": "Explore",
                    "cwd": "/workspace/sample",
                    "hook_event_name": "SubagentStart"
                })),
                claude_hook(1000, "Stop", json!({
                    "session_id": "00000000-0000-4000-8000-000000006098",
                    "cwd": "/workspace/sample",
                    "hook_event_name": "Stop",
                    "stop_hook_active": false,
                    "background_tasks": [{
                        "id": "child-bg-clear",
                        "type": "agent",
                        "status": "running",
                        "description": "Explore"
                    }]
                })),
                claude_hook(2000, "SessionStart", json!({
                    "session_id": "00000000-0000-4000-8000-000000006098",
                    "cwd": "/workspace/sample",
                    "hook_event_name": "SessionStart",
                    "source": "clear"
                })),
                {
                    "kind": "checkpoint",
                    "status": "idle",
                    "phase": "idle",
                    "parent_left_parked": false
                }
            ]),
        ),
        (
            "claude",
            "2.1.400",
            "parent_parked_child",
            &["subagents.parked_parent_settles"],
            json!([
                claude_hook(0, "UserPromptSubmit", json!({
                    "session_id": "00000000-0000-4000-8000-000000006100",
                    "cwd": "/workspace/sample",
                    "hook_event_name": "UserPromptSubmit",
                    "prompt": "Park then SessionEnd."
                })),
                claude_hook(500, "SubagentStart", json!({
                    "session_id": "00000000-0000-4000-8000-000000006100",
                    "agent_id": "child-bg-end",
                    "subagent_type": "Explore",
                    "cwd": "/workspace/sample",
                    "hook_event_name": "SubagentStart"
                })),
                claude_hook(1000, "Stop", json!({
                    "session_id": "00000000-0000-4000-8000-000000006100",
                    "cwd": "/workspace/sample",
                    "hook_event_name": "Stop",
                    "stop_hook_active": false,
                    "background_tasks": [{
                        "id": "child-bg-end",
                        "type": "agent",
                        "status": "running",
                        "description": "Explore"
                    }]
                })),
                claude_hook(2000, "SessionEnd", json!({
                    "session_id": "00000000-0000-4000-8000-000000006100",
                    "cwd": "/workspace/sample",
                    "hook_event_name": "SessionEnd"
                })),
                {
                    "kind": "checkpoint",
                    "card_present": false
                }
            ]),
        ),
        (
            "claude",
            "2.1.401",
            "parent_parked_child",
            &["subagents.parked_parent_settles"],
            json!([
                claude_hook(0, "UserPromptSubmit", json!({
                    "session_id": "00000000-0000-4000-8000-000000006101",
                    "cwd": "/workspace/sample",
                    "hook_event_name": "UserPromptSubmit",
                    "prompt": "Park then new UserPromptSubmit turn start."
                })),
                claude_hook(500, "SubagentStart", json!({
                    "session_id": "00000000-0000-4000-8000-000000006101",
                    "agent_id": "child-bg-turn-start",
                    "subagent_type": "Explore",
                    "cwd": "/workspace/sample",
                    "hook_event_name": "SubagentStart"
                })),
                claude_hook(1000, "Stop", json!({
                    "session_id": "00000000-0000-4000-8000-000000006101",
                    "cwd": "/workspace/sample",
                    "hook_event_name": "Stop",
                    "stop_hook_active": false,
                    "background_tasks": [{
                        "id": "child-bg-turn-start",
                        "type": "agent",
                        "status": "running",
                        "description": "Explore"
                    }]
                })),
                claude_hook(2000, "UserPromptSubmit", json!({
                    "session_id": "00000000-0000-4000-8000-000000006101",
                    "cwd": "/workspace/sample",
                    "hook_event_name": "UserPromptSubmit",
                    "prompt": "Start a brand new turn."
                })),
                {
                    "kind": "checkpoint",
                    "status": "running",
                    "phase": "reasoning",
                    "parent_left_parked": false
                }
            ]),
        ),
        (
            "claude",
            "2.1.402",
            "parent_parked_child",
            &["subagents.parked_parent_settles"],
            json!([
                claude_hook(0, "UserPromptSubmit", json!({
                    "session_id": "00000000-0000-4000-8000-000000006102",
                    "cwd": "/workspace/sample",
                    "hook_event_name": "UserPromptSubmit",
                    "prompt": "Park then root AskUserQuestion while child still runs."
                })),
                claude_hook(500, "SubagentStart", json!({
                    "session_id": "00000000-0000-4000-8000-000000006102",
                    "agent_id": "child-bg-ask-over-park",
                    "subagent_type": "Explore",
                    "cwd": "/workspace/sample",
                    "hook_event_name": "SubagentStart"
                })),
                claude_hook(1000, "Stop", json!({
                    "session_id": "00000000-0000-4000-8000-000000006102",
                    "cwd": "/workspace/sample",
                    "hook_event_name": "Stop",
                    "stop_hook_active": false,
                    "background_tasks": [{
                        "id": "child-bg-ask-over-park",
                        "type": "agent",
                        "status": "running",
                        "description": "Explore"
                    }]
                })),
                {
                    "kind": "checkpoint",
                    "status": "running",
                    "phase": "parked",
                    "parent_left_parked": false
                },
                claude_hook(1500, "PreToolUse", json!({
                    "session_id": "00000000-0000-4000-8000-000000006102",
                    "cwd": "/workspace/sample",
                    "hook_event_name": "PreToolUse",
                    "tool_name": "AskUserQuestion",
                    "tool_use_id": "tu-ask-over-park",
                    "tool_input": {
                        "questions": [{
                            "question": "Continue while child runs?",
                            "options": [{ "label": "Yes" }]
                        }]
                    }
                })),
                {
                    "kind": "checkpoint",
                    "status": "waiting",
                    "phase": "idle",
                    "parent_left_parked": false
                }
            ]),
        ),
        (
            "claude",
            "2.1.405",
            "parent_parked_child",
            &["subagents.parked_parent_settles"],
            json!([
                claude_hook(0, "UserPromptSubmit", json!({
                    "session_id": "00000000-0000-4000-8000-000000006105",
                    "cwd": "/workspace/sample",
                    "hook_event_name": "UserPromptSubmit",
                    "prompt": "Park then parent PostToolUse while child still runs."
                })),
                claude_hook(500, "SubagentStart", json!({
                    "session_id": "00000000-0000-4000-8000-000000006105",
                    "agent_id": "child-bg-tool-still-running",
                    "subagent_type": "Explore",
                    "cwd": "/workspace/sample",
                    "hook_event_name": "SubagentStart"
                })),
                claude_hook(1000, "Stop", json!({
                    "session_id": "00000000-0000-4000-8000-000000006105",
                    "cwd": "/workspace/sample",
                    "hook_event_name": "Stop",
                    "stop_hook_active": false,
                    "background_tasks": [{
                        "id": "child-bg-tool-still-running",
                        "type": "agent",
                        "status": "running",
                        "description": "Explore"
                    }]
                })),
                claude_hook(1500, "PostToolUse", json!({
                    "session_id": "00000000-0000-4000-8000-000000006105",
                    "cwd": "/workspace/sample",
                    "hook_event_name": "PostToolUse",
                    "tool_name": "Read",
                    "tool_use_id": "tu-read-still-running",
                    "tool_input": { "file_path": "/workspace/sample/README.md" }
                })),
                {
                    "kind": "checkpoint",
                    "status": "running",
                    "phase": "acting",
                    "parent_left_parked": false
                }
            ]),
        ),
        (
            "claude",
            "2.1.406",
            "parent_parked_child",
            &["subagents.parked_parent_settles"],
            json!([
                claude_hook(0, "UserPromptSubmit", json!({
                    "session_id": "00000000-0000-4000-8000-000000006106",
                    "cwd": "/workspace/sample",
                    "hook_event_name": "UserPromptSubmit",
                    "prompt": "Park then SubagentStop then root AskUserQuestion."
                })),
                claude_hook(500, "SubagentStart", json!({
                    "session_id": "00000000-0000-4000-8000-000000006106",
                    "agent_id": "child-bg-stop-then-ask",
                    "subagent_type": "Explore",
                    "cwd": "/workspace/sample",
                    "hook_event_name": "SubagentStart"
                })),
                claude_hook(1000, "Stop", json!({
                    "session_id": "00000000-0000-4000-8000-000000006106",
                    "cwd": "/workspace/sample",
                    "hook_event_name": "Stop",
                    "stop_hook_active": false,
                    "background_tasks": [{
                        "id": "child-bg-stop-then-ask",
                        "type": "agent",
                        "status": "running",
                        "description": "Explore"
                    }]
                })),
                claude_hook(1500, "SubagentStop", json!({
                    "session_id": "00000000-0000-4000-8000-000000006106",
                    "agent_id": "child-bg-stop-then-ask",
                    "subagent_type": "Explore",
                    "cwd": "/workspace/sample",
                    "hook_event_name": "SubagentStop"
                })),
                claude_hook(2000, "PreToolUse", json!({
                    "session_id": "00000000-0000-4000-8000-000000006106",
                    "cwd": "/workspace/sample",
                    "hook_event_name": "PreToolUse",
                    "tool_name": "AskUserQuestion",
                    "tool_use_id": "tu-ask-after-stop",
                    "tool_input": {
                        "questions": [{
                            "question": "Pick next step?",
                            "options": [{ "label": "Go" }]
                        }]
                    }
                })),
                {
                    "kind": "checkpoint",
                    "status": "waiting",
                    "phase": "idle",
                    "parent_left_parked": false
                }
            ]),
        ),
        (
            "claude",
            "2.1.407",
            "parent_parked_child",
            &["subagents.parked_parent_settles"],
            json!([
                claude_hook(0, "UserPromptSubmit", json!({
                    "session_id": "00000000-0000-4000-8000-000000006107",
                    "cwd": "/workspace/sample",
                    "hook_event_name": "UserPromptSubmit",
                    "prompt": "Park on background REPL script then nested repl_ PostToolUse while script runs."
                })),
                claude_hook(500, "PreToolUse", json!({
                    "session_id": "00000000-0000-4000-8000-000000006107",
                    "cwd": "/workspace/sample",
                    "hook_event_name": "PreToolUse",
                    "tool_name": "REPL",
                    "tool_use_id": "toolu_repl_b27_neg",
                    "tool_input": {
                        "code": "await $`sleep 75`; 'slept'",
                        "description": "long sleep"
                    }
                })),
                claude_hook(1000, "Stop", json!({
                    "session_id": "00000000-0000-4000-8000-000000006107",
                    "cwd": "/workspace/sample",
                    "hook_event_name": "Stop",
                    "stop_hook_active": false,
                    "background_tasks": [{
                        "id": "code-b27-neg",
                        "type": "code",
                        "status": "running",
                        "description": "long sleep"
                    }]
                })),
                {
                    "kind": "checkpoint",
                    "status": "running",
                    "phase": "parked",
                    "parent_left_parked": false
                },
                claude_hook(1500, "PostToolUse", json!({
                    "session_id": "00000000-0000-4000-8000-000000006107",
                    "cwd": "/workspace/sample",
                    "hook_event_name": "PostToolUse",
                    "tool_name": "Bash",
                    "tool_use_id": "repl_nested_b27_neg",
                    "tool_input": { "command": "sleep 75" },
                    "tool_response": { "stdout": "", "stderr": "", "interrupted": false }
                })),
                {
                    "kind": "checkpoint",
                    "status": "running",
                    "phase": "acting",
                    "parent_left_parked": false
                }
            ]),
        ),
        (
            "claude",
            "2.1.351",
            "background_shells",
            &[
                "subagents.background_shells_listed",
                "subagents.background_shell_removed",
            ],
            json!([
                claude_hook(0, "UserPromptSubmit", json!({
                    "session_id": "00000000-0000-4000-8000-000000005040",
                    "cwd": "/workspace/sample",
                    "hook_event_name": "UserPromptSubmit",
                    "prompt": "No background shell."
                })),
                {
                    "kind": "checkpoint",
                    "background_shells": [],
                    "background_shell_removed_by_report": false
                }
            ]),
        ),
        (
            "claude",
            "2.1.352",
            "background_shells",
            &["subagents.background_shells_listed"],
            json!([
                claude_hook(0, "UserPromptSubmit", json!({
                    "session_id": "00000000-0000-4000-8000-000000005041",
                    "cwd": "/workspace/sample",
                    "hook_event_name": "UserPromptSubmit",
                    "prompt": "Unlabeled background shell."
                })),
                claude_hook(500, "Stop", json!({
                    "session_id": "00000000-0000-4000-8000-000000005041",
                    "cwd": "/workspace/sample",
                    "hook_event_name": "Stop",
                    "stop_hook_active": false,
                    "background_tasks": [{
                        "id": "bg-unlabeled",
                        "type": "shell",
                        "status": "running",
                        "command": ""
                    }]
                })),
                {
                    "kind": "checkpoint",
                    "background_shells": [{ "started_at_offset_ms": 500 }],
                    "background_shell_removed_by_report": false
                }
            ]),
        ),
        (
            "claude",
            "2.1.387",
            "background_shells",
            &["subagents.background_shell_removed"],
            json!([
                claude_hook(0, "UserPromptSubmit", json!({
                    "session_id": "00000000-0000-4000-8000-000000006019",
                    "cwd": "/workspace/sample",
                    "hook_event_name": "UserPromptSubmit",
                    "prompt": "Start shell then resume."
                })),
                claude_hook(500, "PostToolUse", json!({
                    "session_id": "00000000-0000-4000-8000-000000006019",
                    "cwd": "/workspace/sample",
                    "hook_event_name": "PostToolUse",
                    "tool_name": "Bash",
                    "tool_input": {
                        "command": "cargo check",
                        "description": "Check build"
                    },
                    "tool_response": {
                        "stdout": "",
                        "stderr": "",
                        "backgroundTaskId": "bg-shell-b6"
                    }
                })),
                claude_hook(1500, "SessionStart", json!({
                    "session_id": "00000000-0000-4000-8000-000000006019",
                    "cwd": "/workspace/sample",
                    "hook_event_name": "SessionStart",
                    "source": "resume"
                })),
                {
                    "kind": "checkpoint",
                    "status": "idle",
                    "background_shells": [],
                    "background_shell_removed_by_report": false
                }
            ]),
        ),
        (
            "claude",
            "2.1.351",
            "background_script",
            &["subagents.background_script_shown"],
            json!([
                claude_hook(0, "UserPromptSubmit", json!({
                    "session_id": "00000000-0000-4000-8000-000000005050",
                    "cwd": "/workspace/sample",
                    "hook_event_name": "UserPromptSubmit",
                    "prompt": "Short script under threshold."
                })),
                claude_hook(500, "PreToolUse", json!({
                    "session_id": "00000000-0000-4000-8000-000000005050",
                    "cwd": "/workspace/sample",
                    "hook_event_name": "PreToolUse",
                    "tool_name": "REPL",
                    "tool_use_id": "toolu_repl_short",
                    "tool_input": { "description": "quick script" }
                })),
                {
                    "kind": "checkpoint",
                    "offset_ms": 5000,
                    "shown_scripts": [],
                    "yielding_scripts": 0
                }
            ]),
        ),
        (
            "claude",
            "2.1.352",
            "background_script",
            &["subagents.background_script_shown"],
            json!([
                claude_hook(0, "UserPromptSubmit", json!({
                    "session_id": "00000000-0000-4000-8000-000000005051",
                    "cwd": "/workspace/sample",
                    "hook_event_name": "UserPromptSubmit",
                    "prompt": "Direct ask does not hold script."
                })),
                claude_hook(500, "PreToolUse", json!({
                    "session_id": "00000000-0000-4000-8000-000000005051",
                    "cwd": "/workspace/sample",
                    "hook_event_name": "PreToolUse",
                    "tool_name": "REPL",
                    "tool_use_id": "toolu_repl_direct",
                    "tool_input": { "description": "index repo" }
                })),
                claude_hook(32000, "PreToolUse", json!({
                    "session_id": "00000000-0000-4000-8000-000000005051",
                    "cwd": "/workspace/sample",
                    "hook_event_name": "PreToolUse",
                    "tool_name": "AskUserQuestion",
                    "tool_use_id": "toolu_direct_ask",
                    "tool_input": {
                        "questions": [{ "question": "Direct ask?" }]
                    }
                })),
                {
                    "kind": "checkpoint",
                    "status": "waiting",
                    "open_ask": { "state": "present", "kind": "question", "ordinal": 1 },
                    "shown_scripts": [{
                        "label": "index repo",
                        "started_at_offset_ms": 500
                    }],
                    "yielding_scripts": 0
                }
            ]),
        ),
        (
            "claude",
            "2.1.351",
            "child_permission",
            &["asks.child_permission_attributed"],
            json!([
                claude_hook(0, "UserPromptSubmit", json!({
                    "session_id": "00000000-0000-4000-8000-000000005060",
                    "cwd": "/workspace/sample",
                    "hook_event_name": "UserPromptSubmit",
                    "prompt": "Child without permission ask."
                })),
                claude_hook(500, "SubagentStart", json!({
                    "session_id": "00000000-0000-4000-8000-000000005060",
                    "agent_id": "child-a57-neg",
                    "subagent_type": "Explore",
                    "cwd": "/workspace/sample",
                    "hook_event_name": "SubagentStart"
                })),
                {
                    "kind": "checkpoint",
                    "status": "running",
                    "delegated_wait": { "state": "absent" },
                    "sub_agents": [{
                        "id": "child-a57-neg",
                        "provider_native": true,
                        "name": "Explore",
                        "status": "running",
                        "phase": "reasoning"
                    }]
                }
            ]),
        ),
        (
            "claude",
            "2.1.399",
            "child_permission",
            &["asks.child_permission_attributed"],
            json!([
                claude_hook(0, "UserPromptSubmit", json!({
                    "session_id": "00000000-0000-4000-8000-000000006099",
                    "cwd": "/workspace/sample",
                    "hook_event_name": "UserPromptSubmit",
                    "prompt": "Child question must not prove child permission."
                })),
                claude_hook(500, "SubagentStart", json!({
                    "session_id": "00000000-0000-4000-8000-000000006099",
                    "agent_id": "child-a57-question-neg",
                    "subagent_type": "Explore",
                    "cwd": "/workspace/sample",
                    "hook_event_name": "SubagentStart"
                })),
                claude_hook(1000, "PreToolUse", json!({
                    "session_id": "00000000-0000-4000-8000-000000006099",
                    "agent_id": "child-a57-question-neg",
                    "cwd": "/workspace/sample",
                    "hook_event_name": "PreToolUse",
                    "tool_name": "AskUserQuestion",
                    "tool_use_id": "toolu_child_question_for_a57_neg",
                    "tool_input": {
                        "questions": [{
                            "question": "Which branch?",
                            "options": [{ "label": "main" }]
                        }]
                    }
                })),
                {
                    "kind": "checkpoint",
                    "status": "waiting",
                    "sub_agents": [{
                        "id": "child-a57-question-neg",
                        "provider_native": true,
                        "name": "Explore",
                        "status": "waiting"
                    }],
                    "delegated_wait": {
                        "state": "present",
                        "child_id": "child-a57-question-neg",
                        "handle": "Explore",
                        "detail": "Which branch?"
                    },
                    "listed_asks": [{
                        "owner": { "scope": "child", "child_id": "child-a57-question-neg" },
                        "ordinal": 1,
                        "kind": "question",
                        "delivery": "blocking",
                        "detail": "Which branch?"
                    }]
                }
            ]),
        ),
        (
            "claude",
            "2.1.351",
            "child_question",
            &["asks.child_question_ask_id"],
            json!([
                claude_hook(0, "UserPromptSubmit", json!({
                    "session_id": "00000000-0000-4000-8000-000000005070",
                    "cwd": "/workspace/sample",
                    "hook_event_name": "UserPromptSubmit",
                    "prompt": "Parent asks instead of child."
                })),
                claude_hook(500, "PreToolUse", json!({
                    "session_id": "00000000-0000-4000-8000-000000005070",
                    "cwd": "/workspace/sample",
                    "hook_event_name": "PreToolUse",
                    "tool_name": "AskUserQuestion",
                    "tool_use_id": "toolu_parent_q",
                    "tool_input": {
                        "questions": [{ "question": "Parent question?" }]
                    }
                })),
                {
                    "kind": "checkpoint",
                    "status": "waiting",
                    "listed_asks": [{
                        "ordinal": 1,
                        "kind": "question",
                        "delivery": "blocking",
                        "detail": "Parent question?"
                    }]
                }
            ]),
        ),
        (
            "codex",
            "0.163.51",
            "denial_vs_interrupt",
            &["control.interrupt_confirmed"],
            json!([
                codex_hook(0, "SessionStart", json!({
                    "session_id": "019a0000-0000-7000-8000-000000005080",
                    "cwd": "/workspace/sample",
                    "hook_event_name": "SessionStart",
                    "source": "startup"
                })),
                {
                    "kind": "checkpoint",
                    "status": "idle",
                    "turn_interrupted": false
                }
            ]),
        ),
        (
            "codex",
            "0.163.52",
            "denial_vs_interrupt",
            &["control.interrupt_confirmed"],
            json!([
                codex_hook(0, "UserPromptSubmit", json!({
                    "session_id": "019a0000-0000-7000-8000-000000005081",
                    "cwd": "/workspace/sample",
                    "hook_event_name": "UserPromptSubmit",
                    "prompt": "Normal turn."
                })),
                {
                    "kind": "checkpoint",
                    "status": "running",
                    "turn_interrupted": false
                },
                codex_hook(500, "Stop", json!({
                    "session_id": "019a0000-0000-7000-8000-000000005081",
                    "cwd": "/workspace/sample",
                    "hook_event_name": "Stop",
                    "last_assistant_message": "Done."
                })),
                {
                    "kind": "checkpoint",
                    "status": "success",
                    "turn_interrupted": false
                }
            ]),
        ),
        (
            "codex",
            "0.163.53",
            "denial_vs_interrupt",
            &["control.interrupt_confirmed"],
            json!([
                codex_hook(0, "SessionStart", json!({
                    "session_id": "019a0000-0000-7000-8000-000000005082",
                    "cwd": "/workspace/sample",
                    "hook_event_name": "SessionStart",
                    "source": "startup"
                })),
                {
                    "kind": "checkpoint",
                    "status": "idle",
                    "turn_interrupted": false
                },
                codex_hook(500, "UserPromptSubmit", json!({
                    "session_id": "019a0000-0000-7000-8000-000000005082",
                    "cwd": "/workspace/sample",
                    "hook_event_name": "UserPromptSubmit",
                    "prompt": "Prompt without interrupt."
                })),
                {
                    "kind": "checkpoint",
                    "status": "running",
                    "turn_interrupted": false
                }
            ]),
        ),
        (
            "claude",
            "2.1.380",
            "denial_vs_interrupt",
            &["control.interrupt_confirmed"],
            json!([
                claude_hook(0, "UserPromptSubmit", json!({
                    "session_id": "00000000-0000-4000-8000-000000006000",
                    "cwd": "/workspace/sample",
                    "hook_event_name": "UserPromptSubmit",
                    "prompt": "Prompt before resume."
                })),
                claude_hook(1000, "SessionStart", json!({
                    "session_id": "00000000-0000-4000-8000-000000006000",
                    "cwd": "/workspace/sample",
                    "hook_event_name": "SessionStart",
                    "source": "resume"
                })),
                {
                    "kind": "checkpoint",
                    "status": "idle",
                    "turn_interrupted": false
                }
            ]),
        ),
        (
            "claude",
            "2.1.381",
            "denial_vs_interrupt",
            &["control.interrupt_confirmed"],
            json!([
                claude_hook(0, "UserPromptSubmit", json!({
                    "session_id": "00000000-0000-4000-8000-000000006001",
                    "cwd": "/workspace/sample",
                    "hook_event_name": "UserPromptSubmit",
                    "prompt": "Prompt before clear."
                })),
                claude_hook(1000, "SessionStart", json!({
                    "session_id": "00000000-0000-4000-8000-000000006001",
                    "cwd": "/workspace/sample",
                    "hook_event_name": "SessionStart",
                    "source": "clear"
                })),
                {
                    "kind": "checkpoint",
                    "status": "idle",
                    "turn_interrupted": false
                }
            ]),
        ),
        (
            "grok",
            "0.3.67",
            "denial_vs_interrupt",
            &["control.interrupt_confirmed"],
            json!([
                {
                    "kind": "input",
                    "offset_ms": 0,
                    "channel": {
                        "type": "hook",
                        "event": "UserPromptSubmit",
                        "payload": {
                            "sessionId": "grok-sess-c14-perm-rej",
                            "cwd": "/workspace/sample",
                            "prompt": "Run tool then decline permission."
                        }
                    }
                },
                {
                    "kind": "input",
                    "offset_ms": 500,
                    "channel": {
                        "type": "hook",
                        "event": "StopCancelled",
                        "payload": {
                            "sessionId": "grok-sess-c14-perm-rej",
                            "cwd": "/workspace/sample",
                            "reason": "permission_rejected",
                            "cancelledBy": "user"
                        }
                    }
                },
                {
                    "kind": "checkpoint",
                    "status": "idle",
                    "turn_interrupted": false
                }
            ]),
        ),
        (
            "claude",
            "2.1.370",
            "child_clears_wait",
            &["subagents.child_clears_parent_wait"],
            json!([
                claude_hook(0, "UserPromptSubmit", json!({
                    "session_id": "00000000-0000-4000-8000-000000005100",
                    "cwd": "/workspace/sample",
                    "hook_event_name": "UserPromptSubmit",
                    "prompt": "Wait on parent ask."
                })),
                claude_hook(500, "PreToolUse", json!({
                    "session_id": "00000000-0000-4000-8000-000000005100",
                    "cwd": "/workspace/sample",
                    "hook_event_name": "PreToolUse",
                    "tool_name": "AskUserQuestion",
                    "tool_use_id": "toolu_parent_key",
                    "tool_input": {
                        "questions": [{ "question": "Proceed?" }]
                    }
                })),
                claude_hook(800, "SubagentStart", json!({
                    "session_id": "00000000-0000-4000-8000-000000005100",
                    "agent_id": "child-b48-neg",
                    "subagent_type": "Explore",
                    "cwd": "/workspace/sample",
                    "hook_event_name": "SubagentStart"
                })),
                claude_hook(1200, "PostToolUse", json!({
                    "session_id": "00000000-0000-4000-8000-000000005100",
                    "agent_id": "child-b48-neg",
                    "cwd": "/workspace/sample",
                    "hook_event_name": "PostToolUse",
                    "tool_name": "Read",
                    "tool_use_id": "toolu_other_key"
                })),
                {
                    "kind": "checkpoint",
                    "status": "waiting",
                    "open_ask": { "state": "present", "kind": "question", "ordinal": 1 },
                    "open_ask_event": "none",
                    "sub_agents": [{
                        "id": "child-b48-neg",
                        "provider_native": true,
                        "name": "Explore",
                        "status": "running",
                        "phase": "reasoning"
                    }]
                }
            ]),
        ),
        (
            "claude",
            "2.1.382",
            "child_clears_wait",
            &["subagents.child_clears_parent_wait"],
            json!([
                claude_hook(0, "UserPromptSubmit", json!({
                    "session_id": "00000000-0000-4000-8000-000000006007",
                    "cwd": "/workspace/sample",
                    "hook_event_name": "UserPromptSubmit",
                    "prompt": "Parent clears its own ask."
                })),
                claude_hook(500, "PreToolUse", json!({
                    "session_id": "00000000-0000-4000-8000-000000006007",
                    "cwd": "/workspace/sample",
                    "hook_event_name": "PreToolUse",
                    "tool_name": "AskUserQuestion",
                    "tool_use_id": "toolu_b4_parent_own",
                    "tool_input": {
                        "questions": [{ "question": "Proceed?" }]
                    }
                })),
                claude_hook(800, "SubagentStart", json!({
                    "session_id": "00000000-0000-4000-8000-000000006007",
                    "agent_id": "child-b4-parent-clear",
                    "subagent_type": "Explore",
                    "cwd": "/workspace/sample",
                    "hook_event_name": "SubagentStart"
                })),
                claude_hook(1200, "PostToolUse", json!({
                    "session_id": "00000000-0000-4000-8000-000000006007",
                    "cwd": "/workspace/sample",
                    "hook_event_name": "PostToolUse",
                    "tool_name": "AskUserQuestion",
                    "tool_use_id": "toolu_b4_parent_own",
                    "tool_response": { "answers": { "Proceed?": "Yes" } }
                })),
                {
                    "kind": "checkpoint",
                    "status": "running",
                    "open_ask": { "state": "absent" },
                    "open_ask_event": "retired_other",
                    "sub_agents": [{
                        "id": "child-b4-parent-clear",
                        "provider_native": true,
                        "name": "Explore",
                        "status": "running",
                        "phase": "reasoning"
                    }]
                }
            ]),
        ),
        (
            "claude",
            "2.1.383",
            "child_clears_wait",
            &["subagents.child_clears_parent_wait"],
            json!([
                claude_hook(0, "UserPromptSubmit", json!({
                    "session_id": "00000000-0000-4000-8000-000000006014",
                    "cwd": "/workspace/sample",
                    "hook_event_name": "UserPromptSubmit",
                    "prompt": "Child asks on its own."
                })),
                claude_hook(500, "SubagentStart", json!({
                    "session_id": "00000000-0000-4000-8000-000000006014",
                    "agent_id": "child-b4-only",
                    "subagent_type": "Explore",
                    "cwd": "/workspace/sample",
                    "hook_event_name": "SubagentStart"
                })),
                claude_hook(800, "PreToolUse", json!({
                    "session_id": "00000000-0000-4000-8000-000000006014",
                    "agent_id": "child-b4-only",
                    "cwd": "/workspace/sample",
                    "hook_event_name": "PreToolUse",
                    "tool_name": "AskUserQuestion",
                    "tool_use_id": "toolu_b4_child_only",
                    "tool_input": { "questions": [{ "question": "Child proceed?" }] }
                })),
                claude_hook(1200, "PostToolUse", json!({
                    "session_id": "00000000-0000-4000-8000-000000006014",
                    "agent_id": "child-b4-only",
                    "cwd": "/workspace/sample",
                    "hook_event_name": "PostToolUse",
                    "tool_name": "AskUserQuestion",
                    "tool_use_id": "toolu_b4_child_only"
                })),
                {
                    "kind": "checkpoint",
                    "status": "running",
                    "open_ask": { "state": "absent" },
                    "open_ask_event": "none",
                    "sub_agents": [{
                        "id": "child-b4-only",
                        "provider_native": true,
                        "name": "Explore",
                        "status": "running",
                        "phase": "acting"
                    }]
                }
            ]),
        ),
        (
            "codex",
            "0.163.61",
            "interrupted_subagent",
            &["subagents.interrupted_child_stops"],
            json!([
                codex_hook(0, "UserPromptSubmit", json!({
                    "session_id": "019a0000-0000-7000-8000-000000005101",
                    "turn_id": "turn-1",
                    "cwd": "/workspace/sample",
                    "hook_event_name": "UserPromptSubmit",
                    "prompt": "Spawn codex child."
                })),
                codex_hook(500, "SubagentStart", json!({
                    "session_id": "019a0000-0000-7000-8000-000000005101",
                    "agent_id": "child-still-running",
                    "agent_type": "explorer",
                    "cwd": "/workspace/sample"
                })),
                codex_hook(1000, "Interrupt", json!({
                    "session_id": "019a0000-0000-7000-8000-000000005101",
                    "turn_id": "turn-1",
                    "cwd": "/workspace/sample",
                    "hook_event_name": "Interrupt"
                })),
                {
                    "kind": "checkpoint",
                    "status": "running",
                    "phase": "idle",
                    "interrupted_native_children": [],
                    "sub_agents": [{
                        "id": "child-still-running",
                        "provider_native": true,
                        "name": "explorer",
                        "status": "running",
                        "phase": "reasoning"
                    }]
                }
            ]),
        ),
        (
            "claude",
            "2.1.371",
            "interrupted_subagent",
            &["subagents.interrupted_child_stops"],
            json!([
                claude_hook(0, "UserPromptSubmit", json!({
                    "session_id": "00000000-0000-4000-8000-000000005102",
                    "cwd": "/workspace/sample",
                    "hook_event_name": "UserPromptSubmit",
                    "prompt": "Normal child stop."
                })),
                claude_hook(500, "SubagentStart", json!({
                    "session_id": "00000000-0000-4000-8000-000000005102",
                    "agent_id": "child-normal-stop",
                    "subagent_type": "Explore",
                    "cwd": "/workspace/sample",
                    "hook_event_name": "SubagentStart"
                })),
                claude_hook(1000, "SubagentStop", json!({
                    "session_id": "00000000-0000-4000-8000-000000005102",
                    "agent_id": "child-normal-stop",
                    "subagent_type": "Explore",
                    "cwd": "/workspace/sample",
                    "hook_event_name": "SubagentStop"
                })),
                {
                    "kind": "checkpoint",
                    "interrupted_native_children": [],
                    "sub_agents": [{
                        "id": "child-normal-stop",
                        "provider_native": true,
                        "name": "Explore",
                        "status": "success"
                    }]
                }
            ]),
        ),
        (
            "grok",
            "0.3.61",
            "interrupted_subagent",
            &["subagents.interrupted_child_stops"],
            json!([
                {
                    "kind": "input",
                    "offset_ms": 0,
                    "channel": {
                        "type": "hook",
                        "event": "UserPromptSubmit",
                        "payload": {
                            "sessionId": "grok-parent-b3-neg",
                            "cwd": "/workspace/sample",
                            "prompt": "Normal grok child stop."
                        }
                    }
                },
                {
                    "kind": "input",
                    "offset_ms": 500,
                    "channel": {
                        "type": "hook",
                        "event": "SubagentStart",
                        "payload": {
                            "sessionId": "grok-parent-b3-neg",
                            "subagentId": "grok-child-b3-neg",
                            "subagentType": "researcher",
                            "cwd": "/workspace/sample"
                        }
                    }
                },
                {
                    "kind": "input",
                    "offset_ms": 1000,
                    "channel": {
                        "type": "hook",
                        "event": "SubagentStop",
                        "payload": {
                            "sessionId": "grok-child-b3-neg",
                            "subagentId": "grok-child-b3-neg",
                            "subagentType": "researcher",
                            "cwd": "/workspace/sample"
                        }
                    }
                },
                {
                    "kind": "checkpoint",
                    "interrupted_native_children": [],
                    "sub_agents": [{
                        "id": "grok-child-b3-neg",
                        "provider_native": true,
                        "name": "researcher",
                        "status": "success"
                    }]
                }
            ]),
        ),
        (
            "codex",
            "0.163.62",
            "interrupted_subagent",
            &["subagents.interrupted_child_stops"],
            json!([
                codex_hook(0, "UserPromptSubmit", json!({
                    "session_id": "019a0000-0000-7000-8000-000000005103",
                    "turn_id": "turn-1",
                    "cwd": "/workspace/sample",
                    "hook_event_name": "UserPromptSubmit",
                    "prompt": "No child spawned."
                })),
                codex_hook(500, "Interrupt", json!({
                    "session_id": "019a0000-0000-7000-8000-000000005103",
                    "turn_id": "turn-1",
                    "cwd": "/workspace/sample",
                    "hook_event_name": "Interrupt"
                })),
                {
                    "kind": "checkpoint",
                    "status": "idle",
                    "interrupted_native_children": [],
                    "sub_agents": []
                }
            ]),
        ),
        (
            "claude",
            "2.1.384",
            "interrupted_subagent",
            &["subagents.interrupted_child_stops"],
            json!([
                claude_hook(0, "UserPromptSubmit", json!({
                    "session_id": "00000000-0000-4000-8000-000000006015",
                    "cwd": "/workspace/sample",
                    "hook_event_name": "UserPromptSubmit",
                    "prompt": "Child enters waiting."
                })),
                claude_hook(500, "SubagentStart", json!({
                    "session_id": "00000000-0000-4000-8000-000000006015",
                    "agent_id": "child-waiting-b6",
                    "subagent_type": "Explore",
                    "cwd": "/workspace/sample",
                    "hook_event_name": "SubagentStart"
                })),
                claude_hook(1000, "PermissionRequest", json!({
                    "session_id": "00000000-0000-4000-8000-000000006015",
                    "agent_id": "child-waiting-b6",
                    "cwd": "/workspace/sample",
                    "hook_event_name": "PermissionRequest",
                    "tool_name": "Bash",
                    "tool_input": { "command": "ls" }
                })),
                {
                    "kind": "checkpoint",
                    "interrupted_native_children": [],
                    "sub_agents": [{
                        "id": "child-waiting-b6",
                        "provider_native": true,
                        "name": "Explore",
                        "status": "waiting"
                    }]
                }
            ]),
        ),
        (
            "codex",
            "0.163.66",
            "interrupted_subagent",
            &["subagents.interrupted_child_stops"],
            json!([
                codex_hook(0, "UserPromptSubmit", json!({
                    "session_id": "019a0000-0000-7000-8000-000000006016",
                    "turn_id": "turn-1",
                    "cwd": "/workspace/sample",
                    "hook_event_name": "UserPromptSubmit",
                    "prompt": "Turn 1 spawns child."
                })),
                codex_hook(500, "SubagentStart", json!({
                    "session_id": "019a0000-0000-7000-8000-000000006016",
                    "agent_id": "child-superseded-no-int",
                    "agent_type": "explorer",
                    "cwd": "/workspace/sample"
                })),
                codex_hook(1500, "UserPromptSubmit", json!({
                    "session_id": "019a0000-0000-7000-8000-000000006016",
                    "turn_id": "turn-2",
                    "cwd": "/workspace/sample",
                    "hook_event_name": "UserPromptSubmit",
                    "prompt": "Turn 2 supersedes child without interrupt."
                })),
                {
                    "kind": "checkpoint",
                    "interrupted_native_children": [],
                    "sub_agents": []
                }
            ]),
        ),
        (
            "codex",
            "0.163.67",
            "interrupted_subagent",
            &["subagents.interrupted_child_stops"],
            json!([
                codex_hook(0, "UserPromptSubmit", json!({
                    "session_id": "019a0000-0000-7000-8000-000000006022",
                    "turn_id": "turn-1",
                    "cwd": "/workspace/sample",
                    "hook_event_name": "UserPromptSubmit",
                    "prompt": "Turn 1 spawns child."
                })),
                codex_hook(500, "SubagentStart", json!({
                    "session_id": "019a0000-0000-7000-8000-000000006022",
                    "agent_id": "child-superseded-after-int",
                    "agent_type": "explorer",
                    "cwd": "/workspace/sample"
                })),
                codex_hook(1000, "Interrupt", json!({
                    "session_id": "019a0000-0000-7000-8000-000000006022",
                    "turn_id": "turn-1",
                    "cwd": "/workspace/sample",
                    "hook_event_name": "Interrupt"
                })),
                codex_hook(1500, "UserPromptSubmit", json!({
                    "session_id": "019a0000-0000-7000-8000-000000006022",
                    "turn_id": "turn-2",
                    "cwd": "/workspace/sample",
                    "hook_event_name": "UserPromptSubmit",
                    "prompt": "Turn 2 supersedes child."
                })),
                {
                    "kind": "checkpoint",
                    "interrupted_native_children": [],
                    "sub_agents": []
                }
            ]),
        ),
        (
            "claude",
            "2.1.385",
            "interrupted_subagent",
            &["subagents.interrupted_child_stops"],
            json!([
                claude_hook(0, "UserPromptSubmit", json!({
                    "session_id": "00000000-0000-4000-8000-000000006017",
                    "cwd": "/workspace/sample",
                    "hook_event_name": "UserPromptSubmit",
                    "prompt": "Child ages out by ghost TTL."
                })),
                claude_hook(500, "SubagentStart", json!({
                    "session_id": "00000000-0000-4000-8000-000000006017",
                    "agent_id": "child-ghost-ttl",
                    "subagent_type": "Explore",
                    "cwd": "/workspace/sample",
                    "hook_event_name": "SubagentStart"
                })),
                claude_hook(10_900_000, "PostToolUse", json!({
                    "session_id": "00000000-0000-4000-8000-000000006017",
                    "cwd": "/workspace/sample",
                    "hook_event_name": "PostToolUse",
                    "tool_name": "Read",
                    "tool_use_id": "toolu_keep_parent_alive",
                    "tool_input": { "file_path": "/workspace/sample/README.md" }
                })),
                {
                    "kind": "checkpoint",
                    "offset_ms": 11_000_000,
                    "interrupted_native_children": [],
                    "sub_agents": []
                }
            ]),
        ),
        (
            "copilot",
            "1.0.83",
            "interrupted_subagent",
            &["subagents.interrupted_child_stops"],
            json!([
                {
                    "kind": "input",
                    "offset_ms": 0,
                    "channel": {
                        "type": "hook",
                        "event": "userPromptSubmitted",
                        "payload": {
                            "sessionId": "copilot-parent-b3-normal-reconcile",
                            "cwd": "/workspace/sample",
                            "prompt": "Copilot child completes normally then parent postToolUse reconciles."
                        }
                    }
                },
                {
                    "kind": "input",
                    "offset_ms": 500,
                    "channel": {
                        "type": "transcript",
                        "path": "session-state/copilot-parent-b3-normal-reconcile/events.jsonl",
                        "rows": [{
                            "type": "subagent.started",
                            "timestamp": "2026-10-09T12:00:00.500Z",
                            "data": {
                                "toolCallId": "copilot-child-normal-complete",
                                "agentName": "explore",
                                "agentDisplayName": "Explore"
                            }
                        }]
                    }
                },
                {
                    "kind": "input",
                    "offset_ms": 600,
                    "channel": {
                        "type": "hook",
                        "event": "userPromptSubmitted",
                        "payload": {
                            "sessionId": "copilot-child-normal-complete",
                            "cwd": "/workspace/sample",
                            "prompt": "Explore the repo."
                        }
                    }
                },
                {
                    "kind": "input",
                    "offset_ms": 1000,
                    "channel": {
                        "type": "transcript",
                        "path": "session-state/copilot-parent-b3-normal-reconcile/events.jsonl",
                        "rows": [{
                            "type": "subagent.completed",
                            "timestamp": "2026-10-09T12:00:01.000Z",
                            "data": {
                                "toolCallId": "copilot-child-normal-complete",
                                "agentName": "explore",
                                "agentDisplayName": "Explore",
                                "model": "claude-sonnet-4-5",
                                "totalTokens": 1200
                            }
                        }]
                    }
                },
                {
                    "kind": "input",
                    "offset_ms": 1500,
                    "channel": {
                        "type": "hook",
                        "event": "postToolUse",
                        "payload": {
                            "sessionId": "copilot-parent-b3-normal-reconcile",
                            "cwd": "/workspace/sample",
                            "toolName": "read_file"
                        }
                    }
                },
                {
                    "kind": "checkpoint",
                    "interrupted_native_children": [],
                    "sub_agents": [{
                        "id": "copilot-child-normal-complete",
                        "provider_native": true,
                        "name": "explore",
                        "status": "success"
                    }]
                }
            ]),
        ),
        (
            "copilot",
            "1.0.84",
            "interrupted_subagent",
            &["subagents.interrupted_child_stops"],
            json!([
                {
                    "kind": "input",
                    "offset_ms": 0,
                    "channel": {
                        "type": "hook",
                        "event": "userPromptSubmitted",
                        "payload": {
                            "sessionId": "copilot-parent-b3-turn-end-reconcile",
                            "cwd": "/workspace/sample",
                            "prompt": "Copilot child completes normally then parent agentStop reconciles."
                        }
                    }
                },
                {
                    "kind": "input",
                    "offset_ms": 500,
                    "channel": {
                        "type": "transcript",
                        "path": "session-state/copilot-parent-b3-turn-end-reconcile/events.jsonl",
                        "rows": [{
                            "type": "subagent.started",
                            "timestamp": "2026-10-09T12:00:00.500Z",
                            "data": {
                                "toolCallId": "copilot-child-turn-end",
                                "agentName": "explore",
                                "agentDisplayName": "Explore"
                            }
                        }]
                    }
                },
                {
                    "kind": "input",
                    "offset_ms": 600,
                    "channel": {
                        "type": "hook",
                        "event": "userPromptSubmitted",
                        "payload": {
                            "sessionId": "copilot-child-turn-end",
                            "cwd": "/workspace/sample",
                            "prompt": "Explore the repo."
                        }
                    }
                },
                {
                    "kind": "input",
                    "offset_ms": 1000,
                    "channel": {
                        "type": "transcript",
                        "path": "session-state/copilot-parent-b3-turn-end-reconcile/events.jsonl",
                        "rows": [{
                            "type": "subagent.completed",
                            "timestamp": "2026-10-09T12:00:01.000Z",
                            "data": {
                                "toolCallId": "copilot-child-turn-end",
                                "agentName": "explore",
                                "agentDisplayName": "Explore"
                            }
                        }]
                    }
                },
                {
                    "kind": "input",
                    "offset_ms": 1500,
                    "channel": {
                        "type": "hook",
                        "event": "agentStop",
                        "payload": {
                            "sessionId": "copilot-parent-b3-turn-end-reconcile",
                            "cwd": "/workspace/sample"
                        }
                    }
                },
                {
                    "kind": "checkpoint",
                    "interrupted_native_children": [],
                    "sub_agents": [{
                        "id": "copilot-child-turn-end",
                        "provider_native": true,
                        "name": "explore",
                        "status": "success"
                    }]
                }
            ]),
        ),
        (
            "grok",
            "0.3.62",
            "interrupted_subagent",
            &["subagents.interrupted_child_stops"],
            json!([
                {
                    "kind": "input",
                    "offset_ms": 0,
                    "channel": {
                        "type": "hook",
                        "event": "UserPromptSubmit",
                        "payload": {
                            "sessionId": "grok-parent-b3-normal-then-cancel",
                            "cwd": "/workspace/sample",
                            "prompt": "Grok child stops with end_turn before parent StopCancelled."
                        }
                    }
                },
                {
                    "kind": "input",
                    "offset_ms": 500,
                    "channel": {
                        "type": "hook",
                        "event": "SubagentStart",
                        "payload": {
                            "sessionId": "grok-parent-b3-normal-then-cancel",
                            "subagentId": "grok-child-end-turn",
                            "subagentType": "researcher",
                            "cwd": "/workspace/sample"
                        }
                    }
                },
                {
                    "kind": "input",
                    "offset_ms": 1000,
                    "channel": {
                        "type": "hook",
                        "event": "Stop",
                        "payload": {
                            "sessionId": "grok-child-end-turn",
                            "subagentType": "researcher",
                            "reason": "end_turn",
                            "cwd": "/workspace/sample"
                        }
                    }
                },
                {
                    "kind": "input",
                    "offset_ms": 1500,
                    "channel": {
                        "type": "hook",
                        "event": "StopCancelled",
                        "payload": {
                            "sessionId": "grok-parent-b3-normal-then-cancel",
                            "reason": "user_interrupt",
                            "cancelledBy": "user",
                            "cwd": "/workspace/sample"
                        }
                    }
                },
                {
                    "kind": "checkpoint",
                    "status": "idle",
                    "interrupted_native_children": [],
                    "sub_agents": [{
                        "id": "grok-child-end-turn",
                        "provider_native": true,
                        "name": "researcher",
                        "status": "success"
                    }]
                }
            ]),
        ),
        (
            "grok",
            "0.3.63",
            "interrupted_subagent",
            &["subagents.interrupted_child_stops"],
            json!([
                {
                    "kind": "input",
                    "offset_ms": 0,
                    "channel": {
                        "type": "hook",
                        "event": "UserPromptSubmit",
                        "payload": {
                            "sessionId": "grok-parent-b3-runtime-cancel",
                            "cwd": "/workspace/sample",
                            "prompt": "Grok child cancelled by runtime no_progress not user_interrupt."
                        }
                    }
                },
                {
                    "kind": "input",
                    "offset_ms": 500,
                    "channel": {
                        "type": "hook",
                        "event": "SubagentStart",
                        "payload": {
                            "sessionId": "grok-parent-b3-runtime-cancel",
                            "subagentId": "grok-child-no-progress",
                            "subagentType": "researcher",
                            "cwd": "/workspace/sample"
                        }
                    }
                },
                {
                    "kind": "input",
                    "offset_ms": 1000,
                    "channel": {
                        "type": "hook",
                        "event": "StopCancelled",
                        "payload": {
                            "sessionId": "grok-child-no-progress",
                            "subagentType": "researcher",
                            "reason": "no_progress",
                            "cancelledBy": "runtime",
                            "cwd": "/workspace/sample"
                        }
                    }
                },
                {
                    "kind": "checkpoint",
                    "interrupted_native_children": [],
                    "sub_agents": [{
                        "id": "grok-child-no-progress",
                        "provider_native": true,
                        "name": "researcher",
                        "status": "failed"
                    }]
                }
            ]),
        ),
        (
            "grok",
            "0.3.65",
            "interrupted_subagent",
            &["subagents.interrupted_child_stops"],
            json!([
                {
                    "kind": "input",
                    "offset_ms": 0,
                    "channel": {
                        "type": "hook",
                        "event": "UserPromptSubmit",
                        "payload": {
                            "sessionId": "grok-parent-b3-no-type",
                            "cwd": "/workspace/sample",
                            "prompt": "Grok child StopCancelled omitting subagentType with reason no_progress."
                        }
                    }
                },
                {
                    "kind": "input",
                    "offset_ms": 500,
                    "channel": {
                        "type": "hook",
                        "event": "SubagentStart",
                        "payload": {
                            "sessionId": "grok-parent-b3-no-type",
                            "subagentId": "grok-child-no-type",
                            "subagentType": "researcher",
                            "cwd": "/workspace/sample"
                        }
                    }
                },
                {
                    "kind": "input",
                    "offset_ms": 1000,
                    "channel": {
                        "type": "hook",
                        "event": "StopCancelled",
                        "payload": {
                            "sessionId": "grok-child-no-type",
                            "reason": "no_progress",
                            "cancelledBy": "runtime",
                            "cwd": "/workspace/sample"
                        }
                    }
                },
                {
                    "kind": "checkpoint",
                    "interrupted_native_children": [],
                    "sub_agents": [{
                        "id": "grok-child-no-type",
                        "provider_native": true,
                        "name": "researcher",
                        "status": "idle"
                    }]
                }
            ]),
        ),
        (
            "deepseek",
            "0.2.2",
            "interrupted_subagent",
            &["subagents.interrupted_child_stops"],
            json!([
                {
                    "kind": "input",
                    "offset_ms": 0,
                    "channel": {
                        "type": "hook",
                        "event": "turn_start",
                        "payload": {
                            "session_id": "ds-parent-b3-unknown",
                            "cwd": "/workspace/sample",
                            "turn": 1,
                            "prompt": "DeepSeek child subagent_end with unknown stop_reason."
                        }
                    }
                },
                {
                    "kind": "input",
                    "offset_ms": 500,
                    "channel": {
                        "type": "hook",
                        "event": "subagent_start",
                        "payload": {
                            "session_id": "ds-parent-b3-unknown",
                            "parent_session_id": "ds-parent-b3-unknown",
                            "child_id": "ds-child-b3-unknown",
                            "cwd": "/workspace/sample"
                        }
                    }
                },
                {
                    "kind": "input",
                    "offset_ms": 1000,
                    "channel": {
                        "type": "hook",
                        "event": "subagent_end",
                        "payload": {
                            "session_id": "ds-parent-b3-unknown",
                            "parent_session_id": "ds-parent-b3-unknown",
                            "child_id": "ds-child-b3-unknown",
                            "stop_reason": "unrecognized_future_reason",
                            "cwd": "/workspace/sample"
                        }
                    }
                },
                {
                    "kind": "checkpoint",
                    "interrupted_native_children": [],
                    "sub_agents": [{
                        "id": "ds-child-b3-unknown",
                        "provider_native": true,
                        "name": "subagent ds",
                        "status": "success"
                    }]
                }
            ]),
        ),
        (
            "claude",
            "2.1.372",
            "native_subagent",
            &["subagents.child_task_description"],
            json!([
                claude_hook(0, "UserPromptSubmit", json!({
                    "session_id": "00000000-0000-4000-8000-000000005104",
                    "cwd": "/workspace/sample",
                    "hook_event_name": "UserPromptSubmit",
                    "prompt": "Undescribed child."
                })),
                claude_hook(500, "SubagentStart", json!({
                    "session_id": "00000000-0000-4000-8000-000000005104",
                    "agent_id": "child-b5-neg",
                    "subagent_type": "Explore",
                    "cwd": "/workspace/sample",
                    "hook_event_name": "SubagentStart"
                })),
                {
                    "kind": "checkpoint",
                    "sub_agents": [{
                        "id": "child-b5-neg",
                        "provider_native": true,
                        "name": "Explore",
                        "status": "running",
                        "phase": "reasoning"
                    }]
                }
            ]),
        ),
        (
            "claude",
            "2.1.390",
            "native_subagent",
            &[
                "subagents.child_dollar_cost",
                "subagents.heading_count_and_cost",
            ],
            json!([
                claude_hook(0, "UserPromptSubmit", json!({
                    "session_id": "00000000-0000-4000-8000-000000006020",
                    "cwd": "/workspace/sample",
                    "hook_event_name": "UserPromptSubmit",
                    "prompt": "Child with no transcript."
                })),
                claude_hook(500, "SubagentStart", json!({
                    "session_id": "00000000-0000-4000-8000-000000006020",
                    "agent_id": "child-no-cost",
                    "subagent_type": "Explore",
                    "cwd": "/workspace/sample",
                    "hook_event_name": "SubagentStart"
                })),
                {
                    "kind": "input",
                    "offset_ms": 1000,
                    "channel": {
                        "type": "mod",
                        "payload": {
                            "v": "1.2.0",
                            "event": "agent.spawn",
                            "session_id": "00000000-0000-4000-8000-000000006020",
                            "agent_id": "child-no-cost",
                            "agents": [{
                                "id": "child-no-cost",
                                "type": "Explore",
                                "description": "No transcript path",
                                "startTime": "2026-10-09T12:00:00.5Z"
                            }]
                        }
                    }
                },
                {
                    "kind": "checkpoint",
                    "subagent_heading": { "count": 1 },
                    "sub_agents": [{
                        "id": "child-no-cost",
                        "provider_native": true,
                        "name": "Explore",
                        "status": "running",
                        "phase": "reasoning"
                    }]
                }
            ]),
        ),
        (
            "claude",
            "2.1.391",
            "native_subagent",
            &[
                "subagents.child_dollar_cost",
                "subagents.heading_count_and_cost",
            ],
            json!([
                {
                    "kind": "input",
                    "offset_ms": 0,
                    "channel": {
                        "type": "transcript",
                        "path": "projects/sample/00000000-0000-4000-8000-000000006021.jsonl",
                        "rows": [{
                            "type": "user",
                            "timestamp": "2026-10-09T12:00:00Z",
                            "message": { "role": "user", "content": "Unpriced child." }
                        }]
                    }
                },
                claude_hook(0, "UserPromptSubmit", json!({
                    "session_id": "00000000-0000-4000-8000-000000006021",
                    "transcript_path": "{{provider_home}}/projects/sample/00000000-0000-4000-8000-000000006021.jsonl",
                    "cwd": "/workspace/sample",
                    "hook_event_name": "UserPromptSubmit",
                    "prompt": "Unpriced child."
                })),
                claude_hook(500, "SubagentStart", json!({
                    "session_id": "00000000-0000-4000-8000-000000006021",
                    "agent_id": "child-unpriced",
                    "subagent_type": "Explore",
                    "cwd": "/workspace/sample",
                    "hook_event_name": "SubagentStart"
                })),
                {
                    "kind": "input",
                    "offset_ms": 800,
                    "channel": {
                        "type": "transcript",
                        "path": "projects/sample/00000000-0000-4000-8000-000000006021/subagents/agent-child-unpriced.jsonl",
                        "rows": [{
                            "type": "assistant",
                            "agentId": "child-unpriced",
                            "isSidechain": true,
                            "timestamp": "2026-10-09T12:00:00.8Z",
                            "requestId": "req_unpriced_child",
                            "message": {
                                "id": "msg_unpriced_child",
                                "role": "assistant",
                                "model": "unpriced-test-model",
                                "content": [{ "type": "text", "text": "Unpriced reply." }],
                                "usage": { "input_tokens": 1000, "output_tokens": 200 }
                            }
                        }]
                    }
                },
                {
                    "kind": "input",
                    "offset_ms": 1000,
                    "channel": {
                        "type": "mod",
                        "payload": {
                            "v": "1.2.0",
                            "event": "tool.call",
                            "session_id": "00000000-0000-4000-8000-000000006021",
                            "transcript_path": "{{provider_home}}/projects/sample/00000000-0000-4000-8000-000000006021.jsonl",
                            "agents": [{
                                "id": "child-unpriced",
                                "type": "Explore",
                                "description": "Unpriced model",
                                "startTime": "2026-10-09T12:00:00.5Z"
                            }]
                        }
                    }
                },
                {
                    "kind": "checkpoint",
                    "subagent_heading": { "count": 1 },
                    "sub_agents": [{
                        "id": "child-unpriced",
                        "provider_native": true,
                        "name": "Explore",
                        "model": "unpriced-test-model",
                        "status": "running",
                        "phase": "reasoning"
                    }]
                }
            ]),
        ),
        (
            "claude",
            "2.1.392",
            "native_subagent",
            &[
                "subagents.child_dollar_cost",
                "subagents.heading_count_and_cost",
            ],
            json!([
                {
                    "kind": "input",
                    "offset_ms": 0,
                    "channel": {
                        "type": "transcript",
                        "path": "projects/sample/00000000-0000-4000-8000-000000006022.jsonl",
                        "rows": [{
                            "type": "user",
                            "timestamp": "2026-10-09T12:00:00Z",
                            "message": { "role": "user", "content": "Zero-cost child." }
                        }]
                    }
                },
                claude_hook(0, "UserPromptSubmit", json!({
                    "session_id": "00000000-0000-4000-8000-000000006022",
                    "transcript_path": "{{provider_home}}/projects/sample/00000000-0000-4000-8000-000000006022.jsonl",
                    "cwd": "/workspace/sample",
                    "hook_event_name": "UserPromptSubmit",
                    "prompt": "Zero-cost child."
                })),
                claude_hook(500, "SubagentStart", json!({
                    "session_id": "00000000-0000-4000-8000-000000006022",
                    "agent_id": "child-zero-cost",
                    "subagent_type": "Explore",
                    "cwd": "/workspace/sample",
                    "hook_event_name": "SubagentStart"
                })),
                {
                    "kind": "input",
                    "offset_ms": 800,
                    "channel": {
                        "type": "transcript",
                        "path": "projects/sample/00000000-0000-4000-8000-000000006022/subagents/agent-child-zero-cost.jsonl",
                        "rows": [{
                            "type": "user",
                            "agentId": "child-zero-cost",
                            "isSidechain": true,
                            "timestamp": "2026-10-09T12:00:00.8Z",
                            "message": { "role": "user", "content": "Prompt only, no assistant usage." }
                        }]
                    }
                },
                {
                    "kind": "input",
                    "offset_ms": 1000,
                    "channel": {
                        "type": "mod",
                        "payload": {
                            "v": "1.2.0",
                            "event": "tool.call",
                            "session_id": "00000000-0000-4000-8000-000000006022",
                            "transcript_path": "{{provider_home}}/projects/sample/00000000-0000-4000-8000-000000006022.jsonl",
                            "agents": [{
                                "id": "child-zero-cost",
                                "type": "Explore",
                                "description": "Zero usage",
                                "startTime": "2026-10-09T12:00:00.5Z"
                            }]
                        }
                    }
                },
                {
                    "kind": "checkpoint",
                    "subagent_heading": { "count": 1, "cost_micro_usd": 0 },
                    "sub_agents": [{
                        "id": "child-zero-cost",
                        "provider_native": true,
                        "name": "Explore",
                        "status": "running",
                        "phase": "reasoning",
                        "cost_micro_usd": 0
                    }]
                }
            ]),
        ),
        (
            "claude",
            "2.1.393",
            "subagent_turn_dedup",
            &["subagents.replayed_turn_deduped"],
            json!([
                claude_hook(0, "SessionStart", json!({
                    "session_id": "00000000-0000-4000-8000-000000006023",
                    "transcript_path": "{{provider_home}}/projects/sample/00000000-0000-4000-8000-000000006023.jsonl",
                    "cwd": "/workspace/sample",
                    "source": "startup"
                })),
                claude_hook(100, "UserPromptSubmit", json!({
                    "session_id": "00000000-0000-4000-8000-000000006023",
                    "transcript_path": "{{provider_home}}/projects/sample/00000000-0000-4000-8000-000000006023.jsonl",
                    "cwd": "/workspace/sample",
                    "hook_event_name": "UserPromptSubmit",
                    "prompt": "Double-counted replay."
                })),
                {
                    "kind": "input",
                    "offset_ms": 400,
                    "channel": {
                        "type": "transcript",
                        "path": "projects/sample/00000000-0000-4000-8000-000000006023.jsonl",
                        "rows": [{
                            "type": "assistant",
                            "timestamp": "2026-10-09T12:00:00.4Z",
                            "cwd": "/workspace/sample",
                            "requestId": "req_parent_nodup",
                            "message": {
                                "id": "msg_parent_nodup",
                                "role": "assistant",
                                "model": "claude-sonnet-4-6",
                                "content": [{ "type": "text", "text": "Parent turn." }],
                                "usage": { "input_tokens": 1000, "output_tokens": 200 }
                            }
                        }]
                    }
                },
                claude_hook(500, "SubagentStart", json!({
                    "session_id": "00000000-0000-4000-8000-000000006023",
                    "agent_id": "child-nodup",
                    "subagent_type": "Explore",
                    "cwd": "/workspace/sample",
                    "hook_event_name": "SubagentStart"
                })),
                {
                    "kind": "input",
                    "offset_ms": 800,
                    "channel": {
                        "type": "transcript",
                        "path": "projects/sample/00000000-0000-4000-8000-000000006023/subagents/agent-child-nodup.jsonl",
                        "rows": [
                            {
                                "type": "assistant",
                                "agentId": "child-nodup",
                                "isSidechain": true,
                                "timestamp": "2026-10-09T12:00:00.4Z",
                                "cwd": "/workspace/sample",
                                "requestId": "req_replayed_unmatched",
                                "message": {
                                    "id": "msg_replayed_unmatched",
                                    "role": "assistant",
                                    "model": "claude-sonnet-4-6",
                                    "content": [{ "type": "text", "text": "Parent turn." }],
                                    "usage": { "input_tokens": 1000, "output_tokens": 200 }
                                }
                            },
                            {
                                "type": "assistant",
                                "agentId": "child-nodup",
                                "isSidechain": true,
                                "timestamp": "2026-10-09T12:00:00.8Z",
                                "cwd": "/workspace/sample",
                                "requestId": "req_child_nodup_own",
                                "message": {
                                    "id": "msg_child_nodup_own",
                                    "role": "assistant",
                                    "model": "claude-sonnet-4-6",
                                    "content": [{ "type": "text", "text": "Child turn." }],
                                    "usage": { "input_tokens": 500, "output_tokens": 100 }
                                }
                            }
                        ]
                    }
                },
                claude_hook(1000, "SubagentStop", json!({
                    "session_id": "00000000-0000-4000-8000-000000006023",
                    "agent_id": "child-nodup",
                    "subagent_type": "Explore",
                    "cwd": "/workspace/sample",
                    "hook_event_name": "SubagentStop"
                })),
                {
                    "kind": "checkpoint",
                    "subagent_turn_dedup": {
                        "raw_tokens": 3000,
                        "raw_usd_micros": 15000,
                        "raw_child_tokens": 1800,
                        "raw_child_usd_micros": 9000,
                        "stats_tokens": 3000,
                        "stats_usd_micros": 15000,
                        "stats_child_tokens": 1800,
                        "stats_child_usd_micros": 9000,
                        "effort_tokens": 3000,
                        "effort_usd_micros": 15000,
                        "effort_subagent_tokens": 1800,
                        "effort_subagent_usd_micros": 9000
                    }
                }
            ]),
        ),
        (
            "claude",
            "2.1.394",
            "subagent_turn_dedup",
            &["subagents.replayed_turn_deduped"],
            json!([
                claude_hook(0, "SessionStart", json!({
                    "session_id": "00000000-0000-4000-8000-000000006024",
                    "transcript_path": "{{provider_home}}/projects/sample/00000000-0000-4000-8000-000000006024.jsonl",
                    "cwd": "/workspace/sample",
                    "source": "startup"
                })),
                claude_hook(100, "UserPromptSubmit", json!({
                    "session_id": "00000000-0000-4000-8000-000000006024",
                    "transcript_path": "{{provider_home}}/projects/sample/00000000-0000-4000-8000-000000006024.jsonl",
                    "cwd": "/workspace/sample",
                    "hook_event_name": "UserPromptSubmit",
                    "prompt": "Unpriced replay dedup."
                })),
                {
                    "kind": "input",
                    "offset_ms": 400,
                    "channel": {
                        "type": "transcript",
                        "path": "projects/sample/00000000-0000-4000-8000-000000006024.jsonl",
                        "rows": [{
                            "type": "assistant",
                            "timestamp": "2026-10-09T12:00:00.4Z",
                            "cwd": "/workspace/sample",
                            "requestId": "req_parent_unpriced",
                            "message": {
                                "id": "msg_parent_unpriced",
                                "role": "assistant",
                                "model": "unpriced-test-model",
                                "content": [{ "type": "text", "text": "Parent turn." }],
                                "usage": { "input_tokens": 1000, "output_tokens": 200 }
                            }
                        }]
                    }
                },
                claude_hook(500, "SubagentStart", json!({
                    "session_id": "00000000-0000-4000-8000-000000006024",
                    "agent_id": "child-unpriced-dedup",
                    "subagent_type": "Explore",
                    "cwd": "/workspace/sample",
                    "hook_event_name": "SubagentStart"
                })),
                {
                    "kind": "input",
                    "offset_ms": 800,
                    "channel": {
                        "type": "transcript",
                        "path": "projects/sample/00000000-0000-4000-8000-000000006024/subagents/agent-child-unpriced-dedup.jsonl",
                        "rows": [
                            {
                                "type": "assistant",
                                "agentId": "child-unpriced-dedup",
                                "isSidechain": true,
                                "timestamp": "2026-10-09T12:00:00.4Z",
                                "cwd": "/workspace/sample",
                                "requestId": "req_parent_unpriced",
                                "message": {
                                    "id": "msg_parent_unpriced",
                                    "role": "assistant",
                                    "model": "unpriced-test-model",
                                    "content": [{ "type": "text", "text": "Parent turn." }],
                                    "usage": { "input_tokens": 1000, "output_tokens": 200 }
                                }
                            },
                            {
                                "type": "assistant",
                                "agentId": "child-unpriced-dedup",
                                "isSidechain": true,
                                "timestamp": "2026-10-09T12:00:00.8Z",
                                "cwd": "/workspace/sample",
                                "requestId": "req_child_unpriced_own",
                                "message": {
                                    "id": "msg_child_unpriced_own",
                                    "role": "assistant",
                                    "model": "unpriced-test-model",
                                    "content": [{ "type": "text", "text": "Child turn." }],
                                    "usage": { "input_tokens": 500, "output_tokens": 100 }
                                }
                            }
                        ]
                    }
                },
                claude_hook(1000, "SubagentStop", json!({
                    "session_id": "00000000-0000-4000-8000-000000006024",
                    "agent_id": "child-unpriced-dedup",
                    "subagent_type": "Explore",
                    "cwd": "/workspace/sample",
                    "hook_event_name": "SubagentStop"
                })),
                {
                    "kind": "checkpoint",
                    "subagent_turn_dedup": {
                        "raw_tokens": 3000,
                        "raw_usd_micros": 0,
                        "raw_child_tokens": 1800,
                        "raw_child_usd_micros": 0,
                        "stats_tokens": 1800,
                        "stats_usd_micros": 0,
                        "stats_child_tokens": 600,
                        "stats_child_usd_micros": 0,
                        "effort_tokens": 1800,
                        "effort_usd_micros": 0,
                        "effort_subagent_tokens": 600,
                        "effort_subagent_usd_micros": 0
                    }
                }
            ]),
        ),
        (
            "claude",
            "2.1.395",
            "subagent_turn_dedup",
            &["subagents.replayed_turn_deduped"],
            json!([
                claude_hook(0, "SessionStart", json!({
                    "session_id": "00000000-0000-4000-8000-000000006095",
                    "transcript_path": "{{provider_home}}/projects/sample/00000000-0000-4000-8000-000000006095.jsonl",
                    "cwd": "/workspace/sample",
                    "source": "startup"
                })),
                claude_hook(100, "UserPromptSubmit", json!({
                    "session_id": "00000000-0000-4000-8000-000000006095",
                    "transcript_path": "{{provider_home}}/projects/sample/00000000-0000-4000-8000-000000006095.jsonl",
                    "cwd": "/workspace/sample",
                    "hook_event_name": "UserPromptSubmit",
                    "prompt": "Two-block child message with no parent turn replayed."
                })),
                {
                    "kind": "input",
                    "offset_ms": 400,
                    "channel": {
                        "type": "transcript",
                        "path": "projects/sample/00000000-0000-4000-8000-000000006095.jsonl",
                        "rows": [{
                            "type": "assistant",
                            "timestamp": "2026-10-09T12:00:00.4Z",
                            "cwd": "/workspace/sample",
                            "requestId": "req_parent_twoblock",
                            "message": {
                                "id": "msg_parent_twoblock",
                                "role": "assistant",
                                "model": "claude-sonnet-4-6",
                                "content": [{ "type": "text", "text": "Parent turn." }],
                                "usage": { "input_tokens": 1000, "output_tokens": 200 }
                            }
                        }]
                    }
                },
                claude_hook(500, "SubagentStart", json!({
                    "session_id": "00000000-0000-4000-8000-000000006095",
                    "agent_id": "child-twoblock",
                    "subagent_type": "Explore",
                    "cwd": "/workspace/sample",
                    "hook_event_name": "SubagentStart"
                })),
                {
                    "kind": "input",
                    "offset_ms": 800,
                    "channel": {
                        "type": "transcript",
                        "path": "projects/sample/00000000-0000-4000-8000-000000006095/subagents/agent-child-twoblock.jsonl",
                        "rows": [
                            {
                                "type": "assistant",
                                "agentId": "child-twoblock",
                                "isSidechain": true,
                                "timestamp": "2026-10-09T12:00:00.7Z",
                                "cwd": "/workspace/sample",
                                "requestId": "req_child_twoblock",
                                "message": {
                                    "id": "msg_child_twoblock",
                                    "role": "assistant",
                                    "model": "claude-sonnet-4-6",
                                    "content": [{ "type": "thinking", "thinking": "Inspecting." }],
                                    "usage": { "input_tokens": 500, "output_tokens": 100 }
                                }
                            },
                            {
                                "type": "assistant",
                                "agentId": "child-twoblock",
                                "isSidechain": true,
                                "timestamp": "2026-10-09T12:00:00.8Z",
                                "cwd": "/workspace/sample",
                                "requestId": "req_child_twoblock",
                                "message": {
                                    "id": "msg_child_twoblock",
                                    "role": "assistant",
                                    "model": "claude-sonnet-4-6",
                                    "content": [{ "type": "text", "text": "Child answer." }],
                                    "usage": { "input_tokens": 500, "output_tokens": 100 }
                                }
                            }
                        ]
                    }
                },
                claude_hook(1000, "SubagentStop", json!({
                    "session_id": "00000000-0000-4000-8000-000000006095",
                    "agent_id": "child-twoblock",
                    "subagent_type": "Explore",
                    "cwd": "/workspace/sample",
                    "hook_event_name": "SubagentStop"
                })),
                {
                    "kind": "checkpoint",
                    "subagent_turn_dedup": {
                        "raw_tokens": 1800,
                        "raw_usd_micros": 9000,
                        "raw_child_tokens": 600,
                        "raw_child_usd_micros": 3000,
                        "stats_tokens": 1800,
                        "stats_usd_micros": 9000,
                        "stats_child_tokens": 600,
                        "stats_child_usd_micros": 3000,
                        "effort_tokens": 1800,
                        "effort_usd_micros": 9000,
                        "effort_subagent_tokens": 600,
                        "effort_subagent_usd_micros": 3000
                    }
                }
            ]),
        ),
        (
            "claude",
            "2.1.396",
            "subagent_turn_dedup",
            &["subagents.replayed_turn_deduped"],
            json!([
                {
                    "kind": "input",
                    "offset_ms": 0,
                    "channel": {
                        "type": "transcript",
                        "path": "projects/sample/00000000-0000-4000-8000-000000006099.jsonl",
                        "rows": [
                            {
                                "type": "assistant",
                                "timestamp": "2026-10-09T12:00:00.1Z",
                                "cwd": "/workspace/sample",
                                "requestId": "req_unrelated_dup",
                                "message": {
                                    "id": "msg_unrelated_dup",
                                    "role": "assistant",
                                    "model": "claude-sonnet-4-6",
                                    "content": [{ "type": "text", "text": "Unrelated dup 1." }],
                                    "usage": { "input_tokens": 1000, "output_tokens": 200 }
                                }
                            },
                            {
                                "type": "assistant",
                                "isSidechain": true,
                                "timestamp": "2026-10-09T12:00:00.1Z",
                                "cwd": "/workspace/sample",
                                "requestId": "req_unrelated_dup",
                                "message": {
                                    "id": "msg_unrelated_dup",
                                    "role": "assistant",
                                    "model": "claude-sonnet-4-6",
                                    "content": [{ "type": "text", "text": "Unrelated dup 2." }],
                                    "usage": { "input_tokens": 1000, "output_tokens": 200 }
                                }
                            }
                        ]
                    }
                },
                claude_hook(0, "SessionStart", json!({
                    "session_id": "00000000-0000-4000-8000-000000006096",
                    "transcript_path": "{{provider_home}}/projects/sample/00000000-0000-4000-8000-000000006096.jsonl",
                    "cwd": "/workspace/sample",
                    "source": "startup"
                })),
                claude_hook(100, "UserPromptSubmit", json!({
                    "session_id": "00000000-0000-4000-8000-000000006096",
                    "transcript_path": "{{provider_home}}/projects/sample/00000000-0000-4000-8000-000000006096.jsonl",
                    "cwd": "/workspace/sample",
                    "hook_event_name": "UserPromptSubmit",
                    "prompt": "Unrelated session duplicate must not fake dedup on this session."
                })),
                {
                    "kind": "input",
                    "offset_ms": 400,
                    "channel": {
                        "type": "transcript",
                        "path": "projects/sample/00000000-0000-4000-8000-000000006096.jsonl",
                        "rows": [{
                            "type": "assistant",
                            "timestamp": "2026-10-09T12:00:00.4Z",
                            "cwd": "/workspace/sample",
                            "requestId": "req_parent_no_replay_with_unrelated",
                            "message": {
                                "id": "msg_parent_no_replay_with_unrelated",
                                "role": "assistant",
                                "model": "claude-sonnet-4-6",
                                "content": [{ "type": "text", "text": "Parent turn." }],
                                "usage": { "input_tokens": 1000, "output_tokens": 200 }
                            }
                        }]
                    }
                },
                claude_hook(500, "SubagentStart", json!({
                    "session_id": "00000000-0000-4000-8000-000000006096",
                    "agent_id": "child-no-replay-unrelated",
                    "subagent_type": "Explore",
                    "cwd": "/workspace/sample",
                    "hook_event_name": "SubagentStart"
                })),
                {
                    "kind": "input",
                    "offset_ms": 800,
                    "channel": {
                        "type": "transcript",
                        "path": "projects/sample/00000000-0000-4000-8000-000000006096/subagents/agent-child-no-replay-unrelated.jsonl",
                        "rows": [{
                            "type": "assistant",
                            "agentId": "child-no-replay-unrelated",
                            "isSidechain": true,
                            "timestamp": "2026-10-09T12:00:00.8Z",
                            "cwd": "/workspace/sample",
                            "requestId": "req_child_no_replay_unrelated",
                            "message": {
                                "id": "msg_child_no_replay_unrelated",
                                "role": "assistant",
                                "model": "claude-sonnet-4-6",
                                "content": [{ "type": "text", "text": "Child own turn." }],
                                "usage": { "input_tokens": 500, "output_tokens": 100 }
                            }
                        }]
                    }
                },
                claude_hook(1000, "SubagentStop", json!({
                    "session_id": "00000000-0000-4000-8000-000000006096",
                    "agent_id": "child-no-replay-unrelated",
                    "subagent_type": "Explore",
                    "cwd": "/workspace/sample",
                    "hook_event_name": "SubagentStop"
                })),
                {
                    "kind": "checkpoint",
                    "subagent_turn_dedup": {
                        "raw_tokens": 1800,
                        "raw_usd_micros": 9000,
                        "raw_child_tokens": 600,
                        "raw_child_usd_micros": 3000,
                        "stats_tokens": 1800,
                        "stats_usd_micros": 9000,
                        "stats_child_tokens": 600,
                        "stats_child_usd_micros": 3000,
                        "effort_tokens": 1800,
                        "effort_usd_micros": 9000,
                        "effort_subagent_tokens": 600,
                        "effort_subagent_usd_micros": 3000
                    }
                }
            ]),
        ),
        (
            "claude",
            "2.1.403",
            "subagent_turn_dedup",
            &["subagents.replayed_turn_deduped"],
            json!([
                claude_hook(0, "SessionStart", json!({
                    "session_id": "00000000-0000-4000-8000-000000006103",
                    "transcript_path": "{{provider_home}}/projects/sample/00000000-0000-4000-8000-000000006103.jsonl",
                    "cwd": "/workspace/sample",
                    "source": "startup"
                })),
                claude_hook(100, "UserPromptSubmit", json!({
                    "session_id": "00000000-0000-4000-8000-000000006103",
                    "transcript_path": "{{provider_home}}/projects/sample/00000000-0000-4000-8000-000000006103.jsonl",
                    "cwd": "/workspace/sample",
                    "hook_event_name": "UserPromptSubmit",
                    "prompt": "Child message written both inline as sidechain and in companion file."
                })),
                {
                    "kind": "input",
                    "offset_ms": 400,
                    "channel": {
                        "type": "transcript",
                        "path": "projects/sample/00000000-0000-4000-8000-000000006103.jsonl",
                        "rows": [
                            {
                                "type": "assistant",
                                "timestamp": "2026-10-09T12:00:00.4Z",
                                "cwd": "/workspace/sample",
                                "requestId": "req_parent_a1_inline",
                                "message": {
                                    "id": "msg_parent_a1_inline",
                                    "role": "assistant",
                                    "model": "claude-sonnet-4-6",
                                    "content": [{ "type": "text", "text": "Parent turn." }],
                                    "usage": { "input_tokens": 1000, "output_tokens": 200 }
                                }
                            },
                            {
                                "type": "assistant",
                                "isSidechain": true,
                                "timestamp": "2026-10-09T12:00:00.8Z",
                                "cwd": "/workspace/sample",
                                "requestId": "req_child_a1_inline_dup",
                                "message": {
                                    "id": "msg_child_a1_inline_dup",
                                    "role": "assistant",
                                    "model": "claude-sonnet-4-6",
                                    "content": [{ "type": "text", "text": "Child inline copy." }],
                                    "usage": { "input_tokens": 500, "output_tokens": 100 }
                                }
                            }
                        ]
                    }
                },
                claude_hook(500, "SubagentStart", json!({
                    "session_id": "00000000-0000-4000-8000-000000006103",
                    "agent_id": "child-a1-inline",
                    "subagent_type": "Explore",
                    "cwd": "/workspace/sample",
                    "hook_event_name": "SubagentStart"
                })),
                {
                    "kind": "input",
                    "offset_ms": 800,
                    "channel": {
                        "type": "transcript",
                        "path": "projects/sample/00000000-0000-4000-8000-000000006103/subagents/agent-child-a1-inline.jsonl",
                        "rows": [{
                            "type": "assistant",
                            "agentId": "child-a1-inline",
                            "isSidechain": true,
                            "timestamp": "2026-10-09T12:00:00.8Z",
                            "cwd": "/workspace/sample",
                            "requestId": "req_child_a1_inline_dup",
                            "message": {
                                "id": "msg_child_a1_inline_dup",
                                "role": "assistant",
                                "model": "claude-sonnet-4-6",
                                "content": [{ "type": "text", "text": "Child companion copy." }],
                                "usage": { "input_tokens": 500, "output_tokens": 100 }
                            }
                        }]
                    }
                },
                claude_hook(1000, "SubagentStop", json!({
                    "session_id": "00000000-0000-4000-8000-000000006103",
                    "agent_id": "child-a1-inline",
                    "subagent_type": "Explore",
                    "cwd": "/workspace/sample",
                    "hook_event_name": "SubagentStop"
                })),
                {
                    "kind": "checkpoint",
                    "subagent_turn_dedup": {
                        "raw_tokens": 1800,
                        "raw_usd_micros": 9000,
                        "raw_child_tokens": 600,
                        "raw_child_usd_micros": 3000,
                        "stats_tokens": 1800,
                        "stats_usd_micros": 9000,
                        "stats_child_tokens": 600,
                        "stats_child_usd_micros": 3000,
                        "effort_tokens": 1800,
                        "effort_usd_micros": 9000,
                        "effort_subagent_tokens": 0,
                        "effort_subagent_usd_micros": 0
                    }
                }
            ]),
        ),
        (
            "claude",
            "2.1.404",
            "subagent_turn_dedup",
            &["subagents.replayed_turn_deduped"],
            json!([
                claude_hook(0, "SessionStart", json!({
                    "session_id": "00000000-0000-4000-8000-000000006104",
                    "transcript_path": "{{provider_home}}/projects/sample/00000000-0000-4000-8000-000000006104.jsonl",
                    "cwd": "/workspace/sample",
                    "source": "startup"
                })),
                claude_hook(100, "UserPromptSubmit", json!({
                    "session_id": "00000000-0000-4000-8000-000000006104",
                    "transcript_path": "{{provider_home}}/projects/sample/00000000-0000-4000-8000-000000006104.jsonl",
                    "cwd": "/workspace/sample",
                    "hook_event_name": "UserPromptSubmit",
                    "prompt": "Child message duplicated across two companion files."
                })),
                {
                    "kind": "input",
                    "offset_ms": 400,
                    "channel": {
                        "type": "transcript",
                        "path": "projects/sample/00000000-0000-4000-8000-000000006104.jsonl",
                        "rows": [{
                            "type": "assistant",
                            "timestamp": "2026-10-09T12:00:00.4Z",
                            "cwd": "/workspace/sample",
                            "requestId": "req_parent_a1_twofiles",
                            "message": {
                                "id": "msg_parent_a1_twofiles",
                                "role": "assistant",
                                "model": "claude-sonnet-4-6",
                                "content": [{ "type": "text", "text": "Parent turn." }],
                                "usage": { "input_tokens": 1000, "output_tokens": 200 }
                            }
                        }]
                    }
                },
                claude_hook(500, "SubagentStart", json!({
                    "session_id": "00000000-0000-4000-8000-000000006104",
                    "agent_id": "child-a1-first",
                    "subagent_type": "Explore",
                    "cwd": "/workspace/sample",
                    "hook_event_name": "SubagentStart"
                })),
                {
                    "kind": "input",
                    "offset_ms": 800,
                    "channel": {
                        "type": "transcript",
                        "path": "projects/sample/00000000-0000-4000-8000-000000006104/subagents/agent-child-a1-first.jsonl",
                        "rows": [{
                            "type": "assistant",
                            "agentId": "child-a1-first",
                            "isSidechain": true,
                            "timestamp": "2026-10-09T12:00:00.8Z",
                            "cwd": "/workspace/sample",
                            "requestId": "req_child_a1_twofiles_dup",
                            "message": {
                                "id": "msg_child_a1_twofiles_dup",
                                "role": "assistant",
                                "model": "claude-sonnet-4-6",
                                "content": [{ "type": "text", "text": "Child companion 1." }],
                                "usage": { "input_tokens": 500, "output_tokens": 100 }
                            }
                        }]
                    }
                },
                {
                    "kind": "input",
                    "offset_ms": 900,
                    "channel": {
                        "type": "transcript",
                        "path": "projects/sample/00000000-0000-4000-8000-000000006104/subagents/agent-child-a1-second.jsonl",
                        "rows": [{
                            "type": "assistant",
                            "agentId": "child-a1-second",
                            "isSidechain": true,
                            "timestamp": "2026-10-09T12:00:00.8Z",
                            "cwd": "/workspace/sample",
                            "requestId": "req_child_a1_twofiles_dup",
                            "message": {
                                "id": "msg_child_a1_twofiles_dup",
                                "role": "assistant",
                                "model": "claude-sonnet-4-6",
                                "content": [{ "type": "text", "text": "Child companion 2." }],
                                "usage": { "input_tokens": 500, "output_tokens": 100 }
                            }
                        }]
                    }
                },
                claude_hook(1000, "SubagentStop", json!({
                    "session_id": "00000000-0000-4000-8000-000000006104",
                    "agent_id": "child-a1-first",
                    "subagent_type": "Explore",
                    "cwd": "/workspace/sample",
                    "hook_event_name": "SubagentStop"
                })),
                {
                    "kind": "checkpoint",
                    "subagent_turn_dedup": {
                        "raw_tokens": 1800,
                        "raw_usd_micros": 9000,
                        "raw_child_tokens": 600,
                        "raw_child_usd_micros": 3000,
                        "stats_tokens": 1800,
                        "stats_usd_micros": 9000,
                        "stats_child_tokens": 600,
                        "stats_child_usd_micros": 3000,
                        "effort_tokens": 1800,
                        "effort_usd_micros": 9000,
                        "effort_subagent_tokens": 600,
                        "effort_subagent_usd_micros": 3000
                    }
                }
            ]),
        ),
    ];

    let dir = TempDir::new().unwrap();
    for (adapter, version, scenario, _, steps) in &cases {
        write_fixture_sample(dir.path(), adapter, version, scenario, steps.clone());
    }
    let loaded = corpus_from(dir.path()).expect("failing-evidence subagent corpus loads");
    let report = build_report(&loaded).expect("failing-evidence subagent corpus replays");

    for (adapter, version, scenario, elements, _) in &cases {
        let scenario_report = find_adapter(&report, adapter)
            .versions
            .iter()
            .find(|entry| entry.version == *version)
            .unwrap_or_else(|| panic!("missing version {adapter} {version}"))
            .scenarios
            .iter()
            .find(|entry| entry.scenario == *scenario)
            .unwrap_or_else(|| panic!("missing scenario {scenario}"));
        assert!(
            scenario_report.unmet.is_empty(),
            "failing-evidence fixture `{adapter} {version} {scenario}` had unmet checkpoints: {:#?}",
            scenario_report.unmet
        );
        for &element_id in *elements {
            assert_eq!(
                *find_outcome(&report, adapter, version, element_id),
                ElementOutcome::Untested,
                "failing-evidence fixture `{adapter} {version} {scenario}` must leave `{element_id}` untested"
            );
        }
    }
}

#[test]
fn subagent_witness_fixtures_are_deterministic_and_stable_under_clock_shift() {
    let cases = subagent_witness_fixture_cases();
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
                "citation": "synthetic subagent clock-shift test fixture",
                "clock_epoch": format!("{new_date}T12:00:00Z"),
                "workspace": "/workspace/sample",
                "steps": steps,
            });
            fs::write(&path, serde_json::to_string_pretty(&doc).unwrap()).unwrap();
        }
        let loaded = corpus_from(dir.path()).expect("clock-shifted subagent fixture corpus loads");
        build_report(&loaded).expect("clock-shifted subagent fixture corpus replays")
    };

    let baseline = render_for_year(2026);
    assert_eq!(
        render_for_year(2026),
        baseline,
        "repeated subagent replay must be deterministic"
    );
    for year in [2016u16, 2036u16] {
        assert_eq!(
            render_for_year(year),
            baseline,
            "subagent witness fixtures must replay identically when shifted to {year}"
        );
    }
}

#[test]
fn mod_replay_folds_listed_children_without_merging_root_readings() {
    let dir = TempDir::new().unwrap();
    write_fixture_sample(
        dir.path(),
        "claude",
        "2.1.394",
        "native_subagent",
        json!([
            {
                "kind": "input",
                "offset_ms": 0,
                "channel": {
                    "type": "hook",
                    "event": "UserPromptSubmit",
                    "payload": {
                        "session_id": "00000000-0000-4000-8000-000000006024",
                        "cwd": "/workspace/sample",
                        "hook_event_name": "UserPromptSubmit",
                        "prompt": "Check mod replay scope."
                    }
                }
            },
            {
                "kind": "input",
                "offset_ms": 500,
                "channel": {
                    "type": "hook",
                    "event": "SubagentStart",
                    "payload": {
                        "session_id": "00000000-0000-4000-8000-000000006024",
                        "agent_id": "child-mod-scope",
                        "subagent_type": "Explore",
                        "cwd": "/workspace/sample",
                        "hook_event_name": "SubagentStart"
                    }
                }
            },
            {
                "kind": "input",
                "offset_ms": 1000,
                "channel": {
                    "type": "mod",
                    "payload": {
                        "v": "1.2.0",
                        "event": "agent.spawn",
                        "session_id": "00000000-0000-4000-8000-000000006024",
                        "agent_id": "child-mod-scope",
                        "usage": {
                            "context": {
                                "tokens": 80000,
                                "window": 200000,
                                "percent": 40
                            },
                            "cost": {
                                "usd": 1.25
                            }
                        },
                        "agents": [{
                            "id": "child-mod-scope",
                            "type": "Explore",
                            "model": "claude-haiku-4-5",
                            "effort": "medium",
                            "description": "Verify children-only mod replay",
                            "startTime": "2026-10-09T12:00:00.5Z"
                        }]
                    }
                }
            },
            {
                "kind": "checkpoint",
                "sub_agents": [{
                    "id": "child-mod-scope",
                    "provider_native": true,
                    "name": "Explore",
                    "description": "Verify children-only mod replay",
                    "model": "claude-haiku-4-5",
                    "effort": "medium",
                    "status": "running",
                    "phase": "reasoning"
                }]
            },
            {
                "kind": "checkpoint",
                "context_fill_pct": 40,
                "cost_usd_micros": 1250000
            }
        ]),
    );

    let loaded = corpus_from(dir.path()).expect("mod scope fixture loads");
    let replayed = super::replay_sample(&loaded[0].sample).expect("mod scope fixture replays");
    assert_eq!(
        replayed.unmet.len(),
        1,
        "child checkpoint must pass while root-reading checkpoint stays unmet: {:#?}",
        replayed.unmet
    );
    assert_eq!(replayed.unmet[0].checkpoint, 1);
    let projected = &replayed.unmet[0].projected;
    assert_eq!(
        projected.context_fill_pct, None,
        "mod replay must not populate root context_fill_pct: {projected:#?}"
    );
    assert_eq!(
        projected.reported_context_window, None,
        "mod replay must not populate root reported_context_window: {projected:#?}"
    );
    assert_eq!(
        projected.cost_usd_micros, None,
        "mod replay must not populate root cost_usd_micros: {projected:#?}"
    );
}

#[test]
fn lifecycle_clock_normalization_shifts_wall_clock_shell_and_script_stamps() {
    use crate::agents::lifecycle::LifecycleSignal;
    use crate::agents::{
        AgentLifecycleObservation, BackgroundScript, BackgroundScriptReport, BackgroundShell,
        BackgroundShellReport,
    };
    use jiff::Timestamp;

    let wall_before: Timestamp = "2026-12-09T10:00:00Z".parse().unwrap();
    let wall_stamp: Timestamp = "2026-12-09T10:00:00.5Z".parse().unwrap();
    let wall_after: Timestamp = "2026-12-09T10:00:01Z".parse().unwrap();
    let payload_stamp: Timestamp = "2026-10-09T12:00:00.25Z".parse().unwrap();
    let step_time: Timestamp = "2026-10-09T12:00:05Z".parse().unwrap();

    let mut started_obs =
        AgentLifecycleObservation::new(None, LifecycleSignal::TurnStarted { turn_id: None });
    started_obs.background_shells = Some(BackgroundShellReport::Started {
        shell: BackgroundShell {
            id: "s1".to_owned(),
            command: Some("sleep 5".to_owned()),
            description: None,
            started_at: wall_stamp,
        },
    });
    started_obs.background_scripts = Some(BackgroundScriptReport::Started {
        script: BackgroundScript {
            id: "r1".to_owned(),
            description: Some("script".to_owned()),
            started_at: wall_stamp,
            held_by: None,
        },
    });
    normalize_lifecycle_clocks(&mut started_obs, wall_before, wall_after, step_time);
    assert_eq!(
        started_obs.background_shells,
        Some(BackgroundShellReport::Started {
            shell: BackgroundShell {
                id: "s1".to_owned(),
                command: Some("sleep 5".to_owned()),
                description: None,
                started_at: step_time,
            },
        })
    );
    assert_eq!(
        started_obs.background_scripts,
        Some(BackgroundScriptReport::Started {
            script: BackgroundScript {
                id: "r1".to_owned(),
                description: Some("script".to_owned()),
                started_at: step_time,
                held_by: None,
            },
        })
    );

    let mut snapshot_obs =
        AgentLifecycleObservation::new(None, LifecycleSignal::TurnStarted { turn_id: None });
    snapshot_obs.background_shells = Some(BackgroundShellReport::Snapshot {
        shells: vec![
            BackgroundShell {
                id: "wall".to_owned(),
                command: None,
                description: Some("from wall".to_owned()),
                started_at: wall_stamp,
            },
            BackgroundShell {
                id: "payload".to_owned(),
                command: None,
                description: Some("from payload".to_owned()),
                started_at: payload_stamp,
            },
        ],
    });
    normalize_lifecycle_clocks(&mut snapshot_obs, wall_before, wall_after, step_time);
    let Some(BackgroundShellReport::Snapshot { shells }) = snapshot_obs.background_shells else {
        panic!("expected snapshot report");
    };
    assert_eq!(shells[0].started_at, step_time);
    assert_eq!(shells[1].started_at, payload_stamp);
}

#[test]
fn unmet_checkpoint_projected_restores_staged_path_tokens() {
    let dir = TempDir::new().unwrap();
    write_fixture_sample(
        dir.path(),
        "claude",
        "2.1.318",
        "permission_waiting",
        json!([
            {
                "kind": "input",
                "offset_ms": 0,
                "channel": {
                    "type": "hook",
                    "event": "UserPromptSubmit",
                    "payload": {
                        "session_id": "00000000-0000-4000-8000-000000006318",
                        "cwd": "/workspace/sample",
                        "hook_event_name": "UserPromptSubmit",
                        "prompt": "read {{provider_home}}/p"
                    }
                }
            },
            {
                "kind": "input",
                "offset_ms": 200,
                "channel": {
                    "type": "hook",
                    "event": "UserPromptSubmit",
                    "payload": {
                        "session_id": "00000000-0000-4000-8000-000000006318",
                        "cwd": "/workspace/sample",
                        "hook_event_name": "UserPromptSubmit",
                        "prompt": "check {{home}}/.config"
                    }
                }
            },
            {
                "kind": "input",
                "offset_ms": 350,
                "channel": {
                    "type": "hook",
                    "event": "PostToolUse",
                    "payload": {
                        "session_id": "00000000-0000-4000-8000-000000006318",
                        "cwd": "/workspace/sample",
                        "hook_event_name": "PostToolUse",
                        "tool_name": "{{workspace}}/bin/check",
                        "tool_use_id": "toolu_mapkey_ws"
                    }
                }
            },
            {
                "kind": "input",
                "offset_ms": 400,
                "channel": {
                    "type": "hook",
                    "event": "PostToolUse",
                    "payload": {
                        "session_id": "00000000-0000-4000-8000-000000006318",
                        "cwd": "/workspace/sample",
                        "hook_event_name": "PostToolUse",
                        "tool_name": "{{provider_home}}/tool",
                        "tool_use_id": "toolu_mapkey_ph"
                    }
                }
            },
            {
                "kind": "input",
                "offset_ms": 450,
                "channel": {
                    "type": "hook",
                    "event": "PostToolUse",
                    "payload": {
                        "session_id": "00000000-0000-4000-8000-000000006318",
                        "cwd": "/workspace/sample",
                        "hook_event_name": "PostToolUse",
                        "tool_name": "{{home}}/.local/bin/tool",
                        "tool_use_id": "toolu_mapkey_home"
                    }
                }
            },
            {
                "kind": "input",
                "offset_ms": 500,
                "channel": {
                    "type": "hook",
                    "event": "PermissionRequest",
                    "payload": {
                        "session_id": "00000000-0000-4000-8000-000000006318",
                        "cwd": "/workspace/sample",
                        "hook_event_name": "PermissionRequest",
                        "tool_name": "Bash",
                        "tool_input": {
                            "command": "ls {{workspace}}/src"
                        }
                    }
                }
            },
            {
                "kind": "checkpoint",
                "status": "waiting",
                "listed_asks": [{
                    "ordinal": 1,
                    "kind": "permission",
                    "delivery": "blocking",
                    "detail": "Bash: mismatch"
                }]
            }
        ]),
    );
    let loaded = corpus_from(dir.path()).expect("fixture loads");
    let replayed = super::replay_sample(&loaded[0].sample).expect("fixture replays");
    assert_eq!(replayed.unmet.len(), 1);
    let projected = &replayed.unmet[0].projected;
    assert_eq!(
        projected.first_prompt.as_deref(),
        Some("read {{provider_home}}/p")
    );
    assert_eq!(projected.prompt.as_deref(), Some("check {{home}}/.config"));
    let listed = projected
        .listed_asks
        .as_ref()
        .expect("listed asks projected");
    assert_eq!(
        listed[0].detail.as_deref(),
        Some("Bash: ls {{workspace}}/src")
    );
    let calls = projected.tool_calls.as_ref().expect("tool_calls projected");
    assert_eq!(calls.get("{{workspace}}/bin/check"), Some(&1));
    assert_eq!(calls.get("{{provider_home}}/tool"), Some(&1));
    assert_eq!(calls.get("{{home}}/.local/bin/tool"), Some(&1));
}

#[test]
fn deepseek_0_20_2_subagent_end_aborted_proves_interrupted_child_stops() {
    let dir = TempDir::new().unwrap();
    write_fixture_sample(
        dir.path(),
        "deepseek",
        "0.20.2",
        "interrupted_subagent",
        json!([
            {
                "kind": "input",
                "offset_ms": 0,
                "channel": {
                    "type": "hook",
                    "event": "turn_start",
                    "payload": {
                        "agent_version": "0.2.2-rc.5",
                        "session_id": "ds-parent-0202-pos",
                        "cwd": "/workspace/sample",
                        "turn": 1,
                        "prompt": "Spawn DeepSeek child then abort it from subagent detail."
                    }
                }
            },
            {
                "kind": "input",
                "offset_ms": 500,
                "channel": {
                    "type": "hook",
                    "event": "subagent_start",
                    "payload": {
                        "agent_version": "0.2.2-rc.5",
                        "session_id": "ds-parent-0202-pos",
                        "parent_session_id": "ds-parent-0202-pos",
                        "child_id": "ds-child-0202-pos",
                        "cwd": "/workspace/sample"
                    }
                }
            },
            {
                "kind": "checkpoint",
                "status": "running",
                "interrupted_native_children": [],
                "sub_agents": [{
                    "id": "ds-child-0202-pos",
                    "provider_native": true,
                    "name": "subagent ds",
                    "status": "running",
                    "phase": "reasoning"
                }]
            },
            {
                "kind": "input",
                "offset_ms": 1000,
                "channel": {
                    "type": "hook",
                    "event": "subagent_end",
                    "payload": {
                        "agent_version": "0.2.2-rc.5",
                        "session_id": "ds-parent-0202-pos",
                        "parent_session_id": "ds-parent-0202-pos",
                        "child_id": "ds-child-0202-pos",
                        "stop_reason": "aborted",
                        "cwd": "/workspace/sample"
                    }
                }
            },
            {
                "kind": "checkpoint",
                "status": "running",
                "interrupted_native_children": ["ds-child-0202-pos"],
                "sub_agents": [{
                    "id": "ds-child-0202-pos",
                    "provider_native": true,
                    "name": "subagent ds",
                    "status": "success",
                    "phase": "idle"
                }]
            }
        ]),
    );

    let negative_cases = [
        (
            "0.20.2-completed",
            json!({
                "agent_version": "0.2.2-rc.5",
                "session_id": "ds-parent-0202-neg-completed",
                "parent_session_id": "ds-parent-0202-neg-completed",
                "child_id": "ds-child-0202-neg-completed",
                "stop_reason": "completed",
                "cwd": "/workspace/sample"
            }),
            "ds-parent-0202-neg-completed",
            "ds-child-0202-neg-completed",
            "success",
        ),
        (
            "0.20.2-error",
            json!({
                "agent_version": "0.2.2-rc.5",
                "session_id": "ds-parent-0202-neg-error",
                "parent_session_id": "ds-parent-0202-neg-error",
                "child_id": "ds-child-0202-neg-error",
                "stop_reason": "error",
                "cwd": "/workspace/sample"
            }),
            "ds-parent-0202-neg-error",
            "ds-child-0202-neg-error",
            "failed",
        ),
        (
            "0.20.2-missing-reason",
            json!({
                "agent_version": "0.2.2-rc.5",
                "session_id": "ds-parent-0202-neg-missing",
                "parent_session_id": "ds-parent-0202-neg-missing",
                "child_id": "ds-child-0202-neg-missing",
                "cwd": "/workspace/sample"
            }),
            "ds-parent-0202-neg-missing",
            "ds-child-0202-neg-missing",
            "success",
        ),
    ];

    for (version, stop_payload, parent_id, child_id, expected_status) in &negative_cases {
        write_fixture_sample(
            dir.path(),
            "deepseek",
            version,
            "interrupted_subagent",
            json!([
                {
                    "kind": "input",
                    "offset_ms": 0,
                    "channel": {
                        "type": "hook",
                        "event": "turn_start",
                        "payload": {
                            "agent_version": "0.2.2-rc.5",
                            "session_id": parent_id,
                            "cwd": "/workspace/sample",
                            "turn": 1,
                            "prompt": "Spawn DeepSeek child without an aborted subagent_end."
                        }
                    }
                },
                {
                    "kind": "input",
                    "offset_ms": 500,
                    "channel": {
                        "type": "hook",
                        "event": "subagent_start",
                        "payload": {
                            "agent_version": "0.2.2-rc.5",
                            "session_id": parent_id,
                            "parent_session_id": parent_id,
                            "child_id": child_id,
                            "cwd": "/workspace/sample"
                        }
                    }
                },
                {
                    "kind": "input",
                    "offset_ms": 1000,
                    "channel": {
                        "type": "hook",
                        "event": "subagent_end",
                        "payload": stop_payload
                    }
                },
                {
                    "kind": "checkpoint",
                    "status": "running",
                    "interrupted_native_children": [],
                    "sub_agents": [{
                        "id": child_id,
                        "provider_native": true,
                        "name": "subagent ds",
                        "status": expected_status
                    }]
                }
            ]),
        );
    }

    let loaded = corpus_from(dir.path()).expect("deepseek 0.20.2 child-abort corpus loads");
    let report = build_report(&loaded).expect("deepseek 0.20.2 child-abort corpus replays");

    let pos_scenario = find_adapter(&report, "deepseek")
        .versions
        .iter()
        .find(|entry| entry.version == "0.20.2")
        .expect("missing deepseek 0.20.2")
        .scenarios
        .iter()
        .find(|entry| entry.scenario == "interrupted_subagent")
        .expect("missing interrupted_subagent");
    assert!(
        pos_scenario.unmet.is_empty(),
        "deepseek 0.20.2 subagent_end aborted had unmet checkpoints: {:#?}",
        pos_scenario.unmet
    );
    assert_eq!(
        *find_outcome(
            &report,
            "deepseek",
            "0.20.2",
            "subagents.interrupted_child_stops"
        ),
        ElementOutcome::Observed {
            scenario: "interrupted_subagent",
            provenance: crate::agents::samples::Provenance::Synthetic,
        }
    );

    for (version, ..) in &negative_cases {
        let neg_scenario = find_adapter(&report, "deepseek")
            .versions
            .iter()
            .find(|entry| entry.version == *version)
            .unwrap_or_else(|| panic!("missing deepseek {version}"))
            .scenarios
            .iter()
            .find(|entry| entry.scenario == "interrupted_subagent")
            .expect("missing interrupted_subagent");
        assert!(
            neg_scenario.unmet.is_empty(),
            "deepseek {version} negative fixture had unmet checkpoints: {:#?}",
            neg_scenario.unmet
        );
        assert_eq!(
            *find_outcome(
                &report,
                "deepseek",
                version,
                "subagents.interrupted_child_stops"
            ),
            ElementOutcome::Untested,
            "deepseek {version} must leave subagents.interrupted_child_stops untested"
        );
    }
}

#[test]
fn pi_1_9_1_only_an_aborted_child_stop_proves_interrupted_child_stops() {
    let dir = TempDir::new().unwrap();
    let cases = [
        ("1.9.1-aborted", "aborted", "success", true),
        ("1.9.1-stop", "stop", "success", false),
        ("1.9.1-error", "error", "failed", false),
    ];
    for (version, stop_reason, status, interrupted) in cases {
        let hook = |offset_ms: u64, event: &str, mut payload: Value| {
            payload["hook_event_name"] = json!(event);
            payload["session_id"] = json!("pi-parent");
            payload["cwd"] = json!("/workspace/sample");
            json!({
                "kind": "input",
                "offset_ms": offset_ms,
                "channel": { "type": "hook", "event": event, "payload": payload }
            })
        };
        let child = json!({
            "subagent_id": "pi-child",
            "subagent_label": "scout#12345678",
            "subagent_source": "pi-session"
        });
        let mut stopped = child.clone();
        stopped["errored"] = json!(stop_reason != "stop");
        stopped["stop_reason"] = json!(stop_reason);
        write_fixture_sample(
            dir.path(),
            "pi",
            version,
            "interrupted_subagent",
            json!([
                hook(0, "session_start", json!({ "reason": "startup" })),
                hook(100, "before_agent_start", json!({ "prompt": "Delegate to a scout." })),
                hook(200, "subagent_started", child),
                hook(600, "subagent_stopped", stopped),
                {
                    "kind": "checkpoint",
                    "status": "running",
                    "interrupted_native_children": if interrupted { vec!["pi-child"] } else { vec![] },
                    "sub_agents": [{
                        "id": "pi-child",
                        "provider_native": true,
                        "name": "scout#12345678",
                        "status": status
                    }]
                }
            ]),
        );
    }

    let loaded = corpus_from(dir.path()).expect("pi child-stop corpus loads");
    let report = build_report(&loaded).expect("pi child-stop corpus replays");
    for (version, .., interrupted) in cases {
        let scenario = &find_adapter(&report, "pi")
            .versions
            .iter()
            .find(|entry| entry.version == version)
            .unwrap_or_else(|| panic!("missing pi {version}"))
            .scenarios[0];
        assert!(
            scenario.unmet.is_empty(),
            "pi {version} had unmet checkpoints: {:#?}",
            scenario.unmet
        );
        let expected = if interrupted {
            ElementOutcome::Observed {
                scenario: "interrupted_subagent",
                provenance: crate::agents::samples::Provenance::Synthetic,
            }
        } else {
            ElementOutcome::Untested
        };
        assert_eq!(
            *find_outcome(&report, "pi", version, "subagents.interrupted_child_stops"),
            expected,
            "pi {version}"
        );
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum ExpectedOccupancy {
    None,
    Tokens(u64),
    Percent(u8),
}

impl ExpectedOccupancy {
    const fn is_zero(self) -> bool {
        match self {
            Self::None => false,
            Self::Tokens(tokens) => tokens == 0,
            Self::Percent(pct) => pct == 0,
        }
    }
}

#[derive(Clone, Copy, Debug)]
struct ExpectedCallSplit {
    fresh_input: u64,
    cache_write: u64,
    cache_read: u64,
    output: u64,
}

impl ExpectedCallSplit {
    const fn input_tokens(self) -> u64 {
        self.fresh_input + self.cache_write + self.cache_read
    }
}

#[derive(Clone, Copy, Debug)]
enum ContextReadingSource {
    Sample {
        path: &'static str,
        checkpoint: usize,
    },
    Fixture {
        workspace: Option<&'static str>,
        clock_epoch: Option<&'static str>,
        files: &'static [(&'static str, &'static str)],
        hooks: &'static [(&'static str, &'static str)],
        statusline: Option<&'static str>,
    },
}

#[derive(Clone, Copy, Debug)]
struct ContextReadingCase {
    name: &'static str,
    kind: &'static str,
    channel: ReadingChannel,
    expected_shape: ChannelReadingShape,
    source: ContextReadingSource,
    expected_occupancy: ExpectedOccupancy,
    expected_split: Option<ExpectedCallSplit>,
}

const CONTEXT_READING_CONFORMANCE_CASES: &[ContextReadingCase] = &[
    ContextReadingCase {
        name: "antigravity 1.5.25 statusline @4334",
        kind: "antigravity",
        channel: ReadingChannel::Push,
        expected_shape: ChannelReadingShape::ProviderAndCall {
            occupancy_only_measure: OccupancyMeasure::ProviderFigure,
        },
        source: ContextReadingSource::Sample {
            path: "antigravity/1.5.25/context_fill.json",
            checkpoint: 1,
        },
        expected_occupancy: ExpectedOccupancy::Tokens(14_383),
        expected_split: Some(ExpectedCallSplit {
            fresh_input: 2_052,
            cache_write: 0,
            cache_read: 8_075,
            output: 14,
        }),
    },
    ContextReadingCase {
        name: "antigravity 1.5.29 statusline @19414",
        kind: "antigravity",
        channel: ReadingChannel::Push,
        expected_shape: ChannelReadingShape::ProviderAndCall {
            occupancy_only_measure: OccupancyMeasure::ProviderFigure,
        },
        source: ContextReadingSource::Sample {
            path: "antigravity/1.5.29/context_fill.json",
            checkpoint: 3,
        },
        expected_occupancy: ExpectedOccupancy::Tokens(16_196),
        expected_split: Some(ExpectedCallSplit {
            fresh_input: 2_137,
            cache_write: 0,
            cache_read: 9_400,
            output: 9,
        }),
    },
    ContextReadingCase {
        name: "copilot statusline-modern fixture",
        kind: "copilot",
        channel: ReadingChannel::Push,
        expected_shape: ChannelReadingShape::ProviderAndCall {
            occupancy_only_measure: OccupancyMeasure::ProviderFigure,
        },
        source: ContextReadingSource::Fixture {
            workspace: None,
            clock_epoch: None,
            files: &[],
            hooks: &[(
                "sessionStart",
                r#"{"sessionId":"session-statusline-1","source":"startup"}"#,
            )],
            statusline: Some(include_str!(
                "../adapters/copilot/tests/fixtures/statusline-modern.json"
            )),
        },
        expected_occupancy: ExpectedOccupancy::Tokens(48_600),
        expected_split: Some(ExpectedCallSplit {
            fresh_input: 6_000,
            cache_write: 2_000,
            cache_read: 40_000,
            output: 900,
        }),
    },
    ContextReadingCase {
        name: "copilot otel fallback fixture",
        kind: "copilot",
        channel: ReadingChannel::Local,
        expected_shape: ChannelReadingShape::Call,
        source: ContextReadingSource::Fixture {
            workspace: None,
            clock_epoch: None,
            files: &[(
                "otel/otel.jsonl",
                include_str!("../adapters/copilot/tests/fixtures/otel.jsonl"),
            )],
            hooks: &[(
                "sessionStart",
                r#"{"sessionId":"session-fixture","source":"startup"}"#,
            )],
            statusline: None,
        },
        expected_occupancy: ExpectedOccupancy::Tokens(12_260),
        expected_split: Some(ExpectedCallSplit {
            fresh_input: 10_596,
            cache_write: 0,
            cache_read: 1_664,
            output: 140,
        }),
    },
    ContextReadingCase {
        name: "claude 2.1.345 statusline @13031",
        kind: "claude",
        channel: ReadingChannel::Push,
        expected_shape: ChannelReadingShape::Call,
        source: ContextReadingSource::Sample {
            path: "claude/2.1.345/context_fill.json",
            checkpoint: 1,
        },
        expected_occupancy: ExpectedOccupancy::Tokens(31_705),
        expected_split: Some(ExpectedCallSplit {
            fresh_input: 2,
            cache_write: 9_190,
            cache_read: 22_513,
            output: 105,
        }),
    },
    ContextReadingCase {
        name: "codex 0.177.1 rollout refresh",
        kind: "codex",
        channel: ReadingChannel::Local,
        expected_shape: ChannelReadingShape::Call,
        source: ContextReadingSource::Sample {
            path: "codex/0.177.1/context_fill.json",
            checkpoint: 1,
        },
        expected_occupancy: ExpectedOccupancy::Tokens(45_000),
        expected_split: Some(ExpectedCallSplit {
            fresh_input: 23_000,
            cache_write: 4_000,
            cache_read: 18_000,
            output: 2_500,
        }),
    },
    ContextReadingCase {
        name: "deepseek 0.20.2 session refresh",
        kind: "deepseek",
        channel: ReadingChannel::Local,
        expected_shape: ChannelReadingShape::Call,
        source: ContextReadingSource::Sample {
            path: "deepseek/0.20.2/context_fill.json",
            checkpoint: 1,
        },
        expected_occupancy: ExpectedOccupancy::Tokens(17_399),
        expected_split: Some(ExpectedCallSplit {
            fresh_input: 247,
            cache_write: 0,
            cache_read: 17_152,
            output: 5,
        }),
    },
    ContextReadingCase {
        name: "grok 2.0.15 statusline @14451",
        kind: "grok",
        channel: ReadingChannel::Push,
        expected_shape: ChannelReadingShape::OccupancyOnly(OccupancyMeasure::ProviderFigure),
        source: ContextReadingSource::Sample {
            path: "grok/2.0.15/context_fill.json",
            checkpoint: 1,
        },
        expected_occupancy: ExpectedOccupancy::Tokens(15_448),
        expected_split: None,
    },
    ContextReadingCase {
        name: "kiro stock_ping local session fixture",
        kind: "kiro",
        channel: ReadingChannel::Local,
        expected_shape: ChannelReadingShape::OccupancyOnly(OccupancyMeasure::ProviderFigure),
        source: ContextReadingSource::Fixture {
            workspace: Some("/workspace/project"),
            clock_epoch: Some("2025-01-01T00:00:00Z"),
            files: &[
                (
                    "sessions/e3af8a7251583e76/sess_11111111-1111-4111-8111-111111111111/session.json",
                    include_str!("../adapters/kiro/tests/fixtures/stock_ping/session.json"),
                ),
                (
                    "sessions/e3af8a7251583e76/sess_11111111-1111-4111-8111-111111111111/messages.jsonl",
                    include_str!("../adapters/kiro/tests/fixtures/stock_ping/messages.jsonl"),
                ),
            ],
            hooks: &[(
                "SessionStart",
                r#"{"session_id":"sess_11111111-1111-4111-8111-111111111111","hook_event_name":"SessionStart"}"#,
            )],
            statusline: None,
        },
        expected_occupancy: ExpectedOccupancy::Percent(12),
        expected_split: None,
    },
    ContextReadingCase {
        name: "opencode 2.5.1 tool_after @6639",
        kind: "opencode",
        channel: ReadingChannel::Lifecycle,
        expected_shape: ChannelReadingShape::Call,
        source: ContextReadingSource::Sample {
            path: "opencode/2.5.1/context_fill.json",
            checkpoint: 0,
        },
        expected_occupancy: ExpectedOccupancy::Tokens(4_994),
        expected_split: Some(ExpectedCallSplit {
            fresh_input: 130,
            cache_write: 0,
            cache_read: 4_864,
            output: 11,
        }),
    },
    ContextReadingCase {
        name: "pi 1.9.1 resume_session bare total_tokens does not become a measured call",
        kind: "pi",
        channel: ReadingChannel::Lifecycle,
        expected_shape: ChannelReadingShape::Call,
        source: ContextReadingSource::Sample {
            path: "pi/1.9.1/resume_session.json",
            checkpoint: 1,
        },
        expected_occupancy: ExpectedOccupancy::None,
        expected_split: None,
    },
    ContextReadingCase {
        name: "qwen rewound-session stop fixture",
        kind: "qwen",
        channel: ReadingChannel::Lifecycle,
        expected_shape: ChannelReadingShape::Call,
        source: ContextReadingSource::Fixture {
            workspace: None,
            clock_epoch: None,
            files: &[(
                "rewound-session.jsonl",
                include_str!("../adapters/qwen/tests/fixtures/rewound-session.jsonl"),
            )],
            hooks: &[
                (
                    "SessionStart",
                    r#"{"hook_event_name":"SessionStart","session_id":"sess-rewind","source":"startup"}"#,
                ),
                (
                    "Stop",
                    r#"{"hook_event_name":"Stop","session_id":"sess-rewind","transcript_path":"{{provider_home}}/rewound-session.jsonl","input_tokens":450}"#,
                ),
            ],
            statusline: None,
        },
        expected_occupancy: ExpectedOccupancy::Tokens(450),
        expected_split: Some(ExpectedCallSplit {
            fresh_input: 400,
            cache_write: 0,
            cache_read: 50,
            output: 105,
        }),
    },
    ContextReadingCase {
        name: "qwen statusline occupancy fixture",
        kind: "qwen",
        channel: ReadingChannel::Push,
        expected_shape: ChannelReadingShape::OccupancyOnly(OccupancyMeasure::CallInput),
        source: ContextReadingSource::Fixture {
            workspace: None,
            clock_epoch: None,
            files: &[],
            hooks: &[(
                "SessionStart",
                r#"{"hook_event_name":"SessionStart","session_id":"sess-statusline","source":"startup"}"#,
            )],
            statusline: Some(
                r#"{"session_id":"sess-statusline","context_window":{"context_window_size":200000,"current_usage":450,"used_percentage":0.225}}"#,
            ),
        },
        expected_occupancy: ExpectedOccupancy::Tokens(450),
        expected_split: None,
    },
];

fn replay_context_reading_case(case: &ContextReadingCase) -> super::collector::CheckpointProjected {
    use crate::agents::samples::{
        ChannelInput, FileRoot, InputStep, Provenance, Sample, corpus_dir, load_sample,
    };

    match case.source {
        ContextReadingSource::Sample { path, checkpoint } => {
            let full_path = corpus_dir().join(path);
            let sample = load_sample(&full_path)
                .unwrap_or_else(|err| panic!("{}: loading sample `{path}`: {err}", case.name));
            assert_eq!(sample.adapter, case.kind, "{}", case.name);
            let replayed = super::collector::replay_sample_with_prices_json(&sample, None)
                .unwrap_or_else(|err| panic!("{}: replaying sample `{path}`: {err}", case.name));
            assert!(
                replayed.unmet.is_empty(),
                "{}: sample `{path}` had unmet checkpoints: {:#?}",
                case.name,
                replayed.unmet
            );
            replayed
                .checkpoints
                .into_iter()
                .nth(checkpoint)
                .unwrap_or_else(|| {
                    panic!(
                        "{}: sample `{path}` has no checkpoint {checkpoint}",
                        case.name
                    )
                })
        }
        ContextReadingSource::Fixture {
            workspace,
            clock_epoch,
            files,
            hooks,
            statusline,
        } => {
            let mut steps = Vec::new();
            for (path, body) in files {
                steps.push(Step::Input(InputStep {
                    offset_ms: 0,
                    channel: ChannelInput::File {
                        root: FileRoot::ProviderHome,
                        path: (*path).to_owned(),
                        content: (*body).to_owned(),
                    },
                }));
            }
            for (index, (event, payload)) in hooks.iter().enumerate() {
                let payload = serde_json::from_str(payload).unwrap_or_else(|err| {
                    panic!("{}: parsing hook `{event}` payload: {err}", case.name)
                });
                steps.push(Step::Input(InputStep {
                    offset_ms: (index as u32 + 1) * 1_000,
                    channel: ChannelInput::Hook {
                        event: (*event).to_owned(),
                        payload,
                    },
                }));
            }
            if let Some(payload) = statusline {
                let payload = serde_json::from_str(payload).unwrap_or_else(|err| {
                    panic!("{}: parsing statusline payload: {err}", case.name)
                });
                steps.push(Step::Input(InputStep {
                    offset_ms: (hooks.len() as u32 + 1) * 1_000,
                    channel: ChannelInput::Statusline { payload },
                }));
            }
            steps.push(Step::Checkpoint(Box::default()));
            let sample = Sample {
                adapter: case.kind.to_owned(),
                version: "0.0.0".to_owned(),
                scenario: "context_fill".to_owned(),
                provenance: Provenance::Synthetic,
                citation: "conformance fixture".to_owned(),
                clock_epoch: clock_epoch
                    .unwrap_or("2026-06-02T10:05:00Z")
                    .parse()
                    .expect("fixture clock epoch is valid RFC 3339"),
                workspace: workspace.unwrap_or("/workspace/sample").to_owned(),
                permission_mode: None,
                trim_stamp: None,
                steps,
            };
            let replayed = super::collector::replay_sample_with_prices_json(&sample, None)
                .unwrap_or_else(|err| panic!("{}: replaying fixture: {err}", case.name));
            replayed
                .checkpoints
                .into_iter()
                .next()
                .unwrap_or_else(|| panic!("{}: fixture produced no checkpoint", case.name))
        }
    }
}

fn check_context_reading_projection(
    case: &ContextReadingCase,
    declared: ChannelReadingShape,
    projected: &super::collector::CheckpointProjected,
) -> Result<(), String> {
    if case.expected_occupancy.is_zero() {
        return Err(format!(
            "{}: conformance cases require nonzero occupancy",
            case.name
        ));
    }
    if declared != case.expected_shape {
        return Err(format!(
            "{}: adapter `{}` declares {declared:?} on {:?}, case expects {:?}",
            case.name, case.kind, case.channel, case.expected_shape
        ));
    }
    if matches!(declared, ChannelReadingShape::None) {
        return Err(format!(
            "{}: declared shape None on {:?} cannot produce a conformance reading",
            case.name, case.channel
        ));
    }
    if !projected.card_present {
        return Err(format!("{}: replay produced no agent card", case.name));
    }
    if projected.compacted_unmeasured != Some(false) {
        return Err(format!(
            "{}: expected unretired card (compacted_unmeasured = Some(false)), got {:?}",
            case.name, projected.compacted_unmeasured
        ));
    }
    let actual_split = (
        projected.latest_fresh_input_tokens,
        projected.latest_cache_write_tokens,
        projected.latest_cache_read_tokens,
        projected.latest_output_tokens,
    );
    if case.expected_occupancy == ExpectedOccupancy::None {
        if case.expected_split.is_some() {
            return Err(format!(
                "{}: ExpectedOccupancy::None must not declare an expected call split",
                case.name
            ));
        }
        if projected.context_fill_is_measured.is_some()
            || projected.reading_shape.is_some()
            || projected.context_fill_tokens.is_some()
            || projected.context_fill_pct.is_some()
            || actual_split != (None, None, None, None)
        {
            return Err(format!(
                "{}: expected no context reading, got shape={:?} measured={:?} tokens={:?} pct={:?} split={actual_split:?}",
                case.name,
                projected.reading_shape,
                projected.context_fill_is_measured,
                projected.context_fill_tokens,
                projected.context_fill_pct,
            ));
        }
        return Ok(());
    }
    if projected.context_fill_is_measured != Some(true) {
        return Err(format!(
            "{}: expected measured ContextFill, got {:?}",
            case.name, projected.context_fill_is_measured
        ));
    }
    let shape_matches = matches!(
        (declared, projected.reading_shape),
        (ChannelReadingShape::Call, Some(ReadingShapeMarker::Call))
            | (
                ChannelReadingShape::ProviderAndCall { .. },
                Some(ReadingShapeMarker::ProviderAndCall),
            )
            | (
                ChannelReadingShape::OccupancyOnly(OccupancyMeasure::CallInput),
                Some(ReadingShapeMarker::OccupancyCallInput),
            )
            | (
                ChannelReadingShape::OccupancyOnly(OccupancyMeasure::ProviderFigure),
                Some(ReadingShapeMarker::OccupancyProviderFigure),
            )
            | (
                ChannelReadingShape::PluginWire,
                Some(
                    ReadingShapeMarker::Call
                        | ReadingShapeMarker::ProviderAndCall
                        | ReadingShapeMarker::OccupancyCallInput
                        | ReadingShapeMarker::OccupancyProviderFigure
                ),
            )
    );
    if !shape_matches {
        return Err(format!(
            "{}: declared {declared:?} on {:?} disagrees with replayed reading shape {:?}",
            case.name, case.channel, projected.reading_shape
        ));
    }
    match case.expected_occupancy {
        ExpectedOccupancy::None => unreachable!("handled above"),
        ExpectedOccupancy::Tokens(tokens) => {
            if projected.context_fill_tokens != Some(tokens) {
                return Err(format!(
                    "{}: occupancy headline mismatch: got {:?}, expected {tokens}",
                    case.name, projected.context_fill_tokens
                ));
            }
        }
        ExpectedOccupancy::Percent(pct) => {
            if projected.context_fill_tokens.is_some() || projected.context_fill_pct != Some(pct) {
                return Err(format!(
                    "{}: percent occupancy headline mismatch: got tokens={:?} pct={:?}, expected pct={pct}",
                    case.name, projected.context_fill_tokens, projected.context_fill_pct
                ));
            }
        }
    }
    match declared {
        ChannelReadingShape::OccupancyOnly(_) => {
            if case.expected_split.is_some() {
                return Err(format!(
                    "{}: OccupancyOnly shape must not declare an expected call split",
                    case.name
                ));
            }
            if actual_split != (None, None, None, None) {
                return Err(format!(
                    "{}: OccupancyOnly shape unexpectedly emitted call split {actual_split:?}",
                    case.name
                ));
            }
        }
        ChannelReadingShape::Call
        | ChannelReadingShape::ProviderAndCall { .. }
        | ChannelReadingShape::PluginWire => {
            let Some(split) = case.expected_split else {
                return Err(format!(
                    "{}: paired shape {declared:?} requires an expected call split",
                    case.name
                ));
            };
            if split.input_tokens() == 0 {
                return Err(format!(
                    "{}: conformance cases require nonzero call input split",
                    case.name
                ));
            }
            if matches!(declared, ChannelReadingShape::Call)
                && case.expected_occupancy != ExpectedOccupancy::Tokens(split.input_tokens())
            {
                return Err(format!(
                    "{}: Call shape requires occupancy {:?} to equal call input sum {}",
                    case.name,
                    case.expected_occupancy,
                    split.input_tokens()
                ));
            }
            let expected_split = (
                Some(split.fresh_input),
                Some(split.cache_write),
                Some(split.cache_read),
                Some(split.output),
            );
            if actual_split != expected_split {
                return Err(format!(
                    "{}: call split mismatch: got {actual_split:?}, expected {expected_split:?}",
                    case.name
                ));
            }
        }
        ChannelReadingShape::None => unreachable!("checked above"),
    }
    Ok(())
}

#[test]
fn context_reading_conformance_replays_occupancy_and_call_split() {
    let mut failures = Vec::new();
    for case in CONTEXT_READING_CONFORMANCE_CASES {
        let adapter = definition_by_kind(case.kind).unwrap_or_else(|err| {
            panic!(
                "{}: unknown built-in adapter `{}`: {err}",
                case.name, case.kind
            )
        });
        let declared = adapter
            .spec()
            .capabilities
            .context_reading
            .for_channel(case.channel);
        let projected = replay_context_reading_case(case);
        if let Err(err) = check_context_reading_projection(case, declared, &projected) {
            failures.push(err);
        }
    }
    assert!(failures.is_empty(), "{}", failures.join("\n"));
}

#[test]
fn context_reading_conformance_opencode_manual_compact_retires_stale_call() {
    use crate::agents::samples::{corpus_dir, load_sample};

    let sample = load_sample(&corpus_dir().join("opencode/2.5.1/manual_compact.json"))
        .expect("loading opencode manual_compact sample");
    let replayed = super::collector::replay_sample_with_prices_json(&sample, None)
        .expect("replaying opencode manual_compact sample");
    assert!(
        replayed.unmet.is_empty(),
        "opencode manual_compact had unmet checkpoints: {:#?}",
        replayed.unmet
    );

    let pre = &replayed.checkpoints[0];
    assert_eq!(pre.compacting, Some(true));
    assert_eq!(pre.context_fill_tokens, Some(5_004));
    assert_eq!(
        (
            pre.latest_fresh_input_tokens,
            pre.latest_cache_write_tokens,
            pre.latest_cache_read_tokens,
            pre.latest_output_tokens,
        ),
        (Some(140), Some(0), Some(4_864), Some(36))
    );

    let post = &replayed.checkpoints[1];
    assert_eq!(post.compacting, Some(false));
    assert_eq!(post.compaction_count, Some(1));
    assert_eq!(post.compacted_unmeasured, Some(true));
    assert_eq!(post.context_fill_tokens, None);
    assert_eq!(post.context_fill_is_measured, None);
    assert_eq!(post.reading_shape, None);
    assert_eq!(
        (
            post.latest_fresh_input_tokens,
            post.latest_cache_write_tokens,
            post.latest_cache_read_tokens,
            post.latest_output_tokens,
        ),
        (None, None, None, None)
    );
}

#[test]
fn context_reading_conformance_rejects_declaration_and_replay_mismatch() {
    use crate::agents::context::reading::{ChannelReadingShape, OccupancyMeasure};

    let agy = &CONTEXT_READING_CONFORMANCE_CASES[0];
    assert_eq!(agy.kind, "antigravity");
    let agy_projected = replay_context_reading_case(agy);

    let err = check_context_reading_projection(agy, ChannelReadingShape::Call, &agy_projected)
        .expect_err("declaring Call on a ProviderAndCall case must fail");
    assert!(
        err.contains("declares") && err.contains("ProviderAndCall"),
        "unexpected mismatch error: {err}"
    );

    let agy_as_call = ContextReadingCase {
        expected_shape: ChannelReadingShape::Call,
        ..*agy
    };
    let err =
        check_context_reading_projection(&agy_as_call, ChannelReadingShape::Call, &agy_projected)
            .expect_err("replaying ProviderAndCall against a Call declaration must fail");
    assert!(
        err.contains("replayed") && err.contains("ProviderAndCall"),
        "unexpected replay-shape error: {err}"
    );

    let claude = CONTEXT_READING_CONFORMANCE_CASES
        .iter()
        .find(|case| case.kind == "claude")
        .expect("claude case present");
    let claude_projected = replay_context_reading_case(claude);
    let claude_as_provider = ContextReadingCase {
        expected_shape: ChannelReadingShape::ProviderAndCall {
            occupancy_only_measure: OccupancyMeasure::ProviderFigure,
        },
        ..*claude
    };
    let err = check_context_reading_projection(
        &claude_as_provider,
        claude_as_provider.expected_shape,
        &claude_projected,
    )
    .expect_err("replaying Call against a ProviderAndCall declaration must fail");
    assert!(
        err.contains("replayed") && err.contains("Call"),
        "unexpected replay-shape error: {err}"
    );

    let occ_only = ChannelReadingShape::OccupancyOnly(OccupancyMeasure::ProviderFigure);
    let agy_as_occ_only = ContextReadingCase {
        expected_shape: occ_only,
        ..*agy
    };
    let err = check_context_reading_projection(&agy_as_occ_only, occ_only, &agy_projected)
        .expect_err("OccupancyOnly declaration cannot match ProviderAndCall replay");
    assert!(
        err.contains("replayed") && err.contains("ProviderAndCall"),
        "unexpected occupancy-only error: {err}"
    );

    let grok = CONTEXT_READING_CONFORMANCE_CASES
        .iter()
        .find(|case| case.kind == "grok")
        .expect("grok case present");
    let grok_projected = replay_context_reading_case(grok);
    let grok_wrong_measure = ChannelReadingShape::OccupancyOnly(OccupancyMeasure::CallInput);
    let grok_as_call_input = ContextReadingCase {
        expected_shape: grok_wrong_measure,
        ..*grok
    };
    let err =
        check_context_reading_projection(&grok_as_call_input, grok_wrong_measure, &grok_projected)
            .expect_err("OccupancyOnly(CallInput) must reject OccupancyProviderFigure replay");
    assert!(
        err.contains("replayed") && err.contains("OccupancyProviderFigure"),
        "unexpected measure-mismatch error: {err}"
    );

    let grok_with_split = ContextReadingCase {
        expected_split: agy.expected_split,
        ..*grok
    };
    let err =
        check_context_reading_projection(&grok_with_split, grok.expected_shape, &grok_projected)
            .expect_err("OccupancyOnly case declaring an expected call split must fail");
    assert!(
        err.contains("OccupancyOnly") && err.contains("call split"),
        "unexpected occupancy-only split error: {err}"
    );
}

#[test]
fn replay_trace_is_deterministic_across_checked_in_corpus() {
    let entries = corpus().expect("checked-in sample corpus loads");
    assert!(!entries.is_empty());
    for entry in &entries {
        let first = super::collector::trace_sample(&entry.sample)
            .unwrap_or_else(|err| panic!("first trace failed for {}: {err}", entry.path.display()));
        let second = super::collector::trace_sample(&entry.sample).unwrap_or_else(|err| {
            panic!("second trace failed for {}: {err}", entry.path.display())
        });
        assert_eq!(
            first,
            second,
            "trace must be deterministic for {}",
            entry.path.display()
        );
    }
}

#[test]
fn replay_trace_captures_decoded_inputs_sidebar_rows_and_witnesses() {
    let base = json!({
        "adapter": "claude",
        "version": "2.1.345",
        "scenario": "turn_starts",
        "provenance": "synthetic",
        "citation": "synthetic replay trace sensitivity test",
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
                        "session_id": "00000000-0000-4000-8000-000000009001",
                        "cwd": "/workspace/sample",
                        "hook_event_name": "UserPromptSubmit",
                        "prompt": "Explain the parser"
                    }
                }
            },
            {
                "kind": "checkpoint",
                "status": "running"
            }
        ]
    });
    let sample = parse_sample(&base.to_string()).expect("base sample parses");
    let trace = super::collector::trace_sample(&sample).expect("base sample traces");
    assert_eq!(trace.scenario, "turn_starts");
    assert!(trace.unmet.is_empty());
    assert_eq!(trace.inputs.len(), 1);
    assert_eq!(trace.checkpoints.len(), 1);
    assert_eq!(trace.checkpoints[0].rows.len(), 1);
    assert!(
        trace
            .witnesses
            .iter()
            .any(|item| item.element_id == "state.turn_starts" && item.matched == vec![true])
    );

    let mut prompt_changed = base.clone();
    prompt_changed["steps"][0]["channel"]["payload"]["prompt"] = json!("Different prompt");
    let changed_sample =
        parse_sample(&prompt_changed.to_string()).expect("prompt-changed sample parses");
    let changed_trace =
        super::collector::trace_sample(&changed_sample).expect("prompt-changed sample traces");
    assert_ne!(
        trace, changed_trace,
        "changing prompt must change decoded input and projected SidebarRow"
    );

    let mut unused_file = base.clone();
    unused_file["steps"].as_array_mut().unwrap().insert(
        0,
        json!({
            "kind": "input",
            "offset_ms": 0,
            "channel": {
                "type": "file",
                "root": "provider_home",
                "path": "unused.txt",
                "content": "unused"
            }
        }),
    );
    let unused_sample = parse_sample(&unused_file.to_string()).expect("unused-file sample parses");
    let unused_trace =
        super::collector::trace_sample(&unused_sample).expect("unused-file sample traces");
    assert_eq!(
        trace, unused_trace,
        "staging an unread file must not change the replay trace"
    );

    let mut unmet_doc = base;
    unmet_doc["steps"][1] = json!({
        "kind": "checkpoint",
        "status": "idle"
    });
    let unmet_sample = parse_sample(&unmet_doc.to_string()).expect("unmet sample parses");
    let unmet_trace = super::collector::trace_sample(&unmet_sample).expect("unmet sample traces");
    assert_eq!(unmet_trace.unmet.len(), 1);
    assert!(
        unmet_trace
            .witnesses
            .iter()
            .any(|item| item.element_id == "state.turn_starts" && item.matched == vec![false])
    );
    assert_ne!(trace, unmet_trace);
}

#[test]
fn sqlite_step_builds_database_replaces_file_sets_mtime_expands_tokens_and_handles_traps() {
    let grok_doc = json!({
        "adapter": "grok",
        "version": "2.0.15",
        "scenario": "context_fill",
        "provenance": "synthetic",
        "citation": "synthetic grok ItemTable BLOB-as-TEXT and FK-off sqlite step test",
        "clock_epoch": "2026-10-09T12:00:00Z",
        "workspace": "/workspace/sample",
        "steps": [
            {
                "kind": "input",
                "offset_ms": 0,
                "channel": {
                    "type": "sqlite",
                    "root": "provider_home",
                    "path": "agent-host/sessions/00000000-0000-4000-8000-000000009002/session.sqlite",
                    "tables": {
                        "ItemTable": {
                            "ddl": "CREATE TABLE ItemTable (key TEXT UNIQUE ON CONFLICT REPLACE, value BLOB)",
                            "rows": [
                                {
                                    "key": "agentHost:turnModel",
                                    "value": {
                                        "parameters": [
                                            { "id": "context", "value": "256k" }
                                        ]
                                    }
                                }
                            ]
                        },
                        "child_fk": {
                            "ddl": "CREATE TABLE child_fk (id TEXT PRIMARY KEY, parent_id TEXT NOT NULL REFERENCES missing_parent(id))",
                            "rows": [
                                {
                                    "rowid": 7,
                                    "id": "c1",
                                    "parent_id": "dangling-fk"
                                }
                            ]
                        }
                    }
                }
            },
            {
                "kind": "input",
                "offset_ms": 500,
                "channel": {
                    "type": "hook",
                    "event": "SessionStart",
                    "payload": {
                        "cwd": "/workspace/sample",
                        "hookEventName": "session_start",
                        "hook_event_name": "SessionStart",
                        "permissionMode": "default",
                        "permission_mode": "default",
                        "sessionId": "00000000-0000-4000-8000-000000009002",
                        "session_id": "00000000-0000-4000-8000-000000009002",
                        "source": "new",
                        "timestamp": "2026-10-09T12:00:00.500Z",
                        "workspaceRoot": "/workspace/sample"
                    }
                }
            },
            {
                "kind": "checkpoint",
                "offset_ms": 600,
                "reported_context_window": { "size": 256_000, "capacity": 256_000 }
            },
            {
                "kind": "input",
                "offset_ms": 1000,
                "channel": {
                    "type": "sqlite",
                    "root": "provider_home",
                    "path": "agent-host/sessions/00000000-0000-4000-8000-000000009002/session.sqlite",
                    "tables": {
                        "ItemTable": {
                            "ddl": "CREATE TABLE ItemTable (key TEXT UNIQUE ON CONFLICT REPLACE, value BLOB)",
                            "rows": [
                                {
                                    "key": "agentHost:turnModel",
                                    "value": {
                                        "parameters": [
                                            { "id": "context", "value": "512k" }
                                        ]
                                    }
                                }
                            ]
                        }
                    }
                }
            },
            {
                "kind": "input",
                "offset_ms": 1100,
                "channel": {
                    "type": "hook",
                    "event": "UserPromptSubmit",
                    "payload": {
                        "cwd": "/workspace/sample",
                        "hookEventName": "user_prompt_submit",
                        "hook_event_name": "UserPromptSubmit",
                        "permissionMode": "default",
                        "permission_mode": "default",
                        "prompt": "Check context",
                        "sessionId": "00000000-0000-4000-8000-000000009002",
                        "session_id": "00000000-0000-4000-8000-000000009002",
                        "timestamp": "2026-10-09T12:00:01.100Z",
                        "workspaceRoot": "/workspace/sample"
                    }
                }
            },
            {
                "kind": "checkpoint",
                "offset_ms": 1200,
                "reported_context_window": { "size": 512_000, "capacity": 512_000 }
            }
        ]
    });
    let grok_sample = parse_sample(&grok_doc.to_string()).expect("grok sqlite sample parses");
    let grok_trace =
        super::collector::trace_sample(&grok_sample).expect("grok sqlite sample replays");
    assert!(
        grok_trace.unmet.is_empty(),
        "grok sqlite replacement and BLOB-declared TEXT must update reported_context_window: {:#?}",
        grok_trace.unmet
    );

    let opencode_doc = json!({
        "adapter": "opencode",
        "version": "2.5.1",
        "scenario": "account_status",
        "provenance": "synthetic",
        "citation": "synthetic opencode sqlite step token expansion and rowid test",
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
                        "session_v2": {
                            "ddl": "CREATE TABLE session_v2 (id TEXT PRIMARY KEY, directory TEXT NOT NULL, time_created INTEGER NOT NULL, time_updated INTEGER NOT NULL)",
                            "rows": [
                                {
                                    "id": "ses_sqlite_1",
                                    "directory": "/workspace/sample",
                                    "time_created": 1791547200000_i64,
                                    "time_updated": 1791547201000_i64
                                }
                            ]
                        },
                        "session_message": {
                            "ddl": "CREATE TABLE session_message (id TEXT PRIMARY KEY, session_id TEXT NOT NULL REFERENCES session_v2(id), type TEXT NOT NULL, time_created INTEGER NOT NULL, data TEXT NOT NULL)",
                            "rows": [
                                {
                                    "rowid": 20,
                                    "id": "msg_sqlite_2",
                                    "session_id": "ses_sqlite_1",
                                    "type": "assistant",
                                    "time_created": 1791547200000_i64,
                                    "data": {
                                        "model": {
                                            "id": "claude-sonnet-4-6",
                                            "providerID": "opencode-go"
                                        },
                                        "cost": 0.042,
                                        "tokens": {
                                            "input": 1000,
                                            "output": 200,
                                            "cache": { "read": 1000, "write": 0 }
                                        },
                                        "time": {
                                            "created": 1791547200000_i64,
                                            "completed": 1791547201000_i64
                                        },
                                        "finish": "stop",
                                        "content": [
                                            {
                                                "type": "text",
                                                "text": "second by rowid"
                                            }
                                        ]
                                    }
                                },
                                {
                                    "rowid": 10,
                                    "id": "msg_sqlite_1",
                                    "session_id": "ses_sqlite_1",
                                    "type": "assistant",
                                    "time_created": 1791547200000_i64,
                                    "data": {
                                        "model": {
                                            "id": "claude-sonnet-4-6",
                                            "providerID": "opencode-go"
                                        },
                                        "cost": 0.042,
                                        "tokens": {
                                            "input": 1000,
                                            "output": 200,
                                            "cache": { "read": 1000, "write": 0 }
                                        },
                                        "time": {
                                            "created": 1791547200000_i64,
                                            "completed": 1791547201000_i64
                                        },
                                        "finish": "stop",
                                        "content": [
                                            {
                                                "type": "text",
                                                "text": "expanded {{workspace}}"
                                            }
                                        ]
                                    }
                                }
                            ]
                        }
                    }
                }
            },
            {
                "kind": "input",
                "offset_ms": 1000,
                "channel": {
                    "type": "hook",
                    "event": "session_idle",
                    "payload": {
                        "session_id": "ses_sqlite_1",
                        "directory": "/workspace/sample"
                    }
                }
            },
            {
                "kind": "checkpoint",
                "offset_ms": 2000,
                "history_messages": [
                    {
                        "role": "assistant",
                        "text": "expanded {{workspace}}"
                    },
                    {
                        "role": "assistant",
                        "text": "second by rowid"
                    }
                ]
            }
        ]
    });
    let opencode_sample =
        parse_sample(&opencode_doc.to_string()).expect("opencode sqlite sample parses");
    let opencode_trace =
        super::collector::trace_sample(&opencode_sample).expect("opencode sqlite sample replays");
    assert!(
        opencode_trace.unmet.is_empty(),
        "opencode sqlite token expansion, rowid tie-break, and history must match: {:#?}",
        opencode_trace.unmet
    );
    let opencode_trace_again = super::collector::trace_sample(&opencode_sample)
        .expect("opencode sqlite sample replays second time");
    assert_eq!(opencode_trace, opencode_trace_again);

    let staged_root = TempDir::new().unwrap();
    let provider_home = staged_root.path().join("provider");
    let fake_home = staged_root.path().join("home");
    let staged_workspace = staged_root.path().join("workspace");
    let mut staged_files = BTreeSet::new();
    let expected_time: jiff::Timestamp = "2026-10-09T12:34:56Z".parse().unwrap();
    super::collector::write_staged_sqlite(
        crate::agents::samples::FileRoot::Home,
        &provider_home,
        &fake_home,
        &staged_workspace,
        "empty.sqlite",
        &BTreeMap::new(),
        expected_time,
        &mut staged_files,
    )
    .expect("empty sqlite step writes a valid empty database file");
    let db_path = fake_home.join("empty.sqlite");
    let modified = fs::metadata(&db_path)
        .expect("staged sqlite db metadata exists")
        .modified()
        .expect("staged sqlite db mtime readable");
    let expected_system_time = std::time::SystemTime::UNIX_EPOCH
        + std::time::Duration::new(
            u64::try_from(expected_time.as_second()).unwrap(),
            u32::try_from(expected_time.subsec_nanosecond()).unwrap(),
        );
    assert_eq!(modified, expected_system_time);
    let conn =
        rusqlite::Connection::open_with_flags(&db_path, rusqlite::OpenFlags::SQLITE_OPEN_READ_ONLY)
            .expect("empty staged sqlite db opens read-only");
    let table_count: i64 = conn
        .query_row("SELECT COUNT(*) FROM sqlite_master", [], |row| row.get(0))
        .expect("querying sqlite_master on empty staged db");
    assert_eq!(table_count, 0);
}

#[test]
fn replay_trace_captures_routing_rest_mod_account_and_resolved_checkpoint_time() {
    let ask_hook = json!({
        "adapter": "claude",
        "version": "2.1.345",
        "scenario": "permission_waiting",
        "provenance": "synthetic",
        "citation": "synthetic hook routing and ask_kind trace test",
        "clock_epoch": "2026-10-09T12:00:00Z",
        "workspace": "/workspace/sample",
        "steps": [
            {
                "kind": "input",
                "offset_ms": 0,
                "channel": {
                    "type": "hook",
                    "event": "PermissionRequest",
                    "payload": {
                        "session_id": "00000000-0000-4000-8000-000000009101",
                        "cwd": "/workspace/sample",
                        "hook_event_name": "PermissionRequest",
                        "tool_name": "Bash",
                        "tool_input": { "command": "ls" }
                    }
                }
            },
            {
                "kind": "checkpoint",
                "status": "waiting"
            }
        ]
    });
    let ask_trace =
        super::collector::trace_sample(&parse_sample(&ask_hook.to_string()).unwrap()).unwrap();
    let mut ask_no_cwd = ask_hook.clone();
    ask_no_cwd["steps"][0]["channel"]["payload"]
        .as_object_mut()
        .unwrap()
        .remove("cwd");
    let ask_no_cwd_trace =
        super::collector::trace_sample(&parse_sample(&ask_no_cwd.to_string()).unwrap()).unwrap();
    assert_ne!(
        ask_trace, ask_no_cwd_trace,
        "dropping hook cwd must change HookStepTrace.routing.worktree_path"
    );

    let rest_base = |subagents: Value| {
        json!({
            "adapter": "antigravity",
            "version": "1.5.29",
            "scenario": "turn_ends",
            "provenance": "synthetic",
            "citation": "synthetic provider_rest variant trace test",
            "clock_epoch": "2026-10-09T12:00:00Z",
            "workspace": "/workspace/sample",
            "steps": [
                {
                    "kind": "input",
                    "offset_ms": 0,
                    "channel": {
                        "type": "statusline",
                        "payload": {
                            "conversation_id": "00000000-0000-4000-8000-000000009102",
                            "agent_state": "idle",
                            "task_count": 0,
                            "tool_confirmation_pending": false,
                            "subagents": subagents
                        }
                    }
                },
                {
                    "kind": "checkpoint",
                    "card_present": false
                }
            ]
        })
    };
    let rest_complete =
        super::collector::trace_sample(&parse_sample(&rest_base(json!([])).to_string()).unwrap())
            .unwrap();
    let rest_foreground = super::collector::trace_sample(
        &parse_sample(&rest_base(json!([{ "id": "s1", "status": "running" }])).to_string())
            .unwrap(),
    )
    .unwrap();
    assert_ne!(
        rest_complete, rest_foreground,
        "ProviderRest::Complete vs ProviderRest::Foreground must differ in trace"
    );

    let mod_base = json!({
        "adapter": "claude",
        "version": "2.1.345",
        "scenario": "native_subagent",
        "provenance": "synthetic",
        "citation": "synthetic mod report trace test",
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
                        "event": "turn.step",
                        "session_id": "00000000-0000-4000-8000-000000009103",
                        "step": { "model": "claude-opus-4-6" },
                        "usage": { "context": { "tokens": 12000 } }
                    }
                }
            },
            {
                "kind": "checkpoint",
                "card_present": false
            }
        ]
    });
    let mod_trace =
        super::collector::trace_sample(&parse_sample(&mod_base.to_string()).unwrap()).unwrap();
    let mut mod_empty = mod_base.clone();
    mod_empty["steps"][0]["channel"]["payload"] = json!({});
    let mod_empty_trace =
        super::collector::trace_sample(&parse_sample(&mod_empty.to_string()).unwrap()).unwrap();
    assert_ne!(
        mod_trace, mod_empty_trace,
        "emptying mod payload so observe_mod_report returns None must change trace"
    );
    let mut mod_version_changed = mod_base;
    mod_version_changed["steps"][0]["channel"]["payload"]["v"] = json!("1");
    let mod_version_trace =
        super::collector::trace_sample(&parse_sample(&mod_version_changed.to_string()).unwrap())
            .unwrap();
    assert_ne!(
        mod_trace, mod_version_trace,
        "changing mod_version must change ModStepTrace.report"
    );

    let opencode_provider = |provider_id: &str| {
        json!({
            "adapter": "opencode",
            "version": "2.5.1",
            "scenario": "turn_starts",
            "provenance": "synthetic",
            "citation": "synthetic delegated used_provider trace test",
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
                            "session_message": {
                                "ddl": "CREATE TABLE session_message (id TEXT PRIMARY KEY, session_id TEXT NOT NULL, type TEXT NOT NULL, time_created INTEGER NOT NULL, data TEXT NOT NULL)",
                                "rows": [
                                    {
                                        "id": "msg_1",
                                        "session_id": "ses_1",
                                        "type": "assistant",
                                        "time_created": 1791547200000_i64,
                                        "data": {
                                            "model": { "id": "m1", "providerID": provider_id }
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
        })
    };
    let oc_full = super::collector::trace_sample(
        &parse_sample(&opencode_provider("opencode").to_string()).unwrap(),
    )
    .unwrap();
    let oc_cut =
        super::collector::trace_sample(&parse_sample(&opencode_provider("o").to_string()).unwrap())
            .unwrap();
    assert_ne!(
        oc_full, oc_cut,
        "shortening OpenCode data.model.providerID must change CheckpointTrace.account"
    );

    let pi_provider = |provider_id: &str| {
        json!({
            "adapter": "pi",
            "version": "1.9.1",
            "scenario": "turn_starts",
            "provenance": "synthetic",
            "citation": "synthetic pi used_provider trace test",
            "clock_epoch": "2026-10-09T12:00:00Z",
            "workspace": "/workspace/sample",
            "steps": [
                {
                    "kind": "input",
                    "offset_ms": 0,
                    "channel": {
                        "type": "session_file",
                        "path": "sessions/s1.jsonl",
                        "rows": [
                            {
                                "type": "session",
                                "version": 3,
                                "id": "s1",
                                "timestamp": "2026-10-09T12:00:00Z",
                                "cwd": "/workspace/sample"
                            },
                            {
                                "type": "message",
                                "timestamp": "2026-10-09T12:00:01Z",
                                "message": {
                                    "role": "assistant",
                                    "provider": provider_id
                                }
                            }
                        ]
                    }
                },
                {
                    "kind": "checkpoint",
                    "card_present": false
                }
            ]
        })
    };
    let pi_full = super::collector::trace_sample(
        &parse_sample(&pi_provider("anthropic").to_string()).unwrap(),
    )
    .unwrap();
    let pi_cut =
        super::collector::trace_sample(&parse_sample(&pi_provider("a").to_string()).unwrap())
            .unwrap();
    assert_ne!(
        pi_full, pi_cut,
        "shortening Pi session_file message.provider must change CheckpointTrace.account"
    );

    let offset_two_steps = json!({
        "adapter": "claude",
        "version": "2.1.345",
        "scenario": "turn_starts",
        "provenance": "synthetic",
        "citation": "synthetic resolved checkpoint time trace test",
        "clock_epoch": "2026-10-09T12:00:00Z",
        "workspace": "/workspace/sample",
        "steps": [
            {
                "kind": "input",
                "offset_ms": 0,
                "channel": {
                    "type": "file",
                    "path": "a.txt",
                    "content": "a"
                }
            },
            {
                "kind": "input",
                "offset_ms": 2500,
                "channel": {
                    "type": "file",
                    "path": "b.txt",
                    "content": "b"
                }
            },
            {
                "kind": "checkpoint",
                "card_present": false
            }
        ]
    });
    let trace_two =
        super::collector::trace_sample(&parse_sample(&offset_two_steps.to_string()).unwrap())
            .unwrap();
    assert_eq!(trace_two.checkpoints[0].resolved_offset_ms, 2500);
    let mut offset_one_step = offset_two_steps;
    offset_one_step["steps"].as_array_mut().unwrap().remove(1);
    let trace_one =
        super::collector::trace_sample(&parse_sample(&offset_one_step.to_string()).unwrap())
            .unwrap();
    assert_eq!(trace_one.checkpoints[0].resolved_offset_ms, 0);
    assert_ne!(
        trace_two, trace_one,
        "dropping a step that shifts a checkpoint's resolved evaluation time must change trace"
    );
}

#[test]
fn replay_trace_keeps_tool_start_target_and_plan_excerpt_only_when_asserted() {
    let tool_sample = |with_target: bool, assert_current_tool: bool| {
        let tool_input = if with_target {
            json!({ "file_path": "/workspace/sample/src/lib.rs" })
        } else {
            json!({})
        };
        let mut checkpoint = json!({
            "kind": "checkpoint",
            "status": "running"
        });
        if assert_current_tool {
            checkpoint["current_tool"] = json!({
                "state": "present",
                "name": "Read",
                "target": "src/lib.rs"
            });
        }
        json!({
            "adapter": "claude",
            "version": "2.1.345",
            "scenario": "pre_tool_progress",
            "provenance": "synthetic",
            "citation": "synthetic replay trace tool target gate test",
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
                            "session_id": "00000000-0000-4000-8000-000000009101",
                            "cwd": "/workspace/sample",
                            "hook_event_name": "UserPromptSubmit",
                            "prompt": "Read lib.rs"
                        }
                    }
                },
                {
                    "kind": "input",
                    "offset_ms": 100,
                    "channel": {
                        "type": "hook",
                        "event": "PreToolUse",
                        "payload": {
                            "session_id": "00000000-0000-4000-8000-000000009101",
                            "cwd": "/workspace/sample",
                            "hook_event_name": "PreToolUse",
                            "tool_name": "Read",
                            "tool_input": tool_input,
                            "tool_use_id": "toolu_trace_1"
                        }
                    }
                },
                checkpoint
            ]
        })
    };

    let unasserted_with_target = super::collector::trace_sample(
        &parse_sample(&tool_sample(true, false).to_string()).unwrap(),
    )
    .unwrap();
    let unasserted_without_target = super::collector::trace_sample(
        &parse_sample(&tool_sample(false, false).to_string()).unwrap(),
    )
    .unwrap();
    assert_eq!(
        unasserted_with_target, unasserted_without_target,
        "unasserted PreToolUse target must stay out of ReplayTrace so sample-trim can remove it"
    );

    let asserted_with_target = super::collector::trace_sample(
        &parse_sample(&tool_sample(true, true).to_string()).unwrap(),
    )
    .unwrap();
    let asserted_without_target = super::collector::trace_sample(
        &parse_sample(&tool_sample(false, true).to_string()).unwrap(),
    )
    .unwrap();
    assert_ne!(
        asserted_with_target, asserted_without_target,
        "asserted PreToolUse step must keep its target in ReplayTrace"
    );

    let long_plan = format!(
        "# Plan: update parser\n\n{}\n\nTAIL_ONLY_MARKER_SHOULD_NOT_BE_IN_HOOK_TRACE",
        "step ".repeat(50)
    );
    let plan_sample = |assert_plan_body: bool| {
        let mut checkpoint = json!({
            "kind": "checkpoint",
            "status": "waiting"
        });
        if assert_plan_body {
            let excerpt = crate::agents::question::plan_excerpt(&long_plan).unwrap();
            checkpoint["plan_body"] = json!({
                "state": "present",
                "excerpt": excerpt
            });
        }
        json!({
            "adapter": "claude",
            "version": "2.1.345",
            "scenario": "plan_approval",
            "provenance": "synthetic",
            "citation": "synthetic replay trace plan excerpt gate test",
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
                            "session_id": "00000000-0000-4000-8000-000000009102",
                            "cwd": "/workspace/sample",
                            "hook_event_name": "UserPromptSubmit",
                            "prompt": "Make a plan"
                        }
                    }
                },
                {
                    "kind": "input",
                    "offset_ms": 100,
                    "channel": {
                        "type": "hook",
                        "event": "PreToolUse",
                        "payload": {
                            "session_id": "00000000-0000-4000-8000-000000009102",
                            "cwd": "/workspace/sample",
                            "hook_event_name": "PreToolUse",
                            "tool_name": "ExitPlanMode",
                            "tool_input": { "plan": long_plan },
                            "tool_use_id": "toolu_trace_2"
                        }
                    }
                },
                checkpoint
            ]
        })
    };

    let unasserted_plan =
        super::collector::trace_sample(&parse_sample(&plan_sample(false).to_string()).unwrap())
            .unwrap();
    assert_eq!(unasserted_plan.checkpoints[0].projected.plan_body, None);
    assert_eq!(
        unasserted_plan.checkpoints[0].rows[0]
            .as_agent()
            .unwrap()
            .plan_excerpt,
        None
    );

    let expected_excerpt = crate::agents::question::plan_excerpt(&long_plan).unwrap();
    let asserted_plan =
        super::collector::trace_sample(&parse_sample(&plan_sample(true).to_string()).unwrap())
            .unwrap();
    assert!(asserted_plan.unmet.is_empty());
    assert!(asserted_plan.checkpoints[0].projected.plan_body.is_some());
    assert_eq!(
        asserted_plan.checkpoints[0].rows[0]
            .as_agent()
            .unwrap()
            .plan_excerpt
            .as_deref(),
        Some(expected_excerpt.as_str())
    );
    assert!(!expected_excerpt.contains("TAIL_ONLY_MARKER"));
}
