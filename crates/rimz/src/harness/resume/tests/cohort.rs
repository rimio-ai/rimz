//! Cohort matching and relaunch: which prior members a launch spec claims,
//! how an unresumable match relaunches, and what a reborn team tab seeds.

use super::*;

#[test]
fn cohort_resume_counts_matching_closed_lanes_and_names_the_newest() {
    for old_path in ["/repo/old", "/repo/new"] {
        let old = in_lane(
            AgentState {
                ..team_agent("codex", "old", "coder", old_path, 20)
            },
            "old",
        );
        let duplicate = AgentState {
            agent_id: "older-in-old".into(),
            last_activity: old.last_activity - std::time::Duration::from_secs(10),
            ..old.clone()
        };
        let newest = in_lane(
            AgentState {
                ..team_agent("codex", "new", "coder", "/repo/new", 1)
            },
            "new",
        );
        let unrelated = AgentState {
            team: Some("other-team".to_owned()),
            ..team_agent("codex", "other", "coder", "/repo/other", 0)
        };
        let live_lane = team_agent("codex", "live", "coder", "/repo/live", 40);
        let plan = cohort_with(
            &[old, duplicate, newest, unrelated, live_lane],
            &[cohort_cell("codex", Some("coder"))],
            Some("forge"),
            |agent| {
                if agent.agent_id.as_str() == "live" {
                    live(agent)
                } else {
                    dead(agent)
                }
            },
            |_| true,
            |_| true,
        )
        .unwrap();
        assert_eq!(plan.matching_lanes, 2);
        assert_eq!(plan.lane_label, "#new");
        assert_eq!(plan.spec, "forge");
        assert_eq!(plan.cwd.as_deref(), Some(Path::new("/repo/new")));
    }
}

#[test]
fn cohort_resume_counts_the_chosen_lane_when_its_own_seat_is_live() {
    let lane = |agent: AgentState, channel: &str| in_lane(AgentState { ..agent }, channel);
    let agents = [
        lane(team_agent("claude", "a-plan", "planner", "/repo/a", 1), "a"),
        lane(team_agent("codex", "a-code", "coder", "/repo/a", 5), "a"),
        lane(team_agent("codex", "b-code", "coder", "/repo/b", 3), "b"),
    ];
    let plan = cohort_with(
        &agents,
        &[
            cohort_cell("claude", Some("planner")),
            cohort_cell("codex", Some("coder")),
        ],
        Some("forge"),
        |agent| {
            if agent.agent_id.as_str() == "a-code" {
                live(agent)
            } else {
                dead(agent)
            }
        },
        |_| true,
        |_| true,
    )
    .unwrap();
    assert_eq!(plan.lane_label, "#a");
    assert_eq!(plan.matching_lanes, 2);
}

#[test]
fn live_team_seats_are_refilled_without_planning_a_team_tab() {
    let (teams, profiles, commands) = team_configs();
    let parked = vec![
        team_agent("claude", "old-planner", "planner", "/repo/forge", 10),
        team_agent("codex", "old-coder", "coder", "/repo/forge", 10),
    ];
    for fully_live in [false, true] {
        let mut roster = parked.clone();
        roster.push(team_agent("codex", "live-coder", "coder", "/repo/forge", 1));
        if fully_live {
            roster.push(team_agent(
                "claude",
                "live-planner",
                "planner",
                "/repo/forge",
                1,
            ));
        }
        let (team, flat) = split_team_and_flat(
            &parked,
            &NO_ACCOUNTS,
            &crate::config::effective::LaunchAgents::from_test_teams(teams.clone()),
            &profiles,
            &commands,
            &crate::config::Selection::default(),
            Some(Path::new("/repo")),
            &WORKSPACE,
            |_| true,
            |_| true,
            false,
            &roster,
            |agent| {
                if agent.agent_id.as_str().starts_with("live-") {
                    live(agent)
                } else {
                    dead(agent)
                }
            },
            |_| None,
        );
        assert!(team.tabs.is_empty(), "a live cohort already owns its tab");
        assert!(
            team.refilled
                .contains(&(parked[1].kind.clone(), parked[1].agent_id.clone()))
        );
        assert_eq!(team.refilled.len(), if fully_live { 2 } else { 1 });
        assert_eq!(
            flat,
            if fully_live {
                Vec::new()
            } else {
                vec![parked[0].clone()]
            }
        );
    }
}

#[test]
fn an_ended_parked_row_never_claims_the_seat_a_live_member_refills() {
    let (teams, profiles, commands) = team_configs();
    let parked = vec![
        AgentState {
            ended_at: Some(jiff::Timestamp::now()),
            ..team_agent("codex", "ended-coder", "coder", "/repo/forge", 20)
        },
        team_agent("codex", "old-coder", "coder", "/repo/forge", 10),
    ];
    let mut roster = parked.clone();
    roster.push(team_agent("codex", "live-coder", "coder", "/repo/forge", 1));
    let (team, _) = split_team_and_flat(
        &parked,
        &NO_ACCOUNTS,
        &crate::config::effective::LaunchAgents::from_test_teams(teams.clone()),
        &profiles,
        &commands,
        &crate::config::Selection::default(),
        Some(Path::new("/repo")),
        &WORKSPACE,
        |_| true,
        |_| true,
        false,
        &roster,
        |agent| {
            if agent.agent_id.as_str().starts_with("live-") {
                live(agent)
            } else {
                dead(agent)
            }
        },
        |_| None,
    );
    assert_eq!(
        team.refilled,
        BTreeSet::from([(parked[1].kind.clone(), parked[1].agent_id.clone())])
    );
}

#[test]
fn fresh_cohort_seeds_retain_the_parked_session_key() {
    let coder = team_agent("codex", "coder", "coder", "/repo/forge", 1);
    let plan = cohort_with(
        std::slice::from_ref(&coder),
        &[cohort_cell("codex", Some("coder"))],
        Some("forge"),
        dead,
        |_| true,
        |_| false,
    )
    .unwrap();
    assert_eq!(plan.seeds, [CohortSeed::Fresh]);
    assert_eq!(
        plan.refilled,
        BTreeSet::from([(coder.kind, coder.agent_id)])
    );
}

#[test]
fn team_restore_warns_when_the_definition_is_absent() {
    let (_, profiles, commands) = team_configs();
    let agents = [
        in_lane(
            AgentState {
                ..team_agent("claude", "planner", "planner", "/repo/forge", 1)
            },
            "design",
        ),
        in_lane(
            AgentState {
                ..team_agent("codex", "coder", "coder", "/repo/forge", 2)
            },
            "old",
        ),
    ];
    let failure = "/definitions/teams/forge.md: team 'forge' role 'coder' selects unknown agent \
                   'missing'; team roles can select definitions from agents only";
    let multiple_failures = format!(
        "{failure}\n\n/definitions/teams/forge/TEAM.md: duplicate team definition; keep one file"
    );
    let mut actual = Vec::new();
    let mut expected = Vec::new();
    for cause in [None, Some(failure), Some(multiple_failures.as_str())] {
        for fresh in [false, true] {
            actual.push(failed_team_restore_warnings(
                &agents,
                &TeamsConfig::default(),
                &profiles,
                &commands,
                fresh,
                |team| {
                    assert_eq!(team, "forge");
                    cause.map(str::to_owned)
                },
            ));
            let consequence = if fresh {
                "members are not relaunched"
            } else {
                "members resume as individual sessions without the team's layout and prompt layers"
            };
            let cause =
                cause.unwrap_or("the config read for recovery has no definition for team `forge`");
            expected.push(vec![if cause.contains('\n') {
                format!("cannot restore team `forge` in #design: {consequence}\n{cause}")
            } else {
                format!("cannot restore team `forge` in #design: {cause}; {consequence}")
            }]);
        }
    }
    assert_eq!(actual, expected);
}

#[test]
fn team_restore_warns_when_a_role_profile_no_longer_resolves() {
    let (mut teams, profiles, commands) = team_configs();
    teams.0.get_mut("forge").unwrap().roles[0].profile = "missing".into();
    let cause = crate::harness::spec::resolve_team("forge", &teams, &profiles, &commands)
        .unwrap_err()
        .to_string();
    let agents = [
        team_agent("claude", "planner", "planner", "/repo/forge", 1),
        team_agent("codex", "coder", "coder", "/repo/forge", 2),
    ];
    for fresh in [false, true] {
        let warnings =
            failed_team_restore_warnings(&agents, &teams, &profiles, &commands, fresh, |_| None);
        assert_failed_team_notice(&warnings, "#forge", &cause, fresh);
    }
}

#[test]
fn team_restore_warns_when_a_recorded_seat_profile_is_gone() {
    let (teams, profiles, commands) = team_configs();
    let planner = AgentState {
        profile: Some("retired".into()),
        record: Some(Box::default()),
        ..team_agent("claude", "planner", "planner", "/repo/forge", 1)
    };
    let cause = resolve_posture(
        PostureRequest {
            record: planner.record.as_deref(),
            profile: planner.profile.as_deref(),
            kind: &planner.kind,
            stamped_mode: planner.mode,
            stamped_tier: planner.tier.as_deref(),
            stamped_middleware: planner.middleware.as_deref(),
            stamped_labels: Some(&planner.labels),
        },
        &profiles,
        None,
    )
    .degraded
    .unwrap()
    .to_string();
    let agents = [
        planner,
        team_agent("codex", "coder", "coder", "/repo/forge", 2),
    ];
    let warnings =
        failed_team_restore_warnings(&agents, &teams, &profiles, &commands, false, |_| None);
    assert_failed_team_notice(&warnings, "#forge", &cause, false);
}

fn failed_team_restore_warnings(
    agents: &[AgentState],
    teams: &TeamsConfig,
    profiles: &ProfilesConfig,
    commands: &CommandsConfig,
    fresh: bool,
    definition_failure_for: impl Fn(&str) -> Option<String>,
) -> Vec<String> {
    let (team, flat) = split_team_and_flat(
        agents,
        &NO_ACCOUNTS,
        &crate::config::effective::LaunchAgents::from_test_teams(teams.clone()),
        profiles,
        commands,
        &crate::config::Selection::default(),
        Some(Path::new("/repo")),
        &WORKSPACE,
        |_| true,
        |_| true,
        fresh,
        &[],
        dead,
        definition_failure_for,
    );
    assert!(team.tabs.is_empty());
    assert_eq!(flat, agents, "a failed cohort must still resume flat");
    assert!(team.refilled.is_empty());
    RecoveryPlan::new(team, DetailedResumePlan::default()).warnings
}

fn assert_failed_team_notice(warnings: &[String], lane: &str, cause: &str, fresh: bool) {
    assert_eq!(warnings.len(), 1, "{warnings:?}");
    let warning = &warnings[0];
    for expected in ["forge", lane, cause] {
        assert!(warning.contains(expected), "{warning}");
    }
    assert!(!warning.contains("/repo"), "{warning}");
    if fresh {
        assert!(warning.contains("not relaunched"), "{warning}");
    } else {
        assert!(warning.contains("individual sessions"), "{warning}");
        assert!(warning.contains("layout and prompt layers"), "{warning}");
    }
}

#[test]
fn team_restore_forwards_skipped_field_warnings_into_recovery() {
    // Restore requires registered adapters; Copilot has no fast alternative.
    let (teams, mut profiles, commands) = team_configs();
    for profile in profiles.0.values_mut() {
        profile.agent = "copilot".into();
        profile.fast = Some(crate::agents::Toggle::On);
    }
    let planner = team_agent("copilot", "planner", "planner", "/repo/forge", 1);
    let team = plan_team_restore_tabs(
        &[planner],
        &NO_ACCOUNTS,
        &crate::config::effective::LaunchAgents::from_test_teams(teams.clone()),
        &profiles,
        &commands,
        &crate::config::Selection::default(),
        Some(Path::new("/repo")),
        &WORKSPACE,
        |_| true,
        |_| true,
        true,
        &[],
        dead,
        |_| None,
    );
    assert_eq!(team.tabs.len(), 1);
    let recovery = RecoveryPlan::new(team, DetailedResumePlan::default());
    assert_eq!(recovery.warnings.len(), 2, "{:?}", recovery.warnings);
    assert!(
        recovery
            .warnings
            .iter()
            .all(|warning| warning.contains("fast") && warning.contains("copilot"))
    );
}

#[test]
fn recorded_team_restore_keeps_role_layers() {
    let (mut teams, profiles, commands) = team_configs();
    let binding = &mut teams.0.get_mut("forge").unwrap().roles[0];
    binding.mode = Some(crate::agents::PermissionMode::Ask);
    binding.auto_compact = Some("250000".into());
    let expected_labels: std::collections::BTreeSet<String> = ["acct:work", "heavy"]
        .into_iter()
        .map(str::to_owned)
        .collect();
    for recorded in [false, true] {
        let mut planner = team_agent("claude", "planner", "planner", "/repo/forge", 1);
        planner.profile = Some("claude-plan".into());
        planner.labels = expected_labels.clone();
        planner.record = recorded.then(|| {
            Box::new(crate::agents::LaunchRecord {
                model: Some("opus".into()),
                effort: Some("high".into()),
                fast: None,
                agent: None,
                auto_compact: None,
                ..Default::default()
            })
        });
        let tabs = plan_team_restore_tabs(
            &[planner],
            &NO_ACCOUNTS,
            &crate::config::effective::LaunchAgents::from_test_teams(teams.clone()),
            &profiles,
            &commands,
            &crate::config::Selection::default(),
            Some(Path::new("/repo")),
            &WORKSPACE,
            |_| true,
            |_| true,
            false,
            &[],
            dead,
            |_| None,
        )
        .tabs;
        assert_eq!(tabs.len(), 1);
        let cell = tabs[0].layout.agent_cells().next().unwrap();
        assert_eq!(cell.launch.mode, Some(crate::agents::PermissionMode::Ask));
        assert_eq!(cell.auto_compact.as_deref(), Some("250000"));
        assert_eq!(cell.launch.labels, expected_labels);
        if let Some(fresh_cell) = tabs[0].layout.agent_cells().nth(1) {
            assert!(fresh_cell.launch.labels.is_empty());
        }
        if recorded {
            assert_eq!(cell.launch.model.as_deref(), Some("opus"));
            assert_eq!(cell.launch.effort.as_deref(), Some("high"));
        }
    }
}

#[test]
fn team_restore_keeps_stored_posture_without_a3_refusal() {
    let root = tempfile::tempdir().unwrap();
    std::fs::create_dir(root.path().join("agents")).unwrap();
    std::fs::create_dir(root.path().join("teams")).unwrap();
    for (rel, body) in [
        (
            "agents/claude.md",
            "---\ndescription: Claude base\nmcps: [claude-base-mcp]\n---\nClaude base.\n",
        ),
        (
            "agents/codex.md",
            "---\ndescription: Codex base\nmcps: [codex-base-mcp]\n---\nCodex base.\n",
        ),
        (
            "agents/planner.md",
            "---\ndescription: Planner\nharness: claude\nmodel: sonnet\ncapabilities: [read]\n---\nPlan.\n",
        ),
        (
            "agents/coder.md",
            "---\ndescription: Coder\nharness: claude\nmodel: opus\neffort: low\ncapabilities: [read]\nmcps: ['+coder-mcp']\n---\nCode.\n",
        ),
        (
            "teams/forge.md",
            "---\nleader: planner\nstages: [Plan, Build]\nroles:\n  - role: planner\n    profile: planner\n    owns: [Plan]\n  - role: coder\n    profile: coder\n    owns: [Build]\n---\nForge pipeline.\n",
        ),
    ] {
        std::fs::write(root.path().join(rel), body).unwrap();
    }
    let machine =
        crate::config::MachineConfig::parse_text(&root.path().join("config.toml"), "", root.path())
            .unwrap();
    assert!(
        machine.notices.definition_errors.is_empty(),
        "markdown team fixture must load cleanly: {:?}",
        machine.notices.definition_errors
    );
    fn mcp_names(mcps: Option<&[crate::config::McpName]>) -> Vec<&str> {
        mcps.into_iter()
            .flatten()
            .map(crate::config::McpName::name)
            .collect()
    }
    let loaded_coder = machine
        .agents
        .profiles
        .0
        .get("forge.coder")
        .expect("materialized markdown seat forge.coder");
    assert!(
        loaded_coder.definition.is_some(),
        "forge.coder must carry a DefinitionSource so restore takes def.build"
    );
    assert_eq!(loaded_coder.agent, "claude");
    assert_eq!(loaded_coder.model.as_deref(), Some("opus"));
    assert_eq!(
        mcp_names(loaded_coder.mcps.as_deref()),
        vec!["claude-base-mcp", "coder-mcp"],
        "load-time forge.coder inherits claude base MCPs before restore rebuilds for codex"
    );

    // Fixture validity: a fresh `--harness codex` launch of `forge.coder` refuses because a fresh
    // harness needs a model, and pairing it with `opus` refuses because codex cannot run Claude's
    // `opus`.
    let codex_rt = crate::agents::find_runtime("codex").unwrap();
    let fresh_err = crate::harness::spec::resolve_spec_with_selection(
        Some("forge.coder"),
        &machine.agents.profiles,
        &machine.agents.profiles,
        &machine.agents.commands,
        &machine.agents.teams,
        crate::config::Selection::default().harness(Some(codex_rt)),
    )
    .expect_err("fresh --harness codex launch of forge.coder must refuse without a model");
    assert_eq!(
        fresh_err.to_string(),
        "Team role `forge.coder` runs `opus`, a Claude model; `harness` alone does not change the \
         model. Pass the `model` you want; it moves `forge.coder` to that model's provider. Add \
         `harness` only to run that model through another provider's plan."
    );
    let incompat_err = crate::harness::spec::resolve_spec_with_selection(
        Some("forge.coder"),
        &machine.agents.profiles,
        &machine.agents.profiles,
        &machine.agents.commands,
        &machine.agents.teams,
        crate::config::Selection::default()
            .harness(Some(codex_rt))
            .model(Some("opus")),
    )
    .expect_err("fresh --harness codex --model opus launch of forge.coder must refuse");
    assert_eq!(
        incompat_err.to_string(),
        "`opus` is a Claude model, and harness `codex` cannot run it; pass a Codex `model` or \
         drop `harness`."
    );

    let mut planner = team_agent("claude", "planner", "planner", "/repo/forge", 2);
    planner.profile = Some("forge.planner".into());
    planner.record = Some(Box::new(crate::agents::LaunchRecord {
        model: Some("sonnet".into()),
        effort: Some("high".into()),
        ..Default::default()
    }));
    let mut coder = team_agent("codex", "coder", "coder", "/repo/forge", 1);
    coder.profile = Some("forge.coder".into());
    coder.record = Some(Box::new(crate::agents::LaunchRecord {
        harness: Some("codex".into()),
        model: Some("gpt-5".into()),
        effort: Some("high".into()),
        ..Default::default()
    }));

    let plan = plan_team_restore_tabs(
        &[planner, coder],
        &machine.accounts,
        &crate::config::effective::LaunchAgents::from_test_teams(machine.agents.teams.clone()),
        &machine.agents.profiles,
        &machine.agents.commands,
        &crate::config::Selection::default(),
        Some(Path::new("/repo")),
        &WORKSPACE,
        |_| true,
        |_| true,
        false,
        &[],
        dead,
        |_| None,
    );

    assert!(
        plan.warnings.is_empty(),
        "team restore must not warn or drop the team when stored seat conflicts with current profile: {:?}",
        plan.warnings
    );
    assert_eq!(plan.tabs.len(), 1, "{:?}", plan.tabs);
    let tab = &plan.tabs[0];
    assert!(
        tab.warnings.is_empty(),
        "restored team tab must carry no warnings: {:?}",
        tab.warnings
    );
    assert!(
        matches!(
            tab.cohort.seeds.get(1),
            Some(CohortSeed::Resume(saved)) if saved.agent_id.as_str() == "coder"
        ),
        "coder seat must restore as a resumed seat: {:?}",
        tab.cohort.seeds
    );
    let coder_cell = tab
        .layout
        .agent_cells()
        .find(|cell| cell.launch.role.as_deref() == Some("coder"))
        .expect("coder cell in restored team layout");
    let record = coder_cell
        .launch
        .record
        .as_deref()
        .expect("restored launch record");
    assert_eq!(
        (
            coder_cell.kind.as_str(),
            coder_cell.launch.model.as_deref(),
            coder_cell.launch.effort.as_deref(),
            record.harness.as_deref(),
            record.model.as_deref(),
            record.effort.as_deref(),
            record.agent.as_deref(),
        ),
        (
            "codex",
            Some("gpt-5"),
            Some("high"),
            Some("codex"),
            Some("gpt-5"),
            Some("high"),
            None,
        ),
        "coder cell must keep its stored posture: cell={coder_cell:?}"
    );
    // Rebuilding through `def.build` -> `finish_profile` -> `settle_lists` replaces the load-time
    // Claude base MCPs with Codex's base MCPs beside `+coder-mcp` and swaps to `agents/codex.md`.
    assert_eq!(
        mcp_names(coder_cell.mcps.as_deref()),
        vec!["codex-base-mcp", "coder-mcp"],
        "coder cell must come from def.build on codex, not the load-time claude row"
    );
    assert!(
        coder_cell
            .system_prompt_file
            .as_ref()
            .is_some_and(|src| src.origin().ends_with("agents/codex.md")),
        "coder cell must carry codex harness base prompt: {:?}",
        coder_cell.system_prompt_file
    );
    let codex_launch = &crate::agents::find_definition("codex")
        .unwrap()
        .spec()
        .launch;
    let codex_values = |field| -> Vec<String> {
        codex_launch
            .preset_arg_matcher(field)
            .unwrap()
            .occurrences(&coder_cell.args)
            .into_iter()
            .map(|occurrence| occurrence.value)
            .collect()
    };
    assert_eq!(
        codex_values(crate::agents::PresetField::Model),
        vec!["gpt-5".to_owned()],
        "restored coder argv must keep stored model: {:?}",
        coder_cell.args
    );
    assert_eq!(
        codex_values(crate::agents::PresetField::Effort),
        vec!["high".to_owned()],
        "restored coder argv must keep stored effort: {:?}",
        coder_cell.args
    );
}

