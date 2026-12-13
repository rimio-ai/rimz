use super::*;

#[test]
fn agent_lifetime_precedence_and_sources() {
    use crate::agents::{AgentContext, AgentStatus};
    use crate::ids::AgentKind;
    let cases = [
        (
            "claude = '1h'",
            "claude",
            None,
            Some(CacheWriteRetention::FiveMinutes),
            Some(300),
            LifetimeSource::Setting,
        ),
        (
            "claude = 'off'",
            "claude",
            None,
            Some(CacheWriteRetention::FiveMinutes),
            Some(300),
            LifetimeSource::Setting,
        ),
        (
            "claude = 'off'",
            "claude",
            None,
            Some(CacheWriteRetention::Unsplit),
            None,
            LifetimeSource::Setting,
        ),
        (
            "claude = 'infinite'",
            "claude",
            None,
            Some(CacheWriteRetention::FiveMinutes),
            Some(300),
            LifetimeSource::Setting,
        ),
        (
            "claude = 'infinite'",
            "claude",
            None,
            Some(CacheWriteRetention::Unsplit),
            None,
            LifetimeSource::Setting,
        ),
        (
            "claude = 'infinite'",
            "claude",
            None,
            None,
            None,
            LifetimeSource::Setting,
        ),
        (
            "codex = { subscription = '2h' }",
            "codex",
            Some(SignIn::Subscription),
            None,
            Some(7200),
            LifetimeSource::Setting,
        ),
        (
            "codex = { subscription = '2h' }",
            "codex",
            Some(SignIn::ApiKey),
            None,
            Some(1800),
            LifetimeSource::Default,
        ),
        (
            "codex = { subscription = '2h' }",
            "codex",
            None,
            None,
            Some(1800),
            LifetimeSource::Default,
        ),
        (
            "codex = '12h'",
            "codex",
            Some(SignIn::ApiKey),
            None,
            Some(43200),
            LifetimeSource::Setting,
        ),
        (
            "codex = '12h'",
            "codex",
            Some(SignIn::Subscription),
            None,
            Some(43200),
            LifetimeSource::Setting,
        ),
        ("", "amp", None, None, None, LifetimeSource::Fallback),
        (
            "fallback = '2h'",
            "amp",
            None,
            None,
            Some(7200),
            LifetimeSource::Fallback,
        ),
        (
            "fallback = 'off'",
            "amp",
            None,
            None,
            None,
            LifetimeSource::Fallback,
        ),
        (
            "fallback = 'infinite'",
            "amp",
            None,
            None,
            None,
            LifetimeSource::Fallback,
        ),
        (
            "",
            "claude",
            None,
            Some(CacheWriteRetention::OneHour),
            Some(3600),
            LifetimeSource::Default,
        ),
    ];
    let actual: Vec<_> = cases
        .iter()
        .map(|(setting, kind, sign_in, observed, _, _)| {
            toml::from_str::<HarnessConfig>(&format!("[prompt_cache_ttl]\n{setting}"))
                .map(|config| {
                    let mut agent = AgentState::seed(
                        AgentKind::new_unchecked(*kind),
                        "agent".into(),
                        AgentStatus::Idle,
                        jiff::Timestamp::UNIX_EPOCH,
                    );
                    agent.sign_in = *sign_in;
                    agent.context = Some(AgentContext {
                        last_cache_write: *observed,
                        ..AgentContext::default()
                    });
                    (
                        config
                            .prompt_cache_lifetime(&agent)
                            .map(|ttl| ttl.as_secs()),
                        config.configured_lifetime(&agent.kind, *sign_in).source,
                    )
                })
                .map_err(|error| error.to_string())
        })
        .collect();
    let expected: Vec<_> = cases
        .iter()
        .map(|(_, _, _, _, ttl, source)| Ok((*ttl, *source)))
        .collect();
    assert_eq!(actual, expected);
}

