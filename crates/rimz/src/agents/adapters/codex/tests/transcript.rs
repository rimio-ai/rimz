use super::super::local_sessions::{find_session_transcript_under, with_codex_sessions_root};
use super::super::rollout::{CodexRolloutHeader, read_rollout_header};
use super::super::transcript::{
    CodexReading, RestingTurnOutcome, TranscriptReading, TranscriptScanNeed, TranscriptUsage,
    death_warning_from_frame, detect_plan_proposed, detect_turn_complete, detect_turn_error,
    detect_turn_interrupted, refresh_transcript_context, scan_transcript_tail,
    transcript_enrichment, usage_from_transcript, with_codex_config_path,
};
use super::*;
use crate::agents::adapters::codex::spend::live_fold_needs_token_counter_backfill;
use crate::agents::context::reading::CallSplit;
use crate::agents::{
    AgentTurnError, FieldPatch, LocalSpendFold, PriceBook, SessionOrigin, TokenSplit,
    TranscriptRole, TranscriptStat, TurnErrorClass, TurnSettle, TurnSettleOutcome,
};

fn refresh_path(
    path: &Path,
    prior_stat: Option<&TranscriptStat>,
    prior_fold: Option<&LocalSpendFold>,
    prices: &Path,
) -> Option<crate::agents::LocalContextRefresh> {
    let login_env = BTreeMap::new();
    refresh_transcript_context(&crate::agents::LocalContextRefreshCtx {
        login_env: &login_env,
        agent_id: "sess-1",
        model_hint: None,
        prior_session_name: None,
        prior_model_display_name: None,
        current_transcript_path: None,
        prior_transcript_path: path.to_str(),
        prior_transcript_stat: prior_stat,
        prior_model_context_limits_key: None,
        prior_spend_fold: prior_fold,
        open_permission_since: None,
        prior_permission_settle: None,
        shared_pricing_cache_path: prices,
    })
}

fn generic_turn_error(at: jiff::Timestamp) -> AgentTurnError {
    AgentTurnError {
        model: None,
        ended_turn: false,
        class: TurnErrorClass::Unknown,
        at,
        label: Some("turn ended with no final message".to_owned()),
        refill_at: None,
    }
}

const PERMISSION_ASK: &str = "2026-11-03T08:30:48.822Z";
const PERMISSION_CALL: &str = "2026-11-03T08:30:48.751Z";
const PERMISSION_RESULT: &str = "2026-11-03T08:30:51.220Z";

fn permission_line(at: &str, payload: serde_json::Value) -> String {
    json!({"timestamp": at, "type": "response_item", "payload": payload}).to_string() + "\n"
}

fn permission_exec() -> String {
    permission_line(
        PERMISSION_CALL,
        json!({"type": "custom_tool_call", "name": "exec", "call_id": "exec-1",
            "input": "await tools.exec_command({cmd: 'cargo test'});"}),
    )
}

fn permission_output(at: &str, call_id: &str, status: &str) -> String {
    permission_line(
        at,
        json!({"type": "custom_tool_call_output", "call_id": call_id, "output": [
            {"type": "input_text", "text": format!("{status}\nWall time 2.5 seconds\nOutput:\n")},
            {"type": "input_text", "text": "Script completed\n{\"session_id\": 42}"}
        ]}),
    )
}

fn permission_refresh(
    path: &Path,
    since: Option<jiff::Timestamp>,
    prior: Option<&crate::agents::context::record::AgentContextRecord>,
) -> Option<crate::agents::LocalContextRefresh> {
    let login_env = BTreeMap::from([(
        "CODEX_HOME".to_owned(),
        path.parent().unwrap().to_string_lossy().into_owned(),
    )]);
    CodexAdapter.local_context_refresh(
        crate::agents::RefreshTrigger::Watch,
        &crate::agents::LocalContextRefreshCtx {
            login_env: &login_env,
            agent_id: "permission-session",
            model_hint: None,
            prior_session_name: None,
            prior_model_display_name: None,
            current_transcript_path: None,
            prior_transcript_path: path.to_str(),
            prior_transcript_stat: prior.and_then(|record| record.transcript_stat.as_ref()),
            prior_spend_fold: prior.and_then(|record| record.spend_fold.as_ref()),
            prior_model_context_limits_key: None,
            open_permission_since: since,
            prior_permission_settle: prior.and_then(|record| record.context.permission_settle),
            shared_pricing_cache_path: &path.parent().unwrap().join("prices.json"),
        },
    )
}

#[test]
fn permission_scan_tracks_asking_exec_terminal_results() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("rollout.jsonl");
    let since = PERMISSION_ASK.parse().unwrap();
    for status in ["Script completed", "Script failed", "Script terminated"] {
        let text = permission_exec() + &permission_output(PERMISSION_RESULT, "exec-1", status);
        std::fs::write(&path, text).unwrap();
        let proof = permission_refresh(&path, Some(since), None)
            .and_then(|refresh| refresh.context.permission_settle.into_set());
        assert_eq!(
            proof,
            Some(crate::agents::context::PermissionSettle {
                ask_since: since,
                at: PERMISSION_RESULT.parse().unwrap(),
            }),
            "{status} finishes the asking cell even when its process keeps running"
        );
    }
}

#[test]
fn permission_scan_tracks_yielded_exec_and_asking_wait() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("rollout.jsonl");
    let since = PERMISSION_ASK.parse().unwrap();
    for asking_wait in [false, true] {
        let mut text = permission_exec()
            + &permission_output(
                if asking_wait {
                    PERMISSION_CALL
                } else {
                    PERMISSION_RESULT
                },
                "exec-1",
                "Script running with cell ID g2:41",
            );
        let wait_at = if asking_wait {
            PERMISSION_CALL
        } else {
            PERMISSION_RESULT
        };
        text += &permission_line(
            wait_at,
            json!({"type": "function_call", "name": "wait",
            "call_id": "wait-1", "arguments": "{\"cell_id\":\"g2:41\"}"}),
        );
        text += &permission_line(
            PERMISSION_RESULT,
            json!({"type": "function_call_output",
            "call_id": "wait-1",
            "output": "Script running with cell ID g2:41\nWall time 0.1 seconds\nOutput:\n"}),
        );
        text += &permission_line(
            PERMISSION_RESULT,
            json!({"type": "function_call", "name": "wait",
            "call_id": "other-wait", "arguments": "{\"cell_id\":\"g2:99\"}"}),
        );
        text += &permission_output(PERMISSION_RESULT, "other-wait", "Script completed");
        std::fs::write(&path, &text).unwrap();
        assert!(
            permission_refresh(&path, Some(since), None)
                .unwrap()
                .context
                .permission_settle
                .is_keep()
        );

        text += &permission_line(
            PERMISSION_RESULT,
            json!({"type": "function_call", "name": "wait",
            "call_id": "wait-2", "arguments": "{\"cell_id\":\"g2:41\"}"}),
        );
        text += &permission_line(
            PERMISSION_RESULT,
            json!({"type": "function_call_output",
            "call_id": "wait-2", "output": "Script completed\nWall time 0.2 seconds\nOutput:\n"}),
        );
        std::fs::write(&path, text).unwrap();
        assert_eq!(
            permission_refresh(&path, Some(since), None)
                .and_then(|refresh| refresh.context.permission_settle.into_set())
                .map(|proof| proof.at),
            Some(PERMISSION_RESULT.parse().unwrap()),
            "asking_wait={asking_wait}"
        );
    }
}

#[test]
fn permission_scan_requires_visible_codemode_call_and_strictly_later_header() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("rollout.jsonl");
    let since = PERMISSION_ASK.parse().unwrap();
    let completed = permission_output(PERMISSION_RESULT, "exec-1", "Script completed");
    std::fs::write(&path, permission_exec() + &completed).unwrap();
    assert!(
        permission_refresh(&path, Some(since), None)
            .and_then(|refresh| refresh.context.permission_settle.into_set())
            .is_some()
    );

    let direct = permission_line(
        PERMISSION_CALL,
        json!({"type": "function_call",
        "name": "request_user_input_async", "call_id": "direct", "arguments": "{}"}),
    );
    let notify = permission_line(
        PERMISSION_RESULT,
        json!({"type": "custom_tool_call_output",
        "call_id": "exec-1",
        "output": [{"type": "input_text", "text": "progress: Script completed"}]}),
    );
    for text in [
        completed.clone(),
        permission_exec() + &direct + &completed,
        permission_exec() + &permission_output(PERMISSION_ASK, "exec-1", "Script completed"),
        permission_exec() + &permission_output(PERMISSION_CALL, "exec-1", "Script completed"),
        permission_exec() + &notify,
        permission_exec()
            + &permission_output(PERMISSION_RESULT, "another-exec", "Script completed"),
    ] {
        std::fs::write(&path, text).unwrap();
        assert!(
            permission_refresh(&path, Some(since), None)
                .unwrap()
                .context
                .permission_settle
                .is_keep()
        );
    }
}

#[test]
fn permission_refresh_rechecks_an_unanswered_ask_with_unchanged_stat() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("rollout.jsonl");
    let since = PERMISSION_ASK.parse().unwrap();
    let mut prior = crate::agents::context::record::AgentContextRecord::new(
        "codex",
        "permission-session",
        AgentContext::default(),
    );
    prior.transcript_path = Some(path.to_string_lossy().into_owned());
    std::fs::write(&path, permission_exec()).unwrap();
    prior.transcript_stat = TranscriptStat::from_path(&path);
    assert!(
        permission_refresh(&path, Some(since), Some(&prior)).is_none(),
        "a recheck that finds no terminal result writes nothing"
    );

    std::fs::write(
        &path,
        permission_exec() + &permission_output(PERMISSION_RESULT, "exec-1", "Script completed"),
    )
    .unwrap();
    prior.transcript_stat = TranscriptStat::from_path(&path);
    assert!(permission_refresh(&path, None, Some(&prior)).is_none());
    assert_eq!(
        permission_refresh(&path, Some(since), Some(&prior))
            .and_then(|refresh| refresh.context.permission_settle.into_set())
            .map(|proof| proof.at),
        Some(PERMISSION_RESULT.parse().unwrap()),
        "the hook folded after a refresh already consumed this exact stat"
    );
}

#[test]
fn permission_refresh_on_unchanged_stat_preserves_stored_turn_error() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("rollout.jsonl");
    let since: jiff::Timestamp = PERMISSION_ASK.parse().unwrap();
    std::fs::write(
        &path,
        permission_exec()
            + &permission_output(PERMISSION_RESULT, "exec-1", "Script completed")
            + "{\"timestamp\":\"2026-10-09T12:00:15Z\",\"type\":\"event_msg\",\"payload\":{\"type\":\"task_complete\",\"turn_id\":\"turn-1\",\"last_agent_message\":null}}\n",
    )
    .unwrap();
    let pane_error = crate::agents::context::AgentTurnError {
        class: crate::agents::context::TurnErrorClass::PausedRateLimit,
        label: Some("usage limit reached".to_owned()),
        at: since,
        model: None,
        ended_turn: true,
        refill_at: None,
    };
    let mut prior = crate::agents::context::record::AgentContextRecord::new(
        "codex",
        "permission-session",
        AgentContext {
            turn_error: Some(pane_error.clone()),
            ..AgentContext::default()
        },
    );
    prior.transcript_path = Some(path.to_string_lossy().into_owned());
    prior.transcript_stat = TranscriptStat::from_path(&path);

    let refresh = permission_refresh(&path, Some(since), Some(&prior)).unwrap();
    assert_eq!(
        refresh.context.permission_settle,
        FieldPatch::Set(crate::agents::context::PermissionSettle {
            ask_since: since,
            at: PERMISSION_RESULT.parse().unwrap(),
        })
    );
    assert_eq!(refresh.context.turn_error, FieldPatch::Keep);
    assert_eq!(refresh.context.settle, FieldPatch::Keep);
    prior.apply_local_refresh(CodexAdapter.spec(), refresh, since);
    assert_eq!(prior.context.turn_error, Some(pane_error));
}

#[test]
fn permission_refresh_keeps_proof_without_the_ask_or_asking_call() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("rollout.jsonl");
    let since = PERMISSION_ASK.parse().unwrap();
    std::fs::write(
        &path,
        permission_exec() + &permission_output(PERMISSION_RESULT, "exec-1", "Script completed"),
    )
    .unwrap();
    let refresh = permission_refresh(&path, Some(since), None).unwrap();
    let mut prior = crate::agents::context::record::AgentContextRecord::new(
        "codex",
        "permission-session",
        AgentContext::default(),
    );
    prior.apply_local_refresh(CodexAdapter.spec(), refresh, since);
    let proof = prior.context.permission_settle;
    assert!(
        proof.is_some(),
        "initial terminal result establishes the fact"
    );

    let later = permission_line(
        PERMISSION_RESULT,
        json!({"type": "custom_tool_call",
        "name": "exec", "call_id": "later", "input": "text('tool-free work')"}),
    );
    std::fs::write(&path, "x".repeat(70 * 1024) + "\n" + &later).unwrap();
    for supplied in [Some(since), None] {
        prior.transcript_stat = None;
        let refresh = permission_refresh(&path, supplied, Some(&prior)).unwrap();
        assert!(refresh.context.permission_settle.is_keep());
        prior.apply_local_refresh(CodexAdapter.spec(), refresh, since);
        assert_eq!(prior.context.permission_settle, proof);
    }
    prior.apply_context_refresh(
        "codex",
        "permission-session",
        AgentContext::default(),
        None,
        false,
    );
    assert_eq!(
        prior.context.permission_settle, proof,
        "rich writers keep local proof"
    );
    let wire = serde_json::to_value(&prior).unwrap();
    assert_eq!(
        serde_json::from_value::<crate::agents::context::record::AgentContextRecord>(wire)
            .unwrap()
            .context
            .permission_settle,
        proof
    );
}

#[test]
fn local_context_reads_model_catalog_limits_with_tolerant_fallbacks() {
    let model = "gpt-6.1-sol";
    let entry = json!({"slug": model, "context_window": 500_000,
        "max_context_window": 872_000, "effective_context_window_percent": 95,
        "auto_compact_token_limit": 300_000});
    let catalog = |entry| json!({"client_version": "0.166.0", "models": [entry]}).to_string();
    let cases = [
        (
            Some(catalog(entry.clone())),
            "",
            Some(872_000),
            Some(95),
            Some(300_000),
        ),
        (None, "", None, None, None),
        (Some("not JSON".into()), "", None, None, None),
        (Some("{}".into()), "", None, None, None),
        (
            Some(catalog(json!({"slug": "another-model"}))),
            "",
            None,
            None,
            None,
        ),
        (
            Some(catalog(
                json!({"slug": model, "max_context_window": 872_000,
            "auto_compact_token_limit": null}),
            )),
            "",
            Some(872_000),
            None,
            None,
        ),
        (
            Some(catalog(entry.clone())),
            "model_auto_compact_token_limit = 200000\n",
            Some(872_000),
            Some(95),
            Some(200_000),
        ),
        (
            None,
            "model_auto_compact_token_limit = 200000\n",
            None,
            None,
            Some(200_000),
        ),
    ];
    let actual: Vec<_> = cases
        .iter()
        .map(|(catalog, config, _, _, _)| {
            let home = tempfile::tempdir().unwrap();
            let config_dir = tempfile::tempdir().unwrap();
            let config_path = config_dir.path().join("config.toml");
            std::fs::write(&config_path, config).unwrap();
            std::fs::write(
                config_dir.path().join("models_cache.json"),
                r#"{"models":[{"slug":"gpt-6.1-sol","max_context_window":1}]}"#,
            )
            .unwrap();
            if let Some(catalog) = catalog {
                std::fs::write(home.path().join("models_cache.json"), catalog).unwrap();
            }
            let login_env = BTreeMap::from([
                (
                    "CODEX_HOME".into(),
                    home.path().to_string_lossy().into_owned(),
                ),
                (
                    "RIMZ_CODEX_CONFIG".into(),
                    config_path.to_string_lossy().into_owned(),
                ),
            ]);
            let pricing = home.path().join("pricing.json");
            let ctx = crate::agents::LocalContextRefreshCtx {
                open_permission_since: None,
                prior_permission_settle: None,
                login_env: &login_env,
                agent_id: "catalog-session",
                model_hint: Some(model),
                prior_session_name: None,
                prior_model_display_name: None,
                current_transcript_path: None,
                prior_transcript_path: None,
                prior_transcript_stat: None,
                prior_spend_fold: None,
                prior_model_context_limits_key: None,
                shared_pricing_cache_path: &pricing,
            };
            CodexAdapter
                .local_context_refresh(crate::agents::RefreshTrigger::Tick, &ctx)
                .and_then(|refresh| refresh.context.model_context_limits.as_set().cloned())
        })
        .collect();
    let expected: Vec<_> = cases
        .iter()
        .map(|(_, _, max_window, usable_percent, own_compact_limit)| {
            Some(crate::agents::context::ModelContextLimits {
                model: model.into(),
                max_window: *max_window,
                usable_percent: *usable_percent,
                own_compact_limit: *own_compact_limit,
            })
        })
        .collect();
    assert_eq!(actual, expected);
}

struct ModelLimitsFixture {
    home: tempfile::TempDir,
    env: BTreeMap<String, String>,
    pricing: std::path::PathBuf,
    prior: crate::agents::context::record::AgentContextRecord,
}