#[test]
fn member_posture_keeps_role_layers_for_a_restart() {
    let (mut teams, profiles, _) = team_configs();
    let binding = &mut teams.0.get_mut("forge").unwrap().roles[0];
    binding.mode = Some(crate::agents::PermissionMode::Ask);
    binding.effort = Some("high".into());
    let mut planner = team_agent("claude", "planner", "planner", "/repo/forge", 1);
    planner.profile = Some("claude-plan".into());
    planner.record = Some(Box::new(crate::agents::LaunchRecord {
        model: Some("opus".into()),
        ..Default::default()
    }));
    let request = PostureRequest {
        record: planner.record.as_deref(),
        profile: planner.profile.as_deref(),
        kind: &planner.kind,
        stamped_mode: planner.mode,
        stamped_tier: None,
        stamped_middleware: None,
        stamped_labels: None,
    };

    let posture = resolve_member_posture(
        request,
        &profiles,
        None,
        &teams,
        planner.team.as_deref(),
        planner.role.as_deref(),
        &crate::config::Selection::default(),
    );
    assert_eq!(posture.degraded, None);
    assert_eq!(
        posture.launch.mode,
        Some(crate::agents::PermissionMode::Ask)
    );
    assert_eq!(posture.launch.effort.as_deref(), Some("high"));
    assert_eq!(posture.launch.model.as_deref(), Some("opus"));

    let roleless = resolve_member_posture(
        request,
        &profiles,
        None,
        &teams,
        None,
        None,
        &crate::config::Selection::default(),
    );
    assert_eq!(
        roleless.launch.mode,
        Some(crate::agents::PermissionMode::Auto)
    );
    assert_eq!(roleless.launch.effort, None);
}

#[test]
fn recorded_cross_provider_cohorts_match_without_a_tier() {
    for base in [Some("codex"), None] {
        let mut agent = agent("codex", "a1", "/repo", 1);
        agent.profile = Some("planner".into());
        agent.record = Some(Box::new(crate::agents::LaunchRecord {
            model: Some("gpt-6-sol".into()),
            agent: base.map(str::to_owned),
            ..Default::default()
        }));
        agent.team = Some("forge".into());
        agent.launch_group = Some("group".into());
        let cell = profile_cell("claude", "planner");
        let pool = [&agent];
        assert!(
            match_single_cohort(&pool, &cell)[0].is_some(),
            "base {base:?}"
        );
        assert!(match_team_cohort(&pool, std::slice::from_ref(&cell), "forge")[0].is_some());
        assert!(match_inline_cohort(&pool, &[cell])[0].is_some());
    }
}

fn staged_member_configs() -> (TeamsConfig, ProfilesConfig, CommandsConfig) {
    let (mut teams, mut profiles, commands) = team_configs();
    let team = teams.0.get_mut("forge").unwrap();
    team.layout = Some("planner".into());
    team.roles.truncate(1);
    team.roles[0].owns = vec!["Plan".into()];
    profiles
        .0
        .get_mut("claude-plan")
        .unwrap()
        .system_prompt_file = Some(crate::config::PromptSource::Text {
        origin: "/role.md".into(),
        text: "Role".into(),
    });
    (teams, profiles, commands)
}

#[test]
fn member_posture_carries_the_fresh_team_prompt_layer() {
    use crate::harness::team_prompt::{Consensus, TeamPrompt};

    let mut actual = Vec::new();
    let mut expected = Vec::new();
    let (mut teams, profiles, commands) = staged_member_configs();
    let team = teams.0.get_mut("forge").unwrap();
    team.append_system_prompt_files = vec![crate::config::PromptSource::Text {
        origin: "/team.md".into(),
        text: "Team instructions".into(),
    }];
    let layer = Some(TeamPrompt {
        consensus: Consensus::BuiltIn,
        files: team.append_system_prompt_files.clone(),
    });
    let fresh = crate::harness::spec::resolve_team("forge", &teams, &profiles, &commands).unwrap();
    assert_eq!(fresh.agent_cells().next().unwrap().team_prompt, layer);
    let kind = AgentKind::new_unchecked("claude");
    let request = PostureRequest {
        record: None,
        profile: Some("claude-plan"),
        kind: &kind,
        stamped_mode: None,
        stamped_tier: None,
        stamped_middleware: None,
        stamped_labels: None,
    };
    let posture = resolve_member_posture(
        request,
        &profiles,
        None,
        &teams,
        Some("forge"),
        Some("planner"),
        &crate::config::Selection::default(),
    );
    actual.push((posture.degraded, posture.launch.team_prompt));
    expected.push((None, layer.clone()));

    let team = teams.0.get_mut("forge").unwrap();
    team.roles
        .push(toml::from_str("role = 'broken'\nprofile = 'deleted'").unwrap());
    let posture = resolve_member_posture(
        request,
        &profiles,
        None,
        &teams,
        Some("forge"),
        Some("planner"),
        &crate::config::Selection::default(),
    );
    actual.push((posture.degraded, posture.launch.team_prompt));
    expected.push((None, layer));
    assert_eq!(actual, expected);
}

#[test]
fn member_posture_keeps_the_fresh_team_prompt_layer_and_discards_legacy_agent() {
    let (teams, mut profiles, commands) = staged_member_configs();
    let base = profiles
        .0
        .get_mut("claude-plan")
        .unwrap()
        .system_prompt_file
        .take();
    let mut claude_base = profile("claude");
    claude_base.kind_base = true;
    claude_base.system_prompt_file = base;
    profiles.0.insert("claude".into(), claude_base);
    let fresh = crate::harness::spec::resolve_spec_with_selection(
        Some("forge.planner"),
        &profiles,
        &profiles,
        &commands,
        &teams,
        crate::config::Selection::default(),
    )
    .unwrap();
    let expected = fresh.agent_cells().next().unwrap().team_prompt.clone();
    assert!(expected.is_some());
    let record = crate::agents::LaunchRecord {
        agent: Some("legacy-base".into()),
        ..Default::default()
    };
    let posture = resolve_member_posture(
        PostureRequest {
            record: Some(&record),
            profile: Some("claude-plan"),
            kind: &AgentKind::new_unchecked("claude"),
            stamped_mode: None,
            stamped_tier: None,
            stamped_middleware: None,
            stamped_labels: None,
        },
        &profiles,
        None,
        &teams,
        Some("forge"),
        Some("planner"),
        &crate::config::Selection::default(),
    );
    assert_eq!(
        (
            posture.degraded,
            posture.launch.team_prompt,
            posture.launch.discarded_legacy_agent.as_deref()
        ),
        (None, expected, Some("legacy-base"))
    );
}

#[test]
fn member_posture_omits_inapplicable_team_layers() {
    let mut actual = Vec::new();
    for case in [
        "unstaged",
        "baseless",
        "deleted-team",
        "deleted-role",
        "solo",
    ] {
        let (mut teams, mut profiles, _) = staged_member_configs();
        let team = teams.0.get_mut("forge").unwrap();
        if case == "unstaged" {
            team.roles[0].owns.clear();
        }
        if case == "baseless" {
            profiles
                .0
                .get_mut("claude-plan")
                .unwrap()
                .system_prompt_file = None;
        }
        let kind = AgentKind::new_unchecked("claude");
        let request = PostureRequest {
            record: None,
            profile: Some("claude-plan"),
            kind: &kind,
            stamped_mode: None,
            stamped_tier: None,
            stamped_middleware: None,
            stamped_labels: None,
        };
        let posture = resolve_member_posture(
            request,
            &profiles,
            None,
            &teams,
            (case != "solo").then_some(if case == "deleted-team" {
                "deleted"
            } else {
                "forge"
            }),
            Some(if case == "deleted-role" {
                "deleted"
            } else {
                "planner"
            }),
            &crate::config::Selection::default(),
        );
        if case == "solo" {
            assert_eq!(posture, resolve_posture(request, &profiles, None));
        }
        actual.push((posture.degraded, posture.launch.team_prompt));
    }
    assert_eq!(actual, vec![(None, None); 5]);
}

#[test]
fn member_posture_rejects_undeliverable_team_layers() {
    let (mut teams, mut profiles, _) = staged_member_configs();
    let team = teams.0.get_mut("forge").unwrap();
    profiles
        .0
        .get_mut("claude-plan")
        .unwrap()
        .system_prompt_file = None;
    team.append_system_prompt_files = vec![crate::config::PromptSource::Text {
        origin: "/team.md".into(),
        text: "Team instructions".into(),
    }];
    let posture = resolve_member_posture(
        PostureRequest {
            record: None,
            profile: Some("claude-plan"),
            kind: &AgentKind::new_unchecked("claude"),
            stamped_mode: None,
            stamped_tier: None,
            stamped_middleware: None,
            stamped_labels: None,
        },
        &profiles,
        None,
        &teams,
        Some("forge"),
        Some("planner"),
        &crate::config::Selection::default(),
    );
    assert_eq!(
        posture.degraded.map(|reason| reason.to_string()),
        Some(format!(
            "team `forge` sets consensus or a team prompt, but role `planner` (claude) has no \
             base system prompt to compose them onto; give role planner's profile a body or \
             `traits:` or pass `--system-prompt-file`, or write {} with a nonempty body as the \
             claude harness base (run `rimz agents validate` if it did not load)",
            crate::disk::paths::agents_home()
                .join("agents/claude.md")
                .display()
        ))
    );
}

#[test]
fn member_posture_degrades_when_team_prompt_files_are_missing() {
    let directory = tempfile::tempdir().unwrap();
    let missing = directory.path().join("missing.md");
    let (mut teams, profiles, _) = staged_member_configs();
    let team = teams.0.get_mut("forge").unwrap();
    team.append_system_prompt_files = vec![missing.clone().into()];
    let posture = resolve_member_posture(
        PostureRequest {
            record: None,
            profile: Some("claude-plan"),
            kind: &AgentKind::new_unchecked("claude"),
            stamped_mode: None,
            stamped_tier: None,
            stamped_middleware: None,
            stamped_labels: None,
        },
        &profiles,
        None,
        &teams,
        Some("forge"),
        Some("planner"),
        &crate::config::Selection::default(),
    );
    assert!(matches!(
        posture.degraded,
        Some(PostureDegrade::PromptFileMissing { profile, reason })
            if profile == "claude-plan" && reason.contains(missing.to_str().unwrap())
                && reason.contains("append-system-prompt-files")
    ));
}

#[test]
fn replacement_base_keeps_saved_mode() {
    check_replacement_base(None);
}

#[test]
fn replacement_base_rescues_a_deleted_base() {
    check_replacement_base(Some("deleted"));
}

fn check_replacement_base(saved_base: Option<&str>) {
    let profiles = profiles("planner", profile("claude"));
    let mut agent = agent("claude", "a1", "/repo", 1);
    agent.profile = Some("planner".into());
    agent.mode = Some(PermissionMode::Yolo);
    agent.record = Some(Box::new(crate::agents::LaunchRecord {
        agent: saved_base.map(str::to_owned),
        ..Default::default()
    }));
    let mut layout = LayoutSpec::single(crate::harness::spec::Cell::Agent(
        crate::harness::spec::profile_cell("planner", &profiles).unwrap(),
    ));
    restore_routed_cells(
        &mut layout,
        &[CohortSeed::Resume(Box::new(agent))],
        &profiles,
        None,
        &ResumeOverrides {
            selection: crate::config::Selection::default()
                .harness(Some(crate::agents::resolve_harness("claude").unwrap())),
            ..Default::default()
        },
    )
    .unwrap();
    let cell = layout.agent_cells().next().unwrap();
    assert_eq!(cell.launch.mode, Some(PermissionMode::Yolo));
    assert!(cell.args.contains(&"--dangerously-skip-permissions".into()));
    let rec = cell.launch.record.as_ref().unwrap();
    assert_eq!(rec.harness.as_deref(), Some("claude"));
    assert_eq!(rec.agent, None);
}

#[test]
fn legacy_cohort_resume_preserves_the_resolved_team_prompts() {
    use crate::harness::team_prompt::{Consensus, TeamPrompt};

    let mut worker = profile("claude");
    worker.system_prompt_file = Some(crate::config::PromptSource::Text {
        origin: "/definitions/worker.md".into(),
        text: "Worker".into(),
    });
    let profiles = profiles("worker", worker);
    for (fresh, recorded_profile, recorded) in [
        (false, false, false),
        (false, false, true),
        (false, true, false),
        (true, false, false),
    ] {
        let mut cell = crate::harness::spec::profile_cell("worker", &profiles).unwrap();
        cell.team_prompt = Some(TeamPrompt {
            consensus: Consensus::BuiltIn,
            files: vec![crate::config::PromptSource::Text {
                origin: "/definitions/team.md".into(),
                text: "Team instructions".into(),
            }],
        });
        let base = cell.system_prompt_file.clone();
        let team_prompt = cell.team_prompt.clone();
        let mut layout = LayoutSpec::single(crate::harness::spec::Cell::Agent(cell));
        let mut agent = agent("claude", "a1", "/repo", 1);
        agent.profile = recorded_profile.then(|| "worker".into());
        agent.record = recorded.then(|| Box::new(crate::agents::LaunchRecord::default()));
        let seeds = [if fresh {
            CohortSeed::Fresh
        } else {
            CohortSeed::Resume(Box::new(agent))
        }];
        let result =
            restore_routed_cells(&mut layout, &seeds, &profiles, None, &Default::default());
        result.unwrap();
        let cell = layout.agent_cells().next().unwrap();
        assert_eq!(cell.system_prompt_file, base);
        assert_eq!(cell.team_prompt, team_prompt);
        assert!(cell.launch.record.is_some());
    }
}

#[test]
fn cohort_alias_replay_uses_the_durable_record_not_the_finalized_cell() {
    check_cohort_alias_replay(None);
}

#[test]
fn legacy_model_override_bypasses_observed_alias_replay() {
    check_cohort_alias_replay(Some("sol"));
}

#[test]
fn legacy_tier_override_bypasses_observed_alias_replay() {
    check_cohort_alias_replay(Some("tier"));
}

fn check_cohort_alias_replay(override_model: Option<&str>) {
    let mut profile = profile("codex");
    profile.model = Some("sol".into());
    let profiles = profiles("planner", profile);
    let root = tempfile::tempdir().unwrap();
    let runtime =
        RuntimePaths::under(WorkspaceId::from_project_root(root.path()), root.path()).unwrap();
    let store = crate::Store::open(
        crate::StatePaths::under(WorkspaceId::from_project_root(root.path()), root.path()).unwrap(),
        runtime.clone(),
    )
    .unwrap();
    let machine = toml::from_str("[models.codex]\nsol = { id = 'gpt-6-sol' }").unwrap();
    let tiers = crate::config::tiers::TierConfig::default();
    for record in [None, Some("sol")] {
        let (expected_model, expected_record) = if record.is_none() && override_model.is_none() {
            ("observed-model", "observed-model")
        } else {
            ("gpt-6-sol", "sol")
        };
        let mut agent = agent("codex", "a1", "/repo", 1);
        agent.profile = Some("planner".into());
        agent.model = Some("observed-model".into());
        agent.record = record.map(|model| {
            Box::new(crate::agents::LaunchRecord {
                model: Some(model.into()),
                ..Default::default()
            })
        });
        let mut layout = LayoutSpec::single(crate::harness::spec::Cell::Agent(
            crate::harness::spec::profile_cell("planner", &profiles).unwrap(),
        ));
        let seeds = vec![CohortSeed::Resume(Box::new(agent.clone()))];
        restore_routed_cells(
            &mut layout,
            &seeds,
            &profiles,
            None,
            &ResumeOverrides {
                preset: crate::agents::LaunchPreset {
                    model: override_model
                        .filter(|value| *value != "tier")
                        .map(str::to_owned),
                    ..Default::default()
                },
                selection: crate::config::Selection::new(&tiers).tier(
                    (override_model == Some("tier"))
                        .then_some(crate::config::tiers::ModelTier::Junior),
                ),
                ..Default::default()
            },
        )
        .unwrap();
        let panes = compile_layout_panes(
            &layout,
            LayoutPaneParams {
                pick_session: false,
                runtime: &runtime,
                cwd: root.path(),
                cleanup_worktree: false,
                in_place: false,
                resume_seeds: Some(&seeds),
                launch_identities: &[],
                agents: &[],
                reminder_section: None,
                leader_run: None,
            },
        )
        .unwrap();
        let mut request = decode_exec_request(&panes.columns[0].panes[0].argv);
        crate::harness::launch_plan::resolve_model(
            &mut request,
            &machine,
            &runtime,
            &crate::agents::ProviderLogin::default_for(agent.kind.clone()),
            Some(&agent),
            None,
            &Default::default(),
        )
        .unwrap();
        assert_eq!(
            request.identity.params.model.as_deref(),
            Some(expected_model)
        );
        assert!(
            request
                .action
                .extra_args()
                .windows(2)
                .any(|args| args == ["--model", expected_model])
        );
        assert_eq!(
            request
                .identity
                .params
                .record
                .as_ref()
                .unwrap()
                .model
                .as_deref(),
            Some(expected_record)
        );
        store
            .attach_agent_pane(
                &agent.kind,
                &agent.agent_id,
                None,
                &crate::ids::LoginName::default(),
                "resume-test",
                &pane_id("terminal_a1"),
                crate::pane::RuntimeOwner::new(
                    crate::pane::RuntimeOwnerKind::Agent,
                    "a1",
                    42,
                    None,
                ),
                None,
                None,
                Some(&request.identity.params),
            )
            .unwrap();
        let events = store.read_events().unwrap();
        let crate::store::event::EventKind::AgentAttach(attach) = events.last().unwrap().kind()
        else {
            panic!("resume attach");
        };
        assert_eq!(
            attach.record.unwrap().model.as_deref(),
            Some(expected_record)
        );
    }
}

#[test]
fn untiered_resume_rebuilds_the_record_and_saves_overrides() {
    let mut profiles = profiles("planner", profile("claude"));
    profiles.0.insert("coder".into(), profile("codex"));
    let mut agent = agent("claude", "a1", "/repo", 1);
    agent.profile = Some("planner".into());
    agent.record = Some(Box::new(crate::agents::LaunchRecord {
        model: Some("opus[1m]".into()),
        effort: Some("high".into()),
        fast: None,
        agent: None,
        auto_compact: None,
        ..Default::default()
    }));
    let mut layout = LayoutSpec::single(crate::harness::spec::Cell::Agent(
        crate::harness::spec::profile_cell("planner", &profiles).unwrap(),
    ));
    let mut seeds = vec![CohortSeed::Resume(Box::new(agent))];
    restore_routed_cells(&mut layout, &seeds, &profiles, None, &Default::default()).unwrap();
    assert_eq!(
        layout.agent_cells().next().unwrap().launch.model.as_deref(),
        Some("opus[1m]")
    );
    let overrides = ResumeOverrides {
        preset: crate::agents::LaunchPreset {
            model: Some("sonnet".into()),
            effort: Some("low".into()),
            ..Default::default()
        },
        ..Default::default()
    };
    restore_routed_cells(&mut layout, &seeds, &profiles, None, &overrides).unwrap();
    let cell = layout.agent_cells().next().unwrap();
    let record = cell.launch.record.as_ref().unwrap();
    assert_eq!(record.model.as_deref(), Some("sonnet"));
    assert_eq!(record.effort.as_deref(), Some("low"));
    assert!(cell.launch.tier.is_none());
    let mut coder = super::agent("codex", "a2", "/repo", 1);
    coder.profile = Some("coder".into());
    seeds.push(CohortSeed::Resume(Box::new(coder)));
    seeds.push(CohortSeed::Fresh);
    for name in ["coder", "planner"] {
        layout.columns[0]
            .rows
            .push(crate::harness::spec::Cell::Agent(
                crate::harness::spec::profile_cell(name, &profiles).unwrap(),
            ));
    }
    let refused = restore_routed_cells(&mut layout, &seeds, &profiles, None, &overrides)
        .unwrap_err()
        .to_string();
    assert!(
        refused.contains("this session is codex, but --model sonnet runs on claude"),
        "{refused}"
    );
    let overrides = ResumeOverrides {
        preset: crate::agents::LaunchPreset {
            model: Some("custom".into()),
            effort: Some("low".into()),
            ..Default::default()
        },
        ..Default::default()
    };
    restore_routed_cells(&mut layout, &seeds, &profiles, None, &overrides).unwrap();
    for cell in layout.agent_cells() {
        let record = cell.launch.record.as_ref().unwrap();
        assert_eq!(record.model.as_deref(), Some("custom"));
        assert_eq!(record.effort.as_deref(), Some("low"));
    }
}

