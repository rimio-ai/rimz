use serde_json::json;

use super::{LaunchSpec, PromptStyle, program_names_kind};
use crate::agents::registry::BUILTINS;
use crate::agents::{AskKind, ToolEffect};

#[test]
fn permission_settlement_defaults_and_maps_each_kind() {
    use super::PermissionMode::{Ask, Auto, AutoApprove, Plan, Yolo};
    for (kind, default, mapped) in [
        ("claude", Some(Auto), [Plan, Ask, Auto, AutoApprove, Yolo]),
        ("codex", Some(Auto), [Plan, Ask, Auto, Auto, Yolo]),
        (
            "opencode",
            Some(Auto),
            [Auto, Auto, Auto, AutoApprove, Yolo],
        ),
        ("pi", Some(Yolo), [Yolo, Yolo, Yolo, AutoApprove, Yolo]),
        ("amp", None, [Plan, Ask, Auto, Auto, Yolo]),
        ("deepseek", None, [Plan, Ask, Ask, AutoApprove, Yolo]),
    ] {
        let launch = crate::agents::spec_by_kind(kind).unwrap().launch;
        assert_eq!(
            super::LaunchPermissionArgs::of_kind(kind).resolve_mode(None),
            default,
            "{kind} permission table"
        );
        let mut args = vec!["--unrelated".to_owned()];
        assert_eq!(
            launch.settle_permission_mode(&mut args, None, None),
            default,
            "{kind} default"
        );
        let mut expected = vec!["--unrelated".to_owned()];
        if let Some(mode) = default {
            expected.extend(launch.permission_args(mode));
        }
        assert_eq!(args, expected, "{kind} default argv");
        for (requested, mapped) in [Plan, Ask, Auto, AutoApprove, Yolo].into_iter().zip(mapped) {
            let mut args = launch.permission_args(requested);
            assert_eq!(
                launch.settle_permission_mode(&mut args, Some(requested), Some(Yolo)),
                Some(mapped),
                "{kind} {requested}"
            );
            assert_eq!(args, launch.permission_args(mapped), "{kind} {requested}");
        }
    }
    for (requested, expected) in [
        (None, None),
        (Some(Plan), Some(Plan)),
        (Some(Ask), Some(Ask)),
        (Some(Auto), Some(Auto)),
        (Some(AutoApprove), Some(Auto)),
        (Some(Yolo), Some(Yolo)),
    ] {
        assert_eq!(
            super::LaunchPermissionArgs::of_kind("missing-kind").resolve_mode(requested),
            expected
        );
    }
}

#[test]
fn durable_mode_codecs_write_auto_approve_as_a_flag_beside_auto() {
    use super::PermissionMode::{self, Ask, Auto, AutoApprove, Plan, Yolo};

    #[derive(Debug, PartialEq, serde::Serialize, serde::Deserialize)]
    struct Optional {
        #[serde(flatten, with = "super::durable_opt_mode")]
        value: Option<PermissionMode>,
    }
    #[derive(Debug, PartialEq, serde::Serialize, serde::Deserialize)]
    struct Required {
        #[serde(flatten, with = "super::durable_permission_mode")]
        value: PermissionMode,
    }

    for (mode, optional, required) in [
        (
            AutoApprove,
            json!({"mode": "auto", "auto_approve": true}),
            json!({"permission_mode": "auto", "auto_approve": true}),
        ),
        (
            Auto,
            json!({"mode": "auto"}),
            json!({"permission_mode": "auto"}),
        ),
        (
            Ask,
            json!({"mode": "ask"}),
            json!({"permission_mode": "ask"}),
        ),
        (
            Plan,
            json!({"mode": "plan"}),
            json!({"permission_mode": "plan"}),
        ),
        (
            Yolo,
            json!({"mode": "yolo"}),
            json!({"permission_mode": "yolo"}),
        ),
    ] {
        let value = Optional { value: Some(mode) };
        assert_eq!(serde_json::to_value(&value).unwrap(), optional);
        assert_eq!(serde_json::from_value::<Optional>(optional).unwrap(), value);
        let value = Required { value: mode };
        assert_eq!(serde_json::to_value(&value).unwrap(), required);
        assert_eq!(serde_json::from_value::<Required>(required).unwrap(), value);
    }

    let absent = Optional { value: None };
    assert_eq!(serde_json::to_value(&absent).unwrap(), json!({}));
    for (wire, value) in [
        (json!({}), None),
        (json!({"auto_approve": true}), Some(AutoApprove)),
        (
            json!({"mode": "auto-approve", "auto_approve": true}),
            Some(AutoApprove),
        ),
        (json!({"mode": "yolo", "auto_approve": true}), Some(Yolo)),
    ] {
        assert_eq!(
            serde_json::from_value::<Optional>(wire).unwrap(),
            Optional { value }
        );
    }
    for (wire, value) in [
        (
            json!({"permission_mode": "auto-approve", "auto_approve": true}),
            AutoApprove,
        ),
        (
            json!({"permission_mode": "yolo", "auto_approve": true}),
            Yolo,
        ),
    ] {
        assert_eq!(
            serde_json::from_value::<Required>(wire).unwrap(),
            Required { value }
        );
    }
}

