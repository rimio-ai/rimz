use super::*;
use crate::agents::{AgentLifecycleObservation, LifecycleSignal};
use crate::config::{Isolation, Profile, RoleBinding, Team};
use crate::harness::plan::CohortSeed;
use crate::harness::resume::RecoveryEntry;
use crate::ids::{MuxName, PaneId};

#[test]
#[cfg(target_os = "linux")]
fn rebirth_recovers_a_child_fork_with_its_subagent_posture_and_isolation() {
    if std::env::var_os("RIMZ_TEST_REBIRTH_FORK_SCOPE").is_none() {
        let output = std::process::Command::new(std::env::current_exe().unwrap())
            .args([
                "--exact",
                concat!(
                    "harness::rebirth::tests::",
                    "rebirth_recovers_a_child_fork_with_its_subagent_posture_and_isolation"
                ),
                "--nocapture",
            ])
            .env("PATH", "/no-rimz-test-binaries")
            .env("RIMZ_TEST_REBIRTH_FORK_SCOPE", "1")
            .output()
            .unwrap();
        assert!(
            output.status.success(),
            "{}",
            String::from_utf8_lossy(&output.stderr)
        );
        return;
    }
    let root = tempfile::tempdir().unwrap();
    let fixture = Fixture::new(&[("fork", &root.path().join("work"), true)]);
    fixture.conversation("fork");
    let mut observation =
        AgentLifecycleObservation::new(Some("fork".into()), LifecycleSignal::Registered);
    observation.launch = crate::agents::LaunchParams {
        profile: Some("worker".into()),
        profile_scope: Some(ProfileScope::Subagents),
        launch_depth: Some(1),
        ..Default::default()
    };
    Store::open(fixture.paths.clone(), fixture.runtime.clone())
        .unwrap()
        .append_event(&crate::EventEnvelope::agent_lifecycle(
            fixture.paths.workspace_id.clone(),
            "rimz-test",
            "claude",
            "SessionStart",
            &observation,
        ))
        .unwrap();
    let mut machine = MachineConfig::default();
    machine.agents.isolation = Isolation::Scoped;
    machine.subagents.profiles = serde_json::from_value(serde_json::json!({
        "worker": {"agent": "claude", "model": "opus", "isolation": "host"}
    }))
    .unwrap();
    let plan = fixture.inspect_with(&machine, false);
    assert_eq!(
        plan.preview().pane_count(),
        1,
        "the subagent profile's host isolation needs no scoped view"
    );
    let resumed = materialize(plan, RebirthDisposition::RecoverKeep, "rimz-test");
    let argv = &resumed.tabs[0].layout.columns[0].panes[0].argv;
    let payload = argv
        .windows(2)
        .find_map(|pair| (pair[0] == "--request-file").then_some(pair[1].as_str()))
        .unwrap();
    let payload = std::fs::read_to_string(payload).unwrap();
    let request = crate::harness::launch::decode_exec_request(&argv[3], None, &payload).unwrap();
    assert_eq!(request.isolation_default, Some(Isolation::Host));
    assert_eq!(request.identity.params.model.as_deref(), Some("opus"));
    assert_eq!(
        request.identity.params.profile_scope,
        Some(ProfileScope::Subagents)
    );
}

#[test]
fn rebirth_skips_an_invalid_shell_and_keeps_it_pending() {
    let root = tempfile::tempdir().unwrap();
    let fixture = Fixture::new(&[("lost", &root.path().join("work"), true)]);
    fixture.conversation("lost");
    let mut machine = MachineConfig::default();
    machine.agents.shell = Some(root.path().join("missing/bash"));
    let plan = fixture.inspect_with(&machine, false);
    assert_eq!(
        plan.preview().pane_count(),
        0,
        "an invalid shell must not open recovery panes"
    );
    assert_eq!(
        plan.preview().unresumable[0]
            .reason
            .as_ref()
            .unwrap()
            .label(),
        "configuration unavailable"
    );
    park_roster(&fixture.paths).unwrap();
    plan.settle(RebirthDisposition::RecoverKeep, "rimz-test")
        .confirm(|_, _| Ok::<_, &str>(()));
    assert!(pending(&fixture).contains(&key("lost")));
}

#[test]
fn rebirth_uses_the_pending_birth_shell_instead_of_the_previous_life() {
    let root = tempfile::tempdir().unwrap();
    let fixture = Fixture::new(&[("lost", &root.path().join("work"), true)]);
    fixture.conversation("lost");
    let workspace = crate::WorkspaceResolver::resolve(&fixture.project, None).unwrap();
    let mut record = crate::workspace::record::WorkspaceRecord::from_resolved(&workspace);
    record.agent_shell = Some(crate::workspace::record::AgentShell {
        name: "bash".into(),
        path: root.path().join("gone/bash"),
    });
    crate::workspace::record::write(&fixture.paths, &record).unwrap();
    let mut machine = MachineConfig::default();
    machine.agents.shell = Some("bash".into());
    let birth_shell = crate::harness::launch::AgentShellResolution {
        name: "bash".into(),
        path: Ok("/bin/sh".into()),
        saved: false,
        missing_saved_path: None,
    };
    let plan = inspect_at(
        fixture.paths.clone(),
        fixture.runtime.clone(),
        Some("boot-a".into()),
        None,
        &fixture.project,
        &machine,
        None,
        Some(&birth_shell),
        &fixture.ambient,
        false,
        OWNER_EXIT_BOUND,
    )
    .unwrap();
    assert_eq!(
        plan.preview().pane_count(),
        1,
        "the coming birth has a working shell"
    );
    assert!(plan.preview().unresumable().is_empty());
}

#[test]
fn rebirth_skips_an_unsupported_budget_and_keeps_it_pending() {
    let fixture = Fixture::new(&[]);
    crate::agents::find_definition("qwen")
        .unwrap()
        .install_hooks(&fixture.ambient, Default::default())
        .unwrap();
    crate::agents::ProviderLogin::default_for(AgentKind::new_unchecked("qwen"))
        .health(&fixture.ambient)
        .unwrap();
    let transcript = fixture.project.join("lost.jsonl");
    std::fs::write(&transcript, "{}\n").unwrap();
    let mut observation =
        AgentLifecycleObservation::new(Some("lost".into()), LifecycleSignal::Registered);
    observation.worktree_path = Some(fixture.project.display().to_string());
    observation.transcript_path = Some(transcript.display().to_string());
    Store::open(fixture.paths.clone(), fixture.runtime.clone())
        .unwrap()
        .append_event(&crate::EventEnvelope::agent_lifecycle(
            fixture.paths.workspace_id.clone(),
            "rimz-test",
            "qwen",
            "SessionStart",
            &observation,
        ))
        .unwrap();
    let key = (AgentKind::new_unchecked("qwen"), "lost".into());
    live_roster::publish(&fixture.paths.live_roster, BTreeSet::from([key.clone()])).unwrap();
    let machine = MachineConfig {
        accounts: toml::from_str("[budget]\nqwen = '10/day'\n").unwrap(),
        ..Default::default()
    };
    let plan = fixture.inspect_with(&machine, false);
    assert_eq!(
        plan.preview().pane_count(),
        0,
        "an unsupported budget must not open recovery panes"
    );
    assert_eq!(
        plan.preview().unresumable[0]
            .reason
            .as_ref()
            .unwrap()
            .label(),
        "configuration unavailable"
    );
    park_roster(&fixture.paths).unwrap();
    plan.settle(RebirthDisposition::RecoverKeep, "rimz-test")
        .confirm(|_, _| Ok::<_, &str>(()));
    assert!(pending(&fixture).contains(&key));
}

#[test]
fn rebirth_skips_an_unhealthy_account_and_keeps_it_pending() {
    let root = tempfile::tempdir().unwrap();
    let fixture = Fixture::new(&[
        ("lost", &root.path().join("work"), true),
        ("sibling", &root.path().join("sibling"), true),
    ]);
    fixture.conversation("lost");
    fixture.conversation("sibling");
    let mut stamp =
        AgentLifecycleObservation::new(Some("lost".into()), LifecycleSignal::Registered);
    stamp.launch.login = Some("work".parse().unwrap());
    Store::open(fixture.paths.clone(), fixture.runtime.clone())
        .unwrap()
        .append_event(&crate::EventEnvelope::agent_lifecycle(
            fixture.paths.workspace_id.clone(),
            "rimz-test",
            "claude",
            "SessionStart",
            &stamp,
        ))
        .unwrap();
    let machine = MachineConfig {
        accounts: toml::from_str(&format!(
            "[claude.work]\nhome = '{}'\n[use]\nclaude = 'work'\n",
            root.path().join("missing").display()
        ))
        .unwrap(),
        ..Default::default()
    };
    let plan = fixture.inspect_with(&machine, false);
    assert_eq!(
        plan.preview().pane_count(),
        1,
        "only the sibling on a healthy recorded account recovers"
    );
    assert_eq!(
        plan.preview().unresumable.len(),
        1,
        "{:?}",
        plan.preview().unresumable
    );
    assert_eq!(
        plan.preview().unresumable[0].reason,
        Some(ResumeSkipReason::AccountUnavailable)
    );
    park_roster(&fixture.paths).unwrap();
    plan.settle(RebirthDisposition::RecoverKeep, "rimz-test")
        .confirm(|_, _| Ok::<_, &str>(()));
    assert!(pending(&fixture).contains(&key("lost")));
    assert!(!pending(&fixture).contains(&key("sibling")));
}

#[test]
fn rebirth_two_logins_of_one_kind_recovers_healthy_and_skips_broken_or_bad_budget_despite_broken_room()
 {
    let root = tempfile::tempdir().unwrap();
    let work_home = root.path().join("claude-work");
    let bad_budget_home = root.path().join("claude-bad-budget");
    for home in [&work_home, &bad_budget_home] {
        std::fs::create_dir_all(home).unwrap();
        let mut env = BTreeMap::from([("HOME".into(), root.path().display().to_string())]);
        env.insert("CLAUDE_CONFIG_DIR".into(), home.display().to_string());
        crate::agents::find_definition("claude")
            .unwrap()
            .install_hooks(&env, Default::default())
            .unwrap();
    }

    let fixture = Fixture::new(&[
        ("healthy", &root.path().join("wt-healthy"), true),
        ("broken", &root.path().join("wt-broken"), true),
        ("bad-budget", &root.path().join("wt-budget"), true),
        ("undeclared", &root.path().join("wt-undeclared"), true),
    ]);
    let store = Store::open(fixture.paths.clone(), fixture.runtime.clone()).unwrap();
    for (id, login) in [
        ("healthy", "work"),
        ("broken", "missing-home"),
        ("bad-budget", "bad-budget"),
        ("undeclared", "removed"),
    ] {
        fixture.conversation(id);
        let mut stamp =
            AgentLifecycleObservation::new(Some(id.into()), LifecycleSignal::Registered);
        stamp.launch.login = Some(login.parse().unwrap());
        store
            .append_event(&crate::EventEnvelope::agent_lifecycle(
                fixture.paths.workspace_id.clone(),
                "rimz-test",
                "claude",
                "SessionStart",
                &stamp,
            ))
            .unwrap();
    }
    let machine = MachineConfig {
        accounts: toml::from_str(&format!(
            "[claude.work]\nhome = '{}'\nhistory = 'standalone'\n\
             [claude.missing-home]\nhome = '{}'\nhistory = 'standalone'\n\
             [claude.bad-budget]\nhome = '{}'\nhistory = 'shared'\nbudget = '5/day'\n\
             [use]\nclaude = 'missing-room'\n",
            work_home.display(),
            root.path().join("no-such-dir").display(),
            bad_budget_home.display(),
        ))
        .unwrap(),
        ..Default::default()
    };
    let plan = fixture.inspect_with(&machine, false);
    assert_eq!(
        plan.preview().pane_count(),
        1,
        "only the healthy recorded login recovers; broken room selection does not block it: {:?}",
        plan.planned.warnings
    );
    let reasons: BTreeMap<_, _> = plan
        .preview()
        .unresumable
        .iter()
        .map(|row| (row.label.clone(), row.reason.clone()))
        .collect();
    assert_eq!(
        reasons.get("@broken"),
        Some(&Some(ResumeSkipReason::AccountUnavailable)),
        "{reasons:?}"
    );
    assert_eq!(
        reasons.get("@bad-budget"),
        Some(&Some(ResumeSkipReason::ConfigurationUnavailable)),
        "{reasons:?}"
    );
    assert_eq!(
        reasons.get("claude:wt-undeclared"),
        Some(&Some(ResumeSkipReason::AccountUnavailable)),
        "{reasons:?}"
    );
    let warnings = plan.planned.warnings.join("\n");
    assert!(
        warnings.contains("removed")
            && warnings.contains("rimz accounts add claude removed")
            && !warnings.contains("--account")
            && !warnings.contains("accounts use"),
        "{warnings}"
    );
    park_roster(&fixture.paths).unwrap();
    let seeded = plan.settle(RebirthDisposition::RecoverKeep, "rimz-test");
    assert_eq!(seeded.tabs().len(), 1);
    let argv = &seeded.tabs()[0].layout.columns[0].panes[0].argv;
    let payload = argv
        .windows(2)
        .find_map(|pair| (pair[0] == "--request-file").then_some(pair[1].as_str()))
        .unwrap();
    let request = crate::harness::launch::decode_exec_request(
        &argv[3],
        None,
        &std::fs::read_to_string(payload).unwrap(),
    )
    .unwrap();
    assert_eq!(
        request
            .identity
            .params
            .login
            .as_ref()
            .map(|login| login.as_str()),
        Some("work")
    );
    seeded.confirm(|_, _| Ok::<_, &str>(()));
    let still_pending = pending(&fixture);
    assert!(!still_pending.contains(&key("healthy")));
    assert!(still_pending.contains(&key("broken")));
    assert!(still_pending.contains(&key("bad-budget")));
    assert!(still_pending.contains(&key("undeclared")));
}

#[test]
fn rebirth_team_fresh_refill_uses_start_birth_pin_while_resumed_seat_keeps_its_stamp() {
    let root = tempfile::tempdir().unwrap();
    let work_home = root.path().join("claude-work");
    let personal_home = root.path().join("claude-personal");
    for home in [&work_home, &personal_home] {
        std::fs::create_dir_all(home).unwrap();
        let mut env = BTreeMap::from([("HOME".into(), root.path().display().to_string())]);
        env.insert("CLAUDE_CONFIG_DIR".into(), home.display().to_string());
        crate::agents::find_definition("claude")
            .unwrap()
            .install_hooks(&env, Default::default())
            .unwrap();
    }
    let wt = root.path().join("team-wt");
    let fixture = Fixture::new(&[("planner-sess", &wt, true), ("reviewer-sess", &wt, true)]);
    // Only planner has a conversation on disk; reviewer has a missing transcript so it refills
    // fresh.
    fixture.conversation("planner-sess");
    fixture.stamp_team("planner-sess", &wt, "duo", "planner", "claude-plan");
    fixture.stamp_team("reviewer-sess", &wt, "duo", "reviewer", "claude-review");
    let store = Store::open(fixture.paths.clone(), fixture.runtime.clone()).unwrap();
    for (id, missing_transcript) in [("planner-sess", false), ("reviewer-sess", true)] {
        let mut stamp =
            AgentLifecycleObservation::new(Some(id.into()), LifecycleSignal::Registered);
        stamp.launch.login = Some("personal".parse().unwrap());
        if missing_transcript {
            stamp.transcript_path =
                Some(fixture.project.join("missing.jsonl").display().to_string());
        }
        store
            .append_event(&crate::EventEnvelope::agent_lifecycle(
                fixture.paths.workspace_id.clone(),
                "rimz-test",
                "claude",
                "SessionStart",
                &stamp,
            ))
            .unwrap();
    }

    let mut machine = team_machine();
    let base_profile = machine.agents.profiles.0["claude-plan"].clone();
    machine
        .agents
        .profiles
        .0
        .insert("claude-review".to_owned(), base_profile);
    machine.agents.teams.0.insert(
        "duo".to_owned(),
        Team {
            keep_warm: None,
            roles: vec![
                RoleBinding {
                    role: "planner".to_owned(),
                    profile: "claude-plan".to_owned(),
                    ..machine.agents.teams.0["forge"].roles[0].clone()
                },
                RoleBinding {
                    role: "reviewer".to_owned(),
                    profile: "claude-review".to_owned(),
                    ..machine.agents.teams.0["forge"].roles[0].clone()
                },
            ],
            leader: Some("planner".to_owned()),
            layout: Some("planner,reviewer".to_owned()),
            ..machine.agents.teams.0["forge"].clone()
        },
    );
    machine.accounts = toml::from_str(&format!(
        "[claude.work]\nhome = '{}'\nhistory = 'standalone'\n\
         [claude.personal]\nhome = '{}'\nhistory = 'standalone'\n",
        work_home.display(),
        personal_home.display(),
    ))
    .unwrap();

    // `rimz start --account claude=work` passes a birth pin into rebirth.
    let birth_pin = crate::agents::RoomAccounts::from(crate::ids::RoomLogins::from([(
        AgentKind::new_unchecked("claude"),
        "work".parse().unwrap(),
    )]));
    let plan = inspect_at(
        fixture.paths.clone(),
        fixture.runtime.clone(),
        Some("boot-a".to_owned()),
        None,
        &fixture.project,
        &machine,
        Some(&birth_pin),
        None,
        &fixture.ambient,
        false,
        OWNER_EXIT_BOUND,
    )
    .expect("inspect");
    assert_eq!(
        plan.preview().pane_count(),
        2,
        "resumed seat and fresh refill both plan: {:?}",
        plan.planned.warnings
    );

    // Switch the workspace record pin between preflight and allocation: the fresh
    // refill must keep the preflighted birth pin (`work`), never reading the switch.
    let mut record = crate::workspace::record::read(&fixture.paths.workspace_record).unwrap();
    record.pins.insert(
        AgentKind::new_unchecked("claude"),
        crate::ids::LoginName::default(),
    );
    crate::workspace::record::write(&fixture.paths, &record).unwrap();

    park_roster(&fixture.paths).unwrap();
    let seeded = plan.settle(RebirthDisposition::RecoverKeep, "rimz-test");
    assert_eq!(seeded.tabs().len(), 1);
    let panes: Vec<_> = seeded.tabs()[0]
        .layout
        .columns
        .iter()
        .flat_map(|col| &col.panes)
        .collect();
    assert_eq!(panes.len(), 2);
    let decode = |argv: &[String]| {
        let payload = argv
            .windows(2)
            .find_map(|pair| (pair[0] == "--request-file").then_some(pair[1].as_str()))
            .unwrap();
        crate::harness::launch::decode_exec_request(
            &argv[3],
            None,
            &std::fs::read_to_string(payload).unwrap(),
        )
        .unwrap()
    };
    let resumed_req = decode(&panes[0].argv);
    let fresh_req = decode(&panes[1].argv);
    assert!(
        matches!(&resumed_req.action, crate::harness::launch::ExecAction::Resume { session_id, .. } if session_id == "planner-sess"),
        "{:?}",
        resumed_req.action
    );
    assert_eq!(
        resumed_req
            .identity
            .params
            .login
            .as_ref()
            .map(|login| login.as_str()),
        Some("personal"),
        "resumed seat keeps its recorded standalone stamp"
    );
    assert!(
        matches!(
            &fresh_req.action,
            crate::harness::launch::ExecAction::Launch { .. }
        ),
        "{:?}",
        fresh_req.action
    );
    assert_eq!(
        fresh_req
            .identity
            .params
            .login
            .as_ref()
            .map(|login| login.as_str()),
        Some("work"),
        "fresh refill takes the birth pin and keeps it across a room switch before allocation"
    );
}