#[test]
fn split_lifetimes_and_fallback_round_trip_and_reject_unknown_sign_ins() {
    let actual: Vec<_> = [
        "codex = '12h'\nclaude = 'off'",
        "claude = 'infinite'",
        "codex = { subscription = '2h', api-key = 'off' }",
        "codex = { subscription = 'infinite', api-key = 'off' }",
        "amp = { api-key = '5m' }\nfallback = '2h'",
        "fallback = 'off'",
        "fallback = 'infinite'",
        "codex = { weekly = '1h' }",
    ]
    .map(|setting| {
        let parsed = toml::from_str::<HarnessConfig>(&format!("[prompt_cache_ttl]\n{setting}"));
        match parsed {
            Ok(config) => (
                toml::from_str::<HarnessConfig>(&toml::to_string(&config).unwrap()).unwrap()
                    == config,
                false,
            ),
            Err(error) => (
                false,
                error.to_string().contains("subscription") && error.to_string().contains("api-key"),
            ),
        }
    })
    .into_iter()
    .collect();
    assert_eq!(
        actual,
        [
            (true, false),
            (true, false),
            (true, false),
            (true, false),
            (true, false),
            (true, false),
            (true, false),
            (false, true)
        ]
    );
    let split: HarnessConfig = toml::from_str(
        "[prompt_cache_ttl]\ncodex = { subscription = 'infinite', api-key = 'off' }",
    )
    .unwrap();
    let codex = crate::ids::AgentKind::new_unchecked("codex");
    assert_eq!(
        [SignIn::Subscription, SignIn::ApiKey]
            .map(|sign_in| split.configured_lifetime(&codex, Some(sign_in)).ttl),
        [PromptCacheLifetime::Infinite, PromptCacheLifetime::Off]
    );
}

#[test]
fn profiles_accept_max_blocks_but_not_flags_or_invalid_durations() {
    for value in ["\"2h\"", "\"off\"", "{ max = \"2h\" }", "{ max = \"off\" }"] {
        let profile = toml::from_str::<crate::config::Profile>(&format!(
            "agent = 'claude'\nkeep-warm = {value}"
        ));
        assert!(profile.is_ok(), "keep-warm {value}: {profile:?}");
    }
    for value in [
        "true",
        "3",
        "{ max = '0s' }",
        "{ max = '2x' }",
        "{ typo = '2h' }",
    ] {
        assert!(
            toml::from_str::<crate::config::Profile>(&format!(
                "agent = 'claude'\nkeep-warm = {value}"
            ))
            .is_err(),
            "{value}"
        );
    }
}

#[test]
fn prompt_cache_margin_is_positive_and_validated_against_effective_limits() {
    let defaults = serde_json::to_value(HarnessConfig::default()).unwrap();
    assert_eq!(defaults["prompt_cache_margin"], "1m");
    for raw in ["90s", "30s"] {
        let config: HarnessConfig =
            toml::from_str(&format!("prompt_cache_margin = {raw:?}")).unwrap();
        let encoded = toml::to_string(&config).unwrap();
        assert_eq!(
            serde_json::to_value(&config).unwrap()["prompt_cache_margin"],
            raw
        );
        assert_eq!(toml::from_str::<HarnessConfig>(&encoded).unwrap(), config);
    }
    let failures: Vec<_> = [
        (
            "prompt_cache_margin = \"off\"",
            "prompt_cache_margin",
            false,
        ),
        ("prompt_cache_margin = \"0s\"", "prompt_cache_margin", false),
        ("prompt_cache_margin = \"30m\"", "codex", true),
        ("prompt_cache_margin = \"2h\"", "claude", true),
        (
            "prompt_cache_margin = \"2h\"\nprompt_cache_ttl = { fallback = \"1h\" }",
            "fallback",
            true,
        ),
        (
            "prompt_cache_margin = \"10m\"\nprompt_cache_ttl = { codex = { api-key = \"5m\" } }",
            "codex api-key",
            true,
        ),
        (
            "prompt_cache_margin = \"2m\"\nprompt_cache_ttl = { claude = \"2m\" }",
            "claude",
            true,
        ),
        (
            "prompt_cache_margin = \"2m\"\ncache_keepalive_max = \"2m\"",
            "cache_keepalive_max",
            false,
        ),
    ]
    .into_iter()
    .filter_map(|(raw, detail, judges_lifetime)| {
        let err = super::super::parse_core_text(
            std::path::Path::new("config.toml"),
            &format!("[harness]\n{raw}"),
        )
        .err()
        .unwrap_or_else(|| panic!("incompatible margin must refuse load: {raw}"))
        .validation_message();
        (!err.contains(detail)
            || err.contains("settings and defaults only") != judges_lifetime
            || err.contains("own cache writes") != judges_lifetime)
            .then_some((raw, detail, err))
    })
    .collect();
    assert!(failures.is_empty(), "{failures:?}");
    let unbounded = super::super::parse_core_text(
        std::path::Path::new("config.toml"),
        "[harness]\nprompt_cache_margin = \"2h\"\ncache_keepalive_max = \"off\"\n[harness.prompt_cache_ttl]\nclaude = \"off\"\ncodex = \"infinite\"\nfallback = \"infinite\"\n",
    );
    assert!(
        unbounded.is_ok(),
        "only off and infinite lifetimes remain: {:?}",
        unbounded.err()
    );
}

