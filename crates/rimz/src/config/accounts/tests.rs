use super::*;

#[test]
fn narrow_accounts_match_full_lenient_config() {
    for core in [
        Some("[accounts.codex.work]\nhome = '/srv/work'\n"),
        Some("[harness]\nsmart_compact = 'off'\n"),
        Some("[accounts\n"),
        None,
    ] {
        let dir = tempfile::tempdir().unwrap();
        let core_path = dir.path().join("config.toml");
        if let Some(core) = core {
            std::fs::write(&core_path, core).unwrap();
        }
        let full = crate::config::MachineConfig::load_lenient_from(
            &core_path,
            &dir.path().join("agents"),
            &BTreeMap::new(),
        );
        AccountsConfig::with_lenient_from(&core_path, |accounts| {
            assert_eq!(accounts, &full.accounts, "core contents: {core:?}");
        });
    }
}

#[test]
fn account_month_caps_and_standalone_overrides_round_trip() {
    let parsed = toml::from_str::<AccountsConfig>(
        "[budget]\npi = '100/month'\n[claude.work]\nhistory = 'standalone'\nbudget = '25/day'\n[codex.work]\nhistory = 'standalone'\nbudget = '$30.50/month'\n",
    );
    assert!(
        parsed.is_ok(),
        "account day/month caps must parse: {parsed:?}"
    );
    let config = parsed.unwrap();
    assert_eq!(config.validate_budgets(), Ok(()));
    let value = toml::Value::try_from(&config).unwrap();
    assert_eq!(value["budget"]["pi"].as_str(), Some("100/month"));
    assert_eq!(value["claude"]["work"]["budget"].as_str(), Some("25/day"));
    assert_eq!(
        value["codex"]["work"]["budget"].as_str(),
        Some("30.50/month")
    );
    assert_eq!(
        toml::from_str::<AccountsConfig>(&toml::to_string(&config).unwrap()).unwrap(),
        config
    );
    assert_eq!("0/day".parse::<AccountCap>().unwrap().as_usd(), 0.0);
    assert!(
        matches!(
            "184467440737095516.16/day".parse::<AccountCap>(),
            Err(AccountCapParseError::TooLarge(_))
        ),
        "2^64 cents must fail as too large instead of saturating to u64::MAX"
    );
    assert!(
        matches!(
            "1e308/month".parse::<AccountCap>(),
            Err(AccountCapParseError::TooLarge(_))
        ),
        "cents overflow to infinity must fail as too large"
    );
    let too_small = "0.004/month"
        .parse::<AccountCap>()
        .expect_err("positive sub-cent account cap must not silently round down to 0");
    assert!(
        matches!(too_small, AccountCapParseError::TooSmall(_)),
        "expected TooSmall, got {too_small:?}"
    );
    assert!(
        too_small.to_string().contains("$0.01/day")
            && too_small.to_string().contains("$0.01/month"),
        "{too_small}"
    );
}

#[test]
fn shared_account_budget_refuses_with_pool_and_standalone_fix() {
    let root = tempfile::tempdir().unwrap();
    let path = root.path().join("config.toml");
    for window in ["day", "month"] {
        std::fs::write(
            &path,
            format!("[accounts.claude.work]\nbudget = '25/{window}'\n"),
        )
        .unwrap();
        let error = crate::config::MachineConfig::load_from(&path, root.path()).unwrap_err();
        let error = error.to_string();
        assert!(
            error.contains("accounts.claude.work.budget")
                && error.contains("history = \"standalone\"")
                && error.contains("claude@default")
                && error.contains("[accounts.budget].claude"),
            "{error}"
        );
    }
}

#[test]
fn account_labels_parse_and_unset_labels_stay_absent() {
    let parsed = toml::from_str::<AccountsConfig>("[codex.team]\nlabel = 'work'\n");
    assert!(parsed.is_ok(), "a string label must parse: {parsed:?}");
    assert_eq!(parsed.unwrap().codex["team"].label.as_deref(), Some("work"));
    let unset: AccountsConfig = toml::from_str("[codex.team]\n").unwrap();
    assert!(!toml::to_string(&unset).unwrap().contains("label"));
    assert!(toml::from_str::<AccountsConfig>("[codex.team]\nlabel = 5\n").is_err());
}

