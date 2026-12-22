use std::borrow::Cow;

use super::*;

#[derive(serde::Deserialize)]
struct Wrap {
    #[serde(default)]
    models: ModelsConfig,
}

fn parse(text: &str) -> Result<ModelsConfig, String> {
    toml::from_str::<Wrap>(text)
        .map(|wrap| wrap.models)
        .map_err(|err| err.to_string())
}

#[test]
fn parses_table_entries_and_rejects_old_string_form() {
    let models = parse(
        r#"
[models.antigravity]
xenon = { id = "gemini-xenon", tier = "junior", effort = "high", max-effort = "xhigh" }
argon = { tier = "principal" }

[models.opencode]
"deepseek-v4.1-flash" = { tier = "junior" }
"#,
    )
    .expect("valid entries parse");

    let xenon = models.user_entry("antigravity", "xenon").unwrap();
    assert_eq!(xenon.id.as_deref(), Some("gemini-xenon"));
    assert_eq!(xenon.tier, Some(ModelTier::Junior));
    assert_eq!(xenon.effort, Some(EffortSetting::Level("high".to_owned())));
    assert_eq!(xenon.max_effort.as_deref(), Some("xhigh"));
    assert_eq!(
        xenon.written_fields(),
        vec!["id", "tier", "effort", "max-effort"]
    );

    let deepseek = models
        .user_entry("opencode", "deepseek-v4.1-flash")
        .unwrap();
    assert_eq!(deepseek.id, None);
    assert_eq!(deepseek.tier, Some(ModelTier::Junior));

    let err = parse("[models.codex]\nsol = \"gpt-6.1-sol\"\n").unwrap_err();
    assert!(err.contains("models.codex.sol"), "err: {err}");
    assert!(err.contains("sol = { id = \"gpt-6.1-sol\" }"), "err: {err}");
    assert!(err.contains("[models.codex]"), "err: {err}");

    let dotted_err =
        parse("[models.opencode]\n\"deepseek-v4.1-flash\" = \"ds-4.1\"\n").unwrap_err();
    assert!(
        dotted_err.contains("\"deepseek-v4.1-flash\" = { id = \"ds-4.1\" }"),
        "err: {dotted_err}"
    );
}

#[test]
fn rejects_unknown_fields_unknown_kinds_empty_names_and_bad_values() {
    let err = parse("[models.codex]\nsol = { bogus = \"x\" }\n").unwrap_err();
    assert!(err.contains("bogus"), "err: {err}");
    for field in ["id", "tier", "effort", "max-effort"] {
        assert!(err.contains(field), "missing {field} in err: {err}");
    }

    let err = parse("[models.unknown-provider]\nxenon = { id = \"x\" }\n").unwrap_err();
    assert!(err.contains("unknown-provider"), "err: {err}");

    let err = parse("[models.agy]\nxenon = { id = \"gemini-xenon\" }\n").unwrap_err();
    assert!(err.contains("models.agy"), "err: {err}");
    assert!(err.contains("antigravity"), "err: {err}");

    let err = parse("[models.codex]\n\"\" = { id = \"gpt-6.1-sol\" }\n").unwrap_err();
    assert!(err.contains("models.codex"), "err: {err}");

    let err = parse("[models.codex]\nsol = { id = \"\" }\n").unwrap_err();
    assert!(err.contains("models.codex.sol.id"), "err: {err}");

    let err = parse("[models.codex]\nsol = { id = \"astra\" }\n").unwrap_err();
    assert!(err.contains("models.codex.sol.id"), "err: {err}");
    assert!(err.contains("astra"), "err: {err}");

    let err = parse("[models.antigravity]\nxenon = { effort = true }\n").unwrap_err();
    assert!(err.contains("false"), "err: {err}");

    let err = parse("[models.claude]\nbeta = [\"my-beta\", \"principal\", false]\n").unwrap_err();
    assert!(err.contains("models.claude.beta"), "err: {err}");

    for reserved in [
        "inherit",
        "intern",
        "junior",
        "senior",
        "principal",
        "senior[1m]",
    ] {
        let err = parse(&format!(
            "[models.claude]\n\"{reserved}\" = {{ effort = \"low\" }}\n"
        ))
        .unwrap_err();
        assert!(err.contains("models.claude."), "err: {err}");
    }
}

