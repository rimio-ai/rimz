use super::*;
use crate::config::MachineConfigFileKind as Kind;

#[test]
fn get_refuses_a_broken_theme_even_for_core_keys() {
    let dir = tempfile::tempdir().unwrap();
    let files = MachineConfigFiles::from_paths(
        dir.path().join("config.toml"),
        dir.path().join("definitions"),
    );
    let path = files.path(Kind::Theme);
    std::fs::write(&path, "[tokens").unwrap();
    let editor = ConfigEditor::new(files);

    for key in [None, Some("sidebar.focus_key")] {
        let error = editor.get(key).expect_err("get must refuse a broken theme");
        let ConfigEditErr::Load { source } = error else {
            panic!("expected a config load error, got {error:?}");
        };
        let crate::config::ConfigErr::Parse {
            path: error_path, ..
        } = &*source
        else {
            panic!("expected a theme parse error, got {source:?}");
        };
        assert_eq!(error_path, &path);
    }
}

#[test]
fn mux_status_bar_round_trips_with_config_set_and_get() {
    let dir = tempfile::tempdir().unwrap();
    let editor = ConfigEditor::new(MachineConfigFiles::from_paths(
        dir.path().join("config.toml"),
        dir.path().join("definitions"),
    ));
    for key in ["mux.default", "mux.status_bar"] {
        assert!(
            matches!(editor.get(Some(key)), Err(ConfigEditErr::UnsetKey { .. })),
            "{key}"
        );
    }
    for value in ["on", "compact", "off"] {
        let result = editor.set("mux.status_bar", value);
        assert!(result.is_ok(), "status mode must be editable: {result:?}");
        assert_eq!(
            editor.get(Some("mux.status_bar")).unwrap().as_str(),
            Some(value)
        );
    }
    assert!(editor.set("mux.status_bar", "typo").is_err());
}

#[test]
fn display_popup_leaf_round_trips_and_the_table_is_refused() {
    let dir = tempfile::tempdir().unwrap();
    let editor = ConfigEditor::new(MachineConfigFiles::from_paths(
        dir.path().join("config.toml"),
        dir.path().join("definitions"),
    ));
    editor.set("theme.display.popup.max_cols", "120").unwrap();
    assert_eq!(
        editor
            .get(Some("theme.display.popup.max_cols"))
            .unwrap()
            .as_integer(),
        Some(120)
    );
    assert!(
        matches!(
            editor.set("theme.display.popup", "{ max_cols = 120 }"),
            Err(ConfigEditErr::UnknownKey { .. })
        ),
        "the whole table is refused as its sibling sub-tables are"
    );
}

#[test]
fn room_style_round_trips_with_config_set_and_get() {
    let dir = tempfile::tempdir().unwrap();
    let editor = ConfigEditor::new(MachineConfigFiles::from_paths(
        dir.path().join("config.toml"),
        dir.path().join("definitions"),
    ));
    let default = editor.get(Some("room.style"));
    assert!(default.is_ok(), "room.style must be readable: {default:?}");
    assert_eq!(default.unwrap().as_str(), Some("native"));
    for value in ["rimz", "native"] {
        editor.set("room.style", value).unwrap();
        assert_eq!(
            editor.get(Some("room.style")).unwrap().as_str(),
            Some(value)
        );
    }
    assert!(editor.set("room.style", "unknown").is_err());
}

#[test]
fn auto_redeem_keys_round_trip_with_config_set_and_get() {
    let dir = tempfile::tempdir().unwrap();
    let editor = ConfigEditor::new(MachineConfigFiles::from_paths(
        dir.path().join("config.toml"),
        dir.path().join("definitions"),
    ));
    for table in ["harness.auto_redeem", "harness.auto_redeem.codex"] {
        for (leaf, values, typo) in [
            ("level", &["paced", "gain", "rescue"][..], "always"),
            (
                "spend_order",
                &["resets_first", "credits_first"][..],
                "typo",
            ),
            ("min_gain", &["4h", "3d"][..], "1w"),
        ] {
            let key = format!("{table}.{leaf}");
            for value in values {
                let result = editor.set(&key, value);
                assert!(result.is_ok(), "{key} = {value}: {result:?}");
                assert_eq!(editor.get(Some(&key)).unwrap().as_str(), Some(*value));
            }
            assert!(editor.set(&key, typo).is_err(), "{key} = {typo}");
        }
    }
    for key in [
        "harness.auto_redeem.cladue.level",
        "harness.auto_redeem.codex.bogus",
        "resume.auto_redeem",
    ] {
        let err = editor.set(key, "gain").unwrap_err().to_string();
        assert!(err.contains(key), "{err}");
    }
    let template = Kind::Core.template();
    for line in [
        "# level = \"rescue\"",
        "# min_gain = \"72h\"",
        "# spend_order = \"credits_first\"",
    ] {
        assert!(template.contains(line), "{line}");
    }
}

#[test]
fn keymap_scalars_round_trip_but_binding_containers_refuse_config_set() {
    let dir = tempfile::tempdir().unwrap();
    let editor = ConfigEditor::new(MachineConfigFiles::from_paths(
        dir.path().join("config.toml"),
        dir.path().join("definitions"),
    ));
    let result = editor.get(Some("keys.keymap"));
    assert!(result.is_ok(), "keys.keymap must be readable: {result:?}");
    assert_eq!(result.unwrap().as_str(), Some("rimz"));
    assert!(
        matches!(
            editor.get(Some("keys.prefix")),
            Err(ConfigEditErr::UnsetKey { .. })
        ),
        "an unset prefix takes the keymap's own default"
    );
    for (key, value) in [
        ("keys.keymap", "tmux"),
        ("keys.keymap", "zellij"),
        ("keys.keymap", "vim"),
        ("keys.keymap", "rimz"),
        ("keys.prefix", "Ctrl+a"),
    ] {
        editor.set(key, value).unwrap();
        assert_eq!(editor.get(Some(key)).unwrap().as_str(), Some(value));
    }
    for (key, value) in [
        ("keys.keymap", "unknown"),
        ("keys.keymap", "42"),
        ("keys.prefix", "p"),
        ("keys.prefix", "Esc"),
        ("keys.prefix", "Ctrl+m"),
        ("keys.prefix", "Alt+Space"),
        ("keys.prefix", "42"),
        ("keys.prefix", "Alt+Left"),
    ] {
        assert!(editor.set(key, value).is_err(), "{key} accepted {value}");
    }
    let refusal = editor
        .set("keys.keymap", "unknown")
        .unwrap_err()
        .to_string();
    assert!(
        refusal.contains("keys.keymap must be rimz, tmux, zellij, or vim"),
        "{refusal}"
    );
    for key in [
        "keys.bind",
        "keys.bind.normal",
        "keys.bind.prefix",
        "keys.bind.resize",
        "keys.bind.move",
        "keys.bind.pane",
        "keys.bind.tab",
        "keys.bind.normal.Alt+x",
        "keys.sidebar",
        "keys.sidebar.j",
    ] {
        assert!(
            matches!(
                editor.set(key, "none"),
                Err(ConfigEditErr::UnknownKey { .. })
            ),
            "{key}"
        );
    }
}

#[test]
fn model_aliases_round_trip_with_config_set() {
    let dir = tempfile::tempdir().unwrap();
    let editor = ConfigEditor::new(MachineConfigFiles::from_paths(
        dir.path().join("config.toml"),
        dir.path().join("definitions"),
    ));
    for (alias, id) in [("sol", "gpt-6.1-sol"), ("custom", "123")] {
        let key = format!("models.codex.{alias}.id");
        editor.set(&key, id).unwrap();
        assert_eq!(editor.get(Some(&key)).unwrap().as_str(), Some(id));
    }
    assert!(editor.set("models.codex.sol.id", "").is_err());
    assert!(editor.set("models.typo.sol.id", "id").is_err());
    let old_form = editor
        .set("models.codex.sol", "gpt-6.1-sol")
        .unwrap_err()
        .to_string();
    assert!(
        old_form.contains("old string form") && old_form.contains("sol = { id = \"gpt-6.1-sol\" }"),
        "{old_form}"
    );
    assert_eq!(
        editor.get(Some("models.codex.sol.id")).unwrap().as_str(),
        Some("gpt-6.1-sol")
    );

    editor
        .set(
            "models.antigravity.xenon",
            r#"{ id = "gemini-xenon", effort = "high" }"#,
        )
        .unwrap();
    assert_eq!(
        editor
            .get(Some("models.antigravity.xenon.id"))
            .unwrap()
            .as_str(),
        Some("gemini-xenon")
    );
    assert_eq!(
        editor
            .get(Some("models.antigravity.xenon.effort"))
            .unwrap()
            .as_str(),
        Some("high")
    );

    editor
        .set("models.antigravity.xenon.effort", "false")
        .unwrap();
    assert_eq!(
        editor
            .get(Some("models.antigravity.xenon.effort"))
            .unwrap()
            .as_bool(),
        Some(false)
    );
    assert!(
        editor
            .set("models.antigravity.xenon.effort", "true")
            .is_err()
    );

    for quoted in ["\"xenon[1m]\"", "'xenon[1m]'"] {
        let err = editor
            .set(&format!("models.antigravity.{quoted}.effort"), "low")
            .unwrap_err()
            .to_string();
        assert!(
            err.contains("quote mark") && err.contains("`models.antigravity.xenon[1m]`"),
            "{err}"
        );
    }
    editor
        .set("models.antigravity.xenon[1m].effort", "low")
        .unwrap();
    editor.unset("models.antigravity.xenon[1m].effort").unwrap();

    editor.unset("models.antigravity.xenon.effort").unwrap();
    assert!(matches!(
        editor.get(Some("models.antigravity.xenon.effort")),
        Err(ConfigEditErr::UnsetKey { .. })
    ));
    assert_eq!(
        editor
            .get(Some("models.antigravity.xenon.id"))
            .unwrap()
            .as_str(),
        Some("gemini-xenon")
    );

    editor.unset("models.antigravity.xenon.id").unwrap();
    assert!(matches!(
        editor.get(Some("models.antigravity.xenon")),
        Err(ConfigEditErr::UnsetKey { .. })
    ));

    editor
        .set("models", r#"{ codex = { sol = { id = "gpt-6.2-sol" } } }"#)
        .unwrap();
    assert_eq!(
        editor.get(Some("models.codex.sol.id")).unwrap().as_str(),
        Some("gpt-6.2-sol")
    );
    editor.unset("models").unwrap();
    assert!(matches!(
        editor.get(Some("models.codex.sol.id")),
        Err(ConfigEditErr::UnsetKey { .. })
    ));
    assert_eq!(
        editor
            .get(Some("models.codex.sol"))
            .unwrap()
            .render_text()
            .unwrap(),
        "sol = { tier = \"junior\", effort = \"xhigh\" }  # follows the newest sol\n"
    );
}

#[test]
fn model_tier_list_can_be_rebound_with_config_set() {
    let dir = tempfile::tempdir().unwrap();
    let editor = ConfigEditor::new(MachineConfigFiles::from_paths(
        dir.path().join("config.toml"),
        dir.path().join("definitions"),
    ));
    editor.set("tiers.junior", "[\"sonnet\", \"sol\"]").unwrap();
    editor.set("tiers.routing", "off").unwrap();
    assert_eq!(
        editor
            .get(Some("tiers.junior"))
            .unwrap()
            .as_array()
            .unwrap()
            .iter()
            .map(|value| value.as_str().unwrap())
            .collect::<Vec<_>>(),
        ["sonnet", "sol"]
    );
    assert_eq!(
        editor.get(Some("tiers.routing")).unwrap().as_str(),
        Some("off")
    );
    assert!(editor.set("tiers.routing", "invalid").is_err());
}

#[test]
fn model_tier_list_edit_keeps_the_unwritten_tier_defaults() {
    let dir = tempfile::tempdir().unwrap();
    let editor = ConfigEditor::new(MachineConfigFiles::from_paths(
        dir.path().join("config.toml"),
        dir.path().join("definitions"),
    ));
    editor.set("tiers.senior", "[]").unwrap();
    assert_eq!(
        editor
            .get(Some("tiers.senior"))
            .unwrap()
            .as_array()
            .unwrap()
            .len(),
        0
    );
    assert_eq!(
        editor.get(Some("tiers.principal")).unwrap()[0].as_str(),
        Some("fable")
    );
}

#[test]
fn tier_display_is_retired_and_model_tiers_round_trip_and_merge() {
    let dir = tempfile::tempdir().unwrap();
    let editor = ConfigEditor::new(MachineConfigFiles::from_paths(
        dir.path().join("config.toml"),
        dir.path().join("definitions"),
    ));
    assert!(
        editor
            .get(Some("tiers"))
            .unwrap()
            .as_table()
            .unwrap()
            .get("display")
            .is_none()
    );
    for (key, expected) in [
        ("tiers.display", "[models.<kind>]"),
        ("tiers.display.argon", "models.antigravity.argon.tier"),
        (
            "tiers.display.gemini-4-neon",
            "models.antigravity.neon.tier",
        ),
        (
            "tiers.display.deepseek-v4.1-flash",
            r#""deepseek-v4.1-flash" = { tier = "<tier>" }"#,
        ),
    ] {
        let err = editor.set(key, "principal").unwrap_err();
        assert!(matches!(err, ConfigEditErr::UnknownKey { .. }), "{err:?}");
        let message = err.to_string();
        assert!(
            message.contains("retired") && message.contains(expected),
            "{key}: expected {expected:?} in {message}"
        );
    }

    let set_receipt = editor
        .set("models.antigravity.argon.tier", "principal")
        .unwrap();
    assert_eq!(
        set_receipt,
        "set models.antigravity.argon.tier = \"principal\"  (was \"senior\", the default)"
    );
    assert_eq!(
        editor
            .get(Some("models.antigravity.argon.tier"))
            .unwrap()
            .as_str(),
        Some("principal")
    );

    let err = editor
        .set("models.antigravity.argon.tier", "principle")
        .unwrap_err()
        .to_string();
    assert!(
        err.contains("models.antigravity.argon.tier") && err.contains("principal"),
        "expected key path and suggestion in {err}"
    );
    assert!(editor.set("models.antigravity.argon.tier", "123").is_err());

    assert!(matches!(
        editor.get(Some("models.agy")),
        Err(ConfigEditErr::UnknownKey { .. })
    ));
    let agy_err = editor
        .set("models.agy.foo.bar", "high")
        .unwrap_err()
        .to_string();
    assert!(!agy_err.contains("[models.agy]"), "err: {agy_err}");

    for err in [
        editor
            .set("models.opencode.deepseek-v4.1-flash.tier", "junior")
            .unwrap_err(),
        editor
            .unset("models.opencode.deepseek-v4.1-flash.tier")
            .unwrap_err(),
        editor
            .get(Some("models.opencode.deepseek-v4.1-flash.tier"))
            .unwrap_err(),
    ] {
        assert!(matches!(err, ConfigEditErr::UnknownKey { .. }), "{err:?}");
        let message = err.to_string();
        assert!(
            message.contains("id")
                && message.contains("tier")
                && message.contains("effort")
                && message.contains("max-effort")
                && message.contains("dot")
                && message.contains("[models.opencode]"),
            "a dotted model key should name the four fields and file form: {message}"
        );
    }

    let unset_receipt = editor.unset("models.antigravity.argon.tier").unwrap();
    assert_eq!(
        unset_receipt,
        "unset models.antigravity.argon.tier  (was \"principal\"; default \"senior\")"
    );
    assert_eq!(
        editor
            .get(Some("models.antigravity.argon.tier"))
            .unwrap()
            .as_str(),
        Some("senior")
    );
    let argon_line = editor
        .get(Some("models.antigravity.argon"))
        .unwrap()
        .render_text()
        .unwrap();
    assert!(!argon_line.contains("# yours"), "{argon_line}");
    let loaded = MachineConfig::load_from(
        &dir.path().join("config.toml"),
        &dir.path().join("definitions"),
    )
    .unwrap();
    assert!(loaded.models().user_entry("antigravity", "argon").is_none());

    std::fs::write(
        dir.path().join("config.toml"),
        "[models.opencode]\n\"deepseek-v4.1-flash\" = { tier = \"junior\" }\n",
    )
    .unwrap();
    let merged = editor.merge_defaults().unwrap();
    assert!(
        merged.files[0].skipped.is_empty(),
        "dotted model key must merge cleanly: {:?}",
        merged.files[0].skipped
    );
    assert_eq!(
        editor
            .get(Some("models.opencode"))
            .unwrap()
            .get("deepseek-v4.1-flash")
            .and_then(|entry| entry.get("tier"))
            .and_then(toml::Value::as_str),
        Some("junior"),
        "dotted model key must survive merge_defaults"
    );
}

fn path_only_test_files() -> MachineConfigFiles {
    MachineConfigFiles::from_paths("/tmp/rimz/config.toml", "/tmp/rimz/agents-home")
}

#[test]
fn explicit_file_registry_preserves_path_and_template_order() {
    let files = path_only_test_files();
    let ordered = files.ordered();
    assert_eq!(
        ordered
            .each_ref()
            .map(|file| file.path().file_name().unwrap().to_owned()),
        ["config.toml", "theme.toml", "loop.toml"].map(std::ffi::OsString::from)
    );
    assert_eq!(ordered[0].template(), Kind::Core.template());
    assert_eq!(ordered[1].template(), Kind::Theme.template());
    assert_eq!(ordered[2].template(), MachineConfig::template_loop());
}

#[test]
fn config_editor_non_force_defaults_fill_the_gaps_beside_an_existing_file() {
    let dir = tempfile::tempdir().expect("tempdir");
    let files = MachineConfigFiles::from_paths(
        dir.path().join("config.toml"),
        dir.path().join("agents-home"),
    );
    let editor = ConfigEditor::new(files);
    let existing = editor.files().ordered()[2].path().to_path_buf();
    let kept = "# existing loop config\n[tasks]\n";
    std::fs::write(&existing, kept).expect("write loop config");

    assert!(editor.write_defaults(false).expect("write defaults"));
    for file in editor.files().ordered() {
        assert!(
            file.path().exists(),
            "{} was not written",
            file.path().display()
        );
    }
    assert_eq!(
        std::fs::read_to_string(&existing).expect("read kept file"),
        kept,
        "an existing file must survive the bootstrap untouched"
    );

    assert!(
        !editor.write_defaults(false).expect("write defaults again"),
        "a complete set writes nothing"
    );
}

#[test]
fn non_force_defaults_preserve_a_dangling_symlink() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("config.toml");
    let target = dir.path().join("missing.toml");
    std::os::unix::fs::symlink(&target, &path).unwrap();
    let editor = ConfigEditor::new(MachineConfigFiles::from_paths(
        &path,
        dir.path().join("agents-home"),
    ));
    editor.write_defaults(false).unwrap();
    assert_eq!(std::fs::read_link(&path).unwrap(), target);
    assert!(!target.exists());
}

#[test]
fn dangling_core_refuses_account_inheritance_but_allows_a_default_pin() {
    if std::env::var_os("RIMZ_TEST_DANGLING_CORE").is_none() {
        let home = tempfile::tempdir().unwrap();
        let output = std::process::Command::new(std::env::current_exe().unwrap())
            .args(["--exact", "config::edit::tests::dangling_core_refuses_account_inheritance_but_allows_a_default_pin", "--nocapture"])
            .env("RIMZ_UNIT_TEST_RIMZ_HOME", home.path())
            .env("RIMZ_TEST_DANGLING_CORE", "1")
            .output().unwrap();
        assert!(
            output.status.success(),
            "{}",
            String::from_utf8_lossy(&output.stderr)
        );
        return;
    }
    let path = MachineConfig::config_path();
    std::os::unix::fs::symlink(path.with_file_name("missing.toml"), &path).unwrap();
    ConfigEditor::machine().write_defaults(false).unwrap();
    let machine = MachineConfig::load_lenient();
    assert!(
        machine.notices.unreadable_files.contains_key(&path),
        "a dangling core must be recorded as unreadable"
    );
    assert!(machine.require_readable_core("select an account").is_err());
    let root = tempfile::tempdir().unwrap();
    let kind = crate::ids::AgentKind::new_unchecked("claude");
    let following =
        crate::agents::resolve_room_accounts(&Default::default(), root.path(), &machine);
    assert!(following.login(&kind, &machine.accounts).is_err());
    let pins = [(kind.clone(), crate::ids::LoginName::default_login())].into();
    let pinned = crate::agents::resolve_room_accounts(&pins, root.path(), &machine);
    assert!(
        pinned
            .login(&kind, &machine.accounts)
            .unwrap()
            .name()
            .is_default()
    );
}

#[test]
fn non_force_defaults_report_metadata_errors() {
    let dir = tempfile::tempdir().unwrap();
    let parent = dir.path().join("not-a-directory");
    std::fs::write(&parent, "occupied").unwrap();
    let editor = ConfigEditor::new(MachineConfigFiles::from_paths(
        parent.join("config.toml"),
        dir.path().join("definitions"),
    ));
    assert!(
        editor.write_defaults(false).is_err(),
        "an unreadable path must not silently count as an existing config"
    );
}

#[test]
fn set_classifies_a_duplicate_key_in_the_existing_file() {
    let dir = tempfile::tempdir().expect("tempdir");
    let path = dir.path().join("config.toml");
    std::fs::write(
        &path,
        "[resume]\nauto_continue = false\nauto_continue = true\n",
    )
    .expect("write duplicate config");
    let editor = ConfigEditor::new(MachineConfigFiles::from_paths(
        &path,
        dir.path().join("agents-home"),
    ));

    let error = editor
        .set("remote_control.claude", "true")
        .expect_err("duplicate key blocks editing");

    match error {
        ConfigEditErr::DocumentParse {
            path: error_path,
            diagnosis,
        } => {
            assert_eq!(error_path, path);
            assert_eq!(diagnosis.line(), Some(3));
            assert_eq!(
                diagnosis.problem(),
                "`auto_continue` is defined more than once in the same table"
            );
            assert_eq!(
                diagnosis.fix(),
                format!(
                    "remove the extra `auto_continue` at {}:3, then re-run",
                    path.display()
                )
            );
        }
        other => panic!("expected document parse error, got {other:?}"),
    }
}

const LEGACY_SET_KEYS: &[&str] = &[
    "agents.worktree.dir",
    "agents.worktree.base",
    "agents.worktree.hooks.created",
    "agents.worktree.hooks.removed",
    "agents.placement",
    "harness.smart_compact",
    "harness.auto_compact",
    "harness.flip_compact",
    "harness.compact_instruction",
    "harness.idle_compact",
    "harness.budget",
    "timezone",
    "resume.on_rebirth",
    "resume.max",
    "resume.auto_continue",
    "resume.auto_continue_backoff_secs",
    "resume.auto_continue_max_retries",
    "resume.auto_continue_text",
    "harness.auto_redeem.level",
    "harness.auto_redeem.spend_order",
    "harness.auto_redeem.min_gain",
    "remote_control.claude",
    "remote_control.codex",
    "notifications.enabled",
    "notifications.triggers",
    "notifications.desktop",
    "notifications.sound",
    "notifications.suppress_focused",
    "notifications.debounce_ms",
    "notifications.coalesce_ms",
    "notifications.remind_secs",
    "notifications.title",
    "notifications.body",
    "notifications.command",
    "theme.style",
    "theme.display.refresh_ms",
    "theme.display.pixel",
    "theme.display.max_provider_blocks",
    "theme.display.provider_tabs",
    "theme.display.provider_list",
    "theme.display.max_cols",
    "theme.display.scrollbar",
    "theme.display.card_density",
    "theme.display.stale_after_secs",
    "theme.display.context_meter.log_scale",
    "theme.display.context_meter.green",
    "theme.display.context_meter.yellow",
    "theme.display.context_meter.amber",
    "theme.display.context_meter.red",
    "theme.display.budget_bar.yellow",
    "theme.display.budget_bar.amber",
    "theme.display.budget_bar.red",
    "theme.display.budget_bar.burn_rate.green",
    "theme.display.budget_bar.burn_rate.deep_green",
    "theme.display.budget_bar.burn_rate.yellow",
    "theme.display.budget_bar.burn_rate.amber",
    "theme.display.budget_bar.burn_rate.red",
    "theme.display.highlight_steps.band",
    "theme.display.highlight_steps.wash",
    "theme.display.highlight_steps.indexed",
    "sidebar.focus_key",
    "sidebar.zoom_key",
    "sidebar.spend_window",
    "sidebar.afk_after_secs",
    "agents.attention.active_grace_secs",
    "agents.attention.stalled_after_secs",
    "agents.attention.stage_stalled_after_secs",
    "agents.attention.tool_repeat_warn_after",
    "agents.attention.tool_repeat_attention_after",
    "agents.attention.inactive_after_secs",
    "agents.attention.archive_after_secs",
    "theme.pets.enabled",
    "theme.pets.pet",
    "theme.pets.glyphs",
    "theme.pets.cell_aspect",
    "theme.pets.voice",
    "loop.tasks",
    "theme.animations.unread",
    "theme.glyphs.set",
    "theme.colors.primary.background",
    "theme.colors.primary.foreground",
    "theme.colors.normal.black",
    "theme.colors.normal.red",
    "theme.colors.normal.green",
    "theme.colors.normal.yellow",
    "theme.colors.normal.blue",
    "theme.colors.normal.magenta",
    "theme.colors.normal.cyan",
    "theme.colors.normal.white",
    "theme.colors.bright.black",
    "theme.colors.bright.red",
    "theme.colors.bright.green",
    "theme.colors.bright.yellow",
    "theme.colors.bright.blue",
    "theme.colors.bright.magenta",
    "theme.colors.bright.cyan",
    "theme.colors.bright.white",
    "theme.colors.selection.background",
    "theme.colors.selection.text",
    "theme.mode",
    "theme.scheme",
    "theme.good",
    "theme.warn",
    "theme.caution",
    "theme.alarm",
    "theme.accent",
    "theme.cool",
    "theme.meta",
    "theme.body",
    "theme.muted",
    "theme.faint",
    "theme.rule",
    "theme.selection",
    "theme.selection_bg",
    "zellij.mouse_mode",
    "zellij.mouse_click_through",
    "zellij.advanced_mouse_actions",
    "zellij.mouse_hover_effects",
    "zellij.focus_follows_mouse",
    "zellij.pane_frames",
    "zellij.on_force_close",
    "zellij.scroll_buffer_size",
    "zellij.show_startup_tips",
    "zellij.show_release_notes",
    "zellij.copy_clipboard",
    "zellij.copy_on_select",
    "zellij.support_kitty_keyboard_protocol",
    "zellij.osc8_hyperlinks",
    "zellij.session_serialization",
    "mux.status_bar",
    "tmux.mouse",
    "tmux.focus_events",
    "tmux.history_limit",
    "tmux.allow_passthrough",
    "tmux.set_clipboard",
    "tmux.extended_keys",
    "tmux.extended_keys_format",
    "tmux.escape_time_ms",
    "tmux.renumber_windows",
    "tmux.aggressive_resize",
    "tmux.pane_border_status",
    "tmux.pane_border_lines",
];

#[test]
fn tmux_border_modes_are_editable() {
    let dir = tempfile::tempdir().unwrap();
    let editor = ConfigEditor::new(MachineConfigFiles::from_paths(
        dir.path().join("config.toml"),
        dir.path().join("agents"),
    ));
    let results = ["top", "bottom", "off", "inherit"]
        .map(|mode| editor.set("tmux.pane_border_status", mode).is_ok());
    assert_eq!(results, [true; 4]);
}

#[test]
fn validates_config_key_read_and_write_surfaces() {
    let dir = tempfile::tempdir().unwrap();
    let files =
        MachineConfigFiles::from_paths(dir.path().join("config.toml"), dir.path().join("agents"));
    let editor = ConfigEditor::new(files);
    editor.set("throttle.stagger", "30s").unwrap();
    let written: toml::Value =
        toml::from_str(&std::fs::read_to_string(dir.path().join("config.toml")).unwrap()).unwrap();
    assert_eq!(written["throttle"]["stagger"].as_str(), Some("30s"));
    assert!(!dir.path().join("loop.toml").exists());

    for key in [
        "theme.display.max_cols",
        "theme.display.pixel",
        "theme.display.context_meter.log_scale",
        "theme.display.budget_bar.burn_rate.red",
        "accounts.usage_limit_usd.codex",
        "accounts.budget.claude",
        "agents.commands.vim",
        "agents.startup-relaunches",
        "agents.startup-relaunch-wait",
        "loop.tasks.watch.agent",
        "loop.default-timeout",
        "throttle.stagger",
        "throttle.max-parallel-agents",
        "loop.tasks.watch.prompt",
        "loop.tasks.watch.check",
        "loop.tasks.watch.on",
        "loop.tasks.watch.deadline",
        "loop.tasks.watch.wait.kind",
        "theme.providers.claude.color",
        "theme.pets.enabled",
        "theme.pets.pet",
        "theme.pets.glyphs",
        "theme.pets.cell_aspect",
        "theme.pets.voice",
        "theme.mode",
        "theme.scheme",
        "theme.caution",
        "timezone",
        "sidebar.focus_key",
        "sidebar.zoom_key",
        "sidebar.spend_window",
        "sidebar.afk_after_secs",
        "theme.animations.thinking.frames",
        "theme.animations.working.color",
        "theme.animations.idle.effect",
        "theme.animations.success.speed",
        "theme.animations.unread",
        "theme.animations.redeem_breath",
        "theme.glyphs.set",
        "theme.glyphs.unicode.status.working",
        "theme.glyphs.unicode.tokens.total",
        "theme.glyphs.unicode.keys.focus",
        "theme.glyphs.unicode.chrome.box_vertical",
        "theme.glyphs.nerd_font.clock.over",
        "resume.auto_continue",
        "resume.auto_continue_backoff_secs",
        "resume.auto_continue_max_retries",
        "resume.auto_continue_text",
        "harness.auto_redeem.level",
        "harness.auto_redeem.spend_order",
        "harness.auto_redeem.min_gain",
        "harness.auto_redeem.codex.level",
        "harness.auto_redeem.claude.min_gain",
        "notifications.title",
        "notifications.body",
        "harness.smart_compact",
        "harness.auto_compact",
        "harness.flip_compact",
        "harness.compact_instruction",
        "harness.idle_compact",
        "harness.budget",
        "harness.turn_budget",
        "gc.auto",
        "gc.older_than",
        "gc.tmp_grace",
        "gc.tmp_floor_percent",
        "gc.tmp_floor_min",
        "agents.subagents.timeout",
        "agents.subagents.grace",
        "agents.subagents.linger",
        "agents.hibernate.unload_after",
    ] {
        validate_set_key(&path_only_test_files(), &parse_key(key).unwrap())
            .unwrap_or_else(|err| panic!("{key}: {err}"));
    }

    for key in [
        "sidebar.nope",
        "accounts.nope",
        "accounts.usage_limit_usd",
        "accounts.budget",
        "accounts.budget.claude.extra",
        "accounts.usage_limit_usd.codex.extra",
        "agents.teams.peer.shape",
        "agents.profiles.codex-slim.flags",
        "agents.commands.vim.command",
        "agents.pets.enabled",
        "notifications.handler",
        "notifications.handler.command",
        "palette",
        "palette.pins",
        "palette.pins.profile",
        "theme.providers.claude.nope",
        "theme.animations",
        "theme.animations.nope.frames",
        "theme.animations.thinking.nope",
        "theme.animations.thinking.frames.extra",
        "theme.glyphs.nope",
        "theme.glyphs.unicode.tokens.nope",
        "theme.glyphs.unicode.tokens.total.extra",
    ] {
        assert!(
            validate_set_key(&path_only_test_files(), &parse_key(key).unwrap()).is_err(),
            "{key}"
        );
    }

    for (key, known) in [
        ("theme.animations", true),
        ("theme.animations.thinking", true),
        ("theme.animations.thinking.frames", true),
        ("theme.animations.unread", true),
        ("theme.animations.redeem_breath", true),
        ("theme.animations.nope", false),
        ("theme.pets", true),
        ("theme.pets.enabled", true),
        ("theme.pets.cell_aspect", true),
        ("theme.glyphs", true),
        ("theme.glyphs.unicode.tokens", true),
        ("theme.glyphs.unicode.keys", true),
        ("theme.glyphs.unicode.tokens.total", true),
        ("theme.glyphs.unicode.keys.focus", true),
        ("theme.glyphs.unicode.tokens.nope", false),
        ("accounts", true),
        ("accounts.usage_limit_usd", true),
        ("accounts.usage_limit_usd.codex", true),
        ("accounts.budget", true),
        ("accounts.budget.claude", true),
        ("agents.startup-relaunches", true),
        ("agents.startup-relaunch-wait", true),
        ("agents.profiles.demo.agent", false),
        ("agents.profiles.demo.auto-compact", false),
        ("agents.profiles.demo.bogus", false),
        ("subagents.profiles.demo.effort", false),
        ("subagents.profiles.demo.auto-compact", false),
        ("subagents.profiles.demo.bogus", false),
        ("agents.teams.demo.layout", false),
        ("agents.teams.demo.bogus", false),
        ("agents.pets", false),
        ("loop", true),
        ("loop.tasks", true),
    ] {
        assert_eq!(
            is_known_get_key(&path_only_test_files(), &parse_key(key).unwrap()).unwrap(),
            known,
            "{key}"
        );
    }
}

