use super::*;

#[test]
fn account_labels_title_panels_without_merging_login_identity() {
    let mut config = crate::config::AccountsConfig::default();
    let mut agents = Vec::new();
    for name in ["team-1", "team-2"] {
        config.codex.insert(
            name.parse().unwrap(),
            crate::config::NamedAccount {
                label: Some("work".to_owned()),
                ..Default::default()
            },
        );
        let mut state = agent("codex", name, AgentStatus::Idle, 10);
        state.login = Some(name.parse().unwrap());
        agents.push(state);
    }
    let panels = room_with_agent_panes(agents)
        .with_provider_aggregates(
            &config,
            &BTreeMap::new(),
            &BTreeMap::new(),
            &BTreeMap::new(),
            &shown(&["codex@team-1", "codex@team-2"]),
        )
        .providers;
    assert_eq!(panels.len(), 2);
    assert_ne!(panels[0].login_key(), panels[1].login_key());
    assert!(
        panels
            .iter()
            .all(|panel| panel.product_name == "Codex · work"),
        "{panels:?}"
    );
}

#[test]
fn account_label_title_falls_back_to_name_when_invalid() {
    for (label, expected) in [
        ("work", "Codex · work"),
        ("", "Codex · team-1"),
        (" work", "Codex · team-1"),
    ] {
        let config = crate::config::AccountsConfig {
            codex: BTreeMap::from([(
                "team-1".parse().unwrap(),
                crate::config::NamedAccount {
                    label: Some(label.to_owned()),
                    ..Default::default()
                },
            )]),
            ..Default::default()
        };
        let mut state = agent("codex", "team", AgentStatus::Idle, 10);
        state.login = Some("team-1".parse().unwrap());
        let panels = room(vec![state])
            .with_provider_aggregates(
                &config,
                &BTreeMap::new(),
                &BTreeMap::new(),
                &BTreeMap::new(),
                &shown(&["codex@team-1"]),
            )
            .providers;
        assert_eq!(panels[0].product_name, expected);
    }
}

#[test]
fn live_provider_outranks_heavier_history_and_cap_keeps_usage_leaders() {
    let claude = agent("claude", "c1", AgentStatus::Idle, 10);
    let accounts = provider_accounts([("codex", 10), ("pi", 20)]);
    let by_provider = provider_sessions([
        ("claude", 0, 0, 0),
        ("codex", 100, 100, 100),
        ("pi", 50, 50, 50),
    ]);

    let mut snapshot = room(vec![claude.clone()]);
    snapshot.theme.display.provider_tabs = crate::config::ProviderTabsMode::Never;
    snapshot.theme.display.max_provider_blocks = 3;
    let snapshot = snapshot.with_provider_aggregates(
        &Default::default(),
        &accounts,
        &BTreeMap::new(),
        &by_provider,
        &shown(&["claude", "codex", "pi"]),
    );

    assert_eq!(provider_kinds(&snapshot), vec!["claude", "codex", "pi"]);

    let mut snapshot = room(vec![claude]);
    snapshot.theme.display.provider_tabs = crate::config::ProviderTabsMode::Never;
    snapshot.theme.display.max_provider_blocks = 2;
    let snapshot = snapshot.with_provider_aggregates(
        &Default::default(),
        &accounts,
        &BTreeMap::new(),
        &by_provider,
        &shown(&["claude", "codex", "pi"]),
    );

    assert_eq!(provider_kinds(&snapshot), vec!["claude", "codex"]);
}

#[test]
fn pets_enabled_keeps_all_provider_panels_past_max_provider_blocks() {
    let claude = agent("claude", "c1", AgentStatus::Idle, 10);
    let accounts = provider_accounts([("codex", 10), ("pi", 20), ("opencode", 30)]);
    let by_provider = provider_sessions([
        ("claude", 0, 0, 0),
        ("codex", 100, 100, 100),
        ("pi", 50, 50, 50),
        ("opencode", 25, 25, 25),
    ]);

    let mut snapshot = room(vec![claude]);
    snapshot.theme.pets.enabled = true;
    snapshot.theme.display.provider_tabs = crate::config::ProviderTabsMode::Never;
    snapshot.theme.display.max_provider_blocks = 2;
    let snapshot = snapshot.with_provider_aggregates(
        &Default::default(),
        &accounts,
        &BTreeMap::new(),
        &by_provider,
        &shown(&["claude", "codex", "pi", "opencode"]),
    );

    assert_eq!(
        provider_kinds(&snapshot),
        vec!["claude", "codex", "pi", "opencode"]
    );
}

