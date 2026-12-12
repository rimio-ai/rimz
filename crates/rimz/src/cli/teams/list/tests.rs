use super::*;
use rimz::agents::AgentStatus;
use rimz::config::RoleBinding;

#[test]
fn role_mode_reports_show_kind_defaults_and_mappings_even_with_invalid_peers() {
    for (kind, expected) in [
        ("claude", "auto"),
        ("codex", "auto"),
        ("opencode", "auto"),
        ("pi", "yolo"),
    ] {
        for broken in [false, true] {
            let profiles: ProfilesConfig = serde_json::from_value(serde_json::json!({
                "worker": {"agent": kind}
            }))
            .unwrap();
            let mut team: Team =
                toml::from_str("leader = 'lead'\nroles = [{role = 'lead', profile = 'worker'}]")
                    .unwrap();
            if broken {
                let mut ghost = team.roles[0].clone();
                ghost.role = "ghost".into();
                ghost.profile = "missing".into();
                team.roles.push(ghost);
            }
            let report = definition_report(
                "pair",
                &team,
                &profiles,
                &CommandsConfig::default(),
                None,
                Vec::new(),
            );
            assert_eq!(
                report.roles[0].mode.as_deref(),
                Some(expected),
                "{kind} {broken}"
            );
            assert_eq!(report.valid, !broken, "{kind} {broken}: {:?}", report.error);
        }
    }
}

#[test]
fn role_mode_reports_show_yolo_transport_for_auto_approve_group_kinds() {
    let mut actual = Vec::new();
    let mut expected = Vec::new();
    for (kind, mode_label) in [
        ("claude", "auto-approve"),
        ("pi", "yolo"),
        ("opencode", "yolo"),
        ("kiro", "yolo"),
        ("deepseek", "yolo"),
        ("codex", "auto"),
        ("droid", "auto"),
    ] {
        for broken in [false, true] {
            let profiles: ProfilesConfig = serde_json::from_value(serde_json::json!({
                "worker": {"agent": kind, "mode": "auto-approve"}
            }))
            .unwrap();
            let mut team: Team =
                toml::from_str("leader = 'lead'\nroles = [{role = 'lead', profile = 'worker'}]")
                    .unwrap();
            if broken {
                let mut ghost = team.roles[0].clone();
                ghost.role = "ghost".into();
                ghost.profile = "missing".into();
                team.roles.push(ghost);
            }
            let report = definition_report(
                "pair",
                &team,
                &profiles,
                &CommandsConfig::default(),
                None,
                Vec::new(),
            );
            actual.push((kind, broken, report.roles[0].mode.clone()));
            expected.push((kind, broken, Some(mode_label.to_owned())));
        }
    }
    assert_eq!(actual, expected);
}

#[test]
fn keep_warm_reports_use_resolved_role_over_team_fields() {
    let team: Team = toml::from_str("keep-warm = {max = '6h', while = 'team.stage!=Done'}\nleader = 'lead'\nroles = [{role = 'lead', profile = 'claude'}, {role = 'helper', profile = 'claude', keep-warm = {max = 'off'}}, {role = 'cold', profile = 'claude', keep-warm = 'off'}]").unwrap();
    let report = definition_report(
        "mill",
        &team,
        &ProfilesConfig::default(),
        &CommandsConfig::default(),
        None,
        Vec::new(),
    );
    let roles = serde_json::to_value(report.roles).unwrap();
    assert_eq!(
        roles[0]["keep_warm"],
        serde_json::json!({"max": "6h", "while": "team.stage!=Done"})
    );
    assert_eq!(
        roles[1]["keep_warm"],
        serde_json::json!({"max": null, "while": "team.stage!=Done"})
    );
    assert!(roles[2].get("keep_warm").is_none());

    let layout_team: Team =
        toml::from_str("keep-warm = '2h'\nleader = 'claude'\nlayout = 'claude,codex'\nroles = []")
            .unwrap();
    let report = definition_report(
        "peer",
        &layout_team,
        &ProfilesConfig::default(),
        &CommandsConfig::default(),
        None,
        Vec::new(),
    );
    assert!(report.valid, "{:?}", report.error);
    assert_eq!(report.roles.len(), 2);
    let roles = serde_json::to_value(report.roles).unwrap();
    for role in roles.as_array().unwrap() {
        assert_eq!(
            role["keep_warm"],
            serde_json::json!({"max": "2h", "while": null}),
            "layout cell must report the team default"
        );
    }
}

#[test]
fn a_team_report_names_only_the_stored_leader() {
    let report = |team: &str| {
        let team: Team = toml::from_str(team).unwrap();
        let report = definition_report(
            "pair",
            &team,
            &ProfilesConfig::default(),
            &CommandsConfig::default(),
            None,
            Vec::new(),
        );
        (report.leader, report.valid, report.error)
    };
    assert_eq!(
        report("leader = 'codex'\nlayout = 'claude,codex'"),
        (Some("codex".to_owned()), true, None)
    );
    // Raw un-loaded teams with `leader: None` do not synthesize a fallback in `definition_report`.
    for leaderless in [
        "layout = 'claude,codex'",
        "roles = [{ role = 'planner', profile = 'claude' }]",
    ] {
        assert_eq!(report(leaderless), (None, true, None), "{leaderless}");
    }
}

#[test]
fn tier_role_reports_keep_concrete_models_and_show_fallback() {
    let mut profile: rimz::config::Profile = toml::from_str("agent = 'claude'").unwrap();
    profile.model = Some("fable".into());
    profile.model_tier = Some(rimz::config::tiers::TierProvenance {
        tier: rimz::config::tiers::ModelTier::Senior,
        fell_back: true,
    });
    let profiles = ProfilesConfig::from(BTreeMap::from([("planner".into(), profile)]));
    let mut team = team();
    team.roles[0].profile = "planner".into();
    team.roles[0].model = None;
    let report = definition_report(
        "forge",
        &team,
        &profiles,
        &Default::default(),
        None,
        Vec::new(),
    );
    let json = serde_json::to_value(&report).unwrap();
    assert_eq!(json["roles"][0]["tier"], "senior");
    assert_eq!(json["roles"][0]["model"], "fable");
    assert_eq!(json["roles"][0]["tier_fallback"], true);
    assert!(json["roles"][0].get("fast").is_none());
    team.roles[0].fast = Some(rimz::agents::Toggle::On);
    let report = definition_report(
        "forge",
        &team,
        &profiles,
        &Default::default(),
        None,
        Vec::new(),
    );
    let json = serde_json::to_value(&report).unwrap();
    assert_eq!(json["roles"][0]["fast"], true);
}

