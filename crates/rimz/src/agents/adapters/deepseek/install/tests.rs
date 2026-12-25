use super::*;
use crate::agents::managed_source::RIMZ_MANAGED_MARKER;
use std::fs;
use std::os::unix::fs::PermissionsExt;

const STOCK_PATCH: &str = concat!(
    "# User patches for profile \"dsh-tui\".\n",
    "# Applied after bundle patches and before $DSH_HOME/cordis.patch.yml.\n",
    "# Syntax: https://github.com/deepseek-ai/dsh (see docs/configuration.md)\n",
    "[]\n",
);

fn env_for(
    home: &Path,
    dsh_home: Option<&Path>,
    bin_dir: Option<&Path>,
) -> BTreeMap<String, String> {
    let mut env = BTreeMap::from([("HOME".to_owned(), home.to_string_lossy().into_owned())]);
    if let Some(dsh_home) = dsh_home {
        env.insert(
            "DSH_HOME".to_owned(),
            dsh_home.to_string_lossy().into_owned(),
        );
    }
    if let Some(bin_dir) = bin_dir {
        env.insert("PATH".to_owned(), bin_dir.to_string_lossy().into_owned());
    } else {
        env.insert("PATH".to_owned(), String::new());
    }
    env
}

fn write_dsh_shim(dir: &Path, version_output: &str) -> PathBuf {
    fs::create_dir_all(dir).unwrap();
    let dsh = dir.join("dsh");
    let script = format!("#!/bin/sh\nprintf '%s\\n' '{version_output}'\n");
    fs::write(&dsh, script).unwrap();
    fs::set_permissions(&dsh, fs::Permissions::from_mode(0o755)).unwrap();
    dsh
}

#[test]
fn stock_patch_install_and_uninstall_round_trips_byte_identical() {
    let temp = tempfile::tempdir().unwrap();
    let dsh_home = temp.path().join("dsh");
    let patch = patch_path(&dsh_home);
    let plugin = plugin_path(&dsh_home);
    fs::create_dir_all(patch.parent().unwrap()).unwrap();
    fs::write(&patch, STOCK_PATCH).unwrap();

    let env = env_for(temp.path(), Some(&dsh_home), None);
    assert!(!DeepSeekAdapter.installed(&env));
    assert!(!DeepSeekAdapter.managed_artifacts_present(&env));

    let preview = DeepSeekAdapter.preview(&env, Default::default()).unwrap();
    assert_eq!(preview.agent, "deepseek");
    assert_eq!(preview.files.len(), 2);
    assert_eq!(preview.files[0].path, plugin);
    assert_eq!(preview.files[1].path, patch);

    let report = DeepSeekAdapter.install(&env, Default::default()).unwrap();
    assert_eq!(report.files.len(), 2);
    assert!(DeepSeekAdapter.installed(&env));
    assert!(DeepSeekAdapter.managed_artifacts_present(&env));
    assert!(
        DeepSeekAdapter
            .outdated_files(&env, Default::default())
            .is_empty()
    );

    let installed_patch = fs::read_to_string(&patch).unwrap();
    let parsed: serde_json::Value = serde_saphyr::from_str(&installed_patch).unwrap();
    assert_eq!(
        parsed,
        serde_json::json!([{
            "insert": [{
                "id": "rimz-deepseek",
                "name": plugin.to_string_lossy(),
            }]
        }])
    );
    assert!(installed_patch.starts_with("# User patches for profile \"dsh-tui\".\n"));

    DeepSeekAdapter.install(&env, Default::default()).unwrap();
    assert_eq!(fs::read_to_string(&patch).unwrap(), installed_patch);

    let uninstall = DeepSeekAdapter.uninstall(&env).unwrap();
    assert!(!uninstall.removed_events.is_empty());
    let uninstalled: Vec<_> = uninstall.files.iter().map(|file| &file.path).collect();
    assert_eq!(
        uninstalled,
        [&plugin, &patch],
        "uninstall reports in install order"
    );
    assert!(!plugin.exists());
    assert!(!DeepSeekAdapter.installed(&env));
    assert!(!DeepSeekAdapter.managed_artifacts_present(&env));
    assert_eq!(
        fs::read_to_string(&patch).unwrap(),
        STOCK_PATCH,
        "install-then-uninstall of stock cordis.patch.yml must be byte-identical"
    );
}

