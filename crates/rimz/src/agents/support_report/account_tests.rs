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
    CapturedProbe, ChannelInput, Checkpoint, CheckpointAccountCapacity,
    CheckpointAccountEntitlement, CheckpointAccountExtraCredits, CheckpointAccountLogin,
    CheckpointAccountPlan, CheckpointAccountStatus, CheckpointAccountWindow,
    CheckpointAccountWindowScope, CheckpointPromptCacheClock, FileRoot, InputStep, LoadedSample,
    Provenance, Sample, Step, corpus, parse_sample, validate_sample,
};
use crate::agents::support_report::collector::replay_sample;
use crate::agents::support_report::{ElementOutcome, build_report, render_report_json};
use crate::proc::replay::CapturedSubprocess;
use crate::proc::testkit::spawn_count;
use crate::store::snapshot::SidebarSnapshot;

/// Adapters whose account probes read ambient process env (`std::env`) outside `login_env`.
/// Replay refuses them on account assertions rather than probing host state.
const AMBIENT_ENV_ADAPTERS: &[&str] = &["amp", "copilot", "kimi"];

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
    pub(super) account_metered: Option<bool>,
    pub(super) account_login: Option<CheckpointAccountLogin>,
    pub(super) account_windows: Option<Vec<CheckpointAccountWindow>>,
    pub(super) account_extra_credits: Option<CheckpointAccountExtraCredits>,
    pub(super) account_capacity: Option<CheckpointAccountCapacity>,
    pub(super) account_entitlement: Option<CheckpointAccountEntitlement>,
    pub(super) account_key_ordinal: Option<u32>,
}

/// Stamp prompt-cache countdown clocks on projected cards through the production keep-warm fold.
pub(super) fn project_cache_clocks_for_replay(
    snapshot: &mut SidebarSnapshot,
    runtime: &RuntimePaths,
) {
    crate::sidebar::refresh::replay::project_cache_clocks_for_replay(snapshot, runtime);
}

