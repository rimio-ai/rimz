use super::*;
use crate::agent_activity::AgentActivity;
use crate::agents::account::RateLimitsCache;
use crate::agents::lifecycle::LifecycleSignal;
use crate::agents::{
    AgentContext, AgentRateLimits, AgentStatus, AgentTurnError, ProviderCapacity, RateLimitWindow,
    TurnErrorClass,
};
use crate::ids::{AgentSessionId, MuxName, WorkspaceId};
use crate::store::event::EventEnvelope;
use crate::store::message::MessageRecord;
use serde_json::{Value, json};

fn ts(secs: i64) -> Timestamp {
    Timestamp::from_second(secs).expect("valid test timestamp")
}

#[test]
fn deferred_resume_leaves_park_bytes_until_the_next_check() {
    let (_dir, runtime) = temp_runtime();
    let mut agent = crate::testkit::agent_state("claude", "sess", ts(500));
    agent.status = AgentStatus::Idle;
    let snapshot =
        SidebarSnapshot::build_with_agents(runtime.workspace_id.clone(), vec![agent], ts(500));
    let path = park_path(&runtime);
    let record = rate_record(100, 1, None, 0);
    write_park(&path, &record);
    let config = ResumeConfig {
        auto_continue: true,
        ..Default::default()
    };
    resume_parked(
        |_| true,
        None,
        &snapshot,
        &runtime,
        &crate::agents::RoomLoginSet::native(),
        &config,
    );
    assert_eq!(
        read_park(&path),
        Some(record),
        "a deferred check must not clear the raw park"
    );
    resume_parked(
        |_| false,
        None,
        &snapshot,
        &runtime,
        &crate::agents::RoomLoginSet::native(),
        &config,
    );
    assert!(read_park(&path).is_none());
}

#[test]
fn held_park_projection_retains_raw_evidence_until_checked_again() {
    let dir = tempfile::tempdir().unwrap();
    let runtime =
        RuntimePaths::under(WorkspaceId::from_project_root(dir.path()), dir.path()).unwrap();
    runtime.ensure_dirs().unwrap();
    let path = park_record_path(
        &runtime,
        &AgentKind::new_unchecked("claude"),
        &"held".into(),
    );
    let first = rate_record(100, 1, None, 0);
    let second = rate_record(200, 1, None, 1);
    write_park(&path, &first);
    assert_eq!(projected_park(&path, false), Some(first.clone()));
    write_park(&path, &second);
    assert_eq!(projected_park(&path, true), Some(first));
    assert_eq!(projected_park(&path, false), Some(second.clone()));
    std::fs::remove_file(&path).unwrap();
    assert_eq!(projected_park(&path, true), Some(second));
    assert_eq!(projected_park(&path, false), None);
}

fn rate_record(deadline: i64, activity: i64, last_nudge: Option<i64>, retries: u32) -> ParkRecord {
    ParkRecord {
        kind: ParkKind::RateLimit {
            deadline: ts(deadline),
        },
        parked_at_activity: ts(activity),
        attempts_since: None,
        last_nudge_at: last_nudge.map(ts),
        retries,
    }
}

fn overloaded_record(
    overloaded_at: i64,
    activity: i64,
    last_nudge: Option<i64>,
    retries: u32,
) -> ParkRecord {
    ParkRecord {
        kind: ParkKind::Overloaded {
            overloaded_at: ts(overloaded_at),
        },
        parked_at_activity: ts(activity),
        attempts_since: None,
        last_nudge_at: last_nudge.map(ts),
        retries,
    }
}

fn due(
    record: &ParkRecord,
    attempts: u32,
    now: i64,
    backoff_secs: &[u64],
    max_retries: u32,
) -> bool {
    let config = ResumeConfig {
        auto_continue_backoff_secs: backoff_secs.to_vec(),
        auto_continue_max_retries: max_retries,
        ..ResumeConfig::default()
    };
    nudge_due(record, attempts, ts(now), &config, Duration::ZERO)
}

fn resume_message(id: u64, status: MessageStatus, enqueued_at: i64) -> ResumeOutcome {
    ResumeOutcome {
        message_id: MessageId::parse(&format!("msg_{id:016x}")).expect("message id"),
        kind: AgentKind::new_unchecked("claude"),
        agent_id: "sess".into(),
        agent_name: None,
        status,
        enqueued_at: ts(enqueued_at),
        updated_at: ts(enqueued_at),
    }
}

fn window(used: u8, reset: i64) -> RateLimitWindow {
    RateLimitWindow {
        used_percentage: Some(used),
        resets_at: Some(ts(reset)),
        duration_mins: Some(300),
        ..Default::default()
    }
}

fn temp_runtime() -> (tempfile::TempDir, RuntimePaths) {
    let dir = tempfile::tempdir().expect("tempdir");
    let runtime = RuntimePaths::under(WorkspaceId::from_project_root(dir.path()), dir.path())
        .expect("runtime paths");
    runtime.ensure_dirs().expect("runtime dirs");
    (dir, runtime)
}

fn write_rate_limits_cache(runtime: &RuntimePaths, cache: &RateLimitsCache) {
    crate::disk::atomic::write_temp_then_rename_cache(
        &RateLimitsCache::shared_path(runtime),
        cache,
    )
    .expect("write rate-limits cache");
}

fn write_recovered_window(runtime: &RuntimePaths) {
    write_recovered_window_read_at(runtime, 5_995);
}

fn write_recovered_window_read_at(runtime: &RuntimePaths, observed: i64) {
    write_window_read_at(runtime, 20, observed);
}

fn write_window_read_at(runtime: &RuntimePaths, used: u8, observed: i64) {
    write_rate_limits_cache(
        runtime,
        &RateLimitsCache {
            refreshed_at_ms: 0,
            entries: [(
                crate::ids::LoginKey::default_for(crate::ids::AgentKind::new_unchecked("claude"))
                    .into(),
                crate::agents::account::RateLimitCacheEntry {
                    limits: AgentRateLimits {
                        windows: vec![RateLimitWindow {
                            observed_at: Some(ts(observed)),
                            ..window(used, 9_000)
                        }],
                    },
                    ..Default::default()
                },
            )]
            .into_iter()
            .collect(),
            ..Default::default()
        },
    );
}

#[test]
fn resume_gate_uses_the_agents_stamped_capacity() {
    let (_dir, runtime) = temp_runtime();
    write_recovered_window(&runtime);
    let mut cache: RateLimitsCache =
        serde_json::from_slice(&std::fs::read(RateLimitsCache::shared_path(&runtime)).unwrap())
            .unwrap();
    cache.entries.insert(
        "claude@work".parse().unwrap(),
        crate::agents::account::RateLimitCacheEntry {
            limits: AgentRateLimits {
                windows: vec![window(100, 9_000)],
            },
            ..Default::default()
        },
    );
    write_rate_limits_cache(&runtime, &cache);
    let mut agent = parked_agent(1_000, 5_990, TurnErrorClass::PausedRateLimit, "limit");
    agent.login = Some("work".parse().unwrap());
    assert!(!resume_gate_recovered(&runtime, &agent, ts(6_000)));
    agent.login = None;
    assert!(resume_gate_recovered(&runtime, &agent, ts(6_000)));
}

#[test]
fn resume_gate_recovers_failed_limit_parks() {
    let (_dir, runtime) = temp_runtime();
    for class in [
        TurnErrorClass::PausedRateLimit,
        TurnErrorClass::PausedSpendLimit,
    ] {
        write_recovered_window(&runtime);
        let mut cache: RateLimitsCache =
            serde_json::from_slice(&std::fs::read(RateLimitsCache::shared_path(&runtime)).unwrap())
                .unwrap();
        for entry in cache.entries.values_mut() {
            entry.limits.windows = vec![window(100, 9_000)];
        }
        write_rate_limits_cache(&runtime, &cache);
        let mut agent = parked_agent(1_000, 1_000, class, "provider limit");
        agent.status = crate::agents::AgentStatus::Failed;
        agent.turn_started_at = Some(ts(1_000));
        assert!(
            !resume_gate_recovered(&runtime, &agent, ts(6_000)),
            "spent {class:?}"
        );
        write_recovered_window(&runtime);
        assert!(
            resume_gate_recovered(&runtime, &agent, ts(6_000)),
            "recovered {class:?}"
        );
    }
}

#[test]
fn resume_gate_recovers_failed_overload_park() {
    let (_dir, runtime) = temp_runtime();
    let mut agent = parked_agent(1_000, 1_000, TurnErrorClass::PausedOverloaded, "overloaded");
    agent.status = crate::agents::AgentStatus::Failed;
    agent.turn_started_at = Some(ts(1_000));
    assert!(resume_gate_recovered(&runtime, &agent, ts(6_000)));
}

#[test]
fn resume_gate_rejects_failed_fatal_marker() {
    let (_dir, runtime) = temp_runtime();
    write_recovered_window(&runtime);
    let mut agent = parked_agent(1_000, 1_000, TurnErrorClass::Failed, "fatal");
    agent.status = crate::agents::AgentStatus::Failed;
    agent.turn_started_at = Some(ts(1_000));
    assert!(!resume_gate_recovered(&runtime, &agent, ts(6_000)));
}

#[test]
fn exact_qwen_cache_does_not_arm_session_resume_controls() {
    let (_dir, runtime) = temp_runtime();
    write_rate_limits_cache(
        &runtime,
        &RateLimitsCache {
            entries: [(
                crate::agents::account::AccountUsageKey::new(
                    crate::ids::LoginKey::default_for(crate::ids::AgentKind::new_unchecked("qwen")),
                    crate::agents::ProviderAccountScope::sub_provider("alibaba", "international"),
                ),
                crate::agents::RateLimitCacheEntry {
                    reset_spotted_at_ms: None,
                    scope: crate::agents::ProviderAccountScope::sub_provider(
                        "alibaba",
                        "international",
                    ),
                    account_key: Some("opaque-fingerprint".to_owned()),
                    limits: AgentRateLimits {
                        windows: vec![window(20, 9_000)],
                    },
                    bound_limits: None,
                    pending: Vec::new(),
                    unknown_since_ms: None,
                },
            )]
            .into_iter()
            .collect(),
            ..Default::default()
        },
    );
    assert!(
        ProviderCapacity::read(
            &runtime,
            &crate::ids::LoginKey::default_for(crate::ids::AgentKind::new_unchecked("qwen"))
        )
        .is_none()
    );
    assert!(
        ProviderCapacity::read_all(&runtime, &crate::agents::RoomLoginSet::native()).is_empty()
    );
}

fn park_path(runtime: &RuntimePaths) -> PathBuf {
    park_record_path(runtime, &AgentKind::new_unchecked("claude"), &"sess".into())
}

#[test]
fn park_cache_path_preserves_existing_name() {
    let (_dir, runtime) = temp_runtime();

    assert_eq!(
        park_path(&runtime)
            .file_name()
            .and_then(|name| name.to_str()),
        Some("auto-continue.4a8d94f232e55a6a0879ba0858b59241.json")
    );
}

fn agent(activity: i64) -> AgentState {
    let mut agent = crate::sidebar::test_support::root_agent("claude", "sess", None);
    agent.name = None;
    agent.kind_ordinal = None;
    agent.last_seen = ts(activity);
    agent.last_activity = ts(activity);
    agent.registered_at = Some(ts(activity));
    agent
}

fn parked_agent(activity: i64, error_at: i64, class: TurnErrorClass, label: &str) -> AgentState {
    let mut agent = agent(activity);
    agent.context = Some(AgentContext {
        model_context_limits: None,
        last_cache_write: None,
        recorded_request_at: None,
        unstopped_rest_at: None,
        post_compaction_estimate: None,
        source: "claude".to_owned(),
        session_name: None,
        session_preview: None,
        model_id: None,
        model_display_name: None,
        model_provider: None,
        sub_provider: None,
        effort: None,
        fast: None,
        permission_mode: None,
        request_retry: None,
        thinking_enabled: None,
        output_style: None,
        vim_mode: None,
        agent_version: None,
        exceeds_200k_tokens: None,
        cost: None,
        tokens: None,
        rate_limits: None,
        pr: None,
        account: None,
        turn_opened_by: Vec::new(),
        turn_error: Some(AgentTurnError {
            model: None,
            ended_turn: false,
            class,
            at: ts(error_at),
            label: Some(label.to_owned()),
            refill_at: None,
        }),
        settle: None,
        permission_settle: None,
        wait_observed_at: None,
        wait_released_at: None,
        observed_at: ts(error_at),
    });
    agent
}

fn folded_hook_frames(
    runtime: &RuntimePaths,
    kind: &str,
    hooks: &[(&str, Value, i64)],
) -> SidebarSnapshot {
    let definition = crate::agents::definition_by_kind(kind).expect("registered provider");
    let mut events = Vec::new();
    let mut activity: Option<AgentActivity> = None;
    for (name, payload, at) in hooks {
        let decoded = definition
            .decode_hook(name, payload, &std::collections::BTreeMap::new())
            .expect("decode hook");
        let tool_used = decoded.lifecycle().is_some_and(|observation| {
            observation.parent_agent_id.is_none()
                && matches!(observation.signal, LifecycleSignal::ToolUsed { .. })
        });
        if let Some(observation) = decoded.lifecycle() {
            let mut event = EventEnvelope::agent_lifecycle(
                runtime.workspace_id.clone(),
                "test",
                kind,
                *name,
                observation,
            );
            event.timestamp = ts(*at);
            events.push(event);
        }
        if decoded.records_progress() {
            activity = Some(AgentActivity {
                kind: AgentKind::new_unchecked(kind),
                agent_id: "sess".into(),
                at: ts(*at),
                tool_at: if tool_used {
                    Some(ts(*at))
                } else {
                    activity.as_ref().and_then(|touch| touch.tool_at)
                },
                repeat: None,
                running_tool: None,
                running_tool_at: None,
            });
        } else if tool_used && let Some(touch) = activity.as_mut() {
            touch.tool_at = Some(ts(*at));
        }
    }
    SidebarSnapshot::build(
        runtime.workspace_id.clone(),
        events,
        ts(hooks.last().unwrap().2 + 1),
    )
    .with_agent_activity(&activity.into_iter().collect::<Vec<_>>())
}

#[test]
fn launched_child_arms_and_fires_resume_but_native_child_does_not() {
    let (_dir, runtime) = temp_runtime();
    let path = park_path(&runtime);
    let capacity = ProviderCapacity::from_windows(vec![window(100, 5_000)]);
    write_rate_limits_cache(
        &runtime,
        &RateLimitsCache {
            entries: [(
                crate::ids::LoginKey::default_for(AgentKind::new_unchecked("claude")).into(),
                crate::agents::RateLimitCacheEntry {
                    limits: AgentRateLimits {
                        windows: vec![window(100, 5_000)],
                    },
                    ..Default::default()
                },
            )]
            .into_iter()
            .collect(),
            ..Default::default()
        },
    );
    for (class, expected) in [
        (
            TurnErrorClass::PausedRateLimit,
            ParkKind::RateLimit {
                deadline: ts(5_000),
            },
        ),
        (
            TurnErrorClass::PausedOverloaded,
            ParkKind::Overloaded {
                overloaded_at: ts(1_010),
            },
        ),
    ] {
        let mut child = parked_agent(1_000, 1_010, class, "provider park");
        child.parent_agent_id = Some("parent".into());
        child.parent_agent_kind = Some(child.kind.clone());
        child.launch_depth = Some(1);
        assert_eq!(
            resume_park(&child, Some(&capacity), ts(2_000)),
            Some(expected)
        );
        let mut snapshot = SidebarSnapshot::build_with_agents(
            runtime.workspace_id.clone(),
            vec![child.clone()],
            ts(2_000),
        );
        let config = ResumeConfig {
            auto_continue: true,
            ..ResumeConfig::default()
        };
        resume_parked(
            |_| false,
            None,
            &snapshot,
            &runtime,
            &crate::agents::RoomLoginSet::native(),
            &config,
        );
        let armed = read_park(&path).expect("launched child park armed");
        assert_eq!(armed.last_nudge_at, None);
        snapshot.now = ts(6_000);
        fire_if_due(
            &child,
            &path,
            FireContext {
                snapshot: &snapshot,
                runtime: &runtime,
                now: snapshot.now,
                text: "continue",
                config: &config,
                resume_messages: &[],
            },
        );
        assert_eq!(read_park(&path), Some(armed));
        snapshot.agent_panes = vec![live_pane()].into();
        fire_if_due(
            &child,
            &path,
            FireContext {
                snapshot: &snapshot,
                runtime: &runtime,
                now: snapshot.now,
                text: "continue",
                config: &config,
                resume_messages: &[],
            },
        );
        assert_eq!(read_park(&path).unwrap().last_nudge_at, Some(ts(6_000)));
        remove_park(&path);
        child.launch_depth = None;
        assert_eq!(resume_park(&child, Some(&capacity), ts(2_000)), None);
        let native = SidebarSnapshot::build_with_agents(
            runtime.workspace_id.clone(),
            vec![child],
            ts(2_000),
        );
        resume_parked(
            |_| false,
            None,
            &native,
            &runtime,
            &crate::agents::RoomLoginSet::native(),
            &config,
        );
        assert_eq!(read_park(&path), None);
    }
}