#[test]
fn preserves_user_entries_and_comments_on_install_and_uninstall() {
    let temp = tempfile::tempdir().unwrap();
    let dsh_home = temp.path().join("dsh");
    let patch = patch_path(&dsh_home);
    let plugin = plugin_path(&dsh_home);
    fs::create_dir_all(patch.parent().unwrap()).unwrap();
    let user_yaml = concat!(
        "# top comment\n",
        "- id: some-plugin\n",
        "  # inline entry comment\n",
        "  config:\n",
        "    enabled: true\n",
        "# footer comment\n",
    );
    fs::write(&patch, user_yaml).unwrap();

    let env = env_for(temp.path(), Some(&dsh_home), None);
    DeepSeekAdapter.install(&env, Default::default()).unwrap();
    let installed = fs::read_to_string(&patch).unwrap();
    assert!(installed.contains("# top comment\n"));
    assert!(installed.contains("# inline entry comment\n"));
    assert!(installed.contains("# footer comment\n"));
    let parsed: serde_json::Value = serde_saphyr::from_str(&installed).unwrap();
    assert_eq!(parsed.as_array().unwrap().len(), 2);
    assert_eq!(parsed[0]["id"], "some-plugin");
    assert_eq!(parsed[1]["insert"][0]["id"], "rimz-deepseek");
    assert_eq!(
        parsed[1]["insert"][0]["name"],
        plugin.to_string_lossy().as_ref()
    );

    DeepSeekAdapter.uninstall(&env).unwrap();
    assert_eq!(
        fs::read_to_string(&patch).unwrap(),
        user_yaml,
        "uninstall must leave every byte of user entries and comments untouched"
    );
}

#[test]
fn fresh_dsh_home_installs_without_creating_profile_package_json() {
    let temp = tempfile::tempdir().unwrap();
    let dsh_home = temp.path().join("fresh-dsh");
    let env = env_for(temp.path(), Some(&dsh_home), None);

    DeepSeekAdapter.install(&env, Default::default()).unwrap();
    assert!(plugin_path(&dsh_home).is_file());
    assert!(patch_path(&dsh_home).is_file());
    assert!(
        !dsh_home.join("profiles/dsh-tui/package.json").exists(),
        "must not create package.json so dsh-tui still bootstraps its profile on first run"
    );
    assert!(DeepSeekAdapter.installed(&env));
}

#[test]
fn detects_outdated_plugin_source_and_patch_path() {
    let temp = tempfile::tempdir().unwrap();
    let dsh_home = temp.path().join("dsh");
    let env = env_for(temp.path(), Some(&dsh_home), None);

    DeepSeekAdapter.install(&env, Default::default()).unwrap();
    assert!(
        DeepSeekAdapter
            .outdated_files(&env, Default::default())
            .is_empty()
    );

    fs::write(
        plugin_path(&dsh_home),
        format!("// {RIMZ_MANAGED_MARKER}: old\nexport function apply() {{}}\n"),
    )
    .unwrap();
    assert_eq!(
        DeepSeekAdapter.outdated_files(&env, Default::default()),
        vec![plugin_path(&dsh_home)]
    );

    DeepSeekAdapter.install(&env, Default::default()).unwrap();
    assert!(
        DeepSeekAdapter
            .outdated_files(&env, Default::default())
            .is_empty()
    );

    fs::write(
        patch_path(&dsh_home),
        "- insert:\n    - id: rimz-deepseek\n      name: \"/old/path/rimz.mjs\"\n",
    )
    .unwrap();
    assert!(!DeepSeekAdapter.installed(&env));
    assert!(DeepSeekAdapter.managed_artifacts_present(&env));
    assert_eq!(
        DeepSeekAdapter.outdated_files(&env, Default::default()),
        vec![patch_path(&dsh_home)]
    );

    DeepSeekAdapter.install(&env, Default::default()).unwrap();
    assert!(DeepSeekAdapter.installed(&env));
    assert!(
        DeepSeekAdapter
            .outdated_files(&env, Default::default())
            .is_empty()
    );
}

