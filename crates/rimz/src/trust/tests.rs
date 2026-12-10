use super::*;
use crate::ids::AgentKind;
use tempfile::tempdir;

fn project_with(text: &str) -> tempfile::TempDir {
    let dir = tempdir().expect("tempdir");
    let config_dir = dir.path().join(".rimz");
    std::fs::create_dir_all(&config_dir).expect("mkdir .rimz");
    std::fs::write(config_dir.join("config.toml"), text).expect("write config");
    dir
}

#[test]
fn project_key_bindings_do_not_enter_the_executable_surface() {
    let baseline = ProjectConfig::default();
    let configured: ProjectConfig = toml::from_str(
        "[keys]\nprefix='Ctrl+a'\n[keys.bind.normal]\n'Alt+x'={run='rimz message @coder hi'}\n",
    )
    .unwrap();
    assert_eq!(
        executable_surface_hash(&baseline),
        executable_surface_hash(&configured)
    );
    assert!(configured.hooks.is_empty());
    assert!(configured.profiles.is_empty());
    assert!(configured.env.is_empty());
}

fn birth_prompt_due(project_root: &Path, config_root: &Path) -> bool {
    birth_prompt_with_roots(project_root, config_root)
        .expect("birth prompt")
        .is_some()
}

#[test]
fn blocked_fix_distinguishes_stale_from_untrusted() {
    assert!(blocked_fix(TrustState::Stale).contains("since your last grant\n"));
    assert!(blocked_fix(TrustState::Untrusted).starts_with("review the project config"));
}

#[test]
fn trust_offer_names_language_servers_and_commands() {
    let config: ProjectConfig = toml::from_str(
        "[lsp.servers.rust]\ncommand = ['rust-analyzer', '--log-file', 'two words']\n[accounts]\nclaude = 'work'",
    )
    .unwrap();
    assert_eq!(
        SurfaceSummary::from_config(&config).lsp_servers,
        ["rust: rust-analyzer --log-file 'two words'"]
    );
    assert_eq!(
        SurfaceSummary::from_config(&config).accounts,
        ["claude@work"]
    );
}

#[test]
fn empty_project_reports_no_config() {
    let dir = tempdir().expect("tempdir");
    let config = tempdir().expect("config root");
    let report = status_with_roots(dir.path(), config.path()).expect("status");
    assert_eq!(report.state, TrustState::NoConfig);
    assert!(report.current_hash.is_none());
    assert!(report.granted_hash.is_none());
    assert!(!birth_prompt_due(dir.path(), config.path()));
}

#[test]
fn folder_trust_project_grant_preserves_dismissal_without_project_config() {
    let project = tempdir().unwrap();
    let home = tempdir().unwrap();
    let path = project_record_path(
        home.path(),
        &WorkspaceId::from_project_root(project.path()),
        "folder-trust-prompt.toml",
    );
    write_bytes_atomically(
        &path,
        b"dismissed_kinds = ['codex']\ndismissed_at = '2026-01-01T00:00:00Z'\n",
    )
    .unwrap();
    grant_with_roots(project.path(), home.path()).unwrap();
    assert!(path.exists());
}

#[test]
fn folder_trust_dismissals_accumulate_kinds_and_survive_project_regrant() {
    let project = project_with("[[hooks]]\nevent = 'PreToolUse'\ncommand = 'rimz hooks claude'\n");
    let home = tempdir().unwrap();
    assert!(read_folder_trust_dismissal(project.path(), home.path()).is_empty());
    write_folder_trust_dismissal(project.path(), home.path(), &["codex".to_owned()]).unwrap();
    assert_eq!(
        read_folder_trust_dismissal(project.path(), home.path()),
        ["codex"]
    );
    write_folder_trust_dismissal(
        project.path(),
        home.path(),
        &["claude".to_owned(), "codex".to_owned()],
    )
    .unwrap();
    assert_eq!(
        read_folder_trust_dismissal(project.path(), home.path()),
        ["claude", "codex"]
    );
    grant_with_roots(project.path(), home.path()).unwrap();
    assert_eq!(
        read_folder_trust_dismissal(project.path(), home.path()),
        ["claude", "codex"]
    );
    remove_folder_trust_dismissal(project.path(), home.path()).unwrap();
    assert!(read_folder_trust_dismissal(project.path(), home.path()).is_empty());
}

#[test]
fn fresh_config_reports_untrusted() {
    let dir = project_with("[[hooks]]\nevent = \"PreToolUse\"\ncommand = \"rimz hooks claude\"\n");
    let config = tempdir().expect("config root");
    let report = status_with_roots(dir.path(), config.path()).expect("status");
    assert_eq!(report.state, TrustState::Untrusted);
    assert!(report.current_hash.is_some());
    assert!(report.granted_hash.is_none());
}

#[test]
fn birth_prompt_offers_current_hash_and_summary_for_untrusted_config() {
    let dir = project_with(
        "[tasks.sync]\nargs = [\"git\", \"pull\"]\ntimeout = \"5m\"\nevery = \"1h\"\n\n[profiles.planner]\nharness = \"claude\"\n\n[subagents.profiles.reviewer]\nharness = \"codex\"\n\n[agents.teams.review]\nlayout = \"planner\"\n\n[[agents.teams.review.roles]]\nrole = \"planner\"\nprofile = \"planner\"\n\n[[hooks]]\nevent = \"PreToolUse\"\ncommand = \"rimz hooks claude\"\n",
    );
    let config = tempdir().expect("config root");
    let offer = birth_prompt_with_roots(dir.path(), config.path())
        .expect("birth prompt")
        .expect("offer");
    let project_config = read_project_config(&dir.path().join(CONFIG_REL))
        .expect("read config")
        .expect("config present");

    assert_eq!(offer.current_hash, executable_surface_hash(&project_config));
    assert_eq!(offer.summary.task_names, vec!["sync".to_owned()]);
    assert_eq!(offer.summary.profiles, vec!["planner".to_owned()]);
    assert_eq!(offer.summary.teams, vec!["review".to_owned()]);
    assert_eq!(offer.summary.hooks, 1);
}

#[test]
fn birth_prompt_dismissal_suppresses_until_surface_changes_and_grant_cleans_it() {
    let dir = project_with("[[hooks]]\nevent = \"PreToolUse\"\ncommand = \"rimz hooks claude\"\n");
    let config = tempdir().expect("config root");
    let dismissal_path =
        birth_prompt_path(config.path(), &WorkspaceId::from_project_root(dir.path()));

    let offer = birth_prompt_with_roots(dir.path(), config.path())
        .expect("birth prompt")
        .expect("offer");
    dismiss_birth_prompt_offer_with_roots(dir.path(), config.path(), &offer)
        .expect("dismiss prompt");
    assert!(dismissal_path.exists());
    assert!(!birth_prompt_due(dir.path(), config.path()));

    std::fs::write(
        dir.path().join(CONFIG_REL),
        "[[hooks]]\nevent = \"PreToolUse\"\ncommand = \"rimz hooks codex\"\n",
    )
    .expect("rewrite");
    assert!(birth_prompt_due(dir.path(), config.path()));

    grant_with_roots(dir.path(), config.path()).expect("grant");
    assert!(!dismissal_path.exists());
}

#[test]
fn grant_pins_hash_and_returns_trusted() {
    let dir = project_with("[[hooks]]\nevent = \"PreToolUse\"\ncommand = \"rimz hooks claude\"\n");
    let config = tempdir().expect("config root");
    let granted = grant_with_roots(dir.path(), config.path()).expect("grant");
    assert_eq!(granted.state, TrustState::Trusted);
    let now = status_with_roots(dir.path(), config.path()).expect("status");
    assert_eq!(now.state, TrustState::Trusted);
    assert_eq!(now.current_hash, granted.current_hash);
    assert_eq!(now.granted_hash, granted.current_hash);
    assert!(!birth_prompt_due(dir.path(), config.path()));
}

#[test]
fn editing_command_field_demotes_to_stale() {
    let dir = project_with("[[hooks]]\nevent = \"PreToolUse\"\ncommand = \"rimz hooks claude\"\n");
    let config = tempdir().expect("config root");
    grant_with_roots(dir.path(), config.path()).expect("grant");

    std::fs::write(
        dir.path().join(".rimz/config.toml"),
        "[[hooks]]\nevent = \"PreToolUse\"\ncommand = \"rimz hooks codex\"\n",
    )
    .expect("rewrite");

    let report = status_with_roots(dir.path(), config.path()).expect("status");
    assert_eq!(report.state, TrustState::Stale);
    assert_ne!(report.current_hash, report.granted_hash);
    assert!(!birth_prompt_due(dir.path(), config.path()));
    let entries = report
        .surface_diff
        .expect("stale status should explain changed fields");
    assert!(entries.iter().any(|entry| {
        entry.kind == SurfaceDiffKind::Changed
            && entry.path == vec!["hooks".to_owned(), "[0]".to_owned(), "command".to_owned()]
            && entry.granted == Some(serde_json::json!("rimz hooks claude"))
            && entry.current == Some(serde_json::json!("rimz hooks codex"))
    }));
}

#[test]
fn editing_profile_field_demotes_to_stale() {
    for (section, before, after) in [
        (
            "profiles",
            "harness = \"claude\"\nargs = \"--safe\"\n",
            "harness = \"codex\"\nargs = \"--safe\"\n",
        ),
        (
            "subagents.profiles",
            "harness = \"claude\"\nargs = \"--safe\"\n",
            "harness = \"codex\"\nargs = \"--safe\"\n",
        ),
        (
            "profiles",
            "extends = \"base\"\nargs = \"--safe\"\n",
            "extends = \"other\"\nargs = \"--safe\"\n",
        ),
        (
            "subagents.profiles",
            "extends = \"base\"\nargs = \"--safe\"\n",
            "extends = \"other\"\nargs = \"--safe\"\n",
        ),
        (
            "profiles",
            "agent = \"claude\"\nargs = \"--safe\"\n",
            "agent = \"codex\"\nargs = \"--safe\"\n",
        ),
        (
            "subagents.profiles",
            "agent = \"claude\"\nargs = \"--safe\"\n",
            "agent = \"codex\"\nargs = \"--safe\"\n",
        ),
    ] {
        let dir = project_with(&format!("[{section}.planner]\n{before}"));
        let config = tempdir().expect("config root");
        grant_with_roots(dir.path(), config.path()).expect("grant");

        std::fs::write(
            dir.path().join(".rimz/config.toml"),
            format!("[{section}.planner]\n{after}"),
        )
        .expect("rewrite");

        let report = status_with_roots(dir.path(), config.path()).expect("status");
        assert_eq!(
            report.state,
            TrustState::Stale,
            "{section}: {before} -> {after}"
        );
        assert_ne!(
            report.current_hash, report.granted_hash,
            "{section}: {before} -> {after}"
        );
    }
}

#[test]
fn unknown_non_command_field_does_not_change_hash() {
    let base = project_with(
        "display_name = \"Query Engine\"\n\n[profiles.x]\nharness = \"claude\"\n\n[[hooks]]\nevent = \"PreToolUse\"\ncommand = \"rimz hooks claude\"\n",
    );
    let extra = project_with(
        "display_name = \"Query Engine dev\"\nsidebar = true\n\n[profiles.x]\nharness = \"claude\"\nsubagents = [\"explorer\"]\n\n[[hooks]]\nevent = \"PreToolUse\"\ncommand = \"rimz hooks claude\"\n\n[packs]\nexpect = ['crew/crew']\n",
    );
    let a = read_project_config(&base.path().join(CONFIG_REL))
        .expect("read base")
        .expect("config present");
    let b = read_project_config(&extra.path().join(CONFIG_REL))
        .expect("read extra")
        .expect("config present");
    assert_eq!(executable_surface_hash(&a), executable_surface_hash(&b));
}

#[test]
fn packs_content_reads_before_trust_without_affecting_grants() {
    for text in [
        "[packs]\nexpect = ['crew/crew']\n",
        "[packs]\nexpect = 5\n",
        "[packs]\nexpect = ['crew/crew', false]\n",
        "packs = 'not a table'\n",
        "[[packs]]\nexpect = true\n",
    ] {
        let project = project_with(text);
        let home = tempdir().unwrap();
        let parsed: toml::Value = toml::from_str(text).unwrap();
        assert_eq!(
            project_packs(project.path()).unwrap(),
            Some(parsed["packs"].clone()),
            "{text}"
        );
        let untrusted = status_with_roots(project.path(), home.path()).unwrap();
        assert_eq!(untrusted.state, TrustState::Untrusted);
        let grant = grant_with_roots(project.path(), home.path()).unwrap();
        assert_eq!(grant.state, TrustState::Trusted);
        let granted_hash = grant.current_hash;
        std::fs::write(project.path().join(CONFIG_REL), "[packs]\nexpect = []\n").unwrap();
        let unchanged = status_with_roots(project.path(), home.path()).unwrap();
        assert_eq!(unchanged.state, TrustState::Trusted);
        assert_eq!(unchanged.current_hash, granted_hash);
        std::fs::write(
            project.path().join(CONFIG_REL),
            format!("{text}\n[env]\nCHANGED = 'true'\n"),
        )
        .unwrap();
        assert_eq!(
            status_with_roots(project.path(), home.path())
                .unwrap()
                .state,
            TrustState::Stale
        );
        assert_eq!(
            project_packs(project.path()).unwrap(),
            Some(parsed["packs"].clone())
        );
    }
}

