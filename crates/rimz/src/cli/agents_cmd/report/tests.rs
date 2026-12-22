use super::*;

fn agent(id: &str) -> AgentState {
    rimz::testkit::agent_state("codex", id, Timestamp::UNIX_EPOCH)
}

#[test]
fn model_fast_is_typed_and_keeps_the_label_glyph_free() {
    let mut state = agent("fast");
    state.model = Some("gpt-6.1-sol".into());
    state.effort = Some("xhigh".into());
    for fast in [true, false] {
        state.context = Some(rimz::agents::AgentContext {
            fast: Some(fast),
            ..Default::default()
        });
        let report = serde_json::to_value(model_report(&state)).unwrap();
        assert_eq!(report["fast"], fast);
        assert_eq!(report["label"], "GPT Sol 6.1@xhigh");
    }
}

fn card_row(card: AgentCard) -> SidebarRow {
    SidebarRow {
        checkout: None,
        id: "card".into(),
        name: "codex".into(),
        pane: None,
        worktree_path: None,
        worktree_branch: None,
        channel: None,
        lane: None,
        unread: false,
        inactive: false,
        archived: false,
        attention_score: 0,
        attention_at_ms: None,
        last_activity: Timestamp::UNIX_EPOCH,
        card: RowCard::Agent(std::sync::Arc::new(card)),
    }
}

#[test]
fn timeline_idle_origin_uses_the_card_without_repointing_liveness() {
    let now = Timestamp::from_second(2000).unwrap();
    let mut state = agent("cache");
    state.last_activity = Timestamp::from_second(1000).unwrap();
    state.last_seen = Timestamp::from_second(1999).unwrap();
    let row = card_row(AgentCard {
        own_last_activity: Some(state.last_activity),
        cache: Some(rimz::store::snapshot::CacheClock {
            ceiling_secs: 1800,
            last_request_at: Some(Timestamp::from_second(1880).unwrap()),
            warm_until: None,
            rewarm_cost_usd: None,
            recorded: false,
            assumed: false,
        }),
        ..Default::default()
    });
    let entry = build_entry(
        &Default::default(),
        &state,
        Some(&row),
        None,
        "@cache".into(),
        None,
        now,
        ReportOverrides::default(),
    );
    assert_eq!(
        entry.timeline.idle_since,
        Timestamp::from_second(1880).unwrap()
    );
    assert_eq!(entry.timeline.last_seen, state.last_seen);
    assert_eq!(entry.timeline.last_activity, state.last_activity);

    // A row at rest whose last request precedes its turn end: list AGE and `show`'s last
    // request count from the request, as the card's cache age does.
    let request = Timestamp::from_second(900).unwrap();
    let row = card_row(AgentCard {
        own_last_activity: Some(state.last_activity),
        cache: Some(rimz::store::snapshot::CacheClock {
            ceiling_secs: 1800,
            last_request_at: Some(request),
            warm_until: None,
            rewarm_cost_usd: None,
            recorded: true,
            assumed: false,
        }),
        ..Default::default()
    });
    let entry = build_entry(
        &Default::default(),
        &state,
        Some(&row),
        None,
        "@cache".into(),
        None,
        now,
        ReportOverrides::default(),
    );
    assert_eq!(
        (entry.timeline.idle_since, row.idle_since()),
        (request, request)
    );
}

#[test]
fn permission_ask_visibility_uses_the_list_snapshot_clock() {
    let since = Timestamp::from_second(1_000).unwrap();
    let mut state = agent("review");
    state.status = AgentStatus::Waiting;
    state.last_activity = since;
    state.mode = Some(rimz::agents::PermissionMode::Auto);
    state.waiting_since = Some(since);
    state.open_ask = Some(OpenAsk {
        extra_questions: 0,
        id: rimz::ids::AskId::new(),
        kind: rimz::agents::AskKind::Permission,
        detail: Some("approve this?".to_owned()),
        native_key: None,
        since,
        granted_mode: None,
        permission_tool: None,
        plan_excerpt: None,
    });
    let mut pane = rimz::pane::PaneRef::from_id(PaneId::from_parts(rimz::MuxName::Tmux, "%1"));
    pane.command = Some("codex".to_owned());
    state.pane = Some(pane.clone());
    for second in [1_059, 1_060] {
        let snapshot_now = Timestamp::from_second(second).unwrap();
        let snapshot = SidebarSnapshot::build_with_agents(
            rimz::WorkspaceId::from_project_root(std::path::Path::new("/repo")),
            vec![state.clone()],
            snapshot_now,
        )
        .with_live_panes(vec![pane.clone()], None);
        let agents = rimz::address::addressable_agents(&snapshot);
        let rows = agents
            .iter()
            .map(|agent| {
                rimz::address::selector::AgentRow::of(
                    agent,
                    &snapshot,
                    &Default::default(),
                    &crate::cli::CurrentChannel::Unscoped.address_context(),
                    Timestamp::from_second(1_061).unwrap(),
                )
            })
            .collect::<Vec<_>>();
        let rows = rows.iter().collect::<Vec<_>>();
        let report = build_list_report(
            &Default::default(),
            &snapshot,
            &rows,
            Timestamp::from_second(1_061).unwrap(),
            None,
            &[],
            &Default::default(),
            None,
        );
        assert_eq!(report.agents.len(), 1);
        let entry = &report.agents[0];
        assert_eq!(
            entry.status,
            if second == 1_059 {
                AgentStatus::Running
            } else {
                AgentStatus::Waiting
            }
        );
        assert_eq!(entry.ask.is_some(), second == 1_060, "at {second}");
    }
}