#[test]
fn refuses_unmanaged_plugin_file_without_overwriting_or_deleting() {
    let temp = tempfile::tempdir().unwrap();
    let dsh_home = temp.path().join("dsh");
    let plugin = plugin_path(&dsh_home);
    fs::create_dir_all(plugin.parent().unwrap()).unwrap();
    let custom = "// user custom plugin\nexport function apply() {}\n";
    fs::write(&plugin, custom).unwrap();

    let env = env_for(temp.path(), Some(&dsh_home), None);
    assert!(DeepSeekAdapter.install_blocker(&env).is_some());
    assert!(DeepSeekAdapter.preview(&env, Default::default()).is_err());
    assert!(DeepSeekAdapter.install(&env, Default::default()).is_err());
    assert_eq!(fs::read_to_string(&plugin).unwrap(), custom);
    assert!(!DeepSeekAdapter.installed(&env));
    assert!(!DeepSeekAdapter.managed_artifacts_present(&env));

    DeepSeekAdapter.uninstall(&env).unwrap();
    assert_eq!(fs::read_to_string(&plugin).unwrap(), custom);
}

#[test]
fn refuses_unsafe_yaml_without_writing() {
    let cases = [
        ("mapping root", "id: foo\n"),
        ("scalar root", "just a string\n"),
        ("multi document", "[]\n---\n[]\n"),
        ("root anchor", "&root\n- id: foo\n"),
        ("root tag", "!!seq\n- id: foo\n"),
        (
            "anchor inside rimz item",
            "- insert:\n    - &rimz\n      id: rimz-deepseek\n      name: \"/tmp/rimz.mjs\"\n",
        ),
        (
            "alias inside rimz item",
            "- &base \"/tmp/rimz.mjs\"\n- insert:\n    - id: rimz-deepseek\n      name: *base\n",
        ),
        (
            "tag inside rimz item",
            "- insert:\n    - id: rimz-deepseek\n      name: !!str \"/tmp/rimz.mjs\"\n",
        ),
        ("non-empty flow sequence", "[{id: foo}]\n"),
        (
            "multiline empty flow with inline comment on open line",
            "[ # inline\n]\n",
        ),
    ];
    for (label, content) in cases {
        let temp = tempfile::tempdir().unwrap();
        let dsh_home = temp.path().join("dsh");
        let patch = patch_path(&dsh_home);
        fs::create_dir_all(patch.parent().unwrap()).unwrap();
        fs::write(&patch, content).unwrap();

        let env = env_for(temp.path(), Some(&dsh_home), None);
        assert!(
            DeepSeekAdapter.install_blocker(&env).is_some(),
            "{label}: install_blocker must report preview refusal"
        );
        let err = DeepSeekAdapter
            .install(&env, Default::default())
            .expect_err(&format!("{label}: install must refuse unsafe YAML"));
        assert!(
            err.to_string().contains("cannot safely edit"),
            "{label}: unexpected refusal: {err}"
        );
        assert_eq!(
            fs::read_to_string(&patch).unwrap(),
            content,
            "{label}: patch file must remain untouched on refusal"
        );
        assert!(
            !plugin_path(&dsh_home).exists(),
            "{label}: plugin file must not be written when patch parse fails"
        );
    }
}