#[test]
fn unresolved_role_reports_the_profile_fast_field() {
    // A second role on a missing profile keeps the layout from compiling, so
    // the report falls back to resolving each role's profile on its own.
    let profile: rimz::config::Profile = toml::from_str("agent = 'codex'\nfast = true").unwrap();
    let profiles = ProfilesConfig::from(BTreeMap::from([("coder".into(), profile)]));
    let mut team = team();
    team.roles[0].profile = "coder".into();
    let mut broken = team.roles[0].clone();
    broken.role = "ghost".into();
    broken.profile = "missing".into();
    team.roles.push(broken);
    let report = |team: &Team| {
        let report = definition_report(
            "forge",
            team,
            &profiles,
            &Default::default(),
            None,
            Vec::new(),
        );
        assert!(!report.valid);
        serde_json::to_value(&report).unwrap()
    };
    let json = report(&team);
    assert_eq!(json["roles"][0]["kind"], "codex");
    assert_eq!(json["roles"][0]["fast"], true);

    // The binding's `fast = false` folds over the profile's field.
    team.roles[0].fast = Some(rimz::agents::Toggle::Off);
    assert!(report(&team)["roles"][0].get("fast").is_none());
}

#[test]
fn team_source_survives_an_unrelated_broken_definition() {
    let root = tempfile::tempdir().unwrap();
    for directory in ["agents", "teams"] {
        std::fs::create_dir(root.path().join(directory)).unwrap();
    }
    for (path, text) in [
        (
            "agents/claude.md",
            "---\ndescription: Base\n---\nBase prompt.",
        ),
        (
            "agents/worker.md",
            "---\ndescription: Worker\nharness: claude\ntools: [Bash, AskUserQuestion]\n---",
        ),
        (
            "agents/broken.md",
            "---\ndescription: Broken\nfollows: missing\n---",
        ),
        (
            "teams/probe.md",
            "---\nleader: lead\nstages: [Plan]\nroles:\n  - profile: worker\n    role: lead\n    owns: [Plan]\n---\nPipeline.",
        ),
    ] {
        std::fs::write(root.path().join(path), text).unwrap();
    }
    let loaded = rimz::config::definitions::load(
        root.path(),
        rimz::config::definitions::SkillCheck::Skip,
        &rimz::config::CommandsConfig::default(),
        &root.path().join("config.toml"),
        &rimz::config::tiers::TierConfig::default(),
        Some(rimz::config::AutoCompactDefault::BuiltIn),
    );
    assert!(
        loaded
            .errors
            .iter()
            .any(|error| error.path == root.path().join("agents/broken.md"))
    );
    assert!(loaded.teams.0.contains_key("probe"), "{:?}", loaded.errors);
    assert_eq!(
        team_source("probe", None, &loaded.sources),
        Some(root.path().join("teams/probe.md").display().to_string()),
    );
}

fn snapshot(agents: Vec<AgentState>) -> SidebarSnapshot {
    SidebarSnapshot::build_with_agents(
        rimz::WorkspaceId::parse("ws_000000000000000000000000").unwrap(),
        agents,
        jiff::Timestamp::UNIX_EPOCH,
    )
}

fn team() -> Team {
    Team {
        keep_warm: None,
        roles: vec![RoleBinding {
            auto_compact: None,
            role: "planner".to_owned(),
            profile: "claude".to_owned(),
            mode: None,
            model: Some("fable".to_owned()),
            effort: Some("high".to_owned()),
            fast: None,
            budget: None,
            signals: Vec::new(),
            owns: Vec::new(),
            flip_compact: None,
            idle_compact: None,
            smart_compact: None,
            keep_warm: None,
        }],
        leader: Some("planner".to_owned()),
        layout: None,
        consensus: Vec::new(),
        append_system_prompt_files: Vec::new(),
        stages: Vec::new(),
    }
}

fn claude_profile_with_prompts() -> ProfilesConfig {
    let mut profiles = ProfilesConfig::default();
    profiles.0.insert(
        "claude".to_owned(),
        rimz::config::Profile {
            agent: "claude".to_owned(),
            kind_base: true,
            system_prompt_file: Some("planner.md".into()),
            append_system_prompt_files: vec!["consensus.md".into()],
            ..Default::default()
        },
    );
    profiles
}

#[test]
fn team_signal_report_matches_origin_and_session() {
    let agent = AgentState::stub("claude", "sess-planner", AgentStatus::Running);
    let entry = TaskEntry {
        team: Some("forge#feat-x".parse().unwrap()),
        wait: Some(rimz::config::TaskTarget {
            kind: rimz::ids::AgentKind::new_unchecked("claude"),
            session: "sess-planner".into(),
            handle: "@old-handle".to_owned(),
        }),
        signal: Some("ci.failed".to_owned()),
        matches: Some(BTreeMap::from([(
            "path".to_owned(),
            "/repo/feat-x".to_owned(),
        )])),
        ..TaskEntry::default()
    };
    let report = live_signal(
        "binding",
        &entry,
        TaskSource::Instance,
        &"forge#feat-x".parse::<rimz::ids::TeamInstanceId>().unwrap(),
        &agent,
    )
    .unwrap();
    assert_eq!(
        serde_json::to_value(report).unwrap(),
        serde_json::json!({
            "name": "binding", "selector": "ci.failed", "matches": {"path": "/repo/feat-x"}
        })
    );
    for instance in ["forge#feat-y", "peer#feat-x"] {
        let instance = instance.parse().unwrap();
        assert!(live_signal("binding", &entry, TaskSource::Instance, &instance, &agent).is_none());
    }
    for source in [
        TaskSource::Config,
        TaskSource::Project {
            state: rimz::trust::TrustState::Trusted,
        },
    ] {
        assert!(
            live_signal(
                "binding",
                &entry,
                source,
                &"forge#feat-x".parse::<rimz::ids::TeamInstanceId>().unwrap(),
                &agent
            )
            .is_none()
        );
    }
    let mut wrong_kind = entry.clone();
    wrong_kind.wait.as_mut().unwrap().kind = rimz::ids::AgentKind::new_unchecked("codex");
    let mut old_session = entry.clone();
    old_session.wait.as_mut().unwrap().session = "previous-planner".into();
    let mut manual = entry.clone();
    manual.team = None;
    let mut timer = entry.clone();
    timer.signal = None;
    let mut spawn = entry;
    spawn.wait = None;
    for entry in [wrong_kind, old_session, manual, timer, spawn] {
        assert!(
            live_signal(
                "binding",
                &entry,
                TaskSource::Instance,
                &"forge#feat-x".parse::<rimz::ids::TeamInstanceId>().unwrap(),
                &agent
            )
            .is_none()
        );
    }
}