impl ModelLimitsFixture {
    fn new() -> Self {
        use crate::agents::context::record::{AgentContextRecord, ModelContextLimitsKey};
        let home = tempfile::tempdir().unwrap();
        let catalog = home.path().join("models_cache.json");
        std::fs::write(
            &catalog,
            json!({"models": [
                {"slug": "gpt-6.1-sol", "max_context_window": 872000,
                 "effective_context_window_percent": 95, "auto_compact_token_limit": null},
                {"slug": "another-model", "max_context_window": 1000000}
            ]})
            .to_string(),
        )
        .unwrap();
        let config = home.path().join("config.toml");
        std::fs::write(&config, "model_auto_compact_token_limit = 300000\n").unwrap();
        let rollout = home.path().join("rollout.jsonl");
        std::fs::write(
            &rollout,
            "{\"type\":\"turn_context\",\"payload\":{\"model\":\"gpt-6.1-sol\"}}\n",
        )
        .unwrap();
        let mut prior = AgentContextRecord::new(
            "codex",
            "limits-session",
            AgentContext {
                model_id: Some("gpt-6.1-sol".into()),
                model_context_limits: Some(crate::agents::context::ModelContextLimits {
                    model: "gpt-6.1-sol".into(),
                    max_window: Some(872_000),
                    usable_percent: Some(95),
                    own_compact_limit: Some(300_000),
                }),
                ..Default::default()
            },
        );
        prior.transcript_path = Some(rollout.to_string_lossy().into_owned());
        prior.transcript_stat = TranscriptStat::from_path(&rollout);
        prior.model_context_limits_key = Some(ModelContextLimitsKey {
            model: "gpt-6.1-sol".into(),
            catalog: TranscriptStat::from_path(&catalog),
            config: TranscriptStat::from_path(&config),
        });
        prior.rate_limits_observed_at = Some(jiff::Timestamp::now());
        let env = BTreeMap::from([
            (
                "CODEX_HOME".into(),
                home.path().to_string_lossy().into_owned(),
            ),
            (
                "RIMZ_CODEX_CONFIG".into(),
                config.to_string_lossy().into_owned(),
            ),
        ]);
        let pricing = home.path().join("pricing.json");
        Self {
            home,
            env,
            pricing,
            prior,
        }
    }

    fn ctx<'a>(&'a self, model: &'a str) -> crate::agents::LocalContextRefreshCtx<'a> {
        crate::agents::LocalContextRefreshCtx {
            open_permission_since: None,
            prior_permission_settle: None,
            login_env: &self.env,
            agent_id: "limits-session",
            model_hint: Some(model),
            prior_session_name: self.prior.context.session_name.as_deref(),
            prior_model_display_name: self.prior.context.model_display_name.as_deref(),
            current_transcript_path: None,
            prior_transcript_path: self.prior.transcript_path.as_deref(),
            prior_transcript_stat: self.prior.transcript_stat.as_ref(),
            prior_spend_fold: self.prior.spend_fold.as_ref(),
            prior_model_context_limits_key: self.prior.model_context_limits_key.as_ref(),
            shared_pricing_cache_path: &self.pricing,
        }
    }
}

#[test]
fn catalog_rewrite_refreshes_limits_with_an_unchanged_rollout() {
    assert_model_limits_gate_refreshes("catalog");
}

#[test]
fn config_edit_refreshes_limits_with_an_unchanged_rollout() {
    assert_model_limits_gate_refreshes("config");
}

#[test]
fn model_switch_refreshes_limits_with_an_unchanged_rollout() {
    assert_model_limits_gate_refreshes("model");
}

fn assert_model_limits_gate_refreshes(change: &str) {
    let mut fixture = ModelLimitsFixture::new();
    let (model, max_window, percent, own_limit) = match change {
        "catalog" => {
            let path = fixture.home.path().join("models_cache.json");
            let content = std::fs::read_to_string(&path)
                .unwrap()
                .replace("872000", "900000");
            std::fs::write(path, format!("{content} ")).unwrap();
            ("gpt-6.1-sol", 900_000, Some(95), 300_000)
        }
        "config" => {
            std::fs::write(
                fixture.home.path().join("config.toml"),
                "model_auto_compact_token_limit = 200000\n# edited\n",
            )
            .unwrap();
            ("gpt-6.1-sol", 872_000, Some(95), 200_000)
        }
        "model" => ("another-model", 1_000_000, None, 300_000),
        _ => unreachable!("test cases above exhaust the gate inputs"),
    };
    let refresh = CodexAdapter
        .local_context_refresh(crate::agents::RefreshTrigger::Tick, &fixture.ctx(model));
    assert!(
        refresh.is_some(),
        "{change} must refresh without rollout growth"
    );
    let refresh = refresh.unwrap();
    assert_eq!(
        refresh.context.model_context_limits.as_set(),
        Some(&crate::agents::context::ModelContextLimits {
            model: model.into(),
            max_window: Some(max_window),
            usable_percent: percent,
            own_compact_limit: Some(own_limit),
        })
    );
    assert_eq!(refresh.transcript_stat, fixture.prior.transcript_stat);
    let key = refresh.model_context_limits_key.as_ref().unwrap();
    assert_eq!(key.model, model);
    assert_eq!(
        key.catalog,
        TranscriptStat::from_path(&fixture.home.path().join("models_cache.json"))
    );
    assert_eq!(
        key.config,
        TranscriptStat::from_path(&fixture.home.path().join("config.toml"))
    );
    fixture
        .prior
        .apply_local_refresh(CodexAdapter.spec(), refresh, jiff::Timestamp::now());
    assert!(
        CodexAdapter
            .local_context_refresh(crate::agents::RefreshTrigger::Tick, &fixture.ctx(model))
            .is_none(),
        "persisting the key gates the next pass"
    );
}

#[test]
fn unchanged_limits_key_skips_both_reads_and_survives_a_name_only_refresh() {
    let mut fixture = ModelLimitsFixture::new();
    let prior = fixture.prior.clone();
    for (file, from, to) in [
        ("models_cache.json", "872000", "900000"),
        ("config.toml", "300000", "200000"),
    ] {
        let path = fixture.home.path().join(file);
        let modified = std::fs::metadata(&path).unwrap().modified().unwrap();
        let replacement = std::fs::read_to_string(&path).unwrap().replace(from, to);
        std::fs::write(&path, replacement).unwrap();
        std::fs::File::open(&path)
            .unwrap()
            .set_modified(modified)
            .unwrap();
    }
    assert_eq!(
        prior.model_context_limits_key.as_ref().unwrap().catalog,
        TranscriptStat::from_path(&fixture.home.path().join("models_cache.json"))
    );
    assert_eq!(
        prior.model_context_limits_key.as_ref().unwrap().config,
        TranscriptStat::from_path(&fixture.home.path().join("config.toml"))
    );
    assert!(
        CodexAdapter
            .local_context_refresh(
                crate::agents::RefreshTrigger::Tick,
                &fixture.ctx("gpt-6.1-sol")
            )
            .is_none()
    );
    std::fs::write(
        fixture.home.path().join("session_index.jsonl"),
        "{\"id\":\"limits-session\",\"thread_name\":\"A new title\"}\n",
    )
    .unwrap();
    let refresh = CodexAdapter
        .local_context_refresh(
            crate::agents::RefreshTrigger::Tick,
            &fixture.ctx("gpt-6.1-sol"),
        )
        .unwrap();
    assert_eq!(
        refresh.model_context_limits_key,
        prior.model_context_limits_key
    );
    assert_eq!(refresh.context.model_context_limits, FieldPatch::Keep);
    fixture
        .prior
        .apply_local_refresh(CodexAdapter.spec(), refresh, jiff::Timestamp::now());
    assert_eq!(
        fixture.prior.context.model_context_limits,
        prior.context.model_context_limits
    );
    assert_eq!(
        fixture.prior.context.session_name.as_deref(),
        Some("A new title")
    );
}

#[test]
fn explicit_context_refresh_reads_catalog_even_when_the_rollout_and_app_server_are_gated() {
    let mut fixture = ModelLimitsFixture::new();
    fixture.prior.model_context_limits_key = None;
    let refresh = CodexAdapter.refresh_session_context(&SessionContextInput {
        login_env: &fixture.env,
        session_id: "limits-session",
        model: Some("gpt-6.1-sol"),
        prior: Some(&fixture.prior),
        pricing_cache_path: &fixture.pricing,
        broker_socket: None,
    });
    assert!(
        refresh
            .as_ref()
            .and_then(|refresh| refresh.local.as_ref())
            .and_then(|local| local.context.model_context_limits.as_set())
            .is_some(),
        "the explicit helper must use the catalog refresh, not only the rollout gate"
    );
}

#[track_caller]
fn call_reading(usage: &TranscriptUsage) -> CallSplit {
    let Some(TranscriptReading::Call(call, _)) = usage.reading else {
        panic!("expected call reading, got {:?}", usage.reading);
    };
    call
}

#[test]
fn rollout_tail_without_its_last_usage_keeps_model_but_reports_unknown_tokens() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("rollout.jsonl");
    let usage = json!({
        "type": "event_msg",
        "payload": { "type": "token_count", "info": {
            "last_token_usage": { "input_tokens": 100_000, "output_tokens": 500, "total_tokens": 100_500 },
            "model_context_window": 258_400,
        } },
    });
    let tool = json!({ "type": "response_item", "payload": { "type": "function_call_output", "output": "x".repeat(1024) } });
    let model =
        json!({ "type": "turn_context", "payload": { "model": "gpt-5.5", "effort": "high" } });
    std::fs::write(
        &path,
        format!("{usage}\n{}{model}\n", format!("{tool}\n").repeat(70)),
    )
    .unwrap();

    let usage = usage_from_transcript(&path);
    assert_eq!(usage.reading, None);
    assert_eq!(usage.context_window, None);
    assert_eq!(usage.model.as_deref(), Some("gpt-5.5"));
    assert_eq!(usage.effort.as_deref(), Some("high"));
}

#[test]
fn usage_from_transcript_reads_split_totals_and_separates_zero_from_unknown() {
    let dir = tempfile::tempdir().unwrap();

    let full = dir.path().join("rollout-session.jsonl");
    std::fs::write(
        &full,
        "{\"type\":\"session_meta\",\"payload\":{\"id\":\"sess-1\"}}\n\
             {\"type\":\"turn_context\",\"payload\":{\"model\":\"gpt-5.5\",\"effort\":\"xhigh\"}}\n\
             {\"type\":\"event_msg\",\"payload\":{\"type\":\"token_count\",\"info\":\
             {\"last_token_usage\":{\"input_tokens\":129200,\"cached_input_tokens\":120000,\
             \"cache_write_input_tokens\":8000,\
             \"output_tokens\":800,\"total_tokens\":130000},\
             \"total_token_usage\":{\"input_tokens\":1000,\"output_tokens\":200,\
             \"cached_input_tokens\":400},\
             \"model_context_window\":258400}}}\n",
    )
    .unwrap();
    let usage = usage_from_transcript(&full);
    assert_eq!(usage.context_window, Some(258_400));
    assert_eq!(usage.model.as_deref(), Some("gpt-5.5"));
    assert_eq!(usage.effort.as_deref(), Some("xhigh"));
    let call = call_reading(&usage);
    assert_eq!(call.input_tokens(), 129_200);
    assert_eq!(call.raw_fresh_input(), Some(1_200));
    assert_eq!(call.raw_cache_read(), Some(120_000));
    assert_eq!(call.raw_cache_write(), Some(8_000));
    assert_eq!(call.raw_output(), Some(800));

    let fresh = dir.path().join("fresh.jsonl");
    std::fs::write(
        &fresh,
        "{\"type\":\"session_meta\",\"payload\":{\"id\":\"sess-1\"}}\n",
    )
    .unwrap();
    let usage = usage_from_transcript(&fresh);
    assert_eq!(usage.context_window, None);
    assert_eq!(usage.effort, None);
    assert_eq!(usage.reading, None);

    let usage = usage_from_transcript(Path::new("/nonexistent/path/rollout.jsonl"));
    assert_eq!(usage.context_window, None);
    assert_eq!(usage.reading, None);

    let older = dir.path().join("older.jsonl");
    std::fs::write(
        &older,
        "{\"type\":\"event_msg\",\"payload\":{\"type\":\"token_count\",\"info\":{\
             \"last_token_usage\":{\"input_tokens\":500,\"total_tokens\":600},\
             \"model_context_window\":100000}}}\n",
    )
    .unwrap();
    let usage = usage_from_transcript(&older);
    let call = call_reading(&usage);
    assert_eq!(call.input_tokens(), 500);
    assert_eq!(call.raw_fresh_input(), Some(500));
    assert_eq!(call.raw_cache_read(), None);
    assert_eq!(call.raw_cache_write(), None);
    assert_eq!(call.raw_output(), None);
}

#[test]
fn task_started_reports_the_whole_file_window_before_any_usage() {
    let tail = concat!(
        r#"{"type":"session_meta","payload":{"id":"sess-1"}}"#,
        "\n",
        r#"{"type":"event_msg","payload":{"type":"task_started","model_context_window":828400}}"#,
    );
    let usage = scan_transcript_tail(tail, TranscriptScanNeed::UsageOnly).usage;
    assert_eq!(usage.context_window, Some(828_400));
    assert_eq!(usage.reading, None);
    let (tokens, _) = transcript_enrichment(&usage, None, &Default::default());
    assert!(tokens.is_none());
}

#[test]
fn newest_reported_window_and_newest_usage_are_selected_independently() {
    let tail = concat!(
        r#"{"type":"event_msg","payload":{"type":"token_count","info":{"last_token_usage":{"input_tokens":120,"total_tokens":128},"model_context_window":258400}}}"#,
        "\n",
        r#"{"type":"event_msg","payload":{"type":"task_started","model_context_window":828400}}"#,
        "\n",
        r#"{"type":"turn_context","payload":{"model":"gpt-6.1-sol"}}"#,
    );
    let usage = scan_transcript_tail(tail, TranscriptScanNeed::UsageOnly).usage;
    assert_eq!(usage.context_window, Some(828_400));
    assert_eq!(call_reading(&usage).input_tokens(), 120);

    let tail = format!(
        "{tail}\n{}",
        r#"{"type":"event_msg","payload":{"type":"token_count","info":{"last_token_usage":{"input_tokens":250,"total_tokens":260},"model_context_window":372400}}}"#,
    );
    let usage = scan_transcript_tail(&tail, TranscriptScanNeed::UsageOnly).usage;
    assert_eq!(usage.context_window, Some(372_400));
    assert_eq!(call_reading(&usage).input_tokens(), 250);
}

#[test]
fn token_count_without_a_window_never_substitutes_a_guess() {
    for window in [None, Some(0)] {
        let mut token_count = json!({
            "type": "event_msg",
            "payload": { "type": "token_count", "info": {
                "last_token_usage": { "input_tokens": 120, "total_tokens": 128 },
            } },
        });
        if let Some(window) = window {
            token_count["payload"]["info"]["model_context_window"] = json!(window);
        }
        let usage =
            scan_transcript_tail(&token_count.to_string(), TranscriptScanNeed::UsageOnly).usage;
        assert_eq!(usage.context_window, None);
        assert_eq!(call_reading(&usage).input_tokens(), 120);
    }
}

#[test]
fn usage_scan_reads_past_model_and_usage_until_it_finds_a_reported_window() {
    for window in [None, Some(0)] {
        let mut records = [
            json!({ "type": "event_msg", "payload": {
                "type": "task_started", "model_context_window": 828_400,
            } }),
            json!({ "type": "turn_context", "payload": { "model": "gpt-6.1-sol" } }),
            json!({ "type": "event_msg", "payload": { "type": "token_count", "info": {
                "last_token_usage": { "input_tokens": 120, "total_tokens": 128 },
            } } }),
            json!({ "type": "event_msg", "payload": {
                "type": "task_started",
            } }),
        ];
        if let Some(window) = window {
            records[2]["payload"]["info"]["model_context_window"] = json!(window);
            records[3]["payload"]["model_context_window"] = json!(window);
        }
        let tail = records.map(|record| record.to_string()).join("\n");
        let usage = scan_transcript_tail(&tail, TranscriptScanNeed::UsageOnly).usage;
        assert_eq!(usage.context_window, Some(828_400));
        assert_eq!(call_reading(&usage).input_tokens(), 120);
    }
}

#[test]
fn bounded_window_only_tail_supplies_no_sidecar_token_reading() {
    let tail =
        r#"{"type":"event_msg","payload":{"type":"task_started","model_context_window":828400}}"#;
    let usage = scan_transcript_tail(tail, TranscriptScanNeed::UsageOnly).usage;
    assert_eq!(usage.context_window, Some(828_400));
    assert_eq!(usage.reading, None);
    let (tokens, _) = transcript_enrichment(&usage, None, &Default::default());
    assert!(tokens.is_none());
}

#[test]
fn shared_scan_keeps_latest_usage_and_same_turn_plan_past_older_recovery() {
    let tail = concat!(
        r#"{"timestamp":"2026-07-13T09:00:00Z","type":"event_msg","payload":{"type":"stream_error","message":"older failure"}}"#,
        "\n",
        r#"{"timestamp":"2026-07-13T09:01:00Z","type":"event_msg","payload":{"type":"task_started"}}"#,
        "\n",
        r#"{"timestamp":"2026-07-13T10:00:00Z","type":"turn_context","payload":{"turn_id":"turn-plan","model":"gpt-5.5","effort":"high"}}"#,
        "\n",
        r#"{"timestamp":"2026-07-13T10:00:01Z","type":"event_msg","payload":{"type":"token_count","info":{"last_token_usage":{"input_tokens":120,"cached_input_tokens":20,"output_tokens":8,"total_tokens":128},"total_token_usage":{"input_tokens":1000,"cached_input_tokens":200,"output_tokens":80},"model_context_window":258400}}}"#,
        "\n",
        r#"{"timestamp":"2026-07-13T10:00:02Z","type":"event_msg","payload":{"type":"item_completed","turn_id":"turn-plan","item":{"type":"Plan","text":"Ship shared scan"}}}"#,
        "\n",
        r#"{"timestamp":"2026-07-13T10:00:03Z","type":"event_msg","payload":{"type":"task_complete","turn_id":"turn-plan","last_agent_message":"Codex says:"}}"#,
    );

    let scan = scan_transcript_tail(tail, TranscriptScanNeed::UsageAndOutcome);
    assert_eq!(scan.usage.model.as_deref(), Some("gpt-5.5"));
    assert_eq!(scan.usage.effort.as_deref(), Some("high"));
    assert_eq!(call_reading(&scan.usage).input_tokens(), 120);
    let Some(RestingTurnOutcome::PlanProposed(plan)) = scan.outcome else {
        panic!("latest clean turn should rest on its plan")
    };
    assert_eq!(plan.text, "Ship shared scan");
    assert_eq!(plan.at, "2026-07-13T10:00:03Z".parse().unwrap());
    assert_eq!(scan.raw_error, None);
}