#[test]
fn provider_limit_parks_arm_from_capacity_and_overload_arms_without_it() {
    let capacity = ProviderCapacity::from_windows(vec![
        window(100, 5_000),
        RateLimitWindow {
            duration_mins: Some(7 * 24 * 60),
            ..window(100, 9_000)
        },
    ]);
    for class in [
        TurnErrorClass::PausedRateLimit,
        TurnErrorClass::PausedSpendLimit,
    ] {
        assert_eq!(
            resume_park(
                &parked_agent(1_000, 1_010, class, "provider limit"),
                Some(&capacity),
                ts(2_000),
            ),
            Some(ParkKind::RateLimit {
                deadline: ts(9_000)
            })
        );
    }
    assert_eq!(
        resume_park(
            &parked_agent(1_000, 1_010, TurnErrorClass::PausedOverloaded, "overloaded",),
            None,
            ts(2_000),
        ),
        Some(ParkKind::Overloaded {
            overloaded_at: ts(1_010)
        })
    );
}

#[test]
fn provider_limit_does_not_arm_without_spent_future_reset() {
    let agent = parked_agent(
        1_000,
        1_010,
        TurnErrorClass::PausedRateLimit,
        "provider limit",
    );
    assert_eq!(resume_park(&agent, None, ts(2_000)), None);
    for capacity in [
        ProviderCapacity::from_windows(vec![window(99, 5_000)]),
        ProviderCapacity::from_windows(vec![window(100, 1_500)]),
        ProviderCapacity::default(),
    ] {
        assert_eq!(resume_park(&agent, Some(&capacity), ts(2_000)), None);
    }
}

fn live_pane() -> PaneAgent {
    PaneAgent {
        checkout: None,
        root_lane: false,
        lane: None,
        kind: AgentKind::new_unchecked("claude"),
        kind_ordinal: None,
        name: None,
        name_explicit: false,
        profile: None,
        role: None,
        channel: None,
        agent_id: Some("sess".into()),
        pane_id: PaneId::from_parts(MuxName::Tmux, "%1"),
        pane_pid: None,
        worktree_path: None,
        worktree_branch: None,
    }
}

#[test]
fn arm_park_carries_or_resets_retry_state() {
    for (name, prior, kind, activity, expected) in [
        (
            "rate limit arms with deadline",
            None,
            ParkKind::RateLimit {
                deadline: ts(5_000),
            },
            1_000,
            rate_record(5_000, 1_000, None, 0),
        ),
        (
            "overloaded arms with activity",
            None,
            ParkKind::Overloaded {
                overloaded_at: ts(1_500),
            },
            1_000,
            overloaded_record(1_500, 1_000, None, 0),
        ),
        (
            "steady park keeps retry state",
            Some(overloaded_record(1_500, 1_000, Some(4_000), 3)),
            ParkKind::Overloaded {
                overloaded_at: ts(1_500),
            },
            1_000,
            overloaded_record(1_500, 1_000, Some(4_000), 3),
        ),
        (
            "regressed activity keeps baseline",
            Some(rate_record(5_000, 1_000, Some(5_000), 3)),
            ParkKind::RateLimit {
                deadline: ts(6_000),
            },
            900,
            rate_record(6_000, 1_000, Some(5_000), 3),
        ),
        (
            "new activity resets retry state",
            Some(overloaded_record(1_500, 1_000, Some(4_000), 3)),
            ParkKind::RateLimit {
                deadline: ts(9_000),
            },
            8_000,
            rate_record(9_000, 8_000, None, 0),
        ),
        (
            "new class resets retry state",
            Some(rate_record(5_000, 1_000, Some(5_000), 4)),
            ParkKind::Overloaded {
                overloaded_at: ts(1_500),
            },
            1_000,
            overloaded_record(1_500, 1_000, None, 0),
        ),
    ] {
        let (_dir, runtime) = temp_runtime();
        let path = park_path(&runtime);
        if let Some(prior) = prior {
            write_park(&path, &prior);
        }
        arm_park(&path, kind, ts(activity));
        assert_eq!(read_park(&path), Some(expected), "{name}");
    }
}

#[test]
fn still_parked_tracks_frozen_activity() {
    let record = rate_record(5_000, 1_000, None, 0);
    assert!(still_parked(&record, ts(900)));
    assert!(still_parked(&record, ts(1_000)));
    assert!(!still_parked(&record, ts(1_200)));
}

#[test]
fn only_day_budget_parks_arm_a_resume_deadline() {
    let (_dir, runtime) = temp_runtime();
    let path = park_path(&runtime);
    let mut budgeted = agent(1_000);
    budgeted.budget_park = Some(crate::agents::BudgetPark {
        cap_usd: 5.0,
        spend_usd: 5.25,
        window: crate::agents::BudgetWindow::Day,
        at: ts(1_000),
        scope: crate::agents::BudgetScope::Agent,
        account_kind: None,
        resets_at: Some(ts(5_000)),
        reset_window: None,
    });
    let snapshot = SidebarSnapshot::build_with_agents(
        runtime.workspace_id.clone(),
        vec![budgeted.clone()],
        ts(4_000),
    );
    resume_parked(
        |_| false,
        None,
        &snapshot,
        &runtime,
        &crate::agents::RoomLoginSet::native(),
        &ResumeConfig {
            auto_continue: true,
            ..ResumeConfig::default()
        },
    );
    assert!(read_park(&path).is_some_and(|record| {
        matches!(record.kind, ParkKind::Budget { deadline } if deadline == ts(5_000))
    }));

    remove_park(&path);
    budgeted.budget_park = Some(crate::agents::BudgetPark {
        window: crate::agents::BudgetWindow::Session,
        resets_at: None,
        ..budgeted.budget_park.expect("day park")
    });
    let snapshot =
        SidebarSnapshot::build_with_agents(runtime.workspace_id.clone(), vec![budgeted], ts(4_000));
    resume_parked(
        |_| false,
        None,
        &snapshot,
        &runtime,
        &crate::agents::RoomLoginSet::native(),
        &ResumeConfig {
            auto_continue: true,
            ..ResumeConfig::default()
        },
    );
    assert!(read_park(&path).is_none());
}

fn daily_scope_snapshot(
    runtime: &RuntimePaths,
    scope: &crate::harness::budget::DailyBudgetScope,
    parked_at: Timestamp,
    now: Timestamp,
    spend: f64,
) -> (crate::config::MachineConfig, SidebarSnapshot) {
    use crate::agents::spending::{
        ProviderSpendingCache, SpendWindow, write_provider_spending_cache,
    };
    use crate::harness::budget::{
        BudgetParkStamp, BudgetScopeState, DailyBudgetLedger, DailyBudgetScope,
    };

    let cap_config = match scope {
        DailyBudgetScope::Fleet => "[harness]\nbudget = \"5/day\"",
        DailyBudgetScope::Account(_) => "[accounts.budget]\nclaude = \"5/day\"",
    };
    let config: crate::config::MachineConfig = toml::from_str(&format!(
        "timezone = \"America/New_York\"\n[resume]\nauto_continue = true\n{cap_config}"
    ))
    .expect("config");
    let parked = Some(BudgetParkStamp {
        at_cost: 6.0,
        at: parked_at,
    });
    match scope {
        DailyBudgetScope::Fleet => {
            write_temp_then_rename_cache(&runtime.lane_path("budget.fleet-park.json"), &parked)
        }
        DailyBudgetScope::Account(key) => write_temp_then_rename_cache(
            &runtime.shared_account_budget_ledger(&key.to_string()),
            &DailyBudgetLedger {
                parked,
                ..Default::default()
            },
        ),
    }
    .expect("scope ledger");
    let mut interrupted = agent(parked_at.as_second());
    interrupted.status = AgentStatus::Idle;
    write_temp_then_rename_cache(
        &runtime.lane_path("budget.scopes.json"),
        &BudgetScopeState {
            last_interrupt_at: [("claude:sess".to_owned(), parked_at)].into(),
            ..Default::default()
        },
    )
    .expect("scope state");
    let cutoff = now
        .to_zoned_datetime(config.time_zone())
        .start_of_day()
        .expect("day start")
        .timestamp()
        .as_second() as u64;
    let mut snapshot =
        SidebarSnapshot::build_with_agents(runtime.workspace_id.clone(), vec![interrupted], now);
    snapshot.agent_panes = vec![live_pane()].into();
    snapshot.fleet_day_spend_epoch_secs = Some(cutoff);
    snapshot.fleet_day_spend_usd = Some(spend);
    write_provider_spending_cache(
        &runtime.shared_provider_spending_path(),
        &ProviderSpendingCache {
            day_cutoff_secs: cutoff,
            day_by_login: [(
                "claude@default".parse().expect("pool"),
                SpendWindow {
                    usd: spend,
                    ..Default::default()
                },
            )]
            .into(),
            ..Default::default()
        },
    );
    (config, snapshot)
}

fn daily_scope_resumes_at_window_turn(scope: crate::harness::budget::DailyBudgetScope) {
    let (_dir, runtime) = temp_runtime();
    let parked_at: Timestamp = "2026-06-02T03:59:00Z".parse().expect("parked");
    let now: Timestamp = "2026-06-02T04:00:00Z".parse().expect("local midnight");
    let (config, mut snapshot) = daily_scope_snapshot(&runtime, &scope, parked_at, now, 0.25);

    crate::harness::budget::project_parks(|_| false, &mut snapshot, &runtime, None, &config);
    resume_parked(
        |_| false,
        None,
        &snapshot,
        &runtime,
        &crate::agents::RoomLoginSet::native(),
        &config.resume,
    );
    assert_eq!(
        read_park(&park_path(&runtime)).and_then(|record| record.last_nudge_at),
        Some(now),
        "the prior window's park must fire before enforcement clears it"
    );
    crate::harness::budget::enforce(
        |_| false,
        &snapshot,
        &runtime,
        None,
        &config,
        snapshot
            .fleet_day_spend_usd
            .zip(snapshot.fleet_day_spend_epoch_secs),
    );
    assert_eq!(read_park(&park_path(&runtime)), None);
    assert_eq!(scope.read_ledger(&runtime, None).parked, None);
}

#[test]
fn fleet_day_budget_resumes_at_stamped_window_end() {
    daily_scope_resumes_at_window_turn(crate::harness::budget::DailyBudgetScope::Fleet);
}

#[test]
fn account_day_budget_resumes_at_stamped_window_end() {
    daily_scope_resumes_at_window_turn(crate::harness::budget::DailyBudgetScope::Account(
        "claude@default".parse().expect("pool"),
    ));
}

#[test]
fn account_day_budget_reset_reaches_every_room_but_an_early_raise_does_not() {
    account_budget_reset_reaches_every_room_but_an_early_raise_does_not(
        crate::agents::BudgetWindow::Day,
    );
}

#[test]
fn account_month_budget_reset_reaches_every_room_but_an_early_raise_does_not() {
    account_budget_reset_reaches_every_room_but_an_early_raise_does_not(
        crate::agents::BudgetWindow::Month,
    );
}

fn account_budget_reset_reaches_every_room_but_an_early_raise_does_not(
    window: crate::agents::BudgetWindow,
) {
    use crate::agents::spending::{read_provider_spending_cache, write_provider_spending_cache};
    use crate::harness::budget::{DailyBudgetScope, enforce, project_parks};

    let (parked_at, reset, raised_cap) = match window {
        crate::agents::BudgetWindow::Day => {
            ("2026-06-02T03:59:00Z", "2026-06-02T04:00:00Z", "10/day")
        }
        crate::agents::BudgetWindow::Month => {
            ("2026-10-31T23:59:00Z", "2026-11-01T00:00:00Z", "10/month")
        }
        _ => unreachable!("only account day and month caps are tested"),
    };
    let parked_at: Timestamp = parked_at.parse().expect("parked");
    let reset: Timestamp = reset.parse().expect("window reset");
    for raised in [false, true] {
        let (dir, room_a) = temp_runtime();
        let room_b = RuntimePaths::under(
            WorkspaceId::from_project_root(&dir.path().join("other-room")),
            dir.path(),
        )
        .expect("second room");
        room_b.ensure_dirs().expect("second room dirs");
        let scope = DailyBudgetScope::Account("claude@default".parse().expect("pool"));
        let setup = |runtime: &RuntimePaths| {
            if window == crate::agents::BudgetWindow::Month {
                monthly_scope_snapshot(runtime, parked_at, parked_at, true)
            } else {
                daily_scope_snapshot(runtime, &scope, parked_at, parked_at, 6.0)
            }
        };
        let (mut config, mut snapshot_a) = setup(&room_a);
        let (_, mut snapshot_b) = setup(&room_b);
        for (runtime, snapshot) in [(&room_a, &mut snapshot_a), (&room_b, &mut snapshot_b)] {
            project_parks(|_| false, snapshot, runtime, None, &config);
            resume_parked(
                |_| false,
                None,
                snapshot,
                runtime,
                &crate::agents::RoomLoginSet::native(),
                &config.resume,
            );
            assert_eq!(read_park(&park_path(runtime)).unwrap().last_nudge_at, None);
        }

        let now = if raised {
            config
                .accounts
                .budget
                .insert("claude".into(), raised_cap.parse().expect("raised cap"));
            ts(parked_at.as_second() + 1)
        } else {
            let mut provider =
                read_provider_spending_cache(&room_a.shared_provider_spending_path());
            provider.day_cutoff_secs = reset.as_second() as u64;
            provider.day_by_login.clear();
            provider.month_cutoff_secs = reset.as_second() as u64;
            provider.month_by_login.clear();
            write_provider_spending_cache(&room_a.shared_provider_spending_path(), &provider);
            reset
        };
        snapshot_a.now = now;
        snapshot_b.now = now;
        project_parks(|_| false, &mut snapshot_a, &room_a, None, &config);
        resume_parked(
            |_| false,
            None,
            &snapshot_a,
            &room_a,
            &crate::agents::RoomLoginSet::native(),
            &config.resume,
        );
        let first_nudge = read_park(&park_path(&room_a)).and_then(|record| record.last_nudge_at);
        enforce(
            |_| false,
            &snapshot_a,
            &room_a,
            None,
            &config,
            snapshot_a
                .fleet_day_spend_usd
                .zip(snapshot_a.fleet_day_spend_epoch_secs),
        );
        assert!(scope.read_ledger(&room_b, None).parked.is_none());
        project_parks(|_| false, &mut snapshot_b, &room_b, None, &config);
        assert!(snapshot_b.agents[0].budget_park.is_none());
        resume_parked(
            |_| false,
            None,
            &snapshot_b,
            &room_b,
            &crate::agents::RoomLoginSet::native(),
            &config.resume,
        );
        let second_nudge = read_park(&park_path(&room_b)).and_then(|record| record.last_nudge_at);
        let expected = (!raised).then_some(now);
        assert_eq!((first_nudge, second_nudge), (expected, expected));
        if raised {
            assert!(read_park(&park_path(&room_b)).is_none());
        }
    }
}

fn monthly_scope_snapshot(
    runtime: &RuntimePaths,
    parked_at: Timestamp,
    now: Timestamp,
    current_publication: bool,
) -> (crate::config::MachineConfig, SidebarSnapshot) {
    use crate::agents::spending::{
        read_provider_spending_cache, utc_month_start_secs, write_provider_spending_cache,
    };
    let scope =
        crate::harness::budget::DailyBudgetScope::Account("claude@default".parse().unwrap());
    let (mut config, snapshot) = daily_scope_snapshot(runtime, &scope, parked_at, now, 6.0);
    config.timezone = Some("Asia/Tokyo".into());
    config
        .accounts
        .budget
        .insert("claude".into(), "5/month".parse().unwrap());
    let mut provider = read_provider_spending_cache(&runtime.shared_provider_spending_path());
    provider.day_cutoff_secs = now
        .to_zoned_datetime(config.time_zone())
        .start_of_day()
        .unwrap()
        .timestamp()
        .as_second() as u64;
    provider.month_by_login = provider.day_by_login.clone();
    provider.month_cutoff_secs =
        utc_month_start_secs(if current_publication { now } else { parked_at }.as_second() as u64)
            .unwrap();
    write_provider_spending_cache(&runtime.shared_provider_spending_path(), &provider);
    (config, snapshot)
}

#[test]
fn month_turn_fires_continue_before_stale_publication_lifts_the_park() {
    let (_dir, runtime) = temp_runtime();
    let parked_at: Timestamp = "2026-10-31T23:59:00Z".parse().unwrap();
    let now: Timestamp = "2026-11-01T00:00:05Z".parse().unwrap();
    let (config, mut snapshot) = monthly_scope_snapshot(&runtime, parked_at, now, false);
    crate::harness::budget::project_parks(|_| false, &mut snapshot, &runtime, None, &config);
    resume_parked(
        |_| false,
        None,
        &snapshot,
        &runtime,
        &crate::agents::RoomLoginSet::native(),
        &config.resume,
    );
    let record = read_park(&park_path(&runtime)).expect("month resume record");
    assert_eq!(record.last_nudge_at, Some(now));
    assert_eq!(record.kind.reason(), "budget_month_reset");
    crate::harness::budget::enforce(
        |_| false,
        &snapshot,
        &runtime,
        None,
        &config,
        snapshot
            .fleet_day_spend_usd
            .zip(snapshot.fleet_day_spend_epoch_secs),
    );
    assert_eq!(read_park(&park_path(&runtime)), None);
    let scope =
        crate::harness::budget::DailyBudgetScope::Account("claude@default".parse().unwrap());
    assert!(scope.read_ledger(&runtime, None).parked.is_none());
}

