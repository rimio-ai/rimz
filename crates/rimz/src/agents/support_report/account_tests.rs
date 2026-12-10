//! Test-path bridge from sample replay to [`crate::sidebar::refresh::replay`] plus account replay
//! tests.
//!
//! Kept in a `*_tests.rs` file so `cargo xtask invariants`'s
//! `ensure_agents_do_not_depend_on_sidebar` gate keeps `collector.rs` free of any `crate::sidebar`
//! import while replay tests still drive the real production sidebar account fold.

use std::collections::BTreeMap;
use std::path::PathBuf;

use jiff::{SignedDuration, Timestamp};
use serde_json::json;

use crate::RuntimePaths;
use crate::agents::credits::http_replay::CapturedHttp;
use crate::agents::definition::AgentDefinition;
use crate::agents::samples::{
    CapturedProbe, ChannelInput, Checkpoint, CheckpointAccountCapacity, CheckpointAccountPlan,
    CheckpointAccountWindow, InputStep, LoadedSample, Provenance, Sample, Step, corpus,
    validate_sample,
};
use crate::agents::support_report::collector::replay_sample;
use crate::agents::support_report::{ElementOutcome, build_report, render_report_json};
use crate::proc::replay::CapturedSubprocess;
use crate::proc::testkit::spawn_count;
use crate::store::snapshot::SidebarSnapshot;

/// Adapters whose account probes read ambient process env (`std::env`) outside `login_env`.
/// Replay refuses them on account assertions rather than probing host state.
const AMBIENT_ENV_ADAPTERS: &[&str] = &["opencode", "amp", "copilot", "kimi"];

/// Captured subprocess and HTTP probe responses accumulated during one sample replay.
/// A later `probe_response` for the same request key replaces the earlier one.
#[derive(Clone, Debug, Default)]
pub(super) struct ReplayProbeCapture {
    pub(super) subprocess: BTreeMap<(String, Vec<String>), CapturedSubprocess>,
    pub(super) http: BTreeMap<String, CapturedHttp>,
}

impl ReplayProbeCapture {
    pub(super) fn record(&mut self, probe: &CapturedProbe) {
        match probe {
            CapturedProbe::Subprocess {
                program,
                args,
                exit_code,
                stdout,
                stderr,
            } => {
                self.subprocess.insert(
                    (program.clone(), args.clone()),
                    CapturedSubprocess {
                        exit_code: *exit_code,
                        stdout: stdout.as_bytes().to_vec(),
                        stderr: stderr.as_bytes().to_vec(),
                    },
                );
            }
            CapturedProbe::Http { url, status, body } => {
                self.http.insert(
                    url.clone(),
                    CapturedHttp {
                        status: *status,
                        body: body.clone(),
                    },
                );
            }
        }
    }
}

/// Account fields projected from the folded [`crate::sidebar::refresh::replay::ReplayAccountView`].
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub(super) struct ProjectedAccount {
    pub(super) account_id: Option<String>,
    pub(super) account_plan: Option<CheckpointAccountPlan>,
    pub(super) account_windows: Option<Vec<CheckpointAccountWindow>>,
    pub(super) account_capacity: Option<CheckpointAccountCapacity>,
}

