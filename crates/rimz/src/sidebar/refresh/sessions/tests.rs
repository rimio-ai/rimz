use std::collections::BTreeMap;
use std::io::Write;

use super::*;
use crate::RuntimePaths;
use crate::ids::WorkspaceId;
use crate::sidebar::test_support::{provider_panel, rl_window, root_agent, snapshot_with_panels};

#[test]
fn live_session_refresh_spawns_no_helpers() {
    let dir = tempfile::tempdir().unwrap();
    let workspace = WorkspaceId::from_project_root(dir.path());
    let runtime = RuntimePaths::under(workspace.clone(), dir.path()).unwrap();
    runtime.ensure_dirs().unwrap();
    let mut snapshot = snapshot_with_panels(workspace, Vec::new());
    for session in ["stale-one", "stale-two", "stale-three"] {
        std::sync::Arc::make_mut(&mut snapshot.agents).push(root_agent("codex", session, None));
    }
    let before = crate::proc::testkit::spawn_count();
    refresh_live_sessions(&snapshot, &runtime, &mut HashMap::new());
    assert_eq!(crate::proc::testkit::spawn_count() - before, 0);
}

#[test]
fn held_session_refreshes_use_independent_checks_and_resume_on_thaw() {
    let dir = tempfile::tempdir().unwrap();
    let workspace = WorkspaceId::from_project_root(dir.path());
    let mut snapshot = snapshot_with_panels(workspace, Vec::new());
    let held = crate::agents::state::Hibernation {
        frozen_at: snapshot.now,
        reclaimed_bytes: 0,
        step: 0,
        wake_error: None,
        unloaded_at: None,
    };
    let mut a = root_agent("codex", "a", None);
    a.hibernation = Some(held.clone());
    let b = root_agent("codex", "b", None);
    let mut ended = root_agent("codex", "ended", None);
    ended.ended_at = Some(snapshot.now);
    snapshot.agents = vec![a, b, ended].into();
    let now = Instant::now();
    let mut checks = HashMap::new();
    let mut observed = Vec::new();
    for seconds in [0, 30, 60, 61] {
        if seconds == 30 {
            std::sync::Arc::make_mut(&mut snapshot.agents)[1].hibernation = Some(held.clone());
        } else if seconds == 61 {
            std::sync::Arc::make_mut(&mut snapshot.agents)[1].hibernation = None;
        }
        let mut refreshed = Vec::new();
        for_each_due_session(
            &snapshot,
            &mut checks,
            &|| now + Duration::from_secs(seconds),
            |session| refreshed.push(session.session_id),
        );
        observed.push(refreshed);
    }
    assert_eq!(
        observed,
        [
            vec!["a", "b", "ended"],
            vec!["b", "ended"],
            vec!["a", "ended"],
            vec!["b", "ended"],
        ]
    );
    std::sync::Arc::make_mut(&mut snapshot.agents).remove(0);
    for_each_due_session(&snapshot, &mut checks, &|| now, |_| {});
    assert!(
        checks.is_empty(),
        "departed and thawed keys lose their stamps"
    );
}

#[test]
fn live_session_refreshes_target_live_root_sessions() {
    let dir = tempfile::tempdir().unwrap();
    let workspace = WorkspaceId::from_project_root(dir.path());

    let mut active_with_windows = snapshot_with_panels(
        workspace.clone(),
        vec![provider_panel("codex", vec![rl_window(42, None)])],
    );
    std::sync::Arc::make_mut(&mut active_with_windows.agents).push(root_agent(
        "codex",
        "sess-active",
        Some("gpt-5.5-codex"),
    ));
    std::sync::Arc::make_mut(&mut active_with_windows.agents).push(root_agent(
        "claude",
        "claude-active",
        Some("opus"),
    ));
    assert_eq!(
        live_session_refreshes(&active_with_windows),
        vec![
            LiveSessionRefresh {
                open_permission_since: None,
                login: None,
                kind: "codex".to_owned(),
                session_id: "sess-active".to_owned(),
                model_hint: Some("gpt-5.5-codex".to_owned()),
            },
            LiveSessionRefresh {
                open_permission_since: None,
                login: None,
                kind: "claude".to_owned(),
                session_id: "claude-active".to_owned(),
                model_hint: Some("opus".to_owned()),
            }
        ],
        "live root sessions refresh their sidecars even when the dashboard already has windows"
    );

    // An idle metered account has no live session to refresh here — the
    // uniform usage driver covers its account-scoped read while idle.
    let idle_metered =
        snapshot_with_panels(workspace.clone(), vec![provider_panel("codex", Vec::new())]);
    assert!(
        live_session_refreshes(&idle_metered).is_empty(),
        "an idle account has no session sidecar to refresh"
    );

    let mut active_no_model =
        snapshot_with_panels(workspace, vec![provider_panel("codex", Vec::new())]);
    std::sync::Arc::make_mut(&mut active_no_model.agents).push(root_agent(
        "codex",
        "sess-active",
        None,
    ));
    assert_eq!(
        live_session_refreshes(&active_no_model),
        vec![LiveSessionRefresh {
            open_permission_since: None,
            login: None,
            kind: "codex".to_owned(),
            session_id: "sess-active".to_owned(),
            model_hint: None,
        }],
        "a live sidecar refreshes even with no model hint"
    );
}