#[test]
fn exhausted_new_month_restamps_and_fires_at_most_once() {
    let (_dir, runtime) = temp_runtime();
    let parked_at: Timestamp = "2026-10-31T23:59:00Z".parse().unwrap();
    let now: Timestamp = "2026-11-01T00:00:05Z".parse().unwrap();
    let (config, mut snapshot) = monthly_scope_snapshot(&runtime, parked_at, now, true);
    crate::harness::budget::project_parks(|_| false, &mut snapshot, &runtime, None, &config);
    resume_parked(
        |_| false,
        None,
        &snapshot,
        &runtime,
        &crate::agents::RoomLoginSet::native(),
        &config.resume,
    );
    crate::harness::budget::enforce(
        |_| false,
        &snapshot,
        &runtime,
        None,
        &config,
        snapshot
            .fleet_day_spend_usd
            .zip(snapshot.fleet_day_spend_epoch_secs),
    );
    let scope =
        crate::harness::budget::DailyBudgetScope::Account("claude@default".parse().unwrap());
    let stamp = scope.read_ledger(&runtime, None).parked.unwrap().at;
    snapshot.now = ts(now.as_second() + 121);
    crate::harness::budget::project_parks(|_| false, &mut snapshot, &runtime, None, &config);
    resume_parked(
        |_| false,
        None,
        &snapshot,
        &runtime,
        &crate::agents::RoomLoginSet::native(),
        &config.resume,
    );
    let reset = snapshot.agents[0].budget_park.as_ref().unwrap().resets_at;
    let record = read_park(&park_path(&runtime)).unwrap();
    assert_eq!(
        (stamp, reset, record.last_nudge_at, record.retries),
        (
            now,
            Some("2026-12-01T00:00:00Z".parse().unwrap()),
            Some(now),
            1
        )
    );
}

#[test]
fn binding_month_cap_delays_fleet_day_resume_until_the_last_reset() {
    use crate::disk::atomic::write_temp_then_rename_cache;
    use crate::harness::budget::{BudgetParkStamp, enforce, project_parks};
    let (_dir, runtime) = temp_runtime();
    let parked_at: Timestamp = "2026-10-31T14:59:00Z".parse().unwrap();
    let day_reset: Timestamp = "2026-10-31T15:00:00Z".parse().unwrap();
    let month_reset: Timestamp = "2026-11-01T00:00:00Z".parse().unwrap();
    let (mut config, mut snapshot) = monthly_scope_snapshot(&runtime, parked_at, parked_at, true);
    config.harness.budget = Some("5/day".parse().unwrap());
    snapshot.fleet_day_spend_epoch_secs = Some(
        parked_at
            .to_zoned_datetime(config.time_zone())
            .start_of_day()
            .unwrap()
            .timestamp()
            .as_second() as u64,
    );
    write_temp_then_rename_cache(
        &runtime.lane_path("budget.fleet-park.json"),
        &Some(BudgetParkStamp {
            at: parked_at,
            at_cost: 6.0,
        }),
    )
    .unwrap();
    enforce(
        |_| false,
        &snapshot,
        &runtime,
        None,
        &config,
        snapshot
            .fleet_day_spend_usd
            .zip(snapshot.fleet_day_spend_epoch_secs),
    );
    snapshot.now = day_reset;
    project_parks(|_| false, &mut snapshot, &runtime, None, &config);
    let park = snapshot.agents[0].budget_park.as_ref().unwrap();
    assert_eq!(park.scope, crate::agents::BudgetScope::Fleet);
    assert_eq!(park.resets_at, Some(month_reset));
    resume_parked(
        |_| false,
        None,
        &snapshot,
        &runtime,
        &crate::agents::RoomLoginSet::native(),
        &config.resume,
    );
    let record = read_park(&park_path(&runtime)).unwrap();
    assert_eq!(record.last_nudge_at, None);
    snapshot.now = month_reset;
    project_parks(|_| false, &mut snapshot, &runtime, None, &config);
    resume_parked(
        |_| false,
        None,
        &snapshot,
        &runtime,
        &crate::agents::RoomLoginSet::native(),
        &config.resume,
    );
    let record = read_park(&park_path(&runtime)).unwrap();
    assert_eq!(record.last_nudge_at, Some(month_reset));
    assert_eq!(record.kind.reason(), "budget_month_reset");
}

#[test]
fn raised_month_cap_does_not_swallow_a_fleet_day_reset() {
    use crate::agents::spending::{read_provider_spending_cache, write_provider_spending_cache};
    use crate::harness::budget::{BudgetParkStamp, enforce, project_parks};

    let parked_at: Timestamp = "2026-10-31T14:59:00Z".parse().unwrap();
    let day_reset: Timestamp = "2026-10-31T15:00:00Z".parse().unwrap();
    let month_reset: Timestamp = "2026-11-01T00:00:00Z".parse().unwrap();
    for stale in [false, true] {
        let (_dir, runtime) = temp_runtime();
        let (mut config, mut snapshot) =
            monthly_scope_snapshot(&runtime, parked_at, parked_at, true);
        config.harness.budget = Some("5/day".parse().unwrap());
        snapshot.fleet_day_spend_epoch_secs = Some(
            parked_at
                .to_zoned_datetime(config.time_zone())
                .start_of_day()
                .unwrap()
                .timestamp()
                .as_second() as u64,
        );
        write_temp_then_rename_cache(
            &runtime.lane_path("budget.fleet-park.json"),
            &Some(BudgetParkStamp {
                at: parked_at,
                at_cost: 6.0,
            }),
        )
        .unwrap();
        enforce(
            |_| false,
            &snapshot,
            &runtime,
            None,
            &config,
            snapshot
                .fleet_day_spend_usd
                .zip(snapshot.fleet_day_spend_epoch_secs),
        );
        config
            .accounts
            .budget
            .insert("claude".into(), "10/month".parse().unwrap());
        snapshot.now = day_reset;
        snapshot.fleet_day_spend_epoch_secs = Some(day_reset.as_second() as u64);
        snapshot.fleet_day_spend_usd = Some(0.25);
        if stale {
            let mut provider =
                read_provider_spending_cache(&runtime.shared_provider_spending_path());
            provider.month_cutoff_secs = 0;
            write_provider_spending_cache(&runtime.shared_provider_spending_path(), &provider);
        }
        project_parks(|_| false, &mut snapshot, &runtime, None, &config);
        resume_parked(
            |_| false,
            None,
            &snapshot,
            &runtime,
            &crate::agents::RoomLoginSet::native(),
            &config.resume,
        );
        let record = read_park(&park_path(&runtime)).unwrap();
        enforce(
            |_| false,
            &snapshot,
            &runtime,
            None,
            &config,
            snapshot
                .fleet_day_spend_usd
                .zip(snapshot.fleet_day_spend_epoch_secs),
        );
        let park = snapshot.agents[0].budget_park.as_ref().unwrap();
        assert_eq!(record.last_nudge_at, (!stale).then_some(day_reset));
        assert_eq!(park.scope, crate::agents::BudgetScope::Fleet);
        assert_eq!(
            park.resets_at,
            Some(if stale { month_reset } else { day_reset })
        );
    }
}

#[test]
fn daily_scope_over_cap_after_rollover_restamps_and_does_not_resume_twice() {
    use crate::harness::budget::{DailyBudgetScope, enforce, project_parks};

    let parked_at: Timestamp = "2026-06-02T03:59:00Z".parse().expect("parked");
    let now: Timestamp = "2026-06-02T04:00:00Z".parse().expect("local midnight");
    let next_reset: Timestamp = "2026-06-03T04:00:00Z".parse().expect("next midnight");
    let mut actual = Vec::new();
    for scope in [
        DailyBudgetScope::Fleet,
        DailyBudgetScope::Account("claude@default".parse().expect("pool")),
    ] {
        let (_dir, runtime) = temp_runtime();
        let (config, mut snapshot) = daily_scope_snapshot(&runtime, &scope, parked_at, now, 6.0);
        project_parks(|_| false, &mut snapshot, &runtime, None, &config);
        resume_parked(
            |_| false,
            None,
            &snapshot,
            &runtime,
            &crate::agents::RoomLoginSet::native(),
            &config.resume,
        );
        enforce(
            |_| false,
            &snapshot,
            &runtime,
            None,
            &config,
            snapshot
                .fleet_day_spend_usd
                .zip(snapshot.fleet_day_spend_epoch_secs),
        );
        let stamped_at = scope.read_ledger(&runtime, None).parked.expect("park").at;

        snapshot.now = ts(now.as_second() + 121);
        project_parks(|_| false, &mut snapshot, &runtime, None, &config);
        resume_parked(
            |_| false,
            None,
            &snapshot,
            &runtime,
            &crate::agents::RoomLoginSet::native(),
            &config.resume,
        );
        let reset = snapshot.agents[0]
            .budget_park
            .as_ref()
            .expect("park")
            .resets_at;
        let record = read_park(&park_path(&runtime)).expect("resume record");
        actual.push((stamped_at, reset, record.last_nudge_at, record.retries));
    }
    assert_eq!(actual, vec![(now, Some(next_reset), Some(now), 1); 2]);
}

#[test]
fn daily_scope_armed_deadline_matches_projection_after_rollover() {
    use crate::harness::budget::{DailyBudgetScope, enforce, project_parks};

    let parked_at: Timestamp = "2026-06-01T20:00:00Z".parse().expect("parked");
    let now: Timestamp = "2026-06-02T03:59:00Z".parse().expect("before midnight");
    let reset: Timestamp = "2026-06-02T04:00:00Z".parse().expect("local midnight");
    let mut actual = Vec::new();
    for scope in [
        DailyBudgetScope::Fleet,
        DailyBudgetScope::Account("claude@default".parse().expect("pool")),
    ] {
        let (_dir, runtime) = temp_runtime();
        let (config, mut snapshot) = daily_scope_snapshot(&runtime, &scope, parked_at, now, 6.0);
        enforce(
            |_| false,
            &snapshot,
            &runtime,
            None,
            &config,
            snapshot
                .fleet_day_spend_usd
                .zip(snapshot.fleet_day_spend_epoch_secs),
        );
        let record = read_park(&park_path(&runtime)).expect("armed record");
        snapshot.now = reset;
        project_parks(|_| false, &mut snapshot, &runtime, None, &config);
        actual.push((
            record.kind,
            snapshot.agents[0]
                .budget_park
                .as_ref()
                .expect("park")
                .resets_at,
        ));
    }
    assert_eq!(
        actual,
        vec![(ParkKind::Budget { deadline: reset }, Some(reset)); 2]
    );
}

#[test]
fn fire_if_due_keeps_records_when_activity_regresses() {
    let (_dir, runtime) = temp_runtime();
    let path = park_path(&runtime);
    let record = rate_record(5_000, 1_000, None, 0);
    write_park(&path, &record);
    let snapshot = SidebarSnapshot::build_with_agents(
        runtime.workspace_id.clone(),
        vec![agent(900)],
        ts(4_000),
    );
    let config = ResumeConfig::default();
    fire_if_due(
        &snapshot.agents[0],
        &path,
        FireContext {
            snapshot: &snapshot,
            runtime: &runtime,
            now: ts(4_000),
            text: "continue",
            config: &config,
            resume_messages: &[],
        },
    );
    assert_eq!(read_park(&path), Some(record.clone()));

    let mut due_snapshot = SidebarSnapshot::build_with_agents(
        runtime.workspace_id.clone(),
        vec![agent(1_000)],
        ts(6_000),
    );
    fire_if_due(
        &due_snapshot.agents[0],
        &path,
        FireContext {
            snapshot: &due_snapshot,
            runtime: &runtime,
            now: ts(6_000),
            text: "continue",
            config: &config,
            resume_messages: &[],
        },
    );
    assert_eq!(read_park(&path), Some(record.clone()));

    due_snapshot.agent_panes = vec![live_pane()].into();
    fire_if_due(
        &due_snapshot.agents[0],
        &path,
        FireContext {
            snapshot: &due_snapshot,
            runtime: &runtime,
            now: ts(6_000),
            text: "",
            config: &config,
            resume_messages: &[],
        },
    );
    assert_eq!(read_park(&path), Some(record.clone()));

    struct FailDetachedGuard;
    impl Drop for FailDetachedGuard {
        fn drop(&mut self) {
            crate::child_process::FAIL_DETACHED_RIMZ.set(false);
        }
    }
    {
        crate::child_process::FAIL_DETACHED_RIMZ.set(true);
        let _fail = FailDetachedGuard;
        fire_if_due(
            &due_snapshot.agents[0],
            &path,
            FireContext {
                snapshot: &due_snapshot,
                runtime: &runtime,
                now: ts(6_000),
                text: "continue",
                config: &config,
                resume_messages: &[],
            },
        );
    }
    assert_eq!(read_park(&path), Some(record));

    fire_if_due(
        &due_snapshot.agents[0],
        &path,
        FireContext {
            snapshot: &due_snapshot,
            runtime: &runtime,
            now: ts(6_000),
            text: "continue",
            config: &config,
            resume_messages: &[],
        },
    );
    let nudged = rate_record(5_000, 1_000, Some(6_000), 1);
    assert_eq!(read_park(&path), Some(nudged.clone()));

    fire_if_due(
        &due_snapshot.agents[0],
        &path,
        FireContext {
            snapshot: &due_snapshot,
            runtime: &runtime,
            now: ts(6_060),
            text: "continue",
            config: &config,
            resume_messages: &[],
        },
    );
    assert_eq!(read_park(&path), Some(nudged));
}

#[test]
fn nudge_due_truth_table() {
    for (name, record, attempts, now, backoff, max_retries, expected) in [
        (
            "rate limit waits before deadline",
            rate_record(5_000, 1_000, None, 0),
            0,
            4_999,
            &[][..],
            10,
            false,
        ),
        (
            "rate limit fires at deadline",
            rate_record(5_000, 1_000, None, 0),
            0,
            5_000,
            &[][..],
            10,
            true,
        ),
        (
            "rate limit recent nudge throttles",
            rate_record(5_000, 1_000, Some(5_000), 1),
            1,
            5_060,
            &[][..],
            10,
            false,
        ),
        (
            "rate limit retry interval elapses",
            rate_record(5_000, 1_000, Some(5_000), 1),
            1,
            5_200,
            &[][..],
            10,
            true,
        ),
        (
            "rate limit cap stops nudges",
            rate_record(5_000, 1_000, Some(5_000), 0),
            3,
            9_000,
            &[][..],
            3,
            false,
        ),
        (
            "rate limit under cap can retry",
            rate_record(5_000, 1_000, Some(5_000), 99),
            2,
            5_200,
            &[][..],
            3,
            true,
        ),
        (
            "first overload waits from park time",
            overloaded_record(1_000, 100, None, 0),
            0,
            1_059,
            &[60, 120, 180],
            10,
            false,
        ),
        (
            "first overload fires after backoff",
            overloaded_record(1_000, 100, None, 0),
            0,
            1_060,
            &[60, 120, 180],
            10,
            true,
        ),
        (
            "second overload waits on backoff",
            overloaded_record(1_000, 100, Some(1_060), 1),
            1,
            1_179,
            &[60, 120, 180],
            10,
            false,
        ),
        (
            "second overload fires after backoff",
            overloaded_record(1_000, 100, Some(1_060), 1),
            1,
            1_180,
            &[60, 120, 180],
            10,
            true,
        ),
        (
            "later overload waits on last backoff",
            overloaded_record(1_000, 100, Some(1_180), 2),
            2,
            1_359,
            &[60, 120, 180],
            10,
            false,
        ),
        (
            "later overload fires after last backoff",
            overloaded_record(1_000, 100, Some(1_180), 2),
            2,
            1_360,
            &[60, 120, 180],
            10,
            true,
        ),
        (
            "overload cap stops nudges",
            overloaded_record(1_000, 100, Some(1_000), 0),
            10,
            9_000,
            &[60, 120, 180],
            10,
            false,
        ),
        (
            "overload under cap can retry",
            overloaded_record(1_000, 100, Some(1_000), 9),
            9,
            1_180,
            &[60, 120, 180],
            10,
            true,
        ),
        (
            "evidenced attempt cap stops nudges",
            rate_record(5_000, 1_000, Some(5_000), 0),
            3,
            6_000,
            &[][..],
            3,
            false,
        ),
    ] {
        assert_eq!(
            due(&record, attempts, now, backoff, max_retries),
            expected,
            "{name}"
        );
    }
}