#[test]
fn team_stages_parse_default_and_round_trip() {
    use crate::config::Team;

    let undeclared: Team = toml::from_str("layout = 'claude,codex'").expect("team");
    assert!(undeclared.stages.is_empty());
    assert!(
        !toml::to_string(&undeclared)
            .expect("serialize team")
            .contains("stages")
    );

    let declared: Team = toml::from_str(
        "layout = 'claude,codex'\nstages = ['Explore', 'Plan', 'Implement (delta)']",
    )
    .expect("stages");
    assert_eq!(declared.stages, ["Explore", "Plan", "Implement (delta)"]);
    let serialized = toml::to_string(&declared).expect("serialize stages");
    assert_eq!(
        toml::from_str::<Team>(&serialized).expect("round trip"),
        declared
    );
}

#[test]
fn set_top_level_timezone_keeps_core_config_valid() {
    let mut doc = Kind::Core
        .template()
        .parse::<DocumentMut>()
        .expect("template parses");
    let agents_home = std::path::Path::new("missing-agents-home");
    let key = parse_key("timezone").expect("key");
    apply_logical_key(
        &mut doc,
        std::path::Path::new("config.toml"),
        &key,
        parse_set_value(&key, "America/New_York"),
        agents_home,
    )
    .expect("set timezone");

    let rendered = doc.to_string();
    let timezone = rendered
        .lines()
        .position(|line| line.starts_with("timezone = "))
        .expect("timezone line");
    let first_table = rendered
        .lines()
        .position(|line| line.starts_with('['))
        .expect("first table");
    assert!(timezone < first_table);
}

#[test]
fn set_context_meter_log_scale_round_trips_through_scalar_path() {
    let mut doc = Kind::Theme
        .template()
        .parse::<DocumentMut>()
        .expect("template parses");
    let agents_home = std::path::Path::new("missing-agents-home");
    let key = parse_key("theme.display.context_meter.log_scale").expect("key");
    apply_logical_key(
        &mut doc,
        std::path::Path::new("theme.toml"),
        &key,
        parse_set_value(&key, "false"),
        agents_home,
    )
    .expect("set log scale");

    let config = MachineConfig::parse_text(
        std::path::Path::new("theme.toml"),
        &doc.to_string(),
        agents_home,
    )
    .expect("parse edited theme");
    assert!(!config.theme.display.context_meter.log_scale);
}

#[test]
fn set_context_meter_scale_round_trips_through_scalar_path() {
    let mut doc = Kind::Theme.template().parse::<DocumentMut>().unwrap();
    let key = parse_key("theme.display.context_meter.scale").unwrap();
    let agents_home = std::path::Path::new("missing-agents-home");
    let actual: Vec<_> = ["window", "compaction"]
        .map(|value| {
            apply_logical_key(
                &mut doc,
                std::path::Path::new("theme.toml"),
                &key,
                parse_set_value(&key, value),
                agents_home,
            )
            .unwrap();
            MachineConfig::parse_text(
                std::path::Path::new("theme.toml"),
                &doc.to_string(),
                agents_home,
            )
            .unwrap()
            .theme
            .display
            .context_meter
            .scale
        })
        .into();
    assert_eq!(
        actual,
        [
            super::super::ContextMeterScale::Window,
            super::super::ContextMeterScale::Compaction
        ]
    );
    assert!(
        apply_logical_key(
            &mut doc,
            std::path::Path::new("theme.toml"),
            &key,
            parse_set_value(&key, "compact"),
            agents_home,
        )
        .is_err()
    );
}

#[test]
fn round_trip_validation_reports_the_logical_key_value_and_message() {
    let mut doc = Kind::Core
        .template()
        .parse::<DocumentMut>()
        .expect("template parses");
    let key = parse_key("remote_control.claude").expect("key");
    let err = apply_logical_key(
        &mut doc,
        std::path::Path::new("config.toml"),
        &key,
        parse_set_value(&key, "flase"),
        std::path::Path::new("missing-agents-home"),
    )
    .expect_err("string toggle must fail validation");

    match err {
        ConfigEditErr::Validate {
            key,
            value,
            message,
        } => {
            assert_eq!(key, "remote_control.claude");
            assert_eq!(value, "\"flase\"");
            assert_eq!(
                message,
                "remote-control agent kind `claude` must be a boolean (true or false)"
            );
        }
        other => panic!("expected round-trip validation error, got {other:?}"),
    }
}

#[test]
fn remote_control_rejects_unknown_provider_keys_and_invalid_tables() {
    let dir = tempfile::tempdir().unwrap();
    let editor = ConfigEditor::new(MachineConfigFiles::from_paths(
        dir.path().join("config.toml"),
        dir.path().join("definitions"),
    ));

    for (key, value) in [
        ("remote_control.foo", "123"),
        ("remote_control.foo", "true"),
        ("remote_control.pi", "123"),
        ("remote_control.claude.extra", "true"),
    ] {
        assert!(
            matches!(
                editor.set(key, value),
                Err(ConfigEditErr::UnknownKey { key: ref actual }) if actual == key
            ),
            "set {key} = {value} should reject unknown remote_control key"
        );
    }
    for key in [
        "remote_control.foo",
        "remote_control.pi",
        "remote_control.claude.extra",
    ] {
        assert!(
            matches!(
                editor.get(Some(key)),
                Err(ConfigEditErr::UnknownKey { key: ref actual }) if actual == key
            ),
            "get {key} should reject unknown remote_control key"
        );
        assert!(
            matches!(
                editor.unset(key),
                Err(ConfigEditErr::UnknownKey { key: ref actual }) if actual == key
            ),
            "unset {key} should reject unknown remote_control key"
        );
    }
    for (raw, expected) in [
        ("{ foo = 1 }", "unknown remote-control agent kind `foo`"),
        ("{ pi = true }", "does not support remote control"),
        (
            "{ agy = true }",
            "agent kind `agy` (`antigravity`) does not support remote control",
        ),
        ("{ claude = \"yes\" }", "must be a boolean"),
        ("true", "must be a table"),
    ] {
        let err = editor
            .set("remote_control", raw)
            .expect_err("invalid remote_control table must fail");
        match err {
            ConfigEditErr::InvalidValue(message) => {
                assert!(
                    message.contains(expected),
                    "set remote_control = {raw} produced unexpected message: {message}"
                );
            }
            other => panic!("expected InvalidValue for {raw}, got {other:?}"),
        }
    }
    assert!(
        editor.set("remote_control", "{ claude = true }").is_ok(),
        "valid remote_control inline table must still succeed"
    );
}

#[test]
fn collect_explicit_keys_maps_theme_colors_and_reports_unknowns() {
    let doc = r##"
[colors.primary]
background = "#000000"
nope = "surprise"
"##
    .parse::<DocumentMut>()
    .expect("parse theme snippet");

    let expected_background = parse_key("theme.colors.primary.background").expect("key");
    let found = collect_explicit_keys(MachineConfigFileKind::Theme, &doc);
    let mut saw_background = false;
    let mut saw_nope = false;
    for item in found {
        match item {
            PendingKey { logical, value } if logical == expected_background => {
                assert_eq!(value.as_str(), Some("#000000"));
                saw_background = true;
            }
            PendingKey { logical, value }
                if logical == parse_key("theme.colors.primary.nope").expect("key") =>
            {
                assert_eq!(value.as_str(), Some("surprise"));
                saw_nope = true;
            }
            other => panic!("unexpected key: {other:?}"),
        }
    }
    assert!(saw_background, "background override should be settable");
    assert!(
        saw_nope,
        "unknown color leaf should flow to trial validation"
    );
}

#[test]
fn merge_key_oracle_accepts_sentry_and_rejects_bogus_keys() {
    let agents_home = std::path::Path::new("missing-agents-home");
    let mut doc = Kind::Core
        .template()
        .parse::<DocumentMut>()
        .expect("template parses");
    let mut skipped = Vec::new();
    let kept = apply_merge_keys(
        std::path::Path::new("config.toml"),
        &mut doc,
        vec![
            PendingKey {
                logical: parse_key("sentry.dsn").expect("key"),
                value: Value::from("https://public@example.com/1"),
            },
            PendingKey {
                logical: parse_key("notifications.nope").expect("key"),
                value: Value::from(true),
            },
        ],
        &mut skipped,
        agents_home,
    );

    assert_eq!(kept, 1);
    assert_eq!(
        item_at(&doc, &parse_key("sentry.dsn").expect("key"))
            .and_then(Item::as_value)
            .and_then(Value::as_str),
        Some("https://public@example.com/1")
    );
    assert_eq!(skipped.len(), 1);
    assert_eq!(skipped[0].key, "notifications.nope");
    assert!(skipped[0].reason.contains("unknown config key"));
}

#[test]
fn merge_uncomments_section_key_on_its_template_line() {
    let mut doc = Kind::Core
        .template()
        .parse::<DocumentMut>()
        .expect("template parses");
    let mut skipped = Vec::new();
    let kept = apply_merge_keys(
        std::path::Path::new("config.toml"),
        &mut doc,
        vec![PendingKey {
            logical: parse_key("notifications.desktop").expect("key"),
            value: Value::from("osc"),
        }],
        &mut skipped,
        std::path::Path::new("missing-agents-home"),
    );

    assert_eq!(kept, 1);
    assert!(skipped.is_empty());
    let rendered = doc.to_string();
    let desktop_lines: Vec<_> = rendered
        .lines()
        .filter(|line| line.contains("desktop = "))
        .collect();
    assert_eq!(desktop_lines.len(), 1, "{rendered}");
    assert!(
        desktop_lines[0].starts_with("desktop = \"osc\"")
            && desktop_lines[0].ends_with("# \"auto\", \"osc\", or \"off\""),
        "{rendered}"
    );
    let notifications = rendered.find("[notifications]").expect("notifications");
    let desktop = rendered.find("desktop = \"osc\"").expect("desktop");
    let sidebar = rendered.find("[sidebar]").expect("sidebar");
    assert!(notifications < desktop && desktop < sidebar, "{rendered}");
    assert!(!rendered.contains("# desktop = "), "{rendered}");
}

#[test]
fn merge_uncomments_root_scalar_at_its_template_position() {
    let template = Kind::Core.template();
    let mut doc = template.parse::<DocumentMut>().expect("template parses");
    let mut skipped = Vec::new();
    let kept = apply_merge_keys(
        std::path::Path::new("config.toml"),
        &mut doc,
        vec![PendingKey {
            logical: parse_key("timezone").expect("key"),
            value: Value::from("America/Los_Angeles"),
        }],
        &mut skipped,
        std::path::Path::new("missing-agents-home"),
    );

    assert_eq!(kept, 1);
    assert!(skipped.is_empty());
    let rendered = doc.to_string();
    let timezone_lines: Vec<_> = rendered
        .lines()
        .enumerate()
        .filter(|(_, line)| line.contains("timezone = "))
        .collect();
    assert_eq!(timezone_lines.len(), 1, "{rendered}");
    assert_eq!(
        timezone_lines[0].0,
        template
            .lines()
            .position(|line| line.starts_with("## timezone = "))
            .expect("template timezone"),
        "{rendered}"
    );
    assert_eq!(
        timezone_lines[0].1,
        "timezone = \"America/Los_Angeles\" # IANA zone for displayed times and scheduling; default = system local"
    );
    assert!(!rendered.contains("## timezone = "), "{rendered}");
}

#[test]
fn merge_uncomments_optional_example_under_its_section() {
    let mut doc = Kind::Core
        .template()
        .parse::<DocumentMut>()
        .expect("template parses");
    let mut skipped = Vec::new();
    let kept = apply_merge_keys(
        std::path::Path::new("config.toml"),
        &mut doc,
        vec![PendingKey {
            logical: parse_key("harness.budget").expect("key"),
            value: Value::from("50/day"),
        }],
        &mut skipped,
        std::path::Path::new("missing-agents-home"),
    );

    assert_eq!(kept, 1);
    assert!(skipped.is_empty());
    let rendered = doc.to_string();
    let harness = rendered.find("[harness]").expect("harness");
    let budget = rendered.find("budget = \"50/day\"").expect("budget");
    assert!(harness < budget, "{rendered}");
    assert!(!rendered.contains("## budget = \"50/day\""), "{rendered}");
}

#[test]
fn merge_skips_retired_definition_keys() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("config.toml");
    std::fs::write(&path, "[agents.teams.peer]\nleader = 'codex'").unwrap();
    let editor = ConfigEditor::new(MachineConfigFiles::from_paths(&path, dir.path()));
    let report = editor.merge_defaults().unwrap();
    assert!(
        report.files[0]
            .skipped
            .iter()
            .any(|key| key.key == "agents.teams.peer.leader")
    );
    assert!(!std::fs::read_to_string(path).unwrap().contains("leader ="));
}

#[test]
fn set_definition_fields_names_the_markdown_source_without_writing() {
    let dir = tempfile::tempdir().unwrap();
    let editor = ConfigEditor::new(MachineConfigFiles::from_paths(
        dir.path().join("config.toml"),
        dir.path(),
    ));
    for (key, tree) in [
        ("agents.profiles.worker.model", "agents"),
        ("subagents.profiles.worker.effort", "subagents"),
        ("agents.teams.worker.leader", "teams"),
    ] {
        let error = editor.set(key, "value").unwrap_err();
        assert!(
            error.to_string().contains(&format!("{tree}/worker.md")),
            "{error}"
        );
    }
    assert!(!dir.path().join("config.toml").exists());
}

#[test]
fn set_is_not_locked_out_by_a_broken_definition_set() {
    let dir = tempfile::tempdir().unwrap();
    let config = dir.path().join("config.toml");
    std::fs::write(&config, "[agents.commands]\nprobe = \"echo\"\n").unwrap();
    for (file, text) in [
        ("agents/claude.md", "---\ndescription: Base\n---\nBase."),
        (
            "agents/worker.md",
            "---\ndescription: Worker\nmodel: opus\ntools: [Bash]\n---\n",
        ),
        (
            "teams/probe.md",
            "---\nleader: lead\nstages: [Plan]\nroles:\n  - profile: worker\n    role: lead\n    owns: [Plan]\n---\nPipeline.",
        ),
    ] {
        let path = dir.path().join(file);
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(path, text).unwrap();
    }
    let loaded = MachineConfig::load_from(&config, dir.path()).unwrap();
    assert!(!loaded.notices.definition_errors.is_empty());
    let editor = ConfigEditor::new(MachineConfigFiles::from_paths(&config, dir.path()));
    editor.set("timezone", "UTC").unwrap();
    assert!(
        std::fs::read_to_string(config)
            .unwrap()
            .contains("timezone")
    );
}

#[test]
fn setup_merge_leaves_legacy_toml_untouched() {
    let dir = tempfile::tempdir().unwrap();
    let legacy = dir.path().join("profiles/old/agent.toml");
    std::fs::create_dir_all(legacy.parent().unwrap()).unwrap();
    std::fs::write(&legacy, "not = = toml").unwrap();
    let editor = ConfigEditor::new(MachineConfigFiles::from_paths(
        dir.path().join("config.toml"),
        dir.path(),
    ));
    assert_eq!(editor.merge_defaults().unwrap().files.len(), 3);
    assert_eq!(std::fs::read_to_string(legacy).unwrap(), "not = = toml");
}

#[test]
fn uncomment_accepts_active_header_with_trailing_comment() {
    let text = "[notifications] # local choices\n# desktop = \"auto\" # delivery mode\n";
    let key = parse_key("notifications.desktop").expect("key");

    let rendered = uncomment_template_default(text, &key).expect("matching default");

    assert_eq!(
        rendered,
        "[notifications] # local choices\ndesktop = \"auto\" # delivery mode\n"
    );
}

#[test]
fn failed_merge_keeps_template_default_commented() {
    let mut doc = Kind::Core
        .template()
        .parse::<DocumentMut>()
        .expect("template parses");
    let mut skipped = Vec::new();
    let kept = apply_merge_keys(
        std::path::Path::new("config.toml"),
        &mut doc,
        vec![PendingKey {
            logical: parse_key("notifications.desktop").expect("key"),
            value: Value::from(5),
        }],
        &mut skipped,
        std::path::Path::new("missing-agents-home"),
    );

    assert_eq!(kept, 0);
    assert_eq!(skipped.len(), 1);
    assert_eq!(skipped[0].key, "notifications.desktop");
    assert!(
        doc.to_string()
            .contains("# desktop = \"auto\"                    # \"auto\", \"osc\", or \"off\""),
        "{doc}"
    );
}

#[test]
fn merge_preserves_trailing_comment_on_existing_scalar() {
    let mut doc = Kind::Core
        .template()
        .parse::<DocumentMut>()
        .expect("template parses");
    let mut skipped = Vec::new();
    let kept = apply_merge_keys(
        std::path::Path::new("config.toml"),
        &mut doc,
        vec![PendingKey {
            logical: parse_key("tmux.set_clipboard").expect("key"),
            value: Value::from("external"),
        }],
        &mut skipped,
        std::path::Path::new("missing-agents-home"),
    );

    assert_eq!(kept, 1);
    assert!(skipped.is_empty());
    let line = doc
        .to_string()
        .lines()
        .find(|line| line.starts_with("set_clipboard = "))
        .expect("set_clipboard")
        .to_owned();
    assert!(line.starts_with("set_clipboard = \"external\""), "{line}");
    assert!(
        line.ends_with("# \"on\", \"external\", or \"off\""),
        "{line}"
    );
}

#[test]
fn set_missing_file_uncomments_template_default_in_place() {
    let dir = tempfile::tempdir().expect("tempdir");
    let path = dir.path().join("config.toml");
    let editor = ConfigEditor::new(MachineConfigFiles::from_paths(
        &path,
        dir.path().join("agents-home"),
    ));

    editor
        .set("notifications.desktop", "osc")
        .expect("set desktop");

    let rendered = std::fs::read_to_string(path).expect("read config");
    let desktop_lines: Vec<_> = rendered
        .lines()
        .filter(|line| line.contains("desktop = "))
        .collect();
    assert_eq!(desktop_lines.len(), 1, "{rendered}");
    assert!(desktop_lines[0].starts_with("desktop = \"osc\""));
    assert!(!rendered.contains("# desktop = "), "{rendered}");
}

#[test]
fn set_agents_isolation_keeps_gc_template_comments_under_gc() {
    let dir = tempfile::tempdir().expect("tempdir");
    let path = dir.path().join("config.toml");
    std::fs::write(&path, Kind::Core.template()).expect("write fresh template");
    let editor = ConfigEditor::new(MachineConfigFiles::from_paths(
        &path,
        dir.path().join("agents-home"),
    ));

    editor
        .set("agents.isolation", "scoped")
        .expect("set isolation");

    let rendered = std::fs::read_to_string(path).expect("read config");
    let gc_body = rendered
        .split_once("[gc]\n")
        .expect("gc table")
        .1
        .split_once("\n[agents]\n")
        .expect("agents table follows gc")
        .0;
    assert!(gc_body.contains("# auto = true"), "{rendered}");
    assert!(gc_body.contains("# older_than = \"7d\""), "{rendered}");
    let parsed: toml::Value = toml::from_str(&rendered).expect("valid config");
    assert_eq!(parsed["agents"]["isolation"].as_str(), Some("scoped"));
}

#[test]
fn first_prompt_cache_fallback_keeps_harness_template_comments() {
    assert_first_prompt_cache_value_keeps_harness_comments("fallback", "off");
}

#[test]
fn first_prompt_cache_provider_keeps_harness_template_comments() {
    assert_first_prompt_cache_value_keeps_harness_comments("claude", "5m");
}

fn assert_first_prompt_cache_value_keeps_harness_comments(kind: &str, value: &str) {
    let (_dir, editor) = inline_editor(Kind::Core.template());
    editor
        .set("harness.prompt_cache_ttl.codex.api-key", "20m")
        .unwrap();
    let key = format!("harness.prompt_cache_ttl.{kind}");
    editor.set(&key, value).unwrap();

    let rendered = std::fs::read_to_string(editor.files.core_path()).unwrap();
    assert_harness_template_comments_stay_under_harness(&rendered);
    let child = rendered
        .find("\n[harness.prompt_cache_ttl.codex]\n")
        .expect("child header");
    let parent = rendered
        .find("\n[harness.prompt_cache_ttl]\n")
        .expect("parent header");
    assert!(
        child < parent,
        "the first parent header must follow its child: {rendered}"
    );
    let uncommented = rendered.replace(
        "# prompt_cache_margin = \"1m\"",
        "prompt_cache_margin = \"1m\"",
    );
    let parsed: toml::Value = toml::from_str(&uncommented).unwrap();
    assert_eq!(
        parsed["harness"]["prompt_cache_margin"].as_str(),
        Some("1m")
    );
    assert!(
        parsed["harness"]["prompt_cache_ttl"]
            .get("prompt_cache_margin")
            .is_none()
    );
    assert_eq!(editor.get(Some(&key)).unwrap().as_str(), Some(value));
    assert_eq!(
        editor
            .get(Some("harness.prompt_cache_ttl.codex.api-key"))
            .unwrap()
            .as_str(),
        Some("20m")
    );
}

#[test]
fn replacing_implicit_parents_child_keeps_harness_template_comments() {
    let (_dir, editor) = inline_editor(Kind::Core.template());
    editor
        .set("harness.prompt_cache_ttl.codex.api-key", "20m")
        .unwrap();
    editor.set("harness.prompt_cache_ttl.codex", "12h").unwrap();

    let rendered = std::fs::read_to_string(editor.files.core_path()).unwrap();
    assert_harness_template_comments_stay_under_harness(&rendered);
    assert!(
        rendered.contains("\n[harness.prompt_cache_ttl]\ncodex = \"12h\"\n"),
        "{rendered}"
    );
    assert!(
        !rendered.contains("\n[harness.prompt_cache_ttl.codex]\n"),
        "{rendered}"
    );
    assert_eq!(
        editor
            .get(Some("harness.prompt_cache_ttl.codex"))
            .unwrap()
            .as_str(),
        Some("12h")
    );
}

#[test]
fn replacing_child_under_rendered_parent_keeps_harness_template_comments() {
    let (_dir, editor) = inline_editor(Kind::Core.template());
    editor
        .set("harness.prompt_cache_ttl.codex.api-key", "20m")
        .unwrap();
    editor
        .set("harness.prompt_cache_ttl.fallback", "off")
        .unwrap();
    editor.set("harness.prompt_cache_ttl.codex", "12h").unwrap();

    let rendered = std::fs::read_to_string(editor.files.core_path()).unwrap();
    assert_eq!(
        rendered,
        format!(
            "{}\n[harness.prompt_cache_ttl]\ncodex = \"12h\"\nfallback = \"off\"\n",
            Kind::Core.template()
        )
    );
    assert_harness_template_comments_stay_under_harness(&rendered);
}

#[test]
fn replacing_implicit_parent_keeps_harness_template_comments() {
    let (_dir, editor) = inline_editor(Kind::Core.template());
    editor
        .set("harness.prompt_cache_ttl.codex.api-key", "20m")
        .unwrap();
    editor
        .set("harness.prompt_cache_ttl", "{ claude = \"5m\" }")
        .unwrap();

    let rendered = std::fs::read_to_string(editor.files.core_path()).unwrap();
    assert_eq!(
        rendered,
        format!(
            "{}\n[harness.prompt_cache_ttl]\nclaude = \"5m\"\n",
            Kind::Core.template()
        )
    );
    assert_harness_template_comments_stay_under_harness(&rendered);
}

#[test]
fn removing_loop_tasks_keeps_header_comments() {
    let one = "[tasks.one]\ncheck = \"true\"\ncron = \"0 * * * *\"\n";
    let two = "[tasks.two]\ncheck = \"true\"\ncron = \"0 0 * * 0\"\n";
    let three = "\n# Third task\n[tasks.three]\ncheck = \"true\"\ncron = \"0 0 * * *\"\n";
    let comments = "# every = \"30m\"   # faster cadence during release week\n# Weekly cleanup\n";
    let header = "# Supervised scheduled turns without a task-specific timeout use two hours.\n\
                  # default-timeout = \"2h\"\n\n";
    let children = "# wait note\n[tasks.two.wait]\nrun = \"true\"\n\
                    # match note\n[tasks.two.match]\nexit = 0\n\
                    # first judge\n[[tasks.two.judge]]\nagent = \"claude\"\nprompt = \"a?\"\n\
                    # second judge\n[[tasks.two.judge]]\nagent = \"claude\"\nprompt = \"b?\"\n";
    let cases = [
        (
            format!("{one}{comments}{two}{three}"),
            "tasks.two",
            true,
            format!("{one}{comments}{three}"),
        ),
        (
            format!("{one}{comments}{two}"),
            "tasks.two",
            true,
            format!("{one}{comments}"),
        ),
        (
            format!("{header}{one}\n{two}"),
            "tasks.one",
            true,
            format!("{header}{two}"),
        ),
        (
            format!("{one}{comments}{two}{children}{three}"),
            "tasks.two",
            true,
            format!(
                "{one}{comments}# wait note\n# match note\n# first judge\n# second judge\n{three}"
            ),
        ),
        (
            format!("{header}{one}{two}"),
            "tasks.missing",
            false,
            format!("{header}{one}{two}"),
        ),
    ];
    let expected = cases
        .each_ref()
        .map(|(_, _, removed, text)| (*removed, text.clone()));
    let rendered = cases.map(|(seed, key, _, _)| {
        let mut doc: DocumentMut = seed.parse().unwrap();
        let removed = remove_keeping_comments(&mut doc, &parse_key(key).unwrap()).unwrap();
        (removed, doc.to_string())
    });
    assert_eq!(rendered, expected);
}

#[test]
fn new_loop_task_follows_template_with_its_child_tables() {
    let template = MachineConfig::template_loop();
    let mut doc: DocumentMut = template.parse().unwrap();
    let mut task = Table::new();
    task.insert("prompt", toml_edit::value("CI is green"));
    let mut wait = Table::new();
    wait.insert("kind", toml_edit::value("claude"));
    wait.insert("session", toml_edit::value("sess-abc123"));
    task.insert("wait", Item::Table(wait));
    let mut matches = Table::new();
    matches.insert("branch", toml_edit::value("main"));
    task.insert("match", Item::Table(matches));

    set_item_keeping_comments(&mut doc, &parse_key("tasks.x").unwrap(), Item::Table(task)).unwrap();
    assert_eq!(
        doc.to_string(),
        format!(
            "{template}\n[tasks.x]\nprompt = \"CI is green\"\n\n\
             [tasks.x.wait]\nkind = \"claude\"\nsession = \"sess-abc123\"\n\n\
             [tasks.x.match]\nbranch = \"main\"\n"
        )
    );
}

#[test]
fn set_document_value_in_empty_document_starts_with_header() {
    let mut doc = DocumentMut::new();
    set_document_value(
        &mut doc,
        &parse_key("tasks.one.check").unwrap(),
        Value::from("true"),
    )
    .unwrap();
    assert_eq!(doc.to_string(), "[tasks.one]\ncheck = \"true\"\n");
}

#[test]
fn set_document_value_groups_new_tasks_with_their_section() {
    let seed = "[tasks.one]\ncheck = \"true\"\n# every = \"30m\"\n\n\
                # Throttle settings\n[throttle]\nstagger = \"10s\"\n";
    let mut doc: DocumentMut = seed.parse().unwrap();
    set_document_value(
        &mut doc,
        &parse_key("tasks.two.check").unwrap(),
        Value::from("false"),
    )
    .unwrap();
    assert_eq!(
        doc.to_string(),
        "[tasks.one]\ncheck = \"true\"\n# every = \"30m\"\n\n\
         [tasks.two]\ncheck = \"false\"\n\n\
         # Throttle settings\n[throttle]\nstagger = \"10s\"\n"
    );
}

#[test]
fn replacing_loop_tasks_keeps_child_header_comments() {
    let heading = "# Machine loops\n\n# One note\n[tasks.one] # header note\n";
    let old = "check = \"true\"\ncron = \"0 * * * *\"\n\
               # match note\n[tasks.one.match]\nexit = 0\n\
               # judge note\n[[tasks.one.judge]]\nagent = \"claude\"\nprompt = \"ready?\"\n";
    let comments = "# match note\n# judge note\n";
    let next = "\n# Two note\n[tasks.two]\ncheck = \"true\"\ncron = \"0 0 * * 0\"\n";
    let mut rendered = Vec::new();
    let mut expected = Vec::new();
    for tail in [next, ""] {
        for keep_match in [false, true] {
            let mut doc: DocumentMut = format!("{heading}{old}{tail}").parse().unwrap();
            let mut replacement = Table::new();
            replacement.insert("check", toml_edit::value("false"));
            replacement.insert("cron", toml_edit::value("0 */2 * * *"));
            let child = if keep_match {
                let mut matches = Table::new();
                matches.insert("exit", toml_edit::value(1));
                replacement.insert("match", Item::Table(matches));
                "\n[tasks.one.match]\nexit = 1\n"
            } else {
                ""
            };
            set_item_keeping_comments(
                &mut doc,
                &parse_key("tasks.one").unwrap(),
                Item::Table(replacement),
            )
            .unwrap();
            rendered.push(doc.to_string());
            expected.push(format!(
                "{heading}check = \"false\"\ncron = \"0 */2 * * *\"\n{child}{comments}{tail}"
            ));
        }
    }
    assert_eq!(rendered, expected);
}

#[test]
fn replacing_inline_loop_task_keeps_its_comment_above_the_new_header() {
    let mut doc: DocumentMut = "[tasks]\n# inline note\none = { check = \"true\" }\n\n\
                                [next]\nx = 1\n"
        .parse()
        .unwrap();
    let mut replacement = Table::new();
    replacement.insert("check", toml_edit::value("false"));
    set_item_keeping_comments(
        &mut doc,
        &parse_key("tasks.one").unwrap(),
        Item::Table(replacement),
    )
    .unwrap();
    let rendered = doc.to_string();
    assert!(
        rendered.contains("# inline note\n")
            && rendered.contains("[tasks.one]\ncheck = \"false\"\n"),
        "{rendered}"
    );
    let next = rendered.find("[next]").unwrap();
    let note = rendered.find("# inline note\n").unwrap();
    let header = rendered.find("[tasks.one]").unwrap();
    assert!(next < note && note < header, "{rendered}");
}

#[test]
fn setting_an_item_without_a_path_refuses_without_editing() {
    let mut doc: DocumentMut = "# lead\nx = 1\n".parse().unwrap();
    assert!(matches!(
        set_item_keeping_comments(&mut doc, &[], toml_edit::value(2)),
        Err(ConfigEditErr::InvalidKey(_))
    ));
    assert_eq!(doc.to_string(), "# lead\nx = 1\n");
}

#[test]
fn replacing_nested_blocks_and_array_entries_keeps_header_comments() {
    for (blocks, comments) in [
        (
            "# over b\n[a.b] # header line\n# body\ny = 1 # body suffix\n# over child\n[a.b.child]\nz = 1\n",
            "# over b\n# over child\n",
        ),
        (
            "# over entry 0\n[[a.b]] # header line\ny = 1\n# over entry 1\n[[a.b]]\ny = 2\n",
            "# over entry 0\n# over entry 1\n",
        ),
    ] {
        let mut doc: DocumentMut = format!("[a]\nx = 1\n{blocks}\n[next]\nx = 2\n")
            .parse()
            .unwrap();
        set_document_value(&mut doc, &parse_key("a.b").unwrap(), Value::from(2)).unwrap();
        assert_eq!(
            doc.to_string(),
            format!("[a]\nx = 1\nb = 2\n{comments}\n[next]\nx = 2\n")
        );
    }
}

#[test]
fn replacing_final_blocks_keeps_header_comments_at_eof() {
    for (blocks, comments) in [
        (
            "# over b\n[a.b]\ny = 1\n# over child\n[a.b.child]\nz = 1\n",
            "# over b\n# over child\n",
        ),
        (
            "# over entry 0\n[[a.b]]\ny = 1\n# over entry 1\n[[a.b]]\ny = 2\n",
            "# over entry 0\n# over entry 1\n",
        ),
    ] {
        let mut doc: DocumentMut = format!("[a]\nx = 1\n{blocks}\n\n# tail\n").parse().unwrap();
        set_document_value(&mut doc, &parse_key("a.b").unwrap(), Value::from(2)).unwrap();
        assert_eq!(
            doc.to_string(),
            format!("[a]\nx = 1\nb = 2\n{comments}\n\n# tail\n")
        );
    }
}

#[test]
fn replacing_block_keeps_receiver_comments() {
    let mut doc: DocumentMut = "[a]\nx = 1\n# over b\n\n\n[a.b]\ny = 1\n\n# next\n[next]\nx = 2\n"
        .parse()
        .unwrap();
    set_document_value(&mut doc, &parse_key("a.b").unwrap(), Value::from(2)).unwrap();
    assert_eq!(
        doc.to_string(),
        "[a]\nx = 1\nb = 2\n# over b\n\n# next\n[next]\nx = 2\n"
    );
}

#[test]
fn replacing_same_key_block_keeps_header_decor() {
    let mut doc: DocumentMut = "[a]\nx = 1\n# over b\n[a.b] # line\ny = 1\n"
        .parse()
        .unwrap();
    set_document_value(
        &mut doc,
        &parse_key("a.b").unwrap(),
        parse_edit_value("{ y = 2 }"),
    )
    .unwrap();
    assert_eq!(
        doc.to_string(),
        "[a]\nx = 1\n# over b\n[a.b] # line\ny = 2\n"
    );
}

#[test]
fn replacing_notification_handlers_keeps_the_array_before_the_sidebar() {
    for (value, replaced) in [
        (
            "[{command = \"true\"}]",
            "[[notifications.handler]]\ncommand = \"true\"\n",
        ),
        ("[]", "[notifications]\nhandler = []\n"),
    ] {
        let mut doc: toml_edit::DocumentMut = "\
# about handlers
[[notifications.handler]]
command = \"true\"

# about the second handler
[[notifications.handler]]
command = \"false\"

# about the sidebar
[sidebar]
spend_window = \"24h\"
"
        .parse()
        .unwrap();
        set_document_value(
            &mut doc,
            &parse_key("notifications.handler").unwrap(),
            parse_edit_value(value),
        )
        .unwrap();

        assert_eq!(
            doc.to_string(),
            format!(
                "# about handlers\n{replaced}\n\
                 # about the second handler\n\n\
                 # about the sidebar\n[sidebar]\nspend_window = \"24h\"\n"
            ),
            "{value}: empty array stays inline under [notifications] in entry 0's place"
        );
    }
}