#[test]
fn model_report_carries_the_launch_tier_only_when_stamped() {
    let mut state = agent("model");
    assert!(
        serde_json::to_value(model_report(&state))
            .unwrap()
            .get("tier")
            .is_none()
    );
    let stamp = serde_json::json!({
        "tier": "senior", "model": "astra",
        "unbuildable": [{"model": "opus", "error": "enable the skill"}]
    });
    state.tier = Some(serde_json::from_value(stamp.clone()).unwrap());
    assert_eq!(
        serde_json::to_value(model_report(&state)).unwrap()["tier"],
        stamp
    );
}

#[test]
fn card_projection_description_matches_shared_rule() {
    let now = Timestamp::UNIX_EPOCH;
    let state = agent("description");
    let mut row = card_row(AgentCard::default());
    for (reason, expected) in [
        (Some("provider overloaded"), Some("provider overloaded")),
        (None, Some("ship the fix")),
    ] {
        let card = row.as_agent_mut().unwrap();
        card.turn_error_label = reason.map(str::to_owned);
        card.description = Some("ship the fix".into());
        let entry = build_entry(
            &Default::default(),
            &state,
            Some(&row),
            None,
            "@description".into(),
            None,
            now,
            ReportOverrides::default(),
        );
        assert_eq!(entry.description.as_deref(), expected);
    }
}

#[test]
fn a_rowless_description_gives_the_reason_its_status_rests_on() {
    let now = Timestamp::from_second(2_000).unwrap();
    let mut limited = agent("rowless");
    limited.status = AgentStatus::Running;
    limited.last_activity = Timestamp::from_second(1_000).unwrap();
    limited.description = Some("ship the fix".to_owned());
    let at = Timestamp::from_second(1_010).unwrap();
    let mut context = rimz::agents::AgentContext::new("codex", at);
    context.turn_error = Some(rimz::agents::AgentTurnError {
        model: None,
        ended_turn: false,
        class: rimz::agents::TurnErrorClass::PausedRateLimit,
        at,
        label: Some("provider parked".to_owned()),
        refill_at: None,
    });
    limited.context = Some(context);
    let mut waiting = limited.clone();
    waiting.context.as_mut().unwrap().settle = Some(rimz::agents::TurnSettle::new(
        at,
        rimz::agents::TurnSettleOutcome::NativeWait,
    ));
    let park = rimz::agents::BudgetPark {
        cap_usd: 5.0,
        spend_usd: 6.0,
        window: rimz::agents::BudgetWindow::Day,
        at: limited.last_activity,
        scope: rimz::agents::BudgetScope::Fleet,
        account_kind: None,
        resets_at: None,
        reset_window: None,
    };
    let mut budget = limited;
    budget.budget_park = Some(park.clone());

    for (state, status, description) in [
        (waiting, AgentStatus::Waiting, "ship the fix".to_owned()),
        (budget, AgentStatus::Paused, park.label()),
    ] {
        let entry = build_entry(
            &Default::default(),
            &state,
            None,
            None,
            "@rowless".into(),
            None,
            now,
            ReportOverrides::default(),
        );
        assert_eq!(
            (entry.status, entry.description),
            (status, Some(description))
        );
    }
}

#[test]
fn card_projection_delegation_only_for_idle_running_parent() {
    let now = Timestamp::UNIX_EPOCH;
    let mut parent = agent("parent");
    parent.status = AgentStatus::Running;
    parent.description = Some("coordinate".into());
    let child = serde_json::from_value(serde_json::json!({
        "id": "child", "kind": "codex", "name": "codex", "petname": "swift-otter",
        "status": "running", "last_activity": now,
    }))
    .unwrap();
    let mut row = card_row(AgentCard {
        description: parent.description.clone(),
        sub_agents: vec![child],
        ..AgentCard::default()
    });
    for (status, phase, expected) in [
        (
            AgentStatus::Running,
            TurnPhase::Idle,
            "coordinate · on 1 subagent (@swift-otter)",
        ),
        (AgentStatus::Running, TurnPhase::Acting, "coordinate"),
        (AgentStatus::Paused, TurnPhase::Idle, "coordinate"),
    ] {
        let card = row.as_agent_mut().unwrap();
        card.status = status;
        card.phase = phase;
        let entry = build_entry(
            &Default::default(),
            &parent,
            Some(&row),
            None,
            "@parent".into(),
            None,
            now,
            ReportOverrides::default(),
        );
        assert_eq!(entry.description.as_deref(), Some(expected));
    }
    row.as_agent_mut().unwrap().sub_agents[0].status = AgentStatus::Success;
    row.as_agent_mut().unwrap().status = AgentStatus::Running;
    let entry = build_entry(
        &Default::default(),
        &parent,
        Some(&row),
        None,
        "@parent".into(),
        None,
        now,
        ReportOverrides::default(),
    );
    assert_eq!(entry.description.as_deref(), Some("coordinate"));
}