#[test]
fn rebirth_routes_recordless_session_on_its_own_account_availability() {
    use crate::agents::account::{RateLimitCacheEntry, RateLimitsCache};

    let root = tempfile::tempdir().unwrap();
    let personal_home = root.path().join("claude-personal");
    let work_home = root.path().join("claude-work");
    let fixture = Fixture::new(&[("lost", root.path(), true)]);
    fixture.conversation("lost");
    for home in [&personal_home, &work_home] {
        std::fs::create_dir_all(home).unwrap();
        let mut env = fixture.ambient.clone();
        env.insert("CLAUDE_CONFIG_DIR".to_owned(), home.display().to_string());
        crate::agents::find_definition("claude")
            .unwrap()
            .managed_integration()
            .unwrap()
            .install(&env, Default::default())
            .unwrap();
    }
    let store = Store::open(fixture.paths.clone(), fixture.runtime.clone()).unwrap();
    let mut stamp =
        AgentLifecycleObservation::new(Some("lost".into()), LifecycleSignal::Registered);
    stamp.launch.profile = Some("routed".into());
    stamp.launch.login = Some("personal".parse().unwrap());
    store
        .append_event(&crate::EventEnvelope::agent_lifecycle(
            fixture.paths.workspace_id.clone(),
            "rimz-test",
            "claude",
            "SessionStart",
            &stamp,
        ))
        .unwrap();
    // Room selects `work` (healthy); `personal` is spent on `opus`.
    let mut record = crate::workspace::record::read(&fixture.paths.workspace_record).unwrap();
    record
        .pins
        .insert(AgentKind::new_unchecked("claude"), "work".parse().unwrap());
    crate::workspace::record::write(&fixture.paths, &record).unwrap();

    let now = Timestamp::now();
    let reset = now + jiff::SignedDuration::from_hours(1);
    let personal_key = crate::ids::LoginKey::new(
        AgentKind::new_unchecked("claude"),
        "personal".parse().unwrap(),
    );
    crate::disk::atomic::write_temp_then_rename_cache(
        &RateLimitsCache::shared_path(&fixture.runtime),
        &RateLimitsCache {
            entries: [(
                personal_key.into(),
                RateLimitCacheEntry {
                    limits: crate::agents::AgentRateLimits {
                        windows: vec![crate::agents::RateLimitWindow {
                            scope: Some(crate::agents::RateLimitWindowScope {
                                id: "model:opus".to_owned(),
                                label: "opu".to_owned(),
                            }),
                            used_percentage: Some(100),
                            duration_mins: Some(300),
                            resets_at: Some(reset),
                            ..Default::default()
                        }],
                    },
                    ..Default::default()
                },
            )]
            .into(),
            ..Default::default()
        },
    )
    .unwrap();

    let defs_root = root.path().join("defs");
    std::fs::create_dir_all(defs_root.join("agents")).unwrap();
    std::fs::write(
        defs_root.join("agents/claude.md"),
        "---\ndescription: Base.\n---\nBase.",
    )
    .unwrap();
    std::fs::write(
        defs_root.join("agents/routed.md"),
        "---\ndescription: Routed.\nharness: claude\ntier: senior\ntools: [Read]\n---\nRoute.",
    )
    .unwrap();
    let tiers: crate::config::tiers::TierConfig =
        toml::from_str("junior = []\nsenior = ['opus', 'sonnet']\n").unwrap();
    let loaded = crate::config::definitions::load(
        &defs_root,
        crate::config::definitions::SkillCheck::Skip,
        &crate::config::CommandsConfig::default(),
        &defs_root.join("config.toml"),
        &tiers,
        None,
    );
    assert!(loaded.errors.is_empty(), "{:?}", loaded.errors);
    let mut machine = MachineConfig {
        tiers,
        accounts: toml::from_str(&format!(
            "[claude.work]\nhome = '{}'\n\
             [claude.personal]\nhome = '{}'\n",
            work_home.display(),
            personal_home.display(),
        ))
        .unwrap(),
        ..Default::default()
    };
    machine.agents.profiles = loaded.agent_profiles;

    let plan = fixture.inspect_with(&machine, false);
    assert_eq!(
        plan.preview().pane_count(),
        1,
        "{:?}",
        plan.planned.warnings
    );
    park_roster(&fixture.paths).unwrap();
    let seeded = plan.settle(RebirthDisposition::RecoverKeep, "rimz-test");
    let argv = &seeded.tabs()[0].layout.columns[0].panes[0].argv;
    let payload = argv
        .windows(2)
        .find_map(|pair| (pair[0] == "--request-file").then_some(pair[1].as_str()))
        .unwrap();
    let req = crate::harness::launch::decode_exec_request(
        &argv[3],
        None,
        &std::fs::read_to_string(payload).unwrap(),
    )
    .unwrap();
    assert_eq!(
        req.identity.params.model.as_deref(),
        Some("sonnet"),
        "rebirth must route a record-less session on its stamped account's availability"
    );
}

#[test]
fn rebirth_skips_untrusted_hooks_with_a_user_resume_fix() {
    for (team, kind, role, profile, seat_account, room_account, fix) in [
        (
            false,
            "codex",
            None,
            None,
            None,
            None,
            "rimz agents resume @lost",
        ),
        (
            false,
            "codex",
            None,
            None,
            Some("work"),
            None,
            "rimz agents resume @lost",
        ),
        (
            true,
            "codex",
            Some("coder"),
            Some("codex-code"),
            None,
            None,
            "rimz agents codex",
        ),
        (
            true,
            "codex",
            Some("coder"),
            Some("missing.worker"),
            None,
            None,
            "rimz agents codex",
        ),
        (
            true,
            "codex",
            Some("coder"),
            None,
            None,
            None,
            "rimz agents codex",
        ),
        (
            true,
            "codex",
            Some("coder"),
            Some("codex-code"),
            Some("work"),
            None,
            "rimz agents codex --account work",
        ),
        (
            true,
            "codex",
            Some("coder"),
            Some("codex-code"),
            None,
            Some("work"),
            "rimz agents codex --account default",
        ),
        // Recorded Claude planner with untrusted Codex default hooks refills `coder` fresh.
        (
            true,
            "claude",
            Some("planner"),
            Some("claude-plan"),
            None,
            None,
            "rimz agents codex",
        ),
    ] {
        let fixture = Fixture::new(&[]);
        let mut machine = if team {
            team_machine()
        } else {
            MachineConfig::default()
        };
        let work_home = PathBuf::from(&fixture.ambient["HOME"]).join("codex-work");
        if seat_account.is_some() || room_account.is_some() {
            std::fs::create_dir_all(&work_home).unwrap();
            let mut work_ambient = fixture.ambient.clone();
            work_ambient.insert("CODEX_HOME".into(), work_home.display().to_string());
            crate::agents::find_definition("codex")
                .unwrap()
                .install_hooks(&work_ambient, Default::default())
                .unwrap();
            machine.accounts =
                toml::from_str(&format!("[codex.work]\nhome = '{}'\n", work_home.display()))
                    .unwrap();
        }
        if let Some(pin) = room_account {
            let mut record =
                crate::workspace::record::read(&fixture.paths.workspace_record).unwrap();
            record
                .pins
                .insert(AgentKind::new_unchecked("codex"), pin.parse().unwrap());
            crate::workspace::record::write(&fixture.paths, &record).unwrap();
        }
        if seat_account.is_none() {
            let config = PathBuf::from(&fixture.ambient["HOME"]).join(".codex/config.toml");
            let mut table: toml::Table = std::fs::read_to_string(&config).unwrap().parse().unwrap();
            table
                .get_mut("hooks")
                .unwrap()
                .as_table_mut()
                .unwrap()
                .remove("state");
            std::fs::write(&config, toml::to_string(&table).unwrap()).unwrap();
        }
        let transcript = fixture.project.join("lost.jsonl");
        std::fs::write(&transcript, "{}\n").unwrap();
        let mut observation =
            AgentLifecycleObservation::new(Some("lost".into()), LifecycleSignal::Registered);
        observation.agent_name = Some("lost".into());
        observation.launch.login = seat_account.map(|name| name.parse().unwrap());
        if team {
            observation.launch.team = Some("forge".into());
            observation.launch.role = role.map(str::to_owned);
            observation.launch.profile = profile.map(str::to_owned);
        }
        observation.worktree_path = Some(fixture.project.display().to_string());
        observation.transcript_path = Some(transcript.display().to_string());
        Store::open(fixture.paths.clone(), fixture.runtime.clone())
            .unwrap()
            .append_event(&crate::EventEnvelope::agent_lifecycle(
                fixture.paths.workspace_id.clone(),
                "rimz-test",
                kind,
                "SessionStart",
                &observation,
            ))
            .unwrap();
        let key = (AgentKind::new_unchecked(kind), "lost".into());
        live_roster::publish(&fixture.paths.live_roster, BTreeSet::from([key.clone()])).unwrap();
        let plan = fixture.inspect_with(&machine, false);
        assert_eq!(plan.preview().pane_count(), 0);
        assert_eq!(
            plan.preview().unresumable[0].reason,
            Some(ResumeSkipReason::AccountUnavailable)
        );
        let text = plan.planned.warnings.join("\n");
        let label = format!(
            "team={team} kind={kind} role={role:?} profile={profile:?} seat={seat_account:?} room={room_account:?}"
        );
        for expected in [
            "only you can trust them",
            &format!("run `{fix}` from your own shell"),
            "choose \"Trust all and continue\"",
        ] {
            assert!(text.contains(expected), "{label}: {text}");
        }
        if team {
            assert!(!text.contains("forge.coder --continue"), "{label}: {text}");
            assert!(!text.contains("rimz agents codex-code"), "{label}: {text}");
        }
        for excluded in [
            fixture.ambient["HOME"].as_str(),
            "SessionStart",
            "CODEX_HOME",
        ] {
            assert!(!text.contains(excluded), "{label}: {text}");
        }
        park_roster(&fixture.paths).unwrap();
        plan.settle(RebirthDisposition::RecoverKeep, "rimz-test")
            .confirm(|_, _| Ok::<_, &str>(()));
        assert!(pending(&fixture).contains(&key));
    }
}

#[test]
fn rebirth_skips_an_unavailable_sandbox_and_keeps_it_pending() {
    if std::env::var_os("RIMZ_TEST_REBIRTH_NO_BWRAP").is_none() {
        let output = std::process::Command::new(std::env::current_exe().unwrap())
            .args(["--exact", "harness::rebirth::tests::rebirth_skips_an_unavailable_sandbox_and_keeps_it_pending", "--nocapture"])
            .env("PATH", "/no-rimz-test-binaries")
            .env("RIMZ_TEST_REBIRTH_NO_BWRAP", "1").output().unwrap();
        assert!(
            output.status.success(),
            "{}",
            String::from_utf8_lossy(&output.stderr)
        );
        return;
    }
    let root = tempfile::tempdir().unwrap();
    let fixture = Fixture::new(&[("lost", &root.path().join("work"), true)]);
    fixture.conversation("lost");
    let mut machine = MachineConfig::default();
    machine.agents.isolation = Isolation::Scoped;
    let plan = fixture.inspect_with(&machine, false);
    assert_eq!(
        plan.preview().pane_count(),
        0,
        "an unavailable scoped view must not be resumed"
    );
    assert_eq!(
        plan.preview().unresumable[0]
            .reason
            .as_ref()
            .unwrap()
            .label(),
        "scoped view unavailable"
    );
    park_roster(&fixture.paths).unwrap();
    plan.settle(RebirthDisposition::RecoverKeep, "rimz-test")
        .confirm(|_, _| Ok::<_, &str>(()));
    assert!(pending(&fixture).contains(&key("lost")));
}

#[test]
#[cfg(target_os = "linux")]
fn rebirth_probes_only_scoped_candidates_once() {
    if let Ok(level) = std::env::var("RIMZ_TEST_REBIRTH_PROBE_LEVEL") {
        let fixture = Fixture::new(&[("lost", Path::new("/"), false)]);
        fixture.conversation("lost");
        let transcript = fixture.project.join("codex.jsonl");
        std::fs::write(&transcript, "{}\n").unwrap();
        let mut observation =
            AgentLifecycleObservation::new(Some("codex".into()), LifecycleSignal::Registered);
        observation.worktree_path = Some(fixture.project.display().to_string());
        observation.transcript_path = Some(transcript.display().to_string());
        Store::open(fixture.paths.clone(), fixture.runtime.clone())
            .unwrap()
            .append_event(&crate::EventEnvelope::agent_lifecycle(
                fixture.paths.workspace_id.clone(),
                "rimz-test",
                "codex",
                "SessionStart",
                &observation,
            ))
            .unwrap();
        live_roster::publish(
            &fixture.paths.live_roster,
            BTreeSet::from([
                key("lost"),
                (AgentKind::new_unchecked("codex"), "codex".into()),
            ]),
        )
        .unwrap();
        let mut machine = MachineConfig::default();
        machine.agents.isolation = level.parse().unwrap();
        let plan = fixture.inspect_with(&machine, false);
        let expected = if machine.agents.isolation.is_scoped() {
            2
        } else {
            0
        };
        assert_eq!(plan.preview().unresumable.len(), expected);
        assert_eq!(plan.preview().pane_count(), 2 - expected);
        assert!(
            plan.preview()
                .unresumable
                .iter()
                .all(|agent| agent.reason == Some(ResumeSkipReason::SandboxUnavailable))
        );
        return;
    }
    use std::os::unix::fs::PermissionsExt;
    let root = tempfile::tempdir().unwrap();
    for level in ["scoped", "sandbox"] {
        let path = root.path().join("bwrap");
        if level == "scoped" {
            std::fs::write(
                &path,
                "#!/bin/sh\nprintf 'probe\\n' >> \"$RIMZ_TEST_REBIRTH_PROBE_LOG\"\nexit 1\n",
            )
            .unwrap();
            std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o755)).unwrap();
        } else {
            std::fs::remove_file(&path).unwrap();
        }
        let log = root.path().join(level);
        std::fs::write(&log, "").unwrap();
        let output = std::process::Command::new(std::env::current_exe().unwrap())
            .args([
                "--exact",
                "harness::rebirth::tests::rebirth_probes_only_scoped_candidates_once",
                "--nocapture",
            ])
            .env("PATH", root.path())
            .env("RIMZ_TEST_REBIRTH_PROBE_LEVEL", level)
            .env("RIMZ_TEST_REBIRTH_PROBE_LOG", &log)
            .output()
            .unwrap();
        assert!(output.status.success(), "{output:?}");
        assert_eq!(
            std::fs::read_to_string(log).unwrap(),
            if level == "scoped" { "probe\n" } else { "" },
            "{level}"
        );
    }
}

#[test]
fn fresh_replacements_end_only_after_their_tab_is_confirmed() {
    for (disposition, confirmed) in [
        (RebirthDisposition::RecoverKeep, true),
        (RebirthDisposition::RecoverKeep, false),
        (RebirthDisposition::RecoverDrop, true),
        (RebirthDisposition::RecoverDrop, false),
        (RebirthDisposition::Defer, false),
    ] {
        let dir = tempfile::tempdir().unwrap();
        let worktree = dir.path().join("forge");
        let fixture = Fixture::new(&[("planner", &worktree, true), ("coder", &worktree, true)]);
        fixture.stamp_team("planner", &worktree, "forge", "planner", "claude-plan");
        fixture.stamp_team("coder", &worktree, "forge", "coder", "codex-code");
        let transcript = fixture.project.join("planner.jsonl");
        std::fs::write(&transcript, "{}\n").unwrap();
        let store = Store::open(fixture.paths.clone(), fixture.runtime.clone()).unwrap();
        for (id, path) in [
            ("planner", transcript),
            ("coder", fixture.project.join("missing.jsonl")),
        ] {
            let mut observation =
                AgentLifecycleObservation::new(Some(id.into()), LifecycleSignal::Registered);
            observation.transcript_path = Some(path.display().to_string());
            store
                .append_event(&crate::EventEnvelope::agent_lifecycle(
                    fixture.paths.workspace_id.clone(),
                    "rimz-test",
                    "claude",
                    "SessionStart",
                    &observation,
                ))
                .unwrap();
        }
        let plan = fixture.inspect_with(&team_machine(), false);
        assert_eq!(plan.preview().candidate_count(), 2);
        park_roster(&fixture.paths).unwrap();
        let seeded = plan.settle(disposition, "rimz-test");
        assert!(
            pending(&fixture).contains(&key("coder")),
            "not yet confirmed"
        );
        assert!(ended_events(&fixture).is_empty(), "not yet confirmed");
        let resume = seeded.confirm(|_, _| {
            if confirmed {
                Ok(())
            } else {
                Err("tab did not open")
            }
        });
        if !confirmed {
            assert!(pending(&fixture).contains(&key("coder")));
            assert!(ended_events(&fixture).is_empty());
            assert!(resume.tabs.is_empty());
            continue;
        }
        assert!(
            !pending(&fixture).contains(&key("coder")),
            "confirmed replacement must settle its old session"
        );
        assert_eq!(
            ended_events(&fixture),
            [("rimz.seat-refilled".into(), "coder".into())]
        );
        let sink = crate::diag::DiagSink::for_workspace(
            fixture.paths.workspace_id.clone(),
            "rimz-test",
            None,
        );
        let records = std::fs::read_to_string(sink.log_path().unwrap()).unwrap();
        let refills = records
            .lines()
            .map(|line| serde_json::from_str::<serde_json::Value>(line).unwrap())
            .filter(|row| row["event"]["kind"] == "recovery_seat_refilled")
            .collect::<Vec<_>>();
        assert_eq!(refills.len(), 1);
        assert_eq!(refills[0]["event"]["agent_id"], "coder");
        assert_eq!(refills[0]["severity"], "info");
    }
}

#[test]
fn live_replacements_settle_only_the_seats_they_fill() {
    for with_planner in [false, true] {
        let dir = tempfile::tempdir().unwrap();
        let worktree = dir.path().join("forge");
        let mut agents = vec![("coder", worktree.as_path(), true)];
        if with_planner {
            agents.push(("planner", worktree.as_path(), true));
        }
        let fixture = Fixture::new(&agents);
        fixture.stamp_team("coder", &worktree, "forge", "coder", "codex-code");
        if with_planner {
            fixture.stamp_team("planner", &worktree, "forge", "planner", "claude-plan");
        }
        park_roster(&fixture.paths).unwrap();
        fixture.stamp_team("live-coder", &worktree, "forge", "coder", "codex-code");
        fixture.own("live-coder", std::process::id());
        assert!(matches!(
            owner_liveness(&fixture, "live-coder"),
            AgentLiveness::Live { .. }
        ));
        let plan = inspect_live_at(
            fixture.paths.clone(),
            fixture.runtime.clone(),
            &fixture.project,
            &team_machine(),
            &fixture.ambient,
            false,
        );
        assert_eq!(plan.preview().candidate_count(), usize::from(with_planner));
        assert_eq!(plan.preview().refilled_count(), 1);
        assert!(
            plan.planned
                .entries
                .iter()
                .all(|entry| matches!(entry, RecoveryEntry::Flat(_)))
        );
        let resume = materialize(plan, RebirthDisposition::Defer, "rimz-test");
        assert!(resume.tabs.is_empty());
        assert_eq!(
            pending(&fixture),
            if with_planner {
                BTreeSet::from([key("planner")])
            } else {
                BTreeSet::new()
            }
        );
        assert_eq!(
            ended_events(&fixture),
            [("rimz.seat-refilled".into(), "coder".into())]
        );
    }
}

#[test]
fn rebirth_reports_a_failed_team_only_when_recovering() {
    for disposition in [
        RebirthDisposition::RecoverKeep,
        RebirthDisposition::RecoverDrop,
        RebirthDisposition::Defer,
        RebirthDisposition::Decline,
    ] {
        let dir = tempfile::tempdir().unwrap();
        let worktree = dir.path().join("forge");
        let fixture = Fixture::new(&[("planner", &worktree, true)]);
        fixture.stamp_team("planner", &worktree, "forge", "planner", "claude-plan");
        fixture.conversation("planner");
        let mut machine = team_machine();
        machine.agents.teams.0.get_mut("forge").unwrap().roles[0].profile = "missing".into();
        let cause = crate::harness::spec::resolve_team(
            "forge",
            &machine.agents.teams,
            &machine.agents.profiles,
            &machine.agents.commands,
        )
        .unwrap_err()
        .to_string();
        let plan = fixture.inspect_with(&machine, false);
        assert_eq!(plan.preview().pane_count(), 1);
        assert_eq!(plan.planned.warnings.len(), 1);
        let warning = plan.planned.warnings[0].clone();
        for expected in ["forge", "#forge", &cause, "individual sessions"] {
            assert!(warning.contains(expected), "{warning}");
        }
        assert!(
            !warning.contains(fixture.ambient["HOME"].as_str()),
            "{warning}"
        );
        let resume = materialize(plan, disposition, "rimz-test");
        if disposition.recovers() {
            assert_eq!(resume.warnings, [warning]);
            assert_eq!(resume.tabs.len(), 1);
        } else {
            assert!(resume.warnings.is_empty());
            assert!(resume.tabs.is_empty());
        }
    }
}