#[test]
fn account_labels_count_display_columns() {
    for label in ["x".repeat(32), "界".repeat(16), "e\u{301}".repeat(32)] {
        assert_eq!(NamedAccount::validate_label(&label), Ok(()), "{label}");
    }
    for label in ["x".repeat(33), "界".repeat(17)] {
        assert_eq!(
            NamedAccount::validate_label(&label),
            Err(AccountLabelError::TooLong),
            "{label}"
        );
    }
}

#[test]
fn account_labels_refuse_empty_values() {
    for label in ["", "\u{200b}", "\u{301}"] {
        assert_eq!(
            NamedAccount::validate_label(label),
            Err(AccountLabelError::Empty)
        );
    }
}

#[test]
fn account_labels_refuse_control_characters() {
    for label in ["\n", "\0", "wo\nrk", "wo\trk", "work\u{7f}"] {
        assert_eq!(
            NamedAccount::validate_label(label),
            Err(AccountLabelError::Control)
        );
    }
}

#[test]
fn account_labels_refuse_edge_whitespace() {
    for label in [" work", "work ", "\u{2003}work", "work\u{a0}"] {
        assert_eq!(
            NamedAccount::validate_label(label),
            Err(AccountLabelError::Whitespace)
        );
    }
    assert_eq!(NamedAccount::validate_label("work team"), Ok(()));
}

#[test]
fn usage_limit_keeps_cents_exactly() {
    let config: AccountsConfig = toml::from_str(
        r#"
        [usage_limit_usd]
        claude = 50.25
        codex = 12
        "#,
    )
    .unwrap();
    assert_eq!(config.usage_limit("claude"), Some(50.25));
    assert_eq!(config.usage_limit("codex"), Some(12.0));
}

#[test]
fn account_day_caps_parse_and_round_trip() {
    let config: AccountsConfig = toml::from_str(
        r#"
        [budget]
        claude = "100/day"
        codex = "$25.50/day"
        "#,
    )
    .expect("parse account budgets");
    assert_eq!(config.budget("claude").map(AccountCap::as_usd), Some(100.0));
    assert_eq!(config.budget("codex").map(AccountCap::as_usd), Some(25.5));
    let rendered = toml::to_string(&config).expect("serialize accounts");
    assert!(rendered.contains("claude = \"100/day\""), "{rendered}");
    assert!(
        toml::from_str::<AccountsConfig>("[budget]\nclaude = \"100\"")
            .unwrap_err()
            .to_string()
            .contains("must end in `/day`")
    );
}

#[test]
fn account_day_caps_require_wired_authoritative_spend() {
    for kind in ["claude", "codex", "opencode", "pi"] {
        let supported: AccountsConfig =
            toml::from_str(&format!("[budget]\n{kind} = \"100/day\"")).unwrap();
        assert_eq!(supported.validate_budgets(), Ok(()), "{kind}");
    }

    for kind in ["antigravity", "amp", "kimi"] {
        let unsupported: AccountsConfig =
            toml::from_str(&format!("[budget]\n{kind} = \"100/day\"")).unwrap();
        assert!(matches!(
            unsupported.validate_budgets(),
            Err(AccountBudgetConfigError::Unsupported { kind: rejected }) if rejected == kind
        ));
    }

    let unknown: AccountsConfig = toml::from_str("[budget]\nfuture = \"100/day\"").unwrap();
    assert!(matches!(
        unknown.validate_budgets(),
        Err(AccountBudgetConfigError::UnknownKind { kind }) if kind == "future"
    ));
}

