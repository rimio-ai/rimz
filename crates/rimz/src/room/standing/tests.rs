use super::*;
use crate::agents::{AgentState, AgentStatus};
use crate::trust::{
    HeldItemRefusal, ItemId, ItemKind, ItemState, ProjectLoginEntry, ProjectLogins,
};

fn kind(value: &str) -> AgentKind {
    AgentKind::new_unchecked(value)
}

fn name(value: &str) -> LoginName {
    value.parse().expect("login name")
}

fn logins(pairs: &[(&str, &str)]) -> RoomLogins {
    pairs
        .iter()
        .map(|(kind_name, login)| (kind(kind_name), name(login)))
        .collect()
}

fn standing(
    recorded: Option<RoomLogins>,
    project: ProjectLogins,
    machine: RoomLogins,
) -> AccountStanding {
    let config = MachineConfig {
        accounts: toml::from_str("[claude.work]\nhome = \"/srv/claude-work\"\n[codex.team]\nhome = \"/srv/codex-team\"\n").unwrap(),
        ..Default::default()
    };
    let config = MachineConfig {
        accounts: crate::config::AccountsConfig {
            use_accounts: machine.clone(),
            ..config.accounts
        },
        ..config
    };
    AccountStanding {
        accounts: Ok(crate::agents::RoomAccounts::from_layers(
            &recorded.unwrap_or_default(),
            project,
            &config,
        )),
        machine,
    }
}

fn applied(project: &RoomLogins) -> ProjectLogins {
    ProjectLogins::from_applied(project.clone())
}

fn held_project(providers: &[(&str, ItemState)]) -> ProjectLogins {
    ProjectLogins {
        entries: providers
            .iter()
            .map(|(provider, state)| {
                (
                    kind(provider),
                    ProjectLoginEntry::Held(HeldItemRefusal::direct(
                        ItemId::new(ItemKind::Account, *provider),
                        *state,
                        None,
                        None,
                    )),
                )
            })
            .collect(),
        warning: None,
    }
}

#[test]
fn active_account_follows_recorded_then_project_then_machine() {
    let layers = [
        logins(&[]),
        logins(&[("claude", "work")]),
        logins(&[("claude", "default")]),
        logins(&[("codex", "team")]),
        logins(&[("claude", "work"), ("codex", "team")]),
    ];
    let mut compared = 0;
    for recorded in std::iter::once(None).chain(layers.iter().cloned().map(Some)) {
        for project in &layers {
            for machine in &layers {
                let standing = standing(recorded.clone(), applied(project), machine.clone());
                for kind_name in ["claude", "codex"] {
                    let kind = kind(kind_name);
                    assert_eq!(
                        standing.active(&kind),
                        Some(
                            recorded
                                .as_ref()
                                .and_then(|recorded| recorded.get(&kind))
                                .or_else(|| project.get(&kind))
                                .or_else(|| machine.get(&kind))
                                .cloned()
                                .unwrap_or_default()
                        ),
                        "{kind} under recorded {recorded:?}, project {project:?}, machine {machine:?}"
                    );
                    compared += 1;
                }
            }
        }
    }
    assert_eq!(compared, 6 * 5 * 5 * 2);
}

#[test]
fn scopes_join_coinciding_layers_in_order_and_default_fills_unnamed_ones() {
    let claude = kind("claude");
    let default = LoginName::default_login();
    let unnamed = standing(None, ProjectLogins::default(), RoomLogins::new());
    assert_eq!(unnamed.scopes(&claude, &default).label(), "new rooms");
    assert!(unnamed.scopes(&claude, &default).contains(Scope::NewRooms));
    assert_eq!(unnamed.scopes(&claude, &name("work")).label(), "-");
    assert!(
        !unnamed
            .scopes(&claude, &name("work"))
            .contains(Scope::NewRooms)
    );

    let everywhere = standing(
        Some(logins(&[("claude", "work")])),
        ProjectLogins::from_applied(logins(&[("claude", "work")])),
        logins(&[("claude", "work")]),
    );
    let scopes = everywhere.scopes(&claude, &name("work"));
    assert_eq!(scopes.label(), "this room, this project, new rooms");
    assert_eq!(
        serde_json::to_value(&scopes).unwrap(),
        serde_json::json!(["this_room", "this_project", "new_rooms"])
    );
    assert_eq!(everywhere.scopes(&claude, &default).label(), "-");

    let other_kind_recorded = standing(
        Some(logins(&[("codex", "team")])),
        ProjectLogins::default(),
        logins(&[("claude", "work")]),
    );
    assert_eq!(other_kind_recorded.scopes(&claude, &default).label(), "-");
    assert_eq!(
        other_kind_recorded.scopes(&claude, &name("work")).label(),
        "new rooms"
    );
}

