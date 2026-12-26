use super::*;
use crate::agents::{AgentStatus, PendingWait, PendingWaitTrigger, RateLimitWindow};
use crate::config::{IdleCompact, KeepWarm, Profile, RoleBinding, Team};
use crate::store::message::AutoCompact;

fn ts(seconds: i64) -> Timestamp {
    Timestamp::from_second(seconds).unwrap()
}

fn tuned(mut agent: AgentState, value: &str) -> AgentState {
    let mut row = serde_json::to_value(&agent).unwrap();
    row["tune"] = serde_json::json!({
        "keep_warm": {"value": value, "at": ts(0)},
        "idle_compact": {"value": if value == "off" { "off" } else { "120k" }, "at": ts(0)},
        "smart_compact": {"value": if value == "off" { "off" } else { "70%" }, "at": ts(0)},
    });
    agent = serde_json::from_value(row).unwrap();
    agent
}

#[test]
fn tune_overrides_roles_profiles_defaults_and_launched_children() {
    let harness =
        toml::from_str("keep_warm = '1h'\nidle_compact = '50k'\nsmart_compact = '40%'").unwrap();
    let policy = SeatPolicy::default()
        .with_profiles(
            toml::from_str(
                "[warm]\nagent = 'claude'\nkeep-warm = '4h'\n\
                 idle-compact = '60k'\nsmart-compact = '50%'",
            )
            .unwrap(),
        )
        .with_teams(
            toml::from_str(
                "[forge]\nroles = [{role = 'coder', profile = 'warm', keep-warm = '6h', \
                 idle-compact = '80k', smart-compact = '60%'}]",
            )
            .unwrap(),
        );
    for identity in 0..4 {
        let mut agent = idle();
        if identity >= 1 {
            agent.profile = Some("warm".into());
        }
        if identity >= 2 {
            agent.team = Some("forge".into());
            agent.role = Some("coder".into());
        }
        if identity == 3 {
            agent.parent_agent_id = Some("parent".into());
            agent.launch_depth = Some(1);
        }
        let agent = tuned(agent, "3h");
        assert_eq!(
            policy.horizon(&agent, &[], &harness),
            Some(Duration::from_secs(10800))
        );
        assert_eq!(
            policy.idle_compact_floor(&agent, &[], &harness),
            Some(120_000)
        );
        assert_eq!(
            policy.smart_compact(&agent, &[], &harness),
            Some(crate::store::message::AutoCompact::Percent(70))
        );
        let off = tuned(agent, "off");
        assert_eq!(policy.horizon(&off, &[], &harness), None);
        assert_eq!(policy.idle_compact_floor(&off, &[], &harness), None);
        assert_eq!(policy.smart_compact(&off, &[], &harness), None);
    }
}

#[test]
fn tune_keep_warm_still_requires_the_cache_lifetime_floor() {
    let harness = toml::from_str("[prompt_cache_ttl]\nclaude = '5m'").unwrap();
    assert_eq!(
        SeatPolicy::default().horizon(&tuned(idle(), "3h"), &[], &harness),
        None
    );
}

fn sleeping() -> AgentState {
    let mut agent = AgentState::stub("claude", "session", AgentStatus::Idle);
    agent.turn_started_at = Some(ts(0));
    agent.turn_ended_at = Some(ts(10));
    agent.pending_waits.push(PendingWait {
        class: crate::agents::PendingWaitClass::Working,
        name: "gate".into(),
        trigger: PendingWaitTrigger::Command {
            command: "cargo xtask gate".into(),
            label: None,
        },
        armed_at: Some(ts(0)),
    });
    agent
}

#[test]
fn every_sleeping_ping_obeys_the_lifetime_floor_and_margin() {
    use crate::agents::context::CacheWriteRetention::FiveMinutes;
    let actual: Vec<_> = [
        ("[prompt_cache_ttl]\nclaude = '5m'", false),
        (
            "keep_warm_min_ttl = 'off'\n[prompt_cache_ttl]\nclaude = '5m'",
            false,
        ),
        ("", true),
        ("keep_warm_min_ttl = 'off'", true),
        (
            "keep_warm_min_ttl = 'off'\nprompt_cache_margin = '5m'",
            true,
        ),
    ]
    .into_iter()
    .map(|(raw, observed)| {
        let mut agent = sleeping();
        if observed {
            agent.context = Some(crate::agents::AgentContext {
                last_cache_write: Some(FiveMinutes),
                ..Default::default()
            });
        }
        should_keepalive(&agent, &toml::from_str(raw).unwrap(), None, ts(240))
    })
    .collect();
    assert_eq!(actual, [false, true, false, true, false]);
}

/// The fold restamps `turn_ended_at` at a compaction close and sets the
/// marker (`store::snapshot::fold::tests::compact`); this is that row.
#[test]
fn compaction_close_restarts_the_clock_but_cannot_restart_keep_warm() {
    let mut agent = sleeping();
    agent.turn_started_at = Some(ts(110));
    agent.turn_ended_at = Some(ts(110));
    agent.compacted_awaiting_prompt = Some(ts(110));
    assert_eq!(agent.last_request_at(), Some(ts(110)));
    let config = HarnessConfig::default();
    let horizon = Some(Duration::from_secs(7200));
    let now = ts(3650);
    assert!(!should_keepalive(&agent, &config, None, now));
    agent.pending_waits.clear();
    assert_eq!(holds(&agent, horizon, &config, now), None);

    agent.compacted_awaiting_prompt = None;
    assert_eq!(holds(&agent, horizon, &config, now), horizon);
    agent.pending_waits = sleeping().pending_waits;
    assert!(should_keepalive(&agent, &config, None, now));

    agent.compacted_awaiting_prompt = Some(ts(110));
    agent.kind = AgentKind::new_unchecked("unregistered");
    assert!(
        pingable(&agent),
        "no native turn-start hook can clear this marker"
    );
}

#[test]
fn hibernating_agents_never_receive_cache_pings() {
    let mut agent = sleeping();
    let config = HarnessConfig::default();
    assert!(should_keepalive(&agent, &config, None, ts(3540)));
    agent.hibernation = Some(crate::agents::state::Hibernation {
        since: ts(200),
        reclaimed_bytes: 200,
        wake_error: None,
        next_wake_at: None,
    });
    assert!(
        !should_keepalive(&agent, &config, None, ts(3540)),
        "hibernating agents must never receive cache keepalive pings"
    );
    agent.hibernation = None;
    assert!(should_keepalive(&agent, &config, None, ts(3540)));
}

#[test]
fn keepalive_window_and_recurrence_follow_requests_not_wait_arm_time() {
    let mut agent = sleeping();
    let config = HarnessConfig::default();
    assert!(should_keepalive(&agent, &config, None, ts(3540)));
    assert!(!should_keepalive(&agent, &config, None, ts(3539)));
    assert!(!should_keepalive(&agent, &config, None, ts(3600)));
    agent.turn_started_at = Some(ts(3545));
    agent.turn_ended_at = Some(ts(3550));
    assert!(!should_keepalive(&agent, &config, None, ts(3550)));
    assert_eq!(agent.keepalive_since, None);
    assert!(should_keepalive(&agent, &config, None, ts(7085)));
    agent.keepalive_since = Some(ts(0));
    assert!(
        should_keepalive(&agent, &config, None, ts(7085)),
        "under the cap"
    );
}

/// A run of pings since the real request at `since`, the last one at `ping`.
fn pinged_at(since: i64, ping: i64) -> AgentState {
    let mut agent = sleeping();
    agent.keepalive_since = Some(ts(since));
    agent.pinged_at = Some(ts(ping));
    agent
}

#[test]
fn keepalive_cap_refuses_a_ping_that_would_start_at_the_maximum() {
    let config = HarnessConfig::default();
    let cap = 6 * 3600;
    let allowed = pinged_at(0, cap - 3540 - 1);
    assert!(should_keepalive(&allowed, &config, None, ts(cap - 1)));
    let capped = pinged_at(0, cap - 3540);
    assert!(!should_keepalive(&capped, &config, None, ts(cap)));
    assert!(
        !should_keepalive(&pinged_at(100, 50), &config, None, ts(3590)),
        "a negative span is refused"
    );
    let mut uncapped = config.clone();
    uncapped.cache_keepalive_max = None;
    assert!(should_keepalive(&capped, &uncapped, None, ts(cap)));
    let mut first = capped;
    first.keepalive_since = None;
    assert!(
        should_keepalive(&first, &config, None, ts(cap)),
        "the first ping of a sleep is never capped"
    );
}

#[test]
fn keep_warm_runs_its_first_ping_even_when_cap_is_shorter_than_cache_ttl() {
    let config: HarnessConfig = toml::from_str("cache_keepalive_max = '30m'").unwrap();
    let horizon = Some(TWO_HOURS);
    let mut agent = idle();
    assert_eq!(holds(&agent, horizon, &config, ts(3540)), horizon);
    assert!(should_keepalive(&agent, &config, horizon, ts(3540)));

    agent.keepalive_since = Some(ts(0));
    agent.pinged_at = Some(ts(3550));
    assert!(run_reached_cap(&agent, &config, Duration::from_secs(3600)));
    assert_eq!(holds(&agent, horizon, &config, ts(3600)), None);
    assert!(!should_keepalive(&agent, &config, horizon, ts(7090)));
}

#[test]
fn configured_margin_controls_the_ping_window_and_cap() {
    let config: HarnessConfig =
        toml::from_str("prompt_cache_margin = \"6m\"\ncache_keepalive_max = \"2h\"").unwrap();
    let agent = sleeping();
    assert!(!should_keepalive(&agent, &config, None, ts(3239)));
    assert!(should_keepalive(&agent, &config, None, ts(3240)));
    assert!(!should_keepalive(&agent, &config, None, ts(3600)));
    assert_eq!(
        final_ping(&agent, &config, ts(3960)),
        Some(Duration::from_secs(7200))
    );
    assert_eq!(final_ping(&agent, &config, ts(3959)), None);
    assert!(run_reached_cap(
        &pinged_at(0, 3960),
        &config,
        Duration::from_secs(3600)
    ));
    assert!(!run_reached_cap(
        &pinged_at(0, 3959),
        &config,
        Duration::from_secs(3600)
    ));

    let mut short = sleeping();
    short.context = Some(crate::agents::AgentContext {
        last_cache_write: Some(crate::agents::context::CacheWriteRetention::FiveMinutes),
        ..Default::default()
    });
    let max = Duration::from_secs(600);
    let verdicts = ["4m", "5m", "6m"].map(|margin| {
        let margin_config: HarnessConfig = toml::from_str(&format!(
            "keep_warm_min_ttl = 'off'\nprompt_cache_margin = '{margin}'\ncache_keepalive_max = '10m'"
        ))
        .unwrap();
        (
            margin,
            should_keepalive(&short, &margin_config, None, ts(240)),
            holds(&short, Some(TWO_HOURS), &margin_config, ts(240)),
            final_ping(&short, &margin_config, ts(600)),
        )
    });
    assert_eq!(
        verdicts,
        [
            ("4m", true, Some(TWO_HOURS), Some(max)),
            ("5m", false, None, None),
            ("6m", false, None, None),
        ]
    );
}

#[test]
fn final_ping_is_the_one_whose_successor_would_reach_the_cap() {
    let config = HarnessConfig::default();
    let max = Some(Duration::from_secs(6 * 3600));
    let cap = 6 * 3600;
    let fresh = sleeping();
    assert_eq!(final_ping(&fresh, &config, ts(cap - 3540 - 1)), None);
    assert_eq!(
        final_ping(&fresh, &config, ts(cap - 3540)),
        max,
        "falls back to the last request"
    );
    let run = pinged_at(100, 3640);
    assert_eq!(final_ping(&run, &config, ts(cap - 3540)), None);
    assert_eq!(final_ping(&run, &config, ts(cap - 3440)), max);
    let mut uncapped = config.clone();
    uncapped.cache_keepalive_max = None;
    assert_eq!(final_ping(&run, &uncapped, ts(cap)), None);
    let after_final = pinged_at(100, cap - 3440);
    assert!(
        !should_keepalive(&after_final, &config, None, ts(cap + 100)),
        "no ping follows a final one"
    );
}