#[test]
fn card_projection_model_label_is_stable_across_a_turn() {
    let mut state = agent("model");
    state.model = Some("claude-opus-5".into());
    state.effort = Some("medium".into());
    let before = model_report(&state);
    assert_eq!(before.label.as_deref(), Some("Claude Opus 5@medium"));
    assert_eq!(before.human_label.as_deref(), Some("Claude Opus 5@medium"));
    let mut claude_state = state.clone();
    claude_state.kind = AgentKind::new_unchecked("claude");
    assert_eq!(
        model_report(&claude_state).label.as_deref(),
        Some("Claude Opus 5@medium")
    );
    assert_eq!(
        model_report(&claude_state).human_label.as_deref(),
        Some("Opus 5@medium")
    );
    let mut context = rimz::agents::AgentContext::new("codex", Timestamp::UNIX_EPOCH);
    context.model_id = state.model.clone();
    context.model_display_name = Some("Opus".into());
    state.context = Some(context);
    let after = model_report(&state);
    assert_eq!(after.label, before.label);
    assert_eq!(after.human_label, before.human_label);
    assert_eq!(after.id, before.id);
    state.context.as_mut().unwrap().model_id = None;
    assert_eq!(model_report(&state).label, before.label);
    state.model = None;
    assert_eq!(model_report(&state).label.as_deref(), Some("Opus@medium"));
}

#[test]
fn card_projection_model_keeps_versioned_provider_display_names() {
    for (provider, id, display, expected) in [
        ("kiro", "auto", "GPT-5.6 Sol", "GPT Sol 5.6@high"),
        (
            "qwen",
            "[DeepSeek] deepseek-v4-pro",
            "deepseek-v4-pro",
            "DeepSeek V4 Pro@high",
        ),
    ] {
        let mut state = rimz::testkit::agent_state(provider, "model", Timestamp::UNIX_EPOCH);
        state.model = Some(id.into());
        state.effort = Some("high".into());
        let mut context = rimz::agents::AgentContext::new(provider, Timestamp::UNIX_EPOCH);
        context.model_id = Some(id.into());
        context.model_display_name = Some(display.into());
        state.context = Some(context);
        let report = model_report(&state);
        assert_eq!(report.label.as_deref(), Some(expected));
        assert_eq!(report.id.as_deref(), Some(id));
    }
}

fn pane_agent(id: &str, pane: &str) -> PaneAgent {
    PaneAgent {
        checkout: None,
        root_lane: false,
        lane: None,
        kind: AgentKind::new_unchecked("codex"),
        kind_ordinal: None,
        name: Some(format!("{id}-name")),
        name_explicit: false,
        profile: None,
        role: None,
        channel: None,
        agent_id: Some(AgentSessionId::from(id)),
        pane_id: PaneId::from_parts(rimz::MuxName::Tmux, pane),
        pane_pid: None,
        worktree_path: None,
        worktree_branch: None,
    }
}

#[test]
fn pane_identity_wins_over_launch_identity() {
    let first = agent("first");
    let second = agent("second");
    let mut snapshot = SidebarSnapshot::build_with_agents(
        rimz::WorkspaceId::from_project_root(std::path::Path::new("/repo")),
        vec![first, second],
        Timestamp::UNIX_EPOCH,
    );
    snapshot.agent_panes = vec![pane_agent("first", "%1"), pane_agent("second", "%2")].into();
    let identity = SelfIdentity {
        pane: Some(PaneId::from_parts(rimz::MuxName::Tmux, "%2")),
        kind: Some(AgentKind::new_unchecked("codex")),
        name: Some("first-name".to_owned()),
        ..SelfIdentity::default()
    };

    assert_eq!(
        identity
            .resolve(&snapshot)
            .as_ref()
            .map(AgentSessionId::as_str),
        Some("second")
    );
}

#[test]
fn launch_identity_matches_uniquely_and_missing_identity_matches_nothing() {
    let mut first = agent("first");
    first.name = Some("first-name".to_owned());
    first.profile = Some("planner".to_owned());
    first.role = Some("lead".to_owned());
    let second = agent("second");
    let snapshot = SidebarSnapshot::build_with_agents(
        rimz::WorkspaceId::from_project_root(std::path::Path::new("/repo")),
        vec![first, second],
        Timestamp::UNIX_EPOCH,
    );
    let identity = SelfIdentity {
        kind: Some(AgentKind::new_unchecked("codex")),
        name: Some("first-name".to_owned()),
        profile: Some("planner".to_owned()),
        role: Some("lead".to_owned()),
        ..SelfIdentity::default()
    };

    assert_eq!(
        identity
            .resolve(&snapshot)
            .as_ref()
            .map(AgentSessionId::as_str),
        Some("first")
    );
    assert_eq!(SelfIdentity::default().resolve(&snapshot), None);
}