#[test]
fn replacing_judge_array_with_block_keeps_it_before_the_next_task() {
    let (dir, editor) = inline_editor("");
    let loop_path = dir.path().join("loop.toml");
    std::fs::write(
        &loop_path,
        "[tasks.x]\ncheck = \"true\"\n\n\
         # first judge\n[[tasks.x.judge]]\nagent = \"claude\"\nprompt = \"a?\"\n\n\
         # second judge\n[[tasks.x.judge]]\nagent = \"claude\"\nprompt = \"b?\"\n\n\
         # next task\n[tasks.y]\ncheck = \"true\"\n",
    )
    .unwrap();
    editor
        .set(
            "loop.tasks.x.judge",
            "{ agent = \"claude\", prompt = \"c?\" }",
        )
        .unwrap();

    let rendered = std::fs::read_to_string(&loop_path).unwrap();
    assert_eq!(
        rendered,
        "[tasks.x]\ncheck = \"true\"\n\n\
         # first judge\n[tasks.x.judge]\nagent = \"claude\"\nprompt = \"c?\"\n\n\
         # second judge\n\n\
         # next task\n[tasks.y]\ncheck = \"true\"\n"
    );
}

#[test]
fn replacing_array_entries_keeps_later_comments_after_the_new_array() {
    let two_entries = "# over entry 0\n[[a.b]]\ny = 1\n# over entry 1\n[[a.b]]\ny = 2\n";
    let rendered = [
        (two_entries, "[{ y = 3 }]", false),
        (
            "# e0\n[[a.b]]\ny = 1\n# e1\n[[a.b]]\ny = 2\n# e2\n[[a.b]]\ny = 3\n",
            "[{ y = 4 }, { y = 5 }]",
            false,
        ),
        (two_entries, "[{ y = 3 }]", true),
    ]
    .map(|(blocks, value, unpositioned_entry)| {
        let mut doc: DocumentMut = format!("[a]\nx = 1\n{blocks}").parse().unwrap();
        if unpositioned_entry {
            doc["a"]["b"]
                .as_array_of_tables_mut()
                .unwrap()
                .get_mut(1)
                .unwrap()
                .set_position(None);
        }
        set_document_value(
            &mut doc,
            &parse_key("a.b").unwrap(),
            parse_edit_value(value),
        )
        .unwrap();
        doc.to_string()
    });
    assert_eq!(
        rendered,
        [
            "[a]\nx = 1\n# over entry 0\n[[a.b]]\ny = 3\n# over entry 1\n",
            "[a]\nx = 1\n# e0\n[[a.b]]\ny = 4\n\n[[a.b]]\ny = 5\n# e1\n# e2\n",
            "[a]\nx = 1\n# over entry 0\n[[a.b]]\ny = 3\n# over entry 1\n",
        ]
    );
}

#[test]
fn replacing_array_with_block_keeps_later_comments_after_the_new_block() {
    let rendered = ["", "\n# next\n[next]\nx = 2\n"].map(|tail| {
        let mut doc: DocumentMut = format!(
            "[a]\nx = 1\n# over entry 0\n[[a.b]]\ny = 1\n# over entry 1\n[[a.b]]\ny = 2\n{tail}"
        )
        .parse()
        .unwrap();
        set_document_value(
            &mut doc,
            &parse_key("a.b").unwrap(),
            parse_edit_value("{ y = 3 }"),
        )
        .unwrap();
        doc.to_string()
    });
    assert_eq!(
        rendered,
        [
            "[a]\nx = 1\n# over entry 0\n[a.b]\ny = 3\n# over entry 1\n",
            "[a]\nx = 1\n# over entry 0\n[a.b]\ny = 3\n# over entry 1\n\n# next\n[next]\nx = 2\n",
        ]
    );
}

#[test]
fn replacing_parent_after_its_child_keeps_harness_template_comments() {
    let (_dir, editor) = inline_editor(Kind::Core.template());
    editor
        .set("harness.prompt_cache_ttl.codex.api-key", "20m")
        .unwrap();
    editor
        .set("harness.prompt_cache_ttl.fallback", "off")
        .unwrap();
    editor
        .set("harness.prompt_cache_ttl", "{ fallback = \"5m\" }")
        .unwrap();

    let rendered = std::fs::read_to_string(editor.files.core_path()).unwrap();
    assert_eq!(
        rendered,
        format!(
            "{}\n[harness.prompt_cache_ttl]\nfallback = \"5m\"\n",
            Kind::Core.template()
        )
    );
    assert_harness_template_comments_stay_under_harness(&rendered);
}

#[test]
fn value_replacing_a_block_under_implicit_parent_keeps_prefix_spacing() {
    let rendered = ["", "\n\n\n", "# over b\n\n"].map(|prefix| {
        let mut doc: DocumentMut = format!("[x]\nk = 1\n{prefix}[a.b] # old header\ny = 1\n")
            .parse()
            .unwrap();
        set_document_value(&mut doc, &parse_key("a.b").unwrap(), Value::from(2)).unwrap();
        doc.to_string()
    });
    assert_eq!(
        rendered,
        [
            "[x]\nk = 1\n[a]\nb = 2\n",
            "[x]\nk = 1\n\n\n\n[a]\nb = 2\n",
            "[x]\nk = 1\n# over b\n\n[a]\nb = 2\n",
        ]
    );
}

#[test]
fn value_replacing_a_block_under_a_header_takes_default_key_spacing() {
    let (_dir, editor) = inline_editor(
        "[harness.prompt_cache_ttl]\nfallback = \"off\"\n\n[harness.prompt_cache_ttl.codex]\napi-key = \"20m\"\n",
    );
    editor.set("harness.prompt_cache_ttl.codex", "12h").unwrap();

    let rendered = std::fs::read_to_string(editor.files.core_path()).unwrap();
    assert!(rendered.contains("\ncodex = \"12h\"\n"), "{rendered}");
}

#[test]
fn block_replacing_a_value_takes_default_header_spacing() {
    let (dir, editor) = inline_editor("");
    let loop_path = dir.path().join("loop.toml");
    std::fs::write(
        &loop_path,
        "[tasks.x]\njudge = []\n\n[tasks.y]\n# the judge note\njudge = []\n",
    )
    .unwrap();
    let judge = r#"{ agent = "claude", prompt = "done?" }"#;
    editor.set("loop.tasks.x.judge", judge).unwrap();
    editor.set("loop.tasks.y.judge", judge).unwrap();

    let rendered = std::fs::read_to_string(&loop_path).unwrap();
    assert!(rendered.contains("\n[tasks.x.judge]\n"), "{rendered}");
    let task = rendered.find("\n[tasks.y]\n").expect("y task");
    let note = rendered.find("# the judge note\n").expect("judge note");
    let header = rendered.find("\n[tasks.y.judge]\n").expect("y judge");
    assert!(task < note && note < header, "{rendered}");
}

#[test]
fn first_agents_value_keeps_harness_template_comments() {
    let (_dir, editor) = inline_editor(Kind::Core.template());
    editor.set("agents.worktree.dir", "../worktrees").unwrap();
    editor.set("agents.isolation", "scoped").unwrap();

    let rendered = std::fs::read_to_string(editor.files.core_path()).unwrap();
    assert_harness_template_comments_stay_under_harness(&rendered);
    assert_eq!(
        editor.get(Some("agents.isolation")).unwrap().as_str(),
        Some("scoped")
    );
}

#[test]
fn merging_implicit_parent_keeps_harness_template_comments() {
    let (_dir, editor) = inline_editor(
        "[harness.prompt_cache_ttl.codex]\napi-key = \"20m\"\n\n[harness.prompt_cache_ttl]\nfallback = \"off\"\n",
    );
    let report = editor.merge_defaults().unwrap();
    assert!(report.files[0].skipped.is_empty(), "{report:?}");
    assert!(
        matches!(report.files[0].action, MergeAction::Merged { kept: 2 }),
        "{report:?}"
    );
    let rendered = std::fs::read_to_string(editor.files.core_path()).unwrap();
    assert_harness_template_comments_stay_under_harness(&rendered);
}

fn assert_harness_template_comments_stay_under_harness(rendered: &str) {
    let harness_body = rendered
        .split_once("\n[harness]\n")
        .expect("harness table")
        .1
        .split_once("\n[")
        .expect("table after harness")
        .0;
    for comment in [
        "# cache_keepalive = true",
        "# prompt_cache_margin = \"1m\"",
        "## [harness.prompt_cache_ttl]",
    ] {
        assert_eq!(
            rendered.matches(comment).count(),
            1,
            "lost or duplicated {comment}: {rendered}"
        );
        assert!(
            harness_body.contains(comment),
            "harness comment escaped its section: {comment}: {rendered}"
        );
    }
}

#[test]
fn merge_keeps_lsp_server_entry_whole() {
    for seed in [
        format!("[lsp.servers.rust]\n{LSP_SERVER_FIELDS}"),
        format!(
            "lsp = {{ servers = {{ rust = {{ {} }} }} }}",
            LSP_SERVER_FIELDS.lines().collect::<Vec<_>>().join(", ")
        ),
    ] {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("config.toml");
        std::fs::write(&path, seed).unwrap();
        let editor = ConfigEditor::new(MachineConfigFiles::from_paths(
            &path,
            dir.path().join("agents-home"),
        ));
        let expected = MachineConfig::load_from(&path, editor.files.agents_home())
            .unwrap()
            .lsp
            .servers["rust"]
            .clone();
        let report = editor.merge_defaults().unwrap();
        assert!(report.files[0].skipped.is_empty(), "{report:?}");
        assert!(matches!(
            report.files[0].action,
            MergeAction::Merged { kept: 1 }
        ));
        let actual = MachineConfig::load_from(&path, editor.files.agents_home()).unwrap();
        assert_eq!(actual.lsp.servers["rust"], expected);
        assert_eq!(
            actual.lsp.servers["rust"].init_options,
            Some(
                serde_json::json!({"checkOnSave": false, "workspace": {"symbol": {"search": {"kind": "all_symbols", "limit": 10000}}}})
            )
        );
        let text = std::fs::read_to_string(&path).unwrap();
        assert!(text.contains("\n[lsp.servers.rust]\n"));
        assert!(text.find("[harness]") < text.find("\n[lsp.servers.rust]\n"));
        assert!(text.contains("## [lsp.servers.rust]"));
        assert!(!text.contains("\n[lsp.servers]\n"));
    }
}

#[test]
fn merge_keeps_empty_named_account() {
    let claude = crate::ids::AgentKind::new_unchecked("claude");
    let personal = "personal".parse::<crate::ids::LoginName>().unwrap();
    for seed in [
        "[accounts.claude.personal]\n",
        "[accounts.claude]\npersonal = {}\n",
        "accounts = { claude = { personal = {} } }\n",
    ] {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("config.toml");
        std::fs::write(&path, seed).unwrap();
        let editor = ConfigEditor::new(MachineConfigFiles::from_paths(
            &path,
            dir.path().join("agents-home"),
        ));
        let report = editor.merge_defaults().unwrap();
        assert!(report.files[0].skipped.is_empty(), "{seed}: {report:?}");
        assert!(
            matches!(report.files[0].action, MergeAction::Merged { kept: 1 }),
            "{seed}: {report:?}"
        );
        let config = MachineConfig::load_from(&path, editor.files.agents_home()).unwrap();
        assert_eq!(config.accounts.claude[&personal].home, None, "{seed}");
        let merged = std::fs::read_to_string(&path).unwrap();
        assert_eq!(
            merged.matches("\n[accounts.claude.personal]\n").count(),
            1,
            "{seed}: {merged}"
        );

        editor.merge_defaults().unwrap();
        assert_eq!(std::fs::read_to_string(&path).unwrap(), merged, "{seed}");
        editor
            .upsert_named_account(&claude, &personal, None, None, None)
            .unwrap();
        assert_eq!(std::fs::read_to_string(&path).unwrap(), merged, "{seed}");
    }
}

#[test]
fn merge_keeps_empty_and_homed_named_accounts() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("config.toml");
    std::fs::write(
        &path,
        "[accounts.claude.work]\nhome = \"/srv/homes/work\"\n\n[accounts.codex.personal]\n",
    )
    .unwrap();
    let editor = ConfigEditor::new(MachineConfigFiles::from_paths(
        &path,
        dir.path().join("agents-home"),
    ));
    let report = editor.merge_defaults().unwrap();
    assert!(report.files[0].skipped.is_empty(), "{report:?}");
    assert!(
        matches!(report.files[0].action, MergeAction::Merged { kept: 2 }),
        "{report:?}"
    );
    let accounts = MachineConfig::load_from(&path, editor.files.agents_home())
        .unwrap()
        .accounts;
    let work = "work".parse::<crate::ids::LoginName>().unwrap();
    let personal = "personal".parse::<crate::ids::LoginName>().unwrap();
    assert_eq!(
        accounts.claude[&work].home.as_deref(),
        Some(Path::new("/srv/homes/work"))
    );
    assert_eq!(accounts.codex[&personal].home, None);
}

const LSP_SERVER_FIELDS: &str = r#"command = ["rust-analyzer"]
extensions = ["rs"]
root-markers = ["Cargo.toml"]
init-options = { checkOnSave = false, workspace = { symbol = { search = { kind = "all_symbols", limit = 10000 } } } }
"#;

#[test]
fn merge_skips_incomplete_lsp_server_entry() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("config.toml");
    std::fs::write(
        &path,
        format!(
            "[lsp.servers.rust]\n{}",
            LSP_SERVER_FIELDS.replace("extensions = [\"rs\"]\n", "")
        ),
    )
    .unwrap();
    let editor = ConfigEditor::new(MachineConfigFiles::from_paths(
        &path,
        dir.path().join("agents-home"),
    ));
    let report = editor.merge_defaults().unwrap();
    assert_eq!(report.files[0].skipped.len(), 1);
    assert_eq!(report.files[0].skipped[0].key, "lsp.servers.rust");
    assert!(
        report.files[0].skipped[0]
            .reason
            .contains("missing field `extensions`")
    );
    assert!(
        !std::fs::read_to_string(&path)
            .unwrap()
            .lines()
            .any(|line| line.starts_with("[lsp.servers.rust]"))
    );
}

#[test]
fn merge_keeps_notification_handlers() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("config.toml");
    std::fs::write(
        &path,
        "[[notifications.handler]]\nname = \"ntfy\"\ncommand = \"ntfy publish rimz\"\n",
    )
    .unwrap();
    let editor = ConfigEditor::new(MachineConfigFiles::from_paths(
        &path,
        dir.path().join("agents-home"),
    ));
    let report = editor.merge_defaults().unwrap();
    assert!(report.files[0].skipped.is_empty(), "{report:?}");
    let config = MachineConfig::load_from(&path, editor.files.agents_home()).unwrap();
    assert_eq!(config.notifications.handler.len(), 1);
    assert_eq!(
        config.notifications.handler[0].name.as_deref(),
        Some("ntfy")
    );
    assert_eq!(config.notifications.handler[0].command, "ntfy publish rimz");
    let text = std::fs::read_to_string(&path).unwrap();
    assert!(text.contains("\n[[notifications.handler]]\n"));
    assert!(text.find("[harness]") < text.find("\n[[notifications.handler]]\n"));
}

#[test]
fn set_lsp_server_entry_renders_one_block_at_the_end() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("config.toml");
    let editor = ConfigEditor::new(MachineConfigFiles::from_paths(
        &path,
        dir.path().join("agents-home"),
    ));
    let value = format!(
        "{{ {} }}",
        LSP_SERVER_FIELDS.lines().collect::<Vec<_>>().join(", ")
    );
    editor.set("lsp.servers.rust", &value).unwrap();
    let text = std::fs::read_to_string(&path).unwrap();
    assert!(!text.contains("\n[lsp.servers]\n"));
    assert!(text.find("[harness]") < text.find("\n[lsp.servers.rust]\n"));
    assert!(text.contains("## flip_compact"));
    assert!(text.contains("\n\n[lsp.servers.rust]\n"));
    editor.set("lsp.servers.rust", &value).unwrap();
    assert_eq!(std::fs::read_to_string(&path).unwrap(), text);
    assert_eq!(
        editor.get(Some("lsp.servers.rust")).unwrap()["extensions"]
            .as_array()
            .unwrap()[0]
            .as_str(),
        Some("rs")
    );
}

#[test]
fn merge_defaults_is_byte_idempotent_with_appended_blocks() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("config.toml");
    std::fs::write(
        &path,
        format!("[lsp.servers.rust]\n{LSP_SERVER_FIELDS}\n[[notifications.handler]]\nname = \"ntfy\"\ncommand = \"ntfy publish rimz\"\n"),
    )
    .unwrap();
    let editor = ConfigEditor::new(MachineConfigFiles::from_paths(
        &path,
        dir.path().join("agents-home"),
    ));
    let first = editor.merge_defaults().unwrap();
    assert!(first.files[0].skipped.is_empty());
    assert!(matches!(
        first.files[0].action,
        MergeAction::Merged { kept: 2 }
    ));
    let first_bytes = std::fs::read(&path).unwrap();
    editor.merge_defaults().unwrap();
    assert_eq!(std::fs::read(&path).unwrap(), first_bytes);
}

#[test]
fn merge_defaults_is_byte_idempotent_with_kept_overrides() {
    let dir = tempfile::tempdir().expect("tempdir");
    let path = dir.path().join("config.toml");
    std::fs::write(
        &path,
        r#"timezone = "America/Los_Angeles"

[notifications]
desktop = "osc"

[tmux]
set_clipboard = "external"
[lsp.servers.rust]
command = ["rust-analyzer"]
extensions = ["rs"]
root-markers = ["Cargo.toml"]
init-options = { checkOnSave = false, workspace = { symbol = { search = { kind = "all_symbols", limit = 10000 } } } }
"#,
    )
    .expect("seed config");
    let editor = ConfigEditor::new(MachineConfigFiles::from_paths(
        &path,
        dir.path().join("agents-home"),
    ));

    let first = editor.merge_defaults().expect("first merge");
    let first_bytes = std::fs::read(&path).expect("first config");
    let second = editor.merge_defaults().expect("second merge");
    let second_bytes = std::fs::read(&path).expect("second config");
    let first_kept = match first.files[0].action {
        MergeAction::Merged { kept } => kept,
        ref action => panic!("expected merged core file, got {action:?}"),
    };
    let second_kept = match second.files[0].action {
        MergeAction::Merged { kept } => kept,
        ref action => panic!("expected merged core file, got {action:?}"),
    };

    assert_eq!(first_kept, 4);
    assert_eq!(second_kept, first_kept);
    assert_eq!(second_bytes, first_bytes);
}

#[test]
fn merge_defaults_leaves_an_already_merged_file_in_place() {
    use std::os::unix::fs::MetadataExt;

    let dir = tempfile::tempdir().expect("tempdir");
    let path = dir.path().join("config.toml");
    std::fs::write(&path, "timezone = \"America/Los_Angeles\"\n").expect("seed config");
    let files = MachineConfigFiles::from_paths(&path, dir.path().join("agents-home"));
    let paths = files.ordered().map(|file| file.path().to_path_buf());
    let inode = |path: &Path| std::fs::metadata(path).expect("stat merged file").ino();
    let seeded = inode(&path);
    let editor = ConfigEditor::new(files);

    let first = editor.merge_defaults().expect("first merge");
    assert!(
        matches!(first.files[0].action, MergeAction::Merged { kept: 1 }),
        "{first:?}"
    );
    assert!(
        first.files[1..]
            .iter()
            .all(|file| matches!(file.action, MergeAction::Wrote)),
        "{first:?}"
    );
    assert_ne!(
        inode(&path),
        seeded,
        "a merge that changes bytes replaces the file"
    );
    let merged = paths
        .each_ref()
        .map(|path| (inode(path), std::fs::read_to_string(path).unwrap()));

    let second = editor.merge_defaults().expect("second merge");
    assert!(
        second
            .files
            .iter()
            .all(|file| matches!(file.action, MergeAction::Merged { .. })),
        "{second:?}"
    );
    for (path, (merged_inode, merged_text)) in paths.iter().zip(&merged) {
        assert_eq!(std::fs::read_to_string(path).unwrap(), *merged_text);
        assert_eq!(
            inode(path),
            *merged_inode,
            "{} was replaced by a merge that changed no byte",
            path.display()
        );
    }
}

#[test]
fn merge_defaults_removes_unknown_machine_keys() {
    let dir = tempfile::tempdir().expect("tempdir");
    let path = dir.path().join("config.toml");
    std::fs::write(
        &path,
        "[notifications]\nfuture = true\n\n[[notifications.handler]]\ncommand = \"true\"\n",
    )
    .expect("seed config");
    let editor = ConfigEditor::new(MachineConfigFiles::from_paths(
        &path,
        dir.path().join("agents-home"),
    ));

    let report = editor.merge_defaults().expect("merge");
    let rendered = std::fs::read_to_string(&path).expect("read config");

    assert!(!rendered.contains("future = true"), "{rendered}");
    assert!(
        report.files[0]
            .skipped
            .iter()
            .any(|skipped| skipped.key == "notifications.future"),
        "{report:?}"
    );
}

#[test]
fn set_document_value_renders_inline_table_arrays_as_table_blocks() {
    let mut doc = r#"
[agents.teams.forge]
layout = "planner,coder"
"#
    .parse::<DocumentMut>()
    .expect("parse config snippet");
    let path = parse_key("agents.teams.forge.roles").expect("key");
    let value = parse_edit_value(
        r#"[
            { role = "planner", profile = "claude-planner" },
            { role = "coder", profile = "codex-coder" }
        ]"#,
    );

    set_document_value(&mut doc, &path, value).expect("set roles");

    let rendered = doc.to_string();
    assert!(
        rendered.contains("[[agents.teams.forge.roles]]"),
        "roles should render as array-of-tables:\n{rendered}"
    );
    assert!(
        !rendered.contains("roles = ["),
        "roles should not render as an inline array:\n{rendered}"
    );
    assert!(
        rendered
            .find("layout = \"planner,coder\"")
            .expect("layout survives")
            < rendered
                .find("[[agents.teams.forge.roles]]")
                .expect("roles block renders"),
        "layout should stay in the team table before role blocks:\n{rendered}"
    );
}

#[test]
fn set_document_value_renders_inline_tables_as_table_blocks() {
    let mut doc = DocumentMut::new();
    let path = document_key_for_set(&parse_key("loop.tasks").expect("key"));
    let value = parse_edit_value(
        r#"{ pr_watch = { agent = "codex", prompt = "check CI", root = "/r", cron = "*/15 * * * *" }, self_wait = { wait = { kind = "claude", session = "s1", handle = "@planner" }, prompt = "resume", root = "/r", cron = "0 * * * *" } }"#,
    );

    set_document_value(&mut doc, &path, value).expect("set tasks");

    let rendered = doc.to_string();
    assert!(
        rendered.contains("[tasks.pr_watch]"),
        "scalar-only task should render as a table block:\n{rendered}"
    );
    let task = rendered
        .find("[tasks.self_wait]")
        .unwrap_or_else(|| panic!("task should render as a table block:\n{rendered}"));
    let wait = rendered
        .find("[tasks.self_wait.wait]")
        .unwrap_or_else(|| panic!("wait should render as a nested table block:\n{rendered}"));
    assert!(
        task < wait,
        "task table should render before wait table:\n{rendered}"
    );
    assert!(
        !rendered.contains("= { "),
        "inline tables should not survive:\n{rendered}"
    );
    assert!(
        !rendered.contains("tasks = {"),
        "tasks should not collapse to one inline table:\n{rendered}"
    );
}