#[test]
fn session_windows_rank_lexicographically() {
    let accounts = provider_accounts([("claude", 1), ("codex", 2), ("pi", 3)]);
    let spending = provider_sessions([
        ("claude", 1, 1, 1),
        ("codex", 0, 100, 100),
        ("pi", 0, 0, 1_000),
    ]);
    let snapshot = room(Vec::new()).with_provider_aggregates(
        &Default::default(),
        &accounts,
        &BTreeMap::new(),
        &spending,
        &shown(&["claude", "codex", "pi"]),
    );
    assert_eq!(provider_kinds(&snapshot), vec!["claude", "codex", "pi"]);
}

#[test]
fn login_and_credential_recency_break_unused_live_ties() {
    let agents = vec![
        agent("claude", "c1", AgentStatus::Idle, 10),
        agent("codex", "x1", AgentStatus::Idle, 20),
        agent("pi", "p1", AgentStatus::Idle, 30),
    ];
    let accounts = provider_accounts([("codex", 10), ("pi", 20)]);
    let snapshot = room(agents).with_provider_aggregates(
        &Default::default(),
        &accounts,
        &BTreeMap::new(),
        &BTreeMap::new(),
        &shown(&["claude", "codex", "pi"]),
    );
    assert_eq!(provider_kinds(&snapshot), vec!["pi", "codex", "claude"]);
}

#[test]
fn a_qualifying_login_outranks_a_newer_credential_file() {
    let agents = vec![
        agent("claude", "c1", AgentStatus::Idle, 10),
        agent("codex", "x1", AgentStatus::Idle, 20),
    ];
    let mut accounts = provider_accounts([("codex", 10)]);
    accounts.insert(
        provider_key("claude"),
        AgentAccount {
            credentials_updated_at_ms: Some(20),
            ..Default::default()
        },
    );
    let snapshot = room(agents).with_provider_aggregates(
        &Default::default(),
        &accounts,
        &BTreeMap::new(),
        &BTreeMap::new(),
        &shown(&["claude", "codex"]),
    );
    assert_eq!(provider_kinds(&snapshot), vec!["codex", "claude"]);
}

#[test]
fn full_usage_tie_falls_back_to_registry_order() {
    let snapshot = room(vec![
        agent("pi", "p1", AgentStatus::Idle, 10),
        agent("codex", "x1", AgentStatus::Idle, 20),
        agent("claude", "c1", AgentStatus::Idle, 30),
    ])
    .with_provider_aggregates(
        &Default::default(),
        &BTreeMap::new(),
        &BTreeMap::new(),
        &BTreeMap::new(),
        &shown(&["claude", "codex", "pi"]),
    );
    assert_eq!(provider_kinds(&snapshot), vec!["claude", "codex", "pi"]);
}

#[test]
fn tabbed_dashboard_shows_every_provider_past_the_cap() {
    let agents = vec![
        agent("claude", "c1", AgentStatus::Idle, 10),
        agent("codex", "x1", AgentStatus::Idle, 20),
        agent("amp", "a1", AgentStatus::Idle, 30),
        agent("pi", "p1", AgentStatus::Idle, 40),
        agent("opencode", "o1", AgentStatus::Idle, 50),
    ];
    let mut snapshot = room(agents);
    snapshot.theme.display.max_provider_blocks = 2;
    let snapshot = snapshot.with_provider_aggregates(
        &Default::default(),
        &BTreeMap::new(),
        &BTreeMap::new(),
        &BTreeMap::new(),
        &shown(&["claude", "codex", "amp", "pi", "opencode"]),
    );

    assert_eq!(
        provider_kinds(&snapshot),
        vec!["claude", "codex", "amp", "pi", "opencode"]
    );
}