#[test]
fn raw_error_scan_looks_past_newer_abort() {
    let tail = concat!(
        r#"{"timestamp":"2026-07-13T10:00:01Z","type":"event_msg","payload":{"type":"stream_error","message":"provider failed"}}"#,
        "\n",
        r#"{"timestamp":"2026-07-13T10:00:02Z","type":"event_msg","payload":{"type":"turn_aborted","turn_id":"turn-failed"}}"#,
    );

    let error = detect_turn_error(tail).expect("abort does not hide raw provider error");
    assert_eq!(error.label.as_deref(), Some("provider failed"));
    assert_eq!(
        detect_turn_interrupted(tail),
        Some("2026-07-13T10:00:02Z".parse().unwrap())
    );
}

#[test]
fn stream_assistant_messages_reads_rollout_agent_messages_only() {
    let messages =
        CodexAdapter.stream_assistant_messages(include_str!("fixtures/stream-rollout.jsonl"));
    assert_eq!(messages, vec!["first update", "second update"]);
}

#[test]
fn parse_transcript_messages_reads_user_assistant_and_timestamps() {
    let messages =
        CodexAdapter.parse_transcript_messages(include_str!("fixtures/stream-rollout.jsonl"));
    assert_eq!(messages.len(), 3);
    assert_eq!(messages[0].role, TranscriptRole::User);
    assert_eq!(messages[0].text, "prompt");
    assert_eq!(
        messages[0].at,
        Some(
            "2026-06-07T16:36:00.539Z"
                .parse::<jiff::Timestamp>()
                .unwrap()
        )
    );
    assert_eq!(messages[1].role, TranscriptRole::Assistant);
    assert_eq!(messages[1].text, "first update");
    assert_eq!(messages[2].role, TranscriptRole::Assistant);
    assert_eq!(messages[2].text, "second update");
}

#[test]
fn parse_transcript_messages_reads_paginated_visible_messages_only() {
    let rollout = include_str!("fixtures/paginated-rollout.jsonl");
    let messages = CodexAdapter.parse_transcript_messages(rollout);
    assert_eq!(messages.len(), 2);
    assert_eq!(messages[0].role, TranscriptRole::User);
    assert_eq!(messages[0].text, "first line\nsecond line");
    assert_eq!(
        messages[0].at,
        Some(
            "2026-07-18T09:00:01.000Z"
                .parse::<jiff::Timestamp>()
                .unwrap()
        )
    );
    assert_eq!(messages[1].role, TranscriptRole::Assistant);
    assert_eq!(messages[1].text, "assistant update");
    assert_eq!(
        CodexAdapter.stream_assistant_messages(rollout),
        vec!["assistant update"]
    );
}

#[test]
fn task_complete_workspace_credits_depleted_is_a_rate_limit() {
    let record = json!({
        "timestamp": "2026-10-15T07:23:04.605Z",
        "type": "event_msg",
        "payload": {
            "type": "task_complete",
            "error": {
                "message": "Your workspace is out of credits. Ask your workspace owner to refill in order to continue.",
                "codex_error_info": "usage_limit_exceeded"
            }
        }
    }).to_string();
    let error = detect_turn_error(&record).expect("credit exhaustion marks a paused turn");
    assert_eq!(error.class, crate::agents::TurnErrorClass::PausedRateLimit);
    assert_eq!(
        error.at,
        "2026-10-15T07:23:04.605Z"
            .parse::<jiff::Timestamp>()
            .unwrap()
    );
    assert_eq!(
        error.label.as_deref(),
        Some(
            "Your workspace is out of credits. Ask your workspace owner to refill in order to continue."
        )
    );
}

#[test]
fn turn_error_detector_marks_only_turn_ending_records() {
    for (kind, ended_turn) in [
        ("task_complete", true),
        ("turn_aborted", true),
        ("error", false),
        ("stream_error", false),
        ("turn_error", false),
    ] {
        let record = json!({
            "timestamp": "2026-11-03T07:36:01.000Z",
            "type": "event_msg",
            "payload": {
                "type": kind,
                "message": "Selected model is at capacity. Please try a different model.",
                "codex_error_info": "server_overloaded",
                "error": {
                    "message": "Selected model is at capacity. Please try a different model.",
                    "codex_error_info": "server_overloaded"
                }
            }
        });
        let error = detect_turn_error(&record.to_string()).unwrap();
        assert_eq!(error.ended_turn, ended_turn, "{kind}");
        assert_eq!(error.class, crate::agents::TurnErrorClass::PausedOverloaded);
    }
}

#[test]
fn capacity_task_complete_refresh_keeps_the_turn_end_fact() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("rollout-session.jsonl");
    let pricing_cache_path = dir.path().join("pricing.v1.sqlite");
    let output = json!({
        "timestamp": "2026-11-03T07:36:00.000Z",
        "type": "response_item",
        "payload": {"type": "custom_tool_call_output", "output": "Script completed"}
    });
    let complete = json!({
        "timestamp": "2026-11-03T07:36:01.000Z",
        "type": "event_msg",
        "payload": {
            "type": "task_complete",
            "error": {
                "message": "Selected model is at capacity. Please try a different model.",
                "codex_error_info": "server_overloaded"
            }
        }
    });
    std::fs::write(&path, format!("{output}\n{complete}\n")).unwrap();
    let refresh = refresh_path(&path, None, None, &pricing_cache_path).unwrap();
    let error = refresh.context.turn_error.into_set().unwrap();
    assert!(error.ended_turn);
    assert_eq!(error.class, TurnErrorClass::PausedOverloaded);
    assert_eq!(
        error.label.as_deref(),
        Some("Selected model is at capacity. Please try a different model.")
    );
}

#[test]
fn turn_error_detector_maps_known_error_shapes() {
    let rate_limit = json!({
        "timestamp": "2026-06-11T07:18:00.000Z",
        "type": "event_msg",
        "payload": {
            "type": "turn_error",
            "message": "You've hit your usage limit",
            "codexErrorInfo": "usageLimitExceeded"
        }
    })
    .to_string();
    let error = detect_turn_error(&rate_limit).expect("turn error detected");
    assert_eq!(error.class, crate::agents::TurnErrorClass::PausedRateLimit);
    assert_eq!(
        error.at,
        "2026-06-11T07:18:00.000Z"
            .parse::<jiff::Timestamp>()
            .unwrap()
    );
    assert_eq!(error.label.as_deref(), Some("You've hit your usage limit"));

    let schema_notification = json!({
        "timestamp": "2026-06-11T07:18:00.000Z",
        "error": {
            "message": "You've hit your usage limit",
            "codexErrorInfo": "usageLimitExceeded"
        },
        "threadId": "thread-1",
        "turnId": "turn-1",
        "willRetry": false
    })
    .to_string();

    let error = detect_turn_error(&schema_notification).expect("schema-shaped error detected");
    assert_eq!(error.class, crate::agents::TurnErrorClass::PausedRateLimit);
    assert_eq!(error.label.as_deref(), Some("You've hit your usage limit"));

    let session_limit = json!({
        "timestamp": "2026-06-11T07:18:00.000Z",
        "type": "event_msg",
        "payload": {
            "type": "turn_error",
            "message": "You've hit your session limit · resets 10:50am (UTC)"
        }
    })
    .to_string();
    let error = detect_turn_error(&session_limit).expect("session-limit error detected");
    assert_eq!(error.class, crate::agents::TurnErrorClass::PausedRateLimit);
    assert_eq!(
        error.label.as_deref(),
        Some("You've hit your session limit · resets 10:50am (UTC)")
    );

    let spend_limit = json!({
        "timestamp": "2026-06-11T07:18:00.000Z",
        "type": "event_msg",
        "payload": {
            "type": "turn_error",
            "message": "You've hit your monthly spend limit."
        }
    })
    .to_string();
    let error = detect_turn_error(&spend_limit).expect("spend-limit error detected");
    assert_eq!(error.class, crate::agents::TurnErrorClass::PausedSpendLimit);
    assert_eq!(
        error.label.as_deref(),
        Some("You've hit your monthly spend limit.")
    );

    let overloaded = json!({
        "timestamp": "2026-06-11T07:18:00.000Z",
        "type": "event_msg",
        "payload": {
            "type": "stream_error",
            "message": "Server is busy. Try again later."
        }
    })
    .to_string();
    assert_eq!(
        detect_turn_error(&overloaded).expect("overloaded").class,
        crate::agents::TurnErrorClass::PausedOverloaded
    );

    let stalled = json!({
        "timestamp": "2026-06-11T07:18:30.000Z",
        "type": "event_msg",
        "payload": {
            "type": "stream_error",
            "message": "API Error: Response stalled mid-stream. The response above may be incomplete."
        }
    })
    .to_string();
    assert_eq!(
        detect_turn_error(&stalled).expect("stalled stream").class,
        crate::agents::TurnErrorClass::PausedOverloaded
    );

    let transient = json!({
        "timestamp": "2026-06-11T07:19:00.000Z",
        "type": "event_msg",
        "payload": {
            "type": "task_complete",
            "error": {
                "message": "API Error: Server Error",
                "codexErrorInfo": "internalServerError"
            }
        }
    })
    .to_string();
    let error = detect_turn_error(&transient).expect("transient error");
    assert_eq!(error.class, crate::agents::TurnErrorClass::PausedOverloaded);
    assert_eq!(error.label.as_deref(), Some("API Error: Server Error"));
    let class_from_kind = |kind: &str, message: &str| {
        let tail = json!({
            "timestamp": "2026-06-11T07:19:00.000Z",
            "type": "event_msg",
            "payload": {
                "type": "task_complete",
                "error": {
                    "message": message,
                    "codexErrorInfo": kind
                }
            }
        })
        .to_string();
        detect_turn_error(&tail).expect("known error").class
    };
    for (class, camel, snake) in [
        (
            TurnErrorClass::PausedOverloaded,
            "flexUnavailable",
            "flex_unavailable",
        ),
        (
            TurnErrorClass::PausedRateLimit,
            "rateLimitExceeded",
            "rate_limit_exceeded",
        ),
        (TurnErrorClass::Failed, "bioPolicy", "bio_policy"),
        (TurnErrorClass::Failed, "invalidPrompt", "invalid_prompt"),
        (TurnErrorClass::Failed, "tooManyDenials", "too_many_denials"),
        (
            TurnErrorClass::Failed,
            "misalignmentPolicyViolation",
            "misalignment_policy_violation",
        ),
        (
            TurnErrorClass::Failed,
            "sessionBudgetExceeded",
            "session_budget_exceeded",
        ),
        (
            TurnErrorClass::PausedRateLimit,
            "usageLimitExceeded",
            "usage_limit_exceeded",
        ),
        (
            TurnErrorClass::PausedOverloaded,
            "serverOverloaded",
            "server_overloaded",
        ),
        (
            TurnErrorClass::PausedOverloaded,
            "internalServerError",
            "internal_server_error",
        ),
        (
            TurnErrorClass::Failed,
            "contextWindowExceeded",
            "context_window_exceeded",
        ),
        (TurnErrorClass::Failed, "unauthorized", "unauthorized"),
        (TurnErrorClass::Failed, "badRequest", "bad_request"),
        (TurnErrorClass::Failed, "sandboxError", "sandbox_error"),
        (TurnErrorClass::Failed, "cyberPolicy", "cyber_policy"),
        (
            TurnErrorClass::Failed,
            "threadRollbackFailed",
            "thread_rollback_failed",
        ),
    ] {
        for kind in [camel, snake] {
            let contrary_label = if class == TurnErrorClass::Failed {
                "Service Unavailable"
            } else {
                "API Error: Bad Request"
            };
            assert_eq!(class_from_kind(kind, contrary_label), class, "{kind}");
        }
    }
    assert_eq!(
        class_from_kind("other", "Service Unavailable"),
        crate::agents::TurnErrorClass::PausedOverloaded
    );
    assert_eq!(
        class_from_kind("other", "API Error: Bad Request"),
        crate::agents::TurnErrorClass::Failed
    );

    let rollout_503 = r#"{"timestamp":"2026-07-25T09:24:51.105Z","type":"event_msg","payload":{"type":"task_complete","error":{"message":"unexpected status 503 Service Unavailable: Service Unavailable, url: https://chatgpt.com/backend-api/codex/responses, cf-ray: a20a1d2aca20f069-DFW, auth error: 503, auth error code: biscuit_baker_service_me_circuit_open","codex_error_info":"other"}}}"#;
    assert_eq!(
        detect_turn_error(rollout_503).expect("rollout 503").class,
        crate::agents::TurnErrorClass::PausedOverloaded
    );
    let rollout_high_demand = r#"{"timestamp":"2026-07-25T09:25:09.577Z","type":"event_msg","payload":{"type":"task_complete","error":{"message":"We're currently experiencing high demand, which may cause temporary errors.","codex_error_info":"internal_server_error"}}}"#;
    assert_eq!(
        detect_turn_error(rollout_high_demand)
            .expect("rollout high-demand error")
            .class,
        crate::agents::TurnErrorClass::PausedOverloaded
    );

    let terminal = json!({
        "timestamp": "2026-06-11T07:19:00.000Z",
        "type": "event_msg",
        "payload": {
            "type": "task_complete",
            "error": {
                "message": "API Error: Bad Request",
                "codexErrorInfo": "badRequest"
            }
        }
    })
    .to_string();
    let error = detect_turn_error(&terminal).expect("terminal error");
    assert_eq!(error.class, crate::agents::TurnErrorClass::Failed);
    assert_eq!(error.label.as_deref(), Some("API Error: Bad Request"));

    for empty_error in [json!(false), serde_json::Value::Null, json!(""), json!({})] {
        let benign = json!({
            "timestamp": "2026-06-11T07:20:00.000Z",
            "type": "event_msg",
            "payload": { "type": "task_complete", "error": empty_error }
        })
        .to_string();
        assert!(
            detect_turn_error(&benign).is_none(),
            "empty task_complete error must not mark a dead turn"
        );
    }
}

#[test]
fn turn_error_detector_self_clears_only_on_newer_live_clocked_records() {
    let error = json!({
        "timestamp": "2026-06-11T07:18:00.000Z",
        "type": "event_msg",
        "payload": { "type": "error", "message": "API Error: Server Error" }
    });
    let newer = json!({
        "timestamp": "2026-06-11T07:19:00.000Z",
        "type": "event_msg",
        "payload": {
            "type": "agent_message",
            "message": "I recovered"
        }
    });
    assert!(
        detect_turn_error(&format!("{error}\n{newer}\n")).is_none(),
        "a newer live rollout record means the session recovered"
    );

    let token_count = json!({
        "timestamp": "2026-06-11T07:19:00.000Z",
        "type": "event_msg",
        "payload": {
            "type": "token_count",
            "info": { "last_token_usage": { "total_tokens": 42 } }
        }
    });

    assert!(
        detect_turn_error(&format!("{error}\n{token_count}\n")).is_some(),
        "a token gauge after an error is not proof the turn recovered"
    );

    let unclocked = json!({
        "type": "event_msg",
        "payload": { "type": "error", "message": "API Error: Server Error" }
    })
    .to_string();
    assert!(detect_turn_error(&unclocked).is_none());

    let long = "x".repeat(300);
    let clocked = json!({
        "timestamp": "2026-06-11T07:18:00.000Z",
        "type": "event_msg",
        "payload": { "type": "error", "message": long }
    })
    .to_string();
    let error = detect_turn_error(&clocked).expect("clocked error");
    assert_eq!(error.label.unwrap().chars().count(), 200);
}

#[test]
fn turn_complete_detector_marks_clean_completion_but_skips_errored_and_superseded() {
    let task_started = json!({"timestamp":"2026-06-14T05:51:39.805Z","type":"event_msg","payload":{"type":"task_started"}});
    let user_message = json!({"timestamp":"2026-06-14T05:51:40.861Z","type":"event_msg","payload":{"type":"user_message","message":"/review"}});
    let exited = json!({"timestamp":"2026-06-14T05:59:49.267Z","type":"event_msg","payload":{"type":"exited_review_mode"}});
    let agent_message = json!({"timestamp":"2026-06-14T05:59:49.267Z","type":"event_msg","payload":{"type":"agent_message","message":"patch is correct"}});
    let task_complete = json!({"timestamp":"2026-06-14T05:59:49.268Z","type":"event_msg","payload":{"type":"task_complete","last_agent_message":"patch is correct"}});
    let tail =
        format!("{task_started}\n{user_message}\n{exited}\n{agent_message}\n{task_complete}\n");
    assert_eq!(
        detect_turn_complete(&tail),
        Some(
            "2026-06-14T05:59:49.268Z"
                .parse::<jiff::Timestamp>()
                .unwrap()
        ),
        "a clean task_complete at the tail marks the turn done"
    );

    let errored = json!({
        "timestamp": "2026-06-14T05:59:49.268Z",
        "type": "event_msg",
        "payload": { "type": "task_complete", "error": { "message": "API Error" } }
    })
    .to_string();
    assert!(detect_turn_complete(&errored).is_none());
    for empty_error in [json!(false), serde_json::Value::Null, json!(""), json!({})] {
        let ambiguous = json!({
            "timestamp": "2026-06-14T05:59:49.268Z",
            "type": "event_msg",
            "payload": { "type": "task_complete", "error": empty_error }
        })
        .to_string();
        assert!(
            detect_turn_complete(&ambiguous).is_none(),
            "an empty-error task_complete is too ambiguous to mark a completion"
        );
    }
    for last_agent_message in [serde_json::Value::Null, json!(""), json!("   ")] {
        let messageless = json!({
            "timestamp": "2026-06-14T05:59:49.268Z",
            "type": "event_msg",
            "payload": { "type": "task_complete", "last_agent_message": last_agent_message }
        })
        .to_string();
        assert!(
            detect_turn_complete(&messageless).is_none(),
            "a clean-looking task_complete still needs a final assistant message"
        );
    }

    let complete = json!({
        "timestamp": "2026-06-14T05:59:49.268Z",
        "type": "event_msg",
        "payload": { "type": "task_complete" }
    });
    let next_turn = json!({
        "timestamp": "2026-06-14T06:01:00.000Z",
        "type": "event_msg",
        "payload": { "type": "user_message", "message": "another prompt" }
    });
    assert!(
        detect_turn_complete(&format!("{complete}\n{next_turn}\n")).is_none(),
        "a newer prompt means a fresh turn, not a completed one"
    );
}

