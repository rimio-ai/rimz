use std::time::{Duration, SystemTime};

use jiff::Timestamp;

use super::*;
use crate::config::{KeepWarm, Profile};

fn agent(kind: &str, id: &str, profile: Option<&str>, ended: Option<i64>) -> AgentState {
    let mut agent = AgentState::stub(kind, id, crate::agents::AgentStatus::Idle);
    agent.profile = profile.map(str::to_owned);
    if let Some(secs) = ended {
        let ended = Timestamp::from_second(secs).unwrap();
        agent.turn_started_at = Some(ended);
        agent.turn_ended_at = Some(ended);
    }
    agent
}

fn policy() -> SeatPolicy {
    let mut profile: Profile = toml::from_str("agent = \"claude\"").unwrap();
    profile.keep_warm = Some(KeepWarm::For(Duration::from_secs(7200)).into());
    let mut policy = SeatPolicy::default();
    policy.profiles_mut().0.insert("warm".into(), profile);
    policy
}

#[test]
fn sign_in_stamp_drives_cache_clocks_from_the_account_record() {
    // A live session's account reaches sign-in only through the record merge,
    // so the display reads the record even when the live context disagrees.
    use crate::agents::context::SignIn::{ApiKey, Subscription};
    let dir = tempfile::tempdir().unwrap();
    let runtime = RuntimePaths::under(
        crate::WorkspaceId::from_project_root(dir.path()),
        dir.path(),
    )
    .unwrap();
    let actual: Vec<_> = [
        (Some(true), None),
        (Some(false), None),
        (None, None),
        (Some(false), Some(true)),
    ]
    .into_iter()
    .map(|(cached, live)| {
        let mut agent = agent("codex", "codex", None, Some(10));
        agent.context = live.map(|metered| crate::agents::AgentContext {
            account: Some(crate::agents::AgentAccount {
                metered: Some(metered),
                ..Default::default()
            }),
            ..Default::default()
        });
        let key = agent.login_key();
        let logins =
            crate::agents::RoomLoginSet::native().with_agents(std::slice::from_ref(&agent));
        let config = crate::config::MachineConfig::default();
        let mut snapshot = crate::sidebar::enrich::fold_machine_config_with(
            snapshot(&runtime, vec![agent]),
            &config,
            BTreeMap::from([(
                key,
                crate::agents::AgentAccount {
                    metered: cached,
                    ..Default::default()
                },
            )]),
            &BTreeMap::new(),
            crate::sidebar::enrich::RemoteControlServerHealth::default(),
            &config.remote_control,
            &logins,
            crate::sidebar::enrich::PanelScope::Current,
        );
        project_cache_clocks(
            &mut snapshot,
            &KeepWarmCache::default(),
            &config.harness,
            &runtime,
        );
        (
            snapshot.agents[0].sign_in,
            snapshot
                .rows()
                .find_map(|row| row.as_agent()?.cache)
                .unwrap()
                .ceiling_secs,
        )
    })
    .collect();
    assert_eq!(
        actual,
        [
            (Some(Subscription), 43200),
            (Some(ApiKey), 1800),
            (None, 1800),
            (Some(ApiKey), 1800)
        ]
    );
}

#[test]
fn rewarm_uses_the_hour_tier_only_for_an_observed_hour_write() {
    use crate::agents::context::{CacheWriteRetention, SignIn};
    let dir = tempfile::tempdir().unwrap();
    let runtime = RuntimePaths::under(
        crate::WorkspaceId::from_project_root(dir.path()),
        dir.path(),
    )
    .unwrap();
    runtime.ensure_dirs().unwrap();
    crate::agents::PriceBook::write_fixture_cache(&runtime.shared_pricing_table_path());
    let actual: Vec<_> = [
        ("claude", Some(CacheWriteRetention::OneHour), ""),
        ("claude", None, ""),
        ("codex", None, ""),
        ("amp", None, ""),
        ("amp", None, "[prompt_cache_ttl]\nfallback = '1h'"),
        ("amp", None, "[prompt_cache_ttl]\nfallback = 'infinite'"),
    ]
    .into_iter()
    .map(|(kind, observed, harness)| {
        let mut agent = agent(kind, kind, None, Some(10));
        agent.sign_in = Some(SignIn::Subscription);
        let context = crate::agents::AgentContext {
            last_cache_write: observed,
            model_id: Some("claude-sonnet-4-6".into()),
            tokens: Some(crate::agents::AgentTokenUsage::from_tokens(100_000)),
            ..Default::default()
        };
        agent.context = Some(context.clone());
        let mut snapshot = snapshot(&runtime, vec![agent]);
        snapshot
            .rows_mut()
            .next()
            .unwrap()
            .as_agent_mut()
            .unwrap()
            .context = Some(context);
        project_cache_clocks(
            &mut snapshot,
            &KeepWarmCache::default(),
            &toml::from_str(harness).unwrap(),
            &runtime,
        );
        snapshot
            .rows()
            .find_map(|row| row.as_agent()?.cache)
            .and_then(|clock| clock.rewarm_cost_usd)
    })
    .collect();
    assert_eq!(
        actual,
        [
            Some(0.6),
            Some(0.375),
            Some(0.375),
            Some(0.375),
            Some(0.375),
            Some(0.375),
        ]
    );
}