#[test]
fn provider_brand_color_carries_rgb_and_indexed_fallback() {
    let panel_for = |mut snapshot: SidebarSnapshot| {
        snapshot = snapshot.with_provider_aggregates(
            &Default::default(),
            &BTreeMap::new(),
            &BTreeMap::new(),
            &BTreeMap::new(),
            &shown(&["claude"]),
        );
        snapshot
            .providers
            .into_iter()
            .find(|panel| panel.kind == "claude")
            .expect("claude panel")
    };

    let panel = panel_for(room(vec![agent("claude", "c1", AgentStatus::Idle, 10)]));
    assert_eq!(panel.color, 173);
    assert_eq!(panel.color_rgb, Some((0xd9, 0x77, 0x57)));

    let grok = room(vec![agent("grok", "g1", AgentStatus::Idle, 10)])
        .with_provider_aggregates(
            &Default::default(),
            &BTreeMap::new(),
            &BTreeMap::new(),
            &BTreeMap::new(),
            &shown(&["grok"]),
        )
        .providers
        .into_iter()
        .next()
        .expect("grok panel");
    assert_eq!(grok.color, 15, "definition's tuned xterm index survives");
    assert_eq!(grok.color_rgb, Some((0xff, 0xff, 0xff)));
    assert_ne!(
        grok.color,
        crate::config::nearest_xterm_index(0xff, 0xff, 0xff),
        "brand colors are not re-quantized from RGB"
    );

    let mut snapshot = room(vec![agent("claude", "c1", AgentStatus::Idle, 10)]);
    snapshot.theme.providers.insert(
        "claude".to_owned(),
        crate::config::ThemeProviderStyle {
            color: Some(crate::config::ThemeColor::Indexed(208)),
            ..Default::default()
        },
    );
    let panel = panel_for(snapshot);
    assert_eq!(panel.color, 208);
    assert_eq!(
        panel.color_rgb, None,
        "indexed override stays compatible with indexed-only renderers"
    );

    let mut snapshot = room(vec![agent("claude", "c1", AgentStatus::Idle, 10)]);
    snapshot.theme.providers.insert(
        "claude".to_owned(),
        crate::config::ThemeProviderStyle {
            color: Some(crate::config::ThemeColor::Rgb(0xa3, 0xbe, 0x8c)),
            ..Default::default()
        },
    );
    let panel = panel_for(snapshot);
    assert_eq!(
        panel.color,
        crate::config::nearest_xterm_index(0xa3, 0xbe, 0x8c)
    );
    assert_eq!(panel.color_rgb, Some((0xa3, 0xbe, 0x8c)));

    let mut snapshot = room(vec![agent("claude", "c1", AgentStatus::Idle, 10)]);
    snapshot.theme.providers.insert(
        "claude".to_owned(),
        crate::config::ThemeProviderStyle {
            color: Some(crate::config::ThemeColor::Role(
                crate::config::PaletteRole::Green,
            )),
            ..Default::default()
        },
    );
    let panel = panel_for(snapshot);
    assert_eq!(panel.color, 173, "role overrides retain the brand fallback");
    assert_eq!(panel.color_rgb, None);
    assert_eq!(panel.color_role, Some(crate::config::PaletteRole::Green));
}

#[test]
fn provider_panels_carry_descriptor_window_placeholders() {
    let snapshot = room(vec![
        agent("claude", "c1", AgentStatus::Idle, 10),
        agent("unregistered", "u1", AgentStatus::Idle, 20),
    ])
    .with_provider_aggregates(
        &Default::default(),
        &BTreeMap::new(),
        &BTreeMap::new(),
        &BTreeMap::new(),
        &shown(&["claude", "unregistered"]),
    );

    let claude = snapshot
        .providers
        .iter()
        .find(|panel| panel.kind == "claude")
        .expect("claude panel");
    assert_eq!(claude.window_placeholders, ["5h", "7d"]);

    let unregistered = snapshot
        .providers
        .iter()
        .find(|panel| panel.kind == "unregistered")
        .expect("unregistered panel");
    assert!(unregistered.window_placeholders.is_empty());
}

#[test]
fn copilot_catalog_tints_survive_color_overrides_but_not_art_overrides() {
    let panel_for = |mut snapshot: SidebarSnapshot| {
        snapshot = snapshot.with_provider_aggregates(
            &Default::default(),
            &BTreeMap::new(),
            &BTreeMap::new(),
            &BTreeMap::new(),
            &shown(&["copilot"]),
        );
        snapshot
            .providers
            .into_iter()
            .next()
            .expect("copilot panel")
    };
    let room_with_copilot = || room(vec![agent("copilot", "gh-1", AgentStatus::Idle, 10)]);

    let panel = panel_for(room_with_copilot());
    assert!(!panel.art_tints.is_empty());

    let mut color_override = room_with_copilot();
    color_override.theme.providers.insert(
        "copilot".to_owned(),
        crate::config::ThemeProviderStyle {
            color: Some(crate::config::ThemeColor::Indexed(99)),
            ..Default::default()
        },
    );
    assert!(!panel_for(color_override).art_tints.is_empty());

    let mut art_override = room_with_copilot();
    art_override.theme.providers.insert(
        "copilot".to_owned(),
        crate::config::ThemeProviderStyle {
            ascii_art: Some("custom\nart".to_owned()),
            ..Default::default()
        },
    );
    let panel = panel_for(art_override);
    assert_eq!(panel.art, ["custom", "art"]);
    assert!(panel.art_tints.is_empty());
}