#[test]
fn preserves_sibling_anchors_aliases_and_custom_tags_and_detects_flow_sequences() {
    let temp = tempfile::tempdir().unwrap();
    let dsh_home = temp.path().join("dsh");
    let patch = patch_path(&dsh_home);
    fs::create_dir_all(patch.parent().unwrap()).unwrap();
    let original = concat!(
        "# user anchors and custom tags\n",
        "- &base\n",
        "  id: foo\n",
        "  config: !!js/function 'function() {}'\n",
        "- *base\n",
    );
    fs::write(&patch, original).unwrap();
    let env = env_for(temp.path(), Some(&dsh_home), None);

    assert!(DeepSeekAdapter.install_blocker(&env).is_none());
    DeepSeekAdapter.install(&env, Default::default()).unwrap();
    assert!(DeepSeekAdapter.installed(&env));
    assert!(DeepSeekAdapter.hooks_disabled(&env).is_none());
    let after_install = fs::read_to_string(&patch).unwrap();
    assert!(after_install.starts_with(original), "{after_install}");

    let global_patch = dsh_home.join("cordis.patch.yml");
    fs::write(
        &global_patch,
        "- id: other\n  config: !!js/regexp /abc/\n- id: rimz-deepseek\n  disabled: true\n",
    )
    .unwrap();
    assert!(matches!(
        DeepSeekAdapter.hooks_disabled(&env),
        Some(HookPreflightErr::HooksDisabled { .. })
    ));
    fs::remove_file(&global_patch).unwrap();

    DeepSeekAdapter.uninstall(&env).unwrap();
    assert_eq!(fs::read_to_string(&patch).unwrap(), original);

    fs::write(
        plugin_path(&dsh_home),
        format!("// {RIMZ_MANAGED_MARKER}\nexport function apply() {{}}\n"),
    )
    .unwrap();
    let quoted = serde_json::to_string(&plugin_path(&dsh_home).to_string_lossy()).unwrap();
    fs::write(
        &patch,
        format!("[{{insert: [{{id: rimz-deepseek, name: {quoted}, disabled: true}}]}}]\n"),
    )
    .unwrap();
    assert!(DeepSeekAdapter.installed(&env));
    assert!(matches!(
        DeepSeekAdapter.hooks_disabled(&env),
        Some(HookPreflightErr::HooksDisabled { .. })
    ));
    assert!(DeepSeekAdapter.install_blocker(&env).is_some());
}

#[test]
fn hooks_disabled_follows_apply_patches_order_name_match_and_literal_bools() {
    let temp = tempfile::tempdir().unwrap();
    let dsh_home = temp.path().join("dsh");
    let patch = patch_path(&dsh_home);
    let global_patch = dsh_home.join("cordis.patch.yml");
    let env = env_for(temp.path(), Some(&dsh_home), None);
    let expected = plugin_path(&dsh_home).to_string_lossy().into_owned();
    let quoted = serde_json::to_string(&expected).unwrap();
    fs::create_dir_all(patch.parent().unwrap()).unwrap();
    fs::write(
        plugin_path(&dsh_home),
        format!("// {RIMZ_MANAGED_MARKER}\nexport function apply() {{}}\n"),
    )
    .unwrap();

    fs::write(
        &patch,
        format!("- id: rimz-deepseek\n  disabled: true\n- insert:\n    - id: rimz-deepseek\n      name: {quoted}\n"),
    )
    .unwrap();
    assert!(DeepSeekAdapter.hooks_disabled(&env).is_none());

    fs::write(
        &global_patch,
        "- id: rimz-deepseek\n  name: \"/other/rimz.mjs\"\n  disabled: true\n",
    )
    .unwrap();
    assert!(DeepSeekAdapter.hooks_disabled(&env).is_none());

    fs::write(
        &global_patch,
        "- id: rimz-deepseek\n  disabled: !!js/string true\n",
    )
    .unwrap();
    assert!(DeepSeekAdapter.hooks_disabled(&env).is_none());

    fs::write(
        &global_patch,
        format!("- id: rimz-deepseek\n  name: {quoted}\n  disabled: true\n"),
    )
    .unwrap();
    assert!(matches!(
        DeepSeekAdapter.hooks_disabled(&env),
        Some(HookPreflightErr::HooksDisabled { .. })
    ));

    fs::write(
        &global_patch,
        format!(
            "- id: rimz-deepseek\n  name: {quoted}\n  disabled: true\n- id: rimz-deepseek\n  disabled: false\n"
        ),
    )
    .unwrap();
    assert!(DeepSeekAdapter.hooks_disabled(&env).is_none());

    fs::remove_file(&global_patch).unwrap();
    fs::write(
        &patch,
        format!(
            "- insert:\n    - id: rimz-group\n      group: true\n      config: []\n- id: rimz-group\n  insert:\n    - id: rimz-deepseek\n      name: {quoted}\n- id: rimz-deepseek\n  disabled: true\n"
        ),
    )
    .unwrap();
    assert!(matches!(
        DeepSeekAdapter.hooks_disabled(&env),
        Some(HookPreflightErr::HooksDisabled { .. })
    ));
}