#[test]
fn prompt_cache_defaults_and_overrides() {
    let kind = crate::ids::AgentKind::new_unchecked;
    let defaults = HarnessConfig::default();
    assert!(defaults.cache_keepalive);
    assert_eq!(defaults.fallback_lifetime(), PromptCacheLifetime::Off);
    assert_eq!(
        defaults.configured_lifetime(&kind("claude"), None).ttl,
        PromptCacheLifetime::For(Duration::from_secs(3600))
    );
    assert_eq!(
        defaults.configured_lifetime(&kind("codex"), None).ttl,
        PromptCacheLifetime::For(Duration::from_secs(1800))
    );
    assert_eq!(
        defaults.configured_lifetime(&kind("amp"), None).ttl,
        PromptCacheLifetime::Off
    );
    let config: HarnessConfig = toml::from_str("cache_keepalive = false\n[prompt_cache_ttl]\nclaude = \"5m\"\ncodex = \"off\"\namp = \"10m\"\npi = \"infinite\"").unwrap();
    assert!(!config.cache_keepalive);
    assert_eq!(
        config.configured_lifetime(&kind("claude"), None).ttl,
        PromptCacheLifetime::For(Duration::from_secs(300))
    );
    assert_eq!(
        config.configured_lifetime(&kind("codex"), None).ttl,
        PromptCacheLifetime::Off
    );
    assert_eq!(
        config.configured_lifetime(&kind("amp"), None).ttl,
        PromptCacheLifetime::For(Duration::from_secs(600))
    );
    assert_eq!(
        config.configured_lifetime(&kind("pi"), None).ttl,
        PromptCacheLifetime::Infinite
    );
    assert_eq!(
        toml::from_str::<HarnessConfig>(&toml::to_string(&config).unwrap()).unwrap(),
        config
    );
}

#[test]
fn prompt_cache_overrides_refuse_unknown_kinds_and_bad_ttls() {
    let err = toml::from_str::<HarnessConfig>("[prompt_cache_ttl]\ntypo = \"5m\"")
        .unwrap_err()
        .to_string();
    assert!(err.contains("harness.prompt_cache_ttl.typo"), "{err}");
    for (kind, value) in [
        ("claude", "0s"),
        ("claude", "on"),
        ("claude", "nonsense"),
        ("claude", "forever"),
        ("fallback", "forever"),
    ] {
        let raw = format!("[prompt_cache_ttl]\n{kind} = {value:?}");
        let err = toml::from_str::<HarnessConfig>(&raw)
            .unwrap_err()
            .to_string();
        assert!(
            err.contains(&format!(
                "harness.prompt_cache_ttl.{kind} must be off, infinite, or a non-zero duration such as 5m"
            )),
            "{kind}={value}: {err}"
        );
    }
}