#[test]
fn allows_non_redirecting_ids_and_rejects_redirecting_or_variant_aliases() {
    let non_redirect_ok = parse(
        "[models.claude]\nquick = { id = \"opus\", effort = \"low\" }\nopus = { effort = \"high\" }\n",
    );
    assert!(
        non_redirect_ok.is_ok(),
        "unexpected err: {non_redirect_ok:?}"
    );
    let self_variant_ok = parse("[models.claude]\nopus = { id = \"opus[1m]\" }\n");
    assert!(
        self_variant_ok.is_ok(),
        "unexpected err: {self_variant_ok:?}"
    );

    let err =
        parse("[models.claude]\nzed = { id = \"claude-zed-1\" }\nfast = { id = \"zed[x]\" }\n")
            .unwrap_err();
    assert!(err.contains("models.claude.fast.id"), "err: {err}");

    let err = parse("[models.codex]\nfast = { id = \"astra[x]\" }\n").unwrap_err();
    assert!(err.contains("models.codex.fast.id"), "err: {err}");
}

#[test]
fn validates_effort_values_no_effort_and_max_effort_conflicts() {
    let hermes = parse("[models.hermes]\nxenon = { effort = \"none\" }\n").unwrap();
    assert_eq!(hermes.effort_default("hermes", Some("xenon")), Some("none"));
    assert!(hermes.takes_effort("hermes", Some("xenon")));

    let off = parse("[models.claude]\nopus = { effort = false }\n").unwrap();
    assert!(!off.takes_effort("claude", Some("opus")));
    assert_eq!(off.effort_default("claude", Some("opus")), None);
    assert_eq!(off.effort_ceiling("claude", Some("opus")), None);

    let agy_off = parse("[models.antigravity]\nneon = { effort = false }\n").unwrap();
    assert!(!agy_off.takes_effort("antigravity", Some("neon")));
    assert_eq!(agy_off.effort_default("antigravity", Some("neon")), None);
    assert_eq!(agy_off.effort_ceiling("antigravity", Some("neon")), None);

    let err = parse("[models.antigravity]\nxenon = { effort = \"max\" }\n").unwrap_err();
    assert!(
        err.contains("models.antigravity.xenon.effort"),
        "err: {err}"
    );
    assert!(err.contains("xhigh"), "err: {err}");

    let err = parse("[models.claude]\nnova = { effort = \"turbo\" }\n").unwrap_err();
    assert!(err.contains("models.claude.nova.effort"), "err: {err}");
    assert!(err.contains("ultra"), "err: {err}");

    let err = parse("[models.claude]\nnova = { max-effort = \"turbo\" }\n").unwrap_err();
    assert!(err.contains("models.claude.nova.max-effort"), "err: {err}");

    let err =
        parse("[models.claude]\nnova = { effort = false, max-effort = \"high\" }\n").unwrap_err();
    assert!(err.contains("models.claude.nova"), "err: {err}");
    assert!(err.contains("max-effort"), "err: {err}");

    let err =
        parse("[models.antigravity]\ngemini-pro-orchestrator-neon = { max-effort = \"high\" }\n")
            .unwrap_err();
    assert!(
        err.contains("models.antigravity.gemini-pro-orchestrator-neon"),
        "err: {err}"
    );
    assert!(err.contains("max-effort"), "err: {err}");

    let reenabled = parse(
        "[models.antigravity]\ngemini-pro-orchestrator-neon = { effort = \"high\", max-effort = \"high\" }\n",
    )
    .unwrap();
    assert!(reenabled.takes_effort("antigravity", Some("gemini-pro-orchestrator-neon")));
    assert_eq!(
        reenabled.effort_default("antigravity", Some("gemini-pro-orchestrator-neon")),
        Some("high")
    );

    let err = parse("[models.claude]\nalpha = { effort = \"xhigh\", max-effort = \"medium\" }\n")
        .unwrap_err();
    assert!(err.contains("models.claude.alpha"), "err: {err}");
    assert!(err.contains("xhigh"), "err: {err}");
    assert!(err.contains("medium"), "err: {err}");

    let capped_builtin = parse("[models.antigravity]\nargon = { effort = \"xhigh\" }\n").unwrap();
    assert_eq!(
        capped_builtin.effort_default("antigravity", Some("argon")),
        Some("high")
    );
    assert_eq!(
        capped_builtin
            .effective_model(&TierConfig::default(), "antigravity", "argon")
            .unwrap()
            .effort,
        Some(EffortSetting::Level("high".to_owned()))
    );
}