#[test]
fn auto_approve_mode_spelling_rank_and_adapter_eligibility() {
    use super::PermissionMode::{Ask, Auto, AutoApprove, Plan, Yolo};

    assert_eq!(AutoApprove.to_string(), "auto-approve");
    assert_eq!(
        "auto-approve".parse::<super::PermissionMode>().unwrap(),
        AutoApprove
    );
    assert_eq!(
        serde_json::to_value(AutoApprove).unwrap(),
        json!("auto-approve")
    );
    assert_eq!(
        serde_json::from_value::<super::PermissionMode>(json!("auto-approve")).unwrap(),
        AutoApprove
    );
    let err = "bogus".parse::<super::PermissionMode>().unwrap_err();
    assert!(
        err.contains("auto-approve"),
        "FromStr error must list auto-approve: {err}"
    );
    assert!(Plan.rank() < Ask.rank());
    assert!(Ask.rank() < Auto.rank());
    assert!(Auto.rank() < AutoApprove.rank());
    assert!(AutoApprove.rank() < Yolo.rank());

    for kind in ["claude", "antigravity"] {
        assert!(
            super::LaunchPermissionArgs::of_kind(kind).auto_approve_eligible(),
            "{kind} must be auto-approve eligible"
        );
    }
    for kind in ["codex", "grok", "deepseek", "pi", "opencode", "missing"] {
        assert!(
            !super::LaunchPermissionArgs::of_kind(kind).auto_approve_eligible(),
            "{kind} must not be auto-approve eligible"
        );
    }
    let yolo_group = [
        "pi", "omp", "opencode", "deepseek", "copilot", "qwen", "qoder", "kimi", "hermes", "muse",
        "kiro",
    ];
    let mut actual = Vec::new();
    let mut expected = Vec::new();
    for adapter in BUILTINS {
        let kind = adapter.spec().kind;
        let launch = adapter.spec().launch;
        let in_group = yolo_group.contains(&kind);
        let expected_transport = if in_group { Yolo } else { Auto };
        actual.push((
            kind,
            launch.permission.auto_approve_eligible(),
            launch.permission_args(AutoApprove),
            launch.permission_env(AutoApprove),
        ));
        expected.push((
            kind,
            matches!(kind, "claude" | "antigravity"),
            launch.permission_args(expected_transport),
            launch.permission_env(expected_transport),
        ));
    }
    assert_eq!(actual, expected);

    let opencode = crate::agents::spec_by_kind("opencode").unwrap().launch;
    let mut opencode_args = opencode.permission_args(AutoApprove);
    assert_eq!(opencode_args, ["--auto"]);
    assert_eq!(
        opencode.settle_permission_mode(&mut opencode_args, Some(AutoApprove), None),
        Some(AutoApprove)
    );
    assert_eq!(opencode_args, ["--auto"]);
}

#[test]
fn permission_settlement_yields_defaults_to_raw_markers_and_records_unknown() {
    use super::PermissionMode::{Auto, Yolo};
    for (kind, raw) in [
        ("claude", vec!["--permission-mode", "plan"]),
        ("claude", vec!["--permission-mode=plan"]),
        ("claude", vec!["--dangerously-skip-permissions"]),
        ("codex", vec!["--ask-for-approval", "never"]),
        ("codex", vec!["--ask-for-approval=never"]),
        ("codex", vec!["-a", "never"]),
        ("codex", vec!["-anever"]),
        ("codex", vec!["-c", "approvals_reviewer=user"]),
        ("codex", vec!["--config=approvals_reviewer=user"]),
        ("codex", vec!["-c", "approval_policy=never"]),
        ("codex", vec!["--dangerously-bypass-approvals-and-sandbox"]),
        ("codex", vec!["--yolo"]),
        ("codex", vec!["--approve-for-me"]),
        ("codex", vec!["--not-so-yolo"]),
        ("opencode", vec!["--auto"]),
        ("opencode", vec!["--yolo"]),
        ("opencode", vec!["--dangerously-skip-permissions"]),
    ] {
        let launch = crate::agents::spec_by_kind(kind).unwrap().launch;
        let raw: Vec<String> = raw.into_iter().map(str::to_owned).collect();
        for default in [None, Some(Auto), Some(Yolo)] {
            let mut args = raw.clone();
            assert_eq!(
                launch.settle_permission_mode(&mut args, None, default),
                None,
                "{kind} raw {raw:?}"
            );
            assert_eq!(args, raw, "{kind}: a default must not override raw flags");
        }
        let mut args = launch.permission_args(Auto);
        args.extend(raw.iter().cloned());
        let expected = args.clone();
        assert_eq!(
            launch.settle_permission_mode(&mut args, Some(Auto), None),
            None,
            "{kind} requested auto plus raw {raw:?}"
        );
        assert_eq!(args, expected);
    }
}

#[test]
fn permission_settlement_ignores_only_one_owned_vector_and_exact_flag_names() {
    use super::PermissionMode::Auto;
    for kind in ["claude", "codex"] {
        let launch = crate::agents::spec_by_kind(kind).unwrap().launch;
        let mut args = launch.permission_args(Auto);
        args.extend(launch.permission_args(Auto));
        assert_eq!(
            launch.settle_permission_mode(&mut args, Some(Auto), None),
            None,
            "{kind} repeated vector is unknown"
        );
    }
    for (kind, raw) in [
        ("claude", "--permission-mode-extra"),
        ("codex", "--ask-for-approval-extra"),
        ("codex", "-b"),
        ("codex", "--a"),
        ("opencode", "--automatic"),
    ] {
        let launch = crate::agents::spec_by_kind(kind).unwrap().launch;
        let mut args = vec![raw.to_owned()];
        assert_eq!(
            launch.settle_permission_mode(&mut args, None, None),
            Some(Auto),
            "{kind} {raw} is not a permission flag"
        );
    }
}

#[test]
fn plan_labels_use_named_tiers_with_title_case_fallbacks() {
    for (kind, raw, expected) in [
        ("codex", "prolite", "ChatGPT Pro 100"),
        ("codex", "pro", "ChatGPT Pro 200"),
        ("codex", "promax", "ChatGPT Pro 500"),
        ("codex", "plus", "ChatGPT Plus"),
        ("codex", "team", "ChatGPT Team"),
        ("codex", "future_tier", "ChatGPT Future Tier"),
        ("codex", "Pro", "ChatGPT Pro"),
        ("claude", "max", "Claude Max"),
        ("claude", "max_5x", "Claude Max 5x"),
        ("claude", "max_20x", "Claude Max 20x"),
        ("copilot", "pro", "Copilot Pro"),
        ("pi", "pro", "Pro"),
    ] {
        let spec = crate::agents::spec_by_kind(kind).unwrap();
        assert_eq!(spec.plan_label.format(raw, None), expected, "{kind}: {raw}");
    }
}

