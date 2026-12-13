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
}

fn birth_prompt_due(project_root: &Path, config_root: &Path) -> bool {
    birth_prompt_with_roots(project_root, config_root)
        .expect("birth prompt")
        .is_some()
}

#[test]
fn blocked_fix_distinguishes_stale_from_untrusted() {
    assert!(blocked_fix(TrustState::Stale).contains("since your last grant\n"));
    assert!(blocked_fix(TrustState::Untrusted).starts_with("review the project's command paths"));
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
    let project = project_with("[accounts]\nclaude = 'work'\n");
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
fn serialize_errors_distinguish_trust_record_and_dismissals() {
    let ser_err = || toml::to_string_pretty(&()).expect_err("unit cannot serialize as TOML root");
    let source_msg = ser_err().to_string();

    let folder = TrustErr::FolderTrustSerialize(ser_err());
    assert_eq!(
        folder.to_string(),
        format!("serializing folder trust dismissal: {source_msg}")
    );
    assert!(!folder.to_string().contains("trust record"));
    assert!(std::error::Error::source(&folder).is_some());

    let birth = TrustErr::BirthPromptSerialize(ser_err());
    assert_eq!(
        birth.to_string(),
        format!("serializing birth prompt dismissal: {source_msg}")
    );
    assert!(!birth.to_string().contains("trust record"));
    assert!(std::error::Error::source(&birth).is_some());

    let record = TrustErr::RecordSerialize(ser_err());
    assert_eq!(
        record.to_string(),
        format!("serializing trust record: {source_msg}")
    );
    assert!(std::error::Error::source(&record).is_some());
}

#[test]
fn fresh_config_reports_untrusted() {
    let dir = project_with("[accounts]\nclaude = \"work\"\n");
    let config = tempdir().expect("config root");
    let report = status_with_roots(dir.path(), config.path()).expect("status");
    assert_eq!(report.state, TrustState::Untrusted);
    assert!(report.current_hash.is_some());
    assert!(report.granted_hash.is_none());
}

#[test]
fn birth_prompt_offers_current_hash_and_summary_for_untrusted_config() {
    let dir = project_with(
        "[tasks.sync]\nargs = [\"git\", \"pull\"]\ntimeout = \"5m\"\nevery = \"1h\"\n",
    );
    write_definition_file(
        dir.path(),
        "agents/planner.md",
        "---\nharness: claude\n---\n",
    );
    write_definition_file(
        dir.path(),
        "teams/review.md",
        "---\nroles:\n  - role: planner\n    profile: planner\n---\nReview.\n",
    );
    let config = tempdir().expect("config root");
    let offer = birth_prompt_with_roots(dir.path(), config.path())
        .expect("birth prompt")
        .expect("offer");
    let report = status_with_roots(dir.path(), config.path()).expect("status");

    assert_eq!(Some(offer.current_hash), report.current_hash);
    assert_eq!(offer.summary.task_names, vec!["sync".to_owned()]);
    assert_eq!(
        offer.summary.definitions,
        vec!["agents/planner.md".to_owned(), "teams/review.md".to_owned()]
    );
}

#[test]
fn birth_prompt_dismissal_suppresses_until_surface_changes_and_grant_cleans_it() {
    let dir = project_with("[accounts]\nclaude = \"work\"\n");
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
        "[accounts]\nclaude = \"personal\"\n",
    )
    .expect("rewrite");
    assert!(birth_prompt_due(dir.path(), config.path()));

    grant_with_roots(dir.path(), config.path()).expect("grant");
    assert!(!dismissal_path.exists());
}

#[test]
fn grant_pins_hash_and_returns_trusted() {
    let dir = project_with("[accounts]\nclaude = \"work\"\n");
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
    let dir = project_with("[lsp.servers.rust]\ncommand = [\"rust-analyzer\"]\n");
    let config = tempdir().expect("config root");
    grant_with_roots(dir.path(), config.path()).expect("grant");

    std::fs::write(
        dir.path().join(".rimz/config.toml"),
        "[lsp.servers.rust]\ncommand = [\"other-lsp\"]\n",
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
            && entry.path
                == vec![
                    "lsp_servers".to_owned(),
                    "[0]".to_owned(),
                    "command".to_owned(),
                    "[0]".to_owned(),
                ]
            && entry.granted == Some(serde_json::json!("rust-analyzer"))
            && entry.current == Some(serde_json::json!("other-lsp"))
    }));
}

#[test]
fn retired_toml_profile_and_team_rows_do_not_enter_the_trust_hash() {
    let baseline = executable_surface_hash(&ProjectConfig::default());
    for (before, after) in [
        (
            "[profiles.planner]\nharness = \"claude\"\nargs = \"--safe\"\n",
            "[profiles.planner]\nharness = \"codex\"\nappend-system-prompt-file = \"x.md\"\n",
        ),
        (
            "[subagents.profiles.reviewer]\nextends = \"base\"\nagent = 7\n",
            "[subagents.profiles.reviewer]\nextends = \"other\"\nagent = \"claude\"\n",
        ),
        (
            "[[agents.teams.review.roles]]\nrole = \"lead\"\nprofile = \"claude\"\n",
            "[agents.teams.review]\nlayout = \"lead\"\n[[agents.teams.review.roles]]\nrole = \"lead\"\nprofile = \"codex\"\nmode = \"auto-approve\"\n",
        ),
    ] {
        let dir = project_with(before);
        let config = tempdir().expect("config root");
        let granted = grant_with_roots(dir.path(), config.path()).expect("grant");
        assert_eq!(granted.current_hash.as_deref(), Some(baseline.as_str()));

        std::fs::write(dir.path().join(".rimz/config.toml"), after).expect("rewrite");

        let report = status_with_roots(dir.path(), config.path()).expect("status");
        assert_eq!(report.state, TrustState::Trusted, "{before} -> {after}");
        assert_eq!(report.current_hash, report.granted_hash);
    }
}