#[test]
fn absent_record_effort_reaches_the_cohort_exec_request() {
    let mut planner = profile("claude");
    planner.effort = Some("medium".into());
    let profiles = profiles("planner", planner);
    let mut agent = agent("claude", "a1", "/repo", 1);
    agent.profile = Some("planner".into());
    agent.record = Some(Box::new(crate::agents::LaunchRecord {
        model: Some("opus".into()),
        ..Default::default()
    }));
    let mut layout = LayoutSpec::single(crate::harness::spec::Cell::Agent(
        crate::harness::spec::profile_cell("planner", &profiles).unwrap(),
    ));
    let seeds = [CohortSeed::Resume(Box::new(agent))];
    restore_routed_cells(&mut layout, &seeds, &profiles, None, &Default::default()).unwrap();
    let root = tempfile::tempdir().unwrap();
    let runtime =
        RuntimePaths::under(WorkspaceId::from_project_root(root.path()), root.path()).unwrap();
    let panes = compile_layout_panes(
        &layout,
        LayoutPaneParams {
            pick_session: false,
            runtime: &runtime,
            cwd: root.path(),
            cleanup_worktree: false,
            in_place: false,
            resume_seeds: Some(&seeds),
            launch_identities: &[],
            agents: &[],
            reminder_section: None,
            leader_run: None,
        },
    )
    .unwrap();
    let request = decode_exec_request(&panes.columns[0].panes[0].argv);
    let params = &request.identity.params;
    assert_eq!(params.effort.as_deref(), Some("medium"));
    assert_eq!(
        params.record.as_ref().unwrap().effort.as_deref(),
        Some("medium")
    );
    let matcher = find_definition("claude")
        .unwrap()
        .spec()
        .launch
        .preset_arg_matcher(crate::agents::PresetField::Effort)
        .unwrap();
    assert_eq!(
        matcher
            .occurrences(request.action.extra_args())
            .into_iter()
            .map(|arg| arg.value)
            .collect::<Vec<_>>(),
        ["medium"]
    );
}

#[test]
fn resume_overrides_keep_provider_args_and_record_in_sync() {
    use crate::config::tiers::ModelTier;
    let (_definitions, profiles) = tiered_claude("planner", None);
    let tiers = crate::config::tiers::TierConfig::default();
    let root = tempfile::tempdir().unwrap();
    let runtime =
        RuntimePaths::under(WorkspaceId::from_project_root(root.path()), root.path()).unwrap();
    let claude = crate::agents::resolve_harness("claude").unwrap();
    for harness in [None, Some(claude)] {
        for tier in [None, Some(ModelTier::Principal)] {
            for (model, effort) in [
                (None, None),
                (Some("sonnet[1m]"), None),
                (None, Some("medium")),
                (Some("sonnet[1m]"), Some("medium")),
            ] {
                let mut agent = agent("claude", "a1", "/repo", 1);
                agent.profile = Some("planner".into());
                agent.record = Some(Box::new(crate::agents::LaunchRecord {
                    model: Some("opus[1m]".into()),
                    effort: Some("xhigh".into()),
                    fast: None,
                    agent: Some("reviewer".into()),
                    auto_compact: None,
                    ..Default::default()
                }));
                let mut layout = LayoutSpec::single(crate::harness::spec::Cell::Agent(
                    crate::harness::spec::profile_cell("planner", &profiles).unwrap(),
                ));
                let seeds = [CohortSeed::Resume(Box::new(agent))];
                let restored = restore_routed_cells(
                    &mut layout,
                    &seeds,
                    &profiles,
                    None,
                    &ResumeOverrides {
                        selection: crate::config::Selection::new(&tiers)
                            .tier(tier)
                            .harness(harness),
                        preset: crate::agents::LaunchPreset {
                            model: model.map(str::to_owned),
                            effort: effort.map(str::to_owned),
                            ..Default::default()
                        },
                        ..Default::default()
                    },
                );
                if tier.is_some() && model.is_some() {
                    // Clap keeps the pair apart; the engine refuses it as well.
                    let restored = format!("{restored:?}");
                    assert!(
                        restored.contains("choose one of --tier and --model"),
                        "{restored}"
                    );
                    continue;
                }
                restored.unwrap();
                let cell = layout.agent_cells().next().unwrap();
                let record = cell.launch.record.as_ref().unwrap();
                let panes = compile_layout_panes(
                    &layout,
                    LayoutPaneParams {
                        pick_session: false,
                        runtime: &runtime,
                        cwd: root.path(),
                        cleanup_worktree: false,
                        in_place: false,
                        resume_seeds: Some(&seeds),
                        launch_identities: &[],
                        agents: &[],
                        reminder_section: None,
                        leader_run: None,
                    },
                )
                .unwrap();
                let request = decode_exec_request(&panes.columns[0].panes[0].argv);
                for (flag, expected) in [("--model", &record.model), ("--effort", &record.effort)] {
                    let values = request
                        .action
                        .extra_args()
                        .windows(2)
                        .filter(|pair| pair[0] == flag)
                        .map(|pair| pair[1].as_str())
                        .collect::<Vec<_>>();
                    assert_eq!(
                        values,
                        vec![expected.as_deref().unwrap()],
                        "{harness:?} {tier:?} {model:?} {effort:?}: {flag}"
                    );
                }
                assert_eq!(record.model, request.identity.params.model);
                assert_eq!(record.effort, request.identity.params.effort);
                assert_eq!(
                    record.model.as_deref(),
                    model.or(Some(if tier.is_some() { "fable" } else { "opus[1m]" }))
                );
                assert_eq!(record.agent, None);
                assert_eq!(
                    record.harness.as_deref(),
                    harness.map(crate::agents::Runtime::name)
                );
                assert_eq!(cell.discarded_legacy_agent.as_deref(), Some("reviewer"));
                if let Some(stamp) = &cell.launch.tier {
                    assert_eq!(record.model.as_deref(), Some(stamp.model.as_str()));
                }
                assert_eq!(
                    cell.launch.tier.is_some(),
                    tier.is_some() && model.is_none()
                );
                let reopened = resolve_posture(
                    PostureRequest {
                        profile: Some("planner"),
                        kind: &cell.kind,
                        stamped_mode: cell.launch.mode,
                        stamped_tier: cell.launch.tier.as_deref(),
                        stamped_middleware: cell.launch.middleware.as_deref(),
                        stamped_labels: Some(&cell.launch.labels),
                        record: Some(record),
                    },
                    &profiles,
                    None,
                );
                assert!(reopened.degraded.is_none());
                assert_eq!(reopened.launch.record.as_ref().unwrap().agent, None);
                assert_eq!(reopened.launch.discarded_legacy_agent, None);
            }
        }
    }
}

#[test]
fn mini_cohort_restore_replays_and_can_drop_the_variant() {
    let profiles = project_profiles(&[("worker", "description: Worker\nharness: opencode-mini\n")]);
    let mut saved = team_agent("opencode", "mini", "coder", "/repo", 1);
    saved.profile = Some("worker".into());
    saved.record = Some(Box::default());
    let seeds = [CohortSeed::Resume(Box::new(saved))];
    let full = crate::agents::resolve_harness("opencode").unwrap();
    let actual = [None, Some(full)].map(|harness| {
        let mut layout = LayoutSpec::single(crate::harness::spec::Cell::agent(
            AgentKind::new_unchecked("opencode"),
        ));
        restore_routed_cells(
            &mut layout,
            &seeds,
            &profiles,
            None,
            &ResumeOverrides {
                selection: crate::config::Selection::default().harness(harness),
                ..Default::default()
            },
        )
        .map(|_| {
            let cell = layout.agent_cells().next().unwrap();
            (
                cell.kind.to_string(),
                cell.args.first().map(String::as_str) == Some("mini"),
            )
        })
        .map_err(|error| error.to_string())
    });
    assert_eq!(
        actual,
        [
            Ok(("opencode".into(), true)),
            Ok(("opencode".into(), false))
        ]
    );
}

#[test]
fn resume_harness_override_requires_same_kind_and_records_harness() {
    let profiles = project_profiles(&[
        ("planner", "description: Planner\nharness: claude\n"),
        ("coder", "description: Coder\nharness: codex\n"),
    ]);
    let claude = crate::agents::resolve_harness("claude").unwrap();
    let codex = crate::agents::resolve_harness("codex").unwrap();
    let mut layout = LayoutSpec::single(crate::harness::spec::Cell::Agent(
        crate::harness::spec::profile_cell("planner", &profiles).unwrap(),
    ));
    let mut agent = agent("claude", "a1", "/repo", 1);
    agent.profile = Some("planner".into());
    agent.record = Some(Box::new(crate::agents::LaunchRecord {
        model: Some("opus".into()),
        ..Default::default()
    }));
    let mut seeds = vec![CohortSeed::Resume(Box::new(agent))];
    restore_routed_cells(
        &mut layout,
        &seeds,
        &profiles,
        None,
        &ResumeOverrides {
            selection: crate::config::Selection::default().harness(Some(claude)),
            ..Default::default()
        },
    )
    .unwrap();
    let cell = layout.agent_cells().next().unwrap();
    assert_eq!(cell.launch.profile.as_deref(), Some("planner"));
    assert_eq!(
        cell.launch.record.as_ref().unwrap().harness.as_deref(),
        Some("claude")
    );
    assert_eq!(cell.launch.record.as_ref().unwrap().agent, None);
    assert_eq!(cell.launch.model.as_deref(), Some("opus"));
    assert!(!cell.resume_model_override);
    let err = restore_routed_cells(
        &mut layout,
        &seeds,
        &profiles,
        None,
        &ResumeOverrides {
            selection: crate::config::Selection::default().harness(Some(codex)),
            ..Default::default()
        },
    )
    .unwrap_err()
    .to_string();
    assert!(!err.contains("no longer resolves"), "{err}");
    assert!(
        err.contains("claude") && err.contains("codex") && err.contains("fresh"),
        "{err}"
    );
    let mut coder = super::agent("codex", "a2", "/repo", 1);
    coder.profile = Some("coder".into());
    seeds.push(CohortSeed::Resume(Box::new(coder)));
    layout.columns[0]
        .rows
        .push(crate::harness::spec::Cell::Agent(
            crate::harness::spec::profile_cell("coder", &profiles).unwrap(),
        ));
    let err = restore_routed_cells(
        &mut layout,
        &seeds,
        &profiles,
        None,
        &ResumeOverrides {
            selection: crate::config::Selection::default().harness(Some(claude)),
            ..Default::default()
        },
    )
    .unwrap_err()
    .to_string();
    assert!(
        err.contains("claude") && err.contains("codex") && err.contains("fresh"),
        "{err}"
    );
}

#[test]
fn resume_tier_is_same_kind_and_never_climbs() {
    use crate::config::tiers::ModelTier;
    let mut profiles = profiles("planner", routed_profile());
    let mut coder_profile = routed_profile();
    coder_profile.agent = "codex".into();
    coder_profile.model = Some("astra".into());
    profiles.0.insert("coder".into(), coder_profile);
    let tiers: crate::config::tiers::TierConfig =
        toml::from_str("principal = ['gpt-6-sol']").unwrap();
    let mut layout = LayoutSpec::single(crate::harness::spec::Cell::Agent(
        crate::harness::spec::profile_cell("planner", &profiles).unwrap(),
    ));
    let mut agent = agent("claude", "a1", "/repo", 1);
    agent.profile = Some("planner".into());
    let mut seeds = vec![CohortSeed::Resume(Box::new(agent))];
    restore_routed_cells(
        &mut layout,
        &seeds,
        &profiles,
        None,
        &ResumeOverrides {
            selection: crate::config::Selection::new(&tiers).tier(Some(ModelTier::Junior)),
            ..Default::default()
        },
    )
    .unwrap();
    let cell = layout.agent_cells().next().unwrap();
    assert_eq!(cell.launch.tier.as_ref().unwrap().tier, ModelTier::Junior);
    assert_eq!(
        cell.launch.record.as_ref().unwrap().model.as_deref(),
        Some("sonnet")
    );
    let err = restore_routed_cells(
        &mut layout,
        &seeds,
        &profiles,
        None,
        &ResumeOverrides {
            selection: crate::config::Selection::new(&tiers).tier(Some(ModelTier::Principal)),
            ..Default::default()
        },
    )
    .unwrap_err()
    .to_string();
    assert!(!err.contains("no longer resolves"), "{err}");
    assert!(
        err.contains("principal")
            && err.contains("claude")
            && err.contains("junior")
            && err.contains("senior"),
        "{err}"
    );
    let mut coder = super::agent("codex", "a2", "/repo", 1);
    coder.profile = Some("coder".into());
    seeds.insert(0, CohortSeed::Resume(Box::new(coder)));
    layout.columns[0].rows.insert(
        0,
        crate::harness::spec::Cell::Agent(
            crate::harness::spec::profile_cell("coder", &profiles).unwrap(),
        ),
    );
    let err = restore_routed_cells(
        &mut layout,
        &seeds,
        &profiles,
        None,
        &ResumeOverrides {
            selection: crate::config::Selection::new(&tiers).tier(Some(ModelTier::Principal)),
            ..Default::default()
        },
    )
    .unwrap_err()
    .to_string();
    assert!(err.contains("principal") && err.contains("claude"), "{err}");
}

#[test]
fn unavailable_resume_tier_keeps_the_requested_row() {
    use crate::config::tiers::ModelTier;
    let profiles = profiles("planner", routed_profile());
    let tiers = crate::config::tiers::TierConfig::default();
    let mut layout = LayoutSpec::single(crate::harness::spec::Cell::Agent(
        crate::harness::spec::profile_cell("planner", &profiles).unwrap(),
    ));
    let mut agent = agent("claude", "a1", "/repo", 1);
    agent.profile = Some("planner".into());
    restore_routed_cells(
        &mut layout,
        &[CohortSeed::Resume(Box::new(agent))],
        &profiles,
        None,
        &ResumeOverrides {
            selection: crate::config::Selection::new(&tiers)
                .tier(Some(ModelTier::Junior))
                .availability(|_, _| Some(crate::agents::TierSkipReason::LoggedOut)),
            ..Default::default()
        },
    )
    .expect("availability is best-effort, as in the fresh-launch tier walk");
    let cell = layout.agent_cells().next().unwrap();
    let stamp = cell.launch.tier.as_ref().unwrap();
    assert_eq!(stamp.tier, ModelTier::Junior);
    assert_eq!(stamp.model, "sonnet");
    assert!(stamp.skipped.is_empty());
}

#[test]
fn team_hold_table() {
    let root = tempfile::tempdir().unwrap();
    let path = root.path().to_str().unwrap();
    let present = in_lane(
        AgentState {
            ..team_agent("claude", "present", "lead", path, 10)
        },
        "held",
    );
    let ended = AgentState {
        ended_at: Some(Timestamp::now()),
        ..present.clone()
    };
    let other = in_lane(
        AgentState {
            team: Some("other".into()),
            ..team_agent("claude", "other", "lead", path, 0)
        },
        "held",
    );
    let ended_other = AgentState {
        ended_at: Some(Timestamp::now()),
        ..other.clone()
    };
    let live_hold = Some(TeamHold {
        instance: "forge#held".parse().unwrap(),
        checkout: root.path().into(),
        reason: TeamHoldReason::LiveMember,
    });
    let board_hold = Some(TeamHold {
        instance: "forge#held".parse().unwrap(),
        checkout: root.path().into(),
        reason: TeamHoldReason::BoardStage("Plan".into()),
    });
    let cases = [
        (vec![present.clone()], None, live_hold.clone()),
        (
            vec![ended.clone()],
            Some("Stage: Plan (@planner)"),
            board_hold.clone(),
        ),
        (vec![ended.clone()], Some("Stage: Done"), None),
        (vec![ended.clone()], None, None),
        (vec![ended.clone()], Some("No stage"), None),
        (vec![], Some("Stage: Plan"), None),
        (
            vec![team_agent("claude", "elsewhere", "lead", "/other", 0)],
            None,
            None,
        ),
        (
            vec![present.clone(), ended_other.clone()],
            Some("Stage: Plan"),
            live_hold.clone(),
        ),
        (
            vec![in_lane(
                AgentState {
                    worktree_path: Some(root.path().join("child/..").display().to_string()),
                    lane: None,
                    ..present.clone()
                },
                "held",
            )],
            None,
            Some(TeamHold {
                instance: "forge#held".parse().unwrap(),
                checkout: root.path().join("child/.."),
                reason: TeamHoldReason::LiveMember,
            }),
        ),
        (
            vec![present, other],
            None,
            Some(TeamHold {
                instance: "other#held".parse().unwrap(),
                checkout: root.path().into(),
                reason: TeamHoldReason::LiveMember,
            }),
        ),
        (
            vec![ended.clone(), ended_other],
            Some("Stage: Plan"),
            Some(TeamHold {
                instance: "other#held".parse().unwrap(),
                checkout: root.path().into(),
                reason: TeamHoldReason::BoardStage("Plan".into()),
            }),
        ),
    ];
    let placeholder = AgentState {
        agent_id: "launch_unregistered".into(),
        ..ended.clone()
    };
    let dead_placeholder = AgentState {
        ended_at: None,
        runtime_owner: Some(crate::pane::RuntimeOwner::new(
            crate::pane::RuntimeOwnerKind::Agent,
            "launch_unregistered",
            u32::MAX,
            None,
        )),
        ..placeholder.clone()
    };
    let unknown_placeholder = AgentState {
        ended_at: None,
        pane: None,
        ..placeholder.clone()
    };
    let placeholder_cases = [placeholder.clone(), dead_placeholder, unknown_placeholder]
        .into_iter()
        .flat_map(|agent| {
            [
                (vec![agent.clone()], Some("Stage: Plan"), board_hold.clone()),
                (vec![agent.clone()], Some("Stage: Done"), None),
                (vec![agent.clone()], None, None),
                (vec![agent], Some("No stage"), None),
            ]
        })
        .chain([
            (
                vec![AgentState {
                    ended_at: None,
                    ..placeholder.clone()
                }],
                None,
                live_hold,
            ),
            (
                vec![
                    ended.clone(),
                    AgentState {
                        team: Some("other".into()),
                        last_activity: Timestamp::now(),
                        ..placeholder
                    },
                ],
                Some("Stage: Plan"),
                Some(TeamHold {
                    instance: "other#held".parse().unwrap(),
                    ..board_hold.clone().unwrap()
                }),
            ),
        ]);
    for (index, (agents, board, expected)) in cases.into_iter().chain(placeholder_cases).enumerate()
    {
        let board_path = root.path().join(".rimz/team/blackboard.md");
        std::fs::create_dir_all(board_path.parent().unwrap()).unwrap();
        if let Some(board) = board {
            std::fs::write(&board_path, board).unwrap();
        } else if board_path.exists() {
            std::fs::remove_file(&board_path).unwrap();
        }
        assert_eq!(
            inspect_team_hold(&agents, root.path()),
            expected,
            "case {index}"
        );
    }
}

#[test]
fn channel_hold_table() {
    let root = tempfile::tempdir().unwrap();
    let checkout = root.path().join("X");
    std::fs::create_dir(&checkout).unwrap();
    let present = in_lane(
        AgentState {
            ..team_agent("claude", "present", "lead", checkout.to_str().unwrap(), 10)
        },
        "X",
    );
    let ended = AgentState {
        ended_at: Some(Timestamp::now()),
        ..present.clone()
    };
    let live_hold = TeamHold {
        instance: "forge#X".parse().unwrap(),
        checkout: checkout.clone(),
        reason: TeamHoldReason::LiveMember,
    };
    let other = in_lane(
        AgentState {
            team: Some("other".into()),
            ..team_agent("claude", "other", "lead", checkout.to_str().unwrap(), 0)
        },
        "X",
    );
    let ended_on_y = |secs_ago| {
        in_lane(
            AgentState {
                team: Some("other".into()),
                ended_at: Some(Timestamp::now()),
                ..team_agent(
                    "claude",
                    "on-y",
                    "lead",
                    checkout.to_str().unwrap(),
                    secs_ago,
                )
            },
            "Y",
        )
    };
    let cases = [
        (vec![present.clone()], None, Some(live_hold.clone())),
        (
            vec![ended.clone()],
            Some("Stage: Build"),
            Some(TeamHold {
                reason: TeamHoldReason::BoardStage("Build".into()),
                ..live_hold.clone()
            }),
        ),
        (vec![ended.clone()], Some("Stage: Done"), None),
        (
            vec![ended.clone(), ended_on_y(0)],
            Some("Stage: Build"),
            None,
        ),
        (
            vec![ended.clone(), ended_on_y(20)],
            Some("Stage: Build"),
            Some(TeamHold {
                reason: TeamHoldReason::BoardStage("Build".into()),
                ..live_hold.clone()
            }),
        ),
        (vec![ended.clone()], None, None),
        (
            vec![AgentState {
                channel: None,
                ..present.clone()
            }],
            None,
            Some(live_hold.clone()),
        ),
        (
            vec![in_lane(AgentState { ..present.clone() }, "Y")],
            None,
            None,
        ),
        (
            vec![AgentState {
                worktree_path: None,
                lane: None,
                ..present.clone()
            }],
            None,
            None,
        ),
        (
            vec![present, other],
            None,
            Some(TeamHold {
                instance: "other#X".parse().unwrap(),
                ..live_hold.clone()
            }),
        ),
        (vec![], Some("Stage: Build"), None),
    ];
    let placeholder = AgentState {
        agent_id: "launch_unregistered".into(),
        ..ended.clone()
    };
    let board_hold = TeamHold {
        reason: TeamHoldReason::BoardStage("Build".into()),
        ..live_hold.clone()
    };
    let dead_placeholder = AgentState {
        ended_at: None,
        runtime_owner: Some(crate::pane::RuntimeOwner::new(
            crate::pane::RuntimeOwnerKind::Agent,
            "launch_unregistered",
            u32::MAX,
            None,
        )),
        ..placeholder.clone()
    };
    let unknown_placeholder = AgentState {
        ended_at: None,
        pane: None,
        ..placeholder.clone()
    };
    let placeholder_cases = [placeholder.clone(), dead_placeholder, unknown_placeholder]
        .into_iter()
        .flat_map(|agent| {
            [
                (
                    vec![agent.clone()],
                    Some("Stage: Build"),
                    Some(board_hold.clone()),
                ),
                (vec![agent.clone()], Some("Stage: Done"), None),
                (vec![agent.clone()], None, None),
                (vec![agent], Some("No stage"), None),
            ]
        })
        .chain([
            (
                vec![AgentState {
                    ended_at: None,
                    ..placeholder.clone()
                }],
                None,
                Some(live_hold),
            ),
            (
                vec![
                    ended,
                    AgentState {
                        team: Some("other".into()),
                        last_activity: Timestamp::now(),
                        ..placeholder.clone()
                    },
                ],
                Some("Stage: Build"),
                Some(TeamHold {
                    instance: "other#X".parse().unwrap(),
                    ..board_hold.clone()
                }),
            ),
            (vec![placeholder, ended_on_y(0)], Some("Stage: Build"), None),
        ]);
    for (index, (agents, board, expected)) in cases.into_iter().chain(placeholder_cases).enumerate()
    {
        let board_path = checkout.join(".rimz/team/blackboard.md");
        std::fs::create_dir_all(board_path.parent().unwrap()).unwrap();
        if let Some(board) = board {
            std::fs::write(&board_path, board).unwrap();
        } else if board_path.exists() {
            std::fs::remove_file(&board_path).unwrap();
        }
        assert_eq!(
            inspect_channel_hold(&agents, &"X".parse().unwrap()),
            expected,
            "case {index}"
        );
        for team in ["forge", "other"] {
            assert_eq!(
                inspect_cohort_hold(&agents, team, "X"),
                expected.clone().filter(|hold| hold.instance.team() == team),
                "named hold case {index}"
            );
        }
    }
}