#[test]
fn inline_disabled_key_on_rimz_insert_is_recognized_preserved_and_uninstalled() {
    let temp = tempfile::tempdir().unwrap();
    let dsh_home = temp.path().join("dsh");
    let patch = patch_path(&dsh_home);
    let env = env_for(temp.path(), Some(&dsh_home), None);
    DeepSeekAdapter.install(&env, Default::default()).unwrap();
    let quoted = serde_json::to_string(&plugin_path(&dsh_home).to_string_lossy()).unwrap();
    let disabled_patch =
        format!("- insert:\n    - id: rimz-deepseek\n      name: {quoted}\n      disabled: true\n");
    fs::write(&patch, &disabled_patch).unwrap();

    assert!(DeepSeekAdapter.installed(&env));
    assert!(DeepSeekAdapter.install_blocker(&env).is_none());
    assert!(matches!(
        DeepSeekAdapter.hooks_disabled(&env),
        Some(HookPreflightErr::HooksDisabled { .. })
    ));

    DeepSeekAdapter.install(&env, Default::default()).unwrap();
    assert_eq!(fs::read_to_string(&patch).unwrap(), disabled_patch);

    DeepSeekAdapter.uninstall(&env).unwrap();
    assert_eq!(fs::read_to_string(&patch).unwrap(), "[]\n");
    assert!(!plugin_path(&dsh_home).exists());
}

#[test]
fn preserves_multiline_empty_flow_comments_crlf_and_missing_trailing_newline() {
    {
        let temp = tempfile::tempdir().unwrap();
        let dsh_home = temp.path().join("dsh");
        let patch = patch_path(&dsh_home);
        fs::create_dir_all(patch.parent().unwrap()).unwrap();
        fs::write(&patch, "[\n  # keep me\n]\n").unwrap();
        let env = env_for(temp.path(), Some(&dsh_home), None);
        DeepSeekAdapter.install(&env, Default::default()).unwrap();
        let installed = fs::read_to_string(&patch).unwrap();
        assert!(
            installed.starts_with("  # keep me\n- insert:\n"),
            "{installed}"
        );
        DeepSeekAdapter.uninstall(&env).unwrap();
        assert_eq!(fs::read_to_string(&patch).unwrap(), "  # keep me\n[]\n");
    }

    {
        let temp = tempfile::tempdir().unwrap();
        let dsh_home = temp.path().join("dsh");
        let patch = patch_path(&dsh_home);
        fs::create_dir_all(patch.parent().unwrap()).unwrap();
        let original = "# header\r\n- id: foo\r\n  disabled: false\r\n";
        fs::write(&patch, original).unwrap();
        let env = env_for(temp.path(), Some(&dsh_home), None);
        DeepSeekAdapter.install(&env, Default::default()).unwrap();
        let installed = fs::read_to_string(&patch).unwrap();
        assert!(installed.starts_with(original));
        assert!(
            installed.ends_with("\r\n") && !installed.replace("\r\n", "").contains('\n'),
            "install must preserve CRLF: {installed:?}"
        );
        DeepSeekAdapter.uninstall(&env).unwrap();
        assert_eq!(fs::read_to_string(&patch).unwrap(), original);
    }

    {
        let temp = tempfile::tempdir().unwrap();
        let dsh_home = temp.path().join("dsh");
        let patch = patch_path(&dsh_home);
        fs::create_dir_all(patch.parent().unwrap()).unwrap();
        let original = "- id: foo\n  disabled: false";
        fs::write(&patch, original).unwrap();
        let env = env_for(temp.path(), Some(&dsh_home), None);
        DeepSeekAdapter.install(&env, Default::default()).unwrap();
        let installed = fs::read_to_string(&patch).unwrap();
        assert!(
            !installed.ends_with('\n'),
            "must preserve missing trailing newline: {installed:?}"
        );
        DeepSeekAdapter.uninstall(&env).unwrap();
        assert_eq!(fs::read_to_string(&patch).unwrap(), original);
    }
}