#[test]
fn set_document_value_keeps_scalar_arrays_inline() {
    let mut doc = DocumentMut::new();
    let path = parse_key("agents.profiles.codex.args").expect("key");
    let value = parse_edit_value(r#"["--search", "none"]"#);

    set_document_value(&mut doc, &path, value).expect("set args");

    assert!(
        matches!(item_at(&doc, &path), Some(Item::Value(Value::Array(_)))),
        "scalar arrays should remain inline values:\n{doc}"
    );
}

#[test]
fn derived_set_keys_keep_legacy_surface() {
    for key in LEGACY_SET_KEYS {
        let parsed = parse_key(key).unwrap_or_else(|err| panic!("{key}: {err}"));
        validate_set_key(&path_only_test_files(), &parsed)
            .unwrap_or_else(|err| panic!("set {key}: {err}"));
        assert!(
            is_known_get_key(&path_only_test_files(), &parsed).unwrap(),
            "get {key}"
        );
    }

    for key in ["nope", "theme.nope"] {
        let parsed = parse_key(key).expect("key");
        let err = validate_set_key(&path_only_test_files(), &parsed)
            .expect_err("legacy-invalid set key should stay rejected")
            .to_string();
        assert_eq!(err, format!("unknown config key `{key}`"));
    }

    let parsed = parse_key("notifications.handler").expect("key");
    let err = validate_set_key(&path_only_test_files(), &parsed)
        .expect_err("array-of-tables shorthand should stay rejected")
        .to_string();
    assert!(
        err.starts_with("config key `notifications.handler` is an array of tables; edit "),
        "unexpected error: {err}",
    );
    let parsed = parse_key("theme.display.context_meter.green.percent").expect("key");
    let err = validate_set_key(&path_only_test_files(), &parsed)
        .expect_err("context meter sub-field should stay rejected")
        .to_string();
    assert_eq!(
        err,
        "unknown config key `theme.display.context_meter.green.percent`"
    );
}

#[test]
fn validates_stage_stalled_after_secs_edits() {
    let key = parse_key("agents.attention.stage_stalled_after_secs").unwrap();
    validate_set_key(&path_only_test_files(), &key).unwrap();
    let agents_home = std::path::Path::new("missing-agents-home");

    let mut doc = Kind::Core
        .template()
        .parse::<DocumentMut>()
        .expect("template parses");
    let value = parse_set_value(&key, "1500");
    assert_eq!(value.as_integer(), Some(1500));
    apply_logical_key(
        &mut doc,
        std::path::Path::new("config.toml"),
        &key,
        value,
        agents_home,
    )
    .expect("positive stage_stalled_after_secs sets cleanly");
    let parsed = MachineConfig::parse_text(
        std::path::Path::new("config.toml"),
        &doc.to_string(),
        agents_home,
    )
    .expect("reparse edited config");
    assert_eq!(parsed.agents.attention.stage_stalled_after_secs.get(), 1500);

    let mut bad = Kind::Core
        .template()
        .parse::<DocumentMut>()
        .expect("template parses");
    assert!(
        apply_logical_key(
            &mut bad,
            std::path::Path::new("config.toml"),
            &key,
            parse_set_value(&key, "0"),
            agents_home,
        )
        .is_err(),
        "zero stage_stalled_after_secs must be rejected"
    );
}

#[test]
fn validates_auto_redeem_min_gain_edits() {
    for raw in [
        "harness.auto_redeem.min_gain",
        "harness.auto_redeem.codex.min_gain",
    ] {
        let key = parse_key(raw).unwrap();
        let value = parse_set_value(&key, "12h");
        assert_eq!(value.as_str(), Some("12h"));
        validate_set_value(&key, &value).unwrap();

        let err = validate_set_value(&key, &Value::from("one week"))
            .expect_err("invalid duration")
            .to_string();
        assert!(err.contains(raw), "{err}");
    }
}

#[test]
fn bare_words_become_strings() {
    assert_eq!(parse_edit_value("always").as_str(), Some("always"));
    assert_eq!(parse_edit_value("80").as_integer(), Some(80));
    assert_eq!(parse_edit_value("false").as_bool(), Some(false));
}

#[test]
fn theme_scheme_values_are_parsed_as_strings() {
    let key = parse_key("theme.scheme").expect("key");
    assert_eq!(parse_set_value(&key, "0x96f").as_str(), Some("0x96f"));
    assert_eq!(
        parse_set_value(&key, "\"Catppuccin Mocha\"").as_str(),
        Some("Catppuccin Mocha")
    );

    let shorthand = parse_key("theme").expect("key");
    assert_eq!(parse_set_value(&shorthand, "0x96f").as_str(), Some("0x96f"));

    let numeric = parse_key("theme.display.max_cols").expect("key");
    assert_eq!(parse_set_value(&numeric, "80").as_integer(), Some(80));
}

#[test]
fn glyph_values_are_parsed_as_strings() {
    let set = parse_key("theme.glyphs.set").expect("key");
    assert_eq!(
        parse_set_value(&set, "nerd_font").as_str(),
        Some("nerd_font")
    );

    let shorthand = parse_key("theme.glyphs").expect("key");
    assert_eq!(
        parse_set_value(&shorthand, "nerd_font").as_str(),
        Some("nerd_font")
    );

    let leaf = parse_key("theme.glyphs.unicode.process.cpu").expect("key");
    assert_eq!(parse_set_value(&leaf, "1").as_str(), Some("1"));
}

#[test]
fn harness_smart_compact_values_are_parsed_as_strings() {
    let key = parse_key("harness.smart_compact").expect("key");

    assert_eq!(parse_set_value(&key, "70%").as_str(), Some("70%"));
    assert_eq!(parse_set_value(&key, "120000").as_str(), Some("120000"));
    assert_eq!(parse_set_value(&key, "180k").as_str(), Some("180k"));
    for raw in ["off", "272k", "272000"] {
        assert_eq!(parse_set_value(&key, raw).as_str(), Some(raw));
    }
}

#[test]
fn harness_auto_compact_values_are_parsed_as_strings() {
    let key = parse_key("harness.auto_compact").unwrap();
    for raw in ["off", "272k", "272000"] {
        assert_eq!(parse_set_value(&key, raw).as_str(), Some(raw));
    }
}

#[test]
fn harness_auto_compact_validation_accepts_off_and_native_windows() {
    let key = parse_key("harness.auto_compact").unwrap();
    for raw in ["off", "100k", "272000", "1m"] {
        validate_set_value(&key, &Value::from(raw)).unwrap();
    }
    for value in [
        Value::from("70%"),
        Value::from("99k"),
        Value::from("abc"),
        Value::from(272000),
    ] {
        assert_eq!(
            validate_set_value(&key, &value).unwrap_err().to_string(),
            "harness.auto_compact must be off or a token count from 100k through 1M, such as 272k"
        );
    }
}

#[test]
fn harness_compact_instruction_values_are_parsed_as_strings() {
    let key = parse_key("harness.compact_instruction").expect("key");

    for (raw, expected) in [
        ("keep the open questions", "keep the open questions"),
        ("\"\"", ""),
        ("[summary]", "[summary]"),
    ] {
        let value = parse_set_value(&key, raw);
        assert_eq!(value.as_str(), Some(expected));
        validate_set_value(&key, &value).expect("compact instruction string");
    }
    assert_eq!(
        validate_set_value(&key, &Value::from(true))
            .expect_err("non-string compact instruction")
            .to_string(),
        "harness.compact_instruction must be a string"
    );
}

#[test]
fn harness_flip_compact_values_are_parsed_as_strings() {
    let key = parse_key("harness.flip_compact").unwrap();
    for raw in ["120000", "off", "180k", "70%"] {
        assert_eq!(parse_set_value(&key, raw).as_str(), Some(raw));
    }
}

#[test]
fn harness_flip_compact_validation_accepts_off_and_thresholds() {
    for key_name in ["harness.flip_compact", "harness.smart_compact"] {
        let key = parse_key(key_name).unwrap();
        for raw in ["off", " off ", "OFF", " OFF ", "180k", "70%", "120000"] {
            validate_set_value(&key, &Value::from(raw)).expect("valid compact policy");
        }
        for value in [Value::from("soon"), Value::from(120000)] {
            assert_eq!(
                validate_set_value(&key, &value)
                    .expect_err("invalid compact policy")
                    .to_string(),
                format!(
                    "{key_name} must be off, a token count such as 180k, or a percentage such as 70%"
                )
            );
        }
    }
}

#[test]
fn harness_idle_compact_values_are_parsed_as_strings() {
    let mode = parse_key("harness.idle_compact").expect("mode key");
    assert_eq!(parse_set_value(&mode, "off").as_str(), Some("off"));
    assert_eq!(parse_set_value(&mode, "100k").as_str(), Some("100k"));
}

#[test]
fn harness_prompt_cache_edits_validate_provider_and_duration() {
    let dir = tempfile::tempdir().unwrap();
    let editor = ConfigEditor::new(MachineConfigFiles::from_paths(
        dir.path().join("config.toml"),
        dir.path(),
    ));
    editor.set("harness.cache_keepalive", "false").unwrap();
    for value in ["5m", "off", "infinite"] {
        editor
            .set("harness.prompt_cache_ttl.claude", value)
            .unwrap();
    }
    for (key, value) in [("claude", "1m"), ("claude", "on"), ("typo", "5m")] {
        let key = format!("harness.prompt_cache_ttl.{key}");
        let err = editor.set(&key, value).unwrap_err().to_string();
        assert!(err.contains(&key), "{err}");
    }
    for value in ["2h", "off"] {
        editor.set("harness.cache_keepalive_max", value).unwrap();
    }
    for value in ["1m", "6"] {
        let err = editor
            .set("harness.cache_keepalive_max", value)
            .unwrap_err()
            .to_string();
        assert!(err.contains("harness.cache_keepalive_max"), "{err}");
    }
    let split = editor.set("harness.prompt_cache_ttl.codex.api-key", "20m");
    let value = editor
        .get(Some("harness.prompt_cache_ttl.codex.api-key"))
        .ok();
    let split_infinite = editor.set("harness.prompt_cache_ttl.codex.subscription", "infinite");
    let infinite_value = editor
        .get(Some("harness.prompt_cache_ttl.codex.subscription"))
        .ok();
    let fallback_infinite = editor.set("harness.prompt_cache_ttl.fallback", "infinite");
    let fallback = editor.set("harness.prompt_cache_ttl.fallback", "off");
    let weekly = editor
        .set("harness.prompt_cache_ttl.amp.weekly", "1h")
        .unwrap_err()
        .to_string();
    editor.set("harness.prompt_cache_ttl.codex", "12h").unwrap();
    let over_plain = editor
        .set("harness.prompt_cache_ttl.codex.api-key", "20m")
        .unwrap_err()
        .to_string();
    assert_eq!(
        (
            split.is_ok(),
            value.as_ref().and_then(|value| value.as_str()),
            split_infinite.is_ok(),
            infinite_value.as_ref().and_then(|value| value.as_str()),
            fallback_infinite.is_ok(),
            fallback.is_ok(),
            weekly.contains("subscription") && weekly.contains("api-key"),
            over_plain.contains("`codex` is not a table")
        ),
        (
            true,
            Some("20m"),
            true,
            Some("infinite"),
            true,
            true,
            true,
            true
        ),
        "split: {split:?}; split_infinite: {split_infinite:?}; fallback_infinite: {fallback_infinite:?}; fallback: {fallback:?}; weekly: {weekly}; plain: {over_plain}"
    );
}

#[test]
fn harness_typing_hold_edits_validate_durations() {
    let dir = tempfile::tempdir().unwrap();
    let editor = ConfigEditor::new(MachineConfigFiles::from_paths(
        dir.path().join("config.toml"),
        dir.path(),
    ));
    let outcomes = ["30s", "off", "2m", "0s", "yesterday"].map(|value| {
        let changed = editor.set("harness.typing_hold", value);
        changed.is_ok()
            && editor
                .get(Some("harness.typing_hold"))
                .ok()
                .and_then(|v| v.as_str().map(str::to_owned))
                == Some(value.to_owned())
    });
    assert_eq!(outcomes, [true, true, true, false, false]);
}

#[test]
fn prompt_cache_margin_edits_validate_the_merged_configuration() {
    let dir = tempfile::tempdir().unwrap();
    let editor = ConfigEditor::new(MachineConfigFiles::from_paths(
        dir.path().join("config.toml"),
        dir.path(),
    ));
    let default_error = editor
        .set("harness.prompt_cache_margin", "2h")
        .unwrap_err()
        .to_string();
    assert!(default_error.contains("claude"), "{default_error}");
    let fallback_dir = tempfile::tempdir().unwrap();
    let fallback_editor = ConfigEditor::new(MachineConfigFiles::from_paths(
        fallback_dir.path().join("config.toml"),
        fallback_dir.path(),
    ));
    fallback_editor
        .set("harness.prompt_cache_ttl.fallback", "1h")
        .unwrap();
    let fallback_error = fallback_editor
        .set("harness.prompt_cache_margin", "2h")
        .unwrap_err()
        .to_string();
    assert!(fallback_error.contains("fallback"), "{fallback_error}");
    let changed = editor.set("harness.prompt_cache_margin", "2m");
    assert!(
        changed.is_ok(),
        "the shared margin must be editable: {changed:?}"
    );
    assert!(editor.set("harness.prompt_cache_ttl.claude", "2m").is_err());
    assert!(editor.set("harness.prompt_cache_margin", "30m").is_err());
    editor
        .set("harness.prompt_cache_ttl.codex.api-key", "5m")
        .unwrap();
    let split_error = editor
        .set("harness.prompt_cache_margin", "10m")
        .unwrap_err()
        .to_string();
    assert!(split_error.contains("codex api-key"), "{split_error}");
    assert_eq!(
        editor
            .get(Some("harness.prompt_cache_margin"))
            .unwrap()
            .as_str(),
        Some("2m")
    );
    editor.set("harness.prompt_cache_margin", "30s").unwrap();
    editor.set("harness.prompt_cache_ttl.claude", "1m").unwrap();
    editor.set("harness.cache_keepalive_max", "1m").unwrap();
}

#[test]
fn harness_turn_budget_values_are_validated_as_plain_amount_strings() {
    let key = parse_key("harness.turn_budget").expect("key");

    let value = parse_set_value(&key, "3");
    assert_eq!(value.as_str(), Some("3"));
    validate_set_value(&key, &value).expect("plain turn cap");

    let err = validate_set_value(&key, &Value::from("3/day"))
        .expect_err("daily window is invalid for a turn cap")
        .to_string();
    assert!(
        err.contains("must be a plain dollar amount"),
        "unexpected error: {err}"
    );
}

#[test]
fn harness_smart_compact_validation_rejects_bad_values() {
    let key = parse_key("harness.smart_compact").expect("key");

    validate_set_value(&key, &Value::from("70%")).expect("percent threshold");
    validate_set_value(&key, &Value::from("120000")).expect("token threshold");
    validate_set_value(&key, &Value::from("180k")).expect("k suffix");
    assert!(validate_set_value(&key, &Value::from("off")).is_ok());

    let err = validate_set_value(&key, &Value::from("abc"))
        .expect_err("invalid smart-compact threshold")
        .to_string();
    assert!(
        err == "harness.smart_compact must be off, a token count such as 180k, or a percentage such as 70%",
        "unexpected error: {err}"
    );
}

#[test]
fn harness_idle_compact_validation_accepts_off_and_token_floors() {
    let mode = parse_key("harness.idle_compact").expect("mode key");
    for value in ["off", "100k", "250000", "1000k"] {
        validate_set_value(&mode, &Value::from(value)).expect("idle compact mode");
    }
    let err = validate_set_value(&mode, &Value::from("auto"))
        .expect_err("invalid idle compact mode")
        .to_string();
    assert_eq!(
        err,
        "harness.idle_compact must be off or a positive token floor in digits or k, such as 100k or 1000k"
    );
    for retired in ["on", "2h", "25m", "1m", "0"] {
        assert!(
            validate_set_value(&mode, &Value::from(retired)).is_err(),
            "{retired}"
        );
    }

    let (_dir, editor) = inline_editor("");
    assert!(matches!(
        editor.get(Some("harness.idle_compact_after")),
        Err(ConfigEditErr::UnknownKey { .. })
    ));
}

#[test]
fn harness_global_keep_warm_validation_accepts_only_off_and_durations() {
    let key = parse_key("harness.keep_warm").unwrap();
    for raw in ["off", "15m", "2h"] {
        assert_eq!(parse_set_value(&key, raw).as_str(), Some(raw));
        validate_set_value(&key, &Value::from(raw)).unwrap();
    }
    for raw in [
        "on",
        "0s",
        "15",
        "{ max = '2h' }",
        "{ while = 'team.stage!=Done' }",
    ] {
        let result = validate_set_value(&key, &parse_set_value(&key, raw));
        assert!(result.is_err(), "invalid global keep-warm accepted: {raw}");
        assert_eq!(
            result.unwrap_err().to_string(),
            "harness.keep_warm must be off or a duration such as 2h"
        );
    }
}

#[test]
fn harness_global_keep_warm_accepts_bare_false_as_off() {
    let key = parse_key("harness.keep_warm").unwrap();
    for raw in ["false", " false "] {
        let parsed = parse_set_value(&key, raw);
        assert_eq!(parsed.as_str(), Some("off"), "{raw}");
        validate_set_value(&key, &parsed).unwrap();
    }
    for raw in ["true", "\"false\"", "'false'"] {
        let result = validate_set_value(&key, &parse_set_value(&key, raw));
        assert!(result.is_err(), "invalid global keep-warm accepted: {raw}");
        assert_eq!(
            result.unwrap_err().to_string(),
            "harness.keep_warm must be off or a duration such as 2h"
        );
    }

    let (dir, editor) = inline_editor("[harness]\nkeep_warm = \"2h\"\n");
    editor.set("harness.keep_warm", "false").unwrap();
    assert_eq!(
        editor.get(Some("harness.keep_warm")).unwrap(),
        toml::Value::String("off".to_owned())
    );
    let written = std::fs::read_to_string(dir.path().join("config.toml")).unwrap();
    assert!(written.contains("keep_warm = \"off\""), "{written}");
}

#[test]
fn harness_keep_warm_floor_validation_accepts_off_and_durations() {
    let floor = parse_key("harness.keep_warm_min_ttl").expect("floor key");
    for value in ["off", "15m", "1h"] {
        validate_set_value(&floor, &Value::from(value)).expect("keep-warm floor");
    }
    for value in [Value::from("on"), Value::from("15"), Value::from(true)] {
        let err = validate_set_value(&floor, &value)
            .expect_err("invalid keep-warm floor")
            .to_string();
        assert_eq!(
            err,
            "harness.keep_warm_min_ttl must be off or a duration such as 15m"
        );
    }
}

#[test]
fn retired_idle_compaction_is_rejected_then_removed_preserving_other_settings() {
    for (mode, has_after) in [
        ("auto", true),
        ("always", false),
        ("on", false),
        ("2h", false),
        ("59m", true),
        ("off", true),
    ] {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("config.toml");
        let after = if has_after {
            "idle_compact_after = \"59m\"\n"
        } else {
            ""
        };
        let text = format!(
            "# keep this\n[harness]\nidle_compact = \"{mode}\"\n{after}compact_instruction = \"keep me\" # retained\n"
        );
        std::fs::write(&path, &text).unwrap();
        let err = crate::config::parse_core_text_strict(&path, &text)
            .err()
            .expect("retired key rejected");
        assert!(err.to_string().contains("run `rimz setup`"));
        let editor = ConfigEditor::new(MachineConfigFiles::from_paths(
            &path,
            dir.path().join("agents-home"),
        ));
        let removed = editor.retire_idle_compact_keys().unwrap();
        assert_eq!(
            removed.contains(&"harness.idle_compact_after".to_owned()),
            has_after
        );
        assert_eq!(
            removed.len(),
            usize::from(has_after) + usize::from(mode != "off")
        );
        let text = std::fs::read_to_string(&path).unwrap();
        assert!(text.contains("# keep this"));
        assert!(text.contains("compact_instruction = \"keep me\" # retained"));
        let config = crate::config::parse_core_text_strict(&path, &text).unwrap();
        assert_eq!(
            serde_json::to_value(config.harness).unwrap()["idle_compact"],
            if mode == "off" { "off" } else { "100k" }
        );
        assert!(editor.retire_idle_compact_keys().unwrap().is_empty());
        assert!(matches!(
            editor.set("harness.idle_compact_after", "59m"),
            Err(ConfigEditErr::UnknownKey { .. })
        ));
    }
}

#[test]
fn retire_idle_compact_keys_preserves_unrecognized_typos() {
    for bad in ["100kk", "1M", "banana", "0", "70%"] {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("config.toml");
        let text = format!("[harness]\nidle_compact = \"{bad}\"\n");
        std::fs::write(&path, &text).unwrap();
        let editor = ConfigEditor::new(MachineConfigFiles::from_paths(
            &path,
            dir.path().join("agents-home"),
        ));
        let removed = editor.retire_idle_compact_keys().unwrap();
        assert!(removed.is_empty(), "{bad}: {removed:?}");
        assert_eq!(std::fs::read_to_string(&path).unwrap(), text);
    }

    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("config.toml");
    std::fs::write(
        &path,
        "[harness]\nidle_compact = \"100kk\"\nidle_compact_after = \"59m\"\n",
    )
    .unwrap();
    let editor = ConfigEditor::new(MachineConfigFiles::from_paths(
        &path,
        dir.path().join("agents-home"),
    ));
    assert_eq!(
        editor.retire_idle_compact_keys().unwrap(),
        vec!["harness.idle_compact_after".to_owned()]
    );
    let after = std::fs::read_to_string(&path).unwrap();
    assert!(after.contains("idle_compact = \"100kk\""), "{after}");
    assert!(!after.contains("idle_compact_after"), "{after}");
}

#[test]
fn gc_older_than_is_a_validated_duration_string() {
    for name in ["gc.older_than", "gc.tmp_grace"] {
        let key = parse_key(name).expect("key");
        let value = parse_set_value(&key, "3d");
        assert_eq!(value.as_str(), Some("3d"));
        validate_set_value(&key, &value).expect("day span");
        for bad in ["0d", "soon"] {
            let result = validate_set_value(&key, &Value::from(bad));
            assert!(result.is_err(), "accepted {name} {bad}");
            assert!(
                result
                    .unwrap_err()
                    .to_string()
                    .contains("use a duration such as 8h or 3d")
            );
        }
    }
    for name in ["gc.tmp_floor_min", "remote.paste_max"] {
        let key = parse_key(name).unwrap();
        let refused = validate_set_value(&key, &Value::from("10x"))
            .expect_err(name)
            .to_string();
        assert!(refused.contains(&format!("{name} ")), "{refused}");
        assert_eq!(parse_set_value(&key, "0").as_str(), Some("0"));
        let value = parse_set_value(&key, "1024");
        assert_eq!(value.as_str(), Some("1024"), "{name}");
        validate_set_value(&key, &value).expect(name);
    }
    let key = parse_key("gc.tmp_floor_percent").unwrap();
    for bad in [-1, 101] {
        assert!(validate_set_value(&key, &Value::from(bad)).is_err());
    }
}

#[test]
fn harness_typing_hold_and_prompt_cache_margin_parse_bare_numbers_as_strings_and_validate() {
    for (name, good, bad) in [
        (
            "harness.typing_hold",
            &["off", "30s"][..],
            &["0", "0s", "soon"][..],
        ),
        (
            "harness.prompt_cache_margin",
            &["1m", "30s"][..],
            &["0", "0s", "off", "soon"][..],
        ),
    ] {
        let key = parse_key(name).unwrap();
        assert_eq!(
            parse_set_value(&key, "0").as_str(),
            Some("0"),
            "{name} must keep bare numbers as strings"
        );
        for raw in good {
            let value = parse_set_value(&key, raw);
            validate_set_value(&key, &value).unwrap_or_else(|err| panic!("{name}={raw}: {err}"));
        }
        for raw in bad {
            let value = parse_set_value(&key, raw);
            let err = validate_set_value(&key, &value)
                .expect_err(&format!("{name}={raw}"))
                .to_string();
            assert!(err.contains(name), "{name}={raw}: {err}");
        }
    }

    let dir = tempfile::tempdir().unwrap();
    let editor = ConfigEditor::new(MachineConfigFiles::from_paths(
        dir.path().join("config.toml"),
        dir.path().join("definitions"),
    ));
    let err = editor
        .set("harness.typing_hold", "0")
        .expect_err("bare 0 must fail with domain message")
        .to_string();
    assert!(
        err.contains("harness.typing_hold must be off or a non-zero duration"),
        "{err}"
    );
    let err = editor
        .set("harness.prompt_cache_margin", "0")
        .expect_err("bare 0 must fail with domain message")
        .to_string();
    assert!(
        err.contains("harness.prompt_cache_margin must be a non-zero duration"),
        "{err}"
    );
}

#[test]
fn subagent_duration_keys_parse_bare_numbers_as_strings_and_validate() {
    for name in [
        "agents.subagents.timeout",
        "agents.subagents.grace",
        "agents.subagents.linger",
    ] {
        let key = parse_key(name).unwrap();
        assert_eq!(
            parse_set_value(&key, "10").as_str(),
            Some("10"),
            "{name} must keep bare numbers as strings"
        );
        let err = validate_set_value(&key, &parse_set_value(&key, "10"))
            .expect_err(name)
            .to_string();
        assert!(err.contains(name), "{name}: {err}");
        let err = validate_set_value(&key, &Value::from("soon"))
            .expect_err(name)
            .to_string();
        assert!(err.contains(name), "{name}: {err}");
    }
    let linger_key = parse_key("agents.subagents.linger").unwrap();
    for bad in ["0s", "59s"] {
        let err = validate_set_value(&linger_key, &Value::from(bad))
            .expect_err(bad)
            .to_string();
        assert!(err.contains("at least 1m"), "{bad}: {err}");
    }
    validate_set_value(&linger_key, &parse_set_value(&linger_key, "1m")).expect("1m floor");
    validate_set_value(&linger_key, &parse_set_value(&linger_key, "15m")).expect("15m");
    let grace_key = parse_key("agents.subagents.grace").unwrap();
    validate_set_value(&grace_key, &parse_set_value(&grace_key, "0s")).expect("0s grace");
    let timeout_key = parse_key("agents.subagents.timeout").unwrap();
    validate_set_value(&timeout_key, &parse_set_value(&timeout_key, "45m")).expect("45m timeout");

    let dir = tempfile::tempdir().unwrap();
    let editor = ConfigEditor::new(MachineConfigFiles::from_paths(
        dir.path().join("config.toml"),
        dir.path().join("definitions"),
    ));
    editor.set("agents.subagents.linger", "5m").unwrap();
    assert_eq!(
        editor
            .get(Some("agents.subagents.linger"))
            .unwrap()
            .as_str(),
        Some("5m")
    );
    assert!(editor.set("agents.subagents.linger", "30s").is_err());
    assert!(editor.set("agents.subagents.linger", "10").is_err());
}

#[test]
fn hibernate_unload_after_parses_bare_numbers_as_strings_and_validates() {
    let key = parse_key("agents.hibernate.unload_after").unwrap();
    assert_eq!(
        parse_set_value(&key, "10").as_str(),
        Some("10"),
        "agents.hibernate.unload_after must keep bare numbers as strings"
    );
    for bad in ["10", "31d", "soon", ""] {
        let err = validate_set_value(&key, &parse_set_value(&key, bad))
            .expect_err(bad)
            .to_string();
        assert!(
            err.contains("agents.hibernate.unload_after"),
            "{bad}: {err}"
        );
    }
    for good in ["off", "0s", "10m", "6h", "30d"] {
        validate_set_value(&key, &parse_set_value(&key, good)).expect(good);
    }

    let dir = tempfile::tempdir().unwrap();
    let editor = ConfigEditor::new(MachineConfigFiles::from_paths(
        dir.path().join("config.toml"),
        dir.path().join("definitions"),
    ));
    editor.set("agents.hibernate.unload_after", "12h").unwrap();
    assert_eq!(
        editor
            .get(Some("agents.hibernate.unload_after"))
            .unwrap()
            .as_str(),
        Some("12h")
    );
    editor.set("agents.hibernate.unload_after", "off").unwrap();
    assert_eq!(
        editor
            .get(Some("agents.hibernate.unload_after"))
            .unwrap()
            .as_str(),
        Some("off")
    );
    assert!(editor.set("agents.hibernate.unload_after", "31d").is_err());
    assert!(editor.set("agents.hibernate.unload_after", "10").is_err());
}

#[test]
fn max_workflow_depth_takes_a_count_from_one_and_refuses_zero_and_text() {
    let dir = tempfile::tempdir().unwrap();
    let editor = ConfigEditor::new(MachineConfigFiles::from_paths(
        dir.path().join("config.toml"),
        dir.path().join("definitions"),
    ));
    editor.set("agents.max-workflow-depth", "4").unwrap();
    assert_eq!(
        editor
            .get(Some("agents.max-workflow-depth"))
            .unwrap()
            .as_integer(),
        Some(4)
    );
    for bad in ["0", "256", "deep"] {
        let error = editor
            .set("agents.max-workflow-depth", bad)
            .expect_err(bad)
            .to_string();
        assert!(
            error.contains("agents.max-workflow-depth must be a whole number from 1 to 255"),
            "{bad}: {error}"
        );
    }
}

#[test]
fn gc_transcript_retention_round_trips_both_forms_and_refuses_invalid_values() {
    let dir = tempfile::tempdir().unwrap();
    let editor = ConfigEditor::new(MachineConfigFiles::from_paths(
        dir.path().join("config.toml"),
        dir.path().join("definitions"),
    ));
    for value in ["forever", "30d", "12h"] {
        let result = editor.set("gc.transcript_retention", value);
        assert!(result.is_ok(), "retention must be editable: {result:?}");
        assert_eq!(
            editor
                .get(Some("gc.transcript_retention"))
                .unwrap()
                .as_str(),
            Some(value)
        );
    }
    for bad in ["never", "0d", "30"] {
        let result = editor.set("gc.transcript_retention", bad);
        assert!(result.is_err(), "accepted {bad}");
        let error = result.unwrap_err().to_string();
        assert!(
            error.contains("gc.transcript_retention")
                && error.contains("forever")
                && error.contains("duration"),
            "{error}"
        );
    }
    assert_eq!(
        editor
            .get(Some("gc.transcript_retention"))
            .unwrap()
            .as_str(),
        Some("12h")
    );
}

#[test]
fn theme_scheme_validation_accepts_bundled_names_and_rejects_auto() {
    let key = parse_key("theme.scheme").expect("key");

    validate_set_value(&key, &Value::from("Afterglow")).expect("bundled theme");
    validate_set_value(&key, &Value::from("0x96f")).expect("numeric-looking bundled theme");

    let err = validate_set_value(&key, &Value::from("auto"))
        .expect_err("auto is no longer a selectable scheme")
        .to_string();
    assert!(
        err.contains("unknown sidebar theme scheme `auto`"),
        "unexpected error: {err}"
    );
}

#[test]
fn glyph_validation_accepts_sets_and_rejects_bad_values() {
    let set = parse_key("theme.glyphs.set").expect("key");
    validate_set_value(&set, &Value::from("unicode")).expect("unicode");
    validate_set_value(&set, &Value::from("nerd_font")).expect("nerd_font");

    let err = validate_set_value(&set, &Value::from("auto"))
        .expect_err("unknown glyph set")
        .to_string();
    assert!(
        err.contains("unknown theme glyph set `auto`"),
        "unexpected error: {err}"
    );

    let leaf = parse_key("theme.glyphs.unicode.tokens.total").expect("key");
    validate_set_value(&leaf, &Value::from("◇")).expect("single-cell glyph");
    validate_set_value(&leaf, &Value::from("\u{efa0} ")).expect("double-width glyph");
    let err = validate_set_value(&leaf, &Value::from("abc"))
        .expect_err("over-wide glyph")
        .to_string();
    assert!(
        err.contains("must occupy one or two terminal cells"),
        "unexpected error: {err}"
    );
}

#[test]
fn sidebar_theme_set_key_is_scheme_shorthand() {
    let key = parse_key("theme").expect("key");
    assert_eq!(
        normalize_set_key(&key, &Value::from("Afterglow")).expect("normalize"),
        parse_key("theme.scheme").expect("scheme key")
    );

    let err = normalize_set_key(&key, &Value::from(256))
        .expect_err("shorthand only accepts a scheme string")
        .to_string();
    assert!(
        err.contains("theme shorthand sets a scheme string"),
        "unexpected error: {err}"
    );
}

#[test]
fn sidebar_glyphs_set_key_is_set_shorthand() {
    let key = parse_key("theme.glyphs").expect("key");
    assert_eq!(
        normalize_set_key(&key, &Value::from("nerd_font")).expect("normalize"),
        parse_key("theme.glyphs.set").expect("glyph set key")
    );

    let err = normalize_set_key(&key, &Value::from(256))
        .expect_err("shorthand only accepts a set string")
        .to_string();
    assert!(
        err.contains("theme.glyphs shorthand sets a glyph set string"),
        "unexpected error: {err}"
    );
}

#[test]
fn inline_account_table_update_preserves_comments_and_siblings() {
    assert_inline_account_update(
        "[accounts.codex]\nteam-2 = {}\n# team one\nteam-1 = { history = \"shared\" }   # hand\n\n[accounts.codex.team-9]\nlabel = 'other'\n\n[notifications]\n# tail\n",
        "[accounts.codex]\nteam-2 = {}\n\n# team one\n[accounts.codex.team-1]   # hand\nhistory = \"standalone\"\nlabel = \"work\"\n\n[accounts.codex.team-9]\nlabel = 'other'\n\n[notifications]\n# tail\n",
    );
}

#[test]
fn inline_multiline_account_comments_stay_with_entries() {
    assert_inline_account_update(
        "[accounts.codex]\nteam-1 = {\n  # pool choice\n  history = \"shared\", # history mode\n  # display choice\n  label = \"a\", # display\n  # after last\n} # hand\n",
        "[accounts.codex]\n\n[accounts.codex.team-1] # hand\n# pool choice\nhistory = \"standalone\" # history mode\n# display choice\nlabel = \"work\" # display\n# after last\n",
    );
}

#[test]
fn inline_multiline_account_brace_comments_survive() {
    assert_inline_account_update(
        "[accounts.codex]\nteam-1 = { # opening\n  history = \"shared\",\n  label = \"a\" # display before closing\n  # after last without comma\n} # closing\n",
        "[accounts.codex]\n\n[accounts.codex.team-1] # closing\n# opening\nhistory = \"standalone\"\nlabel = \"work\" # display before closing\n# after last without comma\n",
    );
}

#[test]
fn inline_multiline_empty_account_comments_follow_header() {
    let (_dir, editor) =
        inline_editor("[accounts.codex]\nteam-1 = { # opening\n  # empty account\n} # closing\n");
    let kind = crate::ids::AgentKind::new_unchecked("codex");
    let name = "team-1".parse().unwrap();
    let update = || editor.upsert_named_account(&kind, &name, None, None, None);
    update().unwrap();
    let path = editor.files.core_path();
    let text = std::fs::read_to_string(path).unwrap();
    assert_eq!(
        text,
        "[accounts.codex]\n\n[accounts.codex.team-1] # closing\n# opening\n# empty account\n"
    );
    let config = MachineConfig::parse_text(path, &text, editor.files.agents_home()).unwrap();
    assert!(config.accounts.codex.contains_key(&name));
    update().unwrap();
    assert_eq!(std::fs::read_to_string(path).unwrap(), text);
}

#[test]
fn inline_multiline_nested_comments_stay_untouched() {
    assert_inline_account_update(
        "[accounts]\ncodex = {\n  # stay inline\n  team-2 = {\n    # nested account\n    history = \"shared\", # nested mode\n  },\n  # converted account\n  team-1 = { history = \"shared\" },\n}\n",
        "[accounts]\n\n[accounts.codex]\n# stay inline\nteam-2 = {\n    # nested account\n    history = \"shared\", # nested mode\n  }\n\n# converted account\n[accounts.codex.team-1]\nhistory = \"standalone\"\nlabel = \"work\"\n",
    );
}

#[test]
fn inline_multiline_dotted_entry_comments_stay_with_lines() {
    assert_inline_account_update(
        "[accounts]\ncodex = {\n  team-3 = {}, # beside team-3\n  # over dotted\n  team-2.label = \"x\", # beside dotted\n  team-2.history = \"shared\" # before comma\n  , # beside second\n  team-1 = {},\n}\n",
        "[accounts]\n\n[accounts.codex]\nteam-3 = {} # beside team-3\n# over dotted\nteam-2.label = \"x\" # beside dotted\nteam-2.history = \"shared\" # before comma\n# beside second\n\n[accounts.codex.team-1]\nhistory = \"standalone\"\nlabel = \"work\"\n",
    );
}

#[test]
fn inline_provider_table_update_converts_only_the_named_path() {
    assert_inline_account_update(
        "[accounts]\ncodex = { team-2 = {}, team-1 = { history = \"shared\" } } # provider\n\n[notifications]\n# tail\n",
        "[accounts]\n\n[accounts.codex] # provider\nteam-2 = {}\n\n[accounts.codex.team-1]\nhistory = \"standalone\"\nlabel = \"work\"\n\n[notifications]\n# tail\n",
    );
}

#[test]
fn inline_root_table_update_precedes_existing_sections() {
    assert_inline_account_update(
        "# accounts here\naccounts = { codex = { team-2 = {}, team-1 = { history = \"shared\" } } }  # root\n\n[notifications]\n# tail\n",
        "\n# accounts here\n[accounts]  # root\n\n[accounts.codex]\nteam-2 = {}\n\n[accounts.codex.team-1]\nhistory = \"standalone\"\nlabel = \"work\"\n\n[notifications]\n# tail\n",
    );
}

fn inline_editor(seed: &str) -> (tempfile::TempDir, ConfigEditor) {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("config.toml");
    std::fs::write(&path, seed).unwrap();
    let editor = ConfigEditor::new(MachineConfigFiles::from_paths(
        &path,
        dir.path().join("agents-home"),
    ));
    (dir, editor)
}

fn assert_inline_account_update(seed: &str, expected: &str) {
    let (_dir, editor) = inline_editor(seed);
    let kind = crate::ids::AgentKind::new_unchecked("codex");
    let name = "team-1".parse().unwrap();
    let update = || {
        editor.upsert_named_account(
            &kind,
            &name,
            None,
            Some(super::super::AccountHistory::Standalone),
            Some("work"),
        )
    };
    let result = update();
    assert!(
        result.is_ok(),
        "inline account must be editable: {result:?}"
    );
    let path = editor.files.core_path();
    let text = std::fs::read_to_string(path).unwrap();
    assert_eq!(text, expected);
    assert_eq!(text.matches("[accounts.codex.team-1]").count(), 1);
    let config = MachineConfig::parse_text(path, &text, editor.files.agents_home()).unwrap();
    assert_eq!(config.accounts.codex[&name].history.as_str(), "standalone");
    assert_eq!(config.accounts.codex[&name].label.as_deref(), Some("work"));
    update().unwrap();
    assert_eq!(std::fs::read_to_string(path).unwrap(), text);
}

#[test]
fn inline_account_label_clear_keeps_an_empty_declaration() {
    let (_dir, editor) = inline_editor("[accounts.claude]\npersonal = { label = \"work\" }\n");
    let kind = crate::ids::AgentKind::new_unchecked("claude");
    let name = "personal".parse().unwrap();
    let result = editor.upsert_named_account(&kind, &name, None, None, Some(""));
    assert!(result.is_ok(), "inline label must clear: {result:?}");
    let path = editor.files.core_path();
    let text = std::fs::read_to_string(path).unwrap();
    assert_eq!(text, "[accounts.claude]\n\n[accounts.claude.personal]\n");
    let config = MachineConfig::parse_text(path, &text, editor.files.agents_home()).unwrap();
    assert!(config.accounts.claude.contains_key(&name));
    assert_eq!(config.accounts.claude[&name].label, None);
}

#[test]
fn inline_account_no_field_update_preserves_the_declaration() {
    for fields in ["", "history = 'standalone', label = 'work'"] {
        let (_dir, editor) = inline_editor(&format!("[accounts.codex]\nteam-1 = {{ {fields} }}\n"));
        let result = editor.upsert_named_account(
            &crate::ids::AgentKind::new_unchecked("codex"),
            &"team-1".parse().unwrap(),
            None,
            None,
            None,
        );
        assert!(
            result.is_ok(),
            "inline declaration must survive: {result:?}"
        );
        let path = editor.files.core_path();
        let text = std::fs::read_to_string(path).unwrap();
        assert!(text.contains("[accounts.codex.team-1]\n"), "{text}");
        let config = MachineConfig::parse_text(path, &text, editor.files.agents_home()).unwrap();
        let account = &config.accounts.codex["team-1"];
        assert_eq!(
            account.label.as_deref(),
            (!fields.is_empty()).then_some("work")
        );
        assert_eq!(
            account.history.as_str(),
            if fields.is_empty() {
                "shared"
            } else {
                "standalone"
            }
        );
    }
}

#[test]
fn inline_config_set_converts_account_and_other_containers() {
    for (seed, key, value, expected) in [
        (
            "[accounts.codex]\nteam-1 = { history = 'shared' }\n",
            "accounts.codex.team-1.label",
            "work",
            "[accounts.codex]\n\n[accounts.codex.team-1]\nhistory = 'shared'\nlabel = \"work\"\n",
        ),
        (
            "harness = { auto_compact = 'off' } # harness\n\n[notifications]\n",
            "harness.auto_compact",
            "200k",
            "[harness] # harness\nauto_compact = \"200k\"\n\n[notifications]\n",
        ),
    ] {
        let (_dir, editor) = inline_editor(seed);
        let result = editor.set(key, value);
        assert!(
            result.is_ok(),
            "inline config path must be editable: {result:?}"
        );
        assert_eq!(
            std::fs::read_to_string(editor.files.core_path()).unwrap(),
            expected
        );
    }
}

#[test]
fn non_table_account_segment_still_fails_with_document_shape() {
    let (_dir, editor) = inline_editor("[accounts]\nclaude = 'not a table'\n");
    assert!(matches!(
        editor.upsert_named_account(
            &crate::ids::AgentKind::new_unchecked("claude"),
            &"personal".parse().unwrap(),
            None,
            None,
            None,
        ),
        Err(ConfigEditErr::DocumentShape { segment }) if segment == "claude"
    ));
}

#[test]
fn inline_account_use_converts_the_selection_table() {
    let (_dir, editor) = inline_editor("[accounts]\nuse = { claude = 'work' } # selection\n");
    let result = editor.use_account(
        &crate::ids::AgentKind::new_unchecked("claude"),
        &"personal".parse().unwrap(),
    );
    assert!(
        result.is_ok(),
        "inline selection must be editable: {result:?}"
    );
    assert_eq!(
        std::fs::read_to_string(editor.files.core_path()).unwrap(),
        "[accounts]\n\n[accounts.use] # selection\nclaude = \"personal\"\n"
    );
}

#[test]
fn inline_account_removal_drops_only_empty_provider_tables() {
    for seed in [
        "[accounts]\ncodex = { team-1 = {}, team-2 = {} }\n",
        "accounts = { codex = { team-1 = {}, team-2 = {} } }\n",
    ] {
        let (_dir, editor) = inline_editor(seed);
        let kind = crate::ids::AgentKind::new_unchecked("codex");
        let result = editor.remove_named_account(&kind, &"team-1".parse().unwrap());
        assert!(
            matches!(result, Ok(true)),
            "inline account must be removable: {result:?}"
        );
        let text = std::fs::read_to_string(editor.files.core_path()).unwrap();
        assert!(
            !text.contains("team-1") && text.contains("team-2 = {}"),
            "{text}"
        );
        editor
            .remove_named_account(&kind, &"team-2".parse().unwrap())
            .unwrap();
        let text = std::fs::read_to_string(editor.files.core_path()).unwrap();
        assert!(
            !text.contains("codex"),
            "empty provider table remains: {text}"
        );
    }
}

#[test]
fn inline_first_account_is_placed_beside_its_section() {
    for seed in [
        "[accounts]\ncodex = { team-2 = {} }\n\n[notifications]\n# tail\n",
        "accounts = { codex = { team-2 = {} } }\n\n[notifications]\n# tail\n",
    ] {
        let (_dir, editor) = inline_editor(seed);
        let result = editor.upsert_named_account(
            &crate::ids::AgentKind::new_unchecked("codex"),
            &"team-1".parse().unwrap(),
            None,
            None,
            None,
        );
        assert!(
            result.is_ok(),
            "inline provider must allow a first add: {result:?}"
        );
        let text = std::fs::read_to_string(editor.files.core_path()).unwrap();
        assert!(
            text.contains("team-2 = {}\n\n[accounts.codex.team-1]\n\n[notifications]\n# tail\n"),
            "{text}"
        );
    }
}

#[test]
fn removing_named_account_restores_template_comments() {
    let (dir, editor) = inline_editor(Kind::Core.template());
    let claude = crate::ids::AgentKind::new_unchecked("claude");
    let work = "work".parse().unwrap();
    editor
        .upsert_named_account(&claude, &work, Some(&dir.path().join("work")), None, None)
        .unwrap();
    assert!(editor.remove_named_account(&claude, &work).unwrap());
    assert_eq!(
        std::fs::read_to_string(editor.files.core_path()).unwrap(),
        Kind::Core.template()
    );
}

#[test]
fn clearing_account_selection_restores_template_comments() {
    let (_dir, editor) = inline_editor(Kind::Core.template());
    let codex = crate::ids::AgentKind::new_unchecked("codex");
    editor.set("accounts.use.codex", "personal").unwrap();
    editor
        .use_account(&codex, &"default".parse().unwrap())
        .unwrap();
    assert_eq!(
        std::fs::read_to_string(editor.files.core_path()).unwrap(),
        Kind::Core.template()
    );
}

#[test]
fn named_account_edits_preserve_comments_and_sibling_account_keys() {
    let dir = tempfile::tempdir().expect("tempdir");
    let path = dir.path().join("config.toml");
    std::fs::write(
        &path,
        "# my machine\n[accounts.budget]\nclaude = \"100/day\" # the cap\n\n[accounts.usage_limit_usd]\n# ceilings\n\n[notifications]\n",
    )
    .expect("write config");
    let editor = ConfigEditor::new(MachineConfigFiles::from_paths(
        &path,
        dir.path().join("agents-home"),
    ));
    let claude = crate::ids::AgentKind::new_unchecked("claude");
    let work = "work".parse::<crate::ids::LoginName>().unwrap();
    let personal = "personal".parse::<crate::ids::LoginName>().unwrap();

    editor
        .upsert_named_account(
            &claude,
            &work,
            Some(Path::new("/srv/homes/work")),
            None,
            None,
        )
        .expect("declare work");
    editor
        .upsert_named_account(&claude, &personal, None, None, None)
        .expect("declare personal");
    let text = std::fs::read_to_string(&path).expect("read config");
    assert!(text.contains("# my machine"), "{text}");
    assert!(text.contains("claude = \"100/day\" # the cap"), "{text}");
    let parsed: crate::config::AccountsConfig = toml::from_str::<toml::Table>(&text)
        .expect("parse")["accounts"]
        .clone()
        .try_into()
        .expect("accounts");
    assert_eq!(
        parsed.claude["work"].home.as_deref(),
        Some(Path::new("/srv/homes/work"))
    );
    assert_eq!(parsed.claude["personal"].home, None);
    assert!(!text.contains("history"), "{text}");
    assert!(!text.contains("[accounts.claude]"), "{text}");
    assert!(
        text.contains("[accounts.usage_limit_usd]\n# ceilings\n\n[accounts.claude.work]\n"),
        "a declared account follows the accounts section and its comments: {text}"
    );
    assert!(
        text.find("[accounts.claude.personal]") < text.find("\n\n[notifications]"),
        "{text}"
    );

    editor
        .upsert_named_account(
            &claude,
            &work,
            None,
            Some(crate::config::AccountHistory::Standalone),
            None,
        )
        .expect("set history");
    let edited = std::fs::read_to_string(&path).expect("read config");
    assert_eq!(
        edited,
        text.replace(
            "home = \"/srv/homes/work\"\n",
            "home = \"/srv/homes/work\"\nhistory = \"standalone\"\n"
        ),
        "only the history field changes"
    );

    assert!(editor.remove_named_account(&claude, &work).expect("remove"));
    assert!(
        !editor
            .remove_named_account(&claude, &work)
            .expect("remove twice")
    );
    let text = std::fs::read_to_string(&path).expect("read config");
    assert!(text.contains("# my machine"), "{text}");
    assert!(text.contains("claude = \"100/day\" # the cap"), "{text}");
    assert!(text.contains("[accounts.claude.personal]"), "{text}");
    assert!(!text.contains("work"), "{text}");

    assert!(
        editor
            .remove_named_account(&claude, &personal)
            .expect("remove last")
    );
    let text = std::fs::read_to_string(&path).expect("read config");
    assert!(!text.contains("[accounts.claude"), "{text}");
    assert!(text.contains("[accounts.budget]"), "{text}");
}

#[test]
fn account_label_edits_preserve_comments_siblings_and_strict_loads() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("config.toml");
    let original = "# machine\n[accounts.codex.team]\nhome = '/srv/team' # home\nhistory = 'standalone'\n\n[accounts.codex.other]\n# sibling\n";
    std::fs::write(&path, original).unwrap();
    let editor = ConfigEditor::new(MachineConfigFiles::from_paths(
        &path,
        dir.path().join("agents-home"),
    ));
    let kind = crate::ids::AgentKind::new_unchecked("codex");
    let name = "team".parse().unwrap();
    editor
        .upsert_named_account(&kind, &name, None, None, Some("work"))
        .unwrap();
    let labelled = std::fs::read_to_string(&path).unwrap();
    assert_eq!(
        labelled,
        original.replace(
            "history = 'standalone'\n",
            "history = 'standalone'\nlabel = \"work\"\n"
        )
    );
    editor
        .upsert_named_account(&kind, &name, None, None, None)
        .unwrap();
    assert_eq!(std::fs::read_to_string(&path).unwrap(), labelled);
    editor
        .upsert_named_account(&kind, &name, None, None, Some(""))
        .unwrap();
    assert_eq!(std::fs::read_to_string(&path).unwrap(), original);

    std::fs::write(
        &path,
        original.replace(
            "history = 'standalone'\n",
            "history = 'standalone'\nlabel = ''\n",
        ),
    )
    .unwrap();
    let machine = MachineConfig::load_from(&path, &dir.path().join("agents-home"));
    assert!(
        machine.is_ok(),
        "an invalid display label never breaks strict loading: {machine:?}"
    );
    editor.set("accounts.codex.team.history", "shared").unwrap();
    let edited = std::fs::read_to_string(&path).unwrap();
    assert!(
        edited.contains("label = ''") && edited.contains("history = \"shared\""),
        "{edited}"
    );
    assert!(editor.set("accounts.codex.team.label", " work").is_err());
    assert_eq!(std::fs::read_to_string(&path).unwrap(), edited);
}

