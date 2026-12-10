//! Fixture replay tests for the 14 History catalog elements, host managed-pricing isolation,
//! ambient-env refusal, and shifted-years determinism.

use std::collections::BTreeMap;
use std::fs;
use std::path::PathBuf;

use serde_json::{Value, json};
use tempfile::TempDir;

use super::collector::{replay_sample, seed_replay_pricing_cache};
use super::{ElementOutcome, build_report, build_report_with_prices, render_report_json};
use crate::agents::pricing;
use crate::agents::registry::definition_by_kind;
use crate::agents::samples::{LoadedSample, Provenance, Sample, parse_sample};
use crate::agents::{LocalContextRefreshCtx, RefreshTrigger};

struct HistoryFixtureCase {
    name: &'static str,
    adapter: &'static str,
    version: &'static str,
    scenario: &'static str,
    expected_observed: &'static [&'static str],
    steps: Value,
}

fn loaded_fixture(adapter: &str, version: &str, scenario: &str, steps: Value) -> LoadedSample {
    let raw = json!({
        "adapter": adapter,
        "version": version,
        "scenario": scenario,
        "provenance": "synthetic",
        "citation": "docs/externals/agent-adapter/claude-reference.md — unit fixture for history witnesses",
        "clock_epoch": "2026-10-15T12:00:00Z",
        "workspace": "/workspace/sample",
        "steps": steps,
    });
    let sample: Sample = parse_sample(&raw.to_string()).unwrap_or_else(|err| {
        panic!("fixture {adapter}/{version}/{scenario} failed validation: {err}")
    });
    LoadedSample {
        path: PathBuf::from(format!("fixtures/{adapter}/{version}/{scenario}.json")),
        sample,
    }
}

fn outcome_for<'a>(
    report: &'a super::SupportReport,
    adapter: &str,
    element_id: &str,
) -> &'a ElementOutcome {
    let adapter_report = report
        .adapters
        .iter()
        .find(|entry| entry.summary.kind == adapter)
        .unwrap_or_else(|| panic!("adapter `{adapter}` missing from report"));
    let version = adapter_report
        .versions
        .first()
        .unwrap_or_else(|| panic!("adapter `{adapter}` has no versions in report"));
    version
        .elements
        .0
        .iter()
        .find_map(|(id, outcome)| (*id == element_id).then_some(outcome))
        .unwrap_or_else(|| panic!("element `{element_id}` missing from `{adapter}` report"))
}

fn shift_json_date_strings(
    value: &mut Value,
    orig_dash: &str,
    new_dash: &str,
    orig_slash: &str,
    new_slash: &str,
) {
    match value {
        Value::String(text) => {
            if text.contains(orig_dash) {
                *text = text.replace(orig_dash, new_dash);
            }
            if text.contains(orig_slash) {
                *text = text.replace(orig_slash, new_slash);
            }
        }
        Value::Array(items) => {
            for item in items {
                shift_json_date_strings(item, orig_dash, new_dash, orig_slash, new_slash);
            }
        }
        Value::Object(map) => {
            for item in map.values_mut() {
                shift_json_date_strings(item, orig_dash, new_dash, orig_slash, new_slash);
            }
        }
        Value::Null | Value::Bool(_) | Value::Number(_) => {}
    }
}