#[test]
fn a_project_rows_command_enters_the_trust_hash() {
    let hashes = [
        "command = ['cargo', 'test']",
        "command = ['cargo', 'check']",
        "command = ['cargo test']",
        "command = ['cargo', 'test', '']",
    ]
    .map(|command| {
        let config: ProjectConfig = toml::from_str(&format!(
            "[tasks.x]\n{command}\ntimeout = '1m'\ncron = '0 * * * *'\n"
        ))
        .unwrap();
        executable_surface_hash(&config)
    });
    let distinct: std::collections::HashSet<_> = hashes.iter().collect();
    assert_eq!(distinct.len(), hashes.len(), "{hashes:?}");
}

#[test]
fn a_mistyped_project_row_still_loads_trust_and_hashes_its_raw_command() {
    let valid = "[tasks.good]\nargs = ['true']\ntimeout = '1m'\ncron = '0 * * * *'\n";
    for (bad, changed) in [
        ("command = 'cargo test'", "command = 'cargo check'"),
        ("command = 42", "command = 43"),
        (
            "args = ['true']\ntimeout = 5",
            "args = ['true']\ntimeout = 6",
        ),
        (
            "args = ['true']\nkind = true",
            "args = ['true']\nkind = false",
        ),
        (
            "command = ['true']\nrepeat = 'yes'",
            "command = ['true']\nrepeat = 'no'",
        ),
        ("args = ['true']\nwhen = 1", "args = ['true']\nwhen = 2"),
        ("args = ['true']\nfor = 5", "args = ['true']\nfor = 6"),
        (
            "args = ['true']\neach-worktree = 'yes'",
            "args = ['true']\neach-worktree = 'no'",
        ),
    ] {
        let text = |row: &str| format!("{valid}[tasks.bad]\n{row}\ncron = '0 * * * *'\n");
        let project = project_with(&text(bad));
        let home = tempdir().unwrap();
        let before = status_with_roots(project.path(), home.path()).unwrap();
        assert_eq!(before.state, TrustState::Untrusted, "{bad}");
        std::fs::write(project.path().join(CONFIG_REL), text(changed)).unwrap();
        let after = status_with_roots(project.path(), home.path()).unwrap();
        assert_ne!(
            before.current_hash, after.current_hash,
            "{bad} -> {changed}"
        );
    }
}

#[test]
fn task_labels_do_not_change_the_executable_hash() {
    let base: ProjectConfig =
        toml::from_str("[tasks.x]\ncommand = [\"cargo\", \"test\"]\nevery = \"1h\"\n").unwrap();
    let labelled: ProjectConfig = toml::from_str(
        "[tasks.x]\ncommand = [\"cargo\", \"test\"]\nevery = \"1h\"\nlabel = \"gate docs\"\n",
    )
    .unwrap();
    assert_eq!(
        executable_surface_hash(&base),
        executable_surface_hash(&labelled)
    );
    assert_eq!(
        executable_surface_hash(&base),
        "sha256:79edde54358bc81e61e2e57878b756437801f9257abd811dde9b3cfd69c9d886"
    );
}

#[test]
fn repo_task_without_condition_fields_keeps_base_hash() {
    let config: ProjectConfig = toml::from_str(
        "[tasks.nightly]\nkind = \"shell\"\nargs = [\"cargo\", \"test\"]\ntimeout = \"15m\"\ncron = \"0 7 * * 1-5\"\n",
    )
    .unwrap();
    // Pinned against base commit 05150e2a2f before `when`, `for`, and `each-worktree` entered
    // `ExecutableTask`: omitting all three must keep the exact hash unchanged.
    assert_eq!(
        executable_surface_hash(&config),
        "sha256:5182b6d22b95243740a08bdab9e462ccb24e3c23c5851bcab040656a5efe7f5f"
    );
    let json = surface_snapshot(&config, &BTreeMap::new(), &BTreeMap::new()).json;
    assert!(!json.contains("\"when\""), "{json}");
    assert!(!json.contains("\"for\""), "{json}");
    assert!(!json.contains("\"each-worktree\""), "{json}");
}

#[test]
fn condition_and_fanout_task_fields_stale_a_granted_workspace() {
    let base = "[tasks.nightly]\nargs = [\"true\"]\ntimeout = \"1m\"\ncron = \"0 * * * *\"\n";
    let cases = [
        ("when", "when = [\"pr=open\"]", "when = [\"ci=failed\"]"),
        ("for", "for = \"5m\"", "for = \"10m\""),
        (
            "each-worktree",
            "each-worktree = true",
            "each-worktree = false",
        ),
    ];
    for (field, added, changed) in cases {
        let project = project_with(base);
        let home = tempdir().unwrap();
        let granted = grant_with_roots(project.path(), home.path()).unwrap();
        assert_eq!(granted.state, TrustState::Trusted, "{field}: initial grant");

        let with_field = format!("{base}{added}\n");
        std::fs::write(project.path().join(CONFIG_REL), &with_field).unwrap();
        let stale_added = status_with_roots(project.path(), home.path()).unwrap();
        assert_eq!(
            stale_added.state,
            TrustState::Stale,
            "{field}: adding field must stale grant"
        );

        grant_with_roots(project.path(), home.path()).unwrap();
        let with_changed = format!("{base}{changed}\n");
        std::fs::write(project.path().join(CONFIG_REL), &with_changed).unwrap();
        let stale_changed = status_with_roots(project.path(), home.path()).unwrap();
        assert_eq!(
            stale_changed.state,
            TrustState::Stale,
            "{field}: changing field must stale grant"
        );
    }
}

#[test]
fn keep_warm_team_role_and_profile_fields_do_not_enter_trust_hash() {
    let base: ProjectConfig = toml::from_str("[profiles.worker]\nharness = 'claude'\n[agents.teams.mill]\nroles = [{role = 'lead', profile = 'worker'}]").unwrap();
    let configured: ProjectConfig = toml::from_str("[profiles.worker]\nharness = 'claude'\nkeep-warm = '2h'\n[agents.teams.mill]\nkeep-warm = { max = '6h', while = 'team.stage!=Done' }\nroles = [{role = 'lead', profile = 'worker', keep-warm = '1h'}]").unwrap();
    assert_eq!(base.teams().len(), 1, "base team must be parsed");
    assert_eq!(
        configured.teams().len(),
        1,
        "configured team must be parsed"
    );
    let team = serde_json::to_value(&configured.teams()["mill"]).unwrap();
    assert_eq!(
        team["keep-warm"],
        serde_json::json!({"max": "6h", "while": "team.stage!=Done"})
    );
    assert_eq!(team["roles"][0]["keep-warm"], "1h");
    assert_eq!(
        executable_surface_hash(&base),
        executable_surface_hash(&configured)
    );
}

#[test]
fn smart_compact_role_and_profile_fields_do_not_enter_trust_hash() {
    let base: ProjectConfig = toml::from_str(
        "[profiles.worker]\nharness = 'claude'\n[agents.teams.mill]\n\
         roles = [{role = 'lead', profile = 'worker'}]",
    )
    .unwrap();
    let actual: Vec<_> = ["200k", "70%", "off"]
        .map(|raw| {
            let configured: ProjectConfig = toml::from_str(&format!(
                "[profiles.worker]\nharness = 'claude'\nsmart-compact = '{raw}'\n\
             [agents.teams.mill]\n\
             roles = [{{role = 'lead', profile = 'worker', smart-compact = '{raw}'}}]",
            ))
            .unwrap();
            let team = serde_json::to_value(&configured.teams()["mill"]).unwrap();
            (
                team["roles"][0]["smart-compact"].clone(),
                executable_surface_hash(&configured) == executable_surface_hash(&base),
            )
        })
        .into();
    assert_eq!(
        actual,
        ["200000", "70%", "off"].map(|value| (serde_json::json!(value), true))
    );
}

#[test]
fn loop_overlap_fields_do_not_enter_project_trust_hash() {
    let base = "[tasks.x]\nargs=['true']\ntimeout='1m'\ncron='0 * * * *'\n";
    let configured = format!("{base}overlap='queue'\noverlap-limit=3\n");
    let entry: crate::config::LoopConfig = toml::from_str(&configured).unwrap();
    let value = serde_json::to_value(&entry.tasks.0["x"]).unwrap();
    assert_eq!(value["overlap"], "queue");
    assert_eq!(value["overlap-limit"], 3);
    assert_eq!(
        executable_surface_hash(&toml::from_str::<ProjectConfig>(base).unwrap()),
        executable_surface_hash(&toml::from_str::<ProjectConfig>(&configured).unwrap())
    );
}

#[test]
fn loop_once_per_checkout_does_not_enter_project_trust_hash() {
    let base = "[tasks.x]\nargs=['true']\ntimeout='1m'\ncron='0 * * * *'\n";
    let configured = format!("{base}once-per-checkout=true\n");
    let entry: crate::config::LoopConfig = toml::from_str(&configured).unwrap();
    assert!(entry.tasks.0["x"].dedupes_checkout());
    assert_eq!(
        executable_surface_hash(&toml::from_str::<ProjectConfig>(base).unwrap()),
        executable_surface_hash(&toml::from_str::<ProjectConfig>(&configured).unwrap())
    );
}

#[test]
fn runtime_env_key_does_not_enter_trust_hash() {
    let base = project_with("");
    let extra = project_with("[agents]\nruntime-env = false\n");
    let a = read_project_config(&base.path().join(CONFIG_REL))
        .unwrap()
        .unwrap();
    let b = read_project_config(&extra.path().join(CONFIG_REL))
        .unwrap()
        .unwrap();
    assert_eq!(executable_surface_hash(&a), executable_surface_hash(&b));
}

#[test]
fn project_worktree_hooks_do_not_enter_trust_hash() {
    let base = project_with("");
    let extra = project_with("[agents.worktree.hooks]\ncreated = 'exit 1'\nremoved = 'exit 2'\n");
    let a = read_project_config(&base.path().join(CONFIG_REL))
        .unwrap()
        .unwrap();
    let b = read_project_config(&extra.path().join(CONFIG_REL))
        .unwrap()
        .unwrap();
    assert_eq!(executable_surface_hash(&a), executable_surface_hash(&b));
}

#[test]
fn project_notifications_do_not_enter_trust_hash() {
    let base = project_with("[[hooks]]\nevent = \"PreToolUse\"\ncommand = \"rimz hooks claude\"\n");
    let extra = project_with(
        "[[hooks]]\nevent = \"PreToolUse\"\ncommand = \"rimz hooks claude\"\n\n[notifications]\ntitle = \"{{task}}\"\n[[notifications.handler]]\ncommand = \"ntfy publish rimz {{body}}\"\n",
    );
    let a = read_project_config(&base.path().join(CONFIG_REL))
        .expect("read base")
        .expect("config present");
    let b = read_project_config(&extra.path().join(CONFIG_REL))
        .expect("read extra")
        .expect("config present");
    assert_eq!(executable_surface_hash(&a), executable_surface_hash(&b));
}

#[test]
fn revoke_drops_record_and_returns_untrusted() {
    let dir = project_with("[[hooks]]\nevent = \"PreToolUse\"\ncommand = \"rimz hooks\"\n");
    let config = tempdir().expect("config root");
    grant_with_roots(dir.path(), config.path()).expect("grant");
    let revoked = revoke_with_roots(dir.path(), config.path()).expect("revoke");
    assert_eq!(revoked.state, TrustState::Untrusted);
    assert!(!revoked.record_path.exists());
}

#[test]
fn project_layout_table_fails_naming_what_replaced_it() {
    let dir = project_with("[[layout.initial_panes]]\nname = \"shell\"\ncommand = \"$SHELL\"\n");
    let config = tempdir().expect("config root");
    let err = status_with_roots(dir.path(), config.path()).expect_err("layout must fail");
    let rendered = err.to_string();
    assert!(rendered.contains("[layout]"), "{rendered}");
    // Per-machine config has no `[layout]` either, so the fix must name the
    // keys that took the table over rather than another file.
    assert!(!rendered.contains("$RIMZ_HOME"), "{rendered}");
    assert!(
        rendered.contains("`placement` under `[agents]`"),
        "{rendered}"
    );
    assert!(rendered.contains("teams/<name>.md"), "{rendered}");
}