#[test]
fn catalog_projects_cohort_observability_by_worktree() {
    use rimz::store::snapshot::{AgentCard, RowCard, SidebarRow, SidebarWorktreeGroup};

    let root = tempfile::tempdir().unwrap();
    let first = root.path().join("first");
    let second = root.path().join("second");
    std::fs::create_dir_all(&first).unwrap();
    std::fs::create_dir_all(&second).unwrap();
    std::fs::create_dir_all(first.join(".rimz/team")).unwrap();
    std::fs::write(
        first.join(".rimz/team/blackboard.md"),
        "# Board\nStage: Implement (delta) (@coder)\n",
    )
    .unwrap();
    std::fs::write(first.join(".rimz/team/plan-notes.md"), "one\ntwo\nthree\n").unwrap();
    let mut definition = team();
    // A staged team keeps the default memory files without declaring them.
    definition.stages = vec!["Plan".into(), "Implement".into()];
    // A Markdown team's pipeline is text; JSON names its source file only.
    definition.append_system_prompt_files = vec![rimz::config::PromptSource::Text {
        origin: "pipeline.md".into(),
        text: "Pipeline body.".into(),
    }];
    let teams = TeamsConfig(BTreeMap::from([("forge".into(), definition)]));
    let mut agents = Vec::new();
    let mut groups = Vec::new();
    for (lane, path, number) in [("first", &first, 41), ("second", &second, 42)] {
        let mut agent = AgentState::stub("codex", lane, AgentStatus::Running);
        agent.team = Some("forge".into());
        agent.role = Some("coder".into());
        agent.worktree_path = Some(path.join(".").to_string_lossy().into_owned());
        rimz::testkit::set_lane(&mut agent, lane);
        agent.worktree_branch = Some(format!("branch-{lane}"));
        agent.last_activity = jiff::Timestamp::UNIX_EPOCH;
        agent.last_seen = jiff::Timestamp::from_second(600).unwrap();
        let mut group: SidebarWorktreeGroup = serde_json::from_value(serde_json::json!({
            "key": lane, "label": lane, "kind": "worktree", "status_counts": [], "rows": [],
            "pr_number": number, "ci": "passing"
        }))
        .unwrap();
        std::sync::Arc::make_mut(&mut group.rows).push(SidebarRow {
            checkout: None,
            id: agent.agent_id.to_string(),
            name: lane.into(),
            pane: None,
            worktree_path: Some(path.to_string_lossy().into_owned()),
            worktree_branch: agent.worktree_branch.clone(),
            channel: Some(lane.into()),
            lane: None,
            unread: false,
            inactive: false,
            archived: false,
            attention_score: 0,
            attention_at_ms: None,
            last_activity: agent.last_activity,
            card: RowCard::Agent(std::sync::Arc::new(AgentCard {
                description: Some(format!("reading {lane}.rs")),
                cache: Some(rimz::store::snapshot::CacheClock {
                    ceiling_secs: 1800,
                    last_request_at: Some(jiff::Timestamp::from_second(120).unwrap()),
                    warm_until: None,
                    rewarm_cost_usd: None,
                    recorded: false,
                    assumed: false,
                }),
                ..AgentCard::default()
            })),
        });
        groups.push(group);
        agents.push(agent);
    }
    let mut snapshot = snapshot(agents);
    snapshot.worktree_groups = groups.into();
    let flip = |instance: &str, to: &str, second: i64| StageSignal {
        team: "forge".into(),
        instance: instance.parse().unwrap(),
        to: to.into(),
        by: "planner".into(),
        board: first.join(".rimz/team/blackboard.md"),
        at: jiff::Timestamp::from_second(second).unwrap(),
        from: None,
        owner: None,
        note: None,
    };
    let flips = [
        flip("forge#first", "Implement (delta)", 30),
        flip("forge#first", "Plan", 60),
        flip("forge#second", "Implement (delta)", 90),
    ];
    let profiles = claude_profile_with_prompts();
    let build = |snapshot: &SidebarSnapshot| {
        build_catalog(
            &teams,
            &profiles,
            &CommandsConfig::default(),
            LiveCatalog {
                demotion: &Default::default(),
                isolation: Isolation::Host,
                shared_dir: Path::new("/state/room/shared"),
                tasks: &BTreeMap::new(),
                flips: &flips,
                runs: &BTreeMap::new(),
                snapshot,
                audit_agents: &[],
                lifetimes: &rimz::worktree::lane_lifetimes([]),
                prices: &rimz::agents::PriceBook::default(),
                worktree: None,
            },
            |_| None,
        )
    };
    let reports = build(&snapshot);
    let first_report = &reports[0].instances[0];
    assert_eq!(
        first_report.state,
        CohortState::Idle,
        "cohort status follows its projected card, not raw lifecycle status"
    );
    assert_eq!(
        serde_json::to_value(first_report).unwrap()["stage"]["owner_live"],
        true
    );
    for (board, expected) in [
        ("Stage: Plan (@planner)\n", serde_json::json!(false)),
        ("Stage: Plan\n", serde_json::Value::Null),
    ] {
        std::fs::create_dir_all(second.join(".rimz/team")).unwrap();
        std::fs::write(second.join(".rimz/team/blackboard.md"), board).unwrap();
        let projected = build(&snapshot);
        let json = serde_json::to_value(&projected[0].instances[1]).unwrap();
        assert!(json["stage"].get("owner_live").is_some());
        assert_eq!(json["stage"]["owner_live"], expected);
    }
    std::fs::remove_file(second.join(".rimz/team/blackboard.md")).unwrap();
    assert_eq!(first_report.worktree.as_deref(), Some(first.as_path()));
    assert_eq!(first_report.branch.as_deref(), Some("branch-first"));
    assert_eq!(
        first_report.stage.as_ref().unwrap().name,
        "Implement (delta)"
    );
    assert_eq!(
        first_report.stage.as_ref().unwrap().owner.as_deref(),
        Some("coder")
    );
    assert_eq!(
        first_report.stage.as_ref().unwrap().since,
        Some(jiff::Timestamp::from_second(30).unwrap())
    );
    assert_eq!(first_report.pr.as_ref().unwrap().number, Some(41));
    assert_eq!(first_report.pr.as_ref().unwrap().state, None);
    // The group is built from a JSON literal and the struct ignores unknown
    // keys, so without this the next rename of the CI field passes silently.
    assert_eq!(
        first_report.pr.as_ref().unwrap().ci,
        Some(rimz::store::snapshot::WorktreeCi::Passing)
    );
    assert_eq!(first_report.memory.len(), 2);
    assert_eq!(first_report.memory[1].lines, 3);
    assert!(
        first_report
            .memory
            .iter()
            .all(|file| file.path.is_absolute() && file.modified_at.is_some())
    );
    assert_eq!(
        first_report.members[0].activity.as_deref(),
        Some("reading first.rs")
    );
    assert_eq!(
        first_report.members[0].last_activity_at,
        jiff::Timestamp::UNIX_EPOCH
    );
    assert_eq!(
        first_report.members[0].idle_since,
        jiff::Timestamp::from_second(120).unwrap()
    );
    assert_eq!(
        first_report.idle_since,
        Some(jiff::Timestamp::from_second(120).unwrap())
    );
    assert_eq!(
        reports[0].instances[1].pr.as_ref().unwrap().number,
        Some(42)
    );
    assert!(reports[0].instances[1].stage.is_none());
    assert!(reports[0].instances[1].memory.is_empty());
    let json = serde_json::to_value(&reports).unwrap();
    assert_eq!(
        json[0]["instances"][0]["members"][0]["last_activity_at"],
        "1970-01-01T00:00:00Z"
    );
    assert_eq!(
        json[0]["instances"][0]["members"][0]["idle_since"],
        "1970-01-01T00:02:00Z"
    );
    assert_eq!(
        json[0]["instances"][0]["idle_since"],
        "1970-01-01T00:02:00Z"
    );
    assert!(json[0]["instances"][0]["members"][0]["phase"].is_string());
    assert!(json[0]["instances"][1]["stage"].is_null());
    assert_eq!(json[0]["consensus"], "builtin");
    assert_eq!(json[0]["append_system_prompt_files"][0], "pipeline.md");
    assert!(!json.to_string().contains("Pipeline body."));
    assert_eq!(
        json[0]["roles"][0]["append_system_prompt_files"][0],
        "consensus.md"
    );
    let mut conflicting = snapshot.agents[0].clone();
    conflicting.agent_id = "conflicting".into();
    conflicting.worktree_path = Some(second.to_string_lossy().into_owned());
    conflicting.worktree_branch = Some("other".into());
    std::sync::Arc::make_mut(&mut snapshot.agents).push(conflicting);
    let conflicting = build(&snapshot);
    let instance = &conflicting[0].instances[0];
    assert!(instance.worktree.is_none());
    assert!(instance.branch.is_none());
    assert!(instance.stage.is_none());
    assert!(instance.pr.is_none());
    assert!(instance.memory.is_empty());
}