#[test]
fn held_project_account_blocks_only_its_provider_unless_pinned() {
    let claude = kind("claude");
    let codex = kind("codex");
    let blocked = standing(
        None,
        held_project(&[("claude", ItemState::New)]),
        logins(&[("claude", "work")]),
    );
    assert_eq!(blocked.active(&claude), None);
    assert_eq!(blocked.deciding(&claude), None);
    assert_eq!(blocked.active(&codex), Some(LoginName::default_login()));
    assert_eq!(blocked.deciding(&codex), Some(Deciding::Machine));
    let warning = blocked.blocked().expect("a held project account warns");
    assert!(
        warning.contains("rimz trust grant account:claude"),
        "{warning}"
    );
    assert_eq!(blocked.scopes(&claude, &name("work")).label(), "new rooms");

    let recorded = standing(
        Some(logins(&[("claude", "work")])),
        held_project(&[
            ("claude", ItemState::Changed),
            ("codex", ItemState::Changed),
        ]),
        RoomLogins::new(),
    );
    assert_eq!(recorded.active(&claude), Some(name("work")));
    assert_eq!(recorded.deciding(&claude), Some(Deciding::Room));
    assert_eq!(recorded.active(&codex), None);
    let warning = recorded.blocked().expect("held codex warns");
    assert!(
        warning.contains("changed") && warning.contains("rimz trust grant account:codex"),
        "{warning}"
    );
}

#[test]
fn an_undeclared_selection_at_any_layer_leaves_its_kind_without_an_active_account() {
    let claude = kind("claude");
    let gone = logins(&[("claude", "gone")]);
    for (layer, standing) in [
        (
            "room",
            standing(
                Some(gone.clone()),
                ProjectLogins::default(),
                RoomLogins::new(),
            ),
        ),
        (
            "project",
            standing(
                None,
                ProjectLogins::from_applied(gone.clone()),
                RoomLogins::new(),
            ),
        ),
        (
            "machine",
            standing(None, ProjectLogins::default(), gone.clone()),
        ),
    ] {
        assert_eq!(standing.active(&claude), None, "{layer}");
        assert_eq!(standing.deciding(&claude), None, "{layer}");
        assert_ne!(
            standing.scopes(&claude, &name("gone")).label(),
            "-",
            "{layer}"
        );
        assert_eq!(
            standing.active(&kind("codex")),
            Some(LoginName::default_login()),
            "{layer}: other kinds still resolve"
        );
    }
}

#[test]
fn an_unread_position_has_no_active_account_but_keeps_machine_scopes() {
    let machine = MachineConfig {
        accounts: toml::from_str("[claude.work]\nhome = \"/srv/w\"\n[use]\nclaude = \"work\"\n")
            .unwrap(),
        ..Default::default()
    };
    let unread = AccountStanding::unread(&machine, "no room record".to_owned());
    for kind_name in ["claude", "codex"] {
        assert_eq!(unread.active(&kind(kind_name)), None);
        assert_eq!(unread.deciding(&kind(kind_name)), None);
        assert_eq!(
            unread.selection(&LoginKey {
                kind: kind(kind_name),
                name: name("default"),
            }),
            AccountSelection {
                active: false,
                active_source: None,
                active_error: Some("no room record".to_owned()),
            }
        );
    }
    assert_eq!(
        unread.scopes(&kind("claude"), &name("work")).label(),
        "new rooms"
    );
    assert_eq!(unread.blocked(), None);
    assert_eq!(
        AccountStanding::machine_only(&machine).active(&kind("claude")),
        Some(name("work"))
    );
}