#[test]
fn plan_capacities_resolve_exact_raw_tiers_to_keys_and_units() {
    let resolve = |kind: &str, tier: &str| {
        let capacities = crate::agents::spec_by_kind(kind)?
            .plan_capacities
            .as_ref()?;
        let plan = capacities.resolve(tier)?;
        Some((plan.key, plan.units, capacities.unit))
    };
    for (kind, tier, key, units) in [
        ("claude", "pro", "pro", 100),
        ("claude", "team_standard", "team_standard", 125),
        ("claude", "team_premium", "team_premium", 625),
        ("claude", "max_5x", "max", 500),
        ("claude", "max_20x", "ultra", 1000),
        ("codex", "plus", "plus", 100),
        ("codex", "team", "team_standard", 100),
        ("codex", "business_standard", "team_standard", 100),
        ("codex", "premium", "team_premium", 1000),
        ("codex", "self_serve_business_prolite", "team_premium", 1000),
        ("codex", "business_premium", "team_premium", 1000),
        ("codex", "prolite", "pro_100", 1000),
        ("codex", "pro", "pro_200", 2000),
        ("codex", "promax", "pro_500", 5000),
        ("antigravity", "Google AI Pro", "pro", 100),
        ("antigravity", "Google AI Ultra", "ultra", 2000),
    ] {
        let unit = match kind {
            "claude" => "claude_pro_week_percent",
            "codex" => "chatgpt_plus_week_percent",
            "antigravity" => "google_ai_pro_week_percent",
            other => panic!("unexpected kind {other}"),
        };
        assert_eq!(
            resolve(kind, tier),
            Some((key, units, unit)),
            "{kind}: {tier}"
        );
    }
    for (kind, tier) in [
        ("claude", "max"),
        ("claude", "team"),
        ("claude", "enterprise"),
        ("claude", "Pro"),
        ("codex", "free"),
        ("codex", "business"),
        ("antigravity", "ultra"),
        ("antigravity", "google ai pro"),
        ("antigravity", "Google AI Ultra (5x)"),
        ("copilot", "pro"),
        ("unregistered", "pro"),
    ] {
        assert_eq!(resolve(kind, tier), None, "{kind}: {tier}");
    }
}

#[test]
fn resolve_plan_capacity_applies_active_override_and_expires_in_configured_timezone() {
    use super::ResolvedPlanCapacity;
    use crate::agents::{PlanCapacitySource, resolve_plan_capacity};

    let accounts: crate::config::AccountsConfig = toml::from_str(
        r#"
        [capacity.codex]
        team_standard = { units = 160, until = "2026-12-31" }
        [capacity.antigravity]
        ultra = { units = 500 }
        "#,
    )
    .unwrap();
    let la = jiff::tz::TimeZone::get("America/Los_Angeles").unwrap();
    let tokyo = jiff::tz::TimeZone::get("Asia/Tokyo").unwrap();
    let date = "2026-12-31".parse::<jiff::civil::Date>().unwrap();

    let la_end: jiff::Timestamp = "2027-01-01T07:59:59Z".parse().unwrap();
    let la_past: jiff::Timestamp = "2027-01-01T08:00:00Z".parse().unwrap();
    let tokyo_end: jiff::Timestamp = "2026-12-31T14:59:59Z".parse().unwrap();
    let tokyo_past: jiff::Timestamp = "2026-12-31T15:00:00Z".parse().unwrap();

    assert_eq!(
        [
            resolve_plan_capacity("codex", "team", &accounts.capacity, la_end, &la),
            resolve_plan_capacity("codex", "team", &accounts.capacity, la_past, &la),
            resolve_plan_capacity("codex", "team", &accounts.capacity, tokyo_end, &tokyo),
            resolve_plan_capacity("codex", "team", &accounts.capacity, tokyo_past, &tokyo),
            resolve_plan_capacity(
                "antigravity",
                "Google AI Ultra",
                &accounts.capacity,
                la_past,
                &la
            ),
            resolve_plan_capacity(
                "antigravity",
                "Google AI Pro",
                &accounts.capacity,
                la_past,
                &la
            ),
            resolve_plan_capacity("antigravity", "ultra", &accounts.capacity, la_past, &la),
        ],
        [
            Some(ResolvedPlanCapacity {
                key: "team_standard",
                units: 160,
                unit: "chatgpt_plus_week_percent",
                source: PlanCapacitySource::Override,
                until: Some(date),
            }),
            Some(ResolvedPlanCapacity {
                key: "team_standard",
                units: 100,
                unit: "chatgpt_plus_week_percent",
                source: PlanCapacitySource::Builtin,
                until: None,
            }),
            Some(ResolvedPlanCapacity {
                key: "team_standard",
                units: 160,
                unit: "chatgpt_plus_week_percent",
                source: PlanCapacitySource::Override,
                until: Some(date),
            }),
            Some(ResolvedPlanCapacity {
                key: "team_standard",
                units: 100,
                unit: "chatgpt_plus_week_percent",
                source: PlanCapacitySource::Builtin,
                until: None,
            }),
            Some(ResolvedPlanCapacity {
                key: "ultra",
                units: 500,
                unit: "google_ai_pro_week_percent",
                source: PlanCapacitySource::Override,
                until: None,
            }),
            Some(ResolvedPlanCapacity {
                key: "pro",
                units: 100,
                unit: "google_ai_pro_week_percent",
                source: PlanCapacitySource::Builtin,
                until: None,
            }),
            None,
        ]
    );
}

#[test]
fn plan_labels_prefer_the_profile_name_without_changing_its_case() {
    let actual: Vec<_> = ["claude", "codex", "pi"]
        .into_iter()
        .map(|kind| {
            crate::agents::spec_by_kind(kind)
                .unwrap()
                .plan_label
                .format("pro", Some("ultra"))
        })
        .collect();
    assert_eq!(actual, ["Claude ultra", "ChatGPT ultra", "ultra"]);
}