/// A trunk lane carries a branch CI verdict with no pull request behind it:
/// `sidebar::enrich` clears the PR fields for a trunk checkout and leaves `ci`
/// alone. The verdict belongs to the sidebar, so the lane reports no PR at all
/// — which is what renders the `pr` line's `none` and the `PR` column's `-`.
#[test]
fn catalog_reports_no_pull_request_for_a_trunk_lane() {
    use rimz::store::snapshot::{RowCard, SidebarRow, SidebarWorktreeGroup};

    let root = "/repo";
    let mut agent = AgentState::stub("codex", "root", AgentStatus::Running);
    agent.team = Some("forge".into());
    agent.role = Some("planner".into());
    agent.worktree_path = Some(root.to_owned());
    rimz::testkit::set_trunk(&mut agent);
    agent.worktree_branch = Some("main".into());
    agent.last_activity = jiff::Timestamp::UNIX_EPOCH;
    let mut group: SidebarWorktreeGroup = serde_json::from_value(serde_json::json!({
        "key": root, "label": "root", "branch": "main", "root_lane": true,
        "kind": "worktree", "status_counts": [], "rows": [],
        "ci": "passing"
    }))
    .unwrap();
    // The struct ignores unknown keys, so without this the test would pass on a
    // group that carries no verdict at all and prove nothing.
    assert_eq!(
        group.ci,
        Some(rimz::store::snapshot::WorktreeCi::Passing),
        "the trunk group must carry the CI verdict this test is about"
    );
    std::sync::Arc::make_mut(&mut group.rows).push(SidebarRow {
        checkout: None,
        id: agent.agent_id.to_string(),
        name: "root".into(),
        pane: None,
        worktree_path: Some(root.to_owned()),
        worktree_branch: agent.worktree_branch.clone(),
        channel: None,
        lane: agent.lane.clone(),
        unread: false,
        inactive: false,
        archived: false,
        attention_score: 0,
        attention_at_ms: None,
        last_activity: agent.last_activity,
        card: RowCard::Agent(std::sync::Arc::default()),
    });
    let mut snapshot = snapshot(vec![agent]);
    snapshot.worktree_groups = vec![group].into();
    let reports = build_catalog(
        &TeamsConfig(BTreeMap::from([("forge".into(), team())])),
        &ProfilesConfig::default(),
        &CommandsConfig::default(),
        LiveCatalog {
            demotion: &Default::default(),
            isolation: Isolation::Host,
            shared_dir: Path::new("/state/room/shared"),
            tasks: &BTreeMap::new(),
            flips: &[],
            runs: &BTreeMap::new(),
            snapshot: &snapshot,
            audit_agents: &[],
            lifetimes: &rimz::worktree::lane_lifetimes([]),
            prices: &rimz::agents::PriceBook::default(),
            worktree: None,
        },
        |_| None,
    );
    let instance = &reports[0].instances[0];
    assert_eq!(instance.worktree.as_deref(), Some(Path::new(root)));
    assert!(instance.pr.is_none(), "{:?}", instance.pr);
    assert!(serde_json::to_value(&reports).unwrap()[0]["instances"][0]["pr"].is_null());
    let mut rendered = anstream::StripStream::new(Vec::new());
    write_catalog(
        &mut rendered,
        &reports,
        &ThemeConfig::default(),
        jiff::Timestamp::from_second(120).unwrap(),
    )
    .unwrap();
    let row = String::from_utf8(rendered.into_inner()).unwrap();
    let cells = row
        .lines()
        .find(|line| line.starts_with("forge "))
        .unwrap()
        .split_whitespace()
        .collect::<Vec<_>>();
    assert_eq!(cells, ["forge", "#root", "-", "idle", "2m", "-"], "{row}");
}

#[test]
fn catalog_member_handles_round_trip_beside_teamless_role_rivals() {
    let mut member = AgentState::stub("codex", "team-reviewer", AgentStatus::Running);
    member.team = Some("forge".to_owned());
    member.role = Some("reviewer".to_owned());
    rimz::testkit::set_lane(&mut member, "feat-x");
    member.kind_ordinal = Some(1);
    let mut rival = member.clone();
    rival.agent_id = "inline-reviewer".into();
    rival.team = None;
    rival.kind_ordinal = Some(2);
    let snapshot = snapshot(vec![member.clone(), rival]);
    let reports = build_catalog(
        &TeamsConfig::default(),
        &ProfilesConfig::default(),
        &CommandsConfig::default(),
        LiveCatalog {
            demotion: &Default::default(),
            snapshot: &snapshot,
            tasks: &BTreeMap::new(),
            flips: &[],
            runs: &BTreeMap::new(),
            audit_agents: &[],
            lifetimes: &rimz::worktree::lane_lifetimes([]),
            prices: &rimz::agents::PriceBook::default(),
            worktree: None,
            isolation: Isolation::Host,
            shared_dir: Path::new("/state/room/shared"),
        },
        |_| None,
    );

    let instance = &reports[0].instances[0];
    let handle = format!("{}#{}", instance.members[0].handle, instance.channel);
    let resolved = rimz::address::resolve_one(
        &snapshot,
        &handle,
        None,
        &rimz::address::AddressContext {
            channel: Some("feat-x".parse().unwrap()),
            origin: rimz::address::ChannelOrigin::Explicit,
        },
    );
    assert_eq!(
        resolved.map(|agent| &agent.agent_id),
        Ok(&member.agent_id),
        "{handle}"
    );
    assert_ne!(instance.members[0].handle, "@reviewer");
}