#[test]
fn team_restore_routes_fresh_seats_before_planning() {
    let root = tempfile::tempdir().unwrap();
    let (teams, mut profiles, commands) = team_configs();
    std::fs::create_dir(root.path().join("agents")).unwrap();
    for (name, fields) in [
        ("claude", ""),
        ("codex", ""),
        (
            "claude-plan",
            "harness: claude\ntier: senior\ntools: [Read]\n",
        ),
    ] {
        std::fs::write(
            root.path().join(format!("agents/{name}.md")),
            format!("---\ndescription: Probe\n{fields}---\nCraft."),
        )
        .unwrap();
    }
    let loaded = crate::config::definitions::load(
        root.path(),
        crate::config::definitions::SkillCheck::Skip,
        &commands,
        &root.path().join("config.toml"),
        &crate::config::tiers::TierConfig::default(),
        None,
    );
    assert!(loaded.errors.is_empty(), "{:?}", loaded.errors);
    profiles.0.extend(loaded.agent_profiles.0);
    let mut machine = crate::config::MachineConfig::default();
    machine.agents.teams = teams;
    machine.agents.profiles = profiles;
    machine.agents.commands = commands;
    let config = LaneRestoreConfig::load(&machine, root.path(), |kind, _, _| {
        (kind == "claude").then_some(crate::agents::TierSkipReason::LoggedOut)
    })
    .unwrap();
    let coder = team_agent("codex", "coder", "coder", "/repo/forge", 5);
    for fresh in [false, true] {
        let tabs = plan_team_restore_tabs(
            std::slice::from_ref(&coder),
            &NO_ACCOUNTS,
            &config.effective,
            &config.profiles,
            &config.commands,
            &config.selection,
            Some(Path::new("/repo")),
            &WORKSPACE,
            |_| true,
            |_| true,
            fresh,
            &[],
            dead,
            |_| None,
        )
        .tabs;
        assert_eq!(tabs.len(), 1);
        let cell = tabs[0].layout.agent_cells().next().unwrap();
        assert_eq!(cell.kind.as_str(), "codex");
        assert_eq!(cell.launch.model.as_deref(), Some("astra"));
        assert_eq!(cell.launch.tier.as_ref().unwrap().skipped.len(), 1);
        assert!(matches!(tabs[0].cohort.seeds[0], CohortSeed::Fresh));
    }
}

#[test]
fn stamped_cohort_resume_reapplies_explicit_model_and_effort() {
    let (_root, profiles) = tiered_claude("planner", Some("medium"));
    let agent = AgentState {
        profile: Some("planner".into()),
        tier: Some(tier_stamp("astra")),
        ..agent("codex", "fallback", "/repo/forge", 1)
    };
    let mut layout = LayoutSpec::single(crate::harness::spec::Cell::Agent(
        crate::harness::spec::profile_cell("planner", &profiles).unwrap(),
    ));
    let preset = crate::agents::LaunchPreset {
        model: Some("sol".into()),
        effort: Some("low".into()),
        ..Default::default()
    };
    restore_routed_cells(
        &mut layout,
        &[CohortSeed::Resume(Box::new(agent))],
        &profiles,
        None,
        &ResumeOverrides {
            preset,
            ..Default::default()
        },
    )
    .unwrap();
    let cell = layout.agent_cells().next().unwrap();
    assert_eq!(cell.launch.model.as_deref(), Some("sol"));
    assert_eq!(cell.launch.effort.as_deref(), Some("low"));
    assert!(cell.args.iter().any(|arg| arg == "sol"));
    assert!(cell.args.iter().any(|arg| arg.contains("low")));
}

#[test]
fn stamped_cohort_resume_replays_and_rewrites_fast() {
    let profiles = profiles("coder", profile("codex"));
    let fast_args = |cell: &crate::harness::spec::AgentCell| {
        cell.args
            .iter()
            .filter(|arg| *arg == "service_tier=fast")
            .count()
    };
    let off_args = |cell: &crate::harness::spec::AgentCell| {
        cell.args
            .iter()
            .filter(|arg| *arg == "service_tier=default")
            .count()
    };
    for (recorded, flag, want) in [
        (Some(true), None, Some(true)),
        (Some(true), Some(false), Some(false)),
        (Some(false), Some(true), Some(true)),
        (Some(false), None, Some(false)),
        (None, None, None),
    ] {
        let agent = AgentState {
            profile: Some("coder".into()),
            record: Some(Box::new(crate::agents::LaunchRecord {
                fast: recorded,
                ..Default::default()
            })),
            ..agent("codex", "fast", "/repo/forge", 1)
        };
        let mut layout = LayoutSpec::single(crate::harness::spec::Cell::Agent(
            crate::harness::spec::profile_cell("coder", &profiles).unwrap(),
        ));
        restore_routed_cells(
            &mut layout,
            &[CohortSeed::Resume(Box::new(agent))],
            &profiles,
            None,
            &ResumeOverrides {
                preset: crate::agents::LaunchPreset {
                    fast: flag,
                    ..Default::default()
                },
                ..Default::default()
            },
        )
        .unwrap();
        let cell = layout.agent_cells().next().unwrap();
        assert_eq!(cell.launch.fast, want, "{recorded:?} {flag:?}");
        assert_eq!(cell.launch.record.as_deref().unwrap().fast, want);
        assert_eq!(
            fast_args(cell),
            usize::from(want == Some(true)),
            "{:?}",
            cell.args
        );
        assert_eq!(
            off_args(cell),
            usize::from(want == Some(false)),
            "{:?}",
            cell.args
        );
    }
}

#[test]
fn stamped_cohort_resume_replays_recorded_code_mode_over_differing_profile() {
    use crate::harness::spec::TuningSource;

    let on_args = |cell: &crate::harness::spec::AgentCell| {
        cell.args
            .windows(2)
            .filter(|pair| *pair == ["-c", "features.code_mode_only=true"])
            .count()
    };
    let off_args = |cell: &crate::harness::spec::AgentCell| {
        cell.args
            .windows(4)
            .filter(|win| {
                *win == [
                    "-c",
                    "features.code_mode=false",
                    "-c",
                    "features.code_mode_only=false",
                ]
            })
            .count()
    };
    let mut results = Vec::new();
    for (profile_toml, recorded, want, want_source) in [
        (
            "agent = 'codex'\ncode-mode = false",
            Some(Some(true)),
            Some(true),
            Some(TuningSource::Recorded),
        ),
        (
            "agent = 'codex'\ncode-mode = true",
            Some(Some(false)),
            Some(false),
            Some(TuningSource::Recorded),
        ),
        (
            "agent = 'codex'\ncode-mode = true",
            Some(None),
            Some(true),
            Some(TuningSource::Profile("coder".into())),
        ),
        (
            "agent = 'codex'\ncode-mode = false",
            Some(None),
            Some(false),
            Some(TuningSource::Profile("coder".into())),
        ),
        (
            "agent = 'codex'\ncode-mode = false",
            None,
            Some(false),
            Some(TuningSource::Profile("coder".into())),
        ),
    ] {
        let profiles = profiles("coder", toml::from_str(profile_toml).unwrap());
        let agent = AgentState {
            profile: Some("coder".into()),
            record: recorded.map(|code_mode| {
                Box::new(crate::agents::LaunchRecord {
                    code_mode,
                    ..Default::default()
                })
            }),
            ..agent("codex", "cm", "/repo/forge", 1)
        };
        let mut layout = LayoutSpec::single(crate::harness::spec::Cell::Agent(
            crate::harness::spec::profile_cell("coder", &profiles).unwrap(),
        ));
        restore_routed_cells(
            &mut layout,
            &[CohortSeed::Resume(Box::new(agent))],
            &profiles,
            None,
            &ResumeOverrides::default(),
        )
        .unwrap();
        let cell = layout.agent_cells().next().unwrap();
        results.push((
            (profile_toml, recorded),
            (
                cell.launch.code_mode,
                cell.launch.record.as_deref().and_then(|r| r.code_mode),
                cell.tuning.code_mode.clone(),
                on_args(cell),
                off_args(cell),
            ),
            (
                want,
                recorded.flatten(),
                want_source,
                usize::from(want == Some(true)),
                usize::from(want == Some(false)),
            ),
        ));
    }
    assert_eq!(
        results
            .iter()
            .map(|(k, got, _)| (*k, got.clone()))
            .collect::<Vec<_>>(),
        results
            .iter()
            .map(|(k, _, want)| (*k, want.clone()))
            .collect::<Vec<_>>(),
    );

    // A fresh seat in a resumed cohort starts a new conversation and stamps its profile code mode.
    let fresh_profiles = profiles(
        "coder",
        toml::from_str("agent = 'codex'\ncode-mode = true").unwrap(),
    );
    let mut fresh_layout = LayoutSpec::single(crate::harness::spec::Cell::Agent(
        crate::harness::spec::profile_cell("coder", &fresh_profiles).unwrap(),
    ));
    restore_routed_cells(
        &mut fresh_layout,
        &[CohortSeed::Fresh],
        &fresh_profiles,
        None,
        &ResumeOverrides::default(),
    )
    .unwrap();
    let fresh_cell = fresh_layout.agent_cells().next().unwrap();
    assert_eq!(
        (
            fresh_cell.launch.code_mode,
            fresh_cell
                .launch
                .record
                .as_deref()
                .and_then(|r| r.code_mode),
        ),
        (Some(true), Some(true))
    );
}

#[test]
fn resume_harness_override_keeps_recorded_code_mode_and_falls_back_to_profile_when_unrecorded() {
    use crate::harness::spec::TuningSource;

    let mut profiles = project_profiles(&[
        ("plain", "description: Plain\nharness: codex\n"),
        (
            "planner",
            "description: Planner\nharness: codex\ncode-mode: true\n",
        ),
        (
            "reviewer",
            "description: Reviewer\nharness: codex\ncode-mode: false\n",
        ),
    ]);
    let mut claude_plain: Profile = toml::from_str("agent = 'claude'").unwrap();
    claude_plain.tools = Some(crate::agents::ToolSet::parse(&["Read".to_owned()]).unwrap());
    profiles.0.insert("claude_plain".into(), claude_plain);
    let codex_rt = crate::agents::resolve_harness("codex").unwrap();
    let claude_rt = crate::agents::resolve_harness("claude").unwrap();
    let codex_on = ["-c", "features.code_mode_only=true"];
    let codex_off = [
        "-c",
        "features.code_mode=false",
        "-c",
        "features.code_mode_only=false",
    ];
    let has = |args: &[String], needle: &[&str]| {
        args.windows(needle.len())
            .any(|win| win.iter().zip(needle).all(|(a, b)| a == b))
    };

    let mut codex_cases = Vec::new();
    for (saved_profile, recorded, want, want_source) in [
        (
            "plain",
            Some(Some(true)),
            Some(true),
            Some(TuningSource::Recorded),
        ),
        (
            "plain",
            Some(Some(false)),
            Some(false),
            Some(TuningSource::Recorded),
        ),
        (
            "reviewer",
            Some(None),
            Some(false),
            Some(TuningSource::Profile("reviewer".into())),
        ),
        (
            "planner",
            None,
            Some(true),
            Some(TuningSource::Profile("planner".into())),
        ),
        (
            "planner",
            Some(None),
            Some(true),
            Some(TuningSource::Profile("planner".into())),
        ),
    ] {
        let mut layout = LayoutSpec::single(crate::harness::spec::Cell::Agent(
            crate::harness::spec::profile_cell(saved_profile, &profiles).unwrap(),
        ));
        let mut seat = agent("codex", "a1", "/repo", 1);
        seat.profile = Some(saved_profile.into());
        seat.record = recorded.map(|code_mode| {
            Box::new(crate::agents::LaunchRecord {
                code_mode,
                ..Default::default()
            })
        });
        restore_routed_cells(
            &mut layout,
            &[CohortSeed::Resume(Box::new(seat))],
            &profiles,
            None,
            &ResumeOverrides {
                selection: crate::config::Selection::default().harness(Some(codex_rt)),
                ..Default::default()
            },
        )
        .unwrap();
        let cell = layout.agent_cells().next().unwrap();
        let rec = cell.launch.record.as_deref().unwrap();
        codex_cases.push((
            (saved_profile, recorded),
            (
                cell.launch.code_mode,
                rec.code_mode,
                rec.harness.clone(),
                rec.agent.clone(),
                cell.tuning.code_mode.clone(),
                has(&cell.args, &codex_on),
                has(&cell.args, &codex_off),
            ),
            (
                want,
                recorded.flatten(),
                Some("codex".to_owned()),
                None,
                want_source,
                want == Some(true),
                want == Some(false),
            ),
        ));
    }
    assert_eq!(
        codex_cases
            .iter()
            .map(|(k, got, _)| (*k, got.clone()))
            .collect::<Vec<_>>(),
        codex_cases
            .iter()
            .map(|(k, _, want)| (*k, want.clone()))
            .collect::<Vec<_>>(),
    );

    // Claude with a tools list also renders REPL/Poll from the recorded code_mode under --harness.
    let mut layout = LayoutSpec::single(crate::harness::spec::Cell::Agent(
        crate::harness::spec::profile_cell("claude_plain", &profiles).unwrap(),
    ));
    let mut seat = agent("claude", "c1", "/repo", 1);
    seat.profile = Some("claude_plain".into());
    seat.record = Some(Box::new(crate::agents::LaunchRecord {
        code_mode: Some(true),
        ..Default::default()
    }));
    restore_routed_cells(
        &mut layout,
        &[CohortSeed::Resume(Box::new(seat))],
        &profiles,
        None,
        &ResumeOverrides {
            selection: crate::config::Selection::default().harness(Some(claude_rt)),
            ..Default::default()
        },
    )
    .unwrap();
    let cell = layout.agent_cells().next().unwrap();
    let tools = cell
        .args
        .windows(2)
        .find_map(|pair| (pair[0] == "--tools").then(|| pair[1].clone()));
    assert_eq!(
        (
            cell.launch.code_mode,
            cell.launch.record.as_deref().and_then(|r| r.code_mode),
            tools.as_deref(),
        ),
        (Some(true), Some(true), Some("Read,REPL,Poll"))
    );
}

#[test]
fn cohort_resume_ignores_launched_children() {
    let parent = AgentState {
        profile: Some("astra".to_owned()),
        launch_depth: Some(1),
        ended_at: Some(Timestamp::UNIX_EPOCH),
        lane: Some(checkout_lane("/code/feature")),
        ..agent("codex", "parent", "/code/feature", 30)
    };
    let child = AgentState {
        profile: Some("general".to_owned()),
        parent_agent_id: Some(parent.agent_id.clone()),
        launch_depth: Some(2),
        runtime_owner: Some(crate::store::runtime::current_process_owner(
            crate::pane::RuntimeOwnerKind::Agent,
            "child".to_owned(),
        )),
        ..agent("codex", "child", "/code/feature", 1)
    };
    let agents = [parent, child];
    for child_live in [true, false] {
        for cell in [profile_cell("codex", "astra"), cohort_cell("codex", None)] {
            let plan = cohort_with(
                &agents,
                std::slice::from_ref(&cell),
                None,
                |row| {
                    if row.is_launched_child() && child_live {
                        live(row)
                    } else {
                        dead(row)
                    }
                },
                |_| true,
                |_| true,
            )
            .expect("child does not compete with root");
            assert_eq!(resume_id(&plan.seeds[0]), Some("parent"));
            assert_eq!(
                inspect_cohort_relaunch(&agents, Path::new("/code/feature"), &[cell], None, None),
                CohortRelaunchState::Closed {
                    channel: Some(LaneName::dashed("feature"))
                },
            );
        }
    }
    assert_eq!(closed_cohort_specs(&agents, dead), ["astra"]);
}

#[test]
fn single_cell_resume_matches_requested_profile() {
    let astra = AgentState {
        profile: Some("astra".to_owned()),
        ..agent("codex", "astra-session", "/code/feature", 30)
    };
    let debugger = AgentState {
        profile: Some("debugger".to_owned()),
        ..agent("codex", "debugger-session", "/code/feature", 10)
    };
    let agents = [astra, debugger, agent("codex", "bare", "/code/feature", 1)];
    for (cell, expected) in [
        (profile_cell("codex", "astra"), "astra-session"),
        (profile_cell("codex", "debugger"), "debugger-session"),
        (cohort_cell("codex", None), "bare"),
    ] {
        let plan = cohort(&agents, &[cell], None).expect("matching root");
        assert_eq!(resume_id(&plan.seeds[0]), Some(expected));
    }
    assert_eq!(
        cohort(&agents, &[profile_cell("codex", "nova")], None),
        Err(CohortResumeErr::NothingToResume {
            spec: "nova".to_owned(),
        }),
    );
    assert!(matches!(
        cohort_with(
            &agents,
            &[profile_cell("codex", "astra")],
            None,
            live,
            |_| true,
            |_| true,
        ),
        Err(CohortResumeErr::MembersStillLive { labels, .. })
            if labels == [cohort_agent_label(&agents[0])],
    ));
    let plan = cohort(&agents[..2], &[cohort_cell("codex", None)], None)
        .expect("bare kind also matches profiled roots");
    assert_eq!(resume_id(&plan.seeds[0]), Some("debugger-session"));
}

#[test]
fn single_cell_resume_matches_a_stamped_cross_family_profile() {
    let agent = AgentState {
        profile: Some("planner".to_owned()),
        tier: Some(tier_stamp("astra")),
        ..agent("codex", "fallback", "/code/feature", 1)
    };
    let plan = cohort(&[agent], &[profile_cell("claude", "planner")], None)
        .expect("the stamped profile matches across families");
    assert_eq!(resume_id(&plan.seeds[0]), Some("fallback"));
}

#[test]
fn roleless_team_resume_matches_a_stamped_cross_family_profile() {
    let planner = AgentState {
        profile: Some("planner".to_owned()),
        tier: Some(tier_stamp("astra")),
        team: Some("forge".to_owned()),
        ..agent("codex", "fallback", "/code/feature", 1)
    };
    for tier in [Some(tier_stamp("opus")), None] {
        let worker = AgentState {
            profile: Some("worker".to_owned()),
            tier,
            team: Some("forge".to_owned()),
            ..agent("claude", "worker", "/code/feature", 0)
        };
        let plan = cohort(
            &[planner.clone(), worker],
            &[
                profile_cell("claude", "planner"),
                profile_cell("claude", "worker"),
            ],
            Some("forge"),
        )
        .expect("a roleless team member still matches its stamped profile");
        assert_eq!(resume_id(&plan.seeds[0]), Some("fallback"));
        assert_eq!(resume_id(&plan.seeds[1]), Some("worker"));
    }
}