#[test]
fn history_witness_fixture_cases_observe_all_fourteen_elements() {
    let cases = [
        // Context-fill history figures on Claude without any live statusline counters so effort
        // tokens prove transcript-backed EffortTokens directly.
        HistoryFixtureCase {
            name: "claude_context_fill_history_figures",
            adapter: "claude",
            version: "2.1.300",
            scenario: "context_fill",
            expected_observed: &[
                "history.details_effort_tokens",
                "history.replay_finds_transcript",
                "history.historical_input_output",
                "history.historical_cache_reads",
                "history.historical_cache_writes",
                "history.model_spend_dollars",
                "history.model_tokens_per_sec",
            ],
            steps: json!([
                {
                    "kind": "input",
                    "offset_ms": 0,
                    "channel": {
                        "type": "hook",
                        "event": "UserPromptSubmit",
                        "payload": {
                            "session_id": "00000000-0000-4000-8000-000000003001",
                            "cwd": "/workspace/sample",
                            "prompt": "Measure historical spend."
                        }
                    }
                },
                {
                    "kind": "input",
                    "offset_ms": 2000,
                    "channel": {
                        "type": "transcript",
                        "path": "projects/sample/00000000-0000-4000-8000-000000003001.jsonl",
                        "rows": [
                            {
                                "type": "user",
                                "timestamp": "2026-10-15T12:00:00Z",
                                "cwd": "/workspace/sample",
                                "message": {
                                    "role": "user",
                                    "content": "Measure historical spend."
                                }
                            },
                            {
                                "type": "assistant",
                                "timestamp": "2026-10-15T12:00:02Z",
                                "cwd": "/workspace/sample",
                                "requestId": "req_3001",
                                "message": {
                                    "id": "msg_3001",
                                    "role": "assistant",
                                    "model": "claude-sonnet-4-6",
                                    "content": [{ "type": "text", "text": "Measured." }],
                                    "usage": {
                                        "input_tokens": 2000,
                                        "output_tokens": 400,
                                        "cache_creation_input_tokens": 1000,
                                        "cache_read_input_tokens": 3000
                                    }
                                }
                            }
                        ]
                    }
                },
                {
                    "kind": "checkpoint",
                    "history_effort": {
                        "input": 2000,
                        "output": 400,
                        "cache_write": 1000,
                        "cache_read": 3000,
                        "display_total": 6400,
                        "cost_usd_micros": 16650,
                        "cache_write_usd_micros": 3750
                    },
                    "history_transcript_path": "projects/sample/00000000-0000-4000-8000-000000003001.jsonl",
                    "history_stats": {
                        "sessions": 1,
                        "input": 3000,
                        "output": 400,
                        "cache_write": 1000,
                        "cache_read": 3000,
                        "cache_hit_pct": 50,
                        "usd_micros": 16650,
                        "cache_write_usd_micros": 3750
                    },
                    "history_models": {
                        "claude-sonnet-4-6": {
                            "tokens": 6400,
                            "usd_micros": 16650,
                            "tokens_per_sec": 200
                        }
                    },
                    "history_providers": {
                        "claude": {
                            "sessions": 1,
                            "tokens": 6400,
                            "usd_micros": 16650,
                            "tokens_per_sec": 200
                        }
                    }
                }
            ]),
        },
        // Readable user+assistant messages and named tool counts across stats, models, and
        // providers on Claude tool_progress.
        HistoryFixtureCase {
            name: "claude_tool_progress_messages_and_tools",
            adapter: "claude",
            version: "2.1.300",
            scenario: "tool_progress",
            expected_observed: &[
                "history.replay_readable_messages",
                "history.stats_tool_counts",
            ],
            steps: json!([
                {
                    "kind": "input",
                    "offset_ms": 0,
                    "channel": {
                        "type": "hook",
                        "event": "SessionStart",
                        "payload": {
                            "session_id": "00000000-0000-4000-8000-000000003002",
                            "transcript_path": "{{provider_home}}/projects/sample/00000000-0000-4000-8000-000000003002.jsonl",
                            "cwd": "/workspace/sample",
                            "source": "startup"
                        }
                    }
                },
                {
                    "kind": "input",
                    "offset_ms": 500,
                    "channel": {
                        "type": "hook",
                        "event": "UserPromptSubmit",
                        "payload": {
                            "session_id": "00000000-0000-4000-8000-000000003002",
                            "transcript_path": "{{provider_home}}/projects/sample/00000000-0000-4000-8000-000000003002.jsonl",
                            "cwd": "/workspace/sample",
                            "prompt": "Read and edit the file."
                        }
                    }
                },
                {
                    "kind": "input",
                    "offset_ms": 2000,
                    "channel": {
                        "type": "transcript",
                        "path": "projects/sample/00000000-0000-4000-8000-000000003002.jsonl",
                        "rows": [
                            {
                                "type": "user",
                                "timestamp": "2026-10-15T12:00:00Z",
                                "cwd": "/workspace/sample",
                                "message": {
                                    "role": "user",
                                    "content": "Read and edit the file."
                                }
                            },
                            {
                                "type": "assistant",
                                "timestamp": "2026-10-15T12:00:01Z",
                                "cwd": "/workspace/sample",
                                "requestId": "req_3002a",
                                "message": {
                                    "id": "msg_3002a",
                                    "role": "assistant",
                                    "model": "claude-sonnet-4-6",
                                    "content": [
                                        { "type": "tool_use", "id": "tu_1", "name": "Read", "input": { "file_path": "/workspace/sample/a.rs" } },
                                        { "type": "tool_use", "id": "tu_2", "name": "Edit", "input": { "file_path": "/workspace/sample/a.rs" } }
                                    ],
                                    "usage": {
                                        "input_tokens": 1000,
                                        "output_tokens": 200
                                    }
                                }
                            },
                            {
                                "type": "assistant",
                                "timestamp": "2026-10-15T12:00:02Z",
                                "cwd": "/workspace/sample",
                                "requestId": "req_3002b",
                                "message": {
                                    "id": "msg_3002b",
                                    "role": "assistant",
                                    "model": "claude-sonnet-4-6",
                                    "content": [{ "type": "text", "text": "Updated a.rs." }],
                                    "usage": {
                                        "input_tokens": 1000,
                                        "output_tokens": 100
                                    }
                                }
                            }
                        ]
                    }
                },
                {
                    "kind": "checkpoint",
                    "history_messages": [
                        { "role": "user", "text": "Read and edit the file." },
                        { "role": "assistant", "text": "Updated a.rs." }
                    ],
                    "history_stats": {
                        "sessions": 1,
                        "input": 2000,
                        "output": 300,
                        "cache_write": 0,
                        "cache_read": 0,
                        "cache_hit_pct": 0,
                        "usd_micros": 10500,
                        "tool_calls": 2,
                        "tools": {
                            "Edit": 1,
                            "Read": 1
                        }
                    },
                    "history_models": {
                        "claude-sonnet-4-6": {
                            "tokens": 2300,
                            "usd_micros": 10500,
                            "tokens_per_sec": 100,
                            "tool_calls": 2,
                            "tools": {
                                "Edit": 1,
                                "Read": 1
                            }
                        }
                    },
                    "history_providers": {
                        "claude": {
                            "sessions": 1,
                            "tokens": 2300,
                            "usd_micros": 10500,
                            "tokens_per_sec": 100,
                            "tool_calls": 2,
                            "tools": {
                                "Edit": 1,
                                "Read": 1
                            }
                        }
                    }
                }
            ]),
        },
        // Outside-RimZ spend with no hooks, statusline, or agent card.
        HistoryFixtureCase {
            name: "claude_outside_rimz_spend",
            adapter: "claude",
            version: "2.1.300",
            scenario: "outside_rimz_spend",
            expected_observed: &["history.stats_outside_rimz"],
            steps: json!([
                {
                    "kind": "input",
                    "offset_ms": 0,
                    "channel": {
                        "type": "transcript",
                        "path": "projects/outside/00000000-0000-4000-8000-000000003003.jsonl",
                        "rows": [
                            {
                                "type": "assistant",
                                "timestamp": "2026-10-15T12:00:00Z",
                                "cwd": "/workspace/outside",
                                "requestId": "req_3003",
                                "message": {
                                    "id": "msg_3003",
                                    "role": "assistant",
                                    "model": "claude-sonnet-4-6",
                                    "content": [{ "type": "text", "text": "Standalone reply." }],
                                    "usage": {
                                        "input_tokens": 1000,
                                        "output_tokens": 200
                                    }
                                }
                            }
                        ]
                    }
                },
                {
                    "kind": "checkpoint",
                    "card_present": false,
                    "agent_row_count": 0,
                    "history_outside_rimz": true,
                    "history_stats": {
                        "sessions": 1,
                        "input": 1000,
                        "output": 200,
                        "cache_write": 0,
                        "cache_read": 0,
                        "cache_hit_pct": 0,
                        "usd_micros": 6000
                    }
                }
            ]),
        },
        // Project-origin spend with one in-workspace transcript and one out-of-workspace
        // transcript.
        HistoryFixtureCase {
            name: "claude_spend_project_origin",
            adapter: "claude",
            version: "2.1.300",
            scenario: "spend_project_origin",
            expected_observed: &["history.spend_project_origin"],
            steps: json!([
                {
                    "kind": "input",
                    "offset_ms": 0,
                    "channel": {
                        "type": "transcript",
                        "path": "projects/sample/00000000-0000-4000-8000-000000003004.jsonl",
                        "rows": [
                            {
                                "type": "assistant",
                                "timestamp": "2026-10-15T12:00:00Z",
                                "cwd": "/workspace/sample",
                                "requestId": "req_3004a",
                                "message": {
                                    "id": "msg_3004a",
                                    "role": "assistant",
                                    "model": "claude-sonnet-4-6",
                                    "content": [{ "type": "text", "text": "In workspace." }],
                                    "usage": {
                                        "input_tokens": 1000,
                                        "output_tokens": 200
                                    }
                                }
                            }
                        ]
                    }
                },
                {
                    "kind": "input",
                    "offset_ms": 1000,
                    "channel": {
                        "type": "transcript",
                        "path": "projects/other/00000000-0000-4000-8000-000000003005.jsonl",
                        "rows": [
                            {
                                "type": "assistant",
                                "timestamp": "2026-10-15T12:00:01Z",
                                "cwd": "/workspace/other",
                                "requestId": "req_3005a",
                                "message": {
                                    "id": "msg_3005a",
                                    "role": "assistant",
                                    "model": "claude-sonnet-4-6",
                                    "content": [{ "type": "text", "text": "Other workspace." }],
                                    "usage": {
                                        "input_tokens": 2000,
                                        "output_tokens": 200
                                    }
                                }
                            }
                        ]
                    }
                },
                {
                    "kind": "checkpoint",
                    "history_stats": {
                        "sessions": 2,
                        "input": 3000,
                        "output": 400,
                        "cache_write": 0,
                        "cache_read": 0,
                        "cache_hit_pct": 0,
                        "usd_micros": 15000
                    },
                    "history_workspace_stats": {
                        "sessions": 1,
                        "input": 1000,
                        "output": 200,
                        "cache_write": 0,
                        "cache_read": 0,
                        "cache_hit_pct": 0,
                        "usd_micros": 6000
                    }
                }
            ]),
        },
        // Fast-mode pricing on claude-opus-4-6 (6.0x fast multiplier from repo overrides).
        HistoryFixtureCase {
            name: "claude_fast_mode_pricing",
            adapter: "claude",
            version: "2.1.300",
            scenario: "fast_mode_toggle",
            expected_observed: &["history.fast_mode_pricing"],
            steps: json!([
                {
                    "kind": "input",
                    "offset_ms": 0,
                    "channel": {
                        "type": "transcript",
                        "path": "projects/sample/00000000-0000-4000-8000-000000003006.jsonl",
                        "rows": [
                            {
                                "type": "assistant",
                                "timestamp": "2026-10-15T12:00:00Z",
                                "cwd": "/workspace/sample",
                                "requestId": "req_3006_fast",
                                "message": {
                                    "id": "msg_3006_fast",
                                    "role": "assistant",
                                    "model": "claude-opus-4-6",
                                    "content": [{ "type": "text", "text": "Fast reply." }],
                                    "usage": {
                                        "input_tokens": 1000,
                                        "output_tokens": 200,
                                        "speed": "fast"
                                    }
                                }
                            },
                            {
                                "type": "assistant",
                                "timestamp": "2026-10-15T12:00:01Z",
                                "cwd": "/workspace/sample",
                                "requestId": "req_3006_std",
                                "message": {
                                    "id": "msg_3006_std",
                                    "role": "assistant",
                                    "model": "claude-opus-4-6",
                                    "content": [{ "type": "text", "text": "Standard reply." }],
                                    "usage": {
                                        "input_tokens": 1000,
                                        "output_tokens": 200,
                                        "speed": "standard"
                                    }
                                }
                            }
                        ]
                    }
                },
                {
                    "kind": "checkpoint",
                    "history_fast_pricing": {
                        "fast_entries": 1,
                        "standard_entries": 1,
                        "fast_usd_micros": 60000,
                        "fast_as_standard_usd_micros": 10000,
                        "standard_usd_micros": 10000
                    }
                }
            ]),
        },
        // Spend deduplication for a replayed parent entry across a forked transcript.
        HistoryFixtureCase {
            name: "claude_spend_dedup",
            adapter: "claude",
            version: "2.1.300",
            scenario: "same_pane_fork",
            expected_observed: &["history.spend_dedup"],
            steps: json!([
                {
                    "kind": "input",
                    "offset_ms": 0,
                    "channel": {
                        "type": "transcript",
                        "path": "projects/sample/00000000-0000-4000-8000-000000003007.jsonl",
                        "rows": [
                            {
                                "type": "assistant",
                                "timestamp": "2026-10-15T12:00:00Z",
                                "cwd": "/workspace/sample",
                                "requestId": "req_shared",
                                "message": {
                                    "id": "msg_shared",
                                    "role": "assistant",
                                    "model": "claude-sonnet-4-6",
                                    "content": [{ "type": "text", "text": "Parent turn." }],
                                    "usage": {
                                        "input_tokens": 1000,
                                        "output_tokens": 200
                                    }
                                }
                            }
                        ]
                    }
                },
                {
                    "kind": "input",
                    "offset_ms": 1000,
                    "channel": {
                        "type": "transcript",
                        "path": "projects/sample/00000000-0000-4000-8000-000000003008.jsonl",
                        "rows": [
                            {
                                "type": "assistant",
                                "timestamp": "2026-10-15T12:00:00Z",
                                "cwd": "/workspace/sample",
                                "requestId": "req_shared",
                                "message": {
                                    "id": "msg_shared",
                                    "role": "assistant",
                                    "model": "claude-sonnet-4-6",
                                    "content": [{ "type": "text", "text": "Parent turn." }],
                                    "usage": {
                                        "input_tokens": 1000,
                                        "output_tokens": 200
                                    }
                                }
                            },
                            {
                                "type": "assistant",
                                "timestamp": "2026-10-15T12:00:01Z",
                                "cwd": "/workspace/sample",
                                "requestId": "req_fork_only",
                                "message": {
                                    "id": "msg_fork_only",
                                    "role": "assistant",
                                    "model": "claude-sonnet-4-6",
                                    "content": [{ "type": "text", "text": "Fork turn." }],
                                    "usage": {
                                        "input_tokens": 1000,
                                        "output_tokens": 200
                                    }
                                }
                            }
                        ]
                    }
                },
                {
                    "kind": "checkpoint",
                    "history_spend_dedup": {
                        "raw_entries": 3,
                        "counted_entries": 2,
                        "raw_tokens": 3600,
                        "counted_tokens": 2400
                    }
                }
            ]),
        },
        // Subagent historical spend counts companion subagent transcript in both stats and effort
        // fold.
        HistoryFixtureCase {
            name: "claude_subagent_historical_spend",
            adapter: "claude",
            version: "2.1.300",
            scenario: "native_subagent",
            expected_observed: &["history.subagent_historical_spend"],
            steps: json!([
                {
                    "kind": "input",
                    "offset_ms": 0,
                    "channel": {
                        "type": "hook",
                        "event": "UserPromptSubmit",
                        "payload": {
                            "session_id": "00000000-0000-4000-8000-000000003009",
                            "cwd": "/workspace/sample",
                            "prompt": "Delegate to a subagent."
                        }
                    }
                },
                {
                    "kind": "input",
                    "offset_ms": 500,
                    "channel": {
                        "type": "transcript",
                        "path": "projects/sample/00000000-0000-4000-8000-000000003009.jsonl",
                        "rows": [
                            {
                                "type": "assistant",
                                "timestamp": "2026-10-15T12:00:00Z",
                                "cwd": "/workspace/sample",
                                "requestId": "req_parent",
                                "message": {
                                    "id": "msg_parent",
                                    "role": "assistant",
                                    "model": "claude-sonnet-4-6",
                                    "content": [{ "type": "text", "text": "Spawning child." }],
                                    "usage": {
                                        "input_tokens": 1000,
                                        "output_tokens": 200
                                    }
                                }
                            }
                        ]
                    }
                },
                {
                    "kind": "input",
                    "offset_ms": 1000,
                    "channel": {
                        "type": "transcript",
                        "path": "projects/sample/00000000-0000-4000-8000-000000003009/subagents/agent-child1.jsonl",
                        "rows": [
                            {
                                "type": "assistant",
                                "timestamp": "2026-10-15T12:00:01Z",
                                "cwd": "/workspace/sample",
                                "isSidechain": true,
                                "requestId": "req_child1",
                                "message": {
                                    "id": "msg_child1",
                                    "role": "assistant",
                                    "model": "claude-sonnet-4-6",
                                    "content": [{ "type": "text", "text": "Child reply." }],
                                    "usage": {
                                        "input_tokens": 500,
                                        "output_tokens": 100
                                    }
                                }
                            }
                        ]
                    }
                },
                {
                    "kind": "checkpoint",
                    "history_subagent_spend": {
                        "stats_entries": 1,
                        "stats_tokens": 600,
                        "stats_usd_micros": 3000,
                        "effort_subagents": 1,
                        "effort_tokens": 600
                    }
                }
            ]),
        },
    ];

    let mut observed_all = Vec::new();
    for case in cases {
        let loaded = loaded_fixture(case.adapter, case.version, case.scenario, case.steps);
        let report = build_report(&[loaded])
            .unwrap_or_else(|err| panic!("fixture `{}` failed to replay: {err}", case.name));
        let adapter = report
            .adapters
            .iter()
            .find(|entry| entry.summary.kind == case.adapter)
            .unwrap();
        let scenario = &adapter.versions[0].scenarios[0];
        assert!(
            scenario.unmet.is_empty(),
            "fixture `{}` had unmet checkpoints: {:#?}",
            case.name,
            scenario.unmet
        );
        for element_id in case.expected_observed {
            assert_eq!(
                outcome_for(&report, case.adapter, element_id),
                &ElementOutcome::Observed {
                    scenario: case.scenario,
                    provenance: Provenance::Synthetic,
                },
                "fixture `{}` must observe `{element_id}`",
                case.name
            );
            observed_all.push(*element_id);
        }
    }
    assert_eq!(
        observed_all.len(),
        14,
        "positive history fixtures must cover all 14 History elements"
    );
}