/// Fold `agent`'s account state through the production sidebar chain at `checkpoint_time` under
/// thread-local clock, subprocess, and HTTP replay guards.
pub(super) fn fold_account_for_replay(
    agent: &AgentDefinition,
    snapshot: &SidebarSnapshot,
    runtime: &RuntimePaths,
    login_env: &BTreeMap<String, String>,
    captures: &ReplayProbeCapture,
    clock_epoch: Timestamp,
    checkpoint_time: Timestamp,
) -> Result<ProjectedAccount, String> {
    let spec = agent.spec();
    if AMBIENT_ENV_ADAPTERS.contains(&spec.kind) {
        return Err(format!(
            "account replay refuses ambient-env adapter `{}` without calling its probes",
            spec.kind
        ));
    }

    let _clock = crate::utils::time::pin_clock(checkpoint_time);
    let _subproc = crate::proc::replay::enter(captures.subprocess.clone());
    let _http = crate::agents::credits::http_replay::enter(captures.http.clone());

    let view = crate::sidebar::refresh::replay::fold_account_at(
        snapshot,
        runtime,
        spec.kind,
        login_env,
        checkpoint_time,
    );

    let account_id = view
        .record
        .as_ref()
        .and_then(|record| record.account.as_ref())
        .and_then(|account| account.account_id.as_deref())
        .and_then(crate::agents::payload::non_empty_trimmed);

    let account_plan = view
        .panel
        .as_ref()
        .filter(|panel| {
            !panel.undecided
                && !matches!(panel.entitlement, crate::agents::Entitlement::Lapsed { .. })
        })
        .and_then(|panel| panel.plan.as_ref())
        .map(|plan| CheckpointAccountPlan {
            tier: plan.tier.clone(),
            name: plan.name.clone(),
            label: spec.plan_label.format(&plan.tier, plan.name.as_deref()),
        });

    let account_windows = view.panel.as_ref().map(|panel| {
        panel
            .windows
            .iter()
            .filter(|window| !window.lifted)
            .map(|window| CheckpointAccountWindow {
                duration_mins: window.duration_mins,
                scope: window.scope.as_ref().map(|scope| scope.id.clone()),
                used_percentage: window.used_percentage,
                resets_at_offset_ms: window
                    .resets_at
                    .map(|ts| ts.as_millisecond() - clock_epoch.as_millisecond()),
            })
            .collect()
    });

    let account_capacity = account_plan
        .as_ref()
        .and_then(|plan| {
            crate::agents::resolve_plan_capacity(
                spec.kind,
                &plan.tier,
                &crate::config::AccountCapacityOverrides::default(),
                checkpoint_time,
                &jiff::tz::TimeZone::UTC,
            )
        })
        .map(|cap| CheckpointAccountCapacity {
            key: cap.key.to_owned(),
            units: cap.units,
            unit: cap.unit.to_owned(),
        });

    Ok(ProjectedAccount {
        account_id,
        account_plan,
        account_windows,
        account_capacity,
    })
}

const FIVE_HOUR_RESET_OFFSET_MS: i64 = 10_800_000;
const WEEKLY_RESET_OFFSET_MS: i64 = 432_000_000;
const UPDATED_FIVE_HOUR_RESET_OFFSET_MS: i64 = 14_400_000;
const UPDATED_WEEKLY_RESET_OFFSET_MS: i64 = 435_600_000;

fn loaded(sample: Sample) -> LoadedSample {
    validate_sample(&sample).expect("test sample validates");
    LoadedSample {
        path: PathBuf::from(format!(
            "tests/samples/{}/{}/{}.json",
            sample.adapter, sample.version, sample.scenario
        )),
        sample,
    }
}

fn outcome_for<'a>(
    report: &'a crate::agents::support_report::SupportReport,
    adapter: &str,
    element_id: &str,
) -> &'a ElementOutcome {
    let adapter_report = report
        .adapters
        .iter()
        .find(|entry| entry.summary.kind == adapter)
        .expect("adapter report present");
    let version_report = adapter_report
        .versions
        .first()
        .expect("version report present");
    version_report
        .elements
        .0
        .iter()
        .find_map(|(id, outcome)| (*id == element_id).then_some(outcome))
        .expect("element outcome present")
}

