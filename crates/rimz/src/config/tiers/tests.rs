use super::*;

#[test]
fn tier_lists_accept_models_without_a_native_owner() {
    let parsed = toml::from_str::<TierConfig>("junior = ['deepseek-v4.1-flash', 'sol', 'sonnet']");
    assert!(parsed.is_ok(), "unowned models must load: {parsed:?}");
    let table = parsed.unwrap();
    let actual = ["opencode", "pi", "claude", "codex"].map(|family| {
        let pick = table
            .walk(
                ModelTier::Junior,
                &TierPreference {
                    family: Some(family.into()),
                    model: None,
                },
                None,
                |_| None,
                |_, _| None::<()>,
            )
            .unwrap();
        (pick.kind, pick.model)
    });
    assert_eq!(
        actual,
        [
            ("opencode".into(), "deepseek-v4.1-flash".into()),
            ("pi".into(), "deepseek-v4.1-flash".into()),
            ("claude".into(), "sonnet".into()),
            ("codex".into(), "sol".into()),
        ]
    );
}

#[test]
fn grok_entries_walk_to_the_grok_adapter() {
    let table: TierConfig = toml::from_str("junior = ['grok-4.7', 'sol']").unwrap();
    let actual = [None, Some("grok"), Some("codex")].map(|family| {
        let pick = table
            .walk(
                ModelTier::Junior,
                &TierPreference {
                    family: family.map(str::to_owned),
                    model: None,
                },
                None,
                |_| None,
                |_, _| None::<()>,
            )
            .unwrap();
        (pick.kind, pick.model)
    });
    assert_eq!(
        actual,
        [
            ("grok".into(), "grok-4.7".into()),
            ("grok".into(), "grok-4.7".into()),
            ("codex".into(), "sol".into()),
        ]
    );
}

#[test]
fn engine_pick_ignores_the_model_owners_exhaustion() {
    let table = TierConfig::default();
    let pick = table
        .walk(
            ModelTier::Senior,
            &TierPreference {
                family: Some("opencode".into()),
                model: None,
            },
            None,
            |_| None,
            |kind, _| (kind == "claude").then_some("exhausted"),
        )
        .unwrap();
    assert_eq!(
        (pick.kind.as_str(), pick.model.as_str()),
        ("opencode", "opus")
    );
}

#[test]
fn model_clients_keep_the_engine_and_judge_its_availability() {
    let table = TierConfig {
        routing: Routing::Fallback,
        rows: BTreeMap::from([(
            ModelTier::Junior,
            ["sol", "sonnet"].map(str::to_owned).to_vec(),
        )]),
        models: Default::default(),
    };
    let actual: Vec<_> = [
        (Some("opencode"), None),
        (Some("pi"), None),
        (Some("claude"), None),
        (Some("codex"), None),
        (None, None),
        (Some("opencode"), Some("sonnet")),
    ]
    .map(|(family, model)| {
        let mut checked = Vec::new();
        let pick = table.walk(
            ModelTier::Junior,
            &TierPreference {
                family: family.map(str::to_owned),
                model: model.map(str::to_owned),
            },
            None,
            |_| None,
            |kind, model| {
                checked.push((kind.to_owned(), model.to_owned()));
                (kind == "claude").then_some("Claude is exhausted")
            },
        );
        pick.map(|pick| (pick.kind, pick.model, checked))
            .map_err(|error| error.to_string())
    })
    .into();
    let expected = [
        ("opencode", "sol", vec![("opencode", "sol")]),
        ("pi", "sol", vec![("pi", "sol")]),
        ("codex", "sol", vec![("claude", "sonnet"), ("codex", "sol")]),
        ("codex", "sol", vec![("codex", "sol")]),
        ("codex", "sol", vec![("codex", "sol")]),
        ("opencode", "sonnet", vec![("opencode", "sonnet")]),
    ]
    .map(|(kind, model, checked)| {
        Ok((
            kind.to_owned(),
            model.to_owned(),
            checked
                .into_iter()
                .map(|(kind, model)| (kind.to_owned(), model.to_owned()))
                .collect(),
        ))
    });
    assert_eq!(actual, expected);
}