#[test]
fn delegated_park_reports_paused_without_parent_turn_error() {
    let now = Timestamp::from_second(1_000).unwrap();
    let mut parent = agent("parent");
    parent.status = AgentStatus::Running;
    parent.last_activity = now;
    let mut pane =
        rimz::pane::PaneRef::from_id(rimz::PaneId::from_parts(rimz::MuxName::Tmux, "%1"));
    pane.command = Some("codex".to_owned());
    let mut child = agent("child");
    child.status = AgentStatus::Running;
    child.last_activity = now - jiff::SignedDuration::from_secs(1);
    child.parent_agent_id = Some(parent.agent_id.clone());
    child.parent_agent_kind = Some(parent.kind.clone());
    child.launch_depth = Some(1);
    let mut context = rimz::agents::AgentContext::new("codex", now);
    context.turn_error = Some(rimz::agents::AgentTurnError {
        model: None,
        ended_turn: false,
        class: TurnErrorClass::PausedRateLimit,
        at: now,
        label: Some("usage limit reached".to_owned()),
        refill_at: None,
    });
    child.context = Some(context);
    parent.pane = Some(pane.clone());
    let snapshot = SidebarSnapshot::build_with_agents(
        rimz::WorkspaceId::from_project_root(std::path::Path::new("/repo")),
        vec![parent.clone(), child],
        now,
    )
    .with_live_panes(vec![pane], None);
    let entry = build_entry(
        &rimz::agents::ParkDemotion::default(),
        &parent,
        Some(&snapshot.worktree_groups[0].rows[0]),
        None,
        rimz::address::agent_handle(&parent, &[&parent], false),
        None,
        now,
        ReportOverrides::default(),
    );
    let json = serde_json::to_value(entry).unwrap();
    assert_eq!(json["status"], "paused");
    assert_eq!(json["phase"], "idle");
    assert!(json["turn_error"].is_null());
    assert_eq!(json["sub_agents"][0]["status"], "paused");
}

#[test]
fn delegated_wait_reports_waiting_with_subagent_reason_and_parent_clock() {
    let parent_at = Timestamp::from_second(1_000).unwrap();
    let wait_at = Timestamp::from_second(1_060).unwrap();
    let mut parent = agent("parent");
    parent.status = AgentStatus::Running;
    parent.last_activity = parent_at;
    let mut parent_pane =
        rimz::pane::PaneRef::from_id(rimz::PaneId::from_parts(rimz::MuxName::Tmux, "%1"));
    parent_pane.command = Some("codex".to_owned());
    parent.pane = Some(parent_pane.clone());

    let mut child = agent("scout");
    child.status = AgentStatus::Waiting;
    child.name = Some("scout".to_owned());
    child.parent_agent_id = Some(parent.agent_id.clone());
    child.parent_agent_kind = Some(parent.kind.clone());
    child.launch_depth = Some(1);
    child.last_activity = parent_at - jiff::SignedDuration::from_secs(10);
    child.waiting_since = Some(wait_at);
    let mut child_pane =
        rimz::pane::PaneRef::from_id(rimz::PaneId::from_parts(rimz::MuxName::Tmux, "%2"));
    child_pane.command = Some("codex".to_owned());
    child.pane = Some(child_pane.clone());

    let snapshot = SidebarSnapshot::build_with_agents(
        rimz::WorkspaceId::from_project_root(std::path::Path::new("/repo")),
        vec![parent.clone(), child],
        wait_at,
    )
    .with_live_panes(vec![parent_pane, child_pane], None);

    let row = &snapshot.worktree_groups[0].rows[0];
    let entry = build_entry(
        &rimz::agents::ParkDemotion::default(),
        &parent,
        Some(row),
        None,
        rimz::address::agent_handle(&parent, &[&parent], false),
        None,
        wait_at,
        ReportOverrides::default(),
    );
    let json = serde_json::to_value(&entry).unwrap();
    assert_eq!(json["status"], "waiting");
    assert_eq!(json["phase"], "idle");
    assert!(json["ask"].is_null());
    assert!(json["turn_error"].is_null());
    assert!(
        entry
            .description
            .as_deref()
            .is_some_and(|text| text.contains("@scout")),
        "description must name the subagent: {:?}",
        entry.description
    );
    let needs_you = entry.needs_you.as_ref().expect("needs_you present");
    assert_eq!(needs_you.status, AgentStatus::Waiting);
    assert!(
        needs_you
            .reason
            .as_deref()
            .is_some_and(|text| text.contains("@scout")),
        "needs_you.reason must name the subagent: {:?}",
        needs_you.reason
    );
    assert_eq!(
        needs_you.since, row.last_activity,
        "needs_you.since must follow the parent row's last activity, not wait_at"
    );
    assert_ne!(needs_you.since, wait_at);

    // --filter status=waiting matches the parent row too.
    let query = rimz::address::selector::Query::parse(&["status=waiting".to_owned()]).unwrap();
    let matched = rimz::address::selector::rows_in_scope(
        &snapshot,
        None,
        rimz::address::selector::LaneScope::Room,
        &query,
        &rimz::agents::ParkDemotion::default(),
        &crate::cli::CurrentChannel::Unscoped.address_context(),
        wait_at,
    );
    assert!(
        matched
            .iter()
            .any(|row| row.agent().agent_id == parent.agent_id),
        "status=waiting filter must match a parent waiting on a subagent"
    );
}