#[test]
fn rejects_effort_and_max_effort_on_kinds_that_take_none() {
    for kind in ["amp", "kimi", "droid"] {
        let err = parse(&format!("[models.{kind}]\nmy = {{ effort = \"high\" }}\n")).unwrap_err();
        assert!(
            err.contains(&format!("models.{kind}.my.effort")),
            "err: {err}"
        );
        let err = parse(&format!(
            "[models.{kind}]\nmy = {{ max-effort = \"high\" }}\n"
        ))
        .unwrap_err();
        assert!(
            err.contains(&format!("models.{kind}.my.max-effort")),
            "err: {err}"
        );
        assert!(parse(&format!("[models.{kind}]\nmy = {{ effort = false }}\n")).is_ok());
    }
    assert!(
        parse("[models.opencode]\nmy = { effort = \"high\", max-effort = \"xhigh\" }\n").is_ok()
    );
}

#[test]
fn settled_check_5_ownership_collisions_and_inference_order() {
    let models = parse(
        r#"
[models.antigravity]
xenon = { id = "custom-xenon-v1" }
"claude-sonnet-4-6" = { effort = "high" }

[models.claude]
nova = { id = "claude-nova-6" }

[models.opencode]
opus = { id = "anthropic/claude-opus-4-6" }
xenon = { id = "google/gemini-xenon" }
"deepseek-v4.1-flash" = { tier = "junior" }
shared-multi = { tier = "junior" }

[models.pi]
shared-multi = { tier = "junior" }
"#,
    )
    .expect("valid cross-provider setup");

    assert_eq!(models.infer_kind("xenon"), Some("antigravity"));
    assert_eq!(models.infer_kind("xenon[1m]"), Some("antigravity"));
    assert_eq!(models.infer_kind("custom-xenon-v1"), Some("antigravity"));
    assert_eq!(
        models.infer_kind("custom-xenon-v1[1m]"),
        Some("antigravity")
    );
    assert_eq!(models.infer_kind("nova"), Some("claude"));
    assert_eq!(models.infer_kind("nova[1m]"), Some("claude"));
    assert_eq!(models.infer_kind("opus"), Some("claude"));
    assert_eq!(models.infer_kind("opus[1m]"), Some("claude"));
    assert_eq!(models.infer_kind("claude-sonnet-4-6"), Some("claude"));
    assert_eq!(models.infer_kind("deepseek-v4.1-flash"), Some("opencode"));
    assert_eq!(
        models.infer_kind("deepseek-v4.1-flash[1m]"),
        Some("opencode")
    );
    assert_eq!(models.infer_kind("shared-multi"), None);

    for pi_entry in [
        "shared = { id = \"shared\" }",
        "\"shared[x]\" = { id = \"shared[x]\" }",
    ] {
        let both = parse(&format!(
            "[models.pi]\n{pi_entry}\n[models.opencode]\nshared = {{ id = \"vendor/shared\" }}\n"
        ))
        .unwrap();
        for spelling in ["shared", "shared[x]"] {
            assert_eq!(both.infer_kind(spelling), None, "{pi_entry}: {spelling}");
        }
        assert_eq!(both.infer_kind("vendor/shared"), Some("opencode"));
    }

    let err = parse("[models.claude]\nsol = { id = \"claude-sol-1\" }\n").unwrap_err();
    assert!(err.contains("claude"), "err: {err}");
    assert!(err.contains("codex"), "err: {err}");
    assert!(err.contains("another name"), "err: {err}");
    assert!(err.contains("[models.codex]"), "err: {err}");

    let err = parse("[models.claude]\n\"gemini-xenon\" = { id = \"claude-x\" }\n").unwrap_err();
    assert!(err.contains("claude"), "err: {err}");
    assert!(err.contains("antigravity"), "err: {err}");
    assert!(err.contains("another name"), "err: {err}");
    assert!(err.contains("[models.antigravity]"), "err: {err}");

    let err = parse(
        "[models.claude]\nxenon = { id = \"claude-x\" }\n[models.codex]\nxenon = { id = \"gpt-x\" }\n",
    )
    .unwrap_err();
    assert!(err.contains("claude"), "err: {err}");
    assert!(err.contains("codex"), "err: {err}");
    assert!(err.contains("rename one"), "err: {err}");
    assert!(!err.contains("multi-provider"), "err: {err}");

    let err =
        parse("[models.antigravity]\n\"gemini-4-neon\" = { effort = \"low\" }\n").unwrap_err();
    assert!(err.contains("neon"), "err: {err}");
    assert!(err.contains("gemini-4-neon"), "err: {err}");

    let id_does_not_steal =
        parse("[models.opencode]\nalias-opus = { id = \"claude-opus-4-6\" }\n").unwrap();
    assert_eq!(id_does_not_steal.infer_kind("alias-opus"), Some("opencode"));
    assert_eq!(
        id_does_not_steal.infer_kind("claude-opus-4-6"),
        Some("claude")
    );

    let variant_only =
        parse("[models.antigravity]\n\"zeon[x]\" = { id = \"custom-zeon[x]\" }\n").unwrap();
    for spelling in ["zeon[x]", "zeon", "zeon[y]", "custom-zeon[x]"] {
        assert_eq!(
            variant_only.infer_kind(spelling),
            Some("antigravity"),
            "{spelling}"
        );
    }

    let err = parse(
        "[models.claude]\nzeon = { id = \"claude-z\" }\n[models.codex]\n\"zeon[x]\" = { id = \"gpt-z\" }\n",
    )
    .unwrap_err();
    assert!(
        err.contains("claude") && err.contains("codex"),
        "err: {err}"
    );

    let multi_variant = parse(
        "[models.claude]\nzeon = { id = \"claude-z\" }\n[models.opencode]\n\"zeon[x]\" = { id = \"anthropic/z\" }\n",
    )
    .unwrap();
    assert_eq!(multi_variant.infer_kind("zeon[x]"), Some("claude"));
}