#[test]
fn keepalive_excludes_non_sleepers_and_disabled_or_unsafe_seats() {
    let agent = sleeping();
    let config = HarnessConfig::default();
    assert!(
        should_keepalive(&agent, &config, None, ts(3540)),
        "solo agent qualifies"
    );
    let mut changed = agent.clone();
    changed.pending_waits.clear();
    assert!(!should_keepalive(&changed, &config, None, ts(3540)));
    changed = agent.clone();
    changed.status = AgentStatus::Running;
    assert!(!should_keepalive(&changed, &config, None, ts(3540)));
    changed = agent.clone();
    changed.compacting_since = Some(ts(3539));
    assert!(!should_keepalive(&changed, &config, None, ts(3540)));
    changed = agent.clone();
    changed.turn_ended_at = None;
    assert!(!should_keepalive(&changed, &config, None, ts(3540)));
    changed = agent.clone();
    changed.parent_agent_id = Some("parent".into());
    assert!(!should_keepalive(&changed, &config, None, ts(3540)));
    changed = agent.clone();
    changed.status = AgentStatus::Waiting;
    changed.waiting_since = Some(changed.last_activity);
    assert!(!should_keepalive(&changed, &config, None, ts(3540)));
    changed = agent.clone();
    changed.kind = AgentKind::new_unchecked("amp");
    assert!(!should_keepalive(&changed, &config, None, ts(3540)));
    let unresolved = toml::from_str("[prompt_cache_ttl]\nfallback = 'off'").unwrap();
    assert!(!should_keepalive(&changed, &unresolved, None, ts(3540)));
    let infinite: HarnessConfig =
        toml::from_str("[prompt_cache_ttl]\nclaude = 'infinite'").unwrap();
    assert_eq!(infinite.ping_lifetime(&agent), None);
    assert!(!should_keepalive(&agent, &infinite, None, ts(3540)));
    changed = agent.clone();
    changed.budget_park = Some(crate::agents::BudgetPark {
        cap_usd: 1.0,
        spend_usd: 1.0,
        window: crate::agents::BudgetWindow::Session,
        at: ts(0),
        scope: crate::agents::BudgetScope::Agent,
        account_kind: None,
        resets_at: None,
        reset_window: None,
    });
    assert!(!should_keepalive(&changed, &config, None, ts(3540)));
    changed = agent.clone();
    changed.pending_waits[0].trigger = PendingWaitTrigger::Timer {
        due: ts(7200),
        delay: Some("2h".into()),
    };
    assert!(should_keepalive(&changed, &config, None, ts(3540)));
    for trigger in [
        PendingWaitTrigger::Subagent {
            active_at: ts(3540),
            target: None,
            deadline_at: None,
            settled: None,
        },
        PendingWaitTrigger::Team {
            stage: Some("Review".into()),
        },
    ] {
        changed = agent.clone();
        changed.pending_waits[0].trigger = trigger;
        assert!(should_keepalive(&changed, &config, None, ts(3540)));
        changed.pending_waits.clear();
        assert!(!should_keepalive(&changed, &config, None, ts(3540)));
    }
    let mut disabled = config;
    disabled.cache_keepalive = false;
    assert!(!should_keepalive(&agent, &disabled, None, ts(3540)));
}

#[test]
fn keepalive_prompt_is_neutral_and_includes_each_wait() {
    let mut agent = sleeping();
    agent.pending_waits.insert(
        0,
        PendingWait {
            class: crate::agents::PendingWaitClass::Sleeping,
            name: "forge#feat-x".into(),
            trigger: serde_json::from_value(serde_json::json!({"kind": "team", "stage": "Review"}))
                .unwrap(),
            armed_at: Some(ts(-7340)),
        },
    );
    for (name, settled) in [("bright-owl", Some("completed")), ("calm-fox", None)] {
        agent.pending_waits.insert(
            0,
            PendingWait {
                class: crate::agents::PendingWaitClass::Sleeping,
                name: name.into(),
                trigger: serde_json::from_value(serde_json::json!({
                    "kind": "subagent", "active_at": ts(3280),
                    "deadline_at": ts(4600), "settled": settled,
                }))
                .unwrap(),
                armed_at: Some(ts(960)),
            },
        );
    }
    agent.pending_waits.push(PendingWait {
        class: crate::agents::PendingWaitClass::Sleeping,
        name: "ci".into(),
        trigger: PendingWaitTrigger::Signal {
            selector: "pr.checks".into(),
        },
        armed_at: None,
    });
    agent.pending_waits.push(PendingWait {
        class: crate::agents::PendingWaitClass::Sleeping,
        name: "nap".into(),
        trigger: PendingWaitTrigger::Timer {
            due: ts(4240),
            delay: None,
        },
        armed_at: Some(ts(3180)),
    });
    let text = "Cache keepalive, no action needed. Waiting on:\n- calm-fox: 42m, active 3m ago, deadline in 18m\n- bright-owl: 42m, completed, reporting\n- forge#feat-x: 3h, stage Review\n- gate: cargo xtask gate, 58m\n- ci: signal pr.checks\n- nap: timer in 12m, 5m";
    assert_eq!(prompt(&agent, ts(3485), None), text);
    assert_eq!(
        prompt(&agent, ts(3485), Some(Duration::from_secs(90 * 60))),
        format!("{text}\nKeepalive limit 90m reached: this is the last ping until your next turn.")
    );
}

/// The provider's record of `sleeping()`'s last request, 0.4 s after its estimate.
fn recorded() -> crate::agents::AgentContext {
    crate::agents::AgentContext {
        recorded_request_at: Some(Timestamp::from_millisecond(400).unwrap()),
        ..Default::default()
    }
}

#[test]
fn keepalive_producers_share_pacing_even_during_spawn() {
    let dir = tempfile::tempdir().unwrap();
    let workspace_id = WorkspaceId::from_project_root(dir.path());
    let runtime = RuntimePaths::under(workspace_id.clone(), dir.path()).unwrap();
    runtime.ensure_dirs().unwrap();
    let agent = sleeping();
    let mut snapshot =
        SidebarSnapshot::build_with_agents(workspace_id, vec![agent.clone()], ts(3540));
    let config = HarnessConfig::default();
    let policy = SeatPolicy::default();
    keepalive_agents_with(
        &snapshot,
        &runtime,
        &RoomCapacities::default(),
        &config,
        &policy,
        |_| panic!("no live pane"),
    );
    std::sync::Arc::make_mut(&mut snapshot.agent_panes).push(crate::store::snapshot::PaneAgent {
        checkout: None,
        root_lane: false,
        lane: None,
        kind: agent.kind.clone(),
        kind_ordinal: None,
        name: None,
        name_explicit: false,
        profile: None,
        role: None,
        channel: None,
        agent_id: Some(agent.agent_id.clone()),
        pane_id: PaneId::parse("tmux:%1").unwrap(),
        pane_pid: None,
        worktree_path: None,
        worktree_branch: None,
    });
    let mut count = 0;
    keepalive_agents_with(
        &snapshot,
        &runtime,
        &RoomCapacities::default(),
        &config,
        &policy,
        |request| {
            assert_eq!(request.anchor, ts(0));
            assert!(
                request
                    .target(&snapshot, &runtime, &config, &policy, ts(3540))
                    .is_some()
            );
            let mut changed = snapshot.clone();
            std::sync::Arc::make_mut(&mut changed.agents)[0].last_tool_at = Some(ts(1));
            assert!(
                request
                    .target(&changed, &runtime, &config, &policy, ts(3541))
                    .is_none(),
                "moved anchor"
            );
            changed = snapshot.clone();
            std::sync::Arc::make_mut(&mut changed.agents)[0].context = Some(recorded());
            assert!(
                request
                    .target(&changed, &runtime, &config, &policy, ts(3541))
                    .is_some(),
                "the provider's record of the claimed request is the same anchor"
            );
            changed = snapshot.clone();
            std::sync::Arc::make_mut(&mut changed.agents)[0]
                .pending_waits
                .clear();
            assert!(
                request
                    .target(&changed, &runtime, &config, &policy, ts(3540))
                    .is_none(),
                "wait completed"
            );
            changed = snapshot.clone();
            std::sync::Arc::make_mut(&mut changed.agent_panes).clear();
            assert!(
                request
                    .target(&changed, &runtime, &config, &policy, ts(3540))
                    .is_none(),
                "pane vanished"
            );
            count += 1;
            keepalive_agents_with(
                &snapshot,
                &runtime,
                &RoomCapacities::default(),
                &config,
                &policy,
                |_| panic!("concurrent spawn"),
            );
        },
    );
    assert_eq!(count, 1);
    keepalive_agents_with(
        &snapshot,
        &runtime,
        &RoomCapacities::default(),
        &config,
        &policy,
        |_| panic!("repeated anchor"),
    );
    let mut switched = snapshot.clone();
    std::sync::Arc::make_mut(&mut switched.agents)[0].context = Some(recorded());
    switched.now = ts(3541);
    keepalive_agents_with(
        &switched,
        &runtime,
        &RoomCapacities::default(),
        &config,
        &policy,
        |_| panic!("a source switch for the claimed request refired"),
    );
    let stale = snapshot.clone();
    std::sync::Arc::make_mut(&mut snapshot.agents)[0].turn_started_at = Some(ts(3545));
    std::sync::Arc::make_mut(&mut snapshot.agents)[0].turn_ended_at = Some(ts(3550));
    snapshot.now = ts(7085);
    keepalive_agents_with(
        &snapshot,
        &runtime,
        &RoomCapacities::default(),
        &config,
        &policy,
        |_| {
            count += 1;
        },
    );
    assert_eq!(count, 2);
    keepalive_agents_with(
        &stale,
        &runtime,
        &RoomCapacities::default(),
        &config,
        &policy,
        |_| panic!("stale producer respawned an older anchor"),
    );
}

fn paned(agent: &AgentState, workspace_id: WorkspaceId, now: i64) -> SidebarSnapshot {
    let mut snapshot =
        SidebarSnapshot::build_with_agents(workspace_id, vec![agent.clone()], ts(now));
    std::sync::Arc::make_mut(&mut snapshot.agent_panes).push(crate::store::snapshot::PaneAgent {
        checkout: None,
        root_lane: false,
        lane: None,
        kind: agent.kind.clone(),
        kind_ordinal: None,
        name: None,
        name_explicit: false,
        profile: None,
        role: None,
        channel: None,
        agent_id: Some(agent.agent_id.clone()),
        pane_id: PaneId::parse("tmux:%1").unwrap(),
        pane_pid: None,
        worktree_path: None,
        worktree_branch: None,
    });
    snapshot
}

#[test]
fn an_unmoved_anchor_gets_one_polite_and_one_forced_fire() {
    let dir = tempfile::tempdir().unwrap();
    let workspace_id = WorkspaceId::from_project_root(dir.path());
    let fresh_runtime = |name: &str| {
        let runtime = RuntimePaths::under(workspace_id.clone(), &dir.path().join(name)).unwrap();
        runtime.ensure_dirs().unwrap();
        runtime
    };
    let runtime = fresh_runtime("quiet");
    let config = HarnessConfig::default();
    let policy = SeatPolicy::default();
    let agent = sleeping();
    let fires = |runtime: &RuntimePaths, agent: &AgentState, now: i64, config: &HarnessConfig| {
        let snapshot = paned(agent, workspace_id.clone(), now);
        let mut fired = Vec::new();
        keepalive_agents_with(
            &snapshot,
            runtime,
            &RoomCapacities::default(),
            config,
            &policy,
            |request| {
                assert!(
                    request
                        .target(&snapshot, runtime, config, &policy, ts(now))
                        .is_some(),
                    "the helper accepts the fire it was given at {now}"
                );
                keepalive_agents_with(
                    &snapshot,
                    runtime,
                    &RoomCapacities::default(),
                    config,
                    &policy,
                    |_| panic!("concurrent producer fired at {now}"),
                );
                fired.push(request.forced);
            },
        );
        fired
    };
    assert_eq!(
        fires(&runtime, &agent, 3540, &config),
        [false],
        "polite fire"
    );
    assert!(fires(&runtime, &agent, 3569, &config).is_empty());
    assert_eq!(
        fires(&runtime, &agent, 3570, &config),
        [true],
        "forced fire"
    );
    assert!(
        fires(&runtime, &agent, 3575, &config).is_empty(),
        "one forced"
    );
    assert!(fires(&runtime, &agent, 3600, &config).is_empty(), "cold");

    let mut landed = agent.clone();
    landed.pinged_at = Some(ts(3545));
    assert!(
        fires(&fresh_runtime("landed"), &landed, 3570, &config).is_empty(),
        "a ping that landed moved the anchor"
    );
    let mut in_flight = agent.clone();
    in_flight.ping_turn = true;
    in_flight.ping_opened_at = Some(ts(3541));
    assert!(
        fires(&fresh_runtime("in-flight"), &in_flight, 3570, &config).is_empty(),
        "a ping in flight for this anchor"
    );
    assert_eq!(
        fires(&fresh_runtime("lost"), &agent, 3575, &config),
        [true],
        "the forced fire recovers a polite fire that never ran"
    );
    // A forced helper whose polite ping's turn opened after the claim sends nothing into it.
    let mut forced = None;
    let snapshot = paned(&agent, workspace_id.clone(), 3570);
    keepalive_agents_with(
        &snapshot,
        &fresh_runtime("late-polite"),
        &RoomCapacities::default(),
        &config,
        &policy,
        |request| {
            forced = Some(request.clone());
        },
    );
    let forced = forced.expect("forced fire");
    assert!(forced.forced);
    let open = paned(&in_flight, workspace_id.clone(), 3572);
    assert!(
        forced
            .target(&open, &runtime, &config, &policy, ts(3572))
            .is_none(),
        "the helper refuses a row whose ping turn is open"
    );
    // With no provider record, a ping that closed 20 s after it opened counts from its open:
    // its request followed the open, so the close would put the expiry 20 s late.
    let mut slow_ping = agent.clone();
    slow_ping.ping_opened_at = Some(ts(3541));
    slow_ping.pinged_at = Some(ts(3561));
    assert_eq!(
        fires(
            &fresh_runtime("slow-ping"),
            &slow_ping,
            3541 + 3570,
            &config
        ),
        [true],
        "the forced window counts from the ping's open"
    );
    let mut narrow = config.clone();
    narrow.prompt_cache_margin = Duration::from_secs(20);
    let runtime = fresh_runtime("narrow");
    assert!(fires(&runtime, &agent, 3579, &narrow).is_empty());
    assert_eq!(
        fires(&runtime, &agent, 3580, &narrow),
        [true],
        "a margin inside the lead fires once, forced"
    );
    assert!(fires(&runtime, &agent, 3590, &narrow).is_empty());
}