#[test]
fn projected_row_status_wins_and_rowless_error_falls_back_to_failed() {
    let now = Timestamp::from_second(1_000).unwrap();
    let mut state = agent("status");
    state.status = AgentStatus::Running;
    state.phase = TurnPhase::Acting;
    let mut context = rimz::agents::AgentContext::new("codex", now);
    context.turn_error = Some(rimz::agents::AgentTurnError {
        model: None,
        ended_turn: false,
        class: TurnErrorClass::Failed,
        at: now,
        label: Some("boom".to_owned()),
        refill_at: None,
    });
    state.context = Some(context);
    let row = SidebarRow {
        checkout: None,
        id: "status".to_owned(),
        name: "codex".to_owned(),
        pane: None,
        worktree_path: None,
        worktree_branch: None,
        channel: None,
        lane: None,
        unread: false,
        inactive: false,
        archived: false,
        attention_score: 0,
        attention_at_ms: None,
        last_activity: now,
        card: RowCard::Agent(std::sync::Arc::new(AgentCard {
            status: AgentStatus::Paused,
            phase: TurnPhase::Idle,
            ..AgentCard::default()
        })),
    };
    let peers = [&state];

    assert_eq!(
        build_entry(
            &rimz::agents::ParkDemotion::default(),
            &state,
            Some(&row),
            None,
            rimz::address::agent_handle(peers[0], &peers, false),
            None,
            now,
            ReportOverrides::default(),
        )
        .status,
        AgentStatus::Paused
    );
    assert_eq!(
        build_entry(
            &rimz::agents::ParkDemotion::default(),
            &state,
            None,
            None,
            rimz::address::agent_handle(peers[0], &peers, false),
            None,
            now,
            ReportOverrides::default(),
        )
        .status,
        AgentStatus::Failed
    );
}

#[test]
fn rowless_spent_child_reports_failed_with_provider_error() {
    let now = Timestamp::from_second(1_000).unwrap();
    let mut child = agent("child");
    child.status = AgentStatus::Running;
    child.last_activity = now - jiff::SignedDuration::from_secs(1);
    child.parent_agent_id = Some("parent".into());
    child.launch_depth = Some(1);
    let mut context = rimz::agents::AgentContext::new("codex", now);
    context.turn_error = Some(rimz::agents::AgentTurnError {
        model: None,
        ended_turn: false,
        class: TurnErrorClass::PausedRateLimit,
        at: now,
        label: Some("usage limit reached".to_owned()),
        refill_at: None,
    });
    child.context = Some(context);
    let demotion = rimz::agents::ParkDemotion::new(
        &Default::default(),
        [(child.kind.clone(), child.agent_id.clone())].into(),
        now,
    );
    let entry = build_entry(
        &demotion,
        &child,
        None,
        None,
        rimz::address::agent_handle(&child, &[&child], false),
        None,
        now,
        ReportOverrides::default(),
    );
    assert_eq!(entry.status, AgentStatus::Failed);
    assert_eq!(entry.phase, TurnPhase::Idle);
    assert_eq!(entry.description.as_deref(), Some("usage limit reached"));
    let json = serde_json::to_value(entry).unwrap();
    assert_eq!(json["status"], "failed");
    assert_eq!(json["turn_error"]["class"], "paused_rate_limit");
    assert_eq!(json["turn_error"]["label"], "usage limit reached");
}

#[test]
fn report_cost_includes_delegated_spend() {
    let now = Timestamp::from_second(1_000).unwrap();
    let state = agent("spend");
    let mut context = rimz::agents::AgentContext::new("codex", now);
    context.cost = Some(rimz::agents::AgentCost {
        total_cost_usd: Some(0.40),
        ..rimz::agents::AgentCost::default()
    });
    let row = SidebarRow {
        checkout: None,
        id: "spend".to_owned(),
        name: "codex".to_owned(),
        pane: None,
        worktree_path: None,
        worktree_branch: None,
        channel: None,
        lane: None,
        unread: false,
        inactive: false,
        archived: false,
        attention_score: 0,
        attention_at_ms: None,
        last_activity: now,
        card: RowCard::Agent(std::sync::Arc::new(AgentCard {
            context: Some(context),
            delegated_cost_usd: Some(0.60),
            ..AgentCard::default()
        })),
    };
    let peers = [&state];

    let entry = build_entry(
        &rimz::agents::ParkDemotion::default(),
        &state,
        Some(&row),
        None,
        rimz::address::agent_handle(peers[0], &peers, false),
        None,
        now,
        ReportOverrides::default(),
    );

    assert_eq!(entry.stats.cost_usd, Some(1.0));
}

