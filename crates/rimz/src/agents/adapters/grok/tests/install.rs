use super::super::{RIMZ_STATUS_LINE_MARKER, STATUS_LINE_COMMAND};
use super::*;
use crate::agents::StatusLineChange;

struct GrokHome {
    _dir: tempfile::TempDir,
    home: PathBuf,
    grok_home: PathBuf,
    bin_dir: PathBuf,
    hooks: PathBuf,
    config: PathBuf,
    state: PathBuf,
    mcp_state: PathBuf,
}

impl GrokHome {
    fn new_named() -> Self {
        let dir = tempfile::tempdir().unwrap();
        let home = dir.path().join("home");
        let grok_home = dir.path().join("named-grok");
        let bin_dir = dir.path().join("bin");
        std::fs::create_dir_all(&home).unwrap();
        std::fs::create_dir_all(&grok_home).unwrap();
        std::fs::create_dir_all(&bin_dir).unwrap();
        Self {
            hooks: grok_home.join("hooks/rimz.json"),
            config: grok_home.join("config.toml"),
            state: grok_home.join("rimz-statusline.toml"),
            mcp_state: grok_home.join("rimz-mcp-server.toml"),
            _dir: dir,
            home,
            grok_home,
            bin_dir,
        }
    }

    fn env(&self) -> BTreeMap<String, String> {
        BTreeMap::from([
            ("HOME".to_owned(), self.home.to_string_lossy().into_owned()),
            (
                "GROK_HOME".to_owned(),
                self.grok_home.to_string_lossy().into_owned(),
            ),
            (
                "PATH".to_owned(),
                self.bin_dir.to_string_lossy().into_owned(),
            ),
        ])
    }

    fn snapshot(&self) -> [Option<Vec<u8>>; 4] {
        [
            std::fs::read(&self.hooks).ok(),
            std::fs::read(&self.config).ok(),
            std::fs::read(&self.state).ok(),
            std::fs::read(&self.mcp_state).ok(),
        ]
    }
}

#[test]
fn wiring_inputs_stay_empty_under_full_scan_discovery() {
    use crate::agents::capabilities::CoreCapability;

    let env = BTreeMap::from([("GROK_HOME".to_owned(), "/fixture/grok".to_owned())]);
    assert!(
        GrokManagedIntegration
            .wiring_input_paths(super::super::GrokAdapter.spec(), &env)
            .is_empty()
    );
}

#[cfg(unix)]
#[test]
fn install_enforces_2_0_0_floor_and_keeps_hooks_disabled_file_only() {
    use std::os::unix::fs::PermissionsExt;

    let dir = tempfile::tempdir().unwrap();
    let bin_dir = dir.path().join("bin");
    let home = dir.path().join("grok-home");
    std::fs::create_dir_all(&bin_dir).unwrap();
    std::fs::create_dir_all(&home).unwrap();
    let shim = bin_dir.join("grok");
    let write_shim = |body: &str| {
        std::fs::write(&shim, format!("#!/bin/sh\n{body}\n")).unwrap();
        std::fs::set_permissions(&shim, std::fs::Permissions::from_mode(0o755)).unwrap();
    };
    let env = BTreeMap::from([
        ("PATH".to_owned(), bin_dir.to_string_lossy().into_owned()),
        ("GROK_HOME".to_owned(), home.to_string_lossy().into_owned()),
    ]);

    // Pre-unified 1.0.52 is refused at install_blocker, preview, and install.
    write_shim("echo 'grok 1.0.52'");
    let blocker = GrokManagedIntegration
        .install_blocker(&env)
        .expect("1.0.52 must be blocked");
    assert!(blocker.contains("1.0.52"), "{blocker}");
    assert!(blocker.contains("2.0.0"), "{blocker}");
    assert!(blocker.contains("run `grok update`"), "{blocker}");
    assert!(
        GrokManagedIntegration
            .preview(&env, Default::default())
            .is_err()
    );
    assert!(
        GrokManagedIntegration
            .install(&env, Default::default())
            .is_err()
    );
    // `hooks_disabled` stays strictly file-only and ignores CLI version.
    assert!(GrokManagedIntegration.hooks_disabled(&env).is_none());

    // Unified 2.0.6 banner passes.
    write_shim("echo 'grok 2.0.6 (945b2101f8a1, public 1.0.97) [unified]'");
    assert_eq!(GrokManagedIntegration.install_blocker(&env), None);
    assert!(
        GrokManagedIntegration
            .preview(&env, Default::default())
            .is_ok()
    );

    // Unparseable version output abstains.
    write_shim("echo 'custom dev build'");
    assert_eq!(GrokManagedIntegration.install_blocker(&env), None);

    // Missing binary abstains.
    std::fs::remove_file(&shim).unwrap();
    assert_eq!(GrokManagedIntegration.install_blocker(&env), None);

    // A named home can have no executable of its own or on PATH.
    let user_home = dir.path().join("user");
    let native_bin = user_home.join(".grok/bin");
    std::fs::create_dir_all(&native_bin).unwrap();
    write_shim("echo 'grok 1.0.52'");
    let native_grok = native_bin.join("grok");
    std::fs::rename(&shim, &native_grok).unwrap();
    let mut named_env = env;
    named_env.insert("HOME".to_owned(), user_home.to_string_lossy().into_owned());
    assert_eq!(
        GrokManagedIntegration.install_blocker(&named_env),
        Some(format!(
            "grok 1.0.52 at {} is older than 2.0.0, the oldest release RimZ supports; run `grok update`",
            native_grok.display()
        ))
    );
}

#[test]
fn managed_policy_uses_the_login_home() {
    let temp = tempfile::tempdir().unwrap();
    let named = temp.path().join("named");
    std::fs::create_dir(&named).unwrap();
    let policy = named.join("managed_config.toml");
    std::fs::write(&policy, "allow_managed_hooks_only = true").unwrap();
    let mut env = BTreeMap::from([("GROK_HOME".to_owned(), named.to_string_lossy().into_owned())]);
    let system = temp.path().join("system");
    let claude = temp.path().join("managed-settings.json");
    let reason = policy_blocker_for_env(&system, &env, &claude).expect("login policy blocks hooks");
    assert!(reason.contains(&policy.display().to_string()));
    env.insert(
        "GROK_HOME".to_owned(),
        temp.path().join("clean").to_string_lossy().into_owned(),
    );
    assert!(policy_blocker_for_env(&system, &env, &claude).is_none());
}

#[test]
fn managed_policy_layers_and_surviving_handlers() {
    let dir = tempfile::tempdir().unwrap();
    let system = dir.path().join("system");
    let user = dir.path().join("user");
    let claude = dir.path().join("managed-settings.json");
    std::fs::create_dir(&system).unwrap();
    std::fs::create_dir(&user).unwrap();
    let layers = [
        system.join("managed_config.toml"),
        system.join("requirements.toml"),
        user.join("managed_config.toml"),
        user.join("requirements.toml"),
        claude.clone(),
    ];
    for path in &layers {
        for key in ["allow_managed_hooks_only", "allowManagedHooksOnly"] {
            for value in [serde_json::json!(true), serde_json::json!("not-a-bool")] {
                let content = if path == &claude {
                    serde_json::json!({(key):value}).to_string()
                } else {
                    format!("{key} = {value}")
                };
                std::fs::write(path, content).unwrap();
                let reason =
                    policy_blocker_at(&system, Some(&user), &claude).expect("policy engaged");
                assert!(reason.contains(&path.display().to_string()));
                std::fs::remove_file(path).unwrap();
            }
        }
    }
    let pin = user.join("managed_config.toml");
    std::fs::write(&pin, "allow_managed_hooks_only = true").unwrap();
    let handler = "\n[hooks]\nSessionStart = [{ hooks = [{ type = 'command', command = 'rimz hooks feed --source grok' }] }]\n";
    std::fs::write(&pin, format!("allow_managed_hooks_only = true{handler}")).unwrap();
    assert!(
        policy_blocker_at(&system, Some(&user), &claude).is_some(),
        "user handler does not survive"
    );
    for name in ["managed_config.toml", "requirements.toml"] {
        let path = system.join(name);
        std::fs::write(&path, handler).unwrap();
        assert!(
            policy_blocker_at(&system, Some(&user), &claude).is_none(),
            "system handler survives"
        );
        std::fs::remove_file(path).unwrap();
    }
    std::fs::remove_file(&pin).unwrap();
    for path in &layers {
        std::fs::write(path, "{").unwrap();
        assert!(
            policy_blocker_at(&system, Some(&user), &claude).is_none(),
            "malformed layer skipped"
        );
        std::fs::write(
            path,
            if path == &claude {
                r#"{"allowManagedHooksOnly":false}"#
            } else {
                "allow_managed_hooks_only = false"
            },
        )
        .unwrap();
        assert!(policy_blocker_at(&system, Some(&user), &claude).is_none());
        std::fs::remove_file(path).unwrap();
    }
    assert!(policy_blocker_at(&system, Some(&user), &claude).is_none());
    std::fs::write(
        &claude,
        r#"{"allowManagedHooksOnly":false,"allow_managed_hooks_only":true}"#,
    )
    .unwrap();
    assert!(
        policy_blocker_at(&system, Some(&user), &claude).is_some(),
        "conflicting spellings engage"
    );
}