#[test]
fn codex_turn_death_without_pane_infers_spent_window() {
    let dir = tempfile::tempdir().unwrap();
    let workspace = WorkspaceId::from_project_root(dir.path());
    let runtime = RuntimePaths::under(workspace, dir.path()).unwrap();
    runtime.ensure_dirs().unwrap();
    let now = write_spent_codex_window(&runtime);
    let mut error = crate::agents::AgentTurnError {
        model: None,
        ended_turn: false,
        class: crate::agents::TurnErrorClass::Unknown,
        at: now,
        label: Some("turn ended with no final message".to_owned()),
        refill_at: None,
    };

    let original = error.clone();
    confirm_turn_death_from_pane(
        &runtime,
        &"codex@default".parse().unwrap(),
        None,
        &mut error,
    );

    assert_eq!(error.class, crate::agents::TurnErrorClass::PausedRateLimit);
    assert_eq!(
        error.label.as_deref(),
        Some("usage limit inferred (rate-limit window spent)")
    );
    let mut other_account = original.clone();
    confirm_turn_death_from_pane(
        &runtime,
        &"codex@work".parse().unwrap(),
        None,
        &mut other_account,
    );
    assert_eq!(other_account, original);
}

#[test]
fn codex_turn_death_retry_is_bounded_to_generic_recent_codex_markers() {
    let now = Timestamp::now();
    let marker = crate::agents::AgentTurnError {
        model: None,
        ended_turn: false,
        class: crate::agents::TurnErrorClass::Unknown,
        at: now,
        label: Some("turn ended with no final message".to_owned()),
        refill_at: None,
    };

    assert!(turn_death_retry_due("codex", &marker, now));
    assert!(!turn_death_retry_due("claude", &marker, now));

    let classified = crate::agents::AgentTurnError {
        class: crate::agents::TurnErrorClass::Failed,
        ..marker.clone()
    };
    assert!(!turn_death_retry_due("codex", &classified, now));

    let future = crate::agents::AgentTurnError {
        at: now.checked_add(jiff::SignedDuration::from_secs(1)).unwrap(),
        ..marker.clone()
    };
    assert!(!turn_death_retry_due("codex", &future, now));

    let expired = crate::agents::AgentTurnError {
        at: now
            .checked_sub(jiff::SignedDuration::from_secs(
                TURN_DEATH_RETRY_WINDOW.as_secs() as i64 + 1,
            ))
            .unwrap(),
        ..marker
    };
    assert!(!turn_death_retry_due("codex", &expired, now));
}

#[test]
fn codex_turn_death_retry_merges_refined_marker() {
    let dir = tempfile::tempdir().unwrap();
    let workspace = WorkspaceId::from_project_root(dir.path());
    let runtime = RuntimePaths::under(workspace, dir.path()).unwrap();
    runtime.ensure_dirs().unwrap();
    let at = write_spent_codex_window(&runtime);
    let marker = crate::agents::AgentTurnError {
        model: None,
        ended_turn: false,
        class: crate::agents::TurnErrorClass::Unknown,
        at,
        label: Some("turn ended with no final message".to_owned()),
        refill_at: None,
    };
    let mut record = crate::agents::context::record::AgentContextRecord::new(
        "codex",
        "sess-1",
        crate::agents::AgentContext::new("codex", at),
    );
    record.context.turn_error = Some(marker);
    crate::store::agent_context::write_record(&runtime, &record).unwrap();
    let prior = crate::store::agent_context::read_one(&runtime, "codex", "sess-1");

    assert!(
        retry_unconfirmed_turn_death(
            None,
            &runtime,
            "codex",
            "sess-1",
            prior.as_ref(),
            &"codex@default".parse().unwrap(),
        )
        .unwrap()
    );

    let refined = crate::store::agent_context::read_one(&runtime, "codex", "sess-1")
        .unwrap()
        .context
        .turn_error
        .expect("refined turn death remains stamped");
    assert_eq!(refined.at, at);
    assert_eq!(
        refined.class,
        crate::agents::TurnErrorClass::PausedRateLimit
    );
    assert_eq!(
        refined.label.as_deref(),
        Some("usage limit inferred (rate-limit window spent)")
    );
}