#[test]
fn history_witness_negative_fixture_cases_leave_elements_untested() {
    struct NegativeCase {
        name: &'static str,
        adapter: &'static str,
        version: &'static str,
        scenario: &'static str,
        must_stay_untested: &'static [&'static str],
        steps: Value,
    }

    let cases = [
        // Readable messages negative: tool-only transcript emits no readable user/assistant pair.
        NegativeCase {
            name: "claude_tool_only_no_readable_messages",
            adapter: "claude",
            version: "2.1.300",
            scenario: "tool_progress",
            must_stay_untested: &["history.replay_readable_messages"],
            steps: json!([
                {
                    "kind": "input",
                    "offset_ms": 0,
                    "channel": {
                        "type": "hook",
                        "event": "SessionStart",
                        "payload": {
                            "session_id": "00000000-0000-4000-8000-000000003101",
                            "transcript_path": "{{provider_home}}/projects/sample/00000000-0000-4000-8000-000000003101.jsonl",
                            "cwd": "/workspace/sample",
                            "source": "startup"
                        }
                    }
                },
                {
                    "kind": "input",
                    "offset_ms": 500,
                    "channel": {
                        "type": "hook",
                        "event": "UserPromptSubmit",
                        "payload": {
                            "session_id": "00000000-0000-4000-8000-000000003101",
                            "transcript_path": "{{provider_home}}/projects/sample/00000000-0000-4000-8000-000000003101.jsonl",
                            "cwd": "/workspace/sample",
                            "prompt": "Run tool."
                        }
                    }
                },
                {
                    "kind": "input",
                    "offset_ms": 1000,
                    "channel": {
                        "type": "transcript",
                        "path": "projects/sample/00000000-0000-4000-8000-000000003101.jsonl",
                        "rows": [
                            {
                                "type": "assistant",
                                "timestamp": "2026-10-15T12:00:01Z",
                                "cwd": "/workspace/sample",
                                "requestId": "req_3101",
                                "message": {
                                    "id": "msg_3101",
                                    "role": "assistant",
                                    "model": "claude-sonnet-4-6",
                                    "content": [
                                        { "type": "tool_use", "id": "tu_1", "name": "Read", "input": {} }
                                    ],
                                    "usage": {
                                        "input_tokens": 1000,
                                        "output_tokens": 200
                                    }
                                }
                            }
                        ]
                    }
                },
                {
                    "kind": "checkpoint",
                    "history_messages": []
                }
            ]),
        },
        // Outside-RimZ negative: spend with a RimZ lifecycle hook must NOT observe
        // stats_outside_rimz.
        NegativeCase {
            name: "claude_inside_rimz_not_outside_spend",
            adapter: "claude",
            version: "2.1.300",
            scenario: "outside_rimz_spend",
            must_stay_untested: &["history.stats_outside_rimz"],
            steps: json!([
                {
                    "kind": "input",
                    "offset_ms": 0,
                    "channel": {
                        "type": "hook",
                        "event": "UserPromptSubmit",
                        "payload": {
                            "session_id": "00000000-0000-4000-8000-000000003102",
                            "cwd": "/workspace/sample",
                            "prompt": "Inside RimZ."
                        }
                    }
                },
                {
                    "kind": "input",
                    "offset_ms": 1000,
                    "channel": {
                        "type": "transcript",
                        "path": "projects/sample/00000000-0000-4000-8000-000000003102.jsonl",
                        "rows": [
                            {
                                "type": "assistant",
                                "timestamp": "2026-10-15T12:00:01Z",
                                "cwd": "/workspace/sample",
                                "requestId": "req_3102",
                                "message": {
                                    "id": "msg_3102",
                                    "role": "assistant",
                                    "model": "claude-sonnet-4-6",
                                    "content": [{ "type": "text", "text": "Reply." }],
                                    "usage": {
                                        "input_tokens": 1000,
                                        "output_tokens": 200
                                    }
                                }
                            }
                        ]
                    }
                },
                {
                    "kind": "checkpoint",
                    "history_outside_rimz": false,
                    "history_stats": {
                        "sessions": 1,
                        "input": 1000,
                        "output": 200,
                        "cache_write": 0,
                        "cache_read": 0,
                        "cache_hit_pct": 0,
                        "usd_micros": 6000
                    }
                }
            ]),
        },
        // Project-origin negative: single in-workspace transcript with no out-of-scope control
        // leaves spend_project_origin untested.
        NegativeCase {
            name: "claude_single_workspace_no_out_of_scope_control",
            adapter: "claude",
            version: "2.1.300",
            scenario: "spend_project_origin",
            must_stay_untested: &["history.spend_project_origin"],
            steps: json!([
                {
                    "kind": "input",
                    "offset_ms": 0,
                    "channel": {
                        "type": "transcript",
                        "path": "projects/sample/00000000-0000-4000-8000-000000003103.jsonl",
                        "rows": [
                            {
                                "type": "assistant",
                                "timestamp": "2026-10-15T12:00:00Z",
                                "cwd": "/workspace/sample",
                                "requestId": "req_3103",
                                "message": {
                                    "id": "msg_3103",
                                    "role": "assistant",
                                    "model": "claude-sonnet-4-6",
                                    "content": [{ "type": "text", "text": "Only workspace." }],
                                    "usage": {
                                        "input_tokens": 1000,
                                        "output_tokens": 200
                                    }
                                }
                            }
                        ]
                    }
                },
                {
                    "kind": "checkpoint",
                    "history_stats": {
                        "sessions": 1,
                        "input": 1000,
                        "output": 200,
                        "cache_write": 0,
                        "cache_read": 0,
                        "cache_hit_pct": 0,
                        "usd_micros": 6000
                    },
                    "history_workspace_stats": {
                        "sessions": 1,
                        "input": 1000,
                        "output": 200,
                        "cache_write": 0,
                        "cache_read": 0,
                        "cache_hit_pct": 0,
                        "usd_micros": 6000
                    }
                }
            ]),
        },
        // Cache/pricing/timing negative: unpriced model without cache reads or timing.
        NegativeCase {
            name: "claude_unpriced_no_cache_no_timing",
            adapter: "claude",
            version: "2.1.300",
            scenario: "context_fill",
            must_stay_untested: &[
                "history.historical_cache_reads",
                "history.historical_cache_writes",
                "history.model_spend_dollars",
                "history.model_tokens_per_sec",
            ],
            steps: json!([
                {
                    "kind": "input",
                    "offset_ms": 0,
                    "channel": {
                        "type": "hook",
                        "event": "UserPromptSubmit",
                        "payload": {
                            "session_id": "00000000-0000-4000-8000-000000003104",
                            "cwd": "/workspace/sample",
                            "prompt": "Unpriced turn."
                        }
                    }
                },
                {
                    "kind": "input",
                    "offset_ms": 1000,
                    "channel": {
                        "type": "transcript",
                        "path": "projects/sample/00000000-0000-4000-8000-000000003104.jsonl",
                        "rows": [
                            {
                                "type": "assistant",
                                "timestamp": "2026-10-15T12:00:01Z",
                                "cwd": "/workspace/sample",
                                "requestId": "req_3104",
                                "message": {
                                    "id": "msg_3104",
                                    "role": "assistant",
                                    "model": "unpriced-test-model",
                                    "content": [{ "type": "text", "text": "Reply." }],
                                    "usage": {
                                        "input_tokens": 1000,
                                        "output_tokens": 200,
                                        "cache_creation_input_tokens": 500
                                    }
                                }
                            }
                        ]
                    }
                },
                {
                    "kind": "checkpoint",
                    "history_effort": {
                        "input": 1000,
                        "output": 200,
                        "cache_write": 500,
                        "cache_read": 0,
                        "display_total": 1700
                    },
                    "history_stats": {
                        "sessions": 1,
                        "input": 1500,
                        "output": 200,
                        "cache_write": 500,
                        "cache_read": 0,
                        "cache_hit_pct": 0,
                        "usd_micros": 0
                    },
                    "history_models": {
                        "unpriced-test-model": {
                            "tokens": 1700,
                            "usd_micros": 0
                        }
                    }
                }
            ]),
        },
        // Fast-mode negative: fast speed flag on claude-sonnet-4-6 (no fast multiplier: 1.0x ==
        // standard).
        NegativeCase {
            name: "claude_fast_flag_without_multiplier",
            adapter: "claude",
            version: "2.1.300",
            scenario: "fast_mode_toggle",
            must_stay_untested: &["history.fast_mode_pricing"],
            steps: json!([
                {
                    "kind": "input",
                    "offset_ms": 0,
                    "channel": {
                        "type": "transcript",
                        "path": "projects/sample/00000000-0000-4000-8000-000000003105.jsonl",
                        "rows": [
                            {
                                "type": "assistant",
                                "timestamp": "2026-10-15T12:00:00Z",
                                "cwd": "/workspace/sample",
                                "requestId": "req_3105_fast",
                                "message": {
                                    "id": "msg_3105_fast",
                                    "role": "assistant",
                                    "model": "claude-sonnet-4-6",
                                    "content": [{ "type": "text", "text": "Fast." }],
                                    "usage": {
                                        "input_tokens": 1000,
                                        "output_tokens": 200,
                                        "speed": "fast"
                                    }
                                }
                            },
                            {
                                "type": "assistant",
                                "timestamp": "2026-10-15T12:00:01Z",
                                "cwd": "/workspace/sample",
                                "requestId": "req_3105_std",
                                "message": {
                                    "id": "msg_3105_std",
                                    "role": "assistant",
                                    "model": "claude-sonnet-4-6",
                                    "content": [{ "type": "text", "text": "Standard." }],
                                    "usage": {
                                        "input_tokens": 1000,
                                        "output_tokens": 200,
                                        "speed": "standard"
                                    }
                                }
                            }
                        ]
                    }
                },
                {
                    "kind": "checkpoint",
                    "history_fast_pricing": {
                        "fast_entries": 1,
                        "standard_entries": 1,
                        "fast_usd_micros": 6000,
                        "fast_as_standard_usd_micros": 6000,
                        "standard_usd_micros": 6000
                    }
                }
            ]),
        },
        // Spend-dedup negative: two transcripts with distinct message/request ids drop no
        // duplicate.
        NegativeCase {
            name: "claude_distinct_entries_no_dedup",
            adapter: "claude",
            version: "2.1.300",
            scenario: "same_pane_fork",
            must_stay_untested: &["history.spend_dedup"],
            steps: json!([
                {
                    "kind": "input",
                    "offset_ms": 0,
                    "channel": {
                        "type": "transcript",
                        "path": "projects/sample/00000000-0000-4000-8000-000000003106.jsonl",
                        "rows": [
                            {
                                "type": "assistant",
                                "timestamp": "2026-10-15T12:00:00Z",
                                "cwd": "/workspace/sample",
                                "requestId": "req_unique_1",
                                "message": {
                                    "id": "msg_unique_1",
                                    "role": "assistant",
                                    "model": "claude-sonnet-4-6",
                                    "content": [{ "type": "text", "text": "Turn 1." }],
                                    "usage": {
                                        "input_tokens": 1000,
                                        "output_tokens": 200
                                    }
                                }
                            }
                        ]
                    }
                },
                {
                    "kind": "input",
                    "offset_ms": 1000,
                    "channel": {
                        "type": "transcript",
                        "path": "projects/sample/00000000-0000-4000-8000-000000003107.jsonl",
                        "rows": [
                            {
                                "type": "assistant",
                                "timestamp": "2026-10-15T12:00:01Z",
                                "cwd": "/workspace/sample",
                                "requestId": "req_unique_2",
                                "message": {
                                    "id": "msg_unique_2",
                                    "role": "assistant",
                                    "model": "claude-sonnet-4-6",
                                    "content": [{ "type": "text", "text": "Turn 2." }],
                                    "usage": {
                                        "input_tokens": 1000,
                                        "output_tokens": 200
                                    }
                                }
                            }
                        ]
                    }
                },
                {
                    "kind": "checkpoint",
                    "history_spend_dedup": {
                        "raw_entries": 2,
                        "counted_entries": 2,
                        "raw_tokens": 2400,
                        "counted_tokens": 2400
                    }
                }
            ]),
        },
        // Subagent spend negative: parent transcript only with no subagent companion leaves
        // subagent_historical_spend untested.
        NegativeCase {
            name: "claude_parent_only_no_subagent_spend",
            adapter: "claude",
            version: "2.1.300",
            scenario: "native_subagent",
            must_stay_untested: &["history.subagent_historical_spend"],
            steps: json!([
                {
                    "kind": "input",
                    "offset_ms": 0,
                    "channel": {
                        "type": "hook",
                        "event": "UserPromptSubmit",
                        "payload": {
                            "session_id": "00000000-0000-4000-8000-000000003108",
                            "cwd": "/workspace/sample",
                            "prompt": "Parent only."
                        }
                    }
                },
                {
                    "kind": "input",
                    "offset_ms": 1000,
                    "channel": {
                        "type": "transcript",
                        "path": "projects/sample/00000000-0000-4000-8000-000000003108.jsonl",
                        "rows": [
                            {
                                "type": "assistant",
                                "timestamp": "2026-10-15T12:00:01Z",
                                "cwd": "/workspace/sample",
                                "requestId": "req_parent_only",
                                "message": {
                                    "id": "msg_parent_only",
                                    "role": "assistant",
                                    "model": "claude-sonnet-4-6",
                                    "content": [{ "type": "text", "text": "No child." }],
                                    "usage": {
                                        "input_tokens": 1000,
                                        "output_tokens": 200
                                    }
                                }
                            }
                        ]
                    }
                },
                {
                    "kind": "checkpoint",
                    "history_subagent_spend": {
                        "stats_entries": 0,
                        "stats_tokens": 0,
                        "stats_usd_micros": 0,
                        "effort_subagents": 0,
                        "effort_tokens": 0
                    }
                }
            ]),
        },
        // Stats tool-counts negative: tool_progress transcript with zero tool_use blocks leaves
        // stats_tool_counts untested.
        NegativeCase {
            name: "claude_no_tool_calls_in_transcript",
            adapter: "claude",
            version: "2.1.300",
            scenario: "tool_progress",
            must_stay_untested: &["history.stats_tool_counts"],
            steps: json!([
                {
                    "kind": "input",
                    "offset_ms": 0,
                    "channel": {
                        "type": "transcript",
                        "path": "projects/sample/00000000-0000-4000-8000-000000003109.jsonl",
                        "rows": [
                            {
                                "type": "assistant",
                                "timestamp": "2026-10-15T12:00:00Z",
                                "cwd": "/workspace/sample",
                                "requestId": "req_3109",
                                "message": {
                                    "id": "msg_3109",
                                    "role": "assistant",
                                    "model": "claude-sonnet-4-6",
                                    "content": [{ "type": "text", "text": "Plain text." }],
                                    "usage": {
                                        "input_tokens": 1000,
                                        "output_tokens": 200
                                    }
                                }
                            }
                        ]
                    }
                },
                {
                    "kind": "checkpoint",
                    "history_stats": {
                        "sessions": 1,
                        "input": 1000,
                        "output": 200,
                        "cache_write": 0,
                        "cache_read": 0,
                        "cache_hit_pct": 0,
                        "usd_micros": 6000
                    }
                }
            ]),
        },
    ];

    for case in cases {
        let loaded = loaded_fixture(case.adapter, case.version, case.scenario, case.steps);
        let report = build_report(&[loaded]).unwrap_or_else(|err| {
            panic!("negative fixture `{}` failed to replay: {err}", case.name)
        });
        let adapter = report
            .adapters
            .iter()
            .find(|entry| entry.summary.kind == case.adapter)
            .unwrap();
        let scenario = &adapter.versions[0].scenarios[0];
        assert!(
            scenario.unmet.is_empty(),
            "negative fixture `{}` must match its own non-proving checkpoint: {:#?}",
            case.name,
            scenario.unmet
        );
        for element_id in case.must_stay_untested {
            assert_eq!(
                outcome_for(&report, case.adapter, element_id),
                &ElementOutcome::Untested,
                "negative fixture `{}` must leave `{element_id}` untested",
                case.name
            );
        }
    }
}