#[test]
fn provider_list_filters_and_orders_dashboard_panels() {
    for case in [
        (
            "strict allowlist orders and hides unnamed kinds",
            vec!["pi", "claude"],
            vec!["claude", "codex", "pi"],
            vec!["pi", "claude"],
        ),
        (
            "all expands remaining kinds at that position",
            vec!["codex", "all"],
            vec!["claude", "codex", "pi"],
            vec!["codex", "claude", "pi"],
        ),
        (
            "drops named kinds absent from discovery",
            vec!["opencode", "codex"],
            vec!["claude", "codex"],
            vec!["codex"],
        ),
        (
            "only absent kinds resolves to no dashboard",
            vec!["opencode"],
            vec!["claude", "codex"],
            Vec::new(),
        ),
    ] {
        let (label, provider_list, agent_kinds, expected) = case;
        let agents = agent_kinds
            .iter()
            .enumerate()
            .map(|(idx, kind)| {
                agent(
                    kind,
                    &format!("{kind}-{idx}"),
                    AgentStatus::Idle,
                    10 + idx as i64,
                )
            })
            .collect();
        let mut snapshot = room(agents);
        snapshot.theme.display.max_provider_blocks = 1;
        snapshot.theme.display.provider_list =
            provider_list.into_iter().map(str::to_owned).collect();

        let snapshot = snapshot.with_provider_aggregates(
            &Default::default(),
            &BTreeMap::new(),
            &BTreeMap::new(),
            &BTreeMap::new(),
            &shown(&agent_kinds),
        );

        assert_eq!(provider_kinds(&snapshot), expected, "{label}");
    }
}

#[test]
fn provider_list_all_expands_remaining_in_usage_order() {
    let agents = vec![
        agent("claude", "c1", AgentStatus::Idle, 10),
        agent("codex", "x1", AgentStatus::Idle, 20),
        agent("pi", "p1", AgentStatus::Idle, 30),
    ];
    let spending = provider_sessions([("claude", 0, 0, 0), ("codex", 1, 1, 1), ("pi", 2, 2, 2)]);
    let mut snapshot = room(agents);
    snapshot.theme.display.provider_list = vec!["claude".to_owned(), "all".to_owned()];
    let snapshot = snapshot.with_provider_aggregates(
        &Default::default(),
        &BTreeMap::new(),
        &BTreeMap::new(),
        &spending,
        &shown(&["claude", "codex", "pi"]),
    );
    assert_eq!(provider_kinds(&snapshot), vec!["claude", "pi", "codex"]);
}

#[test]
fn recorded_spend_attaches_only_after_provider_discovery() {
    let snapshot = room(Vec::new());
    let mut by_provider: BTreeMap<crate::ids::LoginKey, SpendTally> = BTreeMap::new();
    by_provider.insert(
        provider_key("claude"),
        SpendTally {
            headline: SpendWindow {
                usd: 2.0,
                tokens: 100,
                ..Default::default()
            },
            year: SpendWindow {
                usd: 9.0,
                tokens: 900,
                ..Default::default()
            },
            ..Default::default()
        },
    );

    let spend_only = snapshot.clone().with_provider_aggregates(
        &Default::default(),
        &BTreeMap::new(),
        &BTreeMap::new(),
        &by_provider,
        &shown(&["claude"]),
    );
    assert!(
        spend_only.providers.is_empty(),
        "historical spend alone does not create the provider section"
    );

    let mut probed = BTreeMap::new();
    probed.insert(
        provider_key("claude"),
        AgentAccount {
            scope: Default::default(),
            plan: Some("max".to_owned()),
            account_id: None,
            metered: Some(true),
            version: None,
            sub_provider: None,
            credentials_updated_at_ms: None,
            profile_fingerprint: None,
            ..Default::default()
        },
    );
    let snapshot = snapshot.with_provider_aggregates(
        &Default::default(),
        &probed,
        &BTreeMap::new(),
        &by_provider,
        &shown(&["claude"]),
    );

    let claude = snapshot
        .providers
        .iter()
        .find(|panel| panel.kind == "claude")
        .expect("claude panel from probed account");
    assert_eq!(claude.spending.as_ref().unwrap().year.usd, 9.0);
}

#[test]
fn idle_provider_presence_requires_account_substance() {
    let panel_count = |account: AgentAccount,
                       spending: BTreeMap<crate::ids::LoginKey, SpendTally>| {
        let accounts = BTreeMap::from([(provider_key("kimi"), account)]);
        room(Vec::new())
            .with_provider_aggregates(
                &Default::default(),
                &accounts,
                &BTreeMap::new(),
                &spending,
                &shown(&["kimi"]),
            )
            .providers
            .len()
    };
    let credentials_only = AgentAccount {
        plan: Some("API Key".to_owned()),
        metered: Some(false),
        ..Default::default()
    };

    assert_eq!(panel_count(credentials_only.clone(), BTreeMap::new()), 0);
    assert_eq!(
        panel_count(
            credentials_only.clone(),
            provider_sessions([("kimi", 0, 0, 1)])
        ),
        1
    );
    assert_eq!(
        panel_count(
            AgentAccount {
                metered: Some(true),
                ..Default::default()
            },
            BTreeMap::new()
        ),
        1
    );
    assert_eq!(
        panel_count(
            AgentAccount {
                account_id: Some("octocat".to_owned()),
                ..Default::default()
            },
            BTreeMap::new()
        ),
        1
    );

    let accounts = BTreeMap::from([(provider_key("kimi"), credentials_only)]);
    let live = room(vec![agent("kimi", "k1", AgentStatus::Idle, 10)]).with_provider_aggregates(
        &Default::default(),
        &accounts,
        &BTreeMap::new(),
        &BTreeMap::new(),
        &shown(&["kimi"]),
    );
    assert_eq!(provider_kinds(&live), vec!["kimi"]);
}