#[test]
fn named_accounts_parse_beside_the_kind_keyed_tables() {
    let config: AccountsConfig = toml::from_str(
        r#"
        [budget]
        claude = "100/day"

        [use]
        codex = "personal"

        [usage_limit_usd]
        codex = 25

        [claude.work]
        home = "/srv/homes/work"

        [codex.personal]

        [pi.work]
        home = "/srv/pi/work"
        label = "Work seat"
        history = "standalone"

        [grok.work]
        home = "/srv/grok/work"
        label = "Grok work"
        "#,
    )
    .expect("parse named accounts");
    let claude = config.named(&AgentKind::new_unchecked("claude")).unwrap();
    assert_eq!(claude["work"].home, Some(PathBuf::from("/srv/homes/work")));
    let codex = config.named(&AgentKind::new_unchecked("codex")).unwrap();
    assert_eq!(codex["personal"].home, None);
    let pi = config.named(&AgentKind::new_unchecked("pi"));
    assert!(pi.is_some(), "Pi supports declared accounts");
    let pi = &pi.unwrap()["work"];
    assert_eq!(pi.home, Some(PathBuf::from("/srv/pi/work")));
    assert_eq!(pi.label.as_deref(), Some("Work seat"));
    assert_eq!(pi.history, AccountHistory::Standalone);
    let grok = config.named(&AgentKind::new_unchecked("grok"));
    assert!(grok.is_some(), "Grok supports declared accounts");
    let grok = &grok.unwrap()["work"];
    assert_eq!(grok.home, Some(PathBuf::from("/srv/grok/work")));
    assert_eq!(grok.label.as_deref(), Some("Grok work"));
    assert_eq!(grok.history, AccountHistory::Shared);
    assert_eq!(
        toml::from_str::<AccountsConfig>(&toml::to_string(&config).unwrap()).unwrap(),
        config,
    );
    assert!(config.named(&AgentKind::new_unchecked("kimi")).is_none());
    assert_eq!(config.budget("claude").map(AccountCap::as_usd), Some(100.0));
    let serialized = toml::Value::try_from(&config).unwrap();
    assert_eq!(
        serialized
            .get("use")
            .and_then(|v| v.get("codex"))
            .and_then(toml::Value::as_str),
        Some("personal")
    );
}

#[test]
fn machine_selection_allows_undeclared_names_at_strict_load() {
    let root = tempfile::tempdir().unwrap();
    let path = root.path().join("config.toml");
    std::fs::write(&path, "[accounts.use]\ncodex = \"missing\"\n").unwrap();
    let config = crate::config::MachineConfig::load_from(&path, root.path()).unwrap();
    let serialized = toml::Value::try_from(&config.accounts).unwrap();
    assert_eq!(
        serialized
            .get("use")
            .and_then(|v| v.get("codex"))
            .and_then(toml::Value::as_str),
        Some("missing")
    );
}

#[test]
fn named_account_refuses_an_unknown_field_and_a_bad_name() {
    let refused = ["claude", "pi", "grok"].map(|kind| {
        [
            toml::from_str::<AccountsConfig>(&format!("[{kind}.work]\npath = \"/srv/work\""))
                .is_err_and(|error| error.to_string().contains("unknown field")),
            toml::from_str::<AccountsConfig>(&format!("[{kind}.Work]\n")).is_err(),
        ]
    });
    assert_eq!(refused, [[true, true]; 3]);
}

#[test]
fn grok_effective_history_is_always_standalone_and_accepts_account_budgets() {
    for kind in ["claude", "codex", "pi", "antigravity"] {
        assert_eq!(
            AccountHistory::Shared.effective_for(&AgentKind::new_unchecked(kind)),
            AccountHistory::Shared,
            "{kind}"
        );
        assert_eq!(
            AccountHistory::Standalone.effective_for(&AgentKind::new_unchecked(kind)),
            AccountHistory::Standalone,
            "{kind}"
        );
    }
    for configured in [AccountHistory::Shared, AccountHistory::Standalone] {
        assert_eq!(
            configured.effective_for(&AgentKind::new_unchecked("grok")),
            AccountHistory::Standalone
        );
    }
    for history_line in ["", "history = \"shared\"\n", "history = \"standalone\"\n"] {
        let config: AccountsConfig =
            toml::from_str(&format!("[grok.work]\n{history_line}budget = \"25/day\"\n")).unwrap();
        assert_eq!(config.validate_budgets(), Ok(()), "{history_line:?}");
    }
}