#[test]
fn replay_isolates_claude_host_managed_pricing() {
    let managed_dir = TempDir::new().unwrap();
    fs::write(
        managed_dir.path().join("managed-settings.json"),
        r#"{"modelPricing":{"multiplier":0.5}}"#,
    )
    .unwrap();
    let _managed_root =
        pricing::managed_pricing_isolation::with_root_override(managed_dir.path().to_path_buf());

    // Confirm the staged managed-settings override actually halves un-isolated Claude pricing on
    // both `parse_spend` and `local_context_refresh`.
    let probe_dir = TempDir::new().unwrap();
    let pricing_path = probe_dir.path().join("pricing.sqlite");
    seed_replay_pricing_cache(&pricing_path).unwrap();
    let prices = pricing::cached_book(&pricing_path);
    let transcript_path = probe_dir
        .path()
        .join("projects/sample/00000000-0000-4000-8000-000000003201.jsonl");
    fs::create_dir_all(transcript_path.parent().unwrap()).unwrap();
    let row = json!({
        "type": "assistant",
        "timestamp": "2026-10-15T12:00:00Z",
        "cwd": "/workspace/sample",
        "requestId": "req_3201",
        "message": {
            "id": "msg_3201",
            "role": "assistant",
            "model": "claude-sonnet-4-6",
            "content": [{ "type": "text", "text": "Reply." }],
            "usage": {
                "input_tokens": 1000,
                "output_tokens": 200
            }
        }
    });
    fs::write(&transcript_path, format!("{row}\n")).unwrap();

    let claude = definition_by_kind("claude").unwrap();
    let unisolated_parse = claude.parse_spend(&transcript_path, None, &prices);
    assert_eq!(unisolated_parse.entries.len(), 1);
    assert!(
        (unisolated_parse.entries[0].cost_usd - 0.003).abs() < 1e-9,
        "un-isolated parse_spend must observe the 0.5x managed multiplier ($0.003), got {}",
        unisolated_parse.entries[0].cost_usd
    );

    let login_env = BTreeMap::from([(
        "CLAUDE_CONFIG_DIR".to_owned(),
        probe_dir.path().to_string_lossy().into_owned(),
    )]);
    let unisolated_refresh = claude
        .local_context_refresh(
            RefreshTrigger::Tick,
            &LocalContextRefreshCtx {
                open_permission_since: None,
                prior_permission_settle: None,
                login_env: &login_env,
                agent_id: "00000000-0000-4000-8000-000000003201",
                model_hint: None,
                prior_session_name: None,
                prior_model_display_name: None,
                current_transcript_path: Some(transcript_path.to_str().unwrap()),
                prior_transcript_path: None,
                prior_transcript_stat: None,
                prior_spend_fold: None,
                prior_model_context_limits_key: None,
                shared_pricing_cache_path: &pricing_path,
            },
        )
        .expect("un-isolated Claude local_context_refresh produces cost");
    let unisolated_live_cost = unisolated_refresh
        .spend_fold
        .as_set()
        .expect("un-isolated local refresh has spend_fold")
        .total_usd;
    assert!(
        (unisolated_live_cost - 0.003).abs() < 1e-9,
        "un-isolated local_context_refresh spend_fold must observe the 0.5x managed multiplier ($0.003), got {unisolated_live_cost}"
    );

    // Inside `replay_sample`, both `history_effort.cost_usd_micros` (via
    // `slot_effort_breakdown_with_env`) and `history_stats.usd_micros` (via `walk_local` worker
    // threads) must ignore the host managed-settings overlay and resolve the full pinned rate
    // ($0.006 = 6000 micros).
    let loaded = loaded_fixture(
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
                        "session_id": "00000000-0000-4000-8000-000000003201",
                        "cwd": "/workspace/sample",
                        "prompt": "Check pricing isolation.",
                        "transcript_path": "{{provider_home}}/projects/sample/00000000-0000-4000-8000-000000003201.jsonl"
                    }
                }
            },
            {
                "kind": "input",
                "offset_ms": 1000,
                "channel": {
                    "type": "transcript",
                    "path": "projects/sample/00000000-0000-4000-8000-000000003201.jsonl",
                    "rows": [row]
                }
            },
            {
                "kind": "checkpoint",
                "history_effort": {
                    "input": 1000,
                    "output": 200,
                    "cache_write": 0,
                    "cache_read": 0,
                    "display_total": 1200,
                    "cost_usd_micros": 6000
                },
                "history_stats": {
                    "sessions": 1,
                    "input": 1000,
                    "output": 200,
                    "cache_write": 0,
                    "cache_read": 0,
                    "cache_hit_pct": 0,
                    "usd_micros": 6000
                }
            }
        ]),
    );
    let replayed = replay_sample(&loaded.sample).expect("claude replay succeeds");
    assert!(
        replayed.unmet.is_empty(),
        "replay must ignore host managed-settings pricing (expected 6000 micros): {:#?}",
        replayed.unmet
    );
}