#[test]
fn catalog_merges_definition_and_live_instance() {
    let mut definition = team();
    let mut reviewer = definition.roles[0].clone();
    reviewer.role = "reviewer".to_owned();
    definition.roles.push(reviewer);
    definition.roles[0].owns = vec!["Explore".to_owned(), "Plan".to_owned()];
    definition.roles[1].owns = vec!["Review".to_owned()];
    definition.roles[0]
        .signals
        .push(rimz::config::TeamSignalBinding {
            signal: "ci.failed".to_owned(),
            matches: BTreeMap::from([("branch".to_owned(), "feat-x".to_owned())]),
            prompt: None,
        });
    let teams = TeamsConfig(BTreeMap::from([("forge".to_owned(), definition)]));
    let mut agent = AgentState::stub("claude", "sess-planner", AgentStatus::Running);
    agent.team = Some("forge".to_owned());
    agent.role = Some("planner".to_owned());
    rimz::testkit::set_lane(&mut agent, "feat-x");
    agent.isolation = Some(Isolation::Scoped);
    agent.last_activity = jiff::Timestamp::UNIX_EPOCH;
    let mut reviewer = agent.clone();
    reviewer.agent_id = "sess-reviewer".into();
    reviewer.role = Some("reviewer".to_owned());
    reviewer.status = AgentStatus::Idle;
    reviewer.last_activity = jiff::Timestamp::from_second(90).unwrap();
    let mut stray = reviewer.clone();
    stray.agent_id = "sess-stray".into();
    stray.role = Some("auditor".to_owned());
    stray.last_activity = jiff::Timestamp::UNIX_EPOCH;
    let snapshot = snapshot(vec![stray, reviewer, agent]);
    let profiles = claude_profile_with_prompts();
    let reports = build_catalog(
        &teams,
        &profiles,
        &CommandsConfig::default(),
        LiveCatalog {
            demotion: &Default::default(),
            isolation: Isolation::Host,
            shared_dir: Path::new("/state/room/shared"),
            tasks: &BTreeMap::new(),
            flips: &[],
            runs: &BTreeMap::new(),
            snapshot: &snapshot,
            audit_agents: &[],
            lifetimes: &rimz::worktree::lane_lifetimes([]),
            prices: &rimz::agents::PriceBook::default(),
            worktree: None,
        },
        |_| Some("/tmp/team.toml".to_owned()),
    );

    assert_eq!(reports.len(), 1);
    assert!(reports[0].valid);
    assert_eq!(reports[0].roles[0].model.as_deref(), Some("fable"));
    assert_eq!(reports[0].instances[0].channel, "feat-x");
    assert_eq!(
        reports[0].instances[0].stages,
        ["Explore", "Plan", "Review"]
    );
    assert_eq!(
        reports[0].instances[0]
            .members
            .iter()
            .map(|member| member.role.as_deref())
            .collect::<Vec<_>>(),
        [Some("planner"), Some("reviewer"), Some("auditor")]
    );
    assert_eq!(
        reports[0].instances[0].last_activity_at,
        Some(jiff::Timestamp::from_second(90).unwrap())
    );
    assert_eq!(reports[0].instances[0].state, CohortState::Working);
    assert_eq!(reports[0].instances[0].isolation, Isolation::Scoped);
    assert_eq!(
        reports[0].instances[0].shared_dir,
        Path::new("/state/room/shared")
    );
    let json = serde_json::to_value(&reports).unwrap();
    assert_eq!(
        json[0]["roles"][0]["signals"],
        serde_json::json!([{
            "signal": "ci.failed", "match": {"branch": "feat-x"}, "prompt": null
        }])
    );
    assert_eq!(json[0]["roles"][1]["role"], "reviewer");
    assert_eq!(json[0]["roles"][1]["signals"], serde_json::json!([]));
    assert_eq!(json[0]["instances"][0]["members"][0]["role"], "planner");
    assert_eq!(
        json[0]["instances"][0]["members"][0]["signals"],
        serde_json::json!([])
    );
    assert_eq!(json[0]["roles"][0]["system_prompt_file"], "planner.md");
    assert_eq!(
        json[0]["roles"][0]["append_system_prompt_files"],
        serde_json::json!(["consensus.md"])
    );
    assert_eq!(json[0]["instances"][0]["members"][0]["handle"], "@planner");
    assert_eq!(json[0]["instances"][0]["members"][0]["status"], "running");
    assert!(json[0]["instances"][0]["members"][0].get("phase").is_some());

    let removed = build_catalog(
        &TeamsConfig::default(),
        &ProfilesConfig::default(),
        &CommandsConfig::default(),
        LiveCatalog {
            demotion: &Default::default(),
            isolation: Isolation::Host,
            shared_dir: Path::new("/state/room/shared"),
            tasks: &BTreeMap::new(),
            flips: &[],
            runs: &BTreeMap::new(),
            snapshot: &snapshot,
            audit_agents: &[],
            lifetimes: &rimz::worktree::lane_lifetimes([]),
            prices: &rimz::agents::PriceBook::default(),
            worktree: None,
        },
        |_| None,
    );
    assert!(!removed[0].defined);
    assert_eq!(removed[0].instances[0].channel, "feat-x");
    let mut rendered = anstream::StripStream::new(Vec::new());
    write_catalog(
        &mut rendered,
        &removed,
        &ThemeConfig::default(),
        jiff::Timestamp::from_second(120).unwrap(),
    )
    .unwrap();
    let rendered = String::from_utf8(rendered.into_inner()).unwrap();
    assert!(rendered.contains("working · not defined"), "{rendered}");
}

#[test]
fn live_member_cost_comes_from_its_audit_slot() {
    let dir = tempfile::tempdir().unwrap();
    let transcript = dir.path().join("opencode.db");
    let connection = rimz::testkit::opencode::OpenCodeDb::new(&transcript, false, false);
    connection.message(
                "message",
                "sess-planner",
                "assistant",
                1_780_394_400_000,
                r#"{"cost":0.25,"model":{"id":"gpt","providerID":"openai"},"time":{"created":1780394400000},"tokens":{"input":10,"output":2,"cache":{"read":3,"write":4}}}"#,
        );
    drop(connection);
    let mut agent = AgentState::stub("opencode", "sess-planner", AgentStatus::Running);
    agent.team = Some("forge".to_owned());
    agent.role = Some("planner".to_owned());
    agent.worktree_path = Some(dir.path().to_string_lossy().into_owned());
    rimz::testkit::set_lane(&mut agent, "feat-x");
    agent.transcript_path = Some(transcript.to_string_lossy().into_owned());
    let lifetimes = rimz::worktree::lane_lifetimes(std::iter::once(&agent));
    let reports = build_catalog(
        &TeamsConfig(BTreeMap::from([("forge".to_owned(), team())])),
        &ProfilesConfig::default(),
        &CommandsConfig::default(),
        LiveCatalog {
            demotion: &Default::default(),
            isolation: Isolation::Host,
            shared_dir: Path::new("/state/room/shared"),
            tasks: &BTreeMap::new(),
            flips: &[],
            runs: &BTreeMap::new(),
            snapshot: &snapshot(vec![agent.clone()]),
            audit_agents: &[agent],
            lifetimes: &lifetimes,
            prices: &rimz::agents::PriceBook::default(),
            worktree: None,
        },
        |_| None,
    );

    assert_eq!(reports[0].instances[0].members[0].cost_usd, Some(0.25));
}