#[test]
fn team_restore_rebuilds_a_fallen_back_seat_on_its_stamped_render() {
    let (teams, mut profiles, commands) = team_configs();
    let (_root, planner) = tiered_claude("claude-plan", Some("medium"));
    profiles.0.extend(planner.0);
    let stamp = tier_stamp("astra");
    let planner = AgentState {
        profile: Some("claude-plan".to_owned()),
        tier: Some(stamp.clone()),
        ..team_agent("codex", "planner", "planner", "/repo/forge", 3)
    };
    let coder = team_agent("codex", "coder", "coder", "/repo/forge", 5);
    let tabs = plan_team_restore_tabs(
        &[planner, coder],
        &NO_ACCOUNTS,
        &crate::config::effective::LaunchAgents::from_test_teams(teams.clone()),
        &profiles,
        &commands,
        &crate::config::Selection::default(),
        Some(Path::new("/repo")),
        &WORKSPACE,
        |_| true,
        |_| true,
        false,
        &[],
        dead,
        |_| None,
    )
    .tabs;
    assert_eq!(tabs.len(), 1);
    let tab = &tabs[0];
    let panes = compile_layout_panes(
        &tab.layout,
        LayoutPaneParams {
            pick_session: false,
            runtime: &RUNTIME,
            cwd: &tab.cwd,
            cleanup_worktree: false,
            in_place: false,
            resume_seeds: Some(&tab.cohort.seeds),
            launch_identities: &[],
            agents: &[],
            reminder_section: None,
            leader_run: None,
        },
    )
    .unwrap();
    let request = decode_exec_request(&panes.columns[0].panes[0].argv);
    assert_eq!(request.kind.as_str(), "codex");
    assert_eq!(
        request.identity.params.model.as_deref(),
        Some(stamp.model.as_str())
    );
    assert_eq!(request.identity.params.tier, Some(stamp));
    assert!(
        matches!(request.action, crate::harness::launch::ExecAction::Resume { extra_args, .. } if codex_render(&extra_args))
    );
}

#[test]
fn dead_placeholder_does_not_shadow_the_conversation() {
    let session = AgentState {
        profile: Some("astra".to_owned()),
        ..agent("codex", "session", "/code/feature", 30)
    };
    let placeholder = AgentState {
        profile: Some("astra".to_owned()),
        ..agent(
            "codex",
            "launch_019f2cecea067320b667c5946d266e64",
            "/code/feature",
            1,
        )
    };
    let agents = [session, placeholder];
    let cells = [profile_cell("codex", "astra")];
    for liveness in [AgentLiveness::Dead, AgentLiveness::Unknown] {
        let plan = cohort_with(&agents, &cells, None, |_| liveness, |_| true, |_| true)
            .expect("placeholder has no conversation to shadow the root");
        assert_eq!(resume_id(&plan.seeds[0]), Some("session"));
        assert_eq!(
            cohort_with(&agents[1..], &cells, None, |_| liveness, |_| true, |_| true),
            Err(CohortResumeErr::NothingToResume {
                spec: "astra".to_owned(),
            }),
        );
    }
    assert_eq!(
        cohort_with(
            &agents,
            &cells,
            None,
            |row| if row.agent_id.is_provisional() {
                live(row)
            } else {
                dead(row)
            },
            |_| true,
            |_| true,
        ),
        Err(CohortResumeErr::MembersStillLive {
            labels: vec![cohort_agent_label(&agents[1])],
            checkout: None,
        }),
    );
}

fn unregistered_team_board(board: Option<&str>) -> (tempfile::TempDir, AgentState) {
    let root = tempfile::tempdir().unwrap();
    if let Some(board) = board {
        let path = root.path().join(".rimz/team/blackboard.md");
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(path, board).unwrap();
    }
    let member = AgentState {
        ended_at: Some(Timestamp::UNIX_EPOCH),
        pane: None,
        ..team_agent(
            "codex",
            "launch_coder",
            "coder",
            root.path().to_str().unwrap(),
            1,
        )
    };
    (root, in_lane(member, "feature-team"))
}

#[test]
fn board_held_unregistered_team_reopens_every_seat_fresh() {
    let (root, placeholder) = unregistered_team_board(Some("Stage: Plan (@planner)"));
    let cells = [
        cohort_cell("claude", Some("planner")),
        cohort_cell("codex", Some("coder")),
    ];
    let result = cohort(std::slice::from_ref(&placeholder), &cells, Some("forge"));
    assert!(
        result.is_ok(),
        "a pending board must reopen its team: {result:?}"
    );
    let plan = result.unwrap();
    assert_eq!(plan.cwd.as_deref(), Some(root.path()));
    assert_eq!(plan.channel.as_deref(), Some("feature-team"));
    assert_eq!(plan.lane_label, "#feature-team");
    assert_eq!(plan.seeds, [CohortSeed::Fresh, CohortSeed::Fresh]);
    assert_eq!(plan.fresh, ["claude:feature-team", "codex:feature-team"]);
    assert!(plan.refilled.is_empty());
    let conversation = AgentState {
        agent_id: "conversation".into(),
        last_activity: Timestamp::now() - std::time::Duration::from_secs(30),
        ..placeholder.clone()
    };
    let plan = cohort(&[placeholder, conversation], &cells, Some("forge")).unwrap();
    assert_eq!(resume_id(&plan.seeds[1]), Some("conversation"));
}

#[test]
fn board_resume_selects_the_newest_held_checkout_in_scope() {
    let (older, mut first) = unregistered_team_board(Some("Stage: Plan"));
    let (newer, mut second) = unregistered_team_board(Some("Stage: Plan"));
    first.agent_id = "launch_older".into();
    first.last_activity = Timestamp::now() - std::time::Duration::from_secs(30);
    second.agent_id = "launch_newer".into();
    set_lane(&mut second, "newer");
    let agents = [first, second];
    for (all, checkout, channel) in [
        (true, newer.path(), "newer"),
        (false, older.path(), "feature-team"),
    ] {
        let result = cohort_with(
            &agents,
            &[cohort_cell("codex", Some("coder"))],
            Some("forge"),
            dead,
            |path| all || path == older.path(),
            |_| true,
        );
        assert_eq!(
            result.map(|plan| (plan.cwd, plan.channel)),
            Ok((Some(checkout.to_owned()), Some(channel.into())))
        );
    }
}

#[test]
fn unregistered_team_resume_requires_its_own_pending_board() {
    let cells = [cohort_cell("codex", Some("coder"))];
    for board in [None, Some("Stage: Done"), Some("No stage")] {
        let (_root, member) = unregistered_team_board(board);
        assert!(
            matches!(
                cohort(&[member], &cells, Some("forge")),
                Err(CohortResumeErr::NothingToResume { .. })
            ),
            "{board:?}"
        );
    }
    let (_root, placeholder) = unregistered_team_board(Some("Stage: Plan"));
    let other = AgentState {
        team: Some("other".into()),
        agent_id: "launch_other".into(),
        last_activity: Timestamp::now(),
        ..placeholder.clone()
    };
    assert!(matches!(
        cohort(&[placeholder.clone(), other], &cells, Some("forge")),
        Err(CohortResumeErr::NothingToResume { .. })
    ));
    assert!(matches!(
        cohort_with(
            std::slice::from_ref(&placeholder),
            &cells,
            Some("forge"),
            dead,
            |_| false,
            |_| true
        ),
        Err(CohortResumeErr::NothingToResume { .. })
    ));
    for cells in [
        cells.as_slice(),
        &[cohort_cell("codex", None), cohort_cell("claude", None)],
        &[profile_cell("codex", "astra")],
    ] {
        assert!(matches!(
            cohort(std::slice::from_ref(&placeholder), cells, None),
            Err(CohortResumeErr::NothingToResume { .. })
        ));
    }
}

#[test]
fn board_resume_does_not_replace_present_placeholders() {
    let (_root, mut member) = unregistered_team_board(Some("Stage: Plan"));
    member.ended_at = None;
    member.pane = Some(PaneRef::from_id(pane_id("terminal_coder")));
    let cells = [cohort_cell("codex", Some("coder"))];
    assert!(matches!(
        cohort(std::slice::from_ref(&member), &cells, Some("forge")),
        Err(CohortResumeErr::NothingToResume { .. })
    ));
    member.runtime_owner = Some(crate::store::runtime::current_process_owner(
        crate::pane::RuntimeOwnerKind::Agent,
        "launch_coder",
    ));
    assert!(matches!(
        cohort_with(
            &[member],
            &cells,
            Some("forge"),
            crate::store::runtime::agent_liveness,
            |_| true,
            |_| true
        ),
        Err(CohortResumeErr::MembersStillLive { .. })
    ));
}

#[test]
fn team_restore_does_not_reopen_a_placeholder_only_board() {
    let (root, member) = unregistered_team_board(Some("Stage: Plan"));
    let (teams, profiles, commands) = team_configs();
    let team = plan_team_restore_tabs(
        &[member],
        &NO_ACCOUNTS,
        &crate::config::effective::LaunchAgents::from_test_teams(teams.clone()),
        &profiles,
        &commands,
        &crate::config::Selection::default(),
        Some(root.path()),
        &WORKSPACE,
        |_| true,
        |_| true,
        false,
        &[],
        dead,
        |_| None,
    );
    assert!(team.tabs.is_empty());
    assert!(team.refilled.is_empty());
}

#[test]
fn cohort_resume_selects_newest_team_member_per_role() {
    let old_planner = team_agent("claude", "old-planner", "planner", "/code/forge", 30);
    let planner = in_lane(
        AgentState {
            ..team_agent("claude", "planner", "planner", "/code/forge", 2)
        },
        "design",
    );
    let coder = team_agent("codex", "coder", "coder", "/code/forge", 4);
    let cells = vec![
        cohort_cell("claude", Some("planner")),
        cohort_cell("codex", Some("coder")),
    ];

    let plan = cohort(&[old_planner, planner, coder], &cells, Some("forge")).expect("cohort plan");

    assert_eq!(
        plan.seeds.iter().map(resume_id).collect::<Vec<_>>(),
        [Some("planner"), Some("coder")]
    );
    assert_eq!(plan.cwd.as_deref(), Some(Path::new("/code/forge")));
    assert_eq!(plan.channel.as_deref(), Some("design"));
    assert!(plan.fresh.is_empty());
}

#[test]
fn cohort_resume_uses_filtered_worktree_even_when_older_than_same_team_elsewhere() {
    let agents = vec![
        team_agent("claude", "newest-planner", "planner", "/code/newer", 1),
        team_agent("codex", "newest-coder", "coder", "/code/newer", 2),
        team_agent("claude", "target-planner", "planner", "/code/restore", 50),
        team_agent("codex", "target-coder", "coder", "/code/restore", 60),
    ];
    let scoped = agents
        .into_iter()
        .filter(|agent| agent.worktree_path.as_deref() == Some("/code/restore"))
        .collect::<Vec<_>>();
    let cells = vec![
        cohort_cell("claude", Some("planner")),
        cohort_cell("codex", Some("coder")),
    ];

    let plan = cohort(&scoped, &cells, Some("forge")).expect("filtered cohort plan");

    assert_eq!(
        plan.seeds.iter().map(resume_id).collect::<Vec<_>>(),
        [Some("target-planner"), Some("target-coder")]
    );
    assert_eq!(plan.cwd.as_deref(), Some(Path::new("/code/restore")));
}

#[test]
fn cohort_resume_includes_every_ended_session_backed_member() {
    let planner = team_agent("claude", "planner", "planner", "/code/forge", 1);
    let planner = AgentState {
        ended_at: Some(planner.last_seen),
        ..planner
    };
    let coder = team_agent("codex", "coder", "coder", "/code/forge", 2);
    let coder = AgentState {
        ended_at: Some(coder.last_seen),
        ..coder
    };

    let plan = cohort(
        &[planner, coder],
        &[
            cohort_cell("claude", Some("planner")),
            cohort_cell("codex", Some("coder")),
        ],
        Some("forge"),
    )
    .expect("closed team member remains a cohort candidate");

    assert_eq!(
        plan.seeds.iter().map(resume_id).collect::<Vec<_>>(),
        [Some("planner"), Some("coder")]
    );
}

#[test]
fn relaunch_spec_prefers_team_role_then_profile_then_kind() {
    assert_eq!(
        relaunch_spec(Some("forge"), Some("coder"), Some("codex-plan"), "codex"),
        "forge.coder"
    );
    assert_eq!(
        relaunch_spec(None, Some("coder"), Some("codex-plan"), "codex"),
        "codex-plan"
    );
    assert_eq!(relaunch_spec(Some("forge"), None, None, "codex"), "codex");
    assert_eq!(
        relaunch_spec(Some(""), Some(""), Some(""), "codex"),
        "codex"
    );
}

#[test]
fn closed_cohort_specs_name_resumable_members_newest_first() {
    let coder = team_agent("codex", "coder", "coder", "/code/forge", 2);
    let coder = AgentState {
        ended_at: Some(coder.last_seen),
        ..coder
    };
    let reviewer = team_agent("claude", "reviewer", "reviewer", "/code/forge", 8);
    let live_member = team_agent("claude", "live", "planner", "/code/forge", 1);
    let provisional = team_agent(
        "codex",
        "launch_019f2cecea067320b667c5946d266e64",
        "scout",
        "/code/forge",
        3,
    );
    let subagent = AgentState {
        parent_agent_id: Some(AgentSessionId::from("coder")),
        ..agent("claude", "sub", "/code/forge", 1)
    };

    let live_id = live_member.agent_id.clone();
    let specs = closed_cohort_specs(
        &[coder, reviewer, live_member, provisional, subagent],
        move |candidate| {
            if candidate.agent_id == live_id {
                AgentLiveness::Live { pid: 42 }
            } else {
                AgentLiveness::Dead
            }
        },
    );

    assert_eq!(specs, ["forge.coder", "forge.reviewer"]);
}

#[test]
fn closed_cohort_specs_dedupe_repeat_identities() {
    let old = team_agent("codex", "old", "coder", "/code/forge", 30);
    let new = team_agent("codex", "new", "coder", "/code/forge", 2);

    let specs = closed_cohort_specs(&[old, new], dead);

    assert_eq!(specs, ["forge.coder"]);
}

#[test]
fn closed_cohort_specs_leave_embedded_profiles_out() {
    let embedded = AgentState {
        profile: Some("land~triager".to_owned()),
        ..agent("claude", "embedded", "/code/forge", 1)
    };
    let shared = AgentState {
        profile: Some("planner".to_owned()),
        ..agent("claude", "shared", "/code/forge", 2)
    };

    assert_eq!(closed_cohort_specs(&[embedded, shared], dead), ["planner"]);
}

#[test]
fn cohort_refuses_live_and_unmatched_specs() {
    // The pet name is what proves the live-member label format.
    let live_planner = AgentState {
        name: Some("swift-otter".to_owned()),
        ..team_agent("claude", "planner", "planner", "/code/forge", 1)
    };

    for (label, agents, cells, team, liveness, on_disk, expected) in [
        (
            "a still-live member blocks the relaunch",
            vec![live_planner],
            vec![cohort_cell("claude", Some("planner"))],
            Some("forge"),
            live as fn(&AgentState) -> AgentLiveness,
            true,
            CohortResumeErr::MembersStillLive {
                labels: vec!["claude:swift-otter (planner)".to_owned()],
                checkout: None,
            },
        ),
        (
            "no prior session of the requested kind",
            vec![agent("codex", "c1", "/code/query-engine", 1)],
            vec![cohort_cell("claude", None)],
            None,
            dead,
            true,
            CohortResumeErr::NothingToResume {
                spec: "claude".to_owned(),
            },
        ),
        (
            "a vanished worktree drops its members",
            vec![agent("claude", "a1", "/code/gone", 1)],
            vec![cohort_cell("claude", None)],
            None,
            dead,
            false,
            CohortResumeErr::NothingToResume {
                spec: "claude".to_owned(),
            },
        ),
    ] {
        let err =
            cohort_with(&agents, &cells, team, liveness, |_| on_disk, |_| true).expect_err(label);
        assert_eq!(err, expected, "{label}");
    }
}

/// An unresumable match refuses a solo launch, but a multi-cell cohort refills
/// the seat rather than asking an adapter to reopen a session that is not there.
#[test]
fn cohort_relaunches_an_unresumable_match_fresh() {
    for (label, agents, cells, team, redeemable, fresh, cwd) in [
        (
            "a kind with no resume CLI",
            vec![agent("ghost", "g1", "/code/query-engine", 1)],
            vec![cohort_cell("ghost", None)],
            None,
            true,
            "ghost:query-engine",
            "/code/query-engine",
        ),
        (
            "a session the provider never persisted",
            vec![AgentState {
                root_lane: true,
                lane: Some(crate::ids::Lane::own(
                    crate::ids::LaneHome::Trunk,
                    "/code/query-engine",
                )),
                ..agent("claude", "a1", "/code/query-engine", 1)
            }],
            vec![cohort_cell("claude", None)],
            None,
            false,
            "claude:root",
            "/code/query-engine",
        ),
    ] {
        assert!(
            cohort_with(&agents, &cells, team, dead, |_| true, |_| redeemable).is_err(),
            "single non-team cell must refuse: {label}"
        );
        let mut cells = cells;
        cells.push(cohort_cell("codex", None));
        let agents = agents
            .into_iter()
            .map(|agent| AgentState {
                launch_group: Some("launch_saved".to_owned()),
                launch_ordinal: Some(0),
                ..agent
            })
            .collect::<Vec<_>>();
        let plan = cohort_with(&agents, &cells, team, dead, |_| true, |_| redeemable).expect(label);

        assert_eq!(
            plan.seeds,
            vec![CohortSeed::Fresh, CohortSeed::Fresh],
            "{label}"
        );
        assert_eq!(plan.fresh[0], fresh, "{label}");
        assert_eq!(plan.cwd.as_deref(), Some(Path::new(cwd)), "{label}");
    }
}

#[test]
fn cohort_resume_matches_inline_group_by_launch_ordinal() {
    let old = inline_agent("claude", "old", "launch_old", 0, "/code/old", 50);
    let first = inline_agent("codex", "first", "launch_new", 0, "/code/new", 2);
    let second = inline_agent("claude", "second", "launch_new", 1, "/code/new", 3);
    let cells = vec![cohort_cell("claude", None), cohort_cell("codex", None)];

    let plan = cohort(&[old, first, second], &cells, None).expect("inline cohort plan");

    assert_eq!(
        plan.seeds.iter().map(resume_id).collect::<Vec<_>>(),
        [Some("first"), Some("second")]
    );
    assert_eq!(plan.launch_group.as_deref(), Some("launch_new"));
}

/// `match_cohort` walks a ladder: a named team claims by role, an inline group
/// claims by launch ordinal, then by role, then by bare kind. Legacy members
/// carrying roles but no ordinals must still land on their own cell.
#[test]
fn match_cohort_resolves_cells_by_team_then_ordinal_then_role_then_kind() {
    let roled = |kind, id, role: &str| AgentState {
        launch_group: Some("launch_new".to_owned()),
        role: Some(role.to_owned()),
        ..agent(kind, id, "/code/new", 2)
    };
    let grouped = |kind, id| AgentState {
        launch_group: Some("launch_new".to_owned()),
        ..agent(kind, id, "/code/new", 2)
    };

    let by_role = [
        roled("claude", "planner", "planner"),
        roled("claude", "coder", "coder"),
    ];
    let by_kind = [grouped("claude", "claude"), grouped("codex", "codex")];
    let mixed = [
        team_agent("claude", "team", "planner", "/code/forge", 3),
        team_agent("codex", "team-coder", "coder", "/code/forge", 4),
        inline_agent("claude", "inline", "launch_inline", 0, "/code/forge", 2),
        inline_agent(
            "codex",
            "inline-coder",
            "launch_inline",
            1,
            "/code/forge",
            1,
        ),
    ];

    for (label, candidates, cells, team, expected) in [
        (
            "same-kind inline members without ordinals claim by role",
            by_role.iter().collect::<Vec<_>>(),
            vec![
                cohort_cell("claude", Some("coder")),
                cohort_cell("claude", Some("planner")),
            ],
            None,
            vec![Some("coder"), Some("planner")],
        ),
        (
            "inline members without roles fall back to bare kind",
            by_kind.iter().collect::<Vec<_>>(),
            vec![cohort_cell("codex", None), cohort_cell("claude", None)],
            None,
            vec![Some("codex"), Some("claude")],
        ),
        (
            "one pool, team membership claims the cell",
            mixed.iter().collect::<Vec<_>>(),
            vec![
                cohort_cell("claude", Some("planner")),
                cohort_cell("codex", Some("coder")),
            ],
            Some("forge"),
            vec![Some("team"), Some("team-coder")],
        ),
        (
            "the same pool without a team falls to the inline group",
            mixed.iter().collect::<Vec<_>>(),
            vec![
                cohort_cell("claude", Some("planner")),
                cohort_cell("codex", Some("coder")),
            ],
            None,
            vec![Some("inline"), Some("inline-coder")],
        ),
    ] {
        let matched = match_cohort(&candidates, &cells, team)
            .into_iter()
            .map(|agent| agent.map(|agent| agent.agent_id.as_str()))
            .collect::<Vec<_>>();
        assert_eq!(matched, expected, "{label}");
    }
}

