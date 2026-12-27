use super::agents::AgentsConfig;
use super::mux::TmuxSetClipboard;
use super::web::WebPrefs;
use super::*;
use crate::ids::MuxName;
use std::num::NonZeroU16;
use tempfile::tempdir;

#[test]
fn machine_throttle_lives_in_core_and_rejects_invalid_limits() {
    let text = "[throttle]\nmax-parallel-agents=128\nmax-parallel-automation=32\nstagger='30s'\n";
    let parsed = parse_core_text_collecting(Path::new("config.toml"), text).unwrap();
    assert!(parsed.unknown_keys.is_empty(), "{:?}", parsed.unknown_keys);
    let machine =
        MachineConfig::assemble(parsed.value, ThemeConfig::default(), LoopConfig::default());
    let value = serde_json::to_value(machine).unwrap();
    assert_eq!(value["throttle"]["max-parallel-agents"], 128);
    assert_eq!(value["throttle"]["max-parallel-automation"], 32);
    assert_eq!(value["throttle"]["stagger"], "30s");
    for limit in [
        "max-parallel-agents=0",
        "max-parallel-automation=0",
        "stagger='0s'",
        "stagger='soon'",
    ] {
        assert!(
            parse_core_text(Path::new("config.toml"), &format!("[throttle]\n{limit}")).is_err(),
            "{limit}"
        );
    }
}

#[test]
fn rimz_mcp_server_gates_the_server_and_mcp_tools_is_unknown() {
    let server_on = |text: &str| {
        let parsed = parse_core_text_collecting(Path::new("config.toml"), text).unwrap();
        let machine =
            MachineConfig::assemble(parsed.value, ThemeConfig::default(), LoopConfig::default());
        let value = serde_json::to_value(machine).unwrap();
        (
            value["agents"]["rimz-mcp-server"].clone(),
            parsed.unknown_keys,
        )
    };
    assert_eq!(server_on(""), (serde_json::json!(true), Vec::new()));
    assert_eq!(
        server_on("[agents]\nrimz-mcp-server = false\n"),
        (serde_json::json!(false), Vec::new())
    );
    assert_eq!(
        server_on("[agents]\nmcp-tools = false\n"),
        (serde_json::json!(true), vec!["agents.mcp-tools".to_owned()])
    );
}

#[test]
fn loop_throttle_is_unknown_and_does_not_change_the_catalog() {
    let parsed = parse_loop_text_collecting(
        Path::new("loop.toml"),
        "[throttle]\nstagger='30s'\nmin-memory='invalid'",
    );
    assert!(
        parsed.is_ok(),
        "an ignored table must not validate its values: {parsed:?}"
    );
    let parsed = parsed.unwrap();
    assert_eq!(parsed.unknown_keys, ["throttle"]);
    assert!(parsed.value.is_empty());
    assert!(
        serde_json::to_value(parsed.value)
            .unwrap()
            .get("throttle")
            .is_none()
    );
}

#[test]
fn smart_compact_toml_fields_round_trip_and_reject_invalid_values() {
    let actual: Vec<_> = ["200k", "70%", "off"]
        .map(|raw| {
            let profile: Profile =
                toml::from_str(&format!("agent = 'pi'\nsmart-compact = '{raw}'")).unwrap();
            let role: RoleBinding = toml::from_str(&format!(
                "role = 'lead'\nprofile = 'pi'\nsmart-compact = '{raw}'"
            ))
            .unwrap();
            let profile = serde_json::to_value(profile).unwrap();
            let role = serde_json::to_value(role).unwrap();
            (
                profile["smart-compact"].clone(),
                role["smart-compact"].clone(),
            )
        })
        .into();
    assert_eq!(
        actual,
        ["200000", "70%", "off"].map(|raw| (serde_json::json!(raw), serde_json::json!(raw)))
    );
    for raw in ["-1", "101%", "true", "2h"] {
        let result = toml::from_str::<Profile>(&format!("agent = 'pi'\nsmart-compact = '{raw}'"));
        assert!(
            result
                .as_ref()
                .is_err_and(|error| error.to_string().contains("smart-compact")),
            "{raw}: {result:?}"
        );
    }
}

mod pack_failures {
    use super::*;

    fn fixture() -> tempfile::TempDir {
        let dir = tempdir().unwrap();
        for (path, text) in [
            ("home/agents/pi.md", "---\ndescription: Base\n---\nBase."),
            (
                "home/agents/good.md",
                "---\ndescription: Good\nharness: pi\n---\nGood.",
            ),
            (
                "source/rimz-packs.toml",
                "[[pack]]\nname = 'crew'\ndescription = 'Crew'\npath = 'crew'\n\
                 [[pack]]\nname = 'tools'\ndescription = 'Tools'\npath = 'tools'\n",
            ),
        ] {
            let path = dir.path().join(path);
            std::fs::create_dir_all(path.parent().unwrap()).unwrap();
            std::fs::write(path, text).unwrap();
        }
        for pack in ["crew", "tools"] {
            std::fs::create_dir_all(dir.path().join("source").join(pack)).unwrap();
        }
        crate::packs::install(&dir.path().join("home"), &dir.path().join("source")).unwrap();
        dir
    }

    fn launch(dir: &tempfile::TempDir) -> effective::LaunchAgents {
        let home = dir.path().join("home");
        let (machine, _) = MachineConfig::load_from_with_agent_spec_sources(
            &home.join("config.toml"),
            &home,
            &BTreeMap::new(),
        )
        .unwrap();
        assert!(!machine.notices.definition_errors.is_empty());
        effective::load_with_roots(&machine, dir.path(), &home).unwrap()
    }

    fn healthy(launch: &effective::LaunchAgents) {
        assert!(launch.profiles.0.contains_key("good"));
        let result = launch.block_set_failure();
        assert!(
            result.is_ok(),
            "healthy profile blocked by set failure: {result:?}"
        );
        assert!(
            launch
                .block_failed_reference(effective::ProfileScope::Agents, Some("good"))
                .is_ok()
        );
    }

    #[test]
    fn missing_manifest_does_not_poison_the_launch_set() {
        let dir = fixture();
        std::fs::remove_file(dir.path().join("source/rimz-packs.toml")).unwrap();
        healthy(&launch(&dir));
    }

    #[test]
    fn skill_conflict_does_not_poison_the_launch_set() {
        let dir = fixture();
        for pack in ["crew", "tools"] {
            let root = dir.path().join("source").join(pack).join("skills/shared");
            std::fs::create_dir_all(&root).unwrap();
            std::fs::write(root.join("SKILL.md"), "Shared.").unwrap();
        }
        healthy(&launch(&dir));
    }

    #[test]
    fn pack_tree_error_does_not_poison_the_launch_set() {
        let dir = fixture();
        std::fs::write(dir.path().join("source/crew/agents"), "not a directory").unwrap();
        healthy(&launch(&dir));
    }

    #[test]
    fn home_team_failing_its_own_check_fails_on_its_name_only() {
        let dir = fixture();
        let teams = dir.path().join("home/teams");
        std::fs::create_dir_all(&teams).unwrap();
        let gone = dir.path().join("home/agents/gone.md");
        std::fs::write(&gone, "---\ndescription: Gone\nextends: missing\n---\n").unwrap();
        for (name, layout) in [
            ("alpha", "lead,zed.lead"),
            ("beta", "lead,crew.lead"),
            ("crew", "lead,ghost"),
            ("lean", "lead,gone"),
            ("nod", "lead,lost"),
            ("tidy", "lead,term"),
            ("twin", "lead,lead"),
            ("zed", "lead"),
        ] {
            std::fs::write(
                teams.join(format!("{name}.md")),
                format!(
                    "---\nleader: lead\nstages: [Build]\nlayout: \"{layout}\"\n\
                     roles:\n  - {{role: lead, profile: good, owns: [Build]}}\n---\nBuild.\n"
                ),
            )
            .unwrap();
        }
        for name in ["lost", "term"] {
            std::fs::write(
                teams.join(format!("{name}.md")),
                "---\nleader: lead\nstages: [Build]\n\
                 roles:\n  - {role: lead, profile: missing, owns: [Build]}\n---\nBuild.\n",
            )
            .unwrap();
        }
        let launch = launch(&dir);
        healthy(&launch);
        let at = |team: &str| teams.join(format!("{team}.md")).display().to_string();
        let crew = format!(
            "{}: team `crew` layout token `ghost` is not a declared role or valid roleless cell",
            at("crew")
        );
        for (team, detail) in [
            ("crew", crew.clone()),
            (
                "beta",
                format!(
                    "{}: team 'beta' layout names failed definition 'crew.lead'\ncaused by: {crew}",
                    at("beta")
                ),
            ),
            (
                "nod",
                format!(
                    "{}: team `nod` layout token `lost` is not a declared role or valid \
                     roleless cell",
                    at("nod")
                ),
            ),
            (
                "twin",
                format!(
                    "{}: team `twin` layout places role `lead` more than once",
                    at("twin")
                ),
            ),
            (
                "lean",
                format!(
                    "{}: team 'lean' layout names failed definition 'gone'\ncaused by: {}",
                    at("lean"),
                    launch.definition_failure_for("gone").unwrap()
                ),
            ),
        ] {
            let seat = format!("{team}.lead");
            assert!(!launch.teams.0.contains_key(team), "{team}");
            assert!(!launch.profiles.0.contains_key(&seat), "{seat}");
            for name in [team, seat.as_str()] {
                assert_eq!(
                    launch.definition_failure_for(name),
                    Some(detail.clone()),
                    "failed team `{name}` must report its own failure without standing in for another cell"
                );
            }
        }
        for team in ["alpha", "tidy", "zed"] {
            assert!(
                launch.teams.0.contains_key(team),
                "healthy team `{team}` must still load beside failed teams"
            );
            assert_eq!(launch.definition_failure_for(team), None);
        }
    }

    #[test]
    fn home_team_named_like_a_subagent_still_refuses_the_launch_set() {
        let dir = fixture();
        for (path, text) in [
            (
                "home/subagents/crew.md",
                "---\ndescription: Crew\nharness: pi\n---\nCrew.",
            ),
            (
                "home/teams/crew.md",
                "---\nleader: lead\nstages: [Build]\nlayout: \"lead,ghost\"\n\
                 roles:\n  - {role: lead, profile: good, owns: [Build]}\n---\nBuild.\n",
            ),
        ] {
            let path = dir.path().join(path);
            std::fs::create_dir_all(path.parent().unwrap()).unwrap();
            std::fs::write(path, text).unwrap();
        }
        let failure = launch(&dir).block_set_failure().unwrap_err().to_string();
        assert!(failure.contains("`crew`"), "{failure}");
        assert!(!failure.contains("ghost"), "{failure}");
    }

    #[test]
    fn home_tree_error_still_refuses_the_launch_set() {
        let dir = fixture();
        std::fs::write(dir.path().join("home/subagents"), "not a directory").unwrap();
        assert!(launch(&dir).block_set_failure().is_err());
    }

    #[test]
    fn failed_qualified_parent_is_owned_by_its_dependent() {
        let dir = fixture();
        let root = dir.path().join("source/crew/agents");
        std::fs::create_dir_all(&root).unwrap();
        std::fs::write(
            root.join("good.md"),
            "---\ndescription: Broken parent\nextends: missing\n---\n",
        )
        .unwrap();
        for name in ["dependent", "dependent2"] {
            std::fs::write(
                dir.path().join(format!("home/agents/{name}.md")),
                "---\ndescription: Dependent\nextends: crew:good\n---\n",
            )
            .unwrap();
        }
        let launch = launch(&dir);
        healthy(&launch);
        for name in ["dependent", "dependent2"] {
            let failure = launch
                .block_failed_reference(effective::ProfileScope::Agents, Some(name))
                .unwrap_err();
            assert!(
                failure
                    .to_string()
                    .contains("follows unknown profile 'missing'"),
                "{name}: {failure}"
            );
        }
    }

    #[test]
    fn trait_conflict_does_not_claim_a_launch_name() {
        let dir = fixture();
        for pack in ["crew", "tools"] {
            let root = dir.path().join("source").join(pack).join("traits");
            std::fs::create_dir_all(&root).unwrap();
            std::fs::write(root.join("amp.md"), "Trait.").unwrap();
        }
        std::fs::write(
            dir.path().join("home/agents/consumer.md"),
            "---\ndescription: Consumer\nharness: pi\ntraits: [amp]\n---\n${traits}",
        )
        .unwrap();
        let launch = launch(&dir);
        let result = launch.block_failed_reference(effective::ProfileScope::Agents, Some("amp"));
        assert!(result.is_ok(), "trait claimed a launch name: {result:?}");
        healthy(&launch);
        assert!(
            launch
                .block_failed_reference(effective::ProfileScope::Agents, Some("consumer"))
                .unwrap_err()
                .to_string()
                .contains("pack conflict")
        );
    }

    #[test]
    fn trait_conflict_named_like_a_healthy_profile_does_not_poison_the_set() {
        let dir = fixture();
        for pack in ["crew", "tools"] {
            let root = dir.path().join("source").join(pack).join("traits");
            std::fs::create_dir_all(&root).unwrap();
            std::fs::write(root.join("good.md"), "Trait.").unwrap();
        }
        healthy(&launch(&dir));
    }

    #[test]
    fn kind_base_family_exclusion_keeps_the_conflict_fix() {
        let dir = fixture();
        for pack in ["crew", "tools"] {
            let root = dir.path().join("source").join(pack).join("agents");
            std::fs::create_dir_all(&root).unwrap();
            std::fs::write(root.join("codex.md"), "---\ndescription: Base\n---\nBase.").unwrap();
        }
        let launch = launch(&dir);
        healthy(&launch);
        let exclusion = launch.profiles.0["good"]
            .definition
            .as_ref()
            .unwrap()
            .build(None, "codex", None)
            .unwrap_err()
            .message;
        assert!(exclusion.contains("pack conflict"), "{exclusion}");
        assert!(exclusion.contains("rimz packs exclude crew:codex --type agents"));
    }
}

#[test]
fn broken_machine_files_reports_independent_semantic_errors() {
    let dir = tempdir().unwrap();
    let path = write(
        &dir,
        "[accounts.budget]\ncopilot = '10/day'\n[accounts.claude.default]\n[[notifications.handler]]\nname = 'bad'\ncommand = ''\n[agents.worktree.hooks]\ncreated = ''\n",
    );
    let files = MachineConfigFiles::from_paths(&path, no_fragments(&path));
    let errors = broken_machine_files_in(&files);
    assert!(
        errors
            .iter()
            .any(|error| matches!(error, ConfigErr::AccountBudget { .. })),
        "{errors:?}"
    );
    assert!(
        errors
            .iter()
            .any(|error| matches!(error, ConfigErr::Account { .. })),
        "{errors:?}"
    );
    assert!(
        errors
            .iter()
            .any(|error| matches!(error, ConfigErr::Notifications { .. })),
        "{errors:?}"
    );
    assert!(
        errors
            .iter()
            .any(|error| matches!(error, ConfigErr::Worktree { .. })),
        "{errors:?}"
    );
}

#[test]
fn glyph_set_source_folds_style_after_explicit_set() {
    let mut theme = ThemeConfig::default();
    assert_eq!(theme.glyph_set_source(), None);
    theme.style = Some(ThemeStyle::Modern);
    assert_eq!(theme.glyph_set_source(), Some("nerd_font"));
    theme.glyphs.set = Some("unicode".to_owned());
    assert_eq!(theme.glyph_set_source(), Some("unicode"));
}

fn write(dir: &tempfile::TempDir, text: &str) -> PathBuf {
    let path = dir.path().join("config.toml");
    std::fs::write(&path, text).expect("write config");
    path
}

fn write_named(dir: &tempfile::TempDir, name: &str, text: &str) -> PathBuf {
    let path = dir.path().join(name);
    std::fs::write(&path, text).expect("write config file");
    dir.path().join("config.toml")
}

fn no_fragments(path: &Path) -> PathBuf {
    path.parent()
        .unwrap_or_else(|| Path::new("."))
        .join("missing-agents-home")
}

fn load_no_fragments(path: &Path) -> Result<MachineConfig> {
    MachineConfig::load_from(path, &no_fragments(path))
}

fn load_lenient_no_fragments(path: &Path) -> MachineConfig {
    MachineConfig::load_lenient_from(path, &no_fragments(path), &BTreeMap::new())
}

fn expire_load_memo() {
    if let Ok(mut memo) = LOAD_MEMO.lock() {
        let expired = Instant::now() - CONFIG_STAMP_TTL - std::time::Duration::from_millis(1);
        for entry in memo.values_mut() {
            entry.last_verified = expired;
        }
    }
}

fn set_modified_time(path: &Path, modified: std::time::SystemTime) {
    let file = std::fs::OpenOptions::new()
        .write(true)
        .open(path)
        .expect("open config file");
    file.set_times(std::fs::FileTimes::new().set_modified(modified))
        .expect("set modified time");
}

#[derive(Clone, Copy, Debug)]
enum ExpectedErr {
    Parse,
    Notifications,
    AccountBudget,
}

fn expect_err(file: &str, text: &str) -> ConfigErr {
    let dir = tempdir().expect("tempdir");
    load_no_fragments(&write_named(&dir, file, text)).expect_err("config should fail")
}

fn assert_config_err(err: ConfigErr, expected: ExpectedErr) {
    match (&err, expected) {
        (ConfigErr::Parse { .. }, ExpectedErr::Parse)
        | (ConfigErr::Notifications { .. }, ExpectedErr::Notifications) => {}
        (ConfigErr::AccountBudget { .. }, ExpectedErr::AccountBudget) => {}
        _ => panic!("expected {expected:?}, got {err:?}"),
    }
}

type ConfigAssertion = fn(&MachineConfig);

fn assert_sentry_config(config: &MachineConfig) {
    assert_eq!(
        config.sentry.dsn.as_deref(),
        Some("https://key@o1.ingest.sentry.io/2")
    );
    assert_eq!(config.sentry.environment.as_deref(), Some("dev"));
}

fn assert_web_config(config: &MachineConfig) {
    assert!(!config.web.enabled);
    assert_eq!(
        config.web.base_url.as_deref(),
        Some("https://devbox.example/rimz")
    );
    assert_eq!(config.web.port, 9123);
    assert_eq!(config.web.share_port, 9124);
    assert_eq!(config.web.interface, "0.0.0.0");
    assert_eq!(
        config.web.share_base_url.as_deref(),
        Some("https://watch.example/rimz")
    );
    assert_eq!(config.web.auth_header.as_deref(), Some("X-Forwarded-User"));
    assert_eq!(config.web.auth_users, ["alice", "bob"]);
    assert_eq!(config.web.trusted_proxies, ["10.0.0.0/8", "fd00::/8"]);
    assert_eq!(config.web.font, "FiraCode Nerd Font Mono");
    assert_eq!(config.web.font_source.as_deref(), Some("/tmp/font.woff2"));
    assert!(!config.web.style_client);
}

fn assert_remote_control_config(config: &MachineConfig) {
    assert!(config.remote_control.enabled_for("claude"));
    assert!(config.remote_control.enabled_for("codex"));
}

#[test]
fn missing_or_empty_file_is_default_off() {
    let dir = tempdir().expect("tempdir");
    for path in [dir.path().join("absent.toml"), write(&dir, "")] {
        let config = load_no_fragments(&path).expect("load");
        let unhomed = MachineConfig {
            definition_contexts: definitions::LoadContexts::default(),
            ..config.clone()
        };
        assert_eq!(unhomed, MachineConfig::default());
        assert!(!config.remote_control.enabled_for("claude"));
        assert!(!config.remote_control.enabled_for("codex"));
        assert_eq!(
            config
                .agents
                .teams
                .0
                .get("peer")
                .and_then(|team| team.layout.as_deref()),
            Some("claude,codex")
        );
    }
}

#[test]
fn broken_machine_files_reports_only_the_unparseable_file() {
    let dir = tempdir().expect("tempdir");
    std::fs::write(
        dir.path().join(CONFIG_FILE),
        "[sidebar]\nfocus_key = \"Alt+p\"\n",
    )
    .expect("write core config");
    std::fs::write(
        dir.path().join(THEME_FILE),
        "[theme.display]\nmax_cols = 64\nmax_cols = 72\n",
    )
    .expect("write broken theme config");

    let errors = broken_machine_files_in(&MachineConfigFiles::from_paths(
        dir.path().join(CONFIG_FILE),
        dir.path().join("agents-home"),
    ));

    assert_eq!(errors.len(), 1, "only theme.toml is broken: {errors:?}");
    match &errors[0] {
        ConfigErr::Parse { path, diagnosis } => {
            assert_eq!(path, &dir.path().join(THEME_FILE));
            let detail = diagnosis.to_string();
            assert!(
                detail.contains("defined more than once") && detail.contains("max_cols"),
                "precise duplicate-key error: {detail}",
            );
        }
        other => panic!("expected theme parse error, got {other:?}"),
    }
}

#[test]
fn broken_machine_files_reports_switched_on_notifications_even_with_broken_theme() {
    let dir = tempdir().expect("tempdir");
    let path = write(
        &dir,
        "[[notifications.handler]]\nname = \"bad\"\ncommand = \"\"\n",
    );
    let files = MachineConfigFiles::from_paths(path.clone(), dir.path().join("agents-home"));
    for broken_theme in [false, true] {
        if broken_theme {
            std::fs::write(dir.path().join(THEME_FILE), "not = = toml")
                .expect("write broken theme");
        }
        let errors = broken_machine_files_in(&files);
        assert!(
            errors.iter().any(|error| matches!(error,
                ConfigErr::Notifications { path: error_path, source: NotificationsConfigErr::EmptyCommand { .. } }
                if error_path == &path
            )),
            "notifications must remain visible: {errors:?}"
        );
        assert_eq!(errors.len(), if broken_theme { 2 } else { 1 });
    }

    std::fs::write(
        &path,
        "[notifications]\nenabled = false\n\n[[notifications.handler]]\nname = \"bad\"\ncommand = \"\"\n",
    )
    .expect("write disabled notifications");
    let errors = broken_machine_files_in(&files);
    assert!(
        !errors
            .iter()
            .any(|error| matches!(error, ConfigErr::Notifications { .. })),
        "a disabled table must not be reported: {errors:?}"
    );
    assert_eq!(
        errors.len(),
        1,
        "broken theme must still reach the start gate when notifications are disabled: {errors:?}"
    );
}

#[test]
fn lenient_load_preserves_notifications_enabled_when_resetting_invalid_table() {
    for (enabled, expected_handlers, body) in [
        (
            false,
            1,
            "[notifications]\nenabled = false\n\n[[notifications.handler]]\nname = \"bad\"\ncommand = \"\"\n",
        ),
        (
            true,
            0,
            "[notifications]\nenabled = true\n\n[[notifications.handler]]\nname = \"bad\"\ncommand = \"\"\n",
        ),
    ] {
        let dir = tempdir().expect("tempdir");
        let theme_path = dir.path().join(THEME_FILE);
        let path = write(&dir, body);
        let loaded = MachineConfig::load_lenient_from(
            &path,
            &dir.path().join("agents-home"),
            &BTreeMap::new(),
        );
        assert_eq!(loaded.notifications.enabled, enabled, "{body}");
        assert_eq!(
            loaded.notifications.handler.len(),
            expected_handlers,
            "{body}"
        );

        let settings = MachineConfig::load_settings_lenient_from(&path, &theme_path);
        assert_eq!(settings.notifications.enabled, enabled, "{body}");
        assert_eq!(
            settings.notifications.handler.len(),
            expected_handlers,
            "{body}"
        );
    }
}

#[test]
fn broken_machine_files_reports_theme_without_failing_strict_load() {
    let dir = tempdir().expect("tempdir");
    let path = write(&dir, "");
    let theme_path = dir.path().join(THEME_FILE);
    std::fs::write(&theme_path, "[theme]\nscheme = 'missing scheme'\n").unwrap();
    let files = MachineConfigFiles::from_paths(path.clone(), dir.path().join("agents-home"));
    let errors = broken_machine_files_in(&files);
    assert_eq!(errors.len(), 1);
    assert!(
        matches!(&errors[0], ConfigErr::Theme { path, message } if path == &theme_path && message.contains("unknown sidebar theme scheme `missing scheme`"))
    );
    assert_eq!(
        load_no_fragments(&path).unwrap().theme.scheme.as_deref(),
        Some("missing scheme")
    );
}