#[test]
fn machine_selection_edits_preserve_comments_and_clear_on_removal() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("config.toml");
    std::fs::write(&path, "# machine\n[accounts.budget]\ncodex = \"25/day\" # cap\n[accounts.codex.work]\n[accounts.codex.personal]\n").unwrap();
    let editor = ConfigEditor::new(MachineConfigFiles::from_paths(
        &path,
        dir.path().join("agents"),
    ));
    let kind = crate::ids::AgentKind::new_unchecked("codex");
    let work = "work".parse().unwrap();
    editor.set("accounts.use.codex", "work").unwrap();
    assert_eq!(
        editor.get(Some("accounts.use.codex")).unwrap().as_str(),
        Some("work")
    );
    assert!(editor.set("accounts.use", "{}").is_err());
    assert!(editor.set("accounts.use.codex.extra", "work").is_err());
    assert!(editor.get(Some("accounts.use.codex.extra")).is_err());
    editor
        .use_account(&kind, &crate::ids::LoginName::default_login())
        .unwrap();
    let cleared = std::fs::read_to_string(&path).unwrap();
    assert!(!cleared.contains("[accounts.use]"), "{cleared}");
    assert!(
        cleared.contains("# machine")
            && cleared.contains("# cap")
            && cleared.contains("[accounts.codex.work]"),
        "{cleared}"
    );
    editor
        .use_account(&kind, &crate::ids::LoginName::default_login())
        .unwrap();
    assert_eq!(std::fs::read_to_string(&path).unwrap(), cleared);
    editor.use_account(&kind, &work).unwrap();
    editor
        .remove_named_account(&kind, &"personal".parse().unwrap())
        .unwrap();
    assert_eq!(
        editor.get(Some("accounts.use.codex")).unwrap().as_str(),
        Some("work")
    );
    editor
        .upsert_named_account(&kind, &"personal".parse().unwrap(), None, None, None)
        .unwrap();
    editor.remove_named_account(&kind, &work).unwrap();
    let text = std::fs::read_to_string(&path).unwrap();
    assert!(!text.contains("[accounts.use]"), "{text}");
    assert!(
        text.contains("# machine")
            && text.contains("# cap")
            && text.contains("[accounts.codex.personal]"),
        "{text}"
    );
}

#[test]
fn machine_selection_numeric_and_boolean_names_stay_strings() {
    let dir = tempfile::tempdir().unwrap();
    let editor = ConfigEditor::new(MachineConfigFiles::from_paths(
        dir.path().join("config.toml"),
        dir.path().join("agents"),
    ));
    let kind = crate::ids::AgentKind::new_unchecked("codex");
    for name in ["123", "true"] {
        editor.use_account(&kind, &name.parse().unwrap()).unwrap();
        assert_eq!(
            editor.get(Some("accounts.use.codex")).unwrap().as_str(),
            Some(name)
        );
    }
}

#[test]
fn account_tables_land_beside_the_templated_accounts_block() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("config.toml");
    let editor = ConfigEditor::new(MachineConfigFiles::from_paths(
        &path,
        dir.path().join("agents-home"),
    ));
    let codex = crate::ids::AgentKind::new_unchecked("codex");
    let rimio = "rimio".parse::<crate::ids::LoginName>().unwrap();

    editor
        .upsert_named_account(&codex, &rimio, None, None, None)
        .unwrap();
    editor.use_account(&codex, &rimio).unwrap();
    let text = std::fs::read_to_string(&path).unwrap();
    let at = |needle: &str| {
        text.find(needle)
            .unwrap_or_else(|| panic!("missing {needle:?}: {text}"))
    };
    assert!(
        at("\n[accounts.usage_limit_usd]\n# Display-only") < at("## [accounts.use]"),
        "the section's own comments stay under its header: {text}"
    );
    assert!(
        at("## [accounts.use]") < at("\n[accounts.codex.rimio]\n"),
        "{text}"
    );
    assert!(
        at("\n[accounts.codex.rimio]\n") < at("\n[accounts.use]\ncodex = \"rimio\"\n"),
        "{text}"
    );
    assert!(
        at("codex = \"rimio\"\n\n[notifications]\n# enabled") > at("\n[accounts.use]\n"),
        "{text}"
    );
    assert_eq!(
        MachineConfig::load_from(&path, editor.files.agents_home())
            .unwrap()
            .accounts
            .use_accounts
            .get(&codex)
            .map(|name| name.as_str().to_owned()),
        Some("rimio".to_owned())
    );
}

fn unset_editor(dir: &tempfile::TempDir) -> ConfigEditor {
    ConfigEditor::new(MachineConfigFiles::from_paths(
        dir.path().join("config.toml"),
        dir.path().join("definitions"),
    ))
}

#[test]
fn unset_after_set_restores_the_template_line() {
    let dir = tempfile::tempdir().unwrap();
    let editor = unset_editor(&dir);
    let path = editor.files().path(Kind::Theme);

    editor
        .set("theme.display.highlight_steps.band", "128")
        .unwrap();
    assert_eq!(
        editor.unset("theme.display.highlight_steps.band").unwrap(),
        "unset theme.display.highlight_steps.band  (was 128; default 5)"
    );
    assert_eq!(
        std::fs::read_to_string(&path).unwrap(),
        Kind::Theme.template()
    );

    editor.set("theme.selection_bg", "#2f3b63").unwrap();
    assert_eq!(
        editor.unset("theme.selection_bg").unwrap(),
        "unset theme.selection_bg  (was \"#2f3b63\"; now the scheme default)"
    );
    assert_eq!(
        std::fs::read_to_string(&path).unwrap(),
        Kind::Theme.template()
    );
}

#[test]
fn unset_table_key_clears_every_key_under_it_and_keeps_the_header() {
    let dir = tempfile::tempdir().unwrap();
    let editor = unset_editor(&dir);
    let path = editor.files().path(Kind::Theme);
    editor
        .set("theme.display.highlight_steps.band", "128")
        .unwrap();
    editor
        .set("theme.display.highlight_steps.wash", "3")
        .unwrap();

    assert_eq!(
        editor.unset("theme.display.highlight_steps").unwrap(),
        "unset theme.display.highlight_steps  \
         (was { band = 128, wash = 3 }; default { band = 5, indexed = 4, wash = 1 })"
    );
    assert_eq!(
        std::fs::read_to_string(&path).unwrap(),
        Kind::Theme.template()
    );
}

#[test]
fn unset_of_a_whole_entry_table_removes_its_header() {
    let dir = tempfile::tempdir().unwrap();
    let editor = unset_editor(&dir);
    let path = editor.files().path(Kind::Theme);
    editor
        .set(
            "theme.display.context_meter.red",
            "{ percent = 90, tokens = 400000 }",
        )
        .unwrap();

    let receipt = editor.unset("theme.display.context_meter.red").unwrap();

    assert!(
        receipt.starts_with(
            "unset theme.display.context_meter.red  (was { percent = 90, tokens = 400000 }; "
        ),
        "{receipt}"
    );
    let rendered = std::fs::read_to_string(&path).unwrap();
    assert!(!rendered.contains("context_meter.red]"), "{rendered}");
    for comment in [
        "# Agent-card context meter geometry",
        "## yellow = { percent = 70",
    ] {
        assert!(
            rendered.contains(comment),
            "section comment {comment} must survive unset after set moved it beside the block: {rendered}"
        );
    }

    for parent in ["theme.display.context_meter", "theme.display"] {
        editor
            .set(
                "theme.display.context_meter.red",
                "{ percent = 90, tokens = 400000 }",
            )
            .unwrap();
        let receipt = editor.unset(parent).unwrap();
        assert!(
            receipt.starts_with(&format!("unset {parent}  (was ")),
            "{receipt}"
        );
        let rendered = std::fs::read_to_string(&path).unwrap();
        assert!(
            !rendered.contains("context_meter.red]"),
            "unsetting parent {parent} must remove whole-entry table: {rendered}"
        );
    }

    std::fs::write(
        &path,
        "[theme.display.context_meter]\n# keep me\nred = { percent = 90, tokens = 400000 }\n",
    )
    .unwrap();
    editor.unset("theme.display.context_meter").unwrap();
    let rendered = std::fs::read_to_string(&path).unwrap();
    assert!(
        rendered.contains("# keep me"),
        "inline entry unset under parent must keep leading comment: {rendered}"
    );
    assert!(!rendered.contains("percent = 90"), "{rendered}");
}

#[test]
fn unset_of_an_absent_key_is_unchanged_and_writes_nothing() {
    let dir = tempfile::tempdir().unwrap();
    let editor = unset_editor(&dir);
    let path = editor.files().path(Kind::Theme);

    assert_eq!(
        editor.unset("theme.selection_bg").unwrap(),
        "unset theme.selection_bg  (unchanged)"
    );
    assert!(!path.exists());

    std::fs::write(&path, Kind::Theme.template()).unwrap();
    for key in ["theme.selection_bg", "theme.display.highlight_steps"] {
        assert_eq!(
            editor.unset(key).unwrap(),
            format!("unset {key}  (unchanged)")
        );
    }
    assert_eq!(
        std::fs::read_to_string(&path).unwrap(),
        Kind::Theme.template()
    );
}

#[test]
fn unset_expands_the_theme_shorthand() {
    let dir = tempfile::tempdir().unwrap();
    let editor = unset_editor(&dir);
    editor.set("theme", "Catppuccin Mocha").unwrap();

    let receipt = editor.unset("theme").unwrap();

    assert_eq!(
        receipt,
        "unset theme.scheme  (was \"Catppuccin Mocha\"; default \"TokyoNight Night\")"
    );
    assert!(matches!(
        editor.get(Some("theme.scheme")),
        Err(ConfigEditErr::UnsetKey { .. })
    ));
}

#[test]
fn unset_keeps_comments_and_restores_no_line_outside_its_section() {
    let dir = tempfile::tempdir().unwrap();
    let editor = unset_editor(&dir);
    let path = editor.files().path(Kind::Theme);
    std::fs::write(
        &path,
        "[theme]\n# my pick\nselection_bg = \"#111111\" # dark\n\n\
         [theme.display]\n# steps\nhighlight_steps.band = 9\nmax_cols = 60\n",
    )
    .unwrap();

    assert_eq!(
        editor.unset("theme.display.highlight_steps.band").unwrap(),
        "unset theme.display.highlight_steps.band  (was 9; default 5)"
    );
    editor.unset("theme.selection_bg").unwrap();

    let selection_line = Kind::Theme
        .template()
        .lines()
        .find(|line| line.starts_with("## selection_bg = "))
        .unwrap();
    assert_eq!(
        std::fs::read_to_string(&path).unwrap(),
        format!(
            "[theme]\n# my pick\n{selection_line}\n\n\
             [theme.display]\n# steps\nmax_cols = 60\n"
        )
    );
}

#[test]
fn unset_inside_an_inline_table_keeps_its_siblings() {
    let dir = tempfile::tempdir().unwrap();
    let editor = unset_editor(&dir);
    let path = editor.files().path(Kind::Theme);
    std::fs::write(
        &path,
        "[theme.display]\nhighlight_steps = { band = 9, wash = 2 }\n",
    )
    .unwrap();

    editor.unset("theme.display.highlight_steps.band").unwrap();

    let rendered = std::fs::read_to_string(&path).unwrap();
    let doc: toml::Table = toml::from_str(&rendered).unwrap();
    let steps = &doc["theme"]["display"]["highlight_steps"];
    assert_eq!(steps.get("band"), None, "{rendered}");
    assert_eq!(steps["wash"].as_integer(), Some(2), "{rendered}");
}

#[test]
fn config_edit_refuses_retired_sidebar_trunk_with_replacement_hint() {
    let dir = tempfile::tempdir().unwrap();
    let editor = unset_editor(&dir);
    let results: Vec<_> = [
        ("set", editor.set("sidebar.trunk", "develop").err()),
        ("get", editor.get(Some("sidebar.trunk")).err()),
        ("unset", editor.unset("sidebar.trunk").err()),
    ]
    .into_iter()
    .map(|(verb, err)| {
        let message = err.as_ref().map(ToString::to_string);
        let is_unknown = matches!(
            err,
            Some(ConfigEditErr::UnknownKey { ref key }) if key == "sidebar.trunk"
        );
        let has_retired = message.as_deref().is_some_and(|m| {
            m.contains("retired") && m.contains("git remote set-head origin <branch>")
        });
        (verb, is_unknown, has_retired, message)
    })
    .collect();
    for (verb, is_unknown, has_retired, message) in results {
        assert!(
            is_unknown && has_retired,
            "{verb} sidebar.trunk: {message:?}"
        );
    }
}

#[test]
fn config_edit_refuses_retired_throttle_check_keys_with_replacement_hint() {
    let dir = tempfile::tempdir().unwrap();
    let editor = unset_editor(&dir);
    let core = editor.files().core_path().to_path_buf();
    for (key, value) in [
        ("throttle.check", "capacity"),
        ("throttle.check-timeout", "30s"),
    ] {
        let expected = format!(
            "config key `{key}` is retired; delete it from ~/.rimz/config.toml; `[middleware] launch` replaces it"
        );
        for (verb, result) in [
            ("set", editor.set(key, value).map(|_| ())),
            ("get", editor.get(Some(key)).map(|_| ())),
            ("unset", editor.unset(key).map(|_| ())),
        ] {
            let err = result.expect_err(&format!("{verb} {key} must refuse"));
            let message = err.to_string();
            assert!(
                matches!(&err, ConfigEditErr::UnknownKey { key: refused } if refused == key),
                "{verb} {key}: expected UnknownKey({key:?}), got {err:?}"
            );
            assert_eq!(message, expected, "{verb} {key}: {message}");
        }
    }
    assert!(
        !core.exists(),
        "retired throttle leaf refusals must not write {}",
        core.display()
    );

    let original = "[throttle]\nstagger = \"30s\"\n";
    std::fs::write(&core, original).unwrap();
    let removed = format!(
        "removed config key in {}: `[throttle] check` and `check-timeout` were removed; delete them from this file; `[middleware] launch` replaces them",
        core.display()
    );
    for value in ["{ check = \"true\" }", "{ check-timeout = \"30s\" }"] {
        let message = editor
            .set("throttle", value)
            .expect_err(&format!("set throttle {value} must refuse"))
            .to_string();
        assert_eq!(
            message,
            format!("invalid value {value} for `throttle`: {removed}"),
            "set throttle {value}: {message}"
        );
        assert_eq!(
            std::fs::read_to_string(&core).unwrap(),
            original,
            "set throttle {value} must leave config.toml unchanged"
        );
    }

    std::fs::write(&core, "[throttle]\ncheck = \"true\"\n").unwrap();
    editor.unset("throttle").expect("unset throttle");
    let after_unset = std::fs::read_to_string(&core).unwrap();
    let loaded = MachineConfig::load_from(&core, editor.files().agents_home())
        .expect("config loads once the table holding a retired key is unset");
    assert!(loaded.throttle.is_empty(), "after unset: {after_unset}");
}

#[test]
fn config_edit_refuses_retired_lsp_kill_floor_with_replacement_hint() {
    let dir = tempfile::tempdir().unwrap();
    let editor = unset_editor(&dir);
    let core = editor.files().core_path().to_path_buf();
    let key = "lsp.kill-floor-percent";
    let expected = "config key `lsp.kill-floor-percent` is retired; the watchdog now stops servers at the reserve (`reserve-percent`, `reserve-min`)";
    for (verb, result) in [
        ("set", editor.set(key, "20").map(|_| ())),
        ("get", editor.get(Some(key)).map(|_| ())),
        ("unset", editor.unset(key).map(|_| ())),
    ] {
        let err = result.expect_err(&format!("{verb} {key} must refuse"));
        assert!(
            matches!(&err, ConfigEditErr::UnknownKey { key: refused } if refused == key),
            "{verb} {key}: expected UnknownKey({key:?}), got {err:?}"
        );
        assert_eq!(err.to_string(), expected, "{verb} {key}");
    }
    assert!(
        !core.exists(),
        "retired lsp floor refusal must not write {}",
        core.display()
    );
}

#[test]
fn unset_refuses_what_set_refuses_and_named_accounts() {
    let dir = tempfile::tempdir().unwrap();
    let editor = unset_editor(&dir);
    let core = editor.files().core_path().to_path_buf();
    std::fs::write(&core, "[accounts.claude.work]\nlabel = \"Work\"\n").unwrap();

    assert!(matches!(
        editor.unset("theme.nope"),
        Err(ConfigEditErr::UnknownKey { key }) if key == "theme.nope"
    ));
    assert_eq!(
        editor.set("theme.nope", "1").unwrap_err().to_string(),
        "unknown config key `theme.nope`"
    );
    for (key, leaf) in [
        ("resume.auto_redeem", "level"),
        ("resume.auto_redeem_min_gain", "min_gain"),
        ("resume.spend_order", "spend_order"),
    ] {
        for error in [
            editor.set(key, "true").expect_err(key),
            editor.get(Some(key)).expect_err(key),
            editor.unset(key).expect_err(key),
        ] {
            assert!(
                matches!(&error, ConfigEditErr::UnknownKey { key: refused } if refused == key),
                "{key}: {error:?}"
            );
            let message = error.to_string();
            assert!(
                message.contains(&format!("set `{leaf}` under `[harness.auto_redeem]`")),
                "{key}: {message}"
            );
        }
    }
    assert!(matches!(
        editor.unset("theme..scheme"),
        Err(ConfigEditErr::InvalidKey(_))
    ));
    for (key, reason) in [
        ("agents.profiles.coder", "edit "),
        ("notifications.handler", "is an array of tables"),
        ("palette", "contains the array of tables `palette.pins`"),
        ("palette.pins", "is an array of tables"),
        ("palette.pins.profile", "is an array of tables"),
        ("loop", "is the whole of"),
        ("accounts.claude.work", "rimz accounts remove claude work"),
        ("accounts.claude", "rimz accounts remove claude <name>"),
    ] {
        let error = editor.unset(key).expect_err(key);
        let ConfigEditErr::InvalidKey(message) = &error else {
            panic!("{key}: expected InvalidKey, got {error:?}");
        };
        assert!(message.contains(reason), "{key}: {message}");
    }
    assert_eq!(
        editor.unset("accounts.claude.work.label").unwrap(),
        "unset accounts.claude.work.label  (was \"Work\"; no default)"
    );
    assert_eq!(
        std::fs::read_to_string(&core).unwrap(),
        "[accounts.claude.work]\n"
    );
}

#[test]
fn setting_a_removed_trigger_on_a_task_is_refused_with_its_replacement() {
    let dir = tempfile::tempdir().unwrap();
    let files =
        MachineConfigFiles::from_paths(dir.path().join("config.toml"), dir.path().join("agents"));
    let editor = ConfigEditor::new(files);
    let signal = "a task no longer fires on `signal`: fire on a state with `when`, or have a \
                  workflow `subscribe` to the signal";
    for (field, value, detail) in [
        (
            "every",
            "1h",
            "a task no longer fires on `every`: write the interval as a `cron` expression \
             (`*/30 * * * *` for every 30 minutes)",
        ),
        (
            "in",
            "1h",
            "a task no longer fires on `in`: write the delay as `rimz loop add --at`",
        ),
        ("signal", "ci.failed", signal),
        ("match", "{ branch = \"main\" }", signal),
    ] {
        let key = format!("loop.tasks.x.{field}");
        let err = editor.set(&key, value).expect_err(field);
        assert_eq!(err.to_string(), format!("{key}: {detail}"));
    }
    assert!(!dir.path().join("loop.toml").exists(), "nothing is written");
}

#[test]
fn capacity_override_set_refuses_invalid_entries_and_round_trips_get_and_unset() {
    let dir = tempfile::tempdir().unwrap();
    let files =
        MachineConfigFiles::from_paths(dir.path().join("config.toml"), dir.path().join("agents"));
    let editor = ConfigEditor::new(files);

    for (key, value) in [
        ("accounts.capacity", "{}"),
        ("accounts.capacity.codex", "{}"),
        ("accounts.capacity.nope.pro.units", "100"),
        ("accounts.capacity.agy.ultra.units", "500"),
        ("accounts.capacity.agy.ultra", "{ units = 500 }"),
        ("accounts.capacity.copilot.pro.units", "100"),
        (
            "accounts",
            "{ capacity = { codex = { plus = { units = 0 } } } }",
        ),
        (
            "accounts",
            "{ capacity = { agy = { ultra = { units = 500 } } } }",
        ),
        ("accounts.capacity.codex.bogus.units", "100"),
        ("accounts.capacity.codex.team_standard", "160"),
        (
            "accounts.capacity.codex.team_standard",
            "{ until = \"2026-12-31\" }",
        ),
        ("accounts.capacity.codex.team_standard", "{ units = 0 }"),
        (
            "accounts.capacity.codex.team_standard",
            "{ units = 160, extra = true }",
        ),
        (
            "accounts.capacity.codex.team_standard",
            "{ units = 160, until = 2026-12-31T00:00:00Z }",
        ),
        ("accounts.capacity.codex.team_standard.units", "0"),
        ("accounts.capacity.codex.team_standard.units", "-5"),
        ("accounts.capacity.codex.team_standard.units", "\"160\""),
        ("accounts.capacity.codex.team_standard.until", "2026-12-31"),
        (
            "accounts.capacity.codex.team_standard.until",
            "2026-12-31T00:00:00Z",
        ),
        ("accounts.capacity.codex.team_standard.extra", "1"),
    ] {
        let refusal = editor
            .set(key, value)
            .expect_err(&format!("expected refusal for {key} = {value}"))
            .to_string();
        assert!(
            !refusal.contains("entry ignored"),
            "a refused write is not an ignored entry: {refusal}"
        );
    }

    editor
        .set("accounts.capacity.codex.team_standard.units", "160")
        .unwrap();
    assert!(
        editor
            .set("accounts.capacity.codex.team_standard.until", "2026-02-30")
            .is_err()
    );
    assert!(
        editor
            .set(
                "accounts.capacity.codex.team_standard.until",
                "2026-12-31T00:00:00Z"
            )
            .is_err()
    );
    editor
        .set("accounts.capacity.codex.team_standard.until", "2026-12-31")
        .unwrap();

    assert_eq!(
        editor
            .get(Some("accounts.capacity.codex.team_standard.units"))
            .unwrap()
            .as_integer(),
        Some(160)
    );
    assert_eq!(
        editor
            .get(Some("accounts.capacity.codex.team_standard.until"))
            .unwrap()
            .as_str(),
        Some("2026-12-31")
    );
    let entry = editor
        .get(Some("accounts.capacity.codex.team_standard"))
        .unwrap();
    assert_eq!(entry["units"].as_integer(), Some(160));
    assert_eq!(entry["until"].as_str(), Some("2026-12-31"));

    assert!(
        editor
            .unset("accounts.capacity.codex.team_standard.units")
            .is_err(),
        "unsetting units while until stands must refuse rather than leaving a broken entry"
    );
    editor
        .unset("accounts.capacity.codex.team_standard.until")
        .unwrap();
    assert!(matches!(
        editor.get(Some("accounts.capacity.codex.team_standard.until")),
        Err(ConfigEditErr::UnsetKey { .. })
    ));
    assert_eq!(
        editor
            .get(Some("accounts.capacity.codex.team_standard.units"))
            .unwrap()
            .as_integer(),
        Some(160)
    );

    editor
        .unset("accounts.capacity.codex.team_standard.units")
        .unwrap();
    assert!(
        matches!(
            editor.get(Some("accounts.capacity.codex.team_standard")),
            Err(ConfigEditErr::UnsetKey { .. })
        ),
        "unsetting sole units field must remove the whole entry"
    );
    let loaded =
        MachineConfig::load_from(editor.files().core_path(), editor.files().agents_home()).unwrap();
    assert!(
        loaded.accounts.capacity_warnings().is_empty(),
        "removing sole units field must leave no capacity warnings"
    );

    editor
        .set(
            "accounts.capacity.antigravity.ultra",
            "{ units = 500, until = 2026-12-31 }",
        )
        .unwrap();
    assert_eq!(
        editor
            .get(Some("accounts.capacity.antigravity.ultra.units"))
            .unwrap()
            .as_integer(),
        Some(500)
    );
    assert_eq!(
        editor
            .get(Some("accounts.capacity.antigravity.ultra.until"))
            .unwrap()
            .as_str(),
        Some("2026-12-31")
    );
    editor.unset("accounts.capacity.antigravity.ultra").unwrap();
    assert!(
        matches!(
            editor.get(Some("accounts.capacity.antigravity.ultra")),
            Err(ConfigEditErr::UnsetKey { .. })
        ),
        "unsetting whole inline capacity entry must clear it"
    );

    editor
        .set("accounts.capacity.antigravity.ultra.units", "500")
        .unwrap();
    editor
        .set("accounts.capacity.codex.plus.units", "200")
        .unwrap();
    editor.unset("accounts.capacity.antigravity").unwrap();
    assert!(
        matches!(
            editor.get(Some("accounts.capacity.antigravity.ultra")),
            Err(ConfigEditErr::UnsetKey { .. })
        ),
        "unsetting capacity provider parent must remove child entries"
    );
    assert_eq!(
        editor
            .get(Some("accounts.capacity.codex.plus.units"))
            .unwrap()
            .as_integer(),
        Some(200)
    );
    editor.unset("accounts.capacity").unwrap();
    assert!(
        matches!(
            editor.get(Some("accounts.capacity.codex.plus")),
            Err(ConfigEditErr::UnsetKey { .. })
        ),
        "unsetting accounts.capacity parent must remove all entries"
    );

    let alias_err = editor
        .set("accounts.capacity.agy.ultra.units", "500")
        .expect_err("alias kind must be refused")
        .to_string();
    assert!(
        alias_err.contains("antigravity"),
        "expected alias refusal to name canonical `antigravity`: {alias_err}"
    );
    assert!(
        matches!(
            editor.get(Some("accounts.capacity.agy.ultra.units")),
            Err(ConfigEditErr::UnknownKey { .. })
        ),
        "get must treat alias kind as unknown"
    );

    std::fs::write(
        editor.files().core_path(),
        r#"[accounts.capacity.bogus.plus]
units = 100

[accounts.capacity.agy.ultra]
units = 500

[accounts.capacity.codex.plus]
units = 0

[accounts.capacity.antigravity.ultra]
units = 500
"#,
    )
    .unwrap();
    let report = editor.merge_defaults().unwrap();
    let core = report
        .files
        .iter()
        .find(|outcome| outcome.path == editor.files().core_path())
        .expect("core merge outcome");
    let skipped_keys: Vec<_> = core.skipped.iter().map(|s| s.key.as_str()).collect();
    for expected in [
        "accounts.capacity.bogus.plus",
        "accounts.capacity.agy.ultra",
        "accounts.capacity.codex.plus",
    ] {
        assert!(
            skipped_keys.contains(&expected),
            "expected invalid capacity entry `{expected}` to be skipped uniformly in merge: {skipped_keys:?}"
        );
    }
    let merged_text = std::fs::read_to_string(editor.files().core_path()).unwrap();
    assert!(!merged_text.contains("bogus"), "{merged_text}");
    assert!(!merged_text.contains("agy"), "{merged_text}");
    assert!(merged_text.contains("500"), "{merged_text}");
    assert_eq!(
        editor
            .get(Some("accounts.capacity.antigravity.ultra.units"))
            .unwrap()
            .as_integer(),
        Some(500)
    );
}

