use super::*;
use crate::SpendWindowMode;
use crate::config::MachineConfig;

#[test]
fn valid_combination_keys_and_display_text() {
    let bare = CombinationKey::for_profile("coder").expect("bare profile key");
    assert_eq!(bare.profile(), "coder");
    assert_eq!(bare.model(), None);
    assert_eq!(bare.tier(), None);
    assert_eq!(bare.harness(), None);
    assert_eq!(bare.effort(), None);
    assert_eq!(bare.fast(), None);
    assert_eq!(bare.mode(), None);
    assert_eq!(bare.display_text(), "coder");
    assert_eq!(bare.to_string(), "coder");

    let model_effort = CombinationKey::new(CombinationFields {
        profile: "brainstormer".to_owned(),
        model: Some("neon".to_owned()),
        effort: Some("high".to_owned()),
        ..CombinationFields::default()
    })
    .expect("model + effort key");
    assert_eq!(model_effort.display_text(), "brainstormer · neon · high");

    let full_tier = CombinationKey::new(CombinationFields {
        profile: "reviewer".to_owned(),
        model: None,
        tier: Some(ModelTier::Senior),
        harness: Some("codex".to_owned()),
        effort: Some("xhigh".to_owned()),
        fast: Some(true),
        mode: Some(PermissionMode::AutoApprove),
    })
    .expect("full tier key");
    assert_eq!(
        full_tier.display_text(),
        "reviewer · senior · codex · xhigh · fast · auto-approve"
    );

    let no_fast_yolo = CombinationKey::new(CombinationFields {
        profile: "coder".to_owned(),
        fast: Some(false),
        mode: Some(PermissionMode::Yolo),
        ..CombinationFields::default()
    })
    .expect("no-fast + yolo key");
    assert_eq!(no_fast_yolo.display_text(), "coder · no-fast · yolo");

    let ask = CombinationKey::new(CombinationFields {
        profile: "coder".to_owned(),
        mode: Some(PermissionMode::Ask),
        ..CombinationFields::default()
    })
    .expect("ask mode key");
    assert_eq!(ask.display_text(), "coder · ask");
}

#[test]
fn invalid_combination_keys_are_rejected() {
    assert_eq!(
        CombinationKey::for_profile(""),
        Err(CombinationKeyErr::EmptyProfile)
    );
    assert_eq!(
        CombinationKey::for_profile("   "),
        Err(CombinationKeyErr::EmptyProfile)
    );
    assert_eq!(
        CombinationKey::new(CombinationFields {
            profile: "coder".to_owned(),
            model: Some("neon".to_owned()),
            tier: Some(ModelTier::Senior),
            ..CombinationFields::default()
        }),
        Err(CombinationKeyErr::ModelAndTier)
    );
    for (field, fields) in [
        (
            "model",
            CombinationFields {
                profile: "coder".to_owned(),
                model: Some(" ".to_owned()),
                ..CombinationFields::default()
            },
        ),
        (
            "harness",
            CombinationFields {
                profile: "coder".to_owned(),
                harness: Some(String::new()),
                ..CombinationFields::default()
            },
        ),
        (
            "effort",
            CombinationFields {
                profile: "coder".to_owned(),
                effort: Some("\t".to_owned()),
                ..CombinationFields::default()
            },
        ),
    ] {
        assert_eq!(
            CombinationKey::new(fields),
            Err(CombinationKeyErr::EmptyField { field })
        );
    }
    for mode in [PermissionMode::Auto, PermissionMode::Plan] {
        assert_eq!(
            CombinationKey::new(CombinationFields {
                profile: "coder".to_owned(),
                mode: Some(mode),
                ..CombinationFields::default()
            }),
            Err(CombinationKeyErr::UnsupportedMode { mode })
        );
    }
}

