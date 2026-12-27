use super::*;

#[test]
fn judgment_warns_and_ignores_project_machine_only_tables() {
    let root = tempfile::tempdir().unwrap();
    std::fs::create_dir(root.path().join(".rimz")).unwrap();
    std::fs::write(
        root.path().join(".rimz/config.toml"),
        "[throttle]\nmax-parallel-agents=1\n[middleware]\nlaunch=['audit']\n[keys.bind.normal]\n'Alt+x'={run='rimz pane zoom'}\n",
    )
    .unwrap();
    let workspace = crate::WorkspaceResolver::resolve(root.path(), None).unwrap();
    let machine = MachineConfig::default();
    let judgment = judge(&machine, &workspace, MuxName::Tmux, false, None).unwrap();
    let setting = root.path().join(".rimz/config.toml").display().to_string();
    for key in ["keys", "middleware", "throttle"] {
        let message = format!(
            "project config ignores machine-only key `{key}`; set it in ~/.rimz/config.toml"
        );
        assert!(
            judgment.skipped.contains(&SkippedSetting {
                setting: setting.clone(),
                message
            }),
            "{:?}",
            judgment.skipped
        );
    }
}

#[test]
fn judgment_warns_about_an_unread_project_key_whatever_the_trust_state() {
    let root = tempfile::tempdir().unwrap();
    std::fs::create_dir(root.path().join(".rimz")).unwrap();
    std::fs::write(
        root.path().join(".rimz/config.toml"),
        "[profilez.typo]\nharness = \"claude\"\n",
    )
    .unwrap();
    let workspace = crate::WorkspaceResolver::resolve(root.path(), None).unwrap();
    let machine = MachineConfig::default();
    let expected = SkippedSetting {
        setting: root.path().join(".rimz/config.toml").display().to_string(),
        message: "project config ignores unknown key `profilez`; remove or rename it".to_owned(),
    };
    let untrusted = judge(&machine, &workspace, MuxName::Tmux, false, None).unwrap();
    crate::trust::grant(root.path()).unwrap();
    let trusted = judge(&machine, &workspace, MuxName::Tmux, false, None).unwrap();
    for judgment in [untrusted, trusted] {
        assert!(
            judgment.skipped.contains(&expected),
            "{:?}",
            judgment.skipped
        );
    }
}

#[test]
fn judgment_retains_each_ignored_key_binding() {
    let root = tempfile::tempdir().unwrap();
    let workspace = crate::WorkspaceResolver::resolve(root.path(), None).unwrap();
    let mut machine = MachineConfig::default();
    let setting = "keys.bind.normal.\"x\"";
    let message = "keys.bind.normal.\"x\": expected a modifier; binding ignored";
    machine
        .notices
        .key_bindings
        .insert(setting.into(), message.into());
    let judgment = judge(&machine, &workspace, MuxName::Tmux, false, None).unwrap();
    assert!(
        judgment.skipped.contains(&SkippedSetting {
            setting: setting.into(),
            message: message.into()
        }),
        "{:?}",
        judgment.skipped
    );
}

#[test]
fn judgment_never_warns_about_stall_nudge_shadowing() {
    let root = tempfile::tempdir().unwrap();
    let workspace = crate::WorkspaceResolver::resolve(root.path(), None).unwrap();
    let warnings =
        [(false, 3_300), (true, 3_299), (true, 3_300), (true, 7_200)].map(|(enabled, window)| {
            let mut machine = MachineConfig::default();
            machine.harness.stall_nudge = enabled;
            machine.agents.attention =
                toml::from_str(&format!("stalled_after_secs = {window}")).unwrap();
            judge(&machine, &workspace, MuxName::Tmux, false, None)
                .unwrap()
                .skipped
                .into_iter()
                .filter(|entry| entry.setting == "harness.stall_nudge")
                .map(|entry| entry.message)
                .collect::<Vec<_>>()
        });
    assert_eq!(warnings.each_ref().map(Vec::len), [0, 0, 0, 0]);
}

#[test]
fn judgment_retains_skipped_loop_task_warning() {
    let root = tempfile::tempdir().unwrap();
    let workspace = crate::WorkspaceResolver::resolve(root.path(), None).unwrap();
    let mut machine = MachineConfig::default();
    let message = "loop task `one` has no `root`; the task does not run".to_owned();
    machine
        .notices
        .skipped_loop_tasks
        .insert("one".into(), message.clone());
    let judgment = judge(&machine, &workspace, MuxName::Tmux, false, None).unwrap();
    let warnings = judgment
        .skipped
        .iter()
        .filter(|entry| entry.setting == "loop.tasks.one")
        .collect::<Vec<_>>();
    assert_eq!(
        warnings,
        vec![&SkippedSetting {
            setting: "loop.tasks.one".into(),
            message
        }]
    );
}

#[test]
fn account_label_warnings_do_not_refuse_the_room_or_drop_accounts() {
    let root = tempfile::tempdir().unwrap();
    let workspace = crate::WorkspaceResolver::resolve(root.path(), None).unwrap();
    for (label, count) in [("", 1), ("work", 0)] {
        let mut machine = MachineConfig::default();
        machine.accounts.codex.insert(
            "team-1".parse().unwrap(),
            crate::config::NamedAccount {
                label: Some(label.to_owned()),
                home: Some(root.path().join("team-1")),
                ..Default::default()
            },
        );
        let judgment = judge(&machine, &workspace, MuxName::Tmux, false, None).unwrap();
        let warnings: Vec<_> = judgment
            .skipped
            .iter()
            .filter(|entry| entry.setting == "accounts.codex.team-1.label")
            .collect();
        assert_eq!(warnings.len(), count, "{warnings:?}");
        if count > 0 {
            let message = &warnings[0].message;
            for text in [
                "accounts.codex.team-1.label",
                "empty",
                "name instead",
                "rimz accounts add codex team-1 --label",
                "--label ''",
            ] {
                assert!(message.contains(text), "{message}");
            }
        }
        assert!(
            crate::agents::LoginCatalog::from_config(&machine.accounts)
                .unwrap()
                .select(
                    &AgentKind::new_unchecked("codex"),
                    &"team-1".parse().unwrap()
                )
                .is_ok()
        );
    }
}