#[test]
fn full_entry_has_a_stable_projection() {
    let now = Timestamp::from_second(2_000).unwrap();
    let mut state = agent("full");
    state.login = Some("work".parse().unwrap());
    state.launch_warnings = vec!["tool rules unsupported".into(), "skill shadowed".into()];
    state.name_explicit = true;
    state.profile = Some("builder".to_owned());
    state.role = Some("coder".to_owned());
    state.team = Some("forge".to_owned());
    state.mode = Some(PermissionMode::Yolo);
    state.worktree_path = Some("/repo/auth".to_owned());
    rimz::testkit::set_lane(&mut state, "auth");
    state.worktree_branch = Some("feature/auth".to_owned());
    state.model = Some("gpt-5".to_owned());
    state.effort = Some("high".to_owned());
    state.description = Some("ship\nrefresh".to_owned());
    rimz::testkit::set_usage_call(
        &mut state.usage,
        Some(4_180),
        Some(1_920),
        Some(47_600),
        Some(510),
    );
    state.usage.context_window = Some(272_000);
    state.compaction_count = 2;
    state.tool_calls.insert("Bash".to_owned(), 12);
    state.registered_at = Some(Timestamp::from_second(1_000).unwrap());
    state.turn_started_at = Some(Timestamp::from_second(1_900).unwrap());
    state.budget = Some("$5.00".to_owned());
    let mut context = rimz::agents::AgentContext::new("codex", now);
    context.model_id = Some("gpt-5.5".to_owned());
    context.model_display_name = Some("GPT 5.5".to_owned());
    context.effort = Some("high".to_owned());
    context.cost = Some(rimz::agents::AgentCost {
        total_cost_usd: Some(0.87),
        ..rimz::agents::AgentCost::default()
    });
    state.context = Some(context.clone());
    let row = SidebarRow {
        checkout: None,
        id: "full".to_owned(),
        name: "codex".to_owned(),
        pane: None,
        worktree_path: state.worktree_path.clone(),
        worktree_branch: state.worktree_branch.clone(),
        channel: state.channel.clone(),
        lane: None,
        unread: true,
        inactive: false,
        archived: false,
        attention_score: 42,
        attention_at_ms: None,
        last_activity: now,
        card: RowCard::Agent(std::sync::Arc::new(AgentCard {
            status: AgentStatus::Running,
            phase: TurnPhase::Acting,
            description: state.description.clone(),
            context: Some(context),
            context_severity: Some(ContextSeverity::Yellow),
            sub_agents: vec![SidebarSubAgent {
                pane: None,
                first_prompt: None,
                finished_at: None,
                rested_at: None,
                turn_error_label: None,
                id: "child".to_owned(),
                kind: rimz::ids::AgentKind::new_unchecked("claude"),
                prior_turn: false,
                reopenable: true,
                name: "explorer".to_owned(),
                petname: Some("swift-otter".to_owned()),
                provider_native: false,
                outcome: None,
                fast: false,
                stalled: false,
                compacting: false,
                status: AgentStatus::Running,
                phase: TurnPhase::Reasoning,
                task: None,
                profile: Some("explorer".to_owned()),
                lane: None,
                model: Some("sonnet".to_owned()),
                effort: Some("high".to_owned()),
                description: None,
                tokens: Some(SubAgentTokens::Window(1_200)),
                context_window: None,
                compaction_count: 0,
                cost_usd: None,
                elapsed_secs: Some(12),
                started_at: None,
                last_activity: now,
                quiet_since: None,
                registered_at: None,
            }],
            ..AgentCard::default()
        })),
    };
    let mut row = row;
    let card = row.as_agent_mut().unwrap();
    let mut prior = card.sub_agents[0].clone();
    prior.id = "prior-child".to_owned();
    prior.prior_turn = true;
    prior.status = AgentStatus::Success;
    card.sub_agents.push(prior);
    let peers = [&state];
    let entry = build_entry(
        &rimz::agents::ParkDemotion::default(),
        &state,
        Some(&row),
        Some(PrInfo {
            number: Some(91),
            state: WorktreePrState::Open,
            ci: Some(WorktreeCi::Passing),
        }),
        rimz::address::agent_handle(peers[0], &peers, false),
        Some(&state.agent_id),
        now,
        ReportOverrides {
            active_secs: Some(754),
            ..ReportOverrides::default()
        },
    );

    assert_eq!(
        serde_json::to_value(&entry).unwrap()["sub_agents"][0]["tokens"],
        serde_json::json!({"window": 1_200})
    );
    assert_eq!(
        serde_json::to_value(&entry).unwrap()["launch_warnings"],
        serde_json::json!(state.launch_warnings)
    );
    assert_eq!(serde_json::to_value(&entry).unwrap()["login"], "codex@work");
    insta::with_settings!({snapshot_path => "../snapshots"}, {
        insta::assert_json_snapshot!("full_agent_report", entry);
    });
}