#[test]
fn stalled_stream_park_uses_default_three_minute_retry() {
    let (_dir, runtime) = temp_runtime();
    let path = park_path(&runtime);
    let label = "API Error: Response stalled mid-stream. The response above may be incomplete.";
    let config = ResumeConfig {
        auto_continue: true,
        ..ResumeConfig::default()
    };
    assert_eq!(config.auto_continue_text, "continue");
    let snapshot_at = |now| {
        let mut snapshot = SidebarSnapshot::build_with_agents(
            runtime.workspace_id.clone(),
            vec![parked_agent(
                100,
                1_000,
                TurnErrorClass::PausedOverloaded,
                label,
            )],
            ts(now),
        );
        snapshot.now = ts(now);
        snapshot.agent_panes = vec![live_pane()].into();
        snapshot
    };

    resume_parked(
        |_| false,
        None,
        &snapshot_at(1_179),
        &runtime,
        &crate::agents::RoomLoginSet::native(),
        &config,
    );
    assert_eq!(
        read_park(&path),
        Some(overloaded_record(1_000, 100, None, 0))
    );

    resume_parked(
        |_| false,
        None,
        &snapshot_at(1_180),
        &runtime,
        &crate::agents::RoomLoginSet::native(),
        &config,
    );
    assert_eq!(
        read_park(&path),
        Some(overloaded_record(1_000, 100, Some(1_180), 1))
    );
}

#[test]
fn turn_ended_waiting_permission_only_nudges_auto_mode() {
    for mode in [
        None,
        Some(crate::agents::PermissionMode::Ask),
        Some(crate::agents::PermissionMode::Auto),
    ] {
        let (_dir, runtime) = temp_runtime();
        let mut agent = parked_agent(100, 1_000, TurnErrorClass::PausedOverloaded, "at capacity");
        agent.kind = AgentKind::new_unchecked("codex");
        agent.mode = mode;
        agent.status = AgentStatus::Waiting;
        agent.waiting_since = Some(agent.last_activity);
        agent.open_ask = Some(crate::agents::OpenAsk {
            extra_questions: 0,
            id: crate::ids::AskId::new(),
            kind: crate::agents::AskKind::Permission,
            detail: Some("shell: cargo test".to_owned()),
            native_key: None,
            since: agent.last_activity,
            granted_mode: None,
            permission_tool: None,
            plan_excerpt: None,
        });
        agent
            .context
            .as_mut()
            .unwrap()
            .turn_error
            .as_mut()
            .unwrap()
            .ended_turn = true;
        let path = park_record_path(&runtime, &agent.kind, &agent.agent_id);
        let mut pane = live_pane();
        pane.kind = agent.kind.clone();
        let mut snapshot = SidebarSnapshot::build_with_agents(
            runtime.workspace_id.clone(),
            vec![agent],
            ts(1_180),
        );
        snapshot.agent_panes = vec![pane].into();
        let config = ResumeConfig {
            auto_continue: true,
            ..Default::default()
        };

        resume_parked(
            |_| false,
            None,
            &snapshot,
            &runtime,
            &crate::agents::RoomLoginSet::native(),
            &config,
        );
        let record = read_park(&path).expect("the provider pause arms a park");
        let auto = mode == Some(crate::agents::PermissionMode::Auto);
        assert_eq!(record.last_nudge_at, auto.then_some(ts(1_180)), "{mode:?}");
        assert_eq!(record.retries, u32::from(auto), "{mode:?}");
    }
}

#[test]
fn model_limit_waits_for_scoped_reset() {
    for model in [
        "claude-fable-5-1",
        "claude-fable-5-1-20260801",
        "claude-opus-4-8",
    ] {
        let (_dir, runtime) = temp_runtime();
        write_recovered_window(&runtime);
        let mut cache =
            crate::agents::account::read_rate_limits_cache(&RateLimitsCache::shared_path(&runtime));
        let mut scoped = window(100, 7_500);
        scoped.observed_at = Some(ts(5_995));
        scoped.scope = Some(crate::agents::RateLimitWindowScope {
            id: "model:fable".to_owned(),
            label: "Fable".to_owned(),
        });
        cache
            .entries
            .values_mut()
            .next()
            .unwrap()
            .limits
            .windows
            .push(scoped);
        write_rate_limits_cache(&runtime, &cache);
        let mut agent = parked_agent(1_000, 5_300, TurnErrorClass::PausedRateLimit, "Fable limit");
        agent.model = Some(model.to_owned());
        let mut snapshot = SidebarSnapshot::build_with_agents(
            runtime.workspace_id.clone(),
            vec![agent],
            ts(6_000),
        );
        snapshot.agent_panes = vec![live_pane()].into();
        let config = ResumeConfig {
            auto_continue: true,
            ..ResumeConfig::default()
        };
        resume_parked(
            |_| false,
            None,
            &snapshot,
            &runtime,
            &crate::agents::RoomLoginSet::native(),
            &config,
        );
        if model == "claude-opus-4-8" {
            assert_eq!(
                read_park(&park_path(&runtime)),
                Some(rate_record(6_000, 1_000, None, 0))
            );
            assert!(resume_gate_recovered(
                &runtime,
                &snapshot.agents[0],
                ts(6_000)
            ));
            snapshot.now = ts(6_300);
            resume_parked(
                |_| false,
                None,
                &snapshot,
                &runtime,
                &crate::agents::RoomLoginSet::native(),
                &config,
            );
            assert_eq!(
                read_park(&park_path(&runtime)),
                Some(rate_record(6_000, 1_000, Some(6_300), 1))
            );
            continue;
        }
        assert_eq!(
            read_park(&park_path(&runtime)),
            Some(rate_record(7_500, 1_000, None, 0))
        );
        assert!(!resume_gate_recovered(
            &runtime,
            &snapshot.agents[0],
            ts(6_000)
        ));
        snapshot.now = ts(7_500);
        assert!(resume_gate_recovered(
            &runtime,
            &snapshot.agents[0],
            snapshot.now
        ));
        resume_parked(
            |_| false,
            None,
            &snapshot,
            &runtime,
            &crate::agents::RoomLoginSet::native(),
            &config,
        );
        assert_eq!(
            read_park(&park_path(&runtime)),
            Some(rate_record(7_500, 1_000, None, 0))
        );
        snapshot.now = ts(7_800);
        resume_parked(
            |_| false,
            None,
            &snapshot,
            &runtime,
            &crate::agents::RoomLoginSet::native(),
            &config,
        );
        assert_eq!(
            read_park(&park_path(&runtime)),
            Some(rate_record(7_500, 1_000, Some(7_800), 1))
        );
    }
}

#[test]
fn limit_replies_preserve_pacing_and_retry_cap() {
    let (_dir, runtime) = temp_runtime();
    write_recovered_window(&runtime);
    let config = ResumeConfig {
        auto_continue: true,
        auto_continue_max_retries: 3,
        ..ResumeConfig::default()
    };
    let mut messages = vec![resume_message(100, MessageStatus::Delivered, 800)];
    let mut nudges = Vec::new();
    let mut activity = 1_000;
    for now in 6_000..6_600 {
        let mut agent = parked_agent(
            activity,
            activity + 1,
            TurnErrorClass::PausedRateLimit,
            "usage limit",
        );
        agent.user_turn_started_at = Some(ts(activity));
        let mut snapshot =
            SidebarSnapshot::build_with_agents(runtime.workspace_id.clone(), vec![agent], ts(now));
        snapshot.agent_panes = vec![live_pane()].into();
        snapshot.resume_outcomes = Some(messages.clone().into());
        resume_parked(
            |_| false,
            None,
            &snapshot,
            &runtime,
            &crate::agents::RoomLoginSet::native(),
            &config,
        );
        if read_park(&park_path(&runtime))
            .is_some_and(|record| record.last_nudge_at == Some(ts(now)))
        {
            assert!(
                nudges.last().is_none_or(|previous| now - previous >= 120),
                "limit reply bypassed pacing at {now}"
            );
            assert!(nudges.len() < 3, "limit reply reset the retry cap");
            nudges.push(now);
            messages.push(resume_message(
                nudges.len() as u64,
                MessageStatus::Delivered,
                now,
            ));
            snapshot.resume_outcomes = Some(messages.clone().into());
            activity = now + 1;
            let before_in_flight = read_park(&park_path(&runtime)).unwrap();
            std::sync::Arc::make_mut(&mut snapshot.agents)[0].status = AgentStatus::Running;
            std::sync::Arc::make_mut(&mut snapshot.agents)[0].last_activity = ts(activity);
            std::sync::Arc::make_mut(&mut snapshot.agents)[0].user_turn_started_at =
                Some(ts(activity));
            snapshot.now = ts(activity);
            assert!(
                snapshot.agents[0]
                    .displayed_turn_error(snapshot.now)
                    .is_none()
            );
            resume_parked(
                |_| false,
                None,
                &snapshot,
                &runtime,
                &crate::agents::RoomLoginSet::native(),
                &config,
            );
            assert_eq!(
                read_park(&park_path(&runtime)),
                Some(before_in_flight),
                "in-flight turn changed the park"
            );
        }
        if now == 6_599 {
            assert!(
                exhausted_parks(
                    |_| false,
                    None,
                    &snapshot.agents,
                    &messages,
                    &runtime,
                    &config
                )
                .contains(&(
                    snapshot.agents[0].kind.clone(),
                    snapshot.agents[0].agent_id.clone()
                ))
            );
            let record = read_park(&park_path(&runtime)).unwrap();
            assert_eq!(record.attempts_since, Some(ts(1_000)));
            assert_eq!(record.retries, 3);
            std::sync::Arc::make_mut(&mut snapshot.agents)[0].context = None;
            std::sync::Arc::make_mut(&mut snapshot.agents)[0].status = AgentStatus::Idle;
            std::sync::Arc::make_mut(&mut snapshot.agents)[0].last_activity = ts(now);
            resume_parked(
                |_| false,
                None,
                &snapshot,
                &runtime,
                &crate::agents::RoomLoginSet::native(),
                &config,
            );
            assert!(read_park(&park_path(&runtime)).is_none());
        }
    }
    assert_eq!(nudges, vec![6_300, 6_420, 6_540]);
    write_recovered_window_read_at(&runtime, 7_002);
    let mut agent = parked_agent(7_000, 7_001, TurnErrorClass::PausedRateLimit, "usage limit");
    agent.user_turn_started_at = Some(ts(7_000));
    let mut snapshot =
        SidebarSnapshot::build_with_agents(runtime.workspace_id.clone(), vec![agent], ts(7_001));
    snapshot.agent_panes = vec![live_pane()].into();
    snapshot.resume_outcomes = Some(messages.into());
    for now in [7_001, 7_301] {
        snapshot.now = ts(now);
        resume_parked(
            |_| false,
            None,
            &snapshot,
            &runtime,
            &crate::agents::RoomLoginSet::native(),
            &config,
        );
    }
    assert_eq!(
        read_park(&park_path(&runtime)).unwrap().last_nudge_at,
        Some(ts(7_301))
    );
    assert_eq!(
        read_park(&park_path(&runtime)).unwrap().attempts_since,
        None
    );
}

#[test]
fn nudged_turn_real_progress_clears_park_and_starts_fresh_allowance() {
    for (settled_status, recovered, message_status) in [
        (AgentStatus::Idle, true, MessageStatus::Sent),
        (AgentStatus::Waiting, false, MessageStatus::Delivered),
    ] {
        let (_dir, runtime) = temp_runtime();
        let path = park_path(&runtime);
        if recovered {
            write_recovered_window(&runtime);
        }
        let config = ResumeConfig {
            auto_continue: true,
            auto_continue_max_retries: 3,
            ..ResumeConfig::default()
        };
        let logins = crate::agents::RoomLoginSet::native();
        write_park(&path, &rate_record(5_000, 1_000, None, 0));
        let mut snapshot = SidebarSnapshot::build_with_agents(
            runtime.workspace_id.clone(),
            vec![parked_agent(
                1_000,
                1_001,
                TurnErrorClass::PausedRateLimit,
                "usage limit",
            )],
            ts(6_000),
        );
        snapshot.agent_panes = vec![live_pane()].into();
        resume_parked(|_| false, None, &snapshot, &runtime, &logins, &config);
        let nudged = read_park(&path).unwrap();
        assert_eq!(nudged.last_nudge_at, Some(ts(6_000)));
        assert_eq!(nudged.retries, 1);
        snapshot.resume_outcomes = Some([resume_message(1, message_status, 6_000)].into());

        std::sync::Arc::make_mut(&mut snapshot.agents)[0].last_activity = ts(6_001);
        std::sync::Arc::make_mut(&mut snapshot.agents)[0].user_turn_started_at = Some(ts(6_001));
        snapshot.now = ts(6_001);
        assert_eq!(snapshot.agents[0].status, AgentStatus::Running);
        assert!(
            snapshot.agents[0]
                .displayed_turn_error(snapshot.now)
                .is_none()
        );
        resume_parked(|_| false, None, &snapshot, &runtime, &logins, &config);
        assert_eq!(
            read_park(&path),
            Some(nudged),
            "in-flight turn lost its park"
        );

        std::sync::Arc::make_mut(&mut snapshot.agents)[0].status = settled_status;
        std::sync::Arc::make_mut(&mut snapshot.agents)[0].last_activity = ts(6_100);
        snapshot.now = ts(6_100);
        assert!(
            snapshot.agents[0]
                .displayed_turn_error(snapshot.now)
                .is_none()
        );
        resume_parked(|_| false, None, &snapshot, &runtime, &logins, &config);
        assert!(read_park(&path).is_none(), "real progress kept the park");

        write_recovered_window_read_at(&runtime, 7_002);
        std::sync::Arc::make_mut(&mut snapshot.agents)[0] =
            parked_agent(7_000, 7_001, TurnErrorClass::PausedRateLimit, "usage limit");
        std::sync::Arc::make_mut(&mut snapshot.agents)[0].user_turn_started_at = Some(ts(7_000));
        snapshot.now = ts(7_001);
        resume_parked(|_| false, None, &snapshot, &runtime, &logins, &config);
        assert_eq!(read_park(&path).unwrap().last_nudge_at, None);
        snapshot.now = ts(7_301);
        resume_parked(|_| false, None, &snapshot, &runtime, &logins, &config);
        let fresh = read_park(&path).unwrap();
        assert_eq!(fresh.attempts_since, None);
        assert_eq!(fresh.parked_at_activity, ts(7_000));
        assert_eq!(fresh.last_nudge_at, Some(ts(7_301)));
        assert_eq!(fresh.retries, 1);
    }
}

#[test]
fn overload_replies_preserve_backoff_and_retry_cap() {
    let (_dir, runtime) = temp_runtime();
    let path = park_path(&runtime);
    let config = ResumeConfig {
        auto_continue: true,
        auto_continue_max_retries: 3,
        ..ResumeConfig::default()
    };
    let logins = crate::agents::RoomLoginSet::native();
    let mut messages = Vec::new();
    let mut nudges = Vec::new();
    let mut activity = 100;
    let mut error_at = 1_000;
    for now in (1_000..=2_100).step_by(10) {
        let mut agent = parked_agent(
            activity,
            error_at,
            TurnErrorClass::PausedOverloaded,
            "overloaded",
        );
        agent.user_turn_started_at = Some(ts(activity));
        let mut snapshot =
            SidebarSnapshot::build_with_agents(runtime.workspace_id.clone(), vec![agent], ts(now));
        snapshot.agent_panes = vec![live_pane()].into();
        snapshot.resume_outcomes = Some(messages.clone().into());
        resume_parked(|_| false, None, &snapshot, &runtime, &logins, &config);
        let record = read_park(&path).unwrap();
        if record.last_nudge_at == Some(ts(now)) {
            assert!(nudges.len() < 3, "overload reply reset the retry cap");
            nudges.push(now);
            assert_eq!(
                record.retries,
                nudges.len() as u32,
                "overload reply reset the backoff index"
            );
            messages.push(resume_message(
                nudges.len() as u64,
                MessageStatus::Delivered,
                now,
            ));
            snapshot.resume_outcomes = Some(messages.clone().into());
            activity = now + 1;
            std::sync::Arc::make_mut(&mut snapshot.agents)[0].last_activity = ts(activity);
            std::sync::Arc::make_mut(&mut snapshot.agents)[0].user_turn_started_at =
                Some(ts(activity));
            snapshot.now = ts(activity);
            assert!(
                snapshot.agents[0]
                    .displayed_turn_error(snapshot.now)
                    .is_none()
            );
            resume_parked(|_| false, None, &snapshot, &runtime, &logins, &config);
            assert_eq!(
                read_park(&path),
                Some(record),
                "in-flight overload turn lost its park"
            );
            error_at = activity + 1;
        } else if !nudges.is_empty() {
            assert_eq!(record.attempts_since, Some(ts(100)));
            assert_eq!(record.parked_at_activity, ts(activity));
            assert_eq!(record.retries, nudges.len() as u32);
            assert_eq!(record.last_nudge_at, nudges.last().copied().map(ts));
        }
        if now == 2_100 {
            assert!(
                exhausted_parks(
                    |_| false,
                    None,
                    &snapshot.agents,
                    &messages,
                    &runtime,
                    &config
                )
                .contains(&(
                    snapshot.agents[0].kind.clone(),
                    snapshot.agents[0].agent_id.clone()
                ))
            );
        }
    }
    assert_eq!(nudges, vec![1_180, 1_480, 1_780]);
}