#[test]
fn no_lifetime_agent_gets_assumed_hour_clock_without_automation_lifetimes() {
    let dir = tempfile::tempdir().unwrap();
    let runtime = RuntimePaths::under(
        crate::WorkspaceId::from_project_root(dir.path()),
        dir.path(),
    )
    .unwrap();
    runtime.ensure_dirs().unwrap();
    crate::agents::PriceBook::write_fixture_cache(&runtime.shared_pricing_table_path());
    let ended = Timestamp::from_second(10).unwrap();
    let mut amp = agent("amp", "amp-1", None, Some(10));
    let mut claude = agent("claude", "claude-1", None, Some(10));
    let context = crate::agents::AgentContext {
        model_id: Some("claude-sonnet-4-6".into()),
        tokens: Some(crate::agents::AgentTokenUsage::from_tokens(100_000)),
        ..Default::default()
    };
    amp.context = Some(context.clone());
    claude.context = Some(context.clone());
    let harness = HarnessConfig::default();
    // The assumed one-hour ceiling is display-only: automation lifetimes stay None.
    assert_eq!(harness.prompt_cache_lifetime(&amp), None);
    assert_eq!(harness.ping_lifetime(&amp), None);

    let mut snapshot = snapshot(&runtime, vec![amp, claude]);
    for row in snapshot.rows_mut() {
        row.as_agent_mut().unwrap().context = Some(context.clone());
    }
    let cache = KeepWarmCache {
        version: KEEP_WARM_CACHE_VERSION,
        horizons: BTreeMap::from([("amp:amp-1".to_owned(), 7200)]),
    };
    project_cache_clocks(&mut snapshot, &cache, &harness, &runtime);
    let clock = |id: &str| {
        snapshot
            .rows()
            .find(|row| row.id == id)
            .unwrap()
            .as_agent()
            .unwrap()
            .cache
            .unwrap()
    };
    let amp_clock = clock("amp-1");
    assert_eq!(
        amp_clock,
        CacheClock {
            ceiling_secs: 3600,
            last_request_at: Some(ended),
            warm_until: None,
            rewarm_cost_usd: Some(0.375),
            recorded: false,
            assumed: true,
        }
    );
    let claude_clock = clock("claude-1");
    assert!(!claude_clock.assumed, "a resolved lifetime is not assumed");
    let encoded = serde_json::to_value(amp_clock).unwrap();
    assert_eq!(encoded["assumed"], true);
    assert_eq!(
        serde_json::from_value::<CacheClock>(encoded).unwrap(),
        amp_clock
    );
    let non_assumed = serde_json::to_value(claude_clock).unwrap();
    assert!(
        non_assumed.get("assumed").is_none(),
        "false assumed flag is skipped on serialization"
    );
    assert!(
        !serde_json::from_value::<CacheClock>(serde_json::json!({"ceiling_secs": 3600}))
            .unwrap()
            .assumed,
        "omitted assumed field decodes false"
    );
}