#[test]
fn statusline_install_and_uninstall_preserve_existing_toml_byte_for_byte() {
    for (case, original, expected_restored) in [
        (
            "comments_and_unrelated_tables",
            concat!(
                "# Top header comment\n",
                "model = \"grok-4.7\" # active model\n",
                "\n",
                "# Sandbox settings\n",
                "[sandbox]\n",
                "profile = \"off\"\n",
            ),
            concat!(
                "# Top header comment\n",
                "model = \"grok-4.7\" # active model\n",
                "\n",
                "# Sandbox settings\n",
                "[sandbox]\n",
                "profile = \"off\"\n",
            ),
        ),
        (
            "existing_ui_table_with_keys",
            concat!(
                "# Header\n",
                "[ui]\n",
                "# keep follow up\n",
                "follow_up_behavior = \"steer\"\n",
                "\n",
                "[sandbox]\n",
                "profile = \"off\"\n",
            ),
            concat!(
                "# Header\n",
                "[ui]\n",
                "# keep follow up\n",
                "follow_up_behavior = \"steer\"\n",
                "\n",
                "[sandbox]\n",
                "profile = \"off\"\n",
            ),
        ),
        (
            "explicit_empty_ui_table_survives_uninstall",
            concat!(
                "# keep my empty ui header\n",
                "[ui]\n",
                "\n",
                "[sandbox]\n",
                "profile = \"off\"\n",
            ),
            concat!(
                "# keep my empty ui header\n",
                "[ui]\n",
                "\n",
                "[sandbox]\n",
                "profile = \"off\"\n",
            ),
        ),
        (
            "no_trailing_newline",
            "model = \"grok-4.7\"",
            "model = \"grok-4.7\"\n",
        ),
        (
            "inline_ui_table",
            "ui = { follow_up_behavior = \"steer\" }\n",
            "ui = { follow_up_behavior = \"steer\" }\n",
        ),
        (
            "dotted_ui_key",
            "ui.follow_up_behavior = \"steer\"\n",
            "ui.follow_up_behavior = \"steer\"\n",
        ),
    ] {
        let home = GrokHome::new_named();
        std::fs::write(&home.config, original).unwrap();
        let env = home.env();

        let preview = GrokManagedIntegration
            .preview(&env, Default::default())
            .unwrap();
        assert_eq!(
            preview.status_line_change,
            Some(StatusLineChange::Added),
            "{case}"
        );
        assert!(
            preview.files.iter().any(|f| f.path == home.config),
            "{case}: preview must include config.toml"
        );
        assert!(
            !preview.files.iter().any(|f| f.path == home.state),
            "{case}: absent statusline needs no record row"
        );

        let report = GrokManagedIntegration
            .install(&env, Default::default())
            .unwrap();
        assert!(
            report
                .files
                .iter()
                .any(|f| f.path == home.config && f.existed),
            "{case}: report lists config.toml"
        );
        assert!(!home.state.exists(), "{case}: no displaced record");
        assert!(GrokManagedIntegration.installed(&env), "{case}");
        assert!(
            GrokManagedIntegration.managed_artifacts_present(&env),
            "{case}"
        );
        assert!(
            GrokManagedIntegration
                .outdated_files(&env, Default::default())
                .is_empty(),
            "{case}"
        );
        assert_eq!(
            GrokManagedIntegration.wrapped_status_line_command(&env),
            None,
            "{case}"
        );

        let installed = std::fs::read_to_string(&home.config).unwrap();
        let parsed: toml::Value = toml::from_str(&installed)
            .unwrap_or_else(|err| panic!("{case}: installed TOML invalid: {err}\n{installed}"));
        assert_eq!(
            parsed["ui"]["status_line"]["type"].as_str(),
            Some("command"),
            "{case}"
        );
        assert_eq!(
            parsed["ui"]["status_line"]["command"].as_str(),
            Some(STATUS_LINE_COMMAND),
            "{case}"
        );
        assert_eq!(
            parsed["mcp_servers"]["rimz"]["command"].as_str(),
            Some("rimz"),
            "{case}"
        );
        assert_eq!(
            parsed["mcp_servers"]["rimz"]["args"],
            toml::Value::try_from(["mcp", "serve", "--launch-env", "--parent-env"]).unwrap(),
            "{case}"
        );
        assert_eq!(
            parsed["mcp_servers"]["rimz"]["env"]["RIMZ_MCP_SERVE"].as_str(),
            Some("${RIMZ_MCP_SERVE:-}"),
            "{case}"
        );
        assert_eq!(
            parsed["mcp_servers"]["rimz"]["env"]["RIMZ_MCP_CWD"].as_str(),
            Some("${RIMZ_MCP_CWD:-}"),
            "{case}"
        );
        assert!(
            !installed.contains("_rimz_managed") && !installed.contains("_rimz_wrapped"),
            "{case}: no RimZ marker key in config.toml:\n{installed}"
        );

        // Reinstall is idempotent and leaves config.toml bytes untouched.
        let reinstall_preview = GrokManagedIntegration
            .preview(&env, Default::default())
            .unwrap();
        assert_eq!(
            reinstall_preview.status_line_change,
            Some(StatusLineChange::Unchanged),
            "{case}"
        );
        GrokManagedIntegration
            .install(&env, Default::default())
            .unwrap();
        assert_eq!(
            std::fs::read_to_string(&home.config).unwrap(),
            installed,
            "{case}: reinstall is idempotent"
        );

        // Uninstall restores the exact original bytes.
        GrokManagedIntegration.uninstall(&env).unwrap();
        assert!(!GrokManagedIntegration.installed(&env), "{case}");
        assert!(
            !GrokManagedIntegration.managed_artifacts_present(&env),
            "{case}"
        );
        assert_eq!(
            std::fs::read_to_string(&home.config).unwrap(),
            expected_restored,
            "{case}: uninstall must restore original bytes"
        );
    }
}

#[test]
fn disabled_off_none_hidden_and_untyped_tables_are_displaced_and_never_forwarded() {
    for (case, original) in [
        ("no_type_empty", "[ui.status_line]\n"),
        (
            "no_type_with_stale_command",
            concat!(
                "[ui.status_line]\n",
                "# leftover command\n",
                "command = \"old-script.sh\"\n",
                "padding = 4\n",
            ),
        ),
        (
            "disabled",
            concat!(
                "# keep header comment\n",
                "[ui.status_line]\n",
                "type = \"disabled\"\n",
                "command = \"should-not-forward\"\n",
                "padding = 3\n",
                "refresh_interval = 60\n",
            ),
        ),
        ("off", "[ui.status_line]\ntype = \"off\"\n"),
        ("none", "[ui.status_line]\ntype = \"none\"\n"),
        ("hidden", "[ui.status_line]\ntype = \"hidden\"\n"),
    ] {
        let home = GrokHome::new_named();
        std::fs::write(&home.config, original).unwrap();
        let env = home.env();

        let preview = GrokManagedIntegration
            .preview(&env, Default::default())
            .unwrap();
        assert_eq!(
            preview.status_line_change,
            Some(StatusLineChange::Added),
            "{case}"
        );
        assert!(
            preview
                .files
                .iter()
                .any(|f| f.path == home.state && !f.existed && !f.candidate.is_empty()),
            "{case}: displaced table is recorded in preview"
        );

        GrokManagedIntegration
            .install(&env, Default::default())
            .unwrap();
        assert!(home.state.is_file(), "{case}: record created");
        assert_eq!(
            GrokManagedIntegration.wrapped_status_line_command(&env),
            None,
            "{case}: disabled/untyped table must never be forwarded to"
        );

        let installed: toml::Value =
            toml::from_str(&std::fs::read_to_string(&home.config).unwrap()).unwrap();
        let sl = installed["ui"]["status_line"].as_table().unwrap();
        assert_eq!(
            sl.get("type").and_then(toml::Value::as_str),
            Some("command"),
            "{case}"
        );
        assert_eq!(
            sl.get("command").and_then(toml::Value::as_str),
            Some(STATUS_LINE_COMMAND),
            "{case}"
        );
        assert!(
            !sl.contains_key("padding") && !sl.contains_key("refresh_interval"),
            "{case}: disabled mode does not retain padding/refresh_interval: {sl:?}"
        );

        // Reinstall keeps the displaced record intact.
        let saved_record = std::fs::read_to_string(&home.state).unwrap();
        GrokManagedIntegration
            .install(&env, Default::default())
            .unwrap();
        assert_eq!(
            std::fs::read_to_string(&home.state).unwrap(),
            saved_record,
            "{case}: reinstall keeps record"
        );

        GrokManagedIntegration.uninstall(&env).unwrap();
        assert!(!home.state.exists(), "{case}: uninstall removes record");
        assert_eq!(
            std::fs::read_to_string(&home.config).unwrap(),
            original,
            "{case}: uninstall restores original bytes"
        );
    }
}