fn codex_account_status_sample(clock_epoch: Timestamp) -> Sample {
    let five_hour_reset = clock_epoch + SignedDuration::from_millis(FIVE_HOUR_RESET_OFFSET_MS);
    let weekly_reset = clock_epoch + SignedDuration::from_millis(WEEKLY_RESET_OFFSET_MS);
    let updated_five_hour_reset =
        clock_epoch + SignedDuration::from_millis(UPDATED_FIVE_HOUR_RESET_OFFSET_MS);
    let updated_weekly_reset =
        clock_epoch + SignedDuration::from_millis(UPDATED_WEEKLY_RESET_OFFSET_MS);

    Sample {
        adapter: "codex".to_owned(),
        version: "0.118.0".to_owned(),
        scenario: "account_status".to_owned(),
        provenance: Provenance::Synthetic,
        citation: "hand-written codex auth.json + wham/usage fixture for account replay".to_owned(),
        clock_epoch,
        workspace: "/workspace/sample".to_owned(),
        steps: vec![
            Step::Input(InputStep {
                offset_ms: 0,
                channel: ChannelInput::File {
                    path: "auth.json".to_owned(),
                    content: json!({
                        "auth_mode": "chatgpt",
                        "tokens": {
                            "access_token": "tok-sample",
                            "account_id": "acct-codex-1"
                        }
                    })
                    .to_string(),
                },
            }),
            Step::Input(InputStep {
                offset_ms: 1_000,
                channel: ChannelInput::ProbeResponse {
                    response: CapturedProbe::Http {
                        url: "https://chatgpt.com/backend-api/wham/usage".to_owned(),
                        status: 200,
                        body: json!({
                            "plan_type": "plus",
                            "rate_limit": {
                                "primary_window": {
                                    "used_percent": 22.0,
                                    "reset_at": five_hour_reset.as_second(),
                                    "limit_window_seconds": 18_000
                                },
                                "secondary_window": {
                                    "used_percent": 41.0,
                                    "reset_at": weekly_reset.as_second(),
                                    "limit_window_seconds": 604_800
                                }
                            }
                        })
                        .to_string(),
                    },
                },
            }),
            Step::Checkpoint(Box::new(Checkpoint {
                offset_ms: Some(10_000),
                account_id: Some("acct-codex-1".to_owned()),
                account_plan: Some(CheckpointAccountPlan {
                    tier: "plus".to_owned(),
                    name: None,
                    label: "ChatGPT Plus".to_owned(),
                }),
                account_windows: Some(vec![
                    CheckpointAccountWindow {
                        duration_mins: Some(300),
                        scope: None,
                        used_percentage: Some(22),
                        resets_at_offset_ms: Some(FIVE_HOUR_RESET_OFFSET_MS),
                    },
                    CheckpointAccountWindow {
                        duration_mins: Some(10_080),
                        scope: None,
                        used_percentage: Some(41),
                        resets_at_offset_ms: Some(WEEKLY_RESET_OFFSET_MS),
                    },
                ]),
                account_capacity: Some(CheckpointAccountCapacity {
                    key: "plus".to_owned(),
                    units: 100,
                    unit: "chatgpt_plus_week_percent".to_owned(),
                }),
                ..Checkpoint::default()
            })),
            Step::Input(InputStep {
                offset_ms: 15_000,
                channel: ChannelInput::ProbeResponse {
                    response: CapturedProbe::Http {
                        url: "https://chatgpt.com/backend-api/wham/usage".to_owned(),
                        status: 200,
                        body: json!({
                            "plan_type": "plus",
                            "rate_limit": {
                                "primary_window": {
                                    "used_percent": 65.0,
                                    "reset_at": updated_five_hour_reset.as_second(),
                                    "limit_window_seconds": 18_000
                                },
                                "secondary_window": {
                                    "used_percent": 52.0,
                                    "reset_at": updated_weekly_reset.as_second(),
                                    "limit_window_seconds": 604_800
                                }
                            }
                        })
                        .to_string(),
                    },
                },
            }),
            Step::Checkpoint(Box::new(Checkpoint {
                offset_ms: Some(20_000),
                account_windows: Some(vec![
                    CheckpointAccountWindow {
                        duration_mins: Some(300),
                        scope: None,
                        used_percentage: Some(65),
                        resets_at_offset_ms: Some(UPDATED_FIVE_HOUR_RESET_OFFSET_MS),
                    },
                    CheckpointAccountWindow {
                        duration_mins: Some(10_080),
                        scope: None,
                        used_percentage: Some(52),
                        resets_at_offset_ms: Some(UPDATED_WEEKLY_RESET_OFFSET_MS),
                    },
                ]),
                ..Checkpoint::default()
            })),
        ],
    }
}