#[test]
fn context_owner_start_requires_a_verified_live_owner() {
    let spec = crate::agents::spec_by_kind("claude").unwrap();
    let started = jiff::Timestamp::from_second(1_700_000_000).unwrap();
    for raw in [None, Some("bad"), Some("0"), Some("1"), Some("4294967296")] {
        assert_eq!(
            super::context_owner_start_with(
                spec,
                raw,
                |_| panic!("invalid pid reached comm"),
                |_| panic!("invalid pid reached start")
            ),
            None
        );
    }
    assert_eq!(
        super::context_owner_start_with(
            spec,
            Some("42"),
            |_| Some("zsh".to_owned()),
            |_| panic!("wrong owner reached start")
        ),
        None
    );
    assert_eq!(
        super::context_owner_start_with(
            spec,
            Some("42"),
            |_| None,
            |_| panic!("unknown owner reached start")
        ),
        None
    );
    assert_eq!(
        super::context_owner_start_with(spec, Some("42"), |_| Some("claude".to_owned()), |_| None),
        None
    );
    let mut reads = 0;
    assert_eq!(
        super::context_owner_start_with(
            spec,
            Some("42"),
            |_| {
                reads += 1;
                Some(if reads == 1 { "claude" } else { "zsh" }.to_owned())
            },
            |_| Some(started)
        ),
        None
    );
    for name in ["claude", "claude-aarch64-unknown-linux-gnu"] {
        assert_eq!(
            super::context_owner_start_with(
                spec,
                Some("42"),
                |pid| {
                    assert_eq!(pid, 42);
                    Some(name.to_owned())
                },
                |pid| {
                    assert_eq!(pid, 42);
                    Some(started)
                }
            ),
            Some(started)
        );
    }
}

#[cfg(unix)]
#[test]
fn hook_owner_env_restores_only_a_declared_verified_owner_once() {
    use super::{HOOK_ENV_RESTORED, hook_owner_env, hook_owner_env_with};
    use crate::agents::capabilities::{CoreCapability, HookCapability};

    struct ScrubbedHook;
    impl CoreCapability for ScrubbedHook {
        fn spec(&self) -> &'static super::AgentSpec {
            crate::agents::spec_by_kind("codex").unwrap()
        }
    }
    impl HookCapability for ScrubbedHook {
        fn hook_inherits_env(&self) -> bool {
            false
        }
    }
    struct InheritingHook;
    impl CoreCapability for InheritingHook {
        fn spec(&self) -> &'static super::AgentSpec {
            ScrubbedHook.spec()
        }
    }
    impl HookCapability for InheritingHook {}

    let owner_env = || {
        [
            ("RIMZ_HOME", "/isolated/rimz"),
            ("XDG_RUNTIME_DIR", "/isolated/runtime"),
            ("RIMZ_PROJECT_ROOT", "/project"),
            ("RIMZ_WORKSPACE_ID", "workspace"),
            ("RIMZ_RUN_ID", "run"),
            ("TMUX_PANE", "%9"),
            ("RIMZ_AGENT_PID", "stale"),
            (HOOK_ENV_RESTORED, "stale"),
        ]
        .map(|(key, value)| (key.to_owned(), value.to_owned()))
        .to_vec()
    };
    for comm in ["codex", "node", "codex-aarch64-unknown-linux-gnu"] {
        let restored = hook_owner_env_with(
            &ScrubbedHook,
            Some("42"),
            false,
            |pid| {
                assert_eq!(pid, 42);
                Some(comm.to_owned())
            },
            |pid| {
                assert_eq!(pid, 42);
                Some(owner_env())
            },
        )
        .unwrap();
        assert!(
            restored.is_some(),
            "a declaring hook must restore its owner env"
        );
        let restored = restored.unwrap();
        let mut expected = owner_env();
        expected.retain(|(key, _)| key != "RIMZ_AGENT_PID" && key != HOOK_ENV_RESTORED);
        expected.push(("RIMZ_AGENT_PID".to_owned(), "42".to_owned()));
        expected.push((HOOK_ENV_RESTORED.to_owned(), "1".to_owned()));
        assert_eq!(restored, expected);
    }

    assert!(hook_owner_env("unregistered").unwrap().is_none());
    assert!(
        hook_owner_env_with(
            &InheritingHook,
            Some("42"),
            false,
            |_| panic!("inheriting hooks must not probe an owner"),
            |_| panic!("inheriting hooks must not read an owner env"),
        )
        .unwrap()
        .is_none()
    );
    assert!(
        hook_owner_env_with(
            &ScrubbedHook,
            Some("42"),
            true,
            |_| panic!("restored hooks must not probe again"),
            |_| panic!("restored hooks must not read an owner env"),
        )
        .unwrap()
        .is_none()
    );
    for pid in [None, Some("bad"), Some("0"), Some("1")] {
        assert!(
            hook_owner_env_with(
                &ScrubbedHook,
                pid,
                false,
                |_| panic!("invalid pids must not be probed"),
                |_| panic!("invalid pids must not read an owner env"),
            )
            .is_err()
        );
    }
    for comm in [None, Some("zsh".to_owned())] {
        assert!(
            hook_owner_env_with(
                &ScrubbedHook,
                Some("42"),
                false,
                |_| comm.clone(),
                |_| { panic!("unverified owners must not supply an env") }
            )
            .is_err()
        );
    }
    assert!(
        hook_owner_env_with(
            &ScrubbedHook,
            Some("42"),
            false,
            |_| Some("codex".to_owned()),
            |_| None,
        )
        .is_err()
    );
    let mut probes = 0;
    assert!(
        hook_owner_env_with(
            &ScrubbedHook,
            Some("42"),
            false,
            |_| {
                probes += 1;
                Some(if probes == 1 { "codex" } else { "zsh" }.to_owned())
            },
            |_| Some(owner_env()),
        )
        .is_err(),
        "an owner that changed during the env read must not be restored"
    );
}

#[test]
fn every_descriptor_keeps_editing_a_subset_of_mutating() {
    for adapter in BUILTINS {
        let definition = adapter.spec();
        for tool in definition.tools.editing {
            assert!(
                definition.tools.mutating.contains(tool),
                "{}: editing tool {tool} missing from the mutating set",
                definition.kind,
            );
        }
    }
}