#[test]
fn cache_keepalive_max_defaults_to_six_hours_and_takes_off_or_a_duration() {
    let six_hours = Some(Duration::from_secs(6 * 3600));
    assert_eq!(HarnessConfig::default().cache_keepalive_max, six_hours);
    let absent: HarnessConfig = toml::from_str("").unwrap();
    assert_eq!(absent.cache_keepalive_max, six_hours);
    for (raw, expected) in [("off", None), ("2h", Some(Duration::from_secs(7200)))] {
        let config: HarnessConfig =
            toml::from_str(&format!("cache_keepalive_max = {raw:?}")).unwrap();
        assert_eq!(config.cache_keepalive_max, expected);
        let rendered = toml::to_string(&config).unwrap();
        assert!(
            rendered.contains(&format!("cache_keepalive_max = {raw:?}")),
            "{rendered}"
        );
        assert_eq!(toml::from_str::<HarnessConfig>(&rendered).unwrap(), config);
    }
    for raw in ["0s", "on", "nonsense"] {
        let err = toml::from_str::<HarnessConfig>(&format!("cache_keepalive_max = {raw:?}"))
            .unwrap_err()
            .to_string();
        assert!(
            err.contains(
                "harness.cache_keepalive_max must be off or a non-zero duration such as 6h"
            ),
            "{raw}: {err}"
        );
    }
}

#[test]
fn keep_warm_takes_off_or_a_positive_duration() {
    assert_eq!("off".parse::<KeepWarm>(), Ok(KeepWarm::Off));
    assert_eq!(
        "2h".parse::<KeepWarm>(),
        Ok(KeepWarm::For(Duration::from_secs(7200)))
    );
    assert_eq!(KeepWarm::For(Duration::from_secs(7200)).to_string(), "2h");
    for raw in ["true", "on", "0", "0s", "2x", ""] {
        assert_eq!(raw.parse::<KeepWarm>(), Err(KeepWarmParseError), "{raw}");
    }
}

#[test]
fn keep_warm_floor_defaults_to_thirty_minutes_and_takes_off() {
    assert_eq!(
        HarnessConfig::default().keep_warm_min_ttl,
        Some(Duration::from_secs(1800))
    );
    for (raw, expected) in [("off", None), ("5m", Some(Duration::from_secs(300)))] {
        let config: HarnessConfig =
            toml::from_str(&format!("keep_warm_min_ttl = {raw:?}")).unwrap();
        assert_eq!(config.keep_warm_min_ttl, expected, "{raw}");
        assert_eq!(
            toml::from_str::<HarnessConfig>(&toml::to_string(&config).unwrap()).unwrap(),
            config
        );
    }
    let err = toml::from_str::<HarnessConfig>("keep_warm_min_ttl = \"5x\"")
        .unwrap_err()
        .to_string();
    assert!(
        err.contains("harness.keep_warm_min_ttl must be off or a duration such as 15m"),
        "{err}"
    );
}

#[test]
fn global_keep_warm_defaults_off_and_round_trips_shorthand() {
    let defaults = toml::Value::try_from(HarnessConfig::default()).unwrap();
    assert_eq!(
        defaults.get("keep_warm").and_then(toml::Value::as_str),
        Some("off")
    );
    for raw in ["off", "2h"] {
        let config: HarnessConfig = toml::from_str(&format!("keep_warm = {raw:?}")).unwrap();
        let value = toml::Value::try_from(&config).unwrap();
        assert_eq!(
            value.get("keep_warm").and_then(toml::Value::as_str),
            Some(raw)
        );
        assert_eq!(
            toml::from_str::<HarnessConfig>(&toml::to_string(&config).unwrap()).unwrap(),
            config
        );
    }
}

#[test]
fn global_keep_warm_refuses_blocks_and_invalid_shorthand() {
    for raw in [
        "{max = '2h'}",
        "{while = 'team.stage!=Done'}",
        "true",
        "42",
        "'0s'",
        "'2x'",
    ] {
        assert!(
            toml::from_str::<HarnessConfig>(&format!("keep_warm = {raw}")).is_err(),
            "global keep-warm must refuse {raw}"
        );
    }
}