#[test]
fn productive_nudged_turns_start_fresh_allowances_before_limit_stops() {
    for (kind, stopped_status) in [
        ("claude", AgentStatus::Failed),
        ("grok", AgentStatus::Failed),
    ] {
        let (_dir, runtime) = temp_runtime();
        let path = park_record_path(&runtime, &AgentKind::new_unchecked(kind), &"sess".into());
        write_rate_limits_cache(
            &runtime,
            &RateLimitsCache {
                entries: [(
                    crate::ids::LoginKey::default_for(AgentKind::new_unchecked(kind)).into(),
                    crate::agents::account::RateLimitCacheEntry {
                        limits: AgentRateLimits {
                            windows: vec![window(100, 30_000)],
                        },
                        ..Default::default()
                    },
                )]
                .into_iter()
                .collect(),
                ..Default::default()
            },
        );
        let config = ResumeConfig {
            auto_continue: true,
            auto_continue_max_retries: 3,
            ..ResumeConfig::default()
        };
        let logins = crate::agents::RoomLoginSet::native();
        let payload = json!({"session_id": "sess", "sessionId": "sess", "prompt": "continue", "tool_name": "Bash", "toolName": "Bash", "error": "rate_limit"});
        let mut hooks = vec![("UserPromptSubmit", payload.clone(), 1_000)];
        let mut messages = Vec::new();
        write_park(&path, &rate_record(5_000, 1_000, None, 0));
        for (id, nudge_at) in [(1, 6_000), (2, 7_000), (3, 8_000)] {
            let nudged = nudged_record(read_park(&path).unwrap(), ts(nudge_at));
            write_park(&path, &nudged);
            let mut message = resume_message(id, MessageStatus::Delivered, nudge_at);
            message.kind = AgentKind::new_unchecked(kind);
            messages.push(message);
            hooks.push(("UserPromptSubmit", payload.clone(), nudge_at + 1));
            let mut in_flight = folded_hook_frames(&runtime, kind, &hooks);
            in_flight.resume_outcomes = Some(messages.clone().into());
            assert_eq!(in_flight.agents[0].turn_started_at, Some(ts(nudge_at + 1)));
            resume_parked(|_| false, None, &in_flight, &runtime, &logins, &config);
            assert_eq!(read_park(&path), Some(nudged.clone()));

            hooks.push(("PostToolUse", payload.clone(), nudge_at + 100));
            let mut working = folded_hook_frames(&runtime, kind, &hooks);
            working.resume_outcomes = Some(messages.clone().into());
            assert_eq!(working.agents[0].last_tool_at, Some(ts(nudge_at + 100)));
            assert!(working.agents[0].last_activity > working.agents[0].turn_started_at.unwrap());
            resume_parked(|_| false, None, &working, &runtime, &logins, &config);
            assert_eq!(read_park(&path), Some(nudged));

            hooks.push(("StopFailure", payload.clone(), nudge_at + 101));
            let mut stopped = folded_hook_frames(&runtime, kind, &hooks);
            stopped.resume_outcomes = Some(messages.clone().into());
            assert_eq!(stopped.agents[0].status, stopped_status);
            std::sync::Arc::make_mut(&mut stopped.agents)[0].context = parked_agent(
                1_000,
                nudge_at + 101,
                TurnErrorClass::PausedRateLimit,
                "usage limit",
            )
            .context;
            assert!(
                stopped.agents[0]
                    .displayed_turn_error(stopped.now)
                    .is_some()
            );
            resume_parked(|_| false, None, &stopped, &runtime, &logins, &config);
            let fresh = read_park(&path).unwrap();
            assert_eq!(
                fresh.attempts_since, None,
                "productive turn kept the old allowance"
            );
            assert_eq!(fresh.retries, 0, "productive turn kept the old retry state");
            assert_eq!(fresh.last_nudge_at, None);
            assert_eq!(fresh.parked_at_activity, stopped.agents[0].last_activity);
            assert!(
                exhausted_parks(
                    |_| false,
                    None,
                    &stopped.agents,
                    &messages,
                    &runtime,
                    &config
                )
                .is_empty()
            );
        }
    }
}

#[test]
fn tool_reopening_a_nudged_turn_starts_a_fresh_allowance_only_after_the_nudge() {
    for (tool_at, expected_retries) in [(6_000, 2), (6_100, 0)] {
        let (_dir, runtime) = temp_runtime();
        let payload = json!({"sessionId": "sess", "toolName": "write", "error": "server_error"});
        let mut snapshot = folded_hook_frames(
            &runtime,
            "grok",
            &[
                ("UserPromptSubmit", payload.clone(), 1_000),
                (
                    "Stop",
                    json!({"sessionId": "sess", "reason": "end_turn"}),
                    1_001,
                ),
                ("PostToolUse", payload.clone(), tool_at),
                ("StopFailure", payload, tool_at + 1),
            ],
        );
        assert_eq!(snapshot.agents[0].turn_started_at, Some(ts(tool_at)));
        assert_eq!(snapshot.agents[0].last_tool_at, Some(ts(tool_at)));
        std::sync::Arc::make_mut(&mut snapshot.agents)[0].context = parked_agent(
            tool_at,
            tool_at + 1,
            TurnErrorClass::PausedOverloaded,
            "overloaded",
        )
        .context;
        let path = park_record_path(&runtime, &AgentKind::new_unchecked("grok"), &"sess".into());
        write_park(&path, &overloaded_record(1_001, 1_001, Some(6_000), 2));
        let mut message = resume_message(1, MessageStatus::Delivered, 6_000);
        message.kind = AgentKind::new_unchecked("grok");
        snapshot.resume_outcomes = Some([message].into());
        resume_parked(
            |_| false,
            None,
            &snapshot,
            &runtime,
            &crate::agents::RoomLoginSet::native(),
            &ResumeConfig {
                auto_continue: true,
                ..ResumeConfig::default()
            },
        );
        assert_eq!(read_park(&path).unwrap().retries, expected_retries);
    }
}

#[test]
fn in_flight_turn_holds_park_when_resume_message_is_not_visible() {
    let (_dir, runtime) = temp_runtime();
    write_recovered_window(&runtime);
    let record = rate_record(5_000, 1_000, Some(6_000), 1);
    write_park(&park_path(&runtime), &record);
    let snapshot = folded_hook_frames(
        &runtime,
        "claude",
        &[
            (
                "UserPromptSubmit",
                json!({"session_id": "sess", "prompt": "work"}),
                1_000,
            ),
            (
                "UserPromptSubmit",
                json!({"session_id": "sess", "prompt": "continue"}),
                6_001,
            ),
        ],
    );
    assert_eq!(snapshot.agents[0].status, AgentStatus::Running);
    assert!(
        snapshot.agents[0]
            .displayed_turn_error(snapshot.now)
            .is_none()
    );
    let config = ResumeConfig {
        auto_continue: true,
        ..ResumeConfig::default()
    };
    resume_parked(
        |_| false,
        None,
        &snapshot,
        &runtime,
        &crate::agents::RoomLoginSet::native(),
        &config,
    );
    assert_eq!(
        read_park(&park_path(&runtime)),
        Some(record),
        "message visibility gap lost the park"
    );
}

#[test]
fn failed_turn_holds_park_until_its_limit_marker_is_visible() {
    let (_dir, runtime) = temp_runtime();
    let kind = AgentKind::new_unchecked("grok");
    let path = park_record_path(&runtime, &kind, &"sess".into());
    let mut record = rate_record(5_000, 1_000, Some(6_000), 2);
    record.attempts_since = Some(ts(900));
    write_park(&path, &record);
    let payload = json!({"sessionId": "sess", "prompt": "continue", "error": "rate_limit"});
    let mut snapshot = folded_hook_frames(
        &runtime,
        "grok",
        &[
            ("UserPromptSubmit", payload.clone(), 1_000),
            ("UserPromptSubmit", payload.clone(), 6_001),
            ("StopFailure", payload, 6_002),
        ],
    );
    assert_eq!(snapshot.agents[0].status, AgentStatus::Failed);
    assert_eq!(snapshot.agents[0].turn_started_at, Some(ts(6_001)));
    assert_eq!(snapshot.agents[0].last_activity, ts(6_002));
    assert!(
        snapshot.agents[0]
            .displayed_turn_error(snapshot.now)
            .is_none()
    );
    let config = ResumeConfig {
        auto_continue: true,
        ..ResumeConfig::default()
    };
    let mut message = resume_message(1, MessageStatus::Delivered, 6_000);
    message.kind = kind;
    snapshot.resume_outcomes = Some([message].into());
    let logins = crate::agents::RoomLoginSet::native();
    resume_parked(|_| false, None, &snapshot, &runtime, &logins, &config);
    assert_eq!(
        read_park(&path),
        Some(record.clone()),
        "unclassified failed frame lost the park"
    );
    std::sync::Arc::make_mut(&mut snapshot.agents)[0].context =
        parked_agent(1_000, 6_002, TurnErrorClass::PausedRateLimit, "usage limit").context;
    assert!(
        snapshot.agents[0]
            .displayed_turn_error(snapshot.now)
            .is_some()
    );
    resume_parked(|_| false, None, &snapshot, &runtime, &logins, &config);
    record.parked_at_activity = ts(6_002);
    assert_eq!(
        read_park(&path),
        Some(record),
        "bare failed reply lost the attempt anchor"
    );
}

#[test]
fn bare_limit_replies_preserve_allowances_from_folded_provider_hooks() {
    for (kind, start_hook, stop_hook, error, stopped_status) in [
        (
            "claude",
            "UserPromptSubmit",
            "StopFailure",
            json!("rate_limit"),
            AgentStatus::Failed,
        ),
        (
            "claude",
            "UserPromptSubmit",
            "Stop",
            json!(true),
            AgentStatus::Failed,
        ),
        (
            "grok",
            "UserPromptSubmit",
            "StopFailure",
            json!("rate_limit"),
            AgentStatus::Failed,
        ),
        (
            "qwen",
            "UserPromptSubmit",
            "StopFailure",
            json!("rate_limit"),
            AgentStatus::Failed,
        ),
        (
            "kimi",
            "UserPromptSubmit",
            "StopFailure",
            json!("rate_limit"),
            AgentStatus::Failed,
        ),
        (
            "codex",
            "UserPromptSubmit",
            "Stop",
            json!(true),
            AgentStatus::Failed,
        ),
        (
            "copilot",
            "userPromptSubmitted",
            "errorOccurred",
            json!("rate limit exceeded"),
            AgentStatus::Running,
        ),
    ] {
        let (_dir, runtime) = temp_runtime();
        let path = park_record_path(&runtime, &AgentKind::new_unchecked(kind), &"sess".into());
        let mut payload = json!({"prompt": "continue", "error": error, "recoverable": false});
        let camel_case = matches!(kind, "grok" | "copilot");
        payload[if camel_case {
            "sessionId"
        } else {
            "session_id"
        }] = json!("sess");
        payload[if camel_case { "toolName" } else { "tool_name" }] = json!("Bash");
        let mut snapshot = folded_hook_frames(
            &runtime,
            kind,
            &[
                (start_hook, payload.clone(), 1_000),
                (
                    if kind == "copilot" {
                        "postToolUse"
                    } else {
                        "PostToolUse"
                    },
                    payload.clone(),
                    1_001,
                ),
                (start_hook, payload.clone(), 6_001),
                (stop_hook, payload, 6_002),
            ],
        );
        assert_eq!(
            snapshot.agents[0].status, stopped_status,
            "{kind} {stop_hook} mapping"
        );
        assert_eq!(snapshot.agents[0].turn_started_at, Some(ts(6_001)));
        assert_eq!(snapshot.agents[0].last_tool_at, Some(ts(1_001)));
        if stopped_status == AgentStatus::Failed {
            assert!(snapshot.agents[0].last_activity > snapshot.agents[0].turn_started_at.unwrap());
        }
        std::sync::Arc::make_mut(&mut snapshot.agents)[0].context =
            parked_agent(1_000, 6_002, TurnErrorClass::PausedRateLimit, "usage limit").context;
        let record = rate_record(5_000, 1_000, Some(6_000), 2);
        write_park(&path, &record);
        let mut message = resume_message(1, MessageStatus::Delivered, 6_000);
        message.kind = AgentKind::new_unchecked(kind);
        snapshot.resume_outcomes = Some([message].into());
        let config = ResumeConfig {
            auto_continue: true,
            ..ResumeConfig::default()
        };
        resume_parked(
            |_| false,
            None,
            &snapshot,
            &runtime,
            &crate::agents::RoomLoginSet::native(),
            &config,
        );
        let mut rebased = record;
        rebased.attempts_since = Some(ts(1_000));
        rebased.parked_at_activity = snapshot.agents[0].last_activity;
        assert_eq!(
            read_park(&path),
            Some(rebased),
            "{kind} bare reply started a fresh allowance"
        );
    }
}

#[test]
fn background_wake_bare_limit_reply_keeps_episode_anchor() {
    let (_dir, runtime) = temp_runtime();
    let payload = json!({"session_id": "sess", "prompt": "continue", "tool_name": "Bash"});
    let mut snapshot = folded_hook_frames(
        &runtime,
        "claude",
        &[
            ("UserPromptSubmit", payload.clone(), 1_000),
            ("PostToolUse", payload.clone(), 1_001),
            (
                "Stop",
                json!({"session_id": "sess", "background_tasks": [{"id": "task", "status": "running"}]}),
                1_500,
            ),
            ("UserPromptSubmit", payload, 6_001),
            (
                "StopFailure",
                json!({"session_id": "sess", "error": "rate_limit"}),
                6_002,
            ),
        ],
    );
    assert_eq!(snapshot.agents[0].status, AgentStatus::Failed);
    assert_eq!(snapshot.agents[0].turn_started_at, Some(ts(1_000)));
    assert_eq!(snapshot.agents[0].last_tool_at, Some(ts(1_001)));
    assert_eq!(snapshot.agents[0].last_activity, ts(6_002));
    std::sync::Arc::make_mut(&mut snapshot.agents)[0].context =
        parked_agent(1_500, 6_002, TurnErrorClass::PausedRateLimit, "usage limit").context;
    let mut record = rate_record(5_000, 1_500, Some(6_000), 2);
    record.attempts_since = Some(ts(900));
    write_park(&park_path(&runtime), &record);
    let config = ResumeConfig {
        auto_continue: true,
        ..ResumeConfig::default()
    };
    snapshot.resume_outcomes = Some([resume_message(1, MessageStatus::Delivered, 6_000)].into());
    resume_parked(
        |_| false,
        None,
        &snapshot,
        &runtime,
        &crate::agents::RoomLoginSet::native(),
        &config,
    );
    record.parked_at_activity = ts(6_002);
    assert_eq!(
        read_park(&park_path(&runtime)),
        Some(record),
        "pre-nudge tools reset the allowance after a background wake"
    );
}

#[test]
fn recovered_budget_fires_due_rate_limit_record_before_clearing() {
    let (_dir, runtime) = temp_runtime();
    let path = park_path(&runtime);
    write_park(&path, &rate_record(5_000, 1_000, None, 0));
    write_recovered_window(&runtime);
    let mut snapshot = SidebarSnapshot::build_with_agents(
        runtime.workspace_id.clone(),
        vec![parked_agent(
            1_000,
            5_990,
            TurnErrorClass::PausedRateLimit,
            "You've hit your usage limit",
        )],
        ts(6_000),
    );
    snapshot.now = ts(6_000);
    snapshot.agent_panes = vec![live_pane()].into();
    resume_parked(
        |_| false,
        None,
        &snapshot,
        &runtime,
        &crate::agents::RoomLoginSet::native(),
        &ResumeConfig {
            auto_continue: true,
            auto_continue_max_retries: 3,
            ..ResumeConfig::default()
        },
    );
    assert_eq!(
        read_park(&path),
        Some(rate_record(5_000, 1_000, Some(6_000), 1))
    );
}

#[test]
fn recovered_budget_rearms_a_lost_limit_park() {
    let (_dir, runtime) = temp_runtime();
    let path = park_path(&runtime);
    write_recovered_window(&runtime);
    let resume = |now: i64, config: &ResumeConfig| {
        let mut snapshot = SidebarSnapshot::build_with_agents(
            runtime.workspace_id.clone(),
            vec![parked_agent(
                1_000,
                5_990,
                TurnErrorClass::PausedRateLimit,
                "You've hit your usage limit",
            )],
            ts(now),
        );
        snapshot.now = ts(now);
        snapshot.agent_panes = vec![live_pane()].into();
        resume_parked(
            |_| false,
            None,
            &snapshot,
            &runtime,
            &crate::agents::RoomLoginSet::native(),
            config,
        );
        read_park(&path)
    };
    assert_eq!(resume(6_000, &ResumeConfig::default()), None);
    let enabled = ResumeConfig {
        auto_continue: true,
        auto_continue_max_retries: 3,
        ..ResumeConfig::default()
    };
    assert_eq!(
        resume(6_000, &enabled),
        Some(rate_record(6_000, 1_000, None, 0))
    );
    assert_eq!(
        resume(6_299, &enabled),
        Some(rate_record(6_000, 1_000, None, 0))
    );
    assert_eq!(
        resume(6_300, &enabled),
        Some(rate_record(6_000, 1_000, Some(6_300), 1))
    );
}