#[test]
fn account_capacity_warnings_surface_at_room_entry_without_refusing_the_room() {
    let root = tempfile::tempdir().unwrap();
    let workspace = crate::WorkspaceResolver::resolve(root.path(), None).unwrap();
    let cases = [
        (
            "non-table capacity",
            "capacity = 'bad'\n",
            "accounts.capacity",
        ),
        (
            "unknown kind",
            "[capacity.nope]\npro = { units = 100 }\n",
            "accounts.capacity.nope",
        ),
        (
            "kind without table",
            "[capacity.copilot]\npro = { units = 100 }\n",
            "accounts.capacity.copilot",
        ),
        (
            "non-table kind entry",
            "[capacity]\ncodex = 160\n",
            "accounts.capacity.codex",
        ),
        (
            "unknown plan key",
            "[capacity.codex]\nbogus = { units = 100 }\n",
            "accounts.capacity.codex.bogus",
        ),
        (
            "non-table plan entry",
            "[capacity.codex]\nplus = 160\n",
            "accounts.capacity.codex.plus",
        ),
        (
            "missing units",
            "[capacity.codex]\nplus = { until = '2026-12-31' }\n",
            "accounts.capacity.codex.plus",
        ),
        (
            "zero units",
            "[capacity.codex]\nplus = { units = 0 }\n",
            "accounts.capacity.codex.plus.units",
        ),
        (
            "negative units",
            "[capacity.codex]\nplus = { units = -5 }\n",
            "accounts.capacity.codex.plus.units",
        ),
        (
            "wrong units type",
            "[capacity.codex]\nplus = { units = '160' }\n",
            "accounts.capacity.codex.plus.units",
        ),
        (
            "unparseable until",
            "[capacity.codex]\nplus = { units = 160, until = '2026-02-30' }\n",
            "accounts.capacity.codex.plus.until",
        ),
        (
            "datetime until",
            "[capacity.codex]\nplus = { units = 160, until = 2026-12-31T00:00:00Z }\n",
            "accounts.capacity.codex.plus.until",
        ),
        (
            "unknown field in entry",
            "[capacity.codex]\nplus = { units = 160, extra = true }\n",
            "accounts.capacity.codex.plus",
        ),
    ];
    let mut results = Vec::new();
    for (name, snippet, _) in cases {
        let machine = MachineConfig {
            accounts: toml::from_str(snippet).unwrap(),
            ..Default::default()
        };
        let judgment = judge(&machine, &workspace, MuxName::Tmux, false, None).unwrap();
        let settings: Vec<_> = judgment
            .skipped
            .iter()
            .filter(|entry| entry.setting.starts_with("accounts.capacity"))
            .map(|entry| entry.setting.clone())
            .collect();
        results.push((name, settings));
    }
    let expected: Vec<_> = cases
        .iter()
        .map(|(name, _, expected_setting)| (*name, vec![(*expected_setting).to_owned()]))
        .collect();
    assert_eq!(results, expected);
}

#[test]
fn launch_middleware_warnings_surface_at_room_entry_without_refusing_the_room() {
    let project = tempfile::tempdir().unwrap();
    let config_root = tempfile::tempdir().unwrap();
    let mw_dir = config_root.path().join("middleware");
    std::fs::create_dir_all(&mw_dir).unwrap();
    std::fs::write(
        mw_dir.join("ok.js"),
        "export default function () { throw new Error('must not evaluate at room entry'); }\n",
    )
    .unwrap();
    std::fs::write(mw_dir.join("bad_syntax.js"), "export default ( => {}\n").unwrap();
    let workspace = crate::WorkspaceResolver::resolve(project.path(), None).unwrap();
    let run = |machine: &MachineConfig| {
        judge_with_config_root(
            machine,
            &workspace,
            config_root.path(),
            MuxName::Tmux,
            false,
            None,
        )
        .unwrap()
        .skipped
        .into_iter()
        .filter(|entry| entry.setting.starts_with("middleware.launch"))
        .collect::<Vec<_>>()
    };

    let empty_machine = MachineConfig::default();
    assert!(
        run(&empty_machine).is_empty(),
        "empty chain adds no middleware warnings"
    );

    let mut ok_machine = MachineConfig::default();
    ok_machine.middleware.launch = vec!["ok".to_owned()];
    assert!(
        run(&ok_machine).is_empty(),
        "healthy chain loads without evaluating and adds no warnings"
    );

    let mut unreadable_machine = MachineConfig::default();
    unreadable_machine.middleware.launch = vec!["missing".to_owned()];
    unreadable_machine
        .notices
        .unreadable_files
        .insert(MachineConfig::config_path(), "parse error".to_owned());
    assert!(
        unreadable_machine
            .require_readable_core_for_launch()
            .is_err()
    );
    assert!(
        run(&unreadable_machine).is_empty(),
        "unreadable core config skips middleware load warnings"
    );

    let mut missing_machine = MachineConfig::default();
    missing_machine.middleware.launch = vec!["missing".to_owned()];
    let missing_warnings = run(&missing_machine);
    assert_eq!(missing_warnings.len(), 1, "{missing_warnings:?}");
    assert_eq!(missing_warnings[0].setting, "middleware.launch.missing");
    for fragment in [
        "missing",
        "middleware/missing.js",
        "file does not exist",
        "launches refuse until it loads",
        "enabled chain: missing",
        "[middleware] launch",
        "config.toml",
    ] {
        assert!(
            missing_warnings[0].message.contains(fragment),
            "missing `{fragment}` in {:?}",
            missing_warnings[0].message
        );
    }

    let mut broken_machine = MachineConfig::default();
    broken_machine.middleware.launch = vec!["bad_syntax".to_owned()];
    let broken_warnings = run(&broken_machine);
    assert_eq!(broken_warnings.len(), 1, "{broken_warnings:?}");
    assert_eq!(broken_warnings[0].setting, "middleware.launch.bad_syntax");
    for fragment in [
        "bad_syntax",
        "middleware/bad_syntax.js",
        "line 1:",
        "launches refuse until it loads",
        "enabled chain: bad_syntax",
        "[middleware] launch",
        "config.toml",
    ] {
        assert!(
            broken_warnings[0].message.contains(fragment),
            "missing `{fragment}` in {:?}",
            broken_warnings[0].message
        );
    }

    let mut multi_machine = MachineConfig::default();
    multi_machine.middleware.launch = vec![
        "ok".to_owned(),
        "missing".to_owned(),
        "bad_syntax".to_owned(),
    ];
    let multi_warnings = run(&multi_machine);
    let settings: Vec<&str> = multi_warnings
        .iter()
        .map(|entry| entry.setting.as_str())
        .collect();
    assert_eq!(
        settings,
        vec!["middleware.launch.missing", "middleware.launch.bad_syntax"],
        "{multi_warnings:?}"
    );
    for warning in &multi_warnings {
        assert!(
            warning
                .message
                .contains("enabled chain: ok, missing, bad_syntax"),
            "{:?}",
            warning.message
        );
    }

    let state_root = tempfile::tempdir().unwrap();
    let state =
        crate::StatePaths::for_project_root_under(&workspace.project_root, state_root.path())
            .unwrap();
    let runtime = crate::RuntimePaths::for_state_under(&state, state_root.path());
    let store = crate::Store::open(state.clone(), runtime).unwrap();
    store
        .set_skipped_settings(&workspace, multi_warnings.clone())
        .unwrap();
    let persisted = crate::workspace::record::read_optional(&state.workspace_record)
        .unwrap()
        .expect("workspace record must exist");
    assert_eq!(persisted.skipped, multi_warnings);
    let sidebar_summary = crate::store::snapshot::SkippedSettings::of(&persisted.skipped)
        .expect("sidebar must surface both failing stems");
    assert_eq!(sidebar_summary.count, 2);
}