fn claude_account_status_sample(clock_epoch: Timestamp) -> Sample {
    let five_hour_reset = clock_epoch + SignedDuration::from_millis(FIVE_HOUR_RESET_OFFSET_MS);
    let weekly_reset = clock_epoch + SignedDuration::from_millis(WEEKLY_RESET_OFFSET_MS);
    let expires_at_ms = clock_epoch.as_millisecond() + 3_600_000;

    Sample {
        adapter: "claude".to_owned(),
        version: "2.1.89".to_owned(),
        scenario: "account_status".to_owned(),
        provenance: Provenance::Synthetic,
        citation:
            "hand-written claude auth status + .credentials.json + oauth profile/usage fixture"
                .to_owned(),
        clock_epoch,
        workspace: "/workspace/sample".to_owned(),
        steps: vec![
            Step::Input(InputStep {
                offset_ms: 0,
                channel: ChannelInput::File {
                    path: ".credentials.json".to_owned(),
                    content: json!({
                        "claudeAiOauth": {
                            "accessToken": "tok-claude-sample",
                            "refreshToken": "ref-claude-sample",
                            "scopes": ["user:profile"],
                            "expiresAt": expires_at_ms
                        }
                    })
                    .to_string(),
                },
            }),
            Step::Input(InputStep {
                offset_ms: 500,
                channel: ChannelInput::ProbeResponse {
                    response: CapturedProbe::Subprocess {
                        program: "claude".to_owned(),
                        args: vec!["auth".to_owned(), "status".to_owned()],
                        exit_code: 0,
                        stdout: json!({
                            "loggedIn": true,
                            "authMethod": "claude.ai",
                            "subscriptionType": "max",
                            "email": "sample@example.test",
                            "orgId": "org-sample-1"
                        })
                        .to_string(),
                        stderr: String::new(),
                    },
                },
            }),
            Step::Input(InputStep {
                offset_ms: 1_000,
                channel: ChannelInput::ProbeResponse {
                    response: CapturedProbe::Http {
                        url: "https://api.anthropic.com/api/oauth/profile".to_owned(),
                        status: 200,
                        body: json!({
                            "account": {
                                "email": "sample@example.test"
                            },
                            "organization": {
                                "uuid": "org-sample-1",
                                "organization_type": "claude_max",
                                "rate_limit_tier": "default_claude_max_5x",
                                "plan_display_name": "Max 5x"
                            }
                        })
                        .to_string(),
                    },
                },
            }),
            Step::Input(InputStep {
                offset_ms: 1_500,
                channel: ChannelInput::ProbeResponse {
                    response: CapturedProbe::Http {
                        url: "https://api.anthropic.com/api/oauth/usage?cedar_ember=1".to_owned(),
                        status: 200,
                        body: json!({
                            "five_hour": {
                                "utilization": 34.0,
                                "resets_at": five_hour_reset.to_string()
                            },
                            "seven_day": {
                                "utilization": 62.0,
                                "resets_at": weekly_reset.to_string()
                            }
                        })
                        .to_string(),
                    },
                },
            }),
            Step::Checkpoint(Box::new(Checkpoint {
                offset_ms: Some(10_000),
                account_plan: Some(CheckpointAccountPlan {
                    tier: "max_5x".to_owned(),
                    name: Some("Max 5x".to_owned()),
                    label: "Claude Max 5x".to_owned(),
                }),
                account_windows: Some(vec![
                    CheckpointAccountWindow {
                        duration_mins: Some(300),
                        scope: None,
                        used_percentage: Some(34),
                        resets_at_offset_ms: Some(FIVE_HOUR_RESET_OFFSET_MS),
                    },
                    CheckpointAccountWindow {
                        duration_mins: Some(10_080),
                        scope: None,
                        used_percentage: Some(62),
                        resets_at_offset_ms: Some(WEEKLY_RESET_OFFSET_MS),
                    },
                ]),
                account_capacity: Some(CheckpointAccountCapacity {
                    key: "max".to_owned(),
                    units: 500,
                    unit: "claude_pro_week_percent".to_owned(),
                }),
                ..Checkpoint::default()
            })),
        ],
    }
}