#[test]
fn live_member_cost_counts_only_the_current_lane_lifetime() {
    let dir = tempfile::tempdir().unwrap();
    let worktree = dir.path().join("feat-x");
    let git_dir = worktree.join(".git");
    std::fs::create_dir_all(&git_dir).unwrap();
    let marker = rimz::worktree::WorktreeMarker {
        loop_fire: None,
        external: None,
        version: 4,
        name: "feat-x".to_owned(),
        branch: "feat-x".to_owned(),
        base_branch: Some("main".to_owned()),
        from_pr: None,
        base_ref: "main".to_owned(),
        repo_root: dir.path().to_path_buf(),
        worktree_path: worktree.clone(),
        created_at: "2026-06-02T10:00:00Z".parse().unwrap(),
        pr_head: None,
    };
    rimz::disk::atomic::write_temp_then_rename(&git_dir.join("rimz-worktree.json"), &marker)
        .unwrap();
    let transcript = dir.path().join("opencode.db");
    let connection = rimz::testkit::opencode::OpenCodeDb::new(&transcript, false, false);
    for (session, cost) in [("old-planner", 10.0), ("current-planner", 0.25)] {
        let data = serde_json::json!({
            "cost": cost,
            "model":{"id":"gpt","providerID":"openai"},
            "time": { "created": 1780394400000_i64 },
            "tokens": { "input": 10, "output": 2, "cache": { "read": 3, "write": 4 } }
        });
        connection.message(
            session,
            session,
            "assistant",
            1_780_394_400_000,
            &data.to_string(),
        );
    }
    drop(connection);
    let mut current = AgentState::stub("opencode", "current-planner", AgentStatus::Running);
    current.team = Some("forge".to_owned());
    current.role = Some("planner".to_owned());
    current.worktree_path = Some(worktree.to_string_lossy().into_owned());
    rimz::testkit::set_lane(&mut current, "feat-x");
    current.registered_at = Some("2026-06-02T10:00:01Z".parse().unwrap());
    current.transcript_path = Some(transcript.to_string_lossy().into_owned());
    let mut old = AgentState::stub("opencode", "old-planner", AgentStatus::Success);
    old.team = current.team.clone();
    old.role = current.role.clone();
    old.channel = current.channel.clone();
    old.lane = current.lane.clone();
    old.worktree_path = current.worktree_path.clone();
    old.registered_at = Some("2026-06-02T09:59:59Z".parse().unwrap());
    old.transcript_path = current.transcript_path.clone();
    let audit_agents = [old, current.clone()];
    let build = || {
        let lifetimes = rimz::worktree::lane_lifetimes(audit_agents.iter());
        build_catalog(
            &TeamsConfig(BTreeMap::from([("forge".to_owned(), team())])),
            &ProfilesConfig::default(),
            &CommandsConfig::default(),
            LiveCatalog {
                demotion: &Default::default(),
                isolation: Isolation::Host,
                shared_dir: Path::new("/state/room/shared"),
                tasks: &BTreeMap::new(),
                flips: &[],
                runs: &BTreeMap::new(),
                snapshot: &snapshot(vec![current.clone()]),
                audit_agents: &audit_agents,
                lifetimes: &lifetimes,
                prices: &rimz::agents::PriceBook::default(),
                worktree: None,
            },
            |_| None,
        )
    };
    let reports = build();
    let instance = &reports[0].instances[0];
    assert_eq!(instance.members.len(), 1);
    assert_eq!(instance.members[0].cost_usd, Some(0.25));

    std::fs::write(git_dir.join("rimz-worktree.json"), "invalid marker").unwrap();
    let unreadable = build();
    let unreadable_instance = &unreadable[0].instances[0];
    assert_eq!(unreadable_instance.members.len(), 1);
    assert_eq!(unreadable_instance.members[0].cost_usd, None);
    assert_eq!(
        unreadable_instance.members[0].handle,
        instance.members[0].handle
    );
    assert_eq!(
        unreadable_instance.members[0].status,
        instance.members[0].status
    );
    assert_eq!(unreadable_instance.channel, instance.channel);
    assert_eq!(unreadable_instance.state, instance.state);
    assert_eq!(unreadable_instance.status_counts, instance.status_counts);

    std::fs::remove_dir_all(&worktree).unwrap();
    let removed = build();
    let removed_instance = &removed[0].instances[0];
    assert_eq!(removed_instance.members.len(), 1);
    assert_eq!(removed_instance.members[0].cost_usd, None);
    assert_eq!(
        removed_instance.members[0].handle,
        instance.members[0].handle
    );
    assert_eq!(
        removed_instance.members[0].status,
        instance.members[0].status
    );
    assert_eq!(removed_instance.channel, instance.channel);
    assert_eq!(removed_instance.state, instance.state);
    assert_eq!(removed_instance.status_counts, instance.status_counts);
    assert!(transcript.exists());
}

#[test]
fn invalid_team_stays_visible_with_its_error() {
    let mut broken = team();
    broken.roles[0].profile = "missing".to_owned();
    broken.roles[0]
        .signals
        .push(rimz::config::TeamSignalBinding {
            signal: "ci.failed".to_owned(),
            matches: BTreeMap::new(),
            prompt: Some("Fix CI".to_owned()),
        });
    let reports = build_catalog(
        &TeamsConfig(BTreeMap::from([("broken".to_owned(), broken)])),
        &ProfilesConfig::default(),
        &CommandsConfig::default(),
        LiveCatalog {
            demotion: &Default::default(),
            isolation: Isolation::Host,
            shared_dir: Path::new("/state/room/shared"),
            tasks: &BTreeMap::new(),
            flips: &[],
            runs: &BTreeMap::new(),
            snapshot: &snapshot(Vec::new()),
            audit_agents: &[],
            lifetimes: &rimz::worktree::lane_lifetimes([]),
            prices: &rimz::agents::PriceBook::default(),
            worktree: None,
        },
        |_| None,
    );

    assert!(!reports[0].valid);
    assert_eq!(reports[0].roles[0].signals[0].signal, "ci.failed");
    assert_eq!(
        reports[0].roles[0].signals[0].prompt.as_deref(),
        Some("Fix CI")
    );
    assert!(
        reports[0]
            .error
            .as_deref()
            .is_some_and(|error| error.contains("unknown profile"))
    );
}

#[test]
fn live_instance_state_follows_team_attention_priority() {
    let cohort = rimz::address::TeamCohort {
        instance: "forge#feat".parse().unwrap(),
        members: Vec::new(),
    };
    for (other, expected) in [
        (AgentStatus::Waiting, "blocked"),
        (AgentStatus::Failed, "blocked"),
        (AgentStatus::Paused, "paused"),
        (AgentStatus::Running, "working"),
        (AgentStatus::Success, "sleeping"),
        (AgentStatus::Idle, "sleeping"),
    ] {
        assert_eq!(
            CohortState::for_cohort(
                &snapshot(Vec::new()),
                &cohort,
                [AgentStatus::Sleeping, other]
            )
            .as_str(),
            expected,
            "sleeping with {other:?}"
        );
    }
    assert_eq!(
        CohortState::for_cohort(
            &snapshot(Vec::new()),
            &cohort,
            [AgentStatus::Running, AgentStatus::Failed]
        ),
        CohortState::Blocked
    );
    assert_eq!(
        CohortState::for_cohort(
            &snapshot(Vec::new()),
            &cohort,
            [AgentStatus::Success, AgentStatus::Paused]
        ),
        CohortState::Paused
    );
    assert_eq!(
        CohortState::for_cohort(&snapshot(Vec::new()), &cohort, [AgentStatus::Success]).as_str(),
        "idle"
    );
}