#[test]
fn smart_compact_deserializes_percent() {
    let config: HarnessConfig =
        toml::from_str("smart_compact = \"70%\"").expect("parse harness config");

    assert_eq!(config.smart_compact, Some(AutoCompact::Percent(70)));
}

#[test]
fn narrow_smart_compact_matches_full_lenient_config() {
    for core in [
        Some("[harness]\nsmart_compact = '70%'\n"),
        Some("[harness]\ncache_keepalive = false\n"),
        Some("[harness\n"),
        None,
        Some("[harness]\nsmart_compact = 'off'\n"),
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
        assert_eq!(
            HarnessConfig::load_smart_compact_lenient_from(&core_path),
            full.harness.smart_compact,
            "core contents: {core:?}"
        );
    }
}

#[test]
fn compaction_defaults_apply_when_unset() {
    for config in [HarnessConfig::default(), toml::from_str("").unwrap()] {
        assert_eq!(config.auto_compact, None);
        assert_eq!(config.auto_compact_default(), Some(272_000));
        let encoded = toml::to_string(&config).unwrap();
        assert!(!encoded.contains("auto_compact"), "{encoded}");
        assert_eq!(config.smart_compact, Some(AutoCompact::Tokens(258 * 1_000)));
    }
}

#[test]
fn native_compaction_takes_off_or_a_window_and_round_trips() {
    for (raw, expected, rendered) in [
        ("off", AutoCompactWindow::Off, "off"),
        ("100k", AutoCompactWindow::Tokens(100_000), "100k"),
        ("272k", AutoCompactWindow::Tokens(272_000), "272k"),
        ("272000", AutoCompactWindow::Tokens(272_000), "272k"),
        ("272001", AutoCompactWindow::Tokens(272_001), "272001"),
        ("1m", AutoCompactWindow::Tokens(1_000_000), "1000k"),
    ] {
        let parsed = toml::from_str::<HarnessConfig>(&format!("auto_compact = {raw:?}"));
        assert!(parsed.is_ok(), "{raw}: {parsed:?}");
        let config = parsed.unwrap();
        assert_eq!(config.auto_compact, Some(expected));
        let encoded = toml::to_string(&config).unwrap();
        assert!(
            encoded.contains(&format!("auto_compact = {rendered:?}")),
            "{encoded}"
        );
        assert_eq!(toml::from_str::<HarnessConfig>(&encoded).unwrap(), config);
    }
}

#[test]
fn native_compaction_rejects_invalid_windows_with_the_key() {
    for raw in ["99k", "1000001", "70%", "abc"] {
        let error = toml::from_str::<HarnessConfig>(&format!("auto_compact = {raw:?}"))
            .unwrap_err()
            .to_string();
        assert!(error.contains("harness.auto_compact must be off or a token count from 100k through 1M, such as 272k"), "{raw}: {error}");
    }
}

#[test]
fn smart_compaction_takes_off_and_round_trips() {
    let parsed = toml::from_str::<HarnessConfig>("smart_compact = \"off\"");
    assert!(parsed.is_ok(), "{parsed:?}");
    let config = parsed.unwrap();
    assert_eq!(config.smart_compact, None);
    let encoded = toml::to_string(&config).unwrap();
    assert!(encoded.contains("smart_compact = \"off\""), "{encoded}");
    assert_eq!(toml::from_str::<HarnessConfig>(&encoded).unwrap(), config);
}