#[test]
fn palette_pins_set_unset_get_and_merge_match_array_of_tables_contract() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("config.toml");
    let editor = ConfigEditor::new(MachineConfigFiles::from_paths(
        &path,
        dir.path().join("agents-home"),
    ));

    for key in ["palette.pins", "palette.pins.profile"] {
        let err = editor.set(key, "coder").unwrap_err().to_string();
        assert!(
            err.starts_with(&format!("config key `{key}` is an array of tables; edit ")),
            "{key}: {err}"
        );
    }

    assert!(matches!(
        editor.get(Some("palette.pins")),
        Err(ConfigEditErr::UnsetKey { .. })
    ));
    assert!(matches!(
        editor.get(Some("palette.pins.profile")),
        Err(ConfigEditErr::UnknownKey { .. })
    ));

    std::fs::write(
        &path,
        "[[palette.pins]]\nprofile = \"coder\"\n\n[[palette.pins]]\nprofile = \"brainstormer\"\nmodel = \"neon\"\neffort = \"high\"\nmode = \"yolo\"\n",
    )
    .unwrap();
    let got = editor.get(Some("palette.pins")).unwrap();
    let pins = got.as_array().expect("palette.pins array");
    assert_eq!(pins.len(), 2);

    let report = editor.merge_defaults().unwrap();
    assert!(report.files[0].skipped.is_empty(), "{report:?}");
    let config = MachineConfig::load_from(&path, editor.files.agents_home()).unwrap();
    assert_eq!(config.palette.pins().len(), 2);
    assert_eq!(config.palette.pins()[0].profile(), "coder");
    assert_eq!(
        config.palette.pins()[1].display_text(),
        "brainstormer · neon · high · yolo"
    );
    let text = std::fs::read_to_string(&path).unwrap();
    assert!(text.contains("\n[[palette.pins]]\n"), "{text}");
    assert!(
        text.find("[palette]") < text.find("\n[[palette.pins]]\n")
            && text.find("\n[[palette.pins]]\n") < text.find("[web]"),
        "merged pins should stay under [palette] before [web]:\n{text}"
    );
}

#[test]
fn append_and_remove_pin_preserve_comments_and_report_noops() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("config.toml");
    let editor = ConfigEditor::new(MachineConfigFiles::from_paths(
        &path,
        dir.path().join("agents-home"),
    ));

    let coder = super::super::CombinationKey::for_profile("coder").unwrap();
    let brainstormer = super::super::CombinationKey::new(super::super::CombinationFields {
        profile: "brainstormer".to_owned(),
        model: Some("neon".to_owned()),
        effort: Some("high".to_owned()),
        fast: Some(true),
        mode: Some(crate::agents::definition::PermissionMode::Yolo),
        ..super::super::CombinationFields::default()
    })
    .unwrap();

    assert!(
        !editor.remove_pin(&coder).unwrap(),
        "removing from a missing file must be a no-op"
    );
    assert!(
        !path.exists(),
        "removing from a missing file must write nothing"
    );

    std::fs::write(
        &path,
        "# top comment\n[sidebar]\nspend_window = \"today\" # keep inline\n\n[palette]\n# palette notes\n\n[web]\n# web notes\nport = 8200\n",
    )
    .unwrap();

    assert!(editor.append_pin(&coder).unwrap());
    let after_first = std::fs::read_to_string(&path).unwrap();
    assert!(after_first.contains("# top comment"), "{after_first}");
    assert!(after_first.contains("# keep inline"), "{after_first}");
    assert!(after_first.contains("# palette notes"), "{after_first}");
    assert!(after_first.contains("# web notes"), "{after_first}");
    assert!(
        after_first.find("[palette]") < after_first.find("[[palette.pins]]")
            && after_first.find("[[palette.pins]]") < after_first.find("[web]"),
        "pin should land under [palette] before [web]:\n{after_first}"
    );

    assert!(
        !editor.append_pin(&coder).unwrap(),
        "duplicate append must be a no-op"
    );
    assert_eq!(
        std::fs::read_to_string(&path).unwrap(),
        after_first,
        "duplicate append must leave bytes identical"
    );

    assert!(editor.append_pin(&brainstormer).unwrap());
    let loaded = MachineConfig::load_from(&path, editor.files.agents_home()).unwrap();
    assert_eq!(
        loaded.palette.pins(),
        &[coder.clone(), brainstormer.clone()]
    );
    let after_second = std::fs::read_to_string(&path).unwrap();
    assert!(
        after_second.rfind("[[palette.pins]]") < after_second.find("[web]"),
        "second pin should stay before [web]:\n{after_second}"
    );

    let absent = super::super::CombinationKey::for_profile("reviewer").unwrap();
    assert!(
        !editor.remove_pin(&absent).unwrap(),
        "removing an absent pin must be a no-op"
    );
    assert_eq!(
        std::fs::read_to_string(&path).unwrap(),
        after_second,
        "removing an absent pin must leave bytes identical"
    );

    assert!(editor.remove_pin(&coder).unwrap());
    let loaded = MachineConfig::load_from(&path, editor.files.agents_home()).unwrap();
    assert_eq!(loaded.palette.pins(), std::slice::from_ref(&brainstormer));
    let after_remove_first = std::fs::read_to_string(&path).unwrap();
    assert!(
        after_remove_first.contains("# palette notes"),
        "removing the first pin must keep palette notes: {after_remove_first}"
    );
    assert!(
        after_remove_first.contains("# web notes"),
        "removing the first pin must keep web notes: {after_remove_first}"
    );

    assert!(editor.remove_pin(&brainstormer).unwrap());
    let loaded = MachineConfig::load_from(&path, editor.files.agents_home()).unwrap();
    assert!(loaded.palette.pins().is_empty());
    let after_remove_all = std::fs::read_to_string(&path).unwrap();
    assert!(
        after_remove_all.contains("# top comment"),
        "removing the last pin must keep top comment: {after_remove_all}"
    );
    assert!(
        after_remove_all.contains("# palette notes"),
        "removing the last pin must keep palette notes: {after_remove_all}"
    );
    assert!(
        after_remove_all.contains("# web notes"),
        "removing the last pin must keep web notes: {after_remove_all}"
    );
    assert!(!editor.remove_pin(&brainstormer).unwrap());
}

#[test]
fn append_pin_keeps_existing_broken_pin_and_refuses_non_array_pins() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("config.toml");
    let editor = ConfigEditor::new(MachineConfigFiles::from_paths(
        &path,
        dir.path().join("agents-home"),
    ));
    let coder = super::super::CombinationKey::for_profile("coder").unwrap();

    std::fs::write(
        &path,
        "[[palette.pins]]\nprofile = \"broken\"\nmodel = \"neon\"\ntier = \"senior\"\n",
    )
    .unwrap();
    assert!(editor.append_pin(&coder).unwrap());
    let loaded = MachineConfig::load_from(&path, editor.files.agents_home()).unwrap();
    assert_eq!(loaded.palette.pins(), std::slice::from_ref(&coder));
    assert_eq!(loaded.palette.invalid_pins().len(), 1);
    assert_eq!(loaded.palette.invalid_pins()[0].index, 1);

    assert!(editor.remove_pin(&coder).unwrap());
    let loaded = MachineConfig::load_from(&path, editor.files.agents_home()).unwrap();
    assert!(loaded.palette.pins().is_empty());
    assert_eq!(
        loaded.palette.invalid_pins().len(),
        1,
        "removing the valid pin must leave the broken row untouched"
    );

    std::fs::write(&path, "[palette]\npins = \"coder\"\n").unwrap();
    assert!(
        matches!(
            editor.append_pin(&coder),
            Err(ConfigEditErr::DocumentShape { .. })
        ),
        "non-array palette.pins must be refused on append rather than overwritten"
    );
}

#[test]
fn concurrent_core_pin_and_set_edits_serialize_under_lock() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("config.toml");
    let agents = dir.path().join("agents-home");
    std::fs::write(&path, "[sidebar]\nspend_window = \"session\"\n").unwrap();

    let workers = 8usize;
    let barrier = std::sync::Arc::new(std::sync::Barrier::new(workers + 1));
    let mut handles = Vec::with_capacity(workers + 1);
    for idx in 0..workers {
        let editor = ConfigEditor::new(MachineConfigFiles::from_paths(&path, &agents));
        let barrier = barrier.clone();
        handles.push(std::thread::spawn(move || {
            let key = super::super::CombinationKey::for_profile(format!("prof-{idx}")).unwrap();
            barrier.wait();
            assert!(editor.append_pin(&key).unwrap());
        }));
    }
    {
        let editor = ConfigEditor::new(MachineConfigFiles::from_paths(&path, &agents));
        let barrier = barrier.clone();
        handles.push(std::thread::spawn(move || {
            barrier.wait();
            editor.set("sidebar.spend_window", "today").unwrap();
        }));
    }
    for handle in handles {
        handle.join().expect("worker finished cleanly");
    }

    let loaded = MachineConfig::load_from(&path, &agents).unwrap();
    assert_eq!(loaded.sidebar.spend_window, crate::SpendWindowMode::Today);
    let profiles: std::collections::BTreeSet<&str> = loaded
        .palette
        .pins()
        .iter()
        .map(super::super::CombinationKey::profile)
        .collect();
    let expected: std::collections::BTreeSet<String> =
        (0..workers).map(|idx| format!("prof-{idx}")).collect();
    let expected_refs: std::collections::BTreeSet<&str> =
        expected.iter().map(String::as_str).collect();
    assert_eq!(profiles, expected_refs);
}

#[test]
fn pin_edits_invalidate_core_and_full_config_memos_immediately() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("config.toml");
    let agents = dir.path().join("agents-home");
    std::fs::write(&path, "[sidebar]\nspend_window = \"session\"\n").unwrap();
    let editor = ConfigEditor::new(MachineConfigFiles::from_paths(&path, &agents));
    let coder = super::super::CombinationKey::for_profile("coder").unwrap();

    assert!(
        super::super::read_core_lenient(&path)
            .palette
            .pins()
            .is_empty(),
        "CORE_MEMO starts empty"
    );
    assert!(
        MachineConfig::load_lenient_with_memo(&path, &agents)
            .palette
            .pins()
            .is_empty(),
        "LOAD_MEMO starts empty"
    );

    assert!(editor.append_pin(&coder).unwrap());
    assert_eq!(
        super::super::read_core_lenient(&path).palette.pins(),
        std::slice::from_ref(&coder),
        "CORE_MEMO must see the appended pin immediately"
    );
    assert_eq!(
        MachineConfig::load_lenient_with_memo(&path, &agents)
            .palette
            .pins(),
        std::slice::from_ref(&coder),
        "LOAD_MEMO must see the appended pin immediately"
    );

    assert!(editor.remove_pin(&coder).unwrap());
    assert!(
        super::super::read_core_lenient(&path)
            .palette
            .pins()
            .is_empty(),
        "CORE_MEMO must see the removed pin immediately"
    );
    assert!(
        MachineConfig::load_lenient_with_memo(&path, &agents)
            .palette
            .pins()
            .is_empty(),
        "LOAD_MEMO must see the removed pin immediately"
    );
}

#[test]
fn theme_writes_invalidate_load_memo_within_ttl() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("config.toml");
    let agents = dir.path().join("agents-home");
    let editor = ConfigEditor::new(MachineConfigFiles::from_paths(&path, &agents));

    assert_eq!(
        MachineConfig::load_lenient_with_memo(&path, &agents)
            .theme
            .mode,
        super::super::ThemeMode::Auto,
        "LOAD_MEMO starts with default theme.mode"
    );

    editor.set("theme.mode", "truecolor").unwrap();
    assert_eq!(
        MachineConfig::load_lenient_with_memo(&path, &agents)
            .theme
            .mode,
        super::super::ThemeMode::Truecolor,
        "LOAD_MEMO must see the written theme.mode immediately"
    );

    editor.unset("theme.mode").unwrap();
    assert_eq!(
        MachineConfig::load_lenient_with_memo(&path, &agents)
            .theme
            .mode,
        super::super::ThemeMode::Auto,
        "LOAD_MEMO must see the unset theme.mode immediately"
    );
}

#[test]
fn palette_parent_key_set_and_unset_are_refused_without_writing_and_get_still_works() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("config.toml");
    let editor = ConfigEditor::new(MachineConfigFiles::from_paths(
        &path,
        dir.path().join("agents-home"),
    ));

    let default_palette = editor
        .get(Some("palette"))
        .expect("get default palette table");
    let default_table = default_palette.as_table().expect("palette table");
    assert_eq!(
        default_table.get("prompt_history"),
        Some(&toml::Value::Boolean(true))
    );
    assert!(default_table.get("pins").is_none());

    let original = "\
[[palette.pins]]
profile = \"coder\"

[[palette.pins]]
profile = \"brainstormer\"
model = \"neon\"
";
    std::fs::write(&path, original).unwrap();
    let expected_parent_msg = format!(
        "config key `palette` contains the array of tables `palette.pins`; edit {}",
        path.display()
    );

    for value in ["{ pins = \"garbage\" }", "coder"] {
        let err = editor
            .set("palette", value)
            .expect_err(&format!("set palette {value} must refuse"));
        assert!(
            matches!(&err, ConfigEditErr::InvalidKey(msg) if msg == &expected_parent_msg),
            "set palette {value}: expected InvalidKey({expected_parent_msg:?}), got {err:?}"
        );
        assert_eq!(
            std::fs::read(&path).unwrap(),
            original.as_bytes(),
            "set palette {value} must leave config.toml byte-identical"
        );
    }

    let err = editor
        .unset("palette")
        .expect_err("unset palette must refuse");
    assert!(
        matches!(&err, ConfigEditErr::InvalidKey(msg) if msg == &expected_parent_msg),
        "unset palette: expected InvalidKey({expected_parent_msg:?}), got {err:?}"
    );
    assert_eq!(
        std::fs::read(&path).unwrap(),
        original.as_bytes(),
        "unset palette must leave config.toml byte-identical"
    );

    let got = editor
        .get(Some("palette"))
        .expect("get palette must succeed");
    let pins = got
        .as_table()
        .and_then(|table| table.get("pins"))
        .and_then(toml::Value::as_array)
        .expect("palette.pins array");
    assert_eq!(pins.len(), 2, "{got:?}");
}

#[test]
fn notifications_parent_key_set_and_unset_are_refused_without_writing_and_get_still_works() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("config.toml");
    let editor = ConfigEditor::new(MachineConfigFiles::from_paths(
        &path,
        dir.path().join("agents-home"),
    ));
    let original = "\
[notifications]
enabled = true

[[notifications.handler]]
name = \"ntfy\"
command = \"ntfy publish rimz\"
";
    std::fs::write(&path, original).unwrap();
    let expected = format!(
        "config key `notifications` contains the array of tables `notifications.handler`; edit {}",
        path.display()
    );

    for (verb, result) in [
        ("set", editor.set("notifications", "{ handler = [] }")),
        ("unset", editor.unset("notifications")),
    ] {
        let err = result.expect_err(&format!("{verb} notifications must refuse"));
        assert!(
            matches!(&err, ConfigEditErr::InvalidKey(msg) if msg == &expected),
            "{verb} notifications: expected InvalidKey({expected:?}), got {err:?}"
        );
        assert_eq!(
            std::fs::read(&path).unwrap(),
            original.as_bytes(),
            "{verb} notifications must leave config.toml byte-identical"
        );
    }

    let got = editor
        .get(Some("notifications"))
        .expect("get notifications must succeed");
    let handlers = got
        .as_table()
        .and_then(|table| table.get("handler"))
        .and_then(toml::Value::as_array)
        .expect("notifications.handler array");
    assert_eq!(handlers.len(), 1, "{got:?}");
}

