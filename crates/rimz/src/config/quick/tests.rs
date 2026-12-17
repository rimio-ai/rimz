use std::collections::{BTreeMap, BTreeSet};

use super::*;
use crate::config::MachineConfigFileKind as Kind;

fn editor_in(dir: &tempfile::TempDir) -> ConfigEditor {
    ConfigEditor::for_home(dir.path())
}

fn current_map(editor: &ConfigEditor) -> BTreeMap<&'static str, CurrentValue> {
    current(editor)
        .into_iter()
        .map(|(setting, value)| (setting.key, value))
        .collect()
}

#[test]
fn quick_settings_order_and_offered_values_match_spec() {
    let keys: Vec<&str> = QUICK_SETTINGS.iter().map(|setting| setting.key).collect();
    assert_eq!(
        keys,
        [
            "theme.scheme",
            "theme.style",
            "theme.mode",
            "theme.display.width_percent",
            "theme.display.card_density",
            "theme.pets.enabled",
            "room.style",
            "keys.keymap",
        ]
    );

    let applies: Vec<QuickApply> = QUICK_SETTINGS.iter().map(|setting| setting.apply).collect();
    assert_eq!(
        applies,
        [
            QuickApply::Live,
            QuickApply::Live,
            QuickApply::Live,
            QuickApply::NewSidebars,
            QuickApply::Live,
            QuickApply::Live,
            QuickApply::NewRoomsOrReload,
            QuickApply::NewRoomsOrReload,
        ]
    );

    for setting in QUICK_SETTINGS {
        let values = setting.values();
        assert!(!values.is_empty(), "{} must offer values", setting.key);
        assert!(
            values[0].is_default,
            "{} default must be first",
            setting.key
        );
        assert_eq!(values[0].display, setting.default_display);
        assert_eq!(
            values.iter().filter(|value| value.is_default).count(),
            1,
            "{} must mark exactly one default",
            setting.key
        );
        assert_eq!(setting.undo_argv(), ["config", "unset", setting.key]);
    }

    let schemes = QUICK_SETTINGS[0].values();
    assert_eq!(schemes.len(), crate::config::scheme_swatches().len());
    assert_eq!(schemes[0].display, DEFAULT_SCHEME);

    let widths = QUICK_SETTINGS[3].values();
    assert_eq!(widths[0].display, "auto");
    assert_eq!(
        widths[0].argv,
        ["config", "unset", "theme.display.width_percent"]
    );
    let numeric_widths: Vec<&str> = widths[1..].iter().map(|v| v.display.as_str()).collect();
    assert_eq!(
        numeric_widths,
        ["20%", "25%", "30%", "35%", "40%", "45%", "50%"]
    );

    let pets = QUICK_SETTINGS[5].values();
    assert_eq!(pets[0].display, "off");
    assert_eq!(
        pets[0].argv,
        ["config", "set", "theme.pets.enabled", "false"]
    );
    assert_eq!(pets[1].display, "on");
    assert_eq!(
        pets[1].argv,
        ["config", "set", "theme.pets.enabled", "true"]
    );
}