#[test]
fn live_instances_use_the_published_unit_in_the_matching_cohort() {
    use rimz::store::snapshot::{
        AgentCard, RowCard, SidebarPipeline, SidebarRow, SidebarWorktreeGroup,
    };

    for ((owner, other, stage, owner_handle, expected), channel) in [
        (
            AgentStatus::Idle,
            AgentStatus::Running,
            Some("Implement"),
            Some("owner"),
            "idle",
        ),
        (
            AgentStatus::Sleeping,
            AgentStatus::Running,
            Some("Implement"),
            Some("owner"),
            "sleeping",
        ),
        (
            AgentStatus::Running,
            AgentStatus::Idle,
            Some("Done"),
            None,
            "done",
        ),
        (
            AgentStatus::Running,
            AgentStatus::Failed,
            Some("Done"),
            None,
            "blocked",
        ),
        (
            AgentStatus::Success,
            AgentStatus::Success,
            None,
            None,
            "idle",
        ),
        (
            AgentStatus::Success,
            AgentStatus::Success,
            Some("Implement"),
            None,
            "idle",
        ),
        (
            AgentStatus::Success,
            AgentStatus::Paused,
            Some("Implement"),
            Some("owner"),
            "paused",
        ),
    ]
    .into_iter()
    .flat_map(|case| [Some("feat"), None].map(move |channel| (case, channel)))
    {
        let agents = ["owner", "other"].map(|id| {
            let mut agent = AgentState::stub("claude", id, AgentStatus::Running);
            agent.team = Some("forge".into());
            agent.channel = channel.map(str::to_owned);
            agent.worktree_path = Some("/repo/feat".into());
            agent
        });
        let mut snapshot = snapshot(agents.to_vec());
        let rows = agents
            .iter()
            .zip([owner, other])
            .map(|(agent, status)| SidebarRow {
                id: agent.agent_id.to_string(),
                name: "claude".into(),
                channel: channel.map(str::to_owned),
                lane: None,
                card: RowCard::Agent(std::sync::Arc::new(AgentCard {
                    status,
                    team: Some("forge".into()),
                    handle: Some(agent.agent_id.to_string()),
                    ..AgentCard::default()
                })),
                checkout: None,
                pane: None,
                worktree_path: None,
                worktree_branch: None,
                unread: false,
                inactive: false,
                archived: false,
                attention_score: 0,
                attention_at_ms: None,
                last_activity: jiff::Timestamp::UNIX_EPOCH,
            })
            .collect::<Vec<_>>();
        let mut group: SidebarWorktreeGroup = serde_json::from_value(serde_json::json!({
            "key": "feat", "label": "feat", "kind": "worktree", "status_counts": [], "rows": []
        }))
        .unwrap();
        group.team = Some("forge".into());
        group.pipeline = stage.map(|stage| SidebarPipeline {
            stages: vec!["Implement".into()],
            stage: stage.into(),
            owner: owner_handle.map(str::to_owned),
            started_at: None,
            stage_started_at: None,
            stage_prior_secs: 0,
            visited: Default::default(),
            done_at: None,
        });
        group.rows = rows.into();
        let mut wrong_lane = group.clone();
        wrong_lane.rows = group
            .rows
            .iter()
            .cloned()
            .map(|mut row| {
                row.id = format!("elsewhere-{}", row.id);
                row.channel = Some("elsewhere".into());
                row
            })
            .collect::<Vec<_>>()
            .into();
        if let Some(pipeline) = &mut wrong_lane.pipeline {
            pipeline.stage = "Done".into();
        }
        snapshot.worktree_groups = vec![wrong_lane, group].into();
        let instances = live_instances(
            &TeamsConfig::default(),
            LiveCatalog {
                demotion: &Default::default(),
                isolation: Isolation::Host,
                shared_dir: Path::new("/state/room/shared"),
                tasks: &BTreeMap::new(),
                flips: &[],
                runs: &BTreeMap::new(),
                snapshot: &snapshot,
                audit_agents: &[],
                lifetimes: &rimz::worktree::lane_lifetimes([]),
                prices: &rimz::agents::PriceBook::default(),
                worktree: None,
            },
        );
        assert_eq!(
            serde_json::to_value(&instances["forge"][0]).unwrap()["state"],
            expected,
            "{owner:?}, {other:?}, {stage:?}, {owner_handle:?}, {channel:?}"
        );
    }
}

#[test]
fn human_catalog_and_empty_state_teach_the_command() {
    let reports = build_catalog(
        &TeamsConfig(BTreeMap::from([("forge".to_owned(), team())])),
        &ProfilesConfig::default(),
        &CommandsConfig::default(),
        LiveCatalog {
            demotion: &Default::default(),
            isolation: Isolation::Host,
            shared_dir: Path::new("/state/room/shared"),
            tasks: &BTreeMap::new(),
            flips: &[],
            runs: &BTreeMap::new(),
            snapshot: &snapshot(Vec::new()),
            audit_agents: &[],
            lifetimes: &rimz::worktree::lane_lifetimes([]),
            prices: &rimz::agents::PriceBook::default(),
            worktree: None,
        },
        |_| None,
    );
    let mut rendered = Vec::new();
    write_catalog(
        &mut rendered,
        &reports,
        &ThemeConfig::default(),
        jiff::Timestamp::from_second(120).unwrap(),
    )
    .unwrap();
    let rendered = String::from_utf8(rendered).unwrap();
    assert!(!rendered.contains("STAGE"), "{rendered}");
    assert!(rendered.contains("no live cohort: forge"));

    let mut empty = Vec::new();
    write_catalog(
        &mut empty,
        &[],
        &ThemeConfig::default(),
        jiff::Timestamp::from_second(120).unwrap(),
    )
    .unwrap();
    let empty = String::from_utf8(empty).unwrap();
    assert!(empty.contains("rimz packs install crew"), "{empty}");
    assert!(empty.contains("docs/guide/teams.md"));

    let mut built_in_only = Vec::new();
    write_catalog(
        &mut built_in_only,
        &[TeamReport {
            name: "peer".to_owned(),
            defined: true,
            source: Some("built-in".to_owned()),
            layout: Some("claude,codex".to_owned()),
            leader: Some("claude".to_owned()),
            roles: Vec::new(),
            consensus: None,
            append_system_prompt_files: Vec::new(),
            valid: true,
            error: None,
            instances: Vec::new(),
        }],
        &ThemeConfig::default(),
        jiff::Timestamp::from_second(120).unwrap(),
    )
    .unwrap();
    assert!(
        String::from_utf8(built_in_only)
            .unwrap()
            .contains("No installed teams")
    );
}