#[test]
fn failed_account_never_prepares_remote_control() {
    let root = tempfile::tempdir().unwrap();
    let home = root.path().join("missing-account");
    let workspace = crate::WorkspaceResolver::resolve(root.path(), None).unwrap();
    let machine = MachineConfig {
        accounts: toml::from_str(&format!(
            "[claude.work]\nhome = '{}'\n[use]\nclaude = 'work'\n",
            home.display()
        ))
        .unwrap(),
        remote_control: toml::from_str("claude = true\n").unwrap(),
        ..Default::default()
    };
    let judgment = judge(&machine, &workspace, MuxName::Tmux, false, None).unwrap();
    assert!(
        !home.exists(),
        "judgment must not create a failed account's home"
    );
    let message = |setting: &str| {
        judgment
            .skipped
            .iter()
            .find(|entry| entry.setting == setting)
            .map(|entry| entry.message.as_str())
            .unwrap_or_else(|| panic!("missing {setting}"))
    };
    let account = message("accounts.claude.work");
    let waiver = message("remote_control.claude");
    assert!(waiver.contains("see accounts.claude.work"), "{waiver}");
    assert!(
        waiver.contains("rimz config set remote_control.claude false"),
        "{waiver}"
    );
    assert!(!waiver.contains(account), "{waiver}");
    assert!(
        judgment
            .remote_control_off
            .contains(&AgentKind::new_unchecked("claude"))
    );
}

#[test]
fn judgment_warns_about_invalid_subagents_linger() {
    let root = tempfile::tempdir().unwrap();
    let workspace = crate::WorkspaceResolver::resolve(root.path(), None).unwrap();
    let mut machine = MachineConfig::default();
    machine.agents.subagents.linger = "30s".to_owned();
    let judgment = judge(&machine, &workspace, MuxName::Tmux, false, None).unwrap();
    assert!(
        judgment
            .skipped
            .iter()
            .any(|entry| entry.setting == "agents.subagents.linger"
                && entry.message.contains("at least 1m")),
        "{:?}",
        judgment.skipped
    );
}

#[test]
fn judgment_warns_about_invalid_auto_approve_delay() {
    let root = tempfile::tempdir().unwrap();
    let workspace = crate::WorkspaceResolver::resolve(root.path(), None).unwrap();
    let default_machine = MachineConfig::default();
    let default_judgment = judge(&default_machine, &workspace, MuxName::Tmux, false, None).unwrap();
    assert!(
        !default_judgment
            .skipped
            .iter()
            .any(|entry| entry.setting == "agents.auto-approve-delay"),
        "{:?}",
        default_judgment.skipped
    );

    for (raw, expected_reason) in [("2m", "must be at least 3m"), ("soon", "unknown duration")] {
        let mut machine = MachineConfig::default();
        machine.agents.auto_approve_delay = raw.to_owned();
        let judgment = judge(&machine, &workspace, MuxName::Tmux, false, None).unwrap();
        assert!(
            judgment.skipped.iter().any(|entry| {
                entry.setting == "agents.auto-approve-delay"
                    && entry.message.contains(expected_reason)
                    && entry
                        .message
                        .contains("rimz config set agents.auto-approve-delay 5m")
            }),
            "{raw:?}: {:?}",
            judgment.skipped
        );
    }
}

#[test]
fn judgment_warns_about_out_of_range_tmux_options() {
    let root = tempfile::tempdir().unwrap();
    let workspace = crate::WorkspaceResolver::resolve(root.path(), None).unwrap();
    let machine = MachineConfig {
        tmux: toml::from_str("history_limit = 4294967295\nescape_time_ms = 3000000000\n").unwrap(),
        ..Default::default()
    };
    let judgment = judge(&machine, &workspace, MuxName::Tmux, false, None).unwrap();
    for key in ["tmux.history_limit", "tmux.escape_time_ms"] {
        assert!(
            judgment.skipped.iter().any(|entry| entry.setting == key),
            "missing {key}"
        );
    }
}