#[test]
fn walk_records_only_unbuildable_entries_ahead_of_the_pick() {
    for (routing, spent) in [
        (Routing::Fallback, false),
        (Routing::Fallback, true),
        (Routing::Off, true),
    ] {
        let table = TierConfig {
            routing,
            ..Default::default()
        };
        let pick = table
            .walk(
                ModelTier::Senior,
                &TierPreference::default(),
                None,
                |kind| (kind == "claude").then_some("drop the user-only skill"),
                |_, _| spent.then_some("spent"),
            )
            .unwrap();
        assert_eq!(pick.model, "astra");
        assert_eq!(
            pick.unbuildable,
            vec![agents::TierUnbuildable {
                model: "opus".into(),
                error: "drop the user-only skill".into(),
            }]
        );
        assert!(pick.skipped.is_empty());
        assert_eq!(
            pick.passes,
            if routing == Routing::Fallback && spent {
                vec![
                    TierWalkPass::Unbuildable {
                        model: "opus".into(),
                        error: "drop the user-only skill".into(),
                    },
                    TierWalkPass::Unbuildable {
                        model: "fable".into(),
                        error: "drop the user-only skill".into(),
                    },
                ]
            } else {
                vec![TierWalkPass::Unbuildable {
                    model: "opus".into(),
                    error: "drop the user-only skill".into(),
                }]
            }
        );
        let pick = table
            .walk(
                ModelTier::Senior,
                &TierPreference {
                    family: Some("codex".into()),
                    ..Default::default()
                },
                None,
                |kind| (kind == "claude").then_some("drop the user-only skill"),
                |_, _| spent.then_some("spent"),
            )
            .unwrap();
        assert_eq!(pick.model, "astra");
        assert!(
            pick.unbuildable.is_empty(),
            "later exclusions are not moves: {pick:?}"
        );
        assert_eq!(
            pick.passes,
            if routing == Routing::Fallback && spent {
                vec![
                    TierWalkPass::Unbuildable {
                        model: "opus".into(),
                        error: "drop the user-only skill".into(),
                    },
                    TierWalkPass::Unbuildable {
                        model: "fable".into(),
                        error: "drop the user-only skill".into(),
                    },
                ]
            } else {
                Vec::new()
            }
        );
    }
}

#[test]
fn exact_preference_leaves_the_remaining_entries_in_list_order() {
    let table: TierConfig =
        toml::from_str("junior = []\nsenior = ['astra', 'opus', 'sonnet']").unwrap();
    let preference = TierPreference {
        model: Some("opus".to_owned()),
        family: Some("claude".to_owned()),
    };
    let pick = table
        .walk(
            ModelTier::Senior,
            &preference,
            None,
            |_| None,
            |_, model| (model == "opus").then_some("spent"),
        )
        .unwrap();
    assert_eq!(pick.model, "astra");
}