#[test]
fn rebirth_reports_failed_team_definitions_even_with_config_fallback() {
    let mut actual = Vec::new();
    let mut expected = Vec::new();
    for config_fallback in [false, true] {
        let dir = tempfile::tempdir().unwrap();
        let worktree = dir.path().join("forge");
        let fixture = Fixture::new(&[("planner", &worktree, true)]);
        fixture.stamp_team("planner", &worktree, "forge", "planner", "claude-plan");
        fixture.conversation("planner");
        let mut machine = team_machine();
        machine.agents.teams.0.remove("forge");
        for (path, message) in [
            (
                "/definitions/teams/forge.md",
                "team 'forge' role 'coder' selects unknown agent 'missing'; \
                 team roles can select definitions from agents only",
            ),
            (
                "/definitions/teams/forge/TEAM.md",
                "duplicate team definition; keep one file",
            ),
        ] {
            machine
                .notices
                .failed_definitions
                .entry("forge".into())
                .or_default()
                .insert(path.into());
            machine
                .notices
                .definition_errors
                .push(crate::config::definitions::DefinitionErr {
                    path: path.into(),
                    message: message.into(),
                    cause: crate::config::definitions::DefinitionCause::Invalid,
                });
        }
        let _broken_effective = config_fallback.then(|| break_effective_load(&fixture.project));
        let cause = machine.definition_failure_for("forge").unwrap();
        let plan = fixture.inspect_with(&machine, false);
        assert_eq!(plan.preview().pane_count(), 1);
        let warning = format!(
            "cannot restore team `forge` in #forge: members resume as individual sessions \
             without the team's layout and prompt layers\n{cause}"
        );
        let mut expected_warnings = Vec::new();
        if config_fallback {
            let error = crate::config::effective::load(&machine, &fixture.project)
                .err()
                .unwrap();
            expected_warnings.push(format!(
                "effective agent config unavailable: {error}; \
                 recovery ran with machine profiles and no team definitions"
            ));
        }
        expected_warnings.push(warning);
        let warnings = plan.planned.warnings.clone();
        let resume = materialize(plan, RebirthDisposition::RecoverKeep, "rimz-test");
        actual.push((warnings, resume.warnings, resume.tabs.len()));
        expected.push((expected_warnings.clone(), expected_warnings, 1));
    }
    assert_eq!(actual, expected);
    assert!(actual.iter().all(|(warnings, _, _)| {
        warnings
            .iter()
            .all(|warning| !warning.contains("no definition"))
    }));
}

#[test]
fn rebirth_warns_when_a_team_tab_cannot_materialize() {
    for notes_link_blocked in [true, false] {
        let dir = tempfile::tempdir().unwrap();
        let worktree = dir.path().join("forge");
        let fixture = Fixture::new(&[("planner", &worktree, true)]);
        fixture.stamp_team("planner", &worktree, "forge", "planner", "claude-plan");
        fixture.conversation("planner");
        let mut machine = team_machine();
        let prompt = dir.path().join("planner.md");
        let causes = if notes_link_blocked {
            std::fs::create_dir_all(worktree.join(".rimz/team")).unwrap();
            machine.agents.teams.0.get_mut("forge").unwrap().roles[0].owns = vec!["Plan".into()];
            [
                "cannot link team notes",
                "move the existing file or directory aside",
            ]
        } else {
            std::fs::write(&prompt, "plan\n").unwrap();
            let profile = machine.agents.profiles.0.get_mut("claude-plan").unwrap();
            profile.system_prompt_file = Some(prompt.clone().into());
            [
                "building team restore layout: ",
                "not found; create it or fix the launch config",
            ]
        };
        let plan = fixture.inspect_with(&machine, false);
        assert_eq!(plan.preview().pane_count(), 2);
        assert!(plan.planned.warnings.is_empty());
        if !notes_link_blocked {
            std::fs::remove_file(&prompt).unwrap();
        }
        let resume = materialize(plan, RebirthDisposition::RecoverKeep, "rimz-test");
        assert!(resume.tabs.is_empty());
        assert_eq!(resume.warnings.len(), 1);
        let warning = &resume.warnings[0];
        for expected in ["forge", "#forge"].into_iter().chain(causes) {
            assert!(warning.contains(expected), "{warning}");
        }
        assert!(pending(&fixture).contains(&key("planner")));
    }
}

/// A fresh seat resolves as a launch with no flags does: a coder seat on a `tier:` definition
/// written on Codex, whose tier lists only a Claude model, starts on Claude.
#[test]
fn a_fresh_team_seat_on_a_tiered_definition_starts_on_the_kind_its_tier_picks() {
    let dir = tempfile::tempdir().unwrap();
    let worktree = dir.path().join("forge");
    let fixture = Fixture::new(&[("planner", &worktree, true)]);
    fixture.stamp_team("planner", &worktree, "forge", "planner", "claude-plan");
    let root = dir.path().join("home");
    std::fs::create_dir_all(root.join("agents")).unwrap();
    for (name, fields) in [
        ("claude", ""),
        ("codex", ""),
        ("tiered", "harness: codex\ntier: principal\ntools: [Read]\n"),
    ] {
        std::fs::write(
            root.join(format!("agents/{name}.md")),
            format!("---\ndescription: Test\n{fields}---\nBody."),
        )
        .unwrap();
    }
    let loaded = crate::config::definitions::load(
        &root,
        crate::config::definitions::SkillCheck::Skip,
        &crate::config::CommandsConfig::default(),
        &root.join("config.toml"),
        &crate::config::tiers::TierConfig::default(),
        None,
    );
    assert!(loaded.errors.is_empty(), "{:?}", loaded.errors);
    let mut machine = team_machine();
    machine.agents.profiles.0.extend(loaded.agent_profiles.0);
    machine.agents.teams.0.get_mut("forge").unwrap().roles[1].profile = "tiered".to_owned();
    let plan = fixture.inspect_with(&machine, false);
    let outcome = materialize(plan, RebirthDisposition::RecoverKeep, "rimz-test");
    assert!(outcome.tabs.iter().any(|tab| tab.label == "#forge"));
    let store = Store::open(fixture.paths.clone(), fixture.runtime.clone()).expect("store");
    let projection = store
        .runtime_projection(crate::RuntimeScope::Audit)
        .expect("projection");
    let coder = projection
        .agents
        .iter()
        .find(|agent| agent.role.as_deref() == Some("coder"))
        .expect("fresh coder identity");
    assert_eq!(
        (
            coder.kind.as_str(),
            coder.tier.as_ref().map(|stamp| stamp.model.as_str())
        ),
        ("claude", Some("fable"))
    );
}

#[test]
fn invalid_effective_config_keeps_flat_recovery_without_fresh_team_seats() {
    let dir = tempfile::tempdir().unwrap();
    let worktree = dir.path().join("forge");
    let fixture = Fixture::new(&[("planner", &worktree, true)]);
    fixture.stamp_team("planner", &worktree, "forge", "planner", "claude-plan");
    fixture.conversation("planner");
    let _broken_effective = break_effective_load(&fixture.project);
    let machine = team_machine();
    let (tables, _, _) = effective_teams_and_profiles(&machine, &fixture.project);
    assert!(
        tables.teams.0.is_empty(),
        "an unrouted fresh seat must not be planned"
    );
    assert_eq!(tables.profiles.0.len(), machine.agents.profiles.0.len());
    let cause = crate::config::effective::load(&machine, &fixture.project)
        .err()
        .unwrap()
        .to_string();
    let plan = fixture.inspect_with(&machine, false);
    assert_eq!(plan.preview().pane_count(), 1);
    let warnings = plan.planned.warnings.join("\n");
    assert_eq!(warnings.matches(&cause).count(), 1, "{warnings}");
    for expected in ["machine profiles", "no team definitions", "forge", "#forge"] {
        assert!(warnings.contains(expected), "{warnings}");
    }
}

struct BrokenEffectiveLoadGuard {
    trust_dir: PathBuf,
}

impl Drop for BrokenEffectiveLoadGuard {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.trust_dir);
    }
}

fn break_effective_load(project: &Path) -> BrokenEffectiveLoadGuard {
    std::fs::create_dir_all(project.join(".rimz")).unwrap();
    std::fs::write(
        project.join(".rimz/config.toml"),
        "[lsp.servers.broken]\ncommand = [\"rust-analyzer\"]\n",
    )
    .unwrap();
    let report = crate::trust::grant(project).unwrap();
    let record_path = std::fs::read_dir(&report.record_dir)
        .unwrap()
        .map(|entry| entry.unwrap().path())
        .find(|path| path.extension().and_then(|ext| ext.to_str()) == Some("toml"))
        .expect("granted LSP trust record");
    std::fs::remove_file(&record_path).unwrap();
    std::fs::create_dir(&record_path).unwrap();
    BrokenEffectiveLoadGuard {
        trust_dir: report
            .record_dir
            .parent()
            .expect("workspace trust dir")
            .to_path_buf(),
    }
}

struct Fixture {
    _dir: tempfile::TempDir,
    paths: StatePaths,
    runtime: RuntimePaths,
    project: PathBuf,
    ambient: BTreeMap<String, String>,
}

fn materialize(
    plan: RebirthPlan,
    disposition: RebirthDisposition,
    session_name: &str,
) -> ResumePlan {
    if plan.boundary {
        park_roster(&plan.paths).expect("park before birth");
    }
    plan.settle(disposition, session_name)
        .confirm(|_, _| Ok::<(), &str>(()))
}

fn auto_resume_assists(fixture: &Fixture) -> Vec<(usize, Vec<String>)> {
    crate::harness::assist_log::recent(&crate::disk::paths::logs_dir(), None)
        .into_iter()
        .filter_map(|record| match record.assist {
            crate::harness::assist_log::Assist::AutoResume {
                workspace_id,
                recovered,
                labels,
                ..
            } if workspace_id == fixture.paths.workspace_id => Some((recovered, labels)),
            _ => None,
        })
        .collect()
}

fn recovered_count(fixture: &Fixture) -> Option<usize> {
    let marker: LastDeathMarker =
        serde_json::from_slice(&std::fs::read(&fixture.paths.last_death_marker).expect("marker"))
            .expect("marker");
    marker.recovered
}

impl Fixture {
    fn conversation(&self, id: &str) {
        let path = self.project.join(format!("{id}.jsonl"));
        std::fs::write(&path, "{}\n").unwrap();
        let mut observation =
            AgentLifecycleObservation::new(Some(id.into()), LifecycleSignal::Registered);
        observation.transcript_path = Some(path.display().to_string());
        Store::open(self.paths.clone(), self.runtime.clone())
            .unwrap()
            .append_event(&crate::EventEnvelope::agent_lifecycle(
                self.paths.workspace_id.clone(),
                "rimz-test",
                "claude",
                "SessionStart",
                &observation,
            ))
            .unwrap();
    }

    fn new(agents: &[(&str, &Path, bool)]) -> Self {
        Self::with_children(agents, &[])
    }

    fn with_children(agents: &[(&str, &Path, bool)], children: &[&str]) -> Self {
        let dir = tempfile::tempdir().expect("tempdir");
        let ambient = BTreeMap::from([("HOME".into(), dir.path().display().to_string())]);
        for kind in ["claude", "codex"] {
            crate::agents::find_definition(kind)
                .unwrap()
                .install_hooks(&ambient, Default::default())
                .unwrap();
        }
        let config_path = dir.path().join(".codex/config.toml");
        crate::agents::trust_hook_config_for_test(&config_path, &["Interrupt"]).unwrap();
        for kind in ["claude", "codex"] {
            crate::agents::ProviderLogin::default_for(AgentKind::new_unchecked(kind))
                .health(&ambient)
                .unwrap();
        }
        let project = dir.path().join("project");
        std::fs::create_dir_all(&project).expect("project");
        let workspace = WorkspaceId::from_project_root(&project);
        let paths = StatePaths::under(workspace.clone(), &dir.path().join("state")).expect("paths");
        let runtime =
            RuntimePaths::under(workspace.clone(), &dir.path().join("runtime")).expect("runtime");
        let store = Store::open(paths.clone(), runtime.clone()).expect("store");
        let resolved = crate::workspace::WorkspaceResolver::resolve(&project, None).unwrap();
        store.record_workspace(&resolved).unwrap();
        write_boot_marker(&paths.boot_marker, "boot-a");
        let mut roster = BTreeSet::new();
        for (id, worktree, create_worktree) in agents {
            if *create_worktree {
                std::fs::create_dir_all(worktree).expect("worktree");
            }
            let mut observation = AgentLifecycleObservation::new(
                Some(AgentSessionId::from(*id)),
                LifecycleSignal::Registered,
            );
            observation.agent_name = Some((*id).to_owned());
            if children.contains(id) {
                observation.parent_agent_id = Some("root".into());
                observation.launch.parent_agent_id = Some("root".into());
                observation.launch.parent_agent_kind = Some(AgentKind::new_unchecked("claude"));
                observation.launch.launch_depth = Some(1);
            }
            observation.worktree_path = Some(worktree.display().to_string());
            observation.worktree_branch = Some("feature".to_owned());
            observation.pane_id = Some(PaneId::from_parts(MuxName::Tmux, format!("%{id}")));
            store
                .append_event(&crate::EventEnvelope::agent_lifecycle(
                    workspace.clone(),
                    "rimz-test",
                    "claude",
                    "SessionStart",
                    &observation,
                ))
                .expect("agent event");
            roster.insert((
                AgentKind::new_unchecked("claude"),
                AgentSessionId::from(*id),
            ));
        }
        live_roster::publish(&paths.live_roster, roster).expect("roster");
        Self {
            _dir: dir,
            paths,
            runtime,
            project,
            ambient,
        }
    }

    fn inspect(&self, disabled: bool) -> RebirthPlan {
        self.inspect_with(&MachineConfig::default(), disabled)
    }

    fn inspect_with(&self, machine: &MachineConfig, disabled: bool) -> RebirthPlan {
        self.inspect_within(machine, disabled, OWNER_EXIT_BOUND)
    }

    fn inspect_within(
        &self,
        machine: &MachineConfig,
        disabled: bool,
        owner_exit_bound: Duration,
    ) -> RebirthPlan {
        inspect_at(
            self.paths.clone(),
            self.runtime.clone(),
            Some("boot-a".to_owned()),
            None,
            &self.project,
            machine,
            None,
            None,
            &self.ambient,
            disabled,
            owner_exit_bound,
        )
        .expect("inspect")
    }

    fn own(&self, id: &str, pid: u32) {
        let mut observation = AgentLifecycleObservation::new(
            Some(AgentSessionId::from(id)),
            LifecycleSignal::Registered,
        );
        observation.agent_pid = Some(pid);
        Store::open(self.paths.clone(), self.runtime.clone())
            .expect("store")
            .append_event(&crate::EventEnvelope::agent_lifecycle(
                self.paths.workspace_id.clone(),
                "rimz-test",
                "claude",
                "SessionStart",
                &observation,
            ))
            .expect("owner event");
    }

    fn stamp_team(&self, id: &str, worktree: &Path, team: &str, role: &str, profile: &str) {
        let store = Store::open(self.paths.clone(), self.runtime.clone()).expect("store");
        let mut observation = AgentLifecycleObservation::new(
            Some(AgentSessionId::from(id)),
            LifecycleSignal::Registered,
        );
        observation.agent_name = Some(id.to_owned());
        observation.launch.team = Some(team.to_owned());
        observation.launch.role = Some(role.to_owned());
        observation.launch.profile = Some(profile.to_owned());
        observation.worktree_path = Some(worktree.display().to_string());
        observation.worktree_branch = Some("feature".to_owned());
        observation.pane_id = Some(PaneId::from_parts(MuxName::Tmux, format!("%{id}")));
        store
            .append_event(&crate::EventEnvelope::agent_lifecycle(
                self.paths.workspace_id.clone(),
                "rimz-test",
                "claude",
                "SessionStart",
                &observation,
            ))
            .expect("team agent event");
    }

    fn touch_agent(&self, id: &str, worktree: &Path) {
        let store = Store::open(self.paths.clone(), self.runtime.clone()).expect("store");
        let mut observation = AgentLifecycleObservation::new(
            Some(AgentSessionId::from(id)),
            LifecycleSignal::Registered,
        );
        observation.agent_name = Some(id.to_owned());
        observation.worktree_path = Some(worktree.display().to_string());
        observation.worktree_branch = Some("feature".to_owned());
        observation.pane_id = Some(PaneId::from_parts(MuxName::Tmux, format!("%{id}")));
        store
            .append_event(&crate::EventEnvelope::agent_lifecycle(
                self.paths.workspace_id.clone(),
                "rimz-test",
                "claude",
                "SessionStart",
                &observation,
            ))
            .expect("touch agent event");
    }
}

fn key(id: &str) -> (AgentKind, AgentSessionId) {
    (AgentKind::new_unchecked("claude"), AgentSessionId::from(id))
}

fn owner_liveness(fixture: &Fixture, id: &str) -> AgentLiveness {
    let projection = Store::open_existing(fixture.paths.clone(), fixture.runtime.clone())
        .expect("store")
        .runtime_projection(crate::RuntimeScope::Audit)
        .expect("projection");
    agent_liveness(
        find_agent(&projection.agents, "claude", &AgentSessionId::from(id)).expect("agent"),
    )
}

fn pending(fixture: &Fixture) -> BTreeSet<(AgentKind, AgentSessionId)> {
    pending_recovery::read(&fixture.paths.pending_recovery)
}

fn event_log(fixture: &Fixture) -> String {
    String::from_utf8_lossy(&std::fs::read(&fixture.paths.events_log).unwrap()).into_owned()
}

fn ended_events(fixture: &Fixture) -> Vec<(String, AgentSessionId)> {
    Store::open(fixture.paths.clone(), fixture.runtime.clone())
        .expect("store")
        .read_events()
        .expect("events")
        .into_iter()
        .filter_map(|event| {
            let crate::store::event::EventKind::AgentLifecycle(payload) = event.kind() else {
                return None;
            };
            matches!(payload.observation.signal, LifecycleSignal::Ended).then(|| {
                (
                    payload.event_name.clone().expect("ended event name"),
                    payload
                        .observation
                        .agent_id
                        .clone()
                        .expect("ended agent id"),
                )
            })
        })
        .collect()
}

#[test]
fn inspection_is_read_only_and_scopes_to_live_roster() {
    let dir = tempfile::tempdir().expect("worktrees");
    let live = dir.path().join("live");
    let fixture = Fixture::new(&[("live", &live, true)]);
    let mut roster = live_roster::read(&fixture.paths.live_roster)
        .expect("read roster")
        .agents;
    roster.insert((
        AgentKind::new_unchecked("claude"),
        AgentSessionId::from("not-in-audit"),
    ));
    live_roster::publish(&fixture.paths.live_roster, roster).expect("publish expanded roster");
    pending_recovery::park(&fixture.paths, &[key("parked-earlier")].into()).expect("park");
    let pending_before = std::fs::read(&fixture.paths.pending_recovery).expect("pending");
    let boot_before = std::fs::read(&fixture.paths.boot_marker).expect("boot marker");
    let roster_before = std::fs::read(&fixture.paths.live_roster).expect("roster");
    let events_before = std::fs::read(&fixture.paths.events_log).expect("events");

    let plan = fixture.inspect(false);

    assert_eq!(plan.preview().death().unwrap().lost_agents.len(), 1);
    assert_eq!(
        plan.preview().death().unwrap().lost_agents[0]
            .agent_id
            .as_str(),
        "live"
    );
    assert_eq!(
        std::fs::read(&fixture.paths.boot_marker).unwrap(),
        boot_before
    );
    assert_eq!(
        std::fs::read(&fixture.paths.live_roster).unwrap(),
        roster_before
    );
    assert_eq!(
        std::fs::read(&fixture.paths.pending_recovery).unwrap(),
        pending_before
    );
    assert_eq!(
        std::fs::read(&fixture.paths.events_log).unwrap(),
        events_before
    );
    assert!(!fixture.paths.last_death_marker.exists());
    assert!(!fixture.paths.crashes_dir.exists());
}