fn write_spent_codex_window(runtime: &RuntimePaths) -> Timestamp {
    write_spent_window_for(runtime, "codex")
}

fn write_spent_window_for(runtime: &RuntimePaths, kind: &str) -> Timestamp {
    let now = Timestamp::now();
    let reset = now
        .checked_add(jiff::SignedDuration::from_secs(60 * 60))
        .unwrap();
    let cache = crate::agents::account::RateLimitsCache {
        entries: BTreeMap::from([(
            crate::ids::LoginKey::default_for(crate::ids::AgentKind::new_unchecked(kind)).into(),
            crate::agents::account::RateLimitCacheEntry {
                limits: crate::agents::AgentRateLimits {
                    windows: vec![crate::agents::RateLimitWindow {
                        used_percentage: Some(100),
                        resets_at: Some(reset),
                        duration_mins: Some(300),
                        ..Default::default()
                    }],
                },
                ..Default::default()
            },
        )]),
        ..Default::default()
    };
    std::fs::write(
        crate::agents::account::RateLimitsCache::shared_path(runtime),
        serde_json::to_vec(&cache).unwrap(),
    )
    .unwrap();
    now
}

#[test]
fn turn_death_confirmation_and_retry_pin_every_adapter() {
    let _plugins = crate::agents::registry::overlay_standard_test_plugins();
    let kinds: Vec<&'static str> = crate::agents::all_definitions()
        .map(|definition| definition.spec().kind)
        .collect();
    assert!(kinds.contains(&"testbot"));

    for kind in kinds {
        let dir = tempfile::tempdir().unwrap();
        let workspace = WorkspaceId::from_project_root(dir.path());
        let runtime = RuntimePaths::under(workspace.clone(), dir.path()).unwrap();
        runtime.ensure_dirs().unwrap();
        let at = write_spent_window_for(&runtime, kind);
        let login = crate::ids::LoginKey::default_for(crate::ids::AgentKind::new_unchecked(kind));
        let marker = crate::agents::AgentTurnError {
            model: None,
            ended_turn: false,
            class: crate::agents::TurnErrorClass::Unknown,
            at,
            label: Some("turn ended with no final message".to_owned()),
            refill_at: None,
        };
        let expected_codex = kind == "codex";

        assert_eq!(
            turn_death_retry_due(kind, &marker, at),
            expected_codex,
            "{kind} retry_due"
        );

        let mut record = crate::agents::context::record::AgentContextRecord::new(
            kind,
            "sess-1",
            crate::agents::AgentContext::new(kind, at),
        );
        record.context.turn_error = Some(marker.clone());
        crate::store::agent_context::write_record(&runtime, &record).unwrap();
        let prior = crate::store::agent_context::read_one(&runtime, kind, "sess-1");

        let retried =
            retry_unconfirmed_turn_death(None, &runtime, kind, "sess-1", prior.as_ref(), &login)
                .unwrap();
        assert_eq!(retried, expected_codex, "{kind} retry");
        let after_retry = crate::store::agent_context::read_one(&runtime, kind, "sess-1")
            .unwrap()
            .context
            .turn_error
            .unwrap();
        let expected_class = if expected_codex {
            crate::agents::TurnErrorClass::PausedRateLimit
        } else {
            crate::agents::TurnErrorClass::Unknown
        };
        assert_eq!(after_retry.class, expected_class, "{kind} retry class");

        let snapshot = snapshot_with_panels(workspace, Vec::new());
        let mut refresh = LocalContextRefresh::default();
        refresh.context.turn_error = crate::agents::FieldPatch::Set(marker.clone());
        confirm_turn_death_from_snapshot(&snapshot, &runtime, kind, "sess-1", &login, &mut refresh);
        let crate::agents::FieldPatch::Set(after_snapshot) = refresh.context.turn_error else {
            panic!("{kind} lost turn_error patch");
        };
        assert_eq!(
            after_snapshot.class, expected_class,
            "{kind} snapshot confirm class"
        );

        let mut direct_error = marker;
        confirm_turn_death_from_pane(&runtime, &login, None, &mut direct_error);
        assert_eq!(
            direct_error.class, expected_class,
            "{kind} pane confirm class"
        );
    }
}