#[test]
fn judgment_warns_about_an_uninstalled_mux_default() {
    if std::env::var_os("RIMZ_TEST_JUDGMENT_NO_MUX").is_none() {
        let output = std::process::Command::new(std::env::current_exe().unwrap())
            .args([
                "--exact",
                "room::judgment::tests::judgment_warns_about_an_uninstalled_mux_default",
                "--nocapture",
            ])
            .env("PATH", "/no-rimz-test-binaries")
            .env("RIMZ_TEST_JUDGMENT_NO_MUX", "1")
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
    let workspace = crate::WorkspaceResolver::resolve(root.path(), None).unwrap();
    let mut machine = MachineConfig::default();
    machine.mux.default = Some(MuxName::Zellij);
    let judgment = judge(&machine, &workspace, MuxName::Tmux, false, None).unwrap();
    assert!(judgment.skipped.iter().any(
        |entry| entry.setting == "mux.default" && entry.message.contains("this room uses tmux")
    ));
}

#[test]
fn judgment_warns_for_shared_account_budget_and_subscription_month_cap() {
    if std::env::var_os("RIMZ_TEST_JUDGMENT_BUDGET_HOME").is_none() {
        let home = tempfile::tempdir().unwrap();
        let output = std::process::Command::new(std::env::current_exe().unwrap())
            .args([
                "--exact",
                "room::judgment::tests::judgment_warns_for_shared_account_budget_and_subscription_month_cap",
                "--nocapture",
            ])
            .env("RIMZ_UNIT_TEST_RIMZ_HOME", home.path())
            .env("RIMZ_TEST_JUDGMENT_BUDGET_HOME", "1")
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
    let workspace = crate::WorkspaceResolver::resolve(root.path(), None).unwrap();
    let machine = MachineConfig {
        accounts: toml::from_str(
            "[budget]\nclaude = '10/month'\n[claude.work]\nbudget = '5/day'\n",
        )
        .unwrap(),
        ..Default::default()
    };
    let state = crate::StatePaths::for_project_root(&workspace.project_root).unwrap();
    let runtime = crate::RuntimePaths::for_state(&state).unwrap();
    let record = crate::agents::account::ProviderRecord {
        consecutive_failures: 0,
        probed_at_ms: 0,
        version_probed_at_ms: None,
        ok: true,
        inputs_stamp: None,
        account: Some(crate::agents::AgentAccount {
            metered: Some(true),
            ..Default::default()
        }),
        login: None,
        probe_error: None,
        profile: None,
        login_at_ms: None,
        stamps: Default::default(),
        live_credentials: Default::default(),
    };
    crate::disk::atomic::write_temp_then_rename_cache(
        &runtime.shared_accounts_path(),
        &crate::agents::account::AccountsCache {
            logins: [("claude@default".parse().unwrap(), record)].into(),
        },
    )
    .unwrap();
    let judgment = judge(&machine, &workspace, MuxName::Tmux, false, None).unwrap();
    let warnings: BTreeMap<_, _> = judgment
        .skipped
        .iter()
        .map(|entry| (entry.setting.as_str(), entry.message.as_str()))
        .collect();
    assert!(
        warnings
            .get("accounts.claude.work.budget")
            .is_some_and(|text| text.contains("history = \"standalone\"")
                && text.contains("claude@default")
                && text.contains("[accounts.budget].claude")),
        "{warnings:?}"
    );
    assert!(
        warnings
            .get("accounts.budget.claude")
            .is_some_and(|text| text.contains("claude@default")
                && text.contains("subscription")
                && text.contains("API-key billing only")
                && text.contains("will never park")
                && text.contains("extra-usage limit")),
        "{warnings:?}"
    );
}

#[test]
fn judgment_names_a_bare_shell_missing_from_path() {
    let root = tempfile::tempdir().unwrap();
    let workspace = crate::WorkspaceResolver::resolve(root.path(), None).unwrap();
    let mut machine = MachineConfig::default();
    machine.agents.shell = Some("rimz-test-shell-not-installed".into());
    let judgment = judge(&machine, &workspace, MuxName::Tmux, false, None).unwrap();
    let warning = judgment
        .skipped
        .iter()
        .find(|entry| entry.setting == "agents.shell")
        .unwrap();
    assert!(
        warning.message.contains("is not on PATH"),
        "{}",
        warning.message
    );
    assert!(
        warning
            .message
            .contains("rimz config set agents.shell bash"),
        "{}",
        warning.message
    );
}

#[test]
fn judgment_names_independent_shell_budget_and_schedule_problems() {
    let root = tempfile::tempdir().unwrap();
    let workspace = crate::WorkspaceResolver::resolve(root.path(), None).unwrap();
    let mut machine = MachineConfig::default();
    machine.agents.shell = Some(root.path().join("missing/bash"));
    machine.accounts = toml::from_str("[budget]\ncopilot = '10/day'\n").unwrap();
    machine.agents.hibernate.after = "bad".to_owned();
    let judgment = judge(&machine, &workspace, MuxName::Tmux, false, None).unwrap();
    let settings: BTreeSet<_> = judgment
        .skipped
        .iter()
        .map(|entry| entry.setting.as_str())
        .collect();
    for setting in [
        "agents.shell",
        "accounts.budget.copilot",
        "agents.hibernate.after",
    ] {
        assert!(
            settings.contains(setting),
            "missing {setting}: {settings:?}"
        );
    }
}
use std::path::PathBuf;

#[test]
fn judgment_warns_on_invalid_hibernate_after_without_failing_room() {
    let root = tempfile::tempdir().unwrap();
    let workspace = crate::WorkspaceResolver::resolve(root.path(), None).unwrap();
    let mut machine = MachineConfig::default();
    machine.agents.hibernate.after = "31d".to_owned();
    let judgment = judge(&machine, &workspace, MuxName::Tmux, false, None).unwrap();
    let warning = judgment
        .skipped
        .iter()
        .find(|entry| entry.setting == "agents.hibernate.after")
        .expect("invalid after must warn at room entry");
    assert!(
        warning.message.contains("agents.hibernate.after"),
        "{}",
        warning.message
    );
}

#[test]
fn broken_config_notice_is_one_line_and_names_the_fallback() {
    let err = crate::config::MachineConfig::parse_text(
        std::path::Path::new("/tmp/theme.toml"),
        "[theme.display]\nmax_cols = 64\nmax_cols = 72\n",
        std::path::Path::new("/tmp/missing-agents-home"),
    )
    .expect_err("duplicate key fails");

    let notice = broken_config_notice(&err);

    assert_eq!(
        notice.lines().count(),
        1,
        "notice stays on one line: {notice}"
    );
    assert!(
        notice.contains("/tmp/theme.toml is unparseable"),
        "{notice}"
    );
    assert!(notice.contains("line 3"), "{notice}");
    assert!(
        notice.contains("`max_cols` is defined more than once"),
        "{notice}"
    );
    assert!(notice.contains("built-in defaults apply"), "{notice}");
}

#[test]
fn theme_notice_preserves_the_effective_palette_without_dropping_other_settings() {
    let message = "unknown sidebar theme scheme `missing`; the sidebar keeps the inline `[colors]` palette until it is fixed";
    let err = crate::config::ConfigErr::Theme {
        path: "/tmp/theme.toml".into(),
        message: message.to_owned(),
    };
    assert_eq!(
        broken_config_notice(&err),
        format!("/tmp/theme.toml: {message}")
    );
}

#[test]
fn definition_summary_groups_causes_and_deduplicates_team_roles() {
    let home = PathBuf::from("/home/tester");
    let agents_home = home.join(".rimz");
    let missing = DefinitionCause::MissingSkill {
        skill: "rimz-lsp".parse().unwrap(),
        roots: vec![home.join(".claude/skills"), agents_home.join("skills")],
    };
    let failed = DefinitionCause::DependsOnFailed {
        name: "finder".to_owned(),
        subagent: false,
    };
    let names = [
        "agents/coder",
        "agents/planner",
        "subagents/finder",
        "subagents/newcomer",
        "subagents/surveyor",
    ];
    let mut errors: Vec<_> = names
        .iter()
        .map(|name| DefinitionErr {
            path: agents_home.join(format!("{name}.md")),
            message: "detail".to_owned(),
            cause: missing.clone(),
        })
        .collect();
    for name in ["agents/astra", "agents/reviewer", "teams/x", "teams/x"] {
        errors.push(DefinitionErr {
            path: agents_home.join(format!("{name}.md")),
            message: "detail".to_owned(),
            cause: failed.clone(),
        });
    }
    let lines = definition_summary(
        &errors.iter().collect::<Vec<_>>(),
        &agents_home,
        Some("/home/tester"),
    );
    assert_eq!(lines.len(), 3, "{lines:?}");
    assert!(lines[0].starts_with("5 definitions"));
    assert!(lines[0].contains("'rimz-lsp'"));
    assert!(lines[0].contains("~/.claude/skills or ~/.rimz/skills"));
    for name in names {
        assert!(lines[0].contains(name));
    }
    assert!(lines[1].starts_with("3 definitions"));
    assert_eq!(lines[1].matches("teams/x").count(), 1);
    assert!(lines[2].contains("rimz agents validate"));
    assert!(
        lines
            .iter()
            .all(|line| line.len() <= 210 && !line.contains(&home.display().to_string())),
        "{lines:?}"
    );
}

#[test]
fn definition_summary_caps_names_and_handles_other_errors() {
    let home = PathBuf::from("/definitions");
    let mut errors: Vec<_> = (0..9)
        .rev()
        .map(|n| DefinitionErr {
            path: home.join(format!("agents/a{n}.md")),
            message: "detail".to_owned(),
            cause: DefinitionCause::MissingSkill {
                skill: "one".parse().unwrap(),
                roots: vec![home.join("skills")],
            },
        })
        .collect();
    errors.push(DefinitionErr {
        path: PathBuf::from("/outside/bad.md"),
        message: "detail".to_owned(),
        cause: DefinitionCause::Invalid,
    });
    let lines = definition_summary(&errors.iter().collect::<Vec<_>>(), &home, None);
    assert_eq!(lines.len(), 3);
    assert!(lines[0].starts_with("9 definitions"));
    assert!(
        lines[0]
            .ends_with("agents/a0, agents/a1, agents/a2, agents/a3, agents/a4, agents/a5, +3 more")
    );
    assert!(lines[1].starts_with("1 definition"));
    assert!(lines[1].ends_with("/outside/bad.md"));
    assert!(definition_summary(&[], &home, None).is_empty());
}

#[test]
fn definition_summary_escapes_a_pack_file_name_in_every_group() {
    let home = PathBuf::from("/definitions");
    let causes = [
        DefinitionCause::Invalid,
        DefinitionCause::DependsOnFailed {
            name: "worker".to_owned(),
            subagent: false,
        },
        DefinitionCause::MissingSkill {
            skill: "one".parse().unwrap(),
            roots: vec![home.join("skills")],
        },
    ];
    let errors: Vec<_> = causes
        .into_iter()
        .zip([
            "/packs/crew/agents/x\ny.md",
            "/definitions/agents/x\ny.md",
            "/packs/crew/agents/x\ny.md",
        ])
        .map(|(cause, path)| DefinitionErr {
            path: PathBuf::from(path),
            message: "detail".to_owned(),
            cause,
        })
        .collect();
    let lines = definition_summary(&errors.iter().collect::<Vec<_>>(), &home, None);
    assert_eq!(lines.len(), 4, "{lines:?}");
    for line in &lines[..3] {
        assert!(!line.contains('\n'), "{lines:?}");
        assert!(line.contains(r"x\ny"), "{lines:?}");
    }
}

#[test]
fn definition_summary_unions_roots_per_skill() {
    let home = PathBuf::from("/definitions");
    let errors: Vec<_> = [("one", "/a"), ("one", "/b"), ("two", "/a")]
        .into_iter()
        .map(|(skill, root)| DefinitionErr {
            path: home.join("agents/same.md"),
            message: "detail".to_owned(),
            cause: DefinitionCause::MissingSkill {
                skill: skill.parse().unwrap(),
                roots: vec![PathBuf::from(root)],
            },
        })
        .collect();
    let lines = definition_summary(&errors.iter().collect::<Vec<_>>(), &home, None);
    assert_eq!(lines.len(), 3);
    assert!(lines[0].starts_with("1 definition"));
    assert!(lines[0].contains("'one'") && lines[0].contains("/a or /b"));
    assert!(lines[1].contains("'two'"));
}

#[test]
fn judgment_warns_on_failed_project_definition_rows() {
    let home = tempfile::tempdir().unwrap();
    let project = tempfile::tempdir().unwrap();
    std::fs::create_dir_all(project.path().join(".rimz/agents")).unwrap();
    std::fs::write(
        project.path().join(".rimz/agents/broken.md"),
        "---\nharness: claude\n---\n",
    )
    .unwrap();
    crate::trust::grant_with_roots(project.path(), home.path()).unwrap();
    let machine =
        MachineConfig::parse_text(&home.path().join("config.toml"), "", home.path()).unwrap();
    let workspace = crate::WorkspaceResolver::resolve(project.path(), None).unwrap();
    let judgment = judge_with_config_root(
        &machine,
        &workspace,
        home.path(),
        MuxName::Tmux,
        false,
        None,
    )
    .unwrap();
    let broken_path = project
        .path()
        .join(".rimz/agents/broken.md")
        .display()
        .to_string();
    assert!(
        judgment.skipped.iter().any(|entry| {
            entry.setting == broken_path
                && entry.message.contains("description")
                && !entry.message.starts_with(&broken_path)
        }),
        "{:?}",
        judgment.skipped
    );

    let project_config = project
        .path()
        .join(".rimz/config.toml")
        .display()
        .to_string();
    std::fs::write(
        project.path().join(".rimz/config.toml"),
        "[tiers]\nsenior = [\"claude\"]\n",
    )
    .unwrap();
    let judgment = judge_with_config_root(
        &machine,
        &workspace,
        home.path(),
        MuxName::Tmux,
        false,
        None,
    )
    .unwrap();
    assert!(
        judgment
            .skipped
            .iter()
            .any(|entry| entry.setting == project_config && entry.message.contains("tiers")),
        "project load error must surface in room judgment warnings: {:?}",
        judgment.skipped
    );
}

#[test]
fn judgment_attributes_broken_repo_workflow_embedded_definition_to_workflow_file() {
    let home = tempfile::tempdir().unwrap();
    let project = tempfile::tempdir().unwrap();
    let broken_path = project.path().join(".rimz/workflows/ship/agents/broken.md");
    std::fs::create_dir_all(broken_path.parent().unwrap()).unwrap();
    std::fs::write(project.path().join(".rimz/workflows/ship/workflow.js"), "").unwrap();
    std::fs::write(
        &broken_path,
        "---\ndescription: Broken\nextends: nonexistent_parent\n---\nBroken.\n",
    )
    .unwrap();
    crate::trust::grant_with_roots(project.path(), home.path()).unwrap();
    let machine =
        MachineConfig::parse_text(&home.path().join("config.toml"), "", home.path()).unwrap();
    let workspace = crate::WorkspaceResolver::resolve(project.path(), None).unwrap();
    let judgment = judge_with_config_root(
        &machine,
        &workspace,
        home.path(),
        MuxName::Tmux,
        false,
        None,
    )
    .unwrap();
    let broken_setting = broken_path.display().to_string();
    let project_config = project
        .path()
        .join(".rimz/config.toml")
        .display()
        .to_string();
    assert!(
        judgment.skipped.iter().any(|entry| {
            entry.setting == broken_setting
                && entry.message.contains("nonexistent_parent")
                && !entry.message.starts_with(&broken_setting)
        }),
        "{:?}",
        judgment.skipped
    );
    assert!(
        judgment
            .skipped
            .iter()
            .all(|entry| entry.setting != project_config),
        "{:?}",
        judgment.skipped
    );
}

#[test]
fn judgment_attributes_broken_repo_workflow_definition_when_path_contains_colon_space() {
    let home = tempfile::tempdir().unwrap();
    let parent = tempfile::tempdir().unwrap();
    let project = parent.path().join("my: project");
    let broken_path = project.join(".rimz/workflows/ship/agents/broken.md");
    std::fs::create_dir_all(broken_path.parent().unwrap()).unwrap();
    std::fs::write(project.join(".rimz/workflows/ship/workflow.js"), "").unwrap();
    std::fs::write(
        &broken_path,
        "---\ndescription: Broken\nextends: nonexistent_parent\n---\nBroken.\n",
    )
    .unwrap();
    crate::trust::grant_with_roots(&project, home.path()).unwrap();
    let machine =
        MachineConfig::parse_text(&home.path().join("config.toml"), "", home.path()).unwrap();
    let workspace = crate::WorkspaceResolver::resolve(&project, None).unwrap();
    let judgment = judge_with_config_root(
        &machine,
        &workspace,
        home.path(),
        MuxName::Tmux,
        false,
        None,
    )
    .unwrap();
    let broken_setting = broken_path.display().to_string();
    assert!(
        judgment.skipped.iter().any(|entry| {
            entry.setting == broken_setting
                && entry.message == "follows unknown profile 'nonexistent_parent'"
        }),
        "path containing `: ` must not split into a truncated setting: {:?}",
        judgment.skipped
    );
}

#[cfg(unix)]
#[test]
fn judgment_reports_unreadable_repo_definition_and_workflow_paths_across_trust_states() {
    let home = tempfile::tempdir().unwrap();
    let project = tempfile::tempdir().unwrap();
    let ship_dir = project.path().join(".rimz/workflows/ship");
    std::fs::create_dir_all(&ship_dir).unwrap();
    std::os::unix::fs::symlink("workflow.js", ship_dir.join("workflow.js")).unwrap();

    let machine =
        MachineConfig::parse_text(&home.path().join("config.toml"), "", home.path()).unwrap();
    let workspace = crate::WorkspaceResolver::resolve(project.path(), None).unwrap();
    let wf_setting = ship_dir.display().to_string();

    let untrusted = judge_with_config_root(
        &machine,
        &workspace,
        home.path(),
        MuxName::Tmux,
        false,
        None,
    )
    .unwrap();
    assert_eq!(
        untrusted
            .skipped
            .iter()
            .filter(|entry| entry.setting == wf_setting && entry.message.contains("ship"))
            .count(),
        1,
        "{:?}",
        untrusted.skipped
    );

    crate::trust::grant_with_roots(project.path(), home.path()).unwrap();
    let trusted = judge_with_config_root(
        &machine,
        &workspace,
        home.path(),
        MuxName::Tmux,
        false,
        None,
    )
    .unwrap();
    assert_eq!(
        trusted
            .skipped
            .iter()
            .filter(|entry| entry.setting == wf_setting && entry.message.contains("ship"))
            .count(),
        1,
        "{:?}",
        trusted.skipped
    );
}

#[test]
fn judgment_reports_invalid_worktree_hooks_without_claiming_default_fallback() {
    if std::env::var_os("RIMZ_TEST_JUDGMENT_WORKTREE_HOOKS").is_none() {
        let home = tempfile::tempdir().unwrap();
        let output = std::process::Command::new(std::env::current_exe().unwrap())
            .args([
                "--exact",
                "room::judgment::tests::judgment_reports_invalid_worktree_hooks_without_claiming_default_fallback",
                "--nocapture",
            ])
            .env("RIMZ_UNIT_TEST_RIMZ_HOME", home.path())
            .env("RIMZ_TEST_JUDGMENT_WORKTREE_HOOKS", "1")
            .output()
            .unwrap();
        let stdout = String::from_utf8_lossy(&output.stdout);
        assert!(
            output.status.success() && stdout.contains("1 passed"),
            "{stdout}{}",
            String::from_utf8_lossy(&output.stderr)
        );
        return;
    }

    let core_path = MachineConfig::config_path();
    std::fs::create_dir_all(core_path.parent().unwrap()).unwrap();
    std::fs::write(&core_path, "[agents.worktree.hooks]\ncreated = ''\n").unwrap();

    let project = tempfile::tempdir().unwrap();
    let workspace = crate::WorkspaceResolver::resolve(project.path(), None).unwrap();
    let machine = MachineConfig::load_lenient();
    let judgment = judge(&machine, &workspace, MuxName::Tmux, false, None).unwrap();
    let entry = judgment
        .skipped
        .iter()
        .find(|entry| entry.setting == "agents.worktree.hooks")
        .unwrap_or_else(|| panic!("expected worktree hooks notice: {:?}", judgment.skipped));
    assert!(
        entry.message.contains("agents.worktree.hooks.created"),
        "{entry:?}"
    );
    assert!(
        !entry.message.contains("built-in defaults apply"),
        "{entry:?}"
    );
}

#[cfg(unix)]
#[test]
fn judgment_prepares_hosts_before_every_start_gate_probe() {
    use std::os::unix::fs::PermissionsExt;

    let Ok(root_dir) = std::env::var("RIMZ_TEST_JUDGMENT_PREPARE_ROOT") else {
        let home = tempfile::tempdir().unwrap();
        let root = tempfile::tempdir().unwrap();
        let bin = root.path().join("bin");
        std::fs::create_dir_all(&bin).unwrap();
        let claude_bin = bin.join("claude");
        let strip_flag = root.path().join("strip-once");
        let unseeded_src = root.path().join("unseeded.json");
        let global_cfg = root.path().join(".claude.json");
        std::fs::write(
            &claude_bin,
            format!(
                concat!(
                    "#!/bin/sh\n",
                    "if [ \"$1\" = \"--version\" ]; then\n",
                    "  if [ -e '{}' ]; then\n",
                    "    rm -f '{}'\n",
                    "    cp '{}' '{}'\n",
                    "  fi\n",
                    "  echo '2.1.215 (Claude Code)'\n",
                    "fi\n",
                ),
                strip_flag.display(),
                strip_flag.display(),
                unseeded_src.display(),
                global_cfg.display(),
            ),
        )
        .unwrap();
        std::fs::set_permissions(&claude_bin, std::fs::Permissions::from_mode(0o755)).unwrap();
        let path = format!(
            "{}:{}",
            bin.display(),
            std::env::var("PATH").unwrap_or_default()
        );
        let output = std::process::Command::new(std::env::current_exe().unwrap())
            .args([
                "--exact",
                "room::judgment::tests::judgment_prepares_hosts_before_every_start_gate_probe",
                "--nocapture",
            ])
            .env_clear()
            .env("RIMZ_UNIT_TEST_RIMZ_HOME", home.path())
            .env("RIMZ_UNIT_TEST_XDG_RUNTIME_DIR", root.path())
            .env("HOME", root.path())
            .env("TMPDIR", root.path())
            .env("PATH", &path)
            .env("RIMZ_TEST_JUDGMENT_PREPARE_ROOT", root.path())
            .output()
            .unwrap();
        let stdout = String::from_utf8_lossy(&output.stdout);
        assert!(
            output.status.success() && stdout.contains("1 passed"),
            "{stdout}{}",
            String::from_utf8_lossy(&output.stderr)
        );
        return;
    };

    let root = PathBuf::from(root_dir);
    let project = root.join("project");
    std::fs::create_dir_all(&project).unwrap();
    let canonical = project.canonicalize().unwrap();
    let workspace = crate::WorkspaceResolver::resolve(&project, None).unwrap();

    let unseeded_body = serde_json::to_string(&serde_json::json!({
        "projects": {
            canonical.to_string_lossy().as_ref(): { "hasTrustDialogAccepted": true }
        }
    }))
    .unwrap();
    let global_cfg = root.join(".claude.json");
    let unseeded_src = root.join("unseeded.json");
    let strip_flag = root.join("strip-once");
    std::fs::write(&unseeded_src, &unseeded_body).unwrap();
    std::fs::write(&global_cfg, &unseeded_body).unwrap();
    std::fs::write(&strip_flag, b"").unwrap();
    let missing_codex = root.join("missing-codex");
    let loop_machine = MachineConfig {
        accounts: toml::from_str(&format!(
            "[codex.broken]\nhome = '{}'\n[use]\ncodex = 'broken'\n",
            missing_codex.display()
        ))
        .unwrap(),
        remote_control: toml::from_str("claude = true\ncodex = true\n").unwrap(),
        ..Default::default()
    };
    let looped = judge(&loop_machine, &workspace, MuxName::Tmux, false, None).unwrap();
    assert!(
        !strip_flag.exists(),
        "first iteration must have probed claude and stripped consent"
    );
    assert_eq!(
        looped.remote_control_off,
        BTreeSet::from([AgentKind::new_unchecked("codex")]),
        "second loop iteration must re-prepare claude before probing: skipped={:?}",
        looped.skipped
    );
    assert!(
        looped.readiness.claude_host_argv().is_some(),
        "second loop iteration must leave claude ready: {:?}",
        looped.readiness
    );

    std::fs::write(&global_cfg, &unseeded_body).unwrap();
    let single_machine = MachineConfig {
        remote_control: toml::from_str("claude = true\ncodex = false\n").unwrap(),
        ..Default::default()
    };
    let single = judge(&single_machine, &workspace, MuxName::Tmux, false, None).unwrap();
    assert!(
        single.remote_control_off.is_empty(),
        "prepare must seed consent before the probe reads it: off={:?} skipped={:?}",
        single.remote_control_off,
        single.skipped
    );
    assert!(
        single.readiness.claude_host_argv().is_some(),
        "prepared Claude host must be ready: {:?}",
        single.readiness
    );
    assert!(
        std::fs::read_to_string(&global_cfg)
            .unwrap()
            .contains("\"remoteDialogSeen\": true"),
        "prepare must write remoteDialogSeen"
    );
}

#[test]
fn judgment_second_probe_for_live_room_does_not_prepare() {
    let Ok(home_dir) = std::env::var("RIMZ_TEST_JUDGMENT_SECOND_PROBE_HOME") else {
        let rimz_home = tempfile::tempdir().unwrap();
        let user_home = tempfile::tempdir().unwrap();
        let output = std::process::Command::new(std::env::current_exe().unwrap())
            .args([
                "--exact",
                "room::judgment::tests::judgment_second_probe_for_live_room_does_not_prepare",
                "--nocapture",
            ])
            .env_clear()
            .env("RIMZ_UNIT_TEST_RIMZ_HOME", rimz_home.path())
            .env("RIMZ_UNIT_TEST_XDG_RUNTIME_DIR", user_home.path())
            .env("HOME", user_home.path())
            .env("TMPDIR", user_home.path())
            .env("PATH", "/no-rimz-test-binaries")
            .env("RIMZ_TEST_JUDGMENT_SECOND_PROBE_HOME", user_home.path())
            .output()
            .unwrap();
        let stdout = String::from_utf8_lossy(&output.stdout);
        assert!(
            output.status.success() && stdout.contains("1 passed"),
            "{stdout}{}",
            String::from_utf8_lossy(&output.stderr)
        );
        return;
    };

    let root = tempfile::tempdir().unwrap();
    let project = root.path().join("project");
    std::fs::create_dir_all(&project).unwrap();
    let workspace = crate::WorkspaceResolver::resolve(&project, None).unwrap();

    std::fs::write(
        PathBuf::from(home_dir).join(".claude.json"),
        "{\n  \"remoteDialogSeen\": false\n}\n",
    )
    .unwrap();

    let state = crate::StatePaths::for_project_root(&workspace.project_root).unwrap();
    let runtime = crate::RuntimePaths::for_state(&state).unwrap();
    let store = crate::Store::open(state.clone(), runtime).unwrap();
    store
        .set_room_birth_settings(
            &workspace,
            BTreeSet::from([AgentKind::new_unchecked("codex")]),
            None,
        )
        .unwrap();

    let machine = MachineConfig {
        remote_control: toml::from_str("claude = true\ncodex = true\n").unwrap(),
        ..Default::default()
    };

    let logs = tempfile::NamedTempFile::new().unwrap();
    let subscriber = tracing_subscriber::fmt()
        .with_ansi(false)
        .with_writer(std::sync::Arc::new(logs.reopen().unwrap()))
        .finish();
    let judgment = tracing::subscriber::with_default(subscriber, || {
        judge(&machine, &workspace, MuxName::Tmux, true, None).unwrap()
    });
    let captured = std::fs::read_to_string(logs.path()).unwrap();

    assert!(
        judgment.remote_control_off.is_empty(),
        "uninstalled hosts must not be waived: {:?}",
        judgment.remote_control_off
    );
    assert_eq!(
        judgment
            .readiness
            .for_host(crate::remote_control::RemoteControlHost::Codex),
        &crate::agents::runtime_control::RuntimeControlReadiness::Disabled,
        "second probe must reflect the live room's codex waiver: {:?}",
        judgment.readiness
    );
    assert!(
        matches!(
            judgment
                .readiness
                .for_host(crate::remote_control::RemoteControlHost::Claude),
            crate::agents::runtime_control::RuntimeControlReadiness::Uninstalled(_)
        ),
        "second probe must still keep claude enabled: {:?}",
        judgment.readiness
    );
    let prepare_warnings = captured
        .lines()
        .filter(|line| line.contains("Claude remote-control consent was not recorded"))
        .count();
    assert_eq!(
        prepare_warnings, 1,
        "second probe for a live room must not prepare hosts again:\n{captured}"
    );
}

#[test]
fn live_room_judgment_keeps_blocked_host_blocked_rather_than_disabled() {
    let root = tempfile::tempdir().unwrap();
    let project = root.path().join("project");
    std::fs::create_dir_all(&project).unwrap();
    let workspace = crate::WorkspaceResolver::resolve(&project, None).unwrap();
    let state = crate::StatePaths::for_project_root(&workspace.project_root).unwrap();
    let runtime = crate::RuntimePaths::for_state(&state).unwrap();
    let store = crate::Store::open(state.clone(), runtime).unwrap();
    store
        .pin_room_logins(
            &workspace,
            &crate::ids::RoomLogins::from([(
                AgentKind::new_unchecked("claude"),
                "gone".parse().unwrap(),
            )]),
        )
        .unwrap();

    let machine = MachineConfig {
        remote_control: toml::from_str("claude = true\n").unwrap(),
        ..Default::default()
    };

    let unwaived = judge(&machine, &workspace, MuxName::Tmux, true, None).unwrap();
    assert!(
        matches!(
            unwaived
                .readiness
                .for_host(crate::remote_control::RemoteControlHost::Claude),
            crate::agents::runtime_control::RuntimeControlReadiness::Blocked(_)
        ),
        "live room with unwaived blocked Claude must report Blocked rather than Disabled: {:?}",
        unwaived.readiness
    );

    store
        .set_room_birth_settings(
            &workspace,
            BTreeSet::from([AgentKind::new_unchecked("claude")]),
            None,
        )
        .unwrap();
    let waived = judge(&machine, &workspace, MuxName::Tmux, true, None).unwrap();
    assert_eq!(
        waived
            .readiness
            .for_host(crate::remote_control::RemoteControlHost::Claude),
        &crate::agents::runtime_control::RuntimeControlReadiness::Disabled,
        "live room with waived Claude must still report Disabled: {:?}",
        waived.readiness
    );
}