const TWO_HOURS: Duration = Duration::from_secs(7200);

fn idle() -> AgentState {
    let mut agent = sleeping();
    agent.pending_waits.clear();
    agent
}

/// Load trusted repository `.rimz/agents/*.md` definitions through the real definition loader
/// against Claude and Codex harness bases.
fn loaded_project_profiles(defs: &[(&str, &str)]) -> crate::config::ProfilesConfig {
    let home = tempfile::tempdir().unwrap();
    let project = tempfile::tempdir().unwrap();
    std::fs::create_dir_all(home.path().join("agents")).unwrap();
    for kind in ["claude", "codex"] {
        std::fs::write(
            home.path().join(format!("agents/{kind}.md")),
            format!("---\ndescription: {kind} base\ntools: [Read]\n---\n{kind} house.\n"),
        )
        .unwrap();
    }
    std::fs::create_dir_all(project.path().join(".rimz/agents")).unwrap();
    for (name, frontmatter) in defs {
        std::fs::write(
            project.path().join(format!(".rimz/agents/{name}.md")),
            format!("---\n{frontmatter}---\n"),
        )
        .unwrap();
    }
    crate::trust::grant_with_roots(project.path(), home.path()).unwrap();
    let machine =
        crate::config::MachineConfig::parse_text(&home.path().join("config.toml"), "", home.path())
            .unwrap();
    let launch =
        crate::config::effective::load_with_roots(&machine, project.path(), home.path()).unwrap();
    assert!(
        launch.project_definition_errors().is_empty(),
        "unexpected project definition errors: {:?}",
        launch.project_definition_errors()
    );
    launch.profiles
}

fn profile(keep_warm: Option<KeepWarm>) -> Profile {
    let keep_warm_line = match keep_warm {
        Some(KeepWarm::Off) => "keep-warm: 'off'\n".to_owned(),
        Some(KeepWarm::For(duration)) => format!("keep-warm: {}s\n", duration.as_secs()),
        None => String::new(),
    };
    loaded_project_profiles(&[(
        "warm",
        &format!("description: Warm\nharness: claude\n{keep_warm_line}"),
    )])
    .0
    .remove("~warm")
    .unwrap()
}

fn team(keep_warm: Option<KeepWarm>) -> Team {
    let binding = |role: &str| RoleBinding {
        keep_warm: (role == "coder")
            .then_some(keep_warm)
            .flatten()
            .map(Into::into),
        ..toml::from_str(&format!("role = \"{role}\"\nprofile = \"warm\"")).unwrap()
    };
    let mut team: Team = toml::from_str("").unwrap();
    team.roles = vec![binding("coder"), binding("judge")];
    team
}

/// A solo profile `warm` and a team `forge` whose `coder` role holds for `role`.
fn policy(solo: Option<KeepWarm>, role: Option<KeepWarm>) -> SeatPolicy {
    let mut policy = SeatPolicy::default();
    policy.profiles_mut().0.insert("warm".into(), profile(solo));
    policy.teams_mut().0.insert("forge".into(), team(role));
    policy
}

#[test]
fn keep_warm_global_default_yields_to_the_profile_chain_and_excludes_children() {
    let held = SeatPolicy::default().with_profiles(loaded_project_profiles(&[
        ("base", "description: Base\nharness: claude\n"),
        ("warm", "description: Warm\nextends: base\nkeep-warm: 1h\n"),
        ("inherited", "description: Inherited\nextends: warm\n"),
        (
            "cold",
            "description: Cold\nextends: warm\nkeep-warm: 'off'\n",
        ),
        (
            "inherited-cold",
            "description: Inherited cold\nextends: cold\n",
        ),
        (
            "nearest",
            "description: Nearest\nextends: cold\nkeep-warm: 1h\n",
        ),
    ]));
    let harness = toml::from_str("keep_warm = '2h'").unwrap();
    let mut agent = idle();
    let actual: Vec<_> = [
        None,
        Some("~base"),
        Some("unlisted"),
        Some("~warm"),
        Some("~inherited"),
        Some("~cold"),
        Some("~inherited-cold"),
        Some("~nearest"),
    ]
    .into_iter()
    .map(|profile| {
        agent.profile = profile.map(str::to_owned);
        held.horizon(&agent, &[], &harness)
            .map(|duration| duration.as_secs())
    })
    .collect();
    assert_eq!(
        actual,
        [
            Some(7200),
            Some(7200),
            Some(7200),
            Some(3600),
            Some(3600),
            None,
            None,
            Some(3600)
        ]
    );
    agent.profile = None;
    agent.launch_depth = Some(1);
    assert_eq!(held.horizon(&agent, &[], &harness), Some(TWO_HOURS));
    agent.parent_agent_id = Some("parent".into());
    assert_eq!(held.horizon(&agent, &[], &harness), None);
    agent.parent_agent_id = None;
    let disabled = toml::from_str("keep_warm = '2h'\ncache_keepalive = false").unwrap();
    assert_eq!(held.holding(&agent, &[], &disabled, ts(3540)), None);
}

#[test]
fn keep_warm_global_team_default_preserves_overrides_and_while_only_fallback() {
    let harness = toml::from_str("keep_warm = '2h'").unwrap();
    let mut held = policy(Some(KeepWarm::For(Duration::from_secs(3600))), None);
    let mut agent = idle();
    agent.profile = Some("warm".into());
    agent.team = Some("forge".into());
    agent.role = Some("coder".into());
    let actual: Vec<_> = [
        (None, None),
        (Some("'1h'"), None),
        (Some("'off'"), None),
        (Some("'off'"), Some("'1h'")),
        (Some("'1h'"), Some("'off'")),
        (None, Some("{while = 'team.stage!=Done'}")),
        (Some("{max = 'off', while = 'team.stage!=Done'}"), None),
    ]
    .into_iter()
    .map(|(team_max, role_max)| {
        let team = held.teams_mut().0.get_mut("forge").unwrap();
        team.keep_warm = team_max.map(|raw| {
            toml::from_str::<Team>(&format!("keep-warm = {raw}"))
                .unwrap()
                .keep_warm
                .unwrap()
        });
        team.roles[0].keep_warm = role_max.map(|raw| {
            toml::from_str::<Team>(&format!("keep-warm = {raw}"))
                .unwrap()
                .keep_warm
                .unwrap()
        });
        held.horizon(&agent, &[], &harness)
            .map(|duration| duration.as_secs())
    })
    .collect();
    assert_eq!(
        actual,
        [
            Some(7200),
            Some(3600),
            None,
            Some(3600),
            None,
            Some(7200),
            Some(21600)
        ]
    );
}

#[test]
fn keep_warm_team_default_holds_seats_without_role_bindings() {
    let team: Team =
        toml::from_str("keep-warm = '2h'\nlayout = 'claude,codex'\nroles = []").unwrap();
    let policy =
        SeatPolicy::default().with_teams(TeamsConfig(std::collections::BTreeMap::from([(
            "peer".into(),
            team,
        )])));
    let mut seat = idle();
    seat.team = Some("peer".into());
    for role in [Some("claude"), None] {
        seat.role = role.map(str::to_owned);
        assert_eq!(
            policy.horizon(&seat, &[], &HarnessConfig::default()),
            Some(TWO_HOURS),
            "team default must reach role {role:?}"
        );
        assert_eq!(
            policy.holding(&seat, &[], &HarnessConfig::default(), ts(3540)),
            Some(TWO_HOURS),
            "consumer must hold role {role:?}"
        );
    }
}

#[test]
fn keep_warm_team_fields_follow_the_board_without_latching() {
    let roster = toml::from_str::<Team>(
        r#"
keep-warm = { max = "6h", while = "team.stage!=Done" }
roles = [
  {role = "scout", profile = "claude", keep-warm = {max = "1h", while = "team.stage=Plan"}},
  {role = "architect", profile = "claude"},
  {role = "coder", profile = "claude", keep-warm = {while = "off"}},
  {role = "reviewer", profile = "claude"},
  {role = "short", profile = "claude", keep-warm = "1h"},
  {role = "off", profile = "claude", keep-warm = "off"},
]
"#,
    );
    assert!(
        roster.is_ok(),
        "team keep-warm blocks must load: {roster:?}"
    );
    let held = SeatPolicy::default().with_teams(TeamsConfig(std::collections::BTreeMap::from([(
        "forge".into(),
        roster.unwrap(),
    )])));
    let root = tempfile::tempdir().unwrap();
    let mut seat = idle();
    seat.team = Some("forge".into());
    seat.worktree_path = Some(root.path().to_string_lossy().into_owned());
    let harness = HarnessConfig::default();
    for stage in ["Explore", "Plan", "Implement", "Done", "Review"] {
        std::fs::create_dir_all(root.path().join(".rimz/team")).unwrap();
        std::fs::write(
            root.path().join(".rimz/team/blackboard.md"),
            format!("Stage: {stage}\n"),
        )
        .unwrap();
        for role in ["scout", "architect", "coder", "reviewer", "short", "off"] {
            seat.role = Some(role.into());
            let hours = match role {
                "off" => None,
                "scout" => (stage == "Plan").then_some(1),
                "coder" => Some(6),
                "short" => (stage != "Done").then_some(1),
                _ => (stage != "Done").then_some(6),
            };
            let expected = hours.map(|hours| Duration::from_secs(hours * 3600));
            assert_eq!(
                held.horizon(&seat, &[], &harness),
                expected,
                "{role} at {stage}"
            );
            assert_eq!(
                held.holding(&seat, &[], &harness, ts(3540)),
                expected,
                "consumer {role} at {stage}"
            );
            assert_eq!(
                held.horizon(&tuned(seat.clone(), "3h"), &[], &harness),
                Some(Duration::from_secs(10800)),
                "a tune drops the while clause for {role} at {stage}"
            );
        }
    }
}

#[test]
fn keep_warm_while_unknown_reads_pass_and_while_only_uses_the_ping_cap() {
    let roster = toml::from_str::<Team>(
        r#"keep-warm = {while = "team.stage!=Done"}
roles = [{role = "coder", profile = "claude"}]"#,
    );
    assert!(roster.is_ok(), "while-only team must load: {roster:?}");
    let held = SeatPolicy::default().with_teams(TeamsConfig(std::collections::BTreeMap::from([(
        "forge".into(),
        roster.unwrap(),
    )])));
    let root = tempfile::tempdir().unwrap();
    let mut seat = idle();
    seat.team = Some("forge".into());
    seat.role = Some("coder".into());
    let harness = HarnessConfig::default();
    for board in [None, Some("# Board\n"), Some("Stage: Implement\n")] {
        if let Some(board) = board {
            std::fs::create_dir_all(root.path().join(".rimz/team")).unwrap();
            std::fs::write(root.path().join(".rimz/team/blackboard.md"), board).unwrap();
        }
        seat.worktree_path = Some(root.path().to_string_lossy().into_owned());
        assert_eq!(
            held.holding(&seat, &[], &harness, ts(3540)),
            harness.cache_keepalive_max
        );
    }
    seat.worktree_path = None;
    assert_eq!(
        held.horizon(&seat, &[], &harness),
        harness.cache_keepalive_max
    );
    let off = toml::from_str("cache_keepalive_max = 'off'").unwrap();
    assert_eq!(held.horizon(&seat, &[], &off), None);
    let global = toml::from_str("keep_warm = '2h'\ncache_keepalive_max = 'off'").unwrap();
    assert_eq!(held.horizon(&seat, &[], &global), Some(TWO_HOURS));
    seat.keepalive_since = Some(ts(0));
    seat.pinged_at = Some(ts(5 * 3600 + 60));
    assert_eq!(
        held.holding(&seat, &[], &harness, ts(5 * 3600 + 3540)),
        None,
        "the ping run cap still ends a while-held run"
    );
}