#[test]
fn broken_machine_files_keeps_each_unusable_provider_logo_and_loads_the_theme() {
    let dir = tempdir().expect("tempdir");
    let path = write(&dir, "");
    let theme_path = dir.path().join(THEME_FILE);
    let good = dir.path().join("good.svg");
    std::fs::write(
        &good,
        r#"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 4 4"><rect width="4" height="4" fill="currentColor"/></svg>"#,
    )
    .unwrap();
    let invalid = dir.path().join("invalid.svg");
    std::fs::write(&invalid, "<svg").unwrap();
    let huge = dir.path().join("huge.svg");
    std::fs::write(&huge, vec![b' '; 300 * 1024]).unwrap();
    let missing = dir.path().join("missing.svg");
    let entries = [
        ("amp", &good),
        ("claude", &invalid),
        ("codex", &huge),
        ("grok", &missing),
    ];
    let text = entries
        .iter()
        .map(|(kind, logo)| format!("[theme.providers.{kind}]\nlogo = {:?}\n", logo.display()))
        .collect::<String>()
        + "[theme.providers.pi]\nlogo = \"\"\n";
    std::fs::write(&theme_path, text).unwrap();
    let files = MachineConfigFiles::from_paths(path.clone(), dir.path().join("agents-home"));

    let errors = broken_machine_files_in(&files);

    let messages = errors
        .iter()
        .map(|error| match error {
            ConfigErr::Theme { path, message } if path == &theme_path => message.as_str(),
            other => panic!("a logo problem is kept as a theme record: {other:?}"),
        })
        .collect::<Vec<_>>();
    assert_eq!(messages.len(), 3, "an empty logo is unset: {messages:?}");
    for (kind, logo, cause) in [
        ("claude", &invalid, "is not valid SVG"),
        ("codex", &huge, "cap"),
        ("grok", &missing, "reading provider logo"),
    ] {
        let message = messages
            .iter()
            .find(|message| message.contains(&logo.display().to_string()))
            .unwrap_or_else(|| panic!("{kind}'s logo is kept: {messages:?}"));
        assert!(message.contains(cause), "{message}");
        assert!(
            message.contains(&format!("as if `[theme.providers.{kind}] logo` were unset")),
            "{message}"
        );
    }
    let theme = load_no_fragments(&path).unwrap().theme;
    assert_eq!(
        theme.providers["claude"].logo.as_deref(),
        Some(invalid.to_str().unwrap()),
        "the room still loads the theme"
    );
}

#[test]
fn a_logo_path_that_is_not_a_regular_file_is_refused_before_it_is_opened() {
    let dir = tempdir().expect("tempdir");
    let fifo = dir.path().join("logo.svg");
    nix::unistd::mkfifo(&fifo, nix::sys::stat::Mode::S_IRWXU).expect("mkfifo");
    let raw = fifo.display().to_string();
    let (sent, received) = std::sync::mpsc::channel();
    std::thread::spawn(move || sent.send(read_logo_file(&raw)));

    let read = received
        .recv_timeout(std::time::Duration::from_secs(5))
        .expect("a FIFO with no writer does not block the read");

    let error = read.expect_err("a FIFO is no logo");
    assert!(error.contains("not a regular file"), "{error}");
}

#[test]
fn lenient_load_falls_back_only_for_the_broken_file() {
    let dir = tempdir().unwrap();
    let path = write(&dir, "not = = toml");
    write_definition(
        dir.path(),
        "agents/planner.md",
        "description: Planner\nharness: codex\ntools: []",
        "",
    );
    let config = MachineConfig::load_lenient_from(&path, dir.path(), &BTreeMap::new());
    assert_eq!(config.accounts, AccountsConfig::default());
    assert_eq!(config.agents.profiles.0["planner"].agent, "codex");
    let notice = config.notices.unreadable_files.get(&path).unwrap();
    assert!(notice.contains("TOML error"));
    assert!(notice.contains("line 1"));
    std::fs::write(
        &path,
        "[agents.worktree.hooks]\ncreated = 'touch HOOKRAN'\n",
    )
    .unwrap();
    let config = MachineConfig::load_lenient_from(&path, dir.path(), &BTreeMap::new());
    assert!(config.notices.unreadable_files.is_empty());
}

#[test]
fn typing_hold_defaults_and_round_trips() {
    let values = ["", "typing_hold = 'off'", "typing_hold = '2m'"].map(|raw| {
        let config: HarnessConfig = toml::from_str(raw).unwrap();
        toml::Value::try_from(config)
            .unwrap()
            .get("typing_hold")
            .cloned()
    });
    assert_eq!(
        values,
        ["30s", "off", "2m"].map(|value| Some(toml::Value::String(value.to_owned())))
    );
}

#[test]
fn typing_hold_invalid_value_warns_and_uses_the_default() {
    let dir = tempdir().unwrap();
    let path = write(&dir, "[harness]\ntyping_hold = 'yesterday'\n");
    let config = load_lenient_no_fragments(&path);
    let warning = config.notices.unreadable_files.get(&path);
    assert!(
        warning.is_some_and(|warning| warning.contains("harness.typing_hold")),
        "{warning:?}"
    );
    assert_eq!(
        toml::Value::try_from(config.harness)
            .unwrap()
            .get("typing_hold"),
        Some(&toml::Value::String("30s".to_owned()))
    );
}

#[test]
fn a_zero_workflow_depth_warns_and_runs_as_if_absent() {
    let dir = tempdir().unwrap();
    let path = write(&dir, "[agents]\nmax-workflow-depth = 0\n");
    let config = load_lenient_no_fragments(&path);
    let warning = config.notices.unreadable_files.get(&path);
    assert!(
        warning.is_some_and(|warning| warning
            .contains("agents.max-workflow-depth must be a whole number from 1 to 255")),
        "{warning:?}"
    );
    assert_eq!(config.agents.max_workflow_depth, 3);
}

#[test]
fn account_budget_validation_is_typed_and_lenient_load_preserves_preflight_detail() {
    let dir = tempdir().expect("tempdir");
    let config_path = write(
        &dir,
        "[accounts.budget]\nclaude = \"100/day\"\namp = \"50/day\"\n",
    );

    assert!(matches!(
        load_no_fragments(&config_path),
        Err(ConfigErr::AccountBudget {
            source: AccountBudgetConfigError::Unsupported { kind },
            ..
        }) if kind == "amp"
    ));
    let lenient = load_lenient_no_fragments(&config_path);
    assert_eq!(
        lenient.accounts.budget("claude").map(AccountCap::as_usd),
        Some(100.0)
    );
    assert_eq!(
        lenient.accounts.budget("amp").map(AccountCap::as_usd),
        Some(50.0)
    );
}

#[test]
fn core_parse_accepts_supported_budget_and_amp_display_limit() {
    let dir = tempdir().expect("tempdir");
    let config_path = write(
        &dir,
        "[accounts.budget]\nclaude = \"100/day\"\n[accounts.usage_limit_usd]\namp = 25\n",
    );

    let config = load_no_fragments(&config_path).expect("valid account config");
    assert_eq!(
        config.accounts.budget("claude").map(AccountCap::as_usd),
        Some(100.0)
    );
    assert_eq!(config.accounts.usage_limit("amp"), Some(25.0));
}

#[test]
fn strict_load_ignores_unknown_keys_and_records_their_source_files() {
    let dir = tempdir().expect("tempdir");
    let agents_home = tempdir().expect("agents home");
    let config_path = write(
        &dir,
        "[[notifications.handler]]\ncommand = \"true\"\nfuture = true\n",
    );
    write_named(&dir, THEME_FILE, "[theme.glyphs]\nfuture = true\n");
    let theme_path = dir.path().join(THEME_FILE);
    write_named(
        &dir,
        LOOP_FILE,
        "[tasks.nightly]\nargs = [\"true\"]\nroot = \"/tmp\"\nfuture = true\n",
    );

    let config = MachineConfig::load_from(&config_path, agents_home.path()).expect("load");

    assert_eq!(
        config.notices.unknown_keys,
        [
            UnknownConfigKey {
                path: config_path,
                key: "notifications.handler.0.future".to_owned(),
            },
            UnknownConfigKey {
                path: theme_path,
                key: "theme.glyphs.future".to_owned(),
            },
        ],
        "loop rows are strict and refuse unknown keys instead of emitting unknown-key notices"
    );
}

#[test]
fn the_removed_daemon_table_is_an_unknown_key() {
    for raw in [
        "[daemon]\n",
        "[[daemon.pane]]\ncommand = \"stats\"\n",
        "[daemon]\n[[daemon.pane]]\ncommand = \"btop\"\ncwd = \"/var/log\"\n",
    ] {
        let dir = tempdir().unwrap();
        let path = write(&dir, raw);
        let machine = MachineConfig::load_lenient_from(
            &path,
            &dir.path().join("definitions"),
            &BTreeMap::new(),
        );
        assert!(
            machine
                .notices
                .unknown_keys
                .iter()
                .any(|notice| notice.key.split('.').next() == Some("daemon")),
            "{raw}: {:?}",
            machine.notices
        );
    }
}

#[test]
fn retired_subagent_display_keys_warn_and_load() {
    let dir = tempdir().unwrap();
    let path = write_named(
        &dir,
        THEME_FILE,
        "[theme.display]\nrecent_subagent_secs = 60\nmax_recent_subagents = 2\n\
         stale_after_secs = 7\n",
    );
    for config in [
        load_no_fragments(&path).expect("retired keys load"),
        load_lenient_no_fragments(&path),
    ] {
        assert_eq!(config.theme.display.stale_after_secs, 7);
        let mut keys: Vec<_> = config
            .notices
            .unknown_keys
            .iter()
            .map(|notice| notice.key.as_str())
            .collect();
        keys.sort_unstable();
        assert_eq!(
            keys,
            [
                "theme.display.max_recent_subagents",
                "theme.display.recent_subagent_secs",
            ]
        );
    }
}

#[test]
fn retired_theme_roles_warn_without_changing_other_settings() {
    let dir = tempdir().unwrap();
    let path = write_named(
        &dir,
        THEME_FILE,
        "[theme.animations.resolving]\ncolor = 'meta'\n\
         [theme.animations.working]\ncolor = 'cool'\n\
         [theme.glyphs.unicode.status]\nresolving = '⠙'\nworking = 'w'\n\
         [theme.glyphs.nerd_font.status]\nresolving = '⠙'\nworking = 'n'\n\
         [theme.glyphs.unicode.makr]\ntotal = ['ignored']\n\
         [theme.glyphs.unicode.card]\nwait_shell = '❯'\n",
    );
    let strict = load_no_fragments(&path);
    assert!(strict.is_ok(), "unknown theme roles must load: {strict:?}");
    for config in [strict.unwrap(), load_lenient_no_fragments(&path)] {
        assert!(config.notices.unreadable_files.is_empty());
        assert_eq!(
            config.theme.animations.working.as_ref().unwrap().color,
            Some(AnimationColor::Cool)
        );
        for (set, glyph) in [("unicode", "w"), ("nerd_font", "n")] {
            assert_eq!(
                config.theme.glyphs.glyph(set, GlyphRole::StatusWorking),
                Some(glyph)
            );
        }
        let mut keys: Vec<_> = config
            .notices
            .unknown_keys
            .iter()
            .map(|notice| {
                assert_eq!(notice.path, dir.path().join(THEME_FILE));
                assert_eq!(
                    notice.to_string(),
                    format!(
                        "unknown config key `{}` in {} — ignored; run `rimz setup` to remove it",
                        notice.key,
                        notice.path.display()
                    )
                );
                notice.key.as_str()
            })
            .collect();
        keys.sort_unstable();
        assert_eq!(
            keys,
            [
                "theme.animations.resolving",
                "theme.glyphs.nerd_font.status.resolving",
                "theme.glyphs.unicode.card.wait_shell",
                "theme.glyphs.unicode.makr",
                "theme.glyphs.unicode.status.resolving",
            ]
        );
    }
}

#[test]
fn stable_read_retries_when_stamp_moves_during_read() {
    let stamp = std::cell::Cell::new(0);
    let reads = std::cell::Cell::new(0);
    let result = read_stable(
        stamp.get(),
        || stamp.get(),
        |_, _| false,
        || {
            reads.set(reads.get() + 1);
            if reads.get() < 3 {
                stamp.set(stamp.get() + 1);
                "torn"
            } else {
                "complete"
            }
        },
    );
    assert_eq!((result, reads.get()), (Some((2, "complete")), 3));
}

#[test]
fn stable_read_reads_quiet_unchanged_stamp_once() {
    let reads = std::cell::Cell::new(0);
    let stamps = std::cell::Cell::new(0);
    let result = read_stable(
        7,
        || {
            stamps.set(stamps.get() + 1);
            7
        },
        |_, _| false,
        || {
            reads.set(reads.get() + 1);
            "complete"
        },
    );
    assert_eq!(
        (result, reads.get(), stamps.get()),
        (Some((7, "complete")), 1, 1)
    );
}

#[test]
fn stable_read_stops_at_attempt_limit() {
    let reads = std::cell::Cell::new(0);
    let stamps = std::cell::Cell::new(0);
    let result = read_stable(
        0,
        || {
            stamps.set(stamps.get() + 1);
            stamps.get()
        },
        |_, _| false,
        || reads.set(reads.get() + 1),
    );
    assert_eq!(
        (result, reads.get(), stamps.get()),
        (None, STABLE_READ_ATTEMPTS, STABLE_READ_ATTEMPTS)
    );
}

#[test]
fn narrow_file_memo_reuses_parses_and_revalidates_stamps() {
    use std::sync::atomic::{AtomicUsize, Ordering};

    static PARSES: AtomicUsize = AtomicUsize::new(0);
    fn parse(path: &Path, text: &str) -> Result<Parsed<CoreConfig>> {
        PARSES.fetch_add(1, Ordering::Relaxed);
        parse_core_text_collecting(path, text)
    }

    let dir = tempdir().unwrap();
    let path = write(&dir, "[sidebar]\nfocus_key = 'Alt+x'\n");
    set_modified_time(&path, SystemTime::now() - Duration::from_secs(1));
    let memo = Mutex::new(HashMap::new());
    let read = |path: &Path| read_file_lenient(path.to_path_buf(), path, &memo, parse);
    let expire = || {
        let expired = Instant::now() - CONFIG_STAMP_TTL - Duration::from_millis(1);
        for entry in memo.lock().unwrap().values_mut() {
            entry.last_verified = expired;
        }
    };

    assert_eq!(read(&path).sidebar.focus_key, "Alt+x");
    assert_eq!(read(&path).sidebar.focus_key, "Alt+x");
    assert_eq!(PARSES.load(Ordering::Relaxed), 1);
    expire();
    assert_eq!(read(&path).sidebar.focus_key, "Alt+x");
    assert_eq!(PARSES.load(Ordering::Relaxed), 1);

    std::fs::write(&path, "[sidebar]\nfocus_key = 'Alt+yy'\n").unwrap();
    set_modified_time(&path, SystemTime::now() - Duration::from_secs(1));
    assert_eq!(read(&path).sidebar.focus_key, "Alt+x");
    assert_eq!(PARSES.load(Ordering::Relaxed), 1);
    expire();
    assert_eq!(read(&path).sidebar.focus_key, "Alt+yy");
    assert_eq!(PARSES.load(Ordering::Relaxed), 2);

    let other_dir = tempdir().unwrap();
    let other = write(&other_dir, "[sidebar]\nfocus_key = 'Alt+z'\n");
    set_modified_time(&other, SystemTime::now() - Duration::from_secs(1));
    assert_eq!(read(&other).sidebar.focus_key, "Alt+z");
    assert_eq!(PARSES.load(Ordering::Relaxed), 3);
}

#[test]
fn narrow_file_memo_keeps_last_quiet_value_during_rewrite() {
    let dir = tempdir().unwrap();
    let path = write(&dir, "[sidebar]\nfocus_key = 'Alt+x'\n");
    set_modified_time(&path, SystemTime::now() - Duration::from_secs(1));
    let memo = Mutex::new(HashMap::new());
    let read = || read_file_lenient(path.clone(), &path, &memo, parse_core_text_collecting);
    let expire = || {
        let expired = Instant::now() - CONFIG_STAMP_TTL - Duration::from_millis(1);
        for entry in memo.lock().unwrap().values_mut() {
            entry.last_verified = expired;
        }
    };
    assert_eq!(read().sidebar.focus_key, "Alt+x");
    assert!(
        !memo.lock().unwrap().is_empty(),
        "a quiet read must populate the memo"
    );

    std::fs::write(&path, "[sidebar]\nfocus_key = 'Alt+yy'\n").unwrap();
    set_modified_time(&path, SystemTime::now() + Duration::from_secs(1));
    let other = dir.path().join("other.toml");
    std::fs::write(&other, "[sidebar]\nfocus_key = 'Alt+z'\n").unwrap();
    set_modified_time(&other, SystemTime::now() + Duration::from_secs(1));
    assert_eq!(
        read_file_lenient(other.clone(), &other, &memo, parse_core_text_collecting)
            .sidebar
            .focus_key,
        "Alt+z"
    );
    expire();
    assert_eq!(
        read().sidebar.focus_key,
        "Alt+x",
        "an unquiet read of another path without a prior cache entry must not replace this path's cached value"
    );

    set_modified_time(&path, SystemTime::now() - Duration::from_secs(1));
    expire();
    assert_eq!(read().sidebar.focus_key, "Alt+yy");
}

#[test]
fn narrow_core_readers_share_the_memo() {
    let dir = tempdir().unwrap();
    let path = write(&dir, "[agents.attention]\nactive_grace_secs = 7\n");
    set_modified_time(&path, SystemTime::now() - Duration::from_secs(1));
    assert_eq!(
        read_core_lenient(&path)
            .agents
            .attention
            .active_grace_secs
            .get(),
        7
    );
    std::fs::write(&path, "[agents.attention]\nactive_grace_secs = 8\n").unwrap();
    assert_eq!(
        AttentionConfig::load_lenient_from(&path)
            .active_grace_secs
            .get(),
        7
    );
}

#[test]
fn load_memo_reuses_unchanged_inputs_and_busts_on_file_change() {
    let dir = tempdir().expect("tempdir");
    let agents_home = tempdir().expect("agents home");
    let config_path = write(&dir, "[sidebar]\nfocus_key = \"Alt+x\"\n");

    let first = MachineConfig::load_with_memo(&config_path, agents_home.path());
    let second = MachineConfig::load_with_memo(&config_path, agents_home.path());
    assert_eq!(second, first);

    std::fs::write(&config_path, "[sidebar]\nfocus_key = \"Alt+yy\"\n").expect("rewrite config");
    expire_load_memo();
    let changed = MachineConfig::load_with_memo(&config_path, agents_home.path());
    assert_eq!(changed.sidebar.focus_key, "Alt+yy");
    assert_ne!(changed, first);
}

#[test]
fn load_memo_skips_torn_theme_pet_rewrite() {
    let dir = tempdir().expect("tempdir");
    let agents_home = tempdir().expect("agents home");
    let config_path = write(&dir, "");
    let theme_path = dir.path().join(THEME_FILE);
    std::fs::write(
        &theme_path,
        "[theme.pets]\nenabled = true\npet = \"dewey\"\n",
    )
    .expect("write initial theme");

    let first = MachineConfig::load_with_memo(&config_path, agents_home.path());
    assert!(first.theme.pets.enabled);
    assert_eq!(first.theme.pets.pet, "dewey");

    std::fs::write(&theme_path, "[theme.pets]\nenabled = true\n").expect("write torn theme");
    set_modified_time(
        &theme_path,
        std::time::SystemTime::now() + std::time::Duration::from_secs(1),
    );

    expire_load_memo();
    let during_rewrite = MachineConfig::load_with_memo(&config_path, agents_home.path());

    assert!(during_rewrite.theme.pets.enabled);
    assert_eq!(
        during_rewrite.theme.pets.pet, "dewey",
        "torn theme read must keep last-known-good pet"
    );

    std::fs::write(
        &theme_path,
        "[theme.pets]\nenabled = true\npet = \"seedy\"\n",
    )
    .expect("finish theme rewrite");
    set_modified_time(
        &theme_path,
        std::time::SystemTime::now() - std::time::Duration::from_secs(1),
    );

    expire_load_memo();
    let changed = MachineConfig::load_with_memo(&config_path, agents_home.path());
    assert!(changed.theme.pets.enabled);
    assert_eq!(changed.theme.pets.pet, "seedy");
}

#[test]
fn removed_agents_tables_fail_fast_with_the_rename() {
    let dir = tempdir().expect("tempdir");
    for (legacy, expected_detail) in [
        ("[tab]\nkeywords = []\n", "[tab]"),
        ("[agents.aliases]\nvim = \"nvim\"\n", "[agents.aliases]"),
        (
            "[agents.layouts]\nreview = \"claude,codex\"\n",
            "teams/<name>.md",
        ),
        (
            "[agents.loop.tasks.old]\n\
             spec = \"claude\"\n\
             prompt = \"wait\"\n\
             root = \"/repo\"\n\
             every = \"1h\"\n",
            "loop.toml",
        ),
    ] {
        match load_no_fragments(&write_named(&dir, "config.toml", legacy)) {
            Err(ConfigErr::RemovedTable { detail, .. }) => {
                assert!(detail.contains(expected_detail), "{detail}");
            }
            other => panic!("expected RemovedTable for {legacy:?}, got {other:?}"),
        }
    }

    load_no_fragments(&write_named(
        &dir,
        "config.toml",
        "[agents]\nplacement = \"tab\"\n\n[agents.commands]\nvim = \"nvim\"\n",
    ))
    .expect("current agents config loads");
}

#[test]
fn startup_relaunch_defaults_to_three_after_three_seconds_and_parses_overrides() {
    let dir = tempdir().expect("tempdir");
    let defaulted = load_no_fragments(&write_named(&dir, "config.toml", ""))
        .expect("load default agents config");
    assert_eq!(defaulted.agents.startup_relaunches, 3);
    assert_eq!(defaulted.agents.startup_relaunch_wait, "3s");

    let tuned = load_no_fragments(&write_named(
        &dir,
        "config.toml",
        "[agents]\nstartup-relaunches = 0\nstartup-relaunch-wait = \"0s\"\n",
    ))
    .expect("load startup relaunch overrides");
    assert_eq!(tuned.agents.startup_relaunches, 0);
    assert_eq!(tuned.agents.startup_relaunch_wait, "0s");
}

#[test]
fn startup_relaunch_wait_accepts_zero_through_a_day_and_refuses_the_rest_with_the_fix() {
    let with_wait = |wait: &str| AgentsConfig {
        startup_relaunch_wait: wait.to_owned(),
        ..AgentsConfig::default()
    };
    for (wait, secs) in [
        ("0s", 0),
        ("3s", 3),
        ("2m", 120),
        ("24h", 86_400),
        ("1d", 86_400),
    ] {
        assert_eq!(
            with_wait(wait).startup_relaunch_wait().expect(wait),
            Duration::from_secs(secs),
        );
    }
    assert_eq!(
        AgentsConfig::default()
            .startup_relaunch_wait()
            .expect("default"),
        Duration::from_secs(3),
    );
    for wait in [
        "",
        "s",
        "soon",
        "3",
        "1.5s",
        "86401s",
        "25h",
        "2d",
        "18446744073709551615s",
        "18446744073709551615d",
        "99999999999999999999999s",
    ] {
        let message = with_wait(wait)
            .startup_relaunch_wait()
            .expect_err(wait)
            .to_string();
        for part in [
            "agents.startup-relaunch-wait",
            "0s through 24h",
            "rimz config set agents.startup-relaunch-wait 3s",
        ] {
            assert!(message.contains(part), "{wait:?}: {message}");
        }
    }
    let disabled = AgentsConfig {
        startup_relaunches: 0,
        ..with_wait("soon")
    };
    assert_eq!(
        disabled.startup_relaunch_wait().expect("unused"),
        Duration::ZERO
    );
}

#[test]
fn auto_approve_delay_accepts_floor_and_above_and_refuses_below_floor_and_invalid_with_fix() {
    let with_delay = |delay: &str| AgentsConfig {
        auto_approve_delay: delay.to_owned(),
        ..AgentsConfig::default()
    };
    assert_eq!(AgentsConfig::default().auto_approve_delay, "5m");
    assert_eq!(
        AgentsConfig::default()
            .auto_approve_delay()
            .expect("default"),
        Duration::from_secs(5 * 60),
    );
    for (delay, secs) in [
        ("3m", 3 * 60),
        ("180s", 180),
        ("5m", 5 * 60),
        ("2h", 2 * 3_600),
        ("30d", 30 * 86_400),
        ("365d", 365 * 86_400),
    ] {
        assert_eq!(
            with_delay(delay).auto_approve_delay().expect(delay),
            Duration::from_secs(secs),
        );
    }
    for delay in ["0s", "179s", "2m"] {
        let message = with_delay(delay)
            .auto_approve_delay()
            .expect_err(delay)
            .to_string();
        assert_eq!(
            message,
            format!(
                "invalid agents.auto-approve-delay `{delay}`: must be at least 3m; use a duration of at least 3m, e.g. `rimz config set agents.auto-approve-delay 5m`"
            ),
            "{delay:?}: {message}"
        );
    }
    for (delay, expected_reason) in [
        ("", "duration is empty"),
        (
            "m",
            "duration `m` is not an integer: cannot parse integer from empty string",
        ),
        ("soon", "unknown duration unit `soon`; use s/m/h/d"),
        ("5", "unknown duration unit ``; use s/m/h/d"),
        ("3.5m", "unknown duration unit `.5m`; use s/m/h/d"),
        (
            "99999999999999999999999s",
            "duration `99999999999999999999999s` is not an integer: number too large to fit in target type",
        ),
    ] {
        let message = with_delay(delay)
            .auto_approve_delay()
            .expect_err(delay)
            .to_string();
        assert_eq!(
            message,
            format!(
                "invalid agents.auto-approve-delay `{delay}`: {expected_reason}; use a duration of at least 3m, e.g. `rimz config set agents.auto-approve-delay 5m`"
            ),
            "{delay:?}: {message}"
        );
    }

    let dir = tempdir().expect("tempdir");
    let loaded = load_no_fragments(&write_named(
        &dir,
        "config.toml",
        "[agents]\nauto-approve-delay = \"2m\"\n",
    ))
    .expect("sub-floor auto-approve-delay must not break config.toml deserialize");
    assert_eq!(loaded.agents.auto_approve_delay, "2m");
    assert!(loaded.agents.auto_approve_delay().is_err());
}