#[test]
fn grant_record_stores_canonical_surface_json() {
    let dir = project_with("[[hooks]]\nevent = \"PreToolUse\"\ncommand = \"rimz hooks claude\"\n");
    let config = tempdir().expect("config root");
    let granted = grant_with_roots(dir.path(), config.path()).expect("grant");
    let record = read_trust_record(&granted.record_path)
        .expect("read trust record")
        .expect("record present");
    let parsed: Value = serde_json::from_str(&record.surface_json).expect("surface json");
    assert_eq!(parsed["hooks"][0]["command"], "rimz hooks claude");
}

#[test]
fn trust_record_without_surface_json_fails_to_parse() {
    let dir = project_with("[[hooks]]\nevent = \"PreToolUse\"\ncommand = \"rimz hooks claude\"\n");
    let config = tempdir().expect("config root");
    let workspace_id = WorkspaceId::from_project_root(dir.path());
    let record_path = trust_record_path(config.path(), &workspace_id);
    let original_config = read_project_config(&dir.path().join(CONFIG_REL))
        .expect("read config")
        .expect("config present");
    #[derive(Serialize)]
    struct LegacyTrustRecord<'a> {
        project_root: &'a Path,
        surface_hash: String,
        granted_at: Timestamp,
    }
    let record = LegacyTrustRecord {
        project_root: dir.path(),
        surface_hash: executable_surface_hash(&original_config),
        granted_at: Timestamp::now(),
    };
    let text = toml::to_string_pretty(&record).expect("serialize legacy record");
    write_bytes_atomically(&record_path, text.as_bytes()).expect("write record");

    let err = status_with_roots(dir.path(), config.path()).expect_err("status must fail");
    match err {
        TrustErr::RecordParse { path, diagnosis } => {
            assert_eq!(path, record_path);
            let rendered = diagnosis.to_string();
            assert!(
                rendered.contains("missing field `surface_json`"),
                "{rendered}"
            );
        }
        other => panic!("expected record parse error, got {other:?}"),
    }
}

#[test]
fn corrupt_stored_surface_json_returns_structured_error() {
    let dir = project_with("[[hooks]]\nevent = \"PreToolUse\"\ncommand = \"rimz hooks claude\"\n");
    let config = tempdir().expect("config root");
    let workspace_id = WorkspaceId::from_project_root(dir.path());
    let record_path = trust_record_path(config.path(), &workspace_id);
    let original_config = read_project_config(&dir.path().join(CONFIG_REL))
        .expect("read config")
        .expect("config present");
    let record = TrustRecord {
        project_root: dir.path().to_path_buf(),
        surface_hash: executable_surface_hash(&original_config),
        surface_json: "not-json".to_owned(),
        granted_at: Timestamp::now(),
    };
    let text = toml::to_string_pretty(&record).expect("serialize record");
    write_bytes_atomically(&record_path, text.as_bytes()).expect("write record");

    std::fs::write(
        dir.path().join(CONFIG_REL),
        "[[hooks]]\nevent = \"PreToolUse\"\ncommand = \"rimz hooks codex\"\n",
    )
    .expect("rewrite");

    let err = status_with_roots(dir.path(), config.path()).expect_err("status must fail");
    match err {
        TrustErr::RecordSurfaceJson { path, source } => {
            assert_eq!(path, record_path);
            assert!(source.is_syntax(), "{source}");
        }
        other => panic!("expected surface json error, got {other:?}"),
    }
}

#[test]
fn grant_returns_diff_before_repinning_stale_surface() {
    let dir = project_with("[[hooks]]\nevent = \"PreToolUse\"\ncommand = \"rimz hooks claude\"\n");
    let config = tempdir().expect("config root");
    grant_with_roots(dir.path(), config.path()).expect("grant");
    std::fs::write(
        dir.path().join(CONFIG_REL),
        "[[hooks]]\nevent = \"PreToolUse\"\ncommand = \"rimz hooks codex\"\n",
    )
    .expect("rewrite");

    let granted = grant_with_roots(dir.path(), config.path()).expect("regrant");
    assert_eq!(granted.state, TrustState::Trusted);
    assert!(matches!(
        granted.surface_diff,
        Some(ref entries) if !entries.is_empty()
    ));
    let now = status_with_roots(dir.path(), config.path()).expect("status");
    assert_eq!(now.state, TrustState::Trusted);
    assert!(now.surface_diff.is_none());
}

#[test]
fn agent_env_is_unconfigured_without_a_matching_entry() {
    let config = tempdir().expect("config root");

    let empty = tempdir().expect("tempdir");
    assert_eq!(
        agent_env_with_roots(empty.path(), config.path(), "claude").expect("agent env"),
        AgentEnv::Unconfigured,
    );

    let other_kind = project_with("[[agents]]\nname = \"claude\"\nenv = { FOO = \"1\" }\n");
    grant_with_roots(other_kind.path(), config.path()).expect("grant");
    assert_eq!(
        agent_env_with_roots(other_kind.path(), config.path(), "codex").expect("agent env"),
        AgentEnv::Unconfigured,
    );

    let no_env = project_with("[[agents]]\nname = \"claude\"\nlaunch_command = \"claude\"\n");
    grant_with_roots(no_env.path(), config.path()).expect("grant");
    assert_eq!(
        agent_env_with_roots(no_env.path(), config.path(), "claude").expect("agent env"),
        AgentEnv::Unconfigured,
    );
}

#[test]
fn agent_env_applies_merged_entries_when_trusted() {
    let dir = project_with(
        "[[agents]]\nname = \"claude\"\nenv = { A = \"1\", B = \"1\" }\n\n[[agents]]\nname = \"claude\"\nenv = { B = \"2\" }\n",
    );
    let config = tempdir().expect("config root");
    grant_with_roots(dir.path(), config.path()).expect("grant");

    let env = match agent_env_with_roots(dir.path(), config.path(), "claude") {
        Ok(AgentEnv::Apply(env)) => env,
        other => panic!("expected Apply, got {other:?}"),
    };
    assert_eq!(
        env,
        BTreeMap::from([
            ("A".to_owned(), "1".to_owned()),
            ("B".to_owned(), "2".to_owned())
        ]),
    );
}

#[test]
fn agent_env_blocks_untrusted_and_stale_workspaces() {
    let dir = project_with("[[agents]]\nname = \"claude\"\nenv = { FOO = \"1\" }\n");
    let config = tempdir().expect("config root");
    assert_eq!(
        agent_env_with_roots(dir.path(), config.path(), "claude").expect("agent env"),
        AgentEnv::Blocked(TrustState::Untrusted),
    );

    grant_with_roots(dir.path(), config.path()).expect("grant");
    std::fs::write(
        dir.path().join(CONFIG_REL),
        "[[agents]]\nname = \"claude\"\nenv = { FOO = \"2\" }\n",
    )
    .expect("rewrite");
    assert_eq!(
        agent_env_with_roots(dir.path(), config.path(), "claude").expect("agent env"),
        AgentEnv::Blocked(TrustState::Stale),
    );
}

#[test]
fn lsp_default_trust_hash_is_unchanged() {
    let config: ProjectConfig = toml::from_str(
        "[lsp.servers.rust]\ncommand = ['rust-analyzer']\ninit-options = { checkOnSave = false }\n",
    )
    .unwrap();
    assert_eq!(
        executable_surface_hash(&config),
        "sha256:b26eeae37bb888c6b1c2c6436b95a0f68fb1b552279bb4ea56d507d59bae84c9"
    );
}