#[test]
fn keep_warm_while_stops_on_false_alone_even_beside_an_unread_term() {
    let root = tempfile::tempdir().unwrap();
    std::fs::create_dir_all(root.path().join(".rimz/team")).unwrap();
    std::fs::write(
        root.path().join(".rimz/team/blackboard.md"),
        "Stage: Implement\n",
    )
    .unwrap();
    let harness = HarnessConfig::default();
    // The board reads Implement; no checkout is on branch `gone`, so its stage is unread.
    for (clause, horizon) in [
        ("team.stage=Done && team.stage[gone]=Done", None),
        (
            "team.stage=Done || team.stage[gone]=Done",
            harness.cache_keepalive_max,
        ),
        ("team.stage[gone]=Done", harness.cache_keepalive_max),
    ] {
        let roster = toml::from_str::<Team>(&format!(
            "keep-warm = {{while = \"{clause}\"}}\nroles = [{{role = \"coder\", profile = \"claude\"}}]"
        ))
        .unwrap();
        let held = SeatPolicy::default().with_teams(TeamsConfig(std::collections::BTreeMap::from(
            [("forge".into(), roster)],
        )));
        let mut seat = idle();
        seat.team = Some("forge".into());
        seat.role = Some("coder".into());
        seat.worktree_path = Some(root.path().to_string_lossy().into_owned());
        assert_eq!(held.horizon(&seat, &[], &harness), horizon, "{clause}");
    }
}

#[test]
fn keep_warm_horizon_follows_role_or_profile_and_ttl_admission() {
    let two_hours = Some(KeepWarm::For(TWO_HOURS));
    let config = HarnessConfig::default();
    let mut solo = idle();
    solo.profile = Some("warm".into());
    assert_eq!(
        policy(two_hours, None).horizon(&solo, &[], &config),
        Some(TWO_HOURS)
    );
    assert_eq!(policy(None, two_hours).horizon(&solo, &[], &config), None);
    assert_eq!(
        policy(Some(KeepWarm::Off), None).horizon(&solo, &[], &config),
        None
    );
    solo.profile = Some("other".into());
    assert_eq!(policy(two_hours, None).horizon(&solo, &[], &config), None);

    let mut seat = idle();
    seat.profile = Some("warm".into());
    seat.team = Some("forge".into());
    seat.role = Some("coder".into());
    assert_eq!(
        policy(None, two_hours).horizon(&seat, &[], &config),
        Some(TWO_HOURS)
    );
    assert_eq!(
        policy(two_hours, None).horizon(&seat, &[], &config),
        None,
        "a seat's role decides, not the profile behind it"
    );
    seat.role = Some("judge".into());
    assert_eq!(
        policy(two_hours, two_hours).horizon(&seat, &[], &config),
        None
    );

    let held = policy(two_hours, None);
    solo.profile = Some("warm".into());
    for (kind, harness, expected) in [
        ("amp", "", None),
        (
            "amp",
            "[prompt_cache_ttl]\nfallback = '1h'",
            Some(TWO_HOURS),
        ),
        ("amp", "[prompt_cache_ttl]\nfallback = 'off'", None),
        ("amp", "[prompt_cache_ttl]\nfallback = 'infinite'", None),
        ("codex", "", Some(TWO_HOURS)),
        ("amp", "[prompt_cache_ttl]\namp = \"20m\"", None),
        ("amp", "[prompt_cache_ttl]\namp = \"1799s\"", None),
        ("amp", "[prompt_cache_ttl]\namp = \"30m\"", Some(TWO_HOURS)),
        ("claude", "[prompt_cache_ttl]\nclaude = \"5m\"", None),
        (
            "claude",
            "keep_warm_min_ttl = \"off\"\n[prompt_cache_ttl]\nclaude = \"5m\"",
            Some(TWO_HOURS),
        ),
        ("codex", "keep_warm_min_ttl = \"45m\"", None),
        ("claude", "[prompt_cache_ttl]\nclaude = \"off\"", None),
        ("claude", "[prompt_cache_ttl]\nclaude = \"infinite\"", None),
    ] {
        solo.kind = AgentKind::new_unchecked(kind);
        let harness: HarnessConfig = toml::from_str(harness).unwrap();
        assert_eq!(
            held.horizon(&solo, &[], &harness),
            expected,
            "{kind} {harness:?}"
        );
    }
}

#[test]
fn keep_warm_follows_a_project_profile_chain_and_skips_launched_children() {
    let config = HarnessConfig::default();
    let held = SeatPolicy::default().with_profiles(loaded_project_profiles(&[
        (
            "warm",
            "description: Warm\nharness: claude\nkeep-warm: 2h\n",
        ),
        ("child", "description: Child\nextends: warm\n"),
        ("grandchild", "description: Grandchild\nextends: child\n"),
        (
            "cold",
            "description: Cold\nextends: warm\nkeep-warm: 'off'\n",
        ),
    ]));
    let mut agent = idle();
    for (profile, expected) in [
        ("~child", Some(TWO_HOURS)),
        ("~grandchild", Some(TWO_HOURS)),
        ("~cold", None),
    ] {
        agent.profile = Some(profile.into());
        assert_eq!(held.horizon(&agent, &[], &config), expected, "{profile}");
    }
    agent.profile = Some("~warm".into());
    agent.launch_depth = Some(1);
    assert_eq!(
        held.horizon(&agent, &[], &config),
        Some(TWO_HOURS),
        "an agent-launched peer resolves its horizon"
    );
    agent.parent_agent_id = Some("parent".into());
    assert_eq!(
        held.horizon(&agent, &[], &config),
        None,
        "a rimz subagents child never resolves a horizon"
    );
}

#[test]
fn idle_compact_floor_follows_role_then_profile_chain_then_harness() {
    let harness: HarnessConfig = toml::from_str("idle_compact = \"100k\"").unwrap();
    let mut policy = policy(None, None);
    *policy.profiles_mut() = loaded_project_profiles(&[
        (
            "warm",
            "description: Warm\nharness: claude\nidle-compact: 30k\n",
        ),
        ("child", "description: Child\nextends: warm\n"),
        (
            "cold",
            "description: Cold\nextends: warm\nidle-compact: 'off'\n",
        ),
    ]);
    policy.teams_mut().0.get_mut("forge").unwrap().roles[0].idle_compact =
        Some(IdleCompact::Tokens(200_000));
    let mut agent = idle();
    for (profile, expected) in [
        ("~warm", Some(30_000)),
        ("~child", Some(30_000)),
        ("~cold", None),
        ("unlisted", Some(100_000)),
    ] {
        agent.profile = Some(profile.into());
        assert_eq!(
            policy.idle_compact_floor(&agent, &[], &harness),
            expected,
            "{profile}"
        );
    }

    agent.profile = Some("~warm".into());
    agent.team = Some("forge".into());
    agent.role = Some("coder".into());
    assert_eq!(
        policy.idle_compact_floor(&agent, &[], &harness),
        Some(200_000),
        "a TOML role override outranks the profile"
    );
    agent.launch_depth = Some(1);
    assert_eq!(
        policy.idle_compact_floor(&agent, &[], &harness),
        Some(200_000),
        "an agent-launched team peer resolves its role override"
    );
    agent.role = Some("judge".into());
    assert_eq!(
        policy.idle_compact_floor(&agent, &[], &harness),
        Some(30_000),
        "a role without an override reads its profile"
    );

    agent.parent_agent_id = Some("parent".into());
    assert_eq!(
        policy.idle_compact_floor(&agent, &[], &harness),
        None,
        "a rimz subagents child never compacts idly"
    );
}

#[test]
fn keep_warm_pings_an_idle_agent_each_window_until_the_horizon() {
    let config = HarnessConfig::default();
    let mut agent = idle();
    agent.profile = Some("warm".into());
    let held = policy(Some(KeepWarm::For(TWO_HOURS)), None);
    let due = |agent: &AgentState, now: i64| {
        should_keepalive(
            agent,
            &config,
            held.holding(agent, &[], &config, ts(now)),
            ts(now),
        )
    };
    assert!(
        !should_keepalive(&agent, &config, None, ts(3540)),
        "no keep-warm"
    );
    assert!(!due(&agent, 3539));
    assert!(due(&agent, 3540));
    assert!(!due(&agent, 3600));
    agent.status = AgentStatus::Success;
    assert!(due(&agent, 3540));
    for status in [
        AgentStatus::Running,
        AgentStatus::Failed,
        AgentStatus::Paused,
    ] {
        agent.status = status;
        assert!(!due(&agent, 3540), "{status:?}");
    }
    agent.status = AgentStatus::Idle;
    // A ping moves only the request anchor, never the last real turn's end.
    agent.pinged_at = Some(ts(3545));
    assert!(due(&agent, 7085));
    agent.pinged_at = Some(ts(7090));
    assert!(!due(&agent, 10_630), "horizon passed at 7210");
    assert!(
        policy(Some(KeepWarm::For(Duration::from_secs(3 * 3600))), None)
            .holding(&agent, &[], &config, ts(10_630))
            .is_some()
    );
    agent.turn_started_at = Some(ts(7092));
    agent.turn_ended_at = Some(ts(7095));
    assert!(due(&agent, 10_632), "a real turn restarts the horizon");

    let mut disabled = config.clone();
    disabled.cache_keepalive = false;
    assert!(!should_keepalive(
        &agent,
        &disabled,
        held.holding(&agent, &[], &disabled, ts(10_632)),
        ts(10_632)
    ));
}

#[test]
fn keep_warm_and_the_sleeping_path_both_continue_after_done() {
    let config = HarnessConfig::default();
    let root = tempfile::tempdir().unwrap();
    let mut seat = idle();
    seat.team = Some("forge".into());
    seat.role = Some("coder".into());
    seat.worktree_path = Some(root.path().to_string_lossy().into_owned());
    let held = policy(None, Some(KeepWarm::For(TWO_HOURS)));
    let due = |agent: &AgentState| {
        should_keepalive(
            agent,
            &config,
            held.holding(agent, &[], &config, ts(3540)),
            ts(3540),
        )
    };
    std::fs::create_dir_all(root.path().join(".rimz/team")).unwrap();
    std::fs::write(
        root.path().join(".rimz/team/blackboard.md"),
        "Stage: Review (@judge)\n",
    )
    .unwrap();
    assert!(due(&seat));
    std::fs::create_dir_all(root.path().join(".rimz/team")).unwrap();
    std::fs::write(
        root.path().join(".rimz/team/blackboard.md"),
        "Stage: Done\n",
    )
    .unwrap();
    assert!(due(&seat), "a plain duration continues after Done");
    let mut sleeper = sleeping();
    sleeper.team = seat.team.clone();
    sleeper.role = seat.role.clone();
    sleeper.worktree_path = seat.worktree_path.clone();
    assert!(due(&sleeper), "a pending wait still keeps its cache");
}