#[test]
fn ordered_walk_uses_preference_eligibility_and_availability() {
    let table = TierConfig::default();
    for (tier, model, family, expected) in [
        (ModelTier::Senior, None, None, "opus"),
        (ModelTier::Senior, None, Some("codex"), "astra"),
        (ModelTier::Principal, None, Some("codex"), "fable"),
        (ModelTier::Junior, Some("sonnet"), Some("claude"), "sonnet"),
    ] {
        let preference = TierPreference {
            model: model.map(str::to_owned),
            family: family.map(str::to_owned),
        };
        let pick = table.walk(tier, &preference, None, |_| None, |_, _| None::<()>);
        assert!(pick.is_ok(), "walk must choose {expected}: {pick:?}");
        let pick = pick.unwrap();
        assert_eq!(pick.model, expected);
        assert!(pick.passes.is_empty());
    }
    let preference = TierPreference::default();
    let pick = table
        .walk(
            ModelTier::Senior,
            &preference,
            None,
            |kind| (kind != "codex").then_some("cannot build Claude"),
            |_, _| None::<()>,
        )
        .unwrap();
    assert_eq!(pick.model, "astra");
    assert_eq!(pick.used_tier, None);
    assert!(pick.skipped.is_empty());
    assert_eq!(
        pick.passes,
        vec![TierWalkPass::Unbuildable {
            model: "opus".into(),
            error: "cannot build Claude".into(),
        }]
    );
    let pick = table
        .walk(
            ModelTier::Senior,
            &preference,
            None,
            |_| None,
            |_, model| (model != "fable").then_some("spent"),
        )
        .unwrap();
    assert_eq!(pick.model, "fable");
    assert_eq!(pick.used_tier, Some(ModelTier::Principal));
    assert_eq!(pick.skipped.len(), 2);
    assert_eq!(
        pick.passes,
        vec![
            TierWalkPass::Unavailable {
                model: "opus".into(),
                reason: "spent",
            },
            TierWalkPass::Unavailable {
                model: "astra".into(),
                reason: "spent",
            },
        ]
    );
    let pick = table
        .walk(
            ModelTier::Senior,
            &preference,
            None,
            |_| None,
            |_, _| Some("spent"),
        )
        .unwrap();
    assert_eq!(pick.model, "opus");
    assert!(pick.skipped.is_empty());
    assert_eq!(
        pick.passes,
        vec![
            TierWalkPass::Unavailable {
                model: "astra".into(),
                reason: "spent",
            },
            TierWalkPass::Unavailable {
                model: "fable".into(),
                reason: "spent",
            },
        ]
    );
    assert!(
        table
            .walk(
                ModelTier::Senior,
                &preference,
                None,
                |_| Some("cannot build"),
                |_, _| None::<()>
            )
            .is_err()
    );
    let mut off = table;
    off.routing = Routing::Off;
    let pick = off
        .walk(
            ModelTier::Senior,
            &preference,
            None,
            |_| None,
            |_, _| Some("spent"),
        )
        .unwrap();
    assert_eq!(pick.model, "opus");
    assert!(pick.skipped.is_empty());
    assert!(pick.passes.is_empty());
}

#[test]
fn all_unavailable_walk_returns_full_trace_with_empty_skipped() {
    let table: TierConfig = toml::from_str(
        "junior = ['deepseek-v4.1-flash', 'sonnet', 'sol']\nsenior = ['opus', 'astra']\nprincipal = ['fable']",
    )
    .unwrap();
    let cap = agents::TierSkipReason::DailyCap {
        spend_usd: 12.into(),
        cap_usd: 10.into(),
        window: None,
    };
    let until: jiff::Timestamp = "2099-01-01T00:00:00Z".parse().unwrap();
    let pick = table
        .walk(
            ModelTier::Junior,
            &TierPreference::default(),
            None,
            |kind| (kind == "claude").then_some("claude needs skill"),
            |_, model| match model {
                "sol" => Some(agents::TierSkipReason::LoggedOut),
                "astra" => Some(agents::TierSkipReason::Exhausted { until: Some(until) }),
                _ => Some(cap.clone()),
            },
        )
        .unwrap();
    assert_eq!(pick.kind, "codex");
    assert_eq!(pick.model, "sol");
    assert_eq!(pick.used_tier, None);
    assert!(pick.skipped.is_empty());
    assert_eq!(
        pick.unbuildable,
        vec![agents::TierUnbuildable {
            model: "sonnet".into(),
            error: "claude needs skill".into(),
        }]
    );
    assert_eq!(
        pick.passes,
        vec![
            TierWalkPass::Unbuildable {
                model: "sonnet".into(),
                error: "claude needs skill".into(),
            },
            TierWalkPass::Unbuildable {
                model: "opus".into(),
                error: "claude needs skill".into(),
            },
            TierWalkPass::Unavailable {
                model: "astra".into(),
                reason: agents::TierSkipReason::Exhausted { until: Some(until) },
            },
            TierWalkPass::Unbuildable {
                model: "fable".into(),
                error: "claude needs skill".into(),
            },
        ]
    );

    let pinned = table
        .walk(
            ModelTier::Junior,
            &TierPreference::default(),
            Some(agents::resolve_harness("codex").unwrap()),
            |_| None,
            |_, model| match model {
                "sol" => Some(agents::TierSkipReason::LoggedOut),
                "astra" => Some(cap.clone()),
                _ => None,
            },
        )
        .unwrap();
    assert_eq!(pinned.kind, "codex");
    assert_eq!(pinned.model, "sol");
    assert!(pinned.skipped.is_empty());
    assert_eq!(
        pinned.passes,
        vec![TierWalkPass::Unavailable {
            model: "astra".into(),
            reason: cap,
        }]
    );
}