#[test]
fn resolves_user_ids_preserving_variant_suffixes() {
    let models = parse(
        r#"
[models.claude]
nova = { id = "claude-nova-6" }
opus = { effort = "high" }

[models.opencode]
"deepseek-v4.1-flash" = { tier = "junior" }
"#,
    )
    .unwrap();

    assert_eq!(
        models.resolve_id("claude", "nova"),
        Some(Cow::Borrowed("claude-nova-6"))
    );
    assert_eq!(
        models.resolve_id("claude", "nova[1m]"),
        Some(Cow::Owned("claude-nova-6[1m]".to_owned()))
    );
    assert_eq!(
        models.resolve_id("claude", "nova[1m][fast]"),
        Some(Cow::Owned("claude-nova-6[1m][fast]".to_owned()))
    );
    assert_eq!(models.resolve_id("claude", "opus"), None);
    assert_eq!(models.resolve_id("claude", "opus[1m]"), None);
    assert_eq!(models.resolve_id("opencode", "deepseek-v4.1-flash"), None);

    let suffixed = parse("[models.claude]\nopus = { id = \"claude-opus-4-6[1m]\" }\n").unwrap();
    assert_eq!(
        suffixed.resolve_id("claude", "opus"),
        Some(Cow::Borrowed("claude-opus-4-6[1m]"))
    );
    assert_eq!(
        suffixed.resolve_id("claude", "opus[1m]"),
        Some(Cow::Borrowed("claude-opus-4-6[1m]"))
    );
    assert_eq!(
        suffixed.resolve_id("claude", "opus[1m][fast]"),
        Some(Cow::Owned("claude-opus-4-6[1m][fast]".to_owned()))
    );

    let two_suffixes =
        parse("[models.claude]\nnova = { id = \"claude-nova[fast][1m]\" }\n").unwrap();
    for (model, id) in [
        ("nova[1m]", "claude-nova[fast][1m]"),
        ("nova[fast][1m]", "claude-nova[fast][1m]"),
        ("nova[1m][x]", "claude-nova[fast][1m][x]"),
        ("nova[x]", "claude-nova[fast][1m][x]"),
    ] {
        assert_eq!(
            two_suffixes.resolve_id("claude", model).as_deref(),
            Some(id),
            "{model}"
        );
    }
}