/// A swap's old session lost at the death is never offered: its agent lives
/// on in the holder, here still owned by a live process, and reviving the old
/// session would give the agent a second one.
#[test]
fn rebirth_never_offers_a_replaced_session() {
    let dir = tempfile::tempdir().expect("worktrees");
    let worktree = dir.path().join("live");
    let fixture = Fixture::new(&[("old", &worktree, true)]);
    let store = Store::open(fixture.paths.clone(), fixture.runtime.clone()).unwrap();
    let scope = crate::store::writer::AgentLaunchScope {
        session_name: "rimz-test".into(),
        cwd: worktree.clone(),
        branch: None,
        description: None,
    };
    let old = store
        .runtime_projection(crate::store::runtime::RuntimeScope::Audit)
        .unwrap()
        .agents
        .into_iter()
        .find(|agent| agent.agent_id == "old")
        .unwrap();
    let request = crate::store::writer::AgentLaunchRequest {
        login: crate::store::writer::LaunchLogin::RoomDefault,
        kind: AgentKind::new_unchecked("claude"),
        agent_id: AgentSessionId::from("launch_b"),
        name: crate::store::writer::AgentLaunchName::Mint,
        launch: Default::default(),
        run_id: None,
        prompt: None,
    };
    let swap = store.begin_agent_swap(&old, &request, scope).unwrap();
    let pane = PaneId::from_parts(MuxName::Tmux, "%new");
    store
        .bind_agent_launch(
            swap.single_identity().unwrap(),
            "rimz-test",
            &worktree,
            &pane,
            None,
        )
        .unwrap();
    let mut observation = AgentLifecycleObservation::new(
        Some(AgentSessionId::from("new")),
        LifecycleSignal::Registered,
    );
    observation.agent_name = Some("old".to_owned());
    observation.launch_id = Some(AgentSessionId::from("old"));
    observation.launch.epoch = Some(1);
    observation.worktree_path = Some(worktree.display().to_string());
    observation.pane_id = Some(pane);
    store
        .append_event(&crate::EventEnvelope::agent_lifecycle(
            fixture.paths.workspace_id.clone(),
            "rimz-test",
            "claude",
            "SessionStart",
            &observation,
        ))
        .unwrap();
    let mut roster = live_roster::read(&fixture.paths.live_roster)
        .unwrap()
        .agents;
    roster.insert((AgentKind::new_unchecked("claude"), "new".into()));
    live_roster::publish(&fixture.paths.live_roster, roster).unwrap();

    let plan = fixture.inspect(false);

    let preview = plan.preview();
    assert_eq!(preview.death().unwrap().lost_agents.len(), 2);
    assert_eq!(preview.candidate_count(), 0, "{:?}", preview.labels());
}

#[test]
fn recover_orders_death_ended_stamp_and_rebirth_then_consumes_roster() {
    let dir = tempfile::tempdir().expect("worktrees");
    let live = dir.path().join("live");
    let missing = dir.path().join("missing");
    let fixture = Fixture::new(&[("live", &live, true), ("missing", &missing, false)]);
    let plan = fixture.inspect(false);
    let planned_labels = plan.preview().labels().to_vec();

    let outcome = materialize(plan, RebirthDisposition::RecoverDrop, "rimz-test");

    assert_eq!(
        outcome
            .tabs
            .iter()
            .map(ResumeTab::pane_count)
            .sum::<usize>(),
        1
    );
    assert!(!fixture.paths.live_roster.exists());
    assert!(
        pending(&fixture).is_empty(),
        "resumed and worktree-gone agents are settled"
    );
    let events =
        String::from_utf8_lossy(&std::fs::read(&fixture.paths.events_log).unwrap()).into_owned();
    let death = events.find("session.death").expect("death");
    let ended = events.find("rimz.worktree-gone").expect("ended stamp");
    let rebirth = events.find("session.rebirth").expect("rebirth");
    assert!(death < ended && ended < rebirth, "{events}");
    let marker: LastDeathMarker =
        serde_json::from_slice(&std::fs::read(&fixture.paths.last_death_marker).unwrap())
            .expect("marker");
    assert_eq!(marker.recovered, Some(1));
    let assist = crate::harness::assist_log::recent(&crate::disk::paths::logs_dir(), None)
        .into_iter()
        .find(|record| {
            matches!(
                &record.assist,
                crate::harness::assist_log::Assist::AutoResume { workspace_id, .. }
                    if workspace_id == &fixture.paths.workspace_id
            )
        })
        .expect("auto-resume assist");
    assert!(matches!(
        assist.assist,
        crate::harness::assist_log::Assist::AutoResume {
            session_name,
            cause: Some(SessionDeathCause::Crash),
            recovered: 1,
            labels,
            ..
        } if session_name == "rimz-test" && labels == planned_labels
    ));
}

#[test]
fn decline_archives_crash_and_records_zero_recovered_without_tabs() {
    let dir = tempfile::tempdir().expect("worktrees");
    let live = dir.path().join("live");
    let fixture = Fixture::new(&[("live", &live, true)]);
    let plan = fixture.inspect(false);

    let outcome = materialize(plan, RebirthDisposition::Decline, "rimz-test");

    assert!(outcome.tabs.is_empty());
    assert!(!fixture.paths.live_roster.exists());
    assert!(pending(&fixture).is_empty());
    let marker: LastDeathMarker =
        serde_json::from_slice(&std::fs::read(&fixture.paths.last_death_marker).unwrap())
            .expect("marker");
    assert_eq!(marker.recovered, Some(0));
    assert_eq!(
        std::fs::read_dir(&fixture.paths.crashes_dir)
            .expect("crashes")
            .count(),
        1
    );
    let archive = std::fs::read_dir(&fixture.paths.crashes_dir)
        .expect("crashes")
        .next()
        .expect("archive")
        .expect("archive entry")
        .path();
    let roster: Vec<AgentState> = serde_json::from_slice(
        &std::fs::read(archive.join("roster.json")).expect("roster archive"),
    )
    .expect("archived roster json");
    assert_eq!(roster.len(), 1);
    assert_eq!(roster[0].agent_id.as_str(), "live");
    let events =
        String::from_utf8_lossy(&std::fs::read(&fixture.paths.events_log).unwrap()).into_owned();
    assert!(events.find("session.death").unwrap() < events.find("session.rebirth").unwrap());
    assert!(!events.contains("rimz.worktree-gone"));
    assert_eq!(
        ended_events(&fixture),
        vec![("rimz.recovery-declined".to_owned(), "live".into())]
    );
    let projection = Store::open(fixture.paths.clone(), fixture.runtime.clone())
        .expect("store")
        .runtime_projection(crate::RuntimeScope::Audit)
        .expect("projection");
    assert!(
        projection
            .agents
            .iter()
            .find(|agent| agent.agent_id == "live")
            .is_some_and(|agent| agent.ended_at.is_some())
    );

    live_roster::publish(
        &fixture.paths.live_roster,
        [(
            AgentKind::new_unchecked("claude"),
            AgentSessionId::from("live"),
        )]
        .into_iter()
        .collect(),
    )
    .expect("replant stale roster");
    assert_eq!(fixture.inspect(false).preview().pane_count(), 0);
}

#[test]
fn missing_worktree_stays_pending_without_a_drop_decision() {
    for disposition in [RebirthDisposition::Defer, RebirthDisposition::RecoverKeep] {
        let dir = tempfile::tempdir().unwrap();
        let missing = dir.path().join("missing");
        let fixture = Fixture::new(&[("missing", &missing, false)]);
        materialize(fixture.inspect(false), disposition, "rimz-test");
        assert_eq!(ended_events(&fixture), [], "{disposition:?}");
        assert_eq!(pending(&fixture), [key("missing")].into());
    }
}

#[test]
fn recover_ends_the_unresumed_rest_only_when_the_user_drops_it() {
    for disposition in [
        RebirthDisposition::RecoverKeep,
        RebirthDisposition::RecoverDrop,
    ] {
        let dir = tempfile::tempdir().expect("worktrees");
        let newest = dir.path().join("newest");
        let older = dir.path().join("older");
        let missing = dir.path().join("missing");
        let fixture = Fixture::new(&[
            ("newest", &newest, true),
            ("older", &older, true),
            ("missing", &missing, false),
        ]);
        let mut machine = MachineConfig::default();
        machine.resume.max = 1;
        let plan = fixture.inspect_with(&machine, false);
        let resumed = plan.planned.resumed_keys();
        assert_eq!(resumed.len(), 1);
        let over_cap = ["newest", "older"]
            .map(key)
            .into_iter()
            .find(|key| !resumed.contains(key))
            .expect("over-cap agent");
        let preview = plan.preview();
        assert_eq!(preview.candidate_count(), 3);
        assert_eq!(
            preview
                .unresumable()
                .iter()
                .map(|agent| agent
                    .reason
                    .as_ref()
                    .map(|reason| reason.label().into_owned()))
                .collect::<Vec<_>>(),
            [
                Some("worktree gone".to_owned()),
                Some("over the resume cap".to_owned())
            ],
            "both skipped agents need a drop decision"
        );

        let outcome = materialize(plan, disposition, "rimz-test");

        assert_eq!(outcome.resumed, resumed);
        let dropped = disposition == RebirthDisposition::RecoverDrop;
        let ended = ended_events(&fixture);
        assert_eq!(
            ended
                .iter()
                .filter(|(event, _)| event == "rimz.not-resumed")
                .map(|(_, agent_id)| agent_id.clone())
                .collect::<Vec<_>>(),
            if dropped {
                vec![over_cap.1.clone()]
            } else {
                Vec::new()
            },
            "{disposition:?}"
        );
        assert_eq!(
            ended
                .iter()
                .filter(|(_, agent_id)| agent_id.as_str() == "missing")
                .map(|(event, _)| event.as_str())
                .collect::<Vec<_>>(),
            if dropped {
                vec!["rimz.worktree-gone"]
            } else {
                Vec::new()
            },
            "{disposition:?}"
        );
        assert_eq!(
            pending(&fixture),
            if dropped {
                BTreeSet::new()
            } else {
                [over_cap, key("missing")].into()
            },
            "{disposition:?}"
        );
    }
}

#[test]
fn rebirth_fails_peer_turns_even_when_the_peer_is_recovered() {
    use crate::store::run::{PeerRun, RunRecord, RunStatus};
    for choice in [
        RebirthDisposition::RecoverKeep,
        RebirthDisposition::Decline,
        RebirthDisposition::Defer,
    ] {
        let dir = tempfile::tempdir().unwrap();
        let fixture = Fixture::new(&[("peer", dir.path(), true)]);
        let mut plan = fixture.inspect(false);
        let peer = plan
            .crash_roster
            .iter_mut()
            .find(|agent| agent.agent_id.as_str() == "peer")
            .unwrap();
        peer.launch_id = Some("peer-launch".into());
        peer.launched_by = Some(crate::agents::LaunchedBy {
            kind: peer.kind.clone(),
            agent_id: "launcher".into(),
        });
        let mut record = RunRecord::new(
            fixture.paths.workspace_id.clone(),
            peer.kind.clone(),
            crate::agents::PermissionMode::Auto,
            "task".into(),
            dir.path().into(),
        );
        record.peer = Some(PeerRun {
            launch_id: "peer-launch".into(),
            opened_by: Vec::new(),
        });
        crate::harness::run::create(&fixture.paths, &record).unwrap();
        materialize(plan, choice, "rimz-test");
        assert_eq!(
            crate::harness::run::load(&fixture.paths, &record.run_id)
                .unwrap()
                .status,
            RunStatus::Failed,
            "{choice:?}"
        );
    }
}

#[test]
fn rebirth_cancels_the_step_runs_of_dead_providers_it_did_not_resume() {
    use crate::agents::PermissionMode;
    use crate::store::run::{RunRecord, RunStatus};

    let fixture = Fixture::new(&[("served", &std::env::temp_dir(), false)]);
    let store = Store::open(fixture.paths.clone(), fixture.runtime.clone()).unwrap();
    let (kind, served) = key("served");
    store
        .attach_agent_pane(
            &kind,
            &served,
            None,
            &crate::ids::LoginName::default(),
            "rimz-test",
            &PaneId::from_parts(MuxName::Tmux, "%served"),
            crate::pane::RuntimeOwner::new(
                crate::pane::RuntimeOwnerKind::Agent,
                "served",
                std::process::id(),
                crate::proc::process_start_token(std::process::id()),
            ),
            None,
            None,
            None,
        )
        .expect("attach");
    let mut kept = BTreeSet::new();
    let mut expected = Vec::new();
    let cases = [
        "dead",
        "resumed",
        "pending",
        "live",
        "unstarted",
        "served",
        "unpinned",
    ];
    for case in cases {
        let mut record = RunRecord::new(
            fixture.paths.workspace_id.clone(),
            AgentKind::new_unchecked("claude"),
            PermissionMode::Auto,
            "task".into(),
            fixture.project.clone(),
        );
        record.agent_id = Some(AgentSessionId::from(case));
        if case != "unpinned" {
            record.workflow_step = Some(crate::store::workflow_run::Pin {
                run: crate::ids::WorkflowRunId::new(),
                step: 1,
                attempt: 0,
            });
        }
        if !["unstarted", "served"].contains(&case) {
            record.provider_pid = Some(std::process::id());
            record.provider_process_start = if case == "live" {
                crate::proc::process_start_token(std::process::id())
            } else {
                Some("an-earlier-process".to_owned())
            };
        }
        if ["resumed", "pending"].contains(&case) {
            kept.insert((record.kind.clone(), AgentSessionId::from(case)));
        }
        crate::harness::run::create(&fixture.paths, &record).unwrap();
        expected.push((case, record.run_id.clone()));
    }
    // A run that never recorded a pid is reaped only at a boundary, and only when no live agent
    // serves its launch.
    for boundary in [false, true] {
        cancel_unresumed_step_runs(&store, &fixture.paths, &kept, boundary);
        let canceled = |case| {
            if case == "dead" || case == "unstarted" && boundary {
                RunStatus::Canceled
            } else {
                RunStatus::Pending
            }
        };
        let statuses: Vec<_> = expected
            .iter()
            .map(|(case, run_id)| {
                let status = crate::harness::run::load(&fixture.paths, run_id)
                    .unwrap()
                    .status;
                (*case, status)
            })
            .collect();
        assert_eq!(
            statuses,
            cases.map(|case| (case, canceled(case))),
            "boundary {boundary}"
        );
    }
}

#[cfg(target_os = "linux")]
#[test]
fn foreign_namespace_step_run_is_never_canceled_as_dead() {
    use crate::agents::PermissionMode;
    use crate::store::run::{RunRecord, RunStatus};

    let dir = tempfile::tempdir().unwrap();
    let worktree = dir.path().join("foreign-step");
    let fixture = Fixture::new(&[("foreign", &worktree, true)]);
    let store = Store::open(fixture.paths.clone(), fixture.runtime.clone()).unwrap();
    let current_ns = crate::proc::pid_namespace_id().unwrap();
    let mut record = RunRecord::new(
        fixture.paths.workspace_id.clone(),
        AgentKind::new_unchecked("claude"),
        PermissionMode::Auto,
        "task".into(),
        fixture.project.clone(),
    );
    record.agent_id = Some(AgentSessionId::from("foreign"));
    record.workflow_step = Some(crate::store::workflow_run::Pin {
        run: crate::ids::WorkflowRunId::new(),
        step: 1,
        attempt: 0,
    });
    record.provider_pid = Some(999_999);
    record.provider_process_start = Some(format!("ns:{current_ns}9:42"));
    crate::harness::run::create(&fixture.paths, &record).unwrap();

    for boundary in [false, true] {
        cancel_unresumed_step_runs(&store, &fixture.paths, &BTreeSet::new(), boundary);
        let status = crate::harness::run::load(&fixture.paths, &record.run_id)
            .unwrap()
            .status;
        assert_eq!(status, RunStatus::Pending, "boundary {boundary}");
    }
}

#[test]
fn a_restored_team_leader_resumes_with_its_held_step_run() {
    use crate::store::workflow_run::{Pin, Record, Work};

    let dir = tempfile::tempdir().unwrap();
    let worktree = dir.path().join("forge");
    let fixture = Fixture::new(&[("planner", &worktree, true)]);
    fixture.stamp_team("planner", &worktree, "forge", "planner", "claude-plan");
    let workflow = crate::ids::WorkflowRunId::new();
    let mut record = crate::store::run::RunRecord::new(
        fixture.paths.workspace_id.clone(),
        AgentKind::new_unchecked("claude"),
        crate::agents::PermissionMode::Auto,
        "lead".into(),
        worktree.clone(),
    );
    record.agent_id = Some("planner".into());
    record.workflow_step = Some(Pin {
        run: workflow.clone(),
        step: 1,
        attempt: 1,
    });
    record.provider_pid = Some(std::process::id());
    record.provider_process_start = Some("an-earlier-process".to_owned());
    crate::harness::run::create(&fixture.paths, &record).unwrap();
    let home = fixture.paths.workflow_run(&workflow);
    let held = Record::sample(workflow, &worktree).with_step(
        1,
        "crew",
        Work::Launch {
            launches: vec![record.run_id.to_string()],
            handle: None,
        },
    );
    let guard = crate::disk::lock::WorkspaceLock::acquire(&fixture.paths.workspace_lock).unwrap();
    let staged = home.home.with_extension("staged");
    std::fs::create_dir_all(&staged).unwrap();
    crate::store::workflow_run::create(&staged, &home, &held, &guard).unwrap();
    drop(guard);

    let outcome = materialize(
        fixture.inspect_with(&team_machine(), false),
        RebirthDisposition::RecoverKeep,
        "rimz-test",
    );
    let tab = outcome
        .tabs
        .iter()
        .find(|tab| tab.label == "#forge")
        .expect("team tab");
    let runs: Vec<_> = tab
        .layout
        .columns
        .iter()
        .flat_map(|column| &column.panes)
        .map(|pane| {
            let payload = pane
                .argv
                .windows(2)
                .find_map(|pair| (pair[0] == "--request-file").then_some(pair[1].as_str()))
                .unwrap();
            let payload = std::fs::read_to_string(payload).unwrap();
            let request =
                crate::harness::launch::decode_exec_request(&pane.argv[3], None, &payload).unwrap();
            (
                request.identity.name,
                request.run_id,
                (request.close_pane_on_exit, request.exit_on_run_completion),
            )
        })
        .collect();
    // The leader's pane outlives its run's turns, as it did before the rebirth.
    assert_eq!(
        runs.iter()
            .filter_map(|(name, run, exit)| Some((name.as_deref()?, run.as_ref()?, *exit)))
            .collect::<Vec<_>>(),
        [("planner", &record.run_id, (false, false))],
        "{runs:?}"
    );
    assert_eq!(
        crate::harness::run::load(&fixture.paths, &record.run_id)
            .unwrap()
            .status,
        crate::store::run::RunStatus::Pending
    );
}

#[test]
fn a_deferred_rebirth_keeps_the_step_run_of_a_candidate_still_pending() {
    use crate::agents::PermissionMode;
    use crate::store::run::{RunRecord, RunStatus};

    let dir = tempfile::tempdir().expect("worktrees");
    let worktree = dir.path().join("lane");
    let fixture = Fixture::new(&[("root", &worktree, true)]);
    let mut runs = Vec::new();
    for agent in ["root", "gone"] {
        let mut record = RunRecord::new(
            fixture.paths.workspace_id.clone(),
            AgentKind::new_unchecked("claude"),
            PermissionMode::Auto,
            "task".into(),
            worktree.clone(),
        );
        record.agent_id = Some(agent.into());
        record.workflow_step = Some(crate::store::workflow_run::Pin {
            run: crate::ids::WorkflowRunId::new(),
            step: 1,
            attempt: 0,
        });
        record.provider_pid = Some(std::process::id());
        record.provider_process_start = Some("an-earlier-process".to_owned());
        crate::harness::run::create(&fixture.paths, &record).unwrap();
        runs.push(record.run_id);
    }
    materialize(
        fixture.inspect(false),
        RebirthDisposition::Defer,
        "rimz-test",
    );
    assert_eq!(pending(&fixture), BTreeSet::from([key("root")]));
    let status = |run_id| {
        crate::harness::run::load(&fixture.paths, run_id)
            .unwrap()
            .status
    };
    assert_eq!(
        [status(&runs[0]), status(&runs[1])],
        [RunStatus::Pending, RunStatus::Canceled]
    );
}