#[test]
fn tier_list_errors_name_the_setting_and_fix() {
    for (source, expected) in [
        (
            "[senior]\nclaude = {model = 'opus'}",
            vec!["senior", "senior = [\"opus\", \"astra\"]", "effort:"],
        ),
        (
            "principle = ['fable']",
            vec![
                "principle",
                "principal",
                "intern",
                "junior",
                "senior",
                "routing",
            ],
        ),
        ("routing = 'smart'", vec!["fallback", "off"]),
        ("senior = ['']", vec!["senior", "empty", "model"]),
        ("junior = ['opus']", vec!["junior", "senior"]),
        ("senior = ['opus', 'opus']", vec!["opus", "senior"]),
    ] {
        let result = toml::from_str::<TierConfig>(source);
        assert!(result.is_err(), "must refuse {source}");
        let message = result.unwrap_err().to_string();
        for fragment in expected {
            assert!(
                message.contains(fragment),
                "{source}: expected {fragment:?} in {message}"
            );
        }
    }
}

#[test]
fn ordered_tier_lists_replace_only_written_tiers() {
    let parsed =
        toml::from_str::<TierConfig>("senior = ['astra', 'opus']\nprincipal = []\nrouting = 'off'");
    assert!(parsed.is_ok(), "ordered tier lists must load: {parsed:?}");
    let table = toml::Value::try_from(parsed.unwrap()).unwrap();
    assert_eq!(table["senior"][0].as_str(), Some("astra"));
    assert_eq!(table["senior"][1].as_str(), Some("opus"));
    assert_eq!(table["principal"].as_array().unwrap().len(), 0);
    assert_eq!(table["junior"][0].as_str(), Some("sol"));
    assert_eq!(table["intern"][0].as_str(), Some("luna"));
    assert_eq!(table["routing"].as_str(), Some("off"));
}

#[test]
fn tier_walk_replaces_rows_and_never_descends() {
    let walk = |table: &TierConfig, tier, family: &str| {
        table.walk(
            tier,
            &TierPreference {
                model: None,
                family: Some(family.to_owned()),
            },
            None,
            |_| None,
            |_, _| None::<()>,
        )
    };
    let table: TierConfig = toml::from_str("senior = ['claude-future']\nprincipal = []").unwrap();
    let preferred = walk(&table, ModelTier::Senior, "claude").unwrap();
    assert_eq!(
        (&*preferred.kind, &*preferred.model),
        ("claude", "claude-future")
    );
    assert!(preferred.used_tier.is_none());
    let fallback = walk(&table, ModelTier::Senior, "codex").unwrap();
    assert_eq!(fallback.kind, "claude");
    assert!(fallback.used_tier.is_none());
    assert_eq!(
        walk(&table, ModelTier::Junior, "codex").unwrap().model,
        "sol"
    );
    assert!(walk(&table, ModelTier::Principal, "claude").is_err());
    let table: TierConfig =
        toml::from_str("intern = []\njunior = []\nsenior = []\nprincipal = ['astra']").unwrap();
    let up = walk(&table, ModelTier::Intern, "claude").unwrap();
    assert_eq!((up.kind.as_str(), up.model.as_str()), ("codex", "astra"));
    assert!(up.used_tier.is_some());
    let empty: TierConfig =
        toml::from_str("intern = []\njunior = []\nsenior = []\nprincipal = []").unwrap();
    assert!(walk(&empty, ModelTier::Intern, "codex").is_err());
}