#[test]
fn hash_covers_every_documented_surface_field() {
    // `empty-dir` shapes placement, not executable configuration.
    for section in ["profiles", "subagents.profiles"] {
        let base: ProjectConfig =
            toml::from_str(&format!("[{section}.x]\nharness = 'claude'\n")).unwrap();
        for enabled in [true, false] {
            let configured: ProjectConfig = toml::from_str(&format!(
                "[{section}.x]\nharness = 'claude'\nempty-dir = {enabled}\n"
            ))
            .unwrap();
            assert_eq!(
                executable_surface_hash(&base),
                executable_surface_hash(&configured)
            );
        }
    }
    // An unmarked `mcps` entry serializes as its bare name, as the string list
    // it replaced did, so a hash pinned before marks existed holds.
    let entry: crate::config::McpName = "rimz-lsp".parse().unwrap();
    assert_eq!(
        serde_json::to_value(&entry).unwrap(),
        serde_json::json!("rimz-lsp")
    );
    // One config per documented executable-surface field. Any two must
    // hash to distinct values; if a future refactor drops a field from
    // `ExecutableSurface`, two cases collide and this test fires. A field
    // added to the projection belongs here in the same commit, once per
    // surface that carries it. A field only collides when some other case is
    // identical but for it, so each surface opens with a bare case its
    // optional fields pair against: the empty config, `[[agents]]` with only
    // a name, `[profiles.x]`, `[tasks.x]`, a team with roles and no `layout`.
    // A required field is paired by varying it instead. Every field the
    // projection serializes was checked field by field against this list, by
    // dropping it and confirming the collision, so a new field needs its
    // pair, not just its case.
    let cases = [
        "",
        "[lsp.servers.x]\n",
        "[lsp.servers.x]\ncommand = ['rust-analyzer']\n",
        "[lsp.servers.x]\ncommand = ['other']\n",
        "[lsp.servers.x]\ninit-options = { checkOnSave = false }\n",
        "[lsp.servers.x]\ninit-options = { checkOnSave = true }\n",
        "[lsp.servers.x]\neditor-check-on-save = false\n",
        "[lsp.servers.x]\neditor-check-on-save = true\n",
        "[[agents]]\nname = \"claude\"\n",
        "[[agents]]\nname = \"claude\"\nlaunch_command = \"claude code\"\n",
        "[[agents]]\nname = \"codex\"\nlaunch_command = \"claude code\"\n",
        "[[agents]]\nname = \"claude\"\nenv = { PATH = \"/opt/llms/bin\" }\n",
        "[profiles.x]\n",
        "[profiles.x]\nharness = \"claude\"\n",
        "[profiles.x]\nharness = \"codex\"\n",
        "[profiles.x]\nextends = \"base\"\n",
        "[profiles.x]\nextends = \"other\"\n",
        "[profiles.x]\nharness = \"claude\"\nextends = \"base\"\n",
        "[profiles.x]\nagent = \"claude\"\nharness = \"claude\"\n",
        "[profiles.x]\nagent = 7\n",
        "[profiles.x]\nagent = \"7\"\n",
        "[profiles.x]\nagent = \"claude\"\n",
        "[profiles.x]\nagent = \"codex\"\n",
        "[subagents.profiles.x]\n",
        "[subagents.profiles.x]\nharness = \"claude\"\n",
        "[subagents.profiles.x]\nharness = \"codex\"\n",
        "[subagents.profiles.x]\nextends = \"base\"\n",
        "[subagents.profiles.x]\nextends = \"other\"\n",
        "[subagents.profiles.x]\nharness = \"claude\"\nextends = \"base\"\n",
        "[subagents.profiles.x]\nagent = \"claude\"\nharness = \"claude\"\n",
        "[subagents.profiles.x]\nagent = 7\n",
        "[subagents.profiles.x]\nagent = \"7\"\n",
        "[subagents.profiles.x]\nagent = \"claude\"\n",
        "[subagents.profiles.x]\nagent = \"codex\"\n",
        "[profiles.x]\nharness = \"claude\"\nskills = []\n",
        "[profiles.x]\nharness = \"claude\"\nskills = [\"merge\"]\n",
        "[subagents.profiles.x]\nharness = \"claude\"\nskills = []\n",
        "[subagents.profiles.x]\nharness = \"claude\"\nskills = [\"merge\"]\n",
        "[profiles.x]\nharness = \"claude\"\nmcps = []\n",
        "[profiles.x]\nharness = \"claude\"\nmcps = [\"rimz-lsp\"]\n",
        "[profiles.x]\nharness = \"claude\"\nmcps = [\"rimz-lsp:always\"]\n",
        "[profiles.x]\nharness = \"claude\"\nmcps = [\"*\"]\n",
        "[subagents.profiles.x]\nharness = \"claude\"\nmcps = []\n",
        "[subagents.profiles.x]\nharness = \"claude\"\nmcps = [\"rimz-lsp\"]\n",
        "[profiles.x]\nharness = \"claude\"\nmode = \"ask\"\n",
        "[profiles.x]\nharness = \"claude\"\nmodel = \"opus\"\n",
        "[profiles.x]\nharness = \"claude\"\neffort = \"low\"\n",
        "[profiles.x]\nharness = \"claude\"\nauto-compact = \"200k\"\n",
        "[subagents.profiles.x]\nharness = \"claude\"\nauto-compact = \"200k\"\n",
        "[profiles.x]\nharness = \"claude\"\nsystem-prompt-file = \"prompts/x.md\"\n",
        "[profiles.x]\nharness = \"claude\"\nappend-system-prompt-files = [\"prompts/a.md\"]\n",
        "[profiles.x]\nharness = \"claude\"\nargs = \"--profile x\"\n",
        "[profiles.x]\nharness = \"claude\"\nfast = true\n",
        "[subagents.profiles.x]\nharness = \"claude\"\nfast = true\n",
        "[profiles.x]\nharness = \"claude\"\nfast = false\n",
        "[subagents.profiles.x]\nharness = \"claude\"\nfast = false\n",
        "[profiles.x]\nharness = \"claude\"\ncode-mode = true\n",
        "[subagents.profiles.x]\nharness = \"claude\"\ncode-mode = true\n",
        "[profiles.x]\nharness = \"claude\"\ncode-mode = false\n",
        "[subagents.profiles.x]\nharness = \"claude\"\ncode-mode = false\n",
        "[profiles.y]\nharness = \"claude\"\n",
        "[agents.teams.review]\nlayout = \"planner,coder\"\n\n[[agents.teams.review.roles]]\nrole = \"planner\"\nprofile = \"x\"\n[[agents.teams.review.roles]]\nrole = \"coder\"\nprofile = \"x\"\n",
        "[[agents.teams.review.roles]]\nrole = \"planner\"\nprofile = \"x\"\n[[agents.teams.review.roles]]\nrole = \"coder\"\nprofile = \"x\"\n",
        "[[agents.teams.review.roles]]\nrole = \"planner\"\nprofile = \"x\"\n",
        "[[agents.teams.audit.roles]]\nrole = \"planner\"\nprofile = \"x\"\n",
        "[[agents.teams.review.roles]]\nrole = \"coder\"\nprofile = \"x\"\n",
        "[[agents.teams.review.roles]]\nrole = \"planner\"\nprofile = \"y\"\n",
        "[[agents.teams.review.roles]]\nrole = \"planner\"\nprofile = \"x\"\nmode = \"ask\"\n",
        "[[agents.teams.review.roles]]\nrole = \"planner\"\nprofile = \"x\"\nmodel = \"opus\"\n",
        "[[agents.teams.review.roles]]\nrole = \"planner\"\nprofile = \"x\"\neffort = \"low\"\n",
        "[[agents.teams.review.roles]]\nrole = \"planner\"\nprofile = \"x\"\nauto-compact = \"200k\"\n",
        "[[agents.teams.review.roles]]\nrole = \"planner\"\nprofile = \"x\"\nsystem-prompt-file = \"prompts/planner.md\"\n",
        "[[agents.teams.review.roles]]\nrole = \"planner\"\nprofile = \"x\"\nappend-system-prompt-files = [\"prompts/a.md\"]\n",
        "[[agents.teams.review.roles]]\nrole = \"planner\"\nprofile = \"x\"\nargs = \"--role planner\"\n",
        "[[agents.teams.review.roles]]\nrole = \"planner\"\nprofile = \"x\"\nfast = true\n",
        "[[agents.teams.review.roles]]\nrole = \"planner\"\nprofile = \"x\"\nfast = false\n",
        "[agents.teams.review]\nconsensus-file = \"prompts/consensus.md\"\n[[agents.teams.review.roles]]\nrole = \"planner\"\nprofile = \"x\"\n",
        "[agents.teams.review]\nappend-system-prompt-files = [\"prompts/pipeline.md\"]\n[[agents.teams.review.roles]]\nrole = \"planner\"\nprofile = \"x\"\n",
        "[agents.teams.review]\nconsensus = [\"reflect\"]\n[[agents.teams.review.roles]]\nrole = \"planner\"\nprofile = \"x\"\n",
        "[agents.teams.review]\nconsensus = [\"reflect\", \"house\"]\n[[agents.teams.review.roles]]\nrole = \"planner\"\nprofile = \"x\"\n",
        "[tasks.x]\n",
        "[tasks.y]\n",
        "[tasks.x]\nargs = [\"cargo\", \"test\"]\n",
        "[tasks.x]\nargs = [\"cargo test\"]\n",
        "[tasks.x]\nkind = \"workflow\"\n",
        "[tasks.x]\nkind = \"agent\"\n",
        "[tasks.x]\ntarget = \"review\"\n",
        "[tasks.x]\ntarget = \"other\"\n",
        "[tasks.x]\nargs = [\"-p\", \"go\"]\n",
        "[tasks.x]\nargs = [\"-p go\"]\n",
        "[tasks.x]\nworktree = \"deps\"\n",
        "[tasks.x]\neach-worktree = true\n",
        "[tasks.x]\neach-worktree = false\n",
        "[tasks.x]\nwhen = [\"pr=open\"]\n",
        "[tasks.x]\nwhen = [\"ci=failed\"]\n",
        "[tasks.x]\nfor = \"5m\"\n",
        "[tasks.x]\nfor = \"10m\"\n",
        "[tasks.x]\nrepeat = true\n",
        "[tasks.x]\ntimeout = \"2h\"\n",
        "[tasks.x]\nat = \"08:00\"\n",
        "[tasks.x]\nevery = \"15m\"\n",
        "[tasks.x]\ncron = \"0 8 * * 1\"\n",
        "[tasks.x]\nsignal = \"ci.failed\"\n",
        "[tasks.x]\nmatch = { branch = \"feature\" }\n",
        "[[hooks]]\nevent = \"PreToolUse\"\ncommand = \"rimz hooks claude\"\n",
        "[[hooks]]\nevent = \"PreToolUse\"\ncommand = \"rimz hooks codex\"\n",
        "[[hooks]]\nevent = \"PostToolUse\"\ncommand = \"rimz hooks claude\"\n",
        "[env]\nPATH_PREPEND = \"/opt/rimz/bin\"\n",
        "[accounts]\nclaude = \"work\"\n",
        "[accounts]\nclaude = \"personal\"\n",
        "[accounts]\ncodex = \"work\"\n",
    ];
    let mut hashes = std::collections::HashSet::new();
    for text in cases {
        let config = toml::from_str::<ProjectConfig>(text);
        assert!(
            config.is_ok(),
            "executable surface must accept `{text}`: {config:?}"
        );
        let config = config.unwrap();
        assert!(
            hashes.insert(executable_surface_hash(&config)),
            "case `{text}` collided with another surface case",
        );
    }
    let role = "[[agents.teams.review.roles]]\nrole = \"coder\"\nprofile = \"codex\"\n";
    let binding = "{ signal = \"ci.failed\" }";
    let second = "{ signal = \"pr.merged\" }";
    for text in [
        format!("{role}signals = [{binding}]"),
        format!(
            "{role}signals = [{}]",
            binding.replace("ci.failed", "ci.passed")
        ),
        format!("{}signals = [{binding}]", role.replace("coder", "planner")),
        format!(
            "{role}signals = [{{ signal = \"ci.failed\", match = {{ branch = \"feature\" }} }}]"
        ),
        format!("{role}signals = [{{ signal = \"ci.failed\", match = {{ branch = \"main\" }} }}]"),
        format!("{role}signals = [{{ signal = \"ci.failed\", match = {{ branch = \"*\" }} }}]"),
        format!("{role}signals = [{{ signal = \"ci.failed\", match = {{ path = \"feature\" }} }}]"),
        format!("{role}signals = [{{ signal = \"ci.failed\", prompt = \"Repair CI\" }}]"),
        format!("{role}signals = [{{ signal = \"ci.failed\", prompt = \"Inspect CI\" }}]"),
        format!("{role}signals = [{binding}, {second}]"),
        format!("{role}signals = [{second}, {binding}]"),
        format!(
            "{role}signals = [{binding}]\n{}",
            role.replace("coder", "planner")
        ),
        format!(
            "{role}{}signals = [{binding}]",
            role.replace("coder", "planner")
        ),
    ] {
        let config: ProjectConfig = toml::from_str(&text).expect("parse team signals");
        assert!(
            hashes.insert(executable_surface_hash(&config)),
            "case `{text}` collided with another surface case",
        );
    }
    let empty_config = ProjectConfig::default();
    for (label, workflows) in [
        (
            "workflow ship/workflow.js digest a",
            BTreeMap::from([(
                "ship".to_owned(),
                BTreeMap::from([("workflow.js".to_owned(), "sha256:aaa".to_owned())]),
            )]),
        ),
        (
            "workflow ship/workflow.js digest a executable",
            BTreeMap::from([(
                "ship".to_owned(),
                BTreeMap::from([("workflow.js".to_owned(), "sha256:aaa+x".to_owned())]),
            )]),
        ),
        (
            "workflow ship/workflow.js digest b",
            BTreeMap::from([(
                "ship".to_owned(),
                BTreeMap::from([("workflow.js".to_owned(), "sha256:bbb".to_owned())]),
            )]),
        ),
        (
            "workflow ship/lib/helper.js digest a",
            BTreeMap::from([(
                "ship".to_owned(),
                BTreeMap::from([("lib/helper.js".to_owned(), "sha256:aaa".to_owned())]),
            )]),
        ),
        (
            "workflow deploy/workflow.js digest a",
            BTreeMap::from([(
                "deploy".to_owned(),
                BTreeMap::from([("workflow.js".to_owned(), "sha256:aaa".to_owned())]),
            )]),
        ),
        (
            "workflow ship/link symlink refused a",
            BTreeMap::from([(
                "ship".to_owned(),
                BTreeMap::from([("link".to_owned(), "symlink:../a".to_owned())]),
            )]),
        ),
        (
            "workflow ship/link symlink refused b",
            BTreeMap::from([(
                "ship".to_owned(),
                BTreeMap::from([("link".to_owned(), "symlink:../b".to_owned())]),
            )]),
        ),
        (
            "workflow ship/link symlink refused raw a",
            BTreeMap::from([(
                "ship".to_owned(),
                BTreeMap::from([("link".to_owned(), "symlink-raw:61ff".to_owned())]),
            )]),
        ),
        (
            "workflow ship/link symlink refused raw b",
            BTreeMap::from([(
                "ship".to_owned(),
                BTreeMap::from([("link".to_owned(), "symlink-raw:61fe".to_owned())]),
            )]),
        ),
        (
            "workflow ship/agents symlink-dir dot",
            BTreeMap::from([(
                "ship".to_owned(),
                BTreeMap::from([("agents".to_owned(), "symlink-dir:.".to_owned())]),
            )]),
        ),
        (
            "workflow ship/agents symlink-dir sub",
            BTreeMap::from([(
                "ship".to_owned(),
                BTreeMap::from([("agents".to_owned(), "symlink-dir:sub".to_owned())]),
            )]),
        ),
        (
            "workflow ship/alias symlink-file a",
            BTreeMap::from([(
                "ship".to_owned(),
                BTreeMap::from([(
                    "alias.js".to_owned(),
                    "symlink-file:sha256:aaa:lib/a.js".to_owned(),
                )]),
            )]),
        ),
        (
            "workflow ship/alias symlink-file b",
            BTreeMap::from([(
                "ship".to_owned(),
                BTreeMap::from([(
                    "alias.js".to_owned(),
                    "symlink-file:sha256:aaa:lib/b.js".to_owned(),
                )]),
            )]),
        ),
        (
            "workflow ship/alias symlink-file a executable",
            BTreeMap::from([(
                "ship".to_owned(),
                BTreeMap::from([(
                    "alias.js".to_owned(),
                    "symlink-file:sha256:aaa+x:lib/a.js".to_owned(),
                )]),
            )]),
        ),
        (
            "workflow ship/pipe special fifo",
            BTreeMap::from([(
                "ship".to_owned(),
                BTreeMap::from([("pipe".to_owned(), "special:fifo".to_owned())]),
            )]),
        ),
        (
            "workflow ship/pipe special socket",
            BTreeMap::from([(
                "ship".to_owned(),
                BTreeMap::from([("pipe".to_owned(), "special:socket".to_owned())]),
            )]),
        ),
        (
            "workflow ship/pipe_link symlink-special fifo",
            BTreeMap::from([(
                "ship".to_owned(),
                BTreeMap::from([(
                    "pipe_link".to_owned(),
                    "symlink-special:fifo:pipe".to_owned(),
                )]),
            )]),
        ),
        (
            "workflow ship/pipe_link symlink-special socket",
            BTreeMap::from([(
                "ship".to_owned(),
                BTreeMap::from([(
                    "pipe_link".to_owned(),
                    "symlink-special:socket:pipe".to_owned(),
                )]),
            )]),
        ),
        (
            "workflow ship raw-encoded key ff",
            BTreeMap::from([(
                "ship".to_owned(),
                BTreeMap::from([("/raw:61ff".to_owned(), "sha256:aaa".to_owned())]),
            )]),
        ),
        (
            "workflow ship raw-encoded key fe",
            BTreeMap::from([(
                "ship".to_owned(),
                BTreeMap::from([("/raw:61fe".to_owned(), "sha256:aaa".to_owned())]),
            )]),
        ),
        (
            "workflow ship literal utf8 raw:61ff key",
            BTreeMap::from([(
                "ship".to_owned(),
                BTreeMap::from([("raw:61ff".to_owned(), "sha256:aaa".to_owned())]),
            )]),
        ),
    ] {
        assert!(
            hashes.insert(surface_snapshot(&empty_config, &BTreeMap::new(), &workflows).hash),
            "case `{label}` collided with another surface case",
        );
    }
    let empty_workflows = BTreeMap::new();
    for (label, definitions) in [
        (
            "definition agents/coder.md digest a",
            BTreeMap::from([("agents/coder.md".to_owned(), "sha256:aaa".to_owned())]),
        ),
        (
            "definition agents/coder.md digest b",
            BTreeMap::from([("agents/coder.md".to_owned(), "sha256:bbb".to_owned())]),
        ),
        (
            "definition agents/coder.md executable",
            BTreeMap::from([("agents/coder.md".to_owned(), "sha256:aaa+x".to_owned())]),
        ),
        (
            "definition teams/review.md digest a",
            BTreeMap::from([("teams/review.md".to_owned(), "sha256:aaa".to_owned())]),
        ),
        (
            "definition agents/alias.md symlink-file a",
            BTreeMap::from([(
                "agents/alias.md".to_owned(),
                "symlink-file:sha256:aaa:../traits/a.md".to_owned(),
            )]),
        ),
        (
            "definition agents/alias.md symlink-file b",
            BTreeMap::from([(
                "agents/alias.md".to_owned(),
                "symlink-file:sha256:aaa:../traits/b.md".to_owned(),
            )]),
        ),
        (
            "definition agents/alias.md symlink-file a executable",
            BTreeMap::from([(
                "agents/alias.md".to_owned(),
                "symlink-file:sha256:aaa+x:../traits/a.md".to_owned(),
            )]),
        ),
        (
            "definition agents/escape.md refused symlink a",
            BTreeMap::from([(
                "agents/escape.md".to_owned(),
                "symlink:/outside/a.md".to_owned(),
            )]),
        ),
        (
            "definition agents/escape.md refused symlink b",
            BTreeMap::from([(
                "agents/escape.md".to_owned(),
                "symlink:/outside/b.md".to_owned(),
            )]),
        ),
        (
            "definition raw-encoded key ff",
            BTreeMap::from([("agents//raw:61ff".to_owned(), "sha256:aaa".to_owned())]),
        ),
        (
            "definition raw-encoded key fe",
            BTreeMap::from([("agents//raw:61fe".to_owned(), "sha256:aaa".to_owned())]),
        ),
        (
            "definition literal utf8 raw:61ff key",
            BTreeMap::from([("agents/raw:61ff".to_owned(), "sha256:aaa".to_owned())]),
        ),
    ] {
        assert!(
            hashes.insert(surface_snapshot(&empty_config, &definitions, &empty_workflows).hash),
            "case `{label}` collided with another surface case",
        );
    }
}