#[test]
fn rebirth_cancels_unresumed_child_runs_and_wakes_waiters() {
    use crate::agents::PermissionMode;
    use crate::harness::run;
    use crate::store::run::{RunRecord, RunStatus, WakeupFrame, run_socket_path};
    use std::os::unix::net::UnixDatagram;

    for (choice, inspected) in [
        (RebirthDisposition::Defer, false),
        (RebirthDisposition::RecoverDrop, true),
        (RebirthDisposition::Decline, true),
        (RebirthDisposition::RecoverKeep, true),
        (RebirthDisposition::Defer, true),
    ] {
        let dir = tempfile::tempdir().expect("worktrees");
        let worktree = dir.path().join("lane");
        let mut fixture = Fixture::with_children(
            &[
                ("root", &worktree, true),
                ("child", &worktree, true),
                ("finished", &worktree, true),
            ],
            &["child", "finished"],
        );
        let sockets_dir = tempfile::Builder::new()
            .prefix("r")
            .tempdir_in("/tmp")
            .unwrap();
        fixture.runtime.sock_dir = sockets_dir.path().to_path_buf();
        let mut records = Vec::new();
        for id in ["child", "finished"] {
            let mut record = RunRecord::new(
                fixture.paths.workspace_id.clone(),
                AgentKind::new_unchecked("claude"),
                PermissionMode::Auto,
                "task".to_owned(),
                worktree.clone(),
            );
            record.agent_id = Some(id.into());
            record.keep = true;
            record.status = if id == "child" {
                RunStatus::Running
            } else {
                RunStatus::Completed
            };
            run::create(&fixture.paths, &record).unwrap();
            records.push(record);
        }
        let sockets = records
            .iter()
            .map(|record| {
                let socket =
                    UnixDatagram::bind(run_socket_path(&fixture.runtime, &record.run_id)).unwrap();
                socket.set_nonblocking(true).unwrap();
                socket
            })
            .collect::<Vec<_>>();
        let plan = fixture.inspect(false);
        assert_eq!(
            plan.planned.resumed_keys(),
            BTreeSet::from([(AgentKind::new_unchecked("claude"), "root".into())])
        );
        let preview = plan.preview();
        if inspected {
            materialize(plan, choice, "rimz-test");
        } else {
            park_roster(&fixture.paths).expect("park before birth");
            record_boundary_at(
                fixture.paths.clone(),
                fixture.runtime.clone(),
                &fixture.paths.workspace_id,
                "rimz-test",
            );
        }
        let ended = ended_events(&fixture);
        if inspected {
            for id in ["child", "finished"] {
                assert!(
                    ended.contains(&("rimz.child-not-resumed".to_owned(), id.into())),
                    "{choice:?}: child end missing for {id}: {ended:?}"
                );
            }
            assert!(preview.unresumable().is_empty());
            assert_eq!(preview.candidate_count(), 1);
            assert_eq!(
                pending(&fixture),
                if choice == RebirthDisposition::Defer {
                    BTreeSet::from([key("root")])
                } else {
                    BTreeSet::new()
                },
                "{choice:?}"
            );
            if choice == RebirthDisposition::Decline {
                assert!(ended.contains(&("rimz.recovery-declined".into(), "root".into())));
            } else {
                assert_eq!(ended.len(), 2);
            }
            let sink =
                DiagSink::for_workspace(fixture.paths.workspace_id.clone(), "rimz-test", None);
            let diagnostics = std::fs::read_to_string(sink.log_path().unwrap()).unwrap();
            let children = diagnostics
                .lines()
                .map(|line| serde_json::from_str::<serde_json::Value>(line).unwrap())
                .filter(|row| row["event"]["kind"] == "recovery_child_ended")
                .collect::<Vec<_>>();
            assert_eq!(children.len(), 2);
            for id in ["child", "finished"] {
                assert!(
                    children
                        .iter()
                        .any(|row| { row["event"]["agent_id"] == id && row["severity"] == "info" })
                );
            }
        } else {
            assert!(ended.is_empty());
            assert_eq!(
                pending(&fixture),
                ["root", "child", "finished"].map(key).into()
            );
        }
        assert_eq!(
            run::load(&fixture.paths, &records[0].run_id)
                .unwrap()
                .status,
            RunStatus::Canceled,
            "{choice:?}"
        );
        assert_eq!(
            run::load(&fixture.paths, &records[1].run_id).unwrap(),
            records[1]
        );
        let mut frame = [0; 4096];
        let count = sockets[0].recv(&mut frame).expect("child waiter awakened");
        let WakeupFrame::RunCompleted {
            workspace_id,
            run_id,
            status,
        } = serde_json::from_slice(&frame[..count]).unwrap();
        assert_eq!(workspace_id, fixture.paths.workspace_id);
        assert_eq!(run_id, records[0].run_id);
        assert_eq!(status, RunStatus::Canceled);
        assert_eq!(
            sockets[1].recv(&mut frame).unwrap_err().kind(),
            std::io::ErrorKind::WouldBlock
        );
    }
}

#[test]
fn live_entry_defer_ends_children_and_cancels_their_open_runs() {
    use crate::agents::PermissionMode;
    use crate::harness::run;
    use crate::store::run::{RunRecord, RunStatus};

    for with_root in [true, false] {
        let dir = tempfile::tempdir().unwrap();
        let worktree = dir.path().join("lane");
        let mut agents = vec![("child", worktree.as_path(), true)];
        if with_root {
            agents.push(("root", worktree.as_path(), true));
        }
        let fixture = Fixture::with_children(&agents, &["child"]);
        park_roster(&fixture.paths).unwrap();
        let mut record = RunRecord::new(
            fixture.paths.workspace_id.clone(),
            AgentKind::new_unchecked("claude"),
            PermissionMode::Auto,
            "task".into(),
            worktree,
        );
        record.agent_id = Some("child".into());
        record.status = RunStatus::Running;
        run::create(&fixture.paths, &record).unwrap();
        let mut launching = RunRecord::new(
            fixture.paths.workspace_id.clone(),
            record.kind.clone(),
            PermissionMode::Auto,
            "starting workflow".into(),
            fixture.project.clone(),
        );
        launching.lifecycle = crate::store::run::RunLifecycle::Session;
        run::create(&fixture.paths, &launching).unwrap();
        let plan = inspect_live_scope(
            fixture.paths.clone(),
            fixture.runtime.clone(),
            &fixture.project,
            &MachineConfig::default(),
            &fixture.ambient,
            false,
            pending(&fixture),
        );
        assert!(!plan.boundary);
        assert!(!plan.is_empty(), "a child-only settlement must still run");
        let preview = plan.preview();
        materialize(plan, RebirthDisposition::Defer, "rimz-test");
        assert_eq!(
            ended_events(&fixture),
            [("rimz.child-not-resumed".into(), "child".into())]
        );
        assert_eq!(preview.candidate_count(), usize::from(with_root));
        assert!(preview.unresumable().is_empty());
        assert_eq!(
            pending(&fixture),
            if with_root {
                BTreeSet::from([key("root")])
            } else {
                BTreeSet::new()
            }
        );
        assert_eq!(
            run::load(&fixture.paths, &record.run_id).unwrap().status,
            RunStatus::Canceled
        );
        assert_eq!(
            run::load(&fixture.paths, &launching.run_id).unwrap(),
            launching,
            "a live entry is not rebirth: a concurrent workflow launch must survive"
        );
    }
}

#[test]
fn failed_rebirth_append_still_parks_roster() {
    let dir = tempfile::tempdir().expect("worktrees");
    let live = dir.path().join("live");
    let fixture = Fixture::new(&[("live", &live, true)]);
    let plan = fixture.inspect(false);
    std::fs::remove_file(&fixture.paths.events_log).expect("remove log");
    std::fs::create_dir(&fixture.paths.events_log).expect("block log append");

    materialize(plan, RebirthDisposition::Decline, "rimz-test");

    assert!(!fixture.paths.live_roster.exists());
    assert_eq!(
        pending(&fixture),
        [key("live")].into(),
        "an agent whose ended stamp did not land stays parked"
    );
}

#[test]
fn unattended_birth_with_recovery_off_parks_agents_for_a_later_recovery() {
    let dir = tempfile::tempdir().expect("worktrees");
    let live = dir.path().join("live");
    let fixture = Fixture::new(&[("live", &live, true)]);
    let plan = fixture.inspect(true);

    assert_eq!(plan.preview().pane_count(), 0);
    assert_eq!(plan.preview().candidate_count(), 1);
    let outcome = materialize(plan, RebirthDisposition::Defer, "rimz-test");
    assert!(outcome.tabs.is_empty());
    let marker: LastDeathMarker =
        serde_json::from_slice(&std::fs::read(&fixture.paths.last_death_marker).unwrap())
            .expect("marker");
    assert_eq!(
        marker.recovered,
        Some(0),
        "a deferred agent is not a recovered one"
    );
    assert_eq!(ended_events(&fixture), []);
    assert_eq!(pending(&fixture), [key("live")].into());
    assert!(!fixture.paths.live_roster.exists());
    let events = event_log(&fixture);
    assert!(events.find("session.death").unwrap() < events.find("session.rebirth").unwrap());

    // The headless room's sidebar publishes its own roster before the user returns.
    live_roster::publish(&fixture.paths.live_roster, BTreeSet::new()).expect("new roster");
    let plan = fixture.inspect(false);
    assert_eq!(plan.preview().pane_count(), 1);
    assert_eq!(plan.preview().unresumable(), []);

    let outcome = materialize(plan, RebirthDisposition::RecoverKeep, "rimz-test");

    assert_eq!(outcome.resumed, [key("live")].into());
    assert_eq!(outcome.tabs.len(), 1);
    assert!(pending(&fixture).is_empty());
    assert_eq!(ended_events(&fixture), []);
    let marker: LastDeathMarker =
        serde_json::from_slice(&std::fs::read(&fixture.paths.last_death_marker).unwrap())
            .expect("marker");
    assert_eq!(marker.recovered, Some(1), "a later recovery still counts");
}

#[test]
fn decline_with_recovery_off_ends_candidates() {
    let dir = tempfile::tempdir().expect("worktrees");
    let live = dir.path().join("live");
    let fixture = Fixture::new(&[("live", &live, true)]);
    let plan = fixture.inspect(true);
    assert!(plan.preview().recovery_off());

    let outcome = materialize(plan, RebirthDisposition::Decline, "rimz-test");

    assert!(outcome.tabs.is_empty());
    assert_eq!(
        ended_events(&fixture),
        vec![("rimz.recovery-declined".to_owned(), "live".into())]
    );
    assert!(pending(&fixture).is_empty());
    assert!(!fixture.inspect(false).preview().recovery_off());
}

#[test]
fn settlement_drops_parked_agents_ended_by_other_means() {
    let dir = tempfile::tempdir().expect("worktrees");
    let live = dir.path().join("live");
    let closed = dir.path().join("closed");
    let fixture = Fixture::new(&[("live", &live, true), ("closed", &closed, true)]);
    park_roster(&fixture.paths).expect("park before birth");
    record_boundary_at(
        fixture.paths.clone(),
        fixture.runtime.clone(),
        &fixture.paths.workspace_id,
        "rimz-test",
    );
    Store::open(fixture.paths.clone(), fixture.runtime.clone())
        .expect("store")
        .append_event(&crate::EventEnvelope::agent_lifecycle(
            fixture.paths.workspace_id.clone(),
            "rimz-test",
            "claude",
            "SessionEnd",
            &AgentLifecycleObservation::new(
                Some(AgentSessionId::from("closed")),
                LifecycleSignal::Ended,
            ),
        ))
        .expect("end by other means");
    assert_eq!(pending(&fixture), [key("closed"), key("live")].into());

    materialize(
        fixture.inspect(true),
        RebirthDisposition::Defer,
        "rimz-test",
    );

    assert_eq!(pending(&fixture), [key("live")].into());
}

#[test]
fn resumed_attachments_wait_for_tab_confirmation() {
    let dir = tempfile::tempdir().expect("worktrees");
    let first = dir.path().join("first");
    let second = dir.path().join("second");
    let fixture = Fixture::new(&[("first", &first, true), ("second", &second, true)]);
    let plan = fixture.inspect(false);
    park_roster(&fixture.paths).expect("park before birth");
    let seeded = plan.settle(RebirthDisposition::RecoverKeep, "rimz-test");
    assert_eq!(seeded.tabs().len(), 2);
    let confirmed_id = if seeded.tabs()[0].cwd == first {
        "first"
    } else {
        "second"
    };
    let unconfirmed_id = if confirmed_id == "first" {
        "second"
    } else {
        "first"
    };
    let store = Store::open(fixture.paths.clone(), fixture.runtime.clone()).expect("store");
    let attach = |id: &str| {
        let (kind, agent_id) = key(id);
        store
            .attach_agent_pane(
                &kind,
                &agent_id,
                None,
                &crate::ids::LoginName::default(),
                "rimz-test",
                &PaneId::from_parts(MuxName::Tmux, format!("%{id}")),
                crate::pane::RuntimeOwner::new(
                    crate::pane::RuntimeOwnerKind::Agent,
                    id,
                    u32::MAX,
                    None,
                ),
                None,
                None,
                None,
            )
            .expect("attach");
    };
    for _ in 0..2 {
        attach("first");
        attach("second");
        assert_eq!(
            pending(&fixture),
            [key("first"), key("second")].into(),
            "both wrapper attachments must wait for confirmation"
        );
    }

    seeded.confirm(|index, _| if index == 0 { Ok(()) } else { Err("no tab") });
    assert_eq!(pending(&fixture), [key(unconfirmed_id)].into());
    assert!(!pending(&fixture).contains(&key(confirmed_id)));
    let record: serde_json::Value =
        serde_json::from_slice(&std::fs::read(&fixture.paths.pending_recovery).expect("record"))
            .expect("decode record");
    assert!(
        record.get("seeded").is_none(),
        "unconfirmed agents return to parked"
    );

    attach(unconfirmed_id);
    assert!(
        pending(&fixture).is_empty(),
        "explicit resume releases the parked agent"
    );
}

#[test]
fn settlement_confirms_each_resume_tab_on_its_own() {
    for live in [false, true] {
        for (first_opens, second_opens) in
            [(true, true), (true, false), (false, true), (false, false)]
        {
            let dir = tempfile::tempdir().expect("worktrees");
            let first = dir.path().join("first");
            let second = dir.path().join("second");
            let fixture = Fixture::new(&[("first", &first, true), ("second", &second, true)]);
            let plan = if live {
                materialize(
                    fixture.inspect(true),
                    RebirthDisposition::Defer,
                    "rimz-test",
                );
                inspect_live_at(
                    fixture.paths.clone(),
                    fixture.runtime.clone(),
                    &fixture.project,
                    &MachineConfig::default(),
                    &fixture.ambient,
                    false,
                )
            } else {
                park_roster(&fixture.paths).expect("park before birth");
                fixture.inspect(false)
            };
            let case = format!("live={live} first={first_opens} second={second_opens}");

            let seeded = plan.settle(RebirthDisposition::RecoverKeep, "rimz-test");
            assert_eq!(seeded.tabs().len(), 2, "{case}");
            let outcome = seeded.confirm(|_, tab| {
                assert_eq!(
                    pending(&fixture),
                    [key("first"), key("second")].into(),
                    "a dying opener must leave its candidates parked"
                );
                let opens = if tab.cwd == first {
                    first_opens
                } else {
                    second_opens
                };
                if opens { Ok(()) } else { Err("no tab") }
            });

            let opened = [
                (first_opens, &first, "first"),
                (second_opens, &second, "second"),
            ];
            assert_eq!(
                outcome
                    .tabs
                    .iter()
                    .map(|tab| tab.cwd.as_path())
                    .collect::<BTreeSet<_>>(),
                opened
                    .iter()
                    .filter(|(opens, _, _)| *opens)
                    .map(|(_, cwd, _)| cwd.as_path())
                    .collect(),
                "{case}"
            );
            assert_eq!(
                pending(&fixture),
                opened
                    .iter()
                    .filter(|(opens, _, _)| !*opens)
                    .map(|(_, _, id)| key(id))
                    .collect(),
                "{case}"
            );
            let lost = opened.iter().filter(|(opens, _, _)| !*opens).count();
            assert_eq!(
                outcome.warnings.len(),
                usize::from(lost > 0),
                "{case}: {:?}",
                outcome.warnings
            );
            for warning in &outcome.warnings {
                assert!(
                    warning.starts_with("could not open resumed tab claude")
                        && warning.ends_with(
                            ": no tab; its agents stay pending for a later rebirth or explicit resume"
                        ),
                    "{case}: {warning}"
                );
            }
            assert_eq!(ended_events(&fixture), [], "{case}");
            assert_eq!(recovered_count(&fixture), Some(2 - lost), "{case}");
            assert_eq!(
                auto_resume_assists(&fixture),
                if lost == 2 {
                    vec![]
                } else {
                    vec![(
                        2 - lost,
                        outcome.labels().into_iter().map(str::to_owned).collect(),
                    )]
                },
                "{case}"
            );
        }
    }
}

#[test]
fn unconfirmed_team_tab_fails_its_launch_batch_and_reindexes_the_rest() {
    for team_opens in [false, true] {
        let dir = tempfile::tempdir().expect("worktrees");
        let team_worktree = dir.path().join("forge");
        let flat_worktree = dir.path().join("flat");
        let fixture = Fixture::new(&[
            ("planner", &team_worktree, true),
            ("flat", &flat_worktree, true),
        ]);
        fixture.stamp_team("planner", &team_worktree, "forge", "planner", "claude-plan");
        fixture.touch_agent("flat", &flat_worktree);
        let plan = fixture.inspect_with(&team_machine(), false);
        park_roster(&fixture.paths).expect("park before birth");

        let seeded = plan.settle(RebirthDisposition::RecoverKeep, "rimz-test");
        assert_eq!(
            seeded
                .tabs()
                .iter()
                .map(|tab| tab.cwd.as_path())
                .collect::<Vec<_>>(),
            [flat_worktree.as_path(), team_worktree.as_path()]
        );
        // The flat tab opens exactly when the team tab does not.
        let outcome = seeded.confirm(|index, _| {
            if (index == 1) == team_opens {
                Ok(())
            } else {
                Err("no tab")
            }
        });

        let failed_launches = event_log(&fixture).matches("\"failed\"").count();
        if team_opens {
            assert_eq!(outcome.tabs.len(), 1);
            assert_eq!(outcome.tabs[0].cwd, team_worktree);
            assert_eq!(outcome.team_launches.len(), 1);
            assert_eq!(outcome.team_launches[0].tab, 0);
            assert_eq!(failed_launches, 0, "{}", event_log(&fixture));
            assert_eq!(pending(&fixture), [key("flat")].into());
        } else {
            assert_eq!(outcome.tabs.len(), 1);
            assert_eq!(outcome.tabs[0].cwd, flat_worktree);
            assert!(outcome.team_launches.is_empty());
            assert!(failed_launches > 0, "{}", event_log(&fixture));
            assert_eq!(pending(&fixture), [key("planner")].into());
            // The failed seats do not stand in for the agent they were to resume.
            let again = inspect_live_at(
                fixture.paths.clone(),
                fixture.runtime.clone(),
                &fixture.project,
                &team_machine(),
                &fixture.ambient,
                false,
            );
            assert_eq!(again.planned.resumed_keys(), [key("planner")].into());
        }
        assert_eq!(ended_events(&fixture), []);
    }
}

#[test]
fn failed_flat_tab_in_same_lane_leaves_team_confirmed_and_settles_refilled_seats() {
    let dir = tempfile::tempdir().expect("worktrees");
    let worktree = dir.path().join("forge");
    let fixture = Fixture::new(&[
        ("planner", &worktree, true),
        ("coder", &worktree, true),
        ("flat", &worktree, true),
    ]);
    let lane = crate::ids::Lane::own(
        crate::ids::LaneHome::Worktree,
        worktree.display().to_string(),
    );
    let planner_transcript = fixture.project.join("planner.jsonl");
    let flat_transcript = fixture.project.join("flat.jsonl");
    std::fs::write(&planner_transcript, "{}\n").unwrap();
    std::fs::write(&flat_transcript, "{}\n").unwrap();
    let store = Store::open(fixture.paths.clone(), fixture.runtime.clone()).unwrap();
    for (id, team_role_profile, transcript) in [
        (
            "planner",
            Some(("forge", "planner", "claude-plan")),
            planner_transcript,
        ),
        (
            "coder",
            Some(("forge", "coder", "codex-code")),
            fixture.project.join("missing.jsonl"),
        ),
        ("flat", None, flat_transcript),
    ] {
        let mut observation =
            AgentLifecycleObservation::new(Some(id.into()), LifecycleSignal::Registered);
        observation.agent_name = Some(id.to_owned());
        observation.worktree_path = Some(worktree.display().to_string());
        observation.worktree_branch = Some("forge".to_owned());
        observation.pane_id = Some(PaneId::from_parts(MuxName::Tmux, format!("%{id}")));
        observation.transcript_path = Some(transcript.display().to_string());
        observation.launch.lane = Some(lane.clone());
        if let Some((team, role, profile)) = team_role_profile {
            observation.launch.team = Some(team.to_owned());
            observation.launch.role = Some(role.to_owned());
            observation.launch.profile = Some(profile.to_owned());
        }
        store
            .append_event(&crate::EventEnvelope::agent_lifecycle(
                fixture.paths.workspace_id.clone(),
                "rimz-test",
                "claude",
                "SessionStart",
                &observation,
            ))
            .unwrap();
    }

    let plan = fixture.inspect_with(&team_machine(), false);
    park_roster(&fixture.paths).expect("park before birth");
    let seeded = plan.settle(RebirthDisposition::RecoverKeep, "rimz-test");
    assert_eq!(seeded.tabs().len(), 2, "{:?}", seeded.tabs());
    let team_tab = seeded
        .tabs()
        .iter()
        .find(|tab| tab.pane_count() == 2)
        .expect("team tab");
    let flat_tab = seeded
        .tabs()
        .iter()
        .find(|tab| tab.pane_count() == 1)
        .expect("flat tab");
    let team_label = team_tab.label.clone();
    let flat_label = flat_tab.label.clone();

    // Failing by the flat tab's label simulates a per-name unconfirmed outcome
    // on the flat tab's name group: when the flat tab shares `#forge` with the
    // team tab, the team tab fails with it.
    let outcome = seeded.confirm(|_, tab| {
        if tab.label == flat_label {
            Err("tab did not open")
        } else {
            Ok(())
        }
    });

    assert_eq!(
        (team_label.as_str(), flat_label.as_str()),
        ("#forge", "#forge-2"),
        "flat tab must take the next free label apart from the team tab"
    );
    assert_eq!(outcome.tabs.len(), 1, "team tab must stay in returned plan");
    assert_eq!(outcome.tabs[0].label, "#forge");
    assert_eq!(outcome.tabs[0].pane_count(), 2);
    assert_eq!(
        outcome.team_launches.len(),
        1,
        "team launch batch must remain kept"
    );
    assert_eq!(outcome.team_launches[0].tab, 0);
    assert_eq!(
        event_log(&fixture).matches("\"failed\"").count(),
        0,
        "confirmed team tab must not fail its launch batch: {}",
        event_log(&fixture)
    );
    assert_eq!(
        ended_events(&fixture),
        [("rimz.seat-refilled".into(), "coder".into())],
        "confirmed team tab must settle its refilled seat"
    );
    assert_eq!(
        pending(&fixture),
        [key("flat")].into(),
        "only the failed flat tab's agent stays pending"
    );
}