#[test]
fn joined_prompt_preserves_leading_dash_and_spaces() {
    let launch = LaunchSpec {
        program: Some("agent"),
        fixed_args: &["chat"],
        prompt: PromptStyle::JoinedFlag("--query"),
        ..LaunchSpec::EMPTY
    };
    assert_eq!(
        launch.launch_command(&["--cli".into()], Some("-x test")),
        Some(vec![
            "agent".into(),
            "chat".into(),
            "--cli".into(),
            "--query=-x test".into()
        ])
    );
    for prompt in [None, Some("")] {
        assert_eq!(
            launch.launch_command(&[], prompt),
            Some(vec!["agent".into(), "chat".into()])
        );
    }
}

#[test]
fn resume_prompt_renders_only_where_the_resume_declares_a_slot() {
    let flagged = LaunchSpec {
        resume_prompt: PromptStyle::Flag("--prompt"),
        ..LaunchSpec::EMPTY
    };
    let claude = crate::agents::registry::spec_by_kind("claude").unwrap();
    assert_eq!(
        [
            flagged.resume_prompt_args("-x go"),
            LaunchSpec::EMPTY.resume_prompt_args("go"),
            claude.launch.resume_prompt_args("go"),
        ],
        [Some(vec!["--prompt".into(), "-x go".into()]), None, None]
    );
}

#[test]
fn prompt_flag_suffix_is_conditional_on_nonempty_prompt() {
    let launch = LaunchSpec {
        program: Some("agent"),
        fixed_args: &["--fixed"],
        prompt: PromptStyle::FlagWithSuffix {
            flag: "--prompt",
            suffix: &["--format", "jsonl"],
        },
        ..LaunchSpec::EMPTY
    };
    let extra = ["--verbose".to_owned()];
    assert_eq!(
        launch.launch_command(&extra, Some("review")),
        Some(
            [
                "agent",
                "--fixed",
                "--verbose",
                "--prompt",
                "review",
                "--format",
                "jsonl",
            ]
            .map(ToOwned::to_owned)
            .to_vec()
        )
    );
    for prompt in [None, Some("")] {
        assert_eq!(
            launch.launch_command(&extra, prompt),
            Some(
                ["agent", "--fixed", "--verbose"]
                    .map(ToOwned::to_owned)
                    .to_vec()
            )
        );
    }
}

#[test]
fn descriptor_classifies_mutating_editing_and_blocking_tools() {
    let claude = crate::agents::registry::spec_by_kind("claude").unwrap();
    let effect = |name| claude.tool_effect(&json!({ "tool_name": name }));
    assert_eq!(effect("Edit"), ToolEffect::Editing);
    assert_eq!(effect("Bash"), ToolEffect::Mutating);
    assert_eq!(effect("Read"), ToolEffect::Observed);
    assert_eq!(claude.tool_effect(&json!({})), ToolEffect::Observed);
    assert_eq!(effect("Write"), ToolEffect::Editing);
    assert_eq!(
        claude.blocking_tool_kind(Some("ExitPlanMode")),
        Some(AskKind::PlanApproval)
    );
    assert_eq!(
        claude.blocking_tool_kind(Some("AskUserQuestion")),
        Some(AskKind::Question)
    );
    assert_eq!(claude.blocking_tool_kind(Some("request_user_input")), None);

    let codex = crate::agents::registry::spec_by_kind("codex").unwrap();
    assert_eq!(
        codex.tool_effect(&json!({ "tool_name": "apply_patch" })),
        ToolEffect::Editing
    );
    assert_eq!(
        codex.tool_effect(&json!({ "tool_name": "shell" })),
        ToolEffect::Mutating
    );
    assert_eq!(
        codex.blocking_tool_kind(Some("request_user_input")),
        Some(AskKind::Question)
    );
    assert_eq!(codex.blocking_tool_kind(Some("ExitPlanMode")), None);
    assert_eq!(codex.blocking_tool_kind(Some("update_plan")), None);
    assert_eq!(codex.blocking_tool_kind(None), None);
}

#[test]
fn tool_signature_is_canonical_and_argument_sensitive() {
    let claude = crate::agents::registry::spec_by_kind("claude").unwrap();
    let ordered = claude
        .tool_signature(&json!({
            "tool_name": "Bash",
            "tool_input": { "command": "cargo check", "timeout": 30 }
        }))
        .expect("Claude signature");
    let reordered = claude
        .tool_signature(&json!({
            "tool_input": { "timeout": 30, "command": "cargo check" },
            "tool_name": "Bash"
        }))
        .expect("reordered Claude signature");
    let changed = claude
        .tool_signature(&json!({
            "tool_name": "Bash",
            "tool_input": { "command": "cargo test", "timeout": 30 }
        }))
        .expect("changed Claude signature");

    assert_eq!(ordered, reordered);
    assert_ne!(ordered, changed);
}

#[test]
fn tool_signature_covers_each_reachable_adapter() {
    for (kind, payload, expected) in [
        (
            "claude",
            json!({
                "tool_name": "Bash",
                "tool_input": {"command": "cargo check", "timeout": 30}
            }),
            "b5b6f4d3b2a47915",
        ),
        (
            "codex",
            json!({"tool_name": "exec_command", "tool_input": {"cmd": "cargo check"}}),
            "934fb6c158c4e4bb",
        ),
    ] {
        let spec = crate::agents::registry::spec_by_kind(kind).unwrap();
        assert_eq!(
            spec.tool_signature(&payload).as_deref(),
            Some(expected),
            "{kind} hook payload"
        );
    }

    let opencode = crate::agents::registry::spec_by_kind("opencode").unwrap();
    assert_eq!(
        opencode.tool_signature(&json!({
            "tool_name": "bash",
            "input": {"command": "cargo check"}
        })),
        None
    );
    let claude = crate::agents::registry::spec_by_kind("claude").unwrap();
    assert_eq!(claude.tool_signature(&json!({"tool_name": "Bash"})), None);
}

#[test]
fn tool_signature_rejects_empty_names() {
    let claude = crate::agents::registry::spec_by_kind("claude").unwrap();
    for name in ["", "   "] {
        assert_eq!(
            claude.tool_signature(&json!({
                "tool_name": name,
                "tool_input": {"command": "cargo check"}
            })),
            None
        );
    }
}