#[test]
fn history_walk_refuses_ambient_env_adapters() {
    for adapter in ["kimi", "copilot"] {
        let loaded = loaded_fixture(
            adapter,
            "1.0.0",
            "outside_rimz_spend",
            json!([
                {
                    "kind": "input",
                    "offset_ms": 0,
                    "channel": {
                        "type": "file",
                        "path": "placeholder.txt",
                        "content": "staged"
                    }
                },
                {
                    "kind": "checkpoint",
                    "history_outside_rimz": true,
                    "history_stats": {
                        "sessions": 1,
                        "input": 100,
                        "output": 50,
                        "cache_write": 0,
                        "cache_read": 0,
                        "usd_micros": 0
                    }
                }
            ]),
        );
        let err = replay_sample(&loaded.sample).expect_err(&format!(
            "history walk must refuse ambient-env adapter `{adapter}`"
        ));
        assert!(
            err.contains("ambient") && err.contains(adapter),
            "refusal error for `{adapter}` should name ambient host paths and adapter, got: {err}"
        );
    }
}

#[test]
fn history_replay_is_deterministic_across_runs_and_shifted_years() {
    let base_steps = json!([
        {
            "kind": "input",
            "offset_ms": 0,
            "channel": {
                "type": "hook",
                "event": "UserPromptSubmit",
                "payload": {
                    "session_id": "019a0000-0000-7000-8000-000000003301",
                    "cwd": "/workspace/sample",
                    "prompt": "Deterministic history check."
                }
            }
        },
        {
            "kind": "input",
            "offset_ms": 1000,
            "channel": {
                "type": "session_file",
                "path": "sessions/2026/10/15/rollout-2026-10-15T12-00-00-019a0000-0000-7000-8000-000000003301.jsonl",
                "rows": [
                    {
                        "timestamp": "2026-10-15T12:00:00.000Z",
                        "type": "session_meta",
                        "payload": {
                            "id": "019a0000-0000-7000-8000-000000003301",
                            "timestamp": "2026-10-15T12:00:00.000Z",
                            "cwd": "/workspace/sample",
                            "originator": "codex_cli_rs",
                            "cli_version": "0.163.0"
                        }
                    },
                    {
                        "timestamp": "2026-10-15T12:00:01.000Z",
                        "type": "turn_context",
                        "payload": {
                            "cwd": "/workspace/sample",
                            "model": "gpt-5"
                        }
                    },
                    {
                        "timestamp": "2026-10-15T12:00:01.000Z",
                        "type": "event_msg",
                        "payload": {
                            "type": "token_count",
                            "info": {
                                "total_token_usage": {
                                    "input_tokens": 20000,
                                    "cached_input_tokens": 5000,
                                    "output_tokens": 1000,
                                    "reasoning_output_tokens": 200,
                                    "total_tokens": 21000
                                },
                                "last_token_usage": {
                                    "input_tokens": 20000,
                                    "cached_input_tokens": 5000,
                                    "output_tokens": 1000,
                                    "reasoning_output_tokens": 200,
                                    "total_tokens": 21000
                                },
                                "model_context_window": 200000
                            },
                            "rate_limits": null
                        }
                    }
                ]
            }
        },
        {
            "kind": "checkpoint",
            "history_effort": {
                "input": 15000,
                "output": 1000,
                "cache_write": 0,
                "cache_read": 5000,
                "display_total": 21000,
                "cost_usd_micros": 29375
            },
            "history_transcript_path": "sessions/2026/10/15/rollout-2026-10-15T12-00-00-019a0000-0000-7000-8000-000000003301.jsonl",
            "history_stats": {
                "sessions": 1,
                "input": 15000,
                "output": 1000,
                "cache_write": 0,
                "cache_read": 5000,
                "cache_hit_pct": 25,
                "usd_micros": 29375
            },
            "history_models": {
                "gpt-5": {
                    "tokens": 21000,
                    "usd_micros": 29375
                }
            }
        }
    ]);

    let baseline_sample = loaded_fixture("codex", "0.163.0", "context_fill", base_steps.clone());
    let first =
        render_report_json(&build_report(std::slice::from_ref(&baseline_sample)).unwrap()).unwrap();
    let second = render_report_json(&build_report(&[baseline_sample]).unwrap()).unwrap();
    assert_eq!(
        first, second,
        "repeated history report renders must be byte-identical"
    );

    for target_year in [2016u16, 2036u16] {
        let mut shifted_steps = base_steps.clone();
        let new_dash = format!("{target_year:04}-10-15");
        let new_slash = format!("{target_year:04}/10/15");
        shift_json_date_strings(
            &mut shifted_steps,
            "2026-10-15",
            &new_dash,
            "2026/10/15",
            &new_slash,
        );
        let raw = json!({
            "adapter": "codex",
            "version": "0.163.0",
            "scenario": "context_fill",
            "provenance": "synthetic",
            "citation": "docs/externals/agent-adapter/codex-reference.md — shifted-year determinism fixture",
            "clock_epoch": format!("{target_year:04}-10-15T12:00:00Z"),
            "workspace": "/workspace/sample",
            "steps": shifted_steps,
        });
        let shifted = LoadedSample {
            path: PathBuf::from(format!(
                "fixtures/codex/0.163.0/context_fill_{target_year}.json"
            )),
            sample: parse_sample(&raw.to_string()).unwrap(),
        };
        let shifted_report = build_report(&[shifted]).unwrap();
        let shifted_json = render_report_json(&shifted_report).unwrap();
        assert_eq!(
            shifted_json, first,
            "codex history fixture shifted to {target_year} must render identically to baseline"
        );
    }
}