#[test]
fn keep_warm_holds_only_an_agent_it_can_still_ping() {
    let root = tempfile::tempdir().unwrap();
    let held = policy(
        Some(KeepWarm::For(TWO_HOURS)),
        Some(KeepWarm::For(TWO_HOURS)),
    );
    let on = HarnessConfig::default();
    let holding =
        |agent: &AgentState, config: &HarnessConfig| held.holding(agent, &[], config, ts(3540));
    let mut solo = idle();
    solo.profile = Some("warm".into());
    assert_eq!(holding(&solo, &on), Some(TWO_HOURS));
    let mut success = solo.clone();
    success.status = AgentStatus::Success;
    assert_eq!(holding(&success, &on), Some(TWO_HOURS));
    // Sleeping is a rested row with armed waits, never a stored status.
    let mut asleep = sleeping();
    asleep.profile = Some("warm".into());
    assert_eq!(asleep.effective_status(ts(3_000)), AgentStatus::Sleeping);
    assert_eq!(holding(&asleep, &on), Some(TWO_HOURS));

    let off: HarnessConfig = toml::from_str("cache_keepalive = false").unwrap();
    assert_eq!(holding(&solo, &off), None, "no ping can maintain the hold");
    let mut running = solo.clone();
    running.status = AgentStatus::Running;
    assert_eq!(holding(&running, &on), None);
    // A clean end parked on background work rests in the lifecycle itself, so
    // its pings fold inert and the hold stands. A Running row only a provider
    // marker settled rests where the durable fold cannot see, so a ping there
    // would fold as work: it is not held.
    let mut background = running.clone();
    background.phase = crate::agents::TurnPhase::Parked;
    assert_eq!(background.effective_status(ts(3_000)), AgentStatus::Success);
    assert_eq!(holding(&background, &on), Some(TWO_HOURS));
    let mut settled = running.clone();
    settled.last_activity = ts(10);
    settled.context = Some(crate::agents::AgentContext {
        settle: Some(crate::agents::TurnSettle::new(
            ts(20),
            crate::agents::TurnSettleOutcome::Complete,
        )),
        ..crate::agents::AgentContext::default()
    });
    assert_eq!(settled.effective_status(ts(3_000)), AgentStatus::Success);
    assert_eq!(holding(&settled, &on), None);
    let mut compacting = solo.clone();
    compacting.compacting_since = Some(ts(3000));
    assert_eq!(holding(&compacting, &on), None);
    let mut parked = solo.clone();
    parked.budget_park = Some(crate::agents::BudgetPark {
        cap_usd: 1.0,
        spend_usd: 1.0,
        window: crate::agents::BudgetWindow::Session,
        at: Timestamp::UNIX_EPOCH,
        scope: crate::agents::BudgetScope::Agent,
        account_kind: None,
        resets_at: None,
        reset_window: None,
    });
    assert_eq!(holding(&parked, &on), None);
    let mut asking = solo.clone();
    asking.status = AgentStatus::Waiting;
    asking.waiting_since = Some(asking.last_activity);
    assert_eq!(holding(&asking, &on), None);
    let mut child = solo.clone();
    child.parent_agent_id = Some("parent".into());
    assert_eq!(holding(&child, &on), None);

    let mut seat = solo.clone();
    seat.team = Some("forge".into());
    seat.role = Some("coder".into());
    seat.worktree_path = Some(root.path().to_string_lossy().into_owned());
    assert_eq!(holding(&seat, &on), Some(TWO_HOURS));
    std::fs::create_dir_all(root.path().join(".rimz/team")).unwrap();
    std::fs::write(
        root.path().join(".rimz/team/blackboard.md"),
        "Stage: Done\n",
    )
    .unwrap();
    assert_eq!(
        holding(&seat, &on),
        Some(TWO_HOURS),
        "Done alone does not end a hold"
    );

    assert_eq!(
        holding(&solo, &on).map(|_| held.holding(&solo, &[], &on, ts(3600))),
        Some(None),
        "a missed window leaves the cache cold, so nothing holds it"
    );
    let mut stopping = solo.clone();
    stopping.idle_stop = Some(crate::agents::PendingIdleStop {
        stop: crate::agents::IdleStop {
            after_secs: 600,
            requested_at: ts(20),
            requested_by: None,
        },
        due_at: None,
    });
    assert_eq!(
        holding(&stopping, &on),
        None,
        "a requested stop ends the hold"
    );

    let short: HarnessConfig = toml::from_str("[prompt_cache_ttl]\nclaude = \"5m\"").unwrap();
    assert_eq!(
        holds(&solo, Some(TWO_HOURS), &short, ts(3540)),
        None,
        "a published horizon is re-admitted against the current floor"
    );
    assert_eq!(
        holds(&solo, Some(TWO_HOURS), &on, ts(3540)),
        Some(TWO_HOURS)
    );
}

#[test]
fn keepalive_prompt_names_waits_only_when_there_are_some() {
    assert_eq!(
        prompt(&idle(), ts(3540), None),
        "Cache keepalive, no action needed."
    );
}

#[test]
fn keep_warm_holds_only_while_the_cap_permits_another_ping() {
    let config = HarnessConfig::default();
    let cap = 6 * 3600;
    let held = policy(Some(KeepWarm::For(Duration::from_secs(12 * 3600))), None);
    let mut agent = idle();
    agent.profile = Some("warm".into());
    agent.keepalive_since = Some(ts(0));
    let due = |agent: &AgentState, now: i64| {
        let holding = held.holding(agent, &[], &config, ts(now));
        (holding, should_keepalive(agent, &config, holding, ts(now)))
    };
    agent.pinged_at = Some(ts(cap - 3541));
    assert_eq!(
        due(&agent, cap - 1),
        (Some(Duration::from_secs(12 * 3600)), true),
        "the final ping is still held"
    );
    agent.pinged_at = Some(ts(cap - 3540));
    assert_eq!(
        due(&agent, cap - 3000),
        (None, false),
        "after the final ping the horizon no longer holds"
    );
    let mut uncapped = config.clone();
    uncapped.cache_keepalive_max = None;
    assert!(
        held.holding(&agent, &[], &uncapped, ts(cap - 3000))
            .is_some()
    );
}

#[test]
fn helper_rechecks_the_horizon_before_pinging() {
    let dir = tempfile::tempdir().unwrap();
    let workspace_id = WorkspaceId::from_project_root(dir.path());
    let runtime = RuntimePaths::under(workspace_id.clone(), dir.path()).unwrap();
    runtime.ensure_dirs().unwrap();
    let mut agent = idle();
    agent.profile = Some("warm".into());
    let mut snapshot =
        SidebarSnapshot::build_with_agents(workspace_id, vec![agent.clone()], ts(3540));
    std::sync::Arc::make_mut(&mut snapshot.agent_panes).push(crate::store::snapshot::PaneAgent {
        checkout: None,
        root_lane: false,
        lane: None,
        kind: agent.kind.clone(),
        kind_ordinal: None,
        name: None,
        name_explicit: false,
        profile: None,
        role: None,
        channel: None,
        agent_id: Some(agent.agent_id.clone()),
        pane_id: PaneId::parse("tmux:%1").unwrap(),
        pane_pid: None,
        worktree_path: None,
        worktree_branch: None,
    });
    let config = HarnessConfig::default();
    let held = policy(Some(KeepWarm::For(TWO_HOURS)), None);
    keepalive_agents_with(
        &snapshot,
        &runtime,
        &RoomCapacities::default(),
        &config,
        &SeatPolicy::default(),
        |_| panic!("no keep-warm, no ping"),
    );
    let mut requests = Vec::new();
    keepalive_agents_with(
        &snapshot,
        &runtime,
        &RoomCapacities::default(),
        &config,
        &held,
        |request| {
            requests.push(request.clone());
        },
    );
    assert_eq!(requests.len(), 1);
    let (_, holding) = requests[0]
        .target(&snapshot, &runtime, &config, &held, ts(3540))
        .expect("still due");
    assert_eq!(holding, Some(TWO_HOURS));
    let mut retuned = snapshot.clone();
    std::sync::Arc::make_mut(&mut retuned.agents)[0] = tuned(agent, "off");
    assert!(
        requests[0]
            .target(&retuned, &runtime, &config, &held, ts(3540))
            .is_none(),
        "keep-warm off landed after the producer claimed its ping"
    );
    assert!(
        requests[0]
            .target(
                &snapshot,
                &runtime,
                &config,
                &SeatPolicy::default(),
                ts(3540)
            )
            .is_none(),
        "keep-warm removed from the definition since the producer fired"
    );
    let mut shortened = snapshot.clone();
    std::sync::Arc::make_mut(&mut shortened.agents)[0].turn_ended_at = Some(ts(-7200));
    assert!(
        requests[0]
            .target(&shortened, &runtime, &config, &held, ts(3540))
            .is_none(),
        "horizon passed since the producer fired"
    );
}

fn usage_window(used: Option<u8>, reset: i64, mins: u32, scope: Option<&str>) -> RateLimitWindow {
    RateLimitWindow {
        scope: scope.map(|id| crate::agents::RateLimitWindowScope {
            id: id.into(),
            label: id.into(),
        }),
        used_percentage: used,
        resets_at: Some(ts(reset)),
        duration_mins: Some(mins),
        ..Default::default()
    }
}

/// The login's capacity as the producer's once-per-pass read hands it over.
fn capacities(agent: &AgentState, windows: Vec<RateLimitWindow>) -> RoomCapacities<'static> {
    BTreeMap::from([(agent.login_key(), ProviderCapacity::from_windows(windows))]).into()
}

fn write_capacity(runtime: &RuntimePaths, agent: &AgentState, windows: Vec<RateLimitWindow>) {
    let cache = crate::agents::RateLimitsCache {
        entries: [(
            agent.login_key().into(),
            crate::agents::RateLimitCacheEntry {
                limits: crate::agents::AgentRateLimits { windows },
                ..Default::default()
            },
        )]
        .into(),
        ..Default::default()
    };
    crate::disk::atomic::write_temp_then_rename_cache(
        &crate::agents::RateLimitsCache::shared_path(runtime),
        &cache,
    )
    .unwrap();
}

/// The producer's fires for `agent` at 3540 s, and whether it left a claim file behind.
fn producer_fires(agent: &AgentState, capacities: &RoomCapacities<'_>) -> (usize, bool) {
    let dir = tempfile::tempdir().unwrap();
    let workspace_id = WorkspaceId::from_project_root(dir.path());
    let runtime = RuntimePaths::under(workspace_id.clone(), dir.path()).unwrap();
    runtime.ensure_dirs().unwrap();
    let snapshot = paned(agent, workspace_id, 3540);
    let config = HarnessConfig::default();
    let mut fires = 0;
    keepalive_agents_with(
        &snapshot,
        &runtime,
        capacities,
        &config,
        &SeatPolicy::default(),
        |_| fires += 1,
    );
    let claimed = std::fs::read_dir(runtime.live_path("cache-keepalive"))
        .is_ok_and(|mut entries| entries.next().is_some());
    (fires, claimed)
}

#[test]
fn a_spent_window_blocking_the_model_stops_the_ping_and_leaves_no_claim() {
    let mut agent = sleeping();
    agent.model = Some("claude-opus-4-6".into());
    for (case, windows) in [
        ("5-hour", vec![usage_window(Some(100), 9_000, 300, None)]),
        (
            "weekly",
            vec![
                usage_window(Some(40), 9_000, 300, None),
                usage_window(Some(100), 90_000, 10_080, None),
            ],
        ),
        (
            "model sub-cap",
            vec![
                usage_window(Some(40), 9_000, 300, None),
                usage_window(Some(100), 90_000, 10_080, Some("model:opus")),
            ],
        ),
    ] {
        assert_eq!(
            producer_fires(&agent, &capacities(&agent, windows)),
            (0, false),
            "{case}: no ping and no claim, so the ping can fire after the reset"
        );
    }
}

#[test]
fn a_ping_still_goes_out_without_a_spent_window_for_the_model() {
    let mut agent = sleeping();
    agent.model = Some("claude-opus-4-6".into());
    for (case, capacities) in [
        ("no reading", RoomCapacities::default()),
        (
            "no known percentage",
            capacities(&agent, vec![usage_window(None, 9_000, 300, None)]),
        ),
        (
            "reset passed",
            capacities(&agent, vec![usage_window(Some(100), 3_000, 300, None)]),
        ),
        (
            "another model's sub-cap",
            capacities(
                &agent,
                vec![
                    usage_window(Some(40), 9_000, 300, None),
                    usage_window(Some(100), 90_000, 10_080, Some("model:sonnet")),
                ],
            ),
        ),
    ] {
        assert_eq!(producer_fires(&agent, &capacities), (1, true), "{case}");
    }
}

#[test]
fn helper_declines_a_window_spent_after_the_producer_claimed() {
    let dir = tempfile::tempdir().unwrap();
    let workspace_id = WorkspaceId::from_project_root(dir.path());
    let runtime = RuntimePaths::under(workspace_id.clone(), dir.path()).unwrap();
    runtime.ensure_dirs().unwrap();
    let mut agent = idle();
    agent.profile = Some("warm".into());
    let snapshot = paned(&agent, workspace_id, 3540);
    let config = HarnessConfig::default();
    let held = policy(Some(KeepWarm::For(TWO_HOURS)), None);
    let mut requests = Vec::new();
    keepalive_agents_with(
        &snapshot,
        &runtime,
        &RoomCapacities::default(),
        &config,
        &held,
        |request| {
            requests.push(request.clone());
        },
    );
    let [request] = requests.as_slice() else {
        panic!("one fire, got {requests:?}")
    };
    let due = || request.target(&snapshot, &runtime, &config, &held, ts(3540));
    assert!(due().is_some(), "no cache file pings as today");
    std::fs::write(
        crate::agents::RateLimitsCache::shared_path(&runtime),
        b"{not json",
    )
    .unwrap();
    assert!(due().is_some(), "an unreadable cache pings as today");
    write_capacity(&runtime, &agent, vec![usage_window(None, 9_000, 300, None)]);
    assert!(
        due().is_some(),
        "a reading with no known percentage pings as today"
    );
    write_capacity(
        &runtime,
        &agent,
        vec![usage_window(Some(100), 9_000, 300, None)],
    );
    assert!(
        due().is_none(),
        "the window filled after the producer claimed"
    );
    assert_eq!(
        held.holding(&agent, &[], &config, ts(3540)),
        Some(TWO_HOURS),
        "the hold the card, idle compaction and hibernation read is unchanged"
    );
}