#[test]
fn rejects_invalid_dsh_home_without_falling_back_to_user_home() {
    let temp = tempfile::tempdir().unwrap();
    let home = temp.path().join("user");
    let fallback_dsh = home.join(".dsh");
    fs::create_dir_all(&fallback_dsh).unwrap();
    let valid_env = env_for(&home, None, None);
    DeepSeekAdapter
        .install(&valid_env, Default::default())
        .unwrap();

    for bad in [
        "relative/dsh".to_owned(),
        "/".to_owned(),
        home.to_string_lossy().into_owned(),
        temp.path().to_string_lossy().into_owned(),
    ] {
        let env = BTreeMap::from([
            ("HOME".to_owned(), home.to_string_lossy().into_owned()),
            ("DSH_HOME".to_owned(), bad.clone()),
            ("PATH".to_owned(), String::new()),
        ]);
        assert!(!DeepSeekAdapter.installed(&env), "bad={bad}");
        assert!(DeepSeekAdapter.install_blocker(&env).is_some(), "bad={bad}");
        assert!(
            DeepSeekAdapter.preview(&env, Default::default()).is_err(),
            "bad={bad}"
        );
        assert!(
            DeepSeekAdapter.install(&env, Default::default()).is_err(),
            "bad={bad}"
        );
        assert!(DeepSeekAdapter.uninstall(&env).is_err(), "bad={bad}");
        assert!(
            matches!(
                DeepSeekAdapter.hooks_disabled(&env),
                Some(HookPreflightErr::HooksDisabled { .. })
            ),
            "bad={bad}"
        );
    }
    assert!(DeepSeekAdapter.installed(&valid_env));
}

#[test]
fn detects_disabled_plugin_in_profile_or_global_patch_layer() {
    let temp = tempfile::tempdir().unwrap();
    let dsh_home = temp.path().join("dsh");
    let env = env_for(temp.path(), Some(&dsh_home), None);
    DeepSeekAdapter.install(&env, Default::default()).unwrap();
    assert!(DeepSeekAdapter.hooks_disabled(&env).is_none());

    let global_patch = dsh_home.join("cordis.patch.yml");
    fs::write(&global_patch, "- id: rimz-deepseek\n  disabled: true\n").unwrap();
    assert!(matches!(
        DeepSeekAdapter.hooks_disabled(&env),
        Some(HookPreflightErr::HooksDisabled { .. })
    ));

    fs::remove_file(&global_patch).unwrap();
    assert!(DeepSeekAdapter.hooks_disabled(&env).is_none());

    let profile_patch = patch_path(&dsh_home);
    let mut text = fs::read_to_string(&profile_patch).unwrap();
    text.push_str("- id: rimz-deepseek\n  disabled: true\n");
    fs::write(&profile_patch, text).unwrap();
    assert!(matches!(
        DeepSeekAdapter.hooks_disabled(&env),
        Some(HookPreflightErr::HooksDisabled { .. })
    ));
}

#[test]
fn engine_version_floor_blocks_below_0_2_2_rc_5_with_semver_prerelease_order() {
    for (version, expected_blocked) in [
        ("0.2.1", true),
        ("0.2.2-rc.4", true),
        ("0.2.2-rc.5", false),
        ("0.2.2-rc.6", false),
        ("0.2.2", false),
        ("0.3.0", false),
    ] {
        let temp = tempfile::tempdir().unwrap();
        let dsh_home = temp.path().join("dsh");
        let bin_dir = temp.path().join("bin");
        write_dsh_shim(&bin_dir, version);
        let env = env_for(temp.path(), Some(&dsh_home), Some(&bin_dir));

        let blocker = DeepSeekAdapter.install_blocker(&env);
        assert_eq!(
            blocker.is_some(),
            expected_blocked,
            "version {version}: blocker={blocker:?}"
        );
        if expected_blocked {
            assert!(
                DeepSeekAdapter.install(&env, Default::default()).is_err(),
                "version {version}: install must refuse below floor"
            );
            assert!(!plugin_path(&dsh_home).exists());
        } else {
            DeepSeekAdapter.install(&env, Default::default()).unwrap();
            assert!(DeepSeekAdapter.installed(&env));
        }
    }
}