#[test]
fn user_command_statusline_wraps_retains_rendering_options_and_restores_byte_for_byte() {
    for (case, original, expected_cmd, has_padding, has_refresh) in [
        (
            "standard_table_with_comments_and_options",
            concat!(
                "# User config\n",
                "model = \"grok-4.7\"\n",
                "\n",
                "# Status line block\n",
                "[ui.status_line]\n",
                "# custom script\n",
                "type = \"command\"\n",
                "command = \"~/.grok/statusline.sh --fast\" # inline\n",
                "padding = 2\n",
                "refresh_interval = 300\n",
                "extra_user_key = \"keep-on-restore\"\n",
                "\n",
                "[sandbox]\n",
                "profile = \"workspace\"\n",
            ),
            Some("~/.grok/statusline.sh --fast"),
            true,
            true,
        ),
        (
            "inline_table_under_ui",
            "[ui]\nstatus_line = { type = \"command\", command = \"my-line\", padding = 1 } # end\n",
            Some("my-line"),
            true,
            false,
        ),
        (
            "inline_ui_and_inline_statusline",
            "ui = { status_line = { type = \"command\", command = \"my-inline\", refresh_interval = 15 }, theme = \"dark\" }\n",
            Some("my-inline"),
            false,
            true,
        ),
        (
            "dotted_keys",
            concat!(
                "ui.status_line.type = \"command\"\n",
                "ui.status_line.command = \"my-dotted\"\n",
                "ui.status_line.padding = 4\n",
            ),
            Some("my-dotted"),
            true,
            false,
        ),
        (
            "command_mode_with_empty_command_restores_without_forwarding",
            "[ui.status_line]\ntype = \"command\"\ncommand = \"\"\npadding = 2\n",
            None,
            true,
            false,
        ),
    ] {
        let home = GrokHome::new_named();
        std::fs::write(&home.config, original).unwrap();
        let env = home.env();

        let preview = GrokManagedIntegration
            .preview(&env, Default::default())
            .unwrap();
        let expected_change = match expected_cmd {
            Some(cmd) => StatusLineChange::Wrapping {
                original: cmd.to_owned(),
            },
            None => StatusLineChange::Added,
        };
        assert_eq!(preview.status_line_change, Some(expected_change), "{case}");

        GrokManagedIntegration
            .install(&env, Default::default())
            .unwrap();
        assert!(GrokManagedIntegration.installed(&env), "{case}");
        assert!(
            GrokManagedIntegration
                .outdated_files(&env, Default::default())
                .is_empty(),
            "{case}"
        );
        assert_eq!(
            GrokManagedIntegration
                .wrapped_status_line_command(&env)
                .as_deref(),
            expected_cmd,
            "{case}"
        );

        let installed: toml::Value =
            toml::from_str(&std::fs::read_to_string(&home.config).unwrap()).unwrap();
        let sl = installed["ui"]["status_line"].as_table().unwrap();
        assert_eq!(
            sl.get("type").and_then(toml::Value::as_str),
            Some("command"),
            "{case}"
        );
        assert_eq!(
            sl.get("command").and_then(toml::Value::as_str),
            Some(STATUS_LINE_COMMAND),
            "{case}"
        );
        assert_eq!(sl.contains_key("padding"), has_padding, "{case}: {sl:?}");
        assert_eq!(
            sl.contains_key("refresh_interval"),
            has_refresh,
            "{case}: {sl:?}"
        );
        assert!(!sl.contains_key("extra_user_key"), "{case}");

        // The record holds only `[ui.status_line]`.
        let record_val: toml::Value =
            toml::from_str(&std::fs::read_to_string(&home.state).unwrap()).unwrap();
        let root_tbl = record_val.as_table().unwrap();
        assert_eq!(root_tbl.len(), 1, "{case}: record root keys: {root_tbl:?}");
        let ui_tbl = root_tbl["ui"].as_table().unwrap();
        assert_eq!(ui_tbl.len(), 1, "{case}: record ui keys: {ui_tbl:?}");
        assert!(ui_tbl["status_line"].is_table(), "{case}");

        GrokManagedIntegration.uninstall(&env).unwrap();
        assert!(!home.state.exists(), "{case}");
        assert_eq!(
            std::fs::read_to_string(&home.config).unwrap(),
            original,
            "{case}: uninstall restores original bytes"
        );
    }
}

#[test]
fn builtin_and_other_statusline_modes_stay_untouched_and_count_as_satisfied() {
    for (case, original, expected_after_uninstall, leftover_marker) in [
        (
            "builtin_default",
            "[ui.status_line]\ntype = \"builtin\"\n",
            "[ui.status_line]\ntype = \"builtin\"\n",
            false,
        ),
        (
            "builtin_with_items",
            concat!(
                "# Built-in status bar\n",
                "[ui.status_line]\n",
                "type = \"builtin\"\n",
                "items = [\"cwd\", \"model\", \"context\", \"cost\"]\n",
            ),
            concat!(
                "# Built-in status bar\n",
                "[ui.status_line]\n",
                "type = \"builtin\"\n",
                "items = [\"cwd\", \"model\", \"context\", \"cost\"]\n",
            ),
            false,
        ),
        (
            "other_mode_string",
            "[ui.status_line]\ntype = \"preset\"\nname = \"compact\"\n",
            "[ui.status_line]\ntype = \"preset\"\nname = \"compact\"\n",
            false,
        ),
        (
            "builtin_with_leftover_rimz_command",
            concat!(
                "# Built-in bar\n",
                "[ui.status_line]\n",
                "type = \"builtin\"\n",
                "command = \"rimz statusline feed --source grok\"\n",
                "items = [\"cwd\", \"model\"]\n",
            ),
            concat!(
                "# Built-in bar\n",
                "[ui.status_line]\n",
                "type = \"builtin\"\n",
                "items = [\"cwd\", \"model\"]\n",
            ),
            true,
        ),
        (
            "other_mode_with_leftover_rimz_command",
            "[ui.status_line]\ntype = \"preset\"\ncommand = \"rimz statusline feed --source grok\"\n",
            "[ui.status_line]\ntype = \"preset\"\n",
            true,
        ),
    ] {
        let home = GrokHome::new_named();
        std::fs::write(&home.config, original).unwrap();
        let env = home.env();

        let preview = GrokManagedIntegration
            .preview(&env, Default::default())
            .unwrap();
        assert_eq!(preview.status_line_change, None, "{case}");
        let config_row = preview
            .files
            .iter()
            .find(|f| f.path == home.config)
            .expect("preview includes config.toml");
        assert!(config_row.existed, "{case}");
        let preview_parsed: toml::Value = toml::from_str(&config_row.candidate).unwrap();
        let original_parsed: toml::Value = toml::from_str(original).unwrap();
        assert_eq!(
            preview_parsed["ui"]["status_line"], original_parsed["ui"]["status_line"],
            "{case}: preview leaves non-command statusline untouched"
        );
        assert_eq!(
            preview_parsed["mcp_servers"]["rimz"]["command"].as_str(),
            Some("rimz"),
            "{case}: preview adds [mcp_servers.rimz]"
        );
        assert!(
            !preview.files.iter().any(|f| f.path == home.state),
            "{case}"
        );
        assert_eq!(
            GrokManagedIntegration.managed_artifacts_present(&env),
            leftover_marker,
            "{case}: managed_artifacts_present before install"
        );
        assert_eq!(
            GrokManagedIntegration.outdated_files(&env, Default::default()),
            if leftover_marker {
                vec![home.config.clone()]
            } else {
                Vec::new()
            },
            "{case}: missing [mcp_servers.rimz] is outdated only when a RimZ artifact is present"
        );

        GrokManagedIntegration
            .install(&env, Default::default())
            .unwrap();
        let installed_text = std::fs::read_to_string(&home.config).unwrap();
        assert!(
            installed_text.starts_with(original),
            "{case}: non-command statusline stays intact before appended [mcp_servers.rimz]:\n{installed_text}"
        );
        assert!(!home.state.exists(), "{case}: no record written");
        assert!(GrokManagedIntegration.installed(&env), "{case}");
        assert!(
            GrokManagedIntegration
                .outdated_files(&env, Default::default())
                .is_empty(),
            "{case}"
        );
        assert_eq!(
            GrokManagedIntegration.wrapped_status_line_command(&env),
            None,
            "{case}"
        );

        GrokManagedIntegration.uninstall(&env).unwrap();
        assert_eq!(
            std::fs::read_to_string(&home.config).unwrap(),
            expected_after_uninstall,
            "{case}: uninstall result on non-command statusline"
        );
        assert!(
            !GrokManagedIntegration.managed_artifacts_present(&env),
            "{case}: no managed artifact after uninstall"
        );
    }

    // With a displaced-command record present, switching to `builtin` while
    // leaving RimZ's `command` key intact keeps the record across a reinstall
    // so uninstall still restores the recorded command without changing `type`,
    // comments, or other keys.
    let home = GrokHome::new_named();
    let env = home.env();
    std::fs::write(
        &home.config,
        "[ui.status_line]\ntype = \"command\"\ncommand = \"user-bar\"\n",
    )
    .unwrap();
    GrokManagedIntegration
        .install(&env, Default::default())
        .unwrap();
    assert!(home.state.is_file());

    let switched = concat!(
        "# User switched to built-in\n",
        "[ui.status_line]\n",
        "type = \"builtin\"\n",
        "command = \"rimz statusline feed --source grok\" # kept inline\n",
        "items = [\"cwd\", \"model\"]\n",
        "\n",
        "[mcp_servers.rimz]\n",
        "command = \"rimz\"\n",
        "args = [\"mcp\", \"serve\", \"--launch-env\", \"--parent-env\"]\n",
        "env = { RIMZ_MCP_SERVE = \"${RIMZ_MCP_SERVE:-}\", RIMZ_MCP_CWD = \"${RIMZ_MCP_CWD:-}\" }\n",
    );
    std::fs::write(&home.config, switched).unwrap();
    assert!(GrokManagedIntegration.installed(&env));
    assert!(GrokManagedIntegration.managed_artifacts_present(&env));
    assert!(
        GrokManagedIntegration
            .outdated_files(&env, Default::default())
            .is_empty()
    );
    let preview = GrokManagedIntegration
        .preview(&env, Default::default())
        .unwrap();
    assert_eq!(preview.status_line_change, None);
    assert!(
        !preview.files.iter().any(|f| f.path == home.state),
        "reinstall preview keeps displaced record while leftover RimZ command remains"
    );

    let report = GrokManagedIntegration
        .install(&env, Default::default())
        .unwrap();
    assert!(
        !report.files.iter().any(|f| f.path == home.state),
        "reinstall leaves displaced record untouched"
    );
    assert!(
        home.state.is_file(),
        "reinstall keeps displaced record while leftover RimZ command remains"
    );
    assert_eq!(
        std::fs::read_to_string(&home.config).unwrap(),
        switched,
        "reinstall leaves builtin config.toml untouched"
    );

    GrokManagedIntegration.uninstall(&env).unwrap();
    assert!(!home.state.exists());
    assert!(!GrokManagedIntegration.managed_artifacts_present(&env));
    assert_eq!(
        std::fs::read_to_string(&home.config).unwrap(),
        concat!(
            "# User switched to built-in\n",
            "[ui.status_line]\n",
            "type = \"builtin\"\n",
            "command = \"user-bar\" # kept inline\n",
            "items = [\"cwd\", \"model\"]\n",
        ),
        "uninstall restores recorded command while preserving type, comments, and keys"
    );
}