#[test]
fn every_quick_setting_and_offered_argv_is_accepted_by_config_editor_and_not_reserved() {
    for setting in QUICK_SETTINGS {
        let offered = setting.values();
        let to_apply: Vec<&QuickValue> = if setting.key == "theme.scheme" {
            for value in &offered {
                assert_eq!(value.argv.len(), 4);
                assert_eq!(value.argv[0], "config");
                assert_eq!(value.argv[1], "set");
                assert_eq!(value.argv[2], "theme.scheme");
                crate::config::scheme::validate_explicit_scheme(&value.argv[3])
                    .unwrap_or_else(|err| panic!("offered scheme {}: {err}", value.argv[3]));
            }
            offered
                .iter()
                .take(3)
                .chain(offered.iter().last())
                .collect()
        } else {
            offered.iter().collect()
        };

        for value in to_apply {
            let dir = tempfile::tempdir().unwrap();
            let editor = editor_in(&dir);
            match value
                .argv
                .iter()
                .map(String::as_str)
                .collect::<Vec<_>>()
                .as_slice()
            {
                ["config", "set", key, raw] => {
                    assert_eq!(*key, setting.key);
                    editor.set(key, raw).unwrap_or_else(|err| {
                        panic!("ConfigEditor::set({key}, {raw}) failed: {err}")
                    });
                    let rows = current_map(&editor);
                    assert_eq!(
                        rows[setting.key],
                        CurrentValue::Set(value.display.clone()),
                        "{key} = {raw} must read back matching QuickValue.display"
                    );
                    let undo = setting.undo_argv();
                    assert_eq!(undo, ["config", "unset", setting.key]);
                    editor
                        .unset(&undo[2])
                        .unwrap_or_else(|err| panic!("undo unset {} failed: {err}", setting.key));
                    assert_eq!(current_map(&editor)[setting.key], CurrentValue::Unset);
                }
                ["config", "unset", key] => {
                    assert_eq!(*key, setting.key);
                    editor
                        .unset(key)
                        .unwrap_or_else(|err| panic!("ConfigEditor::unset({key}) failed: {err}"));
                    let rows = current_map(&editor);
                    assert_eq!(rows[setting.key], CurrentValue::Unset, "unset {key}");
                }
                other => panic!("unexpected quick value argv for {}: {other:?}", setting.key),
            }
        }
    }
}

#[test]
fn no_quick_setting_enters_the_project_trust_hash() {
    let project = tempfile::tempdir().unwrap();
    let config = tempfile::tempdir().unwrap();
    let project_cfg = project.path().join(".rimz/config.toml");
    std::fs::create_dir_all(project_cfg.parent().unwrap()).unwrap();
    let base = "display_name = \"Quick Settings Check\"\n\n[accounts]\nclaude = \"work\"\n\n[profiles.x]\nharness = \"claude\"\n";
    std::fs::write(&project_cfg, base).unwrap();

    let digests = |report: &crate::trust::TrustReport| {
        report
            .items
            .iter()
            .map(|item| (item.id.clone(), item.state, item.current_digest.clone()))
            .collect::<Vec<_>>()
    };
    let granted = crate::trust::grant_with_roots(project.path(), config.path()).unwrap();
    assert!(!granted.items.is_empty());
    assert!(
        granted
            .items
            .iter()
            .all(|item| item.state == crate::trust::ItemState::Granted),
        "{:?}",
        granted.items
    );

    let with_quick = format!(
        "{base}\n\
         [theme]\n\
         scheme = \"Catppuccin Mocha\"\n\
         style = \"modern\"\n\
         mode = \"truecolor\"\n\
         [theme.display]\n\
         width_percent = 35\n\
         card_density = \"compact\"\n\
         [theme.pets]\n\
         enabled = true\n\
         [room]\n\
         style = \"rimz\"\n\
         [keys]\n\
         keymap = \"vim\"\n"
    );
    std::fs::write(&project_cfg, with_quick).unwrap();

    let report = crate::trust::status_with_roots(project.path(), config.path()).unwrap();
    assert_eq!(digests(&report), digests(&granted));
}

#[test]
fn current_reports_all_unset_when_files_are_missing_or_empty() {
    let dir = tempfile::tempdir().unwrap();
    let editor = editor_in(&dir);

    let missing = current(&editor);
    assert_eq!(missing.len(), QUICK_SETTINGS.len());
    for (setting, value) in &missing {
        assert_eq!(*value, CurrentValue::Unset, "missing {}", setting.key);
    }

    std::fs::write(editor.files().core_path(), "").unwrap();
    std::fs::write(editor.files().path(Kind::Theme), "").unwrap();
    for (setting, value) in current(&editor) {
        assert_eq!(value, CurrentValue::Unset, "empty {}", setting.key);
    }
}