#[test]
fn fast_mode_pricing_rejects_one_hour_cache_writes_on_unit_fast_multiplier() {
    let steps_with_standard_estimate = |fast_as_standard_usd_micros: u64| {
        json!([
            {
                "kind": "input",
                "offset_ms": 0,
                "channel": {
                    "type": "transcript",
                    "path": "projects/sample/00000000-0000-4000-8000-000000003401.jsonl",
                    "rows": [
                        {
                            "type": "assistant",
                            "timestamp": "2026-10-15T12:00:00Z",
                            "cwd": "/workspace/sample",
                            "requestId": "req_3401_fast",
                            "message": {
                                "id": "msg_3401_fast",
                                "role": "assistant",
                                "model": "claude-sonnet-4-6",
                                "content": [{ "type": "text", "text": "Fast 1h cache." }],
                                "usage": {
                                    "input_tokens": 1000,
                                    "output_tokens": 200,
                                    "cache_creation_input_tokens": 1000,
                                    "cache_creation": {
                                        "ephemeral_5m_input_tokens": 0,
                                        "ephemeral_1h_input_tokens": 1000
                                    },
                                    "speed": "fast"
                                }
                            }
                        },
                        {
                            "type": "assistant",
                            "timestamp": "2026-10-15T12:00:01Z",
                            "cwd": "/workspace/sample",
                            "requestId": "req_3401_std",
                            "message": {
                                "id": "msg_3401_std",
                                "role": "assistant",
                                "model": "claude-sonnet-4-6",
                                "content": [{ "type": "text", "text": "Standard 1h cache." }],
                                "usage": {
                                    "input_tokens": 1000,
                                    "output_tokens": 200,
                                    "cache_creation_input_tokens": 1000,
                                    "cache_creation": {
                                        "ephemeral_5m_input_tokens": 0,
                                        "ephemeral_1h_input_tokens": 1000
                                    },
                                    "speed": "standard"
                                }
                            }
                        }
                    ]
                }
            },
            {
                "kind": "checkpoint",
                "history_fast_pricing": {
                    "fast_entries": 1,
                    "standard_entries": 1,
                    "fast_usd_micros": 12000,
                    "fast_as_standard_usd_micros": fast_as_standard_usd_micros,
                    "standard_usd_micros": 12000
                }
            }
        ])
    };

    // An understated 5-minute reprice (9750) must be rejected against the true 1-hour standard
    // rate (12000) and never observe fast-mode pricing.
    let understated = loaded_fixture(
        "claude",
        "2.1.300",
        "fast_mode_toggle",
        steps_with_standard_estimate(9750),
    );
    let understated_report = build_report(&[understated]).expect("1h cache fixture replays");
    let claude_under = understated_report
        .adapters
        .iter()
        .find(|entry| entry.summary.kind == "claude")
        .unwrap();
    assert_eq!(
        claude_under.versions[0].scenarios[0].unmet.len(),
        1,
        "5-minute standard reprice must not match a 1-hour cache-write entry"
    );
    assert_eq!(
        claude_under.versions[0].scenarios[0].unmet[0]
            .projected
            .history_fast_pricing
            .map(|fp| fp.fast_as_standard_usd_micros),
        Some(12000)
    );
    assert_eq!(
        outcome_for(&understated_report, "claude", "history.fast_mode_pricing"),
        &ElementOutcome::Untested,
        "1-hour cache writes on a 1.0x fast model must not observe fast-mode pricing"
    );

    // The honest checkpoint matches replay cleanly and stays untested because fast == standard.
    let honest = loaded_fixture(
        "claude",
        "2.1.300",
        "fast_mode_toggle",
        steps_with_standard_estimate(12000),
    );
    let honest_report = build_report(&[honest]).expect("honest 1h cache fixture replays");
    let claude_honest = honest_report
        .adapters
        .iter()
        .find(|entry| entry.summary.kind == "claude")
        .unwrap();
    assert!(
        claude_honest.versions[0].scenarios[0].unmet.is_empty(),
        "honest 1-hour cache checkpoint must match replay: {:?}",
        claude_honest.versions[0].scenarios[0].unmet
    );
    assert_eq!(
        outcome_for(&honest_report, "claude", "history.fast_mode_pricing"),
        &ElementOutcome::Untested
    );
}

#[test]
fn fast_mode_pricing_rejects_codex_billed_split_difference_without_explicit_cache_read_price() {
    // Model row omits `cache_read_input_token_cost`, so Codex bills cached input at the input
    // rate via `codex_billed_split`, where a list-rate reprice would discount cache reads to 0.1x
    // input. With a 1.0x fast multiplier, billed cost equals standard Codex cost (35000).
    let prices_without_cache_read = r#"{"gpt-5":{"input_cost_per_token":0.00000125,"output_cost_per_token":0.00001,"max_input_tokens":272000}}"#;
    let steps_with_standard_estimate = |fast_as_standard_usd_micros: u64| {
        json!([
            {
                "kind": "input",
                "offset_ms": 0,
                "channel": {
                    "type": "session_file",
                    "path": "sessions/2026/10/15/rollout-2026-10-15T12-00-00-019a0000-0000-7000-8000-000000003402.jsonl",
                    "rows": [
                        {
                            "timestamp": "2026-10-15T12:00:00.000Z",
                            "type": "session_meta",
                            "payload": {
                                "id": "019a0000-0000-7000-8000-000000003402",
                                "timestamp": "2026-10-15T12:00:00.000Z",
                                "cwd": "/workspace/sample",
                                "originator": "codex_cli_rs",
                                "cli_version": "0.163.0"
                            }
                        },
                        {
                            "timestamp": "2026-10-15T12:00:00.100Z",
                            "type": "turn_context",
                            "payload": {
                                "cwd": "/workspace/sample",
                                "model": "gpt-5"
                            }
                        },
                        {
                            "timestamp": "2026-10-15T12:00:00.200Z",
                            "type": "event_msg",
                            "payload": {
                                "type": "thread_settings_applied",
                                "thread_settings": {
                                    "service_tier": "fast"
                                }
                            }
                        },
                        {
                            "timestamp": "2026-10-15T12:00:01.000Z",
                            "type": "event_msg",
                            "payload": {
                                "type": "token_count",
                                "info": {
                                    "total_token_usage": {
                                        "input_tokens": 20000,
                                        "cached_input_tokens": 10000,
                                        "output_tokens": 1000,
                                        "total_tokens": 21000
                                    },
                                    "last_token_usage": {
                                        "input_tokens": 20000,
                                        "cached_input_tokens": 10000,
                                        "output_tokens": 1000,
                                        "total_tokens": 21000
                                    }
                                },
                                "rate_limits": null
                            }
                        },
                        {
                            "timestamp": "2026-10-15T12:00:01.500Z",
                            "type": "event_msg",
                            "payload": {
                                "type": "thread_settings_applied",
                                "thread_settings": {
                                    "service_tier": "standard"
                                }
                            }
                        },
                        {
                            "timestamp": "2026-10-15T12:00:02.000Z",
                            "type": "event_msg",
                            "payload": {
                                "type": "token_count",
                                "info": {
                                    "total_token_usage": {
                                        "input_tokens": 40000,
                                        "cached_input_tokens": 20000,
                                        "output_tokens": 2000,
                                        "total_tokens": 42000
                                    },
                                    "last_token_usage": {
                                        "input_tokens": 20000,
                                        "cached_input_tokens": 10000,
                                        "output_tokens": 1000,
                                        "total_tokens": 21000
                                    }
                                },
                                "rate_limits": null
                            }
                        }
                    ]
                }
            },
            {
                "kind": "checkpoint",
                "history_fast_pricing": {
                    "fast_entries": 1,
                    "standard_entries": 1,
                    "fast_usd_micros": 35000,
                    "fast_as_standard_usd_micros": fast_as_standard_usd_micros,
                    "standard_usd_micros": 35000
                }
            }
        ])
    };

    let understated = loaded_fixture(
        "codex",
        "0.163.0",
        "fast_mode_toggle",
        steps_with_standard_estimate(23750),
    );
    let understated_report = build_report_with_prices(&[understated], prices_without_cache_read)
        .expect("codex billed-split fixture replays");
    let codex_under = understated_report
        .adapters
        .iter()
        .find(|entry| entry.summary.kind == "codex")
        .unwrap();
    assert_eq!(
        codex_under.versions[0].scenarios[0].unmet.len(),
        1,
        "discounted list-rate reprice must not match Codex uncached-fallback billing"
    );
    assert_eq!(
        codex_under.versions[0].scenarios[0].unmet[0]
            .projected
            .history_fast_pricing
            .map(|fp| fp.fast_as_standard_usd_micros),
        Some(35000)
    );
    assert_eq!(
        outcome_for(&understated_report, "codex", "history.fast_mode_pricing"),
        &ElementOutcome::Untested,
        "Codex billed-split difference alone must not observe fast-mode pricing"
    );

    let honest = loaded_fixture(
        "codex",
        "0.163.0",
        "fast_mode_toggle",
        steps_with_standard_estimate(35000),
    );
    let honest_report = build_report_with_prices(&[honest], prices_without_cache_read)
        .expect("honest codex billed-split fixture replays");
    let codex_honest = honest_report
        .adapters
        .iter()
        .find(|entry| entry.summary.kind == "codex")
        .unwrap();
    assert!(
        codex_honest.versions[0].scenarios[0].unmet.is_empty(),
        "honest Codex standard reprice must match replay: {:?}",
        codex_honest.versions[0].scenarios[0].unmet
    );
    assert_eq!(
        outcome_for(&honest_report, "codex", "history.fast_mode_pricing"),
        &ElementOutcome::Untested
    );
}