#[test]
fn a_stop_naming_its_refill_arms_at_it_and_holds_gate_and_nudge_until_then() {
    let mut stopped = parked_agent(
        1_000,
        5_990,
        TurnErrorClass::PausedRateLimit,
        "Individual quota reached. Resets in 33m30s.",
    );
    let refill_at = |agent: &mut AgentState, at: i64| {
        if let Some(marker) = agent
            .context
            .as_mut()
            .and_then(|context| context.turn_error.as_mut())
        {
            marker.refill_at = Some(ts(at));
        }
    };
    refill_at(&mut stopped, 8_000);

    let mut actual = Vec::new();
    let mut expected = Vec::new();
    for (case, read) in [
        ("no usage read", false),
        ("a 99% read since the stop", true),
    ] {
        let (_dir, runtime) = temp_runtime();
        let path = park_path(&runtime);
        if read {
            write_window_read_at(&runtime, 99, 5_995);
        }
        for now in [6_000, 7_999, 8_000, 8_299, 8_300] {
            let mut snapshot = SidebarSnapshot::build_with_agents(
                runtime.workspace_id.clone(),
                vec![stopped.clone()],
                ts(now),
            );
            snapshot.now = ts(now);
            snapshot.agent_panes = vec![live_pane()].into();
            resume_parked(
                |_| false,
                None,
                &snapshot,
                &runtime,
                &crate::agents::RoomLoginSet::native(),
                &ResumeConfig {
                    auto_continue: true,
                    auto_continue_max_retries: 3,
                    ..ResumeConfig::default()
                },
            );
            actual.push((
                case,
                now,
                resume_gate_recovered(&runtime, &stopped, ts(now)),
                read_park(&path),
            ));
        }
        let held = Some(rate_record(8_000, 1_000, None, 0));
        expected.extend([
            (case, 6_000, false, held.clone()),
            (case, 7_999, false, held.clone()),
            (case, 8_000, true, held.clone()),
            (case, 8_299, true, held),
            (
                case,
                8_300,
                true,
                Some(rate_record(8_000, 1_000, Some(8_300), 1)),
            ),
        ]);
    }
    assert_eq!(actual, expected);

    let deadline = |agent: &AgentState, capacity: &ProviderCapacity| match resume_park(
        agent,
        Some(capacity),
        ts(6_000),
    ) {
        Some(ParkKind::RateLimit { deadline }) => Some(deadline),
        _ => None,
    };
    let spent = ProviderCapacity::from_windows(vec![window(100, 8_500)]);
    refill_at(&mut stopped, 8_000);
    let before_window = deadline(&stopped, &spent);
    refill_at(&mut stopped, 9_000);
    let after_window = deadline(&stopped, &spent);
    assert_eq!(
        (before_window, after_window),
        (Some(ts(8_500)), Some(ts(9_000))),
        "the later of the stated refill and the spent window"
    );
}

#[test]
fn a_passed_stated_refill_opens_the_gate_and_rearms_unless_the_reading_blocks_the_model() {
    let mut stopped = parked_agent(
        1_000,
        5_990,
        TurnErrorClass::PausedRateLimit,
        "Individual quota reached. Resets in 33m30s.",
    );
    if let Some(marker) = stopped
        .context
        .as_mut()
        .and_then(|context| context.turn_error.as_mut())
    {
        marker.refill_at = Some(ts(8_000));
    }
    let unrated = RateLimitWindow {
        used_percentage: None,
        ..window(0, 9_000)
    };
    let spent_unknown_reset = RateLimitWindow {
        resets_at: None,
        ..window(100, 0)
    };
    let mut actual = Vec::new();
    for (case, windows) in [
        ("no window left after a floor", Vec::new()),
        ("a window with no percentage", vec![unrated]),
        ("a spent window, reset unknown", vec![spent_unknown_reset]),
    ] {
        let (_dir, runtime) = temp_runtime();
        let path = park_path(&runtime);
        write_rate_limits_cache(
            &runtime,
            &RateLimitsCache {
                refreshed_at_ms: 0,
                entries: [(
                    crate::ids::LoginKey::default_for(crate::ids::AgentKind::new_unchecked(
                        "claude",
                    ))
                    .into(),
                    crate::agents::account::RateLimitCacheEntry {
                        limits: AgentRateLimits { windows },
                        ..Default::default()
                    },
                )]
                .into_iter()
                .collect(),
                ..Default::default()
            },
        );
        let mut snapshot = SidebarSnapshot::build_with_agents(
            runtime.workspace_id.clone(),
            vec![stopped.clone()],
            ts(8_100),
        );
        snapshot.now = ts(8_100);
        snapshot.agent_panes = vec![live_pane()].into();
        resume_parked(
            |_| false,
            None,
            &snapshot,
            &runtime,
            &crate::agents::RoomLoginSet::native(),
            &ResumeConfig {
                auto_continue: true,
                auto_continue_max_retries: 3,
                ..ResumeConfig::default()
            },
        );
        actual.push((
            case,
            resume_gate_recovered(&runtime, &stopped, ts(8_100)),
            read_park(&path),
        ));
    }
    assert_eq!(
        actual,
        vec![
            (
                "no window left after a floor",
                true,
                Some(rate_record(8_100, 1_000, None, 0))
            ),
            (
                "a window with no percentage",
                true,
                Some(rate_record(8_100, 1_000, None, 0))
            ),
            ("a spent window, reset unknown", false, None),
        ]
    );
}

#[test]
fn a_subsecond_refill_is_never_nudged_in_its_own_second_before_it() {
    let (_dir, runtime) = temp_runtime();
    let refill = ts(8_000) + Duration::from_millis(850);
    let mut stopped = parked_agent(
        1_000,
        5_990,
        TurnErrorClass::PausedRateLimit,
        "Individual quota reached. Resets in 33m30s.",
    );
    stopped.kind = AgentKind::new_unchecked("codex");
    if let Some(marker) = stopped
        .context
        .as_mut()
        .and_then(|context| context.turn_error.as_mut())
    {
        marker.refill_at = Some(refill);
    }
    let path = park_record_path(&runtime, &stopped.kind, &stopped.agent_id);
    let mut pane = live_pane();
    pane.kind = stopped.kind.clone();
    let pass = |now: Timestamp| {
        let mut snapshot = SidebarSnapshot::build_with_agents(
            runtime.workspace_id.clone(),
            vec![stopped.clone()],
            now,
        );
        snapshot.now = now;
        snapshot.agent_panes = vec![pane.clone()].into();
        resume_parked(
            |_| false,
            None,
            &snapshot,
            &runtime,
            &crate::agents::RoomLoginSet::native(),
            &ResumeConfig {
                auto_continue: true,
                auto_continue_max_retries: 3,
                ..ResumeConfig::default()
            },
        );
        read_park(&path).map(|record| (record.last_nudge_at, record.retries))
    };
    let armed = pass(ts(6_000));
    let early = pass(ts(8_000) + Duration::from_millis(100));
    let due = pass(refill);
    assert_eq!(
        (armed, early, due),
        (Some((None, 0)), Some((None, 0)), Some((Some(refill), 1)))
    );
}

#[test]
fn a_self_resuming_agents_limit_fallback_waits_out_its_grace() {
    let budget = |deadline| ParkRecord {
        kind: ParkKind::Budget {
            deadline: ts(deadline),
        },
        ..rate_record(0, 1_000, None, 0)
    };
    let fired = |kind: &str, record: &ParkRecord, now: i64| {
        let (_dir, runtime) = temp_runtime();
        let mut agent = parked_agent(
            1_000,
            4_990,
            TurnErrorClass::PausedRateLimit,
            "You've hit your usage limit",
        );
        agent.kind = AgentKind::new_unchecked(kind);
        let path = park_record_path(&runtime, &agent.kind, &agent.agent_id);
        write_park(&path, record);
        let mut pane = live_pane();
        pane.kind = agent.kind.clone();
        let mut snapshot =
            SidebarSnapshot::build_with_agents(runtime.workspace_id.clone(), vec![agent], ts(now));
        snapshot.agent_panes = vec![pane].into();
        fire_if_due(
            &snapshot.agents[0],
            &path,
            FireContext {
                snapshot: &snapshot,
                runtime: &runtime,
                now: ts(now),
                text: "continue",
                config: &ResumeConfig::default(),
                resume_messages: &[],
            },
        );
        read_park(&path).and_then(|record| record.last_nudge_at) == Some(ts(now))
    };
    let mut actual = Vec::new();
    let mut expected = Vec::new();
    for (kind, record, due_at) in [
        ("claude", rate_record(5_000, 1_000, None, 0), 5_300),
        ("codex", rate_record(5_000, 1_000, None, 0), 5_000),
        ("claude", budget(5_000), 5_000),
    ] {
        for now in [5_000, 5_299, 5_300] {
            actual.push((kind, record.kind.reason(), now, fired(kind, &record, now)));
            expected.push((kind, record.kind.reason(), now, now >= due_at));
        }
    }
    assert_eq!(actual, expected);
}

#[test]
fn a_read_older_than_the_limit_marker_neither_opens_the_gate_nor_arms() {
    let (_dir, runtime) = temp_runtime();
    let path = park_path(&runtime);
    write_recovered_window_read_at(&runtime, 5_000);
    let parked = parked_agent(
        1_000,
        5_990,
        TurnErrorClass::PausedRateLimit,
        "You've hit your usage limit",
    );
    assert!(!resume_gate_recovered(&runtime, &parked, ts(6_000)));
    let mut snapshot =
        SidebarSnapshot::build_with_agents(runtime.workspace_id.clone(), vec![parked], ts(6_000));
    snapshot.now = ts(6_000);
    snapshot.agent_panes = vec![live_pane()].into();
    resume_parked(
        |_| false,
        None,
        &snapshot,
        &runtime,
        &crate::agents::RoomLoginSet::native(),
        &ResumeConfig {
            auto_continue: true,
            auto_continue_max_retries: 3,
            ..ResumeConfig::default()
        },
    );
    assert_eq!(read_park(&path), None);
}

#[test]
fn a_refused_agent_opens_no_gate_and_arms_nothing_even_once_its_record_clears() {
    let (_dir, runtime) = temp_runtime();
    let path = park_path(&runtime);
    write_recovered_window(&runtime);
    let mut parked = parked_agent(
        1_000,
        5_990,
        TurnErrorClass::PausedRateLimit,
        "Claude Fable 5.2 is not available on your plan.",
    );
    parked.model = Some("claude-fable-5-2".to_owned());
    if let Some(error) = parked
        .context
        .as_mut()
        .and_then(|context| context.turn_error.as_mut())
    {
        error.model = parked.model.clone();
    }
    for succeeded_at in [None, Some(ts(5_998))] {
        std::fs::write(
            runtime.shared_model_refusals_path(),
            json!({"logins": {"claude@default": {"fable 5.2": {
                "refused_at": ts(5_990),
                "succeeded_at": succeeded_at,
            }}}})
            .to_string(),
        )
        .unwrap();
        assert!(
            !resume_gate_recovered(&runtime, &parked, ts(6_000)),
            "{succeeded_at:?}"
        );
        let mut snapshot = SidebarSnapshot::build_with_agents(
            runtime.workspace_id.clone(),
            vec![parked.clone()],
            ts(6_000),
        );
        snapshot.now = ts(6_000);
        snapshot.agent_panes = vec![live_pane()].into();
        resume_parked(
            |_| false,
            None,
            &snapshot,
            &runtime,
            &crate::agents::RoomLoginSet::native(),
            &ResumeConfig {
                auto_continue: true,
                auto_continue_max_retries: 3,
                ..ResumeConfig::default()
            },
        );
        assert_eq!(read_park(&path), None, "{succeeded_at:?}");
    }
}

#[test]
fn recovered_budget_clears_a_stale_rate_limit_record() {
    let (_dir, runtime) = temp_runtime();
    let path = park_path(&runtime);
    write_park(&path, &rate_record(5_000, 1_000, Some(5_000), 1));
    write_recovered_window(&runtime);
    let mut snapshot = SidebarSnapshot::build_with_agents(
        runtime.workspace_id.clone(),
        vec![agent(1_000)],
        ts(6_000),
    );
    snapshot.now = ts(6_000);
    resume_parked(
        |_| false,
        None,
        &snapshot,
        &runtime,
        &crate::agents::RoomLoginSet::native(),
        &ResumeConfig {
            auto_continue: true,
            ..ResumeConfig::default()
        },
    );
    assert_eq!(read_park(&path), None);
}

#[test]
fn nudging_records_the_time_and_increments_retries() {
    let nudged = nudged_record(overloaded_record(1_000, 100, None, 2), ts(1_060));
    assert_eq!(nudged.last_nudge_at, Some(ts(1_060)));
    assert_eq!(nudged.retries, 3);
}

fn fire_with_resume_message(status: MessageStatus) -> Option<ParkRecord> {
    let (_dir, runtime) = temp_runtime();
    let path = park_path(&runtime);
    write_park(&path, &rate_record(5_000, 1_000, Some(5_000), 1));
    let mut snapshot = SidebarSnapshot::build_with_agents(
        runtime.workspace_id.clone(),
        vec![parked_agent(
            1_000,
            5_990,
            TurnErrorClass::PausedRateLimit,
            "You've hit your usage limit",
        )],
        ts(6_000),
    );
    snapshot.now = ts(6_000);
    snapshot.agent_panes = vec![live_pane()].into();
    let config = ResumeConfig {
        auto_continue_max_retries: 3,
        ..ResumeConfig::default()
    };
    let messages = [resume_message(1, status, 5_800)];
    fire_if_due(
        &snapshot.agents[0],
        &path,
        FireContext {
            snapshot: &snapshot,
            runtime: &runtime,
            now: ts(6_000),
            text: "continue",
            config: &config,
            resume_messages: &messages,
        },
    );
    read_park(&path)
}

#[test]
fn undelivered_resume_messages_allow_retry_under_cap() {
    for status in [
        MessageStatus::Sent,
        MessageStatus::Queued,
        MessageStatus::Abandoned,
    ] {
        assert_eq!(
            fire_with_resume_message(status),
            Some(rate_record(5_000, 1_000, Some(6_000), 2)),
            "{status:?}"
        );
    }
}

#[test]
fn duplicate_resume_messages_count_as_one_attempt() {
    let agent = parked_agent(
        1_000,
        5_990,
        TurnErrorClass::PausedRateLimit,
        "You've hit your usage limit",
    );
    let record = rate_record(5_000, 1_000, Some(5_000), 0);
    let duplicate = ResumeOutcome {
        status: MessageStatus::TimedOut,
        updated_at: ts(6_100),
        ..resume_message(1, MessageStatus::Queued, 5_900)
    };
    let messages = [
        resume_message(1, MessageStatus::Queued, 5_900),
        duplicate,
        resume_message(2, MessageStatus::Queued, 900),
    ];

    assert_eq!(evidenced_attempts(&messages, &agent, &record), 1);
}

#[test]
fn a_withdrawn_continue_is_neither_an_attempt_nor_a_recent_one() {
    let agent = parked_agent(
        1_000,
        5_990,
        TurnErrorClass::PausedRateLimit,
        "You've hit your usage limit",
    );
    let record = rate_record(5_000, 1_000, Some(5_000), 0);
    let withdrawn = [resume_message(1, MessageStatus::Canceled, 5_950)];
    let typed = [resume_message(1, MessageStatus::TimedOut, 5_950)];

    assert_eq!(evidenced_attempts(&withdrawn, &agent, &record), 0);
    assert!(!recent_resume_attempt(&withdrawn, &agent, ts(6_000)));
    assert_eq!(evidenced_attempts(&typed, &agent, &record), 1);
    assert!(recent_resume_attempt(&typed, &agent, ts(6_000)));
}

#[test]
fn delivered_resume_message_clears_the_park() {
    assert_eq!(fire_with_resume_message(MessageStatus::Delivered), None);
}

#[test]
fn phantom_spawns_never_exhaust_a_park() {
    let (_dir, runtime) = temp_runtime();
    let path = park_path(&runtime);
    let record = rate_record(5_000, 1_000, Some(5_000), 29);
    write_park(&path, &record);
    let snapshot = SidebarSnapshot::build_with_agents(
        runtime.workspace_id.clone(),
        vec![parked_agent(
            1_000,
            5_990,
            TurnErrorClass::PausedRateLimit,
            "You've hit your usage limit",
        )],
        ts(6_000),
    );
    let config = ResumeConfig {
        auto_continue: true,
        auto_continue_max_retries: 13,
        ..ResumeConfig::default()
    };

    assert!(nudge_due(&record, 0, ts(6_000), &config, Duration::ZERO));
    assert!(exhausted_parks(|_| false, None, &snapshot.agents, &[], &runtime, &config).is_empty());
}