#[test]
fn cache_clock_estimates_rewarm_from_the_api_model_and_context_tokens() {
    let dir = tempfile::tempdir().unwrap();
    let runtime = RuntimePaths::under(
        crate::WorkspaceId::from_project_root(dir.path()),
        dir.path(),
    )
    .unwrap();
    runtime.ensure_dirs().unwrap();
    crate::agents::PriceBook::write_fixture_cache(&runtime.shared_pricing_table_path());
    assert!(runtime.shared_pricing_table_path().is_file());
    let mut snapshot = snapshot(
        &runtime,
        vec![
            agent("claude", "priced", None, Some(10)),
            agent("codex", "codex", None, Some(10)),
            agent("claude", "unpriced", None, Some(10)),
            agent("claude", "empty", None, Some(10)),
        ],
    );
    for row in snapshot.rows_mut() {
        let id = row.id.clone();
        let card = row.as_agent_mut().unwrap();
        card.model = Some("friendly display name, not a pricing id".into());
        let mut context =
            crate::agents::AgentContext::new("fixture", Timestamp::from_second(100).unwrap());
        context.model_id = Some(
            match id.as_str() {
                "codex" => "gpt-5",
                "unpriced" => "future-unpriced-model",
                _ => "claude-sonnet-4-6",
            }
            .into(),
        );
        if id != "empty" {
            context.tokens = Some(crate::agents::AgentTokenUsage::from_tokens(100_000));
        }
        card.context = Some(context);
    }
    project_cache_clocks(
        &mut snapshot,
        &KeepWarmCache::default(),
        &HarnessConfig::default(),
        &runtime,
    );
    for (id, expected) in [
        ("priced", Some(0.375)),
        ("codex", Some(0.125)),
        ("unpriced", None),
        ("empty", None),
    ] {
        let clock = snapshot
            .rows()
            .find(|row| row.id == id)
            .unwrap()
            .as_agent()
            .unwrap()
            .cache
            .unwrap();
        assert_eq!(
            serde_json::to_value(clock).unwrap()["rewarm_cost_usd"].as_f64(),
            expected,
            "{id}"
        );
    }
}

#[test]
fn observed_lifetime_keeps_a_card_clock_at_or_below_the_margin() {
    let dir = tempfile::tempdir().unwrap();
    let runtime = RuntimePaths::under(
        crate::WorkspaceId::from_project_root(dir.path()),
        dir.path(),
    )
    .unwrap();
    let actual: Vec<_> = ["5m", "6m"]
        .map(|margin| {
            let mut agent = agent("claude", "short", None, Some(10));
            agent.context = Some(crate::agents::AgentContext {
                last_cache_write: Some(crate::agents::context::CacheWriteRetention::FiveMinutes),
                ..Default::default()
            });
            let mut snapshot = snapshot(&runtime, vec![agent]);
            project_cache_clocks(
                &mut snapshot,
                &KeepWarmCache::default(),
                &toml::from_str(&format!("prompt_cache_margin = '{margin}'")).unwrap(),
                &runtime,
            );
            snapshot
                .rows()
                .find_map(|row| row.as_agent()?.cache)
                .map(|clock| clock.ceiling_secs)
        })
        .into_iter()
        .collect();
    assert_eq!(actual, [Some(300), Some(300)]);
}

fn snapshot(runtime: &RuntimePaths, agents: Vec<AgentState>) -> SidebarSnapshot {
    let now = Timestamp::from_second(100).unwrap();
    let root = std::path::Path::new("/repo/main");
    let rows = agents
        .iter()
        .map(|agent| {
            let mut row = crate::sidebar::test_support::activity_row(
                true,
                Some(crate::agents::AgentStatus::Idle),
                now,
                root,
            );
            row.id = agent.agent_id.to_string();
            row.name = agent.kind.to_string();
            row
        })
        .collect();
    let mut snapshot =
        SidebarSnapshot::build_with_agents(runtime.workspace_id.clone(), agents, now);
    snapshot.worktree_groups =
        vec![crate::sidebar::test_support::worktree_group(root, rows)].into();
    snapshot
}