#[test]
fn auto_fast_profile_keeps_its_executable_surface_shape() {
    // An explicit `fast = false` is a choice that changes argv on resume and
    // under a provider default, so it hashes apart from auto (the surface
    // list covers that); an absent key adds nothing, so pinned hashes hold.
    let bare: ProjectConfig = toml::from_str("[profiles.x]\nharness = \"claude\"\n").expect("bare");
    let empty_definitions = BTreeMap::new();
    let empty_workflows = BTreeMap::new();
    let surface = serde_json::to_value(
        ExecutableSurface::from_parts(&bare, &empty_definitions, &empty_workflows).profiles,
    )
    .expect("profile surface");
    assert!(surface[0].get("fast").is_none(), "{surface}");
    assert!(surface[0].get("code_mode").is_none(), "{surface}");

    // `true` and `false` keep a boolean's bytes; `"auto"` hashes apart from absent.
    let hash = |fields: &str| {
        let config: ProjectConfig =
            toml::from_str(&format!("[profiles.x]\nharness = \"claude\"\n{fields}"))
                .expect("profile");
        let surface = serde_json::to_value(
            ExecutableSurface::from_parts(&config, &empty_definitions, &empty_workflows).profiles,
        )
        .unwrap();
        (surface, executable_surface_hash(&config))
    };
    for (written, spelled) in [("true", "\"on\""), ("false", "\"off\"")] {
        let (surface, boolean) = hash(&format!("fast = {written}\ncode-mode = {written}\n"));
        assert_eq!(
            surface[0]["fast"],
            serde_json::json!(written == "true"),
            "{surface}"
        );
        assert_eq!(
            surface[0]["code_mode"],
            serde_json::json!(written == "true")
        );
        let (_, word) = hash(&format!("fast = {spelled}\ncode-mode = {spelled}\n"));
        assert_eq!(boolean, word, "{written} and {spelled} are one choice");
    }
    let (surface, auto) = hash("fast = \"auto\"\ncode-mode = \"auto\"\n");
    assert_eq!(surface[0]["fast"], "auto", "{surface}");
    assert_eq!(surface[0]["code_mode"], "auto", "{surface}");
    assert_ne!(auto, hash("").1);
    // The legacy `"unset"` reads as `auto` and hashes as it.
    assert_eq!(hash("fast = \"unset\"\ncode-mode = \"unset\"\n").1, auto);
}

#[test]
fn empty_team_signals_preserve_executable_surface_hash() {
    let legacy = "[agents.teams.review]\nlayout = \"coder\"\n[[agents.teams.review.roles]]\nrole = \"coder\"\nprofile = \"codex\"\n";
    let config: ProjectConfig = toml::from_str(legacy).expect("legacy team");
    let explicit: ProjectConfig =
        toml::from_str(&format!("{legacy}signals = []\n")).expect("empty signals");
    let no_pieces: ProjectConfig = toml::from_str(&legacy.replace(
        "layout = \"coder\"\n",
        "layout = \"coder\"\nconsensus = []\n",
    ))
    .expect("empty consensus");
    let empty_definitions = BTreeMap::new();
    let empty_workflows = BTreeMap::new();
    let snapshot = surface_snapshot(&config, &empty_definitions, &empty_workflows);
    assert_eq!(snapshot.hash, executable_surface_hash(&explicit));
    assert_eq!(snapshot.hash, executable_surface_hash(&no_pieces));
    assert_eq!(
        serde_json::to_string(
            &ExecutableSurface::from_parts(&config, &empty_definitions, &empty_workflows).teams
        )
        .expect("team surface"),
        r#"[{"name":"review","layout":"coder","roles":[{"role":"coder","profile":"codex","mode":null,"model":null,"effort":null,"system_prompt_file":null,"append_system_prompt_file":null,"args":null}]}]"#,
    );
}

#[test]
fn project_accounts_apply_only_under_trust_and_leave_old_hashes_alone() {
    let config = tempdir().expect("config root");
    let dir = project_with("[accounts]\nclaude = \"work\"\n");
    assert_eq!(
        project_logins_with_roots(dir.path(), config.path()).expect("project logins"),
        ProjectLogins::Blocked(TrustState::Untrusted),
    );
    grant_with_roots(dir.path(), config.path()).expect("grant");
    assert_eq!(
        project_logins_with_roots(dir.path(), config.path()).expect("project logins"),
        ProjectLogins::Apply(RoomLogins::from([(
            AgentKind::new_unchecked("claude"),
            "work".parse().expect("login name"),
        )])),
    );

    let invalid = project_with("[accounts]\nclaude = \"Work Laptop\"\n");
    assert!(project_logins_with_roots(invalid.path(), config.path()).is_err());

    let config: ProjectConfig = toml::from_str("[env]\nA = \"1\"\n").expect("parse");
    let json = surface_snapshot(&config, &BTreeMap::new(), &BTreeMap::new()).json;
    assert!(!json.contains("accounts"), "{json}");
    assert!(!json.contains("definitions"), "{json}");
    assert!(!json.contains("workflows"), "{json}");

    // A task's account picks the windows its conditions read; it runs nothing, so it stays out
    // of the hash.
    let hash = |text: &str| {
        executable_surface_hash(&toml::from_str::<ProjectConfig>(text).expect("parse task"))
    };
    let row = "[tasks.x]\nargs = [\"true\"]\ntimeout = \"1m\"\n";
    assert_eq!(hash(&format!("{row}account = \"work\"\n")), hash(row));
}

#[test]
fn surface_diff_reports_added_leaf() {
    let diff = executable_surface_diff(
        &serde_json::json!({"env": {}}),
        &serde_json::json!({"env": {"FOO": "1"}}),
    );
    assert_eq!(
        diff,
        vec![SurfaceDiffEntry {
            kind: SurfaceDiffKind::Added,
            path: vec!["env".to_owned(), "FOO".to_owned()],
            granted: None,
            current: Some(serde_json::json!("1")),
        }]
    );
}

#[test]
fn surface_diff_reports_removed_leaf() {
    let diff = executable_surface_diff(
        &serde_json::json!({"env": {"FOO": "1"}}),
        &serde_json::json!({"env": {}}),
    );
    assert_eq!(
        diff,
        vec![SurfaceDiffEntry {
            kind: SurfaceDiffKind::Removed,
            path: vec!["env".to_owned(), "FOO".to_owned()],
            granted: Some(serde_json::json!("1")),
            current: None,
        }]
    );
}

#[test]
fn surface_diff_reports_changed_leaf() {
    let diff = executable_surface_diff(
        &serde_json::json!({"hooks": [{"command": "a"}]}),
        &serde_json::json!({"hooks": [{"command": "b"}]}),
    );
    assert_eq!(
        diff,
        vec![SurfaceDiffEntry {
            kind: SurfaceDiffKind::Changed,
            path: vec!["hooks".to_owned(), "[0]".to_owned(), "command".to_owned()],
            granted: Some(serde_json::json!("a")),
            current: Some(serde_json::json!("b")),
        }]
    );
}

#[test]
fn surface_diff_noops_on_equal_values() {
    let value = serde_json::json!({"hooks": [{"command": "a"}]});
    assert!(executable_surface_diff(&value, &value).is_empty());
}

#[test]
fn unconverted_profiles_and_profileless_configs_keep_pinned_hashes() {
    let unconverted_toml = "[profiles.planner]\nagent = \"claude\"\nargs = \"--safe\"\n\n\
         [subagents.profiles.reviewer]\nagent = \"codex\"\n\n\
         [subagents.profiles.inherit_only]\nmodel = \"inherit\"\n";
    let unconverted: ProjectConfig = toml::from_str(unconverted_toml).unwrap();
    let profileless: ProjectConfig =
        toml::from_str("[[hooks]]\nevent = \"PreToolUse\"\ncommand = \"rimz hooks claude\"\n")
            .unwrap();
    // Pinned against the pre-change tree before `harness`/`extends` entered `ExecutableProfile`.
    assert_eq!(
        executable_surface_hash(&unconverted),
        "sha256:c4118adf4af489f7150db7e5afe331b9593e4ef17fb59c2c9cd3fd0c0fed7f8f",
    );
    assert_eq!(
        executable_surface_hash(&profileless),
        "sha256:30c6655fd7aaa92c4a37a20db523d387bb3197d63bdd818d6a598b1f8e310703",
    );

    // Converting an unconverted row to `harness` drifts the grant once for re-approval, and
    // removing a stray `agent` line beside `harness` changes the hash in both profile tables.
    for section in ["profiles", "subagents.profiles"] {
        let old = project_with(&format!("[{section}.x]\nagent = \"claude\"\n"));
        let home = tempdir().unwrap();
        grant_with_roots(old.path(), home.path()).unwrap();
        std::fs::write(
            old.path().join(CONFIG_REL),
            format!("[{section}.x]\nharness = \"claude\"\n"),
        )
        .unwrap();
        let converted = status_with_roots(old.path(), home.path()).unwrap();
        assert_eq!(
            converted.state,
            TrustState::Stale,
            "{section}: convert agent->harness"
        );

        let both: ProjectConfig = toml::from_str(&format!(
            "[{section}.x]\nharness = \"claude\"\nagent = \"claude\"\n"
        ))
        .unwrap();
        let clean: ProjectConfig =
            toml::from_str(&format!("[{section}.x]\nharness = \"claude\"\n")).unwrap();
        assert_ne!(
            executable_surface_hash(&both),
            executable_surface_hash(&clean),
            "{section}: removing stray agent beside harness must change hash",
        );
        let empty: ProjectConfig = toml::from_str(&format!(
            "[{section}.x]\nharness = \"claude\"\nagent = \"\"\n"
        ))
        .unwrap();
        assert_ne!(
            executable_surface_hash(&empty),
            executable_surface_hash(&clean),
            "{section}: removing a refused empty agent beside harness must change hash",
        );

        // A non-string retired `agent` leaves trust status readable and hashes its raw value.
        let raw_int = project_with(&format!("[{section}.bad]\nagent = 7\n"));
        let raw_home = tempdir().unwrap();
        let report_7 = status_with_roots(raw_int.path(), raw_home.path())
            .unwrap_or_else(|err| panic!("{section}: agent = 7 must stay readable: {err}"));
        assert_eq!(report_7.state, TrustState::Untrusted, "{section}");
        std::fs::write(
            raw_int.path().join(CONFIG_REL),
            format!("[{section}.bad]\nagent = 8\n"),
        )
        .unwrap();
        let report_8 = status_with_roots(raw_int.path(), raw_home.path()).unwrap();
        assert_ne!(
            report_7.current_hash, report_8.current_hash,
            "{section}: raw agent = 7 and agent = 8 must hash apart"
        );
        std::fs::write(
            raw_int.path().join(CONFIG_REL),
            format!("[{section}.bad]\nagent = \"7\"\n"),
        )
        .unwrap();
        let report_str = status_with_roots(raw_int.path(), raw_home.path()).unwrap();
        assert_ne!(
            report_7.current_hash, report_str.current_hash,
            "{section}: raw agent = 7 and agent = \"7\" must hash apart"
        );
    }
}