#[test]
fn variant_entry_keeps_the_base_fields_it_leaves_out() {
    let base = "opus = { id = \"claude-opus-5-5\", effort = \"medium\", max-effort = \"high\" }\nnova = { effort = false }\n";
    let level = |level: &str| Some(EffortSetting::Level(level.to_owned()));
    for (entry, id, tier, effort, max_effort) in [
        (
            "\"opus[1m]\" = { tier = \"principal\" }",
            Some("claude-opus-5-5[1m]"),
            Some(ModelTier::Principal),
            level("medium"),
            Some("high"),
        ),
        (
            "\"opus[1m]\" = { effort = \"low\" }",
            Some("claude-opus-5-5[1m]"),
            Some(ModelTier::Senior),
            level("low"),
            Some("high"),
        ),
        (
            "\"opus[1m]\" = { effort = \"max\" }",
            Some("claude-opus-5-5[1m]"),
            Some(ModelTier::Senior),
            level("high"),
            Some("high"),
        ),
        (
            "\"opus[1m]\" = { max-effort = \"low\" }",
            Some("claude-opus-5-5[1m]"),
            Some(ModelTier::Senior),
            level("low"),
            Some("low"),
        ),
        (
            "\"opus[1m]\" = { id = \"claude-opus-wide\" }",
            Some("claude-opus-wide"),
            Some(ModelTier::Senior),
            level("medium"),
            Some("high"),
        ),
        (
            "\"opus[1m]\" = { effort = \"low\" }\n\"opus[1m][fast]\" = { tier = \"junior\" }",
            Some("claude-opus-5-5[1m][fast]"),
            Some(ModelTier::Junior),
            level("low"),
            Some("high"),
        ),
        (
            "\"nova[1m]\" = { tier = \"junior\" }",
            None,
            Some(ModelTier::Junior),
            Some(EffortSetting::None),
            None,
        ),
    ] {
        let models = parse(&format!("[models.claude]\n{base}{entry}\n")).unwrap();
        let tiers = TierConfig::default();
        let name = models
            .user_entries()
            .map(|(_, name, _)| name)
            .filter(|name| name.contains('['))
            .last()
            .unwrap();
        let printed = models.effective_model(&tiers, "claude", name).unwrap();
        assert_eq!(
            (
                printed.id.as_deref(),
                printed.tier,
                printed.effort.clone(),
                printed.max_effort.as_deref()
            ),
            (id, tier, effort, max_effort),
            "{entry}"
        );
        assert_eq!(models.resolve_id("claude", name).as_deref(), id, "{entry}");

        let printout = |models: &ModelsConfig| {
            format_effective_models(&[(
                "claude",
                models.effective_models_for_kind(&tiers, "claude"),
            )])
        };
        let pasted = parse(&printout(&models)).unwrap();
        let without_marks = |text: String| -> Vec<String> {
            text.lines()
                .map(|line| line.split("  #").next().unwrap().to_owned())
                .collect()
        };
        assert_eq!(
            without_marks(printout(&pasted)),
            without_marks(printout(&models)),
            "{entry}"
        );
    }

    let by_id = parse(&format!(
        "[models.claude]\n{base}\"opus[1m]\" = {{ id = \"claude-opus-wide\" }}\n"
    ))
    .unwrap();
    assert_eq!(
        by_id.effort_default("claude", Some("claude-opus-wide")),
        Some("medium")
    );
    assert_eq!(
        by_id.effort_ceiling("claude", Some("claude-opus-wide")),
        Some("high")
    );

    let err = parse(&format!(
        "[models.claude]\n{base}\"nova[1m]\" = {{ max-effort = \"high\" }}\n"
    ))
    .unwrap_err();
    assert!(err.contains("without setting `effort`"), "err: {err}");
    parse(
        "[models.antigravity]\ngemini-pro-orchestrator = { effort = \"high\" }\n\"gemini-pro-orchestrator[x]\" = { max-effort = \"medium\" }\n",
    )
    .unwrap();
}