fn antigravity_account_status_sample(clock_epoch: Timestamp) -> Sample {
    let five_hour_reset = clock_epoch + SignedDuration::from_millis(FIVE_HOUR_RESET_OFFSET_MS);
    let weekly_reset = clock_epoch + SignedDuration::from_millis(WEEKLY_RESET_OFFSET_MS);

    Sample {
        adapter: "antigravity".to_owned(),
        version: "1.5.25".to_owned(),
        scenario: "account_status".to_owned(),
        provenance: Provenance::Synthetic,
        citation: "hand-written antigravity oauth token + statusline + agy /usage fixture"
            .to_owned(),
        clock_epoch,
        workspace: "/workspace/sample".to_owned(),
        steps: vec![
            Step::Input(InputStep {
                offset_ms: 0,
                channel: ChannelInput::File {
                    path: "antigravity-oauth-token".to_owned(),
                    content: json!({ "id_token_email": "agy-sample-user" }).to_string(),
                },
            }),
            Step::Input(InputStep {
                offset_ms: 500,
                channel: ChannelInput::Hook {
                    event: "PreInvocation".to_owned(),
                    payload: json!({
                        "conversationId": "00000000-0000-4000-8000-000000000401",
                        "cwd": "/workspace/sample",
                        "hookEventName": "PreInvocation",
                        "initialNumSteps": 1,
                        "invocationNum": 0,
                        "lastUserInput": "Check account",
                        "rootConversationId": "00000000-0000-4000-8000-000000000401",
                        "workspacePaths": ["/workspace/sample"]
                    }),
                },
            }),
            Step::Input(InputStep {
                offset_ms: 1_000,
                channel: ChannelInput::Statusline {
                    payload: json!({
                        "cwd": "/workspace/sample",
                        "conversation_id": "00000000-0000-4000-8000-000000000401",
                        "agent_state": "working",
                        "plan_tier": "Google AI Pro"
                    }),
                },
            }),
            Step::Input(InputStep {
                offset_ms: 1_500,
                channel: ChannelInput::ProbeResponse {
                    response: CapturedProbe::Subprocess {
                        program: "agy".to_owned(),
                        args: vec![
                            "-p".to_owned(),
                            "/usage".to_owned(),
                            "--output-format".to_owned(),
                            "json".to_owned(),
                        ],
                        exit_code: 0,
                        stdout: json!({
                            "status": "SUCCESS",
                            "command": {
                                "name": "usage",
                                "data": {
                                    "groups": [{
                                        "buckets": [
                                            {
                                                "id": "gemini-5h",
                                                "remaining_fraction": 0.72,
                                                "reset_time": five_hour_reset.to_string()
                                            },
                                            {
                                                "id": "gemini-weekly",
                                                "remaining_fraction": 0.55,
                                                "reset_time": weekly_reset.to_string()
                                            }
                                        ]
                                    }]
                                }
                            }
                        })
                        .to_string(),
                        stderr: String::new(),
                    },
                },
            }),
            Step::Checkpoint(Box::new(Checkpoint {
                offset_ms: Some(10_000),
                account_id: Some("agy-sample-user".to_owned()),
                account_plan: Some(CheckpointAccountPlan {
                    tier: "Google AI Pro".to_owned(),
                    name: None,
                    label: "Google AI Pro".to_owned(),
                }),
                account_windows: Some(vec![
                    CheckpointAccountWindow {
                        duration_mins: Some(300),
                        scope: None,
                        used_percentage: Some(28),
                        resets_at_offset_ms: Some(FIVE_HOUR_RESET_OFFSET_MS),
                    },
                    CheckpointAccountWindow {
                        duration_mins: Some(10_080),
                        scope: None,
                        used_percentage: Some(45),
                        resets_at_offset_ms: Some(WEEKLY_RESET_OFFSET_MS),
                    },
                ]),
                account_capacity: Some(CheckpointAccountCapacity {
                    key: "pro".to_owned(),
                    units: 100,
                    unit: "google_ai_pro_week_percent".to_owned(),
                }),
                ..Checkpoint::default()
            })),
        ],
    }
}

#[test]
fn codex_account_status_observes_all_five_elements_and_later_probe_supersedes_earlier() {
    let epoch = "2026-10-09T12:00:00Z".parse::<Timestamp>().unwrap();
    let before_spawns = spawn_count();
    let sample = loaded(codex_account_status_sample(epoch));
    let report = build_report(&[sample]).expect("codex account_status replays");
    assert_eq!(spawn_count(), before_spawns, "codex replay must not spawn");

    let codex = report
        .adapters
        .iter()
        .find(|entry| entry.summary.kind == "codex")
        .unwrap();
    assert!(
        codex.versions[0].scenarios[0].unmet.is_empty(),
        "codex checkpoints must all match: {:?}",
        codex.versions[0].scenarios[0].unmet
    );
    for id in [
        "account.provider_login_id",
        "account.subscription_plan",
        "account.five_hour_window",
        "account.weekly_window",
        "account.weekly_allowance_size",
    ] {
        assert_eq!(
            outcome_for(&report, "codex", id),
            &ElementOutcome::Observed {
                scenario: "account_status",
                provenance: Provenance::Synthetic,
            },
            "codex must observe {id}"
        );
    }
}