/// A `..` segment in the requested worktree normalizes before matching, and a
/// named team keeps every sibling in the cohort — so a closed planner still
/// focuses its live reviewer.
#[test]
fn cohort_relaunch_normalizes_worktrees_and_keeps_named_team_siblings() {
    let planner = AgentState {
        ended_at: Some(Timestamp::UNIX_EPOCH),
        ..team_agent("claude", "planner", "planner", "/code/feature", 3)
    };
    let reviewer = team_agent("codex", "reviewer", "reviewer", "/code/feature", 1);

    assert_eq!(
        inspect_cohort_relaunch(
            &[planner, reviewer],
            Path::new("/code/topic/../feature"),
            &[cohort_cell("claude", Some("planner"))],
            Some("forge"),
            None,
        ),
        CohortRelaunchState::Present {
            focus: Some((AgentKind::new_unchecked("codex"), "reviewer".into())),
            leader: None,
            members: vec!["reviewer".into()],
        }
    );
}

#[test]
fn cohort_matching_uses_one_occupant_per_launch_instance() {
    let owner = |session: &str| {
        crate::store::runtime::current_process_owner(crate::pane::RuntimeOwnerKind::Agent, session)
    };
    let member = |id: &str, secs_ago: i64| AgentState {
        launch_id: Some(AgentSessionId::from("launch_coder")),
        runtime_owner: Some(owner(id)),
        team: Some("forge".to_owned()),
        role: Some("coder".to_owned()),
        lane: Some(checkout_lane("/code/feature")),
        ..agent_on_pane("codex", id, "/code/feature", secs_ago, "terminal_coder")
    };
    let old = member("old", 10);
    let current = member("current", 2);
    let ended_old = AgentState {
        ended_at: Some(old.last_seen),
        ..old
    };
    let cell = cohort_cell("codex", Some("coder"));

    let live_pool = [ended_old.clone(), current.clone()];
    let matched = match_cohort(
        &live_pool.iter().collect::<Vec<_>>(),
        std::slice::from_ref(&cell),
        Some("forge"),
    );
    assert_eq!(
        matched[0].map(|agent| agent.agent_id.as_str()),
        Some("current")
    );
    assert_eq!(
        inspect_cohort_relaunch(
            &live_pool,
            Path::new("/code/feature"),
            std::slice::from_ref(&cell),
            Some("forge"),
            None,
        ),
        CohortRelaunchState::Present {
            focus: Some((AgentKind::new_unchecked("codex"), "launch_coder".into())),
            leader: None,
            members: vec!["current".into()],
        }
    );

    let ended_current = AgentState {
        ended_at: Some(current.last_seen),
        ..current
    };
    let closed_pool = [ended_old, ended_current];
    let matched = match_cohort(
        &closed_pool.iter().collect::<Vec<_>>(),
        std::slice::from_ref(&cell),
        Some("forge"),
    );
    assert_eq!(
        matched[0].map(|agent| agent.agent_id.as_str()),
        Some("current")
    );
    assert_eq!(
        inspect_cohort_relaunch(
            &closed_pool,
            Path::new("/code/feature"),
            &[cell],
            Some("forge"),
            None,
        ),
        CohortRelaunchState::Closed {
            channel: Some(LaneName::dashed("feature"))
        }
    );
}

#[test]
fn cohort_relaunch_selects_the_leader_not_the_freshest_member() {
    let agents = vec![
        team_agent("claude", "planner", "planner", "/code/feature", 10),
        team_agent("codex", "reviewer", "reviewer", "/code/feature", 1),
    ];
    let cells = vec![
        cohort_cell("claude", Some("planner")),
        cohort_cell("codex", Some("reviewer")),
    ];
    let state = inspect_cohort_relaunch(
        &agents,
        Path::new("/code/feature"),
        &cells,
        Some("forge"),
        Some(0),
    );
    assert!(
        matches!(state, CohortRelaunchState::Present { leader: Some(ref leader), .. } if leader.as_str() == "planner")
    );
    let inline = vec![
        inline_agent("claude", "first", "group", 0, "/code/feature", 10),
        inline_agent("codex", "second", "group", 1, "/code/feature", 1),
    ];
    let cells = vec![cohort_cell("claude", None), cohort_cell("codex", None)];
    let state = inspect_cohort_relaunch(&inline, Path::new("/code/feature"), &cells, None, Some(0));
    assert!(
        matches!(state, CohortRelaunchState::Present { leader: Some(ref leader), .. } if leader.as_str() == "first")
    );
    let roleless_team = inline
        .into_iter()
        .map(|mut agent| {
            agent.team = Some("pair".into());
            agent
        })
        .collect::<Vec<_>>();
    let state = inspect_cohort_relaunch(
        &roleless_team,
        Path::new("/code/feature"),
        &cells,
        Some("pair"),
        Some(0),
    );
    assert!(
        matches!(state, CohortRelaunchState::Present { leader: Some(ref leader), .. } if leader.as_str() == "first")
    );
}

#[test]
fn closed_team_relaunch_carries_the_newest_members_channel() {
    let older = in_lane(
        AgentState {
            ended_at: Some(Timestamp::UNIX_EPOCH),
            ..team_agent("claude", "planner", "planner", "/code/review", 20)
        },
        "old-lane",
    );
    let newest = in_lane(
        AgentState {
            ended_at: Some(Timestamp::UNIX_EPOCH),
            ..team_agent("codex", "coder", "coder", "/code/review", 1)
        },
        "triage",
    );
    let foreign = in_lane(
        AgentState {
            team: Some("other".into()),
            ..team_agent("codex", "foreign", "coder", "/code/review", 0)
        },
        "foreign",
    );
    let mut agents = vec![older, newest, foreign];
    for _ in 0..2 {
        assert_eq!(
            inspect_cohort_relaunch(
                &agents,
                Path::new("/code/review"),
                &[cohort_cell("codex", Some("coder"))],
                Some("forge"),
                None,
            ),
            CohortRelaunchState::Closed {
                channel: Some(LaneName::dashed("triage"))
            },
        );
        agents.reverse();
    }
}

#[test]
fn cohort_relaunch_presence_table() {
    let one_cell = vec![cohort_cell("codex", None)];
    let two_cells = vec![cohort_cell("claude", None), cohort_cell("codex", None)];
    let closed = |agent: AgentState| AgentState {
        ended_at: Some(Timestamp::UNIX_EPOCH),
        lane: agent.worktree_path.as_deref().map(checkout_lane),
        ..agent
    };
    let paneless = |agent: AgentState| AgentState {
        pane: None,
        lane: agent.worktree_path.as_deref().map(checkout_lane),
        ..agent
    };
    let member = |kind, id, group, ordinal, secs| {
        inline_agent(kind, id, group, ordinal, "/code/feature", secs)
    };

    let with_pane = agent("codex", "pane", "/code/feature", 3);
    let live_without_pane = {
        let base = agent("codex", "live", "/code/feature", 1);
        AgentState {
            runtime_owner: Some(crate::store::runtime::current_process_owner(
                crate::pane::RuntimeOwnerKind::Agent,
                base.agent_id.to_string(),
            )),
            ..paneless(base)
        }
    };
    let closed_newest_group = vec![
        member("claude", "old-planner", "launch_old", 0, 10),
        member("codex", "old-coder", "launch_old", 1, 9),
        closed(member("claude", "new-planner", "launch_new", 0, 2)),
        closed(member("codex", "new-coder", "launch_new", 1, 1)),
    ];
    let present_group = vec![
        member("claude", "older", "launch_group", 0, 5),
        member("codex", "fresher", "launch_group", 1, 1),
    ];

    let placeholder = paneless(team_agent(
        "codex",
        "launch_019f2cecea067320b667c5946d266e64",
        "coder",
        "/code/feature",
        121,
    ));
    let starting_placeholder = paneless(team_agent(
        "codex",
        "launch_019f2cecea067320b667c5946d266e64",
        "coder",
        "/code/feature",
        119,
    ));
    let failed_placeholder = AgentState {
        status: crate::agents::AgentStatus::Failed,
        ..paneless(team_agent(
            "codex",
            "launch_019f2cecea067320b667c5946d266e64",
            "coder",
            "/code/feature",
            10,
        ))
    };
    let live_placeholder = AgentState {
        runtime_owner: Some(crate::store::runtime::current_process_owner(
            crate::pane::RuntimeOwnerKind::Agent,
            placeholder.agent_id.to_string(),
        )),
        ..placeholder.clone()
    };

    for (label, agents, cells, team, expected) in [
        (
            "absent",
            Vec::new(),
            &one_cell,
            None,
            CohortRelaunchState::Absent,
        ),
        (
            "ended",
            vec![closed(agent("codex", "ended", "/code/feature", 4))],
            &one_cell,
            None,
            CohortRelaunchState::Closed {
                channel: Some(LaneName::dashed("feature")),
            },
        ),
        (
            "unknown with pane",
            vec![with_pane],
            &one_cell,
            None,
            CohortRelaunchState::Present {
                focus: Some((AgentKind::new_unchecked("codex"), "pane".into())),
                leader: None,
                members: vec!["pane".into()],
            },
        ),
        (
            "unknown without pane",
            vec![paneless(agent("codex", "paneless", "/code/feature", 2))],
            &one_cell,
            None,
            CohortRelaunchState::Closed {
                channel: Some(LaneName::dashed("feature")),
            },
        ),
        (
            "live without pane",
            vec![live_without_pane],
            &one_cell,
            None,
            CohortRelaunchState::Present {
                focus: None,
                leader: None,
                members: vec!["live".into()],
            },
        ),
        (
            "newest inline group decides, and it is closed",
            closed_newest_group,
            &two_cells,
            None,
            CohortRelaunchState::Closed {
                channel: Some(LaneName::dashed("feature")),
            },
        ),
        (
            "focus lands on the freshest present member with a pane",
            present_group,
            &two_cells,
            None,
            CohortRelaunchState::Present {
                focus: Some((AgentKind::new_unchecked("codex"), "fresher".into())),
                leader: None,
                members: vec!["older".into(), "fresher".into()],
            },
        ),
        (
            "an unadopted team has no cohort to resume",
            vec![placeholder.clone()],
            &one_cell,
            Some("forge"),
            CohortRelaunchState::Absent,
        ),
        (
            "a failed starting placeholder is never held",
            vec![failed_placeholder],
            &one_cell,
            Some("forge"),
            CohortRelaunchState::Absent,
        ),
        (
            "a starting placeholder under 120s counts as present",
            vec![starting_placeholder],
            &one_cell,
            Some("forge"),
            CohortRelaunchState::Present {
                focus: None,
                leader: None,
                members: vec!["launch_019f2cecea067320b667c5946d266e64".into()],
            },
        ),
        (
            "a live placeholder still protects the starting team",
            vec![live_placeholder],
            &one_cell,
            Some("forge"),
            CohortRelaunchState::Present {
                focus: None,
                leader: None,
                members: vec!["launch_019f2cecea067320b667c5946d266e64".into()],
            },
        ),
        (
            "a partially adopted team still offers resume",
            vec![
                placeholder,
                closed(team_agent(
                    "claude",
                    "planner",
                    "planner",
                    "/code/feature",
                    3,
                )),
            ],
            &two_cells,
            Some("forge"),
            CohortRelaunchState::Closed {
                channel: Some(LaneName::dashed("feature")),
            },
        ),
    ] {
        assert_eq!(
            inspect_cohort_relaunch(&agents, Path::new("/code/feature"), cells, team, None),
            expected,
            "{label}"
        );
    }
}

#[test]
fn starting_seat_window_and_team_seat_holders_match_roles_and_ordinals() {
    use crate::agents::AgentStatus;
    let paneless = |mut agent: AgentState| {
        agent.pane = None;
        agent
    };
    let now = Timestamp::now();
    let at_age = |secs: i64| {
        now.checked_sub(jiff::SignedDuration::from_secs(secs))
            .unwrap()
    };

    let mut row = paneless(team_agent(
        "claude",
        "launch_a",
        "coder",
        "/code/feature",
        1,
    ));
    row.last_seen = at_age(119);
    assert!(row.is_starting(now));
    row.last_seen = at_age(120);
    assert!(!row.is_starting(now));
    row.last_seen = at_age(121);
    assert!(!row.is_starting(now));

    row.last_seen = at_age(10);
    row.status = AgentStatus::Failed;
    assert!(!row.is_starting(now));

    row.status = AgentStatus::Running;
    row.launch_bound = true;
    assert!(!row.is_starting(now));

    row.launch_bound = false;
    row.ended_at = Some(at_age(5));
    assert!(!row.is_starting(now));

    let mut registered = team_agent("claude", "sess-coder", "coder", "/code/feature", 10);
    registered.last_seen = at_age(10);
    assert!(!registered.is_starting(now));

    let cells = vec![
        CohortCell {
            kind: AgentKind::new_unchecked("claude"),
            role: Some("coder".into()),
            profile: None,
        },
        CohortCell {
            kind: AgentKind::new_unchecked("claude"),
            role: Some("scout".into()),
            profile: None,
        },
        CohortCell {
            kind: AgentKind::new_unchecked("claude"),
            role: Some("reviewer".into()),
            profile: None,
        },
    ];
    let live_coder = team_agent("claude", "sess-coder", "coder", "/code/feature", 5);
    let mut starting_scout = paneless(team_agent(
        "claude",
        "launch_scout",
        "scout",
        "/code/feature",
        119,
    ));
    starting_scout.last_seen = at_age(119);
    let mut expired_reviewer = paneless(team_agent(
        "claude",
        "launch_rev_old",
        "reviewer",
        "/code/feature",
        121,
    ));
    expired_reviewer.last_seen = at_age(121);
    let mut failed_reviewer = paneless(team_agent(
        "claude",
        "launch_rev_fail",
        "reviewer",
        "/code/feature",
        5,
    ));
    failed_reviewer.last_seen = at_age(5);
    failed_reviewer.status = AgentStatus::Failed;

    let agents = vec![
        live_coder,
        starting_scout,
        expired_reviewer,
        failed_reviewer,
    ];
    fn cell_keys(cells: &[CohortCell]) -> impl Iterator<Item = (Option<&str>, Option<u32>)> {
        cells
            .iter()
            .enumerate()
            .map(|(index, cell)| (cell.role.as_deref(), u32::try_from(index).ok()))
    }
    assert_eq!(
        team_seat_holders(
            &agents,
            Path::new("/code/feature"),
            "forge",
            cell_keys(&cells),
            now,
            &crate::store::runtime::agent_liveness,
        ),
        vec![
            SeatHolder::Live(&agents[0]),
            SeatHolder::Starting(&agents[1]),
            SeatHolder::Missing,
        ]
    );

    let mut bound_provisional = team_agent("codex", "launch_codex", "coder", "/code/feature", 5);
    bound_provisional.launch_bound = true;
    bound_provisional.last_seen = at_age(5);
    let bound_agents = [bound_provisional];
    assert_eq!(
        team_seat_holders(
            &bound_agents,
            Path::new("/code/feature"),
            "forge",
            cell_keys(&cells[..1]),
            now,
            &crate::store::runtime::agent_liveness,
        ),
        vec![SeatHolder::Live(&bound_agents[0])]
    );

    let roleless_cells = vec![
        CohortCell {
            kind: AgentKind::new_unchecked("claude"),
            role: None,
            profile: None,
        },
        CohortCell {
            kind: AgentKind::new_unchecked("claude"),
            role: None,
            profile: None,
        },
        CohortCell {
            kind: AgentKind::new_unchecked("claude"),
            role: None,
            profile: None,
        },
    ];
    let mut ord0 = agent("claude", "sess-0", "/code/feature", 5);
    ord0.team = Some("peer".into());
    ord0.launch_ordinal = Some(0);
    let mut ord2 = paneless(agent("claude", "launch_ord2", "/code/feature", 30));
    ord2.team = Some("peer".into());
    ord2.launch_ordinal = Some(2);
    ord2.last_seen = at_age(30);
    let roleless_agents = [ord0, ord2];
    assert_eq!(
        team_seat_holders(
            &roleless_agents,
            Path::new("/code/feature"),
            "peer",
            cell_keys(&roleless_cells),
            now,
            &crate::store::runtime::agent_liveness,
        ),
        vec![
            SeatHolder::Live(&roleless_agents[0]),
            SeatHolder::Missing,
            SeatHolder::Starting(&roleless_agents[1]),
        ]
    );
}

/// A team restored at trunk names trunk's lane, never the project directory.
#[test]
fn a_team_restore_tab_at_trunk_is_labelled_root() {
    let (teams, profiles, commands) = team_configs();
    let mut planner = team_agent("claude", "planner", "planner", "/repo", 3);
    set_trunk(&mut planner);
    let tabs = plan_team_restore_tabs(
        &[planner],
        &NO_ACCOUNTS,
        &crate::config::effective::LaunchAgents::from_test_teams(teams.clone()),
        &profiles,
        &commands,
        &crate::config::Selection::default(),
        Some(Path::new("/repo")),
        &WORKSPACE,
        |_| true,
        |_| true,
        false,
        &[],
        dead,
        |_| None,
    )
    .tabs;
    assert_eq!(tabs.len(), 1);
    assert_eq!(tabs[0].label, "#root");
    assert_eq!(tabs[0].cohort.channel, None);
}

/// A restorable team tab carries one seed per declared role, in the team's own
/// layout order: a prior member resumes, a missing one launches fresh, and a
/// group whose team no longer resolves is left for flat recovery.
#[test]
fn team_restore_tabs_seed_every_declared_role() {
    let (teams, profiles, commands) = team_configs();
    let planner = team_agent("claude", "planner", "planner", "/repo/forge", 3);
    let coder = team_agent("codex", "coder", "coder", "/repo/forge", 5);

    for (label, agents, teams, expected) in [
        (
            "declared layout order, not arrival order",
            vec![coder, planner.clone()],
            teams.clone(),
            Some(vec![Some("planner"), Some("coder")]),
        ),
        (
            "a team with only an unadopted placeholder has nothing to restore",
            vec![team_agent(
                "codex",
                "launch_019f2cecea067320b667c5946d266e64",
                "coder",
                "/repo/forge",
                1,
            )],
            teams.clone(),
            None,
        ),
        (
            "a missing member launches fresh beside the resumed one",
            vec![planner.clone()],
            teams,
            Some(vec![Some("planner"), None]),
        ),
        (
            "a team that no longer resolves plans no tab",
            vec![planner],
            TeamsConfig::default(),
            None,
        ),
    ] {
        let tabs = plan_team_restore_tabs(
            &agents,
            &NO_ACCOUNTS,
            &crate::config::effective::LaunchAgents::from_test_teams(teams.clone()),
            &profiles,
            &commands,
            &crate::config::Selection::default(),
            Some(Path::new("/repo")),
            &WORKSPACE,
            |_| true,
            |_| true,
            false,
            &[],
            dead,
            |_| None,
        )
        .tabs;

        let Some(expected) = expected else {
            assert!(tabs.is_empty(), "{label}");
            continue;
        };
        assert_eq!(tabs.len(), 1, "{label}");
        assert_eq!(tabs[0].label, "#forge", "{label}");
        let seeds = tabs[0]
            .cohort
            .seeds
            .iter()
            .map(resume_id)
            .collect::<Vec<_>>();
        assert_eq!(seeds, expected, "{label}");
    }
}

#[test]
fn a_resumed_cohort_seat_carries_its_rows_lane() {
    let (teams, profiles, commands) = team_configs();
    let design = Some(
        crate::ids::Lane::own(crate::ids::LaneHome::Trunk, "/repo")
            .named("design".parse().expect("lane name")),
    );
    let planner = AgentState {
        lane: design.clone(),
        ..team_agent("claude", "planner", "planner", "/repo/forge", 3)
    };
    let seed_lane = |seeds: &[CohortSeed]| match seeds.first() {
        Some(CohortSeed::Resume(seed)) => seed.lane.clone(),
        other => panic!("expected a resume seed, got {other:?}"),
    };

    let resumed = cohort(
        std::slice::from_ref(&planner),
        &[cohort_cell("claude", Some("planner"))],
        Some("forge"),
    )
    .expect("team resume plans the seat");
    assert_eq!(seed_lane(&resumed.seeds), design, "team resume");

    let tabs = plan_team_restore_tabs(
        &[planner],
        &NO_ACCOUNTS,
        &crate::config::effective::LaunchAgents::from_test_teams(teams.clone()),
        &profiles,
        &commands,
        &crate::config::Selection::default(),
        Some(Path::new("/repo")),
        &WORKSPACE,
        |_| true,
        |_| true,
        false,
        &[],
        dead,
        |_| None,
    )
    .tabs;
    assert_eq!(seed_lane(&tabs[0].cohort.seeds), design, "team restore");
}

#[test]
fn split_team_and_flat_keeps_unmatched_agents_for_flat_resume() {
    let (teams, profiles, commands) = team_configs();
    let planner = team_agent("claude", "planner", "planner", "/repo/forge", 3);
    let flat = agent("codex", "flat", "/repo/other", 5);

    let (team, flat_agents) = split_team_and_flat(
        &[planner, flat],
        &NO_ACCOUNTS,
        &crate::config::effective::LaunchAgents::from_test_teams(teams.clone()),
        &profiles,
        &commands,
        &crate::config::Selection::default(),
        Some(Path::new("/repo")),
        &WORKSPACE,
        |_| true,
        |_| true,
        false,
        &[],
        dead,
        |_| None,
    );

    assert_eq!(team.tabs.len(), 1);
    assert_eq!(flat_agents.len(), 1);
    assert_eq!(flat_agents[0].agent_id.as_str(), "flat");
}