#[test]
fn unlisted_id_keeps_the_built_in_names_effort() {
    let models = parse("[models.claude]\nfable = { id = \"claude-fable-unlisted\" }\n").unwrap();
    assert_eq!(models.effort_default("claude", None), Some("xhigh"));
    assert_eq!(models.effort_default("claude", Some("fable")), Some("high"));
}

#[test]
fn effort_defaults_and_ceilings_follow_merged_precedence() {
    let models = parse(
        r#"
[models.antigravity]
xenon = { id = "gemini-xenon", effort = "low", max-effort = "high" }
silent-xenon = { id = "gemini-silent-xenon", effort = false }
neon-lite = { id = "gemini-4-neon", effort = "low" }
pinned-neon = { id = "gemini-4-neon" }
neon = { id = "gemini-4-neon-preview" }
carbon = { max-effort = "high" }

[models.claude]
nova = { id = "claude-nova-6", max-effort = "high" }
fable = { id = "opus" }
"#,
    )
    .unwrap();

    assert_eq!(
        models.effort_default("antigravity", Some("xenon")),
        Some("low")
    );
    assert_eq!(
        models.effort_default("antigravity", Some("xenon[1m]")),
        Some("low")
    );
    assert_eq!(
        models.effort_ceiling("antigravity", Some("xenon")),
        Some("high")
    );
    assert_eq!(
        models.effort_default("antigravity", Some("gemini-xenon")),
        Some("low")
    );
    assert_eq!(
        models.effort_default("antigravity", Some("gemini-xenon[1m]")),
        Some("low")
    );
    assert_eq!(
        models.effort_ceiling("antigravity", Some("gemini-xenon")),
        Some("high")
    );
    assert!(!models.takes_effort("antigravity", Some("gemini-silent-xenon")));
    assert!(!models.takes_effort("antigravity", Some("gemini-silent-xenon[1m]")));
    assert_eq!(
        models.effort_default("antigravity", Some("gemini-silent-xenon")),
        None
    );
    assert_eq!(
        models.effort_default("antigravity", Some("neon-lite")),
        Some("low")
    );
    assert_eq!(
        models.effort_default("antigravity", Some("gemini-4-neon")),
        Some("high")
    );
    assert_eq!(
        models.effort_ceiling("antigravity", Some("gemini-4-neon")),
        Some("xhigh")
    );
    assert_eq!(
        models.effort_default("antigravity", Some("pinned-neon")),
        Some("high")
    );
    assert_eq!(
        models.effort_ceiling("antigravity", Some("pinned-neon")),
        Some("xhigh")
    );
    assert_eq!(
        models.effort_default("antigravity", Some("neon")),
        Some("high")
    );
    assert_eq!(
        models.effort_ceiling("antigravity", Some("carbon")),
        Some("high")
    );
    assert_eq!(models.effort_default("claude", Some("nova")), Some("high"));
    assert_eq!(models.effort_ceiling("claude", Some("nova")), Some("high"));
    assert_eq!(
        models.effort_default("claude", Some("fable")),
        Some("xhigh")
    );

    let unpasted = parse("[models.antigravity]\nxenon = { id = \"gemini-4-carbon\" }\n").unwrap();
    let pasted = parse(
        "[models.antigravity]\nxenon = { id = \"gemini-4-carbon\", tier = \"senior\", effort = \"high\", max-effort = \"high\" }\n",
    )
    .unwrap();
    let tiers = TierConfig::default();
    let a = unpasted
        .effective_model(&tiers, "antigravity", "xenon")
        .unwrap();
    let b = pasted
        .effective_model(&tiers, "antigravity", "xenon")
        .unwrap();
    assert_eq!(
        (a.id, a.tier, a.effort, a.max_effort),
        (b.id, b.tier, b.effort, b.max_effort)
    );
    assert_eq!(
        unpasted.effort_ceiling("antigravity", Some("xenon")),
        pasted.effort_ceiling("antigravity", Some("xenon"))
    );
    assert_eq!(
        unpasted.effort_default("antigravity", Some("xenon")),
        pasted.effort_default("antigravity", Some("xenon"))
    );

    let by_builtin_id = parse(
        r#"
[models.antigravity]
argon = { effort = "low", max-effort = "medium" }
neon = { effort = false }

[models.codex]
sol = { effort = "low" }
"#,
    )
    .unwrap();
    assert_eq!(
        by_builtin_id.effort_default("antigravity", Some("gemini-4-argon")),
        Some("low")
    );
    assert_eq!(
        by_builtin_id.effort_default("antigravity", Some("gemini-4-argon[1m]")),
        Some("low")
    );
    assert_eq!(
        by_builtin_id.effort_ceiling("antigravity", Some("gemini-4-argon")),
        Some("medium")
    );
    assert!(!by_builtin_id.takes_effort("antigravity", Some("gemini-4-neon")));
    assert!(!by_builtin_id.takes_effort("antigravity", Some("gemini-4-neon[1m]")));
    assert_eq!(
        by_builtin_id.effort_default("antigravity", Some("gemini-4-neon")),
        None
    );
    assert_eq!(
        by_builtin_id.effort_default("codex", Some("gpt-6-sol")),
        Some("low")
    );
    assert_eq!(
        by_builtin_id.effort_default("codex", Some("gpt-6-sol[1m]")),
        Some("low")
    );
}