#[test]
fn current_reads_explicit_values_including_defaults_and_integer_256() {
    let dir = tempfile::tempdir().unwrap();
    let editor = editor_in(&dir);
    std::fs::write(
        editor.files().core_path(),
        "[room]\nstyle = \"native\"\n[keys]\nkeymap = \"rimz\"\n",
    )
    .unwrap();
    std::fs::write(
        editor.files().path(Kind::Theme),
        "[theme]\n\
         scheme = \"Catppuccin Mocha\"\n\
         style = \"modern\"\n\
         mode = 256\n\
         [theme.display]\n\
         width_percent = 35\n\
         card_density = \"compact\"\n\
         [theme.pets]\n\
         enabled = true\n",
    )
    .unwrap();

    let rows = current_map(&editor);
    assert_eq!(
        rows["theme.scheme"],
        CurrentValue::Set("Catppuccin Mocha".into())
    );
    assert_eq!(rows["theme.style"], CurrentValue::Set("modern".into()));
    assert_eq!(rows["theme.mode"], CurrentValue::Set("256".into()));
    assert_eq!(
        rows["theme.display.width_percent"],
        CurrentValue::Set("35%".into())
    );
    assert_eq!(
        rows["theme.display.card_density"],
        CurrentValue::Set("compact".into())
    );
    assert_eq!(rows["theme.pets.enabled"], CurrentValue::Set("on".into()));
    assert_eq!(rows["room.style"], CurrentValue::Set("native".into()));
    assert_eq!(rows["keys.keymap"], CurrentValue::Set("rimz".into()));

    std::fs::write(
        editor.files().path(Kind::Theme),
        "[theme]\nmode = \"auto\"\n[theme.pets]\nenabled = false\n",
    )
    .unwrap();
    let rows = current_map(&editor);
    assert_eq!(rows["theme.mode"], CurrentValue::Set("auto".into()));
    assert_eq!(rows["theme.pets.enabled"], CurrentValue::Set("off".into()));
}

#[test]
fn current_isolates_invalid_leaves_without_affecting_other_rows() {
    let dir = tempfile::tempdir().unwrap();
    let editor = editor_in(&dir);
    std::fs::write(
        editor.files().core_path(),
        "[room]\nstyle = \"rimz\"\n[keys]\nkeymap = \"emacs\"\n",
    )
    .unwrap();
    std::fs::write(
        editor.files().path(Kind::Theme),
        "[theme]\n\
         scheme = \"NotARealSchemeName\"\n\
         style = \"fancy\"\n\
         mode = \"truecolor\"\n\
         [theme.display]\n\
         width_percent = \"wide\"\n\
         card_density = \"expanded\"\n\
         [theme.pets]\n\
         enabled = \"on\"\n",
    )
    .unwrap();

    let rows = current_map(&editor);
    assert!(
        matches!(
            &rows["theme.scheme"],
            CurrentValue::Invalid { raw, reason } if raw == "\"NotARealSchemeName\"" && !reason.is_empty()
        ),
        "{:?}",
        rows["theme.scheme"]
    );
    assert!(
        matches!(
            &rows["theme.style"],
            CurrentValue::Invalid { raw, reason } if raw == "\"fancy\"" && !reason.is_empty()
        ),
        "{:?}",
        rows["theme.style"]
    );
    let theme_ignored = IgnoredFile {
        file_name: "theme.toml",
        reader: "the sidebar",
        invalid_key: Some("style"),
    };
    assert_eq!(
        rows["theme.mode"],
        CurrentValue::NotInEffect {
            value: "truecolor".into(),
            ignored: theme_ignored,
        }
    );
    assert!(
        matches!(
            &rows["theme.display.width_percent"],
            CurrentValue::Invalid { raw, reason } if raw == "\"wide\"" && !reason.is_empty()
        ),
        "{:?}",
        rows["theme.display.width_percent"]
    );
    assert_eq!(
        rows["theme.display.card_density"],
        CurrentValue::NotInEffect {
            value: "expanded".into(),
            ignored: theme_ignored,
        }
    );
    assert!(
        matches!(
            &rows["theme.pets.enabled"],
            CurrentValue::Invalid { raw, reason } if raw == "\"on\"" && !reason.is_empty()
        ),
        "{:?}",
        rows["theme.pets.enabled"]
    );
    assert_eq!(rows["room.style"], CurrentValue::Set("rimz".into()));
    assert!(
        matches!(
            &rows["keys.keymap"],
            CurrentValue::Invalid { raw, reason } if raw == "\"emacs\"" && !reason.is_empty()
        ),
        "{:?}",
        rows["keys.keymap"]
    );

    std::fs::write(
        editor.files().path(Kind::Theme),
        "[theme]\nstyle = \"modern\"\ndisplay = \"not-a-table\"\n",
    )
    .unwrap();
    let rows = current_map(&editor);
    assert_eq!(
        rows["theme.style"],
        CurrentValue::NotInEffect {
            value: "modern".into(),
            ignored: IgnoredFile {
                invalid_key: None,
                ..theme_ignored
            },
        }
    );
    assert!(matches!(
        &rows["theme.display.width_percent"],
        CurrentValue::Invalid { raw, .. } if raw == "\"not-a-table\""
    ));
    assert!(matches!(
        &rows["theme.display.card_density"],
        CurrentValue::Invalid { raw, .. } if raw == "\"not-a-table\""
    ));

    std::fs::write(
        editor.files().core_path(),
        "[room]\nstyle = \"fancy\"\n[keys]\nkeymap = \"vim\"\n",
    )
    .unwrap();
    let rows = current_map(&editor);
    assert!(matches!(
        &rows["room.style"],
        CurrentValue::Invalid { raw, .. } if raw == "\"fancy\""
    ));
    assert_eq!(
        rows["keys.keymap"],
        CurrentValue::NotInEffect {
            value: "vim".into(),
            ignored: IgnoredFile {
                file_name: "config.toml",
                reader: "RimZ",
                invalid_key: Some("room.style"),
            },
        }
    );
}