#[test]
fn cohort_resume_keeps_a_members_recorded_account_and_refuses_an_undeclared_one() {
    let planner = AgentState {
        login: Some("personal".parse().expect("login name")),
        ..team_agent("claude", "planner", "planner", "/code/forge", 1)
    };
    for history in ["shared", "standalone"] {
        let plan = plan_cohort_resume(
            std::slice::from_ref(&planner),
            &claude_accounts(history),
            None,
            dead,
            &[cohort_cell("claude", Some("planner"))],
            Some("forge"),
            |_| true,
            |_| true,
        )
        .unwrap_or_else(|err| panic!("{history} member should resume on its stamp: {err:?}"));
        let [CohortSeed::Resume(seed)] = plan.seeds.as_slice() else {
            panic!("expected one resume seed, got {:?}", plan.seeds);
        };
        assert_eq!(
            seed.login,
            Some("personal".parse().expect("login name")),
            "{history} keeps recorded stamp"
        );
    }

    // An undeclared recorded account on a resumable seat refuses.
    let removed_planner = AgentState {
        login: Some("removed".parse().expect("login name")),
        ..planner.clone()
    };
    let err = plan_cohort_resume(
        std::slice::from_ref(&removed_planner),
        &claude_accounts("standalone"),
        None,
        dead,
        &[cohort_cell("claude", Some("planner"))],
        Some("forge"),
        |_| true,
        |_| true,
    )
    .unwrap_err();
    let CohortResumeErr::Login(login_err) = err else {
        panic!("expected account refusal, got {err:?}");
    };
    let text = login_err.to_string();
    assert!(
        text.contains("removed")
            && text.contains("rimz accounts add claude removed")
            && !text.contains("--account")
            && !text.contains("accounts use"),
        "{text}"
    );

    // An unresumable row stamped with an undeclared account refills fresh without vetoing the tab.
    let unresumable_coder = AgentState {
        login: Some("removed".parse().expect("login name")),
        ..team_agent("claude", "coder", "coder", "/code/forge", 2)
    };
    let plan = plan_cohort_resume(
        &[planner, unresumable_coder],
        &claude_accounts("standalone"),
        None,
        dead,
        &[
            cohort_cell("claude", Some("planner")),
            cohort_cell("claude", Some("coder")),
        ],
        Some("forge"),
        |_| true,
        |agent| agent.agent_id.as_str() == "planner",
    )
    .expect("unresumable row with undeclared account must refill fresh, not veto the cohort");
    assert!(matches!(plan.seeds[0], CohortSeed::Resume(_)));
    assert!(matches!(plan.seeds[1], CohortSeed::Fresh));
}

#[test]
fn explicit_resume_mode_beats_recorded_and_profile_modes() {
    let mut planner = profile("claude");
    planner.mode = Some(PermissionMode::Auto);
    let profiles = profiles("planner", planner);
    let mut agent = agent("claude", "a1", "/repo", 1);
    agent.profile = Some("planner".into());
    agent.mode = Some(PermissionMode::Yolo);
    agent.record = Some(Box::new(crate::agents::LaunchRecord {
        model: Some("opus".into()),
        effort: Some("high".into()),
        fast: None,
        agent: None,
        auto_compact: None,
        ..Default::default()
    }));
    let mut layout = LayoutSpec::single(crate::harness::spec::Cell::Agent(
        crate::harness::spec::profile_cell("planner", &profiles).unwrap(),
    ));
    restore_routed_cells(
        &mut layout,
        &[CohortSeed::Resume(Box::new(agent))],
        &profiles,
        None,
        &ResumeOverrides {
            permission_mode: Some(PermissionMode::Plan),
            preset: crate::agents::LaunchPreset {
                model: Some("sonnet".into()),
                ..Default::default()
            },
            ..Default::default()
        },
    )
    .unwrap();
    let cell = layout.agent_cells().next().unwrap();
    assert_eq!(cell.launch.mode, Some(PermissionMode::Plan));
    assert_eq!(
        cell.args,
        ["--permission-mode", "plan", "--model", "sonnet"]
    );
}

#[test]
fn harness_override_kind_default_mode_does_not_replace_the_saved_mode() {
    let profiles = project_profiles(&[("planner", "description: Planner\nharness: claude\n")]);
    let claude = crate::agents::resolve_harness("claude").unwrap();
    let mut actual = Vec::new();
    for mode in [None, Some(PermissionMode::Ask), Some(PermissionMode::Yolo)] {
        let cell = crate::harness::spec::profile_cell("planner", &profiles).unwrap();
        let mut layout = LayoutSpec::single(crate::harness::spec::Cell::Agent(cell));
        let mut agent = agent("claude", "a1", "/repo", 1);
        agent.profile = Some("planner".into());
        agent.mode = mode;
        agent.record = Some(Box::default());
        restore_routed_cells(
            &mut layout,
            &[CohortSeed::Resume(Box::new(agent))],
            &profiles,
            None,
            &ResumeOverrides {
                selection: crate::config::Selection::default().harness(Some(claude)),
                ..Default::default()
            },
        )
        .unwrap();
        let cell = layout.agent_cells().next().unwrap();
        actual.push((cell.launch.mode, cell.args.clone()));
    }
    assert_eq!(
        actual,
        [
            (
                Some(PermissionMode::Auto),
                vec![
                    "--tools".into(),
                    "Read".into(),
                    "--effort".into(),
                    "xhigh".into(),
                    "--permission-mode".into(),
                    "auto".into(),
                ]
            ),
            (
                Some(PermissionMode::Ask),
                vec![
                    "--tools".into(),
                    "Read".into(),
                    "--effort".into(),
                    "xhigh".into(),
                    "--permission-mode".into(),
                    "default".into(),
                ]
            ),
            (
                Some(PermissionMode::Yolo),
                vec![
                    "--tools".into(),
                    "Read".into(),
                    "--effort".into(),
                    "xhigh".into(),
                    "--dangerously-skip-permissions".into(),
                ]
            ),
        ]
    );
}

#[test]
fn harness_override_mode_precedence_and_refusals() {
    let profiles = project_profiles(&[(
        "planner",
        "description: Planner\nharness: claude\nmode: plan\n",
    )]);
    let claude = crate::agents::resolve_harness("claude").unwrap();
    let codex = crate::agents::resolve_harness("codex").unwrap();
    let restore = |seed: CohortSeed, harness: crate::agents::Runtime| {
        let mut cell = crate::harness::spec::profile_cell("planner", &profiles).unwrap();
        cell.launch.mode = Some(PermissionMode::Yolo);
        let mut layout = LayoutSpec::single(crate::harness::spec::Cell::Agent(cell));
        let before = layout.clone();
        let result = restore_routed_cells(
            &mut layout,
            &[seed],
            &profiles,
            None,
            &ResumeOverrides {
                selection: crate::config::Selection::default().harness(Some(harness)),
                ..Default::default()
            },
        );
        (before, layout, result)
    };
    let resumed = |mode: Option<PermissionMode>, profile: &str, recorded: bool| {
        let mut agent = agent("claude", "a1", "/repo", 1);
        agent.profile = Some(profile.into());
        agent.mode = mode;
        agent.record = recorded.then(Box::default);
        CohortSeed::Resume(Box::new(agent))
    };
    for (label, seed, mode, mode_args) in [
        (
            "a recorded resumed seat keeps its saved mode under --harness",
            resumed(Some(PermissionMode::Yolo), "planner", true),
            PermissionMode::Yolo,
            vec!["--dangerously-skip-permissions"],
        ),
        (
            "a fresh refill seat replays its layout cell's mode",
            CohortSeed::Fresh,
            PermissionMode::Yolo,
            vec!["--dangerously-skip-permissions"],
        ),
        (
            "a recorded seat with no saved mode falls back to the profile's mode",
            resumed(None, "planner", true),
            PermissionMode::Plan,
            vec!["--permission-mode", "plan"],
        ),
        (
            "an unrecorded unstamped seat keeps its layout cell's mode under --harness",
            resumed(None, "planner", false),
            PermissionMode::Yolo,
            vec!["--dangerously-skip-permissions"],
        ),
    ] {
        let (_, layout, result) = restore(seed, claude);
        result.unwrap();
        let cell = layout.agent_cells().next().unwrap();
        assert_eq!(cell.launch.mode, Some(mode), "{label}");
        assert!(
            cell.args.windows(mode_args.len()).any(|w| w == mode_args),
            "{label}: expected {mode_args:?} in {:?}",
            cell.args
        );
        assert_eq!(
            cell.launch.record.as_ref().unwrap().harness.as_deref(),
            Some("claude"),
            "{label}"
        );
        assert_eq!(cell.launch.record.as_ref().unwrap().agent, None, "{label}");
        assert!(!cell.resume_model_override, "{label}");
    }
    let retired = crate::harness::spec::profile_cell("retired", &profiles)
        .unwrap_err()
        .to_string();
    let (before, after, result) = restore(resumed(None, "retired", true), claude);
    assert_eq!(
        result,
        Err(PostureDegrade::Unresolved {
            profile: "retired".into(),
            reason: retired,
        })
    );
    assert_eq!(after, before);

    let (before, after, result) = restore(resumed(None, "planner", true), codex);
    assert!(
        matches!(result, Err(PostureDegrade::OverrideRejected { .. })),
        "{result:?}"
    );
    assert_eq!(after, before);
}

#[test]
fn tier_stamped_legacy_seat_keeps_the_layout_mode() {
    let planner = routed_profile();
    let profiles = profiles("planner", planner);
    for (label, tier, record, mode, args) in [
        (
            "a stamped seat without a record keeps the layout mode",
            Some(tier_stamp("opus")),
            None,
            PermissionMode::Auto,
            vec!["--permission-mode", "auto"],
        ),
        (
            "a recorded seat replays its saved mode",
            Some(tier_stamp("opus")),
            Some(crate::agents::LaunchRecord::default()),
            PermissionMode::Yolo,
            vec!["--dangerously-skip-permissions"],
        ),
        (
            "an unstamped seat keeps the layout mode",
            None,
            None,
            PermissionMode::Auto,
            vec!["--permission-mode", "auto"],
        ),
    ] {
        let mut cell = crate::harness::spec::profile_cell("planner", &profiles).unwrap();
        cell.launch.mode = Some(PermissionMode::Auto);
        let mut layout = LayoutSpec::single(crate::harness::spec::Cell::Agent(cell));
        let mut agent = agent("claude", "a1", "/repo", 1);
        agent.profile = Some("planner".into());
        agent.mode = Some(PermissionMode::Yolo);
        agent.tier = tier;
        agent.record = record.map(Box::new);
        restore_routed_cells(
            &mut layout,
            &[CohortSeed::Resume(Box::new(agent))],
            &profiles,
            None,
            &Default::default(),
        )
        .unwrap();
        let cell = layout.agent_cells().next().unwrap();
        assert_eq!(cell.launch.mode, Some(mode), "{label}");
        let permission = [
            "--permission-mode",
            "auto",
            "plan",
            "--dangerously-skip-permissions",
        ];
        assert_eq!(
            cell.args
                .iter()
                .filter(|arg| permission.contains(&arg.as_str()))
                .collect::<Vec<_>>(),
            args,
            "{label}"
        );
    }
}

#[test]
fn degraded_stamped_seat_refuses_its_cohort_restore() {
    let mut profiles = profiles("planner", profile("codex"));
    profiles.0.insert("helper".into(), profile("claude"));
    for (label, profile, tier, record) in [
        (
            "a tier-stamped seat whose profile moved to another kind",
            "helper",
            Some(tier_stamp("astra")),
            None,
        ),
        (
            "a recorded seat whose profile is gone",
            "retired",
            None,
            Some(Box::new(crate::agents::LaunchRecord::default())),
        ),
    ] {
        let mut seat = agent("codex", "a1", "/repo", 1);
        seat.profile = Some(profile.into());
        seat.mode = Some(PermissionMode::Yolo);
        seat.tier = tier;
        seat.record = record;
        let reason = resolve_posture(
            PostureRequest {
                record: seat.record.as_deref(),
                profile: seat.profile.as_deref(),
                kind: &seat.kind,
                stamped_mode: seat.mode,
                stamped_tier: seat.tier.as_deref(),
                stamped_middleware: seat.middleware.as_deref(),
                stamped_labels: Some(&seat.labels),
            },
            &profiles,
            None,
        )
        .degraded
        .expect(label);
        let mut layout = LayoutSpec::single(crate::harness::spec::Cell::Agent(
            crate::harness::spec::profile_cell("helper", &profiles).unwrap(),
        ));
        layout.columns[0]
            .rows
            .push(crate::harness::spec::Cell::Agent(
                crate::harness::spec::profile_cell("planner", &profiles).unwrap(),
            ));
        let failing = layout.agent_cells().nth(1).unwrap().clone();
        let result = restore_routed_cells(
            &mut layout,
            &[CohortSeed::Fresh, CohortSeed::Resume(Box::new(seat))],
            &profiles,
            None,
            &Default::default(),
        );
        assert_eq!(result, Err(reason), "{label}");
        let mut cells = layout.agent_cells();
        assert!(cells.next().unwrap().launch.record.is_some(), "{label}");
        assert_eq!(cells.next().unwrap(), &failing, "{label}");
    }

    let (teams, profiles, commands) = team_configs();
    let planner = AgentState {
        profile: Some("claude-plan".to_owned()),
        tier: Some(tier_stamp("opus")),
        ..team_agent("codex", "planner", "planner", "/repo/forge", 3)
    };
    let (team, flat) = split_team_and_flat(
        std::slice::from_ref(&planner),
        &NO_ACCOUNTS,
        &crate::config::effective::LaunchAgents::from_test_teams(teams.clone()),
        &profiles,
        &commands,
        &crate::config::Selection::default(),
        Some(Path::new("/repo")),
        &WORKSPACE,
        |_| true,
        |_| true,
        false,
        &[],
        dead,
        |_| None,
    );
    assert!(team.tabs.is_empty());
    assert_eq!(flat, [planner]);
}

#[test]
fn invalid_record_effort_refuses_its_cohort_restore() {
    let profiles = profiles("worker", profile("hermes"));
    let mut seat = agent("hermes", "a1", "/repo", 1);
    seat.profile = Some("worker".into());
    seat.record = Some(Box::new(crate::agents::LaunchRecord {
        effort: Some("bogus".into()),
        ..Default::default()
    }));
    let reason = resolve_posture(
        PostureRequest {
            record: seat.record.as_deref(),
            profile: seat.profile.as_deref(),
            kind: &seat.kind,
            stamped_mode: None,
            stamped_tier: None,
            stamped_middleware: None,
            stamped_labels: None,
        },
        &profiles,
        None,
    )
    .degraded
    .unwrap();
    let mut layout = LayoutSpec::single(crate::harness::spec::Cell::Agent(
        crate::harness::spec::profile_cell("worker", &profiles).unwrap(),
    ));
    let result = restore_routed_cells(
        &mut layout,
        &[CohortSeed::Resume(Box::new(seat))],
        &profiles,
        None,
        &Default::default(),
    );
    assert_eq!(result, Err(reason));
}

#[test]
fn resumed_and_fresh_seats_record_their_postures_auto_compact_count() {
    let profiles = profiles(
        "planner",
        Profile {
            auto_compact: Some("200k".into()),
            ..profile("claude")
        },
    );
    let cell = crate::harness::spec::profile_cell("planner", &profiles).unwrap();
    let declared = cell.auto_compact.clone();
    assert!(declared.is_some());
    let mut layout = LayoutSpec::single(crate::harness::spec::Cell::Agent(cell.clone()));
    layout.columns[0]
        .rows
        .push(crate::harness::spec::Cell::Agent(cell));
    let mut agent = agent("claude", "a1", "/repo", 1);
    agent.profile = Some("planner".into());
    agent.record = Some(Box::new(
        serde_json::from_value(serde_json::json!({
            "model": null, "effort": null, "agent": null, "auto_compact": 372_000
        }))
        .unwrap(),
    ));
    restore_routed_cells(
        &mut layout,
        &[CohortSeed::Resume(Box::new(agent)), CohortSeed::Fresh],
        &profiles,
        None,
        &Default::default(),
    )
    .unwrap();
    let actual = layout
        .agent_cells()
        .map(|cell| {
            (
                cell.auto_compact.clone(),
                serde_json::to_value(cell.launch.record.as_ref().unwrap()).unwrap()["auto_compact"]
                    .as_u64(),
            )
        })
        .collect::<Vec<_>>();
    assert_eq!(actual, vec![(declared, Some(200_000)); 2]);
}

/// A swap's bound replacement that failed holds its agent, so the session it
/// replaced is no cohort member: neither resume nor a fresh relaunch's check
/// picks the conversation Runtime hides behind the failed card.
#[test]
fn a_failed_bound_replacement_hides_the_session_it_replaced_from_cohorts() {
    let replaced = AgentState {
        launch_id: Some("launch_coder".into()),
        ended_at: Some(jiff::Timestamp::now()),
        ..team_agent("codex", "sess-replaced", "coder", "/repo/forge", 20)
    };
    let failed = AgentState {
        launch_id: replaced.launch_id.clone(),
        epoch: 1,
        launch_bound: true,
        status: crate::agents::AgentStatus::Failed,
        ..team_agent("codex", "launch_failed", "coder", "/repo/forge", 10)
    };
    let agents = [replaced, failed];
    let cells = [cohort_cell("codex", Some("coder"))];
    let plan = cohort_with(&agents, &cells, Some("forge"), dead, |_| true, |_| true);
    assert!(
        matches!(plan, Err(CohortResumeErr::NothingToResume { .. })),
        "{plan:?}"
    );
    assert!(matches!(
        inspect_cohort_relaunch(
            &agents,
            Path::new("/repo/forge"),
            &cells,
            Some("forge"),
            None
        ),
        CohortRelaunchState::Absent
    ));
}

#[test]
fn cohort_continue_resolves_subagent_override_and_refuses_cross_provider_model() {
    let root = tempfile::tempdir().unwrap();
    std::fs::create_dir(root.path().join("agents")).unwrap();
    std::fs::create_dir(root.path().join("subagents")).unwrap();
    std::fs::write(
        root.path().join("agents/claude.md"),
        "---\ndescription: Claude base\n---\nClaude house.\n",
    )
    .unwrap();
    std::fs::write(
        root.path().join("agents/codex.md"),
        "---\ndescription: Codex base\n---\nCodex house.\n",
    )
    .unwrap();
    std::fs::write(
        root.path().join("agents/astra.md"),
        "---\ndescription: Astra\nharness: codex\nmodel: astra\neffort: low\ntools: [Bash, Read]\n---\nAstra craft.\n",
    )
    .unwrap();
    std::fs::write(
        root.path().join("subagents/advisor.md"),
        "---\ndescription: Advisor\nharness: claude\nmodel: opus\neffort: high\ntools: [Read]\n---\nAdvise.\n",
    )
    .unwrap();
    let machine =
        crate::config::MachineConfig::parse_text(&root.path().join("config.toml"), "", root.path())
            .unwrap();

    // 1. Cohort `--continue` for a subagent-scope record whose recorded `agent` (`astra`) sits in
    //    `[agents.profiles]` resolves cleanly onto codex without degrading.
    let mut subagent_seed = agent("codex", "a1", "/repo", 1);
    subagent_seed.profile = Some("advisor".into());
    subagent_seed.profile_scope = Some(ProfileScope::Subagents);
    subagent_seed.record = Some(Box::new(crate::agents::LaunchRecord {
        model: Some("astra".into()),
        effort: Some("high".into()),
        agent: Some("astra".into()),
        ..Default::default()
    }));
    let mut layout = LayoutSpec::single(crate::harness::spec::Cell::Agent(
        crate::harness::spec::profile_cell("advisor", &machine.subagents.profiles).unwrap(),
    ));
    restore_routed_cells(
        &mut layout,
        &[CohortSeed::Resume(Box::new(subagent_seed.clone()))],
        &machine.agents.profiles,
        Some(&machine.subagents.profiles),
        &ResumeOverrides::default(),
    )
    .expect("subagent-scope cohort member with agents-table override must resolve");
    let cell = layout.agent_cells().next().unwrap();
    assert_eq!(cell.kind.as_str(), "codex");
    assert_eq!(cell.launch.model.as_deref(), Some("astra"));
    assert_eq!(cell.launch.effort.as_deref(), Some("high"));
    assert!(
        cell.system_prompt_file
            .as_ref()
            .is_some_and(|src| src.origin().ends_with("agents/codex.md")),
        "{:?}",
        cell.system_prompt_file
    );
    assert!(
        cell.append_system_prompt_files
            .iter()
            .any(|src| src.origin().ends_with("subagents/advisor.md")),
        "{:?}",
        cell.append_system_prompt_files
    );

    // 2. Cohort `--continue` with `--harness codex` and `--model opus` across providers must refuse
    //    with the session-kind conflict line.
    let mut layout = LayoutSpec::single(crate::harness::spec::Cell::Agent(
        crate::harness::spec::profile_cell("advisor", &machine.subagents.profiles).unwrap(),
    ));
    let err = restore_routed_cells(
        &mut layout,
        &[CohortSeed::Resume(Box::new(subagent_seed))],
        &machine.agents.profiles,
        Some(&machine.subagents.profiles),
        &ResumeOverrides {
            selection: crate::config::Selection::default()
                .harness(Some(crate::agents::resolve_harness("codex").unwrap())),
            preset: crate::agents::LaunchPreset {
                model: Some("opus".into()),
                ..Default::default()
            },
            ..Default::default()
        },
    )
    .expect_err("cross-provider --harness + --model on cohort resume must refuse");
    assert_eq!(
        err,
        PostureDegrade::OverrideRejected {
            reason:
                "this session is codex, but --model opus runs on claude; resume with a codex model or launch fresh"
                    .into()
        }
    );
}