#[test]
fn plugin_source_carries_managed_marker_and_non_blocking_carrier_invariants() {
    assert!(
        PLUGIN_SOURCE
            .lines()
            .next()
            .is_some_and(|line| line.contains(RIMZ_MANAGED_MARKER))
    );
    assert!(PLUGIN_SOURCE.contains(r#"process.env.RIMZ_BIN || "rimz""#));
    assert!(PLUGIN_SOURCE.contains(r#"["hooks", "feed", "--source", "deepseek"]"#));
    assert!(PLUGIN_SOURCE.contains("RIMZ_AGENT_PID: String(process.pid)"));
    assert!(PLUGIN_SOURCE.contains("timeout.unref"));
    assert!(PLUGIN_SOURCE.contains("child.unref"));
    assert!(PLUGIN_SOURCE.contains("{ prepend: true }"));
    assert!(!PLUGIN_SOURCE.contains("agent/status"));
    assert!(!PLUGIN_SOURCE.contains("agent_status"));
    assert!(!PLUGIN_SOURCE.contains("agent/inbox/inserted"));
    assert!(!PLUGIN_SOURCE.contains("agent/inbox/discarded"));
    assert!(!PLUGIN_SOURCE.contains("pendingInbox"));
    assert!(!PLUGIN_SOURCE.contains("removeFromInbox"));
}

#[test]
fn semantic_read_tolerates_custom_tags_non_string_sibling_keys_and_rejects_tagged_bools() {
    let temp = tempfile::tempdir().unwrap();
    let dsh_home = temp.path().join("dsh");
    let patch = patch_path(&dsh_home);
    let global_patch = dsh_home.join("cordis.patch.yml");
    let plugin = plugin_path(&dsh_home);
    let env = env_for(temp.path(), Some(&dsh_home), None);
    fs::create_dir_all(patch.parent().unwrap()).unwrap();

    let complex_siblings = concat!(
        "- id: sibling-tags\n",
        "  undef: !!js/undefined ''\n",
        "  obj: !custom { a: 1 }\n",
        "  seq: !custom [1, 2]\n",
        "  1: numeric-key\n",
        "  [a, b]: seq-key\n",
        "  null: null-key\n",
        "  dup: first\n",
        "  dup: second\n",
        "- insert:\n",
        "    - id: user-plugin\n",
        "      name: \"/tmp/user.mjs\"\n",
        "      config:\n",
        "        timeout: 1\n",
    );
    fs::write(&patch, complex_siblings).unwrap();
    assert!(DeepSeekAdapter.install_blocker(&env).is_none());
    DeepSeekAdapter.install(&env, Default::default()).unwrap();
    assert!(DeepSeekAdapter.installed(&env));
    assert!(DeepSeekAdapter.hooks_disabled(&env).is_none());

    for non_literal in ["!!bool true", "\"true\"", "null", "1"] {
        fs::write(
            &global_patch,
            format!("- id: rimz-deepseek\n  disabled: {non_literal}\n"),
        )
        .unwrap();
        assert!(
            DeepSeekAdapter.hooks_disabled(&env).is_none(),
            "non-literal disabled `{non_literal}` must not read as literal bool true"
        );
    }
    fs::remove_file(&global_patch).unwrap();

    DeepSeekAdapter.uninstall(&env).unwrap();
    assert_eq!(fs::read_to_string(&patch).unwrap(), complex_siblings);

    let quoted = serde_json::to_string(&plugin.to_string_lossy()).unwrap();
    fs::write(
        &plugin,
        format!("// {RIMZ_MANAGED_MARKER}\nexport function apply() {{}}\n"),
    )
    .unwrap();
    fs::write(
        &patch,
        format!(
            "- insert:\n    - id: rimz-deepseek\n      name: \"/other/rimz.mjs\"\n      name: {quoted}\n"
        ),
    )
    .unwrap();
    assert!(!DeepSeekAdapter.installed(&env));
    assert!(DeepSeekAdapter.install_blocker(&env).is_some());
}

#[test]
fn missing_plugin_beside_flow_sequence_patch_reports_plugin_alone_outdated() {
    use crate::agents::capabilities::InstallationCapability;

    let temp = tempfile::tempdir().unwrap();
    let dsh_home = temp.path().join("dsh");
    let patch = patch_path(&dsh_home);
    let plugin = plugin_path(&dsh_home);
    fs::create_dir_all(patch.parent().unwrap()).unwrap();
    fs::write(
        &patch,
        "[{insert: [{id: rimz-deepseek, name: \"/stale/rimz.mjs\"}]}]\n",
    )
    .unwrap();

    let env = env_for(temp.path(), Some(&dsh_home), None);
    let managed = super::super::DeepSeekAdapter.managed_integration().unwrap();
    assert!(managed.managed_artifacts_present(&env));
    assert!(!managed.installed(&env));
    assert_eq!(
        managed.outdated_files(&env, Default::default()),
        vec![plugin]
    );
}

#[test]
fn leading_document_marker_and_comment_after_dash_survive_install_and_uninstall() {
    use crate::agents::capabilities::InstallationCapability;

    let temp = tempfile::tempdir().unwrap();
    let dsh_home = temp.path().join("dsh");
    let patch = patch_path(&dsh_home);
    let plugin = plugin_path(&dsh_home);
    fs::create_dir_all(patch.parent().unwrap()).unwrap();
    let original = concat!(
        "---\n",
        "- # comment between dash and item\n",
        "  id: some-plugin\n",
        "  disabled: false\n",
    );
    fs::write(&patch, original).unwrap();

    let env = env_for(temp.path(), Some(&dsh_home), None);
    let managed = super::super::DeepSeekAdapter.managed_integration().unwrap();
    managed.install(&env, Default::default()).unwrap();
    let after_install = fs::read_to_string(&patch).unwrap();
    assert!(
        after_install.starts_with(original),
        "install altered prefix: {after_install:?}"
    );
    assert!(managed.installed(&env));

    managed.uninstall(&env).unwrap();
    assert_eq!(fs::read_to_string(&patch).unwrap(), original);

    let quoted = serde_json::to_string(&plugin.to_string_lossy()).unwrap();
    let stale_rimz_first = concat!(
        "---\n",
        "- # comment before rimz insert\n",
        "  insert:\n",
        "    - id: rimz-deepseek\n",
        "      name: \"/stale/rimz.mjs\"\n",
        "- # comment between dash and item\n",
        "  id: some-plugin\n",
        "  disabled: false\n",
    );
    fs::write(&patch, stale_rimz_first).unwrap();
    managed.install(&env, Default::default()).unwrap();
    let after_replace = fs::read_to_string(&patch).unwrap();
    assert!(
        after_replace.starts_with("---\n"),
        "install must preserve leading document marker: {after_replace:?}"
    );
    assert!(
        after_replace
            .contains("- # comment between dash and item\n  id: some-plugin\n  disabled: false\n"),
        "install must preserve commented user item: {after_replace:?}"
    );
    assert!(
        !after_replace.contains("# comment before rimz insert"),
        "install must replace old rimz item including its dash-comment line: {after_replace:?}"
    );
    assert!(managed.installed(&env));

    let commented_rimz_first = format!(
        "---\n- # comment before rimz insert\n  insert:\n    - id: rimz-deepseek\n      name: {quoted}\n- # comment between dash and item\n  id: some-plugin\n  disabled: false\n"
    );
    fs::write(&patch, &commented_rimz_first).unwrap();
    fs::write(&plugin, PLUGIN_SOURCE).unwrap();
    assert!(managed.installed(&env));
    managed.uninstall(&env).unwrap();
    assert_eq!(fs::read_to_string(&patch).unwrap(), original);
}

#[test]
fn duplicate_id_overwriting_rimz_deepseek_refuses_install_and_uninstall() {
    for raw_patch in [
        "- insert:\n    - id: rimz-deepseek\n      id: other\n      name: \"/tmp/rimz.mjs\"\n",
        "- insert:\n    - id: other\n      id: rimz-deepseek\n      name: \"/tmp/rimz.mjs\"\n",
    ] {
        let temp = tempfile::tempdir().unwrap();
        let dsh_home = temp.path().join("dsh");
        let patch = patch_path(&dsh_home);
        fs::create_dir_all(patch.parent().unwrap()).unwrap();
        fs::write(&patch, raw_patch).unwrap();
        let env = env_for(temp.path(), Some(&dsh_home), None);

        assert!(
            DeepSeekAdapter.preview(&env, Default::default()).is_err(),
            "preview must refuse duplicate id entry: {raw_patch}"
        );
        assert!(
            DeepSeekAdapter.install(&env, Default::default()).is_err(),
            "install must refuse duplicate id entry: {raw_patch}"
        );
        assert!(
            DeepSeekAdapter.uninstall(&env).is_err(),
            "uninstall must refuse duplicate id entry: {raw_patch}"
        );
        assert_eq!(fs::read_to_string(&patch).unwrap(), raw_patch);
    }
}