#[test]
fn malformed_config_and_failed_record_write_leave_all_three_files_untouched() {
    for (case, bad_toml, expect_parse_err) in [
        (
            "invalid_toml",
            "[ui.status_line\ntype = \"command\"\n",
            true,
        ),
        ("ui_is_string", "ui = \"compact\"\n", false),
        ("ui_is_array", "ui = [1, 2]\n", false),
        (
            "status_line_is_string",
            "[ui]\nstatus_line = \"disabled\"\n",
            false,
        ),
        ("status_line_is_int", "ui.status_line = 42\n", false),
        (
            "status_line_type_is_int",
            "[ui.status_line]\ntype = 123\n",
            false,
        ),
    ] {
        let home = GrokHome::new_named();
        std::fs::write(&home.config, bad_toml).unwrap();
        let before = home.snapshot();
        let env = home.env();

        let err = GrokManagedIntegration
            .install(&env, Default::default())
            .unwrap_err();
        if expect_parse_err {
            assert!(
                matches!(&err, AgentErr::InstallParse { agent: "grok", path, .. } if path == &home.config),
                "{case}: expected InstallParse naming config.toml, got {err:?}"
            );
        } else {
            assert!(
                matches!(&err, AgentErr::Install { agent: "grok", reason } if reason.contains(&home.config.display().to_string())),
                "{case}: expected Install naming config.toml, got {err:?}"
            );
        }
        assert_eq!(
            home.snapshot(),
            before,
            "{case}: failed install must not write hooks, config, or record"
        );
        assert!(
            GrokManagedIntegration
                .preview(&env, Default::default())
                .is_err(),
            "{case}: preview also refuses"
        );
        assert!(!GrokManagedIntegration.installed(&env), "{case}");
        assert!(
            GrokManagedIntegration
                .outdated_files(&env, Default::default())
                .is_empty(),
            "{case}"
        );
    }

    // A directory at the record path forces EISDIR (works even under root in CI)
    // and leaves both `hooks/rimz.json` and `config.toml` untouched.
    let home = GrokHome::new_named();
    let user_config = "[ui.status_line]\ntype = \"command\"\ncommand = \"my-line\"\n";
    std::fs::write(&home.config, user_config).unwrap();
    std::fs::create_dir_all(&home.state).unwrap();
    let env = home.env();
    GrokManagedIntegration
        .install(&env, Default::default())
        .unwrap_err();
    assert!(!home.hooks.exists(), "hooks/rimz.json must not be written");
    assert_eq!(
        std::fs::read_to_string(&home.config).unwrap(),
        user_config,
        "config.toml must not be modified"
    );
}

#[test]
fn installed_managed_artifacts_and_outdated_track_both_artifacts() {
    let home = GrokHome::new_named();
    let env = home.env();

    assert!(!GrokManagedIntegration.installed(&env));
    assert!(!GrokManagedIntegration.managed_artifacts_present(&env));

    // Only hooks installed (no config.toml): not installed, managed artifact present,
    // and missing `[mcp_servers.rimz]` flags config.toml as outdated.
    MANAGED_SOURCE.install(&env).unwrap();
    assert!(!GrokManagedIntegration.installed(&env));
    assert!(GrokManagedIntegration.managed_artifacts_present(&env));
    assert_eq!(
        GrokManagedIntegration.outdated_files(&env, Default::default()),
        vec![home.config.clone()]
    );

    // Strip hooks and put only an owned statusline in config.toml: still artifact present.
    MANAGED_SOURCE.uninstall(&env).unwrap();
    std::fs::write(
        &home.config,
        format!("[ui.status_line]\ntype = \"command\"\ncommand = \"RIMZ_AGENT_PID=$PPID exec {RIMZ_STATUS_LINE_MARKER}\"\n"),
    )
    .unwrap();
    assert!(!GrokManagedIntegration.installed(&env));
    assert!(GrokManagedIntegration.managed_artifacts_present(&env));
    assert_eq!(
        GrokManagedIntegration.outdated_files(&env, Default::default()),
        vec![home.config.clone()],
        "owned statusline with drifted command is outdated"
    );

    // Full install updates both; outdated clears.
    GrokManagedIntegration
        .install(&env, Default::default())
        .unwrap();
    assert!(GrokManagedIntegration.installed(&env));
    assert!(
        GrokManagedIntegration
            .outdated_files(&env, Default::default())
            .is_empty()
    );

    // Owned statusline with extra unretained key or wrong type is outdated.
    std::fs::write(
        &home.config,
        format!("[ui.status_line]\ntype = \"command\"\ncommand = \"{STATUS_LINE_COMMAND}\"\nextra = true\n"),
    )
    .unwrap();
    assert_eq!(
        GrokManagedIntegration.outdated_files(&env, Default::default()),
        vec![home.config.clone()]
    );

    std::fs::write(
        &home.config,
        format!("[ui.status_line]\ntype = \"disabled\"\ncommand = \"{STATUS_LINE_COMMAND}\"\n"),
    )
    .unwrap();
    assert!(!GrokManagedIntegration.installed(&env));
    assert!(GrokManagedIntegration.managed_artifacts_present(&env));
    assert_eq!(
        GrokManagedIntegration.outdated_files(&env, Default::default()),
        vec![home.config.clone()]
    );
}