#[test]
fn display_table_leaves_routing_entries_and_walk_unchanged() {
    let base: TierConfig = toml::from_str(
        "principal = ['fable']\nsenior = ['opus', 'astra']\njunior = ['sol', 'sonnet']\nintern = ['luna', 'haiku']",
    )
    .unwrap();
    let mut with_models = base.clone();
    with_models
        .attach_models(
            toml::from_str(
                r#"
[antigravity]
argon = { tier = "principal" }

[opencode]
"deepseek-v4.1-flash" = { tier = "junior" }
"#,
            )
            .unwrap(),
        )
        .unwrap();

    let base_entries: Vec<_> = base
        .entries(ModelTier::Intern)
        .map(|(tier, kind, model)| (tier, kind, model.to_owned()))
        .collect();
    let model_entries: Vec<_> = with_models
        .entries(ModelTier::Intern)
        .map(|(tier, kind, model)| (tier, kind, model.to_owned()))
        .collect();
    assert_eq!(model_entries, base_entries);

    for (kind, model) in [
        ("claude", "opus"),
        ("antigravity", "argon"),
        ("opencode", "deepseek-v4.1-flash"),
    ] {
        assert_eq!(
            with_models.tier_for_model(kind, model),
            base.tier_for_model(kind, model)
        );
    }

    for tier in [
        ModelTier::Intern,
        ModelTier::Junior,
        ModelTier::Senior,
        ModelTier::Principal,
    ] {
        for family in [None, Some("claude"), Some("codex"), Some("opencode")] {
            for exhausted in [None, Some("claude"), Some("codex")] {
                let pref = TierPreference {
                    model: None,
                    family: family.map(str::to_owned),
                };
                let expected = base
                    .walk(
                        tier,
                        &pref,
                        None,
                        |_| None,
                        |k, _| (Some(k) == exhausted).then_some("exhausted"),
                    )
                    .ok();
                let actual = with_models
                    .walk(
                        tier,
                        &pref,
                        None,
                        |_| None,
                        |k, _| (Some(k) == exhausted).then_some("exhausted"),
                    )
                    .ok();
                assert_eq!(
                    actual, expected,
                    "tier={tier} family={family:?} exhausted={exhausted:?}"
                );
            }
        }
    }
}

#[test]
fn display_table_is_refused_with_per_entry_model_replacements() {
    let default_toml = toml::to_string(&TierConfig::default()).unwrap();
    assert!(
        !default_toml.contains("display"),
        "default tiers must not emit display: {default_toml}"
    );
    let default_value = toml::Value::try_from(TierConfig::default()).unwrap();
    assert!(default_value.get("display").is_none());

    for (source, expected) in [
        (
            "[display]\nargon = 'principal'\n'deepseek-v4.1-flash' = 'junior'\n",
            vec![
                "tiers.display was removed",
                "under `[models.antigravity]` write `argon = { tier = \"principal\" }`",
                "under `[models.<kind>]` write `\"deepseek-v4.1-flash\" = { tier = \"junior\" }`",
            ],
        ),
        (
            "display = ['argon']",
            vec!["tiers.display was removed", "[models.<kind>]"],
        ),
        (
            "display = 'senior'",
            vec!["tiers.display was removed", "[models.<kind>]"],
        ),
        (
            "[display]\ngemini-4-neon = 'principal'\n",
            vec![
                "tiers.display was removed",
                "under `[models.antigravity]` write `neon = { tier = \"principal\" }`",
            ],
        ),
        (
            "[display]\nopus = 'principal'\n",
            vec!["tiers.display was removed", "drop", "tiers.senior"],
        ),
    ] {
        let result = toml::from_str::<TierConfig>(source);
        assert!(result.is_err(), "must refuse {source}");
        let message = result.unwrap_err().to_string();
        for fragment in expected {
            assert!(
                message.contains(fragment),
                "{source}: expected {fragment:?} in {message}"
            );
        }
    }
    let opus_display_err = toml::from_str::<TierConfig>("[display]\nopus = 'principal'\n")
        .unwrap_err()
        .to_string();
    assert!(
        !opus_display_err.contains("opus = { tier = \"principal\" }"),
        "{opus_display_err}"
    );
    let neon_id_display_err =
        toml::from_str::<TierConfig>("[display]\ngemini-4-neon = 'principal'\n")
            .unwrap_err()
            .to_string();
    assert!(
        !neon_id_display_err.contains("gemini-4-neon ="),
        "{neon_id_display_err}"
    );

    let unknown = toml::from_str::<TierConfig>("principle = ['fable']")
        .unwrap_err()
        .to_string();
    assert!(!unknown.contains("display"), "{unknown}");
}