#[test]
fn plan_detector_requires_a_resting_same_turn_plan_item() {
    let plan = json!({
        "timestamp": "2026-07-13T10:00:01Z",
        "type": "event_msg",
        "payload": {
            "type": "item_completed",
            "turn_id": "turn-plan",
            "item": { "type": "Plan", "id": "turn-plan-plan", "text": "# Plan\n\nShip it." }
        }
    });
    let streamed_fallback = json!({
        "timestamp": "2026-07-13T10:00:02Z",
        "type": "event_msg",
        "payload": { "type": "agent_message", "message": "Codex says:" }
    });
    let complete = json!({
        "timestamp": "2026-07-13T10:00:03Z",
        "type": "event_msg",
        "payload": {
            "type": "task_complete",
            "turn_id": "turn-plan",
            "last_agent_message": "Codex says:"
        }
    });
    let tail = format!("{plan}\n{streamed_fallback}\n{complete}\n");
    let detected = detect_plan_proposed(&tail).expect("resting plan proposal");
    assert_eq!(detected.text, "# Plan\n\nShip it.");
    assert_eq!(
        detected.at,
        "2026-07-13T10:00:03Z".parse::<jiff::Timestamp>().unwrap()
    );
    assert_eq!(detect_turn_complete(&tail), None);

    let next_prompt = json!({
        "timestamp": "2026-07-13T10:01:00Z",
        "type": "event_msg",
        "payload": { "type": "user_message", "message": "keep planning" }
    });
    assert!(
        detect_plan_proposed(&format!("{tail}{next_prompt}\n")).is_none(),
        "a newer prompt self-clears the proposal marker"
    );

    let mismatched = tail.replace("\"turn-plan-plan\"", "\"other-plan\"");
    assert!(
        detect_plan_proposed(&mismatched).is_some(),
        "item id is opaque"
    );
    let mismatched = tail.replacen("\"turn-plan\"", "\"other-turn\"", 1);
    assert!(
        detect_plan_proposed(&mismatched).is_none(),
        "the Plan item must belong to the completed turn"
    );
}

#[test]
fn plan_detector_rejects_aborts_errors_and_update_plan_tools() {
    let aborted = concat!(
        r#"{"timestamp":"2026-07-13T10:00:01Z","type":"event_msg","payload":{"type":"item_completed","turn_id":"turn-plan","item":{"type":"Plan","text":"ship"}}}"#,
        "\n",
        r#"{"timestamp":"2026-07-13T10:00:02Z","type":"event_msg","payload":{"type":"turn_aborted","turn_id":"turn-plan"}}"#,
    );
    assert!(detect_plan_proposed(aborted).is_none());

    let errored = concat!(
        r#"{"timestamp":"2026-07-13T10:00:01Z","type":"event_msg","payload":{"type":"item_completed","turn_id":"turn-plan","item":{"type":"Plan","text":"ship"}}}"#,
        "\n",
        r#"{"timestamp":"2026-07-13T10:00:02Z","type":"event_msg","payload":{"type":"task_complete","turn_id":"turn-plan","error":{"message":"failed"}}}"#,
    );
    assert!(detect_plan_proposed(errored).is_none());

    let update_plan = concat!(
        r#"{"timestamp":"2026-07-13T10:00:01Z","type":"response_item","payload":{"type":"custom_tool_call","name":"update_plan","call_id":"1","input":"{}"}}"#,
        "\n",
        r#"{"timestamp":"2026-07-13T10:00:02Z","type":"event_msg","payload":{"type":"task_complete","turn_id":"turn-default","last_agent_message":"done"}}"#,
    );
    assert!(detect_plan_proposed(update_plan).is_none());
}

#[test]
fn plan_detector_rejects_unrecovered_rollout_error_before_task_complete() {
    let failed_after_plan = concat!(
        r#"{"timestamp":"2026-07-13T10:00:00Z","type":"event_msg","payload":{"type":"task_started","turn_id":"turn-plan"}}"#,
        "\n",
        r#"{"timestamp":"2026-07-13T10:00:01Z","type":"event_msg","payload":{"type":"item_completed","turn_id":"turn-plan","item":{"type":"Plan","text":"ship"}}}"#,
        "\n",
        r#"{"timestamp":"2026-07-13T10:00:02Z","type":"event_msg","payload":{"type":"error","message":"provider failed"}}"#,
        "\n",
        r#"{"timestamp":"2026-07-13T10:00:03Z","type":"event_msg","payload":{"type":"task_complete","turn_id":"turn-plan","last_agent_message":null}}"#,
    );
    assert!(detect_plan_proposed(failed_after_plan).is_none());
    let outcome =
        scan_transcript_tail(failed_after_plan, TranscriptScanNeed::UsageAndOutcome).outcome;
    let Some(RestingTurnOutcome::Died(error)) = outcome else {
        panic!("unrecovered error before task_complete must resolve as Died");
    };
    assert!(error.ended_turn);
    assert_eq!(error.at, "2026-07-13T10:00:03Z".parse().unwrap());
    assert_eq!(error.label.as_deref(), Some("provider failed"));

    let recovered_after_plan = concat!(
        r#"{"timestamp":"2026-07-13T10:00:00Z","type":"event_msg","payload":{"type":"task_started","turn_id":"turn-plan"}}"#,
        "\n",
        r#"{"timestamp":"2026-07-13T10:00:01Z","type":"event_msg","payload":{"type":"item_completed","turn_id":"turn-plan","item":{"type":"Plan","text":"ship"}}}"#,
        "\n",
        r#"{"timestamp":"2026-07-13T10:00:02Z","type":"event_msg","payload":{"type":"error","message":"transient retry"}}"#,
        "\n",
        r#"{"timestamp":"2026-07-13T10:00:03Z","type":"event_msg","payload":{"type":"agent_message","message":"recovered"}}"#,
        "\n",
        r#"{"timestamp":"2026-07-13T10:00:04Z","type":"event_msg","payload":{"type":"task_complete","turn_id":"turn-plan","last_agent_message":"recovered"}}"#,
    );
    let plan = detect_plan_proposed(recovered_after_plan).expect("recovered turn proposes plan");
    assert_eq!(plan.text, "ship");
}

#[test]
fn transcript_refresh_stamps_plan_marker_instead_of_completion() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("rollout-plan.jsonl");
    std::fs::write(
        &path,
        concat!(
            r#"{"timestamp":"2026-07-13T10:00:01Z","type":"event_msg","payload":{"type":"item_completed","turn_id":"turn-plan","item":{"type":"Plan","text":"ship"}}}"#,
            "\n",
            r#"{"timestamp":"2026-07-13T10:00:02Z","type":"event_msg","payload":{"type":"task_complete","turn_id":"turn-plan","last_agent_message":"Codex says:"}}"#,
            "\n",
        ),
    )
    .unwrap();

    let refresh = refresh_path(&path, None, None, &dir.path().join("prices.json"))
        .expect("transcript refresh");
    assert_eq!(
        refresh.context.settle,
        FieldPatch::Set(TurnSettle::new(
            "2026-07-13T10:00:02Z".parse().unwrap(),
            TurnSettleOutcome::PlanProposed,
        ))
    );
    assert_eq!(refresh.context.turn_error, FieldPatch::Clear);
}

#[test]
fn turn_interrupted_detector_marks_resting_abort_and_self_clears() {
    let interrupted = json!({
        "timestamp": "2026-07-07T14:12:00.000Z",
        "type": "event_msg",
        "payload": {
            "type": "turn_aborted",
            "reason": "interrupted",
            "turn_id": "turn-1",
            "completed_at": "2026-07-07T14:12:00.000Z"
        }
    });
    assert_eq!(
        detect_turn_interrupted(&interrupted.to_string()),
        Some(
            "2026-07-07T14:12:00.000Z"
                .parse::<jiff::Timestamp>()
                .unwrap()
        )
    );
    assert_eq!(detect_turn_complete(&interrupted.to_string()), None);

    let replaced = json!({
        "timestamp": "2026-07-07T14:12:01.000Z",
        "type": "event_msg",
        "payload": {
            "type": "turn_aborted",
            "reason": "replaced",
            "turn_id": "turn-1"
        }
    });
    assert!(
        detect_turn_interrupted(&replaced.to_string()).is_some(),
        "any abort reason is a marker while it rests at the tail"
    );

    for live_record in [
        json!({
            "timestamp": "2026-07-07T14:12:02.000Z",
            "type": "event_msg",
            "payload": { "type": "task_started" }
        }),
        json!({
            "timestamp": "2026-07-07T14:12:02.000Z",
            "type": "event_msg",
            "payload": { "type": "user_message", "message": "next prompt" }
        }),
    ] {
        assert!(
            detect_turn_interrupted(&format!("{interrupted}\n{live_record}\n")).is_none(),
            "a later live record means the abort no longer rests at the tail"
        );
    }

    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("rollout-interrupted.jsonl");
    let pricing_cache_path = dir.path().join("pricing.v1.sqlite");
    std::fs::write(&path, format!("{interrupted}\n")).unwrap();
    let refresh =
        refresh_path(&path, None, None, &pricing_cache_path).expect("changed transcript refreshes");
    assert_eq!(
        refresh.context.settle,
        FieldPatch::Set(TurnSettle::new(
            "2026-07-07T14:12:00.000Z".parse().unwrap(),
            TurnSettleOutcome::Interrupted,
        ))
    );
    assert_eq!(refresh.context.turn_error, FieldPatch::Clear);
}

#[test]
fn errored_abort_is_a_failed_turn_death_not_an_interruption() {
    use super::super::transcript::{RestingTurnOutcome, TranscriptScanNeed, scan_transcript_tail};
    let label = "rate limit: guardian denial limit";
    let tail = json!({
        "timestamp": "2026-07-07T14:12:00.000Z",
        "type": "event_msg",
        "payload": {
            "type": "turn_aborted",
            "reason": "interrupted",
            "error": {"message": label, "codex_error_info": "too_many_denials"}
        }
    })
    .to_string();
    let Some(RestingTurnOutcome::Died(error)) =
        scan_transcript_tail(&tail, TranscriptScanNeed::UsageAndOutcome).outcome
    else {
        panic!("an errored abort must be a turn death");
    };
    assert_eq!(error.class, crate::agents::TurnErrorClass::Failed);
    assert_eq!(error.label.as_deref(), Some(label));
    assert!(error.ended_turn);
}

#[test]
fn messageless_task_complete_refreshes_as_unknown_death() {
    for last_agent_message in [serde_json::Value::Null, json!("")] {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("rollout-session.jsonl");
        let pricing_cache_path = dir.path().join("pricing.v1.sqlite");
        std::fs::write(
            &path,
            format!(
                "{}\n",
                json!({
                    "timestamp": "2026-07-03T12:55:00.000Z",
                    "type": "event_msg",
                    "payload": {
                        "type": "task_complete",
                        "last_agent_message": last_agent_message
                    }
                })
            ),
        )
        .unwrap();

        let refresh = refresh_path(&path, None, None, &pricing_cache_path)
            .expect("changed transcript refreshes");
        let error = refresh
            .context
            .turn_error
            .into_set()
            .expect("shape death is stamped");
        assert_eq!(error.class, TurnErrorClass::Unknown);
        assert!(error.ended_turn);
        assert_eq!(error.at, "2026-07-03T12:55:00.000Z".parse().unwrap());
        assert_eq!(
            error.label.as_deref(),
            Some("turn ended with no final message")
        );
        assert_eq!(refresh.context.settle, FieldPatch::Clear);
    }
}

#[test]
fn review_exit_with_output_settles_complete_while_null_output_stays_dead() {
    let completed_at: jiff::Timestamp = "2026-07-03T12:55:00.000Z".parse().unwrap();
    let legacy_complete = [
        json!({"timestamp":"2026-07-03T12:54:00.000Z","type":"event_msg","payload":{"type":"entered_review_mode","target":{"type":"uncommittedChanges"}}}),
        json!({"timestamp":"2026-07-03T12:54:01.000Z","type":"event_msg","payload":{"type":"task_started","turn_id":"turn-start"}}),
        json!({"timestamp":"2026-07-03T12:54:59.000Z","type":"event_msg","payload":{"type":"exited_review_mode","review_output":{"findings":[],"overall_correctness":"patch is correct"}}}),
        json!({"timestamp":"2026-07-03T12:55:00.000Z","type":"event_msg","payload":{"type":"task_complete","turn_id":"turn-complete","last_agent_message":null}}),
    ];
    let paginated_complete = [
        json!({"timestamp":"2026-07-03T12:54:01.000Z","type":"event_msg","payload":{"type":"task_started","turn_id":"turn-start"}}),
        json!({"timestamp":"2026-07-03T12:54:59.000Z","type":"event_msg","payload":{"type":"item_completed","turn_id":"turn-start","item":{"type":"ExitedReviewMode","review_output":{"findings":[],"overall_correctness":"patch is correct"}}}}),
        json!({"timestamp":"2026-07-03T12:55:00.000Z","type":"event_msg","payload":{"type":"task_complete","turn_id":"turn-complete","last_agent_message":null}}),
    ];
    for (label, rows) in [
        ("codex_0139_legacy", legacy_complete.as_slice()),
        ("codex_0180_paginated", paginated_complete.as_slice()),
    ] {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join(format!("{label}.jsonl"));
        let body = rows
            .iter()
            .map(ToString::to_string)
            .collect::<Vec<_>>()
            .join("\n");
        std::fs::write(&path, format!("{body}\n")).unwrap();
        let refresh = refresh_path(&path, None, None, &dir.path().join("prices.sqlite"))
            .expect("changed transcript refreshes");
        assert_eq!(
            refresh.context.settle,
            FieldPatch::Set(TurnSettle::new(completed_at, TurnSettleOutcome::Complete)),
            "{label}"
        );
        assert_eq!(refresh.context.turn_error, FieldPatch::Clear, "{label}");
    }

    let legacy_failed = [
        json!({"timestamp":"2026-07-03T12:54:01.000Z","type":"event_msg","payload":{"type":"task_started","turn_id":"turn-start"}}),
        json!({"timestamp":"2026-07-03T12:54:59.000Z","type":"event_msg","payload":{"type":"exited_review_mode","review_output":null}}),
        json!({"timestamp":"2026-07-03T12:55:00.000Z","type":"event_msg","payload":{"type":"task_complete","turn_id":"turn-complete","last_agent_message":null}}),
    ];
    let paginated_failed = [
        json!({"timestamp":"2026-07-03T12:54:01.000Z","type":"event_msg","payload":{"type":"task_started","turn_id":"turn-start"}}),
        json!({"timestamp":"2026-07-03T12:54:59.000Z","type":"event_msg","payload":{"type":"item_completed","turn_id":"turn-start","item":{"type":"ExitedReviewMode","review_output":null}}}),
        json!({"timestamp":"2026-07-03T12:55:00.000Z","type":"event_msg","payload":{"type":"task_complete","turn_id":"turn-complete","last_agent_message":null}}),
    ];
    for (label, rows) in [
        ("legacy_null_output", legacy_failed.as_slice()),
        ("paginated_null_output", paginated_failed.as_slice()),
    ] {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join(format!("{label}.jsonl"));
        let body = rows
            .iter()
            .map(ToString::to_string)
            .collect::<Vec<_>>()
            .join("\n");
        std::fs::write(&path, format!("{body}\n")).unwrap();
        let refresh = refresh_path(&path, None, None, &dir.path().join("prices.sqlite"))
            .expect("changed transcript refreshes");
        let error = refresh
            .context
            .turn_error
            .into_set()
            .expect("failed review keeps unknown death");
        assert_eq!(error.class, TurnErrorClass::Unknown, "{label}");
        assert_eq!(refresh.context.settle, FieldPatch::Clear, "{label}");
    }
}

#[test]
fn resting_outcome_skips_compaction_blip_and_prefers_real_errors() {
    let compaction_complete = json!({
        "timestamp": "2026-07-03T12:55:00.000Z",
        "type": "event_msg",
        "payload": { "type": "task_complete", "last_agent_message": null }
    });
    let task_started = json!({
        "timestamp": "2026-07-03T12:55:00.100Z",
        "type": "event_msg",
        "payload": { "type": "task_started" }
    });
    let dir = tempfile::tempdir().unwrap();
    let pricing_cache_path = dir.path().join("pricing.v1.sqlite");
    let path = dir.path().join("rollout-compaction.jsonl");
    std::fs::write(&path, format!("{compaction_complete}\n{task_started}\n")).unwrap();
    let refresh =
        refresh_path(&path, None, None, &pricing_cache_path).expect("changed transcript refreshes");
    assert_eq!(refresh.context.turn_error, FieldPatch::Clear);
    assert_eq!(refresh.context.settle, FieldPatch::Clear);

    let path = dir.path().join("rollout-error.jsonl");
    let real_error = json!({
        "timestamp": "2026-07-03T12:56:00.000Z",
        "type": "event_msg",
        "payload": {
            "type": "stream_error",
            "message": "Server is busy. Try again later."
        }
    });
    std::fs::write(&path, format!("{compaction_complete}\n{real_error}\n")).unwrap();
    let refresh =
        refresh_path(&path, None, None, &pricing_cache_path).expect("changed transcript refreshes");
    let error = refresh
        .context
        .turn_error
        .into_set()
        .expect("real error wins");
    assert_eq!(
        error.label.as_deref(),
        Some("Server is busy. Try again later.")
    );
    assert_eq!(error.class, TurnErrorClass::PausedOverloaded);
    assert_eq!(refresh.context.settle, FieldPatch::Clear);
}