#[test]
fn publish_writes_admitted_horizons_once_and_gates_versions() {
    let dir = tempfile::tempdir().unwrap();
    let workspace = crate::WorkspaceId::from_project_root(dir.path());
    let runtime = RuntimePaths::under(workspace, dir.path()).unwrap();
    runtime.ensure_dirs().unwrap();
    let harness = HarnessConfig::default();
    let snapshot = snapshot(
        &runtime,
        vec![
            agent("claude", "warm-1", Some("warm"), Some(10)),
            agent("claude", "plain-1", None, Some(10)),
        ],
    );
    publish(&snapshot, &runtime, &harness, &policy());
    let path = runtime.keep_warm_path();
    let cache = read_keep_warm_cache(&path);
    assert_eq!(
        cache.horizons,
        BTreeMap::from([("claude:warm-1".to_owned(), 7200)])
    );

    let old = SystemTime::UNIX_EPOCH + Duration::from_secs(1);
    std::fs::File::options()
        .write(true)
        .open(&path)
        .unwrap()
        .set_modified(old)
        .unwrap();
    publish(&snapshot, &runtime, &harness, &policy());
    assert_eq!(
        std::fs::metadata(&path).unwrap().modified().unwrap(),
        old,
        "an unchanged publication leaves the consumer stamp alone"
    );

    let stale = KeepWarmCache {
        version: KEEP_WARM_CACHE_VERSION + 1,
        ..cache.as_ref().clone()
    };
    crate::disk::atomic::write_temp_then_rename_cache(&path, &stale).unwrap();
    assert_eq!(*read_keep_warm_cache(&path), KeepWarmCache::default());
    publish(&snapshot, &runtime, &harness, &SeatPolicy::default());
    assert!(
        read_keep_warm_cache(&path).horizons.is_empty(),
        "a horizon that leaves the definitions stops being published"
    );
}

#[test]
fn cache_clock_reads_the_provider_ttl_and_the_published_hold() {
    let dir = tempfile::tempdir().unwrap();
    let workspace = crate::WorkspaceId::from_project_root(dir.path());
    let runtime = RuntimePaths::under(workspace, dir.path()).unwrap();
    let mut snapshot = snapshot(
        &runtime,
        vec![
            agent("claude", "held-1", Some("warm"), Some(10)),
            agent("claude", "unended-1", Some("warm"), None),
            agent("codex", "plain-1", None, Some(10)),
            agent("amp", "unknown-1", None, Some(10)),
        ],
    );
    let cache = KeepWarmCache {
        version: KEEP_WARM_CACHE_VERSION,
        horizons: BTreeMap::from([
            ("claude:held-1".to_owned(), 7200),
            ("claude:unended-1".to_owned(), 7200),
        ]),
    };
    project_cache_clocks(&mut snapshot, &cache, &HarnessConfig::default(), &runtime);
    let clock = |id: &str| {
        snapshot
            .rows()
            .find(|row| row.id == id)
            .and_then(|row| row.as_agent())
            .unwrap_or_else(|| panic!("{id} has a card"))
            .cache
    };
    let ended = Timestamp::from_second(10).unwrap();
    assert_eq!(
        clock("held-1"),
        Some(CacheClock {
            ceiling_secs: 3600,
            last_request_at: Some(ended),
            warm_until: Some(Timestamp::from_second(7210).unwrap()),
            rewarm_cost_usd: None,
            recorded: false,
            assumed: false,
        })
    );
    assert_eq!(
        clock("unended-1"),
        Some(CacheClock {
            ceiling_secs: 3600,
            last_request_at: None,
            warm_until: None,
            rewarm_cost_usd: None,
            recorded: false,
            assumed: false,
        }),
        "no real turn has ended, so there is nothing to hold yet"
    );
    assert_eq!(
        clock("plain-1"),
        Some(CacheClock {
            ceiling_secs: 1800,
            last_request_at: Some(ended),
            warm_until: None,
            rewarm_cost_usd: None,
            recorded: false,
            assumed: false,
        })
    );
    let assumed_clock = Some(CacheClock {
        ceiling_secs: 3600,
        last_request_at: Some(ended),
        warm_until: None,
        rewarm_cost_usd: None,
        recorded: false,
        assumed: true,
    });
    assert_eq!(
        clock("unknown-1"),
        assumed_clock,
        "a kind without a provider default gets an assumed one-hour display clock when fallback is off"
    );
    project_cache_clocks(
        &mut snapshot,
        &cache,
        &toml::from_str("[prompt_cache_ttl]\nfallback = '1h'").unwrap(),
        &runtime,
    );
    let clock = |id: &str| {
        snapshot
            .rows()
            .find(|row| row.id == id)
            .and_then(|row| row.as_agent())
            .unwrap_or_else(|| panic!("{id} has a card"))
            .cache
    };
    assert_eq!(
        clock("unknown-1"),
        Some(CacheClock {
            ceiling_secs: 3600,
            last_request_at: Some(ended),
            warm_until: None,
            rewarm_cost_usd: None,
            recorded: false,
            assumed: false,
        }),
        "an explicit fallback supplies a non-assumed clock for a kind without a provider default"
    );
    project_cache_clocks(
        &mut snapshot,
        &cache,
        &toml::from_str("[prompt_cache_ttl]\nclaude = 'infinite'\nfallback = 'infinite'").unwrap(),
        &runtime,
    );
    let clock = |id: &str| {
        snapshot
            .rows()
            .find(|row| row.id == id)
            .and_then(|row| row.as_agent())
            .unwrap_or_else(|| panic!("{id} has a card"))
            .cache
    };
    assert_eq!(
        clock("held-1"),
        assumed_clock,
        "infinite resolves to no lifetime and stamps an assumed display clock without a hold"
    );
    assert_eq!(
        clock("unknown-1"),
        assumed_clock,
        "infinite fallback resolves to no lifetime and stamps an assumed display clock"
    );
}