#[test]
fn day_cap_requires_day_and_round_trips() {
    let config: HarnessConfig = toml::from_str("budget = \"50.25/day\"").expect("parse day cap");
    assert_eq!(config.budget.map(DayCap::as_usd), Some(50.25));
    let rendered = toml::to_string(&config).expect("serialize harness");
    assert!(rendered.contains("budget = \"50.25/day\""), "{rendered}");
    let zero: HarnessConfig = toml::from_str("budget = \"0/day\"").expect("zero day cap");
    assert_eq!(zero.budget.map(DayCap::as_usd), Some(0.0));
    assert!(
        toml::from_str::<HarnessConfig>("budget = \"50\"")
            .unwrap_err()
            .to_string()
            .contains("must end in `/day`")
    );
    assert!(
        matches!(
            "184467440737095516.16/day".parse::<DayCap>(),
            Err(DayCapParseError::TooLarge(_))
        ),
        "2^64 cents must fail as too large instead of saturating to u64::MAX"
    );
    assert!(
        matches!(
            "1e308/day".parse::<DayCap>(),
            Err(DayCapParseError::TooLarge(_))
        ),
        "cents overflow to infinity must fail as too large"
    );
    assert!(
        matches!(
            "0.004/day".parse::<DayCap>(),
            Err(DayCapParseError::TooSmall(_))
        ),
        "positive sub-cent day cap must not silently round down to 0"
    );
}

#[test]
fn turn_cap_requires_plain_amount_and_round_trips() {
    let config: HarnessConfig = toml::from_str("turn_budget = \"$2.50\"").expect("parse turn cap");
    assert_eq!(config.turn_budget.map(TurnCap::as_usd), Some(2.5));
    let rendered = toml::to_string(&config).expect("serialize harness");
    assert!(rendered.contains("turn_budget = \"2.50\""), "{rendered}");
    let zero: HarnessConfig = toml::from_str("turn_budget = \"0\"").expect("zero turn cap");
    assert_eq!(zero.turn_budget.map(TurnCap::as_usd), Some(0.0));
    assert!(
        toml::from_str::<HarnessConfig>("turn_budget = \"3/day\"")
            .unwrap_err()
            .to_string()
            .contains("must be a plain dollar amount")
    );
    assert!(
        matches!(
            "184467440737095516.16".parse::<TurnCap>(),
            Err(TurnCapParseError::TooLarge(_))
        ),
        "2^64 cents must fail as too large instead of saturating to u64::MAX"
    );
    assert!(
        matches!(
            "1e308".parse::<TurnCap>(),
            Err(TurnCapParseError::TooLarge(_))
        ),
        "cents overflow to infinity must fail as too large"
    );
    assert!(
        matches!(
            "0.004".parse::<TurnCap>(),
            Err(TurnCapParseError::TooSmall(_))
        ),
        "positive sub-cent turn cap must not silently round down to 0"
    );
}

#[test]
fn smart_compact_deserializes_token_count() {
    let config: HarnessConfig =
        toml::from_str("smart_compact = \"120000\"").expect("parse harness config");

    assert_eq!(config.smart_compact, Some(AutoCompact::Tokens(120_000)));
}

#[test]
fn smart_compact_deserializes_suffixed_token_count() {
    let config: HarnessConfig =
        toml::from_str("smart_compact = \"180k\"").expect("parse harness config");

    assert_eq!(config.smart_compact, Some(AutoCompact::Tokens(180_000)));
}

#[test]
fn smart_compact_round_trips() {
    let config = HarnessConfig {
        smart_compact: Some(AutoCompact::Percent(70)),
        ..Default::default()
    };

    let toml = toml::to_string(&config).expect("serialize harness config");
    let back: HarnessConfig = toml::from_str(&toml).expect("parse harness config");

    assert_eq!(back, config);
}

#[test]
fn flip_compact_round_trips() {
    for (raw, expected) in [
        ("off", FlipCompact::Off),
        (" off ", FlipCompact::Off),
        ("OFF", FlipCompact::Off),
        (" OFF ", FlipCompact::Off),
        ("180k", FlipCompact::Threshold(AutoCompact::Tokens(180_000))),
        ("70%", FlipCompact::Threshold(AutoCompact::Percent(70))),
    ] {
        let config: HarnessConfig = toml::from_str(&format!("flip_compact = {raw:?}"))
            .expect("valid flip compaction policy");
        assert_eq!(config.flip_compact, Some(expected));
        let encoded = toml::to_string(&config).unwrap();
        assert_eq!(toml::from_str::<HarnessConfig>(&encoded).unwrap(), config);
    }
    for raw in ["off", " off ", "OFF", " OFF "] {
        let config: HarnessConfig = toml::from_str(&format!("smart_compact = {raw:?}"))
            .expect("valid smart compaction policy");
        assert_eq!(config.smart_compact, None);
    }
}