#[test]
fn exhausted_resume_attempts_report_actionable_key() {
    let (_dir, runtime) = temp_runtime();
    let path = park_path(&runtime);
    write_park(&path, &rate_record(5_000, 1_000, Some(5_000), 0));
    let snapshot = SidebarSnapshot::build_with_agents(
        runtime.workspace_id.clone(),
        vec![parked_agent(
            1_000,
            5_990,
            TurnErrorClass::PausedRateLimit,
            "You've hit your usage limit",
        )],
        ts(6_000),
    );
    let config = ResumeConfig {
        auto_continue: true,
        auto_continue_max_retries: 3,
        ..ResumeConfig::default()
    };
    let messages = [
        resume_message(1, MessageStatus::TimedOut, 5_900),
        resume_message(2, MessageStatus::Errored, 5_920),
        resume_message(3, MessageStatus::Queued, 5_940),
    ];
    assert!(
        exhausted_parks(
            |_| false,
            None,
            &snapshot.agents,
            &messages,
            &runtime,
            &config
        )
        .contains(&(
            AgentKind::new_unchecked("claude"),
            AgentSessionId::from("sess")
        ))
    );
}

#[test]
fn park_demotion_counts_delivered_outcomes_without_live_messages() {
    let (dir, runtime) = temp_runtime();
    let state = crate::StatePaths::under(runtime.workspace_id.clone(), dir.path()).unwrap();
    let store = crate::Store::open(state, runtime.clone()).unwrap();
    let mut agent = parked_agent(6_001, 6_002, TurnErrorClass::PausedRateLimit, "usage limit");
    agent.user_turn_started_at = Some(ts(6_001));
    let mut record = rate_record(5_000, 6_001, Some(6_000), 0);
    record.attempts_since = Some(ts(1_000));
    write_park(&park_path(&runtime), &record);
    let outcomes = (1..=3)
        .map(|id| ResumeOutcome {
            message_id: resume_message(id, MessageStatus::Delivered, 6_000).message_id,
            kind: agent.kind.clone(),
            agent_id: agent.agent_id.clone(),
            agent_name: agent.name.clone(),
            status: MessageStatus::Delivered,
            enqueued_at: ts(6_000),
            updated_at: ts(6_000),
        })
        .collect::<Vec<_>>();
    let mut config = crate::config::MachineConfig::default();
    config.resume.auto_continue = true;
    config.resume.auto_continue_max_retries = 3;
    let demotion = park_demotion(
        &store,
        &config,
        std::slice::from_ref(&agent),
        &outcomes,
        ts(6_100),
    );
    assert!(demotion.is_spent(&agent, TurnErrorClass::PausedRateLimit));
    config.resume.auto_continue_max_retries = 4;
    let demotion = park_demotion(
        &store,
        &config,
        std::slice::from_ref(&agent),
        &outcomes,
        ts(6_100),
    );
    assert!(!demotion.is_spent(&agent, TurnErrorClass::PausedRateLimit));
    config.resume.auto_continue_max_retries = 3;
    config.resume.auto_continue = false;
    let demotion = park_demotion(
        &store,
        &config,
        std::slice::from_ref(&agent),
        &outcomes,
        ts(6_100),
    );
    assert!(!demotion.is_spent(&agent, TurnErrorClass::PausedRateLimit));
}

#[test]
fn terminal_resume_outcomes_exhaust_park_through_store_projection() {
    let (dir, runtime) = temp_runtime();
    let state =
        crate::StatePaths::under(runtime.workspace_id.clone(), &dir.path().join("state")).unwrap();
    let store = crate::Store::open(state.clone(), runtime.clone()).unwrap();
    let mut agent = parked_agent(6_001, 6_002, TurnErrorClass::PausedRateLimit, "usage limit");
    agent.user_turn_started_at = Some(ts(6_001));
    let mut record = rate_record(5_000, 6_001, Some(5_000), 0);
    record.attempts_since = Some(ts(1_000));
    write_park(&park_path(&runtime), &record);
    let mut config = crate::config::MachineConfig::default();
    config.resume.auto_continue = true;
    config.resume.auto_continue_max_retries = 3;

    for attempt in 1..=3 {
        let mut message = MessageRecord::new(
            runtime.workspace_id.clone(),
            &agent,
            "continue".to_owned(),
            DeliveryGate::Resume,
        );
        message.enqueued_at = ts(2_000 + attempt * 120);
        store.queue_message(&message, "session").unwrap();
        let claimed = store
            .claim_message_for_steer(&message.message_id, Timestamp::now())
            .unwrap()
            .unwrap();
        store.record_sent_batch(&[claimed], "session").unwrap();
        let delivered: Vec<_> = store
            .confirm_delivered_for_card_with(
                agent.card_ref(),
                crate::store::writer::DeliveryAck::TurnStarted { prompt: None },
                None,
                0,
                "session",
                |_, _| {},
            )
            .unwrap()
            .into_iter()
            .flat_map(|batch| batch.records)
            .collect();
        assert_eq!(delivered.len(), 1);
        assert_eq!(delivered[0].status, MessageStatus::Delivered);
        assert!(store.list_messages().unwrap().is_empty());

        let projection = store
            .runtime_projection(crate::store::runtime::RuntimeScope::Runtime)
            .unwrap();
        let demotion = park_demotion(
            &store,
            &config,
            std::slice::from_ref(&agent),
            &projection.resume_outcomes,
            ts(6_100),
        );
        assert_eq!(
            demotion.is_spent(&agent, TurnErrorClass::PausedRateLimit),
            attempt == 3,
            "spent after {attempt} terminal attempts"
        );
        let messages = read_resume_messages(Some(&store), &projection.resume_outcomes);
        assert_eq!(
            nudge_due(
                &record,
                evidenced_attempts(&messages, &agent, &record),
                ts(6_100),
                &config.resume,
                Duration::ZERO
            ),
            attempt != 3,
            "nudge due after {attempt} terminal attempts"
        );
    }
}

#[test]
fn a_ping_the_provider_limit_rejected_never_arms_a_resume() {
    let (_dir, runtime) = temp_runtime();
    write_rate_limits_cache(
        &runtime,
        &RateLimitsCache {
            entries: [(
                crate::ids::LoginKey::default_for(AgentKind::new_unchecked("claude")).into(),
                crate::agents::RateLimitCacheEntry {
                    limits: AgentRateLimits {
                        windows: vec![window(100, 9_000)],
                    },
                    ..Default::default()
                },
            )]
            .into_iter()
            .collect(),
            ..Default::default()
        },
    );
    let ping = "Type: CACHE_KEEPALIVE\nFrom: @rimz\nContent:\nCache keepalive, no action needed.";
    let mut snapshot = folded_hook_frames(
        &runtime,
        "claude",
        &[
            (
                "UserPromptSubmit",
                json!({"session_id": "sess", "prompt": "work"}),
                1_000,
            ),
            ("Stop", json!({"session_id": "sess"}), 1_001),
            (
                "UserPromptSubmit",
                json!({"session_id": "sess", "prompt": ping}),
                4_000,
            ),
            (
                "StopFailure",
                json!({"session_id": "sess", "error": "rate_limit"}),
                4_001,
            ),
        ],
    );
    let agents = std::sync::Arc::make_mut(&mut snapshot.agents);
    assert!(
        !agents[0].ping_turn && agents[0].pinged_at == Some(ts(4_001)),
        "the rejected keepalive's errored end closed its ping turn"
    );
    agents[0].context =
        parked_agent(1_001, 4_001, TurnErrorClass::PausedRateLimit, "rate limit").context;
    snapshot.agent_panes = vec![live_pane()].into();
    let config = ResumeConfig {
        auto_continue: true,
        ..ResumeConfig::default()
    };
    for now in [4_002, 10_000] {
        snapshot.now = ts(now);
        resume_parked(
            |_| false,
            None,
            &snapshot,
            &runtime,
            &crate::agents::RoomLoginSet::native(),
            &config,
        );
        assert_eq!(
            read_park(&park_path(&runtime)),
            None,
            "a rejected ping armed a resume at {now}"
        );
    }
}

#[test]
fn a_park_continue_holds_only_while_its_own_episode_is_on_record() {
    let (_dir, runtime) = temp_runtime();
    let path = park_path(&runtime);
    let kind = AgentKind::new_unchecked("claude");
    let open = |since| park_episode_open(&runtime, &kind, &"sess".into(), ts(since));

    assert!(!open(1_000), "a cleared park withdraws its continue");
    write_park(&path, &rate_record(5_000, 1_000, Some(5_000), 1));
    assert!(open(1_000), "the episode the continue was sent for");
    write_park(&path, &rate_record(9_000, 2_000, None, 0));
    assert!(!open(1_000), "a later park is another episode");
    std::fs::write(&path, b"not a park").unwrap();
    assert!(open(1_000), "an unreadable record holds");
}

#[test]
fn a_request_carries_the_producers_prompt_stamp_and_an_older_one_decodes_without_it() {
    let request = AutoContinueRequest {
        workspace_id: WorkspaceId::from_project_root(std::path::Path::new("/w")),
        kind: AgentKind::new_unchecked("claude"),
        agent_id: AgentSessionId::from("sess"),
        pane_id: PaneId::parse("tmux:%3").unwrap(),
        message_id: None,
        parked_since: "2026-01-02T03:04:05Z".parse().unwrap(),
        text: "continue".to_owned(),
        reason: "overloaded_backoff_retry".to_owned(),
        label: None,
        last_prompt_at: Some(None),
    };
    let round_trip = |request: &AutoContinueRequest| {
        serde_json::from_str::<AutoContinueRequest>(&serde_json::to_string(request).unwrap())
            .unwrap()
            .last_prompt_at
    };
    assert_eq!(
        round_trip(&request),
        Some(None),
        "never prompted stays known"
    );
    let prompted = Some(Some("2026-01-02T03:00:00Z".parse().unwrap()));
    let request = AutoContinueRequest {
        last_prompt_at: prompted,
        ..request
    };
    assert_eq!(round_trip(&request), prompted);
    let mut older = serde_json::to_value(&request).unwrap();
    older.as_object_mut().unwrap().remove("last_prompt_at");
    let older: AutoContinueRequest = serde_json::from_value(older).unwrap();
    assert_eq!(
        older.last_prompt_at, None,
        "an older producer's request decodes"
    );
}

mod refusal_fold {
    use jiff::Timestamp;

    use crate::RuntimePaths;
    use crate::agents::account::{RateLimitCacheEntry, RateLimitsCache};
    use crate::agents::lifecycle::LifecycleSignal;
    use crate::agents::{
        AgentContext, AgentLifecycleObservation, AgentRateLimits, AgentState, AgentStatus,
        AgentTurnError, ModelHold, ModelRefusal, ModelRefusals, ProviderCapacity, RateLimitWindow,
        RoomLoginSet, SanitizedPrompt, TurnErrorClass,
    };
    use crate::harness::auto_continue::CardStatus;
    use crate::ids::{AgentKind, LoginKey, WorkspaceId};
    use crate::store::writer::AgentLifecycleIntent;

    const SENTENCE: &str = "Claude Fable 5.2 is not available on your plan. Switch models with /model to keep working.";

    fn login() -> LoginKey {
        LoginKey::default_for(AgentKind::new_unchecked("claude"))
    }

    struct Fold {
        _dir: tempfile::TempDir,
        store: crate::Store,
        runtime: RuntimePaths,
    }

    impl Fold {
        fn new() -> Self {
            let dir = tempfile::tempdir().unwrap();
            let workspace_id = WorkspaceId::from_project_root(dir.path());
            let paths =
                crate::disk::paths::StatePaths::under(workspace_id.clone(), dir.path()).unwrap();
            let runtime = RuntimePaths::under(workspace_id, dir.path()).unwrap();
            runtime.ensure_dirs().unwrap();
            let store = crate::Store::open(paths, runtime.clone()).unwrap();
            Self {
                _dir: dir,
                store,
                runtime,
            }
        }

        fn append(
            &self,
            session: &str,
            signal: LifecycleSignal,
            prompt: Option<&str>,
            model: &str,
        ) {
            let mut observed = AgentLifecycleObservation::new(Some(session.into()), signal);
            observed.prompt = SanitizedPrompt::new(prompt);
            observed.launch.model = Some(model.to_owned());
            observed.worktree_path = Some(format!("/work/{session}"));
            self.store
                .append_agent_lifecycle(AgentLifecycleIntent {
                    session_name: "rimz-test",
                    agent_kind: AgentKind::new_unchecked("claude"),
                    event_name: "test",
                    observation: &observed,
                    spawned_subagents: &[],
                })
                .unwrap();
        }

        fn clean_turn(&self, session: &str, id: &str, model: &str) {
            self.append(session, started(id), Some("do X"), model);
            self.append(session, end(id), None, model);
        }

        fn statusline(&self, session: &str, at: Timestamp, turn_error: Option<AgentTurnError>) {
            let context = AgentContext {
                model_id: Some("claude-fable-5-2".to_owned()),
                turn_error,
                ..AgentContext::new("claude", at)
            };
            crate::store::agent_context::write(
                &self.runtime,
                "claude",
                session,
                &context,
                None,
                true,
            )
            .unwrap();
        }

        fn rows(&self) -> (crate::store::snapshot::SidebarSnapshot, Vec<AgentState>) {
            let snapshot = self.store.snapshot().unwrap();
            let agents = self
                .store
                .rows_with_live_context(snapshot.agents.iter())
                .into_iter()
                .map(std::borrow::Cow::into_owned)
                .collect();
            (snapshot, agents)
        }

        fn pass(&self, now: Timestamp) {
            let (_, agents) = self.rows();
            let logins = RoomLoginSet::native().with_agents(&agents);
            let capacities = ProviderCapacity::read_all(&self.runtime, &logins);
            let path = self.runtime.shared_model_refusals_path();
            let mut refusals = ModelRefusals::read(&path);
            if refusals.observe(&agents, &capacities, now) {
                crate::disk::atomic::write_temp_then_rename_cache(&path, &refusals).unwrap();
            }
        }

        fn record(&self, model_key: &str) -> Option<ModelRefusal> {
            ModelRefusals::read(&self.runtime.shared_model_refusals_path())
                .login(&login())
                .get(model_key)
                .cloned()
        }

        fn card(&self, session: &str, now: Timestamp) -> (AgentStatus, Option<ModelHold>) {
            let (snapshot, agents) = self.rows();
            let agent = agents
                .iter()
                .find(|row| row.agent_id.as_str() == session)
                .unwrap_or_else(|| {
                    let ids: Vec<_> = agents.iter().map(|row| row.agent_id.as_str()).collect();
                    panic!("no row {session} among {ids:?}")
                });
            let reader = CardStatus::new(&self.store);
            (
                reader.status(&snapshot, agent, now),
                reader.held(&snapshot, agent, now),
            )
        }
    }

    fn started(id: &str) -> LifecycleSignal {
        LifecycleSignal::TurnStarted {
            turn_id: Some(id.to_owned()),
        }
    }

    fn end(id: &str) -> LifecycleSignal {
        LifecycleSignal::TurnEnded {
            errored: false,
            parked_on_background: false,
            turn_id: Some(id.to_owned()),
        }
    }

    fn limit_marker(at: Timestamp) -> AgentTurnError {
        AgentTurnError {
            model: None,
            ended_turn: false,
            class: TurnErrorClass::PausedRateLimit,
            at,
            label: Some(SENTENCE.to_owned()),
            refill_at: None,
        }
    }

    fn read_windows(runtime: &RuntimePaths, observed: Timestamp) {
        let window = |duration_mins, used| RateLimitWindow {
            used_percentage: Some(used),
            duration_mins: Some(duration_mins),
            observed_at: Some(observed),
            ..Default::default()
        };
        let cache = RateLimitsCache {
            entries: [(
                login().into(),
                RateLimitCacheEntry {
                    limits: AgentRateLimits {
                        windows: vec![window(300, 40), window(10_080, 60)],
                    },
                    ..Default::default()
                },
            )]
            .into_iter()
            .collect(),
            ..Default::default()
        };
        crate::disk::atomic::write_temp_then_rename_cache(
            &RateLimitsCache::shared_path(runtime),
            &cache,
        )
        .unwrap();
    }