#[test]
fn deciding_layer_names_who_moves_the_active_account() {
    let claude = kind("claude");
    let project = standing(
        None,
        ProjectLogins::from_applied(logins(&[("codex", "team")])),
        RoomLogins::new(),
    );
    assert_eq!(project.deciding(&kind("codex")), Some(Deciding::Project));
    assert_eq!(project.deciding(&claude), Some(Deciding::Machine));
    let mixed = standing(
        Some(logins(&[("codex", "default")])),
        ProjectLogins::default(),
        logins(&[("claude", "work")]),
    );
    assert_eq!(mixed.active(&claude), Some(name("work")));
    assert_eq!(mixed.deciding(&claude), Some(Deciding::Machine));
    assert_eq!(mixed.deciding(&kind("codex")), Some(Deciding::Room));
}

#[cfg(unix)]
#[test]
fn the_agents_column_is_the_refusal_count_with_nothing_launching() {
    use crate::pane::{RuntimeOwner, RuntimeOwnerKind};
    let agent = |login: Option<&str>| {
        let mut agent = AgentState::seed(
            kind("codex"),
            "root".into(),
            AgentStatus::Idle,
            jiff::Timestamp::UNIX_EPOCH,
        );
        agent.login = login.map(name);
        agent.pane = Some(crate::pane::PaneRef::from_id(
            crate::ids::PaneId::from_parts(crate::MuxName::Tmux, "%1"),
        ));
        agent
    };
    let mut paneless = agent(Some("team"));
    paneless.pane = None;
    let mut dead_owner = agent(Some("team"));
    dead_owner.runtime_owner = Some(RuntimeOwner::new(
        RuntimeOwnerKind::Agent,
        "root",
        u32::MAX,
        None,
    ));
    let mut ended = agent(Some("team"));
    ended.ended_at = Some(jiff::Timestamp::UNIX_EPOCH);
    let mut native_child = agent(Some("team"));
    native_child.parent_agent_id = Some("root".into());
    // A remote conversation the account's daemon serves: its owner lives and
    // it has no pane, so the daemon's own record speaks for it.
    let mut daemon_session = agent(Some("team"));
    daemon_session.pane = None;
    daemon_session.runtime_owner = Some(crate::store::runtime::current_process_owner(
        RuntimeOwnerKind::Daemon,
        "root",
    ));
    let room = [
        agent(Some("team")),
        agent(None),
        paneless,
        dead_owner,
        ended,
        native_child,
        daemon_session,
    ];
    let other_room = [agent(Some("team"))];

    let mut counts = BTreeMap::new();
    let ws1 = crate::ids::WorkspaceId::parse("ws_000000000000000000000001").unwrap();
    let ws2 = crate::ids::WorkspaceId::parse("ws_000000000000000000000002").unwrap();
    let now = jiff::Timestamp::UNIX_EPOCH;
    count_live_logins(&mut counts, &ws1, &room, &[], now);
    count_live_logins(&mut counts, &ws2, &other_room, &[], now);
    let team = LoginKey::new(kind("codex"), name("team"));
    let native = LoginKey::new(kind("codex"), LoginName::default_login());
    let totals: BTreeMap<_, _> = counts
        .iter()
        .map(|(account, live)| (account.clone(), live.counts.total()))
        .collect();
    assert_eq!(
        totals,
        BTreeMap::from([(native.clone(), 1), (team.clone(), 2)])
    );
    for (account, column) in totals {
        let refusal: usize = [&room[..], &other_room[..]]
            .iter()
            .map(|agents| count_others_on(agents, &account, &[]))
            .sum();
        assert_eq!(column, refusal);
    }
}