#[test]
fn current_isolates_toml_syntax_errors_and_io_errors_to_the_broken_file() {
    let dir = tempfile::tempdir().unwrap();
    let editor = editor_in(&dir);
    let core_path = editor.files().core_path().to_path_buf();
    let theme_path = editor.files().path(Kind::Theme);

    std::fs::write(
        &core_path,
        "[room]\nstyle = \"rimz\"\n[keys]\nkeymap = \"vim\"\n",
    )
    .unwrap();
    std::fs::write(&theme_path, "[theme\nstyle = \"modern\"\n").unwrap();

    let rows = current_map(&editor);
    for key in [
        "theme.scheme",
        "theme.style",
        "theme.mode",
        "theme.display.width_percent",
        "theme.display.card_density",
        "theme.pets.enabled",
    ] {
        assert!(
            matches!(
                &rows[key],
                CurrentValue::Unreadable { path, reason } if path == &theme_path && !reason.is_empty()
            ),
            "{key}: {:?}",
            rows[key]
        );
    }
    assert_eq!(rows["room.style"], CurrentValue::Set("rimz".into()));
    assert_eq!(rows["keys.keymap"], CurrentValue::Set("vim".into()));

    std::fs::write(&core_path, "[room\nstyle = \"rimz\"\n").unwrap();
    std::fs::write(&theme_path, "[theme]\nstyle = \"modern\"\n").unwrap();

    let rows = current_map(&editor);
    assert_eq!(rows["theme.style"], CurrentValue::Set("modern".into()));
    assert_eq!(rows["theme.mode"], CurrentValue::Unset);
    for key in ["room.style", "keys.keymap"] {
        assert!(
            matches!(
                &rows[key],
                CurrentValue::Unreadable { path, reason } if path == &core_path && !reason.is_empty()
            ),
            "{key}: {:?}",
            rows[key]
        );
    }

    std::fs::write(&core_path, "[room]\nstyle = \"native\"\n").unwrap();
    std::fs::remove_file(&theme_path).unwrap();
    std::fs::create_dir(&theme_path).unwrap();

    let rows = current_map(&editor);
    assert!(matches!(
        &rows["theme.scheme"],
        CurrentValue::Unreadable { path, reason } if path == &theme_path && !reason.is_empty()
    ));
    assert_eq!(rows["room.style"], CurrentValue::Set("native".into()));
    assert_eq!(rows["keys.keymap"], CurrentValue::Unset);
}