#[test]
fn agent_chain_length_defaults_parses_override_and_rejects_retired_key() {
    let dir = tempdir().expect("tempdir");
    let defaulted = load_no_fragments(&write_named(&dir, "config.toml", ""))
        .expect("load default agents config");
    assert_eq!(defaulted.agents.max_chain_length, 3);

    let tuned = load_no_fragments(&write_named(
        &dir,
        "config.toml",
        "[agents]\nmax-chain-length = 5\n",
    ))
    .expect("load chain length override");
    assert_eq!(tuned.agents.max_chain_length, 5);
    assert_eq!(defaulted.agents.max_workflow_depth, 3);
    let deeper = load_no_fragments(&write_named(
        &dir,
        "config.toml",
        "[agents]\nmax-workflow-depth = 1\n",
    ))
    .expect("load workflow depth override");
    assert_eq!(
        (
            deeper.agents.max_workflow_depth,
            deeper.agents.max_chain_length
        ),
        (1, 3)
    );

    match load_no_fragments(&write_named(
        &dir,
        "config.toml",
        "[agents]\nmax-launch-depth = 1\n",
    )) {
        Err(ConfigErr::RemovedKey { detail, .. }) => {
            assert!(detail.contains("max-chain-length"), "{detail}");
            assert!(
                detail.contains("default also changed from 1 to 3"),
                "{detail}"
            );
        }
        other => panic!("expected RemovedKey for retired launch-depth key, got {other:?}"),
    }
}

#[test]
fn allow_routine_rimz_defaults_on_and_parses_override() {
    let dir = tempdir().unwrap();
    let defaulted = load_no_fragments(&write_named(&dir, "config.toml", "")).unwrap();
    assert_eq!(
        serde_json::to_value(&defaulted.agents).unwrap()["allow-routine-rimz"],
        true
    );
    let tuned = load_no_fragments(&write_named(
        &dir,
        "config.toml",
        "[agents]\nallow-routine-rimz = false\n",
    ))
    .unwrap();
    assert_eq!(
        serde_json::to_value(&tuned.agents).unwrap()["allow-routine-rimz"],
        false
    );
    let project = tempdir().unwrap();
    std::fs::create_dir(project.path().join(".rimz")).unwrap();
    std::fs::write(
        project.path().join(".rimz/config.toml"),
        "[agents]\nallow-routine-rimz = true\n",
    )
    .unwrap();
    for trusted in [false, true] {
        if trusted {
            crate::trust::grant_with_roots(project.path(), dir.path()).unwrap();
        }
        let effective =
            super::effective::load_with_roots(&tuned, project.path(), dir.path()).unwrap();
        assert!(!effective.allow_routine_rimz);
    }
}

#[test]
fn runtime_env_defaults_on_and_only_the_machine_layer_sets_it() {
    let dir = tempdir().unwrap();
    let defaulted = load_no_fragments(&write_named(&dir, "config.toml", "")).unwrap();
    assert_eq!(
        serde_json::to_value(&defaulted.agents).unwrap()["runtime-env"],
        true
    );
    let tuned = load_no_fragments(&write_named(
        &dir,
        "config.toml",
        "[agents]\nruntime-env = false\n",
    ))
    .unwrap();
    assert_eq!(
        serde_json::to_value(&tuned.agents).unwrap()["runtime-env"],
        false
    );
    let project = tempdir().unwrap();
    std::fs::create_dir(project.path().join(".rimz")).unwrap();
    std::fs::write(
        project.path().join(".rimz/config.toml"),
        "[agents]\nruntime-env = true\n",
    )
    .unwrap();
    for trusted in [false, true] {
        if trusted {
            crate::trust::grant_with_roots(project.path(), dir.path()).unwrap();
        }
        let effective =
            super::effective::load_with_roots(&tuned, project.path(), dir.path()).unwrap();
        assert!(!effective.runtime_env);
        let effective =
            super::effective::load_with_roots(&defaulted, project.path(), dir.path()).unwrap();
        assert!(effective.runtime_env);
    }
}

#[test]
fn env_reminder_defaults_on_and_parses_override() {
    let dir = tempdir().expect("tempdir");
    let defaulted = load_no_fragments(&write_named(&dir, "config.toml", "")).unwrap();
    assert!(defaulted.agents.env_reminder);
    let tuned = load_no_fragments(&write_named(
        &dir,
        "config.toml",
        "[agents]\nenv-reminder = false\n",
    ))
    .unwrap();
    assert!(!tuned.agents.env_reminder);
}

#[test]
fn agents_shell_defaults_absent_and_parses_a_path() {
    let dir = tempdir().expect("tempdir");
    let defaulted = load_no_fragments(&write_named(&dir, "config.toml", "")).unwrap();
    assert_eq!(defaulted.agents.shell, None);
    let tuned = load_no_fragments(&write_named(
        &dir,
        "config.toml",
        "[agents]\nshell = \"/bin/bash\"\n",
    ))
    .unwrap();
    assert_eq!(tuned.agents.shell.as_deref(), Some(Path::new("/bin/bash")));
}

#[test]
fn retired_git_reminder_names_env_reminder() {
    let dir = tempdir().unwrap();
    match load_no_fragments(&write_named(
        &dir,
        "config.toml",
        "[agents]\ngit-reminder = false\n",
    )) {
        Err(ConfigErr::RemovedKey { detail, .. }) => assert!(detail.contains("env-reminder")),
        other => panic!("expected RemovedKey, got {other:?}"),
    }
}

#[test]
fn retired_throttle_check_keys_are_refused_and_plain_throttle_still_loads() {
    let dir = tempdir().unwrap();
    let expected = "`[throttle] check` and `check-timeout` were removed; delete them from this file; `[middleware] launch` replaces them";
    for body in [
        "[throttle]\ncheck = \"true\"\n",
        "[throttle]\ncheck-timeout = \"30s\"\n",
        "[throttle]\ncheck = \"true\"\ncheck-timeout = \"30s\"\n",
    ] {
        match load_no_fragments(&write_named(&dir, "config.toml", body)) {
            Err(ConfigErr::RemovedKey { detail, .. }) => {
                assert_eq!(detail, expected, "{body}: {detail}");
            }
            other => panic!("{body}: expected RemovedKey, got {other:?}"),
        }
    }

    let ok = load_no_fragments(&write_named(
        &dir,
        "config.toml",
        "[throttle]\nstagger = \"30s\"\n",
    ))
    .expect("plain [throttle] table still loads");
    assert_eq!(ok.throttle.stagger(), Some(Duration::from_secs(30)));
}

#[test]
fn subagent_launch_defaults_parse_and_round_trip() {
    let defaulted: AgentsConfig = toml::from_str("").expect("parse defaults");
    assert_eq!(defaulted.subagents.timeout, "30m");
    assert_eq!(defaulted.subagents.warn, ["10m", "5m"]);
    assert_eq!(defaulted.subagents.grace, "5m");
    assert_eq!(defaulted.subagents.linger, "10m");
    assert_eq!(
        defaulted.subagents.linger().expect("default linger"),
        Duration::from_secs(10 * 60)
    );

    let parsed: AgentsConfig = toml::from_str(
        "[subagents]\n\
         timeout = \"45m\"\nwarn = [\"9m\", \"2m\"]\ngrace = \"1m\"\nlinger = \"2m\"\n",
    )
    .expect("parse subagent defaults");
    assert_eq!(parsed.subagents.timeout, "45m");
    assert_eq!(parsed.subagents.warn, ["9m", "2m"]);
    assert_eq!(parsed.subagents.grace, "1m");
    assert_eq!(parsed.subagents.linger, "2m");
    assert_eq!(
        parsed.subagents.linger().expect("configured linger"),
        Duration::from_secs(2 * 60)
    );

    let encoded = toml::to_string(&parsed).expect("serialize agents");
    assert_eq!(
        toml::from_str::<AgentsConfig>(&encoded).expect("round-trip agents"),
        parsed
    );

    let parsed =
        toml::from_str::<AgentsConfig>("[subagents]\nbudget = \"5/day\"\n").expect("ignored key");
    assert_eq!(parsed.subagents, SubagentsConfig::default());
}

#[test]
fn subagent_linger_enforces_one_minute_floor_and_falls_back_to_default() {
    assert_eq!(
        SubagentsConfig::parse_linger("1m").expect("exact floor"),
        Duration::from_secs(60)
    );
    assert_eq!(
        SubagentsConfig::parse_linger("60s").expect("60s equals floor"),
        Duration::from_secs(60)
    );
    assert_eq!(
        SubagentsConfig::parse_linger("2h").expect("hours"),
        Duration::from_secs(2 * 3600)
    );
    for bad in ["0s", "59s", "10", "soon", ""] {
        let config = SubagentsConfig {
            linger: bad.to_owned(),
            ..Default::default()
        };
        assert!(config.linger().is_err(), "accepted invalid linger `{bad}`");
        assert_eq!(
            config.linger_or_default(),
            SubagentsConfig::DEFAULT_LINGER,
            "invalid linger `{bad}` must fall back to 10m"
        );
    }
}

#[test]
fn forward_compat_keys_and_retired_sections_are_ignored() {
    let dir = tempdir().expect("tempdir");
    let config = load_no_fragments(&write(
        &dir,
        "sound_profile = \"chime\"\n\
         [zellij]\n\
         default_mode = \"normal\"\n\
         [remote_control]\n\
         codex = true\n\
         capacity = 16\n\
         [worktree]\n\
         base = \"fresh\"\n\
         [sidebar]\n\
         refresh_ms = 100\n\
         focus_key = \"Alt+x\"\n",
    ))
    .expect("forward-compatible keys ignored");

    assert!(config.remote_control.enabled_for("codex"));
    assert!(!config.remote_control.enabled_for("claude"));
    assert_eq!(config.sidebar.focus_key, "Alt+x");
    assert_eq!(config.zellij, ZellijConfig::default());
    assert_eq!(config.agents.worktree, WorktreeConfig::default());
}

#[test]
fn team_owns_and_flip_compact_parse_default_and_round_trip() {
    use crate::store::message::AutoCompact;

    let harness: HarnessConfig =
        toml::from_str("flip_compact = \"180k\"").expect("parse harness threshold");
    let encoded = toml::to_string(&harness).expect("serialize harness threshold");
    assert_eq!(
        toml::from_str::<HarnessConfig>(&encoded).expect("round trip"),
        harness
    );
    assert_eq!(HarnessConfig::default().flip_compact, None);
    let team: Team = toml::from_str(
        r#"
        [[roles]]
        role = "planner"
        profile = "claude"
        owns = ["Explore", "Plan", "Reflect"]
        flip-compact = "220k"
        [[roles]]
        role = "coder"
        profile = "codex"
        [[roles]]
        role = "reviewer"
        profile = "claude"
        flip-compact = "off"
        [[roles]]
        role = "plan-default"
        profile = "claude"
        owns = ["Plan"]
        "#,
    )
    .expect("parse ownership");
    assert_eq!(
        team.roles[0].flip_compact,
        Some(agents::FlipCompact::Threshold(AutoCompact::Tokens(220_000)))
    );
    assert!(team.roles[1].owns.is_empty());
    assert_eq!(team.roles[1].flip_compact, None);
    assert_eq!(team.roles[2].flip_compact, Some(agents::FlipCompact::Off));
    for (raw, coder, planner) in [
        ("", Some(180_000), Some(120_000)),
        ("flip_compact = \"100k\"", Some(100_000), Some(100_000)),
        ("flip_compact = \"off\"", None, None),
    ] {
        let machine: HarnessConfig = toml::from_str(raw).expect("machine policy");
        assert_eq!(
            team.flip_compact("coder", machine.flip_compact),
            coder.map(AutoCompact::Tokens)
        );
        assert_eq!(
            team.flip_compact("plan-default", machine.flip_compact),
            planner.map(AutoCompact::Tokens)
        );
        assert_eq!(
            team.flip_compact("planner", machine.flip_compact),
            Some(AutoCompact::Tokens(220_000))
        );
        assert_eq!(team.flip_compact("reviewer", machine.flip_compact), None);
        assert_eq!(team.flip_compact("missing", machine.flip_compact), None);
    }
    assert_eq!(team.owner_of("Plan"), Some("planner"));
    assert_eq!(team.owner_of("plan"), None);
    assert_eq!(team.owner_of(DONE_STAGE), None);
    assert_eq!(
        team.owned_stages().collect::<Vec<_>>(),
        ["Explore", "Plan", "Reflect", "Plan"]
    );
    let encoded = toml::to_string(&team).expect("serialize ownership");
    assert_eq!(toml::from_str::<Team>(&encoded).expect("round trip"), team);
    let defaults = toml::to_string(&team.roles[1]).expect("serialize defaults");
    assert!(!defaults.contains("owns"));
    assert!(!defaults.contains("flip-compact"));
    for raw in ["70%", "off"] {
        let role: RoleBinding = toml::from_str(&format!(
            "role = \"coder\"\nprofile = \"codex\"\nflip-compact = \"{raw}\""
        ))
        .expect("parse role override");
        let encoded = toml::to_string(&role).expect("serialize role override");
        assert_eq!(
            toml::from_str::<RoleBinding>(&encoded).expect("round trip"),
            role
        );
    }
    assert!(
        toml::from_str::<RoleBinding>(
            "role = \"coder\"\nprofile = \"codex\"\nflip-compact = \"101%\""
        )
        .is_err()
    );
}

#[test]
fn team_signal_bindings_parse_default_and_round_trip() {
    let team: Team = toml::from_str(
        r#"
        [[roles]]
        role = "coder"
        profile = "codex"
        signals = [
            { signal = "ci.failed" },
            { signal = "agent.idle", match = { handle = "reviewer" }, prompt = "Review the result" },
        ]
        [[roles]]
        role = "reviewer"
        profile = "claude"
        "#,
    )
    .expect("parse bindings");
    let signals = &team.roles[0].signals;
    assert_eq!(signals.len(), 2);
    assert_eq!(signals[0].signal, "ci.failed");
    assert!(signals[0].matches.is_empty());
    assert!(signals[0].prompt.is_none());
    assert_eq!(signals[1].matches["handle"], "reviewer");
    assert_eq!(signals[1].prompt.as_deref(), Some("Review the result"));
    assert!(team.roles[1].signals.is_empty());
    let encoded = toml::to_string(&team).expect("serialize bindings");
    assert_eq!(toml::from_str::<Team>(&encoded).expect("round trip"), team);
    for raw in ["", "signals = []"] {
        let empty: RoleBinding =
            toml::from_str(&format!("role = \"coder\"\nprofile = \"codex\"\n{raw}"))
                .expect("default bindings");
        assert!(empty.signals.is_empty());
        assert!(
            !toml::to_string(&empty)
                .expect("serialize empty")
                .contains("signals")
        );
    }
    for signals in [
        r#"["ci.failed"]"#,
        r#"[{ prompt = "missing signal" }]"#,
        r#"[{ signal = "ci.failed", match = { branch = 1 } }]"#,
    ] {
        assert!(
            toml::from_str::<RoleBinding>(&format!(
                "role = \"coder\"\nprofile = \"codex\"\nsignals = {signals}"
            ))
            .is_err()
        );
    }
}

#[test]
fn worktree_hooks_parse_and_default_to_absent() {
    let dir = tempdir().unwrap();
    let config = load_no_fragments(&write(
        &dir,
        "[agents.worktree.hooks]\ncreated = 'echo created'\nremoved = 'echo removed'\n",
    ))
    .unwrap();
    let value = serde_json::to_value(&config.agents.worktree).unwrap();
    assert_eq!(value["hooks"]["created"], "echo created");
    assert_eq!(value["hooks"]["removed"], "echo removed");
    let defaults = load_no_fragments(&write(&dir, "")).unwrap();
    assert_eq!(defaults.agents.worktree, WorktreeConfig::default());
    assert!(
        serde_json::to_value(&defaults.agents.worktree)
            .unwrap()
            .get("base")
            .is_none(),
        "default worktree config must omit base"
    );
    assert_eq!(
        serde_json::to_value(defaults.agents.worktree).unwrap()["hooks"],
        serde_json::json!({})
    );
}

#[test]
fn worktree_hooks_refuse_blank_commands() {
    let dir = tempdir().unwrap();
    for event in ["created", "removed"] {
        for command in ["", "  "] {
            let err = load_no_fragments(&write(
                &dir,
                &format!("[agents.worktree.hooks]\n{event} = '{command}'\n"),
            ))
            .expect_err("blank hook must fail");
            assert!(
                err.to_string()
                    .contains(&format!("agents.worktree.hooks.{event}")),
                "{err}"
            );
        }
    }
}

#[test]
fn worktree_config_defaults_and_parses() {
    let dir = tempdir().expect("tempdir");
    let defaults_dir = tempdir().expect("tempdir");
    let defaults = load_no_fragments(&write(&defaults_dir, "")).expect("load");
    assert_eq!(defaults.agents.worktree.dir, "../{repo}-worktrees");
    assert_eq!(defaults.agents.worktree.base, None);
    assert!(
        serde_json::to_value(&defaults.agents.worktree)
            .unwrap()
            .get("base")
            .is_none(),
        "an absent base must stay absent on round trip"
    );

    let head: WorktreeConfig = toml::from_str("base = 'head'").unwrap();
    assert_eq!(head.base, Some(WorktreeBase::Head));
    assert_eq!(serde_json::to_value(head).unwrap()["base"], "head");

    let config = load_no_fragments(&write_named(
        &dir,
        "config.toml",
        "[agents.worktree]\n\
             dir = \"../wt-{repo}\"\n\
             base = \"fresh\"\n",
    ))
    .expect("load");
    assert_eq!(config.agents.worktree.dir, "../wt-{repo}");
    assert_eq!(config.agents.worktree.base, Some(WorktreeBase::Fresh));

    let explicit = load_no_fragments(&write_named(
        &dir,
        "config.toml",
        "[agents.worktree]\nbase = \"main\"\n",
    ))
    .expect("load");
    assert_eq!(
        explicit.agents.worktree.base,
        Some(WorktreeBase::Explicit("main".to_owned()))
    );
    assert!(
        load_no_fragments(&write_named(
            &dir,
            "config.toml",
            "[agents.worktree]\nbase = \"\"\n",
        ))
        .is_err()
    );

    assert_eq!(
        " head ".parse::<WorktreeBase>().unwrap(),
        WorktreeBase::Head
    );
    assert_eq!(
        " fresh ".parse::<WorktreeBase>().unwrap(),
        WorktreeBase::Fresh
    );
    assert_eq!(
        " refs/heads/release ".parse::<WorktreeBase>().unwrap(),
        WorktreeBase::Explicit("refs/heads/release".to_owned())
    );
    assert_eq!(
        "   ".parse::<WorktreeBase>().unwrap_err().to_string(),
        "worktree base cannot be empty"
    );

    let serde_config: WorktreeConfig =
        toml::from_str("base = \"  fresh  \"").expect("whitespace-trimmed worktree base");
    assert_eq!(serde_config.base, Some(WorktreeBase::Fresh));
    let serde_error =
        toml::from_str::<WorktreeConfig>("base = \"   \"").expect_err("empty serde worktree base");
    assert!(
        serde_error
            .to_string()
            .contains("worktree base cannot be empty")
    );
}

#[test]
fn loop_tasks_parse_and_default_empty() {
    let dir = tempdir().expect("tempdir");
    assert!(
        MachineConfig::default().r#loop.tasks.0.is_empty(),
        "no loop tasks ship by default",
    );
    let config = load_no_fragments(&write_named(
        &dir,
        "loop.toml",
        "[tasks.morning]\n\
             args = [\"rimz\", \"agents\", \"claude\", \"triage\"]\n\
             root = \"/home/me/app\"\n\
             cron = \"0 7 * * 1-5\"\n\
             timeout = \"5m\"\n\
             [tasks.self_wait]\n\
             wait = { kind = \"claude\", session = \"sess-1\", handle = \"@planner\" }\n\
             prompt = \"pick up the review\"\n\
             root = \"/home/me/app\"\n\
             fire-at = \"2026-06-01T07:00:00Z\"\n",
    ))
    .expect("load");
    let entry = config.r#loop.tasks.0.get("morning").expect("morning task");
    assert_eq!(entry.args, ["rimz", "agents", "claude", "triage"]);
    assert_eq!(entry.wait, None);
    assert_eq!(entry.refused, None);
    assert_eq!(entry.root, std::path::Path::new("/home/me/app"));
    assert_eq!(entry.cron.as_deref(), Some("0 7 * * 1-5"));
    assert_eq!(entry.timeout.as_deref(), Some("5m"));

    let bound = config.r#loop.tasks.0.get("self_wait").expect("bind task");
    assert!(bound.args.is_empty());
    let target = bound.wait.as_ref().expect("target");
    assert_eq!(target.kind, "claude");
    assert_eq!(target.session, "sess-1");
    assert_eq!(target.handle, "@planner");
}