#[test]
fn auto_approve_role_mode_hashes_apart_from_auto() {
    let auto: ProjectConfig = toml::from_str(
        "[agents.teams.dev]\nlayout = \"lead\"\nroles = [{ role = \"lead\", profile = \"claude\", mode = \"auto\" }]\n",
    )
    .unwrap();
    let auto_approve: ProjectConfig = toml::from_str(
        "[agents.teams.dev]\nlayout = \"lead\"\nroles = [{ role = \"lead\", profile = \"claude\", mode = \"auto-approve\" }]\n",
    )
    .unwrap();
    assert_ne!(
        executable_surface_hash(&auto),
        executable_surface_hash(&auto_approve)
    );
}

fn write_workflow_file(project_root: &Path, name: &str, rel: &str, body: &str) -> PathBuf {
    let path = project_root.join(".rimz/workflows").join(name).join(rel);
    std::fs::create_dir_all(path.parent().expect("parent")).expect("mkdir workflow");
    std::fs::write(&path, body).expect("write workflow file");
    path
}

#[test]
fn workflow_only_project_trust_lifecycle_and_stale_diff() {
    let project = tempdir().expect("project");
    let config = tempdir().expect("config root");
    write_workflow_file(
        project.path(),
        "ship",
        "workflow.js",
        "export default () => 'secret-script-body';\n",
    );
    let helper = write_workflow_file(
        project.path(),
        "ship",
        "lib/helper.js",
        "export const v = 1;",
    );

    let report = status_with_roots(project.path(), config.path()).expect("status");
    assert_eq!(report.state, TrustState::Untrusted);
    assert!(report.current_hash.is_some());
    assert_eq!(report.workflows, vec!["ship".to_owned()]);

    let offer = birth_prompt_with_roots(project.path(), config.path())
        .expect("birth prompt")
        .expect("workflow-only birth offer");
    assert!(!offer.has_config);
    assert_eq!(offer.summary.workflows, vec!["ship".to_owned()]);
    assert_eq!(Some(offer.current_hash.clone()), report.current_hash);

    dismiss_birth_prompt_offer_with_roots(project.path(), config.path(), &offer)
        .expect("dismiss offer");
    assert!(!birth_prompt_due(project.path(), config.path()));

    let granted = grant_with_roots(project.path(), config.path()).expect("grant");
    assert_eq!(granted.state, TrustState::Trusted);
    assert_eq!(granted.workflows, vec!["ship".to_owned()]);
    let record = read_trust_record(&granted.record_path)
        .expect("read record")
        .expect("record present");
    assert!(
        !record.surface_json.contains("secret-script-body"),
        "surface_json must store file digests, not contents: {}",
        record.surface_json
    );
    let parsed: Value = serde_json::from_str(&record.surface_json).expect("parse surface");
    assert!(
        parsed["workflows"]["ship"]["workflow.js"]
            .as_str()
            .is_some_and(|digest| digest.starts_with("sha256:")),
        "{parsed}"
    );
    assert!(
        parsed["workflows"]["ship"]["lib/helper.js"]
            .as_str()
            .is_some_and(|digest| digest.starts_with("sha256:")),
        "{parsed}"
    );

    // Editing a file turns the grant stale and names the workflow and file.
    std::fs::write(&helper, "export const v = 2;").expect("edit helper");
    let stale = status_with_roots(project.path(), config.path()).expect("stale status");
    assert_eq!(stale.state, TrustState::Stale);
    let entries = stale.surface_diff.expect("stale diff");
    assert!(
        entries.iter().any(|entry| {
            entry.kind == SurfaceDiffKind::Changed
                && entry.path == vec!["workflows", "ship", "lib/helper.js"]
        }),
        "{entries:?}"
    );

    // Adding a file enters the diff; re-granting then removing it also drifts to stale.
    let agent = write_workflow_file(
        project.path(),
        "ship",
        "agents/coder.md",
        "---\ndescription: coder\nharness: claude\n---\n",
    );
    let added = status_with_roots(project.path(), config.path()).expect("added status");
    assert_eq!(added.state, TrustState::Stale);
    let entries = added.surface_diff.expect("added diff");
    assert!(
        entries.iter().any(|entry| {
            entry.kind == SurfaceDiffKind::Added
                && entry.path == vec!["workflows", "ship", "agents/coder.md"]
        }),
        "{entries:?}"
    );

    grant_with_roots(project.path(), config.path()).expect("regrant");
    std::fs::remove_file(&agent).expect("remove agent file");
    let removed = status_with_roots(project.path(), config.path()).expect("removed status");
    assert_eq!(removed.state, TrustState::Stale);
    let entries = removed.surface_diff.expect("removed diff");
    assert!(
        entries.iter().any(|entry| {
            entry.kind == SurfaceDiffKind::Removed
                && entry.path == vec!["workflows", "ship", "agents/coder.md"]
        }),
        "{entries:?}"
    );

    // Revoking returns a workflow-only project to untrusted, not no_config.
    let revoked = revoke_with_roots(project.path(), config.path()).expect("revoke");
    assert_eq!(revoked.state, TrustState::Untrusted);
    assert_eq!(revoked.workflows, vec!["ship".to_owned()]);

    // Removing the claiming folder returns the project to no_config.
    std::fs::remove_dir_all(project.path().join(".rimz/workflows/ship")).expect("remove workflow");
    let empty = status_with_roots(project.path(), config.path()).expect("empty status");
    assert_eq!(empty.state, TrustState::NoConfig);
    assert!(empty.workflows.is_empty());
}

#[test]
fn repo_workflow_claim_rule_skips_non_claiming_dot_and_non_utf8_folders() {
    let project = tempdir().expect("project");
    let home = tempdir().expect("home");
    write_workflow_file(project.path(), "script", "workflow.js", "");
    write_workflow_file(
        project.path(),
        "legacy",
        "workflow.toml",
        "name = 'legacy'\n",
    );
    write_workflow_file(project.path(), "notes", "README.md", "not a workflow");
    write_workflow_file(project.path(), ".draft", "workflow.js", "");
    std::fs::write(project.path().join(".rimz/workflows/plain.js"), "").expect("write file");
    #[cfg(unix)]
    {
        use std::ffi::OsString;
        use std::os::unix::ffi::OsStringExt;
        let bad_dir = project
            .path()
            .join(".rimz/workflows")
            .join(OsString::from_vec(vec![b'b', b'a', b'd', 0xff]));
        std::fs::create_dir_all(&bad_dir).expect("mkdir non-utf8");
        std::fs::write(bad_dir.join("workflow.js"), "").expect("write non-utf8 workflow");
    }

    let listed = repo_workflows_with_roots(project.path(), home.path()).expect("repo workflows");
    assert_eq!(listed.state, TrustState::Untrusted);
    assert_eq!(
        listed.folders,
        BTreeMap::from([
            (
                "legacy".to_owned(),
                project.path().join(".rimz/workflows/legacy")
            ),
            (
                "script".to_owned(),
                project.path().join(".rimz/workflows/script")
            ),
        ])
    );

    let report = status_with_roots(project.path(), home.path()).expect("status");
    assert_eq!(
        report.workflows,
        vec!["legacy".to_owned(), "script".to_owned()]
    );
}

#[cfg(unix)]
#[test]
fn repo_workflow_walk_follows_in_folder_symlinks_and_records_refused_links_by_target() {
    use std::os::unix::fs::symlink;

    let outer = tempdir().expect("outer");
    let project = outer.path().join("repo");
    let outside_file = outer.path().join("secret.txt");
    let outside_alt = outer.path().join("other.txt");
    std::fs::write(&outside_file, "outside-a").expect("write outside");
    std::fs::write(&outside_alt, "outside-b").expect("write outside alt");
    let home = tempdir().expect("home");

    write_workflow_file(&project, "ship", "workflow.js", "export default () => 1;\n");
    let real = write_workflow_file(&project, "ship", "lib/real.js", "v1");
    write_workflow_file(&project, "ship", "lib/real_copy.js", "v1");
    write_workflow_file(&project, "ship", "sub/nested.js", "n1");
    let wf = project.join(".rimz/workflows/ship");
    symlink("lib/real.js", wf.join("alias.js")).expect("in-folder file link");
    symlink("sub", wf.join("sub_link")).expect("in-folder dir link");
    symlink("..", wf.join("sub/loop")).expect("in-folder cycle link");
    symlink(&outside_file, wf.join("escape.js")).expect("outside link");
    symlink("./missing.js", wf.join("broken.js")).expect("dangling link");

    let granted = grant_with_roots(&project, home.path()).expect("grant with symlinks");
    assert_eq!(granted.state, TrustState::Trusted);
    let record = read_trust_record(&granted.record_path)
        .expect("read record")
        .expect("record");
    let surface: Value = serde_json::from_str(&record.surface_json).expect("surface json");
    let ship = &surface["workflows"]["ship"];
    let real_digest = ship["lib/real.js"].as_str().expect("real digest");
    assert_eq!(
        ship["alias.js"],
        Value::String(format!("symlink-file:{real_digest}:lib/real.js"))
    );
    assert_eq!(
        ship["sub_link"],
        Value::String("symlink-dir:sub".to_owned())
    );
    assert_eq!(ship["sub/loop"], Value::String("symlink-dir:..".to_owned()));
    assert_eq!(ship["sub_link/nested.js"], ship["sub/nested.js"]);
    assert_eq!(
        ship["sub_link/loop"],
        Value::String("symlink-dir:..".to_owned())
    );
    assert_eq!(
        ship["escape.js"],
        Value::String(format!("symlink:{}", outside_file.display()))
    );
    assert_eq!(
        ship["broken.js"],
        Value::String("symlink:./missing.js".to_owned())
    );

    // Adding an in-folder directory cycle link such as `agents -> .` records the link text
    // and turns the grant stale even though `.` is already in `seen`.
    symlink(".", wf.join("agents")).expect("root cycle link");
    let stale_dir_link = status_with_roots(&project, home.path()).expect("stale after agents -> .");
    assert_eq!(stale_dir_link.state, TrustState::Stale);
    let entries = stale_dir_link.surface_diff.expect("dir link diff");
    assert!(
        entries.iter().any(|entry| {
            entry.kind == SurfaceDiffKind::Added
                && entry.path == vec!["workflows", "ship", "agents"]
                && entry.current == Some(Value::String("symlink-dir:.".to_owned()))
        }),
        "{entries:?}"
    );
    grant_with_roots(&project, home.path()).expect("regrant after agents -> .");

    // Repointing an in-folder file symlink to a sibling with identical bytes still changes
    // its recorded link text and turns the grant stale.
    std::fs::remove_file(wf.join("alias.js")).expect("unlink alias");
    symlink("lib/real_copy.js", wf.join("alias.js")).expect("repoint alias");
    let stale_repoint =
        status_with_roots(&project, home.path()).expect("stale after in-folder repoint");
    assert_eq!(stale_repoint.state, TrustState::Stale);
    grant_with_roots(&project, home.path()).expect("regrant after alias repoint");

    // Editing the target of an in-folder symlink makes the grant stale.
    std::fs::write(&real, "v2").expect("edit real");
    let stale_in = status_with_roots(&project, home.path()).expect("stale after in-folder edit");
    assert_eq!(stale_in.state, TrustState::Stale);
    grant_with_roots(&project, home.path()).expect("regrant");

    // Repointing a refused outside link changes its recorded target and makes the grant stale.
    std::fs::remove_file(wf.join("escape.js")).expect("unlink escape");
    symlink(&outside_alt, wf.join("escape.js")).expect("repoint escape");
    let stale_link = status_with_roots(&project, home.path()).expect("stale after link repoint");
    assert_eq!(stale_link.state, TrustState::Stale);
    let entries = stale_link.surface_diff.expect("link diff");
    assert!(
        entries.iter().any(|entry| {
            entry.kind == SurfaceDiffKind::Changed
                && entry.path == vec!["workflows", "ship", "escape.js"]
        }),
        "{entries:?}"
    );
}