#[test]
fn sparse_entry_keeps_unknown_and_zero_keys() {
    let state = agent("sparse");
    let peers = [&state];
    let entry = build_entry(
        &rimz::agents::ParkDemotion::default(),
        &state,
        None,
        None,
        rimz::address::agent_handle(peers[0], &peers, false),
        None,
        Timestamp::UNIX_EPOCH,
        ReportOverrides::default(),
    );

    assert_eq!(
        serde_json::to_value(&entry).unwrap()["launch_warnings"],
        serde_json::json!([])
    );
    assert!(serde_json::to_value(&entry).unwrap().get("login").is_none());
    assert_eq!(
        serde_json::to_value(&entry).unwrap()["context"]["window"],
        serde_json::Value::Null
    );
    insta::with_settings!({snapshot_path => "../snapshots"}, {
        insta::assert_json_snapshot!("sparse_agent_report", entry);
    });
}

#[test]
fn lifetime_effort_overrides_live_stats_as_one_unit() {
    let now = Timestamp::from_second(2_000).unwrap();
    let mut state = agent("effort");
    rimz::testkit::set_usage_call(&mut state.usage, Some(999), None, None, None);
    state.budget = Some("$1.00".to_owned());
    let peers = [&state];
    let entry = build_entry(
        &rimz::agents::ParkDemotion::default(),
        &state,
        None,
        None,
        rimz::address::agent_handle(peers[0], &peers, false),
        None,
        now,
        ReportOverrides {
            effort: Some(rimz::agents::spending::SlotEffort {
                tokens: rimz::agents::spending::EffortTokens {
                    input: 10,
                    output: 20,
                    cache_write: 30,
                    cache_read: 40,
                },
                cost_usd: Some(0.5),
                ..rimz::agents::spending::SlotEffort::default()
            }),
            active_secs: Some(60),
            budget_cost_usd: Some(0.25),
            ..ReportOverrides::default()
        },
    );

    assert_eq!(entry.stats.total_tokens, Some(100));
    assert_eq!(entry.stats.fresh_input_tokens, Some(10));
    assert_eq!(entry.stats.output_tokens, Some(20));
    assert_eq!(entry.stats.cache_write_tokens, Some(30));
    assert_eq!(entry.stats.cache_read_tokens, Some(40));
    assert_eq!(entry.stats.cost_usd, Some(0.5));
    assert_eq!(entry.stats.active_secs, Some(60));
    assert_eq!(entry.budget.spent_usd, Some(0.25));
}

#[test]
fn budget_projection_uses_effective_ledger_cap_and_live_spend() {
    let dir = tempfile::tempdir().expect("tempdir");
    let workspace_id = rimz::ids::WorkspaceId::from_project_root(dir.path());
    let runtime = rimz::RuntimePaths::under(workspace_id, dir.path()).expect("runtime");
    runtime.ensure_dirs().expect("runtime dirs");
    let now = Timestamp::from_second(2_000).unwrap();
    let mut state = agent("budget");
    state.budget = Some("$9.00".to_owned());
    let mut context = rimz::agents::AgentContext::new("codex", now);
    context.cost = Some(rimz::agents::AgentCost {
        total_cost_usd: Some(7.25),
        ..rimz::agents::AgentCost::default()
    });
    state.context = Some(context);
    let mut ledger = rimz::harness::budget::BudgetLedger::new("5/day".parse().expect("spec"));
    ledger.raised_cap_usd = Some(6.0);
    ledger.day_baseline = Some(rimz::harness::budget::DayBaseline {
        date: "2026-06-01".parse().expect("date"),
        cost_usd: 2.0,
    });
    rimz::harness::budget::write_ledger(&runtime, &state.kind, &state.agent_id, &ledger)
        .expect("write ledger");
    let peers = [&state];

    let entry = build_entry(
        &rimz::agents::ParkDemotion::default(),
        &state,
        None,
        None,
        rimz::address::agent_handle(peers[0], &peers, false),
        None,
        now,
        ReportOverrides {
            runtime: Some(&runtime),
            effort: Some(rimz::agents::spending::SlotEffort {
                cost_usd: Some(100.0),
                ..rimz::agents::spending::SlotEffort::default()
            }),
            ..ReportOverrides::default()
        },
    );

    assert_eq!(entry.budget.cap.as_deref(), Some("$6.00/day"));
    assert_eq!(entry.budget.spent_usd, Some(5.25));

    let snapshot = SidebarSnapshot::build_with_agents(
        rimz::WorkspaceId::from_project_root(dir.path()),
        vec![state.clone()],
        now,
    );
    let agents = rimz::address::addressable_agents(&snapshot);
    let rows = agents
        .iter()
        .map(|agent| {
            rimz::address::selector::AgentRow::of(
                agent,
                &snapshot,
                &rimz::agents::ParkDemotion::default(),
                &crate::cli::CurrentChannel::Unscoped.address_context(),
                now,
            )
        })
        .collect::<Vec<_>>();
    let rows = rows.iter().collect::<Vec<_>>();
    let list = build_list_report(
        &rimz::agents::ParkDemotion::default(),
        &snapshot,
        &rows,
        now,
        Some(&runtime),
        &[],
        &Default::default(),
        None,
    );
    assert_eq!(list.agents[0].budget.cap.as_deref(), Some("$6.00/day"));
    assert_eq!(list.agents[0].budget.spent_usd, Some(5.25));

    ledger.disabled = true;
    rimz::harness::budget::write_ledger(&runtime, &state.kind, &state.agent_id, &ledger)
        .expect("disable ledger");
    let entry = build_entry(
        &rimz::agents::ParkDemotion::default(),
        &state,
        None,
        None,
        rimz::address::agent_handle(peers[0], &peers, false),
        None,
        now,
        ReportOverrides {
            runtime: Some(&runtime),
            ..ReportOverrides::default()
        },
    );
    assert_eq!(entry.budget.cap, None);
    assert_eq!(entry.budget.spent_usd, None);
}