#[test]
fn foreign_id_on_builtin_uses_its_own_prefix_ceiling() {
    let models = parse("[models.antigravity]\nhelium = { id = \"claude-sonnet-4-6\" }\n").unwrap();
    assert_eq!(
        models.effort_ceiling("antigravity", Some("helium")),
        Some("high")
    );
    assert_eq!(
        models.effort_ceiling("antigravity", Some("claude-sonnet-4-6")),
        Some("high")
    );
}

#[test]
fn validates_written_tier_against_tier_lists() {
    let tiers = TierConfig::default();

    let clash_default = parse("[models.claude]\nopus = { tier = \"principal\" }\n").unwrap();
    let err = clash_default.validate_against_tiers(&tiers).unwrap_err();
    assert!(err.contains("models.claude.opus.tier"), "err: {err}");
    assert!(err.contains("tiers.senior"), "err: {err}");

    let matching_default = parse("[models.claude]\nopus = { tier = \"senior\" }\n").unwrap();
    assert!(matching_default.validate_against_tiers(&tiers).is_ok());

    let opencode_opus =
        parse("[models.opencode]\nopus = { id = \"anthropic/opus\", tier = \"principal\" }\n")
            .unwrap();
    assert!(opencode_opus.validate_against_tiers(&tiers).is_ok());

    let id_row_tiers: TierConfig =
        toml::from_str("junior = [\"gemini-4-argon\"]\n").expect("valid tiers");
    let by_name_only = parse("[models.antigravity]\nargon = { tier = \"principal\" }\n").unwrap();
    assert!(by_name_only.validate_against_tiers(&id_row_tiers).is_ok());
    assert_eq!(
        ModelsConfig::default()
            .effective_model(&id_row_tiers, "antigravity", "argon")
            .unwrap()
            .tier,
        Some(ModelTier::Senior)
    );

    let name_row_tiers: TierConfig = toml::from_str("junior = [\"argon\"]\n").expect("valid tiers");
    let err = by_name_only
        .validate_against_tiers(&name_row_tiers)
        .unwrap_err();
    assert!(err.contains("models.antigravity.argon.tier"), "err: {err}");
    assert!(err.contains("tiers.junior"), "err: {err}");
}