#[test]
fn death_warning_from_frame_extracts_keyword_proven_banner_above_prompt() {
    let frame = "\
intro
⚠ Earlier warning

⚠ Selected model is at capacity. Please try a different model.
›
";
    assert_eq!(
        death_warning_from_frame(frame).as_deref(),
        Some("Selected model is at capacity. Please try a different model.")
    );

    let wrapped = "\
│ output │
│ ⚠ Selected model is at capacity. Please │
│ try a different model. │
│ ›  │
";
    assert_eq!(
        death_warning_from_frame(wrapped).as_deref(),
        Some("Selected model is at capacity. Please try a different model.")
    );

    let usage_limit = "\
› $rebase main and push

■ You've hit your usage limit. Visit https://chatgpt.com/codex/settings/usage to purchase more credits or try
again at 6:35 AM.

› Implement {feature}
";
    let expected_usage_limit = "You've hit your usage limit. Visit https://chatgpt.com/codex/settings/usage to purchase more credits or try again at 6:35 AM."
        .chars()
        .take(200)
        .collect::<String>();
    assert_eq!(
        death_warning_from_frame(usage_limit),
        Some(expected_usage_limit)
    );

    assert_eq!(
        death_warning_from_frame("You've hit your usage limit. Try again later.\n› \n").as_deref(),
        Some("You've hit your usage limit. Try again later.")
    );

    assert_eq!(death_warning_from_frame("no warning\n› \n"), None);
    assert_eq!(
        death_warning_from_frame(
            "⚠ Selected model is at capacity. Please try a different model.\n\n⚠ Provider ended turn early\n› \n"
        )
        .as_deref(),
        Some("Provider ended turn early"),
        "the nearest warning banner wins even when its text is unrecognized"
    );
    assert_eq!(
        death_warning_from_frame("› You've hit your usage limit\n› \n"),
        None,
        "prompt echoes are not provider warnings"
    );
    assert_eq!(
        death_warning_from_frame(
            "└ test client::reconnect ... FAILED: connection reset by peer\n› \n"
        ),
        None,
        "ordinary agent output is not a provider warning"
    );
}

#[test]
fn refine_turn_death_from_frame_parks_keyword_proven_and_adopts_banner() {
    let at = "2026-07-03T12:55:00.000Z".parse().unwrap();
    let expected_usage_limit: String = "You've hit your usage limit. Visit https://chatgpt.com/codex/settings/usage to purchase more credits or try again at 6:35 AM."
        .chars()
        .take(200)
        .collect();
    for (frame, class, label) in [
        (
            "⚠ Selected model is at capacity. Please try a different model.\n› \n",
            TurnErrorClass::PausedOverloaded,
            "Selected model is at capacity. Please try a different model.",
        ),
        (
            "› $rebase main and push\n\n■ You've hit your usage limit. Visit https://chatgpt.com/codex/settings/usage to purchase more credits or try\nagain at 6:35 AM.\n\n› Implement {feature}\n",
            TurnErrorClass::PausedRateLimit,
            expected_usage_limit.as_str(),
        ),
        (
            "⚠ Provider ended turn early\n› \n",
            TurnErrorClass::Failed,
            "Provider ended turn early",
        ),
        (
            "fetched https://example.com/a in 512ms\n› \n",
            TurnErrorClass::Unknown,
            "turn ended with no final message",
        ),
    ] {
        let mut err = generic_turn_error(at);
        refine_turn_death_from_frame(&mut err, frame);
        assert_eq!(err.class, class);
        assert_eq!(err.label.as_deref(), Some(label));
    }
}

#[test]
fn refine_turn_death_from_frame_classifies_wrapped_banners_and_skips_bare_ornaments() {
    let at = "2026-07-03T12:55:00.000Z".parse().unwrap();
    for (frame, class, label) in [
        (
            "⚠ You've hit your usage\nlimit. Try again later.\n› \n",
            TurnErrorClass::PausedRateLimit,
            "You've hit your usage limit. Try again later.",
        ),
        (
            "■ You've hit your usage\nlimit. Try again later.\n› \n",
            TurnErrorClass::PausedRateLimit,
            "You've hit your usage limit. Try again later.",
        ),
        (
            "⚠ Selected model is at capacity.\n⚠\n› \n",
            TurnErrorClass::PausedOverloaded,
            "Selected model is at capacity.",
        ),
        (
            "■ Selected model is at capacity.\n■\n› \n",
            TurnErrorClass::PausedOverloaded,
            "Selected model is at capacity.",
        ),
    ] {
        let mut err = generic_turn_error(at);
        refine_turn_death_from_frame(&mut err, frame);
        assert_eq!(err.class, class, "{frame:?}");
        assert_eq!(err.label.as_deref(), Some(label), "{frame:?}");
    }
}

#[test]
fn infer_turn_death_from_spent_window_parks_only_generic_marker() {
    let now: jiff::Timestamp = "2026-07-07T10:17:26.638Z".parse().unwrap();
    let future_reset = now
        .checked_add(jiff::SignedDuration::from_secs(60 * 60))
        .unwrap();
    let past_reset = now
        .checked_sub(jiff::SignedDuration::from_secs(60))
        .unwrap();
    let capacity = |used_percentage, resets_at| {
        crate::agents::ProviderCapacity::from_windows(vec![crate::agents::RateLimitWindow {
            used_percentage,
            resets_at,
            duration_mins: Some(300),
            ..Default::default()
        }])
    };

    let spent = capacity(Some(100), Some(future_reset));
    let mut error = generic_turn_error(now);
    infer_turn_death_from_spent_window(&mut error, Some(&spent), now);
    assert_eq!(error.class, TurnErrorClass::PausedRateLimit);
    assert_eq!(
        error.label.as_deref(),
        Some("usage limit inferred (rate-limit window spent)")
    );

    for cap in [
        capacity(Some(99), Some(future_reset)),
        capacity(Some(100), Some(past_reset)),
        capacity(None, Some(future_reset)),
    ] {
        let mut error = generic_turn_error(now);
        infer_turn_death_from_spent_window(&mut error, Some(&cap), now);
        assert_eq!(error, generic_turn_error(now));
    }

    let original = AgentTurnError {
        class: TurnErrorClass::PausedOverloaded,
        label: Some("Selected model is at capacity.".to_owned()),
        ..generic_turn_error(now)
    };
    let mut proven = original.clone();
    infer_turn_death_from_spent_window(&mut proven, Some(&spent), now);
    assert_eq!(proven, original);
}

#[test]
fn transcript_enrichment_maps_split_to_rich_usage() {
    let split = TranscriptUsage {
        context_window: Some(10_000),
        model: Some("gpt-5".to_owned()),
        effort: None,
        reading: Some(TranscriptReading::Call(
            CallSplit::new(Some(100), Some(100), Some(1_000), Some(80)).unwrap(),
            None,
        )),
    };
    let (tokens, model_id) =
        transcript_enrichment(&split, None, &std::collections::BTreeMap::new());
    let tokens = tokens.expect("tokens are mapped");
    let reading = tokens.reading().expect("reading is mapped");
    let call = reading.call().expect("call split is mapped");
    assert_eq!(tokens.context_window_size, Some(10_000));
    assert_eq!(reading.occupancy_tokens(), Some(1_200));
    assert_eq!(call.fresh_input(), 100);
    assert_eq!(call.cache_read(), 1_000);
    assert_eq!(call.cache_write(), 100);
    assert_eq!(call.output(), 80);
    assert_eq!(call.input_tokens(), 1_200);
    assert_eq!(model_id.as_deref(), Some("gpt-5"));
}

#[test]
fn transcript_enrichment_uses_configured_model_when_tail_lacks_turn_context() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("config.toml");
    std::fs::write(&path, "model = \"gpt-5\"\n").unwrap();
    let (_tokens, model_id) = with_codex_config_path(&path, || {
        transcript_enrichment(&TranscriptUsage::default(), None, &BTreeMap::new())
    });
    assert_eq!(model_id.as_deref(), Some("gpt-5"));
}

#[test]
fn refresh_transcript_context_tracks_fast_toggles_across_resumed_folds() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("rollout-session.jsonl");
    let pricing_cache_path = dir.path().join("pricing.v1.sqlite");
    std::fs::write(
        &path,
        "{\"type\":\"turn_context\",\"payload\":{\"model\":\"gpt-5\"}}\n",
    )
    .unwrap();
    let mut prior = None;
    for tier in [None, Some("priority"), Some("default")] {
        if let Some(tier) = tier {
            writeln!(
                std::fs::OpenOptions::new()
                    .append(true)
                    .open(&path)
                    .unwrap(),
                "{}",
                json!({"type": "event_msg", "payload": {
                    "type": "thread_settings_applied", "thread_settings": {"service_tier": tier}
                }})
            )
            .unwrap();
        }
        let refresh = refresh_path(&path, None, prior.as_ref(), &pricing_cache_path).unwrap();
        assert_eq!(
            refresh.context.fast,
            tier.map_or(FieldPatch::Keep, |tier| FieldPatch::Set(tier == "priority")),
            "tier={tier:?}"
        );
        prior = refresh.spend_fold.into_set();
    }
}

#[test]
fn refresh_transcript_context_stat_gate_skips_unchanged_tail() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("rollout-session.jsonl");
    let pricing_cache_path = dir.path().join("pricing.v1.sqlite");
    std::fs::write(
        &path,
        "{\"type\":\"turn_context\",\"payload\":{\"model\":\"gpt-5\",\"effort\":\"xhigh\"}}\n",
    )
    .unwrap();
    let stat = TranscriptStat::from_path(&path).unwrap();
    assert!(
        refresh_path(&path, Some(&stat), None, &pricing_cache_path).is_none(),
        "unchanged stat skips the tail read and sidecar write"
    );

    std::fs::OpenOptions::new()
        .append(true)
        .open(&path)
        .unwrap()
        .write_all(
            b"{\"type\":\"event_msg\",\"payload\":{\"type\":\"token_count\",\"info\":{\
              \"last_token_usage\":{\"input_tokens\":50,\"total_tokens\":60},\
              \"model_context_window\":100}}}\n",
        )
        .unwrap();
    let refresh = refresh_path(&path, Some(&stat), None, &pricing_cache_path)
        .expect("changed stat refreshes");
    assert_eq!(
        refresh.context.effort.as_set().map(String::as_str),
        Some("xhigh")
    );
    let tokens = refresh
        .context
        .tokens
        .as_value()
        .expect("changed stat refreshes tokens");
    assert_eq!(tokens.context_window_size, Some(100));
    assert_eq!(
        tokens
            .reading()
            .and_then(|reading| reading.occupancy_tokens()),
        Some(50)
    );
    assert_ne!(refresh.transcript_stat, Some(stat));

    let unchanged_stat = TranscriptStat::from_path(&path).unwrap();
    assert!(
        refresh_path(&path, Some(&unchanged_stat), None, &pricing_cache_path).is_none(),
        "unchanged stat remains gated regardless of prior effort"
    );

    let no_context = dir.path().join("rollout-no-context.jsonl");
    std::fs::write(
        &no_context,
        "{\"type\":\"event_msg\",\"payload\":{\"type\":\"token_count\",\"info\":{\
          \"last_token_usage\":{\"input_tokens\":50,\"total_tokens\":60},\
          \"model_context_window\":100}}}\n",
    )
    .unwrap();
    let refresh =
        refresh_path(&no_context, None, None, &pricing_cache_path).expect("missing stat refreshes");
    assert_eq!(refresh.context.effort, FieldPatch::Keep);
}

#[test]
fn refresh_transcript_context_backfills_unchanged_legacy_fold() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("rollout-session.jsonl");
    let pricing_cache_path = dir.path().join("pricing.v1.sqlite");
    std::fs::write(
        &path,
        concat!(
            r#"{"type":"turn_context","payload":{"model":"gpt-5.6-sol"}}"#,
            "\n",
            r#"{"type":"event_msg","timestamp":"2026-01-01T10:00:00.000Z","payload":{"type":"token_count","info":{"last_token_usage":{"input_tokens":100,"cached_input_tokens":40,"output_tokens":10,"total_tokens":110},"total_token_usage":{"input_tokens":100,"cached_input_tokens":40,"output_tokens":10},"model_context_window":272000}}}"#,
            "\n",
        ),
    )
    .unwrap();
    let stat = TranscriptStat::from_path(&path).unwrap();
    let legacy = LocalSpendFold {
        cursor: crate::agents::spending::SpendCursor::new(stat.len),
        total_usd: 1.0,
        ..LocalSpendFold::default()
    };

    let refresh = refresh_path(&path, Some(&stat), Some(&legacy), &pricing_cache_path)
        .expect("unchanged legacy fold bypasses the stat gate for one cold backfill");
    assert_eq!(
        refresh
            .context
            .tokens
            .as_value()
            .and_then(|tokens| tokens.session_usage.as_ref()),
        None,
        "adapter patch leaves session totals to the shared fold derive"
    );
    let ts = jiff::Timestamp::from_second(1_700_000_000).unwrap();
    let mut record = crate::agents::context::record::AgentContextRecord::new(
        "codex",
        "session",
        AgentContext::new("codex", ts),
    );
    record.apply_local_refresh(CodexAdapter.spec(), refresh, ts);
    let usage = record
        .context
        .tokens
        .as_ref()
        .and_then(|tokens| tokens.session_usage.as_ref())
        .expect("backfill derives session usage through apply_local_refresh");

    assert_eq!(usage.input_tokens, Some(60));
    assert_eq!(usage.output_tokens, Some(10));
    assert_eq!(usage.cache_read_input_tokens, Some(40));
    assert_eq!(usage.cache_hit_percent(), Some(40));
    let rebuilt = record.spend_fold.unwrap();
    assert!(
        !live_fold_needs_token_counter_backfill(&rebuilt),
        "the rebuilt fold becomes stat-gateable again"
    );
    assert!(
        refresh_path(&path, Some(&stat), Some(&rebuilt), &pricing_cache_path).is_none(),
        "the unchanged rebuilt fold returns to the cheap stat-gated path"
    );
}

#[test]
fn refresh_transcript_context_prices_model_from_shared_cache() {
    let dir = tempfile::tempdir().unwrap();
    let transcript_path = dir.path().join("rollout-session.jsonl");
    let pricing_cache_path = dir.path().join("pricing.v1.sqlite");
    std::fs::write(
        &transcript_path,
        "{\"type\":\"turn_context\",\"payload\":{\"model\":\"gpt-9.9-nova\"}}\n\
         {\"type\":\"event_msg\",\"timestamp\":\"2026-01-01T10:00:00.000Z\",\"payload\":{\"type\":\"token_count\",\"info\":{\
         \"last_token_usage\":{\"input_tokens\":100,\"cached_input_tokens\":40,\
         \"output_tokens\":10,\"total_tokens\":110},\
         \"total_token_usage\":{\"input_tokens\":100,\"cached_input_tokens\":40,\
         \"output_tokens\":10},\"model_context_window\":1000}}}\n",
    )
    .unwrap();
    crate::agents::pricing::testkit::seed_cache_at(
        &pricing_cache_path,
        r#"{"gpt-9.9-nova":{"input_cost_per_token":0.000001,"output_cost_per_token":0.000002,"cache_read_input_token_cost":0.0000005,"cache_creation_input_token_cost":0.0}}"#,
    );

    let refresh = refresh_path(&transcript_path, None, None, &pricing_cache_path)
        .expect("changed transcript refreshes");
    assert_eq!(
        refresh.context.model_id.as_set().map(String::as_str),
        Some("gpt-9.9-nova")
    );
    assert!(
        refresh
            .context
            .cost
            .into_set()
            .and_then(|cost| cost.total_cost_usd)
            .is_some(),
        "a shared-cache-only model prices the card"
    );
}

const NOVA_PRICING: &str = r#"{"gpt-9.9-nova":{"input_cost_per_token":0.000001,"output_cost_per_token":0.000002,"cache_read_input_token_cost":0.0000005,"cache_creation_input_token_cost":0.0}}"#;
const OTHER_PRICING: &str =
    r#"{"other-model":{"input_cost_per_token":0.000001,"output_cost_per_token":0.000002}}"#;

fn nova_token_line(second: u64, total_input: u64, total_cached: u64, total_output: u64) -> String {
    json!({
        "type": "event_msg",
        "timestamp": format!("2026-01-01T10:00:{second:02}.000Z"),
        "payload": {
            "type": "token_count",
            "info": {
                "last_token_usage": {
                    "input_tokens": 100,
                    "cached_input_tokens": 40,
                    "output_tokens": 10,
                    "total_tokens": 110
                },
                "total_token_usage": {
                    "input_tokens": total_input,
                    "cached_input_tokens": total_cached,
                    "output_tokens": total_output
                },
                "model_context_window": 1000
            }
        }
    })
    .to_string()
}

fn nova_row_cost() -> f64 {
    60.0 * 0.000001 + 40.0 * 0.0000005 + 10.0 * 0.000002
}

#[test]
fn refresh_transcript_context_reprices_unpriced_rows_on_growth() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("rollout-session.jsonl");
    let prices = dir.path().join("pricing.v1.sqlite");
    crate::agents::pricing::testkit::seed_cache_at(&prices, OTHER_PRICING);

    let header = r#"{"type":"turn_context","payload":{"model":"gpt-9.9-nova"}}"#;
    let first_row = nova_token_line(0, 100, 40, 10);
    std::fs::write(&path, format!("{header}\n{first_row}\n")).unwrap();

    let first = refresh_path(&path, None, None, &prices).expect("initial refresh");
    assert_eq!(first.context.cost, FieldPatch::Keep);
    let first_stat = first.transcript_stat.unwrap();
    let first_fold = first.spend_fold.into_set().unwrap();

    crate::agents::pricing::testkit::seed_cache_at(&prices, NOVA_PRICING);
    let second_row = nova_token_line(1, 200, 80, 20);
    std::fs::write(&path, format!("{header}\n{first_row}\n{second_row}\n")).unwrap();

    let second =
        refresh_path(&path, Some(&first_stat), Some(&first_fold), &prices).expect("grown refresh");
    let got = second
        .context
        .cost
        .as_set()
        .and_then(|cost| cost.total_cost_usd);
    let want = 2.0 * nova_row_cost();
    assert!(
        (got.unwrap_or(0.0) - want).abs() < 1e-12,
        "got {got:?}, want {want}"
    );
    let healed_stat = second.transcript_stat.unwrap();
    let healed_fold = second.spend_fold.into_set().unwrap();
    assert!((healed_fold.total_usd - want).abs() < 1e-12);

    crate::agents::pricing::testkit::reset_cached_book();
    let loads = crate::agents::pricing::testkit::book_loads();
    assert!(
        refresh_path(&path, Some(&healed_stat), Some(&healed_fold), &prices).is_none(),
        "healed fold returns to the stat-gated path"
    );
    assert_eq!(
        crate::agents::pricing::testkit::book_loads(),
        loads,
        "healed fold loads no price book on an unchanged rollout"
    );
}