#[test]
fn a_statusline_the_user_replaced_is_left_by_uninstall_and_wrapped_by_install() {
    let home = GrokHome::new_named();
    let env = home.env();
    GrokManagedIntegration
        .install(&env, Default::default())
        .unwrap();

    let replaced = "[ui.status_line]\ntype = \"command\"\ncommand = \"user-statusline\"\n";
    std::fs::write(&home.config, replaced).unwrap();
    assert!(!GrokManagedIntegration.installed(&env));
    assert_eq!(
        GrokManagedIntegration.outdated_files(&env, Default::default()),
        vec![home.config.clone()],
        "hooks remain installed while [mcp_servers.rimz] was removed from config.toml"
    );

    GrokManagedIntegration.uninstall(&env).unwrap();
    assert_eq!(std::fs::read_to_string(&home.config).unwrap(), replaced);

    let preview = GrokManagedIntegration
        .preview(&env, Default::default())
        .unwrap();
    assert_eq!(
        preview.status_line_change,
        Some(StatusLineChange::Wrapping {
            original: "user-statusline".to_owned()
        })
    );

    GrokManagedIntegration
        .install(&env, Default::default())
        .unwrap();
    assert_eq!(
        GrokManagedIntegration
            .wrapped_status_line_command(&env)
            .as_deref(),
        Some("user-statusline")
    );

    GrokManagedIntegration.uninstall(&env).unwrap();
    assert_eq!(std::fs::read_to_string(&home.config).unwrap(), replaced);
}

#[test]
fn reinstall_after_the_statusline_table_is_deleted_drops_the_stale_record() {
    let home = GrokHome::new_named();
    let env = home.env();
    std::fs::write(
        &home.config,
        "[ui.status_line]\ntype = \"command\"\ncommand = \"user-statusline\"\n",
    )
    .unwrap();
    GrokManagedIntegration
        .install(&env, Default::default())
        .unwrap();
    assert!(home.state.is_file());

    // User removes `[ui.status_line]` manually.
    std::fs::write(&home.config, "model = \"grok-4.7\"\n").unwrap();
    let preview = GrokManagedIntegration
        .preview(&env, Default::default())
        .unwrap();
    let record = preview
        .files
        .iter()
        .find(|file| file.path == home.state)
        .expect("stale record removal must be previewed");
    assert!(record.existed && record.candidate.is_empty());

    let report = GrokManagedIntegration
        .install(&env, Default::default())
        .unwrap();
    assert!(!home.state.exists(), "stale record removed");
    assert!(
        report
            .files
            .iter()
            .any(|file| file.path == home.state && file.existed),
        "install report lists removed record"
    );
    assert_eq!(
        GrokManagedIntegration.wrapped_status_line_command(&env),
        None
    );

    GrokManagedIntegration.uninstall(&env).unwrap();
    assert_eq!(
        std::fs::read_to_string(&home.config).unwrap(),
        "model = \"grok-4.7\"\n"
    );

    // Switching from a wrapped command to `builtin` also drops the stale record on reinstall.
    std::fs::write(
        &home.config,
        "[ui.status_line]\ntype = \"command\"\ncommand = \"user-statusline\"\n",
    )
    .unwrap();
    GrokManagedIntegration
        .install(&env, Default::default())
        .unwrap();
    assert!(home.state.is_file());
    let builtin = "[ui.status_line]\ntype = \"builtin\"\n";
    std::fs::write(&home.config, builtin).unwrap();
    let preview = GrokManagedIntegration
        .preview(&env, Default::default())
        .unwrap();
    assert_eq!(preview.status_line_change, None);
    assert!(
        preview
            .files
            .iter()
            .any(|file| file.path == home.state && file.existed && file.candidate.is_empty()),
        "switching to builtin previews stale record removal"
    );
    GrokManagedIntegration
        .install(&env, Default::default())
        .unwrap();
    assert!(!home.state.exists(), "stale record removed under builtin");
    let after_builtin_install = std::fs::read_to_string(&home.config).unwrap();
    assert!(
        after_builtin_install.starts_with(builtin),
        "builtin statusline stays intact while [mcp_servers.rimz] is installed:\n{after_builtin_install}"
    );
    GrokManagedIntegration.uninstall(&env).unwrap();
    assert_eq!(std::fs::read_to_string(&home.config).unwrap(), builtin);
}

#[test]
fn wrapped_status_line_command_rejects_recursive_marker_and_corrupt_record() {
    let home = GrokHome::new_named();
    let env = home.env();

    std::fs::write(
        &home.state,
        "[ui.status_line]\ntype = \"command\"\ncommand = \"my-good-line --json\"\n",
    )
    .unwrap();
    assert_eq!(
        GrokManagedIntegration
            .wrapped_status_line_command(&env)
            .as_deref(),
        Some("my-good-line --json")
    );

    std::fs::write(
        &home.state,
        format!(
            "[ui.status_line]\ntype = \"command\"\ncommand = \"exec {RIMZ_STATUS_LINE_MARKER}\"\n"
        ),
    )
    .unwrap();
    assert_eq!(
        GrokManagedIntegration.wrapped_status_line_command(&env),
        None
    );

    std::fs::write(&home.state, "not valid toml = [").unwrap();
    assert_eq!(
        GrokManagedIntegration.wrapped_status_line_command(&env),
        None
    );

    std::fs::write(
        &home.state,
        "[ui.status_line]\ntype = \"command\"\ncommand = \"ok\"\n[other]\nx = 1\n",
    )
    .unwrap();
    assert_eq!(
        GrokManagedIntegration.wrapped_status_line_command(&env),
        None
    );
}

#[cfg(unix)]
#[test]
fn symlinked_config_into_default_home_shares_rimz_home_record_and_preserves_link() {
    use std::os::unix::fs::symlink;

    let dir = tempfile::tempdir().unwrap();
    let home = dir.path().join("home");
    let default_grok = home.join(".grok");
    let named_grok = dir.path().join("accounts/work");
    let bin_dir = dir.path().join("bin");
    for path in [&default_grok, &named_grok, &bin_dir] {
        std::fs::create_dir_all(path).unwrap();
    }
    let default_config = default_grok.join("config.toml");
    let original = "[ui.status_line]\ntype = \"command\"\ncommand = \"shared-line\"\npadding = 1\n";
    std::fs::write(&default_config, original).unwrap();
    let linked_config = named_grok.join("config.toml");
    symlink(&default_config, &linked_config).unwrap();

    let default_env = BTreeMap::from([
        ("HOME".to_owned(), home.to_string_lossy().into_owned()),
        ("PATH".to_owned(), bin_dir.to_string_lossy().into_owned()),
    ]);
    let named_env = BTreeMap::from([
        ("HOME".to_owned(), home.to_string_lossy().into_owned()),
        (
            "GROK_HOME".to_owned(),
            named_grok.to_string_lossy().into_owned(),
        ),
        ("PATH".to_owned(), bin_dir.to_string_lossy().into_owned()),
    ]);
    let shared_record = crate::disk::paths::rimz_home().join("grok-statusline.toml");
    let _ = std::fs::remove_file(&shared_record);

    GrokManagedIntegration
        .install(&named_env, Default::default())
        .unwrap();
    assert!(
        std::fs::symlink_metadata(&linked_config)
            .unwrap()
            .is_symlink(),
        "provider_file must preserve shared config.toml symlink"
    );
    assert!(
        shared_record.is_file(),
        "symlinked config into HOME/.grok writes record to rimz_home()/grok-statusline.toml"
    );
    assert!(
        !named_grok.join("rimz-statusline.toml").exists(),
        "no divergent per-account record beside the symlink"
    );
    assert_eq!(
        GrokManagedIntegration
            .wrapped_status_line_command(&named_env)
            .as_deref(),
        Some("shared-line")
    );
    assert_eq!(
        GrokManagedIntegration
            .wrapped_status_line_command(&default_env)
            .as_deref(),
        Some("shared-line")
    );

    GrokManagedIntegration.uninstall(&named_env).unwrap();
    assert!(!shared_record.exists());
    assert_eq!(std::fs::read_to_string(&default_config).unwrap(), original);
    assert!(
        std::fs::symlink_metadata(&linked_config)
            .unwrap()
            .is_symlink()
    );
}