#[test]
fn combination_key_json_round_trip_and_strict_decode() {
    let key = CombinationKey::new(CombinationFields {
        profile: "brainstormer".to_owned(),
        model: Some("neon".to_owned()),
        ..CombinationFields::default()
    })
    .expect("valid key");
    let json: serde_json::Value = serde_json::to_value(&key).expect("serialize key");
    assert_eq!(
        json,
        serde_json::json!({
            "profile": "brainstormer",
            "model": "neon",
            "tier": null,
            "harness": null,
            "effort": null,
            "fast": null,
            "mode": null
        })
    );
    let round_trip: CombinationKey = serde_json::from_value(json).expect("deserialize key");
    assert_eq!(round_trip, key);

    for bad in [
        r#"{"profile":"","model":null,"tier":null,"harness":null,"effort":null,"fast":null,"mode":null}"#,
        r#"{"profile":"coder","model":"neon","tier":"senior","harness":null,"effort":null,"fast":null,"mode":null}"#,
        r#"{"profile":"coder","model":null,"tier":null,"harness":null,"effort":null,"fast":null,"mode":"plan"}"#,
        r#"{"profile":"coder","model":null,"tier":null,"harness":null,"effort":null,"fast":null,"mode":"auto"}"#,
        r#"{"profile":"coder","extra":"nope"}"#,
    ] {
        assert!(
            serde_json::from_str::<CombinationKey>(bad).is_err(),
            "corrupt JSON must fail decode: {bad}"
        );
    }
}

#[test]
fn palette_pins_tolerant_decode_preserves_order_and_one_based_indices() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("config.toml");
    std::fs::write(
        &path,
        r#"
[[palette.pins]]
profile = "coder"

[[palette.pins]]
profile = "brainstormer"
model = "neon"
tier = "senior"

[[palette.pins]]
model = "neon"

[[palette.pins]]
profile = "reviewer"
mode = "plan"

[[palette.pins]]
profile = "architect"
tier = "god"

[[palette.pins]]
profile = "scout"
fast = "yes"

[[palette.pins]]
profile = "helper"
prompt = "not allowed"

[[palette.pins]]
profile = "brainstormer"
model = "neon"
effort = "high"
mode = "yolo"
"#,
    )
    .unwrap();

    let loaded = MachineConfig::load_from(&path, &dir.path().join("agents")).unwrap();
    assert_eq!(
        loaded.palette.pins(),
        &[
            CombinationKey::for_profile("coder").unwrap(),
            CombinationKey::new(CombinationFields {
                profile: "brainstormer".to_owned(),
                model: Some("neon".to_owned()),
                effort: Some("high".to_owned()),
                mode: Some(PermissionMode::Yolo),
                ..CombinationFields::default()
            })
            .unwrap(),
        ]
    );
    let indexed: Vec<(usize, &str)> = loaded
        .palette
        .indexed_pins()
        .map(|(idx, key)| (idx, key.profile()))
        .collect();
    assert_eq!(indexed, vec![(1, "coder"), (8, "brainstormer")]);

    let notices = loaded.palette.invalid_pins();
    let notice_indices: Vec<usize> = notices.iter().map(|n| n.index).collect();
    assert_eq!(notice_indices, vec![2, 3, 4, 5, 6, 7]);
    assert!(
        notices[0].reason.contains("model") && notices[0].reason.contains("tier"),
        "{:?}",
        notices[0]
    );
    assert!(notices[1].reason.contains("profile"), "{:?}", notices[1]);
    assert!(notices[2].reason.contains("mode"), "{:?}", notices[2]);
    assert!(notices[3].reason.contains("tier"), "{:?}", notices[3]);
    assert!(notices[4].reason.contains("fast"), "{:?}", notices[4]);
    assert!(notices[5].reason.contains("prompt"), "{:?}", notices[5]);
}

#[test]
fn bad_pin_row_does_not_default_rest_of_core_config() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("config.toml");
    std::fs::write(
        &path,
        r#"
[sidebar]
spend_window = "today"

[[palette.pins]]
profile = "coder"
model = "neon"
tier = "senior"

[[palette.pins]]
profile = "reviewer"
mode = "auto-approve"
"#,
    )
    .unwrap();

    let loaded = MachineConfig::load_lenient_from(
        &path,
        &dir.path().join("agents"),
        &std::collections::BTreeMap::new(),
    );
    assert!(
        loaded.notices.unreadable_files.is_empty(),
        "bad pin must not trigger whole-file recovery: {:?}",
        loaded.notices.unreadable_files
    );
    assert_eq!(loaded.sidebar.spend_window, SpendWindowMode::Today);
    assert_eq!(loaded.palette.pins().len(), 1);
    assert_eq!(loaded.palette.pins()[0].profile(), "reviewer");
    assert_eq!(loaded.palette.invalid_pins().len(), 1);
    assert_eq!(loaded.palette.invalid_pins()[0].index, 1);
}