#[test]
fn target_triple_binary_names_still_name_the_agent_kind() {
    for name in [
        "codex",
        "codex-aarch64-apple-darwin",
        "codex-x86_64-apple-darwin",
        "codex-x86_64-unknown-linux-musl",
        "codex-aarch64-unknown-linux-gnu",
        "codex-aarch64-a",
    ] {
        assert!(program_names_kind(name, "codex"), "{name}");
    }

    for name in ["codexfoo", "codex-plan", "codex-appserver-stub", "node"] {
        assert!(!program_names_kind(name, "codex"), "{name}");
    }
}

#[test]
fn descriptor_run_names_include_launchers_and_target_triples() {
    let codex = crate::agents::registry::spec_by_kind("codex").unwrap();

    assert!(codex.runs_as("codex"));
    assert!(codex.runs_as("node"));
    assert!(codex.runs_as("codex-aarch64-a"));
    assert!(!codex.runs_as("zsh"));
}

fn spec_with_process_names(process_names: &'static [&'static str]) -> super::AgentSpec {
    let base = crate::agents::registry::spec_by_kind("claude").unwrap();
    super::AgentSpec {
        kind: base.kind,
        aliases: base.aliases,
        display_name: base.display_name,
        brand: super::Brand {
            emblem: base.brand.emblem,
            color: base.brand.color,
            color_rgb: base.brand.color_rgb,
        },
        plan_label: super::PlanLabel::TitleCaseOnly,
        plan_capacities: None,
        expected_windows: base.expected_windows,
        tools: super::ToolClassification {
            input_key: base.tools.input_key,
            mutating: base.tools.mutating,
            editing: base.tools.editing,
            blocking: base.tools.blocking,
        },
        capabilities: base.capabilities,
        coverage: base.coverage,
        user_coverage: base.user_coverage,
        lifecycle_hooks: base.lifecycle_hooks,
        default_context_window: base.default_context_window,
        default_model: base.default_model,
        process_names,
        bin_names: base.bin_names,
        bin_identity: base.bin_identity,
        extra_bin_dirs: base.extra_bin_dirs,
        thread_key: base.thread_key,
        launch: base.launch,
        actions: base.actions,
        host_skills: crate::agents::skills::HostSkills::Unsupported,
        tool_rules: crate::agents::skills::ToolRules::Unsupported,
    }
}

#[test]
fn versioned_path_process_names_match_only_trailing_path_components() {
    let claude = crate::agents::registry::spec_by_kind("claude").unwrap();
    let minimax = crate::agents::registry::spec_by_kind("minimax").unwrap();
    let muse = crate::agents::registry::spec_by_kind("muse").unwrap();
    let kiro = crate::agents::registry::spec_by_kind("kiro").unwrap();
    let leading_slash = spec_with_process_names(&["/foo"]);
    let leading_slash_version = spec_with_process_names(&["/<version>"]);
    let trailing_slash = spec_with_process_names(&["foo/"]);

    let cases = [
        (
            "claude versioned home path",
            claude.runs_from_path("/home/u/.local/share/claude/versions/2.1.341"),
            true,
        ),
        (
            "claude versioned custom prefix",
            claude.runs_from_path("/opt/custom/claude/versions/2.1.341"),
            true,
        ),
        (
            "claude versioned relative path",
            claude.runs_from_path("claude/versions/2.1.341"),
            true,
        ),
        (
            "claude versioned curdir relative path",
            claude.runs_from_path("./claude/versions/2.1.341"),
            true,
        ),
        (
            "claude prerelease version",
            claude.runs_from_path("/home/u/.local/share/claude/versions/2.1.341-rc1"),
            true,
        ),
        (
            "wrong parent directory",
            claude.runs_from_path("/opt/other/versions/2.1.341"),
            false,
        ),
        (
            "prefix-colliding parent directory",
            claude.runs_from_path("/x/notclaude/versions/2.1.341"),
            false,
        ),
        (
            "non-version helper in versions dir",
            claude.runs_from_path("/x/claude/versions/helper.sh"),
            false,
        ),
        (
            "target-triple parent directory",
            claude.runs_from_path("/x/claude-aarch64/versions/2.1.341"),
            false,
        ),
        (
            "extra nested directory under versions",
            claude.runs_from_path("/x/claude/versions/sub/2.1.341"),
            false,
        ),
        (
            "missing claude parent component",
            claude.runs_from_path("versions/2.1.341"),
            false,
        ),
        (
            "missing versions component",
            claude.runs_from_path("claude/2.1.341"),
            false,
        ),
        (
            "claude bare name via runs_from_path",
            claude.runs_from_path("claude"),
            false,
        ),
        (
            "bare version via runs_from_path",
            claude.runs_from_path("2.1.341"),
            false,
        ),
        (
            "claude plain binary path via runs_from_path",
            claude.runs_from_path("/usr/local/bin/claude"),
            false,
        ),
        ("claude bare name", claude.runs_as("claude"), true),
        ("bare version comm", claude.runs_as("2.1.341"), false),
        (
            "minimax comm with slash",
            minimax.runs_as("worker/node"),
            false,
        ),
        (
            "claude comm with slash",
            claude.runs_as("foo/claude"),
            false,
        ),
        (
            "claude plain binary path via runs_as",
            claude.runs_as("/usr/local/bin/claude"),
            false,
        ),
        (
            "claude versioned path via runs_as",
            claude.runs_as("claude/versions/2.1.341"),
            false,
        ),
        (
            "muse versioned binary basename",
            muse.runs_as("muse-bin-1.4.9"),
            true,
        ),
        (
            "muse versioned binary full path via runs_as",
            muse.runs_as("/opt/muse/muse-bin-1.4.9"),
            false,
        ),
        ("muse bare version", muse.runs_as("1.4.9"), false),
        (
            "kiro runtime binary basename",
            kiro.runs_as("kiro-cli-chat"),
            true,
        ),
        (
            "kiro runtime binary full path via runs_as",
            kiro.runs_as("/usr/bin/kiro-cli-chat"),
            false,
        ),
        (
            "malformed /foo against foo via runs_as",
            leading_slash.runs_as("foo"),
            false,
        ),
        (
            "malformed /foo against foo via runs_from_path",
            leading_slash.runs_from_path("foo"),
            false,
        ),
        (
            "malformed /foo against /elsewhere/foo via runs_as",
            leading_slash.runs_as("/elsewhere/foo"),
            false,
        ),
        (
            "malformed /foo against /elsewhere/foo via runs_from_path",
            leading_slash.runs_from_path("/elsewhere/foo"),
            false,
        ),
        (
            "malformed /<version> against 2.1.341 via runs_as",
            leading_slash_version.runs_as("2.1.341"),
            false,
        ),
        (
            "malformed /<version> against 2.1.341 via runs_from_path",
            leading_slash_version.runs_from_path("2.1.341"),
            false,
        ),
        (
            "malformed /<version> against /x/2.1.341 via runs_as",
            leading_slash_version.runs_as("/x/2.1.341"),
            false,
        ),
        (
            "malformed /<version> against /x/2.1.341 via runs_from_path",
            leading_slash_version.runs_from_path("/x/2.1.341"),
            false,
        ),
        (
            "malformed foo/ against /x/foo/bar via runs_as",
            trailing_slash.runs_as("/x/foo/bar"),
            false,
        ),
        (
            "malformed foo/ against /x/foo/bar via runs_from_path",
            trailing_slash.runs_from_path("/x/foo/bar"),
            false,
        ),
        (
            "malformed foo/ against /x/foo/-x86_64 via runs_as",
            trailing_slash.runs_as("/x/foo/-x86_64"),
            false,
        ),
        (
            "malformed foo/ against /x/foo/-x86_64 via runs_from_path",
            trailing_slash.runs_from_path("/x/foo/-x86_64"),
            false,
        ),
    ];

    let actual: Vec<_> = cases
        .iter()
        .map(|&(label, matched, _)| (label, matched))
        .collect();
    let expected: Vec<_> = cases
        .iter()
        .map(|&(label, _, expected)| (label, expected))
        .collect();
    assert_eq!(actual, expected);
}