#[test]
fn human_catalog_prioritizes_attention_and_collapses_definitions() {
    let root = tempfile::tempdir().unwrap();
    let mut agents = Vec::new();
    let mut flips = Vec::new();
    for (lane, status, second) in [
        ("done", AgentStatus::Idle, 60),
        ("sleeping", AgentStatus::Sleeping, 50),
        ("working", AgentStatus::Running, 40),
        ("idle", AgentStatus::Idle, 30),
        ("missing", AgentStatus::Idle, 20),
        ("paused", AgentStatus::Paused, 10),
        ("blocked", AgentStatus::Failed, 0),
    ] {
        let path = root.path().join(lane);
        std::fs::create_dir(&path).unwrap();
        let stage = if lane == "done" { "Done" } else { "Plan" };
        std::fs::create_dir_all(path.join(".rimz/team")).unwrap();
        std::fs::write(
            path.join(".rimz/team/blackboard.md"),
            format!("Stage: {stage} (@planner)\n"),
        )
        .unwrap();
        let mut agent = AgentState::stub("claude", lane, status);
        agent.team = Some("forge".into());
        agent.role = Some(
            if lane == "missing" {
                "coder"
            } else {
                "planner"
            }
            .into(),
        );
        agent.worktree_path = Some(path.display().to_string());
        rimz::testkit::set_lane(&mut agent, lane);
        agent.last_activity = jiff::Timestamp::from_second(second).unwrap();
        agents.push(agent);
        flips.push(StageSignal {
            team: "forge".into(),
            instance: format!("forge#{lane}").parse().unwrap(),
            to: stage.into(),
            by: "user".into(),
            board: path.join(".rimz/team/blackboard.md"),
            at: jiff::Timestamp::UNIX_EPOCH,
            from: None,
            owner: None,
            note: None,
        });
    }
    let snapshot = snapshot(agents);
    let reports = build_catalog(
        &TeamsConfig(BTreeMap::from([
            ("forge".into(), team()),
            ("rest".into(), team()),
        ])),
        &ProfilesConfig::default(),
        &CommandsConfig::default(),
        LiveCatalog {
            demotion: &Default::default(),
            isolation: Isolation::Host,
            shared_dir: Path::new("/state/room/shared"),
            tasks: &BTreeMap::new(),
            flips: &flips,
            runs: &BTreeMap::new(),
            snapshot: &snapshot,
            audit_agents: &[],
            lifetimes: &rimz::worktree::lane_lifetimes([]),
            prices: &rimz::agents::PriceBook::default(),
            worktree: None,
        },
        |_| None,
    );
    let mut output = anstream::StripStream::new(Vec::new());
    write_catalog(
        &mut output,
        &reports,
        &ThemeConfig::default(),
        jiff::Timestamp::from_second(120).unwrap(),
    )
    .unwrap();
    let output = String::from_utf8(output.into_inner()).unwrap();
    assert!(output.starts_with("7 cohorts · 3 need you"), "{output}");
    assert!(output.contains("@planner#missing  not live"), "{output}");
    assert!(output.contains("Plan (@planner) for 2m"), "{output}");
    assert!(output.ends_with("no live cohort: rest\n"), "{output}");
    let lanes = output
        .lines()
        .filter_map(|line| {
            let mut cells = line.split_whitespace();
            (cells.next() == Some("forge")).then(|| cells.next().unwrap())
        })
        .collect::<Vec<_>>();
    assert_eq!(
        lanes,
        [
            "#blocked",
            "#paused",
            "#missing",
            "#idle",
            "#working",
            "#sleeping",
            "#done"
        ]
    );
    insta::assert_snapshot!(output);
}

#[test]
fn catalog_filter_matches_an_exact_lane_and_never_a_member_worktree_path() {
    let teams = TeamsConfig(BTreeMap::from([("forge".to_owned(), team())]));
    let mut agent = AgentState::stub("claude", "sess-planner", AgentStatus::Running);
    agent.team = Some("forge".to_owned());
    agent.role = Some("planner".to_owned());
    agent.channel = None;
    agent.worktree_path = Some("/repo-worktrees/feat-x".to_owned());
    rimz::testkit::set_own_lane(&mut agent);
    let build = |filter| {
        build_catalog(
            &teams,
            &ProfilesConfig::default(),
            &CommandsConfig::default(),
            LiveCatalog {
                demotion: &Default::default(),
                isolation: Isolation::Host,
                shared_dir: Path::new("/state/room/shared"),
                tasks: &BTreeMap::new(),
                flips: &[],
                runs: &BTreeMap::new(),
                snapshot: &snapshot(vec![agent.clone()]),
                audit_agents: &[],
                lifetimes: &rimz::worktree::lane_lifetimes([]),
                prices: &rimz::agents::PriceBook::default(),
                worktree: filter,
            },
            |_| None,
        )
    };

    assert_eq!(build(Some("feat-x"))[0].instances[0].channel, "feat-x");
    // A path is a second name for a lane, and no filter reads one.
    for filter in ["/repo-worktrees/feat-x", "other"] {
        assert!(build(Some(filter))[0].instances.is_empty(), "{filter}");
    }
}

#[test]
fn teams_list_json_keeps_fractional_context_fill_pct() {
    use rimz::agents::AgentUsageSummary;

    let teams = TeamsConfig(BTreeMap::from([("forge".to_owned(), team())]));
    let mut agent = AgentState::stub("codex", "sess-planner", AgentStatus::Running);
    agent.team = Some("forge".to_owned());
    agent.role = Some("planner".to_owned());
    agent.channel = Some("feat-x".to_owned());
    agent.usage = AgentUsageSummary {
        fresh_input_tokens: Some(10_000),
        cache_write_input_tokens: Some(1_000),
        cache_read_input_tokens: Some(43_300),
        output_tokens: Some(500),
        context_window: Some(272_000),
        ..Default::default()
    };

    let reports = build_catalog(
        &teams,
        &ProfilesConfig::default(),
        &CommandsConfig::default(),
        LiveCatalog {
            demotion: &Default::default(),
            isolation: Isolation::Host,
            shared_dir: Path::new("/state/room/shared"),
            tasks: &BTreeMap::new(),
            flips: &[],
            runs: &BTreeMap::new(),
            snapshot: &snapshot(vec![agent]),
            audit_agents: &[],
            lifetimes: &rimz::worktree::lane_lifetimes([]),
            prices: &rimz::agents::PriceBook::default(),
            worktree: None,
        },
        |_| None,
    );

    let json = serde_json::to_value(&reports).unwrap();
    let expected_exact = 54_300.0 / 272_000.0 * 100.0;
    let actual_json_pct = json[0]["instances"][0]["members"][0]["context_fill_pct"]
        .as_f64()
        .expect("context_fill_pct in JSON");
    assert!(
        (actual_json_pct - expected_exact).abs() < 1e-6,
        "expected fractional {expected_exact}, got {actual_json_pct}"
    );
}