#[test]
fn current_marks_rows_not_in_effect_when_another_key_breaks_their_file() {
    let dir = tempfile::tempdir().unwrap();
    let editor = editor_in(&dir);
    std::fs::write(
        editor.files().core_path(),
        "[notifications]\nenabled = \"not-a-bool\"\n\
         [room]\nstyle = \"rimz\"\nunknown_room_key = 99\n\
         [keys.bind.normal]\n'Alt+ü' = 'no.such.action'\n",
    )
    .unwrap();
    std::fs::write(
        editor.files().path(Kind::Theme),
        "[theme]\nstyle = \"modern\"\ngood = \"not-a-color\"\nunknown_theme_key = [1, 2]\n",
    )
    .unwrap();

    let rows = current_map(&editor);
    assert_eq!(rows["theme.scheme"], CurrentValue::Unset);
    assert_eq!(
        rows["theme.style"],
        CurrentValue::NotInEffect {
            value: "modern".into(),
            ignored: IgnoredFile {
                file_name: "theme.toml",
                reader: "the sidebar",
                invalid_key: None,
            },
        }
    );
    assert_eq!(rows["theme.mode"], CurrentValue::Unset);
    assert_eq!(rows["theme.display.width_percent"], CurrentValue::Unset);
    assert_eq!(rows["theme.display.card_density"], CurrentValue::Unset);
    assert_eq!(rows["theme.pets.enabled"], CurrentValue::Unset);
    assert_eq!(
        rows["room.style"],
        CurrentValue::NotInEffect {
            value: "rimz".into(),
            ignored: IgnoredFile {
                file_name: "config.toml",
                reader: "RimZ",
                invalid_key: None,
            },
        }
    );
    assert_eq!(rows["keys.keymap"], CurrentValue::Unset);
}

#[test]
fn after_write_sentences_and_reload_offers_match_round5_table() {
    let setting = |key: &str| {
        QUICK_SETTINGS
            .iter()
            .find(|candidate| candidate.key == key)
            .unwrap()
    };

    assert_eq!(
        setting("theme.scheme").after_write("Catppuccin Mocha", RoomStyle::Native),
        AfterWrite {
            sentence: "Theme Catppuccin Mocha · sidebars repaint within 2 s".into(),
            offers_reload: false,
        }
    );
    assert_eq!(
        setting("theme.style").after_write("modern", RoomStyle::Rimz),
        AfterWrite {
            sentence: "Theme style modern · sidebars repaint within 2 s".into(),
            offers_reload: false,
        }
    );
    assert_eq!(
        setting("theme.mode").after_write("256", RoomStyle::Rimz),
        AfterWrite {
            sentence: "Colour depth 256 · sidebars repaint within 2 s".into(),
            offers_reload: false,
        }
    );
    assert_eq!(
        setting("theme.display.width_percent").after_write("35%", RoomStyle::Rimz),
        AfterWrite {
            sentence: "width 35% · new sidebars; press = in one to resize it".into(),
            offers_reload: false,
        }
    );
    assert_eq!(
        setting("theme.display.card_density").after_write("compact", RoomStyle::Rimz),
        AfterWrite {
            sentence: "Card density compact · sidebars redraw within 2 s".into(),
            offers_reload: false,
        }
    );
    assert_eq!(
        setting("theme.pets.enabled").after_write("on", RoomStyle::Rimz),
        AfterWrite {
            sentence: "pets on · sidebars show them within 2 s".into(),
            offers_reload: false,
        }
    );
    assert_eq!(
        setting("theme.pets.enabled").after_write("off", RoomStyle::Rimz),
        AfterWrite {
            sentence: "pets off · sidebars hide them within 2 s".into(),
            offers_reload: false,
        }
    );
    assert_eq!(
        setting("room.style").after_write("rimz", RoomStyle::Native),
        AfterWrite {
            sentence: "Room style rimz · open rooms rebind on reload".into(),
            offers_reload: true,
        }
    );
    assert_eq!(
        setting("keys.keymap").after_write("vim", RoomStyle::Rimz),
        AfterWrite {
            sentence: "Keymap vim · open rooms rebind on reload".into(),
            offers_reload: true,
        }
    );
    assert_eq!(
        setting("keys.keymap").after_write("vim", RoomStyle::Native),
        AfterWrite {
            sentence: "Keymap vim · used once room style is rimz".into(),
            offers_reload: false,
        }
    );
}