pub(super) struct ProbedAccountIdentity {
    pub(super) probe: crate::agents::account::AccountProbe,
    pub(super) used_provider: Option<(&'static str, Option<String>)>,
}

pub(super) fn probe_account_identity_for_trace(
    agent: &AgentDefinition,
    login_env: &BTreeMap<String, String>,
    captures: &ReplayProbeCapture,
    checkpoint_time: Timestamp,
) -> Option<ProbedAccountIdentity> {
    if AMBIENT_ENV_ADAPTERS.contains(&agent.spec().kind) {
        return None;
    }
    let _clock = crate::utils::time::pin_clock(checkpoint_time);
    let _subproc = crate::proc::replay::enter(captures.subprocess.clone());
    let _http = crate::agents::credits::http_replay::enter(captures.http.clone());
    let probe = agent.probe_account(login_env);
    let used_provider = agent.probe_used_provider(login_env);
    Some(ProbedAccountIdentity {
        probe,
        used_provider,
    })
}

/// Fold `agent`'s account state through the production sidebar chain at `checkpoint_time` under
/// thread-local clock, subprocess, and HTTP replay guards.
#[allow(clippy::too_many_arguments)]
pub(super) fn fold_account_for_replay(
    agent: &AgentDefinition,
    snapshot: &SidebarSnapshot,
    runtime: &RuntimePaths,
    login_env: &BTreeMap<String, String>,
    captures: &ReplayProbeCapture,
    clock_epoch: Timestamp,
    checkpoint_time: Timestamp,
    seen_account_keys: &mut Vec<String>,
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

    let status = view
        .record
        .as_ref()
        .and_then(crate::agents::account::ProviderRecord::known_login)
        .map_or(
            crate::agents::account::ProviderStatus::Unavailable,
            |known| known.login.into(),
        );
    let login_status = match status {
        crate::agents::account::ProviderStatus::LoggedIn => CheckpointAccountStatus::LoggedIn,
        crate::agents::account::ProviderStatus::LoggedOut => CheckpointAccountStatus::LoggedOut,
        crate::agents::account::ProviderStatus::Unavailable => CheckpointAccountStatus::Unavailable,
    };
    let account_login = Some(CheckpointAccountLogin {
        status: login_status,
        panel_present: view.panel.is_some(),
        panel_logged_in: view.panel.as_ref().is_some_and(|panel| panel.logged_in),
    });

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

    let explicit_metered = view
        .record
        .as_ref()
        .and_then(|record| record.account.as_ref())
        .and_then(|account| account.metered);
    let account_metered = view
        .panel
        .as_ref()
        .filter(|panel| {
            status == crate::agents::account::ProviderStatus::LoggedIn
                && panel.logged_in
                && !panel.undecided
                && explicit_metered == Some(panel.metered)
        })
        .map(|panel| panel.metered);

    let account_windows = view.panel.as_ref().map(|panel| {
        panel
            .windows
            .iter()
            .filter(|window| !window.lifted)
            .map(|window| CheckpointAccountWindow {
                duration_mins: window.duration_mins,
                scope: window
                    .scope
                    .as_ref()
                    .map(|scope| CheckpointAccountWindowScope {
                        id: scope.id.clone(),
                        label: scope.label.clone(),
                    }),
                used_percentage: window.used_percentage,
                resets_at_offset_ms: window
                    .resets_at
                    .map(|ts| ts.as_millisecond() - clock_epoch.as_millisecond()),
            })
            .collect()
    });

    let account_extra_credits = view
        .panel
        .as_ref()
        .filter(|panel| panel.metered)
        .and_then(|panel| panel.extra_credits.as_ref())
        .map(|credits| match credits {
            crate::agents::ExtraCredits::Disabled => CheckpointAccountExtraCredits::Disabled,
            crate::agents::ExtraCredits::Unlimited => CheckpointAccountExtraCredits::Unlimited,
            crate::agents::ExtraCredits::Known {
                used_usd,
                remaining_usd,
                limit_usd,
            } => CheckpointAccountExtraCredits::Known {
                used_usd_micros: used_usd.and_then(super::collector::usd_to_micros),
                remaining_usd_micros: remaining_usd.and_then(super::collector::usd_to_micros),
                limit_usd_micros: limit_usd.and_then(super::collector::usd_to_micros),
            },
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

    let account_entitlement = view.panel.as_ref().map(|panel| match panel.entitlement {
        crate::agents::Entitlement::Ok => CheckpointAccountEntitlement::Ok,
        crate::agents::Entitlement::Lapsed { .. } => CheckpointAccountEntitlement::Lapsed,
    });

    // Panel-scoped key first (delegated credentials and session-keyed adapters like Claude);
    // fall back to the folded record's key only while a panel is present so non-delegated
    // adapters whose hooks never stamp `AgentState::account_key` (Codex, Grok, DeepSeek) still
    // report the same credential owner identity that governs `panel.windows` isolation.
    let raw_account_key = view.panel.as_ref().and_then(|panel| {
        panel
            .account_key
            .as_deref()
            .and_then(crate::agents::payload::non_empty_trimmed)
            .or_else(|| {
                view.record
                    .as_ref()
                    .and_then(|record| record.account.as_ref())
                    .and_then(|account| account.account_key.as_deref())
                    .and_then(crate::agents::payload::non_empty_trimmed)
            })
    });
    let account_key_ordinal = raw_account_key.map(|key| {
        if let Some(pos) = seen_account_keys.iter().position(|seen| seen == &key) {
            (pos + 1) as u32
        } else {
            seen_account_keys.push(key);
            seen_account_keys.len() as u32
        }
    });

    Ok(ProjectedAccount {
        account_id,
        account_plan,
        account_metered,
        account_login,
        account_windows,
        account_extra_credits,
        account_capacity,
        account_entitlement,
        account_key_ordinal,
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
        permission_mode: None,
        trim_stamp: None,
        steps: vec![
            Step::Input(InputStep {
                offset_ms: 0,
                channel: ChannelInput::File {
                    root: FileRoot::ProviderHome,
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
        permission_mode: None,
        trim_stamp: None,
        steps: vec![
            Step::Input(InputStep {
                offset_ms: 0,
                channel: ChannelInput::File {
                    root: FileRoot::ProviderHome,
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
        permission_mode: None,
        trim_stamp: None,
        steps: vec![
            Step::Input(InputStep {
                offset_ms: 0,
                channel: ChannelInput::File {
                    root: FileRoot::ProviderHome,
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
        permission_mode: None,
        trim_stamp: None,
        steps: vec![
            Step::Input(InputStep {
                offset_ms: 0,
                channel: ChannelInput::File {
                    root: FileRoot::ProviderHome,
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
        permission_mode: None,
        trim_stamp: None,
        steps: vec![
            Step::Input(InputStep {
                offset_ms: 0,
                channel: ChannelInput::File {
                    root: FileRoot::ProviderHome,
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
    for kind in ["amp", "copilot", "kimi"] {
        let sample = Sample {
            adapter: kind.to_owned(),
            version: "1.0.0".to_owned(),
            scenario: "account_status".to_owned(),
            provenance: Provenance::Synthetic,
            citation: "ambient-env refusal test".to_owned(),
            clock_epoch: epoch,
            workspace: "/workspace/sample".to_owned(),
            permission_mode: None,
            trim_stamp: None,
            steps: vec![
                Step::Input(InputStep {
                    offset_ms: 0,
                    channel: ChannelInput::File {
                        root: FileRoot::ProviderHome,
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

const DAILY_RESET_OFFSET_MS: i64 = 86_400_000;
const SWITCHED_FIVE_HOUR_RESET_OFFSET_MS: i64 = 16_200_000;
const SWITCHED_WEEKLY_RESET_OFFSET_MS: i64 = 450_000_000;

fn claude_session_start(session_id: &str, source: &str) -> ChannelInput {
    ChannelInput::Hook {
        event: "SessionStart".to_owned(),
        payload: json!({
            "session_id": session_id,
            "cwd": "/workspace/sample",
            "hook_event_name": "SessionStart",
            "source": source
        }),
    }
}

fn claude_user_prompt(session_id: &str, prompt: &str) -> ChannelInput {
    ChannelInput::Hook {
        event: "UserPromptSubmit".to_owned(),
        payload: json!({
            "session_id": session_id,
            "cwd": "/workspace/sample",
            "hook_event_name": "UserPromptSubmit",
            "prompt": prompt
        }),
    }
}

fn claude_stop(session_id: &str) -> ChannelInput {
    ChannelInput::Hook {
        event: "Stop".to_owned(),
        payload: json!({
            "session_id": session_id,
            "cwd": "/workspace/sample",
            "hook_event_name": "Stop",
            "stop_hook_active": false
        }),
    }
}

fn codex_user_prompt(session_id: &str, prompt: &str) -> ChannelInput {
    ChannelInput::Hook {
        event: "UserPromptSubmit".to_owned(),
        payload: json!({
            "session_id": session_id,
            "cwd": "/workspace/sample",
            "hook_event_name": "UserPromptSubmit",
            "prompt": prompt
        }),
    }
}

fn codex_stop(session_id: &str) -> ChannelInput {
    ChannelInput::Hook {
        event: "Stop".to_owned(),
        payload: json!({
            "session_id": session_id,
            "cwd": "/workspace/sample",
            "hook_event_name": "Stop",
            "last_assistant_message": "Done."
        }),
    }
}

fn claude_credentials_file(refresh_token: &str, clock_epoch: Timestamp) -> ChannelInput {
    let expires_at_ms = clock_epoch.as_millisecond() + 3_600_000;
    ChannelInput::File {
        root: FileRoot::ProviderHome,
        path: ".credentials.json".to_owned(),
        content: json!({
            "claudeAiOauth": {
                "accessToken": format!("tok-{refresh_token}"),
                "refreshToken": refresh_token,
                "scopes": ["user:profile"],
                "expiresAt": expires_at_ms
            }
        })
        .to_string(),
    }
}

fn claude_auth_status_probe(exit_code: i32, stdout: serde_json::Value) -> ChannelInput {
    ChannelInput::ProbeResponse {
        response: CapturedProbe::Subprocess {
            program: "claude".to_owned(),
            args: vec!["auth".to_owned(), "status".to_owned()],
            exit_code,
            stdout: stdout.to_string(),
            stderr: String::new(),
        },
    }
}

fn claude_profile_probe(email: &str, org_id: &str) -> ChannelInput {
    ChannelInput::ProbeResponse {
        response: CapturedProbe::Http {
            url: "https://api.anthropic.com/api/oauth/profile".to_owned(),
            status: 200,
            body: json!({
                "account": { "email": email },
                "organization": {
                    "uuid": org_id,
                    "organization_type": "claude_max",
                    "rate_limit_tier": "default_claude_max_5x",
                    "plan_display_name": "Max 5x"
                }
            })
            .to_string(),
        },
    }
}

fn claude_usage_probe(status: u16, body: serde_json::Value) -> ChannelInput {
    ChannelInput::ProbeResponse {
        response: CapturedProbe::Http {
            url: "https://api.anthropic.com/api/oauth/usage?cedar_ember=1".to_owned(),
            status,
            body: body.to_string(),
        },
    }
}

fn codex_billing_mode_sample(clock_epoch: Timestamp) -> Sample {
    Sample {
        adapter: "codex".to_owned(),
        version: "0.118.0".to_owned(),
        scenario: "billing_mode".to_owned(),
        provenance: Provenance::Synthetic,
        citation: "hand-written codex auth.json API-key vs ChatGPT subscription fixture".to_owned(),
        clock_epoch,
        workspace: "/workspace/sample".to_owned(),
        permission_mode: None,
        trim_stamp: None,
        steps: vec![
            Step::Input(InputStep {
                offset_ms: 0,
                channel: codex_user_prompt("00000000-0000-4000-8000-000000000501", "Check mode"),
            }),
            Step::Input(InputStep {
                offset_ms: 500,
                channel: ChannelInput::File {
                    root: FileRoot::ProviderHome,
                    path: "auth.json".to_owned(),
                    content: json!({
                        "OPENAI_API_KEY": "api-key-sample-token"
                    })
                    .to_string(),
                },
            }),
            Step::Checkpoint(Box::new(Checkpoint {
                offset_ms: Some(1_000),
                account_metered: Some(false),
                ..Checkpoint::default()
            })),
            Step::Input(InputStep {
                offset_ms: 2_000,
                channel: ChannelInput::File {
                    root: FileRoot::ProviderHome,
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
                offset_ms: Some(3_000),
                account_metered: Some(true),
                ..Checkpoint::default()
            })),
        ],
    }
}

fn claude_billing_mode_sample(clock_epoch: Timestamp) -> Sample {
    Sample {
        adapter: "claude".to_owned(),
        version: "2.1.89".to_owned(),
        scenario: "billing_mode".to_owned(),
        provenance: Provenance::Synthetic,
        citation: "hand-written claude auth status apiKey vs claude.ai fixture".to_owned(),
        clock_epoch,
        workspace: "/workspace/sample".to_owned(),
        permission_mode: None,
        trim_stamp: None,
        steps: vec![
            Step::Input(InputStep {
                offset_ms: 0,
                channel: claude_session_start("00000000-0000-4000-8000-000000000502", "startup"),
            }),
            Step::Input(InputStep {
                offset_ms: 500,
                channel: claude_auth_status_probe(
                    0,
                    json!({
                        "loggedIn": true,
                        "authMethod": "apiKey"
                    }),
                ),
            }),
            Step::Checkpoint(Box::new(Checkpoint {
                offset_ms: Some(1_000),
                account_metered: Some(false),
                ..Checkpoint::default()
            })),
            Step::Input(InputStep {
                offset_ms: 2_000,
                channel: claude_auth_status_probe(
                    0,
                    json!({
                        "loggedIn": true,
                        "authMethod": "claude.ai",
                        "subscriptionType": "pro",
                        "email": "sample@example.test",
                        "orgId": "org-sample-1"
                    }),
                ),
            }),
            Step::Checkpoint(Box::new(Checkpoint {
                offset_ms: Some(3_000),
                account_metered: Some(true),
                ..Checkpoint::default()
            })),
        ],
    }
}

fn claude_signed_out_sample(clock_epoch: Timestamp) -> Sample {
    Sample {
        adapter: "claude".to_owned(),
        version: "2.1.89".to_owned(),
        scenario: "signed_out".to_owned(),
        provenance: Provenance::Synthetic,
        citation:
            "hand-written claude sign-out fixture: signed-in auth status, then loggedIn=false"
                .to_owned(),
        clock_epoch,
        workspace: "/workspace/sample".to_owned(),
        permission_mode: None,
        trim_stamp: None,
        steps: vec![
            Step::Input(InputStep {
                offset_ms: 0,
                channel: claude_session_start("00000000-0000-4000-8000-000000000511", "startup"),
            }),
            Step::Input(InputStep {
                offset_ms: 500,
                channel: claude_auth_status_probe(
                    0,
                    json!({
                        "loggedIn": true,
                        "authMethod": "claude.ai",
                        "subscriptionType": "max",
                        "email": "sample@example.test",
                        "orgId": "org-signed-out"
                    }),
                ),
            }),
            Step::Checkpoint(Box::new(Checkpoint {
                offset_ms: Some(1_000),
                account_login: Some(CheckpointAccountLogin {
                    status: CheckpointAccountStatus::LoggedIn,
                    panel_present: true,
                    panel_logged_in: true,
                }),
                ..Checkpoint::default()
            })),
            Step::Input(InputStep {
                offset_ms: 1_500,
                channel: claude_auth_status_probe(1, json!({ "loggedIn": false })),
            }),
            Step::Checkpoint(Box::new(Checkpoint {
                offset_ms: Some(2_000),
                account_login: Some(CheckpointAccountLogin {
                    status: CheckpointAccountStatus::LoggedOut,
                    panel_present: true,
                    panel_logged_in: false,
                }),
                ..Checkpoint::default()
            })),
        ],
    }
}

fn codex_other_rate_window_sample(clock_epoch: Timestamp) -> Sample {
    let daily_reset = clock_epoch + SignedDuration::from_millis(DAILY_RESET_OFFSET_MS);
    Sample {
        adapter: "codex".to_owned(),
        version: "0.118.0".to_owned(),
        scenario: "other_rate_window".to_owned(),
        provenance: Provenance::Synthetic,
        citation: "hand-written codex wham/usage daily (1440m) window fixture".to_owned(),
        clock_epoch,
        workspace: "/workspace/sample".to_owned(),
        permission_mode: None,
        trim_stamp: None,
        steps: vec![
            Step::Input(InputStep {
                offset_ms: 0,
                channel: ChannelInput::File {
                    root: FileRoot::ProviderHome,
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
                offset_ms: 500,
                channel: ChannelInput::ProbeResponse {
                    response: CapturedProbe::Http {
                        url: "https://chatgpt.com/backend-api/wham/usage".to_owned(),
                        status: 200,
                        body: json!({
                            "plan_type": "plus",
                            "rate_limit": {
                                "primary_window": {
                                    "used_percent": 35.0,
                                    "reset_at": daily_reset.as_second(),
                                    "limit_window_seconds": 86_400
                                }
                            }
                        })
                        .to_string(),
                    },
                },
            }),
            Step::Checkpoint(Box::new(Checkpoint {
                offset_ms: Some(1_000),
                account_windows: Some(vec![CheckpointAccountWindow {
                    duration_mins: Some(1_440),
                    scope: None,
                    used_percentage: Some(35),
                    resets_at_offset_ms: Some(DAILY_RESET_OFFSET_MS),
                }]),
                ..Checkpoint::default()
            })),
        ],
    }
}

fn claude_model_sub_limit_sample(clock_epoch: Timestamp) -> Sample {
    let five_hour_reset = clock_epoch + SignedDuration::from_millis(FIVE_HOUR_RESET_OFFSET_MS);
    let weekly_reset = clock_epoch + SignedDuration::from_millis(WEEKLY_RESET_OFFSET_MS);
    Sample {
        adapter: "claude".to_owned(),
        version: "2.1.89".to_owned(),
        scenario: "model_sub_limit".to_owned(),
        provenance: Provenance::Synthetic,
        citation: "hand-written claude oauth/usage weekly_scoped model limit fixture".to_owned(),
        clock_epoch,
        workspace: "/workspace/sample".to_owned(),
        permission_mode: None,
        trim_stamp: None,
        steps: vec![
            Step::Input(InputStep {
                offset_ms: 0,
                channel: claude_credentials_file("ref-model-sub", clock_epoch),
            }),
            Step::Input(InputStep {
                offset_ms: 500,
                channel: claude_auth_status_probe(
                    0,
                    json!({
                        "loggedIn": true,
                        "authMethod": "claude.ai",
                        "subscriptionType": "max",
                        "email": "sample@example.test",
                        "orgId": "org-sample-1"
                    }),
                ),
            }),
            Step::Input(InputStep {
                offset_ms: 1_000,
                channel: claude_profile_probe("sample@example.test", "org-sample-1"),
            }),
            Step::Input(InputStep {
                offset_ms: 1_500,
                channel: claude_usage_probe(
                    200,
                    json!({
                        "five_hour": {
                            "utilization": 34.0,
                            "resets_at": five_hour_reset.to_string()
                        },
                        "seven_day": {
                            "utilization": 62.0,
                            "resets_at": weekly_reset.to_string()
                        },
                        "limits": [{
                            "kind": "weekly_scoped",
                            "percent": 48.0,
                            "resets_at": weekly_reset.to_string(),
                            "scope": {
                                "model": {
                                    "display_name": "Sonnet"
                                }
                            }
                        }]
                    }),
                ),
            }),
            Step::Checkpoint(Box::new(Checkpoint {
                offset_ms: Some(10_000),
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
                    CheckpointAccountWindow {
                        duration_mins: Some(10_080),
                        scope: Some(CheckpointAccountWindowScope {
                            id: "model:sonnet".to_owned(),
                            label: "Sonnet".to_owned(),
                        }),
                        used_percentage: Some(48),
                        resets_at_offset_ms: Some(WEEKLY_RESET_OFFSET_MS),
                    },
                ]),
                ..Checkpoint::default()
            })),
        ],
    }
}

fn claude_extra_credits_sample(clock_epoch: Timestamp) -> Sample {
    let five_hour_reset = clock_epoch + SignedDuration::from_millis(FIVE_HOUR_RESET_OFFSET_MS);
    Sample {
        adapter: "claude".to_owned(),
        version: "2.1.89".to_owned(),
        scenario: "extra_credits".to_owned(),
        provenance: Provenance::Synthetic,
        citation: "hand-written claude oauth/usage extra_usage fixture".to_owned(),
        clock_epoch,
        workspace: "/workspace/sample".to_owned(),
        permission_mode: None,
        trim_stamp: None,
        steps: vec![
            Step::Input(InputStep {
                offset_ms: 0,
                channel: claude_credentials_file("ref-extra", clock_epoch),
            }),
            Step::Input(InputStep {
                offset_ms: 500,
                channel: claude_auth_status_probe(
                    0,
                    json!({
                        "loggedIn": true,
                        "authMethod": "claude.ai",
                        "subscriptionType": "max",
                        "email": "sample@example.test",
                        "orgId": "org-sample-1"
                    }),
                ),
            }),
            Step::Input(InputStep {
                offset_ms: 1_000,
                channel: claude_profile_probe("sample@example.test", "org-sample-1"),
            }),
            Step::Input(InputStep {
                offset_ms: 1_500,
                channel: claude_usage_probe(
                    200,
                    json!({
                        "five_hour": {
                            "utilization": 34.0,
                            "resets_at": five_hour_reset.to_string()
                        },
                        "extra_usage": {
                            "is_enabled": true,
                            "used_credits": 1250.0,
                            "monthly_limit": 5000.0
                        }
                    }),
                ),
            }),
            Step::Checkpoint(Box::new(Checkpoint {
                offset_ms: Some(10_000),
                account_extra_credits: Some(CheckpointAccountExtraCredits::Known {
                    used_usd_micros: Some(12_500_000),
                    remaining_usd_micros: None,
                    limit_usd_micros: Some(50_000_000),
                }),
                ..Checkpoint::default()
            })),
        ],
    }
}

fn codex_extra_credits_sample(clock_epoch: Timestamp) -> Sample {
    let five_hour_reset = clock_epoch + SignedDuration::from_millis(FIVE_HOUR_RESET_OFFSET_MS);
    Sample {
        adapter: "codex".to_owned(),
        version: "0.118.0".to_owned(),
        scenario: "extra_credits".to_owned(),
        provenance: Provenance::Synthetic,
        citation: "hand-written codex wham/usage credits balance + unlimited fixture".to_owned(),
        clock_epoch,
        workspace: "/workspace/sample".to_owned(),
        permission_mode: None,
        trim_stamp: None,
        steps: vec![
            Step::Input(InputStep {
                offset_ms: 0,
                channel: ChannelInput::File {
                    root: FileRoot::ProviderHome,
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
                offset_ms: 500,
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
                                }
                            },
                            "credits": {
                                "has_credits": true,
                                "balance": 625
                            }
                        })
                        .to_string(),
                    },
                },
            }),
            Step::Checkpoint(Box::new(Checkpoint {
                offset_ms: Some(1_000),
                account_extra_credits: Some(CheckpointAccountExtraCredits::Known {
                    used_usd_micros: None,
                    remaining_usd_micros: Some(25_000_000),
                    limit_usd_micros: None,
                }),
                ..Checkpoint::default()
            })),
            Step::Input(InputStep {
                offset_ms: 2_000,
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
                                }
                            },
                            "credits": {
                                "unlimited": true
                            }
                        })
                        .to_string(),
                    },
                },
            }),
            Step::Checkpoint(Box::new(Checkpoint {
                offset_ms: Some(3_000),
                account_extra_credits: Some(CheckpointAccountExtraCredits::Unlimited),
                ..Checkpoint::default()
            })),
        ],
    }
}

fn claude_gateway_spend_limit_sample(clock_epoch: Timestamp) -> Sample {
    let spend_reset = clock_epoch + SignedDuration::from_millis(DAILY_RESET_OFFSET_MS);
    Sample {
        adapter: "claude".to_owned(),
        version: "2.1.89".to_owned(),
        scenario: "gateway_spend_limit".to_owned(),
        provenance: Provenance::Synthetic,
        citation: "hand-written claude statusline rate_limits.spend_limit fixture".to_owned(),
        clock_epoch,
        workspace: "/workspace/sample".to_owned(),
        permission_mode: None,
        trim_stamp: None,
        steps: vec![
            Step::Input(InputStep {
                offset_ms: 0,
                channel: claude_session_start("00000000-0000-4000-8000-000000000611", "startup"),
            }),
            Step::Input(InputStep {
                offset_ms: 500,
                channel: claude_auth_status_probe(
                    0,
                    json!({
                        "loggedIn": true,
                        "authMethod": "third_party",
                        "apiProvider": "gateway"
                    }),
                ),
            }),
            Step::Input(InputStep {
                offset_ms: 1_000,
                channel: ChannelInput::Statusline {
                    payload: json!({
                        "session_id": "00000000-0000-4000-8000-000000000611",
                        "rate_limits": {
                            "spend_limit": {
                                "used_percentage": 74.0,
                                "resets_at": spend_reset.as_second()
                            }
                        }
                    }),
                },
            }),
            Step::Checkpoint(Box::new(Checkpoint {
                offset_ms: Some(2_000),
                account_windows: Some(vec![CheckpointAccountWindow {
                    duration_mins: None,
                    scope: Some(CheckpointAccountWindowScope {
                        id: "spend".to_owned(),
                        label: "$".to_owned(),
                    }),
                    used_percentage: Some(74),
                    resets_at_offset_ms: Some(DAILY_RESET_OFFSET_MS),
                }]),
                ..Checkpoint::default()
            })),
        ],
    }
}

fn claude_lapsed_subscription_sample(clock_epoch: Timestamp) -> Sample {
    Sample {
        adapter: "claude".to_owned(),
        version: "2.1.89".to_owned(),
        scenario: "lapsed_subscription".to_owned(),
        provenance: Provenance::Synthetic,
        citation: "hand-written claude HTTP 403 oauth_not_allowed_for_organization fixture"
            .to_owned(),
        clock_epoch,
        workspace: "/workspace/sample".to_owned(),
        permission_mode: None,
        trim_stamp: None,
        steps: vec![
            Step::Input(InputStep {
                offset_ms: 0,
                channel: claude_credentials_file("ref-lapsed", clock_epoch),
            }),
            Step::Input(InputStep {
                offset_ms: 500,
                channel: claude_auth_status_probe(
                    0,
                    json!({
                        "loggedIn": true,
                        "authMethod": "claude.ai",
                        "subscriptionType": "max",
                        "email": "sample@example.test",
                        "orgId": "org-sample-1"
                    }),
                ),
            }),
            Step::Input(InputStep {
                offset_ms: 1_000,
                channel: claude_profile_probe("sample@example.test", "org-sample-1"),
            }),
            Step::Input(InputStep {
                offset_ms: 1_500,
                channel: claude_usage_probe(
                    403,
                    json!({
                        "error": {
                            "type": "permission_error",
                            "details": {
                                "error_code": "oauth_not_allowed_for_organization"
                            }
                        }
                    }),
                ),
            }),
            Step::Checkpoint(Box::new(Checkpoint {
                offset_ms: Some(10_000),
                account_login: Some(CheckpointAccountLogin {
                    status: CheckpointAccountStatus::LoggedIn,
                    panel_present: true,
                    panel_logged_in: true,
                }),
                account_entitlement: Some(CheckpointAccountEntitlement::Lapsed),
                account_windows: Some(Vec::new()),
                ..Checkpoint::default()
            })),
        ],
    }
}

fn claude_credential_switch_sample(clock_epoch: Timestamp) -> Sample {
    let five_hour_a = clock_epoch + SignedDuration::from_millis(FIVE_HOUR_RESET_OFFSET_MS);
    let weekly_a = clock_epoch + SignedDuration::from_millis(WEEKLY_RESET_OFFSET_MS);
    let five_hour_b = clock_epoch + SignedDuration::from_millis(SWITCHED_FIVE_HOUR_RESET_OFFSET_MS);
    let weekly_b = clock_epoch + SignedDuration::from_millis(SWITCHED_WEEKLY_RESET_OFFSET_MS);
    Sample {
        adapter: "claude".to_owned(),
        version: "2.1.89".to_owned(),
        scenario: "credential_switch".to_owned(),
        provenance: Provenance::Synthetic,
        citation: "hand-written claude credential rotation and stale-session isolation fixture: resume keeps the old-key session alive so its late, higher statusline reading must be dropped by account key while the trailing usage probe fails"
            .to_owned(),
        clock_epoch,
        workspace: "/workspace/sample".to_owned(),
        permission_mode: None,
        trim_stamp: None,
        steps: vec![
            Step::Input(InputStep {
                offset_ms: 0,
                channel: claude_credentials_file("ref-account-a", clock_epoch),
            }),
            Step::Input(InputStep {
                offset_ms: 200,
                channel: claude_session_start("00000000-0000-4000-8000-000000000691", "startup"),
            }),
            Step::Input(InputStep {
                offset_ms: 400,
                channel: claude_auth_status_probe(
                    0,
                    json!({
                        "loggedIn": true,
                        "authMethod": "claude.ai",
                        "subscriptionType": "max",
                        "email": "alpha@example.test",
                        "orgId": "org-alpha"
                    }),
                ),
            }),
            Step::Input(InputStep {
                offset_ms: 600,
                channel: claude_profile_probe("alpha@example.test", "org-alpha"),
            }),
            Step::Input(InputStep {
                offset_ms: 800,
                channel: claude_usage_probe(
                    200,
                    json!({
                        "five_hour": {
                            "utilization": 34.0,
                            "resets_at": five_hour_a.to_string()
                        },
                        "seven_day": {
                            "utilization": 62.0,
                            "resets_at": weekly_a.to_string()
                        }
                    }),
                ),
            }),
            Step::Checkpoint(Box::new(Checkpoint {
                offset_ms: Some(10_000),
                account_key_ordinal: Some(1),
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
                ..Checkpoint::default()
            })),
            Step::Input(InputStep {
                offset_ms: 12_000,
                channel: claude_credentials_file("ref-account-b", clock_epoch),
            }),
            Step::Input(InputStep {
                offset_ms: 12_500,
                // Resume (not `clear`) keeps the earlier session alive alongside the new-key
                // session on the single synthetic pane so its late statusline reaches
                // `account_windows` and must be excluded by the production account-key guard.
                channel: claude_session_start("00000000-0000-4000-8000-000000000692", "resume"),
            }),
            Step::Input(InputStep {
                offset_ms: 13_000,
                channel: claude_auth_status_probe(
                    0,
                    json!({
                        "loggedIn": true,
                        "authMethod": "claude.ai",
                        "subscriptionType": "max",
                        "email": "beta@example.test",
                        "orgId": "org-beta"
                    }),
                ),
            }),
            Step::Input(InputStep {
                offset_ms: 13_500,
                channel: claude_profile_probe("beta@example.test", "org-beta"),
            }),
            Step::Input(InputStep {
                offset_ms: 14_000,
                channel: claude_usage_probe(503, json!({ "error": "service_unavailable" })),
            }),
            // The new account key's first usage probe fails, so no fresh reading exists: the old
            // windows must be excluded, leaving every earlier slot empty.
            Step::Checkpoint(Box::new(Checkpoint {
                offset_ms: Some(15_000),
                account_key_ordinal: Some(2),
                account_windows: Some(Vec::new()),
                ..Checkpoint::default()
            })),
            Step::Input(InputStep {
                offset_ms: 18_000,
                channel: claude_usage_probe(
                    200,
                    json!({
                        "five_hour": {
                            "utilization": 12.0,
                            "resets_at": five_hour_b.to_string()
                        },
                        "seven_day": {
                            "utilization": 18.0,
                            "resets_at": weekly_b.to_string()
                        }
                    }),
                ),
            }),
            // The new account key's usage probe has answered.
            Step::Checkpoint(Box::new(Checkpoint {
                offset_ms: Some(20_000),
                account_key_ordinal: Some(2),
                account_windows: Some(vec![
                    CheckpointAccountWindow {
                        duration_mins: Some(300),
                        scope: None,
                        used_percentage: Some(12),
                        resets_at_offset_ms: Some(SWITCHED_FIVE_HOUR_RESET_OFFSET_MS),
                    },
                    CheckpointAccountWindow {
                        duration_mins: Some(10_080),
                        scope: None,
                        used_percentage: Some(18),
                        resets_at_offset_ms: Some(SWITCHED_WEEKLY_RESET_OFFSET_MS),
                    },
                ]),
                ..Checkpoint::default()
            })),
            // Stale statusline from the old-key session, newer than the new key's answered probe
            // and with higher utilization (34% > 12%). The probe after it fails, so recency alone
            // cannot mask a missing account-key guard.
            Step::Input(InputStep {
                offset_ms: 25_000,
                channel: ChannelInput::Statusline {
                    payload: json!({
                        "session_id": "00000000-0000-4000-8000-000000000691",
                        "rate_limits": {
                            "five_hour": {
                                "used_percentage": 34.0,
                                "resets_at": five_hour_a.as_second()
                            }
                        }
                    }),
                },
            }),
            Step::Input(InputStep {
                offset_ms: 26_000,
                channel: claude_usage_probe(503, json!({ "error": "service_unavailable" })),
            }),
            Step::Checkpoint(Box::new(Checkpoint {
                offset_ms: Some(30_000),
                account_key_ordinal: Some(2),
                account_windows: Some(vec![
                    CheckpointAccountWindow {
                        duration_mins: Some(300),
                        scope: None,
                        used_percentage: Some(12),
                        resets_at_offset_ms: Some(SWITCHED_FIVE_HOUR_RESET_OFFSET_MS),
                    },
                    CheckpointAccountWindow {
                        duration_mins: Some(10_080),
                        scope: None,
                        used_percentage: Some(18),
                        resets_at_offset_ms: Some(SWITCHED_WEEKLY_RESET_OFFSET_MS),
                    },
                ]),
                ..Checkpoint::default()
            })),
        ],
    }
}

fn codex_credential_switch_drop_sample(clock_epoch: Timestamp) -> Sample {
    let five_hour_a = clock_epoch + SignedDuration::from_millis(FIVE_HOUR_RESET_OFFSET_MS);
    let weekly_a = clock_epoch + SignedDuration::from_millis(WEEKLY_RESET_OFFSET_MS);
    Sample {
        adapter: "codex".to_owned(),
        version: "0.118.0".to_owned(),
        scenario: "credential_switch".to_owned(),
        provenance: Provenance::Synthetic,
        citation: "hand-written codex auth.json switch dropping prior account windows".to_owned(),
        clock_epoch,
        workspace: "/workspace/sample".to_owned(),
        permission_mode: None,
        trim_stamp: None,
        steps: vec![
            Step::Input(InputStep {
                offset_ms: 0,
                channel: ChannelInput::File {
                    root: FileRoot::ProviderHome,
                    path: "auth.json".to_owned(),
                    content: json!({
                        "auth_mode": "chatgpt",
                        "tokens": {
                            "access_token": "tok-codex-a",
                            "account_id": "acct-codex-a"
                        }
                    })
                    .to_string(),
                },
            }),
            Step::Input(InputStep {
                offset_ms: 500,
                channel: ChannelInput::ProbeResponse {
                    response: CapturedProbe::Http {
                        url: "https://chatgpt.com/backend-api/wham/usage".to_owned(),
                        status: 200,
                        body: json!({
                            "plan_type": "plus",
                            "rate_limit": {
                                "primary_window": {
                                    "used_percent": 22.0,
                                    "reset_at": five_hour_a.as_second(),
                                    "limit_window_seconds": 18_000
                                },
                                "secondary_window": {
                                    "used_percent": 41.0,
                                    "reset_at": weekly_a.as_second(),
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
                account_key_ordinal: Some(1),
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
                ..Checkpoint::default()
            })),
            Step::Input(InputStep {
                offset_ms: 15_000,
                channel: ChannelInput::File {
                    root: FileRoot::ProviderHome,
                    path: "auth.json".to_owned(),
                    content: json!({
                        "auth_mode": "chatgpt",
                        "tokens": {
                            "access_token": "tok-codex-b",
                            "account_id": "acct-codex-b"
                        }
                    })
                    .to_string(),
                },
            }),
            Step::Input(InputStep {
                offset_ms: 15_500,
                channel: ChannelInput::ProbeResponse {
                    response: CapturedProbe::Http {
                        url: "https://chatgpt.com/backend-api/wham/usage".to_owned(),
                        status: 401,
                        body: r#"{"error":"unauthorized"}"#.to_owned(),
                    },
                },
            }),
            Step::Checkpoint(Box::new(Checkpoint {
                offset_ms: Some(20_000),
                account_key_ordinal: Some(2),
                account_windows: Some(Vec::new()),
                ..Checkpoint::default()
            })),
        ],
    }
}

fn claude_prompt_cache_countdown_sample(clock_epoch: Timestamp) -> Sample {
    Sample {
        adapter: "claude".to_owned(),
        version: "2.1.89".to_owned(),
        scenario: "context_fill".to_owned(),
        provenance: Provenance::Synthetic,
        citation: "hand-written claude completed-turn fixture for prompt_cache_clock".to_owned(),
        clock_epoch,
        workspace: "/workspace/sample".to_owned(),
        permission_mode: None,
        trim_stamp: None,
        steps: vec![
            Step::Input(InputStep {
                offset_ms: 0,
                channel: claude_user_prompt("00000000-0000-4000-8000-000000000141", "Warm cache"),
            }),
            Step::Input(InputStep {
                offset_ms: 2_000,
                channel: claude_stop("00000000-0000-4000-8000-000000000141"),
            }),
            Step::Checkpoint(Box::new(Checkpoint {
                offset_ms: Some(5_000),
                prompt_cache_clock: Some(CheckpointPromptCacheClock {
                    ceiling_secs: 3_600,
                    last_request_offset_ms: Some(0),
                }),
                ..Checkpoint::default()
            })),
        ],
    }
}

fn codex_prompt_cache_countdown_sample(clock_epoch: Timestamp) -> Sample {
    Sample {
        adapter: "codex".to_owned(),
        version: "0.118.0".to_owned(),
        scenario: "context_fill".to_owned(),
        provenance: Provenance::Synthetic,
        citation: "hand-written codex completed-turn fixture for prompt_cache_clock".to_owned(),
        clock_epoch,
        workspace: "/workspace/sample".to_owned(),
        permission_mode: None,
        trim_stamp: None,
        steps: vec![
            Step::Input(InputStep {
                offset_ms: 0,
                channel: codex_user_prompt("00000000-0000-4000-8000-000000000142", "Warm cache"),
            }),
            Step::Input(InputStep {
                offset_ms: 2_000,
                channel: codex_stop("00000000-0000-4000-8000-000000000142"),
            }),
            Step::Checkpoint(Box::new(Checkpoint {
                offset_ms: Some(5_000),
                prompt_cache_clock: Some(CheckpointPromptCacheClock {
                    ceiling_secs: 1_800,
                    last_request_offset_ms: Some(0),
                }),
                ..Checkpoint::default()
            })),
        ],
    }
}

#[test]
fn billing_mode_requires_both_modes_and_rejects_unknown_default_false() {
    let epoch = "2026-10-09T12:00:00Z".parse::<Timestamp>().unwrap();
    let before_spawns = spawn_count();
    for (kind, sample) in [
        ("codex", codex_billing_mode_sample(epoch)),
        ("claude", claude_billing_mode_sample(epoch)),
    ] {
        let report = build_report(&[loaded(sample)]).expect("billing_mode replays");
        let entry = report
            .adapters
            .iter()
            .find(|entry| entry.summary.kind == kind)
            .unwrap();
        assert!(
            entry.versions[0].scenarios[0].unmet.is_empty(),
            "{kind} billing_mode checkpoints must match: {:?}",
            entry.versions[0].scenarios[0].unmet
        );
        assert_eq!(
            outcome_for(&report, kind, "account.billing_mode"),
            &ElementOutcome::Observed {
                scenario: "billing_mode",
                provenance: Provenance::Synthetic,
            },
            "{kind} must observe account.billing_mode"
        );
    }

    // Negative 1: single mode (only unmetered) is not enough for billing_mode.
    let mut single_mode = claude_billing_mode_sample(epoch);
    single_mode.steps.truncate(3);
    let single_report = build_report(&[loaded(single_mode)]).expect("single-mode replays");
    let claude = single_report
        .adapters
        .iter()
        .find(|entry| entry.summary.kind == "claude")
        .unwrap();
    assert!(claude.versions[0].scenarios[0].unmet.is_empty());
    assert_eq!(
        outcome_for(&single_report, "claude", "account.billing_mode"),
        &ElementOutcome::Untested,
        "one billing mode alone must not observe account.billing_mode"
    );

    // Negative 2: unknown metering (`account.metered == None`) defaults `panel.metered` to false,
    // so replay must leave `account_metered` absent instead of letting default false pass.
    let unknown_metering = Sample {
        adapter: "codex".to_owned(),
        version: "0.118.0".to_owned(),
        scenario: "billing_mode".to_owned(),
        provenance: Provenance::Synthetic,
        citation: "codex login status unknown metering negative fixture".to_owned(),
        clock_epoch: epoch,
        workspace: "/workspace/sample".to_owned(),
        permission_mode: None,
        trim_stamp: None,
        steps: vec![
            Step::Input(InputStep {
                offset_ms: 0,
                channel: codex_user_prompt("00000000-0000-4000-8000-000000000509", "Check mode"),
            }),
            Step::Input(InputStep {
                offset_ms: 500,
                channel: ChannelInput::ProbeResponse {
                    response: CapturedProbe::Subprocess {
                        program: "codex".to_owned(),
                        args: vec!["login".to_owned(), "status".to_owned()],
                        exit_code: 0,
                        stdout: "Logged in using access token\n".to_owned(),
                        stderr: String::new(),
                    },
                },
            }),
            Step::Checkpoint(Box::new(Checkpoint {
                offset_ms: Some(1_000),
                account_metered: Some(false),
                ..Checkpoint::default()
            })),
        ],
    };
    let unknown_report =
        build_report(&[loaded(unknown_metering)]).expect("unknown-metering fixture replays");
    let codex = unknown_report
        .adapters
        .iter()
        .find(|entry| entry.summary.kind == "codex")
        .unwrap();
    assert_eq!(codex.versions[0].scenarios[0].unmet.len(), 1);
    assert_eq!(
        codex.versions[0].scenarios[0].unmet[0]
            .projected
            .account_metered,
        None,
        "unknown metering must project None rather than panel default false"
    );
    assert_eq!(
        outcome_for(&unknown_report, "codex", "account.billing_mode"),
        &ElementOutcome::Untested
    );
    assert_eq!(spawn_count(), before_spawns);
}

#[test]
fn signed_out_status_observes_explicit_logout_and_rejects_unavailable_or_missing_panel() {
    let epoch = "2026-10-09T12:00:00Z".parse::<Timestamp>().unwrap();
    let before_spawns = spawn_count();
    let report = build_report(&[loaded(claude_signed_out_sample(epoch))])
        .expect("claude signed_out replays");
    let claude = report
        .adapters
        .iter()
        .find(|entry| entry.summary.kind == "claude")
        .unwrap();
    assert!(
        claude.versions[0].scenarios[0].unmet.is_empty(),
        "signed_out checkpoint must match: {:?}",
        claude.versions[0].scenarios[0].unmet
    );
    assert_eq!(
        outcome_for(&report, "claude", "account.signed_out_status"),
        &ElementOutcome::Observed {
            scenario: "signed_out",
            provenance: Provenance::Synthetic,
        }
    );

    // Negative 1: failed probe produces Unavailable, not LoggedOut.
    let unavailable_probe = Sample {
        adapter: "claude".to_owned(),
        version: "2.1.89".to_owned(),
        scenario: "signed_out".to_owned(),
        provenance: Provenance::Synthetic,
        citation: "failed auth probe negative fixture".to_owned(),
        clock_epoch: epoch,
        workspace: "/workspace/sample".to_owned(),
        permission_mode: None,
        trim_stamp: None,
        steps: vec![
            Step::Input(InputStep {
                offset_ms: 0,
                channel: claude_session_start("00000000-0000-4000-8000-000000000512", "startup"),
            }),
            Step::Input(InputStep {
                offset_ms: 500,
                channel: claude_auth_status_probe(1, json!({ "error": "boom" })),
            }),
            Step::Checkpoint(Box::new(Checkpoint {
                offset_ms: Some(1_000),
                account_login: Some(CheckpointAccountLogin {
                    status: CheckpointAccountStatus::Unavailable,
                    panel_present: true,
                    panel_logged_in: false,
                }),
                ..Checkpoint::default()
            })),
        ],
    };
    let unavail_report =
        build_report(&[loaded(unavailable_probe)]).expect("unavailable probe replays");
    let claude_unavail = unavail_report
        .adapters
        .iter()
        .find(|entry| entry.summary.kind == "claude")
        .unwrap();
    assert!(claude_unavail.versions[0].scenarios[0].unmet.is_empty());
    assert_eq!(
        outcome_for(&unavail_report, "claude", "account.signed_out_status"),
        &ElementOutcome::Untested,
        "Unavailable must not observe account.signed_out_status"
    );

    // Negative 2: logged out with no session has panel_present=false, so witness rejects it.
    let sessionless_logout = Sample {
        adapter: "claude".to_owned(),
        version: "2.1.89".to_owned(),
        scenario: "signed_out".to_owned(),
        provenance: Provenance::Synthetic,
        citation: "sessionless signed_out negative fixture".to_owned(),
        clock_epoch: epoch,
        workspace: "/workspace/sample".to_owned(),
        permission_mode: None,
        trim_stamp: None,
        steps: vec![
            Step::Input(InputStep {
                offset_ms: 0,
                channel: claude_auth_status_probe(1, json!({ "loggedIn": false })),
            }),
            Step::Checkpoint(Box::new(Checkpoint {
                offset_ms: Some(1_000),
                account_login: Some(CheckpointAccountLogin {
                    status: CheckpointAccountStatus::LoggedOut,
                    panel_present: false,
                    panel_logged_in: false,
                }),
                ..Checkpoint::default()
            })),
        ],
    };
    let sessionless_report =
        build_report(&[loaded(sessionless_logout)]).expect("sessionless logout replays");
    let claude_none = sessionless_report
        .adapters
        .iter()
        .find(|entry| entry.summary.kind == "claude")
        .unwrap();
    assert!(claude_none.versions[0].scenarios[0].unmet.is_empty());
    assert_eq!(
        outcome_for(&sessionless_report, "claude", "account.signed_out_status"),
        &ElementOutcome::Untested,
        "absent panel must not observe account.signed_out_status"
    );

    // Negative 3: a single logged-out checkpoint with no prior signed-in checkpoint cannot prove
    // a sign-out transition.
    let single_logout = Sample {
        adapter: "claude".to_owned(),
        version: "2.1.89".to_owned(),
        scenario: "signed_out".to_owned(),
        provenance: Provenance::Synthetic,
        citation: "single signed-out checkpoint without prior login negative fixture".to_owned(),
        clock_epoch: epoch,
        workspace: "/workspace/sample".to_owned(),
        permission_mode: None,
        trim_stamp: None,
        steps: vec![
            Step::Input(InputStep {
                offset_ms: 0,
                channel: claude_session_start("00000000-0000-4000-8000-000000000513", "startup"),
            }),
            Step::Input(InputStep {
                offset_ms: 500,
                channel: claude_auth_status_probe(1, json!({ "loggedIn": false })),
            }),
            Step::Checkpoint(Box::new(Checkpoint {
                offset_ms: Some(1_000),
                account_login: Some(CheckpointAccountLogin {
                    status: CheckpointAccountStatus::LoggedOut,
                    panel_present: true,
                    panel_logged_in: false,
                }),
                ..Checkpoint::default()
            })),
        ],
    };
    let single_logout_report =
        build_report(&[loaded(single_logout)]).expect("single logout replays");
    let claude_single = single_logout_report
        .adapters
        .iter()
        .find(|entry| entry.summary.kind == "claude")
        .unwrap();
    assert!(claude_single.versions[0].scenarios[0].unmet.is_empty());
    assert_eq!(
        outcome_for(&single_logout_report, "claude", "account.signed_out_status"),
        &ElementOutcome::Untested,
        "single LoggedOut checkpoint without a prior LoggedIn checkpoint must not observe account.signed_out_status"
    );
    assert_eq!(spawn_count(), before_spawns);
}

#[test]
fn other_duration_windows_observes_nonstandard_duration_and_rejects_standard_windows() {
    let epoch = "2026-10-09T12:00:00Z".parse::<Timestamp>().unwrap();
    let report = build_report(&[loaded(codex_other_rate_window_sample(epoch))])
        .expect("other_rate_window replays");
    let codex = report
        .adapters
        .iter()
        .find(|entry| entry.summary.kind == "codex")
        .unwrap();
    assert!(
        codex.versions[0].scenarios[0].unmet.is_empty(),
        "other_rate_window checkpoint must match: {:?}",
        codex.versions[0].scenarios[0].unmet
    );
    assert_eq!(
        outcome_for(&report, "codex", "account.other_duration_windows"),
        &ElementOutcome::Observed {
            scenario: "other_rate_window",
            provenance: Provenance::Synthetic,
        }
    );

    // Negative: standard 5h and 7d windows under scenario `other_rate_window` do not observe
    // account.other_duration_windows.
    let mut standard_only = codex_account_status_sample(epoch);
    standard_only.scenario = "other_rate_window".to_owned();
    let standard_report =
        build_report(&[loaded(standard_only)]).expect("standard windows replay cleanly");
    let codex_std = standard_report
        .adapters
        .iter()
        .find(|entry| entry.summary.kind == "codex")
        .unwrap();
    assert!(codex_std.versions[0].scenarios[0].unmet.is_empty());
    assert_eq!(
        outcome_for(&standard_report, "codex", "account.other_duration_windows"),
        &ElementOutcome::Untested,
        "5h and 7d windows must not observe account.other_duration_windows"
    );
}

#[test]
fn model_sub_limit_observes_model_scoped_window_and_rejects_unscoped_or_spend() {
    let epoch = "2026-10-09T12:00:00Z".parse::<Timestamp>().unwrap();
    let report = build_report(&[loaded(claude_model_sub_limit_sample(epoch))])
        .expect("model_sub_limit replays");
    let claude = report
        .adapters
        .iter()
        .find(|entry| entry.summary.kind == "claude")
        .unwrap();
    assert!(
        claude.versions[0].scenarios[0].unmet.is_empty(),
        "model_sub_limit checkpoint must match: {:?}",
        claude.versions[0].scenarios[0].unmet
    );
    assert_eq!(
        outcome_for(&report, "claude", "account.model_sub_limit"),
        &ElementOutcome::Observed {
            scenario: "model_sub_limit",
            provenance: Provenance::Synthetic,
        }
    );

    // Negative 1: unscoped windows only do not observe account.model_sub_limit.
    let mut unscoped = claude_account_status_sample(epoch);
    unscoped.scenario = "model_sub_limit".to_owned();
    let unscoped_report = build_report(&[loaded(unscoped)]).expect("unscoped replays");
    assert_eq!(
        outcome_for(&unscoped_report, "claude", "account.model_sub_limit"),
        &ElementOutcome::Untested
    );

    // Negative 2: spend-scoped gateway window does not observe account.model_sub_limit.
    let mut spend_only = claude_gateway_spend_limit_sample(epoch);
    spend_only.scenario = "model_sub_limit".to_owned();
    let spend_report = build_report(&[loaded(spend_only)]).expect("spend window replays");
    assert_eq!(
        outcome_for(&spend_report, "claude", "account.model_sub_limit"),
        &ElementOutcome::Untested
    );
}

#[test]
fn extra_credits_observes_provider_amounts_and_rejects_disabled_bare_ceiling_or_api_key() {
    let epoch = "2026-10-09T12:00:00Z".parse::<Timestamp>().unwrap();
    for (kind, sample) in [
        ("claude", claude_extra_credits_sample(epoch)),
        ("codex", codex_extra_credits_sample(epoch)),
    ] {
        let report = build_report(&[loaded(sample)]).expect("extra_credits replays");
        let entry = report
            .adapters
            .iter()
            .find(|entry| entry.summary.kind == kind)
            .unwrap();
        assert!(
            entry.versions[0].scenarios[0].unmet.is_empty(),
            "{kind} extra_credits must match: {:?}",
            entry.versions[0].scenarios[0].unmet
        );
        assert_eq!(
            outcome_for(&report, kind, "account.extra_credits"),
            &ElementOutcome::Observed {
                scenario: "extra_credits",
                provenance: Provenance::Synthetic,
            },
            "{kind} must observe account.extra_credits"
        );
    }

    // Negative 1: disabled extra_usage does not observe account.extra_credits.
    let five_hour_reset = epoch + SignedDuration::from_millis(FIVE_HOUR_RESET_OFFSET_MS);
    let mut disabled = claude_extra_credits_sample(epoch);
    disabled.steps[3] = Step::Input(InputStep {
        offset_ms: 1_500,
        channel: claude_usage_probe(
            200,
            json!({
                "five_hour": {
                    "utilization": 34.0,
                    "resets_at": five_hour_reset.to_string()
                },
                "extra_usage": {
                    "is_enabled": false
                }
            }),
        ),
    });
    disabled.steps[4] = Step::Checkpoint(Box::new(Checkpoint {
        offset_ms: Some(10_000),
        account_extra_credits: Some(CheckpointAccountExtraCredits::Disabled),
        ..Checkpoint::default()
    }));
    let disabled_report = build_report(&[loaded(disabled)]).expect("disabled credits replays");
    assert_eq!(
        outcome_for(&disabled_report, "claude", "account.extra_credits"),
        &ElementOutcome::Untested
    );

    // Negative 2: bare ceiling with neither used nor remaining does not observe
    // account.extra_credits.
    let mut bare_limit = claude_extra_credits_sample(epoch);
    bare_limit.steps[3] = Step::Input(InputStep {
        offset_ms: 1_500,
        channel: claude_usage_probe(
            200,
            json!({
                "five_hour": {
                    "utilization": 34.0,
                    "resets_at": five_hour_reset.to_string()
                },
                "extra_usage": {
                    "is_enabled": true,
                    "monthly_limit": 5000.0
                }
            }),
        ),
    });
    bare_limit.steps[4] = Step::Checkpoint(Box::new(Checkpoint {
        offset_ms: Some(10_000),
        account_extra_credits: Some(CheckpointAccountExtraCredits::Known {
            used_usd_micros: None,
            remaining_usd_micros: None,
            limit_usd_micros: Some(50_000_000),
        }),
        ..Checkpoint::default()
    }));
    let bare_report = build_report(&[loaded(bare_limit)]).expect("bare limit replays");
    assert_eq!(
        outcome_for(&bare_report, "claude", "account.extra_credits"),
        &ElementOutcome::Untested
    );

    // Negative 3: unmetered API-key login does not project provider extra credits.
    let api_key_credits = Sample {
        adapter: "claude".to_owned(),
        version: "2.1.89".to_owned(),
        scenario: "extra_credits".to_owned(),
        provenance: Provenance::Synthetic,
        citation: "unmetered API-key negative extra_credits fixture".to_owned(),
        clock_epoch: epoch,
        workspace: "/workspace/sample".to_owned(),
        permission_mode: None,
        trim_stamp: None,
        steps: vec![
            Step::Input(InputStep {
                offset_ms: 0,
                channel: claude_session_start("00000000-0000-4000-8000-000000000609", "startup"),
            }),
            Step::Input(InputStep {
                offset_ms: 500,
                channel: claude_auth_status_probe(
                    0,
                    json!({
                        "loggedIn": true,
                        "authMethod": "apiKey"
                    }),
                ),
            }),
            Step::Checkpoint(Box::new(Checkpoint {
                offset_ms: Some(1_000),
                account_extra_credits: Some(CheckpointAccountExtraCredits::Known {
                    used_usd_micros: Some(0),
                    remaining_usd_micros: None,
                    limit_usd_micros: None,
                }),
                ..Checkpoint::default()
            })),
        ],
    };
    let api_key_report =
        build_report(&[loaded(api_key_credits)]).expect("api-key negative fixture replays");
    let claude = api_key_report
        .adapters
        .iter()
        .find(|entry| entry.summary.kind == "claude")
        .unwrap();
    assert_eq!(claude.versions[0].scenarios[0].unmet.len(), 1);
    assert_eq!(
        claude.versions[0].scenarios[0].unmet[0]
            .projected
            .account_extra_credits,
        None
    );
    assert_eq!(
        outcome_for(&api_key_report, "claude", "account.extra_credits"),
        &ElementOutcome::Untested
    );
}

#[test]
fn gateway_spend_limit_observes_spend_window_and_rejects_reset_only_or_timed_quota() {
    let epoch = "2026-10-09T12:00:00Z".parse::<Timestamp>().unwrap();
    let report = build_report(&[loaded(claude_gateway_spend_limit_sample(epoch))])
        .expect("gateway_spend_limit replays");
    let claude = report
        .adapters
        .iter()
        .find(|entry| entry.summary.kind == "claude")
        .unwrap();
    assert!(
        claude.versions[0].scenarios[0].unmet.is_empty(),
        "gateway_spend_limit checkpoint must match: {:?}",
        claude.versions[0].scenarios[0].unmet
    );
    assert_eq!(
        outcome_for(&report, "claude", "account.gateway_spend_limit"),
        &ElementOutcome::Observed {
            scenario: "gateway_spend_limit",
            provenance: Provenance::Synthetic,
        }
    );

    // Negative 1: reset-only spend_limit without used_percentage does not observe
    // account.gateway_spend_limit.
    let spend_reset = epoch + SignedDuration::from_millis(DAILY_RESET_OFFSET_MS);
    let mut reset_only = claude_gateway_spend_limit_sample(epoch);
    reset_only.steps[2] = Step::Input(InputStep {
        offset_ms: 1_000,
        channel: ChannelInput::Statusline {
            payload: json!({
                "session_id": "00000000-0000-4000-8000-000000000611",
                "rate_limits": {
                    "spend_limit": {
                        "resets_at": spend_reset.as_second()
                    }
                }
            }),
        },
    });
    reset_only.steps[3] = Step::Checkpoint(Box::new(Checkpoint {
        offset_ms: Some(2_000),
        account_windows: Some(Vec::new()),
        ..Checkpoint::default()
    }));
    let reset_report = build_report(&[loaded(reset_only)]).expect("reset-only spend replays");
    let claude_reset = reset_report
        .adapters
        .iter()
        .find(|entry| entry.summary.kind == "claude")
        .unwrap();
    assert!(claude_reset.versions[0].scenarios[0].unmet.is_empty());
    assert_eq!(
        outcome_for(&reset_report, "claude", "account.gateway_spend_limit"),
        &ElementOutcome::Untested
    );

    // Negative 2: timed 5h quota does not observe account.gateway_spend_limit.
    let mut timed_only = claude_account_status_sample(epoch);
    timed_only.scenario = "gateway_spend_limit".to_owned();
    let timed_report = build_report(&[loaded(timed_only)]).expect("timed quota replays");
    assert_eq!(
        outcome_for(&timed_report, "claude", "account.gateway_spend_limit"),
        &ElementOutcome::Untested
    );
}

#[test]
fn lapsed_subscription_observes_lapsed_while_logged_in_and_rejects_plain_403() {
    let epoch = "2026-10-09T12:00:00Z".parse::<Timestamp>().unwrap();
    let report = build_report(&[loaded(claude_lapsed_subscription_sample(epoch))])
        .expect("lapsed_subscription replays");
    let claude = report
        .adapters
        .iter()
        .find(|entry| entry.summary.kind == "claude")
        .unwrap();
    assert!(
        claude.versions[0].scenarios[0].unmet.is_empty(),
        "lapsed_subscription checkpoint must match: {:?}",
        claude.versions[0].scenarios[0].unmet
    );
    assert_eq!(
        outcome_for(&report, "claude", "account.lapsed_subscription"),
        &ElementOutcome::Observed {
            scenario: "lapsed_subscription",
            provenance: Provenance::Synthetic,
        }
    );

    // Negative: plain HTTP 403 without `oauth_not_allowed_for_organization` stays Ok.
    let mut plain_403 = claude_lapsed_subscription_sample(epoch);
    plain_403.steps[3] = Step::Input(InputStep {
        offset_ms: 1_500,
        channel: claude_usage_probe(403, json!({ "error": { "type": "forbidden" } })),
    });
    plain_403.steps[4] = Step::Checkpoint(Box::new(Checkpoint {
        offset_ms: Some(10_000),
        account_login: Some(CheckpointAccountLogin {
            status: CheckpointAccountStatus::LoggedIn,
            panel_present: true,
            panel_logged_in: true,
        }),
        account_entitlement: Some(CheckpointAccountEntitlement::Ok),
        ..Checkpoint::default()
    }));
    let plain_report = build_report(&[loaded(plain_403)]).expect("plain 403 replays");
    let claude_plain = plain_report
        .adapters
        .iter()
        .find(|entry| entry.summary.kind == "claude")
        .unwrap();
    assert!(claude_plain.versions[0].scenarios[0].unmet.is_empty());
    assert_eq!(
        outcome_for(&plain_report, "claude", "account.lapsed_subscription"),
        &ElementOutcome::Untested
    );
}

#[test]
fn credential_change_isolation_observes_key_switch_and_rejects_same_key_or_carried_readings() {
    let epoch = "2026-10-09T12:00:00Z".parse::<Timestamp>().unwrap();
    for (kind, sample) in [
        ("claude", claude_credential_switch_sample(epoch)),
        ("codex", codex_credential_switch_drop_sample(epoch)),
    ] {
        let report = build_report(&[loaded(sample)]).expect("credential_switch replays");
        let entry = report
            .adapters
            .iter()
            .find(|entry| entry.summary.kind == kind)
            .unwrap();
        assert!(
            entry.versions[0].scenarios[0].unmet.is_empty(),
            "{kind} credential_switch must match: {:?}",
            entry.versions[0].scenarios[0].unmet
        );
        assert_eq!(
            outcome_for(&report, kind, "account.credential_change_isolation"),
            &ElementOutcome::Observed {
                scenario: "credential_switch",
                provenance: Provenance::Synthetic,
            },
            "{kind} must observe account.credential_change_isolation"
        );
        let rendered = render_report_json(&report).expect("report serializes");
        assert!(
            !rendered.contains("ref-account-a")
                && !rendered.contains("ref-account-b")
                && !rendered.contains("acct-codex-a")
                && !rendered.contains("acct-codex-b"),
            "opaque account keys must never appear in report output"
        );
    }

    // Negative 1: account key does not change across checkpoints (even though windows update).
    let five_hour_b = epoch + SignedDuration::from_millis(SWITCHED_FIVE_HOUR_RESET_OFFSET_MS);
    let weekly_b = epoch + SignedDuration::from_millis(SWITCHED_WEEKLY_RESET_OFFSET_MS);
    let mut same_key = claude_credential_switch_sample(epoch);
    same_key.citation = "same-key negative credential switch fixture".to_owned();
    same_key.steps.truncate(6);
    same_key.steps.extend([
        Step::Input(InputStep {
            offset_ms: 14_500,
            channel: claude_usage_probe(
                200,
                json!({
                    "five_hour": {
                        "utilization": 55.0,
                        "resets_at": five_hour_b.to_string()
                    },
                    "seven_day": {
                        "utilization": 70.0,
                        "resets_at": weekly_b.to_string()
                    }
                }),
            ),
        }),
        Step::Checkpoint(Box::new(Checkpoint {
            offset_ms: Some(20_000),
            account_key_ordinal: Some(1),
            account_windows: Some(vec![
                CheckpointAccountWindow {
                    duration_mins: Some(300),
                    scope: None,
                    used_percentage: Some(55),
                    resets_at_offset_ms: Some(SWITCHED_FIVE_HOUR_RESET_OFFSET_MS),
                },
                CheckpointAccountWindow {
                    duration_mins: Some(10_080),
                    scope: None,
                    used_percentage: Some(70),
                    resets_at_offset_ms: Some(SWITCHED_WEEKLY_RESET_OFFSET_MS),
                },
            ]),
            ..Checkpoint::default()
        })),
    ]);
    let same_key_report = build_report(&[loaded(same_key)]).expect("same-key fixture replays");
    let claude_same = same_key_report
        .adapters
        .iter()
        .find(|entry| entry.summary.kind == "claude")
        .unwrap();
    assert!(
        claude_same.versions[0].scenarios[0].unmet.is_empty(),
        "same-key negative checkpoints must match: {:?}",
        claude_same.versions[0].scenarios[0].unmet
    );
    assert_eq!(
        outcome_for(
            &same_key_report,
            "claude",
            "account.credential_change_isolation"
        ),
        &ElementOutcome::Untested,
        "unchanged account_key_ordinal must not observe credential isolation"
    );

    // Negative 2: the key switches while the staged usage response keeps answering with the first
    // account's numbers, so the later checkpoint shows the same readings under the new key. The
    // witness cannot tell that from a carried reading and must not observe.
    let mut carried = claude_credential_switch_sample(epoch);
    carried.citation = "carried-reading negative credential switch fixture".to_owned();
    carried.steps.truncate(6);
    carried.steps.extend([
        Step::Input(InputStep {
            offset_ms: 12_000,
            channel: claude_credentials_file("ref-account-b", epoch),
        }),
        Step::Input(InputStep {
            offset_ms: 12_500,
            channel: claude_session_start("00000000-0000-4000-8000-000000000692", "clear"),
        }),
        Step::Input(InputStep {
            offset_ms: 13_000,
            channel: claude_auth_status_probe(
                0,
                json!({
                    "loggedIn": true,
                    "authMethod": "claude.ai",
                    "subscriptionType": "max",
                    "email": "beta@example.test",
                    "orgId": "org-beta"
                }),
            ),
        }),
        Step::Input(InputStep {
            offset_ms: 13_500,
            channel: claude_profile_probe("beta@example.test", "org-beta"),
        }),
        Step::Checkpoint(Box::new(Checkpoint {
            offset_ms: Some(20_000),
            account_key_ordinal: Some(2),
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
            ..Checkpoint::default()
        })),
    ]);
    let carried_report = build_report(&[loaded(carried)]).expect("carried fixture replays");
    let claude_carried = carried_report
        .adapters
        .iter()
        .find(|entry| entry.summary.kind == "claude")
        .unwrap();
    assert!(
        claude_carried.versions[0].scenarios[0].unmet.is_empty(),
        "carried-reading negative checkpoints must match: {:?}",
        claude_carried.versions[0].scenarios[0].unmet
    );
    assert_eq!(
        outcome_for(
            &carried_report,
            "claude",
            "account.credential_change_isolation"
        ),
        &ElementOutcome::Untested,
        "carried prior window readings must not observe credential isolation"
    );

    // Negative 3: production drops prior readings when the post-switch checkpoint expects them to
    // carry over with no new probe.
    let mut expects_carry = claude_credential_switch_sample(epoch);
    expects_carry.steps[11] = Step::Checkpoint(Box::new(Checkpoint {
        offset_ms: Some(15_000),
        account_key_ordinal: Some(2),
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
        ..Checkpoint::default()
    }));
    let mismatch_report =
        build_report(&[loaded(expects_carry)]).expect("mismatch carry fixture replays");
    let claude_mismatch = mismatch_report
        .adapters
        .iter()
        .find(|entry| entry.summary.kind == "claude")
        .unwrap();
    assert_eq!(claude_mismatch.versions[0].scenarios[0].unmet.len(), 1);
    assert_eq!(
        claude_mismatch.versions[0].scenarios[0].unmet[0]
            .projected
            .account_key_ordinal,
        Some(2)
    );
    assert_eq!(
        claude_mismatch.versions[0].scenarios[0].unmet[0]
            .projected
            .account_windows,
        Some(Vec::new())
    );
    assert_eq!(
        outcome_for(
            &mismatch_report,
            "claude",
            "account.credential_change_isolation"
        ),
        &ElementOutcome::Untested
    );
}

#[test]
fn credential_change_isolation_rejects_overwrite_only_and_carried_middle_checkpoint() {
    let epoch = "2026-10-09T12:00:00Z".parse::<Timestamp>().unwrap();
    let five_hour_b = epoch + SignedDuration::from_millis(SWITCHED_FIVE_HOUR_RESET_OFFSET_MS);
    let weekly_b = epoch + SignedDuration::from_millis(SWITCHED_WEEKLY_RESET_OFFSET_MS);

    // Negative: overwrite-only switch where every later slot is filled by a fresh probe.
    let mut overwrite_only = claude_credential_switch_sample(epoch);
    overwrite_only.citation =
        "overwrite-only credential switch fixture with no empty slot".to_owned();
    overwrite_only.steps.truncate(6);
    overwrite_only.steps.extend([
        Step::Input(InputStep {
            offset_ms: 12_000,
            channel: claude_credentials_file("ref-account-b", epoch),
        }),
        Step::Input(InputStep {
            offset_ms: 12_500,
            channel: claude_session_start("00000000-0000-4000-8000-000000000696", "clear"),
        }),
        Step::Input(InputStep {
            offset_ms: 13_000,
            channel: claude_auth_status_probe(
                0,
                json!({
                    "loggedIn": true,
                    "authMethod": "claude.ai",
                    "subscriptionType": "max",
                    "email": "beta@example.test",
                    "orgId": "org-beta"
                }),
            ),
        }),
        Step::Input(InputStep {
            offset_ms: 13_500,
            channel: claude_profile_probe("beta@example.test", "org-beta"),
        }),
        Step::Input(InputStep {
            offset_ms: 14_500,
            channel: claude_usage_probe(
                200,
                json!({
                    "five_hour": {
                        "utilization": 12.0,
                        "resets_at": five_hour_b.to_string()
                    },
                    "seven_day": {
                        "utilization": 18.0,
                        "resets_at": weekly_b.to_string()
                    }
                }),
            ),
        }),
        Step::Checkpoint(Box::new(Checkpoint {
            offset_ms: Some(20_000),
            account_key_ordinal: Some(2),
            account_windows: Some(vec![
                CheckpointAccountWindow {
                    duration_mins: Some(300),
                    scope: None,
                    used_percentage: Some(12),
                    resets_at_offset_ms: Some(SWITCHED_FIVE_HOUR_RESET_OFFSET_MS),
                },
                CheckpointAccountWindow {
                    duration_mins: Some(10_080),
                    scope: None,
                    used_percentage: Some(18),
                    resets_at_offset_ms: Some(SWITCHED_WEEKLY_RESET_OFFSET_MS),
                },
            ]),
            ..Checkpoint::default()
        })),
    ]);
    let overwrite_report = build_report(&[loaded(overwrite_only)]).expect("overwrite replays");
    let overwrite_entry = overwrite_report
        .adapters
        .iter()
        .find(|entry| entry.summary.kind == "claude")
        .unwrap();
    assert!(
        overwrite_entry.versions[0].scenarios[0].unmet.is_empty(),
        "overwrite-only checkpoints must match replay: {:?}",
        overwrite_entry.versions[0].scenarios[0].unmet
    );
    assert_eq!(
        outcome_for(
            &overwrite_report,
            "claude",
            "account.credential_change_isolation"
        ),
        &ElementOutcome::Untested,
        "overwrite-only switch with every later slot filled must not observe credential isolation"
    );

    // Negative: A(W) -> B(still W) -> B(V). The staged usage response still answers with W at
    // the middle checkpoint, which reads as a carried W and must stay untested even though the
    // final checkpoint replaces W with V.
    let mut carried_middle = claude_credential_switch_sample(epoch);
    carried_middle.citation =
        "carried-middle credential switch fixture A(W) -> B(W) -> B(V)".to_owned();
    carried_middle.steps.truncate(6);
    carried_middle.steps.extend([
        Step::Input(InputStep {
            offset_ms: 12_000,
            channel: claude_credentials_file("ref-account-b", epoch),
        }),
        Step::Input(InputStep {
            offset_ms: 12_500,
            channel: claude_session_start("00000000-0000-4000-8000-000000000698", "clear"),
        }),
        Step::Input(InputStep {
            offset_ms: 13_000,
            channel: claude_auth_status_probe(
                0,
                json!({
                    "loggedIn": true,
                    "authMethod": "claude.ai",
                    "subscriptionType": "max",
                    "email": "beta@example.test",
                    "orgId": "org-beta"
                }),
            ),
        }),
        Step::Input(InputStep {
            offset_ms: 13_500,
            channel: claude_profile_probe("beta@example.test", "org-beta"),
        }),
        Step::Checkpoint(Box::new(Checkpoint {
            offset_ms: Some(15_000),
            account_key_ordinal: Some(2),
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
            ..Checkpoint::default()
        })),
        Step::Input(InputStep {
            offset_ms: 18_000,
            channel: claude_usage_probe(
                200,
                json!({
                    "five_hour": {
                        "utilization": 12.0,
                        "resets_at": five_hour_b.to_string()
                    },
                    "seven_day": {
                        "utilization": 18.0,
                        "resets_at": weekly_b.to_string()
                    }
                }),
            ),
        }),
        Step::Checkpoint(Box::new(Checkpoint {
            offset_ms: Some(20_000),
            account_key_ordinal: Some(2),
            account_windows: Some(vec![
                CheckpointAccountWindow {
                    duration_mins: Some(300),
                    scope: None,
                    used_percentage: Some(12),
                    resets_at_offset_ms: Some(SWITCHED_FIVE_HOUR_RESET_OFFSET_MS),
                },
                CheckpointAccountWindow {
                    duration_mins: Some(10_080),
                    scope: None,
                    used_percentage: Some(18),
                    resets_at_offset_ms: Some(SWITCHED_WEEKLY_RESET_OFFSET_MS),
                },
            ]),
            ..Checkpoint::default()
        })),
    ]);
    let carried_middle_report =
        build_report(&[loaded(carried_middle)]).expect("carried-middle replays");
    let carried_middle_entry = carried_middle_report
        .adapters
        .iter()
        .find(|entry| entry.summary.kind == "claude")
        .unwrap();
    assert!(
        carried_middle_entry.versions[0].scenarios[0]
            .unmet
            .is_empty(),
        "carried-middle checkpoints must match replay: {:?}",
        carried_middle_entry.versions[0].scenarios[0].unmet
    );
    assert_eq!(
        outcome_for(
            &carried_middle_report,
            "claude",
            "account.credential_change_isolation"
        ),
        &ElementOutcome::Untested,
        "carried reading at middle checkpoint must prevent observing credential isolation"
    );
}

#[test]
fn prompt_cache_countdown_observes_clock_with_request_and_rejects_ttl_only_or_off() {
    let epoch = "2026-10-09T12:00:00Z".parse::<Timestamp>().unwrap();
    for (kind, sample) in [
        ("claude", claude_prompt_cache_countdown_sample(epoch)),
        ("codex", codex_prompt_cache_countdown_sample(epoch)),
    ] {
        let report =
            build_report(&[loaded(sample)]).expect("prompt cache countdown fixture replays");
        let entry = report
            .adapters
            .iter()
            .find(|entry| entry.summary.kind == kind)
            .unwrap();
        assert!(
            entry.versions[0].scenarios[0].unmet.is_empty(),
            "{kind} prompt_cache_clock must match: {:?}",
            entry.versions[0].scenarios[0].unmet
        );
        assert_eq!(
            outcome_for(&report, kind, "live_figures.prompt_cache_countdown"),
            &ElementOutcome::Observed {
                scenario: "context_fill",
                provenance: Provenance::Synthetic,
            },
            "{kind} must observe live_figures.prompt_cache_countdown"
        );
    }

    // Negative 1: open turn without Stop or recorded api-request projects TTL-only clock.
    let ttl_only = Sample {
        adapter: "claude".to_owned(),
        version: "2.1.89".to_owned(),
        scenario: "context_fill".to_owned(),
        provenance: Provenance::Synthetic,
        citation: "TTL-only open turn negative fixture for prompt_cache_clock".to_owned(),
        clock_epoch: epoch,
        workspace: "/workspace/sample".to_owned(),
        permission_mode: None,
        trim_stamp: None,
        steps: vec![
            Step::Input(InputStep {
                offset_ms: 0,
                channel: claude_user_prompt("00000000-0000-4000-8000-000000000143", "Open turn"),
            }),
            Step::Checkpoint(Box::new(Checkpoint {
                offset_ms: Some(1_000),
                prompt_cache_clock: Some(CheckpointPromptCacheClock {
                    ceiling_secs: 3_600,
                    last_request_offset_ms: None,
                }),
                ..Checkpoint::default()
            })),
        ],
    };
    let ttl_report = build_report(&[loaded(ttl_only)]).expect("TTL-only fixture replays");
    let claude_ttl = ttl_report
        .adapters
        .iter()
        .find(|entry| entry.summary.kind == "claude")
        .unwrap();
    assert!(
        claude_ttl.versions[0].scenarios[0].unmet.is_empty(),
        "TTL-only checkpoint must match: {:?}",
        claude_ttl.versions[0].scenarios[0].unmet
    );
    assert_eq!(
        outcome_for(&ttl_report, "claude", "live_figures.prompt_cache_countdown"),
        &ElementOutcome::Untested,
        "TTL-only clock without last_request_offset_ms must not observe prompt_cache_countdown"
    );

    // Negative 2: Antigravity has PromptCacheLifetime::Off, so card.cache stays None.
    let antigravity_off = Sample {
        adapter: "antigravity".to_owned(),
        version: "1.5.25".to_owned(),
        scenario: "context_fill".to_owned(),
        provenance: Provenance::Synthetic,
        citation: "antigravity PromptCacheLifetime::Off negative fixture for prompt_cache_clock"
            .to_owned(),
        clock_epoch: epoch,
        workspace: "/workspace/sample".to_owned(),
        permission_mode: None,
        trim_stamp: None,
        steps: vec![
            Step::Input(InputStep {
                offset_ms: 0,
                channel: ChannelInput::Hook {
                    event: "PreInvocation".to_owned(),
                    payload: json!({
                        "conversationId": "00000000-0000-4000-8000-000000000144",
                        "cwd": "/workspace/sample",
                        "hookEventName": "PreInvocation",
                        "initialNumSteps": 1,
                        "invocationNum": 0,
                        "lastUserInput": "Check cache",
                        "rootConversationId": "00000000-0000-4000-8000-000000000144",
                        "workspacePaths": ["/workspace/sample"]
                    }),
                },
            }),
            Step::Input(InputStep {
                offset_ms: 1_000,
                channel: ChannelInput::Hook {
                    event: "Stop".to_owned(),
                    payload: json!({
                        "conversationId": "00000000-0000-4000-8000-000000000144",
                        "cwd": "/workspace/sample",
                        "hookEventName": "Stop",
                        "rootConversationId": "00000000-0000-4000-8000-000000000144",
                        "terminationReason": "TERMINATION_REASON_NORMAL"
                    }),
                },
            }),
            Step::Checkpoint(Box::new(Checkpoint {
                offset_ms: Some(2_000),
                prompt_cache_clock: Some(CheckpointPromptCacheClock {
                    ceiling_secs: 3_600,
                    last_request_offset_ms: Some(0),
                }),
                ..Checkpoint::default()
            })),
        ],
    };
    let agy_report = build_report(&[loaded(antigravity_off)])
        .expect("antigravity prompt cache countdown negative replays");
    let agy = agy_report
        .adapters
        .iter()
        .find(|entry| entry.summary.kind == "antigravity")
        .unwrap();
    assert_eq!(agy.versions[0].scenarios[0].unmet.len(), 1);
    assert_eq!(
        agy.versions[0].scenarios[0].unmet[0]
            .projected
            .prompt_cache_clock,
        None
    );
    assert_eq!(
        outcome_for(
            &agy_report,
            "antigravity",
            "live_figures.prompt_cache_countdown"
        ),
        &ElementOutcome::Untested
    );
}

#[test]
fn account_and_cache_clock_fixture_replays_are_deterministic_across_shifted_years() {
    let render_at = |epoch_str: &str| {
        let epoch = epoch_str.parse::<Timestamp>().unwrap();
        let samples = vec![
            loaded(codex_billing_mode_sample(epoch)),
            loaded(claude_billing_mode_sample(epoch)),
            loaded(claude_signed_out_sample(epoch)),
            loaded(codex_other_rate_window_sample(epoch)),
            loaded(claude_model_sub_limit_sample(epoch)),
            loaded(claude_extra_credits_sample(epoch)),
            loaded(codex_extra_credits_sample(epoch)),
            loaded(claude_gateway_spend_limit_sample(epoch)),
            loaded(claude_lapsed_subscription_sample(epoch)),
            loaded(claude_credential_switch_sample(epoch)),
            loaded(codex_credential_switch_drop_sample(epoch)),
            loaded(claude_prompt_cache_countdown_sample(epoch)),
            loaded(codex_prompt_cache_countdown_sample(epoch)),
        ];
        let report = build_report(&samples).expect("fixture replays succeed");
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

    assert_eq!(run_2026_a, run_2026_b);
    assert_eq!(run_2026_a, run_2016);
    assert_eq!(run_2026_a, run_2036);
}

#[test]
fn context_fill_samples_without_a_request_record_project_no_prompt_cache_request_timestamp() {
    let samples = corpus().expect("checked-in corpus loads");
    let expected = [
        (
            "codex/0.177.1/context_fill.json",
            Some(CheckpointPromptCacheClock {
                ceiling_secs: 1800,
                last_request_offset_ms: None,
            }),
        ),
        ("antigravity/1.5.25/context_fill.json", None),
    ];

    let mut remaining = samples;
    for (path_suffix, expected_clock) in expected {
        let idx = remaining
            .iter()
            .position(|entry| entry.path.ends_with(path_suffix))
            .unwrap_or_else(|| panic!("missing baseline context_fill sample `{path_suffix}`"));
        let entry = remaining.swap_remove(idx);
        let mut probed = entry.sample;
        probed.steps.push(Step::Checkpoint(Box::new(Checkpoint {
            prompt_cache_clock: Some(CheckpointPromptCacheClock {
                ceiling_secs: 0,
                last_request_offset_ms: Some(0),
            }),
            ..Checkpoint::default()
        })));
        let replayed = replay_sample(&probed).expect("probed corpus replay succeeds");
        let last = replayed
            .unmet
            .last()
            .expect("sentinel ceiling_secs=0 checkpoint must surface projected clock");
        let projected = last.projected.prompt_cache_clock;
        assert!(
            projected
                .and_then(|clock| clock.last_request_offset_ms)
                .is_none(),
            "{path_suffix} unexpectedly projected last_request_offset_ms: {projected:?}"
        );
        assert_eq!(
            projected, expected_clock,
            "unexpected prompt cache clock for {path_suffix}"
        );
    }
}

#[test]
fn failed_reprobe_retains_last_known_login_status() {
    let epoch = "2026-10-09T12:00:00Z".parse::<Timestamp>().unwrap();
    let sample = Sample {
        adapter: "claude".to_owned(),
        version: "2.1.89".to_owned(),
        scenario: "account_status".to_owned(),
        provenance: Provenance::Synthetic,
        citation: "signed-in probe followed by failed re-probe keeping last known login".to_owned(),
        clock_epoch: epoch,
        workspace: "/workspace/sample".to_owned(),
        permission_mode: None,
        trim_stamp: None,
        steps: vec![
            Step::Input(InputStep {
                offset_ms: 0,
                channel: claude_session_start("00000000-0000-4000-8000-000000000591", "startup"),
            }),
            Step::Input(InputStep {
                offset_ms: 500,
                channel: claude_auth_status_probe(
                    0,
                    json!({
                        "loggedIn": true,
                        "authMethod": "claude.ai",
                        "subscriptionType": "max",
                        "email": "sample@example.test",
                        "orgId": "org-reprobe"
                    }),
                ),
            }),
            Step::Checkpoint(Box::new(Checkpoint {
                offset_ms: Some(1_000),
                account_login: Some(CheckpointAccountLogin {
                    status: CheckpointAccountStatus::LoggedIn,
                    panel_present: true,
                    panel_logged_in: true,
                }),
                ..Checkpoint::default()
            })),
            Step::Input(InputStep {
                offset_ms: 2_000,
                channel: claude_auth_status_probe(1, json!({ "error": "transient failure" })),
            }),
            Step::Checkpoint(Box::new(Checkpoint {
                offset_ms: Some(3_000),
                account_login: Some(CheckpointAccountLogin {
                    status: CheckpointAccountStatus::LoggedIn,
                    panel_present: true,
                    panel_logged_in: true,
                }),
                ..Checkpoint::default()
            })),
        ],
    };
    let report = build_report(&[loaded(sample)]).expect("failed re-probe fixture replays");
    let claude = report
        .adapters
        .iter()
        .find(|entry| entry.summary.kind == "claude")
        .unwrap();
    assert!(
        claude.versions[0].scenarios[0].unmet.is_empty(),
        "failed re-probe must retain last known LoggedIn status: {:#?}",
        claude.versions[0].scenarios[0].unmet
    );
}

#[test]
fn trait_default_probe_account_without_sign_out_step_does_not_observe_signed_out_status() {
    let epoch = "2026-10-09T12:00:00Z".parse::<Timestamp>().unwrap();
    let sample = Sample {
        adapter: "droid".to_owned(),
        version: "1.0.0".to_owned(),
        scenario: "signed_out".to_owned(),
        provenance: Provenance::Synthetic,
        citation: "adapter without login probe and no sign-out step".to_owned(),
        clock_epoch: epoch,
        workspace: "/workspace/sample".to_owned(),
        permission_mode: None,
        trim_stamp: None,
        steps: vec![
            Step::Input(InputStep {
                offset_ms: 0,
                channel: ChannelInput::Hook {
                    event: "UserPromptSubmit".to_owned(),
                    payload: json!({
                        "session_id": "00000000-0000-4000-8000-000000000592",
                        "cwd": "/workspace/sample",
                        "prompt": "Check account state."
                    }),
                },
            }),
            Step::Checkpoint(Box::new(Checkpoint {
                offset_ms: Some(1_000),
                account_login: Some(CheckpointAccountLogin {
                    status: CheckpointAccountStatus::LoggedOut,
                    panel_present: true,
                    panel_logged_in: false,
                }),
                ..Checkpoint::default()
            })),
        ],
    };
    let report = build_report(&[loaded(sample)]).expect("droid signed_out fixture replays");
    let droid = report
        .adapters
        .iter()
        .find(|entry| entry.summary.kind == "droid")
        .unwrap();
    assert!(
        droid.versions[0].scenarios[0].unmet.is_empty(),
        "droid trait-default checkpoint should match projected baseline: {:#?}",
        droid.versions[0].scenarios[0].unmet
    );
    assert_eq!(
        outcome_for(&report, "droid", "account.signed_out_status"),
        &ElementOutcome::Unsupported {
            reason: "no_account_login_surface",
        },
        "trait-default AccountProbe::LoggedOut with no sign-out step must not observe signed_out_status"
    );
}

#[test]
fn pi_parent_session_token_selects_parent_provider_in_account_replay() {
    let epoch = "2026-10-09T12:00:00Z".parse::<Timestamp>().unwrap();
    let expires_ms = epoch.as_millisecond() + 3_600_000;
    let five_hour_reset = epoch + SignedDuration::from_millis(FIVE_HOUR_RESET_OFFSET_MS);
    let weekly_reset = epoch + SignedDuration::from_millis(WEEKLY_RESET_OFFSET_MS);

    let build_pi_sample = |parent_session: &str| {
        let doc = json!({
            "adapter": "pi",
            "version": "1.8.0",
            "scenario": "account_status",
            "provenance": "synthetic",
            "citation": "synthetic pi parentSession token replay fixture",
            "clock_epoch": epoch.to_string(),
            "workspace": "/workspace/sample",
            "steps": [
                {
                    "kind": "input",
                    "offset_ms": 0,
                    "channel": {
                        "type": "file",
                        "path": "auth.json",
                        "content": json!({
                            "anthropic": {
                                "type": "oauth",
                                "access": "tok-pi-anthropic",
                                "refresh": "ref-pi-anthropic",
                                "expires": expires_ms
                            },
                            "openai-codex": {
                                "type": "oauth",
                                "access": "tok-pi-codex",
                                "refresh": "ref-pi-codex",
                                "accountId": "acct-pi-codex",
                                "expires": expires_ms
                            }
                        }).to_string()
                    }
                },
                {
                    "kind": "input",
                    "offset_ms": 1_000,
                    "channel": {
                        "type": "session_file",
                        "path": "sessions/--workspace-sample--/parent.jsonl",
                        "rows": [
                            {
                                "type": "session",
                                "version": 3,
                                "id": "pi-parent-1",
                                "cwd": "/workspace/sample"
                            },
                            {
                                "type": "message",
                                "message": {
                                    "role": "assistant",
                                    "provider": "anthropic"
                                }
                            }
                        ]
                    }
                },
                {
                    "kind": "input",
                    "offset_ms": 2_000,
                    "channel": {
                        "type": "session_file",
                        "path": "sessions/--workspace-sample--/child.jsonl",
                        "rows": [
                            {
                                "type": "session",
                                "version": 3,
                                "id": "pi-child-1",
                                "cwd": "/workspace/sample",
                                "parentSession": parent_session
                            },
                            {
                                "type": "message",
                                "message": {
                                    "role": "assistant",
                                    "provider": "openai-codex"
                                }
                            }
                        ]
                    }
                },
                {
                    "kind": "input",
                    "offset_ms": 2_500,
                    "channel": {
                        "type": "probe_response",
                        "response": {
                            "transport": "http",
                            "url": "https://api.anthropic.com/api/oauth/usage?cedar_ember=1",
                            "status": 200,
                            "body": json!({
                                "five_hour": {
                                    "utilization": 34.0,
                                    "resets_at": five_hour_reset.to_string()
                                },
                                "seven_day": {
                                    "utilization": 62.0,
                                    "resets_at": weekly_reset.to_string()
                                }
                            }).to_string()
                        }
                    }
                },
                {
                    "kind": "input",
                    "offset_ms": 2_600,
                    "channel": {
                        "type": "probe_response",
                        "response": {
                            "transport": "http",
                            "url": "https://chatgpt.com/backend-api/wham/usage",
                            "status": 200,
                            "body": json!({
                                "plan_type": "plus",
                                "rate_limit": {
                                    "primary_window": {
                                        "used_percent": 88.0,
                                        "reset_at": five_hour_reset.as_second(),
                                        "limit_window_seconds": 18_000
                                    },
                                    "secondary_window": {
                                        "used_percent": 91.0,
                                        "reset_at": weekly_reset.as_second(),
                                        "limit_window_seconds": 604_800
                                    }
                                }
                            }).to_string()
                        }
                    }
                },
                {
                    "kind": "checkpoint",
                    "offset_ms": 10_000,
                    "account_plan": {
                        "tier": "Anthropic OAuth",
                        "label": "Anthropic OAuth"
                    },
                    "account_metered": true,
                    "account_windows": [
                        {
                            "duration_mins": 300,
                            "used_percentage": 34,
                            "resets_at_offset_ms": FIVE_HOUR_RESET_OFFSET_MS
                        },
                        {
                            "duration_mins": 10_080,
                            "used_percentage": 62,
                            "resets_at_offset_ms": WEEKLY_RESET_OFFSET_MS
                        }
                    ]
                }
            ]
        });
        parse_sample(&doc.to_string()).expect("pi parentSession sample parses")
    };

    let valid = loaded(build_pi_sample(
        "{{provider_home}}/sessions/--workspace-sample--/parent.jsonl",
    ));
    let report = build_report(&[valid]).expect("pi parentSession sample replays");
    let pi = report
        .adapters
        .iter()
        .find(|entry| entry.summary.kind == "pi")
        .unwrap();
    assert!(
        pi.versions[0].scenarios[0].unmet.is_empty(),
        "pi parentSession checkpoint must match parent provider: {:#?}",
        pi.versions[0].scenarios[0].unmet
    );

    let missing_parent = loaded(build_pi_sample(
        "{{provider_home}}/sessions/--workspace-sample--/missing.jsonl",
    ));
    let missing_report =
        build_report(&[missing_parent]).expect("missing parentSession sample replays");
    let pi_missing = missing_report
        .adapters
        .iter()
        .find(|entry| entry.summary.kind == "pi")
        .unwrap();
    assert_eq!(
        pi_missing.versions[0].scenarios[0].unmet.len(),
        1,
        "missing parentSession file must make parent_session fall back to child provider"
    );
    let projected = &pi_missing.versions[0].scenarios[0].unmet[0].projected;
    assert_eq!(projected.account_metered, Some(true));
    assert_eq!(
        projected
            .account_plan
            .as_ref()
            .map(|plan| plan.tier.as_str()),
        Some("OpenAI OAuth")
    );
    assert_eq!(
        projected.account_windows,
        Some(vec![
            CheckpointAccountWindow {
                duration_mins: Some(300),
                scope: None,
                used_percentage: Some(88),
                resets_at_offset_ms: Some(FIVE_HOUR_RESET_OFFSET_MS),
            },
            CheckpointAccountWindow {
                duration_mins: Some(10_080),
                scope: None,
                used_percentage: Some(91),
                resets_at_offset_ms: Some(WEEKLY_RESET_OFFSET_MS),
            },
        ])
    );
}

fn opencode_sqlite_database_sample(clock_epoch: Timestamp) -> Sample {
    const MONTHLY_RESET_OFFSET_MS: i64 = 1_728_000_000;

    let epoch_ms = clock_epoch.as_millisecond();
    let expires_ms = epoch_ms + 3_600_000;
    let five_hour_reset = clock_epoch + SignedDuration::from_millis(FIVE_HOUR_RESET_OFFSET_MS);
    let weekly_reset = clock_epoch + SignedDuration::from_millis(WEEKLY_RESET_OFFSET_MS);
    let monthly_reset = clock_epoch + SignedDuration::from_millis(MONTHLY_RESET_OFFSET_MS);

    let msg_data = json!({
        "model": {
            "id": "claude-sonnet-4-6",
            "providerID": "opencode-go"
        },
        "cost": 0.042,
        "tokens": {
            "input": 1000,
            "output": 200,
            "cache": {
                "read": 1000,
                "write": 0
            }
        },
        "time": {
            "created": epoch_ms,
            "completed": epoch_ms + 1_000
        },
        "finish": "stop",
        "content": [
            {
                "type": "text",
                "text": "expanded {{home}} {{provider_home}} {{workspace}}"
            }
        ]
    });
    let cred_value = json!({
        "type": "oauth",
        "access": "tok-opencode-replay",
        "refresh": "ref-opencode-replay",
        "expires": expires_ms,
        "metadata": {
            "orgID": "org-opencode-replay"
        }
    });
    let tables = json!({
        "session_v2": {
            "ddl": "CREATE TABLE session_v2 (id TEXT PRIMARY KEY, parent_id TEXT, directory TEXT NOT NULL, title TEXT, version TEXT NOT NULL DEFAULT '2.0.27', cost REAL NOT NULL DEFAULT 0, tokens_input INTEGER NOT NULL DEFAULT 0, tokens_output INTEGER NOT NULL DEFAULT 0, tokens_reasoning INTEGER NOT NULL DEFAULT 0, tokens_cache_read INTEGER NOT NULL DEFAULT 0, tokens_cache_write INTEGER NOT NULL DEFAULT 0, agent TEXT, model TEXT, time_created INTEGER NOT NULL DEFAULT 0, time_updated INTEGER NOT NULL DEFAULT 0)",
            "rows": [
                {
                    "id": "ses_opencode_1",
                    "directory": "/workspace/sample"
                }
            ]
        },
        "session_message": {
            "ddl": "CREATE TABLE session_message (id TEXT PRIMARY KEY, session_id TEXT NOT NULL, type TEXT NOT NULL, seq INTEGER NOT NULL, time_created INTEGER NOT NULL, time_updated INTEGER NOT NULL, data TEXT NOT NULL, UNIQUE(session_id, seq))",
            "rows": [
                {
                    "id": "msg_opencode_1",
                    "session_id": "ses_opencode_1",
                    "type": "assistant",
                    "seq": 1,
                    "time_created": epoch_ms,
                    "time_updated": epoch_ms,
                    "data": msg_data
                }
            ]
        },
        "credential": {
            "ddl": "CREATE TABLE credential (id TEXT PRIMARY KEY, integration_id TEXT, label TEXT NOT NULL, value TEXT NOT NULL, active INTEGER, time_created INTEGER NOT NULL, time_updated INTEGER NOT NULL)",
            "rows": [
                {
                    "id": "console-go",
                    "integration_id": "opencode",
                    "label": "console-go",
                    "active": 1,
                    "time_created": epoch_ms,
                    "time_updated": epoch_ms,
                    "value": cred_value
                }
            ]
        }
    });

    let doc = json!({
        "adapter": "opencode",
        "version": "2.0.27",
        "scenario": "account_status",
        "provenance": "synthetic",
        "citation": "synthetic OpenCode sqlite account and history replay fixture",
        "clock_epoch": clock_epoch.to_string(),
        "workspace": "/workspace/sample",
        "steps": [
            {
                "kind": "input",
                "offset_ms": 0,
                "channel": {
                    "type": "sqlite",
                    "root": "home",
                    "path": ".local/share/opencode/opencode.db",
                    "tables": tables
                }
            },
            {
                "kind": "input",
                "offset_ms": 500,
                "channel": {
                    "type": "probe_response",
                    "response": {
                        "transport": "http",
                        "url": "https://opencode.ai/zen/go/v1/usage",
                        "status": 200,
                        "body": json!({
                            "usage": {
                                "rolling": {
                                    "status": "ok",
                                    "percent": 24.9,
                                    "resetsAt": five_hour_reset.to_string()
                                },
                                "weekly": {
                                    "status": "ok",
                                    "percent": 41.2,
                                    "resetsAt": weekly_reset.to_string()
                                },
                                "monthly": {
                                    "status": "ok",
                                    "percent": 12.7,
                                    "resetsAt": monthly_reset.to_string()
                                }
                            }
                        }).to_string()
                    }
                }
            },
            {
                "kind": "input",
                "offset_ms": 600,
                "channel": {
                    "type": "probe_response",
                    "response": {
                        "transport": "http",
                        "url": "https://opencode.ai/console/api/go/status",
                        "status": 200,
                        "body": json!({ "product": "go-plus" }).to_string()
                    }
                }
            },
            {
                "kind": "checkpoint",
                "offset_ms": 10_000,
                "account_login": {
                    "status": "logged_in",
                    "panel_present": true,
                    "panel_logged_in": true
                },
                "account_plan": {
                    "tier": "go-plus",
                    "label": "Go Plus"
                },
                "account_metered": true,
                "account_windows": [
                    {
                        "duration_mins": 300,
                        "used_percentage": 24,
                        "resets_at_offset_ms": FIVE_HOUR_RESET_OFFSET_MS
                    },
                    {
                        "duration_mins": 10_080,
                        "used_percentage": 41,
                        "resets_at_offset_ms": WEEKLY_RESET_OFFSET_MS
                    },
                    {
                        "duration_mins": 43_200,
                        "used_percentage": 12,
                        "resets_at_offset_ms": MONTHLY_RESET_OFFSET_MS
                    }
                ],
                "history_outside_rimz": true,
                "history_stats": {
                    "sessions": 1,
                    "input": 1000,
                    "output": 200,
                    "cache_write": 0,
                    "cache_read": 1000,
                    "cache_hit_pct": 50,
                    "usd_micros": 42_000,
                    "cache_write_usd_micros": 0
                },
                "history_workspace_stats": {
                    "sessions": 1,
                    "input": 1000,
                    "output": 200,
                    "cache_write": 0,
                    "cache_read": 1000,
                    "cache_hit_pct": 50,
                    "usd_micros": 42_000,
                    "cache_write_usd_micros": 0
                },
                "history_providers": {
                    "opencode": {
                        "sessions": 1,
                        "tokens": 2200,
                        "usd_micros": 42_000
                    }
                }
            }
        ]
    });
    parse_sample(&doc.to_string()).expect("opencode sqlite database sample parses")
}

#[test]
fn opencode_sqlite_database_replay_folds_account_and_walks_history() {
    use crate::agents::samples::CheckpointHistoryMessage;
    use crate::agents::transcript::TranscriptRole;

    let epoch = "2026-10-09T12:00:00Z".parse::<Timestamp>().unwrap();
    let before_spawns = spawn_count();
    let report = build_report(&[loaded(opencode_sqlite_database_sample(epoch))])
        .expect("opencode sqlite database sample replays");
    assert_eq!(spawn_count(), before_spawns);

    let opencode = report
        .adapters
        .iter()
        .find(|entry| entry.summary.kind == "opencode")
        .unwrap();
    assert!(
        opencode.versions[0].scenarios[0].unmet.is_empty(),
        "opencode checkpoints must match: {:#?}",
        opencode.versions[0].scenarios[0].unmet
    );
    for id in [
        "account.subscription_plan",
        "account.five_hour_window",
        "account.weekly_window",
    ] {
        assert_eq!(
            outcome_for(&report, "opencode", id),
            &ElementOutcome::Observed {
                scenario: "account_status",
                provenance: Provenance::Synthetic,
            },
            "opencode must observe {id}"
        );
    }

    let mut with_hook = opencode_sqlite_database_sample(epoch);
    with_hook.steps.push(Step::Input(InputStep {
        offset_ms: 11_000,
        channel: ChannelInput::Hook {
            event: "session_idle".to_owned(),
            payload: json!({
                "session_id": "ses_opencode_1",
                "cwd": "/workspace/sample"
            }),
        },
    }));
    with_hook.steps.push(Step::Checkpoint(Box::new(Checkpoint {
        offset_ms: Some(12_000),
        history_transcript_path: Some(".local/share/opencode/opencode.db".to_owned()),
        history_messages: Some(vec![CheckpointHistoryMessage {
            role: TranscriptRole::Assistant,
            text: "expanded {{home}} {{provider_home}} {{workspace}}".to_owned(),
        }]),
        ..Checkpoint::default()
    })));
    validate_sample(&with_hook).expect("opencode transcript path sample validates");
    let with_transcript_path =
        replay_sample(&with_hook).expect("opencode transcript path sample replays");
    assert!(
        with_transcript_path.unmet.is_empty(),
        "opencode history_transcript_path and token-expanded history_messages must match: {:#?}",
        with_transcript_path.unmet
    );

    with_hook.steps.push(Step::Checkpoint(Box::new(Checkpoint {
        offset_ms: Some(13_000),
        history_messages: Some(vec![CheckpointHistoryMessage {
            role: TranscriptRole::Assistant,
            text: "sentinel".to_owned(),
        }]),
        ..Checkpoint::default()
    })));
    validate_sample(&with_hook).expect("opencode restored transcript sample validates");
    let restored = replay_sample(&with_hook).expect("opencode restored transcript sample replays");
    assert_eq!(restored.unmet.len(), 1);
    assert_eq!(
        restored.unmet[0].projected.history_messages,
        Some(vec![CheckpointHistoryMessage {
            role: TranscriptRole::Assistant,
            text: "expanded {{home}} {{provider_home}} {{workspace}}".to_owned(),
        }])
    );

    let render_at = |epoch_str: &str| {
        let shifted = epoch_str.parse::<Timestamp>().unwrap();
        let report = build_report(&[loaded(opencode_sqlite_database_sample(shifted))])
            .expect("shifted opencode replay succeeds");
        let entry = report
            .adapters
            .iter()
            .find(|entry| entry.summary.kind == "opencode")
            .unwrap();
        assert!(
            entry.versions[0].scenarios[0].unmet.is_empty(),
            "opencode had unmet checkpoints at {epoch_str}: {:#?}",
            entry.versions[0].scenarios[0].unmet
        );
        render_report_json(&report).expect("report serializes")
    };
    let run_2026 = render_at("2026-10-09T12:00:00Z");
    assert_eq!(run_2026, render_at("2016-10-09T12:00:00Z"));
    assert_eq!(run_2026, render_at("2036-10-09T12:00:00Z"));

    let unstaged = Sample {
        adapter: "opencode".to_owned(),
        version: "2.0.27".to_owned(),
        scenario: "account_status".to_owned(),
        provenance: Provenance::Synthetic,
        citation: "synthetic opencode empty home isolation fixture".to_owned(),
        clock_epoch: epoch,
        workspace: "/workspace/sample".to_owned(),
        permission_mode: None,
        trim_stamp: None,
        steps: vec![
            Step::Input(InputStep {
                offset_ms: 0,
                channel: ChannelInput::File {
                    root: FileRoot::ProviderHome,
                    path: "marker.json".to_owned(),
                    content: "{}".to_owned(),
                },
            }),
            Step::Checkpoint(Box::new(Checkpoint {
                offset_ms: Some(1_000),
                account_login: Some(CheckpointAccountLogin {
                    status: CheckpointAccountStatus::LoggedOut,
                    panel_present: false,
                    panel_logged_in: false,
                }),
                history_outside_rimz: Some(true),
                history_providers: Some(BTreeMap::new()),
                ..Checkpoint::default()
            })),
        ],
    };
    validate_sample(&unstaged).expect("unstaged opencode sample validates");
    let replayed = replay_sample(&unstaged).expect("unstaged opencode sample must not be refused");
    assert!(
        replayed.unmet.is_empty(),
        "unstaged opencode must fold logged out without reading host state: {:#?}",
        replayed.unmet
    );
}