#[test]
fn account_history_is_shared_unless_declared_standalone() {
    let config: AccountsConfig = toml::from_str(
        "[claude.work]\n[claude.solo]\nhistory = \"standalone\"\n[codex.team]\nhistory = \"shared\"\n",
    )
    .expect("parse account history");
    assert_eq!(config.claude["work"].history, AccountHistory::Shared);
    assert_eq!(config.claude["solo"].history, AccountHistory::Standalone);
    assert_eq!(config.codex["team"].history, AccountHistory::Shared);
    let rendered = toml::to_string(&config).expect("serialize accounts");
    assert_eq!(rendered.matches("history").count(), 1, "{rendered}");
    assert!(rendered.contains("history = \"standalone\""), "{rendered}");
}

#[test]
fn account_history_refuses_an_unknown_value_at_strict_load() {
    let root = tempfile::tempdir().unwrap();
    let path = root.path().join("config.toml");
    std::fs::write(&path, "[accounts.claude.work]\nhistory = \"mine\"\n").unwrap();
    let error = crate::config::MachineConfig::load_from(&path, root.path())
        .expect_err("an unknown history value");
    let error = format!("{:#}", anyhow::Error::from(error));
    assert!(
        error.contains("`shared`") && error.contains("`standalone`"),
        "{error}"
    );
}

#[test]
fn amp_usage_limit_remains_display_only_and_valid() {
    let config: AccountsConfig = toml::from_str("[usage_limit_usd]\namp = 20").unwrap();
    assert_eq!(config.validate_budgets(), Ok(()));
    assert_eq!(config.usage_limit("amp"), Some(20.0));
}

#[test]
fn plugin_declaring_a_spend_probe_is_account_budget_eligible() {
    let root = tempfile::tempdir().unwrap();
    let plugin = root.path().join("spendbot");
    std::fs::create_dir(&plugin).unwrap();
    std::fs::write(plugin.join("README.md"), "setup").unwrap();
    std::fs::write(plugin.join("spend"), "").unwrap();
    std::fs::write(
        plugin.join("agent.toml"),
        r#"protocol = 1
kind = "spendbot"
display-name = "Spend Bot"
process-names = ["spendbot"]
emits = ["session_start"]
setup-doc = "README.md"
[probes]
spend = ["./spend"]
"#,
    )
    .unwrap();
    let loaded = crate::agents::plugins::load_from_root(root.path());
    assert!(loaded.errors.is_empty(), "{:?}", loaded.errors);
    let definition = loaded.definitions[0].spec();
    assert!(definition.has_authoritative_account_spend());
    assert_eq!(
        validate_budget_descriptor("spendbot", Some(definition)),
        Ok(())
    );
}