#[test]
fn claude_account_status_observes_plan_windows_and_capacity_via_subprocess_file_and_http() {
    let epoch = "2026-10-09T12:00:00Z".parse::<Timestamp>().unwrap();
    let before_spawns = spawn_count();
    let sample = loaded(claude_account_status_sample(epoch));
    let report = build_report(&[sample]).expect("claude account_status replays");
    assert_eq!(spawn_count(), before_spawns, "claude replay must not spawn");

    let claude = report
        .adapters
        .iter()
        .find(|entry| entry.summary.kind == "claude")
        .unwrap();
    assert!(
        claude.versions[0].scenarios[0].unmet.is_empty(),
        "claude checkpoints must match: {:?}",
        claude.versions[0].scenarios[0].unmet
    );
    for id in [
        "account.subscription_plan",
        "account.five_hour_window",
        "account.weekly_window",
        "account.weekly_allowance_size",
    ] {
        assert_eq!(
            outcome_for(&report, "claude", id),
            &ElementOutcome::Observed {
                scenario: "account_status",
                provenance: Provenance::Synthetic,
            },
            "claude must observe {id}"
        );
    }
    assert_eq!(
        outcome_for(&report, "claude", "account.provider_login_id"),
        &ElementOutcome::Untested,
        "claude does not populate ProviderRecord.account.account_id"
    );
}

#[test]
fn antigravity_account_status_observes_all_five_elements_via_file_subprocess_and_statusline() {
    let epoch = "2026-10-09T12:00:00Z".parse::<Timestamp>().unwrap();
    let before_spawns = spawn_count();
    let sample = loaded(antigravity_account_status_sample(epoch));
    let report = build_report(&[sample]).expect("antigravity account_status replays");
    assert_eq!(
        spawn_count(),
        before_spawns,
        "antigravity replay must not spawn"
    );

    let agy = report
        .adapters
        .iter()
        .find(|entry| entry.summary.kind == "antigravity")
        .unwrap();
    assert!(
        agy.versions[0].scenarios[0].unmet.is_empty(),
        "antigravity checkpoints must match: {:?}",
        agy.versions[0].scenarios[0].unmet
    );
    for id in [
        "account.provider_login_id",
        "account.subscription_plan",
        "account.five_hour_window",
        "account.weekly_window",
        "account.weekly_allowance_size",
    ] {
        assert_eq!(
            outcome_for(&report, "antigravity", id),
            &ElementOutcome::Observed {
                scenario: "account_status",
                provenance: Provenance::Synthetic,
            },
            "antigravity must observe {id}"
        );
    }
}