#[test]
fn effective_models_merge_builtins_tiers_and_user_entries() {
    let tiers: TierConfig = toml::from_str("junior = [\"xenon\", \"sol\"]\n").unwrap();
    let models = parse(
        r#"
[models.antigravity]
argon = { tier = "principal" }
xenon = { id = "gemini-xenon", effort = "high" }
"#,
    )
    .unwrap();

    let agy = models.effective_models_for_kind(&tiers, "antigravity");
    let names: Vec<&str> = agy.iter().map(|m| m.name.as_str()).collect();
    assert_eq!(names[0], "helium");
    assert_eq!(names.last().copied(), Some("xenon"));

    let argon = agy.iter().find(|m| m.name == "argon").unwrap();
    assert_eq!(argon.id.as_deref(), Some("gemini-4-argon"));
    assert_eq!(argon.tier, Some(ModelTier::Principal));
    assert_eq!(argon.effort, Some(EffortSetting::Level("high".to_owned())));
    assert_eq!(argon.max_effort.as_deref(), Some("high"));
    assert!(argon.builtin);
    assert!(!argon.follows_family);
    assert_eq!(argon.written, vec!["tier"]);

    let xenon = agy.iter().find(|m| m.name == "xenon").unwrap();
    assert_eq!(xenon.id.as_deref(), Some("gemini-xenon"));
    assert_eq!(xenon.tier, Some(ModelTier::Junior));
    assert_eq!(xenon.effort, Some(EffortSetting::Level("high".to_owned())));
    assert_eq!(xenon.max_effort, None);
    assert!(!xenon.builtin);
    assert_eq!(xenon.written, vec!["id", "effort"]);

    let orch = agy
        .iter()
        .find(|m| m.name == "gemini-pro-orchestrator-neon")
        .unwrap();
    assert_eq!(orch.id, None);
    assert_eq!(orch.effort, Some(EffortSetting::None));
    assert_eq!(orch.max_effort, None);

    let codex_sol = models.effective_model(&tiers, "codex", "sol").unwrap();
    assert_eq!(codex_sol.id, None);
    assert!(codex_sol.follows_family);
    assert_eq!(codex_sol.tier, Some(ModelTier::Junior));
    assert_eq!(
        codex_sol.effort,
        Some(EffortSetting::Level("xhigh".to_owned()))
    );

    let claude_opus = models.effective_model(&tiers, "claude", "opus").unwrap();
    assert_eq!(claude_opus.id, None);
    assert!(!claude_opus.follows_family);
    assert_eq!(claude_opus.tier, Some(ModelTier::Senior));

    let id_only_builtin =
        parse("[models.antigravity]\nhydrogen = { id = \"gemini-4-carbon\" }\n").unwrap();
    assert_eq!(
        id_only_builtin
            .effective_model(&TierConfig::default(), "antigravity", "hydrogen")
            .unwrap()
            .tier,
        Some(ModelTier::Junior)
    );
}