#[test]
fn cohort_resume_same_kind_harness_override_on_tiered_profile_and_kind_base_fallback_succeed() {
    let root = tempfile::tempdir().unwrap();
    std::fs::create_dir(root.path().join("agents")).unwrap();
    std::fs::write(
        root.path().join("agents/claude.md"),
        "---\ndescription: Claude base\n---\nClaude house.\n",
    )
    .unwrap();
    std::fs::write(
        root.path().join("agents/codex.md"),
        "---\ndescription: Codex base\n---\nCodex house.\n",
    )
    .unwrap();
    std::fs::write(
        root.path().join("agents/principal_worker.md"),
        "---\ndescription: Principal worker\nharness: claude\ntier: principal\ntools: [Read]\n---\nPrincipal.\n",
    )
    .unwrap();
    let machine =
        crate::config::MachineConfig::parse_text(&root.path().join("config.toml"), "", root.path())
            .unwrap();

    // Finding 9 via `restore_routed_cells`: codex session on a claude-only principal-tier profile
    // resumed with `--harness codex` (with and without `--model sol`).
    let codex_seed = AgentState {
        name: Some("codex-worker".into()),
        profile: Some("principal_worker".into()),
        mode: Some(PermissionMode::Auto),
        record: Some(Box::new(crate::agents::LaunchRecord {
            model: Some("sol".into()),
            ..Default::default()
        })),
        ..agent("codex", "codex-principal", "/repo", 0)
    };
    let codex = crate::agents::resolve_harness("codex").unwrap();
    for (label, model_flag, expected_model) in [
        ("--harness codex", None, Some("sol")),
        ("--harness codex --model sol", Some("sol"), Some("sol")),
    ] {
        let mut layout = LayoutSpec::single(crate::harness::spec::Cell::Agent(
            crate::harness::spec::profile_cell("principal_worker", &machine.agents.profiles)
                .unwrap(),
        ));
        restore_routed_cells(
            &mut layout,
            &[CohortSeed::Resume(Box::new(codex_seed.clone()))],
            &machine.agents.profiles,
            Some(&machine.subagents.profiles),
            &ResumeOverrides {
                selection: crate::config::Selection::default().harness(Some(codex)),
                preset: crate::agents::LaunchPreset {
                    model: model_flag.map(str::to_owned),
                    ..Default::default()
                },
                ..Default::default()
            },
        )
        .unwrap_or_else(|err| panic!("{label}: unexpected error: {err:?}"));
        let cell = layout.agent_cells().next().unwrap();
        assert_eq!(cell.kind.as_str(), "codex", "{label}");
        assert_eq!(cell.launch.model.as_deref(), expected_model, "{label}");
    }

    // Finding 5 via `restore_routed_cells`: harness base `claude` launched `--agent codex --tier
    // senior` after falling back to `claude`.
    let fallback_stamp = crate::agents::TierStamp {
        tier: crate::config::tiers::ModelTier::Senior,
        model: "opus".into(),
        used_tier: None,
        unbuildable: Vec::new(),
        skipped: Vec::new(),
    };
    let fallback_seed = AgentState {
        name: Some("fallback-claude".into()),
        profile: Some("claude".into()),
        mode: Some(PermissionMode::Auto),
        tier: Some(Box::new(fallback_stamp.clone())),
        record: Some(Box::new(crate::agents::LaunchRecord {
            model: Some("opus".into()),
            agent: Some("codex".into()),
            ..Default::default()
        })),
        ..agent("claude", "fallback-1", "/repo", 0)
    };
    let mut layout = LayoutSpec::single(crate::harness::spec::Cell::Agent(
        crate::harness::spec::profile_cell("claude", &machine.agents.profiles).unwrap(),
    ));
    restore_routed_cells(
        &mut layout,
        &[CohortSeed::Resume(Box::new(fallback_seed))],
        &machine.agents.profiles,
        Some(&machine.subagents.profiles),
        &ResumeOverrides::default(),
    )
    .expect("harness base tier-fallback replay via restore_routed_cells must succeed");
    let cell = layout.agent_cells().next().unwrap();
    assert_eq!(cell.kind.as_str(), "claude");
    assert_eq!(cell.launch.model.as_deref(), Some("opus"));
    assert_eq!(cell.launch.tier.as_deref(), Some(&fallback_stamp));
}

#[test]
fn a_relaunch_on_the_built_in_kind_base_keeps_the_prompt_rule_of_its_launch() {
    let home = tempfile::tempdir().unwrap();
    for (path, text) in [
        (
            "agents/worker.md",
            "---\ndescription: Worker\nharness: claude\n---\n",
        ),
        (
            "teams/probe.md",
            "---\nleader: lead\nstages: [Plan, Review]\nroles:\n  - profile: worker\n    role: lead\n    owns: [Plan]\n  - profile: worker\n    role: judge\n    owns: [Review]\n---\nPipeline.",
        ),
    ] {
        let path = home.path().join(path);
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(path, text).unwrap();
    }
    let loaded = crate::config::definitions::load(
        home.path(),
        crate::config::definitions::SkillCheck::Skip,
        &crate::config::CommandsConfig::default(),
        &home.path().join("config.toml"),
        &crate::config::tiers::TierConfig::default(),
        None,
    );
    assert!(loaded.errors.is_empty(), "{:?}", loaded.errors);
    let kind = crate::ids::AgentKind::new_unchecked("claude");
    let posture = |profile: &str, team: Option<&str>, role: Option<&str>| {
        let request = PostureRequest {
            record: None,
            profile: Some(profile),
            kind: &kind,
            stamped_mode: None,
            stamped_tier: None,
            stamped_middleware: None,
            stamped_labels: None,
        };
        let posture = resolve_member_posture(
            request,
            &loaded.agent_profiles,
            None,
            &loaded.teams,
            team,
            role,
            &crate::config::Selection::default(),
        );
        assert_eq!(posture.degraded, None, "{profile}");
        posture
            .launch
            .system_prompt_file
            .map(|source| match source {
                crate::config::PromptSource::Text { text, .. } => text,
                crate::config::PromptSource::File(path) => panic!("{}", path.display()),
            })
    };
    assert_eq!(posture("worker", None, None), None);
    let seat = posture("probe.lead", Some("probe"), Some("lead")).unwrap();
    assert!(
        seat.starts_with("You are an agent working with the user"),
        "{seat}"
    );
}

#[test]
fn cohort_resume_with_explicit_account_moves_within_pool_and_refuses_cross_pool_or_multi_provider()
{
    let accounts: crate::config::AccountsConfig = toml::from_str(
        "[claude.work]\nhome = \"/srv/claude-work\"\n\
         [claude.solo]\nhome = \"/srv/claude-solo\"\nhistory = \"standalone\"\n\
         [codex.work]\nhome = \"/srv/codex-work\"\n",
    )
    .expect("accounts toml");
    let work: crate::ids::LoginName = "work".parse().unwrap();
    let solo: crate::ids::LoginName = "solo".parse().unwrap();

    // Resumed seat moves default -> shared `work`, while an unresumable seat stays `Fresh`.
    let planner = team_agent("claude", "planner", "planner", "/code/forge", 1);
    let cells = [
        cohort_cell("claude", Some("planner")),
        cohort_cell("claude", Some("coder")),
    ];
    let plan = plan_cohort_resume(
        std::slice::from_ref(&planner),
        &accounts,
        Some(&work),
        dead,
        &cells,
        Some("forge"),
        |_| true,
        |_| true,
    )
    .expect("same-pool cohort move must succeed");
    assert_eq!(plan.seeds.len(), 2);
    let CohortSeed::Resume(seed) = &plan.seeds[0] else {
        panic!("expected resumed planner, got {:?}", plan.seeds);
    };
    assert_eq!(seed.login.as_ref(), Some(&work));
    assert_eq!(plan.seeds[1], CohortSeed::Fresh);

    // Cross-pool standalone target refuses with LoginMismatch.
    let err = plan_cohort_resume(
        std::slice::from_ref(&planner),
        &accounts,
        Some(&solo),
        dead,
        &cells,
        Some("forge"),
        |_| true,
        |_| true,
    )
    .unwrap_err();
    assert!(
        matches!(err, CohortResumeErr::Login(RelaunchLoginErr::Mismatch(_))),
        "expected pool mismatch refusal, got {err:?}"
    );

    // A tier-routed cohort that resolves to a single layout kind (`claude`) but matches a prior
    // `codex` seat beside a fresh `claude` seat spans >1 provider and refuses with the fresh
    // launch multi-provider error.
    let mut routed_planner = team_agent("codex", "planner-codex", "planner", "/code/forge", 1);
    routed_planner.profile = Some("planner".into());
    routed_planner.record = Some(Box::new(crate::agents::LaunchRecord {
        model: Some("gpt-6-sol".into()),
        ..Default::default()
    }));
    let routed_cells = [
        CohortCell {
            kind: AgentKind::new_unchecked("claude"),
            role: Some("planner".into()),
            profile: Some("planner".into()),
        },
        cohort_cell("claude", Some("coder")),
    ];
    let err = plan_cohort_resume(
        std::slice::from_ref(&routed_planner),
        &accounts,
        Some(&work),
        dead,
        &routed_cells,
        Some("forge"),
        |_| true,
        |_| true,
    )
    .unwrap_err();
    let CohortResumeErr::MultipleAccountKinds { kinds } = err else {
        panic!("expected multi-provider account refusal, got {err:?}");
    };
    assert_eq!(
        kinds,
        vec![
            AgentKind::new_unchecked("claude"),
            AgentKind::new_unchecked("codex"),
        ]
    );
}

#[test]
fn restore_routed_cells_routes_each_seat_on_its_own_login_availability() {
    use crate::agents::TierSkipReason;
    use crate::config::tiers::ModelTier;

    let (_dir, mut profiles) = tiered_claude("planner", None);
    let planner_profile = profiles.0["planner"].clone();
    profiles.0.insert("coder".to_owned(), planner_profile);
    let tiers: crate::config::tiers::TierConfig =
        toml::from_str("junior = []\nsenior = ['opus', 'sonnet']\n").unwrap();
    let personal: LoginName = "personal".parse().unwrap();
    let work: LoginName = "work".parse().unwrap();
    let personal_for_closure = personal.clone();
    // `personal` has `opus` spent; room default (`None`) and `work` are healthy.
    let base_selection =
        crate::config::Selection::new(&tiers).availability_by_login(move |kind, login, model| {
            (kind == "claude" && login == Some(&personal_for_closure) && model == "opus")
                .then_some(TierSkipReason::Exhausted { until: None })
        });
    let two_seat_layout = || {
        let mut planner_cell = crate::harness::spec::profile_cell_for_replay(
            "planner",
            &profiles,
            None,
            None,
            &crate::config::Selection::new(&tiers),
            None,
        )
        .unwrap();
        planner_cell.launch.role = Some("planner".to_owned());
        let mut coder_cell = crate::harness::spec::profile_cell_for_replay(
            "coder",
            &profiles,
            None,
            None,
            &crate::config::Selection::new(&tiers),
            None,
        )
        .unwrap();
        coder_cell.launch.role = Some("coder".to_owned());
        LayoutSpec {
            columns: vec![crate::harness::spec::Column {
                rows: vec![
                    crate::harness::spec::Cell::Agent(planner_cell),
                    crate::harness::spec::Cell::Agent(coder_cell),
                ],
                stacked: false,
            }],
        }
    };

    // Resumed seat on spent `personal` + fresh refill on healthy room default:
    // both with `--tier senior` and without `--tier` (record-less resumed seat).
    for tier_flag in [Some(ModelTier::Senior), None] {
        let mut layout = two_seat_layout();
        let mut planner = team_agent("claude", "p1", "planner", "/repo", 1);
        planner.profile = Some("planner".into());
        planner.login = Some(personal.clone());
        let seeds = [CohortSeed::Resume(Box::new(planner)), CohortSeed::Fresh];
        restore_routed_cells(
            &mut layout,
            &seeds,
            &profiles,
            None,
            &ResumeOverrides {
                selection: base_selection.clone().tier(tier_flag),
                ..Default::default()
            },
        )
        .unwrap();
        let cells: Vec<_> = layout.agent_cells().collect();
        assert_eq!(
            cells[0].launch.model.as_deref(),
            Some("sonnet"),
            "tier_flag={tier_flag:?}: resumed seat on spent `personal` falls back"
        );
        assert_eq!(
            cells[0]
                .launch
                .tier
                .as_deref()
                .map(|stamp| stamp.model.as_str()),
            Some("sonnet"),
            "tier_flag={tier_flag:?}: record-less resumed seat keeps its routed tier stamp"
        );
        assert_eq!(
            cells[1].launch.model.as_deref(),
            Some("opus"),
            "tier_flag={tier_flag:?}: fresh refill uses room default availability, not sibling's `personal`"
        );
    }

    // Mirror: two resumed seats on two logins (`personal` spent, `work` healthy).
    for tier_flag in [Some(ModelTier::Senior), None] {
        let mut layout = two_seat_layout();
        let mut planner = team_agent("claude", "p1", "planner", "/repo", 1);
        planner.profile = Some("planner".into());
        planner.login = Some(personal.clone());
        let mut coder = team_agent("claude", "c1", "coder", "/repo", 2);
        coder.profile = Some("coder".into());
        coder.login = Some(work.clone());
        let seeds = [
            CohortSeed::Resume(Box::new(planner)),
            CohortSeed::Resume(Box::new(coder)),
        ];
        restore_routed_cells(
            &mut layout,
            &seeds,
            &profiles,
            None,
            &ResumeOverrides {
                selection: base_selection.clone().tier(tier_flag),
                ..Default::default()
            },
        )
        .unwrap();
        let cells: Vec<_> = layout.agent_cells().collect();
        assert_eq!(
            cells[0].launch.model.as_deref(),
            Some("sonnet"),
            "tier_flag={tier_flag:?}: planner on spent `personal` gets sonnet"
        );
        assert_eq!(
            cells[1].launch.model.as_deref(),
            Some("opus"),
            "tier_flag={tier_flag:?}: coder on healthy `work` keeps opus"
        );
    }
}

#[test]
fn cohort_resume_blocks_on_live_straggler_and_foreign_namespace_but_ignores_same_pid_clear() {
    use crate::pane::{RuntimeOwner, RuntimeOwnerKind};

    let mut straggler = in_lane(
        team_agent("claude", "coder-1", "coder", "/repo/feat", 1),
        "feat",
    );
    straggler.ended_at = Some(Timestamp::UNIX_EPOCH);
    straggler.runtime_owner = Some(RuntimeOwner::new(
        RuntimeOwnerKind::Agent,
        "coder-1",
        7001,
        Some("ns:100:555".to_owned()),
    ));

    // 1. Live ended straggler blocks cohort resume as MembersStillLive.
    let err = cohort_with(
        std::slice::from_ref(&straggler),
        &[cohort_cell("claude", Some("coder"))],
        Some("forge"),
        |_| AgentLiveness::Live { pid: 7001 },
        |_| true,
        |_| true,
    )
    .expect_err("live straggler must block cohort resume");
    assert_eq!(
        err,
        CohortResumeErr::MembersStillLive {
            labels: vec!["claude:coder-1".to_owned()],
            checkout: Some(PathBuf::from("/repo/feat")),
        }
    );

    // 2. ForeignNamespace ended straggler fails closed with MembersForeignNamespace.
    let err = cohort_with(
        std::slice::from_ref(&straggler),
        &[cohort_cell("claude", Some("coder"))],
        Some("forge"),
        |_| AgentLiveness::ForeignNamespace,
        |_| true,
        |_| true,
    )
    .expect_err("foreign-namespace ended row must fail closed");
    assert_eq!(
        err,
        CohortResumeErr::MembersForeignNamespace {
            labels: vec!["claude:coder-1".to_owned()],
        }
    );

    // 3. Ended row superseded by a same-PID unended row (bare vs tagged across reload) does NOT
    //    block resuming another session that matched that ended row.
    let mut bare_old = straggler.clone();
    bare_old.runtime_owner = Some(RuntimeOwner::new(
        RuntimeOwnerKind::Agent,
        "coder-1",
        7001,
        Some("555".to_owned()),
    ));
    let mut clear_successor = in_lane(
        team_agent("claude", "other-role", "reviewer", "/repo/feat", 0),
        "feat",
    );
    clear_successor.ended_at = None;
    clear_successor.runtime_owner = Some(RuntimeOwner::new(
        RuntimeOwnerKind::Agent,
        "other-role",
        7001,
        Some("ns:100:555".to_owned()),
    ));
    let plan = cohort_with(
        &[bare_old, clear_successor],
        &[cohort_cell("claude", Some("coder"))],
        Some("forge"),
        |_| AgentLiveness::Live { pid: 7001 },
        |_| true,
        |_| true,
    )
    .expect("ended row superseded by same-PID unended row must not block resume");
    assert_eq!(plan.seeds.len(), 1);
}

#[test]
fn unstamped_cohort_member_under_harness_keeps_role_model_and_applies_variant() {
    let root = tempfile::tempdir().unwrap();
    std::fs::create_dir(root.path().join("agents")).unwrap();
    std::fs::create_dir(root.path().join("teams")).unwrap();
    std::fs::write(
        root.path().join("agents/opencode.md"),
        "---\ndescription: OpenCode base\n---\nOpenCode.\n",
    )
    .unwrap();
    std::fs::write(
        root.path().join("agents/worker.md"),
        "---\ndescription: Worker\nharness: opencode\nmodel: anthropic/claude-sonnet-4-5\n---\nWorker.\n",
    )
    .unwrap();
    std::fs::write(
        root.path().join("teams/squad.md"),
        "---\ndescription: Squad\nleader: lead\nstages: [Work]\nroles:\n  - role: lead\n    profile: worker\n    model: anthropic/claude-opus-4-6\n    owns: [Work]\n---\nSquad.\n",
    )
    .unwrap();
    let machine =
        crate::config::MachineConfig::parse_text(&root.path().join("config.toml"), "", root.path())
            .unwrap();
    let launch = crate::config::effective::load(&machine, root.path()).unwrap();
    let resolved = crate::harness::plan::resolve_launch(
        &launch,
        ProfileScope::Agents,
        &machine.agents.commands,
        Some("squad"),
        &crate::config::Selection::default(),
        crate::harness::plan::EmbeddedAdmission::None,
    )
    .unwrap();
    let mut layout = resolved.layout;
    let initial_model = layout.agent_cells().next().unwrap().launch.model.clone();
    assert_eq!(
        initial_model.as_deref(),
        Some("anthropic/claude-opus-4-6"),
        "team role model must override profile model in layout"
    );

    let mut member = agent("opencode", "a1", "/repo", 1);
    member.profile = Some("worker".into());
    member.team = Some("squad".into());
    member.role = Some("lead".into());
    member.record = None;
    member.tier = None;

    let mini = crate::agents::resolve_harness("opencode-mini").unwrap();
    restore_routed_cells(
        &mut layout,
        &[CohortSeed::Resume(Box::new(member))],
        &launch.profiles,
        Some(&launch.subagent_profiles),
        &ResumeOverrides {
            team: launch.teams.0.get("squad"),
            selection: crate::config::Selection::default().harness(Some(mini)),
            ..Default::default()
        },
    )
    .unwrap();
    let cell = layout.agent_cells().next().unwrap();
    assert_eq!(
        cell.launch.model.as_deref(),
        Some("anthropic/claude-opus-4-6"),
        "unstamped cohort resume with --harness must keep the team role model"
    );
    assert_eq!(
        cell.args.first().map(String::as_str),
        Some("mini"),
        "expected opencode-mini variant args in {:?}",
        cell.args
    );
    assert!(!cell.resume_model_override);
    let rec = cell.launch.record.as_ref().unwrap();
    assert_eq!(rec.model.as_deref(), Some("anthropic/claude-opus-4-6"));
    assert_eq!(rec.harness.as_deref(), Some("opencode-mini"));
    assert_eq!(rec.agent, None);
}

#[test]
fn inline_layout_ignores_starting_rows_in_cohort_relaunch_inspection() {
    let now = Timestamp::from_second(10_000).unwrap();
    let mut starting = AgentState::stub(
        "claude",
        "launch_inline_1",
        crate::agents::AgentStatus::Idle,
    );
    starting.launch_id = Some("launch_inline_1".into());
    starting.launch_group = Some("grp-inline".into());
    starting.launch_ordinal = Some(0);
    starting.launch_bound = false;
    starting.last_activity = now - std::time::Duration::from_secs(30);
    starting.lane = Some(crate::ids::Lane::own(
        crate::ids::LaneHome::Worktree,
        "/repo/feat",
    ));
    starting.worktree_path = Some("/repo/feat".into());

    let pair = [cohort_cell("claude", None), cohort_cell("codex", None)];
    assert_eq!(
        inspect_cohort_relaunch_at(
            std::slice::from_ref(&starting),
            Path::new("/repo/feat"),
            &pair,
            None,
            Some(0),
            now,
        ),
        CohortRelaunchState::Absent
    );
    let single = [cohort_cell("claude", None)];
    assert_eq!(
        inspect_cohort_relaunch_at(
            std::slice::from_ref(&starting),
            Path::new("/repo/feat"),
            &single,
            None,
            Some(0),
            now,
        ),
        CohortRelaunchState::Absent
    );
}