#[test]
fn unknown_non_command_field_does_not_change_hash() {
    let base = project_with(
        "display_name = \"Query Engine\"\n\n[profiles.x]\nharness = \"claude\"\n\n[accounts]\nclaude = \"work\"\n",
    );
    let extra = project_with(
        "display_name = \"Query Engine dev\"\nsidebar = true\n\n[profiles.x]\nharness = \"claude\"\nsubagents = [\"explorer\"]\n\n[accounts]\nclaude = \"work\"\n\n[packs]\nexpect = ['crew/crew']\n",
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
            format!("{text}\n[accounts]\nclaude = 'work'\n"),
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
fn repo_task_without_condition_or_each_worktree_fields_keeps_base_hash() {
    let config: ProjectConfig = toml::from_str(
        "[tasks.nightly]\nkind = \"shell\"\nargs = [\"cargo\", \"test\"]\ntimeout = \"15m\"\ncron = \"0 7 * * 1-5\"\n",
    )
    .unwrap();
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
    let base = project_with("[accounts]\nclaude = \"work\"\n");
    let extra = project_with(
        "[accounts]\nclaude = \"work\"\n\n[notifications]\ntitle = \"{{task}}\"\n[[notifications.handler]]\ncommand = \"ntfy publish rimz {{body}}\"\n",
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
    let dir = project_with("[accounts]\nclaude = \"work\"\n");
    let config = tempdir().expect("config root");
    grant_with_roots(dir.path(), config.path()).expect("grant");
    let revoked = revoke_with_roots(dir.path(), config.path()).expect("revoke");
    assert_eq!(revoked.state, TrustState::Untrusted);
    assert!(!revoked.record_path.exists());
}

#[test]
fn grant_record_stores_canonical_surface_json() {
    let dir = project_with("[accounts]\nclaude = \"work\"\n");
    let config = tempdir().expect("config root");
    let granted = grant_with_roots(dir.path(), config.path()).expect("grant");
    let record = read_toml::<TrustRecord>(&granted.record_path)
        .expect("read trust record")
        .expect("record present");
    let parsed: Value = serde_json::from_str(&record.surface_json).expect("surface json");
    assert_eq!(parsed["accounts"]["claude"], "work");
}

#[test]
fn trust_record_without_surface_json_fails_to_parse() {
    let dir = project_with("[accounts]\nclaude = \"work\"\n");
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
        TrustErr::Parse { path, diagnosis } => {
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
    let dir = project_with("[accounts]\nclaude = \"work\"\n");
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
        "[accounts]\nclaude = \"personal\"\n",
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
    let dir = project_with("[accounts]\nclaude = \"work\"\n");
    let config = tempdir().expect("config root");
    grant_with_roots(dir.path(), config.path()).expect("grant");
    std::fs::write(
        dir.path().join(CONFIG_REL),
        "[accounts]\nclaude = \"personal\"\n",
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

    let no_env = project_with("[[agents]]\nname = \"claude\"\n");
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
        "[[agents]]\nname = \"codex\"\n",
        "[[agents]]\nname = \"claude\"\nenv = { PATH = \"/opt/llms/bin\" }\n",
        "[[agents]]\nname = \"claude\"\nenv = { PATH = \"/opt/other/bin\" }\n",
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
        let workflows: BTreeMap<String, WorkflowSurface> = workflows
            .into_iter()
            .map(|(name, files)| (name, WorkflowSurface::Files(files)))
            .collect();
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

    let config: ProjectConfig =
        toml::from_str("[[agents]]\nname = \"claude\"\nenv = { A = \"1\" }\n").expect("parse");
    let json = surface_snapshot(&config, &BTreeMap::new(), &BTreeMap::new()).json;
    assert!(!json.contains("accounts"), "{json}");
    assert!(!json.contains("definitions"), "{json}");
    assert!(!json.contains("workflows"), "{json}");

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
fn surface_diff_for_record_reparses_rich_task_values() {
    let rich = |flt: &str| {
        let config: ProjectConfig = toml::from_str(&format!(
            "[tasks.rich]\nkind = \"shell\"\nargs = {{ pos = 7, neg = -3, flt = {flt}, nan = nan, inf = inf, ok = true, when = 2026-01-01T00:00:00Z, list = [\"x\", {{ nested = 4 }}] }}\n"
        ))
        .expect("parse rich config");
        surface_snapshot(&config, &BTreeMap::new(), &BTreeMap::new())
    };
    let granted = rich("1.5");
    let record = TrustRecord {
        project_root: PathBuf::from("/project"),
        surface_hash: granted.hash.clone(),
        surface_json: granted.json.clone(),
        granted_at: Timestamp::now(),
    };
    let record_path = Path::new("/home/trust.toml");

    let unchanged = surface_diff_for_record(record_path, &record, &granted.json)
        .expect("rich granted surface reparses");
    assert!(unchanged.is_empty(), "{unchanged:?}");

    let changed = surface_diff_for_record(record_path, &record, &rich("2.5").json)
        .expect("rich current surface reparses");
    assert_eq!(changed.len(), 1, "{changed:?}");
    assert_eq!(changed[0].kind, SurfaceDiffKind::Changed);
    assert_eq!(changed[0].path.last().map(String::as_str), Some("flt"));
    assert_eq!(changed[0].granted, Some(Value::from(1.5)));
    assert_eq!(changed[0].current, Some(Value::from(2.5)));
}

#[test]
fn unconverted_profiles_and_profileless_configs_keep_pinned_hashes() {
    let unconverted_toml = "[profiles.planner]\nagent = \"claude\"\nargs = \"--safe\"\n\n\
         [subagents.profiles.reviewer]\nagent = \"codex\"\n\n\
         [subagents.profiles.inherit_only]\nmodel = \"inherit\"\n";
    let unconverted: ProjectConfig = toml::from_str(unconverted_toml).unwrap();
    let profileless: ProjectConfig =
        toml::from_str("[[agents]]\nname = \"claude\"\nenv = { PATH = \"/opt/llms/bin\" }\n")
            .unwrap();
    assert_eq!(
        executable_surface_hash(&profileless),
        "sha256:7735cd54dfd20135f70a2dc558edcfe12e6fdbf0e49007adbe1812cae85fbb4d",
    );
    assert_eq!(
        executable_surface_hash(&unconverted),
        executable_surface_hash(&ProjectConfig::default()),
    );
    assert_ne!(
        executable_surface_hash(&unconverted),
        "sha256:c4118adf4af489f7150db7e5afe331b9593e4ef17fb59c2c9cd3fd0c0fed7f8f",
    );

    for section in ["profiles", "subagents.profiles"] {
        let raw_int = project_with(&format!(
            "[{section}.bad]\nagent = 7\nappend-system-prompt-file = \"x.md\"\n"
        ));
        let raw_home = tempdir().unwrap();
        let report = status_with_roots(raw_int.path(), raw_home.path())
            .unwrap_or_else(|err| panic!("{section}: retired row must stay readable: {err}"));
        assert_eq!(report.state, TrustState::Untrusted, "{section}");
    }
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
    let record = read_toml::<TrustRecord>(&granted.record_path)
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

    let revoked = revoke_with_roots(project.path(), config.path()).expect("revoke");
    assert_eq!(revoked.state, TrustState::Untrusted);
    assert_eq!(revoked.workflows, vec!["ship".to_owned()]);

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
    let record = read_toml::<TrustRecord>(&granted.record_path)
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

    std::fs::remove_file(wf.join("alias.js")).expect("unlink alias");
    symlink("lib/real_copy.js", wf.join("alias.js")).expect("repoint alias");
    let stale_repoint =
        status_with_roots(&project, home.path()).expect("stale after in-folder repoint");
    assert_eq!(stale_repoint.state, TrustState::Stale);
    grant_with_roots(&project, home.path()).expect("regrant after alias repoint");

    std::fs::write(&real, "v2").expect("edit real");
    let stale_in = status_with_roots(&project, home.path()).expect("stale after in-folder edit");
    assert_eq!(stale_in.state, TrustState::Stale);
    grant_with_roots(&project, home.path()).expect("regrant");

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
    let record = read_toml::<TrustRecord>(&granted.record_path)
        .expect("read record")
        .expect("record");
    let surface: Value = serde_json::from_str(&record.surface_json).expect("surface json");
    let ship = surface["workflows"]["ship"].as_object().expect("ship map");
    assert_eq!(ship.len(), 7, "{ship:?}");

    std::fs::write(&file_fe, "two-edited").expect("edit fe");
    let stale_fe = status_with_roots(project.path(), home.path()).expect("stale fe");
    assert_eq!(stale_fe.state, TrustState::Stale);
    grant_with_roots(project.path(), home.path()).expect("regrant fe");

    std::fs::write(&file_ff, "one-edited").expect("edit ff");
    let stale_ff = status_with_roots(project.path(), home.path()).expect("stale ff");
    assert_eq!(stale_ff.state, TrustState::Stale);
    grant_with_roots(project.path(), home.path()).expect("regrant ff");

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
    let record = read_toml::<TrustRecord>(&granted.record_path)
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
fn trust_parse_and_record_surface_errors_escape_control_characters_in_paths() {
    let outer = tempdir().expect("outer");
    let home = tempdir().expect("home");
    let bad_project = outer.path().join("repo\x1b[31m\nfake");
    let rimz_dir = bad_project.join(".rimz");
    std::fs::create_dir_all(&rimz_dir).expect("mkdir .rimz");
    let config_path = rimz_dir.join("config.toml");
    std::fs::write(&config_path, "[accounts\n").expect("write broken config");

    let parse_err = status_with_roots(&bad_project, home.path())
        .expect_err("broken .rimz/config.toml must fail with TrustErr::Parse");
    assert!(
        matches!(parse_err, TrustErr::Parse { .. }),
        "expected TrustErr::Parse, got {parse_err:?}"
    );
    let rendered_parse = parse_err.to_string();
    assert_eq!(
        rendered_parse,
        format!(
            "cannot load {} — the file has a TOML error",
            display_path(&config_path)
        )
    );
    assert!(!rendered_parse.contains('\x1b') && !rendered_parse.contains('\n'));
    assert!(rendered_parse.contains("\\u{1b}") && rendered_parse.contains("\\n"));

    let good_project = project_with("[accounts]\nclaude = \"work\"\n");
    let bad_home = outer.path().join("home\x1b[31m\nfake");
    let workspace_id = WorkspaceId::from_project_root(good_project.path());
    let record_path = trust_record_path(&bad_home, &workspace_id);
    let original = read_project_config(&good_project.path().join(CONFIG_REL))
        .expect("read config")
        .expect("config present");
    let record = TrustRecord {
        project_root: good_project.path().to_path_buf(),
        surface_hash: executable_surface_hash(&original),
        surface_json: "not-json".to_owned(),
        granted_at: Timestamp::now(),
    };
    write_bytes_atomically(
        &record_path,
        toml::to_string_pretty(&record)
            .expect("serialize record")
            .as_bytes(),
    )
    .expect("write record");
    std::fs::write(
        good_project.path().join(CONFIG_REL),
        "[accounts]\nclaude = \"personal\"\n",
    )
    .expect("rewrite config");

    let surface_err = status_with_roots(good_project.path(), &bad_home)
        .expect_err("corrupt stored surface_json must fail with TrustErr::RecordSurfaceJson");
    let source_msg = match &surface_err {
        TrustErr::RecordSurfaceJson { source, .. } => source.to_string(),
        other => panic!("expected TrustErr::RecordSurfaceJson, got {other:?}"),
    };
    let rendered_surface = surface_err.to_string();
    assert_eq!(
        rendered_surface,
        format!(
            "parsing stored surface json in trust record at {}: {source_msg}",
            display_path(&record_path)
        )
    );
    assert!(!rendered_surface.contains('\x1b') && !rendered_surface.contains('\n'));
    assert!(rendered_surface.contains("\\u{1b}") && rendered_surface.contains("\\n"));
}

#[test]
fn rimz_home_workflows_are_excluded() {
    let outer = tempdir().expect("outer");
    let home_project = outer.path().join("home-as-project");
    let rimz_dir = home_project.join(".rimz");
    write_workflow_file(&home_project, "ship", "workflow.js", "");
    let status = status_with_roots(&home_project, &rimz_dir).expect("status");
    assert_eq!(status.state, TrustState::NoConfig);
    assert!(status.workflows.is_empty());
    let listed = repo_workflows_with_roots(&home_project, &rimz_dir).expect("listed");
    assert_eq!(listed.state, TrustState::NoConfig);
    assert!(listed.folders.is_empty());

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
    let record = read_toml::<TrustRecord>(&granted.record_path)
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

    let revoked = revoke_with_roots(project.path(), config.path()).expect("revoke");
    assert_eq!(revoked.state, TrustState::Untrusted);
    assert_eq!(
        revoked.definitions,
        vec!["agents/coder.md".to_owned(), "traits/concise.md".to_owned()]
    );

    let home_status =
        status_with_roots(project.path(), &project.path().join(".rimz")).expect("home status");
    assert_eq!(home_status.state, TrustState::NoConfig);
    assert!(home_status.definitions.is_empty());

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
    let record = read_toml::<TrustRecord>(&granted.record_path)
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

    std::fs::write(&outside_a, "outside-v1-edited").expect("edit outside");
    assert_eq!(
        status_with_roots(&project, home.path())
            .expect("status after outside edit")
            .state,
        TrustState::Trusted
    );

    std::fs::write(&real, "v2").expect("edit real");
    assert_eq!(
        status_with_roots(&project, home.path())
            .expect("status after in-rimz edit")
            .state,
        TrustState::Stale
    );
    grant_with_roots(&project, home.path()).expect("regrant");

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

    let project = outer.path().join("repo");
    let wf_dir = project.join(".rimz/workflows");
    std::fs::create_dir_all(&wf_dir).expect("mkdir workflows");
    let shared_wf = project.join(".rimz/shared-wf/in_rimz");
    std::fs::create_dir_all(&shared_wf).expect("mkdir shared wf");
    std::fs::write(shared_wf.join("workflow.js"), "export default () => 1;\n")
        .expect("write shared wf");
    symlink(&outside_wf, wf_dir.join("escape")).expect("escape symlink");
    symlink("./missing", wf_dir.join("dangling")).expect("dangling symlink");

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

    symlink("../shared-wf/in_rimz", wf_dir.join("in_rimz")).expect("in-rimz symlink");
    let granted = grant_with_roots(&project, home.path()).expect("grant");
    assert_eq!(granted.state, TrustState::Trusted);
    assert_eq!(granted.workflows, vec!["in_rimz".to_owned()]);
    let record = read_toml::<TrustRecord>(&granted.record_path)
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

#[cfg(unix)]
#[test]
fn linked_dot_rimz_keeps_trunk_hash_workflows_and_contains_definitions_against_target() {
    use std::os::unix::fs::symlink;

    let outer = tempfile::tempdir().expect("outer");
    let home = tempfile::tempdir().expect("home");
    let project = outer.path().join("project");
    let target = outer.path().join("shared-rimz");
    std::fs::create_dir_all(&project).expect("project");
    std::fs::create_dir_all(target.join("workflows/ship")).expect("target workflows");
    std::fs::write(
        target.join("config.toml"),
        "[accounts]\nclaude = \"work\"\n",
    )
    .expect("config.toml");
    std::fs::write(
        target.join("workflows/ship/workflow.js"),
        "export default () => 1;\n",
    )
    .expect("workflow.js");
    symlink(&target, project.join(".rimz")).expect("symlink .rimz");

    let report = status_with_roots(&project, home.path()).expect("inspect linked .rimz");
    assert_eq!(report.state, TrustState::Untrusted);
    assert_eq!(report.workflows, vec!["ship".to_owned()]);
    assert!(report.definitions.is_empty(), "{report:?}");
    assert_eq!(
        report.current_hash.as_deref(),
        Some("sha256:19233ddea490bb2eec6c23d4fa8225dbeb92b4e62b3f11f308a428a81934307c"),
        "linked .rimz without definitions must keep the literal trunk trust hash"
    );

    let outside_def = outer.path().join("outside-agent.md");
    std::fs::write(
        &outside_def,
        "---\ndescription: Outside\nharness: claude\n---\nOutside.\n",
    )
    .expect("outside def");
    std::fs::create_dir_all(target.join("agents")).expect("agents dir");
    std::fs::write(
        target.join("agents/helper.md"),
        "---\ndescription: Helper\nharness: claude\n---\nHelper.\n",
    )
    .expect("helper def");
    symlink(&outside_def, target.join("agents/escape.md")).expect("escape symlink");

    let entries = crate::config::definitions::repo_definition_files(&project, home.path())
        .expect("repo_definition_files");
    assert!(
        !entries.iter().any(|entry| matches!(
            entry,
            crate::config::definitions::RepoDefinitionEntry::Refused { relative, .. }
                if relative == ".rimz"
        )),
        "{entries:?}"
    );
    assert!(
        entries.iter().any(|entry| matches!(
            entry,
            crate::config::definitions::RepoDefinitionEntry::File { relative, .. }
                if relative == "agents/helper.md"
        )),
        "{entries:?}"
    );
    assert!(
        entries.iter().any(|entry| matches!(
            entry,
            crate::config::definitions::RepoDefinitionEntry::Refused { relative, .. }
                if relative == "agents/escape.md"
        )),
        "{entries:?}"
    );

    let with_defs = status_with_roots(&project, home.path()).expect("inspect with defs");
    assert!(
        with_defs
            .definitions
            .iter()
            .any(|d| d == "agents/helper.md")
            && !with_defs.definitions.iter().any(|d| d == ".rimz"),
        "{with_defs:?}"
    );
}

#[test]
fn env_only_agent_and_repo_cron_task_keep_base_hashes() {
    let agent_env: ProjectConfig =
        toml::from_str("[[agents]]\nname = \"claude\"\nenv = { PATH = \"/opt/llms/bin\" }\n")
            .unwrap();
    assert_eq!(
        executable_surface_hash(&agent_env),
        "sha256:7735cd54dfd20135f70a2dc558edcfe12e6fdbf0e49007adbe1812cae85fbb4d",
    );

    let repo_task: ProjectConfig = toml::from_str(
        "[tasks.dependabot-repair]\n\
         kind = \"shell\"\n\
         args = [\"uv\", \"run\", \"--no-project\", \"--script\", \"loops/dependabot/dependabot.py\", \"run\", \"--quiet-period\", \"1\"]\n\
         timeout = \"15m\"\n\
         cron = \"0 * * * *\"\n\
         max-strikes = 3\n",
    )
    .unwrap();
    assert_eq!(
        executable_surface_hash(&repo_task),
        "sha256:ebd132fcd33d3e3cf5fc01a584be3b268a37652b4dfa71c0bf869bc046eede58",
    );
}

#[test]
fn removed_repo_keys_are_ignored_and_do_not_enter_hash() {
    let empty_hash = executable_surface_hash(&ProjectConfig::default());
    for text in [
        "[[hooks]]\nevent = \"PreToolUse\"\ncommand = \"rimz hooks claude\"\n",
        "hooks = 5\n",
        "[env]\nFOO = \"bar\"\n",
        "env = \"bad\"\n",
        "[agents]\nenv-reminder = false\n",
        "[agents]\nenv-reminder = \"yes\"\n",
    ] {
        let project = project_with(text);
        let home = tempdir().unwrap();
        let report = status_with_roots(project.path(), home.path())
            .unwrap_or_else(|err| panic!("removed key must load: {text}: {err}"));
        assert_eq!(report.state, TrustState::Untrusted, "{text}");
        assert_eq!(
            report.current_hash.as_deref(),
            Some(empty_hash.as_str()),
            "{text}"
        );
    }

    let agent_base: ProjectConfig =
        toml::from_str("[[agents]]\nname = \"claude\"\nenv = { PATH = \"/opt/llms/bin\" }\n")
            .unwrap();
    let agent_base_hash = executable_surface_hash(&agent_base);
    for text in [
        "[[agents]]\nname = \"claude\"\nlaunch_command = \"claude code\"\nenv = { PATH = \"/opt/llms/bin\" }\n",
        "[[agents]]\nname = \"claude\"\nlaunch_command = 42\nenv = { PATH = \"/opt/llms/bin\" }\n",
    ] {
        let project = project_with(text);
        let home = tempdir().unwrap();
        let report = status_with_roots(project.path(), home.path())
            .unwrap_or_else(|err| panic!("removed launch_command must load: {text}: {err}"));
        assert_eq!(
            report.current_hash.as_deref(),
            Some(agent_base_hash.as_str()),
            "{text}"
        );
    }
}

#[test]
fn top_level_and_task_row_malformed_fields_never_fail_trust_read() {
    let empty_hash = executable_surface_hash(&ProjectConfig::default());
    for text in [
        "[tiers]\nsenior = ['claude']\n",
        "[models.codex]\nsol = 'gpt-6.1-sol'\n",
        "[lsp]\nreserve-percent = 'bad'\nreserve-min = 5\nidle-timeout = 1\nrecycle-factor = 'no'\nrecycle-min = false\n",
        "[[layout.initial_panes]]\nname = 'shell'\ncommand = '$SHELL'\n",
        "[agents]\ngit-reminder = false\n",
        "[agents]\nmax-launch-depth = 2\n",
    ] {
        let project = project_with(text);
        let home = tempdir().unwrap();
        let report = status_with_roots(project.path(), home.path())
            .unwrap_or_else(|err| panic!("top-level key must load: {text}: {err}"));
        assert_eq!(report.state, TrustState::Untrusted, "{text}");
        assert_eq!(
            report.current_hash.as_deref(),
            Some(empty_hash.as_str()),
            "{text}"
        );
    }

    let clean_task = "[tasks.sync]\nargs = ['true']\ntimeout = '1m'\ncron = '0 * * * *'\n";
    let clean_hash = executable_surface_hash(&toml::from_str::<ProjectConfig>(clean_task).unwrap());
    let dirty_task = format!(
        "{clean_task}root = 123\ndir = 9\nwait = 1\nwait-meta = 2\ndeadline = 'not-a-date'\n\
         expires = 5\nwatch = 3\nloop-task = 4\nbooked-by = 'bad'\n"
    );
    let project = project_with(&dirty_task);
    let home = tempdir().unwrap();
    let report = status_with_roots(project.path(), home.path()).expect("malformed task state keys");
    assert_eq!(report.current_hash.as_deref(), Some(clean_hash.as_str()));

    let malformed_rows = project_with(
        "[tasks]\nbad = 5\n[tasks.bad_cron]\ncron = 5\nmatch = 'nope'\nat = 9\nevery = 1\nsignal = 2\n\
         [tasks.good]\nargs = ['true']\ntimeout = '1m'\ncron = '0 * * * *'\n",
    );
    let report =
        status_with_roots(malformed_rows.path(), home.path()).expect("malformed task rows");
    assert_eq!(report.state, TrustState::Untrusted);
}

#[test]
fn unreadable_repo_definition_file_stales_grant_reports_path_and_allows_revoke() {
    use crate::config::definitions::RepoDefinitionEntry;
    use crate::packs::ItemType;

    let project = tempdir().unwrap();
    let agents_dir = project.path().join(".rimz/agents");
    let shared_dir = project.path().join(".rimz/shared");
    std::fs::create_dir_all(&agents_dir).unwrap();
    std::fs::create_dir_all(&shared_dir).unwrap();
    let good = agents_dir.join("good.md");
    let locked = agents_dir.join("locked.md");
    let shared_target = shared_dir.join("linked.md");
    let linked = agents_dir.join("linked.md");
    std::fs::write(&good, "---\ndescription: Good\nharness: claude\n---\n").unwrap();
    std::fs::write(&locked, "---\ndescription: Locked\nharness: claude\n---\n").unwrap();
    std::fs::write(
        &shared_target,
        "---\ndescription: Linked\nharness: claude\n---\n",
    )
    .unwrap();

    let unreadable_target = tempdir().unwrap();
    let readable_entries = vec![
        RepoDefinitionEntry::File {
            kind: ItemType::Agents,
            path: good.clone(),
            resolved: good.clone(),
            relative: "agents/good.md".to_owned(),
            symlink_target: None,
        },
        RepoDefinitionEntry::File {
            kind: ItemType::Agents,
            path: linked.clone(),
            resolved: shared_target.clone(),
            relative: "agents/linked.md".to_owned(),
            symlink_target: Some(PathBuf::from("../shared/linked.md")),
        },
        RepoDefinitionEntry::File {
            kind: ItemType::Agents,
            path: locked.clone(),
            resolved: locked.clone(),
            relative: "agents/locked.md".to_owned(),
            symlink_target: None,
        },
    ];
    let (readable_defs, readable_unreadable) = hash_definition_files(&readable_entries);
    assert!(readable_unreadable.is_empty(), "{readable_unreadable:?}");
    let readable_snap =
        surface_snapshot(&ProjectConfig::default(), &readable_defs, &BTreeMap::new());

    let failing_entries = vec![
        RepoDefinitionEntry::File {
            kind: ItemType::Agents,
            path: good.clone(),
            resolved: good.clone(),
            relative: "agents/good.md".to_owned(),
            symlink_target: None,
        },
        RepoDefinitionEntry::File {
            kind: ItemType::Agents,
            path: linked.clone(),
            resolved: unreadable_target.path().to_path_buf(),
            relative: "agents/linked.md".to_owned(),
            symlink_target: Some(PathBuf::from("../shared/linked.md")),
        },
        RepoDefinitionEntry::File {
            kind: ItemType::Agents,
            path: locked.clone(),
            resolved: unreadable_target.path().to_path_buf(),
            relative: "agents/locked.md".to_owned(),
            symlink_target: None,
        },
    ];
    let (failing_defs, failing_unreadable) = hash_definition_files(&failing_entries);
    assert_eq!(failing_unreadable.len(), 2, "{failing_unreadable:?}");
    assert_eq!(failing_unreadable[0].path, linked);
    assert_eq!(failing_unreadable[0].workflow, None);
    assert_eq!(failing_unreadable[1].path, locked);
    assert_eq!(failing_unreadable[1].workflow, None);
    assert!(!failing_unreadable[1].reason.is_empty());
    assert_eq!(
        failing_defs.get("agents/locked.md").map(String::as_str),
        Some("unreadable")
    );
    assert_eq!(
        failing_defs.get("agents/linked.md").map(String::as_str),
        Some("symlink-file:unreadable:../shared/linked.md")
    );
    assert_eq!(
        failing_defs.get("agents/good.md"),
        readable_defs.get("agents/good.md")
    );

    let failing_snap = surface_snapshot(&ProjectConfig::default(), &failing_defs, &BTreeMap::new());
    assert_ne!(failing_snap.hash, readable_snap.hash);
    assert!(
        failing_snap
            .json
            .contains(r#""agents/locked.md":"unreadable""#),
        "{}",
        failing_snap.json
    );
    assert!(
        failing_snap
            .json
            .contains(r#""agents/linked.md":"symlink-file:unreadable:../shared/linked.md""#),
        "{}",
        failing_snap.json
    );
    assert!(
        !failing_snap.json.contains("Is a directory") && !failing_snap.json.contains("os error"),
        "error text must not enter stored surface json: {}",
        failing_snap.json
    );
}

#[test]
fn unreadable_repo_definition_dir_stales_grant_and_reports_path() {
    use crate::config::definitions::RepoDefinitionEntry;
    use crate::packs::ItemType;

    let project = tempdir().unwrap();
    let agents_dir = project.path().join(".rimz/agents");
    let traits_dir = project.path().join(".rimz/traits");
    std::fs::create_dir_all(&agents_dir).unwrap();
    std::fs::create_dir_all(&traits_dir).unwrap();
    let worker = agents_dir.join("worker.md");
    let style = traits_dir.join("style.md");
    std::fs::write(&worker, "---\ndescription: Worker\nharness: claude\n---\n").unwrap();
    std::fs::write(&style, "Style.\n").unwrap();

    let (readable_defs, _) = hash_definition_files(&[
        RepoDefinitionEntry::File {
            kind: ItemType::Agents,
            path: worker.clone(),
            resolved: worker,
            relative: "agents/worker.md".to_owned(),
            symlink_target: None,
        },
        RepoDefinitionEntry::File {
            kind: ItemType::Traits,
            path: style.clone(),
            resolved: style.clone(),
            relative: "traits/style.md".to_owned(),
            symlink_target: None,
        },
    ]);
    let readable_snap =
        surface_snapshot(&ProjectConfig::default(), &readable_defs, &BTreeMap::new());

    let (unreadable_defs, unreadable_files) = hash_definition_files(&[
        RepoDefinitionEntry::Unreadable {
            kind: ItemType::Agents,
            is_file: false,
            path: agents_dir.clone(),
            relative: "agents".to_owned(),
            reason: "Is a directory (os error 21)".to_owned(),
        },
        RepoDefinitionEntry::File {
            kind: ItemType::Traits,
            path: style.clone(),
            resolved: style,
            relative: "traits/style.md".to_owned(),
            symlink_target: None,
        },
    ]);
    assert_eq!(
        unreadable_defs.get("agents").map(String::as_str),
        Some("unreadable")
    );
    assert!(
        unreadable_defs.contains_key("traits/style.md"),
        "{unreadable_defs:?}"
    );
    assert_eq!(unreadable_files.len(), 1, "{unreadable_files:?}");
    assert_eq!(unreadable_files[0].path, agents_dir);
    assert_eq!(unreadable_files[0].workflow, None);

    let unreadable_snap = surface_snapshot(
        &ProjectConfig::default(),
        &unreadable_defs,
        &BTreeMap::new(),
    );
    assert_ne!(unreadable_snap.hash, readable_snap.hash);
    assert!(
        !unreadable_snap.json.contains("os error"),
        "error text must not enter stored surface json: {}",
        unreadable_snap.json
    );
}

#[cfg(unix)]
#[test]
fn unreadable_repo_workflow_file_withholds_workflow_stales_grant_and_keeps_sibling() {
    use std::os::unix::fs::symlink;

    let project = tempdir().unwrap();
    let home = tempdir().unwrap();
    let ship_dir = project.path().join(".rimz/workflows/ship");
    let sibling_dir = project.path().join(".rimz/workflows/sibling");
    std::fs::create_dir_all(&ship_dir).unwrap();
    std::fs::create_dir_all(&sibling_dir).unwrap();
    let ship_script = ship_dir.join("workflow.js");
    std::fs::write(&ship_script, "export default () => 'ship';\n").unwrap();
    std::fs::write(
        sibling_dir.join("workflow.js"),
        "export default () => 'sibling';\n",
    )
    .unwrap();

    let granted = grant_with_roots(project.path(), home.path()).expect("initial grant");
    assert_eq!(granted.state, TrustState::Trusted);
    assert_eq!(
        granted.workflows,
        vec!["ship".to_owned(), "sibling".to_owned()]
    );

    std::fs::remove_file(&ship_script).unwrap();
    symlink("workflow.js", &ship_script).unwrap();

    let stale =
        status_with_roots(project.path(), home.path()).expect("status with unreadable workflow");
    assert_eq!(stale.state, TrustState::Stale);
    assert_eq!(stale.workflows, vec!["sibling".to_owned()]);
    assert_eq!(
        stale.unreadable_files.len(),
        1,
        "{:?}",
        stale.unreadable_files
    );
    assert_eq!(stale.unreadable_files[0].path, ship_dir);
    assert_eq!(stale.unreadable_files[0].workflow.as_deref(), Some("ship"));

    let wf = repo_workflows_with_roots(project.path(), home.path()).expect("repo workflows");
    assert_eq!(wf.state, TrustState::Stale);
    assert!(wf.folders.contains_key("sibling") && !wf.folders.contains_key("ship"));
    let reason = wf.refused.get("ship").expect("ship must be refused");
    assert!(reason.contains(&ship_dir.display().to_string()), "{reason}");
    assert_eq!(wf.unreadable_files.len(), 1);
    assert_eq!(wf.unreadable_files[0].path, ship_dir);

    let regranted =
        grant_with_roots(project.path(), home.path()).expect("re-grant with unreadable workflow");
    assert_eq!(regranted.state, TrustState::Trusted);
    assert_eq!(regranted.workflows, vec!["sibling".to_owned()]);
    assert_eq!(regranted.unreadable_files.len(), 1);
    let record_text = std::fs::read_to_string(&regranted.record_path).unwrap();
    assert!(
        record_text.contains(r#"\"ship\":\"unreadable\""#)
            || record_text.contains(r#""ship":"unreadable""#),
        "{record_text}"
    );
    assert!(
        !record_text.contains("os error") && !record_text.contains("symbolic links"),
        "error text must not enter stored surface json: {record_text}"
    );

    let wf_trusted =
        repo_workflows_with_roots(project.path(), home.path()).expect("trusted repo workflows");
    assert_eq!(wf_trusted.state, TrustState::Trusted);
    assert!(wf_trusted.folders.contains_key("sibling") && !wf_trusted.folders.contains_key("ship"));
    assert!(wf_trusted.refused.contains_key("ship"));

    std::fs::remove_file(&ship_script).unwrap();
    std::fs::write(&ship_script, "export default () => 'ship';\n").unwrap();
    let restored =
        status_with_roots(project.path(), home.path()).expect("status after restoring workflow");
    assert_eq!(restored.state, TrustState::Stale);
    assert_eq!(
        restored.workflows,
        vec!["ship".to_owned(), "sibling".to_owned()]
    );
    assert!(restored.unreadable_files.is_empty());

    std::fs::remove_file(&ship_script).unwrap();
    symlink("workflow.js", &ship_script).unwrap();
    let revoked =
        revoke_with_roots(project.path(), home.path()).expect("revoke with unreadable workflow");
    assert_eq!(revoked.state, TrustState::Untrusted);
    assert_eq!(revoked.unreadable_files.len(), 1);
    assert_eq!(revoked.unreadable_files[0].path, ship_dir);

    let not_a_dir = project.path().join(".rimz/workflows/not-a-dir");
    std::fs::write(&not_a_dir, "file").unwrap();
    let mut folders = BTreeMap::from([("file-wf".to_owned(), not_a_dir.clone())]);
    let mut refused = BTreeMap::new();
    let mut unreadable = Vec::new();
    let hashed = hash_workflow_folders(&mut folders, &mut refused, &mut unreadable);
    assert!(folders.is_empty(), "{folders:?}");
    assert!(refused.contains_key("file-wf"), "{refused:?}");
    assert_eq!(unreadable.len(), 1, "{unreadable:?}");
    assert_eq!(unreadable[0].workflow.as_deref(), Some("file-wf"));
    assert_eq!(
        serde_json::to_value(&hashed).unwrap(),
        serde_json::json!({ "file-wf": "unreadable" })
    );
}

#[cfg(unix)]
#[test]
fn unreadable_sole_repo_workflow_subdir_and_dir_withhold_without_no_config() {
    use std::os::unix::fs::symlink;

    let project = tempdir().unwrap();
    let home = tempdir().unwrap();
    let ship_dir = project.path().join(".rimz/workflows/ship");
    std::fs::create_dir_all(&ship_dir).unwrap();
    let ship_script = ship_dir.join("workflow.js");
    std::fs::write(&ship_script, "export default () => 'ship';\n").unwrap();

    grant_with_roots(project.path(), home.path()).expect("initial grant");

    std::fs::remove_file(&ship_script).unwrap();
    symlink("workflow.js", &ship_script).unwrap();

    let stale =
        status_with_roots(project.path(), home.path()).expect("status with unreadable workflow");
    assert_eq!(stale.state, TrustState::Stale);
    assert!(stale.workflows.is_empty());
    assert_eq!(
        stale.unreadable_files.len(),
        1,
        "{:?}",
        stale.unreadable_files
    );
    assert_eq!(stale.unreadable_files[0].path, ship_dir);
    assert_eq!(stale.unreadable_files[0].workflow.as_deref(), Some("ship"));

    let revoked = revoke_with_roots(project.path(), home.path()).expect("revoke");
    assert_eq!(revoked.state, TrustState::Untrusted);
    assert!(
        birth_prompt_with_roots(project.path(), home.path())
            .expect("birth prompt")
            .is_none()
    );

    let wf = repo_workflows_with_roots(project.path(), home.path()).expect("repo workflows");
    assert!(wf.folders.is_empty());
    let reason = wf
        .refused
        .get("ship")
        .expect("unreadable workflow dir refused");
    assert!(reason.contains(&ship_dir.display().to_string()), "{reason}");
}

#[cfg(unix)]
#[test]
fn never_granted_unreadable_workflow_stales_trust_while_refused_link_keeps_hash() {
    use std::os::unix::fs::symlink;

    let project = project_with("[tasks.ok]\ncron = '0 * * * *'\nargs = ['true']\ntimeout = '1m'\n");
    let home = tempdir().unwrap();

    let granted = grant_with_roots(project.path(), home.path()).expect("initial grant");
    assert_eq!(granted.state, TrustState::Trusted);
    let base_hash = granted.current_hash.clone().expect("base hash");

    let workflows_dir = project.path().join(".rimz/workflows");
    std::fs::create_dir_all(&workflows_dir).unwrap();
    symlink("../../../etc", workflows_dir.join("escape")).unwrap();
    symlink("missing-target", workflows_dir.join("dangling")).unwrap();

    let with_refused_links =
        status_with_roots(project.path(), home.path()).expect("status with refused links");
    assert_eq!(with_refused_links.state, TrustState::Trusted);
    assert_eq!(
        with_refused_links.current_hash.as_deref(),
        Some(base_hash.as_str())
    );

    let broken_dir = workflows_dir.join("broken");
    std::fs::create_dir_all(&broken_dir).unwrap();
    symlink("workflow.js", broken_dir.join("workflow.js")).unwrap();

    let stale = status_with_roots(project.path(), home.path())
        .expect("status with never-granted unreadable workflow");
    assert_eq!(stale.state, TrustState::Stale);
    assert!(stale.workflows.is_empty(), "{:?}", stale.workflows);
    assert_eq!(
        stale.unreadable_files.len(),
        1,
        "{:?}",
        stale.unreadable_files
    );
    assert_eq!(
        stale.unreadable_files[0].workflow.as_deref(),
        Some("broken")
    );

    let regranted =
        grant_with_roots(project.path(), home.path()).expect("grant with unreadable workflow");
    assert_eq!(regranted.state, TrustState::Trusted);
    let record_text = std::fs::read_to_string(&regranted.record_path).unwrap();
    assert!(
        record_text.contains(r#"\"broken\":\"unreadable\""#)
            || record_text.contains(r#""broken":"unreadable""#),
        "{record_text}"
    );
    assert!(
        !record_text.contains("os error") && !record_text.contains("symbolic links"),
        "error text must not enter stored surface json: {record_text}"
    );
}

#[track_caller]
fn assert_parse_contract(err: TrustErr, expected_path: &Path) {
    assert_eq!(
        err.to_string(),
        format!(
            "cannot load {} — the file has a TOML error",
            expected_path.display()
        )
    );
    assert!(err.diagnosis().is_some(), "{err:?}");
    assert!(std::error::Error::source(&err).is_some(), "{err:?}");
}

#[test]
fn toml_syntax_errors_in_trust_files_share_display_diagnosis_and_source() {
    let bad_config = project_with("[accounts\n");
    let home_config = tempdir().expect("config home");
    let config_err = status_with_roots(bad_config.path(), home_config.path())
        .expect_err("broken project config must fail");
    assert_parse_contract(config_err, &bad_config.path().join(CONFIG_REL));

    let bad_record_project = project_with("[accounts]\nclaude = \"work\"\n");
    let home_record = tempdir().expect("record home");
    let record_ws = WorkspaceId::from_project_root(bad_record_project.path());
    let record_path = trust_record_path(home_record.path(), &record_ws);
    write_bytes_atomically(&record_path, b"surface_hash = [broken\n").expect("write bad record");
    let record_err = status_with_roots(bad_record_project.path(), home_record.path())
        .expect_err("broken trust record must fail");
    assert_parse_contract(record_err, &record_path);

    let bad_birth_project = project_with("[accounts]\nclaude = \"work\"\n");
    let home_birth = tempdir().expect("birth home");
    let birth_ws = WorkspaceId::from_project_root(bad_birth_project.path());
    let birth_path = birth_prompt_path(home_birth.path(), &birth_ws);
    write_bytes_atomically(&birth_path, b"dismissed_hash = [broken\n").expect("write bad birth");
    let birth_err = birth_prompt_with_roots(bad_birth_project.path(), home_birth.path())
        .expect_err("broken birth prompt must fail");
    assert_parse_contract(birth_err, &birth_path);
}

#[test]
fn removing_absent_trust_record_or_folder_dismissal_succeeds() {
    let project = project_with("[accounts]\nclaude = \"work\"\n");
    let home = tempdir().expect("home");
    let revoked = revoke_with_roots(project.path(), home.path()).expect("revoke without record");
    assert_eq!(revoked.state, TrustState::Untrusted);
    assert!(!revoked.record_path.exists());

    let empty = tempdir().expect("empty");
    let revoked_empty = revoke_with_roots(empty.path(), home.path()).expect("revoke empty");
    assert_eq!(revoked_empty.state, TrustState::NoConfig);
    assert!(!revoked_empty.record_path.exists());

    remove_folder_trust_dismissal(project.path(), home.path())
        .expect("remove absent folder trust dismissal");
}

#[cfg(unix)]
#[test]
fn contained_symlink_workflow_handles_unclaimed_and_unreadable_targets() {
    use std::os::unix::fs::symlink;

    let project = tempdir().expect("project");
    let home = tempdir().expect("home");
    let wf_dir = project.path().join(".rimz/workflows");
    let shared_notes = project.path().join(".rimz/shared-wf/notes");
    let shared_broken = project.path().join(".rimz/shared-wf/broken");
    std::fs::create_dir_all(&wf_dir).expect("mkdir workflows");
    std::fs::create_dir_all(&shared_notes).expect("mkdir shared notes");
    std::fs::create_dir_all(&shared_broken).expect("mkdir shared broken");
    std::fs::write(shared_notes.join("README.md"), "not a workflow").expect("write readme");
    symlink("workflow.js", shared_broken.join("workflow.js")).expect("self-looping workflow.js");

    let notes_link = wf_dir.join("notes_link");
    let broken_link = wf_dir.join("broken_link");
    symlink("../shared-wf/notes", &notes_link).expect("symlink notes");
    symlink("../shared-wf/broken", &broken_link).expect("symlink broken");

    let listed = repo_workflows_with_roots(project.path(), home.path()).expect("repo workflows");
    assert!(listed.folders.is_empty(), "{listed:?}");
    assert!(!listed.refused.contains_key("notes_link"), "{listed:?}");
    let reason = listed
        .refused
        .get("broken_link")
        .expect("unreadable symlinked workflow must be refused");
    let loop_err = std::fs::metadata(shared_broken.join("workflow.js"))
        .expect_err("self-looping workflow.js must not resolve");
    assert_eq!(
        reason,
        &format!("cannot read {}: {loop_err}", broken_link.display())
    );

    let report = status_with_roots(project.path(), home.path()).expect("status");
    assert!(report.workflows.is_empty(), "{report:?}");
    assert_eq!(report.unreadable_files.len(), 1, "{report:?}");
    assert_eq!(report.unreadable_files[0].path, broken_link);
    assert_eq!(
        report.unreadable_files[0].workflow.as_deref(),
        Some("broken_link")
    );
}

#[test]
fn surface_snapshot_handles_task_values_nested_past_json_parse_depth() {
    let dotted = (0..70)
        .map(|i| format!("k{i}"))
        .collect::<Vec<_>>()
        .join(".");
    let nested_array = format!("{}1{}", "[".repeat(70), "]".repeat(70));
    let toml_text = format!("[tasks.deep]\nargs.{dotted} = {nested_array}\n");

    let project = project_with(&toml_text);
    let home = tempdir().expect("home");

    let untrusted = status_with_roots(project.path(), home.path())
        .expect("deeply nested task args must not panic in status_with_roots");
    assert_eq!(untrusted.state, TrustState::Untrusted);

    let granted = grant_with_roots(project.path(), home.path())
        .expect("deeply nested task args must grant cleanly");
    assert_eq!(granted.state, TrustState::Trusted);

    let trusted = status_with_roots(project.path(), home.path())
        .expect("unchanged deeply nested surface must read as trusted");
    assert_eq!(trusted.state, TrustState::Trusted);

    let edited_array = format!("{}2{}", "[".repeat(70), "]".repeat(70));
    let edited_toml = format!("[tasks.deep]\nargs.{dotted} = {edited_array}\n");
    std::fs::write(project.path().join(CONFIG_REL), &edited_toml).expect("edit deep config");

    let stale = status_with_roots(project.path(), home.path())
        .expect("stale deeply nested surface must diff without recursion error");
    assert_eq!(stale.state, TrustState::Stale);
    let stale_diff = stale.surface_diff.expect("stale status includes diff");
    assert_eq!(stale_diff.len(), 1, "{stale_diff:?}");
    assert_eq!(stale_diff[0].kind, SurfaceDiffKind::Changed);
    assert_eq!(stale_diff[0].granted, Some(Value::from(1)));
    assert_eq!(stale_diff[0].current, Some(Value::from(2)));
    assert_eq!(
        stale_diff[0].path.first().map(String::as_str),
        Some("tasks")
    );
    assert_eq!(stale_diff[0].path.last().map(String::as_str), Some("[0]"));

    let regranted = grant_with_roots(project.path(), home.path())
        .expect("stale deeply nested surface must re-grant cleanly");
    assert_eq!(regranted.state, TrustState::Trusted);
    assert_eq!(regranted.surface_diff, Some(stale_diff));

    let rechecked = status_with_roots(project.path(), home.path())
        .expect("re-granted deeply nested surface must read as trusted");
    assert_eq!(rechecked.state, TrustState::Trusted);

    let workspace_id = WorkspaceId::from_project_root(project.path());
    let record_path = trust_record_path(home.path(), &workspace_id);
    let mut corrupt_record: TrustRecord = read_toml(&record_path)
        .expect("read trust record")
        .expect("trust record present");
    corrupt_record.surface_json.push_str(" trailing");
    write_bytes_atomically(
        &record_path,
        toml::to_string_pretty(&corrupt_record)
            .expect("serialize corrupt record")
            .as_bytes(),
    )
    .expect("write corrupt record");
    std::fs::write(project.path().join(CONFIG_REL), &toml_text).expect("trigger stale check");
    let trailing_err = status_with_roots(project.path(), home.path())
        .expect_err("trailing garbage in stored surface_json must fail");
    assert!(
        matches!(trailing_err, TrustErr::RecordSurfaceJson { .. }),
        "expected RecordSurfaceJson on trailing data, got {trailing_err:?}"
    );

    let config: ProjectConfig = toml::from_str(&toml_text).expect("parse deep config");
    let snap = surface_snapshot(&config, &BTreeMap::new(), &BTreeMap::new());
    let value = parse_surface_json(&snap.json).expect("deep surface json parses");
    let mut cursor = &value["tasks"][0]["args"];
    for i in 0..70 {
        cursor = &cursor[format!("k{i}")];
    }
    for _ in 0..70 {
        cursor = &cursor[0];
    }
    assert_eq!(cursor, &Value::from(1));
}