#[test]
fn unmatched_account_probes_fail_offline_without_spawning_or_observing() {
    let epoch = "2026-10-09T12:00:00Z".parse::<Timestamp>().unwrap();
    let before_spawns = spawn_count();

    let codex_unmatched_http = loaded(Sample {
        adapter: "codex".to_owned(),
        version: "0.118.0".to_owned(),
        scenario: "account_status".to_owned(),
        provenance: Provenance::Synthetic,
        citation: "unmatched HTTP probe fixture".to_owned(),
        clock_epoch: epoch,
        workspace: "/workspace/sample".to_owned(),
        steps: vec![
            Step::Input(InputStep {
                offset_ms: 0,
                channel: ChannelInput::File {
                    path: "auth.json".to_owned(),
                    content: json!({
                        "auth_mode": "chatgpt",
                        "tokens": {
                            "access_token": "tok-sample",
                            "account_id": "acct-codex-1"
                        }
                    })
                    .to_string(),
                },
            }),
            Step::Checkpoint(Box::new(Checkpoint {
                offset_ms: Some(10_000),
                account_windows: Some(vec![CheckpointAccountWindow {
                    duration_mins: Some(300),
                    scope: None,
                    used_percentage: Some(22),
                    resets_at_offset_ms: Some(FIVE_HOUR_RESET_OFFSET_MS),
                }]),
                ..Checkpoint::default()
            })),
        ],
    });
    let codex_report = build_report(&[codex_unmatched_http]).expect("offline HTTP replay ends");
    assert_eq!(spawn_count(), before_spawns);
    assert_eq!(
        outcome_for(&codex_report, "codex", "account.five_hour_window"),
        &ElementOutcome::Untested
    );
    let codex_entry = codex_report
        .adapters
        .iter()
        .find(|entry| entry.summary.kind == "codex")
        .unwrap();
    assert_eq!(codex_entry.versions[0].scenarios[0].unmet.len(), 1);
    assert_eq!(
        codex_entry.versions[0].scenarios[0].unmet[0]
            .projected
            .account_windows,
        Some(Vec::new())
    );

    let claude_unmatched_subproc = loaded(Sample {
        adapter: "claude".to_owned(),
        version: "2.1.89".to_owned(),
        scenario: "account_status".to_owned(),
        provenance: Provenance::Synthetic,
        citation: "unmatched subprocess probe fixture".to_owned(),
        clock_epoch: epoch,
        workspace: "/workspace/sample".to_owned(),
        steps: vec![
            Step::Input(InputStep {
                offset_ms: 0,
                channel: ChannelInput::File {
                    path: ".credentials.json".to_owned(),
                    content: "{}".to_owned(),
                },
            }),
            Step::Checkpoint(Box::new(Checkpoint {
                offset_ms: Some(10_000),
                account_plan: Some(CheckpointAccountPlan {
                    tier: "pro".to_owned(),
                    name: None,
                    label: "Claude Pro".to_owned(),
                }),
                ..Checkpoint::default()
            })),
        ],
    });
    let claude_report =
        build_report(&[claude_unmatched_subproc]).expect("offline subprocess replay ends");
    assert_eq!(spawn_count(), before_spawns);
    assert_eq!(
        outcome_for(&claude_report, "claude", "account.subscription_plan"),
        &ElementOutcome::Untested
    );
    let claude_entry = claude_report
        .adapters
        .iter()
        .find(|entry| entry.summary.kind == "claude")
        .unwrap();
    assert_eq!(claude_entry.versions[0].scenarios[0].unmet.len(), 1);
    assert_eq!(
        claude_entry.versions[0].scenarios[0].unmet[0]
            .projected
            .account_plan,
        None
    );
}

#[test]
fn ambient_env_adapters_are_refused_loudly_without_probing() {
    let epoch = "2026-10-09T12:00:00Z".parse::<Timestamp>().unwrap();
    let before_spawns = spawn_count();
    for kind in ["opencode", "amp", "copilot", "kimi"] {
        let sample = Sample {
            adapter: kind.to_owned(),
            version: "1.0.0".to_owned(),
            scenario: "account_status".to_owned(),
            provenance: Provenance::Synthetic,
            citation: "ambient-env refusal test".to_owned(),
            clock_epoch: epoch,
            workspace: "/workspace/sample".to_owned(),
            steps: vec![
                Step::Input(InputStep {
                    offset_ms: 0,
                    channel: ChannelInput::File {
                        path: "marker.json".to_owned(),
                        content: "{}".to_owned(),
                    },
                }),
                Step::Checkpoint(Box::new(Checkpoint {
                    offset_ms: Some(1_000),
                    account_id: Some("acct-ambient".to_owned()),
                    ..Checkpoint::default()
                })),
            ],
        };
        validate_sample(&sample).expect("ambient refusal sample validates");
        let err = replay_sample(&sample)
            .expect_err(&format!("ambient-env adapter `{kind}` must be refused"));
        assert!(
            err.contains(kind) && err.contains("ambient"),
            "refusal error for `{kind}` must explain why: {err}"
        );
    }
    assert_eq!(
        spawn_count(),
        before_spawns,
        "ambient-env refusal must happen before any subprocess spawn"
    );
}