#[test]
fn compact_instruction_defaults_to_the_brief_for_the_seat() {
    let config: HarnessConfig = toml::from_str("").expect("parse harness config");

    assert_eq!(
        config.compact_instruction(CompactSeat::Solo),
        DEFAULT_COMPACT_INSTRUCTION
    );
    assert_eq!(
        config.compact_instruction(CompactSeat::Team),
        TEAM_COMPACT_INSTRUCTION
    );
    assert!(
        !toml::to_string(&config)
            .expect("serialize harness config")
            .contains("compact_instruction")
    );
}

#[test]
fn compact_instruction_empty_value_round_trips() {
    let config: HarnessConfig =
        toml::from_str("compact_instruction = \"\"").expect("parse harness config");

    assert_eq!(config.compact_instruction, Some(String::new()));
    assert_eq!(config.compact_instruction(CompactSeat::Solo), "");
    assert_eq!(config.compact_instruction(CompactSeat::Team), "");
    let rendered = toml::to_string(&config).expect("serialize harness config");
    assert!(
        rendered.contains("compact_instruction = \"\""),
        "{rendered}"
    );
    assert_eq!(
        toml::from_str::<HarnessConfig>(&rendered).expect("parse rendered harness config"),
        config
    );
}

#[test]
fn idle_compact_defaults_to_100k() {
    let config: HarnessConfig = toml::from_str("").expect("parse harness config");

    assert_eq!(
        serde_json::to_value(config).unwrap()["idle_compact"],
        "100k"
    );
}

#[test]
fn idle_compact_token_floors_round_trip_at_every_toml_site() {
    for (raw, expected) in [
        ("off", "off"),
        (" off ", "off"),
        ("25", "25"),
        ("2k", "2k"),
        ("100k", "100k"),
        (" 100k ", "100k"),
        ("250000", "250k"),
        ("1000k", "1000k"),
    ] {
        let harness: HarnessConfig = toml::from_str(&format!("idle_compact = \"{raw}\"")).unwrap();
        let encoded = toml::to_string(&harness).expect("serialize harness config");
        assert_eq!(toml::from_str::<HarnessConfig>(&encoded).unwrap(), harness);
        let profile: crate::config::Profile =
            toml::from_str(&format!("agent = \"claude\"\nidle-compact = \"{raw}\"")).unwrap();
        let role: crate::config::RoleBinding = toml::from_str(&format!(
            "role = \"worker\"\nprofile = \"worker\"\nidle-compact = \"{raw}\""
        ))
        .unwrap();
        for (value, key) in [
            (serde_json::to_value(harness).unwrap(), "idle_compact"),
            (serde_json::to_value(profile).unwrap(), "idle-compact"),
            (serde_json::to_value(role).unwrap(), "idle-compact"),
        ] {
            assert_eq!(value[key], expected, "{raw}: {value}");
        }
    }
}

#[test]
fn idle_compact_rejects_bad_values() {
    for raw in [
        "auto", "always", "on", "2h", "25m", "1m", "59M", "59m ", " 59M ", " 25m ", "70%", "0",
        "0k", "25w",
    ] {
        let err =
            toml::from_str::<HarnessConfig>(&format!("idle_compact = \"{raw}\"")).unwrap_err();
        assert!(
                err.to_string()
                    .contains("idle_compact takes off or a positive token floor in digits or k, such as 100k or 1000k"),
                "{raw}: {err}"
            );
    }
}