#[test]
fn a_pass_reads_the_capacity_cache_once_and_only_for_an_agent_otherwise_due() {
    let dir = tempfile::tempdir().unwrap();
    let workspace_id = WorkspaceId::from_project_root(dir.path());
    let runtime = RuntimePaths::under(workspace_id.clone(), dir.path()).unwrap();
    runtime.ensure_dirs().unwrap();
    let agent = sleeping();
    let logins = crate::agents::RoomLoginSet::native().with_agents(std::slice::from_ref(&agent));
    let capacities = RoomCapacities::new(&runtime, &logins);
    write_capacity(
        &runtime,
        &agent,
        vec![usage_window(Some(100), 9_000, 300, None)],
    );
    let config = HarnessConfig::default();
    let mut pings_off = config.clone();
    pings_off.cache_keepalive = false;
    keepalive_agents(
        &paned(&agent, workspace_id.clone(), 3540),
        &runtime,
        &capacities,
        &pings_off,
        &SeatPolicy::default(),
    );
    let mut fires = 0;
    keepalive_agents_with(
        &paned(&agent, workspace_id.clone(), 60),
        &runtime,
        &capacities,
        &config,
        &SeatPolicy::default(),
        |_| fires += 1,
    );
    assert!(
        capacities.readings.get().is_none(),
        "pings off, and an agent not yet due, read nothing"
    );
    let snapshot = paned(&agent, workspace_id, 3540);
    keepalive_agents_with(
        &snapshot,
        &runtime,
        &capacities,
        &config,
        &SeatPolicy::default(),
        |_| fires += 1,
    );
    assert_eq!(fires, 0, "the spent window read on first use");
    write_capacity(
        &runtime,
        &agent,
        vec![usage_window(Some(40), 9_000, 300, None)],
    );
    keepalive_agents_with(
        &snapshot,
        &runtime,
        &capacities,
        &config,
        &SeatPolicy::default(),
        |_| fires += 1,
    );
    assert_eq!(fires, 0, "the pass keeps its one reading");
    assert!(
        capacities.credits.get().is_none(),
        "the ping never reads the credits cache"
    );
}

/// A credits cache holding `agent`'s login with unlimited paid extra usage, observed at `now`.
fn usable_paid(agent: &AgentState, now: i64) -> crate::agents::credits::CreditsCache {
    crate::agents::credits::CreditsCache::with_extra_credits(
        agent.login_key(),
        crate::agents::ExtraCredits::Unlimited,
        crate::agents::Entitlement::Ok,
        ts(now),
    )
}

#[test]
fn a_spent_window_stops_the_ping_even_when_paid_extra_usage_carries_it() {
    let agent = sleeping();
    let spent = || capacities(&agent, vec![usage_window(Some(100), 9_000, 300, None)]);
    assert_eq!(
        producer_fires(&agent, &spent().with_credits(usable_paid(&agent, 3540))),
        (0, false),
        "the ping reads the subscription windows alone"
    );
    assert!(
        !spent()
            .with_credits(usable_paid(&agent, 3540))
            .compaction_blocked(&agent, ts(3540)),
        "while a compaction on the same reading goes"
    );
}

#[test]
fn a_pass_reads_the_credits_cache_once_and_only_for_a_spent_window() {
    let dir = tempfile::tempdir().unwrap();
    let workspace_id = WorkspaceId::from_project_root(dir.path());
    let runtime = RuntimePaths::under(workspace_id, dir.path()).unwrap();
    runtime.ensure_dirs().unwrap();
    let first = sleeping();
    let mut second = sleeping();
    second.agent_id = "second".into();
    let seats = [first.clone(), second.clone()];
    let logins = crate::agents::RoomLoginSet::native().with_agents(&seats);
    let now = ts(3540);
    write_capacity(
        &runtime,
        &first,
        vec![usage_window(Some(40), 9_000, 300, None)],
    );
    let quiet = RoomCapacities::new(&runtime, &logins);
    assert!(!quiet.compaction_blocked(&first, now));
    assert!(
        quiet.credits.get().is_none(),
        "a window with room left reads no credits"
    );
    write_capacity(
        &runtime,
        &first,
        vec![usage_window(Some(100), 9_000, 300, None)],
    );
    let pass = RoomCapacities::new(&runtime, &logins);
    assert!(pass.compaction_blocked(&first, now), "no credits file");
    assert!(
        pass.credits.get().is_some(),
        "read on the first spent window"
    );
    crate::disk::atomic::write_temp_then_rename_cache(
        &runtime.shared_credits_path(),
        &usable_paid(&first, 3540),
    )
    .unwrap();
    assert!(
        pass.compaction_blocked(&second, now),
        "a second due seat reuses the pass's one credits reading"
    );
    assert!(
        !RoomCapacities::new(&runtime, &logins).compaction_blocked(&second, now),
        "the next pass reads the paid extra usage that now carries the login"
    );
}