#[test]
fn capacity_overrides_parse_valid_entries_and_ignore_each_invalid_kind_without_failing_load() {
    let root = tempfile::tempdir().unwrap();
    let path = root.path().join("config.toml");
    std::fs::write(
        &path,
        r#"
[accounts.use]
codex = "work"

[accounts.codex.work]
home = "/srv/work"

[accounts.capacity.codex]
team_standard = { units = 160, until = "2026-12-31" }
plus = { units = 200, until = 2027-01-15 }

[accounts.capacity.antigravity]
ultra = { units = 500 }
"#,
    )
    .unwrap();
    let loaded = crate::config::MachineConfig::load_from(&path, root.path()).unwrap();
    assert!(
        loaded.notices.unknown_keys.is_empty(),
        "{:?}",
        loaded.notices.unknown_keys
    );
    assert!(loaded.accounts.capacity_warnings().is_empty());
    let utc = jiff::tz::TimeZone::UTC;
    let now: jiff::Timestamp = "2026-06-01T00:00:00Z".parse().unwrap();
    assert_eq!(
        loaded
            .accounts
            .capacity
            .active_for("codex", "team_standard", now, &utc),
        Some(AccountCapacityOverride {
            units: 160,
            until: Some("2026-12-31".parse().unwrap()),
        })
    );
    assert_eq!(
        loaded
            .accounts
            .capacity
            .active_for("codex", "plus", now, &utc),
        Some(AccountCapacityOverride {
            units: 200,
            until: Some("2027-01-15".parse().unwrap()),
        })
    );
    assert_eq!(
        loaded
            .accounts
            .capacity
            .active_for("antigravity", "ultra", now, &utc),
        Some(AccountCapacityOverride {
            units: 500,
            until: None,
        })
    );

    let invalid_cases = [
        (
            "non-table capacity",
            "[accounts]\ncapacity = 'bad'\n",
            "accounts.capacity",
        ),
        (
            "unknown kind",
            "[accounts.capacity.nope]\npro = { units = 100 }\n",
            "accounts.capacity.nope",
        ),
        (
            "kind without table",
            "[accounts.capacity.copilot]\npro = { units = 100 }\n",
            "accounts.capacity.copilot",
        ),
        (
            "non-table kind entry",
            "[accounts.capacity]\ncodex = 160\n",
            "accounts.capacity.codex",
        ),
        (
            "unknown plan key",
            "[accounts.capacity.codex]\nbogus = { units = 160 }\n",
            "accounts.capacity.codex.bogus",
        ),
        (
            "non-table plan entry",
            "[accounts.capacity.codex]\nplus = 160\n",
            "accounts.capacity.codex.plus",
        ),
        (
            "missing units",
            "[accounts.capacity.codex]\nplus = { until = '2026-12-31' }\n",
            "accounts.capacity.codex.plus",
        ),
        (
            "zero units",
            "[accounts.capacity.codex]\nplus = { units = 0 }\n",
            "accounts.capacity.codex.plus.units",
        ),
        (
            "negative units",
            "[accounts.capacity.codex]\nplus = { units = -5 }\n",
            "accounts.capacity.codex.plus.units",
        ),
        (
            "wrong units type",
            "[accounts.capacity.codex]\nplus = { units = '160' }\n",
            "accounts.capacity.codex.plus.units",
        ),
        (
            "unparseable until",
            "[accounts.capacity.codex]\nplus = { units = 160, until = '2026-02-30' }\n",
            "accounts.capacity.codex.plus.until",
        ),
        (
            "datetime until instead of calendar date",
            "[accounts.capacity.codex]\nplus = { units = 160, until = 2026-12-31T00:00:00Z }\n",
            "accounts.capacity.codex.plus.until",
        ),
        (
            "unknown field in entry",
            "[accounts.capacity.codex]\nplus = { units = 160, extra = true }\n",
            "accounts.capacity.codex.plus",
        ),
    ];
    let mut results = Vec::new();
    for (name, snippet, expected_path) in invalid_cases {
        std::fs::write(
            &path,
            format!(
                "[accounts.use]\ncodex = 'work'\n[accounts.codex.work]\nhome = '/srv/work'\n{snippet}"
            ),
        )
        .unwrap();
        let loaded = crate::config::MachineConfig::load_from(&path, root.path())
            .unwrap_or_else(|err| panic!("{name}: strict load must not fail: {err}"));
        let warnings = loaded.accounts.capacity_warnings();
        let has_path = warnings
            .iter()
            .any(|(key, msg)| key == expected_path && msg.contains(expected_path));
        let resolved = crate::agents::resolve_plan_capacity(
            "codex",
            "plus",
            &loaded.accounts.capacity,
            now,
            &utc,
        );
        let sized_as_builtin = resolved.is_some_and(|cap| {
            cap.source == crate::agents::PlanCapacitySource::Builtin
                && cap.units == 100
                && cap.until.is_none()
        });
        let selection_kept = loaded
            .accounts
            .use_accounts
            .get(&AgentKind::new_unchecked("codex"))
            .map(|login| login.as_str())
            == Some("work");
        results.push((name, has_path, sized_as_builtin, selection_kept));
    }
    let expected: Vec<_> = invalid_cases
        .iter()
        .map(|(name, _, _)| (*name, true, true, true))
        .collect();
    assert_eq!(results, expected);

    std::fs::write(&path, "[accounts.capacity.agy]\nultra = { units = 500 }\n").unwrap();
    let loaded = crate::config::MachineConfig::load_from(&path, root.path()).unwrap();
    let warnings = loaded.accounts.capacity_warnings();
    assert!(
        warnings
            .iter()
            .any(|(key, msg)| key == "accounts.capacity.agy" && msg.contains("antigravity")),
        "expected alias warning naming canonical `antigravity`: {warnings:?}"
    );
    let agy = crate::agents::resolve_plan_capacity(
        "antigravity",
        "Google AI Ultra",
        &loaded.accounts.capacity,
        now,
        &utc,
    )
    .expect("antigravity ultra built-in");
    assert_eq!(
        agy.source,
        crate::agents::PlanCapacitySource::Builtin,
        "alias override must leave built-in capacity intact"
    );
    assert_eq!(agy.units, 2000);
}