#[cfg(unix)]
#[test]
fn repo_workflow_walk_keys_non_utf8_names_injectively_and_hashes_executable_bit() {
    use std::ffi::OsString;
    use std::os::unix::ffi::OsStringExt;
    use std::os::unix::fs::PermissionsExt;

    let project = tempdir().expect("project");
    let home = tempdir().expect("home");
    write_workflow_file(
        project.path(),
        "ship",
        "workflow.js",
        "export default () => 1;\n",
    );
    let helper = write_workflow_file(project.path(), "ship", "bin/run.sh", "#!/bin/sh\necho hi\n");
    std::fs::set_permissions(&helper, std::fs::Permissions::from_mode(0o644)).expect("chmod 644");

    let wf = project.path().join(".rimz/workflows/ship");
    let name_ff = OsString::from_vec(vec![b'f', 0xff, b'.', b'j', b's']);
    let name_fe = OsString::from_vec(vec![b'f', 0xfe, b'.', b'j', b's']);
    let file_ff = wf.join(&name_ff);
    let file_fe = wf.join(&name_fe);
    let literal_raw = wf.join(format!("raw:{}", hex::encode(b"f\xff.js")));
    let sub = wf.join("sub");
    std::fs::create_dir_all(&sub).expect("mkdir sub");
    let sub_ff = sub.join(&name_ff);
    let sub_literal_raw = sub.join(format!("raw:{}", hex::encode(b"f\xff.js")));
    std::fs::write(&file_ff, "one").expect("write ff");
    std::fs::write(&file_fe, "two").expect("write fe");
    std::fs::write(&literal_raw, "three").expect("write literal raw");
    std::fs::write(&sub_ff, "sub-one").expect("write sub ff");
    std::fs::write(&sub_literal_raw, "sub-three").expect("write sub literal raw");

    let granted = grant_with_roots(project.path(), home.path()).expect("grant");
    assert_eq!(granted.state, TrustState::Trusted);
    let record = read_trust_record(&granted.record_path)
        .expect("read record")
        .expect("record");
    let surface: Value = serde_json::from_str(&record.surface_json).expect("surface json");
    let ship = surface["workflows"]["ship"].as_object().expect("ship map");
    // workflow.js, bin/run.sh, file_ff, file_fe, literal_raw, sub/file_ff, and sub/literal_raw
    // must all keep distinct keys.
    assert_eq!(ship.len(), 7, "{ship:?}");

    // Editing either non-UTF-8 file turns the grant stale (neither overwrote the other).
    std::fs::write(&file_fe, "two-edited").expect("edit fe");
    let stale_fe = status_with_roots(project.path(), home.path()).expect("stale fe");
    assert_eq!(stale_fe.state, TrustState::Stale);
    grant_with_roots(project.path(), home.path()).expect("regrant fe");

    std::fs::write(&file_ff, "one-edited").expect("edit ff");
    let stale_ff = status_with_roots(project.path(), home.path()).expect("stale ff");
    assert_eq!(stale_ff.state, TrustState::Stale);
    grant_with_roots(project.path(), home.path()).expect("regrant ff");

    // Flipping only the executable bit on a helper turns the grant stale.
    std::fs::set_permissions(&helper, std::fs::Permissions::from_mode(0o755)).expect("chmod 755");
    let stale_exec = status_with_roots(project.path(), home.path()).expect("stale +x");
    assert_eq!(stale_exec.state, TrustState::Stale);
    let entries = stale_exec.surface_diff.expect("exec diff");
    assert!(
        entries.iter().any(|entry| {
            entry.kind == SurfaceDiffKind::Changed
                && entry.path == vec!["workflows", "ship", "bin/run.sh"]
                && entry
                    .granted
                    .as_ref()
                    .and_then(Value::as_str)
                    .is_some_and(|v| v.starts_with("sha256:") && !v.ends_with("+x"))
                && entry
                    .current
                    .as_ref()
                    .and_then(Value::as_str)
                    .is_some_and(|v| v.starts_with("sha256:") && v.ends_with("+x"))
        }),
        "{entries:?}"
    );
    grant_with_roots(project.path(), home.path()).expect("regrant +x");

    std::fs::set_permissions(&helper, std::fs::Permissions::from_mode(0o644)).expect("chmod 644");
    let stale_nonexec = status_with_roots(project.path(), home.path()).expect("stale -x");
    assert_eq!(stale_nonexec.state, TrustState::Stale);
}

#[cfg(unix)]
#[test]
fn repo_workflow_walk_records_fifo_without_opening() {
    use std::os::unix::fs::symlink;
    use std::sync::mpsc;
    use std::time::Duration;

    let project = tempdir().expect("project");
    let home = tempdir().expect("home");
    write_workflow_file(
        project.path(),
        "ship",
        "workflow.js",
        "export default () => 1;\n",
    );
    let wf = project.path().join(".rimz/workflows/ship");
    let fifo = wf.join("pipe");
    nix::unistd::mkfifo(
        &fifo,
        nix::sys::stat::Mode::S_IRUSR | nix::sys::stat::Mode::S_IWUSR,
    )
    .expect("mkfifo");
    symlink("pipe", wf.join("pipe_link")).expect("fifo symlink");

    let project_path = project.path().to_path_buf();
    let home_path = home.path().to_path_buf();
    let (tx, rx) = mpsc::channel();
    std::thread::spawn(move || {
        let _ = tx.send(grant_with_roots(&project_path, &home_path));
    });
    let granted = rx
        .recv_timeout(Duration::from_secs(2))
        .expect("trust walk hung on FIFO instead of recording it by kind")
        .expect("grant with fifo");
    assert_eq!(granted.state, TrustState::Trusted);
    let record = read_trust_record(&granted.record_path)
        .expect("read record")
        .expect("record");
    let surface: Value = serde_json::from_str(&record.surface_json).expect("surface json");
    let ship = &surface["workflows"]["ship"];
    assert_eq!(ship["pipe"], Value::String("special:fifo".to_owned()));
    assert_eq!(
        ship["pipe_link"],
        Value::String("symlink-special:fifo:pipe".to_owned())
    );
}

#[test]
fn trust_io_error_escapes_control_characters_in_repository_path() {
    let outer = tempdir().expect("outer");
    let home = tempdir().expect("home");
    let bad_project = outer.path().join("repo\x1b[31m\nfake");
    let rimz_dir = bad_project.join(".rimz");
    std::fs::create_dir_all(&rimz_dir).expect("mkdir .rimz");
    // A regular file at `.rimz/workflows` triggers a root-safe ENOTDIR on `read_dir`.
    std::fs::write(rimz_dir.join("workflows"), "not a directory").expect("write file");

    let err = status_with_roots(&bad_project, home.path())
        .expect_err("file at .rimz/workflows must fail with TrustErr::Io");
    let rendered = err.to_string();
    assert!(
        !rendered.contains('\x1b') && !rendered.contains('\n'),
        "TrustErr::Io must escape control characters: {rendered:?}"
    );
    assert!(
        rendered.contains("\\u{1b}") && rendered.contains("\\n"),
        "TrustErr::Io must preserve visible escapes: {rendered:?}"
    );
}

#[test]
fn rimz_home_workflows_are_excluded() {
    let outer = tempdir().expect("outer");
    // When project_root/.rimz is the RimZ home itself, its workflows are home workflows, never
    // repo workflows.
    let home_project = outer.path().join("home-as-project");
    let rimz_dir = home_project.join(".rimz");
    write_workflow_file(&home_project, "ship", "workflow.js", "");
    let status = status_with_roots(&home_project, &rimz_dir).expect("status");
    assert_eq!(status.state, TrustState::NoConfig);
    assert!(status.workflows.is_empty());
    let listed = repo_workflows_with_roots(&home_project, &rimz_dir).expect("listed");
    assert_eq!(listed.state, TrustState::NoConfig);
    assert!(listed.folders.is_empty());

    // Control: a sibling project whose `.rimz/workflows` is not the home still discovers `ship`.
    let separate_home = outer.path().join("rimz-home");
    let other_project = outer.path().join("other-project");
    write_workflow_file(&other_project, "ship", "workflow.js", "");
    let control = repo_workflows_with_roots(&other_project, &separate_home).expect("control");
    assert_eq!(control.state, TrustState::Untrusted);
    assert_eq!(
        control.folders.keys().cloned().collect::<Vec<_>>(),
        vec!["ship"]
    );
    let crate_entry = repo_workflows(&other_project).expect("crate-visible repo_workflows");
    assert_eq!(crate_entry.state, TrustState::Untrusted);
    assert_eq!(crate_entry.folders, control.folders);
}

#[test]
fn workflow_only_project_leaves_env_logins_and_effective_tables_unblocked() {
    let project = tempdir().expect("project");
    let home = tempdir().expect("home");
    write_workflow_file(
        project.path(),
        "ship",
        "workflow.js",
        "export default () => 1;\n",
    );
    let machine = crate::config::MachineConfig::default();
    let commands = crate::config::CommandsConfig::default();

    // Untrusted workflow-only project blocks nothing and supplies no config tables.
    assert_eq!(
        status_with_roots(project.path(), home.path())
            .expect("untrusted status")
            .state,
        TrustState::Untrusted
    );
    assert_eq!(
        agent_env_with_roots(project.path(), home.path(), "claude").expect("agent env"),
        AgentEnv::Unconfigured
    );
    assert_eq!(
        project_logins_with_roots(project.path(), home.path()).expect("project logins"),
        ProjectLogins::Unconfigured
    );
    assert!(
        crate::config::effective::project_tasks(project.path(), home.path())
            .expect("project tasks")
            .is_none()
    );
    let untrusted =
        crate::config::effective::load_with_roots(&machine, project.path(), home.path())
            .expect("untrusted effective");
    assert!(untrusted.untrusted_lsp_servers.is_empty());
    assert!(untrusted.project_definition_errors().is_empty());
    assert!(
        untrusted
            .block_untrusted_reference(
                crate::config::effective::ProfileScope::Agents,
                Some("claude"),
                &commands,
            )
            .is_ok()
    );

    // Trusted workflow-only project loads machine tables cleanly.
    assert_eq!(
        grant_with_roots(project.path(), home.path())
            .expect("grant")
            .state,
        TrustState::Trusted
    );
    assert_eq!(
        agent_env_with_roots(project.path(), home.path(), "claude").expect("agent env"),
        AgentEnv::Unconfigured
    );
    assert_eq!(
        project_logins_with_roots(project.path(), home.path()).expect("project logins"),
        ProjectLogins::Unconfigured
    );
    assert!(
        crate::config::effective::project_tasks(project.path(), home.path())
            .expect("project tasks")
            .is_none()
    );
    let trusted = crate::config::effective::load_with_roots(&machine, project.path(), home.path())
        .expect("trusted effective");
    assert_eq!(trusted.profiles.0.len(), machine.agents.profiles.0.len());
    assert!(trusted.project_definition_errors().is_empty());
}

fn write_definition_file(project_root: &Path, rel: &str, body: &str) -> PathBuf {
    let path = project_root.join(".rimz").join(rel);
    std::fs::create_dir_all(path.parent().expect("parent")).expect("mkdir definition");
    std::fs::write(&path, body).expect("write definition file");
    path
}