#[test]
fn off_or_duration_codecs_keep_warm_and_token_display_pin() {
    let fields: [(&str, &str, Duration, &str); 3] = [
        (
            "typing_hold",
            "30s",
            Duration::from_secs(30),
            "harness.typing_hold must be off or a non-zero duration such as 30s",
        ),
        (
            "cache_keepalive_max",
            "6h",
            Duration::from_secs(6 * 3600),
            "harness.cache_keepalive_max must be off or a non-zero duration such as 6h",
        ),
        (
            "keep_warm_min_ttl",
            "15m",
            Duration::from_secs(15 * 60),
            "harness.keep_warm_min_ttl must be off or a duration such as 15m",
        ),
    ];

    for (field, sample, expected_duration, expected_err) in fields {
        for (raw, expected) in [("off", None), (sample, Some(expected_duration))] {
            let config: HarnessConfig =
                toml::from_str(&format!("{field} = {raw:?}")).expect("valid field value");
            let parsed = match field {
                "typing_hold" => config.typing_hold,
                "cache_keepalive_max" => config.cache_keepalive_max,
                "keep_warm_min_ttl" => config.keep_warm_min_ttl,
                other => unreachable!("unexpected field {other}"),
            };
            assert_eq!(parsed, expected, "{field}={raw}");
            let encoded = toml::to_string(&config).expect("serialize harness config");
            let table: toml::Table = toml::from_str(&encoded).expect("parse rendered table");
            assert_eq!(
                table.get(field).and_then(toml::Value::as_str),
                Some(raw),
                "{field}={raw}: {encoded}"
            );
            assert_eq!(
                toml::from_str::<HarnessConfig>(&encoded).expect("reparse harness config"),
                config,
                "{field}={raw}"
            );
        }

        for bad in ["0s", "bogus"] {
            let err = toml::from_str::<HarnessConfig>(&format!("{field} = {bad:?}")).unwrap_err();
            assert_eq!(err.message(), expected_err, "{field}={bad}: {err}");
        }

        let wrong_type = toml::from_str::<HarnessConfig>(&format!("{field} = 30")).unwrap_err();
        assert_eq!(
            wrong_type.message(),
            "invalid type: integer `30`, expected a string",
            "{field}=30: {wrong_type}"
        );
        assert_ne!(wrong_type.message(), expected_err, "{field}=30");
    }

    assert_eq!("off".parse::<KeepWarm>(), Ok(KeepWarm::Off));
    assert_eq!(
        "2h".parse::<KeepWarm>(),
        Ok(KeepWarm::For(Duration::from_secs(7200)))
    );
    let kw_err = "0s".parse::<KeepWarm>().unwrap_err();
    assert_eq!(kw_err, KeepWarmParseError);
    assert_eq!(
        kw_err.to_string(),
        "keep-warm takes off or a duration such as 2h"
    );

    assert_eq!(
        [
            AutoCompactWindow::Off.to_string(),
            AutoCompactWindow::Tokens(272_000).to_string(),
            AutoCompactWindow::Tokens(272_001).to_string(),
            IdleCompact::Off.to_string(),
            IdleCompact::Tokens(100_000).to_string(),
            IdleCompact::Tokens(100_001).to_string(),
        ],
        ["off", "272k", "272001", "off", "100k", "100001"]
    );
}

#[test]
fn harness_durations_accept_days_and_refuse_milliseconds() {
    let day = Duration::from_secs(86_400);
    let config: HarnessConfig = toml::from_str("typing_hold = \"1d\"").expect("1d typing_hold");
    assert_eq!(config.typing_hold, Some(day));
    let err = toml::from_str::<HarnessConfig>("typing_hold = \"500ms\"").unwrap_err();
    assert_eq!(
        err.message(),
        "harness.typing_hold must be off or a non-zero duration such as 30s"
    );

    assert_eq!("1d".parse::<KeepWarm>(), Ok(KeepWarm::For(day)));
    assert_eq!(
        "500ms".parse::<KeepWarm>().unwrap_err().to_string(),
        "keep-warm takes off or a duration such as 2h"
    );
}