#[test]
fn unsupported_tick_adapter_writes_no_sidecar() {
    let dir = tempfile::tempdir().unwrap();
    let workspace = WorkspaceId::from_project_root(dir.path());
    let runtime = RuntimePaths::under(workspace, dir.path()).unwrap();
    runtime.ensure_dirs().unwrap();

    refresh_session_transcript_context_with_snapshot(
        None,
        &runtime,
        "claude",
        "sess-1",
        Some("opus"),
        None,
        RefreshTrigger::Tick,
        None,
    );

    assert!(crate::store::agent_context::read_all(&runtime).is_empty());
}

#[test]
fn transcript_backstop_is_stat_gated() {
    let dir = tempfile::tempdir().unwrap();
    let workspace = WorkspaceId::from_project_root(dir.path());
    let runtime = RuntimePaths::under(workspace, dir.path()).unwrap();
    runtime.ensure_dirs().unwrap();
    let path = dir.path().join("rollout-session.jsonl");
    std::fs::write(
        &path,
        "{\"type\":\"turn_context\",\"payload\":{\"model\":\"gpt-5\"}}\n\
         {\"type\":\"event_msg\",\"payload\":{\"type\":\"token_count\",\"info\":{\
         \"last_token_usage\":{\"input_tokens\":50,\"total_tokens\":60},\
         \"model_context_window\":100}}}\n",
    )
    .unwrap();

    let mut record = crate::agents::context::record::AgentContextRecord::new(
        "codex",
        "sess-1",
        crate::agents::AgentContext::new("codex", Timestamp::now()),
    );
    record.transcript_path = Some(path.to_string_lossy().into_owned());
    crate::store::agent_context::write_record(&runtime, &record).unwrap();

    refresh_session_transcript_context_with_snapshot(
        None,
        &runtime,
        "codex",
        "sess-1",
        Some("gpt-5"),
        None,
        RefreshTrigger::Tick,
        None,
    );
    let first = crate::store::agent_context::read_one(&runtime, "codex", "sess-1").unwrap();
    // The sidecar carries the derivation inputs (window + current usage), not a
    // baked percentage; the gauge derives 50% (50 of 100) downstream.
    let first_tokens = first
        .context
        .tokens
        .as_ref()
        .expect("first refresh writes tokens");
    assert_eq!(first_tokens.context_window_size, Some(100));
    assert_eq!(
        first_tokens
            .reading_call()
            .and_then(|call| call.raw_fresh_input()),
        Some(50)
    );
    let observed_at = first.context.observed_at;
    let stat = first.transcript_stat;

    for open_ask in [None, Some(Timestamp::now())] {
        refresh_session_transcript_context_with_snapshot(
            None,
            &runtime,
            "codex",
            "sess-1",
            Some("gpt-5"),
            None,
            RefreshTrigger::Tick,
            open_ask,
        );
        let second = crate::store::agent_context::read_one(&runtime, "codex", "sess-1").unwrap();
        assert_eq!(
            second.context.observed_at, observed_at,
            "an unproven open ask ({open_ask:?}) rewrites nothing"
        );
        assert_eq!(second.transcript_stat, stat);
    }

    std::fs::OpenOptions::new()
        .append(true)
        .open(&path)
        .unwrap()
        .write_all(
            b"{\"type\":\"event_msg\",\"payload\":{\"type\":\"token_count\",\"info\":{\
          \"last_token_usage\":{\"input_tokens\":80,\"total_tokens\":90},\
          \"model_context_window\":100}}}\n",
        )
        .unwrap();
    refresh_session_transcript_context_with_snapshot(
        None,
        &runtime,
        "codex",
        "sess-1",
        Some("gpt-5"),
        None,
        RefreshTrigger::Tick,
        None,
    );
    let third = crate::store::agent_context::read_one(&runtime, "codex", "sess-1").unwrap();
    assert_eq!(
        third
            .context
            .tokens
            .as_ref()
            .and_then(|t| t.reading_call())
            .and_then(|call| call.raw_fresh_input()),
        Some(80)
    );
    assert_ne!(third.transcript_stat, stat);
}