#[cfg(unix)]
#[test]
fn the_agents_column_splits_into_disjoint_states() {
    use crate::pane::{RuntimeOwner, RuntimeOwnerKind};
    let agent = |id: &str, status: AgentStatus| {
        let mut agent = AgentState::seed(
            kind("claude"),
            id.into(),
            status,
            jiff::Timestamp::UNIX_EPOCH,
        );
        agent.login = Some(name("team"));
        agent.pane = Some(crate::pane::PaneRef::from_id(
            crate::ids::PaneId::from_parts(crate::MuxName::Tmux, "%1"),
        ));
        agent
    };
    let mut native_child = agent("child", AgentStatus::Running);
    native_child.parent_agent_id = Some("running".into());
    let mut dead_owner = agent("dead", AgentStatus::Waiting);
    dead_owner.runtime_owner = Some(RuntimeOwner::new(
        RuntimeOwnerKind::Agent,
        "dead",
        u32::MAX,
        None,
    ));
    let room = [
        agent("running", AgentStatus::Running),
        agent("paused", AgentStatus::Paused),
        agent("waiting", AgentStatus::Waiting),
        agent("idle", AgentStatus::Idle),
        agent("done", AgentStatus::Success),
        agent("hibernated", AgentStatus::Idle),
        native_child,
        dead_owner,
    ];
    let hibernated = crate::store::hibernate::Entry {
        kind: kind("claude"),
        agent_id: "hibernated".into(),
        pane_id: "tmux:%1".parse().unwrap(),
        since: jiff::Timestamp::UNIX_EPOCH,
        reclaimed_bytes: 0,
        wake_error: None,
        wake_retry: None,
        restart: None,
        stage: crate::store::hibernate::Stage::Hibernating,
        wrapper_pid: None,
        wrapper_start: None,
    };
    let mut other = hibernated.clone();
    other.kind = kind("codex");
    other.agent_id = "running".into();

    let mut counts = BTreeMap::new();
    let ws = crate::ids::WorkspaceId::parse("ws_000000000000000000000001").unwrap();
    count_live_logins(
        &mut counts,
        &ws,
        &room,
        &[hibernated, other],
        jiff::Timestamp::UNIX_EPOCH,
    );
    let states = counts[&LoginKey::new(kind("claude"), name("team"))].counts;
    assert_eq!(
        states,
        AgentStateCounts {
            running: 2,
            waiting: 1,
            idle: 2,
            hibernated: 1,
        }
    );
    assert_eq!(states.total(), 6);
}

#[test]
fn an_account_counts_its_other_live_agents_and_never_the_one_launching() {
    let agent = |id: &str, login: Option<&str>| {
        let mut agent = AgentState::seed(
            kind("codex"),
            id.into(),
            AgentStatus::Idle,
            jiff::Timestamp::UNIX_EPOCH,
        );
        agent.login = login.map(name);
        agent
    };
    let mut ended = agent("ended", Some("team"));
    ended.ended_at = Some(jiff::Timestamp::UNIX_EPOCH);
    let agents = [
        agent("launching", Some("team")),
        agent("peer", Some("team")),
        agent("native", None),
        ended,
    ];
    let team = LoginKey::new(kind("codex"), name("team"));
    // A seat of the same batch, or a row a rebirth recovered: no pane, so no
    // provider that could be writing.
    assert_eq!(count_others_on(&agents, &team, &[]), 0);
    let agents = agents.map(|mut agent| {
        agent.pane = Some(crate::pane::PaneRef::from_id(
            crate::ids::PaneId::from_parts(crate::MuxName::Tmux, "%1"),
        ));
        agent
    });
    assert_eq!(count_others_on(&agents, &team, &[]), 2);
    assert_eq!(count_others_on(&agents, &team, &["launching".into()]), 1);
    assert_eq!(
        count_others_on(&agents, &team, &["launching".into(), "peer".into()]),
        0
    );
    assert_eq!(
        count_others_on(&agents, &LoginKey::new(kind("claude"), name("team")), &[]),
        0
    );
}