#[test]
fn capacity_overrides_serialize_omitting_absent_until() {
    let parsed: AccountCapacityOverrides = toml::from_str(
        "[codex]\nteam_standard = { units = 160, until = \"2026-12-31\" }\nplus = { units = 200 }\n",
    )
    .unwrap();
    assert_eq!(
        serde_json::to_value(&parsed).unwrap(),
        serde_json::json!({
            "codex": {
                "team_standard": {
                    "units": 160,
                    "until": "2026-12-31",
                },
                "plus": {
                    "units": 200,
                },
            }
        })
    );
}

#[test]
fn budget_kind_validation_pins_every_builtin_and_plugins() {
    let builtins: Vec<_> = crate::agents::all_definitions().collect();
    assert_eq!(builtins.len(), 18);

    let mut actual: Vec<_> = builtins
        .iter()
        .map(|definition| {
            let kind = definition.spec().kind;
            match AccountsConfig::validate_budget_kind(kind) {
                Ok(()) => (kind, true),
                Err(AccountBudgetConfigError::Unsupported { kind: err_kind }) => {
                    assert_eq!(err_kind, kind);
                    (kind, false)
                }
                Err(other) => panic!("unexpected budget validation error for {kind}: {other}"),
            }
        })
        .collect();
    actual.sort_unstable_by_key(|(kind, _)| *kind);
    assert_eq!(
        actual,
        [
            ("amp", false),
            ("antigravity", false),
            ("claude", true),
            ("codex", true),
            ("copilot", false),
            ("deepseek", false),
            ("droid", false),
            ("grok", true),
            ("hermes", false),
            ("kimi", false),
            ("kiro", false),
            ("minimax", false),
            ("muse", false),
            ("omp", false),
            ("opencode", true),
            ("pi", true),
            ("qoder", false),
            ("qwen", false),
        ]
    );

    let spend_manifest = r#"protocol = 1
kind = "spendbot"
display-name = "Spend Bot"
process-names = ["spendbot"]
emits = ["session_start"]
setup-doc = "README.md"
[probes]
spend = ["./spend"]
"#;
    let _plugins = crate::agents::registry::overlay_test_plugins(&[
        (
            "testbot",
            crate::agents::registry::TEST_FULL_PLUGIN_MANIFEST,
        ),
        (
            "minimalbot",
            crate::agents::registry::TEST_MINIMAL_PLUGIN_MANIFEST,
        ),
        ("spendbot", spend_manifest),
    ]);
    assert_eq!(AccountsConfig::validate_budget_kind("spendbot"), Ok(()));
    for kind in ["testbot", "minimalbot"] {
        assert_eq!(
            AccountsConfig::validate_budget_kind(kind),
            Err(AccountBudgetConfigError::Unsupported {
                kind: kind.to_owned()
            })
        );
    }
}