#[test]
fn attach_context_cost_merges_price_without_clobbering_non_dollar_metrics() {
    use std::sync::Arc;
    use std::sync::atomic::{AtomicUsize, Ordering};

    let prices = Arc::new(crate::agents::PriceBook::from_litellm_json(
        r#"{"claude-sonnet-4-6":{"input_cost_per_token":0.000003,"output_cost_per_token":0.000015,"cache_creation_input_token_cost":0.00000375,"cache_read_input_token_cost":0.0000003,"max_input_tokens":1000000}}"#,
    ));
    let loads = AtomicUsize::new(0);
    let price_loader = || {
        loads.fetch_add(1, Ordering::Relaxed);
        Arc::clone(&prices)
    };

    let copilot = crate::agents::registry::definition_by_kind("copilot").unwrap();
    let payload = json!({
        "session_id": "copilot-session",
        "model": {"id": "claude-sonnet-4-6"},
        "context_window": {
            "total_input_tokens": 20000,
            "total_output_tokens": 1000,
            "total_cache_write_tokens": 2000,
            "total_cache_read_tokens": 8000
        },
        "cost": {"total_lines_added": 7, "total_lines_removed": 2}
    });
    let mut context = copilot
        .observe_context("copilot", &payload)
        .unwrap()
        .context;
    copilot.attach_context_cost(&payload, &price_loader, &mut context);
    let cost = context.cost.expect("copilot cost attached");
    assert!((cost.total_cost_usd.unwrap() - 0.0549).abs() < 1e-12);
    assert_eq!(cost.coverage, crate::agents::CostCoverage::Session);
    assert_eq!(cost.total_lines_added, Some(7));
    assert_eq!(cost.total_lines_removed, Some(2));
    assert_eq!(loads.load(Ordering::Relaxed), 1);

    let unpriced = json!({
        "session_id": "copilot-session",
        "model": {"id": "unknown-model"},
        "context_window": {"total_input_tokens": 100, "total_output_tokens": 10},
        "cost": {"total_lines_added": 3}
    });
    let mut unpriced_ctx = copilot
        .observe_context("copilot", &unpriced)
        .unwrap()
        .context;
    copilot.attach_context_cost(&unpriced, &price_loader, &mut unpriced_ctx);
    let unpriced_cost = unpriced_ctx.cost.expect("lines metric preserved");
    assert_eq!(unpriced_cost.total_cost_usd, None);
    assert_eq!(unpriced_cost.total_lines_added, Some(3));

    let claude = crate::agents::registry::definition_by_kind("claude").unwrap();
    let claude_payload = json!({
        "session_id": "claude-session",
        "model": {"id": "claude-sonnet-4-6"}
    });
    let mut claude_ctx = claude
        .observe_context("claude", &claude_payload)
        .unwrap()
        .context;
    let before = loads.load(Ordering::Relaxed);
    claude.attach_context_cost(&claude_payload, &price_loader, &mut claude_ctx);
    assert_eq!(loads.load(Ordering::Relaxed), before);
}