#[test]
fn confirm_emits_one_warning_per_failed_namesake_group() {
    use crate::mux::ResumeTabUnconfirmed;

    for fail_other in [false, true] {
        let dir = tempfile::tempdir().expect("worktrees");
        let trunk = dir.path().join("trunk");
        let other = dir.path().join("other");
        let fixture = Fixture::new(&[
            ("a1", &trunk, true),
            ("a2", &trunk, true),
            ("a3", &trunk, true),
            ("o1", &other, true),
        ]);
        let store = Store::open(fixture.paths.clone(), fixture.runtime.clone()).unwrap();
        let other_lane =
            crate::ids::Lane::own(crate::ids::LaneHome::Worktree, other.display().to_string());
        let mut observation =
            AgentLifecycleObservation::new(Some("o1".into()), LifecycleSignal::Registered);
        observation.worktree_path = Some(other.display().to_string());
        observation.launch.lane = Some(other_lane);
        store
            .append_event(&crate::EventEnvelope::agent_lifecycle(
                fixture.paths.workspace_id.clone(),
                "rimz-test",
                "claude",
                "SessionStart",
                &observation,
            ))
            .unwrap();

        let plan = fixture.inspect(false);
        park_roster(&fixture.paths).expect("park before birth");
        let seeded = plan.settle(RebirthDisposition::RecoverKeep, "rimz-test");
        assert_eq!(seeded.tabs().len(), 4);
        let outcome = seeded.confirm(|_, tab| {
            if tab.label == "claude" {
                Err(ResumeTabUnconfirmed::IncompleteNamesakes {
                    opened: 2,
                    planned: 3,
                })
            } else if fail_other {
                Err(ResumeTabUnconfirmed::Absent)
            } else {
                Ok(())
            }
        });

        let expected_warnings = if fail_other {
            vec![
                "could not open resumed tab #other: no tab of that name is open; its agents stay pending for a later rebirth or explicit resume".to_owned(),
                "could not open resumed tab claude: 2 of 3 tabs of that name opened whole; its agents stay pending for a later rebirth or explicit resume".to_owned(),
            ]
        } else {
            vec![
                "could not open resumed tab claude: 2 of 3 tabs of that name opened whole; its agents stay pending for a later rebirth or explicit resume".to_owned(),
            ]
        };
        let mut actual_warnings = outcome.warnings.clone();
        actual_warnings.sort();
        assert_eq!(
            actual_warnings, expected_warnings,
            "fail_other={fail_other}: {:?}",
            outcome.warnings
        );
        let expected_pending: BTreeSet<_> = if fail_other {
            [key("a1"), key("a2"), key("a3"), key("o1")].into()
        } else {
            [key("a1"), key("a2"), key("a3")].into()
        };
        assert_eq!(
            pending(&fixture),
            expected_pending,
            "fail_other={fail_other}"
        );
    }
}

#[test]
fn boundary_inspection_offers_an_agent_whose_owner_exits_within_the_bound() {
    let dir = tempfile::tempdir().expect("worktrees");
    let exiting = dir.path().join("exiting");
    let fixture = Fixture::new(&[("exiting", &exiting, true)]);
    // `cat` lives until its stdin closes, so the owner exits only on release.
    let mut owner = std::process::Command::new("cat")
        .stdin(std::process::Stdio::piped())
        .spawn()
        .expect("owner process");
    fixture.own("exiting", owner.id());
    assert!(
        matches!(
            owner_liveness(&fixture, "exiting"),
            AgentLiveness::Live { .. }
        ),
        "the inspection's own liveness read sees the owner live"
    );

    let inspection = std::thread::spawn({
        let fixture_paths = (fixture.paths.clone(), fixture.runtime.clone());
        let project = fixture.project.clone();
        let ambient = fixture.ambient.clone();
        move || {
            inspect_at(
                fixture_paths.0,
                fixture_paths.1,
                Some("boot-a".to_owned()),
                None,
                &project,
                &MachineConfig::default(),
                None,
                None,
                &ambient,
                false,
                Duration::from_secs(60),
            )
            .expect("inspect")
        }
    });
    let held_from = Instant::now();
    while held_from.elapsed() < Duration::from_millis(300) && !inspection.is_finished() {
        std::thread::sleep(Duration::from_millis(10));
    }
    assert!(
        !inspection.is_finished(),
        "the inspection returned while the owner was still live"
    );
    drop(owner.stdin.take());
    owner.wait().expect("owner exit");
    let plan = inspection.join().expect("inspection");

    assert_eq!(plan.preview().candidate_count(), 1);
}

#[test]
fn boundary_inspection_classes_an_owner_that_records_its_end_during_the_wait_as_ended() {
    let dir = tempfile::tempdir().expect("worktrees");
    let exiting = dir.path().join("exiting");
    let fixture = Fixture::new(&[("exiting", &exiting, true)]);
    let mut owner = std::process::Command::new("cat")
        .stdin(std::process::Stdio::piped())
        .spawn()
        .expect("owner process");
    fixture.own("exiting", owner.id());

    let inspection = std::thread::spawn({
        let fixture_paths = (fixture.paths.clone(), fixture.runtime.clone());
        let project = fixture.project.clone();
        let ambient = fixture.ambient.clone();
        move || {
            inspect_at(
                fixture_paths.0,
                fixture_paths.1,
                Some("boot-a".to_owned()),
                None,
                &project,
                &MachineConfig::default(),
                None,
                None,
                &ambient,
                false,
                Duration::from_secs(60),
            )
            .expect("inspect")
        }
    });
    let held_from = Instant::now();
    while held_from.elapsed() < Duration::from_millis(300) && !inspection.is_finished() {
        std::thread::sleep(Duration::from_millis(10));
    }
    assert!(
        !inspection.is_finished(),
        "the inspection returned while the owner was still live"
    );
    // The dying provider's own session-end hook lands while the inspection waits.
    let mut end = AgentLifecycleObservation::new(
        Some(AgentSessionId::from("exiting")),
        LifecycleSignal::Ended,
    );
    end.agent_pid = Some(owner.id());
    Store::open(fixture.paths.clone(), fixture.runtime.clone())
        .expect("store")
        .append_event(&crate::EventEnvelope::agent_lifecycle(
            fixture.paths.workspace_id.clone(),
            "rimz-test",
            "claude",
            "SessionEnd",
            &end,
        ))
        .expect("ended event");
    drop(owner.stdin.take());
    owner.wait().expect("owner exit");
    let plan = inspection.join().expect("inspection");

    assert_eq!(plan.preview().candidate_count(), 0);
    assert_eq!(plan.ended, [key("exiting")].into());
}

#[test]
fn boundary_inspection_stops_waiting_for_a_live_owner_at_the_bound() {
    let dir = tempfile::tempdir().expect("worktrees");
    let running = dir.path().join("running");
    let fixture = Fixture::new(&[("running", &running, true)]);
    fixture.own("running", std::process::id());
    let bound = Duration::from_millis(150);

    let inspection = Instant::now();
    let plan = fixture.inspect_within(&MachineConfig::default(), false, bound);

    assert!(inspection.elapsed() >= bound, "{:?}", inspection.elapsed());
    assert!(
        matches!(
            owner_liveness(&fixture, "running"),
            AgentLiveness::Live { .. }
        ),
        "the bound, not an exit, ended the wait"
    );
    assert_eq!(plan.preview().candidate_count(), 0);
    assert_eq!(
        pending(&fixture),
        BTreeSet::new(),
        "inspection writes nothing"
    );
}

#[test]
fn boundary_inspection_waits_for_no_owner_it_would_not_offer() {
    let dir = tempfile::tempdir().expect("worktrees");
    let lost = dir.path().join("lost");
    let ended = dir.path().join("ended");
    let bystander = dir.path().join("bystander");
    let fixture = Fixture::new(&[
        ("lost", &lost, true),
        ("ended", &ended, true),
        ("bystander", &bystander, true),
    ]);
    // Live owners outside the offer: an ended agent, and one out of scope.
    fixture.own("ended", std::process::id());
    fixture.own("bystander", std::process::id());
    let mut end =
        AgentLifecycleObservation::new(Some(AgentSessionId::from("ended")), LifecycleSignal::Ended);
    end.agent_pid = Some(std::process::id());
    Store::open(fixture.paths.clone(), fixture.runtime.clone())
        .expect("store")
        .append_event(&crate::EventEnvelope::agent_lifecycle(
            fixture.paths.workspace_id.clone(),
            "rimz-test",
            "claude",
            "SessionEnd",
            &end,
        ))
        .expect("ended event");
    live_roster::publish(
        &fixture.paths.live_roster,
        [key("lost"), key("ended")].into(),
    )
    .expect("roster");
    let bound = Duration::from_secs(60);

    let inspection = Instant::now();
    let plan = fixture.inspect_within(&MachineConfig::default(), false, bound);

    assert!(inspection.elapsed() < bound, "{:?}", inspection.elapsed());
    assert_eq!(plan.preview().candidate_count(), 1);
}

#[test]
fn live_settlement_writes_no_boundary_and_leaves_live_agents_alone() {
    for disposition in [RebirthDisposition::Decline, RebirthDisposition::RecoverKeep] {
        let dir = tempfile::tempdir().expect("worktrees");
        let lost = dir.path().join("lost");
        let alive = dir.path().join("alive");
        let fixture = Fixture::new(&[("lost", &lost, true), ("alive", &alive, true)]);
        park_roster(&fixture.paths).expect("park before birth");
        record_boundary_at(
            fixture.paths.clone(),
            fixture.runtime.clone(),
            &fixture.paths.workspace_id,
            "rimz-test",
        );
        // Resumed by hand since the boundary: its owner process is running.
        let mut observation = AgentLifecycleObservation::new(
            Some(AgentSessionId::from("alive")),
            LifecycleSignal::Registered,
        );
        observation.agent_pid = Some(std::process::id());
        Store::open(fixture.paths.clone(), fixture.runtime.clone())
            .expect("store")
            .append_event(&crate::EventEnvelope::agent_lifecycle(
                fixture.paths.workspace_id.clone(),
                "rimz-test",
                "claude",
                "SessionStart",
                &observation,
            ))
            .expect("live owner event");
        live_roster::publish(&fixture.paths.live_roster, [key("alive")].into()).expect("roster");
        let roster_before = std::fs::read(&fixture.paths.live_roster).expect("roster");
        let boot_before = std::fs::read(&fixture.paths.boot_marker).expect("boot marker");

        let plan = inspect_live_at(
            fixture.paths.clone(),
            fixture.runtime.clone(),
            &fixture.project,
            &MachineConfig::default(),
            &fixture.ambient,
            false,
        );
        assert_eq!(plan.preview().candidate_count(), 1);
        assert_eq!(plan.preview().pane_count(), 1);
        let outcome = materialize(plan, disposition, "rimz-test");

        let recovers = disposition.recovers();
        assert_eq!(outcome.tabs.len(), usize::from(recovers));
        assert_eq!(
            ended_events(&fixture),
            if recovers {
                Vec::new()
            } else {
                vec![("rimz.recovery-declined".to_owned(), "lost".into())]
            }
        );
        assert_eq!(pending(&fixture), [key("alive")].into(), "{disposition:?}");
        let events = event_log(&fixture);
        assert_eq!(events.matches("session.rebirth").count(), 1, "{events}");
        assert!(!events.contains("session.death"), "{events}");
        assert_eq!(
            std::fs::read(&fixture.paths.live_roster).unwrap(),
            roster_before
        );
        assert_eq!(
            std::fs::read(&fixture.paths.boot_marker).unwrap(),
            boot_before
        );
        assert!(!fixture.paths.last_death_marker.exists());
    }
}

#[test]
fn agentless_rebirth_seeds_nothing_whatever_the_retired_channel_record_holds() {
    for record in [
        br#"{"auth":{"name":"auth","created_at":"2026-01-01T00:00:00Z"}}"#.as_slice(),
        b"not json",
    ] {
        for disposition in [RebirthDisposition::Defer, RebirthDisposition::RecoverKeep] {
            let fixture = Fixture::new(&[]);
            let workspace = crate::workspace::WorkspaceResolver::resolve(&fixture.project, None)
                .expect("resolve workspace");
            crate::workspace::record::write(
                &fixture.paths,
                &crate::workspace::record::WorkspaceRecord::from_resolved(&workspace),
            )
            .expect("workspace record");
            std::fs::write(fixture.paths.retired_channels_record(), record).expect("record");

            let outcome = materialize(fixture.inspect(false), disposition, "rimz-test");

            assert_eq!(outcome, ResumePlan::default(), "{disposition:?}");
        }
    }
}

#[test]
fn rebirth_recovery_globally_orders_fresher_flat_before_team() {
    let dir = tempfile::tempdir().expect("worktrees");
    let team_worktree = dir.path().join("forge");
    let flat_worktree = dir.path().join("flat");
    let fixture = Fixture::new(&[
        ("planner", &team_worktree, true),
        ("flat", &flat_worktree, true),
    ]);
    fixture.stamp_team("planner", &team_worktree, "forge", "planner", "claude-plan");
    fixture.touch_agent("flat", &flat_worktree);
    let plan = fixture.inspect_with(&team_machine(), false);

    assert_eq!(plan.preview().labels()[0], "claude");
    assert_eq!(
        plan.checkout_roots(),
        BTreeSet::from([flat_worktree.as_path(), team_worktree.as_path()])
    );
    let outcome = materialize(plan, RebirthDisposition::RecoverKeep, "rimz-test");
    assert_eq!(outcome.tabs[0].cwd, flat_worktree);
    assert_eq!(outcome.tabs[1].cwd, team_worktree);
}

#[test]
fn resume_attach_isolation_reaches_launch_caller_and_rebirth() {
    use crate::agents::LaunchParams;
    use crate::harness::ancestry::{CallerIdentity, resolve_launch_caller};
    use crate::store::writer::{AgentLaunchName, AgentLaunchRequest, AgentLaunchScope};

    let dir = tempfile::tempdir().unwrap();
    let live = dir.path().join("live");
    let fixture = Fixture::new(&[("live", &live, true)]);
    let store = Store::open(fixture.paths.clone(), fixture.runtime.clone()).unwrap();
    let kind = AgentKind::new_unchecked("claude");
    let session = AgentSessionId::from("live");
    let batch = store
        .begin_agent_launch_batch(
            &[AgentLaunchRequest {
                login: crate::store::writer::LaunchLogin::RoomDefault,
                kind: kind.clone(),
                agent_id: session.clone(),
                name: AgentLaunchName::Mint,
                launch: LaunchParams {
                    isolation: Some(Isolation::Host),
                    ..Default::default()
                },
                run_id: None,
                prompt: None,
            }],
            AgentLaunchScope {
                session_name: "rimz-test".to_owned(),
                cwd: live,
                branch: None,
                description: None,
            },
        )
        .unwrap();
    let caller = CallerIdentity {
        kind: kind.clone(),
        launch_id: Some(batch.single_identity().unwrap().agent_id.clone()),
        pane_id: None,
        name: None,
        profile: None,
        role: None,
    };
    let projection = store
        .runtime_projection(crate::RuntimeScope::Audit)
        .unwrap();
    assert_eq!(
        resolve_launch_caller(&projection.agents, &caller)
            .unwrap()
            .isolation,
        Some(Isolation::Host)
    );

    store
        .attach_agent_pane(
            &kind,
            &session,
            caller.launch_id.as_ref(),
            &crate::ids::LoginName::default(),
            "rimz-test",
            &PaneId::from_parts(MuxName::Tmux, "%resumed"),
            crate::pane::RuntimeOwner::new(
                crate::pane::RuntimeOwnerKind::Agent,
                session.as_str(),
                // A dead owner: a live agent is not a recovery candidate.
                u32::MAX,
                None,
            ),
            Some(Isolation::Scoped),
            Some(Isolation::Scoped),
            None,
        )
        .unwrap();
    let projection = store
        .runtime_projection(crate::RuntimeScope::Audit)
        .unwrap();
    assert_eq!(
        resolve_launch_caller(&projection.agents, &caller)
            .unwrap()
            .isolation,
        Some(Isolation::Scoped)
    );
}

#[test]
fn rebirth_recovers_flat_tabs_when_store_is_unavailable() {
    let dir = tempfile::tempdir().expect("worktrees");
    let flat_worktree = dir.path().join("flat");
    let fixture = Fixture::new(&[("flat", &flat_worktree, true)]);
    let plan = fixture.inspect(false);
    assert_eq!(plan.preview().pane_count(), 1);
    std::fs::remove_file(&fixture.paths.events_log).expect("remove event log");
    std::fs::create_dir(&fixture.paths.events_log).expect("block store open");

    let outcome = materialize(plan, RebirthDisposition::RecoverKeep, "rimz-test");

    assert_eq!(outcome.tabs.len(), 1);
    assert_eq!(outcome.tabs[0].cwd, flat_worktree);
    assert!(pending(&fixture).is_empty(), "parking needs no store");
}