#[test]
fn antigravity_account_stays_metered_before_and_after_quota_arrives() {
    let mut account = AgentAccount {
        plan: Some("Google AI Ultra".to_owned()),
        account_id: Some("user@example.com".to_owned()),
        metered: Some(true),
        ..Default::default()
    };
    let mut accounts = BTreeMap::from([(provider_key("antigravity"), account.clone())]);
    let initial = room(Vec::new()).with_provider_aggregates(
        &Default::default(),
        &accounts,
        &BTreeMap::new(),
        &BTreeMap::new(),
        &shown(&["antigravity"]),
    );
    let panel = initial.providers.first().expect("account-only panel");
    assert_eq!(panel.kind, "antigravity");
    assert!(panel.metered);
    assert!(panel.windows.is_empty());

    let now = initial.now;
    let agent = agent("antigravity", "agy-1", AgentStatus::Idle, 10).limits(vec![
        RateLimitWindow {
            used_percentage: Some(70),
            resets_at: now.checked_add(jiff::SignedDuration::from_hours(4)).ok(),
            duration_mins: Some(300),
            source: crate::agents::context::WindowSource::Authoritative,
            ..Default::default()
        },
        RateLimitWindow {
            used_percentage: Some(60),
            resets_at: now.checked_add(jiff::SignedDuration::from_hours(120)).ok(),
            duration_mins: Some(10_080),
            source: crate::agents::context::WindowSource::Authoritative,
            ..Default::default()
        },
    ]);
    account.plan = None;
    accounts.insert(provider_key("antigravity"), account);
    let mut with_quota = room(vec![agent]).with_provider_aggregates(
        &Default::default(),
        &accounts,
        &BTreeMap::new(),
        &BTreeMap::new(),
        &shown(&["antigravity"]),
    );
    with_quota.gather_live_windows(&BTreeMap::new());
    let panel = with_quota.providers.first().expect("live panel");
    assert!(panel.metered);
    assert_eq!(
        panel
            .windows
            .iter()
            .map(|window| (window.duration_mins, window.used_percentage))
            .collect::<Vec<_>>(),
        vec![(Some(300), Some(70)), (Some(10_080), Some(60))]
    );
}

#[test]
fn provider_active_sessions_count_bound_identity_panes_not_durable_rows() {
    let live = pane("%1", "agy", "/repo/main");
    let mut older = agent("antigravity", "conversation-old", AgentStatus::Success, 10)
        .worktree("/repo/main")
        .in_pane("%1");
    older.registered_at = Some(ago(120));
    let mut newer = agent("antigravity", "conversation-new", AgentStatus::Running, 20)
        .worktree("/repo/main")
        .in_pane("%1");
    newer.registered_at = Some(ago(60));
    let snapshot = room(vec![older, newer])
        .with_live_panes(vec![live])
        .with_provider_aggregates(
            &Default::default(),
            &BTreeMap::new(),
            &BTreeMap::new(),
            &BTreeMap::new(),
            &shown(&["antigravity"]),
        );
    let panel = snapshot
        .providers
        .iter()
        .find(|panel| panel.kind == "antigravity")
        .unwrap();
    assert_eq!(panel.active_sessions, 1);
    assert!(panel.spending.is_none());

    let accounts = BTreeMap::from([(
        provider_key("antigravity"),
        AgentAccount {
            metered: Some(true),
            ..Default::default()
        },
    )]);
    let mut identityless = room(Vec::new());
    identityless.wired_kinds = vec!["antigravity".to_owned()];
    let identityless = identityless
        .with_live_panes(vec![pane("%2", "agy", "/repo/main")])
        .with_provider_aggregates(
            &Default::default(),
            &accounts,
            &BTreeMap::new(),
            &BTreeMap::new(),
            &shown(&["antigravity"]),
        );
    assert_eq!(identityless.providers[0].active_sessions, 0);
}

#[test]
fn launched_child_counts_as_a_live_provider_session() {
    let parent = agent("claude", "root", AgentStatus::Running, 10)
        .worktree("/repo/main")
        .in_pane("%1");
    let mut child = agent("codex", "child", AgentStatus::Running, 20)
        .worktree("/repo/main")
        .in_pane("%2");
    child.parent_agent_id = Some(parent.agent_id.clone());
    child.parent_agent_kind = Some(parent.kind.clone());
    child.launch_depth = Some(1);
    let snapshot = room_with_agent_panes(vec![parent, child]).with_provider_aggregates(
        &Default::default(),
        &BTreeMap::new(),
        &BTreeMap::new(),
        &BTreeMap::new(),
        &shown(&["claude", "codex"]),
    );

    let codex = snapshot
        .providers
        .iter()
        .find(|panel| panel.kind == "codex")
        .expect("launched child's provider panel");
    assert_eq!(codex.active_sessions, 1);
}