#[test]
fn forced_refresh_bypasses_stat_gate() {
    let dir = tempfile::tempdir().unwrap();
    let workspace = WorkspaceId::from_project_root(dir.path());
    let runtime = RuntimePaths::under(workspace.clone(), dir.path()).unwrap();
    runtime.ensure_dirs().unwrap();
    let path = dir.path().join("rollout-session.jsonl");
    std::fs::write(
        &path,
        "{\"type\":\"turn_context\",\"payload\":{\"model\":\"gpt-5\"}}\n\
         {\"type\":\"event_msg\",\"payload\":{\"type\":\"token_count\",\"info\":{\
         \"last_token_usage\":{\"input_tokens\":50,\"total_tokens\":60},\
         \"model_context_window\":100}}}\n",
    )
    .unwrap();

    let mut record = crate::agents::context::record::AgentContextRecord::new(
        "codex",
        "sess-1",
        crate::agents::AgentContext::new("codex", Timestamp::now()),
    );
    record.transcript_path = Some(path.to_string_lossy().into_owned());
    crate::store::agent_context::write_record(&runtime, &record).unwrap();

    refresh_session_transcript_context_with_snapshot(
        None,
        &runtime,
        "codex",
        "sess-1",
        Some("gpt-5"),
        None,
        RefreshTrigger::Tick,
        None,
    );
    let first = crate::store::agent_context::read_one(&runtime, "codex", "sess-1").unwrap();
    let observed_at = first.context.observed_at;
    let stat = first.transcript_stat;
    refresh_session_transcript_context_with_snapshot(
        None,
        &runtime,
        "codex",
        "sess-1",
        Some("gpt-5"),
        None,
        RefreshTrigger::Tick,
        None,
    );
    let second = crate::store::agent_context::read_one(&runtime, "codex", "sess-1").unwrap();
    assert_eq!(second.context.observed_at, observed_at);
    assert_eq!(second.transcript_stat, stat);

    let snapshot = snapshot_with_panels(workspace, Vec::new());
    let mut agent = crate::testkit::agent_state("codex", "sess-1", Timestamp::now());
    agent.model = Some("gpt-5".to_owned());
    let refresh = force_refresh_session_context(&snapshot, &runtime, &agent).unwrap();

    assert!(refresh.transcript_refreshed);
    assert!(refresh.helper_spawned);
    let forced = crate::store::agent_context::read_one(&runtime, "codex", "sess-1").unwrap();
    assert_ne!(forced.context.observed_at, observed_at);
    assert_eq!(forced.transcript_stat, stat);
    assert_eq!(
        forced
            .context
            .tokens
            .as_ref()
            .and_then(|tokens| tokens.reading_call())
            .and_then(|call| call.raw_fresh_input()),
        Some(50)
    );
}

#[test]
fn forced_refresh_reruns_turn_death_ladder() {
    let dir = tempfile::tempdir().unwrap();
    let workspace = WorkspaceId::from_project_root(dir.path());
    let runtime = RuntimePaths::under(workspace.clone(), dir.path()).unwrap();
    runtime.ensure_dirs().unwrap();
    let path = dir.path().join("rollout-session.jsonl");
    std::fs::write(
        &path,
        "{\"timestamp\":\"2026-07-03T12:55:00.000Z\",\
         \"type\":\"event_msg\",\
         \"payload\":{\"type\":\"task_complete\",\"last_agent_message\":null}}\n",
    )
    .unwrap();

    let mut record = crate::agents::context::record::AgentContextRecord::new(
        "codex",
        "sess-1",
        crate::agents::AgentContext::new("codex", Timestamp::now()),
    );
    record.transcript_path = Some(path.to_string_lossy().into_owned());
    crate::store::agent_context::write_record(&runtime, &record).unwrap();
    refresh_session_transcript_context_with_snapshot(
        None,
        &runtime,
        "codex",
        "sess-1",
        Some("gpt-5"),
        None,
        RefreshTrigger::Tick,
        None,
    );
    let stat_gated = crate::store::agent_context::read_one(&runtime, "codex", "sess-1").unwrap();
    assert_eq!(
        stat_gated
            .context
            .turn_error
            .as_ref()
            .map(|error| error.class),
        Some(crate::agents::TurnErrorClass::Unknown)
    );

    write_spent_codex_window(&runtime);
    let snapshot = snapshot_with_panels(workspace, Vec::new());
    let mut agent = crate::testkit::agent_state("codex", "sess-1", Timestamp::now());
    agent.model = Some("gpt-5".to_owned());
    let refresh = force_refresh_session_context(&snapshot, &runtime, &agent).unwrap();

    assert!(refresh.transcript_refreshed);
    let forced = crate::store::agent_context::read_one(&runtime, "codex", "sess-1").unwrap();
    let error = forced
        .context
        .turn_error
        .expect("turn death remains stamped");
    assert_eq!(error.class, crate::agents::TurnErrorClass::PausedRateLimit);
    assert_eq!(
        error.label.as_deref(),
        Some("usage limit inferred (rate-limit window spent)")
    );
    assert_eq!(forced.transcript_stat, stat_gated.transcript_stat);
}