#[test]
fn team_recovery_allocates_fresh_role_and_keeps_other_tabs_after_team_failure() {
    let dir = tempfile::tempdir().expect("worktrees");
    let worktree = dir.path().join("forge");
    let flat_worktree = dir.path().join("flat");
    let fixture = Fixture::new(&[("planner", &worktree, true), ("flat", &flat_worktree, true)]);
    fixture.stamp_team("planner", &worktree, "forge", "planner", "claude-plan");
    let machine = team_machine();
    let mut plan = fixture.inspect_with(&machine, false);
    assert_eq!(
        plan.planned
            .entries
            .iter()
            .filter(|entry| matches!(entry, RecoveryEntry::Team(_)))
            .count(),
        1
    );
    assert_eq!(plan.preview().pane_count(), 3);

    let mut broken = plan
        .planned
        .entries
        .iter()
        .find_map(|entry| match entry {
            RecoveryEntry::Team(team) => Some(team.clone()),
            RecoveryEntry::Flat(_) => None,
        })
        .expect("team entry");
    broken.label = "#broken".to_owned();
    broken.team = "broken".to_owned();
    broken.cohort.seeds.clear();
    plan.planned.entries.insert(0, RecoveryEntry::Team(broken));

    let outcome = materialize(plan, RebirthDisposition::RecoverKeep, "rimz-test");

    assert!(outcome.tabs.iter().any(|tab| tab.label == "#forge"));
    assert!(outcome.tabs.iter().any(|tab| tab.cwd == flat_worktree));
    assert!(!outcome.tabs.iter().any(|tab| tab.label == "#broken"));
    let team = outcome
        .tabs
        .iter()
        .find(|tab| tab.label == "#forge")
        .expect("team tab");
    assert_eq!(team.pane_count(), 2);
    let argvs = team
        .layout
        .columns
        .iter()
        .flat_map(|column| column.panes.iter().map(|pane| &pane.argv))
        .collect::<Vec<_>>();
    let decode_request = |argv: &[String]| {
        let payload = argv
            .windows(2)
            .find_map(|pair| (pair[0] == "--request-file").then_some(pair[1].as_str()))
            .expect("exec request path");
        let payload = std::fs::read_to_string(payload).expect("exec request contents");
        crate::harness::launch::decode_exec_request(&argv[3], None, &payload)
            .expect("decode exec request")
    };
    let planner = decode_request(argvs[0]);
    assert_eq!(planner.identity.name.as_deref(), Some("planner"));
    assert!(matches!(
        planner.action,
        crate::harness::launch::ExecAction::Resume { ref session_id, .. }
            if session_id == "planner"
    ));
    let coder = decode_request(argvs[1]);
    assert_eq!(coder.identity.params.role.as_deref(), Some("coder"));
    let store = Store::open(fixture.paths.clone(), fixture.runtime.clone()).expect("store");
    let projection = store
        .runtime_projection(crate::RuntimeScope::Audit)
        .expect("projection");
    let coder = projection
        .agents
        .iter()
        .find(|agent| agent.role.as_deref() == Some("coder"))
        .expect("fresh coder identity");
    assert_eq!(coder.kind.as_str(), "codex");
    assert_eq!(coder.team.as_deref(), Some("forge"));
    assert!(coder.agent_id.as_str().starts_with("launch_"));
    let events =
        String::from_utf8_lossy(&std::fs::read(&fixture.paths.events_log).unwrap()).into_owned();
    assert!(
        events.find("session.death").unwrap() < events.find("agent.launched").unwrap()
            && events.find("agent.launched").unwrap() < events.find("session.rebirth").unwrap(),
        "{events}"
    );
}

#[test]
fn failed_team_materialization_keeps_its_resume_seeds_pending_unless_dropped() {
    for disposition in [
        RebirthDisposition::RecoverKeep,
        RebirthDisposition::RecoverDrop,
    ] {
        let dir = tempfile::tempdir().expect("worktrees");
        let worktree = dir.path().join("forge");
        let fixture = Fixture::new(&[("planner", &worktree, true)]);
        fixture.stamp_team("planner", &worktree, "forge", "planner", "claude-plan");
        let mut plan = fixture.inspect_with(&team_machine(), false);
        let team = plan
            .planned
            .entries
            .iter_mut()
            .find_map(|entry| match entry {
                RecoveryEntry::Team(team) => Some(team),
                RecoveryEntry::Flat(_) => None,
            })
            .expect("team entry");
        assert!(matches!(
            team.cohort.seeds.first(),
            Some(CohortSeed::Resume(agent)) if agent.agent_id == "planner"
        ));
        team.cohort.seeds.truncate(1);

        let outcome = materialize(plan, disposition, "rimz-test");

        assert!(outcome.tabs.is_empty());
        if disposition == RebirthDisposition::RecoverKeep {
            assert_eq!(ended_events(&fixture), []);
            assert_eq!(pending(&fixture), [key("planner")].into());
            continue;
        }
        assert_eq!(
            ended_events(&fixture),
            vec![("rimz.not-resumed".to_owned(), "planner".into())]
        );
        assert!(pending(&fixture).is_empty());
        let events = event_log(&fixture);
        assert!(events.find("rimz.not-resumed").unwrap() < events.find("session.rebirth").unwrap());
    }
}

#[test]
fn boundary_without_inspection_parks_roster_and_ends_nobody() {
    let dir = tempfile::tempdir().expect("worktrees");
    let live = dir.path().join("live");
    let fixture = Fixture::new(&[("live", &live, true)]);

    park_roster(&fixture.paths).expect("park before birth");
    record_boundary_at(
        fixture.paths.clone(),
        fixture.runtime.clone(),
        &fixture.paths.workspace_id,
        "rimz-test",
    );

    assert!(!fixture.paths.live_roster.exists());
    assert_eq!(pending(&fixture), [key("live")].into());
    assert_eq!(ended_events(&fixture), []);
    assert!(!fixture.paths.last_death_marker.exists());
    assert!(!fixture.paths.crashes_dir.exists());
    let events = event_log(&fixture);
    assert!(events.contains("session.rebirth"), "{events}");
    assert!(!events.contains("session.death"), "{events}");
    assert!(!events.contains("agent.launched"), "{events}");
}

#[test]
fn crash_archives_remain_until_gc() {
    let dir = tempfile::tempdir().expect("tempdir");
    let paths = StatePaths::under(WorkspaceId::from_project_root(dir.path()), dir.path()).unwrap();
    let crashes = &paths.crashes_dir;
    for index in 0..7 {
        archive_crash(
            &paths,
            &CrashCacheSnapshot::default(),
            &[],
            Timestamp::from_second(index * 86400).unwrap(),
        )
        .unwrap();
    }

    let mut kept = std::fs::read_dir(crashes)
        .expect("read")
        .map(|entry| entry.unwrap().file_name().to_string_lossy().into_owned())
        .collect::<Vec<_>>();
    kept.sort();
    assert_eq!(
        kept,
        vec![
            "19700101T000000Z",
            "19700102T000000Z",
            "19700103T000000Z",
            "19700104T000000Z",
            "19700105T000000Z",
            "19700106T000000Z",
            "19700107T000000Z",
        ]
    );
}

#[cfg(unix)]
#[test]
fn crash_copy_preserves_relative_cache_paths_and_skips_symlinks() {
    use std::os::unix::fs::symlink;

    let dir = tempfile::tempdir().expect("tempdir");
    let cache = dir.path().join("cache");
    let source = cache.join("zellij/session");
    std::fs::create_dir_all(&source).expect("source");
    std::fs::write(source.join("state.kdl"), "state").expect("state");
    symlink(source.join("state.kdl"), source.join("link.kdl")).expect("symlink");
    let mux_cache = dir.path().join("archive/mux-cache");
    let snapshot = capture_cache_sources(&cache, std::slice::from_ref(&source));

    write_cache_snapshot(&snapshot, &mux_cache).expect("write snapshot");

    let destination = mux_cache.join("zellij/session");
    assert_eq!(destination, mux_cache.join("zellij/session"));
    assert!(destination.join("state.kdl").is_file());
    assert!(!destination.join("link.kdl").exists());
}

#[test]
fn crash_archive_uses_cache_bytes_captured_before_room_birth() {
    let dir = tempfile::tempdir().expect("worktrees");
    let live = dir.path().join("live");
    let fixture = Fixture::new(&[("live", &live, true)]);
    let cache_root = dir
        .path()
        .join("Library/Caches/org.Zellij-Contributors.Zellij");
    let source = cache_root.join("contract_version_1/session_info/ee17a3f16811");
    std::fs::create_dir_all(&source).expect("cache source");
    std::fs::write(source.join("state.kdl"), "crashed").expect("crashed cache");
    let plan = inspect_at(
        fixture.paths.clone(),
        fixture.runtime.clone(),
        Some("boot-a".to_owned()),
        Some((cache_root, vec![source.clone()])),
        &fixture.project,
        &MachineConfig::default(),
        None,
        None,
        &fixture.ambient,
        false,
        OWNER_EXIT_BOUND,
    )
    .expect("inspect");

    std::fs::write(source.join("state.kdl"), "reborn").expect("reborn cache");
    materialize(plan, RebirthDisposition::Decline, "rimz-test");

    let archive = std::fs::read_dir(&fixture.paths.crashes_dir)
        .expect("crashes")
        .next()
        .expect("archive")
        .expect("archive entry")
        .path();
    assert_eq!(
        std::fs::read_to_string(
            archive.join("mux-cache/contract_version_1/session_info/ee17a3f16811/state.kdl")
        )
        .expect("archived cache"),
        "crashed"
    );
}

#[test]
fn boot_helpers_parse_stable_tokens() {
    assert!(boot_changed(None, Some("boot-a")));
    assert!(!boot_changed(Some("boot-a"), Some("boot-a")));
    assert!(boot_changed(Some("boot-a"), Some("boot-b")));
    assert_eq!(
        parse_proc_btime("cpu 1 2\nbtime 1780040667\n"),
        Some("1780040667".to_owned())
    );
    assert_eq!(
        parse_kern_boottime("{ sec = 1780040667, usec = 0 }"),
        Some("1780040667".to_owned())
    );
}

fn team_machine() -> MachineConfig {
    let mut machine = MachineConfig::default();
    machine.agents.profiles.0.insert(
        "claude-plan".to_owned(),
        Profile {
            empty_dir: None,
            allowed_tools: None,
            variant: None,
            definition: None,
            kind_defaults: false,
            kind_base: false,
            built_in_base: false,
            base_native_wins: Vec::new(),
            tools: None,
            auto_compact_default: None,
            model_tier: None,
            tier_stamp: None,
            isolation: None,
            auto_compact: None,
            agent: "claude".to_owned(),
            description: None,
            subagents: None,
            model_reminder: None,
            keep_warm: None,
            headroom: None,
            idle_compact: None,
            smart_compact: None,
            mode: None,
            model: None,
            inherit_model: false,
            effort: None,
            fast: None,
            code_mode: None,
            budget: None,
            timeout: None,
            system_prompt_file: None,
            append_system_prompt_files: Vec::new(),
            skills: None,
            seat_consensus_skill: false,
            mcps: None,
            env: Default::default(),
        },
    );
    machine.agents.profiles.0.insert(
        "codex-code".to_owned(),
        Profile {
            empty_dir: None,
            allowed_tools: None,
            variant: None,
            definition: None,
            kind_defaults: false,
            kind_base: false,
            built_in_base: false,
            base_native_wins: Vec::new(),
            tools: None,
            auto_compact_default: None,
            model_tier: None,
            tier_stamp: None,
            isolation: None,
            auto_compact: None,
            agent: "codex".to_owned(),
            description: None,
            subagents: None,
            model_reminder: None,
            keep_warm: None,
            headroom: None,
            idle_compact: None,
            smart_compact: None,
            mode: None,
            model: None,
            inherit_model: false,
            effort: None,
            fast: None,
            code_mode: None,
            budget: None,
            timeout: None,
            system_prompt_file: None,
            append_system_prompt_files: Vec::new(),
            skills: None,
            seat_consensus_skill: false,
            mcps: None,
            env: Default::default(),
        },
    );
    machine.agents.teams.0.insert(
        "forge".to_owned(),
        Team {
            keep_warm: None,
            roles: vec![
                RoleBinding {
                    signals: Vec::new(),
                    owns: Vec::new(),
                    flip_compact: None,
                    idle_compact: None,
                    smart_compact: None,
                    keep_warm: None,
                    auto_compact: None,
                    role: "planner".to_owned(),
                    profile: "claude-plan".to_owned(),
                    mode: None,
                    model: None,
                    effort: None,
                    fast: None,
                    budget: None,
                },
                RoleBinding {
                    signals: Vec::new(),
                    owns: Vec::new(),
                    flip_compact: None,
                    idle_compact: None,
                    smart_compact: None,
                    keep_warm: None,
                    auto_compact: None,
                    role: "coder".to_owned(),
                    profile: "codex-code".to_owned(),
                    mode: None,
                    model: None,
                    effort: None,
                    fast: None,
                    budget: None,
                },
            ],
            leader: Some("planner".to_owned()),
            layout: Some("planner,coder".to_owned()),
            consensus: Vec::new(),
            append_system_prompt_files: Vec::new(),
            stages: Vec::new(),
        },
    );
    machine
}

fn decode_hold_unloaded_argv(
    argv: &[String],
) -> Option<crate::harness::launch::HoldUnloadedRequest> {
    let path = argv
        .windows(2)
        .find_map(|pair| (pair[0] == "--hold-unloaded").then_some(pair[1].as_str()))?;
    let bytes = std::fs::read(path).expect("read hold unloaded request");
    Some(serde_json::from_slice(&bytes).expect("decode hold unloaded request"))
}

fn unloaded_hibernate_entry(
    kind: &str,
    id: &str,
    pane: &str,
    frozen_at: Timestamp,
    unloaded_at: Timestamp,
    reclaimed_bytes: u64,
    wake_error: Option<&str>,
) -> crate::store::hibernate::Entry {
    crate::store::hibernate::Entry {
        kind: AgentKind::new_unchecked(kind),
        agent_id: AgentSessionId::from(id),
        pane_id: pane.parse().unwrap(),
        scope: PathBuf::new(),
        provider_pid: 0,
        frozen_at,
        reclaimed_bytes,
        anon_at_freeze: 0,
        step: 0,
        wake_error: wake_error.map(str::to_owned),
        stage: crate::store::hibernate::Stage::Unloaded,
        unloaded_at: Some(unloaded_at),
        wrapper_pid: Some(999_999_999),
        wrapper_start: Some("1".to_owned()),
    }
}

#[test]
fn rebirth_recovers_unloaded_flat_root_into_hold_and_clears_old_wake_marker() {
    let root = tempfile::tempdir().unwrap();
    let unloaded_wt = root.path().join("wt-unloaded");
    let active_wt = root.path().join("wt-active");
    let swap_wt = root.path().join("wt-swap");
    let fixture = Fixture::new(&[
        ("unloaded-root", &unloaded_wt, true),
        ("active-root", &active_wt, true),
        ("swap-root", &swap_wt, true),
    ]);
    for id in ["unloaded-root", "active-root", "swap-root"] {
        fixture.conversation(id);
    }

    let frozen_at = Timestamp::from_second(1_700_000_000).unwrap();
    let unloaded_at = Timestamp::from_second(1_700_000_600).unwrap();
    let unloaded_entry = unloaded_hibernate_entry(
        "claude",
        "unloaded-root",
        "tmux:%unloaded-root",
        frozen_at,
        unloaded_at,
        65_536,
        Some("prior login expired"),
    );
    crate::store::hibernate::record(&fixture.paths, unloaded_entry.clone()).unwrap();
    let old_pane: PaneId = "tmux:%unloaded-root".parse().unwrap();
    crate::harness::hibernate::record_unload_wake_pending(
        &fixture.runtime,
        &old_pane,
        &AgentKind::new_unchecked("claude"),
        &AgentSessionId::from("unloaded-root"),
        Some(999_999_999),
        Some("1".to_owned()),
    );
    #[cfg(unix)]
    let uid = nix::unistd::Uid::current().as_raw();
    #[cfg(not(unix))]
    let uid = 0u32;
    let swap_scope = PathBuf::from(format!(
        "/sys/fs/cgroup/user.slice/user-{uid}.slice/user@{uid}.service/app.slice/{}swap-test.scope",
        crate::proc::cgroup::scope_prefix(&fixture.paths.workspace_id)
    ));
    let swap_entry = crate::store::hibernate::Entry {
        kind: AgentKind::new_unchecked("claude"),
        agent_id: AgentSessionId::from("swap-root"),
        pane_id: "tmux:%swap-root".parse().unwrap(),
        scope: swap_scope,
        provider_pid: 999_999_998,
        frozen_at,
        reclaimed_bytes: 16_384,
        anon_at_freeze: 32_768,
        step: 1,
        wake_error: None,
        stage: crate::store::hibernate::Stage::Swap,
        unloaded_at: None,
        wrapper_pid: None,
        wrapper_start: None,
    };
    crate::store::hibernate::record(&fixture.paths, swap_entry).unwrap();

    let plan = fixture.inspect(false);
    assert_eq!(plan.preview().pane_count(), 3);
    park_roster(&fixture.paths).unwrap();
    let seeded = plan.settle(RebirthDisposition::RecoverKeep, "rimz-reborn");
    assert_eq!(seeded.tabs().len(), 3);

    let tab_for = |cwd: &Path| {
        seeded
            .tabs()
            .iter()
            .find(|tab| tab.cwd == cwd)
            .expect("tab for cwd")
    };
    let unloaded_argv = &tab_for(&unloaded_wt).layout.columns[0].panes[0].argv;
    let hold_req = decode_hold_unloaded_argv(unloaded_argv)
        .expect("unloaded root must relaunch with --hold-unloaded argv, not a provider Resume");
    assert!(hold_req.attach_on_start);
    assert!(hold_req.close_pane_on_exit);
    assert_eq!(hold_req.kind, AgentKind::new_unchecked("claude"));
    assert_eq!(hold_req.agent_id, AgentSessionId::from("unloaded-root"));
    assert_eq!(
        hold_req.handle, None,
        "minted non-explicit launch name must not populate the card handle"
    );
    assert_eq!(hold_req.session_name, "rimz-reborn");
    assert_eq!(hold_req.workspace_id, fixture.paths.workspace_id);
    assert_eq!(hold_req.project_root, fixture.project);
    assert_eq!(hold_req.frozen_at, Some(frozen_at));
    assert_eq!(hold_req.unloaded_at, Some(unloaded_at));
    assert_eq!(hold_req.reclaimed_bytes, 65_536);
    assert_eq!(hold_req.wake_error.as_deref(), Some("prior login expired"));

    for (label, wt) in [("active", &active_wt), ("swap", &swap_wt)] {
        let argv = &tab_for(wt).layout.columns[0].panes[0].argv;
        assert!(
            decode_hold_unloaded_argv(argv).is_none(),
            "{label} root must recover as a provider Resume, not --hold-unloaded"
        );
        assert!(
            argv.iter().any(|arg| arg == "--request-file"),
            "{label} root must carry a normal exec request"
        );
    }

    assert!(
        crate::harness::hibernate::read_unload_wake_pending(&fixture.runtime, &old_pane).is_none(),
        "rebirth must clear any stale UnloadWakePending marker for the old pane"
    );
    let entries = crate::store::hibernate::read(&fixture.paths);
    assert_eq!(
        entries,
        [unloaded_entry],
        "rebirth settlement must keep the recovered unloaded entry shielded while withdrawing dead swap entries"
    );

    // Wrapper attach while seeded waits for confirmation, then confirmation clears pending.
    let store = Store::open(fixture.paths.clone(), fixture.runtime.clone()).unwrap();
    store
        .attach_agent_pane(
            &AgentKind::new_unchecked("claude"),
            &AgentSessionId::from("unloaded-root"),
            None,
            &crate::ids::LoginName::default(),
            "rimz-reborn",
            &"tmux:%99".parse().unwrap(),
            crate::pane::RuntimeOwner::new(
                crate::pane::RuntimeOwnerKind::Agent,
                "unloaded-root",
                std::process::id(),
                None,
            ),
            None,
            None,
            None,
        )
        .unwrap();
    assert!(
        pending(&fixture).contains(&key("unloaded-root")),
        "seeded unloaded attachment must wait for tab confirmation"
    );
    seeded.confirm(|_, _| Ok::<_, &str>(()));
    assert!(pending(&fixture).is_empty());
}