#[test]
fn the_cache_clock_counts_from_the_last_ping_and_drops_a_hold_once_cold() {
    let dir = tempfile::tempdir().unwrap();
    let workspace = crate::WorkspaceId::from_project_root(dir.path());
    let runtime = RuntimePaths::under(workspace, dir.path()).unwrap();
    let mut pinged = agent("claude", "pinged-1", Some("warm"), Some(-7000));
    pinged.pinged_at = Some(Timestamp::from_second(-3400).unwrap());
    let mut recorded = agent("claude", "recorded-1", Some("warm"), Some(-3600));
    recorded.context = Some(crate::agents::AgentContext {
        recorded_request_at: Some(Timestamp::from_second(-3590).unwrap()),
        ..Default::default()
    });
    let mut snapshot = snapshot(
        &runtime,
        vec![
            pinged,
            agent("claude", "cold-1", Some("warm"), Some(-3600)),
            recorded,
        ],
    );
    let cache = KeepWarmCache {
        version: KEEP_WARM_CACHE_VERSION,
        horizons: BTreeMap::from([
            ("claude:pinged-1".to_owned(), 7200),
            ("claude:cold-1".to_owned(), 7200),
        ]),
    };
    project_cache_clocks(&mut snapshot, &cache, &HarnessConfig::default(), &runtime);
    let clock = |id: &str| {
        snapshot
            .rows()
            .find(|row| row.id == id)
            .and_then(|row| row.as_agent())
            .unwrap()
            .cache
            .unwrap()
    };
    let pinged = clock("pinged-1");
    assert_eq!(
        pinged.last_request_at,
        Some(Timestamp::from_second(-3400).unwrap())
    );
    assert_eq!(
        pinged.warm_until,
        Some(Timestamp::from_second(200).unwrap())
    );
    let cold = clock("cold-1");
    assert_eq!(cold.warm_until, None, "the window was missed at 0");
    assert_eq!(
        cold.last_request_at,
        Some(Timestamp::from_second(-3600).unwrap())
    );
    assert!(!pinged.recorded && !cold.recorded);
    let recorded = clock("recorded-1");
    assert_eq!(
        (recorded.last_request_at, recorded.recorded),
        (Some(Timestamp::from_second(-3590).unwrap()), true)
    );
}

#[test]
fn publication_and_the_card_follow_the_while_gate() {
    let dir = tempfile::tempdir().unwrap();
    let runtime = RuntimePaths::under(
        crate::WorkspaceId::from_project_root(dir.path()),
        dir.path(),
    )
    .unwrap();
    runtime.ensure_dirs().unwrap();
    let board = tempfile::tempdir().unwrap();
    let mut seat = agent("claude", "seat", None, Some(10));
    seat.team = Some("mill".into());
    seat.role = Some("lead".into());
    seat.worktree_path = Some(board.path().to_string_lossy().into_owned());
    let mut snapshot = snapshot(&runtime, vec![seat]);
    let mut policy = SeatPolicy::default();
    policy.teams_mut().0.insert("mill".into(), toml::from_str("keep-warm = {max = '6h', while = 'team.stage!=Done'}\nroles = [{role = 'lead', profile = 'claude'}]").unwrap());
    let harness = HarnessConfig::default();
    for (stage, expected) in [("Implement", true), ("Done", false), ("Review", true)] {
        std::fs::create_dir_all(board.path().join(".rimz/team")).unwrap();
        std::fs::write(
            board.path().join(".rimz/team/blackboard.md"),
            format!("Stage: {stage}\n"),
        )
        .unwrap();
        publish(&snapshot, &runtime, &harness, &policy);
        let cache = read_keep_warm_cache(&runtime.keep_warm_path());
        assert_eq!(
            cache.horizons.contains_key("claude:seat"),
            expected,
            "published {stage}"
        );
        project_cache_clocks(&mut snapshot, &cache, &harness, &runtime);
        let clock = snapshot
            .rows()
            .find(|row| row.id == "seat")
            .unwrap()
            .as_agent()
            .unwrap()
            .cache
            .unwrap();
        assert_eq!(clock.warm_until.is_some(), expected, "card {stage}");
    }
}