#[test]
fn attach_model_context_window_seeds_once_and_respects_prior_and_unreadable_state() {
    use std::sync::Arc;
    use std::sync::atomic::{AtomicUsize, Ordering};

    let claude = crate::agents::registry::definition_by_kind("claude").unwrap();
    let prices = Arc::new(crate::agents::PriceBook::from_litellm_json(
        r#"{"claude-sonnet-4-6":{"input_cost_per_token":0.000003,"output_cost_per_token":0.000015,"cache_creation_input_token_cost":0.00000375,"cache_read_input_token_cost":0.0000003,"max_input_tokens":1000000}}"#,
    ));
    let session = crate::ids::AgentSessionId::from("sess-1");
    let make_obs = |agent_id: Option<crate::ids::AgentSessionId>, model: Option<&str>| {
        let mut obs = crate::agents::AgentLifecycleObservation::new(
            agent_id,
            crate::agents::LifecycleSignal::TurnStarted { turn_id: None },
        );
        obs.launch.model = model.map(str::to_owned);
        obs
    };

    let mut unseen = make_obs(Some(session.clone()), Some("claude-sonnet-4-6"));
    claude.attach_model_context_window(
        &mut unseen,
        || Some(Arc::new(Vec::new())),
        || Arc::clone(&prices),
    );
    assert_eq!(unseen.usage.context_window, Some(1_000_000));

    let mut unset_prior =
        crate::agents::AgentState::stub("claude", "sess-1", crate::agents::AgentStatus::Running);
    unset_prior.usage.context_window = None;
    let mut on_unset = make_obs(Some(session.clone()), Some("claude-sonnet-4-6"));
    claude.attach_model_context_window(
        &mut on_unset,
        || Some(Arc::new(vec![unset_prior])),
        || Arc::clone(&prices),
    );
    assert_eq!(on_unset.usage.context_window, Some(1_000_000));

    let mut established_prior =
        crate::agents::AgentState::stub("claude", "sess-1", crate::agents::AgentStatus::Running);
    established_prior.usage.context_window = Some(200_000);
    let price_calls = AtomicUsize::new(0);
    let mut on_established = make_obs(Some(session.clone()), Some("claude-sonnet-4-6"));
    claude.attach_model_context_window(
        &mut on_established,
        || Some(Arc::new(vec![established_prior])),
        || {
            price_calls.fetch_add(1, Ordering::Relaxed);
            Arc::clone(&prices)
        },
    );
    assert_eq!(on_established.usage.context_window, None);
    assert_eq!(price_calls.load(Ordering::Relaxed), 0);

    let mut on_unreadable = make_obs(Some(session.clone()), Some("claude-sonnet-4-6"));
    claude.attach_model_context_window(
        &mut on_unreadable,
        || None,
        || {
            price_calls.fetch_add(1, Ordering::Relaxed);
            Arc::clone(&prices)
        },
    );
    assert_eq!(on_unreadable.usage.context_window, None);
    assert_eq!(price_calls.load(Ordering::Relaxed), 0);

    let prior_calls = AtomicUsize::new(0);
    for mut obs in [
        make_obs(None, Some("claude-sonnet-4-6")),
        make_obs(Some(session.clone()), None),
        {
            let mut already = make_obs(Some(session), Some("claude-sonnet-4-6"));
            already.usage.context_window = Some(500_000);
            already
        },
    ] {
        let before_window = obs.usage.context_window;
        claude.attach_model_context_window(
            &mut obs,
            || {
                prior_calls.fetch_add(1, Ordering::Relaxed);
                Some(Arc::new(Vec::new()))
            },
            || {
                price_calls.fetch_add(1, Ordering::Relaxed);
                Arc::clone(&prices)
            },
        );
        assert_eq!(obs.usage.context_window, before_window);
    }
    assert_eq!(prior_calls.load(Ordering::Relaxed), 0);
    assert_eq!(price_calls.load(Ordering::Relaxed), 0);
}

#[test]
fn every_checked_effort_list_ascends_along_the_canonical_scale() {
    use super::{PresetField, StaticPresetMatcher};

    let mut checked = 0;
    for definition in crate::agents::all_definitions() {
        let Some(StaticPresetMatcher::ValueFlag { values, .. }) = definition
            .spec()
            .launch
            .static_preset_matcher(PresetField::Effort)
        else {
            continue;
        };
        let ranks: Vec<Option<usize>> = values
            .iter()
            .map(|level| {
                super::CANONICAL_EFFORT_SCALE
                    .iter()
                    .position(|known| known == level)
            })
            .collect();
        assert!(
            ranks.iter().all(Option::is_some) && ranks.is_sorted_by(|left, right| left < right),
            "{} effort levels {values:?} must ascend along the canonical scale",
            definition.spec().kind
        );
        checked += 1;
    }
    assert!(checked >= 2, "expected Hermes and Antigravity effort lists");
}

#[test]
fn toggle_serializes_as_bool_or_auto_and_accepts_legacy_unset() {
    use super::Toggle;

    assert_eq!(serde_json::to_value(Toggle::On).unwrap(), json!(true));
    assert_eq!(serde_json::to_value(Toggle::Off).unwrap(), json!(false));
    assert_eq!(serde_json::to_value(Toggle::Auto).unwrap(), json!("auto"));

    for (wire, expected) in [
        (json!(true), Toggle::On),
        (json!("on"), Toggle::On),
        (json!("TRUE"), Toggle::On),
        (json!("yes"), Toggle::On),
        (json!("y"), Toggle::On),
        (json!(false), Toggle::Off),
        (json!("off"), Toggle::Off),
        (json!("FALSE"), Toggle::Off),
        (json!("no"), Toggle::Off),
        (json!("n"), Toggle::Off),
        (json!("auto"), Toggle::Auto),
        (json!("unset"), Toggle::Auto),
        (json!("UNSET"), Toggle::Auto),
    ] {
        assert_eq!(
            serde_json::from_value::<Toggle>(wire.clone()).unwrap(),
            expected,
            "{wire}"
        );
    }
    assert!(serde_json::from_value::<Toggle>(json!("sometimes")).is_err());
}

#[test]
fn take_fast_settings_prefers_on_before_off() {
    let claude = crate::agents::spec_by_kind("claude").unwrap().launch;
    let on = claude.fast_args(true).unwrap();
    let off = claude.fast_args(false).unwrap();

    for mut argv in [
        [
            vec!["--model".to_owned(), "opus".to_owned()],
            off.clone(),
            on.clone(),
        ]
        .concat(),
        [
            vec!["--model".to_owned(), "opus".to_owned()],
            on,
            off.clone(),
        ]
        .concat(),
    ] {
        assert_eq!(claude.take_fast_settings(&mut argv), Some(true));
        assert_eq!(argv, vec!["--model", "opus"]);
    }

    let mut only_off = [vec!["--model".to_owned(), "opus".to_owned()], off].concat();
    assert_eq!(claude.take_fast_settings(&mut only_off), Some(false));
    assert_eq!(only_off, vec!["--model", "opus"]);

    let codex = crate::agents::spec_by_kind("codex").unwrap().launch;
    let mut codex_fast = codex.fast_args(true).unwrap();
    let before = codex_fast.clone();
    assert_eq!(codex.take_fast_settings(&mut codex_fast), None);
    assert_eq!(codex_fast, before);
}