#[cfg(unix)]
#[test]
fn blockers_stop_install_preview_and_outdated_while_uninstall_still_strips() {
    use std::os::unix::fs::PermissionsExt;

    // Install cleanly first (with a user command wrapped).
    let home = GrokHome::new_named();
    let original = "[ui.status_line]\ntype = \"command\"\ncommand = \"my-bar\"\n";
    std::fs::write(&home.config, original).unwrap();
    let env = home.env();
    GrokManagedIntegration
        .install(&env, Default::default())
        .unwrap();

    // Introduce owned drift so outdated_files would normally fire.
    std::fs::write(
        &home.config,
        format!(
            "[ui.status_line]\ntype = \"command\"\ncommand = \"old {RIMZ_STATUS_LINE_MARKER}\"\n"
        ),
    )
    .unwrap();
    assert_eq!(
        GrokManagedIntegration.outdated_files(&env, Default::default()),
        vec![home.config.clone()]
    );

    // Case 1: 2.0.0 CLI version floor blocks install, preview, outdated; uninstall still strips.
    let shim = home.bin_dir.join("grok");
    std::fs::write(&shim, "#!/bin/sh\necho 'grok 1.0.52'\n").unwrap();
    std::fs::set_permissions(&shim, std::fs::Permissions::from_mode(0o755)).unwrap();
    assert!(
        GrokManagedIntegration
            .install(&env, Default::default())
            .is_err()
    );
    assert!(
        GrokManagedIntegration
            .preview(&env, Default::default())
            .is_err()
    );
    assert!(
        GrokManagedIntegration
            .outdated_files(&env, Default::default())
            .is_empty()
    );
    GrokManagedIntegration.uninstall(&env).unwrap();
    assert_eq!(std::fs::read_to_string(&home.config).unwrap(), original);
    assert!(!home.state.exists());
    assert!(!GrokManagedIntegration.managed_artifacts_present(&env));
    std::fs::remove_file(&shim).unwrap();

    // Case 2: managed policy blocks install, preview, outdated; uninstall still strips.
    GrokManagedIntegration
        .install(&env, Default::default())
        .unwrap();
    std::fs::write(
        &home.config,
        format!(
            "[ui.status_line]\ntype = \"command\"\ncommand = \"old {RIMZ_STATUS_LINE_MARKER}\"\n"
        ),
    )
    .unwrap();
    std::fs::write(
        home.grok_home.join("managed_config.toml"),
        "allow_managed_hooks_only = true\n",
    )
    .unwrap();
    assert!(
        GrokManagedIntegration
            .install(&env, Default::default())
            .is_err()
    );
    assert!(
        GrokManagedIntegration
            .preview(&env, Default::default())
            .is_err()
    );
    assert!(
        GrokManagedIntegration
            .outdated_files(&env, Default::default())
            .is_empty()
    );
    GrokManagedIntegration.uninstall(&env).unwrap();
    assert_eq!(std::fs::read_to_string(&home.config).unwrap(), original);
    assert!(!home.state.exists());
    assert!(!GrokManagedIntegration.managed_artifacts_present(&env));
}

#[test]
fn marker_command_under_disabled_or_missing_type_stays_owned_repairs_without_record_and_strips() {
    for (case, config) in [
        (
            "disabled_type_with_marker",
            format!("[ui.status_line]\ntype = \"disabled\"\ncommand = \"{STATUS_LINE_COMMAND}\"\n"),
        ),
        (
            "missing_type_with_marker",
            format!("[ui.status_line]\ncommand = \"{STATUS_LINE_COMMAND}\"\n"),
        ),
    ] {
        let home = GrokHome::new_named();
        std::fs::write(&home.config, &config).unwrap();
        let env = home.env();

        assert!(!GrokManagedIntegration.installed(&env), "{case}");
        assert!(
            GrokManagedIntegration.managed_artifacts_present(&env),
            "{case}"
        );
        assert_eq!(
            GrokManagedIntegration.outdated_files(&env, Default::default()),
            vec![home.config.clone()],
            "{case}"
        );

        let preview = GrokManagedIntegration
            .preview(&env, Default::default())
            .unwrap();
        assert_eq!(
            preview.status_line_change,
            Some(StatusLineChange::Unchanged),
            "{case}"
        );
        assert!(
            !preview.files.iter().any(|f| f.path == home.state),
            "{case}: repairing owned table must not create a record"
        );

        GrokManagedIntegration
            .install(&env, Default::default())
            .unwrap();
        assert!(!home.state.exists(), "{case}: no record written on repair");
        assert!(GrokManagedIntegration.installed(&env), "{case}");
        assert!(
            GrokManagedIntegration
                .outdated_files(&env, Default::default())
                .is_empty(),
            "{case}"
        );

        // Reset to the disabled/missing-type owned table and verify uninstall strips it.
        std::fs::write(&home.config, &config).unwrap();
        GrokManagedIntegration.uninstall(&env).unwrap();
        assert_eq!(
            std::fs::read_to_string(&home.config).unwrap(),
            "",
            "{case}: uninstall strips owned table and empty implicit [ui]"
        );
        assert!(
            !GrokManagedIntegration.managed_artifacts_present(&env),
            "{case}"
        );
    }
}

#[test]
fn uninstall_restores_record_into_hand_reshaped_table_without_leaving_rimz_command() {
    for (case, initial, reshaped) in [
        (
            "standard_saved_into_inline_under_ui",
            "[ui.status_line]\ntype = \"command\"\ncommand = \"my-line\"\npadding = 2\n",
            format!(
                "[ui]\nstatus_line = {{ type = \"command\", command = \"{STATUS_LINE_COMMAND}\" }}\n"
            ),
        ),
        (
            "standard_saved_into_inline_ui",
            "[ui.status_line]\ntype = \"command\"\ncommand = \"my-line\"\n",
            format!(
                "ui = {{ status_line = {{ type = \"command\", command = \"{STATUS_LINE_COMMAND}\" }}, theme = \"dark\" }}\n"
            ),
        ),
        (
            "inline_saved_into_standard_table",
            "[ui]\nstatus_line = { type = \"command\", command = \"my-inline\", padding = 1 }\n",
            format!("[ui.status_line]\ntype = \"command\"\ncommand = \"{STATUS_LINE_COMMAND}\"\n"),
        ),
    ] {
        let home = GrokHome::new_named();
        std::fs::write(&home.config, initial).unwrap();
        let env = home.env();
        GrokManagedIntegration
            .install(&env, Default::default())
            .unwrap();
        assert!(home.state.is_file(), "{case}");

        std::fs::write(&home.config, &reshaped).unwrap();
        GrokManagedIntegration.uninstall(&env).unwrap();
        assert!(!home.state.exists(), "{case}");
        let restored = std::fs::read_to_string(&home.config).unwrap();
        assert!(
            !restored.contains(RIMZ_STATUS_LINE_MARKER),
            "{case}: uninstall must never leave RimZ's command behind:\n{restored}"
        );
        let parsed: toml::Value = toml::from_str(&restored)
            .unwrap_or_else(|err| panic!("{case}: restored TOML invalid: {err}\n{restored}"));
        assert_eq!(
            parsed["ui"]["status_line"]["type"].as_str(),
            Some("command"),
            "{case}"
        );
        assert!(
            parsed["ui"]["status_line"]["command"]
                .as_str()
                .is_some_and(|cmd| cmd.starts_with("my-")),
            "{case}: restored user command missing:\n{restored}"
        );
    }
}

#[cfg(unix)]
#[test]
fn install_and_uninstall_preserve_0600_config_and_create_0600_record() {
    use std::os::unix::fs::PermissionsExt;

    let home = GrokHome::new_named();
    let original = "[ui.status_line]\ntype = \"command\"\ncommand = \"secret-bar --token xyz\"\n";
    std::fs::write(&home.config, original).unwrap();
    std::fs::set_permissions(&home.config, std::fs::Permissions::from_mode(0o600)).unwrap();
    let env = home.env();

    GrokManagedIntegration
        .install(&env, Default::default())
        .unwrap();
    assert_eq!(
        std::fs::metadata(&home.config)
            .unwrap()
            .permissions()
            .mode()
            & 0o777,
        0o600,
        "config.toml must stay 0600 after install"
    );
    assert_eq!(
        std::fs::metadata(&home.state).unwrap().permissions().mode() & 0o777,
        0o600,
        "displaced statusline record must be created at 0600"
    );

    GrokManagedIntegration.uninstall(&env).unwrap();
    assert_eq!(
        std::fs::metadata(&home.config)
            .unwrap()
            .permissions()
            .mode()
            & 0o777,
        0o600,
        "config.toml must stay 0600 after uninstall"
    );
    assert!(!home.state.exists());
    assert_eq!(std::fs::read_to_string(&home.config).unwrap(), original);
}