#[test]
fn a_refused_model_stops_the_ping_at_the_producer_and_the_helper_until_it_clears() {
    let mut agent = sleeping();
    agent.model = Some("claude-opus-4-6".into());
    let unspent = vec![usage_window(Some(40), 9_000, 300, None)];
    let refused: RoomCapacities<'static> = BTreeMap::from([(
        agent.login_key(),
        ProviderCapacity::from_windows(unspent.clone()).with_refusal(
            "claude-opus-4-6",
            ts(0),
            "Opus 4.6 requires usage credits.",
        ),
    )])
    .into();
    assert_eq!(producer_fires(&agent, &refused), (0, false));
    assert_eq!(
        producer_fires(&agent, &capacities(&agent, unspent.clone())),
        (1, true)
    );

    let dir = tempfile::tempdir().unwrap();
    let workspace_id = WorkspaceId::from_project_root(dir.path());
    let runtime = RuntimePaths::under(workspace_id.clone(), dir.path()).unwrap();
    runtime.ensure_dirs().unwrap();
    let mut agent = idle();
    agent.profile = Some("warm".into());
    agent.model = Some("claude-opus-4-6".into());
    let snapshot = paned(&agent, workspace_id, 3540);
    let config = HarnessConfig::default();
    let held = policy(Some(KeepWarm::For(TWO_HOURS)), None);
    let mut requests = Vec::new();
    keepalive_agents_with(
        &snapshot,
        &runtime,
        &RoomCapacities::default(),
        &config,
        &held,
        |request| requests.push(request.clone()),
    );
    let [request] = requests.as_slice() else {
        panic!("one fire, got {requests:?}")
    };
    let due = || request.target(&snapshot, &runtime, &config, &held, ts(3540));
    write_capacity(&runtime, &agent, unspent);
    let record = |succeeded: &str| {
        format!(
            r#"{{"logins":{{"{}":{{"opus 4.6":{{"refused_at":"{}"{succeeded}}}}}}}}}"#,
            agent.login_key(),
            ts(0)
        )
    };
    std::fs::write(runtime.shared_model_refusals_path(), record("")).unwrap();
    assert!(due().is_none(), "the helper's recheck reads the refusal");
    std::fs::write(
        runtime.shared_model_refusals_path(),
        record(&format!(r#","succeeded_at":"{}""#, ts(60))),
    )
    .unwrap();
    assert!(due().is_some(), "a cleared refusal pings again");
}

#[test]
fn seat_policy_resolves_keep_warm_idle_compact_and_smart_compact_from_profile_and_kind_base() {
    use crate::agents::LaunchRecord;
    use crate::config::effective::ProfileScope;
    use crate::store::message::AutoCompact;

    let root = tempfile::tempdir().unwrap();
    std::fs::create_dir(root.path().join("agents")).unwrap();
    std::fs::create_dir(root.path().join("subagents")).unwrap();
    for (rel, content) in [
        (
            "agents/antigravity.md",
            "---\ndescription: Antigravity base\nsmart-compact: 50k\nidle-compact: 50k\nkeep-warm: 1h\ntools: [Read]\n---\nAntigravity.",
        ),
        (
            "agents/codex.md",
            "---\ndescription: Codex base\nsmart-compact: 120k\nidle-compact: 120k\nkeep-warm: 2h\ntools: [Read]\n---\nCodex.",
        ),
        (
            "agents/astra.md",
            "---\ndescription: Astra\nharness: codex\nmodel: astra\nsmart-compact: 80k\nidle-compact: 90k\nkeep-warm: 3h\n---\nAstra.",
        ),
        (
            "agents/reviewer.md",
            "---\ndescription: Reviewer\nharness: antigravity\n---\nReviewer.",
        ),
        (
            "agents/writer.md",
            "---\ndescription: Writer\nharness: antigravity\nsmart-compact: 70k\nidle-compact: 70k\nkeep-warm: 4h\n---\nWriter.",
        ),
        (
            "subagents/advisor.md",
            "---\ndescription: Advisor\nharness: antigravity\n---\nAdvisor.",
        ),
    ] {
        std::fs::write(root.path().join(rel), content).unwrap();
    }
    let machine = MachineConfig::default();
    let definitions = crate::config::definitions::load(
        root.path(),
        crate::config::definitions::SkillCheck::Skip,
        &machine.agents.commands,
        &root.path().join("config.toml"),
        &machine.tiers,
        None,
    );
    assert!(definitions.errors.is_empty(), "{:?}", definitions.errors);
    let teams: TeamsConfig = toml::from_str(
        "[forge]\nkeep-warm = '5h'\nroles = [{role = 'lead', profile = 'reviewer'}]",
    )
    .unwrap();
    let policy = SeatPolicy::default()
        .with_teams(teams)
        .with_profiles(definitions.agent_profiles)
        .with_subagent_profiles(definitions.subagent_profiles);
    let harness: HarnessConfig =
        toml::from_str("keep_warm = '30m'\nidle_compact = '40k'\nsmart_compact = '30k'").unwrap();
    let make = |kind: &str,
                profile: Option<&str>,
                legacy_agent: Option<&str>,
                child: bool,
                scope: Option<ProfileScope>,
                team: Option<&str>| {
        let mut agent = idle();
        agent.kind = AgentKind::new_unchecked(kind);
        agent.profile = profile.map(str::to_owned);
        agent.profile_scope = scope;
        if child {
            agent.parent_agent_id = Some("parent".into());
            agent.launch_depth = Some(1);
        }
        if let Some(team) = team {
            agent.team = Some(team.to_owned());
            agent.role = Some("lead".to_owned());
        }
        if let Some(base) = legacy_agent {
            agent.record = Some(Box::new(LaunchRecord {
                agent: Some(base.to_owned()),
                ..Default::default()
            }));
        }
        agent
    };
    let read = |agent: &AgentState| {
        let configured = policy.configured_values(agent, &[], &harness);
        (
            configured.keep_warm.map(|(max, _)| max.as_secs()),
            configured.idle_compact,
            configured.smart_compact,
        )
    };
    let cases = [
        (
            "child advisor on codex uses codex base not antigravity",
            make(
                "codex",
                Some("advisor"),
                None,
                true,
                Some(ProfileScope::Subagents),
                None,
            ),
        ),
        (
            "direct --subagent-profile advisor on codex drops direct-only fields",
            make(
                "codex",
                Some("advisor"),
                None,
                false,
                Some(ProfileScope::Subagents),
                None,
            ),
        ),
        (
            "direct reviewer on codex reads codex base",
            make("codex", Some("reviewer"), None, false, None, None),
        ),
        (
            "direct reviewer on codex ignores legacy record.agent",
            make("codex", Some("reviewer"), Some("astra"), false, None, None),
        ),
        (
            "direct writer on codex keeps writer values",
            make("codex", Some("writer"), None, false, None, None),
        ),
        (
            "bare codex reads codex base",
            make("codex", None, None, false, None, None),
        ),
        (
            "bare codex with legacy record.agent reads codex base",
            make("codex", None, Some("astra"), false, None, None),
        ),
        (
            "team seat on codex keeps team keep-warm and inherits codex base compacting",
            make("codex", Some("reviewer"), None, false, None, Some("forge")),
        ),
        (
            "bare pi with no harness base falls back to harness defaults",
            make("pi", None, None, false, None, None),
        ),
    ];
    let actual: Vec<_> = cases
        .iter()
        .map(|(label, agent)| (*label, read(agent)))
        .collect();
    let expected = vec![
        (
            "child advisor on codex uses codex base not antigravity",
            (None, None, Some(AutoCompact::Tokens(120_000))),
        ),
        (
            "direct --subagent-profile advisor on codex drops direct-only fields",
            (Some(1800), Some(40_000), Some(AutoCompact::Tokens(120_000))),
        ),
        (
            "direct reviewer on codex reads codex base",
            (
                Some(7200),
                Some(120_000),
                Some(AutoCompact::Tokens(120_000)),
            ),
        ),
        (
            "direct reviewer on codex ignores legacy record.agent",
            (
                Some(7200),
                Some(120_000),
                Some(AutoCompact::Tokens(120_000)),
            ),
        ),
        (
            "direct writer on codex keeps writer values",
            (
                Some(14_400),
                Some(70_000),
                Some(AutoCompact::Tokens(70_000)),
            ),
        ),
        (
            "bare codex reads codex base",
            (
                Some(7200),
                Some(120_000),
                Some(AutoCompact::Tokens(120_000)),
            ),
        ),
        (
            "bare codex with legacy record.agent reads codex base",
            (
                Some(7200),
                Some(120_000),
                Some(AutoCompact::Tokens(120_000)),
            ),
        ),
        (
            "team seat on codex keeps team keep-warm and inherits codex base compacting",
            (
                Some(18_000),
                Some(120_000),
                Some(AutoCompact::Tokens(120_000)),
            ),
        ),
        (
            "bare pi with no harness base falls back to harness defaults",
            (Some(1800), Some(40_000), Some(AutoCompact::Tokens(30_000))),
        ),
    ];
    assert_eq!(actual, expected);
}

#[test]
fn no_report_peer_launch_draws_no_sleep_wait_or_keepalive_ping() {
    use crate::agents::{LaunchedBy, PermissionMode, ReportTo};
    use crate::ids::{AgentKind, AgentSessionId, WorkspaceId};
    use crate::store::run::{self, PeerRun, RunRecord};
    use crate::store::snapshot::SidebarSnapshot;

    let config = HarnessConfig::default();
    let project_with = |explicit: Option<bool>| {
        let dir = tempfile::tempdir().unwrap();
        let workspace = WorkspaceId::from_project_root(dir.path());
        let paths = crate::StatePaths::under(workspace.clone(), dir.path()).unwrap();

        let mut launcher = AgentState::stub("claude", "boss", AgentStatus::Idle);
        launcher.launch_id = Some(AgentSessionId::from("boss-launch"));
        launcher.turn_started_at = Some(ts(0));
        launcher.turn_ended_at = Some(ts(10));

        let mut peer = AgentState::stub("claude", "peer", AgentStatus::Running);
        peer.launch_id = Some(AgentSessionId::from("peer-launch"));
        peer.launched_by = Some(LaunchedBy {
            kind: AgentKind::new_unchecked("claude"),
            agent_id: AgentSessionId::from("boss-launch"),
        });

        let mut record = RunRecord::new(
            workspace.clone(),
            AgentKind::new_unchecked("claude"),
            PermissionMode::Auto,
            "task".to_owned(),
            dir.path().to_path_buf(),
        );
        record.agent_name = Some("peer".to_owned());
        record.agent_id = Some(AgentSessionId::from("peer"));
        record.peer = Some(PeerRun {
            launch_id: AgentSessionId::from("peer-launch"),
            opened_by: Vec::new(),
        });
        record.report_to = ReportTo::resolve(explicit, false, false);
        run::write(&paths.runs_dir, &record).unwrap();

        let mut snapshot =
            SidebarSnapshot::build_with_agents(workspace, vec![launcher, peer], ts(3540));
        crate::harness::schedule::pending::project_pending_waits(&mut snapshot, &paths, None);
        snapshot
            .agents
            .iter()
            .find(|agent| agent.agent_id.as_str() == "boss")
            .cloned()
            .expect("launcher row")
    };

    // Default persistent launch: no wait, not Sleeping, no keepalive ping.
    let default_launcher = project_with(None);
    assert!(default_launcher.pending_waits.is_empty());
    assert_ne!(
        default_launcher.effective_status(ts(3540)),
        AgentStatus::Sleeping
    );
    assert!(!should_keepalive(
        &default_launcher,
        &config,
        None,
        ts(3540)
    ));

    // Opted-in persistent launch: pending wait, Sleeping, keepalive ping due.
    let opted_launcher = project_with(Some(true));
    assert_eq!(opted_launcher.pending_waits.len(), 1);
    assert_eq!(
        opted_launcher.effective_status(ts(3540)),
        AgentStatus::Sleeping
    );
    assert!(should_keepalive(&opted_launcher, &config, None, ts(3540)));
}

#[test]
fn seat_policy_keeps_home_team_seat_on_machine_team_when_repo_shadows_name() {
    let home = tempfile::tempdir().unwrap();
    let project = tempfile::tempdir().unwrap();
    std::fs::create_dir_all(home.path().join("agents")).unwrap();
    std::fs::create_dir_all(home.path().join("teams")).unwrap();
    std::fs::create_dir_all(project.path().join(".rimz/agents")).unwrap();
    std::fs::create_dir_all(project.path().join(".rimz/teams")).unwrap();
    std::fs::write(
        home.path().join("agents/reviewer.md"),
        "---\ndescription: Home reviewer\nharness: claude\n---\nHome reviewer.\n",
    )
    .unwrap();
    std::fs::write(
        home.path().join("teams/crew.md"),
        "---\ndescription: Home crew\nleader: lead\nkeep-warm: 2h\nstages: [HomeStage]\nroles:\n  - role: lead\n    profile: reviewer\n    idle-compact: 60k\n    smart-compact: 70k\n    owns: [HomeStage]\n---\nHome crew.\n",
    )
    .unwrap();
    std::fs::write(
        project.path().join(".rimz/agents/reviewer.md"),
        "---\ndescription: Repo reviewer\nharness: claude\n---\nRepo reviewer.\n",
    )
    .unwrap();
    std::fs::write(
        project.path().join(".rimz/teams/crew.md"),
        "---\ndescription: Repo crew\nleader: lead\nkeep-warm: 5h\nstages: [RepoStage]\nroles:\n  - role: lead\n    profile: reviewer\n    idle-compact: 120k\n    smart-compact: 140k\n    owns: [RepoStage]\n---\nRepo crew.\n",
    )
    .unwrap();
    crate::trust::grant_with_roots(project.path(), home.path()).unwrap();
    let machine =
        MachineConfig::parse_text(&home.path().join("config.toml"), "", home.path()).unwrap();
    assert!(
        machine.notices.definition_errors.is_empty(),
        "{:?}",
        machine.notices.definition_errors
    );
    let effective =
        crate::config::effective::load_with_roots(&machine, project.path(), home.path()).unwrap();
    assert!(
        effective.project_definition_errors().is_empty(),
        "{:?}",
        effective.project_definition_errors()
    );
    let policy = SeatPolicy::from_launch(effective);
    let harness = HarnessConfig::default();

    let mut home_seat = idle();
    home_seat.kind = AgentKind::new_unchecked("claude");
    home_seat.profile = Some("crew.lead".into());
    home_seat.team = Some("crew".into());
    home_seat.role = Some("lead".into());

    let mut repo_seat = home_seat.clone();
    repo_seat.profile = Some("~crew.lead".into());

    assert_eq!(
        policy.horizon(&home_seat, &[], &harness),
        Some(Duration::from_secs(2 * 3600))
    );
    assert_eq!(
        policy.idle_compact_floor(&home_seat, &[], &harness),
        Some(60_000)
    );
    assert_eq!(
        policy.smart_compact(&home_seat, &[], &harness),
        Some(AutoCompact::Tokens(70_000))
    );
    let home_cfg = policy.configured_values(&home_seat, &[], &harness);
    assert_eq!(
        home_cfg.keep_warm.map(|(max, _)| max.as_secs()),
        Some(2 * 3600)
    );
    assert_eq!(home_cfg.idle_compact, Some(60_000));
    assert_eq!(home_cfg.smart_compact, Some(AutoCompact::Tokens(70_000)));

    assert_eq!(
        policy.horizon(&repo_seat, &[], &harness),
        Some(Duration::from_secs(5 * 3600))
    );
    assert_eq!(
        policy.idle_compact_floor(&repo_seat, &[], &harness),
        Some(120_000)
    );
    assert_eq!(
        policy.smart_compact(&repo_seat, &[], &harness),
        Some(AutoCompact::Tokens(140_000))
    );
    let repo_cfg = policy.configured_values(&repo_seat, &[], &harness);
    assert_eq!(
        repo_cfg.keep_warm.map(|(max, _)| max.as_secs()),
        Some(5 * 3600)
    );
    assert_eq!(repo_cfg.idle_compact, Some(120_000));
    assert_eq!(repo_cfg.smart_compact, Some(AutoCompact::Tokens(140_000)));

    let mut non_role = idle();
    non_role.kind = AgentKind::new_unchecked("claude");
    non_role.team = Some("crew".into());
    non_role.role = None;
    non_role.profile = None;
    assert_eq!(
        policy.horizon(&non_role, std::slice::from_ref(&home_seat), &harness),
        Some(Duration::from_secs(2 * 3600))
    );
    assert_eq!(
        policy.horizon(&non_role, std::slice::from_ref(&repo_seat), &harness),
        Some(Duration::from_secs(5 * 3600))
    );
}

#[test]
fn machine_only_seat_policy_keeps_repo_seat_isolated_from_home_team() {
    let mut machine = MachineConfig::default();
    machine.agents.teams.0.insert(
        "crew".into(),
        toml::from_str("keep-warm = '2h'\nroles = [{role = 'lead', profile = 'claude'}]").unwrap(),
    );
    let policy = SeatPolicy::load(&machine, None);
    let harness = HarnessConfig::default();

    let mut home_seat = idle();
    home_seat.team = Some("crew".into());
    home_seat.role = Some("lead".into());
    home_seat.profile = Some("crew.lead".into());
    assert_eq!(
        policy.horizon(&home_seat, &[], &harness),
        Some(Duration::from_secs(2 * 3600))
    );

    let mut repo_seat = home_seat;
    repo_seat.profile = Some("~crew.lead".into());
    assert_eq!(policy.horizon(&repo_seat, &[], &harness), None);
}

fn write_memo_def(root: &Path, rel: &str, body: &str) {
    let path = root.join(rel);
    std::fs::create_dir_all(path.parent().unwrap()).unwrap();
    std::fs::write(path, body).unwrap();
}

fn memo_test_fixture() -> (
    tempfile::TempDir,
    PathBuf,
    PathBuf,
    Arc<MachineConfig>,
    AgentState,
    AgentState,
) {
    let dir = tempfile::tempdir().unwrap();
    let home = dir.path().join("home");
    let project = dir.path().join("project");
    let reviewer = "---\ndescription: Reviewer\nharness: claude\n---\nReviewer.\n";
    write_memo_def(&home, "agents/reviewer.md", reviewer);
    write_memo_def(
        &home,
        "teams/crew.md",
        "---\ndescription: Home crew\nleader: lead\nkeep-warm: 2h\nstages: [Plan]\nroles:\n  - role: lead\n    profile: reviewer\n    owns: [Plan]\n---\nHome crew.\n",
    );
    write_memo_def(&project, ".rimz/agents/reviewer.md", reviewer);
    write_memo_def(
        &project,
        ".rimz/teams/crew.md",
        "---\ndescription: Repo crew\nleader: lead\nkeep-warm: 5h\nstages: [Plan]\nroles:\n  - role: lead\n    profile: reviewer\n    owns: [Plan]\n---\nRepo crew.\n",
    );
    let machine =
        Arc::new(MachineConfig::parse_text(&home.join("config.toml"), "", &home).unwrap());
    let mut home_seat = idle();
    home_seat.kind = AgentKind::new_unchecked("claude");
    home_seat.team = Some("crew".into());
    home_seat.role = Some("lead".into());
    home_seat.profile = Some("crew.lead".into());
    let mut repo_seat = home_seat.clone();
    repo_seat.profile = Some("~crew.lead".into());
    (dir, home, project, machine, home_seat, repo_seat)
}

#[test]
fn seat_policy_memo_machine_only_miss_never_caches_concurrent_grant() {
    let (_dir, home, project, machine, home_seat, repo_seat) = memo_test_fixture();
    let harness = HarnessConfig::default();
    let reviewer_id = crate::trust::ItemId::new(crate::trust::ItemKind::Agent, "reviewer");
    let crew_id = crate::trust::ItemId::new(crate::trust::ItemKind::Team, "crew");

    let empty_project = _dir.path().join("empty-project");
    std::fs::create_dir_all(&empty_project).unwrap();
    let mut empty_memo = SeatPolicyMemo::default();
    let empty_first =
        empty_memo.load_with_roots(&machine, Some(&empty_project), Some(home.clone()), || {
            write_memo_def(
                &empty_project,
                ".rimz/agents/reviewer.md",
                "---\ndescription: Reviewer\nharness: claude\n---\nReviewer.\n",
            );
            write_memo_def(
                &empty_project,
                ".rimz/teams/crew.md",
                "---\ndescription: Repo crew\nleader: lead\nkeep-warm: 5h\nstages: [Plan]\nroles:\n  - role: lead\n    profile: reviewer\n    owns: [Plan]\n---\nRepo crew.\n",
            );
            crate::trust::grant_item_with_roots(&empty_project, &home, &reviewer_id).unwrap();
            crate::trust::grant_item_with_roots(&empty_project, &home, &crew_id).unwrap();
        });
    assert_eq!(
        empty_first.horizon(&home_seat, &[], &harness),
        Some(Duration::from_secs(2 * 3600))
    );
    assert_eq!(empty_first.horizon(&repo_seat, &[], &harness), None);
    let empty_next =
        empty_memo.load_with_roots(&machine, Some(&empty_project), Some(home.clone()), || {});
    assert_eq!(
        empty_next.horizon(&repo_seat, &[], &harness),
        Some(Duration::from_secs(5 * 3600))
    );

    let mut memo = SeatPolicyMemo::default();
    let first = memo.load_with_roots(&machine, Some(&project), Some(home.clone()), || {
        crate::trust::grant_item_with_roots(&project, &home, &reviewer_id).unwrap();
        crate::trust::grant_item_with_roots(&project, &home, &crew_id).unwrap();
    });
    assert_eq!(
        first.horizon(&home_seat, &[], &harness),
        Some(Duration::from_secs(2 * 3600))
    );
    assert_eq!(
        first.horizon(&repo_seat, &[], &harness),
        Some(Duration::from_secs(5 * 3600))
    );
    assert!(memo.cached.is_none());

    write_memo_def(
        &project,
        ".rimz/teams/crew.md",
        "---\ndescription: Repo crew edited\nleader: lead\nkeep-warm: 4h\nstages: [Plan]\nroles:\n  - role: lead\n    profile: reviewer\n    owns: [Plan]\n---\nRepo crew edited.\n",
    );
    let after_stale = memo.load_with_roots(&machine, Some(&project), Some(home.clone()), || {});
    assert_eq!(
        after_stale.horizon(&home_seat, &[], &harness),
        Some(Duration::from_secs(2 * 3600))
    );
    assert_eq!(after_stale.horizon(&repo_seat, &[], &harness), None);

    crate::trust::grant_item_with_roots(&project, &home, &crew_id).unwrap();
    let trusted = memo.load_with_roots(&machine, Some(&project), Some(home.clone()), || {});
    assert_eq!(
        trusted.horizon(&repo_seat, &[], &harness),
        Some(Duration::from_secs(4 * 3600))
    );

    crate::trust::revoke_item_for_test(&project, &home, &crew_id).unwrap();
    let revoked = memo.load_with_roots(&machine, Some(&project), Some(home), || {});
    assert_eq!(
        revoked.horizon(&home_seat, &[], &harness),
        Some(Duration::from_secs(2 * 3600))
    );
    assert_eq!(revoked.horizon(&repo_seat, &[], &harness), None);
}

#[test]
fn seat_policy_memo_trusted_miss_does_not_cache_when_surface_changes_before_post_probe() {
    let (_dir, home, project, machine, home_seat, repo_seat) = memo_test_fixture();
    let reviewer_id = crate::trust::ItemId::new(crate::trust::ItemKind::Agent, "reviewer");
    let crew_id = crate::trust::ItemId::new(crate::trust::ItemKind::Team, "crew");
    crate::trust::grant_item_with_roots(&project, &home, &reviewer_id).unwrap();
    crate::trust::grant_item_with_roots(&project, &home, &crew_id).unwrap();
    let harness = HarnessConfig::default();
    let mut memo = SeatPolicyMemo::default();
    let counters = crate::testkit::host_pass::thread_counters();

    let before = counters.get(crate::testkit::host_pass::Counter::SeatPolicyLoad);
    let first = memo.load_with_roots(
        &machine,
        Some(&project),
        Some(home.clone()),
        || {
            write_memo_def(
                &project,
                ".rimz/teams/crew.md",
                "---\ndescription: Repo crew stale\nleader: lead\nkeep-warm: 3h\nstages: [Plan]\nroles:\n  - role: lead\n    profile: reviewer\n    owns: [Plan]\n---\nRepo crew stale.\n",
            );
        },
    );
    assert_eq!(
        counters.get(crate::testkit::host_pass::Counter::SeatPolicyLoad) - before,
        1
    );
    assert_eq!(first.horizon(&repo_seat, &[], &harness), None);
    assert!(memo.cached.is_none());

    let before_second = counters.get(crate::testkit::host_pass::Counter::SeatPolicyLoad);
    let second = memo.load_with_roots(&machine, Some(&project), Some(home.clone()), || {});
    assert_eq!(
        counters.get(crate::testkit::host_pass::Counter::SeatPolicyLoad) - before_second,
        1
    );
    assert_eq!(
        second.horizon(&home_seat, &[], &harness),
        Some(Duration::from_secs(2 * 3600))
    );
    assert_eq!(second.horizon(&repo_seat, &[], &harness), None);
    assert!(memo.cached.is_some());

    let before_hit = counters.get(crate::testkit::host_pass::Counter::SeatPolicyLoad);
    let _ = memo.load_with_roots(&machine, Some(&project), Some(home), || {});
    assert_eq!(
        counters.get(crate::testkit::host_pass::Counter::SeatPolicyLoad) - before_hit,
        0
    );
}

#[test]
fn seat_policy_memo_does_not_cache_when_probe_fails() {
    let (_dir, home, project, machine, home_seat, repo_seat) = memo_test_fixture();
    let reviewer_id = crate::trust::ItemId::new(crate::trust::ItemKind::Agent, "reviewer");
    let crew_id = crate::trust::ItemId::new(crate::trust::ItemKind::Team, "crew");
    crate::trust::grant_item_with_roots(&project, &home, &reviewer_id).unwrap();
    let granted = crate::trust::grant_item_with_roots(&project, &home, &crew_id).unwrap();
    let team_record = std::fs::read_dir(&granted.record_dir)
        .unwrap()
        .map(|entry| entry.unwrap().path())
        .find(|path| {
            path.file_name()
                .and_then(|name| name.to_str())
                .is_some_and(|name| name.starts_with("team-") && name.ends_with(".toml"))
        })
        .unwrap();
    std::fs::remove_file(&team_record).unwrap();
    std::fs::create_dir(&team_record).unwrap();
    let harness = HarnessConfig::default();
    let mut memo = SeatPolicyMemo::default();
    let counters = crate::testkit::host_pass::thread_counters();

    for _ in 0..2 {
        let before = counters.get(crate::testkit::host_pass::Counter::SeatPolicyLoad);
        let policy = memo.load_with_roots(&machine, Some(&project), Some(home.clone()), || {});
        assert_eq!(
            counters.get(crate::testkit::host_pass::Counter::SeatPolicyLoad) - before,
            1
        );
        assert_eq!(
            policy.horizon(&home_seat, &[], &harness),
            Some(Duration::from_secs(2 * 3600))
        );
        assert_eq!(policy.horizon(&repo_seat, &[], &harness), None);
        assert!(memo.cached.is_none());
    }

    std::fs::remove_dir(&team_record).unwrap();
    crate::trust::grant_item_with_roots(&project, &home, &crew_id).unwrap();
    let before = counters.get(crate::testkit::host_pass::Counter::SeatPolicyLoad);
    let recovered = memo.load_with_roots(&machine, Some(&project), Some(home.clone()), || {});
    assert_eq!(
        counters.get(crate::testkit::host_pass::Counter::SeatPolicyLoad) - before,
        1
    );
    assert_eq!(
        recovered.horizon(&repo_seat, &[], &harness),
        Some(Duration::from_secs(5 * 3600))
    );

    let before_hit = counters.get(crate::testkit::host_pass::Counter::SeatPolicyLoad);
    let _ = memo.load_with_roots(&machine, Some(&project), Some(home), || {});
    assert_eq!(
        counters.get(crate::testkit::host_pass::Counter::SeatPolicyLoad) - before_hit,
        0
    );
}

#[test]
fn seat_policy_memo_reloads_on_workflow_file_edit_grant_and_revoke() {
    let (_dir, home, project, machine, _home_seat, _repo_seat) = memo_test_fixture();
    write_memo_def(
        &project,
        ".rimz/workflows/ship/workflow.js",
        "export default {};\n",
    );
    write_memo_def(
        &project,
        ".rimz/workflows/ship/agents/scout.md",
        "---\ndescription: Scout\nharness: claude\nkeep-warm: 5h\n---\nScout.\n",
    );
    let workflow_id = crate::trust::ItemId::new(crate::trust::ItemKind::Workflow, "ship");
    let harness = HarnessConfig::default();
    let mut scout = idle();
    scout.kind = AgentKind::new_unchecked("claude");
    scout.profile = Some("ship~scout".into());
    let mut memo = SeatPolicyMemo::default();
    let counters = crate::testkit::host_pass::thread_counters();

    let before = counters.get(crate::testkit::host_pass::Counter::SeatPolicyLoad);
    let held = memo.load_with_roots(&machine, Some(&project), Some(home.clone()), || {});
    assert_eq!(
        counters.get(crate::testkit::host_pass::Counter::SeatPolicyLoad) - before,
        1
    );
    assert_eq!(held.horizon(&scout, &[], &harness), None);

    let before_hit = counters.get(crate::testkit::host_pass::Counter::SeatPolicyLoad);
    let _ = memo.load_with_roots(&machine, Some(&project), Some(home.clone()), || {});
    assert_eq!(
        counters.get(crate::testkit::host_pass::Counter::SeatPolicyLoad) - before_hit,
        0
    );

    crate::trust::grant_item_with_roots(&project, &home, &workflow_id).unwrap();
    let before_grant = counters.get(crate::testkit::host_pass::Counter::SeatPolicyLoad);
    let granted = memo.load_with_roots(&machine, Some(&project), Some(home.clone()), || {});
    assert_eq!(
        counters.get(crate::testkit::host_pass::Counter::SeatPolicyLoad) - before_grant,
        1
    );
    assert_eq!(
        granted.horizon(&scout, &[], &harness),
        Some(Duration::from_secs(5 * 3600))
    );

    let before_warm = counters.get(crate::testkit::host_pass::Counter::SeatPolicyLoad);
    let _ = memo.load_with_roots(&machine, Some(&project), Some(home.clone()), || {});
    assert_eq!(
        counters.get(crate::testkit::host_pass::Counter::SeatPolicyLoad) - before_warm,
        0
    );

    write_memo_def(
        &project,
        ".rimz/workflows/ship/agents/scout.md",
        "---\ndescription: Scout edited\nharness: claude\nkeep-warm: 3h\n---\nScout edited.\n",
    );
    let before_edit = counters.get(crate::testkit::host_pass::Counter::SeatPolicyLoad);
    let edited = memo.load_with_roots(&machine, Some(&project), Some(home.clone()), || {});
    assert_eq!(
        counters.get(crate::testkit::host_pass::Counter::SeatPolicyLoad) - before_edit,
        1
    );
    assert_eq!(edited.horizon(&scout, &[], &harness), None);

    crate::trust::grant_item_with_roots(&project, &home, &workflow_id).unwrap();
    let before_regrant = counters.get(crate::testkit::host_pass::Counter::SeatPolicyLoad);
    let regranted = memo.load_with_roots(&machine, Some(&project), Some(home.clone()), || {});
    assert_eq!(
        counters.get(crate::testkit::host_pass::Counter::SeatPolicyLoad) - before_regrant,
        1
    );
    assert_eq!(
        regranted.horizon(&scout, &[], &harness),
        Some(Duration::from_secs(3 * 3600))
    );

    crate::trust::revoke_item_for_test(&project, &home, &workflow_id).unwrap();
    let before_revoke = counters.get(crate::testkit::host_pass::Counter::SeatPolicyLoad);
    let revoked = memo.load_with_roots(&machine, Some(&project), Some(home), || {});
    assert_eq!(
        counters.get(crate::testkit::host_pass::Counter::SeatPolicyLoad) - before_revoke,
        1
    );
    assert_eq!(revoked.horizon(&scout, &[], &harness), None);
}

#[test]
fn newer_recorded_request_suppresses_keep_warm_and_sleeping_pings() {
    let config = HarnessConfig::default();
    let horizon = Some(Duration::from_secs(7200));
    let now = ts(3560);
    for status in [AgentStatus::Idle, AgentStatus::Success] {
        let mut agent = sleeping();
        agent.status = status;
        agent.last_activity = ts(10);
        agent.context = Some(crate::agents::AgentContext {
            recorded_request_at: Some(ts(20)),
            ..Default::default()
        });
        assert!(
            !should_keepalive(&agent, &config, None, now),
            "{status:?} sleeping with newer recorded request"
        );
        agent.pending_waits.clear();
        let holding = holds(&agent, horizon, &config, now);
        assert_eq!(holding, None, "{status:?} hold with newer recorded request");
        assert!(
            !should_keepalive(&agent, &config, holding, now),
            "{status:?} keep-warm with newer recorded request"
        );
        agent.context = None;
        let holding = holds(&agent, horizon, &config, now);
        assert_eq!(holding, horizon, "{status:?} hold without recorded request");
        assert!(
            should_keepalive(&agent, &config, holding, now),
            "{status:?} keep-warm without recorded request"
        );
        agent.pending_waits = sleeping().pending_waits;
        assert!(
            should_keepalive(&agent, &config, None, now),
            "{status:?} sleeping without recorded request"
        );
    }
}