#[test]
fn refresh_transcript_context_heals_unchanged_unpriced_rollout() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("rollout-session.jsonl");
    let prices = dir.path().join("pricing.v1.sqlite");
    crate::agents::pricing::testkit::seed_cache_at(&prices, OTHER_PRICING);

    let header = r#"{"type":"turn_context","payload":{"model":"gpt-9.9-nova"}}"#;
    let row = nova_token_line(0, 100, 40, 10);
    std::fs::write(&path, format!("{header}\n{row}\n")).unwrap();

    let first = refresh_path(&path, None, None, &prices).expect("initial refresh");
    assert_eq!(first.context.cost, FieldPatch::Keep);
    let stat = first.transcript_stat.unwrap();
    let fold = first.spend_fold.into_set().unwrap();

    crate::agents::pricing::testkit::seed_cache_at(&prices, NOVA_PRICING);
    let healed = refresh_path(&path, Some(&stat), Some(&fold), &prices)
        .expect("unchanged unpriced rollout heals on book change");
    let got = healed
        .context
        .cost
        .as_set()
        .and_then(|cost| cost.total_cost_usd);
    let want = nova_row_cost();
    assert!(
        (got.unwrap_or(0.0) - want).abs() < 1e-12,
        "got {got:?}, want {want}"
    );
    let healed_fold = healed.spend_fold.into_set().unwrap();
    crate::agents::pricing::testkit::reset_cached_book();
    let loads = crate::agents::pricing::testkit::book_loads();
    assert!(refresh_path(&path, Some(&stat), Some(&healed_fold), &prices).is_none());
    assert_eq!(crate::agents::pricing::testkit::book_loads(), loads);

    let fallback_prices = dir.path().join("fallback.v1.sqlite");
    crate::agents::pricing::testkit::reset_cached_book();
    let initial = refresh_path(&path, None, None, &fallback_prices).expect("initial fallback");
    assert_eq!(initial.context.cost, FieldPatch::Keep);
    let initial_stat = initial.transcript_stat.unwrap();
    let initial_fold = initial.spend_fold.into_set().unwrap();
    assert!(
        refresh_path(
            &path,
            Some(&initial_stat),
            Some(&initial_fold),
            &fallback_prices
        )
        .is_none(),
        "unchanged fallback snapshot writes nothing"
    );
    crate::agents::pricing::testkit::seed_cache_at(&fallback_prices, NOVA_PRICING);
    let healed = refresh_path(
        &path,
        Some(&initial_stat),
        Some(&initial_fold),
        &fallback_prices,
    )
    .expect("first seeded table heals a snapshot-fallback unpriced fold");
    let got = healed
        .context
        .cost
        .as_set()
        .and_then(|cost| cost.total_cost_usd);
    assert!(
        (got.unwrap_or(0.0) - want).abs() < 1e-12,
        "got {got:?}, want {want}"
    );
}

#[test]
fn refresh_transcript_context_skips_unchanged_unpriced_rollout_under_unchanged_book() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("rollout-session.jsonl");
    let prices = dir.path().join("pricing.v1.sqlite");
    crate::agents::pricing::testkit::seed_cache_at(&prices, OTHER_PRICING);

    let header = r#"{"type":"turn_context","payload":{"model":"gpt-9.9-nova"}}"#;
    let row = nova_token_line(0, 100, 40, 10);
    std::fs::write(&path, format!("{header}\n{row}\n{}", permission_exec())).unwrap();

    let t1 = jiff::Timestamp::from_second(1_700_000_000).unwrap();
    let t2 = jiff::Timestamp::from_second(1_700_000_060).unwrap();
    let t3 = jiff::Timestamp::from_second(1_700_000_120).unwrap();
    let mut record = crate::agents::context::record::AgentContextRecord::new(
        "codex",
        "sess-1",
        AgentContext::new("codex", t1),
    );
    let tick_at = |record: &mut crate::agents::context::record::AgentContextRecord,
                   at: jiff::Timestamp| {
        let refresh = refresh_path(
            &path,
            record.transcript_stat.as_ref(),
            record.spend_fold.as_ref(),
            &prices,
        );
        if let Some(refresh) = &refresh {
            record.apply_local_refresh(CodexAdapter.spec(), refresh.clone(), at);
        }
        refresh
    };
    let first = tick_at(&mut record, t1).expect("initial refresh");
    assert_eq!(first.context.cost, FieldPatch::Keep);

    for step in 1..=2 {
        let at = jiff::Timestamp::from_second(t1.as_second() + step * 10).unwrap();
        let refresh = tick_at(&mut record, at);
        assert_eq!(
            record.context.observed_at, t1,
            "tick {step} under unchanged book must not advance observed_at"
        );
        assert!(refresh.is_none());
    }

    crate::agents::pricing::testkit::seed_cache_at(&prices, OTHER_PRICING);
    let replayed = tick_at(&mut record, t2).expect("new book fingerprint replays once");
    assert_eq!(replayed.context.cost, FieldPatch::Keep);
    assert_eq!(record.context.observed_at, t2);

    for step in 1..=2 {
        let at = jiff::Timestamp::from_second(t2.as_second() + step * 10).unwrap();
        let refresh = tick_at(&mut record, at);
        assert_eq!(
            record.context.observed_at, t2,
            "tick {step} under rebuilt book without model must not advance observed_at"
        );
        assert!(refresh.is_none());
    }

    let since: jiff::Timestamp = PERMISSION_ASK.parse().unwrap();
    let login_env = BTreeMap::new();
    let with_permission_at = |record: &mut crate::agents::context::record::AgentContextRecord,
                              at: jiff::Timestamp| {
        let refresh = refresh_transcript_context(&crate::agents::LocalContextRefreshCtx {
            login_env: &login_env,
            agent_id: "sess-1",
            model_hint: None,
            prior_session_name: None,
            prior_model_display_name: None,
            current_transcript_path: None,
            prior_transcript_path: record.transcript_path.as_deref(),
            prior_transcript_stat: record.transcript_stat.as_ref(),
            prior_model_context_limits_key: None,
            prior_spend_fold: record.spend_fold.as_ref(),
            open_permission_since: Some(since),
            prior_permission_settle: record.context.permission_settle,
            shared_pricing_cache_path: &prices,
        });
        if let Some(refresh) = &refresh {
            record.apply_local_refresh(CodexAdapter.spec(), refresh.clone(), at);
        }
        refresh
    };
    let perm_tick = jiff::Timestamp::from_second(t2.as_second() + 30).unwrap();
    let unchanged_perm = with_permission_at(&mut record, perm_tick);
    assert_eq!(
        record.context.observed_at, t2,
        "unchanged book and unsettled permission must not advance observed_at"
    );
    assert!(unchanged_perm.is_none());

    crate::agents::pricing::testkit::seed_cache_at(&prices, NOVA_PRICING);
    let healed = with_permission_at(&mut record, t3)
        .expect("changed book heals unpriced fold even while permission stays unsettled");
    assert_eq!(record.context.observed_at, t3);
    assert_eq!(healed.context.permission_settle, FieldPatch::Keep);
    assert_eq!(healed.context.turn_error, FieldPatch::Keep);
    assert_eq!(healed.context.settle, FieldPatch::Keep);
    assert_eq!(healed.context.tokens, crate::agents::LocalTokenPatch::Keep);
    let got = healed
        .context
        .cost
        .as_set()
        .and_then(|cost| cost.total_cost_usd);
    assert!(
        (got.unwrap_or(0.0) - nova_row_cost()).abs() < 1e-12,
        "got {got:?}, want {}",
        nova_row_cost()
    );
}

#[test]
fn refresh_transcript_context_book_only_reprice_keeps_tail_derived_fields() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("rollout-session.jsonl");
    let prices = dir.path().join("pricing.v1.sqlite");
    crate::agents::pricing::testkit::seed_cache_at(&prices, OTHER_PRICING);

    let header = r#"{"type":"turn_context","payload":{"model":"gpt-9.9-nova","effort":"high"}}"#;
    let row = nova_token_line(0, 100, 40, 10);
    let dead_turn = json!({
        "timestamp": "2026-07-03T12:55:00.000Z",
        "type": "event_msg",
        "payload": {
            "type": "task_complete",
            "last_agent_message": null
        }
    });
    std::fs::write(&path, format!("{header}\n{row}\n{dead_turn}\n")).unwrap();

    let t1 = jiff::Timestamp::from_second(1_700_000_000).unwrap();
    let t2 = jiff::Timestamp::from_second(1_700_000_060).unwrap();
    let first = refresh_path(&path, None, None, &prices).expect("initial refresh");
    assert_eq!(first.context.cost, FieldPatch::Keep);
    let initial_error = first
        .context
        .turn_error
        .as_set()
        .expect("messageless task_complete stamps unknown turn error");
    assert_eq!(initial_error.class, TurnErrorClass::Unknown);
    let stat = first.transcript_stat.unwrap();

    let mut record = crate::agents::context::record::AgentContextRecord::new(
        "codex",
        "sess-1",
        AgentContext::new("codex", t1),
    );
    record.apply_local_refresh(CodexAdapter.spec(), first, t1);

    let refined_at: jiff::Timestamp = "2026-07-03T12:55:00.000Z".parse().unwrap();
    let mut refined = AgentTurnError::classified(
        refined_at,
        Some("rate limit reached".to_owned()),
        Some(TurnErrorClass::PausedRateLimit),
    );
    refined.ended_turn = true;
    record.context.turn_error = Some(refined.clone());
    let marked_fold = record.spend_fold.clone().unwrap();

    crate::agents::pricing::testkit::seed_cache_at(&prices, NOVA_PRICING);
    let healed = refresh_path(
        &path,
        record.transcript_stat.as_ref(),
        record.spend_fold.as_ref(),
        &prices,
    )
    .expect("unchanged unpriced rollout heals on book change");
    let got = healed
        .context
        .cost
        .as_set()
        .and_then(|cost| cost.total_cost_usd);
    let want = nova_row_cost();
    assert!(
        (got.unwrap_or(0.0) - want).abs() < 1e-12,
        "got {got:?}, want {want}"
    );
    assert_eq!(healed.context.turn_error, FieldPatch::Keep);
    assert_eq!(healed.context.settle, FieldPatch::Keep);
    assert_eq!(healed.context.model_id, FieldPatch::Keep);
    assert_eq!(healed.context.effort, FieldPatch::Keep);
    assert_eq!(healed.context.fast, FieldPatch::Keep);
    assert_eq!(healed.context.tokens, crate::agents::LocalTokenPatch::Keep);
    assert_eq!(healed.context.permission_settle, FieldPatch::Keep);
    assert_eq!(healed.transcript_stat, Some(stat));

    record.apply_local_refresh(CodexAdapter.spec(), healed, t2);
    assert_eq!(record.context.turn_error.as_ref(), Some(&refined));
    assert!(
        (record
            .context
            .cost
            .as_ref()
            .and_then(|cost| cost.total_cost_usd)
            .unwrap_or(0.0)
            - want)
            .abs()
            < 1e-12
    );

    std::fs::remove_file(&path).unwrap();
    std::fs::create_dir(&path).unwrap();
    let dir_stat = crate::agents::TranscriptStat::from_path(&path).unwrap();
    assert_eq!(
        refresh_path(&path, Some(&dir_stat), Some(&marked_fold), &prices),
        None,
        "spend read error on book-only reprice returns None"
    );
}

#[test]
fn refresh_transcript_context_publishes_plan_burn_matching_history() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("rollout-plan.jsonl");
    let pricing_cache_path = dir.path().join("pricing.v1.sqlite");
    let lines = [
        json!({"type":"turn_context", "payload":{"model":"gpt-5.6-sol"}}),
        json!({"type":"event_msg", "payload":{"type":"thread_settings_applied",
            "thread_settings":{"service_tier":"priority"}}}),
        json!({"type":"event_msg", "timestamp":"2026-01-01T10:00:00Z", "payload":{
            "type":"token_count", "rate_limits":{"plan_type":"pro"}, "info":{
                "last_token_usage":{"input_tokens":1_000, "cached_input_tokens":200,
                    "cache_write_input_tokens":100, "output_tokens":100}
            }
        }}),
    ];
    std::fs::write(&path, lines.map(|line| line.to_string()).join("\n") + "\n").unwrap();
    PriceBook::write_fixture_cache(&pricing_cache_path);
    let refresh = refresh_path(&path, None, None, &pricing_cache_path).unwrap();
    let actual = refresh
        .context
        .cost
        .as_set()
        .unwrap()
        .total_cost_usd
        .unwrap();
    let history = crate::agents::adapters::codex::spend::parse_codex_spend(
        &path,
        None,
        &PriceBook::fixture(),
    );
    assert!(
        (actual - 0.0180625).abs() < 1e-12,
        "published cost: {actual}"
    );
    assert_eq!(
        actual,
        history
            .entries
            .iter()
            .map(|entry| entry.cost_usd)
            .sum::<f64>()
    );
    assert_eq!(refresh.spend_fold.into_set().unwrap().total_usd, actual);
}

#[test]
fn refresh_prices_each_request_before_cumulative_input_crosses_long_tier() {
    let dir = tempfile::tempdir().unwrap();
    let transcript_path = dir.path().join("rollout-session.jsonl");
    let pricing_cache_path = dir.path().join("pricing.v1.sqlite");
    std::fs::write(
        &transcript_path,
        concat!(
            r#"{"type":"turn_context","payload":{"model":"gpt-5.6-sol"}}"#,
            "\n",
            r#"{"type":"event_msg","timestamp":"2026-01-01T10:00:00.000Z","payload":{"type":"token_count","info":{"last_token_usage":{"input_tokens":200000,"cached_input_tokens":150000,"output_tokens":1000,"total_tokens":201000},"total_token_usage":{"input_tokens":200000,"cached_input_tokens":150000,"output_tokens":1000},"model_context_window":272000}}}"#,
            "\n",
            r#"{"type":"event_msg","timestamp":"2026-01-01T10:00:01.000Z","payload":{"type":"token_count","info":{"last_token_usage":{"input_tokens":200000,"cached_input_tokens":150000,"output_tokens":1000,"total_tokens":201000},"total_token_usage":{"input_tokens":400000,"cached_input_tokens":300000,"output_tokens":2000},"model_context_window":272000}}}"#,
            "\n",
        ),
    )
    .unwrap();
    PriceBook::write_fixture_cache(&pricing_cache_path);

    let refresh = refresh_path(&transcript_path, None, None, &pricing_cache_path)
        .expect("changed transcript refreshes");
    let actual = refresh
        .context
        .cost
        .as_set()
        .unwrap()
        .total_cost_usd
        .unwrap();
    let price = PriceBook::fixture().price("gpt-5.6-sol").unwrap();
    let per_request = price.cost_of(TokenSplit::new(50_000, 1_000).cached(0, 150_000));
    let old_cumulative = price.cost_of(TokenSplit::new(100_000, 2_000).cached(0, 300_000));

    assert!((actual - per_request * 2.0).abs() < 1e-12);
    assert!(actual < old_cumulative);
    assert_eq!(refresh.spend_fold.into_set().unwrap().total_usd, actual);
}

#[test]
fn find_session_transcript_walks_codex_date_hierarchy() {
    let dir = tempfile::tempdir().unwrap();
    let day_dir = dir.path().join("2026").join("05").join("26");
    std::fs::create_dir_all(&day_dir).unwrap();
    let expected = day_dir.join("rollout-2026-05-26T21-57-38-sess-abc.jsonl");
    std::fs::write(&expected, "{}\n").unwrap();
    std::fs::write(day_dir.join("rollout-other-sess.jsonl"), "{}\n").unwrap();

    let found = find_session_transcript_under(dir.path(), "sess-abc").unwrap();
    assert_eq!(found, expected);
    assert!(find_session_transcript_under(dir.path(), "sess-missing").is_none());
}

#[test]
fn find_session_transcript_prefers_newest_reverted_rollout() {
    let dir = tempfile::tempdir().unwrap();
    let day_dir = dir.path().join("2026").join("05").join("26");
    std::fs::create_dir_all(&day_dir).unwrap();
    let base = day_dir.join("rollout-2026-05-26T21-57-38-sess-abc.jsonl");
    let older_revert = day_dir
        .join("rollout-2026-05-26T21-58-00-sess-abc_019d0000-0000-7000-8000-000000000001.jsonl");
    let newest_revert = day_dir
        .join("rollout-2026-05-26T21-58-00-sess-abc_019d0000-0000-7000-8000-000000000002.jsonl");
    for path in [&base, &older_revert, &newest_revert] {
        std::fs::write(path, "{}\n").unwrap();
    }
    std::fs::write(
        day_dir.join("rollout-2026-05-26T21-59-00-sess-abc-extra.jsonl"),
        "{}\n",
    )
    .unwrap();

    assert_eq!(
        find_session_transcript_under(dir.path(), "sess-abc").as_deref(),
        Some(newest_revert.as_path())
    );
}