#[test]
fn middleware_launch_set_get_unset_and_validation_round_trip() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("config.toml");
    let editor = ConfigEditor::new(MachineConfigFiles::from_paths(
        &path,
        dir.path().join("agents-home"),
    ));

    editor
        .set("middleware.launch", r#"["audit", "gate"]"#)
        .expect("set middleware.launch list");
    assert_eq!(
        editor.get(Some("middleware.launch")).unwrap(),
        toml::Value::Array(vec![
            toml::Value::String("audit".into()),
            toml::Value::String("gate".into()),
        ])
    );
    let whole = editor.get(None).expect("get whole config");
    assert_eq!(
        whole["middleware"]["launch"],
        toml::Value::Array(vec![
            toml::Value::String("audit".into()),
            toml::Value::String("gate".into()),
        ])
    );

    editor
        .set("middleware.launch", "[]")
        .expect("set middleware.launch empty");
    assert_eq!(
        editor.get(Some("middleware.launch")).unwrap(),
        toml::Value::Array(Vec::new())
    );

    let invalid_stems = [
        ("path separator", r#"["bad/name"]"#),
        ("dot", r#"["."]"#),
        ("dot-dot", r#"[".."]"#),
        ("nul byte", r#"["bad\u0000name"]"#),
    ];
    let invalid_actual: Vec<_> = invalid_stems
        .iter()
        .map(|(label, raw)| {
            let err = editor
                .set("middleware.launch", raw)
                .err()
                .map(|err| err.to_string());
            let ok = err
                .as_deref()
                .is_some_and(|msg| msg.contains("middleware.launch"));
            (*label, ok, err)
        })
        .collect();
    let failed: Vec<_> = invalid_actual.iter().filter(|(_, ok, _)| !ok).collect();
    assert!(
        failed.is_empty(),
        "expected every invalid stem to refuse naming middleware.launch:\nfailed: {failed:#?}\nall: {invalid_actual:#?}"
    );

    for (verb, result) in [
        ("get", editor.get(Some("middleware.bogus")).map(|_| ())),
        ("set", editor.set("middleware.bogus", "[]").map(|_| ())),
        ("unset", editor.unset("middleware.bogus").map(|_| ())),
    ] {
        let err = result.expect_err(&format!("{verb} middleware.bogus must refuse"));
        assert!(
            matches!(err, ConfigEditErr::UnknownKey { .. }),
            "{verb} middleware.bogus: expected UnknownKey, got {err:?}"
        );
    }

    editor
        .set("middleware.launch", r#"["audit"]"#)
        .expect("set non-empty middleware.launch before unset");
    assert_eq!(
        editor.get(Some("middleware.launch")).unwrap(),
        toml::Value::Array(vec![toml::Value::String("audit".into())])
    );

    editor
        .unset("middleware.launch")
        .expect("unset middleware.launch");
    assert_eq!(
        editor.get(Some("middleware.launch")).unwrap(),
        toml::Value::Array(Vec::new())
    );
}

#[test]
fn middleware_data_rows_refuse_set_and_unset_naming_the_file_and_read_through_get() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("config.toml");
    let text = "[middleware.data.billing]\ncommand = [\"probe\", \"--json\"]\n";
    std::fs::write(&path, text).unwrap();
    let editor = ConfigEditor::new(MachineConfigFiles::from_paths(
        &path,
        dir.path().join("agents-home"),
    ));
    let core = path.display().to_string();
    let mut actual = Vec::new();
    let mut expected = Vec::new();
    for key in [
        "middleware.data",
        "middleware.data.billing",
        "middleware.data.billing.command",
        "middleware.data.fresh",
        "middleware.data.fresh.every",
    ] {
        for (verb, result) in [
            ("set", editor.set(key, r#"["probe"]"#)),
            ("unset", editor.unset(key)),
        ] {
            actual.push((verb, key, result.map_err(|err| err.to_string())));
            expected.push((
                verb,
                key,
                Err(format!(
                    "config key `{key}` belongs to a `[middleware.data.<name>]` data source; edit {core}"
                )),
            ));
        }
    }
    let whole = editor.set(
        "middleware",
        r#"{ launch = [], data = { fresh = { command = ["probe"] } } }"#,
    );
    actual.push(("set", "middleware", whole.map_err(|err| err.to_string())));
    expected.push((
        "set",
        "middleware",
        Err(format!(
            "config key `middleware.data` belongs to a `[middleware.data.<name>]` data source; edit {core}"
        )),
    ));
    assert_eq!(actual, expected);
    assert_eq!(std::fs::read_to_string(&path).unwrap(), text);

    let row = editor.get(Some("middleware.data.billing")).unwrap();
    assert_eq!(
        row,
        toml::Value::try_from(serde_json::json!({
            "command": ["probe", "--json"], "every": "5m", "timeout": "10s"
        }))
        .unwrap()
    );
    let unknown = editor.get(Some("middleware.data.fresh")).unwrap_err();
    assert!(
        matches!(unknown, ConfigEditErr::UnknownKey { .. }),
        "an undeclared source reads as unknown: {unknown:?}"
    );

    let parent = [
        ("set", editor.set("middleware", r#"{ launch = ["audit"] }"#)),
        ("unset", editor.unset("middleware")),
    ]
    .map(|(verb, result)| (verb, result.map_err(|err| err.to_string())));
    let refusal = format!(
        "config key `middleware` contains `[middleware.data.<name>]` data sources; set `middleware.launch` or edit {core}"
    );
    assert_eq!(
        parent,
        [("set", Err(refusal.clone())), ("unset", Err(refusal))]
    );
    assert_eq!(std::fs::read_to_string(&path).unwrap(), text);

    editor
        .set("middleware.launch", r#"["audit"]"#)
        .expect("set middleware.launch beside data rows");
    let launched = std::fs::read_to_string(&path).unwrap();
    assert!(launched.contains(text), "data row kept: {launched}");
    editor
        .unset("middleware.launch")
        .expect("unset middleware.launch beside data rows");
    let unset = std::fs::read_to_string(&path).unwrap();
    assert!(unset.contains(text), "data row kept: {unset}");
    assert_eq!(
        editor.get(Some("middleware.launch")).unwrap(),
        toml::Value::Array(Vec::new())
    );

    let empty = tempfile::tempdir().unwrap();
    let empty = ConfigEditor::new(MachineConfigFiles::from_paths(
        empty.path().join("config.toml"),
        empty.path().join("agents-home"),
    ));
    let unset = empty.get(Some("middleware.data")).unwrap_err();
    assert!(
        matches!(unset, ConfigEditErr::UnsetKey { .. }),
        "no declared source reads as unset: {unset:?}"
    );
}

#[test]
fn key_shape_matrix_pins_set_get_and_string_parse_rules() {
    struct ShapeRow {
        key: &'static str,
        set_key_err: Option<bool>,
        known_get: Option<bool>,
        string_set: bool,
    }

    let dir = tempfile::tempdir().unwrap();
    let files = MachineConfigFiles::from_paths(
        dir.path().join("config.toml"),
        dir.path().join("agents-home"),
    );

    let rows = [
        ShapeRow {
            key: "middleware",
            set_key_err: Some(false),
            known_get: Some(true),
            string_set: false,
        },
        ShapeRow {
            key: "middleware.launch",
            set_key_err: Some(false),
            known_get: Some(true),
            string_set: false,
        },
        ShapeRow {
            key: "middleware.bogus",
            set_key_err: Some(true),
            known_get: Some(false),
            string_set: false,
        },
        ShapeRow {
            key: "middleware.launch.extra",
            set_key_err: Some(true),
            known_get: Some(false),
            string_set: false,
        },
        ShapeRow {
            key: "middleware.launch.extra.more",
            set_key_err: Some(true),
            known_get: Some(false),
            string_set: false,
        },
        ShapeRow {
            key: "middleware.bogus.extra",
            set_key_err: Some(true),
            known_get: Some(false),
            string_set: false,
        },
        ShapeRow {
            key: "palette",
            set_key_err: Some(true),
            known_get: Some(true),
            string_set: false,
        },
        ShapeRow {
            key: "palette.pins",
            set_key_err: Some(true),
            known_get: Some(true),
            string_set: false,
        },
        ShapeRow {
            key: "palette.pins.extra",
            set_key_err: Some(true),
            known_get: Some(false),
            string_set: false,
        },
        ShapeRow {
            key: "palette.pins.extra.more",
            set_key_err: Some(true),
            known_get: Some(false),
            string_set: false,
        },
        ShapeRow {
            key: "agents",
            set_key_err: Some(false),
            known_get: Some(true),
            string_set: false,
        },
        ShapeRow {
            key: "agents.profiles",
            set_key_err: Some(true),
            known_get: Some(false),
            string_set: false,
        },
        ShapeRow {
            key: "agents.profiles.worker",
            set_key_err: Some(true),
            known_get: Some(false),
            string_set: false,
        },
        ShapeRow {
            key: "agents.teams",
            set_key_err: Some(true),
            known_get: Some(false),
            string_set: false,
        },
        ShapeRow {
            key: "agents.teams.core",
            set_key_err: Some(true),
            known_get: Some(false),
            string_set: false,
        },
        ShapeRow {
            key: "subagents",
            set_key_err: Some(false),
            known_get: Some(true),
            string_set: false,
        },
        ShapeRow {
            key: "subagents.profiles",
            set_key_err: Some(true),
            known_get: Some(false),
            string_set: false,
        },
        ShapeRow {
            key: "subagents.profiles.worker",
            set_key_err: Some(true),
            known_get: Some(false),
            string_set: false,
        },
        ShapeRow {
            key: "loop",
            set_key_err: Some(true),
            known_get: Some(true),
            string_set: false,
        },
        ShapeRow {
            key: "loop.tasks",
            set_key_err: Some(false),
            known_get: Some(true),
            string_set: false,
        },
        ShapeRow {
            key: "loop.tasks.nightly",
            set_key_err: Some(true),
            known_get: Some(true),
            string_set: false,
        },
        ShapeRow {
            key: "loop.tasks.nightly.prompt",
            set_key_err: Some(false),
            known_get: Some(true),
            string_set: false,
        },
        ShapeRow {
            key: "loop.tasks.nightly.wait",
            set_key_err: Some(true),
            known_get: Some(true),
            string_set: false,
        },
        ShapeRow {
            key: "loop.tasks.nightly.wait.handle",
            set_key_err: Some(false),
            known_get: Some(true),
            string_set: false,
        },
        ShapeRow {
            key: "keys",
            set_key_err: Some(false),
            known_get: Some(true),
            string_set: false,
        },
        ShapeRow {
            key: "keys.bind",
            set_key_err: Some(true),
            known_get: Some(true),
            string_set: false,
        },
        ShapeRow {
            key: "keys.bind.focus",
            set_key_err: Some(true),
            known_get: Some(true),
            string_set: false,
        },
        ShapeRow {
            key: "keys.sidebar",
            set_key_err: Some(true),
            known_get: Some(true),
            string_set: false,
        },
        ShapeRow {
            key: "keys.sidebar.up",
            set_key_err: Some(true),
            known_get: Some(true),
            string_set: false,
        },
        ShapeRow {
            key: "accounts",
            set_key_err: Some(false),
            known_get: Some(true),
            string_set: false,
        },
        ShapeRow {
            key: "accounts.usage_limit_usd",
            set_key_err: Some(true),
            known_get: Some(true),
            string_set: false,
        },
        ShapeRow {
            key: "accounts.usage_limit_usd.codex",
            set_key_err: Some(false),
            known_get: Some(true),
            string_set: false,
        },
        ShapeRow {
            key: "accounts.usage_limit_usd.codex.extra",
            set_key_err: Some(true),
            known_get: Some(false),
            string_set: false,
        },
        ShapeRow {
            key: "accounts.usage_limit_usd.codex.extra.more",
            set_key_err: Some(true),
            known_get: Some(false),
            string_set: false,
        },
        ShapeRow {
            key: "accounts.budget",
            set_key_err: Some(true),
            known_get: Some(true),
            string_set: false,
        },
        ShapeRow {
            key: "accounts.budget.codex",
            set_key_err: Some(false),
            known_get: Some(true),
            string_set: true,
        },
        ShapeRow {
            key: "accounts.budget.codex.extra",
            set_key_err: Some(true),
            known_get: Some(false),
            string_set: false,
        },
        ShapeRow {
            key: "accounts.budget.codex.extra.more",
            set_key_err: Some(true),
            known_get: Some(false),
            string_set: false,
        },
        ShapeRow {
            key: "accounts.use",
            set_key_err: Some(true),
            known_get: Some(true),
            string_set: false,
        },
        ShapeRow {
            key: "accounts.use.codex",
            set_key_err: Some(false),
            known_get: Some(true),
            string_set: true,
        },
        ShapeRow {
            key: "accounts.use.codex.extra",
            set_key_err: Some(true),
            known_get: Some(false),
            string_set: false,
        },
        ShapeRow {
            key: "accounts.use.codex.extra.more",
            set_key_err: Some(true),
            known_get: Some(false),
            string_set: false,
        },
        ShapeRow {
            key: "accounts.capacity",
            set_key_err: Some(true),
            known_get: Some(true),
            string_set: false,
        },
        ShapeRow {
            key: "accounts.capacity.codex",
            set_key_err: Some(true),
            known_get: Some(true),
            string_set: false,
        },
        ShapeRow {
            key: "accounts.capacity.bogus",
            set_key_err: Some(true),
            known_get: Some(false),
            string_set: false,
        },
        ShapeRow {
            key: "accounts.capacity.codex.team_standard",
            set_key_err: Some(false),
            known_get: Some(true),
            string_set: false,
        },
        ShapeRow {
            key: "accounts.capacity.codex.bogus_plan",
            set_key_err: Some(true),
            known_get: Some(false),
            string_set: false,
        },
        ShapeRow {
            key: "accounts.capacity.codex.team_standard.units",
            set_key_err: Some(false),
            known_get: Some(true),
            string_set: false,
        },
        ShapeRow {
            key: "accounts.capacity.codex.team_standard.until",
            set_key_err: Some(false),
            known_get: Some(true),
            string_set: true,
        },
        ShapeRow {
            key: "accounts.capacity.codex.team_standard.bogus",
            set_key_err: Some(true),
            known_get: Some(false),
            string_set: false,
        },
        ShapeRow {
            key: "accounts.capacity.codex.bogus_plan.units",
            set_key_err: Some(true),
            known_get: Some(false),
            string_set: false,
        },
        ShapeRow {
            key: "accounts.capacity.codex.team_standard.until.extra",
            set_key_err: Some(true),
            known_get: Some(false),
            string_set: false,
        },
        ShapeRow {
            key: "accounts.capacity.codex.team_standard.until.extra.more",
            set_key_err: Some(true),
            known_get: Some(false),
            string_set: false,
        },
        ShapeRow {
            key: "accounts.codex",
            set_key_err: Some(false),
            known_get: Some(true),
            string_set: false,
        },
        ShapeRow {
            key: "accounts.codex.work",
            set_key_err: Some(false),
            known_get: Some(true),
            string_set: false,
        },
        ShapeRow {
            key: "accounts.codex.work.home",
            set_key_err: Some(false),
            known_get: Some(true),
            string_set: false,
        },
        ShapeRow {
            key: "accounts.codex.work.history",
            set_key_err: Some(false),
            known_get: Some(true),
            string_set: false,
        },
        ShapeRow {
            key: "accounts.codex.work.label",
            set_key_err: Some(false),
            known_get: Some(true),
            string_set: true,
        },
        ShapeRow {
            key: "accounts.codex.work.budget",
            set_key_err: Some(false),
            known_get: Some(true),
            string_set: true,
        },
        ShapeRow {
            key: "accounts.codex.work.bogus",
            set_key_err: Some(true),
            known_get: Some(false),
            string_set: false,
        },
        ShapeRow {
            key: "accounts.codex.work.label.extra",
            set_key_err: Some(true),
            known_get: Some(false),
            string_set: false,
        },
        ShapeRow {
            key: "accounts.codex.work.label.extra.more",
            set_key_err: Some(true),
            known_get: Some(false),
            string_set: false,
        },
        ShapeRow {
            key: "accounts.codex.work.budget.extra",
            set_key_err: Some(true),
            known_get: Some(false),
            string_set: false,
        },
        ShapeRow {
            key: "agents.commands",
            set_key_err: Some(true),
            known_get: Some(true),
            string_set: false,
        },
        ShapeRow {
            key: "agents.commands.claude",
            set_key_err: Some(false),
            known_get: Some(true),
            string_set: false,
        },
        ShapeRow {
            key: "agents.commands.claude.extra",
            set_key_err: Some(true),
            known_get: Some(false),
            string_set: false,
        },
        ShapeRow {
            key: "agents.commands.claude.extra.more",
            set_key_err: Some(true),
            known_get: Some(false),
            string_set: false,
        },
        ShapeRow {
            key: "tiers",
            set_key_err: Some(false),
            known_get: Some(true),
            string_set: false,
        },
        ShapeRow {
            key: "tiers.display",
            set_key_err: Some(true),
            known_get: Some(false),
            string_set: false,
        },
        ShapeRow {
            key: "tiers.display.argon",
            set_key_err: Some(true),
            known_get: Some(false),
            string_set: false,
        },
        ShapeRow {
            key: "tiers.display.argon.extra",
            set_key_err: Some(true),
            known_get: Some(false),
            string_set: false,
        },
        ShapeRow {
            key: "tiers.display.argon.extra.more",
            set_key_err: Some(true),
            known_get: Some(false),
            string_set: false,
        },
        ShapeRow {
            key: "theme",
            set_key_err: Some(false),
            known_get: Some(true),
            string_set: true,
        },
        ShapeRow {
            key: "theme.scheme",
            set_key_err: Some(false),
            known_get: Some(true),
            string_set: true,
        },
        ShapeRow {
            key: "theme.scheme.extra",
            set_key_err: Some(true),
            known_get: Some(false),
            string_set: false,
        },
        ShapeRow {
            key: "theme.display",
            set_key_err: Some(true),
            known_get: Some(true),
            string_set: false,
        },
        ShapeRow {
            key: "theme.display.context_meter",
            set_key_err: Some(true),
            known_get: Some(true),
            string_set: false,
        },
        ShapeRow {
            key: "theme.display.context_meter.green",
            set_key_err: Some(false),
            known_get: Some(true),
            string_set: false,
        },
        ShapeRow {
            key: "theme.display.context_meter.yellow",
            set_key_err: Some(false),
            known_get: Some(true),
            string_set: false,
        },
        ShapeRow {
            key: "theme.display.context_meter.amber",
            set_key_err: Some(false),
            known_get: Some(true),
            string_set: false,
        },
        ShapeRow {
            key: "theme.display.context_meter.red",
            set_key_err: Some(false),
            known_get: Some(true),
            string_set: false,
        },
        ShapeRow {
            key: "theme.display.context_meter.green.percent",
            set_key_err: Some(true),
            known_get: Some(false),
            string_set: false,
        },
        ShapeRow {
            key: "theme.display.context_meter.yellow.color",
            set_key_err: Some(true),
            known_get: Some(false),
            string_set: false,
        },
        ShapeRow {
            key: "theme.display.context_meter.amber.percent",
            set_key_err: Some(true),
            known_get: Some(false),
            string_set: false,
        },
        ShapeRow {
            key: "theme.display.context_meter.red.color",
            set_key_err: Some(true),
            known_get: Some(false),
            string_set: false,
        },
        ShapeRow {
            key: "theme.display.context_meter.red.color.extra",
            set_key_err: Some(true),
            known_get: Some(false),
            string_set: false,
        },
        ShapeRow {
            key: "theme.display.budget_bar",
            set_key_err: Some(true),
            known_get: Some(true),
            string_set: false,
        },
        ShapeRow {
            key: "theme.display.budget_bar.yellow",
            set_key_err: Some(false),
            known_get: Some(true),
            string_set: false,
        },
        ShapeRow {
            key: "theme.display.budget_bar.burn_rate",
            set_key_err: Some(true),
            known_get: Some(true),
            string_set: false,
        },
        ShapeRow {
            key: "theme.display.budget_bar.burn_rate.green",
            set_key_err: Some(false),
            known_get: Some(true),
            string_set: false,
        },
        ShapeRow {
            key: "theme.display.highlight_steps",
            set_key_err: Some(true),
            known_get: Some(true),
            string_set: false,
        },
        ShapeRow {
            key: "theme.display.highlight_steps.band",
            set_key_err: Some(false),
            known_get: Some(true),
            string_set: false,
        },
        ShapeRow {
            key: "theme.display.popup",
            set_key_err: Some(true),
            known_get: Some(true),
            string_set: false,
        },
        ShapeRow {
            key: "theme.display.popup.max_cols",
            set_key_err: Some(false),
            known_get: Some(true),
            string_set: false,
        },
        ShapeRow {
            key: "theme.colors",
            set_key_err: Some(true),
            known_get: Some(true),
            string_set: false,
        },
        ShapeRow {
            key: "theme.colors.normal",
            set_key_err: Some(true),
            known_get: Some(true),
            string_set: false,
        },
        ShapeRow {
            key: "theme.colors.normal.red",
            set_key_err: Some(false),
            known_get: Some(true),
            string_set: false,
        },
        ShapeRow {
            key: "theme.providers",
            set_key_err: Some(true),
            known_get: Some(true),
            string_set: false,
        },
        ShapeRow {
            key: "theme.providers.codex",
            set_key_err: Some(true),
            known_get: Some(true),
            string_set: false,
        },
        ShapeRow {
            key: "theme.providers.codex.color",
            set_key_err: Some(false),
            known_get: Some(true),
            string_set: false,
        },
        ShapeRow {
            key: "theme.animations",
            set_key_err: Some(true),
            known_get: Some(true),
            string_set: false,
        },
        ShapeRow {
            key: "theme.animations.unread",
            set_key_err: Some(false),
            known_get: Some(true),
            string_set: false,
        },
        ShapeRow {
            key: "theme.animations.redeem_breath",
            set_key_err: Some(false),
            known_get: Some(true),
            string_set: false,
        },
        ShapeRow {
            key: "theme.animations.working",
            set_key_err: Some(true),
            known_get: Some(true),
            string_set: false,
        },
        ShapeRow {
            key: "theme.animations.bogus",
            set_key_err: Some(true),
            known_get: Some(false),
            string_set: false,
        },
        ShapeRow {
            key: "theme.animations.working.frames",
            set_key_err: Some(false),
            known_get: Some(true),
            string_set: false,
        },
        ShapeRow {
            key: "theme.animations.working.color",
            set_key_err: Some(false),
            known_get: Some(true),
            string_set: false,
        },
        ShapeRow {
            key: "theme.animations.working.effect",
            set_key_err: Some(false),
            known_get: Some(true),
            string_set: false,
        },
        ShapeRow {
            key: "theme.animations.working.speed",
            set_key_err: Some(false),
            known_get: Some(true),
            string_set: false,
        },
        ShapeRow {
            key: "theme.animations.working.bogus",
            set_key_err: Some(true),
            known_get: Some(false),
            string_set: false,
        },
        ShapeRow {
            key: "theme.animations.unread.frames",
            set_key_err: Some(true),
            known_get: Some(false),
            string_set: false,
        },
        ShapeRow {
            key: "theme.animations.working.frames.extra",
            set_key_err: Some(true),
            known_get: Some(false),
            string_set: false,
        },
        ShapeRow {
            key: "theme.animations.working.frames.extra.more",
            set_key_err: Some(true),
            known_get: Some(false),
            string_set: false,
        },
        ShapeRow {
            key: "theme.glyphs",
            set_key_err: Some(false),
            known_get: Some(true),
            string_set: true,
        },
        ShapeRow {
            key: "theme.glyphs.set",
            set_key_err: Some(false),
            known_get: Some(true),
            string_set: true,
        },
        ShapeRow {
            key: "theme.glyphs.set.extra",
            set_key_err: Some(true),
            known_get: Some(false),
            string_set: false,
        },
        ShapeRow {
            key: "theme.glyphs.unicode",
            set_key_err: Some(true),
            known_get: Some(true),
            string_set: false,
        },
        ShapeRow {
            key: "theme.glyphs.nerd_font",
            set_key_err: Some(true),
            known_get: Some(true),
            string_set: false,
        },
        ShapeRow {
            key: "theme.glyphs.unicode.tokens",
            set_key_err: Some(true),
            known_get: Some(true),
            string_set: false,
        },
        ShapeRow {
            key: "theme.glyphs.unicode.tokens.total",
            set_key_err: Some(false),
            known_get: Some(true),
            string_set: true,
        },
        ShapeRow {
            key: "theme.glyphs.nerd_font.keys.focus",
            set_key_err: Some(false),
            known_get: Some(true),
            string_set: true,
        },
        ShapeRow {
            key: "theme.glyphs.unicode.tokens.bogus",
            set_key_err: Some(true),
            known_get: Some(false),
            string_set: false,
        },
        ShapeRow {
            key: "theme.glyphs.unicode.tokens.total.extra",
            set_key_err: Some(true),
            known_get: Some(false),
            string_set: false,
        },
        ShapeRow {
            key: "theme.glyphs.unicode.tokens.total.extra.more",
            set_key_err: Some(true),
            known_get: Some(false),
            string_set: false,
        },
        ShapeRow {
            key: "models",
            set_key_err: Some(false),
            known_get: Some(true),
            string_set: false,
        },
        ShapeRow {
            key: "models.codex",
            set_key_err: Some(false),
            known_get: Some(true),
            string_set: false,
        },
        ShapeRow {
            key: "models.codex.sol",
            set_key_err: Some(false),
            known_get: Some(true),
            string_set: false,
        },
        ShapeRow {
            key: "models.codex.sol.id",
            set_key_err: Some(false),
            known_get: Some(true),
            string_set: true,
        },
        ShapeRow {
            key: "models.codex.sol.tier",
            set_key_err: Some(false),
            known_get: Some(true),
            string_set: true,
        },
        ShapeRow {
            key: "models.codex.sol.effort",
            set_key_err: Some(false),
            known_get: Some(true),
            string_set: false,
        },
        ShapeRow {
            key: "models.codex.sol.max-effort",
            set_key_err: Some(false),
            known_get: Some(true),
            string_set: true,
        },
        ShapeRow {
            key: "models.codex.sol.extra",
            set_key_err: Some(true),
            known_get: Some(false),
            string_set: false,
        },
        ShapeRow {
            key: "models.codex.sol.id.extra",
            set_key_err: Some(true),
            known_get: Some(false),
            string_set: false,
        },
        ShapeRow {
            key: "models.codex.sol.effort.extra",
            set_key_err: Some(true),
            known_get: Some(false),
            string_set: false,
        },
        ShapeRow {
            key: "harness",
            set_key_err: Some(false),
            known_get: Some(true),
            string_set: false,
        },
        ShapeRow {
            key: "harness.smart_compact",
            set_key_err: Some(false),
            known_get: Some(true),
            string_set: true,
        },
        ShapeRow {
            key: "harness.smart_compact.extra",
            set_key_err: Some(true),
            known_get: Some(false),
            string_set: false,
        },
        ShapeRow {
            key: "harness.auto_compact",
            set_key_err: Some(false),
            known_get: Some(true),
            string_set: true,
        },
        ShapeRow {
            key: "harness.auto_compact.extra",
            set_key_err: Some(true),
            known_get: Some(false),
            string_set: false,
        },
        ShapeRow {
            key: "harness.flip_compact",
            set_key_err: Some(false),
            known_get: Some(true),
            string_set: true,
        },
        ShapeRow {
            key: "harness.flip_compact.extra",
            set_key_err: Some(true),
            known_get: Some(false),
            string_set: false,
        },
        ShapeRow {
            key: "harness.compact_instruction",
            set_key_err: Some(false),
            known_get: Some(true),
            string_set: true,
        },
        ShapeRow {
            key: "harness.compact_instruction.extra",
            set_key_err: Some(true),
            known_get: Some(false),
            string_set: false,
        },
        ShapeRow {
            key: "harness.idle_compact",
            set_key_err: Some(false),
            known_get: Some(true),
            string_set: true,
        },
        ShapeRow {
            key: "harness.idle_compact.extra",
            set_key_err: Some(true),
            known_get: Some(false),
            string_set: false,
        },
        ShapeRow {
            key: "harness.keep_warm",
            set_key_err: Some(false),
            known_get: Some(true),
            string_set: true,
        },
        ShapeRow {
            key: "harness.keep_warm.extra",
            set_key_err: Some(true),
            known_get: Some(false),
            string_set: false,
        },
        ShapeRow {
            key: "harness.keep_warm_min_ttl",
            set_key_err: Some(false),
            known_get: Some(true),
            string_set: true,
        },
        ShapeRow {
            key: "harness.keep_warm_min_ttl.extra",
            set_key_err: Some(true),
            known_get: Some(false),
            string_set: false,
        },
        ShapeRow {
            key: "harness.cache_keepalive_max",
            set_key_err: Some(false),
            known_get: Some(true),
            string_set: true,
        },
        ShapeRow {
            key: "harness.cache_keepalive_max.extra",
            set_key_err: Some(true),
            known_get: Some(false),
            string_set: false,
        },
        ShapeRow {
            key: "harness.budget",
            set_key_err: Some(false),
            known_get: Some(true),
            string_set: true,
        },
        ShapeRow {
            key: "harness.budget.extra",
            set_key_err: Some(true),
            known_get: Some(false),
            string_set: false,
        },
        ShapeRow {
            key: "harness.turn_budget",
            set_key_err: Some(false),
            known_get: Some(true),
            string_set: true,
        },
        ShapeRow {
            key: "harness.turn_budget.extra",
            set_key_err: Some(true),
            known_get: Some(false),
            string_set: false,
        },
        ShapeRow {
            key: "harness.prompt_cache_ttl",
            set_key_err: Some(false),
            known_get: Some(true),
            string_set: false,
        },
        ShapeRow {
            key: "harness.prompt_cache_ttl.fallback",
            set_key_err: Some(false),
            known_get: Some(true),
            string_set: true,
        },
        ShapeRow {
            key: "harness.prompt_cache_ttl.claude.subscription",
            set_key_err: Some(false),
            known_get: Some(true),
            string_set: true,
        },
        ShapeRow {
            key: "harness.prompt_cache_ttl.claude.subscription.extra",
            set_key_err: Some(true),
            known_get: Some(false),
            string_set: false,
        },
        ShapeRow {
            key: "harness.auto_redeem",
            set_key_err: Some(false),
            known_get: Some(true),
            string_set: false,
        },
        ShapeRow {
            key: "harness.auto_redeem.min_gain",
            set_key_err: Some(false),
            known_get: Some(true),
            string_set: true,
        },
        ShapeRow {
            key: "harness.auto_redeem.min_gain.extra",
            set_key_err: Some(true),
            known_get: Some(false),
            string_set: false,
        },
        ShapeRow {
            key: "harness.auto_redeem.codex",
            set_key_err: Some(false),
            known_get: Some(true),
            string_set: false,
        },
        ShapeRow {
            key: "harness.auto_redeem.codex.min_gain",
            set_key_err: Some(false),
            known_get: Some(true),
            string_set: true,
        },
        ShapeRow {
            key: "harness.auto_redeem.codex.min_gain.extra",
            set_key_err: Some(true),
            known_get: Some(false),
            string_set: false,
        },
        ShapeRow {
            key: "gc",
            set_key_err: Some(false),
            known_get: Some(true),
            string_set: false,
        },
        ShapeRow {
            key: "gc.older_than",
            set_key_err: Some(false),
            known_get: Some(true),
            string_set: true,
        },
        ShapeRow {
            key: "gc.older_than.extra",
            set_key_err: Some(true),
            known_get: Some(false),
            string_set: false,
        },
        ShapeRow {
            key: "gc.tmp_grace",
            set_key_err: Some(false),
            known_get: Some(true),
            string_set: true,
        },
        ShapeRow {
            key: "gc.tmp_grace.extra",
            set_key_err: Some(true),
            known_get: Some(false),
            string_set: false,
        },
        ShapeRow {
            key: "gc.transcript_retention",
            set_key_err: Some(false),
            known_get: Some(true),
            string_set: true,
        },
        ShapeRow {
            key: "gc.transcript_retention.extra",
            set_key_err: Some(true),
            known_get: Some(false),
            string_set: false,
        },
        ShapeRow {
            key: "gc.team_notes_retention",
            set_key_err: Some(false),
            known_get: Some(true),
            string_set: true,
        },
        ShapeRow {
            key: "gc.team_notes_retention.extra",
            set_key_err: Some(true),
            known_get: Some(false),
            string_set: false,
        },
        ShapeRow {
            key: "gc.tmp_floor_min",
            set_key_err: Some(false),
            known_get: Some(true),
            string_set: true,
        },
        ShapeRow {
            key: "gc.tmp_floor_min.extra",
            set_key_err: Some(true),
            known_get: Some(false),
            string_set: false,
        },
        ShapeRow {
            key: "gc.tmp_floor_percent",
            set_key_err: Some(false),
            known_get: Some(true),
            string_set: false,
        },
        ShapeRow {
            key: "remote",
            set_key_err: Some(false),
            known_get: Some(true),
            string_set: false,
        },
        ShapeRow {
            key: "remote.paste_max",
            set_key_err: Some(false),
            known_get: Some(true),
            string_set: true,
        },
        ShapeRow {
            key: "remote.paste_max.extra",
            set_key_err: Some(true),
            known_get: Some(false),
            string_set: false,
        },
        ShapeRow {
            key: "agents.subagents",
            set_key_err: Some(false),
            known_get: Some(true),
            string_set: false,
        },
        ShapeRow {
            key: "agents.subagents.timeout",
            set_key_err: Some(false),
            known_get: Some(true),
            string_set: true,
        },
        ShapeRow {
            key: "agents.subagents.timeout.extra",
            set_key_err: Some(true),
            known_get: Some(false),
            string_set: false,
        },
        ShapeRow {
            key: "agents.subagents.grace",
            set_key_err: Some(false),
            known_get: Some(true),
            string_set: true,
        },
        ShapeRow {
            key: "agents.subagents.grace.extra",
            set_key_err: Some(true),
            known_get: Some(false),
            string_set: false,
        },
        ShapeRow {
            key: "agents.subagents.linger",
            set_key_err: Some(false),
            known_get: Some(true),
            string_set: true,
        },
        ShapeRow {
            key: "agents.subagents.linger.extra",
            set_key_err: Some(true),
            known_get: Some(false),
            string_set: false,
        },
        ShapeRow {
            key: "agents.hibernate",
            set_key_err: Some(false),
            known_get: Some(true),
            string_set: false,
        },
        ShapeRow {
            key: "agents.hibernate.unload_after",
            set_key_err: Some(false),
            known_get: Some(true),
            string_set: true,
        },
        ShapeRow {
            key: "agents.hibernate.unload_after.extra",
            set_key_err: Some(true),
            known_get: Some(false),
            string_set: false,
        },
    ];

    for row in rows {
        let path = parse_key(row.key).unwrap();
        if let Some(expected_err) = row.set_key_err {
            assert_eq!(
                validate_set_key(&files, &path).is_err(),
                expected_err,
                "validate_set_key({})",
                row.key
            );
        }
        if let Some(expected_known) = row.known_get {
            assert_eq!(
                is_known_get_key(&files, &path).unwrap(),
                expected_known,
                "is_known_get_key({})",
                row.key
            );
        }
        let parsed = parse_set_value(&path, "1024");
        assert_eq!(
            parsed.is_str(),
            row.string_set,
            "parse_set_value({}, \"1024\") => {parsed:?}",
            row.key
        );
    }
}

#[test]
fn dead_key_arms_stay_refused_through_config_editor_set_and_unset() {
    let dir = tempfile::tempdir().unwrap();
    let agents_home = dir.path().join("agents-home");
    let files = MachineConfigFiles::from_paths(dir.path().join("config.toml"), &agents_home);
    let editor = ConfigEditor::new(files);

    for (key, tree, stem) in [
        ("agents.profiles", "agents", "<name>"),
        ("agents.profiles.worker", "agents", "worker"),
        ("agents.profiles.worker.auto-compact", "agents", "worker"),
        ("agents.teams", "teams", "<name>"),
        ("agents.teams.core", "teams", "core"),
        ("subagents.profiles", "subagents", "<name>"),
        ("subagents.profiles.worker", "subagents", "worker"),
        (
            "subagents.profiles.worker.auto-compact",
            "subagents",
            "worker",
        ),
    ] {
        let err = editor.set(key, "1024").expect_err(key);
        let expected = format!(
            "edit {}",
            agents_home.join(tree).join(format!("{stem}.md")).display()
        );
        assert!(
            matches!(&err, ConfigEditErr::InvalidKey(msg) if msg == &expected),
            "set {key}: expected InvalidKey({expected:?}), got {err:?}"
        );
    }

    for key in ["theme.glyphs.unicode", "theme.glyphs.nerd_font"] {
        let err = editor.set(key, "{}").expect_err(key);
        assert!(
            matches!(&err, ConfigEditErr::UnknownKey { key: got } if got == key),
            "set {key}: expected UnknownKey({key:?}), got {err:?}"
        );
    }

    let (_inline_dir, inline_ed) = inline_editor(
        "accounts = { capacity = { codex = { team_standard = { units = 160 } } } }\n",
    );
    let receipt = inline_ed
        .unset("accounts.capacity.codex.team_standard.units")
        .expect("unset units-only inline capacity override");
    assert_eq!(
        receipt,
        "unset accounts.capacity.codex.team_standard.units  (was 160; no default)"
    );
    assert!(
        matches!(
            inline_ed.get(Some("accounts.capacity.codex.team_standard")),
            Err(ConfigEditErr::UnsetKey { .. })
        ),
        "units-only inline capacity entry must be removed"
    );
}

#[test]
fn validate_set_value_pins_exact_invalid_value_messages() {
    let cases: [(&str, Value, &str); 47] = [
        (
            "loop.tasks.nightly.every",
            Value::from("30m"),
            "loop.tasks.nightly.every: a task no longer fires on `every`: write the interval as a `cron` expression (`*/30 * * * *` for every 30 minutes)",
        ),
        (
            "loop.tasks.nightly.in",
            Value::from("10m"),
            "loop.tasks.nightly.in: a task no longer fires on `in`: write the delay as `rimz loop add --at`",
        ),
        (
            "keys.keymap",
            Value::from(42),
            "keys.keymap must be rimz, tmux, zellij, or vim",
        ),
        (
            "keys.keymap",
            Value::from("nano"),
            "keys.keymap must be rimz, tmux, zellij, or vim",
        ),
        (
            "keys.prefix",
            Value::from(42),
            "keys.prefix must be a modified chord such as Alt+p, not a terminal key alias",
        ),
        (
            "keys.prefix",
            Value::from("Enter"),
            "keys.prefix must be a modified chord such as Alt+p, not a terminal key alias",
        ),
        (
            "accounts.codex.work.label",
            Value::from(42),
            "accounts.codex.work.label must be a string",
        ),
        (
            "accounts.codex.work.label",
            Value::from("bad\nlabel"),
            "accounts.codex.work.label must not contain control characters",
        ),
        (
            "gc.transcript_retention",
            Value::from(42),
            "gc.transcript_retention must be \"forever\" or a non-zero duration such as 30d or 12h (s/m/h/d)",
        ),
        (
            "gc.team_notes_retention",
            Value::from("0d"),
            "gc.team_notes_retention must be \"forever\" or a non-zero duration such as 30d or 12h (s/m/h/d)",
        ),
        (
            "harness.auto_redeem.min_gain",
            Value::from(42),
            "harness.auto_redeem.min_gain must be a duration string",
        ),
        (
            "harness.auto_redeem.codex.min_gain",
            Value::from("1w"),
            "harness.auto_redeem.codex.min_gain unknown duration unit `w`; use s/m/h/d",
        ),
        (
            "gc.older_than",
            Value::from(42),
            "gc.older_than must be a duration string",
        ),
        (
            "gc.older_than",
            Value::from("0h"),
            "gc.older_than must be greater than zero; use a duration such as 8h or 3d",
        ),
        (
            "gc.tmp_grace",
            Value::from(42),
            "gc.tmp_grace must be a duration string",
        ),
        (
            "gc.tmp_grace",
            Value::from("0h"),
            "gc.tmp_grace must be greater than zero; use a duration such as 8h or 3d",
        ),
        (
            "gc.tmp_floor_min",
            Value::from(42),
            "gc.tmp_floor_min must be a byte-size string",
        ),
        (
            "gc.tmp_floor_min",
            Value::from("3PB"),
            "gc.tmp_floor_min unknown size unit `PB`; use B/KB/KiB/MB/MiB/GB/GiB",
        ),
        (
            "remote.paste_max",
            Value::from(42),
            "remote.paste_max must be a byte-size string",
        ),
        (
            "remote.paste_max",
            Value::from("3PB"),
            "remote.paste_max unknown size unit `PB`; use B/KB/KiB/MB/MiB/GB/GiB",
        ),
        (
            "agents.subagents.linger",
            Value::from(42),
            "agents.subagents.linger must be a duration string",
        ),
        (
            "agents.subagents.linger",
            Value::from("30s"),
            "invalid agents.subagents.linger `30s`: must be at least 1m; use a duration of at least 1m, such as 10m",
        ),
        (
            "agents.subagents.timeout",
            Value::from(42),
            "agents.subagents.timeout must be a duration string",
        ),
        (
            "agents.subagents.grace",
            Value::from("1w"),
            "agents.subagents.grace unknown duration unit `w`; use s/m/h/d; use a duration such as 30m or 5m",
        ),
        (
            "agents.hibernate.unload_after",
            Value::from(42),
            "agents.hibernate.unload_after must be \"off\" or a duration string",
        ),
        (
            "agents.hibernate.unload_after",
            Value::from("31d"),
            "invalid agents.hibernate.unload_after `31d`: longer than 30d; use \"off\" or a duration from 0s through 30d",
        ),
        (
            "gc.tmp_floor_percent",
            Value::from("50"),
            "gc.tmp_floor_percent must be 0-100",
        ),
        (
            "gc.tmp_floor_percent",
            Value::from(101),
            "gc.tmp_floor_percent must be 0-100",
        ),
        (
            "agents.max-workflow-depth",
            Value::from("8"),
            "agents.max-workflow-depth must be a whole number from 1 to 255",
        ),
        (
            "agents.max-workflow-depth",
            Value::from(0),
            "agents.max-workflow-depth must be a whole number from 1 to 255",
        ),
        (
            "harness.budget",
            Value::from(42),
            "harness.budget must be a string ending in `/day`",
        ),
        (
            "harness.budget",
            Value::from("25"),
            "daily budget `25` must end in `/day`; use an amount such as `50/day`",
        ),
        (
            "accounts.budget.codex",
            Value::from(42),
            "accounts.budget.codex must be a string ending in `/day` or `/month`",
        ),
        (
            "accounts.codex.work.budget",
            Value::from("25/week"),
            "account budget `25/week` must end in `/day` or `/month`; use `50/day` or `300/month`",
        ),
        (
            "harness.turn_budget",
            Value::from(42),
            "harness.turn_budget must be a plain dollar amount string",
        ),
        (
            "harness.turn_budget",
            Value::from("5/day"),
            "turn budget `5/day` must be a plain dollar amount; use an amount such as `3` or `$2.50`",
        ),
        (
            "harness.auto_compact",
            Value::from(42),
            "harness.auto_compact must be off or a token count from 100k through 1M, such as 272k",
        ),
        (
            "harness.smart_compact",
            Value::from(42),
            "harness.smart_compact must be off, a token count such as 180k, or a percentage such as 70%",
        ),
        (
            "harness.flip_compact",
            Value::from(42),
            "harness.flip_compact must be off, a token count such as 180k, or a percentage such as 70%",
        ),
        (
            "harness.compact_instruction",
            Value::from(42),
            "harness.compact_instruction must be a string",
        ),
        (
            "harness.idle_compact",
            Value::from(42),
            "harness.idle_compact must be a string",
        ),
        (
            "harness.idle_compact",
            Value::from("nope"),
            "harness.idle_compact must be off or a positive token floor in digits or k, such as 100k or 1000k",
        ),
        (
            "harness.keep_warm",
            Value::from(42),
            "harness.keep_warm must be off or a duration such as 2h",
        ),
        (
            "harness.keep_warm_min_ttl",
            Value::from(42),
            "harness.keep_warm_min_ttl must be off or a duration such as 15m",
        ),
        (
            "theme.scheme",
            Value::from(42),
            "theme.scheme must be a string",
        ),
        (
            "theme.glyphs.set",
            Value::from(42),
            "theme.glyphs.set must be a string",
        ),
        (
            "theme.glyphs.unicode.tokens.total",
            Value::from(42),
            "theme.glyphs.unicode.tokens.total must be a string",
        ),
    ];

    for (key, value, expected) in cases {
        let path = parse_key(key).unwrap();
        let err = validate_set_value(&path, &value)
            .expect_err(&format!("validate_set_value({key}, {value}) must refuse"));
        assert!(
            matches!(&err, ConfigEditErr::InvalidValue(msg) if msg == expected),
            "validate_set_value({key}, {value}): expected InvalidValue({expected:?}), got {err:?}"
        );
    }

    for (key, raw, expected) in [
        (
            "theme.glyphs.set",
            "ascii",
            "unknown theme glyph set `ascii`; expected unicode or nerd_font",
        ),
        (
            "theme.glyphs.unicode.tokens.total",
            "",
            "sidebar glyph `tokens.total` must not contain empty glyphs",
        ),
        (
            "theme.glyphs.nerd_font.keys.focus",
            "abc",
            "sidebar glyph `keys.focus` must occupy one or two terminal cells; `abc` is 3 cells",
        ),
    ] {
        let path = parse_key(key).unwrap();
        let err = validate_set_value(&path, &Value::from(raw))
            .expect_err(&format!("validate_set_value({key}, {raw:?}) must refuse"));
        assert!(
            matches!(&err, ConfigEditErr::InvalidValue(msg) if msg == expected),
            "validate_set_value({key}, {raw:?}): expected InvalidValue({expected:?}), got {err:?}"
        );
    }

    let scheme_err = validate_set_value(
        &parse_key("theme.scheme").unwrap(),
        &Value::from("NoSuchBundledScheme"),
    )
    .expect_err("unknown theme scheme must refuse");
    let scheme_prefix = "unknown sidebar theme scheme `NoSuchBundledScheme`; ";
    let scheme_suffix = " bundled Alacritty themes in crates/rimz/themes/alacritty (see `rimz list-themes`); or a path to an Alacritty .toml";
    assert!(
        matches!(
            &scheme_err,
            ConfigEditErr::InvalidValue(msg)
                if msg
                    .strip_prefix(scheme_prefix)
                    .and_then(|rest| rest.strip_suffix(scheme_suffix))
                    .is_some_and(|count| count.parse::<usize>().is_ok())
        ),
        "validate_set_value(theme.scheme): expected InvalidValue({scheme_prefix:?} <count> {scheme_suffix:?}), got {scheme_err:?}"
    );
}

#[test]
fn merge_defaults_preserves_inline_table_shapes_and_nested_inlines() {
    let dir = tempfile::tempdir().unwrap();
    let files = MachineConfigFiles::from_paths(
        dir.path().join("config.toml"),
        dir.path().join("agents-home"),
    );
    std::fs::write(
        files.core_path(),
        "[accounts.codex]\n\
         work = { label = \"Work\" }\n\
         empty = {}\n\n\
         [lsp.servers]\n\
         rust = { command = [\"rust-analyzer\"], extensions = [\"rs\"], root-markers = [\"Cargo.toml\"] }\n",
    )
    .unwrap();
    std::fs::write(
        files.path(Kind::Theme),
        "[theme]\ndisplay = { popup = { max_cols = 120 } }\n",
    )
    .unwrap();
    let editor = ConfigEditor::new(files);

    let report = editor.merge_defaults().unwrap();
    let core = &report.files[0];
    let theme = &report.files[1];
    assert!(core.skipped.is_empty(), "core skipped: {:?}", core.skipped);
    assert!(
        matches!(core.action, MergeAction::Merged { kept: 3 }),
        "expected core kept=3, got {:?}",
        core.action
    );
    assert!(
        theme.skipped.is_empty(),
        "theme skipped: {:?}",
        theme.skipped
    );
    assert!(
        matches!(theme.action, MergeAction::Merged { kept: 1 }),
        "expected theme kept=1, got {:?}",
        theme.action
    );

    let core_text = std::fs::read_to_string(editor.files.core_path()).unwrap();
    assert!(
        core_text.contains("[accounts.codex.empty]\n"),
        "empty inline named account missing:\n{core_text}"
    );
    assert!(
        core_text.contains("[accounts.codex.work]\nlabel = \"Work\" \n"),
        "scalar leaf inside inline table missing:\n{core_text}"
    );
    assert_eq!(
        editor
            .get(Some("accounts.codex.work.label"))
            .unwrap()
            .as_str(),
        Some("Work")
    );
    assert!(
        core_text.contains(
            "[lsp.servers.rust]\ncommand = [\"rust-analyzer\"]\nextensions = [\"rs\"]\nroot-markers = [\"Cargo.toml\"]\n"
        ),
        "whole-struct inline lsp server missing:\n{core_text}"
    );
    let theme_text = std::fs::read_to_string(editor.files.path(Kind::Theme)).unwrap();
    assert!(
        theme_text.contains("\nmax_cols = 120"),
        "nested inline scalar leaf missing:\n{theme_text}"
    );
    assert_eq!(
        editor
            .get(Some("theme.display.popup.max_cols"))
            .unwrap()
            .as_integer(),
        Some(120)
    );
}

#[test]
fn place_new_table_positions_accounts_after_nested_table_and_array_of_tables() {
    let (_nested_dir, nested_ed) = inline_editor(
        "[harness.prompt_cache_ttl.claude]\nsubscription = \"1h\"\n\n\
         [harness.prompt_cache_ttl.codex]\nsubscription = \"1h\"\n\n\
         [harness.prompt_cache_ttl.pi]\nsubscription = \"1h\"\n",
    );
    nested_ed
        .upsert_named_account(
            &crate::ids::AgentKind::new_unchecked("codex"),
            &"work".parse().unwrap(),
            None,
            None,
            Some("Work"),
        )
        .unwrap();
    let nested_text = std::fs::read_to_string(nested_ed.files.core_path()).unwrap();
    assert_eq!(
        nested_text,
        "[harness.prompt_cache_ttl.claude]\nsubscription = \"1h\"\n\n\
         [harness.prompt_cache_ttl.codex]\nsubscription = \"1h\"\n\n\
         [harness.prompt_cache_ttl.pi]\nsubscription = \"1h\"\n\n\
         [accounts.codex.work]\nlabel = \"Work\"\n"
    );

    let (_aot_dir, aot_ed) = inline_editor(
        "[[notifications.handler]]\nname = \"first\"\ncommand = \"true\"\n\n\
         [[notifications.handler]]\nname = \"second\"\ncommand = \"true\"\n",
    );
    aot_ed
        .upsert_named_account(
            &crate::ids::AgentKind::new_unchecked("codex"),
            &"work".parse().unwrap(),
            None,
            None,
            Some("Work"),
        )
        .unwrap();
    let aot_text = std::fs::read_to_string(aot_ed.files.core_path()).unwrap();
    assert_eq!(
        aot_text,
        "[[notifications.handler]]\nname = \"first\"\ncommand = \"true\"\n\n\
         [[notifications.handler]]\nname = \"second\"\ncommand = \"true\"\n\n\
         [accounts.codex.work]\nlabel = \"Work\"\n"
    );

    let (_before_aot_dir, before_aot_ed) = inline_editor(
        "[accounts.codex.one]\nlabel = \"One\"\n\n\
         # over handler\n\
         [[notifications.handler]]\nname = \"first\"\ncommand = \"true\"\n",
    );
    before_aot_ed
        .upsert_named_account(
            &crate::ids::AgentKind::new_unchecked("codex"),
            &"work".parse().unwrap(),
            None,
            None,
            Some("Work"),
        )
        .unwrap();
    let before_aot_text = std::fs::read_to_string(before_aot_ed.files.core_path()).unwrap();
    assert_eq!(
        before_aot_text,
        "[accounts.codex.one]\nlabel = \"One\"\n\n\
         [accounts.codex.work]\nlabel = \"Work\"\n\n\
         # over handler\n\
         [[notifications.handler]]\nname = \"first\"\ncommand = \"true\"\n"
    );
}

#[test]
fn write_defaults_without_force_fills_later_files_when_first_file_exists() {
    let dir = tempfile::tempdir().unwrap();
    let files = MachineConfigFiles::from_paths(
        dir.path().join("config.toml"),
        dir.path().join("agents-home"),
    );
    let editor = ConfigEditor::new(files);
    let kept = "# existing core config\n[notifications]\nenabled = false\n";
    std::fs::write(editor.files.core_path(), kept).unwrap();

    assert!(
        editor.write_defaults(false).unwrap(),
        "bootstrap must still write later files when config.toml already exists"
    );
    assert_eq!(
        std::fs::read_to_string(editor.files.core_path()).unwrap(),
        kept
    );
    for file in &editor.files.ordered()[1..] {
        assert_eq!(
            std::fs::read_to_string(file.path()).unwrap(),
            file.template(),
            "{} must be populated with its template",
            file.path().display()
        );
    }
}

#[test]
fn merge_defaults_appends_blocks_in_ascending_logical_key_order() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("config.toml");
    std::fs::write(
        &path,
        format!(
            "[lsp.servers.zeta]\n{LSP_SERVER_FIELDS}\n[lsp.servers.alpha]\n{LSP_SERVER_FIELDS}"
        ),
    )
    .unwrap();
    let editor = ConfigEditor::new(MachineConfigFiles::from_paths(
        &path,
        dir.path().join("agents-home"),
    ));

    let first = editor.merge_defaults().unwrap();
    assert!(first.files[0].skipped.is_empty());
    assert!(matches!(
        first.files[0].action,
        MergeAction::Merged { kept: 2 }
    ));
    let rendered = std::fs::read_to_string(&path).unwrap();
    let alpha_pos = rendered
        .find("[lsp.servers.alpha]")
        .expect("merged file must contain [lsp.servers.alpha]");
    let zeta_pos = rendered
        .find("[lsp.servers.zeta]")
        .expect("merged file must contain [lsp.servers.zeta]");
    assert!(
        alpha_pos < zeta_pos,
        "appended blocks must stay in ascending logical key order:\n{rendered}"
    );
}

#[test]
fn table_at_mut_converts_inline_ancestors_before_placing_new_table() {
    let mut doc: DocumentMut =
        "accounts = { codex = { team-2 = {} } }\n\n[notifications]\n# tail\n"
            .parse()
            .unwrap();
    table_at_mut(&mut doc, &parse_key("accounts.codex.team-1").unwrap())
        .unwrap()
        .set_implicit(false);
    let rendered = doc.to_string();
    let account_pos = rendered
        .find("[accounts.codex.team-1]")
        .expect("new account header");
    let notifications_pos = rendered
        .find("[notifications]")
        .expect("notifications header");
    assert!(
        account_pos < notifications_pos,
        "new table under converted inline ancestor must stay beside its section:\n{rendered}"
    );
}

#[test]
fn inline_into_block_clears_dotted_entry_key_and_value_decor() {
    let (_dir, editor) =
        inline_editor("[accounts]\ncodex = {\n  team-1 = {},\n  team-2.label   =   \"x\",\n}\n");
    editor
        .upsert_named_account(
            &crate::ids::AgentKind::new_unchecked("codex"),
            &"team-1".parse().unwrap(),
            None,
            None,
            Some("one"),
        )
        .unwrap();
    let rendered = std::fs::read_to_string(editor.files.core_path()).unwrap();
    assert!(
        rendered.contains("\nteam-2.label = \"x\"\n"),
        "dotted entry must clear stale key suffix and value prefix decor:\n{rendered}"
    );
}

#[test]
fn preserve_removed_table_comments_receiver_inherits_prior_position() {
    let mut doc: DocumentMut =
        "[a]\nx = 1\n# over entry 0\n[[a.b]]\ny = 1\n# over entry 1\n[[a.b]]\ny = 2\n[d]\nw = 1\n"
            .parse()
            .unwrap();
    doc["a"]["b"]
        .as_array_of_tables_mut()
        .unwrap()
        .get_mut(1)
        .unwrap()
        .set_position(None);
    doc["d"].as_table_mut().unwrap().set_position(None);

    set_document_value(
        &mut doc,
        &parse_key("a.b").unwrap(),
        parse_edit_value("[{ y = 3 }]"),
    )
    .unwrap();
    assert_eq!(
        doc.to_string(),
        "[a]\nx = 1\n# over entry 0\n[[a.b]]\ny = 3\n# over entry 1\n[d]\nw = 1\n"
    );
}

#[test]
fn template_equality_and_multiline_pin_match_ignore_toml_decor() {
    let (_merge_dir, merge_ed) =
        inline_editor("[tmux]\nhistory_limit = 100_000\nset_clipboard = 'on'\n");
    let report = merge_ed.merge_defaults().unwrap();
    assert!(report.files[0].skipped.is_empty());
    assert!(
        matches!(report.files[0].action, MergeAction::Merged { kept: 0 }),
        "semantically equal template overrides must not count as kept: {:?}",
        report.files[0].action
    );

    let (_pin_dir, pin_ed) =
        inline_editor("[palette]\npins = [\n  # favorite\n  { profile = \"coder\" },\n]\n");
    let coder = super::super::CombinationKey::for_profile("coder").unwrap();
    assert!(
        pin_ed.remove_pin(&coder).unwrap(),
        "pin_value_matches must ignore leading array-element comment decor"
    );
    let loaded =
        MachineConfig::load_from(pin_ed.files.core_path(), pin_ed.files.agents_home()).unwrap();
    assert!(loaded.palette.pins().is_empty());
}

#[test]
fn receipt_value_escapes_multiline_strings_and_del_control_chars() {
    let (_nl_dir, nl_ed) =
        inline_editor("[harness]\ncompact_instruction = \"\"\"\nline one\nline two\"\"\"\n");
    let nl_receipt = nl_ed.unset("harness.compact_instruction").unwrap();
    assert_eq!(
        nl_receipt,
        "unset harness.compact_instruction  (was \"line one\\nline two\"; no default)"
    );

    let (_del_dir, del_ed) =
        inline_editor("[harness]\ncompact_instruction = \"\"\"\nline\\u007f\ntwo\"\"\"\n");
    let del_receipt = del_ed.unset("harness.compact_instruction").unwrap();
    assert_eq!(
        del_receipt,
        "unset harness.compact_instruction  (was \"line\\u007f\\ntwo\"; no default)"
    );
}

#[test]
fn built_in_default_reports_each_skipped_theme_section() {
    let dir = tempfile::tempdir().unwrap();
    let editor = ConfigEditor::new(MachineConfigFiles::from_paths(
        dir.path().join("config.toml"),
        dir.path().join("agents-home"),
    ));

    editor.set("theme.display.popup.max_cols", "120").unwrap();
    assert_eq!(
        editor.unset("theme.display.popup.max_cols").unwrap(),
        "unset theme.display.popup.max_cols  (was 120; default 160)"
    );

    editor.set("theme.mode", "truecolor").unwrap();
    assert_eq!(
        editor.unset("theme.mode").unwrap(),
        "unset theme.mode  (was \"truecolor\"; default \"auto\")"
    );

    editor.set("theme.animations.unread", "blink").unwrap();
    assert_eq!(
        editor.unset("theme.animations").unwrap(),
        "unset theme.animations  (was { unread = \"blink\" }; default {})"
    );

    editor.set("theme.pets.enabled", "true").unwrap();
    assert_eq!(
        editor.unset("theme.pets.enabled").unwrap(),
        "unset theme.pets.enabled  (was true; default false)"
    );

    assert_eq!(
        built_in_default("theme.glyphs").unwrap(),
        Some(toml::Value::Table(toml::Table::new()))
    );
}

#[test]
fn set_receipt_reports_built_in_defaults_for_theme_keys() {
    let dir = tempfile::tempdir().unwrap();
    let editor = ConfigEditor::new(MachineConfigFiles::from_paths(
        dir.path().join("config.toml"),
        dir.path().join("agents-home"),
    ));

    assert_eq!(
        editor.set("theme", "Catppuccin Mocha").unwrap(),
        "set theme.scheme = \"Catppuccin Mocha\"  (was \"TokyoNight Night\", the default)"
    );
    assert_eq!(
        editor
            .set("theme.display.highlight_steps.band", "128")
            .unwrap(),
        "set theme.display.highlight_steps.band = 128  (was 5, the default)"
    );
    assert_eq!(
        editor.set("theme.pets.enabled", "false").unwrap(),
        "set theme.pets.enabled = false  (unchanged)"
    );
    assert_eq!(
        editor.set("theme.selection_bg", "#2f3b63").unwrap(),
        "set theme.selection_bg = \"#2f3b63\"  (was unset)"
    );
}

#[test]
fn unset_reports_scheme_default_only_for_scheme_color_keys() {
    let dir = tempfile::tempdir().unwrap();
    let editor = ConfigEditor::new(MachineConfigFiles::from_paths(
        dir.path().join("config.toml"),
        dir.path().join("agents-home"),
    ));

    editor.set("theme.providers.claude.logo", "C").unwrap();
    editor
        .set("theme.providers.claude.product_name", "Claude")
        .unwrap();
    editor
        .set("theme.providers.claude.ascii_art", "art")
        .unwrap();
    editor
        .set("theme.providers.claude.color", "#d97757")
        .unwrap();
    editor.set("theme.style", "modern").unwrap();
    editor.set("theme.selection_bg", "#2f3b63").unwrap();
    editor.set("theme.colors.normal.red", "#ff0000").unwrap();

    assert_eq!(
        editor.unset("theme.providers.claude.logo").unwrap(),
        "unset theme.providers.claude.logo  (was \"C\"; no default)"
    );
    assert_eq!(
        editor.unset("theme.providers.claude.product_name").unwrap(),
        "unset theme.providers.claude.product_name  (was \"Claude\"; no default)"
    );
    assert_eq!(
        editor.unset("theme.providers.claude.ascii_art").unwrap(),
        "unset theme.providers.claude.ascii_art  (was \"art\"; no default)"
    );
    assert_eq!(
        editor.unset("theme.providers.claude.color").unwrap(),
        "unset theme.providers.claude.color  (was \"#d97757\"; now the scheme default)"
    );
    assert_eq!(
        editor.unset("theme.style").unwrap(),
        "unset theme.style  (was \"modern\"; no default)"
    );
    assert_eq!(
        editor.unset("theme.selection_bg").unwrap(),
        "unset theme.selection_bg  (was \"#2f3b63\"; now the scheme default)"
    );
    assert_eq!(
        editor.unset("theme.colors.normal.red").unwrap(),
        "unset theme.colors.normal.red  (was \"#ff0000\"; now the scheme default)"
    );

    editor.set("theme.providers.claude.logo", "C").unwrap();
    assert_eq!(
        editor.unset("theme.providers.claude").unwrap(),
        "unset theme.providers.claude  (was { logo = \"C\" }; no default)"
    );

    for role in [
        "good",
        "warn",
        "caution",
        "alarm",
        "accent",
        "cool",
        "meta",
        "body",
        "muted",
        "faint",
        "rule",
        "selection",
        "selection_bg",
    ] {
        assert!(
            is_scheme_color_key(&format!("theme.{role}")),
            "theme.{role} must be a scheme color key"
        );
    }
    for non_color in [
        "theme.style",
        "theme.providers",
        "theme.providers.claude",
        "theme.providers.claude.logo",
        "theme.providers.claude.product_name",
        "theme.providers.claude.ascii_art",
        "theme.providers.claude.color.extra",
        "theme.unknown",
    ] {
        assert!(
            !is_scheme_color_key(non_color),
            "{non_color} must not be a scheme color key"
        );
    }
}

#[test]
fn throttle_byte_size_keys_parse_bare_numbers_as_strings_and_validate() {
    for raw_key in ["throttle.min-memory", "throttle.min-disk"] {
        let key = parse_key(raw_key).unwrap();
        assert_eq!(
            parse_set_value(&key, "1024").as_str(),
            Some("1024"),
            "{raw_key} must keep bare numbers as strings"
        );
    }

    let dir = tempfile::tempdir().unwrap();
    let editor = ConfigEditor::new(MachineConfigFiles::from_paths(
        dir.path().join("config.toml"),
        dir.path().join("definitions"),
    ));

    editor.set("throttle.min-memory", "1024").unwrap();
    assert_eq!(
        editor.get(Some("throttle.min-memory")).unwrap().as_str(),
        Some("1024")
    );
    editor.set("throttle.min-disk", "4096").unwrap();
    assert_eq!(
        editor.get(Some("throttle.min-disk")).unwrap().as_str(),
        Some("4096")
    );
    editor.set("throttle.min-memory", "8GB").unwrap();
    assert_eq!(
        editor.get(Some("throttle.min-memory")).unwrap().as_str(),
        Some("8GB")
    );
    editor.set("throttle.min-disk", "20GiB").unwrap();
    assert_eq!(
        editor.get(Some("throttle.min-disk")).unwrap().as_str(),
        Some("20GiB")
    );

    assert!(editor.set("throttle.min-memory", "0").is_err());
    assert!(editor.set("throttle.min-disk", "3PB").is_err());
}

#[test]
fn hibernate_swap_and_startup_relaunch_wait_parse_bare_numbers_and_validate() {
    for raw_key in [
        "agents.hibernate.after",
        "agents.hibernate.deep_after",
        "agents.startup-relaunch-wait",
    ] {
        let key = parse_key(raw_key).unwrap();
        assert_eq!(
            parse_set_value(&key, "10").as_str(),
            Some("10"),
            "{raw_key} must keep bare numbers as strings"
        );
        for bad in ["10", "25h", "off", "soon", ""] {
            let err = validate_set_value(&key, &parse_set_value(&key, bad))
                .expect_err(&format!("{raw_key}={bad}"))
                .to_string();
            assert!(err.contains(raw_key), "{raw_key}={bad}: {err}");
        }
        for good in ["0s", "3s", "10m", "24h"] {
            validate_set_value(&key, &parse_set_value(&key, good))
                .unwrap_or_else(|err| panic!("{raw_key}={good}: {err}"));
        }
    }

    let dir = tempfile::tempdir().unwrap();
    let config_path = dir.path().join("config.toml");
    let editor = ConfigEditor::new(MachineConfigFiles::from_paths(
        config_path.clone(),
        dir.path().join("definitions"),
    ));

    editor.set("agents.hibernate.deep_after", "4h").unwrap();
    assert_eq!(
        editor
            .get(Some("agents.hibernate.deep_after"))
            .unwrap()
            .as_str(),
        Some("4h")
    );
    editor.set("agents.hibernate.after", "2h").unwrap();
    assert_eq!(
        editor.get(Some("agents.hibernate.after")).unwrap().as_str(),
        Some("2h")
    );
    let order_after_err = editor
        .set("agents.hibernate.after", "5h")
        .expect_err("after above deep_after must refuse")
        .to_string();
    assert!(
        order_after_err.contains("must be at least agents.hibernate.after"),
        "{order_after_err}"
    );
    let order_deep_err = editor
        .set("agents.hibernate.deep_after", "1h")
        .expect_err("deep_after below after must refuse")
        .to_string();
    assert!(
        order_deep_err.contains("must be at least agents.hibernate.after"),
        "{order_deep_err}"
    );
    assert!(editor.set("agents.hibernate.after", "10").is_err());
    assert!(editor.set("agents.hibernate.after", "25h").is_err());
    assert!(editor.set("agents.hibernate.deep_after", "10").is_err());
    assert!(editor.set("agents.hibernate.deep_after", "25h").is_err());

    editor.set("agents.startup-relaunch-wait", "5s").unwrap();
    assert_eq!(
        editor
            .get(Some("agents.startup-relaunch-wait"))
            .unwrap()
            .as_str(),
        Some("5s")
    );
    editor.set("agents.startup-relaunch-wait", "0s").unwrap();
    assert_eq!(
        editor
            .get(Some("agents.startup-relaunch-wait"))
            .unwrap()
            .as_str(),
        Some("0s")
    );
    editor.set("agents.startup-relaunches", "0").unwrap();
    assert!(editor.set("agents.startup-relaunch-wait", "10").is_err());
    assert!(editor.set("agents.startup-relaunch-wait", "25h").is_err());
    assert!(editor.set("agents.startup-relaunch-wait", "soon").is_err());

    std::fs::write(
        &config_path,
        "[agents.hibernate]\nafter = \"bad\"\ndeep_after = \"also-bad\"\n",
    )
    .unwrap();
    editor.set("agents.hibernate.unload_after", "12h").unwrap();
    editor.set("agents.hibernate.after", "30m").unwrap();
    editor.set("agents.hibernate.deep_after", "120m").unwrap();
    assert!(
        editor
            .set(
                "agents.hibernate",
                "{ after = \"5h\", deep_after = \"1h\" }"
            )
            .is_err()
    );
    assert!(
        editor
            .set("agents.hibernate", "{ unload_after = \"bad\" }")
            .is_err()
    );
}

#[test]
fn auto_approve_delay_parses_bare_numbers_and_validates() {
    let raw_key = "agents.auto-approve-delay";
    let key = parse_key(raw_key).unwrap();
    assert_eq!(
        parse_set_value(&key, "5").as_str(),
        Some("5"),
        "{raw_key} must keep bare numbers as strings"
    );
    for bad in ["5", "0s", "179s", "2m", "off", "soon", ""] {
        let err = validate_set_value(&key, &parse_set_value(&key, bad))
            .expect_err(&format!("{raw_key}={bad}"))
            .to_string();
        assert!(err.contains(raw_key), "{raw_key}={bad}: {err}");
        assert!(
            err.contains("rimz config set agents.auto-approve-delay 5m"),
            "{raw_key}={bad}: {err}"
        );
    }
    assert_eq!(
        validate_set_value(&key, &toml_edit::Value::from(180))
            .expect_err("non-string value must refuse")
            .to_string(),
        "agents.auto-approve-delay must be a duration string",
    );
    for good in ["3m", "180s", "5m", "2h", "30d"] {
        validate_set_value(&key, &parse_set_value(&key, good))
            .unwrap_or_else(|err| panic!("{raw_key}={good}: {err}"));
    }

    let dir = tempfile::tempdir().unwrap();
    let config_path = dir.path().join("config.toml");
    let editor = ConfigEditor::new(MachineConfigFiles::from_paths(
        config_path,
        dir.path().join("definitions"),
    ));

    editor.set(raw_key, "3m").unwrap();
    assert_eq!(editor.get(Some(raw_key)).unwrap().as_str(), Some("3m"));
    editor.set(raw_key, "30d").unwrap();
    assert_eq!(editor.get(Some(raw_key)).unwrap().as_str(), Some("30d"));
    for bad in ["2m", "179s", "5", "soon"] {
        let err = editor
            .set(raw_key, bad)
            .expect_err(&format!("set {raw_key}={bad} must refuse"))
            .to_string();
        assert!(err.contains(raw_key), "{raw_key}={bad}: {err}");
    }
    assert_eq!(editor.get(Some(raw_key)).unwrap().as_str(), Some("30d"));

    let leaf_sub_floor_err = editor
        .set(raw_key, "2m")
        .expect_err("leaf sub-floor must refuse")
        .to_string();
    let parent_sub_floor_err = editor
        .set("agents", "{ auto-approve-delay = \"2m\" }")
        .expect_err("parent table sub-floor must refuse")
        .to_string();
    assert_eq!(parent_sub_floor_err, leaf_sub_floor_err);

    let leaf_garbage_err = editor
        .set(raw_key, "soon")
        .expect_err("leaf garbage must refuse")
        .to_string();
    let parent_garbage_err = editor
        .set("agents", "{ auto-approve-delay = \"soon\" }")
        .expect_err("parent table garbage must refuse")
        .to_string();
    assert_eq!(parent_garbage_err, leaf_garbage_err);

    assert!(
        editor
            .set("agents", "{ auto-approve-delay = 180 }")
            .is_err(),
        "parent table non-string auto-approve-delay must refuse"
    );
    assert_eq!(editor.get(Some(raw_key)).unwrap().as_str(), Some("30d"));

    editor
        .set("agents", "{ auto-approve-delay = \"3m\" }")
        .unwrap();
    assert_eq!(editor.get(Some(raw_key)).unwrap().as_str(), Some("3m"));
    editor.unset("agents").unwrap();
    assert_eq!(editor.get(Some(raw_key)).unwrap().as_str(), Some("5m"));

    editor.set(raw_key, "10m").unwrap();
    assert_eq!(editor.get(Some(raw_key)).unwrap().as_str(), Some("10m"));
    editor.unset(raw_key).unwrap();
    assert_eq!(editor.get(Some(raw_key)).unwrap().as_str(), Some("5m"));
}

#[test]
fn agents_parent_tables_validate_startup_relaunch_wait_and_linger() {
    let dir = tempfile::tempdir().unwrap();
    let editor = ConfigEditor::new(MachineConfigFiles::from_paths(
        dir.path().join("config.toml"),
        dir.path().join("definitions"),
    ));

    let cases = [
        (
            "agents.startup-relaunch-wait",
            "48h",
            "agents",
            "{ startup-relaunch-wait = \"48h\" }",
        ),
        (
            "agents.subagents.linger",
            "5w",
            "agents",
            "{ subagents = { linger = \"5w\" } }",
        ),
        (
            "agents.subagents.linger",
            "30s",
            "agents.subagents",
            "{ linger = \"30s\" }",
        ),
    ];
    for (leaf, bad, parent, table) in cases {
        let leaf_err = editor
            .set(leaf, bad)
            .expect_err(&format!("set {leaf}={bad} must refuse"))
            .to_string();
        let parent_err = editor
            .set(parent, table)
            .expect_err(&format!("set {parent}={table} must refuse"))
            .to_string();
        assert_eq!(parent_err, leaf_err, "{parent}={table}");
    }
    assert_eq!(
        editor
            .get(Some("agents.startup-relaunch-wait"))
            .unwrap()
            .as_str(),
        Some("3s")
    );
    assert_eq!(
        editor
            .get(Some("agents.subagents.linger"))
            .unwrap()
            .as_str(),
        Some("10m")
    );

    editor
        .set("agents", "{ startup-relaunch-wait = \"24h\" }")
        .unwrap();
    assert_eq!(
        editor
            .get(Some("agents.startup-relaunch-wait"))
            .unwrap()
            .as_str(),
        Some("24h")
    );
    editor.unset("agents").unwrap();
    assert_eq!(
        editor
            .get(Some("agents.startup-relaunch-wait"))
            .unwrap()
            .as_str(),
        Some("3s")
    );

    editor
        .set("agents.subagents", "{ linger = \"2m\" }")
        .unwrap();
    assert_eq!(
        editor
            .get(Some("agents.subagents.linger"))
            .unwrap()
            .as_str(),
        Some("2m")
    );
    editor.unset("agents.subagents").unwrap();
    assert_eq!(
        editor
            .get(Some("agents.subagents.linger"))
            .unwrap()
            .as_str(),
        Some("10m")
    );
}

#[test]
fn empty_named_account_upsert_and_check_validate_merged_config() {
    let dir = tempfile::tempdir().unwrap();
    let config_path = dir.path().join("config.toml");
    let invalid = "[tmux]\nhistory_limit = \"bad\"\n";
    std::fs::write(&config_path, invalid).unwrap();

    let editor = ConfigEditor::new(MachineConfigFiles::from_paths(
        config_path.clone(),
        dir.path().join("definitions"),
    ));
    let claude = crate::ids::AgentKind::new_unchecked("claude");
    let personal: crate::ids::LoginName = "personal".parse().unwrap();

    let check_err = editor
        .check_named_account_update(&claude, &personal, None, None)
        .expect_err("empty named-account check must reject invalid config.toml");
    assert!(
        matches!(check_err, ConfigEditErr::ValidateMerged { .. }),
        "expected ValidateMerged from check_named_account_update, got: {check_err:?}"
    );

    let upsert_err = editor
        .upsert_named_account(&claude, &personal, None, None, None)
        .expect_err("empty named-account upsert must reject invalid config.toml");
    assert!(
        matches!(upsert_err, ConfigEditErr::ValidateMerged { .. }),
        "expected ValidateMerged from upsert_named_account, got: {upsert_err:?}"
    );
    assert_eq!(
        std::fs::read_to_string(&config_path).unwrap(),
        invalid,
        "failed empty upsert must leave config.toml untouched"
    );

    std::fs::write(
        &config_path,
        "[accounts.claude.personal]\n[tmux]\nhistory_limit = \"bad\"\n",
    )
    .unwrap();
    let existing_err = editor
        .upsert_named_account(&claude, &personal, None, None, None)
        .expect_err("no-op upsert on existing account must still validate config.toml");
    assert!(
        matches!(existing_err, ConfigEditErr::ValidateMerged { .. }),
        "expected ValidateMerged on existing empty account, got: {existing_err:?}"
    );
}

#[test]
fn commented_default_line_ignores_lines_inside_multiline_strings() {
    let dir = tempfile::tempdir().unwrap();
    let config_path = dir.path().join("config.toml");
    let editor = ConfigEditor::new(MachineConfigFiles::from_paths(
        config_path.clone(),
        dir.path().join("definitions"),
    ));

    std::fs::write(
        &config_path,
        "[harness]\ncompact_instruction = \"\"\"\n# keep_warm = \"off\"\n\"\"\"\n",
    )
    .unwrap();
    editor.set("harness.keep_warm", "1h").unwrap();
    assert_eq!(
        editor
            .get(Some("harness.compact_instruction"))
            .unwrap()
            .as_str(),
        Some("# keep_warm = \"off\"\n")
    );
    assert_eq!(
        editor.get(Some("harness.keep_warm")).unwrap().as_str(),
        Some("1h")
    );

    editor.unset("harness.keep_warm").unwrap();
    let after_unset = std::fs::read_to_string(&config_path).unwrap();
    assert_eq!(
        editor
            .get(Some("harness.compact_instruction"))
            .unwrap()
            .as_str(),
        Some("# keep_warm = \"off\"\n")
    );
    assert!(
        after_unset.ends_with("# keep_warm = \"off\"\n"),
        "unset must restore the commented default outside the multiline string: {after_unset}"
    );

    std::fs::write(
        &config_path,
        "[harness]\ncompact_instruction = \"\"\"\n[tmux]\n# pane_border_lines = \"single\"\n\"\"\"\n# keep_warm = \"off\"\n",
    )
    .unwrap();
    editor.set("harness.keep_warm", "1h").unwrap();
    let after_header = std::fs::read_to_string(&config_path).unwrap();
    assert!(
        !after_header.contains("\n# keep_warm = \"off\""),
        "real commented default after a multiline string with [tmux] must uncomment in place: {after_header}"
    );
    assert_eq!(
        editor
            .get(Some("harness.compact_instruction"))
            .unwrap()
            .as_str(),
        Some("[tmux]\n# pane_border_lines = \"single\"\n")
    );
    editor.set("tmux.pane_border_lines", "heavy").unwrap();
    assert_eq!(
        editor
            .get(Some("harness.compact_instruction"))
            .unwrap()
            .as_str(),
        Some("[tmux]\n# pane_border_lines = \"single\"\n")
    );
    assert_eq!(
        editor.get(Some("tmux.pane_border_lines")).unwrap().as_str(),
        Some("heavy")
    );

    std::fs::write(
        &config_path,
        "[harness]\ncompact_instruction = '''\n# keep_warm = \"off\"\n[tmux]\n# pane_border_lines = \"single\"\n'''\n# keep_warm = \"off\"\n",
    )
    .unwrap();
    editor.set("harness.keep_warm", "1h").unwrap();
    let after_literal = std::fs::read_to_string(&config_path).unwrap();
    assert!(
        after_literal.contains("'''\n# keep_warm = \"off\"\n[tmux]\n# pane_border_lines = \"single\"\n'''\nkeep_warm = \"1h\"\n"),
        "literal multiline string must stay intact while real commented default uncomments: {after_literal}"
    );

    std::fs::write(
        &config_path,
        "[harness]\ncompact_instruction = \"\"\"\nkeep \\\"\\\"\\\" open\n# keep_warm = \"off\"\nend with quotes\"\"\"\"\"\n# keep_warm = \"off\"\n",
    )
    .unwrap();
    editor.set("harness.keep_warm", "1h").unwrap();
    let after_escapes = std::fs::read_to_string(&config_path).unwrap();
    assert!(
        after_escapes.contains("end with quotes\"\"\"\"\"\nkeep_warm = \"1h\"\n"),
        "escaped triple quotes must keep multiline open and 5-quote closer must close it: {after_escapes}"
    );
    assert_eq!(
        editor
            .get(Some("harness.compact_instruction"))
            .unwrap()
            .as_str(),
        Some("keep \"\"\" open\n# keep_warm = \"off\"\nend with quotes\"\"")
    );

    std::fs::write(
        &config_path,
        "[harness]\ncompact_instruction = \"single line \\\"\\\"\\\"\"\n# keep_warm = \"off\"\n",
    )
    .unwrap();
    editor.set("harness.keep_warm", "1h").unwrap();
    let after_single = std::fs::read_to_string(&config_path).unwrap();
    assert!(
        after_single
            .contains("compact_instruction = \"single line \\\"\\\"\\\"\"\nkeep_warm = \"1h\"\n"),
        "escaped triple quotes in a single-line string must not enter multiline mode: {after_single}"
    );
}

#[test]
fn nested_paths_under_leaf_and_unknown_struct_fields_are_unknown_keys() {
    let dir = tempfile::tempdir().unwrap();
    let files = MachineConfigFiles::from_paths(
        dir.path().join("config.toml"),
        dir.path().join("agents-home"),
    );
    let editor = ConfigEditor::new(files);

    for key in [
        "notifications.debounce_ms.foo",
        "notifications.triggers.foo",
        "tmux.history_limit.foo",
        "tmux.pane_border_lines.foo",
        "tiers.intern.foo",
        "tiers.routing.foo",
        "tiers.bogus",
        "lsp.servers.rust.bogus",
        "keys.keymap.extra",
        "keys.prefix.extra",
        "remote_control.claude.foo",
        "harness.prompt_cache_ttl.fallback.extra",
        "harness.prompt_cache_ttl.claude.subscription.extra",
        "harness.keep_warm.extra",
        "harness.keep_warm.max",
        "accounts.codex.work.bogus",
        "accounts.codex.work.label.extra",
        "agents.hibernate.unload_after.extra",
    ] {
        assert!(
            matches!(
                editor.get(Some(key)),
                Err(ConfigEditErr::UnknownKey { key: ref actual }) if actual == key
            ),
            "get({key}) must return UnknownKey, got {:?}",
            editor.get(Some(key))
        );
        assert!(
            matches!(
                editor.set(key, "1"),
                Err(ConfigEditErr::UnknownKey { key: ref actual }) if actual == key
            ),
            "set({key}) must return UnknownKey, got {:?}",
            editor.set(key, "1")
        );
        assert!(
            matches!(
                editor.unset(key),
                Err(ConfigEditErr::UnknownKey { key: ref actual }) if actual == key
            ),
            "unset({key}) must return UnknownKey, got {:?}",
            editor.unset(key)
        );
    }

    assert!(
        matches!(
            editor.set("harness.prompt_cache_ttl.amp.weekly", "10m"),
            Err(ConfigEditErr::Validate { ref message, .. })
                if message.contains("unknown sign-in")
        ),
        "harness.prompt_cache_ttl.amp.weekly must still report sign-in validation"
    );
    editor.set("harness.keep_warm", "2h").unwrap();
    assert!(
        matches!(
            editor.get(Some("lsp.servers.rust.init-options.foo.bar")),
            Err(ConfigEditErr::UnsetKey { .. })
        ),
        "free-form lsp.servers.<name>.init-options.* must remain a known key"
    );
}