#[test]
fn a_published_horizon_holds_only_an_agent_the_pings_can_maintain() {
    let dir = tempfile::tempdir().unwrap();
    let workspace = crate::WorkspaceId::from_project_root(dir.path());
    let runtime = RuntimePaths::under(workspace, dir.path()).unwrap();
    let board = tempfile::tempdir().unwrap();
    std::fs::create_dir_all(board.path().join(".rimz/team")).unwrap();
    std::fs::write(
        board.path().join(".rimz/team/blackboard.md"),
        "Stage: Done\n",
    )
    .unwrap();
    let mut done = agent("claude", "done-1", Some("warm"), Some(10));
    done.team = Some("forge".into());
    done.role = Some("coder".into());
    done.worktree_path = Some(board.path().to_string_lossy().into_owned());
    let mut parked = agent("claude", "parked-1", Some("warm"), Some(10));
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
    let ids = ["done-1", "parked-1", "held-1"];
    let mut snapshot = snapshot(
        &runtime,
        vec![
            done,
            parked,
            agent("claude", "held-1", Some("warm"), Some(10)),
        ],
    );
    let cache = KeepWarmCache {
        version: KEEP_WARM_CACHE_VERSION,
        horizons: ids
            .into_iter()
            .map(|id| (format!("claude:{id}"), 7200))
            .collect(),
    };
    let mut clocks = |harness: &str| {
        project_cache_clocks(
            &mut snapshot,
            &cache,
            &toml::from_str(harness).unwrap(),
            &runtime,
        );
        ids.map(|id| {
            snapshot
                .rows()
                .find(|row| row.id == id)
                .and_then(|row| row.as_agent())
                .unwrap()
                .cache
        })
    };
    let unheld = |ceiling_secs| {
        Some(CacheClock {
            ceiling_secs,
            last_request_at: Some(Timestamp::from_second(10).unwrap()),
            warm_until: None,
            rewarm_cost_usd: None,
            recorded: false,
            assumed: false,
        })
    };
    let [done, parked, held] = clocks("");
    assert!(
        done.unwrap().warm_until.is_some(),
        "Done alone does not end a hold"
    );
    assert_eq!(parked, unheld(3600), "a budget-parked agent is not held");
    assert!(held.unwrap().warm_until.is_some());
    assert_eq!(clocks("cache_keepalive = false")[2], unheld(3600));
    assert_eq!(
        clocks("[prompt_cache_ttl]\nclaude = \"5m\"")[2],
        unheld(300),
        "a horizon published under an older floor stops holding"
    );
    assert_eq!(
        clocks("[prompt_cache_ttl]\nclaude = \"infinite\"")[2],
        Some(CacheClock {
            ceiling_secs: 3600,
            last_request_at: Some(Timestamp::from_second(10).unwrap()),
            warm_until: None,
            rewarm_cost_usd: None,
            recorded: false,
            assumed: true,
        }),
        "an infinite lifetime drops any hold and stamps an assumed display clock"
    );
}

#[test]
fn projected_cache_clock_without_request_or_context_stays_pending() {
    use crate::agents::{CardValue, ValueState};

    let dir = tempfile::tempdir().unwrap();
    let runtime = RuntimePaths::under(
        crate::WorkspaceId::from_project_root(dir.path()),
        dir.path(),
    )
    .unwrap();
    let mut snapshot = snapshot(&runtime, vec![agent("claude", "fresh-1", None, None)]);
    project_cache_clocks(
        &mut snapshot,
        &KeepWarmCache::default(),
        &HarnessConfig::default(),
        &runtime,
    );
    let row = snapshot.rows().next().expect("claude row");
    let clock = row.as_agent().unwrap().cache.expect("stamped cache clock");
    assert!(!clock.assumed);
    assert_eq!(clock.last_request_at, None);
    assert_eq!(
        row.value_state(CardValue::CacheGuidance, snapshot.now),
        ValueState::Pending
    );
}