#[test]
fn find_session_transcript_falls_back_to_flat_archive() {
    let dir = tempfile::tempdir().unwrap();
    let sessions = dir.path().join("sessions");
    let archived = dir.path().join("archived_sessions");
    std::fs::create_dir_all(&sessions).unwrap();
    std::fs::create_dir_all(&archived).unwrap();
    let expected = archived.join("rollout-2026-05-26T21-57-38-sess-archived.jsonl");
    std::fs::write(&expected, "{}\n").unwrap();

    let found = with_codex_sessions_root(&sessions, || {
        find_session_transcript("sess-archived", &std::collections::BTreeMap::new())
    });

    assert_eq!(found.as_deref(), Some(expected.as_path()));
}

#[test]
fn session_origin_reads_only_rollout_head_lineage() {
    let dir = tempfile::tempdir().unwrap();
    let day_dir = dir.path().join("2026").join("06").join("26");
    std::fs::create_dir_all(&day_dir).unwrap();
    let write_rollout = |session_id: &str, head: &str| {
        std::fs::write(
            day_dir.join(format!("rollout-2026-06-26T00-00-00-{session_id}.jsonl")),
            format!("{head}\n{{\"type\":\"turn_context\",\"payload\":{{\"model\":\"gpt-5\"}}}}\n"),
        )
        .unwrap();
    };

    write_rollout(
        "fresh",
        r#"{"type":"session_meta","payload":{"id":"fresh"}}"#,
    );
    write_rollout(
        "fork",
        r#"{"type":"session_meta","payload":{"id":"fork","forked_from_id":"fresh"}}"#,
    );
    write_rollout("not-meta", r#"{"type":"turn_context","payload":{}}"#);

    with_codex_sessions_root(dir.path(), || {
        let env = BTreeMap::new();
        assert_eq!(
            session_lineage(None, "fresh", &env),
            Some((SessionOrigin::Fresh, None))
        );
        assert_eq!(
            session_lineage(None, "fork", &env),
            Some((SessionOrigin::Forked, Some("fresh".into())))
        );
        assert_eq!(session_lineage(None, "not-meta", &env), None);
        assert_eq!(session_lineage(None, "missing", &env), None);

        let direct = dir
            .path()
            .join("2026/06/26/rollout-2026-06-26T00-00-00-fork.jsonl");
        assert_eq!(session_lineage(Some(&direct), "missing", &env), None);
        assert_eq!(
            session_lineage(Some(&direct), "fork", &env),
            Some((SessionOrigin::Forked, Some("fresh".into())))
        );
        assert_eq!(
            session_lineage(Some(&direct), "fresh", &env),
            Some((SessionOrigin::Fresh, None))
        );
    });
}

#[test]
fn rollout_header_normalizes_v2_and_structured_child_metadata() {
    let dir = tempfile::tempdir().unwrap();
    let v2 = dir.path().join("v2.jsonl");
    std::fs::write(
        &v2,
        r#"{"timestamp":"2026-06-26T00:00:00Z","type":"session_meta","payload":{"id":"child-v2","cwd":"/workspace/project","thread_source":"subagent","parent_thread_id":"root","agent_nickname":"Atlas","agent_path":"//root//research/explore_hooks/","agent_role":"explorer","multi_agent_version":"v2"}}"#,
    )
    .unwrap();
    let header = read_rollout_header(&v2).unwrap();
    assert!(header.is_non_root);
    assert_eq!(header.session_id.as_deref(), Some("child-v2"));
    assert_eq!(header.agent_nickname.as_deref(), Some("Atlas"));
    assert_eq!(header.agent_path.as_deref(), Some("research/explore_hooks"));
    assert_eq!(header.agent_role.as_deref(), Some("explorer"));

    let structured = dir.path().join("structured.jsonl");
    std::fs::write(
        &structured,
        r#"{"timestamp":1735689600000,"type":"session_meta","payload":{"id":"child-v1","source":{"subagent":{"thread_spawn":{"parent_thread_id":"nested-parent","depth":2,"agent_path":"/root/research/worker","agent_nickname":"Scout","agent_role":"default"}}}}}"#,
    )
    .unwrap();
    let header = read_rollout_header(&structured).unwrap();
    assert!(header.is_non_root);
    assert_eq!(header.agent_path.as_deref(), Some("research/worker"));
    assert_eq!(header.agent_nickname.as_deref(), Some("Scout"));
    assert_eq!(header.agent_role.as_deref(), Some("default"));

    let root_only = dir.path().join("root-only.jsonl");
    std::fs::write(
        &root_only,
        r#"{"type":"session_meta","payload":{"id":"root-only","thread_source":"subagent","agent_path":"/root//"}}"#,
    )
    .unwrap();
    assert_eq!(read_rollout_header(&root_only).unwrap().agent_path, None);
}

fn rollout_header_with_extra(extra: serde_json::Value) -> CodexRolloutHeader {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("rollout.jsonl");
    let mut payload = json!({
        "id": "session",
        "cwd": "/workspace/project",
        "thread_source": "user",
    });
    payload
        .as_object_mut()
        .unwrap()
        .extend(extra.as_object().unwrap().clone());
    std::fs::write(
        &path,
        json!({ "type": "session_meta", "payload": payload }).to_string(),
    )
    .unwrap();
    let header = read_rollout_header(&path).expect("session_meta still decodes");
    assert_eq!(header.session_id.as_deref(), Some("session"));
    assert_eq!(header.cwd.as_deref(), Some(Path::new("/workspace/project")));
    header
}

#[test]
fn rollout_header_excludes_review_source_without_other_child_signals() {
    let header = rollout_header_with_extra(json!({ "source": { "subagent": "review" } }));
    assert!(header.is_non_root);
}

#[test]
fn rollout_header_excludes_guardian_source_without_other_child_signals() {
    let header = rollout_header_with_extra(json!({
        "source": { "subagent": { "other": "guardian" } },
        "thread_source": "guardian_review",
    }));
    assert!(header.is_non_root);
}

#[test]
fn rollout_header_excludes_internal_source_without_other_child_signals() {
    let header = rollout_header_with_extra(json!({
        "source": { "internal": "memory_consolidation" },
    }));
    assert!(header.is_non_root);
}

#[test]
fn rollout_header_excludes_parent_link_with_unrecognized_source() {
    let header = rollout_header_with_extra(json!({
        "source": { "future": { "x": 1 } },
        "parent_thread_id": "parent",
    }));
    assert!(header.is_non_root);
}

#[test]
fn rollout_header_excludes_the_observed_guardian_thread() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("guardian.jsonl");
    std::fs::write(
        &path,
        r#"{"timestamp":"2026-10-23T07:34:12.905Z","type":"session_meta","payload":{"id":"01a167ae-849a-78b1-817c-64c998a0e63b","session_id":"01a1649e-674c-7ba2-8376-d21b94e75b54","parent_thread_id":"01a1649e-674c-7ba2-8376-d21b94e75b54","source":{"subagent":{"other":"guardian"}},"thread_source":"guardian_review","cli_version":"0.164.0"}}"#,
    )
    .unwrap();

    let header = read_rollout_header(&path).unwrap();
    assert!(header.is_non_root);
    assert_eq!(
        header.session_id.as_deref(),
        Some("01a167ae-849a-78b1-817c-64c998a0e63b")
    );
}

#[test]
fn rollout_spending_helper_decision_matches_only_the_excluded_source_labels() {
    for (source, excluded) in [
        (json!({"subagent":"review"}), true),
        (json!({"subagent":"memory_consolidation"}), true),
        (json!({"subagent":{"other":"guardian"}}), true),
        (json!({"subagent":{"other":"memory_consolidation"}}), true),
        (json!({"internal":"guardian"}), true),
        (json!({"internal":"memory_consolidation"}), true),
        (json!("cli"), false),
        (json!("vscode"), false),
        (json!("exec"), false),
        (json!("mcp"), false),
        (json!("unknown"), false),
        (json!({"custom":"future"}), false),
        (json!(null), false),
        (
            json!({"subagent":{"thread_spawn":{"parent_thread_id":"parent"}}}),
            false,
        ),
        (json!({"subagent":"compact"}), false),
        (json!({"subagent":{"other":"future"}}), false),
        (json!({"internal":"future"}), false),
    ] {
        let line = json!({"type":"session_meta","payload":{"source":source}}).to_string();
        let record = super::super::rollout::decode_line(line.as_bytes()).unwrap();
        let super::super::rollout::RolloutKind::SessionMeta(payload) = record.kind else {
            panic!("session_meta must decode");
        };
        assert_eq!(payload.is_spending_helper(), excluded, "{source}");
    }
}

#[test]
fn rollout_header_non_root_source_keys_accept_any_value() {
    for key in ["subagent", "internal"] {
        for value in [
            json!(null),
            json!(false),
            json!(42),
            json!(1.5),
            json!("future"),
            json!([1, "future"]),
            json!({ "thread_spawn": { "depth": "future" } }),
        ] {
            let header = rollout_header_with_extra(json!({ "source": { (key): value } }));
            assert!(header.is_non_root, "{key}: {value}");
        }
    }
}

#[test]
fn rollout_header_keeps_roots_and_user_forks_with_any_source_shape() {
    for extra in [
        json!({}),
        json!({ "source": "cli" }),
        json!({ "source": { "custom": "s" } }),
        json!({ "forked_from_id": "parent" }),
        json!({ "source": { "future": { "x": 1 } } }),
        json!({ "source": null }),
        json!({ "source": false }),
        json!({ "source": 42 }),
        json!({ "source": 1.5 }),
        json!({ "source": [1, "future"] }),
        json!({ "parent_thread_id": "  " }),
        json!({ "thread_source": "guardian_review" }),
    ] {
        let header = rollout_header_with_extra(extra.clone());
        assert!(!header.is_non_root, "{extra}");
    }
}

#[test]
fn rollout_header_keeps_the_normalized_subagent_label_as_a_non_root_signal() {
    let header = rollout_header_with_extra(json!({ "thread_source": "  SuBaGeNt  " }));
    assert!(header.is_non_root);
}

#[test]
fn a_failed_read_is_reread_on_the_next_tick() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("rollout-retry.jsonl");
    let prices = dir.path().join("pricing.v1.sqlite");
    crate::agents::pricing::testkit::seed_cache_at(
        &prices,
        r#"{"gpt-5":{"input_cost_per_token":0.000001,"output_cost_per_token":0.000002,"cache_read_input_token_cost":0.0000005,"cache_creation_input_token_cost":0.0}}"#,
    );

    std::fs::create_dir(&path).unwrap();
    let failed = refresh_path(&path, None, None, &prices).unwrap();
    assert!(failed.transcript_stat.is_none());
    assert!(failed.context.turn_error.is_keep());
    assert!(failed.context.settle.is_keep());
    assert!(failed.spend_fold.is_keep());
    assert!(failed.context.cost.is_keep());
    assert!(failed.context.fast.is_keep());

    std::fs::remove_dir(&path).unwrap();
    std::fs::write(
        &path,
        concat!(
            r#"{"timestamp":"2026-06-01T10:00:00Z","type":"turn_context","payload":{"model":"gpt-5"}}"#,
            "\n",
            r#"{"timestamp":"2026-06-01T10:00:01Z","type":"event_msg","payload":{"type":"token_count","info":{"last_token_usage":{"input_tokens":1000,"cached_input_tokens":0,"output_tokens":100,"total_tokens":1100},"model_context_window":200000}}}"#,
            "\n",
            r#"{"timestamp":"2026-06-01T10:00:02Z","type":"event_msg","payload":{"type":"task_complete","turn_id":"t1","last_agent_message":"done"}}"#,
            "\n",
        ),
    )
    .unwrap();
    let reread = refresh_path(&path, failed.transcript_stat.as_ref(), None, &prices).unwrap();
    assert!(reread.transcript_stat.is_some());
    assert!(reread.spend_fold.as_set().unwrap().total_usd > 0.0);
    assert!(reread.context.cost.as_set().is_some());
    assert!(reread.context.settle.as_set().is_some());
    assert!(matches!(
        reread.context.tokens,
        crate::agents::LocalTokenPatch::PreserveEstablished(Some(_))
    ));
}

#[test]
fn path_switch_to_unreadable_rollout_resets_prior_spend_fold() {
    let dir = tempfile::tempdir().unwrap();
    let prices = dir.path().join("pricing.v1.sqlite");
    crate::agents::pricing::testkit::seed_cache_at(
        &prices,
        r#"{"gpt-5":{"input_cost_per_token":0.000001,"output_cost_per_token":0.000002,"cache_read_input_token_cost":0.0000005,"cache_creation_input_token_cost":0.0}}"#,
    );
    let env = BTreeMap::from([(
        "CODEX_HOME".to_owned(),
        dir.path().to_string_lossy().into_owned(),
    )]);
    let day_a = dir.path().join("sessions/2026/06/01");
    let day_b = dir.path().join("sessions/2026/06/02");
    std::fs::create_dir_all(&day_a).unwrap();
    std::fs::create_dir_all(&day_b).unwrap();
    let path_a = day_a.join("rollout-2026-06-01T10-00-00-sess-switch.jsonl");
    let path_b = day_b.join("rollout-2026-06-02T10-00-00-sess-switch.jsonl");
    let rollout_body = |input: u64, output: u64| {
        format!(
            "{}\n{}\n",
            r#"{"timestamp":"2026-06-01T10:00:00Z","type":"turn_context","payload":{"model":"gpt-5"}}"#,
            format_args!(
                r#"{{"timestamp":"2026-06-01T10:00:01Z","type":"event_msg","payload":{{"type":"token_count","info":{{"last_token_usage":{{"input_tokens":{input},"cached_input_tokens":0,"output_tokens":{output},"total_tokens":{}}},"model_context_window":200000}}}}}}"#,
                input + output
            )
        )
    };
    std::fs::write(&path_a, rollout_body(10_000, 1_000)).unwrap();

    let ts = jiff::Timestamp::from_second(1_700_000_000).unwrap();
    let mut record = crate::agents::context::record::AgentContextRecord::new(
        "codex",
        "sess-switch",
        AgentContext::new("codex", ts),
    );
    let refresh = |current: Option<&Path>,
                   record: &crate::agents::context::record::AgentContextRecord| {
        CodexAdapter.local_context_refresh(
            crate::agents::RefreshTrigger::Tick,
            &crate::agents::LocalContextRefreshCtx {
                login_env: &env,
                agent_id: "sess-switch",
                model_hint: None,
                prior_session_name: record.context.session_name.as_deref(),
                prior_model_display_name: record.context.model_display_name.as_deref(),
                current_transcript_path: current.and_then(Path::to_str),
                prior_transcript_path: record.transcript_path.as_deref(),
                prior_transcript_stat: record.transcript_stat.as_ref(),
                prior_model_context_limits_key: record.model_context_limits_key.as_ref(),
                prior_spend_fold: record.spend_fold.as_ref(),
                open_permission_since: None,
                prior_permission_settle: None,
                shared_pricing_cache_path: &prices,
            },
        )
    };

    let expected_totals = crate::agents::AgentSessionUsage {
        input_tokens: Some(10_000),
        output_tokens: Some(1_000),
        cache_creation_input_tokens: Some(0),
        cache_read_input_tokens: Some(0),
        thinking_tokens: None,
    };
    let record_totals = |record: &crate::agents::context::record::AgentContextRecord| {
        record
            .context
            .tokens
            .as_ref()
            .and_then(|tokens| tokens.session_usage.clone())
    };

    let refresh_a = refresh(None, &record).unwrap();
    record.apply_local_refresh(CodexAdapter.spec(), refresh_a, ts);
    assert_eq!(record.transcript_path.as_deref(), path_a.to_str());
    let fold_a = record.spend_fold.as_ref().unwrap();
    assert!(fold_a.cursor.offset > 0);
    assert!((fold_a.total_usd - 0.012).abs() < 1e-9);
    assert_eq!(record_totals(&record), Some(expected_totals.clone()));

    std::fs::remove_file(&path_a).unwrap();
    std::fs::create_dir(&path_b).unwrap();

    let refresh_b_err = refresh(Some(&path_b), &record).unwrap();
    record.apply_local_refresh(CodexAdapter.spec(), refresh_b_err, ts);
    assert_eq!(record.transcript_path.as_deref(), path_b.to_str());
    assert!(record.transcript_stat.is_none());
    let reset = record.spend_fold.as_ref().unwrap();
    assert_eq!(reset.cursor.offset, 0);
    assert_eq!(reset.total_usd, 0.0);
    assert_eq!(
        record_totals(&record),
        Some(expected_totals.clone()),
        "fold reset keeps prior cumulative session totals"
    );

    std::fs::remove_dir(&path_b).unwrap();
    std::fs::write(&path_b, rollout_body(1_000, 500)).unwrap();
    let refresh_b_ok = refresh(None, &record).unwrap();
    record.apply_local_refresh(CodexAdapter.spec(), refresh_b_ok, ts);
    assert!(record.transcript_stat.is_some());
    let fold_b = record.spend_fold.as_ref().unwrap();
    assert!(fold_b.cursor.offset > 0);
    assert_eq!((fold_b.input, fold_b.output), (1_000, 500));
    assert!(
        (fold_b.total_usd - 0.002).abs() < 1e-9,
        "expected only B's cost ($0.002), got {}",
        fold_b.total_usd
    );
    assert_eq!(
        record_totals(&record),
        Some(expected_totals),
        "smaller replacement fold never lowers session totals"
    );
}