#[test]
fn takes_effect_carries_pets_and_room_style_caveats() {
    let mut kinds = BTreeSet::new();
    for setting in QUICK_SETTINGS {
        assert!(
            kinds.insert(setting.kind),
            "duplicate kind for {}",
            setting.key
        );
        assert!(
            !setting.takes_effect.is_empty(),
            "{} must state when it takes effect",
            setting.key
        );
    }

    let setting = |key: &str| {
        QUICK_SETTINGS
            .iter()
            .find(|candidate| candidate.key == key)
            .unwrap()
    };

    assert_eq!(
        vec![
            (
                "theme.display.width_percent",
                setting("theme.display.width_percent").takes_effect
            ),
            (
                "theme.pets.enabled",
                setting("theme.pets.enabled").takes_effect
            ),
            ("room.style", setting("room.style").takes_effect),
            ("keys.keymap", setting("keys.keymap").takes_effect),
        ],
        vec![
            (
                "theme.display.width_percent",
                "new sidebars; press = in an open sidebar to resize it, which also drops a width you dragged",
            ),
            (
                "theme.pets.enabled",
                "every sidebar updates within 2 s; turning on can download the pet's images once, and with width on auto the sidebar grows to 30%",
            ),
            (
                "room.style",
                "new rooms; open rooms rebind on reload (on Zellij, going back to native restores your own keys only after you detach and reattach)",
            ),
            (
                "keys.keymap",
                "new rooms; open rooms rebind on reload; used only while room.style is rimz",
            ),
        ]
    );
}

#[test]
fn current_reports_dangling_symlink_as_unreadable() {
    let theme_keys = [
        "theme.scheme",
        "theme.style",
        "theme.mode",
        "theme.display.width_percent",
        "theme.display.card_density",
        "theme.pets.enabled",
    ];
    let core_keys = ["room.style", "keys.keymap"];

    let theme_dir = tempfile::tempdir().unwrap();
    let theme_editor = editor_in(&theme_dir);
    let theme_core_path = theme_editor.files().core_path().to_path_buf();
    let dangling_theme_path = theme_editor.files().path(Kind::Theme);
    std::fs::write(
        &theme_core_path,
        "[room]\nstyle = \"rimz\"\n[keys]\nkeymap = \"vim\"\n",
    )
    .unwrap();
    std::os::unix::fs::symlink(
        dangling_theme_path.with_file_name("missing-theme.toml"),
        &dangling_theme_path,
    )
    .unwrap();
    let theme_rows = current_map(&theme_editor);

    let core_dir = tempfile::tempdir().unwrap();
    let core_editor = editor_in(&core_dir);
    let dangling_core_path = core_editor.files().core_path().to_path_buf();
    let core_theme_path = core_editor.files().path(Kind::Theme);
    std::fs::write(&core_theme_path, "[theme]\nstyle = \"modern\"\n").unwrap();
    std::os::unix::fs::symlink(
        dangling_core_path.with_file_name("missing-core.toml"),
        &dangling_core_path,
    )
    .unwrap();
    let core_rows = current_map(&core_editor);

    let is_unreadable_at = |value: &CurrentValue, expected_path: &std::path::Path| {
        matches!(
            value,
            CurrentValue::Unreadable { path, reason } if path == expected_path && !reason.is_empty()
        )
    };
    assert_eq!(
        vec![
            (
                "dangling theme.toml",
                theme_keys
                    .iter()
                    .map(|&key| (
                        key,
                        is_unreadable_at(&theme_rows[key], &dangling_theme_path)
                    ))
                    .collect::<Vec<_>>(),
            ),
            (
                "dangling config.toml",
                core_keys
                    .iter()
                    .map(|&key| (key, is_unreadable_at(&core_rows[key], &dangling_core_path)))
                    .collect::<Vec<_>>(),
            ),
        ],
        vec![
            (
                "dangling theme.toml",
                theme_keys.iter().map(|&key| (key, true)).collect(),
            ),
            (
                "dangling config.toml",
                core_keys.iter().map(|&key| (key, true)).collect(),
            ),
        ],
        "theme_rows={theme_rows:?}\ncore_rows={core_rows:?}"
    );
    assert_eq!(theme_rows["room.style"], CurrentValue::Set("rimz".into()));
    assert_eq!(theme_rows["keys.keymap"], CurrentValue::Set("vim".into()));
    assert_eq!(core_rows["theme.style"], CurrentValue::Set("modern".into()));
    assert_eq!(core_rows["theme.mode"], CurrentValue::Unset);
}