#[test]
fn readable_messages_rejects_session_without_recorded_transcript_path() {
    let sample = loaded_fixture(
        "claude",
        "2.1.300",
        "tool_progress",
        json!([
            {
                "kind": "input",
                "offset_ms": 0,
                "channel": {
                    "type": "hook",
                    "event": "SessionStart",
                    "payload": {
                        "session_id": "00000000-0000-4000-8000-000000003403",
                        "cwd": "/workspace/sample",
                        "source": "startup"
                    }
                }
            },
            {
                "kind": "input",
                "offset_ms": 500,
                "channel": {
                    "type": "hook",
                    "event": "UserPromptSubmit",
                    "payload": {
                        "session_id": "00000000-0000-4000-8000-000000003403",
                        "cwd": "/workspace/sample",
                        "prompt": "Read without recorded transcript path."
                    }
                }
            },
            {
                "kind": "input",
                "offset_ms": 1000,
                "channel": {
                    "type": "transcript",
                    "path": "projects/sample/00000000-0000-4000-8000-000000003403.jsonl",
                    "rows": [
                        {
                            "type": "user",
                            "timestamp": "2026-10-15T12:00:00Z",
                            "cwd": "/workspace/sample",
                            "message": {
                                "role": "user",
                                "content": "Read without recorded transcript path."
                            }
                        },
                        {
                            "type": "assistant",
                            "timestamp": "2026-10-15T12:00:01Z",
                            "cwd": "/workspace/sample",
                            "requestId": "req_3403",
                            "message": {
                                "id": "msg_3403",
                                "role": "assistant",
                                "model": "claude-sonnet-4-6",
                                "content": [{ "type": "text", "text": "Done." }],
                                "usage": {
                                    "input_tokens": 1000,
                                    "output_tokens": 100
                                }
                            }
                        }
                    ]
                }
            },
            {
                "kind": "checkpoint",
                "history_messages": [
                    { "role": "user", "text": "Read without recorded transcript path." },
                    { "role": "assistant", "text": "Done." }
                ]
            }
        ]),
    );
    let report = build_report(&[sample]).expect("unrecorded-path fixture replays");
    let claude = report
        .adapters
        .iter()
        .find(|entry| entry.summary.kind == "claude")
        .unwrap();
    assert_eq!(
        claude.versions[0].scenarios[0].unmet.len(),
        1,
        "missing recorded transcript_path must leave history_messages unmet"
    );
    assert_eq!(
        claude.versions[0].scenarios[0].unmet[0]
            .projected
            .history_messages,
        None
    );
    assert_eq!(
        outcome_for(&report, "claude", "history.replay_readable_messages"),
        &ElementOutcome::Untested,
        "session without recorded transcript_path must not observe readable history messages"
    );
}

#[test]
fn transcript_path_discovery_rejects_missing_file_from_path_building_adapter() {
    let sample = loaded_fixture(
        "copilot",
        "1.0.0",
        "context_fill",
        json!([
            {
                "kind": "input",
                "offset_ms": 0,
                "channel": {
                    "type": "hook",
                    "event": "sessionStart",
                    "payload": {
                        "sessionId": "00000000-0000-4000-8000-000000003404",
                        "cwd": "/workspace/sample",
                        "source": "startup"
                    }
                }
            },
            {
                "kind": "checkpoint",
                "history_transcript_path": "session-state/00000000-0000-4000-8000-000000003404/events.jsonl"
            }
        ]),
    );
    let report = build_report(&[sample]).expect("missing-file copilot fixture replays");
    let copilot = report
        .adapters
        .iter()
        .find(|entry| entry.summary.kind == "copilot")
        .unwrap();
    assert_eq!(
        copilot.versions[0].scenarios[0].unmet.len(),
        1,
        "path built for a missing transcript file must leave history_transcript_path unmet"
    );
    assert_eq!(
        copilot.versions[0].scenarios[0].unmet[0]
            .projected
            .history_transcript_path,
        None
    );
    assert_eq!(
        outcome_for(&report, "copilot", "history.replay_finds_transcript"),
        &ElementOutcome::Untested,
        "uncreated transcript path must not observe transcript discovery"
    );
}

#[test]
fn unpriced_cache_writes_beside_priced_tokens_do_not_observe_cache_write_pricing() {
    let sample = loaded_fixture(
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
                        "session_id": "00000000-0000-4000-8000-000000003405",
                        "cwd": "/workspace/sample",
                        "prompt": "Mix priced non-cache turn with unpriced cache writes."
                    }
                }
            },
            {
                "kind": "input",
                "offset_ms": 2000,
                "channel": {
                    "type": "transcript",
                    "path": "projects/sample/00000000-0000-4000-8000-000000003405.jsonl",
                    "rows": [
                        {
                            "type": "assistant",
                            "timestamp": "2026-10-15T12:00:01Z",
                            "cwd": "/workspace/sample",
                            "requestId": "req_3405a",
                            "message": {
                                "id": "msg_3405a",
                                "role": "assistant",
                                "model": "claude-sonnet-4-6",
                                "content": [{ "type": "text", "text": "Priced turn." }],
                                "usage": {
                                    "input_tokens": 1000,
                                    "output_tokens": 200
                                }
                            }
                        },
                        {
                            "type": "assistant",
                            "timestamp": "2026-10-15T12:00:02Z",
                            "cwd": "/workspace/sample",
                            "requestId": "req_3405b",
                            "message": {
                                "id": "msg_3405b",
                                "role": "assistant",
                                "model": "unpriced-cache-write-model",
                                "content": [{ "type": "text", "text": "Unpriced cache write." }],
                                "usage": {
                                    "input_tokens": 100,
                                    "output_tokens": 50,
                                    "cache_creation_input_tokens": 500
                                }
                            }
                        }
                    ]
                }
            },
            {
                "kind": "checkpoint",
                "history_effort": {
                    "input": 1100,
                    "output": 250,
                    "cache_write": 500,
                    "cache_read": 0,
                    "display_total": 1850,
                    "cost_usd_micros": 6000
                },
                "history_stats": {
                    "sessions": 1,
                    "input": 1600,
                    "output": 250,
                    "cache_write": 500,
                    "cache_read": 0,
                    "cache_hit_pct": 0,
                    "usd_micros": 6000
                }
            }
        ]),
    );
    let report = build_report(&[sample]).expect("unpriced cache-write fixture replays");
    let claude = report
        .adapters
        .iter()
        .find(|entry| entry.summary.kind == "claude")
        .unwrap();
    assert!(
        claude.versions[0].scenarios[0].unmet.is_empty(),
        "checkpoint must match projected totals: {:#?}",
        claude.versions[0].scenarios[0].unmet
    );
    assert_eq!(
        outcome_for(&report, "claude", "history.historical_cache_writes"),
        &ElementOutcome::Untested,
        "unpriced cache writes beside positive total dollars must not observe historical_cache_writes"
    );
}