#[test]
fn non_array_palette_pins_is_tolerated_without_failing_core_config() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("config.toml");
    std::fs::write(
        &path,
        "[sidebar]\nspend_window = \"today\"\n\n[palette]\npins = \"coder\"\n",
    )
    .unwrap();

    let loaded = MachineConfig::load_from(&path, &dir.path().join("agents")).unwrap();
    assert_eq!(loaded.sidebar.spend_window, SpendWindowMode::Today);
    assert!(loaded.palette.pins().is_empty());
    assert_eq!(loaded.palette.invalid_pins().len(), 1);
    assert_eq!(loaded.palette.invalid_pins()[0].index, 1);
    assert!(
        loaded.palette.invalid_pins()[0].reason.contains("array"),
        "{:?}",
        loaded.palette.invalid_pins()[0]
    );
}

#[test]
fn unknown_key_under_palette_table_is_collected() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("config.toml");
    std::fs::write(
        &path,
        "[palette]\nfuture = true\n\n[[palette.pins]]\nprofile = \"coder\"\n",
    )
    .unwrap();

    let loaded = MachineConfig::load_from(&path, &dir.path().join("agents")).unwrap();
    assert_eq!(loaded.palette.pins().len(), 1);
    assert!(
        loaded
            .notices
            .unknown_keys
            .iter()
            .any(|notice| notice.key == "palette.future"),
        "{:?}",
        loaded.notices.unknown_keys
    );
}

#[test]
fn palette_pins_canonicalize_harness_aliases_and_skip_unknown_harnesses() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("config.toml");
    std::fs::write(
        &path,
        r#"
[sidebar]
spend_window = "today"

[[palette.pins]]
profile = "coder"
model = "neon"
harness = "agy"

[[palette.pins]]
profile = "coder"
model = "neon"
harness = "nonsense"

[[palette.pins]]
profile = "reviewer"
harness = "mcode"

[[palette.pins]]
profile = "scout"
harness = "   "
"#,
    )
    .unwrap();

    let loaded = MachineConfig::load_from(&path, &dir.path().join("agents")).unwrap();
    assert_eq!(
        loaded.palette.pins(),
        &[
            CombinationKey::new(CombinationFields {
                profile: "coder".to_owned(),
                model: Some("neon".to_owned()),
                harness: Some("antigravity".to_owned()),
                ..CombinationFields::default()
            })
            .unwrap(),
            CombinationKey::new(CombinationFields {
                profile: "reviewer".to_owned(),
                harness: Some("minimax".to_owned()),
                ..CombinationFields::default()
            })
            .unwrap(),
        ]
    );
    let indexed: Vec<(usize, &str, Option<&str>)> = loaded
        .palette
        .indexed_pins()
        .map(|(idx, key)| (idx, key.profile(), key.harness()))
        .collect();
    assert_eq!(
        indexed,
        vec![
            (1, "coder", Some("antigravity")),
            (3, "reviewer", Some("minimax")),
        ]
    );
    assert_eq!(
        loaded.palette.invalid_pins(),
        &[
            PinNotice {
                index: 2,
                reason: "unknown harness `nonsense`".to_owned(),
            },
            PinNotice {
                index: 4,
                reason: "`harness` cannot be empty".to_owned(),
            },
        ]
    );

    let lenient = MachineConfig::load_lenient_from(
        &path,
        &dir.path().join("agents"),
        &std::collections::BTreeMap::new(),
    );
    assert!(
        lenient.notices.unreadable_files.is_empty(),
        "unknown harness pin must not default core config: {:?}",
        lenient.notices.unreadable_files
    );
    assert_eq!(lenient.sidebar.spend_window, SpendWindowMode::Today);
}

#[test]
fn palette_pins_trim_padded_toml_fields_without_altering_json_key() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("config.toml");
    std::fs::write(
        &path,
        r#"
[[palette.pins]]
profile = "  coder  "
model = " neon "
harness = " agy "
effort = " high "

[[palette.pins]]
profile = "   "

[[palette.pins]]
profile = "coder"
model = "   "

[[palette.pins]]
profile = "coder"
effort = "   "
"#,
    )
    .unwrap();

    let loaded = MachineConfig::load_from(&path, &dir.path().join("agents")).unwrap();
    assert_eq!(
        loaded.palette.pins(),
        &[CombinationKey::new(CombinationFields {
            profile: "coder".to_owned(),
            model: Some("neon".to_owned()),
            harness: Some("antigravity".to_owned()),
            effort: Some("high".to_owned()),
            ..CombinationFields::default()
        })
        .unwrap()]
    );
    assert_eq!(
        loaded.palette.invalid_pins(),
        &[
            PinNotice {
                index: 2,
                reason: "profile cannot be empty".to_owned(),
            },
            PinNotice {
                index: 3,
                reason: "`model` cannot be empty".to_owned(),
            },
            PinNotice {
                index: 4,
                reason: "`effort` cannot be empty".to_owned(),
            },
        ]
    );

    let legacy_json: CombinationKey =
        serde_json::from_str(r#"{"profile":" coder ","model":" neon "}"#).unwrap();
    assert_eq!(legacy_json.profile(), " coder ");
    assert_eq!(legacy_json.model(), Some(" neon "));
}