#[test]
fn rebirth_recovers_unloaded_team_seat_into_hold_in_team_layout() {
    let root = tempfile::tempdir().unwrap();
    let wt = root.path().join("team-wt");
    std::fs::create_dir_all(&wt).unwrap();
    let fixture = Fixture::new(&[]);
    let store = Store::open(fixture.paths.clone(), fixture.runtime.clone()).unwrap();

    for (kind, id, role, profile) in [
        ("claude", "plan-1", "planner", "claude-plan"),
        ("codex", "code-1", "coder", "codex-code"),
    ] {
        let transcript = fixture.project.join(format!("{id}.jsonl"));
        std::fs::write(&transcript, "{}\n").unwrap();
        let mut obs = AgentLifecycleObservation::new(
            Some(AgentSessionId::from(id)),
            LifecycleSignal::Registered,
        );
        obs.agent_name = Some(id.to_owned());
        obs.launch.team = Some("forge".to_owned());
        obs.launch.role = Some(role.to_owned());
        obs.launch.profile = Some(profile.to_owned());
        obs.worktree_path = Some(wt.display().to_string());
        obs.transcript_path = Some(transcript.display().to_string());
        obs.pane_id = Some(PaneId::from_parts(MuxName::Tmux, format!("%{id}")));
        store
            .append_event(&crate::EventEnvelope::agent_lifecycle(
                fixture.paths.workspace_id.clone(),
                "rimz-test",
                kind,
                "SessionStart",
                &obs,
            ))
            .unwrap();
    }
    live_roster::publish(
        &fixture.paths.live_roster,
        BTreeSet::from([
            (AgentKind::new_unchecked("claude"), "plan-1".into()),
            (AgentKind::new_unchecked("codex"), "code-1".into()),
        ]),
    )
    .unwrap();

    let frozen_at = Timestamp::from_second(1_700_001_000).unwrap();
    let unloaded_at = Timestamp::from_second(1_700_001_500).unwrap();
    let coder_entry = unloaded_hibernate_entry(
        "codex",
        "code-1",
        "tmux:%code-1",
        frozen_at,
        unloaded_at,
        4096,
        None,
    );
    crate::store::hibernate::record(&fixture.paths, coder_entry.clone()).unwrap();
    let old_coder_pane: PaneId = "tmux:%code-1".parse().unwrap();
    crate::harness::hibernate::record_unload_wake_pending(
        &fixture.runtime,
        &old_coder_pane,
        &AgentKind::new_unchecked("codex"),
        &AgentSessionId::from("code-1"),
        Some(999_999_999),
        Some("1".to_owned()),
    );

    let plan = fixture.inspect_with(&team_machine(), false);
    assert_eq!(plan.preview().pane_count(), 2);
    let resumed = materialize(plan, RebirthDisposition::RecoverKeep, "rimz-team-reborn");
    assert_eq!(resumed.tabs.len(), 1);
    let columns = &resumed.tabs[0].layout.columns;
    assert_eq!(
        columns.len(),
        2,
        "forge team layout has planner,coder columns"
    );

    let planner_argv = &columns[0].panes[0].argv;
    assert!(
        decode_hold_unloaded_argv(planner_argv).is_none(),
        "active planner seat must recover as provider Resume"
    );
    let coder_argv = &columns[1].panes[0].argv;
    let hold_req = decode_hold_unloaded_argv(coder_argv)
        .expect("unloaded coder team seat must recover into --hold-unloaded");
    assert!(hold_req.attach_on_start);
    assert_eq!(hold_req.kind, AgentKind::new_unchecked("codex"));
    assert_eq!(hold_req.agent_id, AgentSessionId::from("code-1"));
    assert_eq!(
        hold_req.handle.as_deref(),
        Some("coder"),
        "team seat role must populate the unloaded hold's card handle"
    );
    assert_eq!(hold_req.session_name, "rimz-team-reborn");
    assert_eq!(hold_req.reclaimed_bytes, 4096);
    assert!(
        crate::harness::hibernate::read_unload_wake_pending(&fixture.runtime, &old_coder_pane)
            .is_none(),
        "old team seat UnloadWakePending marker must be cleared"
    );
    assert_eq!(crate::store::hibernate::read(&fixture.paths), [coder_entry]);
}

#[test]
fn rebirth_withdraws_unloaded_entries_not_recovered_or_unconfirmed() {
    let frozen_at = Timestamp::from_second(1_700_002_000).unwrap();
    let unloaded_at = Timestamp::from_second(1_700_002_300).unwrap();

    // 1. Decline and Defer withdraw every dead-wrapper unloaded entry.
    for disposition in [RebirthDisposition::Decline, RebirthDisposition::Defer] {
        let root = tempfile::tempdir().unwrap();
        let wt = root.path().join("wt");
        let fixture = Fixture::new(&[("u1", &wt, true)]);
        fixture.conversation("u1");
        crate::store::hibernate::record(
            &fixture.paths,
            unloaded_hibernate_entry(
                "claude",
                "u1",
                "tmux:%u1",
                frozen_at,
                unloaded_at,
                1024,
                None,
            ),
        )
        .unwrap();
        let plan = fixture.inspect(false);
        materialize(plan, disposition, "rimz-test");
        assert!(
            crate::store::hibernate::read(&fixture.paths).is_empty(),
            "{disposition:?} must withdraw unrecovered dead-wrapper unloaded entries"
        );
    }

    // 2. RecoverKeep keeps only recovered unloaded entries and withdraws skipped/orphan ones.
    let root = tempfile::tempdir().unwrap();
    let keep_wt = root.path().join("keep");
    let gone_wt = root.path().join("gone");
    let fixture = Fixture::new(&[("keep-me", &keep_wt, true), ("gone-wt", &gone_wt, false)]);
    fixture.conversation("keep-me");
    let keep_entry = unloaded_hibernate_entry(
        "claude",
        "keep-me",
        "tmux:%keep-me",
        frozen_at,
        unloaded_at,
        2048,
        None,
    );
    let gone_entry = unloaded_hibernate_entry(
        "claude",
        "gone-wt",
        "tmux:%gone-wt",
        frozen_at,
        unloaded_at,
        1024,
        None,
    );
    let orphan_entry = unloaded_hibernate_entry(
        "claude",
        "orphan",
        "tmux:%orphan",
        frozen_at,
        unloaded_at,
        512,
        None,
    );
    for entry in [&keep_entry, &gone_entry, &orphan_entry] {
        crate::store::hibernate::record(&fixture.paths, entry.clone()).unwrap();
    }
    let plan = fixture.inspect(false);
    materialize(plan, RebirthDisposition::RecoverKeep, "rimz-test");
    assert_eq!(
        crate::store::hibernate::read(&fixture.paths),
        [keep_entry],
        "unrecovered worktree-gone and orphan unloaded entries must be withdrawn"
    );

    // 3. Unconfirmed tab withdraws its dead-wrapper unloaded entry on confirm.
    let root = tempfile::tempdir().unwrap();
    let wt_a = root.path().join("a");
    let wt_b = root.path().join("b");
    let fixture = Fixture::new(&[("unloaded-a", &wt_a, true), ("unloaded-b", &wt_b, true)]);
    fixture.conversation("unloaded-a");
    fixture.conversation("unloaded-b");
    let entry_a = unloaded_hibernate_entry(
        "claude",
        "unloaded-a",
        "tmux:%unloaded-a",
        frozen_at,
        unloaded_at,
        100,
        None,
    );
    let entry_b = unloaded_hibernate_entry(
        "claude",
        "unloaded-b",
        "tmux:%unloaded-b",
        frozen_at,
        unloaded_at,
        200,
        None,
    );
    crate::store::hibernate::record(&fixture.paths, entry_a.clone()).unwrap();
    crate::store::hibernate::record(&fixture.paths, entry_b.clone()).unwrap();
    let plan = fixture.inspect(false);
    park_roster(&fixture.paths).unwrap();
    let seeded = plan.settle(RebirthDisposition::RecoverKeep, "rimz-test");
    assert_eq!(seeded.tabs().len(), 2);
    let confirmed_entry = if seeded.tabs()[0].cwd == wt_a {
        entry_a
    } else {
        entry_b
    };
    seeded.confirm(|index, _| {
        if index == 0 {
            Ok(())
        } else {
            Err("tab failed to open")
        }
    });
    assert_eq!(
        crate::store::hibernate::read(&fixture.paths),
        [confirmed_entry],
        "unconfirmed tab's dead-wrapper unloaded entry must be withdrawn on confirm"
    );
}

#[cfg(target_os = "linux")]
#[test]
fn rebirth_recovers_rows_from_retired_host_pid_namespace_after_container_restart() {
    let current_ns = crate::proc::pid_namespace_id().expect("Linux PID namespace");
    let retired_ns = format!("{current_ns}9");
    let root = tempfile::tempdir().unwrap();
    let wt = root.path().join("retired-wt");
    let fixture = Fixture::new(&[("retired", &wt, true)]);

    // Stamp an unended owner from the previous container's PID namespace.
    let mut observation = AgentLifecycleObservation::new(
        Some(AgentSessionId::from("retired")),
        LifecycleSignal::Registered,
    );
    observation.runtime_owner = Some(crate::pane::RuntimeOwner {
        pid: 4242,
        kind: crate::pane::RuntimeOwnerKind::Agent,
        process_start: Some(format!("ns:{retired_ns}:100")),
        ancestors: Vec::new(),
        subject_id: "retired".to_owned(),
    });
    let store = Store::open(fixture.paths.clone(), fixture.runtime.clone()).expect("store");
    store
        .append_event(&crate::EventEnvelope::agent_lifecycle(
            fixture.paths.workspace_id.clone(),
            "rimz-test",
            "claude",
            "SessionStart",
            &observation,
        ))
        .expect("retired owner event");

    // Host room birth stamps workspace.json with the new container's namespace.
    let mut rec = crate::workspace::record::read(&fixture.paths.workspace_record).expect("record");
    rec.host_pid_ns = Some(current_ns.to_owned());
    crate::workspace::record::write(&fixture.paths, &rec).expect("write host record");

    let plan = fixture.inspect(false);
    let candidate_ids: Vec<&str> = plan
        .candidates
        .iter()
        .map(|agent| agent.agent_id.as_str())
        .collect();
    assert_eq!(
        candidate_ids,
        vec!["retired"],
        "host rebirth must recover unended rows whose PID namespace no longer exists"
    );
    assert_eq!(plan.preview().candidate_count, 1);

    // Without host PID-namespace authority (e.g. a private sandbox), the same
    // foreign-tagged owner must stay excluded from recovery candidates.
    let foreign_plan = crate::proc::with_host_pid_ns_authority(false, || fixture.inspect(false));
    assert!(
        foreign_plan.candidates.is_empty(),
        "non-host observer must not treat foreign-namespace rows as dead recovery candidates"
    );
}

#[test]
fn rebirth_replays_stamped_auto_approve_mode_from_launch_event() {
    use crate::agents::PermissionMode::{Auto, AutoApprove};
    use crate::store::event::{AgentLaunchPayload, AgentLaunchState};

    let root = tempfile::tempdir().unwrap();
    let work = root.path().join("work");
    let fixture = Fixture::new(&[("aa-sess", &work, true)]);
    fixture.conversation("aa-sess");

    let claude = crate::ids::AgentKind::new_unchecked("claude");
    let launch_event = crate::EventEnvelope::agent_launched(
        fixture.paths.workspace_id.clone(),
        "rimz-test",
        &claude,
        AgentLaunchPayload {
            agent_id: crate::ids::AgentSessionId::from("aa-sess"),
            launch_id: Some(crate::ids::AgentSessionId::from("aa-sess")),
            system_prompt_digest: None,
            agent_name: "warm-otter".to_owned(),
            agent_name_explicit: false,
            launch: crate::agents::LaunchParams {
                mode: Some(AutoApprove),
                ..Default::default()
            },
            state: AgentLaunchState::Bound,
            run_id: None,
            pane_id: Some(PaneId::from_parts(MuxName::Tmux, "%1")),
            runtime_owner: None,
            worktree_path: Some(work.display().to_string()),
            worktree_branch: None,
            prompt: None,
            description: None,
        },
    );
    Store::open(fixture.paths.clone(), fixture.runtime.clone())
        .unwrap()
        .append_event(&launch_event)
        .unwrap();

    let plan = fixture.inspect_with(&MachineConfig::default(), false);
    assert_eq!(plan.preview().pane_count(), 1);
    let resumed = materialize(plan, RebirthDisposition::RecoverKeep, "rimz-test");
    let argv = &resumed.tabs[0].layout.columns[0].panes[0].argv;
    let payload = argv
        .windows(2)
        .find_map(|pair| (pair[0] == "--request-file").then_some(pair[1].as_str()))
        .unwrap();
    let payload = std::fs::read_to_string(payload).unwrap();
    let request = crate::harness::launch::decode_exec_request(&argv[3], None, &payload).unwrap();
    assert_eq!(request.identity.params.mode, Some(AutoApprove));
    let crate::harness::launch::ExecAction::Resume { extra_args, .. } = &request.action else {
        panic!("expected resume action");
    };
    assert_eq!(
        extra_args,
        &crate::agents::find_definition("claude")
            .unwrap()
            .spec()
            .launch
            .permission_args(Auto)
    );
}

#[test]
fn auto_resume_assist_and_preview_dedupe_repeated_tab_labels() {
    let dir = tempfile::tempdir().expect("worktrees");
    let trunk = dir.path().join("trunk");
    let fixture = Fixture::new(&[("a1", &trunk, true), ("a2", &trunk, true)]);
    let plan = fixture.inspect(false);

    let preview = plan.preview();
    assert_eq!(preview.pane_count(), 2);
    assert_eq!(preview.labels(), ["claude"]);

    let outcome = materialize(plan, RebirthDisposition::RecoverKeep, "rimz-test");
    assert_eq!(
        outcome
            .tabs
            .iter()
            .map(|tab| tab.label.as_str())
            .collect::<Vec<_>>(),
        ["claude", "claude"]
    );
    assert_eq!(
        auto_resume_assists(&fixture),
        vec![(2, vec!["claude".to_owned()])]
    );
}

#[test]
fn rebirth_with_fresh_team_seat_does_not_run_middleware() {
    let root = tempfile::tempdir().unwrap();
    let wt = root.path().join("team-wt");
    let fixture = Fixture::new(&[("planner-sess", &wt, true), ("reviewer-sess", &wt, true)]);
    fixture.conversation("planner-sess");
    fixture.stamp_team("planner-sess", &wt, "duo", "planner", "claude-plan");
    fixture.stamp_team("reviewer-sess", &wt, "duo", "reviewer", "claude-review");
    let store = Store::open(fixture.paths.clone(), fixture.runtime.clone()).unwrap();
    let mut missing =
        AgentLifecycleObservation::new(Some("reviewer-sess".into()), LifecycleSignal::Registered);
    missing.transcript_path = Some(fixture.project.join("missing.jsonl").display().to_string());
    store
        .append_event(&crate::EventEnvelope::agent_lifecycle(
            fixture.paths.workspace_id.clone(),
            "rimz-test",
            "claude",
            "SessionStart",
            &missing,
        ))
        .unwrap();

    let mut machine = team_machine();
    let base_profile = machine.agents.profiles.0["claude-plan"].clone();
    machine
        .agents
        .profiles
        .0
        .insert("claude-review".to_owned(), base_profile);
    machine.agents.teams.0.insert(
        "duo".to_owned(),
        Team {
            keep_warm: None,
            roles: vec![
                RoleBinding {
                    role: "planner".to_owned(),
                    profile: "claude-plan".to_owned(),
                    ..machine.agents.teams.0["forge"].roles[0].clone()
                },
                RoleBinding {
                    role: "reviewer".to_owned(),
                    profile: "claude-review".to_owned(),
                    ..machine.agents.teams.0["forge"].roles[0].clone()
                },
            ],
            leader: Some("planner".to_owned()),
            layout: Some("planner,reviewer".to_owned()),
            ..machine.agents.teams.0["forge"].clone()
        },
    );
    machine.middleware.launch = vec!["nonexistent-rejecting-mw".to_owned()];

    let plan = fixture.inspect_with(&machine, false);
    assert_eq!(plan.preview().pane_count(), 2);
    let resumed = materialize(plan, RebirthDisposition::RecoverKeep, "rimz-test");
    assert_eq!(resumed.tabs.len(), 1);
    assert_eq!(resumed.tabs[0].pane_count(), 2);
    assert_eq!(resumed.team_launches.len(), 1);
    let panes: Vec<_> = resumed.tabs[0]
        .layout
        .columns
        .iter()
        .flat_map(|col| &col.panes)
        .collect();
    let decode = |argv: &[String]| {
        let payload = argv
            .windows(2)
            .find_map(|pair| (pair[0] == "--request-file").then_some(pair[1].as_str()))
            .unwrap();
        crate::harness::launch::decode_exec_request(
            &argv[3],
            None,
            &std::fs::read_to_string(payload).unwrap(),
        )
        .unwrap()
    };
    let resumed_req = decode(&panes[0].argv);
    let fresh_req = decode(&panes[1].argv);
    assert!(
        matches!(&resumed_req.action, crate::harness::launch::ExecAction::Resume { session_id, .. } if session_id == "planner-sess"),
        "{:?}",
        resumed_req.action
    );
    assert!(
        matches!(
            &fresh_req.action,
            crate::harness::launch::ExecAction::Launch { .. }
        ),
        "{:?}",
        fresh_req.action
    );
}

#[test]
fn rebirth_replays_labels_on_flat_and_team_resumes() {
    let root = tempfile::tempdir().unwrap();
    let wt = root.path().join("team-wt");
    let flat_wt = root.path().join("flat-wt");
    let fixture = Fixture::new(&[
        ("planner-sess", &wt, true),
        ("reviewer-sess", &wt, true),
        ("solo-sess", &flat_wt, true),
    ]);
    fixture.conversation("planner-sess");
    fixture.conversation("solo-sess");
    fixture.stamp_team("planner-sess", &wt, "duo", "planner", "claude-plan");
    fixture.stamp_team("reviewer-sess", &wt, "duo", "reviewer", "claude-review");
    let store = Store::open(fixture.paths.clone(), fixture.runtime.clone()).unwrap();
    let team_labels: std::collections::BTreeSet<String> = ["acct:team", "heavy"]
        .into_iter()
        .map(str::to_owned)
        .collect();
    let flat_labels: std::collections::BTreeSet<String> = ["acct:solo", "light"]
        .into_iter()
        .map(str::to_owned)
        .collect();
    let mut team_obs =
        AgentLifecycleObservation::new(Some("planner-sess".into()), LifecycleSignal::Registered);
    team_obs.launch.labels = team_labels.clone();
    store
        .append_event(&crate::EventEnvelope::agent_lifecycle(
            fixture.paths.workspace_id.clone(),
            "rimz-test",
            "claude",
            "SessionStart",
            &team_obs,
        ))
        .unwrap();
    let mut solo_obs =
        AgentLifecycleObservation::new(Some("solo-sess".into()), LifecycleSignal::Registered);
    solo_obs.launch.profile = Some("claude-plan".to_owned());
    solo_obs.launch.labels = flat_labels.clone();
    solo_obs.worktree_path = Some(flat_wt.display().to_string());
    store
        .append_event(&crate::EventEnvelope::agent_lifecycle(
            fixture.paths.workspace_id.clone(),
            "rimz-test",
            "claude",
            "SessionStart",
            &solo_obs,
        ))
        .unwrap();
    let mut missing =
        AgentLifecycleObservation::new(Some("reviewer-sess".into()), LifecycleSignal::Registered);
    missing.transcript_path = Some(fixture.project.join("missing.jsonl").display().to_string());
    store
        .append_event(&crate::EventEnvelope::agent_lifecycle(
            fixture.paths.workspace_id.clone(),
            "rimz-test",
            "claude",
            "SessionStart",
            &missing,
        ))
        .unwrap();

    let mut machine = team_machine();
    let base_profile = machine.agents.profiles.0["claude-plan"].clone();
    machine
        .agents
        .profiles
        .0
        .insert("claude-review".to_owned(), base_profile);
    machine.agents.teams.0.insert(
        "duo".to_owned(),
        Team {
            keep_warm: None,
            roles: vec![
                RoleBinding {
                    role: "planner".to_owned(),
                    profile: "claude-plan".to_owned(),
                    ..machine.agents.teams.0["forge"].roles[0].clone()
                },
                RoleBinding {
                    role: "reviewer".to_owned(),
                    profile: "claude-review".to_owned(),
                    ..machine.agents.teams.0["forge"].roles[0].clone()
                },
            ],
            leader: Some("planner".to_owned()),
            layout: Some("planner,reviewer".to_owned()),
            ..machine.agents.teams.0["forge"].clone()
        },
    );

    let plan = fixture.inspect_with(&machine, false);
    assert_eq!(plan.preview().pane_count(), 3);
    let resumed = materialize(plan, RebirthDisposition::RecoverKeep, "rimz-test");
    let decode = |argv: &[String]| {
        let payload = argv
            .windows(2)
            .find_map(|pair| (pair[0] == "--request-file").then_some(pair[1].as_str()))
            .unwrap();
        crate::harness::launch::decode_exec_request(
            &argv[3],
            None,
            &std::fs::read_to_string(payload).unwrap(),
        )
        .unwrap()
    };
    let requests: Vec<_> = resumed
        .tabs
        .iter()
        .flat_map(|tab| tab.layout.columns.iter())
        .flat_map(|col| col.panes.iter())
        .map(|pane| decode(&pane.argv))
        .collect();
    let planner_req = requests
        .iter()
        .find(|req| {
            matches!(&req.action, crate::harness::launch::ExecAction::Resume { session_id, .. } if session_id == "planner-sess")
        })
        .expect("planner resume request");
    let solo_req = requests
        .iter()
        .find(|req| {
            matches!(&req.action, crate::harness::launch::ExecAction::Resume { session_id, .. } if session_id == "solo-sess")
        })
        .expect("solo resume request");
    let fresh_req = requests
        .iter()
        .find(|req| {
            matches!(
                &req.action,
                crate::harness::launch::ExecAction::Launch { .. }
            )
        })
        .expect("fresh team seat request");
    assert_eq!(planner_req.identity.params.labels, team_labels);
    assert_eq!(solo_req.identity.params.labels, flat_labels);
    assert!(fresh_req.identity.params.labels.is_empty());
}