#[test]
fn uninstall_validates_config_and_record_before_touching_hooks_and_cycle_keeps_hooks_visible() {
    // Malformed config.toml fails uninstall before mutating hooks/rimz.json.
    let home = GrokHome::new_named();
    let env = home.env();
    GrokManagedIntegration
        .install(&env, Default::default())
        .unwrap();
    let hooks_before = std::fs::read(&home.hooks).unwrap();
    let bad_config = "[ui.status_line\ntype = \"command\"\n";
    std::fs::write(&home.config, bad_config).unwrap();
    let err = GrokManagedIntegration.uninstall(&env).unwrap_err();
    assert!(
        matches!(&err, AgentErr::InstallParse { agent: "grok", path, .. } if path == &home.config),
        "expected InstallParse naming config.toml, got {err:?}"
    );
    assert_eq!(
        std::fs::read(&home.hooks).unwrap(),
        hooks_before,
        "malformed config.toml must leave hooks/rimz.json untouched on uninstall"
    );

    // Malformed displaced-table record fails uninstall before mutating hooks/rimz.json or
    // config.toml.
    let home = GrokHome::new_named();
    let env = home.env();
    std::fs::write(
        &home.config,
        "[ui.status_line]\ntype = \"command\"\ncommand = \"my-line\"\n",
    )
    .unwrap();
    GrokManagedIntegration
        .install(&env, Default::default())
        .unwrap();
    let hooks_before = std::fs::read(&home.hooks).unwrap();
    let config_before = std::fs::read(&home.config).unwrap();
    std::fs::write(&home.state, "not = [valid toml").unwrap();
    let err = GrokManagedIntegration.uninstall(&env).unwrap_err();
    assert!(
        matches!(&err, AgentErr::InstallParse { agent: "grok", path, .. } if path == &home.state),
        "expected InstallParse naming record, got {err:?}"
    );
    assert_eq!(
        std::fs::read(&home.hooks).unwrap(),
        hooks_before,
        "malformed record must leave hooks/rimz.json untouched on uninstall"
    );
    assert_eq!(
        std::fs::read(&home.config).unwrap(),
        config_before,
        "malformed record must leave config.toml untouched on uninstall"
    );

    // A config.toml symlink cycle must not hide live hooks from predicates.
    #[cfg(unix)]
    {
        use std::os::unix::fs::symlink;

        let home = GrokHome::new_named();
        let env = home.env();
        MANAGED_SOURCE.install(&env).unwrap();
        let cycle_other = home.grok_home.join("cycle-other.toml");
        symlink(&cycle_other, &home.config).unwrap();
        symlink(&home.config, &cycle_other).unwrap();
        assert!(
            GrokManagedIntegration.managed_artifacts_present(&env),
            "config.toml symlink cycle must not hide live hooks from managed_artifacts_present"
        );
        assert!(!GrokManagedIntegration.installed(&env));
    }
}

#[cfg(unix)]
#[test]
fn uninstall_removes_symlinked_record_target_and_preserves_link() {
    use std::os::unix::fs::symlink;

    let home = GrokHome::new_named();
    let env = home.env();
    let target = home._dir.path().join("record-target.toml");
    symlink(&target, &home.state).unwrap();
    std::fs::write(
        &home.config,
        "[ui.status_line]\ntype = \"command\"\ncommand = \"my-line\"\n",
    )
    .unwrap();
    GrokManagedIntegration
        .install(&env, Default::default())
        .unwrap();
    assert!(target.is_file());
    assert!(std::fs::symlink_metadata(&home.state).unwrap().is_symlink());

    GrokManagedIntegration.uninstall(&env).unwrap();
    assert!(
        !target.exists(),
        "uninstall must remove the symlinked record's target file"
    );
    assert!(
        std::fs::symlink_metadata(&home.state).unwrap().is_symlink(),
        "uninstall must preserve the record symlink"
    );
}

#[test]
fn mcp_server_table_installs_restores_displaced_user_table_and_tracks_shipped_state() {
    use crate::agents::ShippedMcpState;

    // 1. Existing sibling `[mcp_servers.other]` and comments survive byte-for-byte.
    let home = GrokHome::new_named();
    let original = concat!(
        "# Existing servers\n",
        "[mcp_servers.other]\n",
        "command = \"other-mcp\"\n",
        "args = [\"--stdio\"]\n",
    );
    std::fs::write(&home.config, original).unwrap();
    let env = home.env();
    let shipped = GrokManagedIntegration.shipped_mcp_server(&env).unwrap();
    assert_eq!(
        (shipped.name, shipped.config, shipped.state),
        ("rimz", home.config.clone(), ShippedMcpState::Missing)
    );

    GrokManagedIntegration
        .install(&env, Default::default())
        .unwrap();
    assert!(GrokManagedIntegration.installed(&env));
    assert_eq!(
        GrokManagedIntegration
            .shipped_mcp_server(&env)
            .unwrap()
            .state,
        ShippedMcpState::Current
    );
    assert!(!home.mcp_state.exists());

    // Drifted owned `[mcp_servers.rimz]` (RimZ's `--launch-env` entry without its env table) is
    // flagged as Drifted and outdated, and repaired without creating a displaced-user record.
    let drifted = format!(
        "{original}\n[ui.status_line]\ntype = \"command\"\ncommand = \"{STATUS_LINE_COMMAND}\"\n\
         \n[mcp_servers.rimz]\ncommand = \"rimz\"\nargs = [\"mcp\", \"serve\", \"--launch-env\"]\n"
    );
    std::fs::write(&home.config, &drifted).unwrap();
    assert!(!GrokManagedIntegration.installed(&env));
    assert!(GrokManagedIntegration.managed_artifacts_present(&env));
    assert_eq!(
        GrokManagedIntegration.outdated_files(&env, Default::default()),
        vec![home.config.clone()]
    );
    assert_eq!(
        GrokManagedIntegration
            .shipped_mcp_server(&env)
            .unwrap()
            .state,
        crate::agents::ShippedMcpState::Drifted
    );
    GrokManagedIntegration
        .install(&env, Default::default())
        .unwrap();
    assert!(!home.mcp_state.exists());
    assert!(GrokManagedIntegration.installed(&env));
    assert_eq!(
        GrokManagedIntegration
            .shipped_mcp_server(&env)
            .unwrap()
            .state,
        ShippedMcpState::Current
    );

    GrokManagedIntegration.uninstall(&env).unwrap();
    assert_eq!(std::fs::read_to_string(&home.config).unwrap(), original);
    assert_eq!(
        GrokManagedIntegration
            .shipped_mcp_server(&env)
            .unwrap()
            .state,
        ShippedMcpState::Missing
    );

    // 2. Displaced user `[mcp_servers.rimz]` (including nested subtable and comments) is saved to
    //    mode-0600 `rimz-mcp-server.toml`, kept across reinstall, and restored byte-for-byte.
    let home = GrokHome::new_named();
    let user_mcp = concat!(
        "# User config\n",
        "model = \"grok-4.7\"\n",
        "\n",
        "# My own rimz MCP server\n",
        "[mcp_servers.rimz]\n",
        "command = \"/opt/custom-rimz-mcp\"\n",
        "args = [\"--port\", \"9000\"]\n",
        "\n",
        "[mcp_servers.rimz.env]\n",
        "API_TOKEN = \"secret\"\n",
        "\n",
        "[sandbox]\n",
        "profile = \"off\"\n",
    );
    std::fs::write(&home.config, user_mcp).unwrap();
    let env = home.env();
    assert_eq!(
        GrokManagedIntegration
            .shipped_mcp_server(&env)
            .unwrap()
            .state,
        crate::agents::ShippedMcpState::Drifted
    );
    let preview = GrokManagedIntegration
        .preview(&env, Default::default())
        .unwrap();
    assert!(
        preview
            .files
            .iter()
            .any(|file| file.path == home.mcp_state && !file.existed && !file.candidate.is_empty()),
        "preview must record displaced user [mcp_servers.rimz]"
    );
    GrokManagedIntegration
        .install(&env, Default::default())
        .unwrap();
    assert!(home.mcp_state.is_file());
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        assert_eq!(
            std::fs::metadata(&home.mcp_state)
                .unwrap()
                .permissions()
                .mode()
                & 0o777,
            0o600
        );
    }
    let saved_record = std::fs::read_to_string(&home.mcp_state).unwrap();
    let installed_config = std::fs::read_to_string(&home.config).unwrap();
    let parsed: toml::Value = toml::from_str(&installed_config).unwrap();
    assert_eq!(
        parsed["mcp_servers"]["rimz"]["command"].as_str(),
        Some("rimz")
    );
    assert!(
        parsed["mcp_servers"]["rimz"]["env"]
            .get("API_TOKEN")
            .is_none()
    );

    // Reinstall is idempotent and preserves the displaced user record.
    GrokManagedIntegration
        .install(&env, Default::default())
        .unwrap();
    assert_eq!(
        std::fs::read_to_string(&home.mcp_state).unwrap(),
        saved_record
    );
    assert_eq!(
        std::fs::read_to_string(&home.config).unwrap(),
        installed_config
    );

    // Uninstall restores the user's original `[mcp_servers.rimz]` byte-for-byte.
    GrokManagedIntegration.uninstall(&env).unwrap();
    assert!(!home.mcp_state.exists());
    assert_eq!(std::fs::read_to_string(&home.config).unwrap(), user_mcp);

    // 3. A hand-written `rimz mcp serve` entry without `--launch-env` is the user's too: it is
    //    recorded on install and restored byte-for-byte, never repaired in place or deleted.
    let home = GrokHome::new_named();
    let plain_serve = concat!(
        "[mcp_servers.rimz]\n",
        "command = \"rimz\"\n",
        "args = [\"mcp\", \"serve\", \"--only\", \"rimz-lsp\"]\n",
    );
    std::fs::write(&home.config, plain_serve).unwrap();
    let env = home.env();
    assert!(!GrokManagedIntegration.managed_artifacts_present(&env));
    GrokManagedIntegration
        .install(&env, Default::default())
        .unwrap();
    assert!(home.mcp_state.is_file());
    assert!(GrokManagedIntegration.installed(&env));
    GrokManagedIntegration.uninstall(&env).unwrap();
    assert!(!home.mcp_state.exists());
    assert_eq!(std::fs::read_to_string(&home.config).unwrap(), plain_serve);
}