#[test]
fn named_unsupported_account_budget_names_the_named_key() {
    let standalone: AccountsConfig =
        toml::from_str("[antigravity.work]\nhistory = \"standalone\"\nbudget = \"50/day\"\n")
            .expect("parse accounts");
    let login = LoginKey::new(
        AgentKind::new_unchecked("antigravity"),
        "work".parse().unwrap(),
    );
    let err = standalone
        .validate_budget_for_login(&login)
        .expect_err("antigravity named budget must fail");
    assert_eq!(
        err,
        AccountBudgetConfigError::UnsupportedNamed {
            kind: "antigravity".to_owned(),
            name: "work".parse().unwrap(),
        }
    );
    let msg = err.to_string();
    assert!(
        msg.contains("accounts.antigravity.work.budget")
            && !msg.contains("accounts.budget.antigravity"),
        "{msg}"
    );

    let shared: AccountsConfig =
        toml::from_str("[antigravity.work]\nbudget = \"50/day\"\n").expect("parse accounts");
    let err = shared
        .validate_budget_for_login(&login)
        .expect_err("shared antigravity named budget must fail");
    let msg = err.to_string();
    assert!(
        msg.contains("accounts.antigravity.work.budget")
            && !msg.contains("accounts.budget.antigravity"),
        "{msg}"
    );

    let both: AccountsConfig = toml::from_str(
        "[budget]\nantigravity = \"10/day\"\n[antigravity.work]\nhistory = \"standalone\"\nbudget = \"50/day\"\n",
    )
    .expect("parse accounts");
    let errors = both.budget_errors();
    assert_eq!(errors.len(), 2, "{errors:?}");
    assert_eq!(errors[0].0, "accounts.budget.antigravity");
    assert!(
        errors[0]
            .1
            .to_string()
            .contains("accounts.budget.antigravity")
    );
    assert_eq!(errors[1].0, "accounts.antigravity.work.budget");
    assert!(
        errors[1]
            .1
            .to_string()
            .contains("accounts.antigravity.work.budget"),
        "{}",
        errors[1].1
    );
}

#[test]
fn account_cap_rejects_u64_max_cents_overflow_and_double_window() {
    for raw in ["184467440737095516.16/day", "99999999999999999999/day"] {
        assert!(
            matches!(
                raw.parse::<AccountCap>(),
                Err(AccountCapParseError::TooLarge(_))
            ),
            "{raw}: {:?}",
            raw.parse::<AccountCap>()
        );
    }
    for raw in ["50/day/month", "50/month/day"] {
        assert!(
            matches!(
                raw.parse::<AccountCap>(),
                Err(AccountCapParseError::InvalidAmount(_))
            ),
            "{raw}: {:?}",
            raw.parse::<AccountCap>()
        );
    }
}

#[test]
fn usage_limit_usd_rejects_overflowing_integers_and_floats() {
    for raw in [
        "[usage_limit_usd]\nclaude = 9223372036854775807\n",
        "[usage_limit_usd]\nclaude = 184467440737095516.16\n",
        "[usage_limit_usd]\nclaude = 1e20\n",
    ] {
        assert!(
            toml::from_str::<AccountsConfig>(raw).is_err(),
            "{raw} must be refused"
        );
    }
}

#[test]
fn budget_kind_validation_rejects_provider_aliases_with_canonical_kind() {
    for (alias, canonical) in [("agy", "antigravity"), ("mcode", "minimax")] {
        let err = AccountsConfig::validate_budget_kind(alias)
            .expect_err("provider alias must be refused");
        assert_eq!(
            err,
            AccountBudgetConfigError::AliasOfUnsupported {
                kind: alias.to_owned(),
                canonical,
            }
        );
        let message = err.to_string();
        assert!(
            message.contains("alias")
                && message.contains(alias)
                && message.contains(canonical)
                && message.contains("remove")
                && message.contains("no durable account-spend source")
                && !message.contains(&format!("accounts.budget.{canonical}")),
            "{alias}: {message}"
        );
    }

    let err = validate_budget_descriptor("cl", crate::agents::spec_by_kind("claude"))
        .expect_err("alias of supported provider must be refused");
    assert_eq!(
        err,
        AccountBudgetConfigError::AliasKind {
            kind: "cl".to_owned(),
            canonical: "claude",
        }
    );
    let message = err.to_string();
    assert!(
        message.contains("alias")
            && message.contains("cl")
            && message.contains("accounts.budget.claude")
            && !message.contains("remove"),
        "{message}"
    );
}