#[test]
fn codex_readings_exclude_output_guard_compaction_and_distinguish_post_compaction_estimate() {
    use crate::agents::context::reading::{CallSplit, ContextReading, Occupancy};
    use crate::agents::context::record::AgentContextRecord;
    use crate::agents::testkit::hook_observation;

    let dir = tempfile::tempdir().unwrap();
    let pricing_cache = dir.path().join("pricing.v1.sqlite");
    let rollout = dir.path().join("rollout-compaction.jsonl");
    let t1: Timestamp = "2026-07-13T10:00:01Z".parse().unwrap();
    let t2: Timestamp = "2026-07-13T10:00:05Z".parse().unwrap();
    let t3: Timestamp = "2026-07-13T10:00:09Z".parse().unwrap();
    let t4: Timestamp = "2026-07-13T10:00:15Z".parse().unwrap();

    let pre_compaction = concat!(
        r#"{"timestamp":"2026-07-13T10:00:00Z","type":"session_meta","payload":{"id":"sess-cmp"}}"#,
        "\n",
        r#"{"timestamp":"2026-07-13T10:00:00Z","type":"turn_context","payload":{"model":"gpt-5.5"}}"#,
        "\n",
        r#"{"timestamp":"2026-07-13T10:00:01Z","type":"event_msg","payload":{"type":"token_count","info":{"last_token_usage":{"input_tokens":1200,"cached_input_tokens":1000,"cache_write_input_tokens":100,"output_tokens":80,"total_tokens":1280},"model_context_window":258400}}}"#,
        "\n",
    );
    std::fs::write(&rollout, pre_compaction).unwrap();

    let mut record = AgentContextRecord::new(
        "codex",
        "sess-cmp",
        crate::agents::AgentContext::new("codex", t1),
    );
    let refresh_from_record = |record: &AgentContextRecord| {
        let rollout_text = rollout.to_string_lossy().into_owned();
        refresh_transcript_context(&LocalContextRefreshCtx {
            open_permission_since: None,
            prior_permission_settle: None,
            login_env: &BTreeMap::new(),
            agent_id: "sess-cmp",
            model_hint: None,
            prior_session_name: None,
            prior_model_display_name: None,
            current_transcript_path: Some(&rollout_text),
            prior_transcript_path: record.transcript_path.as_deref(),
            prior_transcript_stat: record.transcript_stat.as_ref(),
            prior_spend_fold: record.spend_fold.as_ref(),
            prior_model_context_limits_key: None,
            shared_pricing_cache_path: &pricing_cache,
        })
    };

    let first = refresh_from_record(&record).expect("initial refresh");
    record.apply_local_refresh(CodexAdapter.spec(), first, t1);
    let expected_call = CallSplit::new(Some(100), Some(100), Some(1_000), Some(80)).unwrap();
    let expected_reading = ContextReading::from_call(expected_call, t1);
    let tokens = record.context.tokens.as_ref().unwrap();
    assert_eq!(
        tokens.reading_shape(),
        Some(crate::agents::context::reading::ReadingShapeMarker::Call)
    );
    assert_eq!(tokens.decode_reading(t1).reading, Some(expected_reading));
    assert_eq!(tokens.context_window_size, Some(258_400));

    let hook_obs = hook_observation(
        &CodexAdapter,
        "Stop",
        &json!({
            "session_id": "sess-cmp",
            "transcript_path": rollout,
            "total_tokens": 999_999,
        }),
    )
    .unwrap();
    assert_eq!(
        hook_obs.usage.reading(),
        Some(ContextReading::from_call(
            expected_call,
            Timestamp::UNIX_EPOCH
        )),
    );
    assert_eq!(
        hook_obs.usage.reading().unwrap().occupancy_tokens(),
        Some(1_200)
    );

    let with_compacted = format!(
        "{pre_compaction}{}\n",
        r#"{"timestamp":"2026-07-13T10:00:05Z","type":"compacted","payload":{}}"#,
    );
    std::fs::write(&rollout, &with_compacted).unwrap();
    let cleared = refresh_from_record(&record).expect("compaction clears prior reading");
    record.apply_local_refresh(CodexAdapter.spec(), cleared, t2);
    let tokens = record.context.tokens.as_ref().unwrap();
    assert_eq!(tokens.reading(), None);
    assert_eq!(tokens.explicit_clear_at(), Some(t2));
    assert_eq!(tokens.context_window_size, Some(258_400));

    let hook_cleared = hook_observation(
        &CodexAdapter,
        "PostCompact",
        &json!({
            "session_id": "sess-cmp",
            "transcript_path": rollout,
            "total_tokens": 999_999,
        }),
    )
    .unwrap();
    assert!(hook_cleared.usage.is_reading_cleared());
    assert_eq!(hook_cleared.usage.reading(), None);
    assert_eq!(hook_cleared.usage.context_window, Some(258_400));

    let with_estimate = format!(
        "{with_compacted}{}\n",
        r#"{"timestamp":"2026-07-13T10:00:09Z","type":"event_msg","payload":{"type":"token_count","info":{"last_token_usage":{"input_tokens":0,"cached_input_tokens":0,"output_tokens":0,"reasoning_output_tokens":0,"total_tokens":14200},"model_context_window":258400}}}"#,
    );
    std::fs::write(&rollout, &with_estimate).unwrap();
    let est_refresh = refresh_from_record(&record).expect("estimate refreshes");
    record.apply_local_refresh(CodexAdapter.spec(), est_refresh, t3);
    let tokens = record.context.tokens.as_ref().unwrap();
    let est_reading = tokens.decode_reading(t3).reading.expect("estimate reading");
    assert_eq!(
        est_reading,
        ContextReading::post_compaction_estimate(Occupancy::tokens(14_200), t3),
    );
    assert!(est_reading.is_estimate());
    assert_eq!(est_reading.call(), None);

    let zero_only = dir.path().join("rollout-zero-only.jsonl");
    std::fs::write(
        &zero_only,
        concat!(
            r#"{"timestamp":"2026-07-13T10:00:10Z","type":"session_meta","payload":{"id":"sess-zero"}}"#,
            "\n",
            r#"{"timestamp":"2026-07-13T10:00:15Z","type":"event_msg","payload":{"type":"token_count","info":{"last_token_usage":{"input_tokens":0,"cached_input_tokens":0,"output_tokens":0,"total_tokens":0},"model_context_window":258400}}}"#,
            "\n",
        ),
    )
    .unwrap();
    let zero_usage = usage_from_transcript(&zero_only);
    let (zero_tokens, _) = transcript_enrichment(&zero_usage, None, &BTreeMap::new());
    assert!(zero_tokens.is_none());

    let ctx_compacted = dir.path().join("rollout-event-compacted.jsonl");
    std::fs::write(
        &ctx_compacted,
        format!(
            "{pre_compaction}{}\n",
            r#"{"timestamp":"2026-07-13T10:00:15Z","type":"event_msg","payload":{"type":"context_compacted"}}"#,
        ),
    )
    .unwrap();
    let event_usage = usage_from_transcript(&ctx_compacted);
    let (event_tokens, _) = transcript_enrichment(&event_usage, None, &BTreeMap::new());
    let event_tokens = event_tokens.expect("event context_compacted emits explicit clear");
    assert_eq!(event_tokens.reading(), None);
    assert_eq!(event_tokens.explicit_clear_at(), Some(t4));
    assert_eq!(event_tokens.context_window_size, Some(258_400));
}

#[test]
fn omitted_slices_beside_total_tokens_do_not_become_a_post_compaction_estimate() {
    let dir = tempfile::tempdir().unwrap();
    let rollout = dir.path().join("rollout-omitted-slices.jsonl");
    std::fs::write(
        &rollout,
        concat!(
            r#"{"timestamp":"2026-07-13T10:00:00Z","type":"session_meta","payload":{"id":"sess-omitted"}}"#,
            "\n",
            r#"{"timestamp":"2026-07-13T10:00:05Z","type":"event_msg","payload":{"type":"token_count","info":{"last_token_usage":{"total_tokens":42},"model_context_window":258400}}}"#,
            "\n",
        ),
    )
    .unwrap();
    let usage = usage_from_transcript(&rollout);
    let (tokens, _) = transcript_enrichment(&usage, None, &BTreeMap::new());
    assert_eq!(tokens.as_ref().and_then(|t| t.reading()), None);
}

#[test]
fn codex_0_177_1_configuration_update_effort_precedence_and_cross_turn_scan() {
    let dir = tempfile::tempdir().unwrap();
    let pricing_cache_path = dir.path().join("pricing.v1.sqlite");
    let turn_ctx_default = r#"{"timestamp":"2026-12-11T15:44:10.184Z","ordinal":9,"type":"turn_context","payload":{"model":"gpt-6.2-sol"}}"#;
    let turn_ctx_high = r#"{"timestamp":"2026-12-11T15:44:10.184Z","ordinal":9,"type":"turn_context","payload":{"model":"gpt-6.2-sol","effort":"high"}}"#;
    let turn_ctx_xhigh = r#"{"timestamp":"2026-12-11T15:44:20.184Z","ordinal":19,"type":"turn_context","payload":{"model":"gpt-6.2-sol","effort":"xhigh"}}"#;
    let turn_ctx_ultra = r#"{"timestamp":"2026-12-11T15:44:10.184Z","ordinal":9,"type":"turn_context","payload":{"model":"gpt-6.2-sol","effort":"ultra"}}"#;
    let turn_ctx_persistent = r#"{"timestamp":"2026-12-11T15:44:10.184Z","ordinal":9,"type":"turn_context","payload":{"model":"gpt-6.2-sol","effort":"persistent"}}"#;
    let cfg_xhigh = r#"{"timestamp":"2026-12-11T15:44:10.447Z","ordinal":13,"type":"response_item","payload":{"type":"configuration_update","reasoning":{"effort":"xhigh"}},"metadata":{"harness_authored_configuration":true}}"#;
    let cfg_disabled = r#"{"timestamp":"2026-12-11T15:44:10.447Z","ordinal":13,"type":"response_item","payload":{"type":"configuration_update","reasoning":{"effort":"disabled"}},"metadata":{"harness_authored_configuration":true}}"#;
    let cfg_low = r#"{"timestamp":"2026-12-11T15:44:10.447Z","ordinal":13,"type":"response_item","payload":{"type":"configuration_update","reasoning":{"effort":"low"}},"metadata":{"history_sequence":8,"sampled_through_sequence":0,"client_authored":false,"harness_authored_configuration":true}}"#;
    let cfg_high = r#"{"timestamp":"2026-12-11T15:44:20.447Z","ordinal":23,"type":"response_item","payload":{"type":"configuration_update","reasoning":{"effort":"high"}},"metadata":{"history_sequence":12,"sampled_through_sequence":8,"client_authored":false,"harness_authored_configuration":true}}"#;
    let cfg_untrusted_no_meta = r#"{"timestamp":"2026-12-11T15:44:25.000Z","ordinal":24,"type":"response_item","payload":{"type":"configuration_update","reasoning":{"effort":"max"}}}"#;
    let cfg_untrusted_client = r#"{"timestamp":"2026-12-11T15:44:25.100Z","ordinal":25,"type":"response_item","payload":{"type":"configuration_update","reasoning":{"effort":"ultra"}},"metadata":{"client_authored":true}}"#;
    let token_count = r#"{"timestamp":"2026-12-11T15:44:11.000Z","ordinal":14,"type":"event_msg","payload":{"type":"token_count","info":{"last_token_usage":{"input_tokens":1200,"cached_input_tokens":0,"output_tokens":40,"total_tokens":1240},"model_context_window":475000}}}"#;
    let task_complete = r#"{"timestamp":"2026-12-11T15:44:12.000Z","ordinal":15,"type":"event_msg","payload":{"type":"task_complete","turn_id":"turn-1","last_agent_message":"ok"}}"#;

    let cases: &[(&str, Vec<&str>, Option<&str>)] = &[
        (
            "default_effort_from_configuration_update",
            vec![turn_ctx_default, cfg_low, token_count],
            Some("low"),
        ),
        (
            "later_configuration_update_wins",
            vec![
                turn_ctx_default,
                cfg_low,
                token_count,
                turn_ctx_default,
                cfg_high,
                token_count,
            ],
            Some("high"),
        ),
        (
            "newer_configuration_update_beats_older_turn_context",
            vec![
                turn_ctx_high,
                token_count,
                turn_ctx_default,
                cfg_low,
                token_count,
            ],
            Some("low"),
        ),
        (
            "newer_turn_context_beats_older_configuration_update",
            vec![
                turn_ctx_default,
                cfg_low,
                token_count,
                turn_ctx_xhigh,
                token_count,
            ],
            Some("xhigh"),
        ),
        (
            "earlier_turn_configuration_update_found_past_later_turn_usage",
            vec![
                turn_ctx_default,
                cfg_low,
                token_count,
                task_complete,
                turn_ctx_default,
                token_count,
                task_complete,
            ],
            Some("low"),
        ),
        (
            "mid_turn_configuration_update_beats_explicit_choice",
            vec![turn_ctx_high, token_count, cfg_low, token_count],
            Some("low"),
        ),
        (
            "ultra_choice_beats_its_request_value",
            vec![turn_ctx_ultra, cfg_xhigh, token_count],
            Some("ultra"),
        ),
        (
            "persistent_choice_beats_its_request_value",
            vec![turn_ctx_persistent, cfg_disabled, token_count],
            Some("persistent"),
        ),
        (
            "configuration_update_past_the_ultra_turn_wins",
            vec![
                turn_ctx_ultra,
                cfg_xhigh,
                token_count,
                turn_ctx_default,
                cfg_low,
                token_count,
            ],
            Some("low"),
        ),
        (
            "configuration_update_without_its_turn_context_counts",
            vec![cfg_low, token_count],
            Some("low"),
        ),
        (
            "untrusted_configuration_update_ignored",
            vec![
                turn_ctx_default,
                cfg_low,
                cfg_untrusted_no_meta,
                cfg_untrusted_client,
                token_count,
            ],
            Some("low"),
        ),
        (
            "untrusted_only_yields_none",
            vec![
                turn_ctx_default,
                cfg_untrusted_no_meta,
                cfg_untrusted_client,
                token_count,
            ],
            None,
        ),
    ];

    let mut actual = Vec::new();
    let mut expected = Vec::new();
    for (name, lines, want) in cases {
        let body = format!("{}\n", lines.join("\n"));
        let path = dir.path().join(format!("rollout-{name}.jsonl"));
        std::fs::write(&path, &body).unwrap();
        let usage_only = scan_transcript_tail(&body, TranscriptScanNeed::UsageOnly)
            .usage
            .effort;
        let usage_and_outcome = scan_transcript_tail(&body, TranscriptScanNeed::UsageAndOutcome)
            .usage
            .effort;
        let refresh =
            refresh_path(&path, None, None, &pricing_cache_path).expect("missing stat refreshes");
        let refreshed = match refresh.context.effort {
            FieldPatch::Set(value) => Some(value),
            FieldPatch::Keep | FieldPatch::Clear => None,
        };
        actual.push((*name, usage_only, usage_and_outcome, refreshed));
        let want_owned = want.map(str::to_owned);
        expected.push((*name, want_owned.clone(), want_owned.clone(), want_owned));
    }
    assert_eq!(actual, expected);
}

#[test]
fn scan_transcript_tail_reading_update_skips_empty_usage_and_orders_compaction() {
    use crate::agents::context::reading::{CallSplit, ContextReading};

    let t1: Timestamp = "2026-07-13T10:00:01Z".parse().unwrap();
    let t2: Timestamp = "2026-07-13T10:00:05Z".parse().unwrap();
    let fallback: Timestamp = "2026-07-13T12:00:00Z".parse().unwrap();
    let expected_call = CallSplit::new(Some(1_000), None, Some(200), Some(40)).unwrap();

    let usage_t1 = r#"{"timestamp":"2026-07-13T10:00:01Z","type":"event_msg","payload":{"type":"token_count","info":{"last_token_usage":{"input_tokens":1200,"cached_input_tokens":200,"output_tokens":40,"total_tokens":1240},"model_context_window":258400}}}"#;
    let usage_t2 = r#"{"timestamp":"2026-07-13T10:00:05Z","type":"event_msg","payload":{"type":"token_count","info":{"last_token_usage":{"input_tokens":1200,"cached_input_tokens":200,"output_tokens":40,"total_tokens":1240},"model_context_window":258400}}}"#;
    let usage_no_ts = r#"{"type":"event_msg","payload":{"type":"token_count","info":{"last_token_usage":{"input_tokens":1200,"cached_input_tokens":200,"output_tokens":40,"total_tokens":1240},"model_context_window":258400}}}"#;
    let zero_usage = r#"{"timestamp":"2026-07-13T10:00:09Z","type":"event_msg","payload":{"type":"token_count","info":{"last_token_usage":{"input_tokens":0,"cached_input_tokens":0,"output_tokens":0,"total_tokens":0},"model_context_window":258400}}}"#;
    let omitted_usage = r#"{"timestamp":"2026-07-13T10:00:09Z","type":"event_msg","payload":{"type":"token_count","info":{"last_token_usage":{"total_tokens":42},"model_context_window":258400}}}"#;
    let compacted_t1 = r#"{"timestamp":"2026-07-13T10:00:01Z","type":"event_msg","payload":{"type":"context_compacted"}}"#;
    let compacted_t2 = r#"{"timestamp":"2026-07-13T10:00:05Z","type":"event_msg","payload":{"type":"context_compacted"}}"#;
    let compacted_no_ts = r#"{"type":"event_msg","payload":{"type":"context_compacted"}}"#;

    let reading_of = |lines: &[&str]| {
        let tail = lines.join("\n");
        let usage = scan_transcript_tail(&tail, TranscriptScanNeed::UsageOnly).usage;
        match usage.reading_update(fallback) {
            CodexReading::Reading(reading) => (Some(reading), None),
            CodexReading::Cleared(at) => (None, Some(at)),
            CodexReading::None => (None, None),
        }
    };

    assert_eq!(
        reading_of(&[usage_t1, zero_usage]),
        (Some(ContextReading::from_call(expected_call, t1)), None)
    );
    assert_eq!(
        reading_of(&[usage_t1, omitted_usage]),
        (Some(ContextReading::from_call(expected_call, t1)), None)
    );
    assert_eq!(reading_of(&[usage_t1, compacted_t2]), (None, Some(t2)));
    assert_eq!(
        reading_of(&[usage_t1, compacted_t2, zero_usage]),
        (None, Some(t2))
    );
    assert_eq!(
        reading_of(&[compacted_t1, usage_t2]),
        (Some(ContextReading::from_call(expected_call, t2)), None)
    );
    assert_eq!(
        reading_of(&[usage_no_ts]),
        (
            Some(ContextReading::from_call(expected_call, fallback)),
            None
        )
    );
    assert_eq!(reading_of(&[compacted_no_ts]), (None, Some(fallback)));
}