#[test]
fn definitions_only_project_trust_lifecycle_and_stale_diff() {
    let project = tempdir().expect("project");
    let config = tempdir().expect("config root");
    let coder = write_definition_file(
        project.path(),
        "agents/coder.md",
        "---\ndescription: secret-definition-body\nharness: claude\n---\n",
    );
    write_definition_file(project.path(), "traits/concise.md", "Be concise.\n");

    let report = status_with_roots(project.path(), config.path()).expect("status");
    assert_eq!(report.state, TrustState::Untrusted);
    assert!(report.current_hash.is_some());
    assert!(report.workflows.is_empty());
    assert_eq!(
        report.definitions,
        vec!["agents/coder.md".to_owned(), "traits/concise.md".to_owned()]
    );

    let offer = birth_prompt_with_roots(project.path(), config.path())
        .expect("birth prompt")
        .expect("definitions-only birth offer");
    assert!(!offer.has_config);
    assert!(offer.summary.workflows.is_empty());
    assert_eq!(
        offer.summary.definitions,
        vec!["agents/coder.md".to_owned(), "traits/concise.md".to_owned()]
    );
    assert_eq!(Some(offer.current_hash.clone()), report.current_hash);

    dismiss_birth_prompt_offer_with_roots(project.path(), config.path(), &offer)
        .expect("dismiss offer");
    assert!(!birth_prompt_due(project.path(), config.path()));

    let granted = grant_with_roots(project.path(), config.path()).expect("grant");
    assert_eq!(granted.state, TrustState::Trusted);
    assert_eq!(
        granted.definitions,
        vec!["agents/coder.md".to_owned(), "traits/concise.md".to_owned()]
    );
    let record = read_trust_record(&granted.record_path)
        .expect("read record")
        .expect("record present");
    assert!(
        !record.surface_json.contains("secret-definition-body"),
        "surface_json must store file digests, not contents: {}",
        record.surface_json
    );
    let parsed: Value = serde_json::from_str(&record.surface_json).expect("parse surface");
    assert!(
        parsed["definitions"]["agents/coder.md"]
            .as_str()
            .is_some_and(|digest| digest.starts_with("sha256:")),
        "{parsed}"
    );
    assert!(
        parsed["definitions"]["traits/concise.md"]
            .as_str()
            .is_some_and(|digest| digest.starts_with("sha256:")),
        "{parsed}"
    );

    // Editing a definition file turns the grant stale and names the file.
    std::fs::write(
        &coder,
        "---\ndescription: edited-body\nharness: claude\n---\n",
    )
    .expect("edit coder");
    let stale = status_with_roots(project.path(), config.path()).expect("stale status");
    assert_eq!(stale.state, TrustState::Stale);
    let entries = stale.surface_diff.expect("stale diff");
    assert!(
        entries.iter().any(|entry| {
            entry.kind == SurfaceDiffKind::Changed
                && entry.path == vec!["definitions", "agents/coder.md"]
        }),
        "{entries:?}"
    );

    // Adding a definition file enters the diff; re-granting then removing it also drifts to stale.
    grant_with_roots(project.path(), config.path()).expect("regrant");
    let team = write_definition_file(
        project.path(),
        "teams/review.md",
        "---\ndescription: Review\n---\n",
    );
    let added = status_with_roots(project.path(), config.path()).expect("added status");
    assert_eq!(added.state, TrustState::Stale);
    let entries = added.surface_diff.expect("added diff");
    assert!(
        entries.iter().any(|entry| {
            entry.kind == SurfaceDiffKind::Added
                && entry.path == vec!["definitions", "teams/review.md"]
        }),
        "{entries:?}"
    );

    grant_with_roots(project.path(), config.path()).expect("regrant after add");
    std::fs::remove_file(&team).expect("remove team");
    let removed = status_with_roots(project.path(), config.path()).expect("removed status");
    assert_eq!(removed.state, TrustState::Stale);
    let entries = removed.surface_diff.expect("removed diff");
    assert!(
        entries.iter().any(|entry| {
            entry.kind == SurfaceDiffKind::Removed
                && entry.path == vec!["definitions", "teams/review.md"]
        }),
        "{entries:?}"
    );

    // Revoking returns a definitions-only project to untrusted, not no_config.
    let revoked = revoke_with_roots(project.path(), config.path()).expect("revoke");
    assert_eq!(revoked.state, TrustState::Untrusted);
    assert_eq!(
        revoked.definitions,
        vec!["agents/coder.md".to_owned(), "traits/concise.md".to_owned()]
    );

    // When `<project>/.rimz` is the RimZ home itself, definitions belong to home, not the repo.
    let home_status =
        status_with_roots(project.path(), &project.path().join(".rimz")).expect("home status");
    assert_eq!(home_status.state, TrustState::NoConfig);
    assert!(home_status.definitions.is_empty());

    // Removing all definition files returns the project to no_config.
    std::fs::remove_file(&coder).expect("remove coder");
    std::fs::remove_file(project.path().join(".rimz/traits/concise.md")).expect("remove concise");
    let empty = status_with_roots(project.path(), config.path()).expect("empty status");
    assert_eq!(empty.state, TrustState::NoConfig);
    assert!(empty.definitions.is_empty());
}

#[cfg(unix)]
#[test]
fn repo_definitions_hash_allowed_symlinks_and_refused_links_without_reading_outside() {
    use std::os::unix::fs::symlink;

    let outer = tempdir().expect("outer");
    let project = outer.path().join("repo");
    let home = tempdir().expect("home");
    let outside_a = outer.path().join("outside-a.md");
    let outside_b = outer.path().join("outside-b.md");
    let outside_teams = outer.path().join("outside-teams");
    std::fs::write(&outside_a, "outside-v1").expect("outside a");
    std::fs::write(&outside_b, "outside-v2").expect("outside b");
    std::fs::create_dir_all(&outside_teams).expect("outside teams");
    std::fs::write(outside_teams.join("leak.md"), "leak").expect("outside team file");

    let real = write_definition_file(&project, "traits/real.md", "v1");
    write_definition_file(&project, "traits/real_copy.md", "v1");
    let rimz_dir = project.join(".rimz");
    std::fs::create_dir_all(rimz_dir.join("agents")).expect("mkdir agents");
    symlink("../traits/real.md", rimz_dir.join("agents/alias.md")).expect("in-rimz link");
    symlink(&outside_a, rimz_dir.join("agents/escape.md")).expect("outside link");
    symlink("./missing.md", rimz_dir.join("agents/dangling.md")).expect("dangling link");
    symlink(&outside_teams, rimz_dir.join("teams")).expect("outside teams dir link");

    let granted = grant_with_roots(&project, home.path()).expect("grant with links");
    assert_eq!(granted.state, TrustState::Trusted);
    let record = read_trust_record(&granted.record_path)
        .expect("read record")
        .expect("record");
    let surface: Value = serde_json::from_str(&record.surface_json).expect("surface json");
    let defs = &surface["definitions"];
    let real_digest = defs["traits/real.md"].as_str().expect("real digest");
    assert_eq!(
        defs["agents/alias.md"],
        Value::String(format!("symlink-file:{real_digest}:../traits/real.md"))
    );
    assert_eq!(
        defs["agents/escape.md"],
        Value::String(format!("symlink:{}", outside_a.display()))
    );
    assert_eq!(
        defs["agents/dangling.md"],
        Value::String("symlink:./missing.md".to_owned())
    );
    assert_eq!(
        defs["teams"],
        Value::String(format!("symlink:{}", outside_teams.display()))
    );
    assert!(defs.get("teams/leak.md").is_none(), "{defs}");

    // Editing the outside target of a refused link does not change the hash (never read).
    std::fs::write(&outside_a, "outside-v1-edited").expect("edit outside");
    assert_eq!(
        status_with_roots(&project, home.path())
            .expect("status after outside edit")
            .state,
        TrustState::Trusted
    );

    // Editing the target of an in-`.rimz/` symlink stales the grant.
    std::fs::write(&real, "v2").expect("edit real");
    assert_eq!(
        status_with_roots(&project, home.path())
            .expect("status after in-rimz edit")
            .state,
        TrustState::Stale
    );
    grant_with_roots(&project, home.path()).expect("regrant");

    // Repointing an in-`.rimz/` symlink to an identical-bytes sibling still stales the grant.
    std::fs::write(&real, "v1").expect("restore v1");
    grant_with_roots(&project, home.path()).expect("regrant v1");
    std::fs::remove_file(rimz_dir.join("agents/alias.md")).expect("unlink alias");
    symlink("../traits/real_copy.md", rimz_dir.join("agents/alias.md")).expect("repoint alias");
    assert_eq!(
        status_with_roots(&project, home.path())
            .expect("status after alias repoint")
            .state,
        TrustState::Stale
    );
    grant_with_roots(&project, home.path()).expect("regrant after repoint");

    // Repointing a refused outside link changes its link text and stales the grant.
    std::fs::remove_file(rimz_dir.join("agents/escape.md")).expect("unlink escape");
    symlink(&outside_b, rimz_dir.join("agents/escape.md")).expect("repoint escape");
    let stale_escape = status_with_roots(&project, home.path()).expect("stale after escape");
    assert_eq!(stale_escape.state, TrustState::Stale);
    let entries = stale_escape.surface_diff.expect("escape diff");
    assert!(
        entries.iter().any(|entry| {
            entry.kind == SurfaceDiffKind::Changed
                && entry.path == vec!["definitions", "agents/escape.md"]
        }),
        "{entries:?}"
    );
}

#[cfg(unix)]
#[test]
fn repo_workflows_never_read_or_hash_folders_escaping_dot_rimz() {
    use std::os::unix::fs::symlink;
    use std::sync::mpsc;
    use std::time::Duration;

    let outer = tempdir().expect("outer");
    let home = tempdir().expect("home");
    let outside_wf = outer.path().join("outside-wf");
    std::fs::create_dir_all(&outside_wf).expect("mkdir outside wf");
    std::fs::write(
        outside_wf.join("workflow.js"),
        "export default () => 'outside-secret';\n",
    )
    .expect("write outside workflow");
    nix::unistd::mkfifo(
        &outside_wf.join("trap-fifo"),
        nix::sys::stat::Mode::S_IRUSR | nix::sys::stat::Mode::S_IWUSR,
    )
    .expect("mkfifo");

    // 1. Escaping and dangling workflow folder symlinks are refused without reading targets; an
    //    in-`.rimz/` workflow folder symlink stays allowed.
    let project = outer.path().join("repo");
    let wf_dir = project.join(".rimz/workflows");
    std::fs::create_dir_all(&wf_dir).expect("mkdir workflows");
    let shared_wf = project.join(".rimz/shared-wf/in_rimz");
    std::fs::create_dir_all(&shared_wf).expect("mkdir shared wf");
    std::fs::write(shared_wf.join("workflow.js"), "export default () => 1;\n")
        .expect("write shared wf");
    symlink(&outside_wf, wf_dir.join("escape")).expect("escape symlink");
    symlink("./missing", wf_dir.join("dangling")).expect("dangling symlink");

    // With only refused links, status is NoConfig (nothing hashed) and refused entries are kept.
    let project_path = project.clone();
    let home_path = home.path().to_path_buf();
    let (tx, rx) = mpsc::channel();
    std::thread::spawn(move || {
        let _ = tx.send(repo_workflows_with_roots(&project_path, &home_path));
    });
    let only_refused = rx
        .recv_timeout(Duration::from_secs(2))
        .expect("discover must not hang on outside workflow")
        .expect("repo workflows with only refused links");
    assert_eq!(only_refused.state, TrustState::NoConfig);
    assert!(only_refused.folders.is_empty(), "{only_refused:?}");
    assert!(
        only_refused.refused.get("escape").is_some_and(
            |msg| msg.contains("escape") && msg.contains(&outside_wf.display().to_string())
        ),
        "{only_refused:?}"
    );
    assert!(
        only_refused
            .refused
            .get("dangling")
            .is_some_and(|msg| msg.contains("dangling") && msg.contains("./missing")),
        "{only_refused:?}"
    );

    // Defensive check: `hash_workflow_folders` itself refuses to read/hash a folder outside
    // canonical `.rimz/`.
    let canon_rimz = project.join(".rimz").canonicalize().expect("canon rimz");
    let direct_hashed = hash_workflow_folders(
        Some(&canon_rimz),
        &BTreeMap::from([("escape".to_owned(), wf_dir.join("escape"))]),
    )
    .expect("direct hash_workflow_folders");
    assert!(direct_hashed.is_empty(), "{direct_hashed:?}");

    // Adding an in-`.rimz/` symlinked folder discovers and hashes only that folder.
    symlink("../shared-wf/in_rimz", wf_dir.join("in_rimz")).expect("in-rimz symlink");
    let granted = grant_with_roots(&project, home.path()).expect("grant");
    assert_eq!(granted.state, TrustState::Trusted);
    assert_eq!(granted.workflows, vec!["in_rimz".to_owned()]);
    let record = read_trust_record(&granted.record_path)
        .expect("read record")
        .expect("record");
    assert!(
        !record.surface_json.contains("escape") && !record.surface_json.contains("outside-wf"),
        "{}",
        record.surface_json
    );
    let machine = crate::config::MachineConfig::default();
    crate::config::effective::load_with_roots(&machine, &project, home.path())
        .expect("room still opens with escaping workflow link");

    // 2. `.rimz/workflows` itself linking outside `.rimz/` is never read; room opens; `refused_dir`
    //    names the link.
    let dir_escape = outer.path().join("repo-dir-escape");
    let outside_all = outer.path().join("outside-workflows");
    std::fs::create_dir_all(outside_all.join("steal")).expect("mkdir outside workflows");
    std::fs::write(
        outside_all.join("steal/workflow.js"),
        "export default () => 'stolen';\n",
    )
    .expect("write outside steal");
    std::fs::create_dir_all(dir_escape.join(".rimz")).expect("mkdir .rimz");
    symlink(&outside_all, dir_escape.join(".rimz/workflows")).expect("workflows dir symlink");

    let listed = repo_workflows_with_roots(&dir_escape, home.path()).expect("dir escape");
    assert_eq!(listed.state, TrustState::NoConfig);
    assert!(listed.folders.is_empty(), "{listed:?}");
    assert!(
        listed.refused_dir.as_deref().is_some_and(|msg| {
            msg.contains(".rimz/workflows") && msg.contains(&outside_all.display().to_string())
        }),
        "{listed:?}"
    );
    crate::config::effective::load_with_roots(&machine, &dir_escape, home.path())
        .expect("room still opens when .rimz/workflows links outside");
}