#[test]
fn account_replay_negative_cases_leave_elements_untested_with_unmet_checkpoints() {
    let epoch = "2026-10-09T12:00:00Z".parse::<Timestamp>().unwrap();
    let cases: [(&str, Checkpoint); 5] = [
        (
            "account.provider_login_id",
            Checkpoint {
                offset_ms: Some(10_000),
                account_id: Some("acct-wrong".to_owned()),
                ..Checkpoint::default()
            },
        ),
        (
            "account.subscription_plan",
            Checkpoint {
                offset_ms: Some(10_000),
                account_plan: Some(CheckpointAccountPlan {
                    tier: "pro".to_owned(),
                    name: None,
                    label: "ChatGPT Pro".to_owned(),
                }),
                ..Checkpoint::default()
            },
        ),
        (
            "account.five_hour_window",
            Checkpoint {
                offset_ms: Some(10_000),
                account_windows: Some(vec![CheckpointAccountWindow {
                    duration_mins: Some(300),
                    scope: None,
                    used_percentage: Some(99),
                    resets_at_offset_ms: Some(FIVE_HOUR_RESET_OFFSET_MS),
                }]),
                ..Checkpoint::default()
            },
        ),
        (
            "account.weekly_window",
            Checkpoint {
                offset_ms: Some(10_000),
                account_windows: Some(vec![CheckpointAccountWindow {
                    duration_mins: Some(10_080),
                    scope: None,
                    used_percentage: Some(99),
                    resets_at_offset_ms: Some(WEEKLY_RESET_OFFSET_MS),
                }]),
                ..Checkpoint::default()
            },
        ),
        (
            "account.weekly_allowance_size",
            Checkpoint {
                offset_ms: Some(10_000),
                account_capacity: Some(CheckpointAccountCapacity {
                    key: "pro".to_owned(),
                    units: 200,
                    unit: "chatgpt_plus_week_percent".to_owned(),
                }),
                ..Checkpoint::default()
            },
        ),
    ];
    for (element_id, wrong_checkpoint) in cases {
        let mut sample = codex_account_status_sample(epoch);
        sample.steps.truncate(2);
        sample
            .steps
            .push(Step::Checkpoint(Box::new(wrong_checkpoint)));
        let report = build_report(&[loaded(sample)]).expect("negative fixture replays");
        let codex = report
            .adapters
            .iter()
            .find(|entry| entry.summary.kind == "codex")
            .unwrap();
        assert_eq!(
            codex.versions[0].scenarios[0].unmet.len(),
            1,
            "wrong assertion for {element_id} must produce unmet checkpoint"
        );
        assert_eq!(
            codex.versions[0].scenarios[0].unmet[0]
                .projected
                .account_id
                .as_deref(),
            Some("acct-codex-1"),
            "negative case must fail on mismatch against real projected values, not empty stub"
        );
        assert_eq!(
            outcome_for(&report, "codex", element_id),
            &ElementOutcome::Untested,
            "wrong assertion for {element_id} must stay untested"
        );
    }
}

#[test]
fn account_replay_is_deterministic_across_repeated_runs_and_shifted_years() {
    let render_at = |epoch_str: &str| {
        let epoch = epoch_str.parse::<Timestamp>().unwrap();
        let samples = vec![
            loaded(codex_account_status_sample(epoch)),
            loaded(claude_account_status_sample(epoch)),
            loaded(antigravity_account_status_sample(epoch)),
        ];
        let report = build_report(&samples).expect("multi-adapter account replay succeeds");
        for adapter in &report.adapters {
            for version in &adapter.versions {
                for scenario in &version.scenarios {
                    assert!(
                        scenario.unmet.is_empty(),
                        "{} {} had unmet checkpoints at {epoch_str}: {:?}",
                        adapter.summary.kind,
                        scenario.scenario,
                        scenario.unmet
                    );
                }
            }
        }
        render_report_json(&report).expect("report serializes")
    };

    let run_2026_a = render_at("2026-10-09T12:00:00Z");
    let run_2026_b = render_at("2026-10-09T12:00:00Z");
    let run_2016 = render_at("2016-10-09T12:00:00Z");
    let run_2036 = render_at("2036-10-09T12:00:00Z");

    assert_eq!(
        run_2026_a, run_2026_b,
        "repeated runs must be byte-identical"
    );
    assert_eq!(
        run_2026_a, run_2016,
        "replaying 10 years earlier must produce identical report"
    );
    assert_eq!(
        run_2026_a, run_2036,
        "replaying 10 years later must produce identical report"
    );
}

#[test]
fn non_account_samples_skip_account_probing() {
    let loaded_corpus = corpus().expect("corpus loads");
    let first = loaded_corpus.first().expect("corpus non-empty");
    let before_spawns = spawn_count();
    let replayed = replay_sample(&first.sample).expect("non-account sample replays");
    assert_eq!(
        spawn_count(),
        before_spawns,
        "non-account sample must not run account probes"
    );
    assert!(replayed.unmet.is_empty());
}