#[test]
fn outdated_files_reports_config_when_mcp_table_is_missing_beside_other_rimz_artifacts() {
    let home = GrokHome::new_named();
    let env = home.env();

    // Fresh home with no RimZ artifacts is not outdated.
    assert!(
        GrokManagedIntegration
            .outdated_files(&env, Default::default())
            .is_empty()
    );

    // Wave-3 install (hooks + current statusline, missing `[mcp_servers.rimz]`) flags config.toml.
    MANAGED_SOURCE.install(&env).unwrap();
    std::fs::write(
        &home.config,
        format!("[ui.status_line]\ntype = \"command\"\ncommand = \"{STATUS_LINE_COMMAND}\"\n"),
    )
    .unwrap();
    assert!(GrokManagedIntegration.managed_artifacts_present(&env));
    assert!(!GrokManagedIntegration.installed(&env));
    assert_eq!(
        GrokManagedIntegration.outdated_files(&env, Default::default()),
        vec![home.config.clone()]
    );
}

#[test]
fn canonical_mcp_table_includes_parent_env_and_repairs_older_launch_env_in_place() {
    let home = GrokHome::new_named();
    let env = home.env();

    GrokManagedIntegration
        .install(&env, Default::default())
        .unwrap();
    let parsed: toml::Value =
        toml::from_str(&std::fs::read_to_string(&home.config).unwrap()).unwrap();
    assert_eq!(
        parsed["mcp_servers"]["rimz"]["args"],
        toml::Value::try_from(["mcp", "serve", "--launch-env", "--parent-env"]).unwrap(),
    );

    // An older RimZ entry with `--launch-env` (and its env table) but without `--parent-env`
    // reads as owned and drifted, and reinstall repairs it in place with no displaced record.
    let older = format!(
        "[ui.status_line]\ntype = \"command\"\ncommand = \"{STATUS_LINE_COMMAND}\"\n\n\
         [mcp_servers.rimz]\ncommand = \"rimz\"\nargs = [\"mcp\", \"serve\", \"--launch-env\"]\n\
         env = {{ RIMZ_MCP_SERVE = \"${{RIMZ_MCP_SERVE:-}}\", RIMZ_MCP_CWD = \"${{RIMZ_MCP_CWD:-}}\" }}\n"
    );
    std::fs::write(&home.config, &older).unwrap();
    assert!(!GrokManagedIntegration.installed(&env));
    assert!(GrokManagedIntegration.managed_artifacts_present(&env));
    assert_eq!(
        GrokManagedIntegration
            .shipped_mcp_server(&env)
            .unwrap()
            .state,
        crate::agents::ShippedMcpState::Drifted
    );
    assert_eq!(
        GrokManagedIntegration.outdated_files(&env, Default::default()),
        vec![home.config.clone()]
    );

    GrokManagedIntegration
        .install(&env, Default::default())
        .unwrap();
    assert!(!home.mcp_state.exists());
    assert!(GrokManagedIntegration.installed(&env));
    let repaired: toml::Value =
        toml::from_str(&std::fs::read_to_string(&home.config).unwrap()).unwrap();
    assert_eq!(
        repaired["mcp_servers"]["rimz"]["args"],
        toml::Value::try_from(["mcp", "serve", "--launch-env", "--parent-env"]).unwrap(),
    );
}

#[test]
fn inline_and_standard_parent_tables_pin_installed_and_restored_bytes() {
    let cases = [
        (
            "inline_mcp_fresh",
            "mcp_servers = { other = { command = \"other-mcp\" } }\n",
        ),
        (
            "inline_mcp_displaced",
            "mcp_servers = { rimz = { command = \"custom-mcp\", args = [\"--port\", \"9000\"] }, other = { command = \"other-mcp\" } }\n",
        ),
        (
            "inline_ui_and_inline_mcp",
            "ui = { follow_up_behavior = \"steer\" }\nmcp_servers = { other = { command = \"other-mcp\" } }\n",
        ),
        (
            "standard_ui_and_mcp",
            "[ui]\nfollow_up_behavior = \"steer\"\n\n[mcp_servers.other]\ncommand = \"other-mcp\"\n",
        ),
    ];

    let mut installed_sections = Vec::new();
    for (case, original) in cases {
        let home = GrokHome::new_named();
        std::fs::write(&home.config, original).unwrap();
        let env = home.env();

        GrokManagedIntegration
            .install(&env, Default::default())
            .unwrap();
        assert!(GrokManagedIntegration.installed(&env), "{case}");
        let installed = std::fs::read_to_string(&home.config).unwrap();
        installed_sections.push(format!("=== {case} ===\n{installed}"));

        GrokManagedIntegration
            .install(&env, Default::default())
            .unwrap();
        assert_eq!(
            std::fs::read_to_string(&home.config).unwrap(),
            installed,
            "{case}: reinstall must stay byte-identical"
        );

        GrokManagedIntegration.uninstall(&env).unwrap();
        assert!(
            !GrokManagedIntegration.managed_artifacts_present(&env),
            "{case}"
        );
        assert_eq!(
            std::fs::read_to_string(&home.config).unwrap(),
            original,
            "{case}: uninstall must restore original bytes"
        );
    }
    insta::assert_snapshot!(installed_sections.join("\n"), @r#"
    === inline_mcp_fresh ===
    mcp_servers = { other = { command = "other-mcp" } , rimz = { command = "rimz", args = ["mcp", "serve", "--launch-env", "--parent-env"], env = { RIMZ_MCP_SERVE = "${RIMZ_MCP_SERVE:-}", RIMZ_MCP_CWD = "${RIMZ_MCP_CWD:-}" } } }

    [ui.status_line]
    type = "command"
    command = "rimz statusline feed --source grok"

    === inline_mcp_displaced ===
    mcp_servers = { rimz = { command = "rimz", args = ["mcp", "serve", "--launch-env", "--parent-env"], env = { RIMZ_MCP_SERVE = "${RIMZ_MCP_SERVE:-}", RIMZ_MCP_CWD = "${RIMZ_MCP_CWD:-}" } }, other = { command = "other-mcp" } }

    [ui.status_line]
    type = "command"
    command = "rimz statusline feed --source grok"

    === inline_ui_and_inline_mcp ===
    ui = { follow_up_behavior = "steer" , status_line = { type = "command", command = "rimz statusline feed --source grok" } }
    mcp_servers = { other = { command = "other-mcp" } , rimz = { command = "rimz", args = ["mcp", "serve", "--launch-env", "--parent-env"], env = { RIMZ_MCP_SERVE = "${RIMZ_MCP_SERVE:-}", RIMZ_MCP_CWD = "${RIMZ_MCP_CWD:-}" } } }

    === standard_ui_and_mcp ===
    [ui]
    follow_up_behavior = "steer"

    [mcp_servers.other]
    command = "other-mcp"

    [ui.status_line]
    type = "command"
    command = "rimz statusline feed --source grok"

    [mcp_servers.rimz]
    command = "rimz"
    args = ["mcp", "serve", "--launch-env", "--parent-env"]
    env = { RIMZ_MCP_SERVE = "${RIMZ_MCP_SERVE:-}", RIMZ_MCP_CWD = "${RIMZ_MCP_CWD:-}" }
    "#);
}