#[test]
fn loop_loads_skip_machine_tasks_without_absolute_roots() {
    let dir = tempdir().unwrap();
    let path = write_named(
        &dir,
        LOOP_FILE,
        "[tasks.missing]\nargs=['true']\ntimeout='1m'\ncron='0 * * * *'\n\
         [tasks.empty]\nroot=''\nargs=['true']\ntimeout='1m'\ncron='0 * * * *'\n\
         [tasks.relative]\nroot='nowhere/x'\nargs=['true']\ntimeout='1m'\ncron='0 * * * *'\n\
         [tasks.dot]\nroot='.'\nargs=['true']\ntimeout='1m'\ncron='0 * * * *'\n\
         [tasks.home]\nroot='~/x'\nargs=['true']\ntimeout='1m'\ncron='0 * * * *'\n\
         [tasks.absolute]\nroot='/repo'\nargs=['true']\ntimeout='1m'\ncron='0 * * * *'\n",
    );
    let configs = [
        load_no_fragments(&path).unwrap(),
        load_lenient_no_fragments(&path),
    ];
    let loaded = configs
        .iter()
        .map(|config| {
            (
                config
                    .r#loop
                    .tasks
                    .0
                    .keys()
                    .map(String::as_str)
                    .collect::<Vec<_>>(),
                config
                    .r#loop
                    .skipped_tasks
                    .0
                    .keys()
                    .map(String::as_str)
                    .collect::<Vec<_>>(),
                config
                    .notices
                    .skipped_loop_tasks
                    .keys()
                    .map(String::as_str)
                    .collect::<Vec<_>>(),
            )
        })
        .collect::<Vec<_>>();
    assert_eq!(
        loaded,
        vec![
            (
                vec!["absolute", "home"],
                vec!["dot", "empty", "missing", "relative"],
                vec!["dot", "empty", "missing", "relative"],
            );
            2
        ],
    );
    for config in &configs {
        assert!(
            config.notices.unreadable_files.is_empty(),
            "{:?}",
            config.notices
        );
        for (name, problem) in [
            ("missing", "no `root`"),
            ("empty", "no `root`"),
            ("relative", "relative `root` `nowhere/x`"),
            ("dot", "relative `root` `.`"),
        ] {
            let warning = &config.notices.skipped_loop_tasks[name];
            for text in [
                &format!("loop task `{name}`"),
                &dir.path().join(LOOP_FILE).display().to_string(),
                problem,
                "does not run",
                "absolute path",
                &format!("rimz loop remove {name}"),
            ] {
                assert!(warning.contains(text), "{warning}");
            }
        }
        let serialized = toml::to_string(&config.r#loop).unwrap();
        assert!(!serialized.contains("skipped_tasks"), "{serialized}");
        assert!(!serialized.contains("nowhere/x"), "{serialized}");
    }
    let errors =
        broken_machine_files_in(&MachineConfigFiles::from_paths(&path, no_fragments(&path)));
    assert!(errors.is_empty(), "{errors:?}");
}

#[test]
fn account_budgets_validate_strictly_without_erasing_lenient_preflight_detail() {
    for kind in ["antigravity", "amp", "unknown"] {
        let text = format!("[accounts.budget]\n{kind} = \"50/day\"\n");
        let err = expect_err("config.toml", &text);
        assert_config_err(err, ExpectedErr::AccountBudget);

        let dir = tempdir().expect("tempdir");
        let path = write(&dir, &text);
        let lenient = load_lenient_no_fragments(&path);
        assert_eq!(
            lenient.accounts.budget(kind).map(AccountCap::as_usd),
            Some(50.0)
        );
    }

    let valid = expect_err(
        "config.toml",
        "[accounts.budget]\nclaude = \"50/day\"\nnot-a-kind = \"20/day\"\n",
    );
    assert!(valid.to_string().contains("accounts.budget.not-a-kind"));
}

#[test]
fn load_from_surfaces_typed_config_errors() {
    for (file, text, expected) in [
        (
            "config.toml",
            "[remote_control]\nclaude = \"yes\"\n",
            ExpectedErr::Parse,
        ),
        (
            "config.toml",
            "[agents.worktree]\nbase = \"\"\n",
            ExpectedErr::Parse,
        ),
        (
            "config.toml",
            "[notifications]\n\
             [[notifications.handler]]\n\
             name = \"bad\"\n\
             command = \"notify {{nope}}\"\n",
            ExpectedErr::Notifications,
        ),
    ] {
        assert_config_err(expect_err(file, text), expected);
    }
}

#[test]
fn strict_load_recovers_broken_theme_with_matching_lenient_notices() {
    for text in [
        "[tokens",
        "[theme]\ngood = 300\n",
        "[theme]\nselection = \"#bad\"\n",
        "[theme.glyphs.unicode.tokens]\ntotal = \"abc\"\n",
        "[theme.animations.idle]\nframes = [\"...\"]\n",
        "[theme.display]\nmax_cols = 0\n",
        "[theme.display]\nscrollbar = \"bogus\"\n",
    ] {
        let dir = tempdir().expect("tempdir");
        let path = write(&dir, "[sidebar]\nfocus_key = \"Alt+q\"\n");
        write_named(&dir, "theme.toml", text);

        let config = load_no_fragments(&path)
            .unwrap_or_else(|err| panic!("broken theme must recover: {text:?}: {err:?}"));
        assert_eq!(config.theme, ThemeConfig::default());
        assert_eq!(config.sidebar.focus_key, "Alt+q");
        assert_eq!(config.notices.unreadable_files.len(), 1);
        let notice = &config.notices.unreadable_files[&dir.path().join("theme.toml")];
        assert!(notice.contains("the file has a TOML error"), "{notice}");
        assert_eq!(
            config.notices.unreadable_files,
            load_lenient_no_fragments(&path).notices.unreadable_files
        );
    }
}

#[test]
fn zellij_room_options_parse_and_defaults_are_agent_friendly() {
    let dir = tempdir().expect("tempdir");
    let defaults = load_no_fragments(&write(&dir, "")).expect("load");
    assert_eq!(defaults.zellij.mouse_mode, None);
    assert_eq!(defaults.zellij.pane_frames, None);
    assert_eq!(defaults.zellij.copy_clipboard, None);
    assert!(defaults.zellij.mouse_click_through);
    assert!(!defaults.zellij.focus_follows_mouse);
    assert!(!defaults.zellij.session_serialization);

    let config = load_no_fragments(&write(
        &dir,
        "[zellij]\n\
             pane_frames = true\n\
             mouse_mode = false\n\
             advanced_mouse_actions = true\n\
             mouse_hover_effects = true\n\
             focus_follows_mouse = false\n\
             copy_clipboard = \"primary\"\n\
             copy_on_select = false\n\
             support_kitty_keyboard_protocol = false\n\
             osc8_hyperlinks = false\n\
             scroll_buffer_size = 200000\n\
             show_startup_tips = true\n\
             show_release_notes = true\n\
             on_force_close = \"quit\"\n",
    ))
    .expect("load");
    assert_eq!(config.zellij.pane_frames, Some(true));
    assert_eq!(config.zellij.mouse_mode, Some(false));
    assert_eq!(config.zellij.advanced_mouse_actions, Some(true));
    assert_eq!(config.zellij.mouse_hover_effects, Some(true));
    assert!(!config.zellij.focus_follows_mouse);
    assert_eq!(config.zellij.copy_clipboard, Some(ZellijClipboard::Primary));
    assert_eq!(config.zellij.copy_on_select, Some(false));
    assert_eq!(config.zellij.support_kitty_keyboard_protocol, Some(false));
    assert_eq!(config.zellij.osc8_hyperlinks, Some(false));
    assert_eq!(config.zellij.scroll_buffer_size, Some(200_000));
    assert_eq!(config.zellij.show_startup_tips, Some(true));
    assert_eq!(config.zellij.show_release_notes, Some(true));
    assert_eq!(config.zellij.on_force_close, Some(ZellijForceClose::Quit));
    assert!(config.zellij.mouse_click_through);
}

#[test]
fn tmux_room_options_parse_and_defaults_are_agent_friendly() {
    let dir = tempdir().expect("tempdir");
    let defaults = load_no_fragments(&write(&dir, "")).expect("load");
    assert!(defaults.tmux.mouse);
    assert!(defaults.tmux.focus_events);
    assert_eq!(defaults.tmux.history_limit, 100_000);
    assert!(defaults.tmux.allow_passthrough);
    assert_eq!(defaults.tmux.set_clipboard, TmuxSetClipboard::On);
    assert!(defaults.tmux.extended_keys);
    assert_eq!(
        defaults.tmux.extended_keys_format,
        TmuxExtendedKeysFormat::CsiU,
    );
    assert_eq!(defaults.tmux.escape_time_ms, 10);
    assert!(defaults.tmux.renumber_windows);
    assert!(defaults.tmux.aggressive_resize);
    assert_eq!(defaults.tmux.pane_border_status, TmuxPaneBorderStatus::Top);
    assert_eq!(defaults.tmux.pane_border_lines, None);

    let config = load_no_fragments(&write(
        &dir,
        "[tmux]\n\
             set_clipboard = \"external\"\n\
             extended_keys_format = \"xterm\"\n\
             pane_border_status = \"top\"\n\
             pane_border_lines = \"heavy\"\n",
    ))
    .expect("load");
    assert_eq!(config.tmux.set_clipboard, TmuxSetClipboard::External);
    assert_eq!(
        config.tmux.extended_keys_format,
        TmuxExtendedKeysFormat::Xterm,
    );
    assert_eq!(config.tmux.pane_border_status, TmuxPaneBorderStatus::Top);
    assert_eq!(
        config.tmux.pane_border_lines,
        Some(TmuxPaneBorderLines::Heavy)
    );
}

#[test]
fn multiplexer_config_carries_machine_theme() {
    let config = MachineConfig {
        theme: toml::from_str(
            "mode = '256'\nmuted = '#112233'\n[providers.claude]\ncolor = '#445566'",
        )
        .unwrap(),
        ..Default::default()
    };
    assert_eq!(MultiplexerConfig::from(&config).theme, config.theme);
}

#[test]
fn tmux_border_modes_parse_and_reject_unknown_values() {
    assert_eq!(
        ["top", "bottom", "off", "inherit", "unknown"].map(|mode| {
            toml::from_str::<TmuxConfig>(&format!("pane_border_status = '{mode}'")).is_ok()
        }),
        [true, true, true, true, false],
    );
}

#[test]
fn mux_default_parse_and_defaults_to_unset() {
    let dir = tempdir().expect("tempdir");
    let defaults = load_no_fragments(&write(&dir, "")).expect("load");
    assert_eq!(defaults.mux.default, None);
    let mux = toml::Value::try_from(defaults.mux).unwrap();
    assert_eq!(mux.get("status_bar").and_then(toml::Value::as_str), None);

    let config = load_no_fragments(&write(
        &dir,
        "[mux]\n\
             default = \"tmux\"\n",
    ))
    .expect("load");
    assert_eq!(config.mux.default, Some(MuxName::Tmux));
}

#[test]
fn mux_status_bar_round_trips() {
    let results = ["on", "compact", "off"].map(|mode| {
        let config: MachineConfig =
            toml::from_str(&format!("[mux]\nstatus_bar = {mode:?}\n")).expect("status mode parses");
        let mux = toml::Value::try_from(config.mux).unwrap();
        mux.get("status_bar")
            .and_then(toml::Value::as_str)
            .map(str::to_owned)
    });
    assert_eq!(
        results,
        ["on", "compact", "off"].map(|mode| Some(mode.into()))
    );
    assert!(toml::from_str::<MachineConfig>("[mux]\nstatus_bar = 'typo'\n").is_err());
}

#[test]
fn room_style_resolves_the_status_bar_default_but_not_explicit_values() {
    for style in ["native", "rimz"] {
        for bar in [None, Some("on"), Some("off"), Some("compact")] {
            let mut text = format!("[room]\nstyle = '{style}'\n");
            if let Some(bar) = bar {
                text.push_str(&format!("[mux]\nstatus_bar = '{bar}'\n"));
            }
            let parsed = parse_core_text_collecting(Path::new("config.toml"), &text).unwrap();
            assert!(parsed.unknown_keys.is_empty(), "{:?}", parsed.unknown_keys);
            let config = MachineConfig::assemble(
                parsed.value,
                ThemeConfig::default(),
                LoopConfig::default(),
            );
            let expected = bar.unwrap_or(if style == "rimz" { "off" } else { "on" });
            assert_eq!(
                serde_json::to_value(MultiplexerConfig::from(&config).status_bar).unwrap(),
                expected,
                "{text}"
            );
        }
    }
    assert_eq!(
        serde_json::to_value(MachineConfig::default()).unwrap()["room"]["style"],
        "native"
    );
}

#[test]
fn invalid_room_style_and_old_full_status_use_the_file_fallback() {
    for (text, expected) in [
        (
            "[mux]\nstatus_bar = 'full'\n",
            &["on", "compact", "off"][..],
        ),
        ("[room]\nstyle = 'unknown'\n", &["native", "rimz"][..]),
    ] {
        let dir = tempdir().unwrap();
        let path = write(&dir, &format!("timezone='UTC'\n{text}"));
        assert!(load_no_fragments(&path).is_err(), "{text}");
        let mut notices = ConfigNotices::default();
        let core = recover_parsed(&path, parse_core_text_collecting, &mut notices);
        assert_eq!(core.value.mux, MuxConfig::default());
        assert_eq!(core.value.timezone, None);
        let notice = &notices.unreadable_files[&path];
        for value in expected {
            assert!(notice.contains(value), "{notice}");
        }
    }
}

#[test]
fn display_numeric_bounds_parse_and_clamp_at_use() {
    let dir = tempdir().expect("tempdir");
    let absent = load_no_fragments(&write_named(
        &dir,
        "theme.toml",
        "[theme.display]\nmax_cols = 100\nrefresh_ms = 80\n",
    ))
    .expect("load");
    assert_eq!(absent.theme.display.width_percent, None);

    let config = load_no_fragments(&write_named(
        &dir,
        "theme.toml",
        "[theme.display]\nwidth_percent = 25\nmax_cols = 100\nrefresh_ms = 80\n",
    ))
    .expect("load");
    assert_eq!(config.theme.display.width_percent, Some(25));
    assert_eq!(
        config.theme.display.max_cols,
        NonZeroU16::new(100).expect("nonzero")
    );
    assert_eq!(config.theme.display.refresh_ms, 80);
    assert_eq!(config.theme.display.resolved_refresh_ms(), 80);
    assert_eq!(MachineConfig::default().theme.display.width_percent, None);
    assert_eq!(MachineConfig::default().theme.display.max_cols.get(), 72);
    assert_eq!(
        MachineConfig::default().theme.display.refresh_ms,
        display::DEFAULT_REFRESH_MS
    );

    let too_low = load_no_fragments(&write_named(
        &dir,
        "theme.toml",
        "[theme.display]\nrefresh_ms = 1\n",
    ))
    .expect("load");
    assert_eq!(
        too_low.theme.display.resolved_refresh_ms(),
        display::MIN_REFRESH_MS
    );

    let too_high = load_no_fragments(&write_named(
        &dir,
        "theme.toml",
        "[theme.display]\nrefresh_ms = 5000\n",
    ))
    .expect("load");
    assert_eq!(
        too_high.theme.display.resolved_refresh_ms(),
        display::MAX_REFRESH_MS
    );
}

#[test]
fn display_popup_settings_parse_as_written_and_defaults_serialize_no_key() {
    let dir = tempdir().expect("tempdir");
    assert_eq!(
        MachineConfig::default().theme.display.popup,
        PopupConfig {
            width_percent: 60,
            height_percent: 50,
            max_cols: 160,
            max_rows: 40,
        }
    );
    let config = load_no_fragments(&write_named(
        &dir,
        "theme.toml",
        "[theme.display.popup]\nwidth_percent = 250\nheight_percent = 0\nmax_cols = 1\nmax_rows = 90\n",
    ))
    .expect("load");
    assert_eq!(
        config.theme.display.popup,
        PopupConfig {
            width_percent: 250,
            height_percent: 0,
            max_cols: 1,
            max_rows: 90,
        },
        "out-of-range values are kept as written"
    );
    let set = toml::to_string(&config.theme).expect("serialize theme");
    assert!(set.contains("[display.popup]"), "{set}");

    let other = load_no_fragments(&write_named(
        &dir,
        "theme.toml",
        "[theme.display]\nmax_cols = 100\n",
    ))
    .expect("load");
    let encoded = toml::to_string(&other.theme).expect("serialize theme");
    assert!(encoded.contains("max_cols = 100"), "{encoded}");
    assert!(!encoded.contains("popup"), "{encoded}");
}

#[test]
fn display_enums_lists_and_nested_bands_parse() {
    let dir = tempdir().expect("tempdir");
    let defaults = MachineConfig::default().theme.display;
    assert_eq!(defaults.pixel, PixelMode::Auto);
    assert_eq!(defaults.scrollbar, ScrollbarMode::Auto);
    assert_eq!(defaults.max_provider_blocks, 3);
    assert_eq!(defaults.provider_tabs, ProviderTabsMode::Auto);
    assert!(defaults.provider_list.is_empty());
    assert!(defaults.context_meter.log_scale);
    assert_eq!(defaults.context_meter.scale, ContextMeterScale::Compaction);
    assert_eq!(
        (
            defaults.context_meter.green.percent,
            defaults.context_meter.green.tokens
        ),
        (50, 128_000)
    );
    assert_eq!(
        (
            defaults.context_meter.yellow.percent,
            defaults.context_meter.yellow.tokens
        ),
        (70, 192_000)
    );
    assert_eq!(
        (
            defaults.context_meter.amber.percent,
            defaults.context_meter.amber.tokens
        ),
        (80, 256_000)
    );
    assert_eq!(
        (
            defaults.context_meter.red.percent,
            defaults.context_meter.red.tokens
        ),
        (90, 384_000)
    );
    assert_eq!(
        (
            defaults.budget_bar.yellow,
            defaults.budget_bar.amber,
            defaults.budget_bar.red
        ),
        (50, 25, 10)
    );
    assert_eq!(
        (
            defaults.budget_bar.burn_rate.green,
            defaults.budget_bar.burn_rate.deep_green,
            defaults.budget_bar.burn_rate.yellow,
            defaults.budget_bar.burn_rate.amber,
            defaults.budget_bar.burn_rate.red
        ),
        (67, 33, 100, 150, 200)
    );
    assert_eq!(
        (
            defaults.highlight_steps.band,
            defaults.highlight_steps.wash,
            defaults.highlight_steps.indexed
        ),
        (5, 1, 4)
    );

    let config = load_no_fragments(&write_named(
        &dir,
        "theme.toml",
        "[theme.display]\n\
             scrollbar = \"never\"\n\
             pixel = \"off\"\n\
             provider_tabs = \"always\"\n\
             provider_list = [\"codex\", \"all\"]\n\
             [theme.display.context_meter]\n\
             scale = \"window\"\n\
             log_scale = false\n\
             red = { percent = 50, tokens = 100000 }\n\
             [theme.display.budget_bar]\n\
             red = 20\n\
             [theme.display.budget_bar.burn_rate]\n\
             green = 60\n\
             deep_green = 25\n\
             red = 300\n\
             [theme.display.highlight_steps]\n\
             band = 10\n",
    ))
    .expect("load");
    let display = &config.theme.display;
    assert_eq!(display.pixel, PixelMode::Off);
    assert_eq!(display.scrollbar, ScrollbarMode::Never);
    assert_eq!(display.provider_tabs, ProviderTabsMode::Always);
    assert_eq!(display.provider_list, vec!["codex", "all"]);
    assert_eq!(display.max_provider_blocks, 3);
    assert!(!display.context_meter.log_scale);
    assert_eq!(display.context_meter.scale, ContextMeterScale::Window);
    assert_eq!(
        display.context_meter.red,
        ContextBand {
            percent: 50,
            tokens: 100_000
        }
    );
    assert_eq!(display.context_meter.green, defaults.context_meter.green);
    assert_eq!(display.context_meter.yellow, defaults.context_meter.yellow);
    assert_eq!(display.context_meter.amber, defaults.context_meter.amber);
    assert_eq!(
        (
            display.budget_bar.yellow,
            display.budget_bar.amber,
            display.budget_bar.red
        ),
        (defaults.budget_bar.yellow, defaults.budget_bar.amber, 20)
    );
    assert_eq!(
        (
            display.budget_bar.burn_rate.green,
            display.budget_bar.burn_rate.deep_green,
            display.budget_bar.burn_rate.yellow,
            display.budget_bar.burn_rate.amber,
            display.budget_bar.burn_rate.red
        ),
        (
            60,
            25,
            defaults.budget_bar.burn_rate.yellow,
            defaults.budget_bar.burn_rate.amber,
            300
        )
    );
    assert_eq!(
        (
            display.highlight_steps.band,
            display.highlight_steps.wash,
            display.highlight_steps.indexed
        ),
        (
            10,
            defaults.highlight_steps.wash,
            defaults.highlight_steps.indexed
        )
    );

    let round_tripped: DisplayConfig =
        toml::from_str(&toml::to_string(display).expect("serialize display"))
            .expect("parse display");
    assert_eq!(round_tripped, *display);
}

#[test]
fn sidebar_fields_parse_defaults_and_reject_zero() {
    let dir = tempdir().expect("tempdir");
    let defaults = MachineConfig::default();
    assert_eq!(
        defaults.sidebar.spend_window,
        crate::agents::SpendWindowMode::Session
    );
    assert_eq!(defaults.timezone, None);
    assert_eq!(
        defaults.sidebar.afk_after_secs.get(),
        SidebarConfig::default().afk_after_secs.get()
    );
    assert_eq!(defaults.sidebar.afk_after_ms(), 15 * 60 * 1_000);
    assert_eq!(
        SidebarConfig::key_label(&defaults.sidebar.focus_key),
        Some("Alt+p")
    );
    assert_eq!(
        SidebarConfig::key_label(&defaults.sidebar.zoom_key),
        Some("Alt+g")
    );

    let config = load_no_fragments(&write(
        &dir,
        "timezone = \"America/New_York\"\n\
         [sidebar]\n\
         spend_window = \"session\"\n\
         afk_after_secs = 60\n\
         focus_key = \"Alt+x\"\n\
         zoom_key = \"off\"\n",
    ))
    .expect("load");
    assert_eq!(
        config.sidebar.spend_window,
        crate::agents::SpendWindowMode::Session
    );
    assert_eq!(config.timezone.as_deref(), Some("America/New_York"));
    assert_eq!(
        config.headline_spec().timezone.as_deref(),
        Some("America/New_York")
    );
    assert_eq!(config.sidebar.afk_after_secs.get(), 60);
    assert_eq!(config.sidebar.afk_after_ms(), 60_000);
    assert_eq!(config.sidebar.focus_key, "Alt+x");
    assert_eq!(SidebarConfig::key_label(&config.sidebar.zoom_key), None);

    assert!(
        load_no_fragments(&write(&dir, "[sidebar]\nafk_after_secs = 0\n")).is_err(),
        "zero cannot disable the AFK badge"
    );
}

#[test]
fn attention_core_load_matches_full_lenient_recovery_without_definitions() {
    let tuned = AttentionConfig {
        active_grace_secs: 61_u32.try_into().unwrap(),
        stalled_after_secs: 2701_u32.try_into().unwrap(),
        stage_stalled_after_secs: 1801_u32.try_into().unwrap(),
        no_request_after_secs: 91_u32.try_into().unwrap(),
        tool_repeat_warn_after: 4_u32.try_into().unwrap(),
        tool_repeat_attention_after: 31_u32.try_into().unwrap(),
        inactive_after_secs: 3601_u32.try_into().unwrap(),
        archive_after_secs: 7201_u32.try_into().unwrap(),
    };
    let text = "[agents.attention]\nactive_grace_secs = 61\nstalled_after_secs = 2701\nstage_stalled_after_secs = 1801\nno_request_after_secs = 91\ntool_repeat_warn_after = 4\ntool_repeat_attention_after = 31\ninactive_after_secs = 3601\narchive_after_secs = 7201\n";
    let cases = [
        (None, false, AttentionConfig::default()),
        (Some(text.to_owned()), false, tuned),
        (
            Some(format!("[agents]\nstartup-relaunches = 'invalid'\n{text}")),
            false,
            AttentionConfig::default(),
        ),
        (Some(text.to_owned()), true, tuned),
    ];
    let actual = cases
        .iter()
        .map(|(text, broken_definition, _)| {
            let dir = tempdir().unwrap();
            let path = dir.path().join("config.toml");
            if let Some(text) = text {
                std::fs::write(&path, text).unwrap();
            }
            if *broken_definition {
                std::fs::create_dir_all(dir.path().join("agents")).unwrap();
                std::fs::write(
                    dir.path().join("agents/broken.md"),
                    "---\nharness: [\n---\n",
                )
                .unwrap();
            }
            (
                AttentionConfig::load_lenient_from(&path),
                MachineConfig::load_lenient_from(&path, dir.path(), &BTreeMap::new())
                    .agents
                    .attention,
            )
        })
        .collect::<Vec<_>>();
    let expected = cases
        .iter()
        .map(|(_, _, attention)| (*attention, *attention))
        .collect::<Vec<_>>();
    assert_eq!(actual, expected);
}

#[test]
fn attention_config_defaults_parses_and_rejects_zero() {
    let dir = tempdir().expect("tempdir");
    let config = load_no_fragments(&write(&dir, "")).expect("load");
    assert_eq!(config.agents.attention.active_grace_secs.get(), 180);
    assert_eq!(config.agents.attention.stalled_after_secs.get(), 900);
    assert_eq!(config.agents.attention.stage_stalled_after_secs.get(), 1200);
    assert!(config.harness.stall_nudge);
    assert_eq!(config.agents.attention.no_request_after_secs.get(), 60);
    assert_eq!(config.agents.attention.tool_repeat_warn_after.get(), 3);
    assert_eq!(
        config.agents.attention.tool_repeat_attention_after.get(),
        20,
    );
    assert_eq!(config.agents.attention.archive_after_secs.get(), 86400);
    assert_eq!(config.agents.attention.inactive_after_secs.get(), 3600);

    let tuned = load_no_fragments(&write_named(
        &dir,
        "config.toml",
        "[agents.attention]\nactive_grace_secs = 60\nstalled_after_secs = 2700\nstage_stalled_after_secs = 1800\nno_request_after_secs = 90\ntool_repeat_warn_after = 4\ntool_repeat_attention_after = 30\narchive_after_secs = 7200\n",
    ))
    .expect("load");
    assert_eq!(tuned.agents.attention.active_grace_secs.get(), 60);
    assert_eq!(tuned.agents.attention.stalled_after_secs.get(), 2700);
    assert_eq!(tuned.agents.attention.stage_stalled_after_secs.get(), 1800);
    assert_eq!(tuned.agents.attention.no_request_after_secs.get(), 90);
    assert_eq!(tuned.agents.attention.tool_repeat_warn_after.get(), 4);
    assert_eq!(tuned.agents.attention.tool_repeat_attention_after.get(), 30);
    assert_eq!(tuned.agents.attention.archive_after_secs.get(), 7200);

    let partial =
        load_no_fragments(&write_named(&dir, "config.toml", "[agents.attention]\n")).expect("load");
    assert_eq!(partial.agents.attention, AttentionConfig::default());

    assert!(
        load_no_fragments(&write_named(
            &dir,
            "config.toml",
            "[agents.attention]\nactive_grace_secs = 0\n",
        ))
        .is_err()
    );
    assert!(
        load_no_fragments(&write_named(
            &dir,
            "config.toml",
            "[agents.attention]\nstalled_after_secs = 0\n",
        ))
        .is_err()
    );
    assert!(
        load_no_fragments(&write_named(
            &dir,
            "config.toml",
            "[agents.attention]\nstage_stalled_after_secs = 0\n",
        ))
        .is_err()
    );
    assert!(
        load_no_fragments(&write_named(
            &dir,
            "config.toml",
            "[agents.attention]\ntool_repeat_warn_after = 0\n",
        ))
        .is_err()
    );
    assert!(
        load_no_fragments(&write_named(
            &dir,
            "config.toml",
            "[agents.attention]\ntool_repeat_attention_after = 0\n",
        ))
        .is_err()
    );
    assert!(
        load_no_fragments(&write_named(
            &dir,
            "config.toml",
            "[agents.attention]\narchive_after_secs = 0\n",
        ))
        .is_err()
    );
}

#[test]
fn theme_sub_tables_wire_through_theme_file() {
    let dir = tempdir().expect("tempdir");
    assert!(MachineConfig::default().theme.is_unset());
    assert!(MachineConfig::default().theme.animations.is_unset());
    assert!(MachineConfig::default().theme.glyphs.is_unset());

    let config = load_no_fragments(&write_named(
        &dir,
        "theme.toml",
        "[theme]\n\
             mode = 256\n\
             scheme = \"TokyoNight Night\"\n\
             good = 34\n\
             selection = \"#8ab3e0\"\n\
             [theme.animations.thinking]\n\
             frames = \"⠁⠂\"\n\
             color = \"clay\"\n\
             speed = \"slow\"\n\
             [theme.animations.idle]\n\
             effect = \"breathe\"\n\
             [theme.glyphs]\n\
             set = \"nerd_font\"\n\
             [theme.glyphs.nerd_font.tokens]\n\
             total = \"◇\"\n\
             [theme.providers.claude]\n\
             color = \"#D97757\"\n\
             ascii_art = \" ▐▛███▜▌\"\n",
    ))
    .expect("load");

    assert_eq!(config.theme.mode, ThemeMode::Indexed);
    assert_eq!(config.theme.scheme.as_deref(), Some("TokyoNight Night"));
    assert_eq!(config.theme.good, Some(ThemeColor::Indexed(34)));
    assert_eq!(
        config.theme.selection,
        Some(ThemeColor::Rgb(0x8a, 0xb3, 0xe0))
    );
    assert_eq!(config.theme.alarm, None, "unset slots stay builtin");

    let thinking = config.theme.animations.thinking.expect("thinking override");
    assert_eq!(
        thinking.frames.expect("frames").as_slice(),
        ["⠁".to_owned(), "⠂".to_owned()]
    );
    assert_eq!(thinking.color, Some(AnimationColor::Clay));
    assert_eq!(thinking.speed, Some(AnimationSpeed::Slow));
    assert_eq!(
        config.theme.animations.idle.expect("idle override").effect,
        Some(AnimationEffect::Breathe)
    );

    assert_eq!(config.theme.glyphs.set.as_deref(), Some("nerd_font"));
    assert_eq!(
        config
            .theme
            .glyphs
            .glyph("nerd_font", crate::config::GlyphRole::TokensTotal),
        Some("◇")
    );

    let claude = config
        .theme
        .providers
        .get("claude")
        .expect("claude provider style");
    assert_eq!(claude.color, Some(ThemeColor::Rgb(0xd9, 0x77, 0x57)));
    assert_eq!(claude.ascii_art.as_deref(), Some(" ▐▛███▜▌"));
    assert_eq!(claude.product_name, None);
}

#[test]
fn sidebar_pets_defaults_parse_and_round_trip() {
    let dir = tempdir().expect("tempdir");
    let config = load_no_fragments(&write_named(
        &dir,
        "theme.toml",
        "[theme.pets]\nenabled = true\npet = \"dewey\"\nglyphs = \"pixel\"\ncell_aspect = 2.5\nvoice = false\n",
    ))
    .expect("load");
    assert!(config.theme.pets.enabled);
    assert_eq!(config.theme.pets.pet, "dewey");
    assert_eq!(config.theme.pets.glyphs, PetsGlyphMode::Pixel);
    assert_eq!(config.theme.pets.cell_aspect, CellAspect::from_ratio(2.5));
    assert!(!config.theme.pets.voice);

    let defaults_dir = tempdir().expect("tempdir");
    let defaults = load_no_fragments(&write(&defaults_dir, "")).expect("load");
    assert_eq!(defaults.theme.pets, PetsConfig::default());
    assert!(defaults.theme.pets.is_default());

    let encoded = toml::to_string(&config.theme.pets).expect("serialize pets");
    let round_tripped: PetsConfig = toml::from_str(&encoded).expect("parse pets");
    assert_eq!(round_tripped, config.theme.pets);
}

#[test]
fn notifications_parse_per_machine_preferences() {
    let dir = tempdir().expect("tempdir");
    let config = load_no_fragments(&write(
        &dir,
        "[notifications]\n\
             enabled = false\n\
             triggers = [\"waiting\", \"failed\"]\n\
             desktop = \"osc\"\n\
             sound = \"off\"\n\
             suppress_focused = false\n\
             debounce_ms = 2500\n\
             coalesce_ms = 0\n\
             remind_secs = 15\n\
             title = \"RimZ: {{agent}} {{kind}}\"\n\
             body = \"{{task}}\"\n\
             command = \"ntfy publish rimz\"\n",
    ))
    .expect("load");
    assert!(!config.notifications.enabled);
    assert_eq!(
        config.notifications.triggers,
        vec![NotificationTrigger::Waiting, NotificationTrigger::Failed]
    );
    assert_eq!(config.notifications.desktop, DesktopNotificationMode::Osc);
    assert_eq!(config.notifications.sound, NotificationSoundMode::Off);
    assert!(!config.notifications.suppress_focused);
    assert_eq!(config.notifications.debounce_ms, 2_500);
    assert_eq!(config.notifications.coalesce_ms, 0);
    assert_eq!(config.notifications.remind_secs, 15);
    assert_eq!(
        config.notifications.title.as_deref(),
        Some("RimZ: {{agent}} {{kind}}")
    );
    assert_eq!(config.notifications.body.as_deref(), Some("{{task}}"));
    assert_eq!(config.notifications.command(), Some("ntfy publish rimz"));
}

#[test]
fn web_enabled_defaults_on_and_parses_off() {
    assert!(WebPrefs::default().enabled);
    assert_eq!(WebPrefs::default().port, 8200);
    assert_eq!(WebPrefs::default().share_port, 8201);
    assert_eq!(WebPrefs::default().interface, "127.0.0.1");
    assert!(WebPrefs::default().auth_header.is_none());
    assert!(WebPrefs::default().auth_users.is_empty());
    assert!(WebPrefs::default().trusted_proxies.is_empty());

    let dir = tempdir().expect("tempdir");
    let config = load_no_fragments(&write(&dir, "[web]\nenabled = false\n")).expect("load");
    assert!(!config.web.enabled);
}

#[test]
fn scalar_sections_parse_non_default_values() {
    let cases: [(&str, ConfigAssertion); 3] = [
        (
            "[sentry]\n\
             dsn = \"https://key@o1.ingest.sentry.io/2\"\n\
             environment = \"dev\"\n",
            assert_sentry_config,
        ),
        (
            "[web]\n\
             enabled = false\n\
             port = 9123\n\
             share_port = 9124\n\
             interface = \"0.0.0.0\"\n\
             base_url = \"https://devbox.example/rimz\"\n\
             share_base_url = \"https://watch.example/rimz\"\n\
             auth_header = \"X-Forwarded-User\"\n\
             auth_users = [\"alice\", \"bob\"]\n\
             trusted_proxies = [\"10.0.0.0/8\", \"fd00::/8\"]\n\
             font = \"FiraCode Nerd Font Mono\"\n\
             font_source = \"/tmp/font.woff2\"\n\
             style_client = false\n",
            assert_web_config,
        ),
        (
            "[remote_control]\n\
             claude = true\n\
             codex = true\n",
            assert_remote_control_config,
        ),
    ];

    for (text, assert_config) in cases {
        let dir = tempdir().expect("tempdir");
        let config = load_no_fragments(&write(&dir, text)).expect("load");
        assert_config(&config);
    }
}

#[test]
fn web_auth_users_round_trip() {
    let prefs: WebPrefs = toml::from_str("auth_users = [\"alice\", \"bob\"]\n").expect("parse");
    let encoded = toml::to_string(&prefs).expect("serialize");
    let round_tripped: WebPrefs = toml::from_str(&encoded).expect("parse serialized prefs");

    assert_eq!(round_tripped, prefs);
    assert_eq!(round_tripped.auth_users, ["alice", "bob"]);
}

fn write_definition(root: &Path, path: &str, fields: &str, body: &str) -> PathBuf {
    let frontmatter: serde_json::Value = serde_saphyr::from_str(fields).unwrap();
    if let Some(kind) = frontmatter["harness"]
        .as_str()
        .filter(|kind| crate::agents::find_definition(kind).is_some())
    {
        let base = format!("agents/{kind}.md");
        if !root.join(&base).exists() {
            write_definition(
                root,
                &base,
                &format!("description: {kind} base"),
                &format!("{kind} base."),
            );
        }
    }
    let path = root.join(path);
    std::fs::create_dir_all(path.parent().unwrap()).unwrap();
    std::fs::write(&path, format!("---\n{fields}\n---\n{body}")).unwrap();
    path
}

#[test]
fn definitions_load_namespaces_chains_and_sources_and_ignore_legacy_toml() {
    let dir = tempdir().unwrap();
    let path = write(
        &dir,
        "[agents]\nplacement = 'tab'\n[agents.commands]\nvim = 'nvim'\n",
    );
    std::fs::write(dir.path().join("agents.toml"), "not = = toml").unwrap();
    std::fs::create_dir_all(dir.path().join("profiles/old")).unwrap();
    std::fs::write(dir.path().join("profiles/old/agent.toml"), "not = = toml").unwrap();
    let base = write_definition(dir.path(), "agents/codex.md", "description: Base", "Base.");
    write_definition(dir.path(), "traits/craft.md", "", "Care.");
    write_definition(
        dir.path(),
        "agents/parent.md",
        "description: Parent\nharness: codex\ntools: []\neffort: high\ntraits: [craft]",
        "Parent. ${traits}",
    );
    let child = write_definition(
        dir.path(),
        "agents/child.md",
        "description: Child\nextends: parent",
        "Child.",
    );
    let subagent = write_definition(
        dir.path(),
        "subagents/reviewer.md",
        "description: Reviewer\nharness: codex\ntools: []",
        "",
    );
    let (config, sources) =
        MachineConfig::load_from_with_agent_spec_sources(&path, dir.path(), &BTreeMap::new())
            .unwrap();
    assert_eq!(config.agents.placement, LaunchPlacement::Tab);
    assert_eq!(
        config.agents.profiles.0["child"].effort.as_deref(),
        Some("high")
    );
    assert_eq!(
        config.agents.profiles.0["child"]
            .append_system_prompt_files
            .len(),
        2
    );
    assert_eq!(
        sources.profile(effective::ProfileScope::Agents, "child"),
        Some(child.as_path())
    );
    assert_eq!(
        sources.profile(effective::ProfileScope::Agents, "codex"),
        Some(base.as_path())
    );
    assert_eq!(
        sources.profile(effective::ProfileScope::Subagents, "reviewer"),
        Some(subagent.as_path())
    );
    assert_eq!(sources.command("vim"), Some(path.as_path()));
    assert!(config.agents.teams.0.contains_key("peer"));
    assert!(!config.agents.profiles.0.contains_key("reviewer"));
    assert!(config.notices.definition_errors.is_empty());
}

#[test]
fn definition_failures_keep_good_siblings_and_match_doctor_and_launch_preconditions() {
    let dir = tempdir().unwrap();
    let path = write(&dir, "");
    write_definition(
        dir.path(),
        "agents/good.md",
        "description: Good\nharness: codex\ntools: []",
        "",
    );
    let bad = write_definition(
        dir.path(),
        "agents/bad.md",
        "description: Bad\nextends: missing",
        "",
    );
    let strict = MachineConfig::load_from(&path, dir.path()).unwrap();
    let config = MachineConfig::load_lenient_from(&path, dir.path(), &BTreeMap::new());
    assert_eq!(strict.notices, config.notices);
    let parsed = MachineConfig::parse_text(&path, "", dir.path()).unwrap();
    assert_eq!(strict.notices, parsed.notices);
    assert!(config.agents.profiles.0.contains_key("good"));
    assert!(!config.agents.profiles.0.contains_key("bad"));
    assert_eq!(config.notices.definition_errors.len(), 1);
    assert_eq!(config.notices.definition_errors[0].path, bad);
    let detail = format!(
        "{}: {}",
        bad.display(),
        config.notices.definition_errors[0].message
    );
    assert_eq!(config.definition_failure_for("bad"), Some(detail.clone()));
    assert_eq!(config.definition_failure_for("good"), None);
    assert_eq!(config.definition_failure_for("never-defined"), None);
    let broken = broken_machine_files_in(&MachineConfigFiles::from_paths(path, dir.path()));
    assert_eq!(broken.len(), 1);
    assert_eq!(broken[0].to_string(), detail);
}

fn definition_failures(home: &Path) -> impl Fn(&str) -> String {
    let path = home.join("config.toml");
    std::fs::write(&path, "[agents]\nisolation = 'scoped'\n").unwrap();
    let env = BTreeMap::from([("HOME".to_owned(), home.display().to_string())]);
    let config = MachineConfig::load_lenient_from(&path, home, &env);
    move |name| config.definition_failure_for(name).unwrap()
}

#[test]
fn a_dependent_definition_failure_names_every_root_and_its_fix() {
    let dir = tempdir().unwrap();
    let home = dir.path();
    let absent = "harness: codex\ntools: [Skill]\nskills: [absent]";
    std::fs::create_dir_all(home.join("skills")).unwrap();
    std::os::unix::fs::symlink("gone", home.join("skills/absent")).unwrap();
    let [first, second] = ["subagents/first.md", "subagents/second.md"]
        .map(|file| write_definition(home, file, &format!("description: Helper\n{absent}"), ""));
    let missing = format!(
        "lists skill 'absent', missing at {home}/.agents/skills/absent/SKILL.md and \
         {home}/skills/absent/SKILL.md; add it under {home}/skills or remove it \
         from the `skills:` that lists it",
        home = home.display()
    );
    let middle = write_definition(
        home,
        "agents/middle.md",
        "description: Middle\nharness: codex\ntools: []\nsubagents: [first]",
        "",
    );
    let other = write_definition(
        home,
        "agents/other.md",
        "description: Other\nharness: codex\ntools: []\nsubagents: [second]",
        "",
    );
    let top = write_definition(
        home,
        "agents/top.md",
        "description: Top\nextends: middle",
        "",
    );
    let team = write_definition(
        home,
        "teams/crew.md",
        "description: Crew\nleader: lead\nstages: [Plan, Review]\nroles:\n  - {profile: top, role: lead, owns: [Plan]}\n  - {profile: other, role: judge, owns: [Review]}",
        "Pipeline.",
    );
    let failure = definition_failures(home);
    assert_eq!(failure("first"), format!("{}: {missing}", first.display()));
    assert_eq!(
        failure("top"),
        format!(
            "{}: follows `middle`, which failed to load\n\
             caused by: {}: allows subagent 'first', which failed to load\n\
             caused by: {}: {missing}",
            top.display(),
            middle.display(),
            first.display()
        )
    );
    assert_eq!(
        failure("crew"),
        format!(
            "{team}: team 'crew' role 'lead' selects failed profile 'top'\n\n\
             {team}: team 'crew' role 'judge' selects failed profile 'other'\n\
             caused by: {}: follows `middle`, which failed to load\n\
             caused by: {}: allows subagent 'second', which failed to load\n\
             caused by: {}: allows subagent 'first', which failed to load\n\
             caused by: {}: {missing}\n\
             caused by: {}: {missing}",
            top.display(),
            other.display(),
            middle.display(),
            second.display(),
            first.display(),
            team = team.display()
        )
    );
}

#[test]
fn a_kind_base_failure_is_named_once_from_home_and_packs() {
    let dir = tempdir().unwrap();
    let home = dir.path();
    let worker = write_definition(
        home,
        "agents/worker.md",
        "description: Worker\nharness: codex",
        "",
    );
    let broken = write_definition(
        home,
        "subagents/broken.md",
        "description: Broken\nextends: none",
        "",
    );
    let base_fields = "description: Base\nsubagents: [broken]";
    let base = write_definition(home, "agents/codex.md", base_fields, "Base.");
    let expected = |base: &Path, fix: &str| {
        format!(
            "{}: runs on codex, whose harness base {base} failed to load; fix that file\n\
             caused by: {base}: allows subagent 'broken', which failed to load{fix}\n\
             caused by: {}: follows unknown profile 'none'",
            worker.display(),
            broken.display(),
            base = base.display()
        )
    };
    assert_eq!(definition_failures(home)("worker"), expected(&base, ""));

    std::fs::remove_file(base).unwrap();
    let install = |name: &str| {
        let source = tempdir().unwrap();
        let manifest = format!("[[pack]]\nname = '{name}'\ndescription = 'Crew'\npath = '.'\n");
        std::fs::write(source.path().join("rimz-packs.toml"), manifest).unwrap();
        write_definition(source.path(), "agents/codex.md", base_fields, "Base.");
        crate::packs::install(home, source.path()).unwrap();
        source
    };
    let one = install("one");
    write_definition(
        one.path(),
        "teams/crew.md",
        "description: Crew\nleader: lead\nstages: [Plan]\nroles:\n  - {profile: worker, role: lead, owns: [Plan]}",
        "Pipeline.",
    );
    let root = crate::packs::resolve(home).packs[0].root.clone();
    let failure = definition_failures(home);
    let detail = expected(
        &root.join("agents/codex.md"),
        "; run `rimz packs exclude one:codex --type agents`",
    );
    assert_eq!(failure("worker"), detail);
    assert_eq!(
        failure("crew"),
        format!(
            "{}: team 'crew' role 'lead' selects failed profile 'worker'\n\
             caused by: {detail}",
            root.join("teams/crew.md").display()
        )
    );

    let _two = install("two");
    let detail = definition_failures(home)("worker");
    assert_eq!(detail.lines().count(), 1, "{detail}");
    assert!(detail.contains("pack conflict for `codex`"), "{detail}");
}

#[test]
fn a_kind_base_refused_for_its_subagent_keeps_that_subagents_own_error() {
    let refusal = |pack: bool, parent_namespace: &str| {
        let dir = tempdir().unwrap();
        let home = dir.path();
        let source = tempdir().unwrap();
        let worker_fields = "description: Worker\nharness: codex";
        let worker = write_definition(home, "agents/worker.md", worker_fields, "");
        let root = if pack { source.path() } else { home };
        let base_fields = "description: Base\nsubagents: [helper]";
        write_definition(root, "agents/codex.md", base_fields, "Base.");
        let parent_fields = "description: Parent\nharness: codex\ntools: [Skill]\nskills: [absent]";
        let parent_rel = format!("{parent_namespace}/parent.md");
        write_definition(root, &parent_rel, parent_fields, "");
        let helper_fields = "description: Helper\nextends: parent";
        write_definition(root, "subagents/helper.md", helper_fields, "");
        std::fs::create_dir_all(home.join("skills")).unwrap();
        std::os::unix::fs::symlink("gone", home.join("skills/absent")).unwrap();
        let mut owner = home.to_owned();
        let fix = |name: &str, kind: &str| {
            if pack {
                format!("; run `rimz packs exclude one:{name} --type {kind}`")
            } else {
                String::new()
            }
        };
        if pack {
            let manifest = "[[pack]]\nname = 'one'\ndescription = 'Crew'\npath = '.'\n";
            std::fs::write(root.join("rimz-packs.toml"), manifest).unwrap();
            crate::packs::install(home, root).unwrap();
            owner = crate::packs::resolve(home).packs[0].root.clone();
            std::fs::remove_file(home.join("agents/codex.md"))
                .expect("remove seeded home codex base so pack base is not overridden");
        }
        let missing = definition_failures(home)("worker");
        let lines: Vec<_> = missing.lines().collect();
        assert_eq!(lines.len(), 4, "{missing}");
        let base = owner.join("agents/codex.md");
        let at = |file: &str| owner.join(file).display().to_string();
        assert_eq!(
            lines[..3],
            [
                format!(
                    "{}: runs on codex, whose harness base {} failed to load; fix that file",
                    worker.display(),
                    base.display()
                ),
                format!(
                    "caused by: {}: allows subagent 'helper', which failed to load{}",
                    base.display(),
                    fix("codex", "agents")
                ),
                format!(
                    "caused by: {}: follows `parent`, which failed to load{}",
                    at("subagents/helper.md"),
                    fix("helper", "subagents")
                ),
            ]
        );
        let root_cause = format!(
            "caused by: {}: lists skill 'absent', missing at ",
            at(&parent_rel)
        );
        assert!(lines[3].starts_with(&root_cause), "{missing}");
        let tail = format!(
            "the `skills:` that lists it{}",
            fix("parent", parent_namespace)
        );
        assert!(lines[3].ends_with(&tail), "{missing}");
    };
    refusal(false, "subagents");
    refusal(true, "subagents");
    refusal(false, "agents");
    refusal(true, "agents");
}

#[test]
fn a_tiered_definition_failure_names_the_root_that_blocks_its_first_model() {
    let dir = tempdir().unwrap();
    let home = dir.path();
    let write = |file: &str, fields: &str, body: &str| {
        write_definition(home, file, &format!("description: Test\n{fields}"), body)
    };
    let worker = write("agents/worker.md", "harness: codex\ntier: senior", "");
    let broken = write("subagents/broken.md", "extends: none", "");
    let base = write("agents/codex.md", "subagents: [broken]", "Base.");
    write("agents/claude.md", "tier: senior", "Base.");
    let roots = |failure: String| {
        let (first, causes) = failure.split_once('\n').expect(&failure);
        let start = format!("{}: no eligible model at tier senior", worker.display());
        assert!(first.starts_with(&start), "{failure}");
        causes.to_owned()
    };
    let broken_line = format!(
        "caused by: {}: follows unknown profile 'none'",
        broken.display()
    );
    assert_eq!(
        roots(definition_failures(home)("worker")),
        format!(
            "caused by: {}: allows subagent 'broken', which failed to load\n{broken_line}",
            base.display()
        ),
        "failing claude base leaves senior tier with no fallback family"
    );

    write("agents/codex.md", "", "Base.");
    write(
        "agents/worker.md",
        "harness: codex\ntier: senior\ntools: []\nsubagents: [broken]",
        "",
    );
    assert_eq!(roots(definition_failures(home)("worker")), broken_line);

    write("agents/worker.md", "harness: codex\ntier: senior", "");
    std::fs::remove_file(&base).unwrap();
    let sources = [tempdir().unwrap(), tempdir().unwrap()];
    for (pack, source) in ["one", "two"].into_iter().zip(&sources) {
        let manifest = format!("[[pack]]\nname = '{pack}'\ndescription = 'Crew'\npath = '.'\n");
        std::fs::write(source.path().join("rimz-packs.toml"), manifest).unwrap();
        write_definition(
            source.path(),
            "agents/codex.md",
            "description: Base",
            "Base.",
        );
        crate::packs::install(home, source.path()).unwrap();
    }
    let failure = definition_failures(home)("worker");
    assert_eq!(
        failure.matches("pack conflict for `codex`").count(),
        1,
        "{failure}"
    );
}

#[test]
fn definition_stamp_tracks_definitions_traits_and_skill_files() {
    let dir = tempdir().unwrap();
    let path = write(&dir, "");
    let before = ConfigStamp::from_inputs(&path, dir.path());
    let source = write_definition(
        dir.path(),
        "agents/worker.md",
        "description: Worker\nharness: codex\ntools: []",
        "",
    );
    let added = ConfigStamp::from_inputs(&path, dir.path());
    assert_ne!(before, added);
    std::fs::write(
        &source,
        "---\ndescription: Changed\nharness: codex\ntools: []\n---\n",
    )
    .unwrap();
    let edited = ConfigStamp::from_inputs(&path, dir.path());
    assert_ne!(added, edited);
    write_definition(dir.path(), "traits/check.md", "", "Check.");
    let trait_added = ConfigStamp::from_inputs(&path, dir.path());
    assert_ne!(edited, trait_added);
    std::fs::remove_file(source).unwrap();
    let removed = ConfigStamp::from_inputs(&path, dir.path());
    assert_ne!(trait_added, removed);
    let skill = dir.path().join("skills/one");
    std::fs::create_dir_all(skill.join("agents")).unwrap();
    std::fs::write(skill.join("SKILL.md"), "---\nname: one\n---\n").unwrap();
    let skill_added = ConfigStamp::from_inputs(&path, dir.path());
    assert_ne!(removed, skill_added);
    std::fs::write(
        skill.join("agents/openai.yaml"),
        "policy:\n  allow_implicit_invocation: false\n",
    )
    .unwrap();
    assert_ne!(skill_added, ConfigStamp::from_inputs(&path, dir.path()));

    let source = tempdir().unwrap();
    let manifest = "[[pack]]\nname = 'crew'\ndescription = 'Crew'\npath = '.'\n";
    std::fs::write(source.path().join("rimz-packs.toml"), manifest).unwrap();
    crate::packs::install(dir.path(), source.path()).unwrap();
    let mut stamp = ConfigStamp::from_inputs(&path, dir.path());
    let mut changes = Vec::new();
    for (file, text) in [
        (
            "agents/packed.md",
            Some("---\ndescription: Pack\nharness: pi\n---\n"),
        ),
        (
            "agents/packed.md",
            Some("---\ndescription: Edited live\nharness: pi\n---\n"),
        ),
        (
            "rimz-packs.toml",
            Some("[[pack]]\nname = 'crew'\ndescription = 'Edited crew'\npath = '.'\n"),
        ),
        (
            "skills/packed/SKILL.md",
            Some("---\ndescription: Pack skill\n---\nSkill."),
        ),
        (
            "skills/packed/SKILL.md",
            Some("---\ndescription: Changed skill\n---\nChanged."),
        ),
        ("agents/packed.md", None),
    ] {
        let target = source.path().join(file);
        if let Some(text) = text {
            std::fs::create_dir_all(target.parent().unwrap()).unwrap();
            std::fs::write(target, text).unwrap();
        } else {
            std::fs::remove_file(target).unwrap();
        }
        let next = ConfigStamp::from_inputs(&path, dir.path());
        changes.push(stamp != next);
        stamp = next;
    }
    let record = dir.path().join("packs/installed.json");
    let mut text = std::fs::read_to_string(&record).unwrap();
    text.push('\n');
    std::fs::write(record, text).unwrap();
    changes.push(stamp != ConfigStamp::from_inputs(&path, dir.path()));
    assert_eq!(changes, [true; 7]);
}

#[test]
fn machine_definition_tables_are_removed_and_agents_preferences_stay_toml() {
    let dir = tempdir().unwrap();
    for (table, tree) in [
        ("agents.profiles", "agents"),
        ("agents.teams", "teams"),
        ("subagents.profiles", "subagents"),
        ("profiles", "agents"),
    ] {
        let path = write(&dir, &format!("[{table}]"));
        let ConfigErr::RemovedTable { detail, .. } = load_no_fragments(&path).unwrap_err() else {
            panic!("expected removed table")
        };
        assert!(detail.contains(&format!("<agents_home>/{tree}/<name>.md")));
    }
}

#[test]
fn definition_skill_checks_follow_resolved_isolation_and_host_support() {
    for (machine, kind, default, enforced) in [
        ("host", "pi", "", false),
        ("host", "claude", "", true),
        ("host", "codex", "", true),
        ("host", "pi", "isolation: scoped", true),
        ("scoped", "pi", "isolation: host", false),
        ("scoped", "pi", "", true),
    ] {
        let dir = tempdir().unwrap();
        let tools = if kind == "pi" { "" } else { "tools: [Skill]" };
        write_definition(
            dir.path(),
            "agents/parent.md",
            &format!("description: Parent\nharness: {kind}\n{tools}\n{default}"),
            "",
        );
        write_definition(
            dir.path(),
            "agents/worker.md",
            "description: Worker\nextends: parent\nskills: [not-installed]",
            "",
        );
        let path = write(&dir, &format!("[agents]\nisolation = '{machine}'\n"));
        let env = BTreeMap::from([("HOME".to_owned(), dir.path().display().to_string())]);
        let (config, _) =
            MachineConfig::load_from_with_agent_spec_sources(&path, dir.path(), &env).unwrap();
        assert!(
            config.notices.definition_errors.is_empty(),
            "{machine}/{kind}/{default}: config load has no checkout, so the launch decides a \
             name no root holds: {:?}",
            config.notices.definition_errors
        );
        assert_eq!(
            config.agents.profiles.0["worker"].skills.as_ref().unwrap()[0].as_str(),
            "not-installed"
        );
        let skill = dir.path().join("skills/not-installed");
        std::fs::create_dir_all(&skill).unwrap();
        std::fs::write(
            skill.join("SKILL.md"),
            "---\ndisable-model-invocation: true\n---\nSkill.",
        )
        .unwrap();
        std::fs::create_dir_all(skill.join("agents")).unwrap();
        std::fs::write(
            skill.join("agents/openai.yaml"),
            "policy:\n  allow_implicit_invocation: false\n",
        )
        .unwrap();
        let (config, _) =
            MachineConfig::load_from_with_agent_spec_sources(&path, dir.path(), &env).unwrap();
        if enforced {
            assert!(
                config
                    .definition_failure_for("worker")
                    .unwrap()
                    .contains("lists skill 'not-installed', which "),
                "{machine}/{kind}/{default}"
            );
            assert!(!config.agents.profiles.0.contains_key("worker"));
            continue;
        }
        assert!(
            config.notices.definition_errors.is_empty(),
            "unsupported host providers also skip marker checks"
        );
        assert!(config.agents.profiles.0.contains_key("worker"));
    }
}

#[test]
fn scoped_config_enables_definition_skill_library_checks() {
    let dir = tempdir().unwrap();
    write_definition(
        dir.path(),
        "agents/worker.md",
        "description: Worker\nharness: codex\ntools: [Skill]\nskills: [missing]",
        "",
    );
    std::fs::create_dir_all(dir.path().join(".agents/skills/missing")).unwrap();
    let path = write(&dir, "[agents]\nisolation = 'host'\n");
    MachineConfig::load_from(&path, dir.path()).unwrap();
    write(&dir, "[agents]\nisolation = 'scoped'\n");
    let home = BTreeMap::from([("HOME".to_owned(), dir.path().display().to_string())]);
    let (config, _) =
        MachineConfig::load_from_with_agent_spec_sources(&path, dir.path(), &home).unwrap();
    assert!(
        config
            .definition_failure_for("worker")
            .unwrap()
            .contains("missing"),
        "provider-root skill directory without SKILL.md must fail skill check"
    );
    assert!(!config.agents.profiles.0.contains_key("worker"));

    std::fs::write(
        dir.path().join(".agents/skills/missing/SKILL.md"),
        "---\ndescription: provider-root only\n---\nSkill.",
    )
    .unwrap();
    assert!(!dir.path().join("skills").exists());
    let config = MachineConfig::load_lenient_from(&path, dir.path(), &home);
    assert!(
        config.notices.definition_errors.is_empty(),
        "{:?}",
        config.notices.definition_errors
    );
    assert!(config.agents.profiles.0.contains_key("worker"));
}

#[test]
fn in_mount_view_requires_host_paths_and_differing_or_absent_namespace() {
    let empty = BTreeMap::new();
    assert!(!Isolation::in_mount_view_with(&empty, Some("5:100")));

    let isolation_only = BTreeMap::from([(Isolation::ENV.to_owned(), "scoped".to_owned())]);
    assert!(!Isolation::in_mount_view_with(
        &isolation_only,
        Some("5:100")
    ));

    let legacy_view =
        BTreeMap::from([(Isolation::SCOPED_HOST_PATHS_ENV.to_owned(), "[]".to_owned())]);
    assert_eq!(
        Isolation::in_mount_view_with(&legacy_view, Some("5:100")),
        cfg!(target_os = "linux")
    );

    let same_ns = BTreeMap::from([
        (Isolation::SCOPED_HOST_PATHS_ENV.to_owned(), "[]".to_owned()),
        (Isolation::HOST_MNT_NS_ENV.to_owned(), "5:100".to_owned()),
    ]);
    assert!(!Isolation::in_mount_view_with(&same_ns, Some("5:100")));

    let diff_ns = BTreeMap::from([
        (Isolation::SCOPED_HOST_PATHS_ENV.to_owned(), "[]".to_owned()),
        (Isolation::HOST_MNT_NS_ENV.to_owned(), "5:999".to_owned()),
    ]);
    assert_eq!(
        Isolation::in_mount_view_with(&diff_ns, Some("5:100")),
        cfg!(target_os = "linux")
    );

    let ns_only = BTreeMap::from([(Isolation::HOST_MNT_NS_ENV.to_owned(), "5:999".to_owned())]);
    assert!(!Isolation::in_mount_view_with(&ns_only, Some("5:100")));
}

#[test]
fn only_a_mount_view_skips_definition_skill_library_checks() {
    let dir = tempdir().unwrap();
    write_definition(
        dir.path(),
        "agents/worker.md",
        "description: Worker\nharness: codex\ntools: [Skill]\nskills: [missing]",
        "",
    );
    std::fs::create_dir_all(dir.path().join("skills")).unwrap();
    std::os::unix::fs::symlink("gone", dir.path().join("skills/missing")).unwrap();
    let path = write(&dir, "[agents]\nisolation = 'scoped'\n");

    let mut env = BTreeMap::from([
        ("HOME".to_owned(), dir.path().display().to_string()),
        (Isolation::ENV.to_owned(), "scoped".to_owned()),
    ]);
    let (config, _) =
        MachineConfig::load_from_with_agent_spec_sources(&path, dir.path(), &env).unwrap();
    assert!(
        config
            .definition_failure_for("worker")
            .unwrap()
            .contains("missing"),
        "RIMZ_ISOLATION=scoped alone on the host is not a mount view, so skill checks still run"
    );
    assert!(!config.agents.profiles.0.contains_key("worker"));

    env.insert(Isolation::SCOPED_HOST_PATHS_ENV.to_owned(), "[]".to_owned());
    env.insert(Isolation::HOST_MNT_NS_ENV.to_owned(), "0:0".to_owned());
    let (config, _) =
        MachineConfig::load_from_with_agent_spec_sources(&path, dir.path(), &env).unwrap();
    if cfg!(target_os = "linux") {
        assert!(
            config.notices.definition_errors.is_empty(),
            "inside a mount view on Linux, definition skill-library checks are skipped"
        );
        assert!(config.agents.profiles.0.contains_key("worker"));
    } else {
        assert!(
            config.definition_failure_for("worker").is_some(),
            "outside Linux, mount-view env does not skip definition skill-library checks"
        );
    }

    if let Some(current_ns) = Isolation::current_mount_namespace() {
        env.insert(Isolation::HOST_MNT_NS_ENV.to_owned(), current_ns);
        let (config, _) =
            MachineConfig::load_from_with_agent_spec_sources(&path, dir.path(), &env).unwrap();
        assert!(
            config
                .definition_failure_for("worker")
                .unwrap()
                .contains("missing"),
            "with a matching RIMZ_HOST_MNT_NS on the host, skill checks still run"
        );
        assert!(!config.agents.profiles.0.contains_key("worker"));
    }
}

#[test]
fn scoped_mount_pin_preserves_definition_family_across_isolation_spellings() {
    let dir = tempdir().unwrap();
    for kind in ["claude", "codex"] {
        write_definition(
            dir.path(),
            &format!("agents/{kind}.md"),
            &format!("description: {kind} base"),
            "Base.",
        );
    }
    write_definition(
        dir.path(),
        "agents/worker.md",
        "description: Worker\ntier: senior\ntools: [Skill]\nskills: [work]",
        "",
    );
    for (root, marker) in [
        (".claude/skills", "disable-model-invocation: true\n"),
        ("skills", ""),
    ] {
        let skill = dir.path().join(root).join("work");
        std::fs::create_dir_all(&skill).unwrap();
        std::fs::write(skill.join("SKILL.md"), format!("---\n{marker}---\nSkill.")).unwrap();
    }
    let path = write(&dir, "[agents]\nisolation = 'scoped'\n");
    for (stamp, pinned, family) in [
        ("sandbox", true, "claude"),
        ("scoped", true, "claude"),
        ("sandbox", false, "codex"),
    ] {
        let mut env = BTreeMap::from([
            ("HOME".to_owned(), dir.path().display().to_string()),
            (Isolation::ENV.to_owned(), stamp.to_owned()),
        ]);
        if pinned {
            env.insert(Isolation::SCOPED_HOST_PATHS_ENV.to_owned(), "[]".to_owned());
        }
        let (config, _) =
            MachineConfig::load_from_with_agent_spec_sources(&path, dir.path(), &env).unwrap();
        assert!(
            config.notices.definition_errors.is_empty(),
            "{:?}",
            config.notices.definition_errors
        );
        let profile = &config.agents.profiles.0["worker"];
        assert_eq!(profile.agent, family, "stamp={stamp}, pin={pinned}");
        let exclusions = profile.definition.as_ref().unwrap().tier_exclusions();
        let claude = exclusions
            .iter()
            .find(|exclusion| exclusion.kind == "claude");
        if pinned {
            assert!(claude.is_none(), "{claude:?}");
        } else {
            let reason = &claude.unwrap().reason;
            assert!(
                reason.contains("skill 'work'") && reason.contains("user-only"),
                "{reason}"
            );
        }
    }
}

#[test]
fn loaded_team_replaces_peer_and_retains_its_source() {
    let dir = tempdir().unwrap();
    let path = write(&dir, "");
    write_definition(dir.path(), "agents/codex.md", "description: Base", "Base.");
    write_definition(
        dir.path(),
        "agents/worker.md",
        "description: Worker\nharness: codex\ntools: []",
        "",
    );
    let team_path = write_definition(
        dir.path(),
        "teams/peer.md",
        "leader: lead\nstages: [Plan]\nroles:\n  - profile: worker\n    role: lead\n    owns: [Plan]",
        "Pipeline.",
    );
    let (config, sources) =
        MachineConfig::load_from_with_agent_spec_sources(&path, dir.path(), &BTreeMap::new())
            .unwrap();
    assert_eq!(config.agents.teams.0["peer"].roles[0].profile, "peer.lead");
    assert_eq!(sources.team("peer"), Some(team_path.as_path()));
    assert_eq!(
        sources.profile(effective::ProfileScope::Agents, "peer.lead"),
        Some(team_path.as_path())
    );
    assert_eq!(config.agents.profiles.0["peer.lead"].agent, "codex");
}

#[test]
fn lenient_definitions_collect_all_errors_and_post_load_validation_failure() {
    let dir = tempdir().unwrap();
    let path = write(&dir, "[agents.commands]\n'bad/name' = 'echo invalid'\n");
    write_definition(
        dir.path(),
        "agents/worker.md",
        "description: Worker\nharness: codex\ntools: []",
        "",
    );
    write_definition(
        dir.path(),
        "agents/bad.md",
        "description: Bad\nextends: unknown",
        "",
    );
    write_definition(
        dir.path(),
        "subagents/bad-child.md",
        "description: Bad child\nextends: unknown",
        "",
    );
    let config = MachineConfig::load_lenient_from(&path, dir.path(), &BTreeMap::new());
    assert!(config.agents.profiles.0.contains_key("worker"));
    assert_eq!(
        config.notices.definition_errors.len(),
        3,
        "{:?}",
        config.notices.definition_errors
    );
    assert_eq!(config.notices.definition_errors[2].path, dir.path());
}
#[test]
fn isolation_resolution_precedence() {
    use super::Isolation::{self, Host, Scoped};
    for (flag, profile, machine, expected) in [
        (None, None, Host, Host),
        (None, None, Scoped, Scoped),
        (None, Some(Host), Scoped, Host),
        (None, Some(Scoped), Host, Scoped),
        (Some(Host), Some(Scoped), Scoped, Host),
        (Some(Scoped), Some(Host), Host, Scoped),
        (Some(Host), None, Scoped, Host),
        (Some(Scoped), None, Host, Scoped),
    ] {
        assert_eq!(Isolation::resolve(flag, profile, machine), expected);
    }
}

#[test]
fn isolation_values_round_trip() {
    for (word, isolation) in [
        ("host", Isolation::Host),
        ("scoped", Isolation::Scoped),
        ("sandbox", Isolation::Sandbox),
    ] {
        assert_eq!(word.parse::<Isolation>().unwrap(), isolation);
        assert_eq!(isolation.to_string(), word);
        let serialized = serde_json::to_string(&isolation).unwrap();
        assert_eq!(serialized, format!("{word:?}"));
        assert_eq!(
            serde_json::from_str::<Isolation>(&serialized).unwrap(),
            isolation
        );
        assert_eq!(
            Isolation::ambient(&[(Isolation::ENV.to_owned(), word.to_owned())].into()),
            Some(isolation)
        );
    }
    assert_eq!(
        "other".parse::<Isolation>().unwrap_err().to_string(),
        "isolation must be `host`, `scoped`, or `sandbox`"
    );
    assert!(Isolation::Scoped.is_scoped());
    assert!(!Isolation::Host.is_scoped());
    assert!(!Isolation::Sandbox.is_scoped());
}

#[test]
fn ambient_isolation_uses_the_scoped_mount_pin_before_the_stamp() {
    use Isolation::{Host, Sandbox, Scoped};

    for (stamp, pinned, expected) in [
        (Some("sandbox"), true, Some(Scoped)),
        (Some("host"), true, Some(Scoped)),
        (None, true, Some(Scoped)),
        (Some("scoped"), true, Some(Scoped)),
        (Some("scoped"), false, Some(Scoped)),
        (Some("sandbox"), false, Some(Sandbox)),
        (Some("host"), false, Some(Host)),
        (None, false, None),
    ] {
        let mut env = BTreeMap::new();
        if let Some(stamp) = stamp {
            env.insert(Isolation::ENV.to_owned(), stamp.to_owned());
        }
        if pinned {
            env.insert(Isolation::SCOPED_HOST_PATHS_ENV.to_owned(), "[]".to_owned());
        }
        assert_eq!(
            Isolation::ambient(&env),
            expected,
            "stamp={stamp:?}, pin={pinned}"
        );
    }
}

#[test]
fn scoped_settings_fall_back_to_host_for_doctor() {
    use super::Isolation::{Host, Scoped};
    let mut config = MachineConfig::default();
    config.agents.isolation = Scoped;
    let profile = |isolation| Profile {
        isolation,
        ..toml::from_str("agent = 'claude'").unwrap()
    };
    let agents = [("boxed", Some(Scoped)), ("open", Some(Host))];
    let agents = agents.map(|(name, isolation)| (name.to_owned(), profile(isolation)));
    config.agents.profiles.0.extend(agents);
    let child = ("child".to_owned(), profile(Some(Scoped)));
    config.subagents.profiles.0.extend([child]);
    let mut notices = ConfigNotices::default();
    config.fall_back_to_host_isolation(&mut notices);
    config.fall_back_to_host_isolation(&mut notices);
    assert_eq!(config.agents.isolation, Host);
    assert_eq!(config.agents.profiles.0["boxed"].isolation, Some(Host));
    assert_eq!(config.subagents.profiles.0["child"].isolation, Some(Host));
    insta::assert_debug_snapshot!(notices.scoped_fallbacks, @r#"
    [
        "agents.isolation",
        "profile boxed",
        "profile child",
    ]
    "#);
}

#[test]
fn provider_sandbox_never_falls_back_off_linux() {
    let mut config = MachineConfig::default();
    config.agents.isolation = Isolation::Sandbox;
    let mut notices = ConfigNotices::default();
    config.fall_back_to_host_isolation(&mut notices);
    assert_eq!(config.agents.isolation, Isolation::Sandbox);
    assert!(notices.scoped_fallbacks.is_empty());
}

#[test]
fn retired_sidebar_trunk_warns_and_loads_without_changing_other_settings() {
    let dir = tempdir().unwrap();
    let path = write(
        &dir,
        "[sidebar]\ntrunk = \"develop\"\nfocus_key = \"Alt+x\"\n",
    );
    for config in [
        load_no_fragments(&path).unwrap(),
        load_lenient_no_fragments(&path),
    ] {
        assert_eq!(config.sidebar.focus_key, "Alt+x");
        let notices: Vec<_> = config
            .notices
            .unknown_keys
            .iter()
            .map(ToString::to_string)
            .collect();
        assert_eq!(notices.len(), 1, "{notices:?}");
        assert!(notices[0].contains("sidebar.trunk"), "{}", notices[0]);
        assert!(notices[0].contains("retired"), "{}", notices[0]);
        assert!(notices[0].contains("has no effect"), "{}", notices[0]);
        assert!(
            notices[0].contains("git remote set-head origin <branch>"),
            "{}",
            notices[0]
        );
        assert!(notices[0].contains("rimz setup"), "{}", notices[0]);
        assert!(!notices[0].contains("unknown config key"), "{}", notices[0]);
    }
}

#[test]
fn retired_lsp_floor_warns_once_without_changing_other_settings() {
    let dir = tempdir().unwrap();
    let path = write(
        &dir,
        "[lsp]\nkill-floor-percent = 200\nreserve-percent = 17\n",
    );
    for config in [
        load_no_fragments(&path).unwrap(),
        load_lenient_no_fragments(&path),
    ] {
        assert_eq!(config.lsp.reserve_percent, 17);
        let notices: Vec<_> = config
            .notices
            .unknown_keys
            .iter()
            .map(ToString::to_string)
            .collect();
        assert_eq!(notices.len(), 1);
        assert!(notices[0].contains("retired"), "{}", notices[0]);
        assert!(notices[0].contains("has no effect"));
        assert!(notices[0].contains("reserve-percent"));
        assert!(notices[0].contains("reserve-min"));
        assert!(notices[0].contains("rimz setup"));
        assert!(!notices[0].contains("unknown config key"));
    }
}

#[test]
fn retired_throttle_notice_names_its_file_instead_of_default_home() {
    let dir = tempdir().unwrap();
    let path = dir.path().join("custom-config.toml");
    for key in ["throttle.check", "throttle.check-timeout"] {
        let rendered = UnknownConfigKey {
            path: path.clone(),
            key: key.to_owned(),
        }
        .to_string();
        assert!(
            rendered.contains(&path.display().to_string())
                && rendered.contains("delete it from this file")
                && !rendered.contains("~/.rimz/config.toml"),
            "{rendered}"
        );
    }
}

#[test]
fn retired_redeem_keys_and_unknown_auto_redeem_names_warn_without_changing_the_policy() {
    let dir = tempdir().unwrap();
    let path = write(
        &dir,
        concat!(
            "[resume]\nauto_redeem = true\nauto_redeem_min_gain = \"1h\"\n",
            "spend_order = \"resets_first\"\n",
            "[harness.auto_redeem]\nmin_gain = \"4h\"\ntypo = 1\n",
            "[harness.auto_redeem.cladue]\nlevel = \"gain\"\n",
            "[harness.auto_redeem.codex]\nlevel = \"gain\"\nbogus = 2\n",
        ),
    );
    for config in [
        load_no_fragments(&path).unwrap(),
        load_lenient_no_fragments(&path),
    ] {
        assert_eq!(
            crate::harness::auto_redeem::redeem_policy(
                &config.harness.auto_redeem,
                &crate::ids::AgentKind::new_unchecked("codex"),
            ),
            crate::harness::auto_redeem::RedeemPolicy {
                level: crate::config::RedeemLevel::Gain,
                min_gain: Duration::from_secs(4 * 3_600),
                spend_order: crate::config::SpendOrder::CreditsFirst,
            }
        );
        let notices: BTreeMap<_, _> = config
            .notices
            .unknown_keys
            .iter()
            .map(|key| (key.key.clone(), key.to_string()))
            .collect();
        assert_eq!(
            notices.keys().map(String::as_str).collect::<Vec<_>>(),
            [
                "harness.auto_redeem.cladue",
                "harness.auto_redeem.codex.bogus",
                "harness.auto_redeem.typo",
                "resume.auto_redeem",
                "resume.auto_redeem_min_gain",
                "resume.spend_order",
            ]
        );
        for (old, new) in [
            ("resume.auto_redeem", "level"),
            ("resume.auto_redeem_min_gain", "min_gain"),
            ("resume.spend_order", "spend_order"),
        ] {
            assert_eq!(
                notices[old],
                format!(
                    "config key `{old}` in {} is retired and has no effect; set `{new}` under \
                     `[harness.auto_redeem]`, or under a provider's subtable such as \
                     `[harness.auto_redeem.codex]`; run `rimz setup` to remove it",
                    path.display()
                )
            );
        }
        assert!(notices["harness.auto_redeem.cladue"].contains("unknown config key"));
    }
}

#[test]
fn lsp_configuration_has_documented_defaults() {
    let config: MachineConfig = toml::from_str("[lsp.servers.rust]\ncommand = ['rust-analyzer']\nextensions = ['rs']\nroot-markers = ['Cargo.toml']\ninit-options = { checkOnSave = false }").unwrap();
    let value = serde_json::to_value(config).unwrap();
    assert_eq!(value["lsp"]["reserve-percent"], 10);
    assert_eq!(value["lsp"]["reserve-min"], "8G");
    assert!(value["lsp"].get("kill-floor-percent").is_none());
    assert_eq!(value["lsp"]["idle-timeout"], "10m");
    assert_eq!(value["lsp"]["recycle-factor"], 2);
    assert_eq!(value["lsp"]["recycle-min"], "2G");
    assert_eq!(value["lsp"]["servers"]["rust"]["policy"], "warm");
    assert_eq!(value["lsp"]["servers"]["rust"]["wait-timeout"], "10m");
    assert_eq!(value["lsp"]["servers"]["rust"]["memory-estimate"], "8G");
}

#[test]
fn lsp_server_policy_parses_warm_and_refuses_unknown_values() {
    let server = "[lsp.servers.rust]\ncommand = ['rust-analyzer']\nextensions = ['rs']\nroot-markers = ['Cargo.toml']\npolicy = ";
    for (policy, expected) in [
        ("optional", crate::config::LspPolicy::Optional),
        ("warm", crate::config::LspPolicy::Warm),
        ("required", crate::config::LspPolicy::Required),
    ] {
        let config: MachineConfig = toml::from_str(&format!("{server}'{policy}'")).unwrap();
        assert_eq!(config.lsp.servers["rust"].policy, expected);
    }
    assert!(toml::from_str::<MachineConfig>(&format!("{server}'eager'")).is_err());
}

#[test]
fn model_tier_cells_validate_at_machine_load() {
    for text in [
        "[tiers.typo]",
        "[tiers.senior]\ngrok = {model = 'opus'}",
        "[tiers.senior]\nclaude = {model = 'astra'}",
        "[tiers.senior]\ncodex = {model = 'astra', effort = 'minimal'}",
    ] {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("config.toml");
        std::fs::write(&path, text).unwrap();
        assert!(load_no_fragments(&path).is_err(), "{text}");
        assert!(
            !load_lenient_no_fragments(&path)
                .notices
                .unreadable_files
                .is_empty(),
            "{text}"
        );
        assert!(
            MachineConfig::parse_text(&path, text, dir.path()).is_err(),
            "{text}"
        );
    }
}

#[test]
fn model_aliases_load_and_are_known_keys() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("config.toml");
    let text = "[models.codex]\nsol = { id = 'gpt-6.1-sol' }\ncustom = { id = 'chosen-id' }\n[models.claude]\nopus = { id = 'pinned-opus' }";
    std::fs::write(&path, text).unwrap();
    let config = load_no_fragments(&path).unwrap();
    assert_eq!(
        config.models().resolve_id("codex", "sol").as_deref(),
        Some("gpt-6.1-sol")
    );
    assert_eq!(
        config.models().resolve_id("codex", "custom").as_deref(),
        Some("chosen-id")
    );
    assert_eq!(config.models().resolve_id("codex", "absent"), None);
    assert_eq!(
        config.models().resolve_id("claude", "opus").as_deref(),
        Some("pinned-opus")
    );
    assert!(
        MachineConfig::parse_text_unknown_keys(&path, text)
            .unwrap()
            .is_empty()
    );
    let serialized = toml::to_string(&config).unwrap();
    let round_trip: MachineConfig = toml::from_str(&serialized).unwrap();
    assert_eq!(
        round_trip.models().resolve_id("codex", "sol").as_deref(),
        Some("gpt-6.1-sol")
    );
}

#[test]
fn model_aliases_reject_empty_ids_and_unknown_kinds() {
    for text in [
        "[models.codex]\nsol = { id = '' }",
        "[models.codex]\nsol = { id = '  ' }",
        "[models.typo]\nsol = { id = 'id' }",
        "[models.codex]\nsol = 'gpt-6.1-sol'",
    ] {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("config.toml");
        std::fs::write(&path, text).unwrap();
        assert!(load_no_fragments(&path).is_err(), "{text}");
        assert!(
            !load_lenient_no_fragments(&path)
                .notices
                .unreadable_files
                .is_empty(),
            "{text}"
        );
        assert!(
            MachineConfig::parse_text(&path, text, dir.path()).is_err(),
            "{text}"
        );
    }
}

#[test]
fn model_aliases_reject_alias_targets() {
    for text in [
        "[models.codex]\nsol = { id = 'luna' }",
        "[models.codex]\na = { id = 'b' }\nb = { id = 'a' }",
        "[models.codex]\nsol = { id = 'custom' }\ncustom = { id = 'gpt-6-sol' }",
        "[models.claude]\ncustom = { id = 'other' }\nother = { id = 'opus' }",
    ] {
        let dir = tempfile::tempdir().unwrap();
        let error = MachineConfig::parse_text(&dir.path().join("config.toml"), text, dir.path())
            .expect_err("alias-valued pins must fail");
        let ConfigErr::Parse { diagnosis, .. } = error else {
            panic!("expected model pin parse error, got {error:?}");
        };
        assert!(
            diagnosis.to_string().contains("pin a full model id"),
            "{diagnosis}"
        );
    }
}
#[test]
fn hibernate_defaults_on() {
    assert!(HibernateConfig::default().enabled());
    for (text, enabled) in [
        ("", true),
        ("enabled = true", true),
        ("enabled = false", false),
    ] {
        let config: HibernateConfig = toml::from_str(text).unwrap();
        assert_eq!(config.enabled(), enabled);
    }
}

#[test]
fn hibernate_after_defaults_and_validates_range_and_off() {
    let defaults = HibernateConfig::default();
    assert_eq!(defaults.after, "6h");
    assert_eq!(
        defaults.after().unwrap(),
        Some(std::time::Duration::from_secs(6 * 3600))
    );

    for (raw, expected) in [
        ("off", None),
        (" off ", None),
        ("0s", Some(std::time::Duration::ZERO)),
        ("10m", Some(std::time::Duration::from_secs(600))),
        ("6h", Some(std::time::Duration::from_secs(6 * 3600))),
        ("30d", Some(std::time::Duration::from_secs(30 * 86_400))),
    ] {
        let config = HibernateConfig {
            after: raw.into(),
            ..Default::default()
        };
        assert_eq!(config.after().unwrap(), expected, "{raw}");
    }

    for bad in ["31d", "721h", "oops", "", "10"] {
        let config = HibernateConfig {
            after: bad.into(),
            ..Default::default()
        };
        let err = config.after().unwrap_err().to_string();
        assert!(err.contains("agents.hibernate.after"), "{bad}: {err}");
        assert!(
            err.contains("\"off\"") && err.contains("30d"),
            "{bad}: {err}"
        );
        assert!(config.after().is_err(), "{bad}");
    }
}

#[test]
fn validate_agents_file_rejects_command_in_subagent_allowlist() {
    let subagents = SubagentProfilesConfig {
        profiles: toml::from_str("[helper]\nagent = 'claude'").unwrap(),
    };
    let baseline_agents = AgentsConfig {
        profiles: toml::from_str("[caller]\nagent = 'claude'\nsubagents = ['unknown']").unwrap(),
        ..AgentsConfig::default()
    };
    let baseline_err = validate_agents_file(&baseline_agents, &subagents, Path::new("config.toml"))
        .unwrap_err()
        .to_string();
    let (_, baseline_valid) = baseline_err
        .split_once("; valid: ")
        .unwrap_or_else(|| panic!("expected valid list in baseline error: {baseline_err}"));

    let mut agents = AgentsConfig {
        profiles: toml::from_str("[caller]\nagent = 'claude'\nsubagents = ['vim']").unwrap(),
        ..AgentsConfig::default()
    };
    agents
        .commands
        .0
        .insert("vim".to_owned(), "nvim".to_owned());
    let error = validate_agents_file(&agents, &subagents, Path::new("config.toml"))
        .expect_err("command entry must not pass subagent allowlist validation")
        .to_string();
    let (prefix, valid) = error
        .split_once("; valid: ")
        .unwrap_or_else(|| panic!("expected valid list in error: {error}"));
    assert!(
        prefix.ends_with(
            "profile `caller` allows subagent `vim`, which is not a subagent profile or an agent kind"
        ),
        "{error}"
    );
    assert_eq!(
        valid, baseline_valid,
        "commands must not enter the valid list"
    );
    let tokens: Vec<&str> = valid.split(", ").collect();
    assert!(tokens.contains(&"helper"), "{tokens:?}");
    assert!(tokens.contains(&"claude"), "{tokens:?}");
    assert!(!tokens.contains(&"vim"), "{tokens:?}");
    assert!(!tokens.contains(&"caller"), "{tokens:?}");
}

#[test]
fn hibernate_after_defaults_to_6h_and_retires_deep_and_unload_after() {
    let defaults = HibernateConfig::default();
    assert_eq!(defaults.after, "6h");
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("config.toml");
    std::fs::write(
        &path,
        "[agents.hibernate]\nafter = \"6h\"\ndeep_after = \"120m\"\nunload_after = \"6h\"\n",
    )
    .unwrap();
    let loaded = load_no_fragments(&path).unwrap();
    assert_eq!(
        loaded.notices.unknown_keys.len(),
        2,
        "{:?}",
        loaded.notices.unknown_keys
    );
    for key in [
        "agents.hibernate.deep_after",
        "agents.hibernate.unload_after",
    ] {
        let warning = loaded
            .notices
            .unknown_keys
            .iter()
            .find(|w| w.key == key)
            .unwrap_or_else(|| {
                panic!(
                    "missing retired warning for {key}: {:?}",
                    loaded.notices.unknown_keys
                )
            });
        assert!(warning.to_string().contains("is retired"), "{warning}");
        assert!(
            warning
                .to_string()
                .contains("`after = \"off\"` keeps idle agents from being stopped"),
            "{warning}"
        );
    }
}

#[test]
fn retired_card_unloaded_theme_glyphs_warn_with_hibernating_fix() {
    let dir = tempdir().unwrap();
    let path = write_named(
        &dir,
        THEME_FILE,
        "[theme.glyphs.unicode.card]\nunloaded = 'U'\nhibernating = 'H'\n\
         [theme.glyphs.nerd_font.card]\nunloaded = 'u'\nhibernating = 'h'\n",
    );
    let loaded = load_no_fragments(&path).unwrap();
    for (set, expected_fix) in [
        (
            "unicode",
            "use `theme.glyphs.unicode.card.hibernating` instead",
        ),
        (
            "nerd_font",
            "use `theme.glyphs.nerd_font.card.hibernating` instead",
        ),
    ] {
        let key = format!("theme.glyphs.{set}.card.unloaded");
        let warning = loaded
            .notices
            .unknown_keys
            .iter()
            .find(|w| w.key == key)
            .unwrap_or_else(|| {
                panic!(
                    "missing retired warning for {key}: {:?}",
                    loaded.notices.unknown_keys
                )
            });
        let rendered = warning.to_string();
        assert!(rendered.contains("is retired"), "{rendered}");
        assert!(rendered.contains(expected_fix), "{rendered}");
    }
    assert_eq!(
        loaded
            .theme
            .glyphs
            .glyph("unicode", GlyphRole::CardHibernating),
        Some("H")
    );
    assert_eq!(
        loaded
            .theme
            .glyphs
            .glyph("nerd_font", GlyphRole::CardHibernating),
        Some("h")
    );
}

#[test]
fn duration_over_ceiling_refusals_keep_display_text() {
    let startup_err = AgentsConfig {
        startup_relaunch_wait: "25h".to_owned(),
        ..AgentsConfig::default()
    }
    .startup_relaunch_wait()
    .unwrap_err()
    .to_string();
    assert_eq!(
        startup_err,
        "invalid agents.startup-relaunch-wait `25h`: longer than 24h; use a duration from 0s through 24h, e.g. `rimz config set agents.startup-relaunch-wait 3s`"
    );

    let after_err = HibernateConfig {
        after: "31d".into(),
        ..Default::default()
    }
    .after()
    .unwrap_err()
    .to_string();
    assert_eq!(
        after_err,
        "invalid agents.hibernate.after `31d`: longer than 30d; use \"off\" or a duration from 0s through 30d"
    );
}

#[test]
fn load_settings_lenient_reads_core_and_theme_without_definitions() {
    let dir = tempfile::TempDir::new().unwrap();
    let core = dir.path().join("config.toml");
    let theme = dir.path().join("theme.toml");
    let agents = dir.path().join("agents");
    std::fs::create_dir_all(&agents).unwrap();
    std::fs::write(&core, "timezone = \"UTC\"\n\n[mux]\ndefault = \"tmux\"\n").unwrap();
    std::fs::write(&theme, "[theme]\nmode = \"truecolor\"\n").unwrap();
    std::fs::write(
        agents.join("sample.md"),
        "---\ndescription: Sample\nharness: claude\n---\nPrompt.\n",
    )
    .unwrap();

    #[cfg(feature = "testkit")]
    let before = crate::testkit::WORK_COUNTERS
        .machine_config_loads
        .load(std::sync::atomic::Ordering::Relaxed);

    let loaded = MachineConfig::load_settings_lenient_from(&core, &theme);

    #[cfg(feature = "testkit")]
    assert_eq!(
        crate::testkit::WORK_COUNTERS
            .machine_config_loads
            .load(std::sync::atomic::Ordering::Relaxed),
        before
    );
    assert_eq!(loaded.mux.default, Some(crate::ids::MuxName::Tmux));
    assert_eq!(loaded.timezone.as_deref(), Some("UTC"));
    assert_eq!(loaded.theme.mode, ThemeMode::Truecolor);
    assert!(loaded.agents.profiles.0.is_empty());
}

#[test]
fn load_memo_isolates_frames_with_differing_skill_homes_and_paths() {
    let dir = tempdir().expect("tempdir");
    let agents_home = dir.path().join("agents-home");
    std::fs::create_dir_all(agents_home.join("agents")).unwrap();
    std::fs::write(
        agents_home.join("agents/scout.md"),
        "---\ndescription: Scout\nharness: claude\nskills:\n  - review\n---\nReview code.\n",
    )
    .unwrap();

    let claude_a = dir.path().join("claude-a");
    let claude_b = dir.path().join("claude-b");
    std::fs::create_dir_all(claude_a.join("skills/review")).unwrap();
    std::fs::write(
        claude_a.join("skills/review/SKILL.md"),
        "---\nname: review\ndescription: Review skill\n---\nInstructions.\n",
    )
    .unwrap();
    std::fs::create_dir_all(claude_b.join("skills/review")).unwrap();

    let dir_a = tempdir().expect("config a");
    let dir_b = tempdir().expect("config b");
    let config_a = write(&dir_a, "[sidebar]\nfocus_key = \"Alt+a\"\n");
    let config_b = write(&dir_b, "[sidebar]\nfocus_key = \"Alt+b\"\n");

    let env_a = BTreeMap::from([(
        "CLAUDE_CONFIG_DIR".to_owned(),
        claude_a.display().to_string(),
    )]);
    let env_b = BTreeMap::from([(
        "CLAUDE_CONFIG_DIR".to_owned(),
        claude_b.display().to_string(),
    )]);

    let loaded_a = crate::utils::env::with_frame(env_a.clone(), dir.path().to_path_buf(), || {
        MachineConfig::load_with_memo(&config_a, &agents_home)
    });
    assert!(
        loaded_a.agents.profiles.0.contains_key("scout"),
        "frame A has the review skill: {:?}",
        loaded_a.notices.definition_errors
    );
    assert_eq!(loaded_a.sidebar.focus_key, "Alt+a");

    let loaded_b = crate::utils::env::with_frame(env_b, dir.path().to_path_buf(), || {
        MachineConfig::load_with_memo(&config_a, &agents_home)
    });
    assert!(
        !loaded_b.agents.profiles.0.contains_key("scout"),
        "frame B lacks the review skill and must not reuse frame A's memo"
    );
    assert!(loaded_b.notices.failed_definitions.contains_key("scout"));

    let loaded_other_path = crate::utils::env::with_frame(env_a, dir.path().to_path_buf(), || {
        MachineConfig::load_with_memo(&config_b, &agents_home)
    });
    assert_eq!(loaded_other_path.sidebar.focus_key, "Alt+b");
}

#[test]
fn load_memo_hit_within_ttl_takes_no_env_snapshot() {
    use crate::testkit::host_pass::{Counter, thread_counters};

    let dir = tempdir().expect("tempdir");
    let agents_home = tempdir().expect("agents home");
    let config_path = write(&dir, "[sidebar]\nfocus_key = \"Alt+x\"\n");
    let loop_path = dir.path().join(LOOP_FILE);
    std::fs::write(&loop_path, "default-timeout = \"5m\"\n").expect("write loop");

    let first = MachineConfig::load_lenient_with_memo(&config_path, agents_home.path());
    let counts = thread_counters();
    counts.reset();

    let second = MachineConfig::load_lenient_with_memo(&config_path, agents_home.path());
    assert!(Arc::ptr_eq(&first, &second));
    assert_eq!(
        counts.get(Counter::EnvSnapshot),
        0,
        "frameless memo hit within TTL must not snapshot the environment"
    );

    expire_load_memo();
    counts.reset();
    let restamped = MachineConfig::load_lenient_with_memo(&config_path, agents_home.path());
    assert!(Arc::ptr_eq(&first, &restamped));
    assert_eq!(
        counts.get(Counter::EnvSnapshot),
        0,
        "frameless memo restamp with unchanged files must not snapshot the environment"
    );

    let _ = MachineConfig::load_lenient();
    counts.reset();
    let _ = MachineConfig::load_stamp_generation();
    assert_eq!(
        counts.get(Counter::EnvSnapshot),
        0,
        "frameless load_stamp_generation hit must not snapshot the environment"
    );

    std::fs::write(&config_path, "[sidebar]\nfocus_key = \"Alt+y\"\n").expect("rewrite config");
    forget_core_memos();
    let after_core_forget = MachineConfig::load_lenient_with_memo(&config_path, agents_home.path());
    assert_eq!(after_core_forget.sidebar.focus_key, "Alt+y");

    std::fs::write(&loop_path, "default-timeout = \"10m\"\n").expect("rewrite loop");
    forget_loop_memos();
    let after_loop_forget = MachineConfig::load_lenient_with_memo(&config_path, agents_home.path());
    assert_eq!(
        after_loop_forget.r#loop.default_timeout.as_deref(),
        Some("10m")
    );
}

#[test]
fn load_memo_framed_repeats_do_not_grow_memo_or_snapshot_env() {
    use crate::testkit::host_pass::{Counter, thread_counters};

    let dir = tempdir().expect("tempdir");
    let agents_home = tempdir().expect("agents home");
    let config_path = write(&dir, "[sidebar]\nfocus_key = \"Alt+f\"\n");
    let env_a = BTreeMap::from([
        (
            "CLAUDE_CONFIG_DIR".to_owned(),
            dir.path().join("claude").display().to_string(),
        ),
        ("HOME".to_owned(), dir.path().display().to_string()),
    ]);
    let cwd = dir.path().to_path_buf();

    forget_core_memos();
    let first = crate::utils::env::with_frame(env_a.clone(), cwd.clone(), || {
        MachineConfig::load_lenient_with_memo(&config_path, agents_home.path())
    });
    let entries_after_first = LOAD_MEMO.lock().unwrap().len();
    let counts = thread_counters();
    counts.reset();

    for _ in 0..5 {
        let repeat = crate::utils::env::with_frame(env_a.clone(), cwd.clone(), || {
            MachineConfig::load_lenient_with_memo(&config_path, agents_home.path())
        });
        assert!(Arc::ptr_eq(&first, &repeat));
    }
    assert_eq!(
        LOAD_MEMO.lock().unwrap().len(),
        entries_after_first,
        "repeated equal frame instances must not grow LOAD_MEMO"
    );
    assert_eq!(
        counts.get(Counter::EnvSnapshot),
        0,
        "framed memo hits must not clone the frame env through snapshot()"
    );
}

#[test]
fn load_memo_frameless_key_invalidates_after_cwd_change() {
    use crate::testkit::host_pass::{Counter, thread_counters};

    struct RestoreCwd(PathBuf);
    impl Drop for RestoreCwd {
        fn drop(&mut self) {
            let _ = std::env::set_current_dir(&self.0);
        }
    }

    let _restore = RestoreCwd(std::env::current_dir().expect("current dir"));
    let dir = tempdir().expect("tempdir");
    let agents_home = tempdir().expect("agents home");
    let cwd_a = tempdir().expect("cwd a");
    let cwd_b = tempdir().expect("cwd b");
    let config_path = write(&dir, "[sidebar]\nfocus_key = \"Alt+c\"\n");

    std::env::set_current_dir(cwd_a.path()).expect("enter cwd a");
    forget_core_memos();
    let first = MachineConfig::load_lenient_with_memo(&config_path, agents_home.path());

    let counts = thread_counters();
    counts.reset();
    let second = MachineConfig::load_lenient_with_memo(&config_path, agents_home.path());
    assert!(Arc::ptr_eq(&first, &second));
    assert_eq!(
        counts.get(Counter::EnvSnapshot),
        0,
        "second frameless load in same cwd must not snapshot the environment"
    );

    std::env::set_current_dir(cwd_b.path()).expect("enter cwd b");
    counts.reset();
    let third = MachineConfig::load_lenient_with_memo(&config_path, agents_home.path());
    assert!(
        !Arc::ptr_eq(&first, &third),
        "frameless load after set_current_dir must not reuse entry from prior cwd"
    );
    assert_eq!(
        counts.get(Counter::EnvSnapshot),
        1,
        "frameless load after set_current_dir must take a fresh environment snapshot"
    );
}

#[test]
fn middleware_launch_parses_valid_and_refuses_malformed_with_key_and_file() {
    let dir = tempdir().unwrap();
    let valid_cases = [
        ("absent table", "", Vec::new()),
        ("absent key", "[middleware]\n", Vec::new()),
        ("empty list", "[middleware]\nlaunch = []\n", Vec::new()),
        (
            "ordered stems",
            "[middleware]\nlaunch = [\"first\", \"second\"]\n",
            vec!["first".to_owned(), "second".to_owned()],
        ),
    ];
    let valid_actual: Vec<_> = valid_cases
        .iter()
        .map(|(name, text, _)| {
            let path = write(&dir, text);
            let result = load_no_fragments(&path).map(|cfg| {
                (
                    cfg.middleware.launch,
                    cfg.notices
                        .unknown_keys
                        .into_iter()
                        .map(|item| item.key)
                        .collect::<Vec<_>>(),
                )
            });
            (*name, result.map_err(|err| err.to_string()))
        })
        .collect();
    let valid_expected: Vec<_> = valid_cases
        .iter()
        .map(|(name, _, stems)| (*name, Ok((stems.clone(), Vec::new()))))
        .collect();
    assert_eq!(valid_actual, valid_expected);

    let invalid_cases = [
        ("non-table", "middleware = \"audit\"\n", "middleware"),
        (
            "not a list",
            "[middleware]\nlaunch = \"audit\"\n",
            "middleware.launch",
        ),
        (
            "non-string entry",
            "[middleware]\nlaunch = [1]\n",
            "middleware.launch",
        ),
        (
            "empty entry",
            "[middleware]\nlaunch = [\"\"]\n",
            "middleware.launch",
        ),
        (
            "blank entry",
            "[middleware]\nlaunch = [\"   \"]\n",
            "middleware.launch",
        ),
        (
            "forward slash",
            "[middleware]\nlaunch = [\"dir/audit\"]\n",
            "middleware.launch",
        ),
        (
            "backslash",
            "[middleware]\nlaunch = [\"dir\\\\audit\"]\n",
            "middleware.launch",
        ),
        (
            "dot",
            "[middleware]\nlaunch = [\".\"]\n",
            "middleware.launch",
        ),
        (
            "dot-dot",
            "[middleware]\nlaunch = [\"..\"]\n",
            "middleware.launch",
        ),
        (
            "nul byte",
            "[middleware]\nlaunch = [\"bad\\u0000name\"]\n",
            "middleware.launch",
        ),
        (
            "unknown key",
            "[middleware]\nrun = [\"audit\"]\n",
            "middleware.run",
        ),
    ];
    let invalid_actual: Vec<_> = invalid_cases
        .iter()
        .map(|(name, text, expected_key)| {
            let path = write(&dir, text);
            let path_str = path.display().to_string();
            let err = load_no_fragments(&path).err().map(|err| {
                let top = err.to_string();
                let summary = err
                    .diagnosis()
                    .map(|diagnosis| diagnosis.summary())
                    .unwrap_or_default();
                let full = format!("{:#}", anyhow::Error::from(err));
                (top, summary, full)
            });
            let ok = err.as_ref().is_some_and(|(top, summary, full)| {
                top.contains(&path_str)
                    && summary.contains(expected_key)
                    && full.contains(&path_str)
                    && full.contains(expected_key)
            });
            (*name, ok, err)
        })
        .collect();
    let failed: Vec<_> = invalid_actual.iter().filter(|(_, ok, _)| !ok).collect();
    assert!(
        failed.is_empty(),
        "expected every malformed case to fail naming key and file:\nfailed: {failed:#?}\nall: {invalid_actual:#?}"
    );
}

#[test]
fn middleware_data_parses_sources_and_refuses_malformed_rows_with_key_and_file() {
    let dir = tempdir().unwrap();
    let path = write(
        &dir,
        "[middleware]\nlaunch = [\"route\"]\n\n\
         [middleware.data.billing]\ncommand = [\"probe\", \"--json\"]\n\n\
         [middleware.data.ci-status_2]\ncommand = [\"sh\", \"-c\", \"echo {}\"]\nevery = \"24h\"\ntimeout = \"60s\"\n\n\
         [middleware.data.fast]\ncommand = [\"probe\"]\nevery = \"10s\"\ntimeout = \"1s\"\n",
    );
    let loaded = load_no_fragments(&path).expect("valid data sources load");
    let source = |command: &[&str], every: u64, timeout: u64| MiddlewareDataSource {
        command: command.iter().map(|arg| (*arg).to_owned()).collect(),
        every: std::time::Duration::from_secs(every),
        timeout: std::time::Duration::from_secs(timeout),
    };
    assert_eq!(loaded.middleware.launch, ["route"]);
    assert_eq!(
        loaded.middleware.data,
        BTreeMap::from([
            ("billing".to_owned(), source(&["probe", "--json"], 300, 10)),
            (
                "ci-status_2".to_owned(),
                source(&["sh", "-c", "echo {}"], 86_400, 60)
            ),
            ("fast".to_owned(), source(&["probe"], 10, 1)),
        ])
    );
    assert!(loaded.notices.unknown_keys.is_empty());

    let row = |body: &str| format!("[middleware.data.billing]\n{body}\n");
    let command_hint = "must be an argv array such as";
    let every_hint = "must be a duration from 10s to 1d";
    let timeout_hint = "must be a duration from 1s to 1m";
    let name_hint = "must start with a lowercase letter";
    let long_name = "a".repeat(65);
    let invalid_cases = [
        (
            "string command",
            row("command = \"probe --json\""),
            "middleware.data.billing.command",
            command_hint,
        ),
        (
            "missing command",
            row("every = \"5m\""),
            "middleware.data.billing.command",
            command_hint,
        ),
        (
            "empty command",
            row("command = []"),
            "middleware.data.billing.command",
            command_hint,
        ),
        (
            "empty program",
            row("command = [\"\", \"--json\"]"),
            "middleware.data.billing.command",
            command_hint,
        ),
        (
            "non-string argument",
            row("command = [\"probe\", 1]"),
            "middleware.data.billing.command",
            command_hint,
        ),
        (
            "every below range",
            row("command = [\"probe\"]\nevery = \"9s\""),
            "middleware.data.billing.every",
            every_hint,
        ),
        (
            "every above range",
            row("command = [\"probe\"]\nevery = \"25h\""),
            "middleware.data.billing.every",
            every_hint,
        ),
        (
            "every not a duration",
            row("command = [\"probe\"]\nevery = \"soon\""),
            "middleware.data.billing.every",
            every_hint,
        ),
        (
            "every not a string",
            row("command = [\"probe\"]\nevery = 300"),
            "middleware.data.billing.every",
            every_hint,
        ),
        (
            "timeout zero",
            row("command = [\"probe\"]\ntimeout = \"0s\""),
            "middleware.data.billing.timeout",
            timeout_hint,
        ),
        (
            "timeout above range",
            row("command = [\"probe\"]\ntimeout = \"61s\""),
            "middleware.data.billing.timeout",
            timeout_hint,
        ),
        (
            "unknown row key",
            row("command = [\"probe\"]\nshell = true"),
            "middleware.data.billing.shell",
            "only `command`, `every`, and `timeout` are valid",
        ),
        (
            "uppercase name",
            "[middleware.data.Billing]\ncommand = [\"probe\"]\n".to_owned(),
            "middleware.data.Billing",
            name_hint,
        ),
        (
            "leading digit",
            "[middleware.data.1billing]\ncommand = [\"probe\"]\n".to_owned(),
            "middleware.data.1billing",
            name_hint,
        ),
        (
            "prototype name",
            "[middleware.data.__proto__]\ncommand = [\"probe\"]\n".to_owned(),
            "middleware.data.__proto__",
            name_hint,
        ),
        (
            "dotted name",
            "[middleware.data.\"a.b\"]\ncommand = [\"probe\"]\n".to_owned(),
            "middleware.data.a.b",
            name_hint,
        ),
        (
            "name over 64 bytes",
            format!("[middleware.data.{long_name}]\ncommand = [\"probe\"]\n"),
            "middleware.data.aaaa",
            name_hint,
        ),
        (
            "data not a table",
            "[middleware]\ndata = 1\n".to_owned(),
            "middleware.data",
            "table of `[middleware.data.<name>]` sources",
        ),
        (
            "row not a table",
            "[middleware]\ndata = { billing = 1 }\n".to_owned(),
            "middleware.data.billing",
            "must be a table with `command`, `every`, and `timeout`",
        ),
        (
            "unknown middleware key",
            "[middleware]\nrun = []\n".to_owned(),
            "middleware.run",
            "only `middleware.launch` and `middleware.data` are valid",
        ),
    ];
    let invalid_actual: Vec<_> = invalid_cases
        .iter()
        .map(|(name, text, expected_key, hint)| {
            let path = write(&dir, text);
            let path_str = path.display().to_string();
            let err = load_no_fragments(&path).err().map(|err| {
                let top = err.to_string();
                let summary = err
                    .diagnosis()
                    .map(|diagnosis| diagnosis.summary())
                    .unwrap_or_default();
                let full = format!("{:#}", anyhow::Error::from(err));
                (top, summary, full)
            });
            let ok = err.as_ref().is_some_and(|(top, summary, full)| {
                top.contains(&path_str)
                    && summary.contains(expected_key)
                    && full.contains(&path_str)
                    && full.contains(expected_key)
                    && full.contains(hint)
            });
            (*name, ok, err)
        })
        .collect();
    let failed: Vec<_> = invalid_actual.iter().filter(|(_, ok, _)| !ok).collect();
    assert!(
        failed.is_empty(),
        "expected every malformed data source to fail naming key, file, and what is valid:\nfailed: {failed:#?}"
    );
}

#[test]
fn lenient_load_records_malformed_middleware_as_unreadable_core_only() {
    if std::env::var_os("RIMZ_TEST_MIDDLEWARE_CORE_HOME").is_none() {
        let home = tempdir().unwrap();
        let output = std::process::Command::new(std::env::current_exe().unwrap())
            .args([
                "--exact",
                "config::tests::lenient_load_records_malformed_middleware_as_unreadable_core_only",
                "--nocapture",
            ])
            .env("RIMZ_UNIT_TEST_RIMZ_HOME", home.path())
            .env("RIMZ_TEST_MIDDLEWARE_CORE_HOME", "1")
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
    let theme_path = MachineConfig::theme_path();
    let loop_path = MachineConfig::loop_path();
    std::fs::create_dir_all(core_path.parent().unwrap()).unwrap();

    std::fs::write(&core_path, "[middleware]\nlaunch = [\"dir/audit\"]\n").unwrap();
    let loaded = load_lenient_no_fragments(&core_path);
    let err = loaded
        .require_readable_core_for_launch()
        .expect_err("malformed middleware must fail require_readable_core_for_launch")
        .to_string();
    assert!(
        err.contains("cannot launch:")
            && err.contains(&core_path.display().to_string())
            && err.contains("rimz config get"),
        "{err}"
    );

    std::fs::write(&core_path, "[middleware]\nlaunch = [\"audit\"]\n").unwrap();
    std::fs::write(&theme_path, "[theme\n").unwrap();
    std::fs::write(&loop_path, "[tasks\n").unwrap();
    let with_broken_siblings = load_lenient_no_fragments(&core_path);
    assert!(
        with_broken_siblings
            .require_readable_core_for_launch()
            .is_ok(),
        "broken theme.toml and loop.toml must not mark core unreadable: {:?}",
        with_broken_siblings.notices.unreadable_files
    );
    assert_eq!(with_broken_siblings.middleware.launch, vec!["audit"]);

    let _ = std::fs::remove_file(&theme_path);
    let _ = std::fs::remove_file(&loop_path);
    std::fs::write(
        &core_path,
        "[middleware]\nlaunch = [\"audit\"]\n[accounts.budget]\nantigravity = \"50/day\"\n",
    )
    .unwrap();
    assert_config_err(
        load_no_fragments(&core_path).expect_err("strict load must refuse semantic error"),
        ExpectedErr::AccountBudget,
    );
    let with_semantic_only = load_lenient_no_fragments(&core_path);
    assert!(
        with_semantic_only
            .require_readable_core_for_launch()
            .is_ok(),
        "semantic-only account budget error must not mark core unreadable: {:?}",
        with_semantic_only.notices.unreadable_files
    );
    assert_eq!(with_semantic_only.middleware.launch, vec!["audit"]);
}

#[test]
fn require_readable_core_uses_loaded_custom_path() {
    let dir = tempdir().unwrap();
    let path = dir.path().join("custom-config.toml");
    std::fs::write(&path, "[middleware\n").unwrap();
    assert_ne!(path, MachineConfig::config_path());

    let loaded = load_lenient_no_fragments(&path);
    match loaded.require_readable_core("launch") {
        Err(ConfigErr::UnreadableCore {
            path: reported,
            action,
            show_strict_hint,
            ..
        }) => {
            assert_eq!(reported, path);
            assert_eq!(action, "launch");
            assert!(show_strict_hint);
        }
        other => panic!(
            "expected UnreadableCore for {}, got {other:?}",
            path.display()
        ),
    }
}

#[test]
fn legacy_roots_core_refusal_omits_config_get_hint() {
    if std::env::var_os("RIMZ_TEST_LEGACY_CORE_HINT_HOME").is_none() {
        let root = tempdir().unwrap();
        let home = root.path().join("rimz-home");
        let xdg_config = root.path().join("xdg-config");
        let xdg_state = root.path().join("xdg-state");
        let xdg_data = root.path().join("xdg-data");
        std::fs::create_dir_all(xdg_config.join("rimz")).unwrap();
        std::fs::write(xdg_config.join("rimz/config.toml"), "").unwrap();
        let output = std::process::Command::new(std::env::current_exe().unwrap())
            .args([
                "--exact",
                "config::tests::legacy_roots_core_refusal_omits_config_get_hint",
                "--nocapture",
            ])
            .env("RIMZ_UNIT_TEST_RIMZ_HOME", &home)
            .env("RIMZ_UNIT_TEST_XDG_CONFIG_HOME", &xdg_config)
            .env("RIMZ_UNIT_TEST_XDG_STATE_HOME", &xdg_state)
            .env("RIMZ_UNIT_TEST_XDG_DATA_HOME", &xdg_data)
            .env("RIMZ_TEST_LEGACY_CORE_HINT_HOME", "1")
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
    let loaded = load_lenient_no_fragments(&core_path);
    let err = loaded
        .require_readable_core_for_launch()
        .expect_err("legacy roots without config.toml must refuse launches")
        .to_string();
    assert!(
        err.contains("cannot launch:") && err.contains("legacy RimZ roots exist"),
        "{err}"
    );
    assert!(
        !err.contains("rimz config get"),
        "legacy-roots refusal must not point at `rimz config get`:\n{err}"
    );
}

#[test]
fn overridden_pack_duplicate_names_do_not_leave_empty_failed_definitions() {
    let home = tempdir().unwrap();
    let source = tempdir().unwrap();
    let write = |root: &Path, rel: &str, text: &str| {
        let path = root.join(rel);
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(path, text).unwrap();
    };
    write(
        source.path(),
        "rimz-packs.toml",
        "[[pack]]\nname = \"crew\"\ndescription = \"Crew\"\npath = \".\"\n",
    );
    write(
        source.path(),
        "agents/a.md",
        "---\nname: coder\ndescription: Pack A\nharness: pi\n---\nA.\n",
    );
    write(
        source.path(),
        "agents/b.md",
        "---\nname: coder\ndescription: Pack B\nharness: pi\n---\nB.\n",
    );
    write(
        source.path(),
        "agents/shared.md",
        "---\ndescription: Pack agent\nharness: pi\n---\nAgent.\n",
    );
    write(
        source.path(),
        "subagents/shared.md",
        "---\ndescription: Pack subagent\nharness: pi\n---\nSubagent.\n",
    );
    crate::packs::install(home.path(), source.path()).unwrap();

    write(
        home.path(),
        "agents/coder.md",
        "---\ndescription: Home coder\nharness: pi\n---\nHome.\n",
    );
    write(
        home.path(),
        "agents/shared.md",
        "---\ndescription: Home shared\nharness: pi\n---\nHome.\n",
    );
    write(
        home.path(),
        "agents/follower.md",
        "---\ndescription: Follower\nextends: crew:coder\n---\nFollow.\n",
    );

    let machine =
        MachineConfig::parse_text(&home.path().join("config.toml"), "", home.path()).unwrap();
    for key in ["crew:coder", "crew:shared"] {
        assert!(
            !machine.notices.failed_definitions.contains_key(key),
            "unexpected failed_definitions entry for {key}: {:?}",
            machine.notices.failed_definitions
        );
        assert_eq!(machine.definition_failure_for(key), None, "{key}");
    }
    assert!(machine.agents.profiles.0.contains_key("coder"));
    assert!(machine.agents.profiles.0.contains_key("shared"));
    assert!(!machine.agents.profiles.0.contains_key("follower"));
    let follower_err = machine
        .definition_failure_for("follower")
        .expect("follower must still fail on duplicate qualified parent");
    assert!(
        follower_err.contains("crew:coder") && follower_err.contains("declared by both"),
        "{follower_err}"
    );
}

#[test]
fn disabled_notifications_stay_off_and_unvalidated_across_strict_and_lenient_loads() {
    let dir = tempdir().expect("tempdir");
    let raw = "[notifications]\nenabled = false\n\n[[notifications.handler]]\nname = \"bad\"\ncommand = \"\"\n";
    let path = write(&dir, raw);
    let theme_path = dir.path().join(THEME_FILE);
    let agents_home = dir.path().join("agents-home");

    let lenient = MachineConfig::load_lenient_from(&path, &agents_home, &BTreeMap::new());
    assert!(!lenient.notifications.enabled);

    let settings = MachineConfig::load_settings_lenient_from(&path, &theme_path);
    assert!(!settings.notifications.enabled);

    let strict = MachineConfig::load_from(&path, &agents_home).expect("strict load");
    assert!(!strict.notifications.enabled);

    let parsed = MachineConfig::parse_text(&path, raw, &agents_home).expect("parse_text");
    assert!(!parsed.notifications.enabled);
}

#[test]
fn idle_compact_typos_fail_parsing_while_legacy_values_return_removed_key() {
    let dir = tempdir().expect("tempdir");
    for raw in [
        "[harness]\nidle_compact = \"auto\"\n",
        "[harness]\nidle_compact = \"always\"\n",
        "[harness]\nidle_compact = \"on\"\n",
        "[harness]\nidle_compact = \"25m\"\n",
        "[harness]\nidle_compact = \"2h\"\n",
        "[harness]\nidle_compact = \"0s\"\n",
        "[harness]\nidle_compact = \"off\"\nidle_compact_after = \"59m\"\n",
    ] {
        let err = load_no_fragments(&write_named(&dir, "config.toml", raw))
            .expect_err("retired idle_compact config must fail");
        match &err {
            ConfigErr::RemovedKey { detail, .. } => {
                assert!(detail.contains("run `rimz setup`"), "{raw:?}: {detail}");
                assert!(
                    err.to_string().starts_with("removed config key in "),
                    "{raw:?}: {err}"
                );
            }
            other => panic!("expected RemovedKey for {raw:?}, got {other:?}"),
        }
    }

    let expected = IdleCompactParseError.to_string();
    for bad in ["100kk", "1M", "banana", "0", "70%"] {
        let raw = format!("[harness]\nidle_compact = \"{bad}\"\n");
        let err = load_no_fragments(&write_named(&dir, "config.toml", &raw))
            .expect_err("typo idle_compact must fail");
        match err {
            ConfigErr::Parse { diagnosis, .. } => {
                assert!(
                    diagnosis.to_string().contains(&expected),
                    "{bad:?}: {diagnosis}"
                );
            }
            other => panic!("expected Parse for typo {bad:?}, got {other:?}"),
        }
    }
}

#[test]
fn reload_settings_lenient_sees_write_within_stamp_ttl_and_clears_core_memo() {
    let dir = tempdir().expect("tempdir");
    let core_path = dir.path().join("config.toml");
    let theme_path = dir.path().join("theme.toml");

    std::fs::write(
        &core_path,
        "[room]\nstyle = \"rimz\"\n[keys]\nkeymap = \"rimz\"\n",
    )
    .expect("write initial config");
    forget_core_memos();

    let initial = MachineConfig::load_settings_lenient_from(&core_path, &theme_path);
    assert_eq!(initial.room_keymap().keymap_name(), Some("rimz"));

    std::fs::write(
        &core_path,
        "[room]\nstyle = \"rimz\"\n[keys]\nkeymap = \"tmux\"\n",
    )
    .expect("overwrite config within stamp ttl");

    let reloaded = MachineConfig::reload_settings_lenient_from(&core_path, &theme_path);
    assert_eq!(
        reloaded.room_keymap().keymap_name(),
        Some("tmux"),
        "reload_settings_lenient_from must observe an out-of-process write immediately within CONFIG_STAMP_TTL"
    );

    let after = MachineConfig::load_settings_lenient_from(&core_path, &theme_path);
    assert_eq!(
        after.room_keymap().keymap_name(),
        Some("tmux"),
        "reload_settings_lenient_from must invalidate CORE_MEMO so subsequent loads see the write too"
    );
}

#[test]
fn load_lenient_then_load_settings_lenient_warns_once_for_invalid_notifications() {
    use std::sync::atomic::{AtomicUsize, Ordering};
    use tracing_subscriber::layer::SubscriberExt;

    struct CountNotificationWarnings(Arc<AtomicUsize>);

    struct MessageFinder {
        matched: bool,
    }

    impl tracing::field::Visit for MessageFinder {
        fn record_debug(&mut self, field: &tracing::field::Field, value: &dyn std::fmt::Debug) {
            if field.name() == "message"
                && format!("{value:?}").contains("per-machine notifications config invalid")
            {
                self.matched = true;
            }
        }
    }

    impl<S: tracing::Subscriber> tracing_subscriber::Layer<S> for CountNotificationWarnings {
        fn on_event(
            &self,
            event: &tracing::Event<'_>,
            _ctx: tracing_subscriber::layer::Context<'_, S>,
        ) {
            let mut finder = MessageFinder { matched: false };
            event.record(&mut finder);
            if finder.matched {
                self.0.fetch_add(1, Ordering::Relaxed);
            }
        }
    }

    let dir = tempdir().expect("tempdir");
    let core_path = dir.path().join("config.toml");
    let theme_path = dir.path().join("theme.toml");
    std::fs::write(&core_path, "[notifications]\ntitle = \"{{bogus}}\"\n")
        .expect("write invalid config");
    set_modified_time(
        &core_path,
        std::time::SystemTime::now() - std::time::Duration::from_secs(5),
    );
    forget_core_memos();

    let count = Arc::new(AtomicUsize::new(0));
    let subscriber =
        tracing_subscriber::registry().with(CountNotificationWarnings(Arc::clone(&count)));
    tracing::subscriber::with_default(subscriber, || {
        let full = MachineConfig::load_lenient_with_memo_in_view(&core_path, dir.path(), false);
        assert_eq!(full.notifications, NotificationsPrefs::default());
        let first_settings = MachineConfig::load_settings_lenient_from(&core_path, &theme_path);
        assert_eq!(first_settings.notifications, NotificationsPrefs::default());
        let second_settings = MachineConfig::load_settings_lenient_from(&core_path, &theme_path);
        assert_eq!(second_settings.notifications, NotificationsPrefs::default());
    });
    assert_eq!(
        count.load(Ordering::Relaxed),
        1,
        "load_lenient followed by cached load_settings_lenient calls must warn once"
    );

    forget_core_memos();
    let settings_only = Arc::new(AtomicUsize::new(0));
    let subscriber =
        tracing_subscriber::registry().with(CountNotificationWarnings(Arc::clone(&settings_only)));
    tracing::subscriber::with_default(subscriber, || {
        let first = MachineConfig::load_settings_lenient_from(&core_path, &theme_path);
        let second = MachineConfig::load_settings_lenient_from(&core_path, &theme_path);
        assert_eq!(first.notifications, NotificationsPrefs::default());
        assert_eq!(second.notifications, NotificationsPrefs::default());
    });
    assert_eq!(
        settings_only.load(Ordering::Relaxed),
        1,
        "repeated load_settings_lenient calls on unchanged config must warn once"
    );
}

#[test]
fn load_lenient_fresh_core_observes_write_within_stamp_ttl_and_updates_generation() {
    use crate::testkit::host_pass::{Counter, thread_counters};

    if std::env::var_os("RIMZ_TEST_FRESH_CORE_HOME").is_none() {
        let home = tempdir().expect("tempdir");
        let output = std::process::Command::new(std::env::current_exe().unwrap())
            .args([
                "--exact",
                "config::tests::load_lenient_fresh_core_observes_write_within_stamp_ttl_and_updates_generation",
                "--nocapture",
            ])
            .env("RIMZ_UNIT_TEST_RIMZ_HOME", home.path())
            .env("RIMZ_TEST_FRESH_CORE_HOME", "1")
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

    let config_path = MachineConfig::config_path();
    std::fs::create_dir_all(config_path.parent().expect("config parent"))
        .expect("create rimz_home");
    std::fs::write(&config_path, "[remote_control]\nclaude = false\n")
        .expect("write initial config");
    set_modified_time(
        &config_path,
        std::time::SystemTime::now() - std::time::Duration::from_secs(5),
    );
    forget_core_memos();

    let initial = MachineConfig::load_lenient();
    assert!(!initial.remote_control.enabled_for("claude"));
    let gen_before = MachineConfig::load_stamp_generation();

    let counts = thread_counters();
    counts.reset();
    let unchanged = MachineConfig::load_lenient_fresh_core();
    assert!(Arc::ptr_eq(&initial, &unchanged));
    assert_eq!(
        counts.get(Counter::EnvSnapshot),
        0,
        "unchanged fresh-core hit within TTL must not snapshot the environment"
    );

    std::fs::write(&config_path, "[remote_control]\nclaude = true\n")
        .expect("overwrite config within stamp ttl");

    let reloaded = MachineConfig::load_lenient_fresh_core();
    assert!(
        reloaded.remote_control.enabled_for("claude"),
        "load_lenient_fresh_core must observe an out-of-process write within CONFIG_STAMP_TTL"
    );
    let gen_after = MachineConfig::load_stamp_generation();
    assert_ne!(
        gen_after, gen_before,
        "load_stamp_generation must advance after an out-of-process core write"
    );
    assert!(
        MachineConfig::load_settings_lenient()
            .remote_control
            .enabled_for("claude"),
        "load_lenient_fresh_core must refresh CORE_MEMO for subsequent settings loads"
    );
    assert!(
        MachineConfig::load_lenient()
            .remote_control
            .enabled_for("claude"),
        "load_lenient_fresh_core must refresh LOAD_MEMO for subsequent full loads"
    );
}

#[test]
fn settings_then_full_lenient_and_broken_machine_files_warn_once() {
    use std::sync::atomic::{AtomicUsize, Ordering};
    use tracing_subscriber::layer::SubscriberExt;

    struct CountConfigWarnings {
        needle: &'static str,
        count: Arc<AtomicUsize>,
    }

    struct MessageFinder {
        needle: &'static str,
        matched: bool,
    }

    impl tracing::field::Visit for MessageFinder {
        fn record_debug(&mut self, field: &tracing::field::Field, value: &dyn std::fmt::Debug) {
            if field.name() == "message" && format!("{value:?}").contains(self.needle) {
                self.matched = true;
            }
        }
    }

    impl<S: tracing::Subscriber> tracing_subscriber::Layer<S> for CountConfigWarnings {
        fn on_event(
            &self,
            event: &tracing::Event<'_>,
            _ctx: tracing_subscriber::layer::Context<'_, S>,
        ) {
            let mut finder = MessageFinder {
                needle: self.needle,
                matched: false,
            };
            event.record(&mut finder);
            if finder.matched {
                self.count.fetch_add(1, Ordering::Relaxed);
            }
        }
    }

    for (label, text, needle, expect_unreadable, expect_unknown_key) in [
        (
            "syntax-error",
            "[broken\n",
            "per-machine config unreadable; using built-in defaults for this file",
            true,
            false,
        ),
        (
            "invalid-notifications-with-unknown-key",
            "mystery_key = 1\n[notifications]\ntitle = \"{{bogus}}\"\n",
            "per-machine notifications config invalid; using built-in defaults",
            false,
            true,
        ),
    ] {
        let dir = tempdir().expect("tempdir");
        let core_path = dir.path().join("config.toml");
        let theme_path = dir.path().join("theme.toml");
        std::fs::write(&core_path, text).expect("write config");
        set_modified_time(
            &core_path,
            std::time::SystemTime::now() - std::time::Duration::from_secs(5),
        );
        forget_core_memos();

        let count = Arc::new(AtomicUsize::new(0));
        let subscriber = tracing_subscriber::registry().with(CountConfigWarnings {
            needle,
            count: Arc::clone(&count),
        });
        let _ = recover_parsed(
            &core_path,
            parse_core_text_collecting,
            &mut ConfigNotices::default(),
        );
        tracing::subscriber::with_default(subscriber, || {
            let _ = MachineConfig::load_settings_lenient_from(&core_path, &theme_path);
            let full = MachineConfig::load_lenient_with_memo_in_view(&core_path, dir.path(), false);
            assert_eq!(
                full.notices.unreadable_core_path.is_some(),
                expect_unreadable,
                "{label}: unreadable_core_path"
            );
            assert_eq!(
                full.notices.unreadable_files.contains_key(&core_path),
                expect_unreadable,
                "{label}: unreadable_files"
            );
            assert_eq!(
                full.notices
                    .unknown_keys
                    .iter()
                    .any(|key| key.key == "mystery_key"),
                expect_unknown_key,
                "{label}: unknown_keys"
            );
            let _ = MachineConfig::load_lenient_with_sources_from(&core_path, dir.path());
            let files = MachineConfigFiles::from_paths(&core_path, dir.path());
            let broken = broken_machine_files_in(&files);
            assert!(
                !broken.is_empty(),
                "{label}: broken_machine_files_in must still report the config error"
            );
        });
        assert_eq!(
            count.load(Ordering::Relaxed),
            1,
            "{label}: load_settings_lenient -> load_lenient -> load_lenient_with_sources_from -> broken_machine_files_in must warn once"
        );
    }

    for (label, file_name) in [("broken-theme", THEME_FILE), ("broken-loop", LOOP_FILE)] {
        let dir = tempdir().expect("tempdir");
        let core_path = dir.path().join("config.toml");
        let theme_path = dir.path().join(THEME_FILE);
        let target_path = dir.path().join(file_name);
        std::fs::write(&core_path, "[mux]\ndefault = \"zellij\"\n").expect("write core");
        std::fs::write(&target_path, "[broken\n").expect("write broken file");
        set_modified_time(
            &target_path,
            std::time::SystemTime::now() - std::time::Duration::from_secs(5),
        );
        forget_core_memos();
        forget_theme_memos();
        forget_loop_memos();

        let count = Arc::new(AtomicUsize::new(0));
        let subscriber = tracing_subscriber::registry().with(CountConfigWarnings {
            needle: "per-machine config unreadable; using built-in defaults for this file",
            count: Arc::clone(&count),
        });
        tracing::subscriber::with_default(subscriber, || {
            let _ = MachineConfig::load_settings_lenient_from(&core_path, &theme_path);
            let full = MachineConfig::load_lenient_with_memo_in_view(&core_path, dir.path(), false);
            assert!(
                full.notices.unreadable_files.contains_key(&target_path),
                "{label}: unreadable_files must record {file_name}"
            );
            let (review, _) = MachineConfig::load_lenient_with_sources_from(&core_path, dir.path());
            assert!(
                review.notices.unreadable_files.contains_key(&target_path),
                "{label}: trust-review load must still record unreadable_files"
            );
            let files = MachineConfigFiles::from_paths(&core_path, dir.path());
            let broken = broken_machine_files_in(&files);
            assert!(
                !broken.is_empty(),
                "{label}: broken_machine_files_in must still report {file_name}"
            );
            assert_eq!(
                count.load(Ordering::Relaxed),
                1,
                "{label}: repeated lenient loads of unchanged {file_name} must warn once"
            );

            std::fs::write(&target_path, "[still_broken_longer\n").expect("rewrite broken file");
            let _ = MachineConfig::load_lenient_with_sources_from(&core_path, dir.path());
        });
        assert_eq!(
            count.load(Ordering::Relaxed),
            2,
            "{label}: a modified broken {file_name} must warn again once"
        );
    }
}