#[test]
fn repo_profile_strips_internal_prefix_in_report_entry() {
    let now = Timestamp::from_second(2_000).unwrap();
    let mut repo_state = agent("repo-seat");
    repo_state.profile = Some("~reviewer".into());
    let peers = [&repo_state];
    let entry = build_entry(
        &rimz::agents::ParkDemotion::default(),
        &repo_state,
        None,
        None,
        rimz::address::agent_handle(peers[0], &peers, false),
        None,
        now,
        ReportOverrides::default(),
    );
    assert_eq!(entry.profile.as_deref(), Some("reviewer"));
    assert_eq!(serde_json::to_value(&entry).unwrap()["profile"], "reviewer");

    let mut wf_state = agent("wf-seat");
    wf_state.profile = Some("ship~worker".into());
    let peers = [&wf_state];
    let wf_entry = build_entry(
        &rimz::agents::ParkDemotion::default(),
        &wf_state,
        None,
        None,
        rimz::address::agent_handle(peers[0], &peers, false),
        None,
        now,
        ReportOverrides::default(),
    );
    assert_eq!(wf_entry.profile.as_deref(), Some("ship~worker"));
}

#[test]
fn repo_profile_strips_internal_prefix_in_list_json() {
    let now = Timestamp::from_second(2_000).unwrap();
    let mut repo_state = agent("repo-seat");
    repo_state.profile = Some("~reviewer".into());
    let snapshot = SidebarSnapshot::build_with_agents(
        rimz::ids::WorkspaceId::from_project_root(std::path::Path::new("/project")),
        vec![repo_state.clone()],
        now,
    );
    let reader = rimz::address::AddressContext {
        channel: None,
        origin: rimz::address::ChannelOrigin::Root,
    };
    let demotion = rimz::agents::ParkDemotion::default();
    let row = AgentRow::of(&repo_state, &snapshot, &demotion, &reader, now);
    let rows = [&row];
    let report = build_list_report(
        &demotion,
        &snapshot,
        &rows,
        now,
        None,
        &[],
        &Default::default(),
        None,
    );
    let json = serde_json::to_value(AgentListJson::new(&report).unwrap()).unwrap();
    assert_eq!(json["agents"][0]["profile"], "reviewer", "{json}");
}

#[test]
fn build_entry_reads_stats_from_marked_call_reading_without_legacy_total_tokens() {
    let now = Timestamp::from_second(2_000).unwrap();
    let mut state = agent("marked-call");
    state.usage = serde_json::from_value(serde_json::json!({
        "reading_shape": "call",
        "context_window": 200_000,
        "fresh_input_tokens": 1_000,
        "cache_write_input_tokens": 200,
        "cache_read_input_tokens": 3_000,
        "output_tokens": 500,
    }))
    .unwrap();
    let entry = build_entry(
        &Default::default(),
        &state,
        None,
        None,
        "@marked-call".into(),
        None,
        now,
        ReportOverrides::default(),
    );
    assert_eq!(entry.stats.total_tokens, Some(4_700));
    assert_eq!(entry.stats.fresh_input_tokens, Some(1_000));
    assert_eq!(entry.stats.cache_write_tokens, Some(200));
    assert_eq!(entry.stats.cache_read_tokens, Some(3_000));
    assert_eq!(entry.stats.output_tokens, Some(500));
    assert_eq!(entry.context.used_tokens, Some(4_200));
    assert_eq!(entry.context.fill_pct, Some(2));
}