#[test]
fn prompt_history_defaults_true_and_round_trips() {
    let default = PaletteConfig::default();
    assert!(default.prompt_history);

    let parsed_empty: PaletteConfig = toml::from_str("").expect("parse empty palette table");
    assert_eq!(parsed_empty, default);

    let serialized_default = toml::to_string(&default).expect("serialize default palette");
    assert!(serialized_default.contains("prompt_history = true"));
    assert_eq!(
        toml::from_str::<PaletteConfig>(&serialized_default).expect("round-trip default"),
        default
    );

    let serialized_default_machine =
        toml::to_string(&MachineConfig::default()).expect("serialize default machine config");
    assert!(serialized_default_machine.contains("prompt_history = true"));

    let parsed_off: PaletteConfig =
        toml::from_str("prompt_history = false\n").expect("parse prompt_history = false");
    assert!(!parsed_off.prompt_history);
    let serialized_off = toml::to_string(&parsed_off).expect("serialize prompt_history = false");
    assert!(serialized_off.contains("prompt_history = false"));
    assert_eq!(
        toml::from_str::<PaletteConfig>(&serialized_off)
            .expect("round-trip prompt_history = false"),
        parsed_off
    );

    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("config.toml");
    std::fs::write(&path, "[palette]\nprompt_history = false\n").unwrap();
    let loaded = MachineConfig::load_from(&path, &dir.path().join("agents")).unwrap();
    assert!(!loaded.palette.prompt_history);
    assert!(loaded.notices.unknown_keys.is_empty());
    let serialized_machine = toml::to_string(&loaded).expect("serialize machine config");
    assert!(serialized_machine.contains("prompt_history = false"));
}

#[test]
fn config_editor_sets_gets_and_unsets_palette_prompt_history() {
    let dir = tempfile::tempdir().unwrap();
    let editor = crate::config::ConfigEditor::for_home(dir.path());

    assert_eq!(
        editor
            .get(Some("palette.prompt_history"))
            .expect("get default palette.prompt_history"),
        toml::Value::Boolean(true)
    );

    let set_false = editor
        .set("palette.prompt_history", "false")
        .expect("set palette.prompt_history false");
    assert!(set_false.contains("was true, the default"), "{set_false}");
    assert_eq!(
        editor
            .get(Some("palette.prompt_history"))
            .expect("get palette.prompt_history false"),
        toml::Value::Boolean(false)
    );

    let set_true = editor
        .set("palette.prompt_history", "true")
        .expect("set palette.prompt_history true");
    assert!(set_true.contains("was false"), "{set_true}");
    assert_eq!(
        editor
            .get(Some("palette.prompt_history"))
            .expect("get palette.prompt_history true"),
        toml::Value::Boolean(true)
    );

    let unset = editor
        .unset("palette.prompt_history")
        .expect("unset palette.prompt_history");
    assert!(unset.contains("default true"), "{unset}");
    assert_eq!(
        editor
            .get(Some("palette.prompt_history"))
            .expect("get palette.prompt_history after unset"),
        toml::Value::Boolean(true)
    );
    let reloaded =
        MachineConfig::load_from(editor.files().core_path(), editor.files().agents_home()).unwrap();
    assert!(reloaded.palette.prompt_history);

    let minimal_dir = tempfile::tempdir().unwrap();
    let minimal_path = minimal_dir.path().join("config.toml");
    std::fs::write(&minimal_path, "[sidebar]\nspend_window = \"today\"\n").unwrap();
    let minimal_editor = crate::config::ConfigEditor::for_home(minimal_dir.path());
    minimal_editor
        .set("sidebar.spend_window", "24h")
        .expect("edit unrelated key");
    let written = std::fs::read_to_string(&minimal_path).unwrap();
    assert!(!written.contains("[palette]"), "{written}");
}