#[cfg(unix)]
#[test]
fn an_account_stops_counting_a_row_whose_owner_process_is_dead() {
    use crate::pane::{RuntimeOwner, RuntimeOwnerKind};
    let agent = |owner: Option<RuntimeOwner>| {
        let mut agent = AgentState::seed(
            kind("codex"),
            "peer".into(),
            AgentStatus::Idle,
            jiff::Timestamp::UNIX_EPOCH,
        );
        agent.login = Some(name("team"));
        agent.pane = Some(crate::pane::PaneRef::from_id(
            crate::ids::PaneId::from_parts(crate::MuxName::Tmux, "%1"),
        ));
        agent.runtime_owner = owner;
        agent
    };
    let team = LoginKey::new(kind("codex"), name("team"));
    let count = |owner| count_others_on(&[agent(owner)], &team, &[]);
    // A launch that failed after its pane was bound, or a wrapper killed
    // outright: the row is not ended, and nothing behind it can write.
    let dead = RuntimeOwner::new(RuntimeOwnerKind::Agent, "peer", u32::MAX, None);
    assert_eq!(count(Some(dead)), 0);
    let live = crate::store::runtime::current_process_owner(RuntimeOwnerKind::Agent, "peer");
    assert_eq!(count(Some(live)), 1);
    assert_eq!(count(None), 1);
}

#[cfg(unix)]
#[test]
fn awake_agents_match_non_hibernated_counts_sorted_newest_first() {
    let make = |id: &str, label: Option<&str>, status: AgentStatus, secs: i64| {
        let mut agent = AgentState::seed(
            kind("claude"),
            id.into(),
            status,
            jiff::Timestamp::from_second(secs).unwrap(),
        );
        agent.name = label.map(str::to_owned);
        agent.login = Some(name("team"));
        agent.pane = Some(crate::pane::PaneRef::from_id(
            crate::ids::PaneId::from_parts(crate::MuxName::Tmux, "%1"),
        ));
        agent
    };
    let room_a = [
        make("older-idle", None, AgentStatus::Idle, 100),
        make("paused-mid", Some("fixer"), AgentStatus::Paused, 200),
        make("hibernated-newest", Some("sleeper"), AgentStatus::Idle, 999),
    ];
    let room_b = [
        make(
            "newest-waiting",
            Some("reviewer"),
            AgentStatus::Waiting,
            300,
        ),
        make("running-early", Some("coder"), AgentStatus::Running, 150),
    ];
    let hibernated = crate::store::hibernate::Entry {
        kind: kind("claude"),
        agent_id: "hibernated-newest".into(),
        pane_id: "tmux:%1".parse().unwrap(),
        since: jiff::Timestamp::UNIX_EPOCH,
        reclaimed_bytes: 0,
        wake_error: None,
        wake_retry: None,
        restart: None,
        stage: crate::store::hibernate::Stage::Hibernating,
        wrapper_pid: None,
        wrapper_start: None,
    };
    let ws_a = crate::ids::WorkspaceId::parse("ws_00000000000000000000000a").unwrap();
    let ws_b = crate::ids::WorkspaceId::parse("ws_00000000000000000000000b").unwrap();
    let now = jiff::Timestamp::from_second(500).unwrap();
    let mut by_login = BTreeMap::new();
    count_live_logins(&mut by_login, &ws_a, &room_a, &[hibernated], now);
    count_live_logins(&mut by_login, &ws_b, &room_b, &[], now);
    sort_awake_agents(&mut by_login);

    let team = &by_login[&LoginKey::new(kind("claude"), name("team"))];
    assert_eq!(
        team.counts,
        AgentStateCounts {
            running: 2,
            waiting: 1,
            idle: 1,
            hibernated: 1,
        }
    );
    assert_eq!(
        team.awake.len(),
        team.counts.running + team.counts.waiting + team.counts.idle
    );
    assert_eq!(
        team.awake,
        vec![
            AwakeAgent {
                id: "newest-waiting".into(),
                name: Some("reviewer".to_owned()),
                workspace_id: ws_b.clone(),
                state: AwakeAgentState::Waiting,
                last_activity: jiff::Timestamp::from_second(300).unwrap(),
            },
            AwakeAgent {
                id: "paused-mid".into(),
                name: Some("fixer".to_owned()),
                workspace_id: ws_a.clone(),
                state: AwakeAgentState::Running,
                last_activity: jiff::Timestamp::from_second(200).unwrap(),
            },
            AwakeAgent {
                id: "running-early".into(),
                name: Some("coder".to_owned()),
                workspace_id: ws_b,
                state: AwakeAgentState::Running,
                last_activity: jiff::Timestamp::from_second(150).unwrap(),
            },
            AwakeAgent {
                id: "older-idle".into(),
                name: None,
                workspace_id: ws_a,
                state: AwakeAgentState::Idle,
                last_activity: jiff::Timestamp::from_second(100).unwrap(),
            },
        ]
    );
}