#[test]
fn added_model_in_tier_list_infers_provider_for_walk_and_tier_lookup() {
    let mut table: TierConfig = toml::from_str("senior = ['xenon', 'opus']").unwrap();
    table
        .attach_models(
            toml::from_str("[antigravity]\nxenon = { id = 'gemini-xenon', effort = 'high' }\n")
                .unwrap(),
        )
        .unwrap();
    assert_eq!(
        table.tier_for_model("antigravity", "xenon"),
        Some(ModelTier::Senior)
    );
    let pick = table
        .walk(
            ModelTier::Senior,
            &TierPreference::default(),
            None,
            |_| None,
            |_, _| None::<&'static str>,
        )
        .unwrap();
    assert_eq!(
        (pick.kind.as_str(), pick.model.as_str()),
        ("antigravity", "xenon")
    );
}

#[test]
fn variant_entries_infer_family_from_base_and_stay_distinct_from_base() {
    let table: TierConfig = toml::from_str(
        "principal = ['fable']\nsenior = ['astra', 'opus[1m]', 'opus']\njunior = []\nintern = []",
    )
    .unwrap();

    assert_eq!(
        table.tier_for_model("claude", "opus[1m]"),
        Some(ModelTier::Senior)
    );
    assert_eq!(
        table.tier_for_model("claude", "opus"),
        Some(ModelTier::Senior)
    );
    assert_eq!(table.tier_for_model("claude", "opus[2m]"), None);
    assert_eq!(table.tier_for_model("codex", "opus[1m]"), None);

    let split: TierConfig = toml::from_str(
        "principal = ['opus[1m]']\nsenior = ['astra', 'opus']\njunior = []\nintern = []",
    )
    .unwrap();
    assert_eq!(
        split.tier_for_model("claude", "opus[1m]"),
        Some(ModelTier::Principal)
    );
    assert_eq!(
        split.tier_for_model("claude", "opus"),
        Some(ModelTier::Senior)
    );

    let entries: Vec<_> = split.entries(ModelTier::Senior).collect();
    assert_eq!(
        entries,
        [
            (ModelTier::Senior, Some("codex"), "astra"),
            (ModelTier::Senior, Some("claude"), "opus"),
            (ModelTier::Principal, Some("claude"), "opus[1m]"),
        ]
    );

    let unpinned = split
        .walk(
            ModelTier::Principal,
            &TierPreference::default(),
            None,
            |_| None,
            |_, _| None::<()>,
        )
        .unwrap();
    assert_eq!(
        (unpinned.kind.as_str(), unpinned.model.as_str()),
        ("claude", "opus[1m]")
    );

    let by_family = table
        .walk(
            ModelTier::Senior,
            &TierPreference {
                family: Some("claude".into()),
                model: None,
            },
            None,
            |_| None,
            |_, _| None::<()>,
        )
        .unwrap();
    assert_eq!(
        (by_family.kind.as_str(), by_family.model.as_str()),
        ("claude", "opus[1m]")
    );

    let prefer_base = table
        .walk(
            ModelTier::Senior,
            &TierPreference {
                family: Some("claude".into()),
                model: Some("opus".into()),
            },
            None,
            |_| None,
            |_, _| None::<()>,
        )
        .unwrap();
    assert_eq!(
        (prefer_base.kind.as_str(), prefer_base.model.as_str()),
        ("claude", "opus")
    );
}