#[test]
fn active_session_count_does_not_replace_real_provider_history() {
    let session = agent("claude", "c1", AgentStatus::Running, 10)
        .worktree("/repo/main")
        .in_pane("%1");
    let spending = BTreeMap::from([(
        provider_key("claude"),
        SpendTally {
            headline: SpendWindow {
                sessions: 12,
                tokens: 42_000,
                usd: 3.5,
                ..Default::default()
            },
            ..Default::default()
        },
    )]);
    let snapshot = room(vec![session])
        .with_live_panes(vec![pane("%1", "claude", "/repo/main")])
        .with_provider_aggregates(
            &Default::default(),
            &BTreeMap::new(),
            &BTreeMap::new(),
            &spending,
            &shown(&["claude"]),
        );
    let panel = &snapshot.providers[0];
    assert_eq!(panel.active_sessions, 1);
    assert_eq!(panel.spending.as_ref().unwrap().headline.sessions, 12);
    assert_eq!(panel.spending.as_ref().unwrap().headline.tokens, 42_000);
    assert_eq!(panel.spending.as_ref().unwrap().headline.usd, 3.5);
}

fn provider_sessions(
    entries: impl IntoIterator<Item = (&'static str, u32, u32, u32)>,
) -> BTreeMap<crate::ids::LoginKey, SpendTally> {
    entries
        .into_iter()
        .map(|(kind, week, month, year)| {
            (
                provider_key(kind),
                SpendTally {
                    week: SpendWindow {
                        sessions: week,
                        ..Default::default()
                    },
                    month: SpendWindow {
                        sessions: month,
                        ..Default::default()
                    },
                    year: SpendWindow {
                        sessions: year,
                        ..Default::default()
                    },
                    ..Default::default()
                },
            )
        })
        .collect()
}

fn provider_accounts(
    entries: impl IntoIterator<Item = (&'static str, u64)>,
) -> BTreeMap<crate::ids::LoginKey, AgentAccount> {
    entries
        .into_iter()
        .map(|(kind, credentials_updated_at_ms)| {
            (
                provider_key(kind),
                AgentAccount {
                    plan: Some("pro".to_owned()),
                    metered: Some(true),
                    credentials_updated_at_ms: Some(credentials_updated_at_ms),
                    ..Default::default()
                },
            )
        })
        .collect()
}

#[test]
fn fold_builds_a_block_only_for_each_passed_login() {
    let native = agent("claude", "native", AgentStatus::Idle, 10);
    let mut work = agent("claude", "work", AgentStatus::Idle, 20);
    work.login = Some("work".parse().unwrap());
    let probed = BTreeMap::from([(
        provider_key("claude"),
        AgentAccount {
            metered: Some(true),
            ..Default::default()
        },
    )]);
    let fold = |logins: &[&str]| {
        room_with_agent_panes(vec![native.clone(), work.clone()])
            .with_provider_aggregates(
                &Default::default(),
                &probed,
                &BTreeMap::new(),
                &BTreeMap::new(),
                &shown(logins),
            )
            .providers
            .into_iter()
            .map(|panel| (panel.product_name, panel.active_sessions))
            .collect::<Vec<_>>()
    };

    assert_eq!(
        fold(&["claude", "claude@work"]),
        [("Claude".to_owned(), 1), ("Claude · work".to_owned(), 1)]
    );
    assert_eq!(
        fold(&["claude@work"]),
        [("Claude · work".to_owned(), 1)],
        "a live session and a probed account outside the set earn no block"
    );
}

#[test]
fn a_login_outside_the_set_takes_no_cap_slot() {
    let mut team = agent("codex", "team", AgentStatus::Idle, 30);
    team.login = Some("team-1".parse().unwrap());
    let mut snapshot = room(vec![
        agent("claude", "c1", AgentStatus::Idle, 10),
        agent("codex", "old", AgentStatus::Idle, 20),
        team,
    ]);
    snapshot.theme.display.provider_tabs = crate::config::ProviderTabsMode::Never;
    snapshot.theme.display.max_provider_blocks = 2;
    let snapshot = snapshot.with_provider_aggregates(
        &Default::default(),
        &BTreeMap::new(),
        &BTreeMap::new(),
        &BTreeMap::new(),
        &shown(&["claude", "codex@team-1"]),
    );
    let names: Vec<_> = snapshot
        .providers
        .iter()
        .map(|panel| panel.product_name.as_str())
        .collect();
    assert_eq!(names, ["Claude", "Codex · team-1"]);
}

#[test]
fn panel_version_is_the_newest_reported_whichever_session_spoke_last() {
    let session = |id: &str, version: &str, observed_secs: i64| {
        let mut state = agent("claude", id, AgentStatus::Idle, 10);
        let mut context = crate::agents::AgentContext::new(
            "claude",
            jiff::Timestamp::from_second(observed_secs).unwrap(),
        );
        context.agent_version = Some(version.to_owned());
        state.context = Some(context);
        state
    };
    let probed = |version: &str| {
        BTreeMap::from([(
            provider_key("claude"),
            AgentAccount {
                version: Some(version.to_owned()),
                ..Default::default()
            },
        )])
    };
    let version = |sessions: Vec<AgentState>, probed: &BTreeMap<_, AgentAccount>| {
        let mut record = probed
            .get(&provider_key("claude"))
            .cloned()
            .unwrap_or_default();
        let mut stamps = crate::agents::account::AccountStamps::default();
        for context in sessions.iter().filter_map(|agent| agent.context.as_ref()) {
            let reading = AgentAccount {
                version: context.agent_version.clone(),
                ..Default::default()
            };
            let read_at_ms = context.observed_at.as_millisecond() as u64;
            crate::agents::account::merge_account_reading(
                &mut record,
                &mut stamps,
                &reading,
                read_at_ms,
                crate::agents::account::ReadingSource::Live,
            );
        }
        room(sessions)
            .with_provider_aggregates(
                &Default::default(),
                &BTreeMap::from([(provider_key("claude"), record)]),
                &BTreeMap::new(),
                &BTreeMap::new(),
                &shown(&["claude"]),
            )
            .providers[0]
            .version
            .clone()
    };

    for (old_at, new_at) in [(200, 100), (100, 200)] {
        assert_eq!(
            version(
                vec![
                    session("old", "2.1.99", old_at),
                    session("new", "2.1.100", new_at)
                ],
                &BTreeMap::new(),
            )
            .as_deref(),
            Some("2.1.100"),
            "old session observed at {old_at}, new at {new_at}"
        );
    }
    assert_eq!(
        version(vec![session("old", "2.1.99", 100)], &probed("2.1.100")).as_deref(),
        Some("2.1.100"),
        "a newer probed binary is not hidden by an older live session"
    );
    assert_eq!(
        version(
            vec![agent("claude", "silent", AgentStatus::Idle, 10)],
            &probed("2.1.99")
        )
        .as_deref(),
        Some("2.1.99")
    );
}

#[test]
fn provider_panel_value_states_cover_every_class_plan_fact_and_version_rule() {
    use crate::agents::{
        ExtraCredits, ProviderPanelValue, ResetCredits, ValueState, WalletBalance,
    };
    use crate::store::snapshot::{ProviderPlan, RedeemForecast};
    let now = jiff::Timestamp::UNIX_EPOCH;

    let all_classes = [
        ProviderPanelValue::Version,
        ProviderPanelValue::Plan,
        ProviderPanelValue::UsageWindows,
        ProviderPanelValue::Credits,
        ProviderPanelValue::SpendingStats,
        ProviderPanelValue::ResetForecast,
    ];
    let bare_panel = |kind: &str| {
        room(vec![agent(kind, "s1", AgentStatus::Idle, 10)])
            .with_provider_aggregates(
                &Default::default(),
                &BTreeMap::new(),
                &BTreeMap::new(),
                &BTreeMap::new(),
                &shown(&[kind]),
            )
            .providers
            .into_iter()
            .next()
            .expect("panel")
    };

    for kind in ["droid", "hermes", "kiro", "minimax", "muse", "qoder"] {
        let panel = bare_panel(kind);
        assert_eq!(
            all_classes.map(|class| panel.value_state(class, now)),
            [
                ValueState::Pending,
                ValueState::Unsupported,
                ValueState::Pending,
                ValueState::Pending,
                ValueState::Pending,
                ValueState::Pending,
            ],
            "absent panel {kind}"
        );
    }

    for kind in ["claude", "codex", "amp", "unknown-agent"] {
        let panel = bare_panel(kind);
        assert_eq!(
            all_classes.map(|class| panel.value_state(class, now)),
            [ValueState::Pending; 6],
            "absent panel {kind}"
        );
    }

    let mut overridden = bare_panel("droid");
    overridden.metered = true;
    overridden.version = Some("1.2.3".to_owned());
    overridden.plan = Some(ProviderPlan {
        tier: "pro".to_owned(),
        name: None,
    });
    overridden.windows = vec![RateLimitWindow {
        used_percentage: Some(30),
        duration_mins: Some(300),
        ..Default::default()
    }];
    overridden.extra_credits = Some(ExtraCredits::Unlimited);
    overridden.spending = Some(std::sync::Arc::new(SpendTally::default()));
    overridden.redeem_forecast = Some(RedeemForecast::Armed);
    assert_eq!(
        all_classes.map(|class| overridden.value_state(class, now)),
        [ValueState::Reported; 6],
        "stored values override unsupported"
    );

    let mut placeholder_windows = bare_panel("claude");
    placeholder_windows.metered = true;
    assert_eq!(placeholder_windows.window_placeholders, ["5h", "7d"]);
    assert_eq!(
        placeholder_windows.value_state(ProviderPanelValue::UsageWindows, now),
        ValueState::Pending
    );
    placeholder_windows.windows = vec![RateLimitWindow {
        duration_mins: Some(300),
        used_percentage: None,
        lifted: false,
        ..Default::default()
    }];
    assert_eq!(
        placeholder_windows.value_state(ProviderPanelValue::UsageWindows, now),
        ValueState::Pending
    );
    placeholder_windows.windows[0].lifted = true;
    assert_eq!(
        placeholder_windows.value_state(ProviderPanelValue::UsageWindows, now),
        ValueState::Reported
    );

    let mut unmetered_with_windows = bare_panel("claude");
    unmetered_with_windows.metered = false;
    unmetered_with_windows.windows = vec![RateLimitWindow {
        duration_mins: Some(300),
        used_percentage: Some(30),
        lifted: false,
        ..Default::default()
    }];
    assert_eq!(
        unmetered_with_windows.value_state(ProviderPanelValue::UsageWindows, now),
        ValueState::Pending
    );

    let mut lifted_and_unknown = bare_panel("claude");
    lifted_and_unknown.metered = true;
    lifted_and_unknown.windows = vec![
        RateLimitWindow {
            duration_mins: Some(300),
            used_percentage: None,
            lifted: true,
            ..Default::default()
        },
        RateLimitWindow {
            duration_mins: Some(10_080),
            used_percentage: None,
            lifted: false,
            ..Default::default()
        },
    ];
    assert_eq!(
        lifted_and_unknown.value_state(ProviderPanelValue::UsageWindows, now),
        ValueState::Pending
    );

    let mut credits = bare_panel("claude");
    credits.extra_credits = Some(ExtraCredits::known(None, None, None));
    assert_eq!(
        credits.value_state(ProviderPanelValue::Credits, now),
        ValueState::Pending
    );
    credits.extra_credits = Some(ExtraCredits::known(None, None, Some(50.0)));
    assert_eq!(
        credits.value_state(ProviderPanelValue::Credits, now),
        ValueState::Pending
    );
    credits.extra_credits = Some(ExtraCredits::known(Some(12.0), None, None));
    assert_eq!(
        credits.value_state(ProviderPanelValue::Credits, now),
        ValueState::Reported
    );
    credits.extra_credits = Some(ExtraCredits::Disabled);
    assert_eq!(
        credits.value_state(ProviderPanelValue::Credits, now),
        ValueState::Reported
    );
    credits.extra_credits = None;
    credits.reset_credits = Some(ResetCredits {
        count: 0,
        soonest_expiry: None,
        expiries: Vec::new(),
        effect: crate::agents::credits::RedeemEffect::RestartsWindow,
        grants: Vec::new(),
    });
    assert_eq!(
        credits.value_state(ProviderPanelValue::Credits, now),
        ValueState::Pending
    );
    credits.reset_credits.as_mut().unwrap().count = 1;
    assert_eq!(
        credits.value_state(ProviderPanelValue::Credits, now),
        ValueState::Reported
    );
    credits.reset_credits = None;
    credits.balance = Some(Vec::new());
    assert_eq!(
        credits.value_state(ProviderPanelValue::Credits, now),
        ValueState::Pending
    );
    credits.balance = Some(vec![WalletBalance {
        currency: "USD".to_owned(),
        amount: 10.0,
        bonus: None,
    }]);
    assert_eq!(
        credits.value_state(ProviderPanelValue::Credits, now),
        ValueState::Reported
    );

    for kind in ["droid", "claude"] {
        let expected_plan = bare_panel(kind).value_state(ProviderPanelValue::Plan, now);
        for version in [None, Some("0.0.1"), Some("99.99.99"), Some("dev-build")] {
            let mut panel = bare_panel(kind);
            panel.version = version.map(str::to_owned);
            assert_eq!(
                panel.value_state(ProviderPanelValue::Plan, now),
                expected_plan,
                "{kind} version={version:?}"
            );
        }
    }

    let _plugins = crate::agents::registry::overlay_standard_test_plugins();
    let mut plugin_panel = bare_panel("minimalbot");
    assert_eq!(
        plugin_panel.value_state(ProviderPanelValue::Plan, now),
        ValueState::Pending
    );
    plugin_panel.plan = Some(ProviderPlan {
        tier: "pro".to_owned(),
        name: None,
    });
    assert_eq!(
        plugin_panel.value_state(ProviderPanelValue::Plan, now),
        ValueState::Reported
    );
}