#[cfg(unix)]
#[test]
fn known_rooms_fold_into_account_agents_and_an_unreadable_room_fails_the_walk() {
    let home = tempfile::tempdir().unwrap();
    let runtime_home = home.path().join("run");
    let room = |dir: &str| {
        let repo = home.path().join(dir);
        std::fs::create_dir_all(&repo).unwrap();
        let workspace = crate::workspace::WorkspaceResolver::resolve(&repo, None).unwrap();
        let paths = StatePaths::under(workspace.workspace_id.clone(), home.path()).unwrap();
        std::fs::create_dir_all(&paths.root).unwrap();
        crate::workspace::record::write(
            &paths,
            &crate::workspace::record::WorkspaceRecord::from_resolved(&workspace),
        )
        .unwrap();
        let runtime = RuntimePaths::for_state_under(&paths, &runtime_home);
        let store = Store::open(paths.clone(), runtime).unwrap();
        (workspace, paths, store)
    };
    let register = |store: &Store, id: &str| {
        let mut observation = crate::agents::AgentLifecycleObservation::new(
            Some(id.into()),
            crate::agents::LifecycleSignal::Registered,
        );
        observation.launch.login = Some(name("team"));
        observation.pane_id = Some(crate::ids::PaneId::from_parts(crate::MuxName::Tmux, "%1"));
        store
            .append_event(&crate::store::event::EventEnvelope::agent_lifecycle(
                store.paths().workspace_id.clone(),
                "rimz-test",
                "claude",
                "SessionStart",
                &observation,
            ))
            .unwrap();
    };
    let now = jiff::Timestamp::now();

    let (_, busy, busy_store) = room("busy");
    register(&busy_store, "awake");
    register(&busy_store, "hibernated");
    crate::store::hibernate::record(
        &busy,
        crate::store::hibernate::Entry {
            kind: kind("claude"),
            agent_id: "hibernated".into(),
            pane_id: "tmux:%1".parse().unwrap(),
            since: jiff::Timestamp::UNIX_EPOCH,
            reclaimed_bytes: 0,
            wake_error: None,
            wake_retry: None,
            restart: None,
            stage: crate::store::hibernate::Stage::Hibernating,
            wrapper_pid: None,
            wrapper_start: None,
        },
    )
    .unwrap();
    let by_login = known_agents_by_login_under(home.path(), &runtime_home, now).unwrap();
    let team = &by_login[&LoginKey::new(kind("claude"), name("team"))];
    assert_eq!(
        team.counts,
        AgentStateCounts {
            running: 0,
            waiting: 0,
            idle: 1,
            hibernated: 1,
        },
        "{by_login:#?}"
    );
    assert_eq!(
        team.awake
            .iter()
            .map(|agent| (agent.id.as_str(), &agent.workspace_id, agent.state))
            .collect::<Vec<_>>(),
        vec![("awake", &busy.workspace_id, AwakeAgentState::Idle)]
    );

    let (broken, broken_paths, _broken_store) = room("broken");
    let _ = std::fs::remove_file(&broken_paths.events_log);
    std::fs::create_dir_all(&broken_paths.events_log).unwrap();
    let error = known_agents_by_login_under(home.path(), &runtime_home, now).unwrap_err();
    assert!(
        matches!(
            &error,
            crate::room::LiveRoomErr::KnownRoomAgents { session_name, project_root, .. }
                if *session_name == broken.session_name && *project_root == broken.project_root
        ),
        "{error}"
    );
}