    #[test]
    fn the_incident_through_the_fold_holds_then_refuses_until_the_agents_own_next_prompt() {
        let fold = Fold::new();
        let model = "claude-fable-5-2";
        let second = jiff::SignedDuration::from_secs(1);
        let ping =
            "Type: CACHE_KEEPALIVE\nFrom: @rimz\nContent:\nCache keepalive, no action needed.";

        fold.clean_turn("sess", "r1", model);
        fold.statusline("sess", Timestamp::now(), None);
        let stale_read = Timestamp::now();
        fold.append("sess", started("p1"), Some(ping), model);
        let marker_at = Timestamp::now();
        fold.statusline("sess", marker_at, Some(limit_marker(marker_at)));
        assert!(fold.rows().1[0].ping_turn, "the refused ping stays open");

        read_windows(&fold.runtime, stale_read);
        let now = marker_at + second;
        fold.pass(now);
        assert_eq!(
            fold.record("claude 5.2 fable"),
            None,
            "a read older than the marker"
        );
        assert_eq!(
            fold.card("sess", now),
            (
                AgentStatus::Success,
                Some(ModelHold::Unconfirmed {
                    until: marker_at + jiff::SignedDuration::from_mins(10)
                })
            )
        );

        read_windows(&fold.runtime, marker_at + 2 * second);
        let now = marker_at + 3 * second;
        let (status, hold) = fold.card("sess", now);
        assert_eq!(
            status,
            AgentStatus::Failed,
            "refused at the confirming read"
        );
        let Some(ModelHold::RefusedLast { label, .. }) = hold else {
            panic!("held as refused on its last request: {hold:?}");
        };
        assert_eq!(label.as_deref(), Some(SENTENCE));

        fold.pass(now);
        let refusal = fold
            .record("claude 5.2 fable")
            .expect("the confirmed refusal is recorded");
        assert_eq!(refusal.label.as_deref(), Some(SENTENCE));
        let (status, hold) = fold.card("sess", now);
        assert_eq!(status, AgentStatus::Failed);
        let Some(ModelHold::Refused { label, .. }) = hold else {
            panic!("held as refused: {hold:?}");
        };
        assert_eq!(label.as_deref(), Some(SENTENCE), "the sentence whole");

        fold.clean_turn("sibling", "s1", model);
        let now = Timestamp::now() + 4 * second;
        fold.pass(now);
        assert!(
            !fold.record("claude 5.2 fable").unwrap().stands(),
            "the sibling's success clears it"
        );
        let (status, hold) = fold.card("sess", now);
        assert_eq!(status, AgentStatus::Failed);
        let hold = hold.expect("still held after the record cleared");
        assert!(matches!(hold, ModelHold::RefusedLast { .. }), "{hold:?}");
        assert_eq!(
            hold.to_string(),
            format!(
                "the provider refused the receiver's last request on Fable 5.2 on claude@default: \
                 \"{SENTENCE}\"; it goes in once the agent's model changes or after the agent's own next turn"
            )
        );

        fold.clean_turn("sess", "r2", model);
        assert_eq!(
            fold.card("sess", Timestamp::now() + 5 * second),
            (AgentStatus::Success, None)
        );
    }

    #[test]
    fn a_refusal_recorded_under_a_family_alias_clears_on_a_clean_turn_of_any_version() {
        let fold = Fold::new();
        let second = jiff::SignedDuration::from_secs(1);
        fold.append("sess", started("r1"), Some("do X"), "fable");
        let marker_at = Timestamp::now();
        crate::store::agent_context::merge_turn_error(
            &fold.runtime,
            "claude",
            "sess",
            AgentTurnError {
                ended_turn: true,
                ..limit_marker(marker_at)
            },
        )
        .unwrap();
        let (_, agents) = fold.rows();
        assert_eq!(agents[0].current_model(), Some("fable"));
        read_windows(&fold.runtime, marker_at + second);
        fold.pass(marker_at + 2 * second);
        assert!(
            fold.record("fable").is_some_and(|refusal| refusal.stands()),
            "recorded under the alias"
        );

        fold.clean_turn("sibling", "s1", "claude-fable-5-2");
        fold.pass(Timestamp::now() + 3 * second);
        assert!(
            !fold.record("fable").unwrap().stands(),
            "a clean turn on a version of the family clears it"
        );
    }

    #[test]
    fn a_parked_clean_turn_after_the_refusal_clears_the_record() {
        let second = jiff::SignedDuration::from_secs(1);
        let model = "claude-fable-5-2";
        let refused = |fold: &Fold| {
            fold.append("sess", started("r1"), Some("do X"), model);
            let marker_at = Timestamp::now();
            fold.statusline("sess", marker_at, Some(limit_marker(marker_at)));
            read_windows(&fold.runtime, marker_at + second);
            fold.pass(marker_at + 2 * second);
            assert!(
                fold.record("claude 5.2 fable")
                    .is_some_and(|refusal| refusal.stands())
            );
        };

        let fold = Fold::new();
        refused(&fold);
        std::thread::sleep(std::time::Duration::from_millis(5));
        fold.append("sibling", started("s1"), Some("do X"), model);
        let parked = LifecycleSignal::TurnEnded {
            errored: false,
            parked_on_background: true,
            turn_id: Some("s1".to_owned()),
        };
        fold.append("sibling", parked, None, model);
        fold.pass(Timestamp::now() + 3 * second);
        assert!(
            !fold.record("claude 5.2 fable").unwrap().stands(),
            "a clean Stop parked on background work clears it"
        );

        let fold = Fold::new();
        let parked = |id: &str| LifecycleSignal::TurnEnded {
            errored: false,
            parked_on_background: true,
            turn_id: Some(id.to_owned()),
        };
        fold.append("sibling", started("s1"), Some("do X"), model);
        fold.append("sibling", parked("s1"), None, model);
        std::thread::sleep(std::time::Duration::from_millis(5));
        refused(&fold);
        std::thread::sleep(std::time::Duration::from_millis(5));
        fold.append("sibling", started("s2"), Some("do Y"), model);
        fold.pass(Timestamp::now() + 3 * second);
        assert!(
            fold.record("claude 5.2 fable").unwrap().stands(),
            "a prompt into the parked row is no success"
        );
        fold.append("sibling", parked("s2"), None, model);
        fold.pass(Timestamp::now() + 4 * second);
        assert!(
            !fold.record("claude 5.2 fable").unwrap().stands(),
            "the prompt's clean Stop clears it"
        );

        let fold = Fold::new();
        refused(&fold);
        fold.append("sibling", LifecycleSignal::Registered, None, model);
        fold.append("sibling", LifecycleSignal::Compacting, None, model);
        let closed = LifecycleSignal::CompactionEnded {
            auto: Some(false),
            failed: false,
            echo: false,
        };
        fold.append("sibling", closed, None, model);
        fold.pass(Timestamp::now() + 3 * second);
        assert!(
            fold.record("claude 5.2 fable").unwrap().stands(),
            "a compaction at rest is no success"
        );
    }

    #[test]
    fn held_now_reads_a_refusal_written_after_the_first_read_while_fixed_evidence_stays_fixed() {
        let second = jiff::SignedDuration::from_secs(1);
        let model = "claude-fable-5-2";
        let fold = Fold::new();
        fold.clean_turn("target", "t1", model);
        let (snapshot, rows) = fold.rows();
        let target = rows
            .iter()
            .find(|row| row.agent_id.as_str() == "target")
            .unwrap();
        let now = Timestamp::now();
        let reader = CardStatus::new(&fold.store);
        assert_eq!(reader.held(&snapshot, target, now), None);

        fold.append("sibling", started("r1"), Some("do X"), model);
        let marker_at = Timestamp::now();
        fold.statusline("sibling", marker_at, Some(limit_marker(marker_at)));
        read_windows(&fold.runtime, marker_at + second);
        let later = marker_at + 2 * second;
        fold.pass(later);

        assert_eq!(
            reader.held(&snapshot, target, later),
            None,
            "cached evidence stays at the first read"
        );
        assert!(
            reader.held_now(&snapshot, target, later).is_some(),
            "held_now must see a refusal recorded after the first read"
        );
        let fixed = CardStatus::from_demotion(crate::agents::ParkDemotion::default());
        assert_eq!(fixed.held_now(&snapshot, target, later), None);
    }
}

#[test]
fn request_retry_does_not_arm_auto_continue() {
    let (_dir, runtime) = temp_runtime();
    let config = ResumeConfig {
        auto_continue: true,
        ..ResumeConfig::default()
    };
    let mut agent = crate::sidebar::test_support::root_agent("opencode", "oc-retry", None);
    agent.status = AgentStatus::Running;
    agent.last_seen = ts(1_000);
    agent.last_activity = ts(1_000);
    agent.registered_at = Some(ts(1_000));
    let mut ctx = AgentContext::new("opencode", ts(1_000));
    ctx.request_retry = Some(crate::agents::RequestRetry {
        attempt: Some(2),
        wait_ms: Some(1_691),
    });
    agent.context = Some(ctx);
    let mut snapshot =
        SidebarSnapshot::build_with_agents(runtime.workspace_id.clone(), vec![agent], ts(1_005));
    snapshot.agent_panes = vec![live_pane()].into();
    resume_parked(
        |_| false,
        None,
        &snapshot,
        &runtime,
        &crate::agents::RoomLoginSet::native(),
        &config,
    );
    assert!(
        read_park(&park_record_path(
            &runtime,
            &AgentKind::new_unchecked("opencode"),
            &"oc-retry".into(),
        ))
        .is_none(),
        "transient request retry must not arm auto-continue"
    );
}

#[test]
fn fire_if_due_sends_whole_request_with_present_or_null_last_prompt_at() {
    for last_prompt_at in [Some(ts(1_500)), None] {
        let (_dir, runtime) = temp_runtime();
        let path = park_path(&runtime);
        let mut parked = agent(1_000);
        parked.last_prompt_at = last_prompt_at;
        write_park(&path, &rate_record(5_000, 1_000, None, 0));
        let mut snapshot = SidebarSnapshot::build_with_agents(
            runtime.workspace_id.clone(),
            vec![parked.clone()],
            ts(6_000),
        );
        snapshot.agent_panes = vec![live_pane()].into();
        let config = ResumeConfig {
            auto_continue: true,
            ..ResumeConfig::default()
        };
        crate::child_process::DETACHED_RIMZ_LAST_ARGV.take();
        fire_if_due(
            &parked,
            &path,
            FireContext {
                snapshot: &snapshot,
                runtime: &runtime,
                now: snapshot.now,
                text: "continue",
                config: &config,
                resume_messages: &[],
            },
        );
        let argv = crate::child_process::DETACHED_RIMZ_LAST_ARGV
            .take()
            .expect("detached helper argv recorded");
        let argv: Vec<String> = argv
            .into_iter()
            .map(|arg| arg.into_string().expect("utf-8 helper arg"))
            .collect();
        assert_eq!(&argv[..3], ["agents", "auto-continue", "--request"]);
        assert_eq!(argv.len(), 4);
        let raw: Value = serde_json::from_str(&argv[3]).expect("valid request JSON");
        assert!(
            raw.as_object()
                .expect("request object")
                .contains_key("last_prompt_at"),
            "last_prompt_at key must stay explicit in {raw}"
        );
        let decoded: AutoContinueRequest =
            serde_json::from_str(&argv[3]).expect("decode AutoContinueRequest");
        let peers = crate::address::addressable_agents(&snapshot);
        let expected_label = crate::address::agent_handle(&parked, &peers, false);
        assert_eq!(
            decoded,
            AutoContinueRequest {
                workspace_id: runtime.workspace_id.clone(),
                kind: AgentKind::new_unchecked("claude"),
                agent_id: "sess".into(),
                pane_id: live_pane().pane_id,
                message_id: None,
                parked_since: ts(1_000),
                text: "continue".to_owned(),
                reason: "rate_limit_window_reset".to_owned(),
                label: Some(expected_label),
                last_prompt_at: Some(last_prompt_at),
            }
        );
    }
}

#[test]
fn cross_class_reply_does_not_rebase_park_or_continue_overload_backoff() {
    let (_dir, runtime) = temp_runtime();
    let path = park_path(&runtime);
    write_window_read_at(&runtime, 20, 5_000);
    let message = resume_message(1, MessageStatus::Delivered, 6_000);
    let reply = |class| {
        let mut agent = parked_agent(6_002, 6_002, class, "provider pause");
        agent.status = AgentStatus::Failed;
        agent.turn_started_at = Some(ts(6_001));
        agent.last_tool_at = Some(ts(1_001));
        agent
    };
    let overload_reply = reply(TurnErrorClass::PausedOverloaded);
    let rate_limit_reply = reply(TurnErrorClass::PausedRateLimit);
    let spend_limit_reply = reply(TurnErrorClass::PausedSpendLimit);

    let overload = overloaded_record(1_000, 1_000, Some(6_000), 2);
    let rate_limit = rate_record(5_000, 1_000, Some(6_000), 2);
    assert_eq!(
        rebased_record(
            overload.clone(),
            &rate_limit_reply,
            std::slice::from_ref(&message),
            ts(6_400),
        ),
        None
    );
    assert_eq!(
        rebased_record(
            overload.clone(),
            &spend_limit_reply,
            std::slice::from_ref(&message),
            ts(6_400),
        ),
        None
    );
    assert_eq!(
        rebased_record(
            rate_limit.clone(),
            &overload_reply,
            std::slice::from_ref(&message),
            ts(6_400),
        ),
        None
    );
    assert!(
        rebased_record(
            overload.clone(),
            &overload_reply,
            std::slice::from_ref(&message),
            ts(6_400),
        )
        .is_some()
    );
    assert!(
        rebased_record(
            rate_limit,
            &rate_limit_reply,
            std::slice::from_ref(&message),
            ts(6_400),
        )
        .is_some()
    );

    write_park(&path, &overload);
    let mut snapshot = SidebarSnapshot::build_with_agents(
        runtime.workspace_id.clone(),
        vec![rate_limit_reply],
        ts(6_400),
    );
    snapshot.agent_panes = vec![live_pane()].into();
    snapshot.resume_outcomes = Some([message].into());
    crate::child_process::DETACHED_RIMZ_LABELS.take();
    resume_parked(
        |_| false,
        None,
        &snapshot,
        &runtime,
        &crate::agents::RoomLoginSet::native(),
        &ResumeConfig {
            auto_continue: true,
            ..ResumeConfig::default()
        },
    );
    assert_eq!(read_park(&path), None);
    assert!(crate::child_process::DETACHED_RIMZ_LABELS.take().is_empty());
}

#[test]
fn refused_agent_clears_existing_park_record_without_rebasing() {
    let (_dir, runtime) = temp_runtime();
    let path = park_path(&runtime);
    write_recovered_window(&runtime);
    let mut parked = parked_agent(
        1_000,
        5_990,
        TurnErrorClass::PausedRateLimit,
        "Claude Fable 5.2 is not available on your plan.",
    );
    parked.model = Some("claude-fable-5-2".to_owned());
    if let Some(error) = parked
        .context
        .as_mut()
        .and_then(|context| context.turn_error.as_mut())
    {
        error.model = parked.model.clone();
    }
    let config = ResumeConfig {
        auto_continue: true,
        auto_continue_max_retries: 3,
        ..ResumeConfig::default()
    };
    for succeeded_at in [None, Some(ts(5_998))] {
        std::fs::write(
            runtime.shared_model_refusals_path(),
            json!({"logins": {"claude@default": {"fable 5.2": {
                "refused_at": ts(5_990),
                "succeeded_at": succeeded_at,
            }}}})
            .to_string(),
        )
        .unwrap();
        write_park(&path, &rate_record(5_000, 1_000, None, 0));
        let mut snapshot = SidebarSnapshot::build_with_agents(
            runtime.workspace_id.clone(),
            vec![parked.clone()],
            ts(6_000),
        );
        snapshot.agent_panes = vec![live_pane()].into();
        crate::child_process::DETACHED_RIMZ_LABELS.take();
        resume_parked(
            |_| false,
            None,
            &snapshot,
            &runtime,
            &crate::agents::RoomLoginSet::native(),
            &config,
        );
        assert_eq!(read_park(&path), None, "{succeeded_at:?}");
        assert!(crate::child_process::DETACHED_RIMZ_LABELS.take().is_empty());
    }

    std::fs::write(
        runtime.shared_model_refusals_path(),
        json!({"logins": {"claude@default": {"fable 5.2": {
            "refused_at": ts(6_002),
            "succeeded_at": null,
        }}}})
        .to_string(),
    )
    .unwrap();
    let mut replied = parked_agent(
        6_002,
        6_002,
        TurnErrorClass::PausedRateLimit,
        "Claude Fable 5.2 is not available on your plan.",
    );
    replied.status = AgentStatus::Idle;
    replied.turn_started_at = Some(ts(6_001));
    replied.last_tool_at = Some(ts(1_001));
    replied.model = Some("claude-fable-5-2".to_owned());
    if let Some(error) = replied
        .context
        .as_mut()
        .and_then(|context| context.turn_error.as_mut())
    {
        error.model = replied.model.clone();
    }
    write_park(&path, &rate_record(5_000, 1_000, Some(6_000), 1));
    let mut snapshot =
        SidebarSnapshot::build_with_agents(runtime.workspace_id.clone(), vec![replied], ts(6_400));
    snapshot.agent_panes = vec![live_pane()].into();
    snapshot.resume_outcomes = Some([resume_message(1, MessageStatus::Delivered, 6_000)].into());
    resume_parked(
        |_| false,
        None,
        &snapshot,
        &runtime,
        &crate::agents::RoomLoginSet::native(),
        &config,
    );
    assert_eq!(read_park(&path), None);

    let mut running = agent(6_001);
    running.status = AgentStatus::Running;
    running.model = Some("claude-fable-5-2".to_owned());
    let prior = rate_record(5_000, 1_000, Some(6_000), 1);
    write_park(&path, &prior);
    let snapshot =
        SidebarSnapshot::build_with_agents(runtime.workspace_id.clone(), vec![running], ts(6_400));
    resume_parked(
        |_| false,
        None,
        &snapshot,
        &runtime,
        &crate::agents::RoomLoginSet::native(),
        &config,
    );
    assert_eq!(read_park(&path), Some(prior));
}