#[test]
fn fleet_only_tool_counts_without_model_or_provider_rows_do_not_observe_stats_tool_counts() {
    let sample = loaded_fixture(
        "claude",
        "2.1.300",
        "tool_progress",
        json!([
            {
                "kind": "input",
                "offset_ms": 1000,
                "channel": {
                    "type": "transcript",
                    "path": "projects/sample/00000000-0000-4000-8000-000000003406.jsonl",
                    "rows": [
                        {
                            "type": "assistant",
                            "timestamp": "2026-10-15T12:00:01Z",
                            "cwd": "/workspace/sample",
                            "costUSD": 0.01,
                            "requestId": "req_3406",
                            "message": {
                                "id": "msg_3406",
                                "role": "assistant",
                                "content": [
                                    { "type": "tool_use", "id": "tu_1", "name": "Read", "input": {} }
                                ],
                                "usage": {
                                    "input_tokens": 1000,
                                    "output_tokens": 200
                                }
                            }
                        }
                    ]
                }
            },
            {
                "kind": "checkpoint",
                "history_stats": {
                    "sessions": 1,
                    "input": 1000,
                    "output": 200,
                    "cache_write": 0,
                    "cache_read": 0,
                    "cache_hit_pct": 0,
                    "usd_micros": 10000,
                    "tool_calls": 1,
                    "tools": { "Read": 1 }
                }
            }
        ]),
    );
    let report = build_report(&[sample]).expect("modelless tool-count fixture replays");
    let claude = report
        .adapters
        .iter()
        .find(|entry| entry.summary.kind == "claude")
        .unwrap();
    assert!(
        claude.versions[0].scenarios[0].unmet.is_empty(),
        "checkpoint must match projected fleet tool counts: {:#?}",
        claude.versions[0].scenarios[0].unmet
    );
    assert_eq!(
        outcome_for(&report, "claude", "history.stats_tool_counts"),
        &ElementOutcome::Untested,
        "fleet-only tool counts without named model and provider breakdowns must not observe stats_tool_counts"
    );

    // Even when the checkpoint asserts `history_models` and `history_providers`, an unnamed `""`
    // model bucket has no named model row and must still leave `history.stats_tool_counts`
    // untested.
    let mut with_unnamed_model = loaded_fixture(
        "claude",
        "2.1.300",
        "tool_progress",
        json!([
            {
                "kind": "input",
                "offset_ms": 1000,
                "channel": {
                    "type": "transcript",
                    "path": "projects/sample/00000000-0000-4000-8000-000000003406.jsonl",
                    "rows": [
                        {
                            "type": "assistant",
                            "timestamp": "2026-10-15T12:00:01Z",
                            "cwd": "/workspace/sample",
                            "costUSD": 0.01,
                            "requestId": "req_3406",
                            "message": {
                                "id": "msg_3406",
                                "role": "assistant",
                                "content": [
                                    { "type": "tool_use", "id": "tu_1", "name": "Read", "input": {} }
                                ],
                                "usage": {
                                    "input_tokens": 1000,
                                    "output_tokens": 200
                                }
                            }
                        }
                    ]
                }
            },
            {
                "kind": "checkpoint",
                "history_stats": {
                    "sessions": 1,
                    "input": 1000,
                    "output": 200,
                    "cache_write": 0,
                    "cache_read": 0,
                    "cache_hit_pct": 0,
                    "usd_micros": 10000,
                    "tool_calls": 1,
                    "tools": { "Read": 1 }
                },
                "history_models": {
                    "": {
                        "tokens": 1200,
                        "usd_micros": 10000,
                        "tool_calls": 1,
                        "tools": { "Read": 1 }
                    }
                },
                "history_providers": {
                    "claude": {
                        "sessions": 1,
                        "tokens": 1200,
                        "usd_micros": 10000,
                        "tool_calls": 1,
                        "tools": { "Read": 1 }
                    }
                }
            }
        ]),
    );
    with_unnamed_model.path = PathBuf::from("fixtures/claude/2.1.300/tool_progress_unnamed.json");
    let unnamed_report =
        build_report(&[with_unnamed_model]).expect("unnamed-model tool-count fixture replays");
    let claude_unnamed = unnamed_report
        .adapters
        .iter()
        .find(|entry| entry.summary.kind == "claude")
        .unwrap();
    assert!(
        claude_unnamed.versions[0].scenarios[0].unmet.is_empty(),
        "unnamed-model checkpoint must match projected stats, models, and providers: {:#?}",
        claude_unnamed.versions[0].scenarios[0].unmet
    );
    assert_eq!(
        outcome_for(&unnamed_report, "claude", "history.stats_tool_counts"),
        &ElementOutcome::Untested,
        "unnamed model bucket must not observe stats_tool_counts"
    );
}

#[test]
fn model_only_tokens_per_sec_without_positive_provider_rate_does_not_observe_tokens_per_sec() {
    let sample = loaded_fixture(
        "claude",
        "2.1.300",
        "context_fill",
        json!([
            {
                "kind": "input",
                "offset_ms": 603000,
                "channel": {
                    "type": "transcript",
                    "path": "projects/sample/00000000-0000-4000-8000-000000003407.jsonl",
                    "rows": [
                        {
                            "type": "user",
                            "timestamp": "2026-10-15T12:00:00Z",
                            "cwd": "/workspace/sample",
                            "message": { "role": "user", "content": "Fast reply." }
                        },
                        {
                            "type": "assistant",
                            "timestamp": "2026-10-15T12:00:01Z",
                            "cwd": "/workspace/sample",
                            "requestId": "req_3407a",
                            "message": {
                                "id": "msg_3407a",
                                "role": "assistant",
                                "model": "claude-sonnet-4-6",
                                "content": [{ "type": "text", "text": "Fast." }],
                                "usage": { "input_tokens": 1000, "output_tokens": 100 }
                            }
                        },
                        {
                            "type": "user",
                            "timestamp": "2026-10-15T12:00:02Z",
                            "cwd": "/workspace/sample",
                            "message": { "role": "user", "content": "Slow reply 1." }
                        },
                        {
                            "type": "assistant",
                            "timestamp": "2026-10-15T12:05:02Z",
                            "cwd": "/workspace/sample",
                            "requestId": "req_3407b",
                            "message": {
                                "id": "msg_3407b",
                                "role": "assistant",
                                "model": "claude-opus-4-6",
                                "content": [{ "type": "text", "text": "Slow 1." }],
                                "usage": { "input_tokens": 1000, "output_tokens": 100 }
                            }
                        },
                        {
                            "type": "user",
                            "timestamp": "2026-10-15T12:05:03Z",
                            "cwd": "/workspace/sample",
                            "message": { "role": "user", "content": "Slow reply 2." }
                        },
                        {
                            "type": "assistant",
                            "timestamp": "2026-10-15T12:10:03Z",
                            "cwd": "/workspace/sample",
                            "requestId": "req_3407c",
                            "message": {
                                "id": "msg_3407c",
                                "role": "assistant",
                                "model": "claude-opus-4-6",
                                "content": [{ "type": "text", "text": "Slow 2." }],
                                "usage": { "input_tokens": 1000, "output_tokens": 100 }
                            }
                        }
                    ]
                }
            },
            {
                "kind": "checkpoint",
                "history_models": {
                    "claude-opus-4-6": {
                        "tokens": 2200,
                        "usd_micros": 15000,
                        "tokens_per_sec": 0
                    },
                    "claude-sonnet-4-6": {
                        "tokens": 1100,
                        "usd_micros": 4500,
                        "tokens_per_sec": 100
                    }
                }
            }
        ]),
    );
    let report = build_report(std::slice::from_ref(&sample))
        .expect("model-only tokens_per_sec fixture replays");
    let claude = report
        .adapters
        .iter()
        .find(|entry| entry.summary.kind == "claude")
        .unwrap();
    assert!(
        claude.versions[0].scenarios[0].unmet.is_empty(),
        "checkpoint must match projected model rows: {:#?}",
        claude.versions[0].scenarios[0].unmet
    );
    assert_eq!(
        outcome_for(&report, "claude", "history.model_tokens_per_sec"),
        &ElementOutcome::Untested,
        "model-only tokens_per_sec without a positive provider breakdown rate must not observe model_tokens_per_sec"
    );

    // Even when `history_providers` is asserted alongside `history_models`, a zero provider rate
    // must still leave `history.model_tokens_per_sec` untested.
    let mut with_zero_provider_rate = sample;
    let crate::agents::samples::Step::Checkpoint(checkpoint) =
        with_zero_provider_rate.sample.steps.last_mut().unwrap()
    else {
        panic!("expected checkpoint");
    };
    checkpoint.history_providers = Some(BTreeMap::from([(
        "claude".to_owned(),
        crate::agents::samples::CheckpointHistoryProvider {
            sessions: 1,
            tokens: 3_300,
            usd_micros: 19_500,
            tokens_per_sec: Some(0),
            tool_calls: 0,
            tools: BTreeMap::new(),
        },
    )]));
    let zero_provider_report = build_report(&[with_zero_provider_rate])
        .expect("zero-provider-rate tokens_per_sec fixture replays");
    let claude_zero = zero_provider_report
        .adapters
        .iter()
        .find(|entry| entry.summary.kind == "claude")
        .unwrap();
    assert!(
        claude_zero.versions[0].scenarios[0].unmet.is_empty(),
        "zero-provider-rate checkpoint must match projected provider row: {:#?}",
        claude_zero.versions[0].scenarios[0].unmet
    );
    assert_eq!(
        outcome_for(
            &zero_provider_report,
            "claude",
            "history.model_tokens_per_sec"
        ),
        &ElementOutcome::Untested,
        "zero provider tokens_per_sec must not observe model_tokens_per_sec"
    );
}
