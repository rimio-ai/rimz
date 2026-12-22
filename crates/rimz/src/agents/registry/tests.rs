use super::*;
use crate::agents::DeliverRecipes;
use crate::agents::{AgentStatus, ConcernCoverage, IntegrationConcern};
use crate::ids::AgentKind;
use crate::pane::keys::{KeyStep, NamedKey};

#[test]
fn mini_runtime_keeps_kind_lookup_separate() {
    let actual = ["opencode-mini", "opencode", "mcode", "absent"].map(|name| {
        find_runtime(name).map(|runtime| {
            (
                runtime.kind(),
                runtime.name(),
                runtime.variant.map(|variant| variant.args),
                std::ptr::eq(runtime.definition, find_definition(runtime.kind()).unwrap()),
            )
        })
    });
    assert_eq!(
        actual,
        [
            Some(("opencode", "opencode-mini", Some(["mini"].as_slice()), true)),
            Some(("opencode", "opencode", None, true)),
            Some(("minimax", "minimax", None, true)),
            None,
        ]
    );
    assert!(find_definition("opencode-mini").is_none());
    assert!(runtime_names().any(|name| name == "opencode-mini"));
    assert!(!known_kinds().any(|name| name == "opencode-mini"));
}

#[test]
fn native_compaction_applies_provider_caps() {
    let cases = [
        ("claude", 372_000, 1_000_000, Some(372_000)),
        ("claude", 200_000, 200_000, None),
        ("claude", 272_000, 200_000, None),
        ("codex", 272_000, 258_400, Some(244_800)),
        ("codex", 300_000, 258_400, Some(244_800)),
        ("codex", 372_000, 828_400, Some(372_000)),
        ("codex", 300_000, 272_000, Some(257_683)),
        ("codex", 200_000, 258_400, Some(200_000)),
        ("codex", 1_000_000, 950_000, Some(900_000)),
        ("amp", 100_000, 200_000, None),
        ("process-plugin", 100_000, 200_000, None),
    ];
    let actual: Vec<_> = cases
        .iter()
        .map(|&(kind, configured, window, _)| {
            native_compaction(kind, Some(configured), window, None, None).map(|limits| limits.point)
        })
        .collect();
    assert_eq!(actual, cases.map(|(_, _, _, expected)| expected));
}

#[test]
fn native_compaction_separates_the_trigger_from_model_capacity() {
    use crate::agents::context::ModelContextLimits;
    let limits = ModelContextLimits {
        model: "gpt-6.1-sol".into(),
        max_window: Some(872_000),
        usable_percent: Some(95),
        own_compact_limit: Some(300_000),
    };
    let expected = |point, capacity, raw_window, lowered| {
        Some(NativeCompaction {
            point,
            capacity,
            raw_window,
            lowered,
        })
    };
    let cases = [
        (
            Some(372_000),
            828_400,
            Some(limits.clone()),
            expected(372_000, 872_000, 872_000, None),
        ),
        (
            Some(372_000),
            258_400,
            Some(limits.clone()),
            expected(244_800, 872_000, 272_000, Some(372_000)),
        ),
        (
            None,
            828_400,
            Some(limits.clone()),
            expected(300_000, 872_000, 872_000, None),
        ),
        (
            None,
            828_400,
            Some(ModelContextLimits {
                own_compact_limit: None,
                ..limits.clone()
            }),
            expected(784_800, 872_000, 872_000, None),
        ),
        (
            Some(372_000),
            258_400,
            Some(ModelContextLimits {
                max_window: None,
                ..limits.clone()
            }),
            expected(244_800, 272_000, 272_000, Some(372_000)),
        ),
        (
            Some(372_000),
            258_400,
            None,
            expected(244_800, 272_000, 272_000, Some(372_000)),
        ),
        (
            Some(372_000),
            217_600,
            Some(ModelContextLimits {
                usable_percent: Some(80),
                ..limits
            }),
            expected(217_600, 872_000, 272_000, Some(372_000)),
        ),
    ];
    let actual: Vec<_> = cases
        .iter()
        .map(|(count, window, limits, _)| {
            native_compaction("codex", *count, *window, Some(1_048_576), limits.as_ref())
        })
        .collect();
    assert_eq!(actual, cases.map(|(_, _, _, expected)| expected));
}

#[test]
fn auto_compact_enforcer_pins_every_builtin() {
    let actual: Vec<_> = BUILTINS
        .iter()
        .map(|adapter| (adapter.spec().kind, auto_compact_enforcer(adapter)))
        .collect();
    let expected: Vec<_> = BUILTINS
        .iter()
        .map(|adapter| {
            let kind = adapter.spec().kind;
            let enforcer = match kind {
                "claude" | "codex" => Some(AutoCompactEnforcer::Native),
                "antigravity" | "grok" | "pi" => Some(AutoCompactEnforcer::Rimz),
                _ => None,
            };
            (kind, enforcer)
        })
        .collect();
    assert_eq!(actual, expected);

    let _plugins = overlay_standard_test_plugins();
    let plugin_actual: Vec<_> = ["testbot", "minimalbot"]
        .into_iter()
        .map(|kind| {
            let adapter = find_definition(kind).expect("overlaid test plugin");
            (kind, auto_compact_enforcer(adapter))
        })
        .collect();
    assert_eq!(plugin_actual, [("testbot", None), ("minimalbot", None)]);
}

fn pi_with_deliver(deliver: Option<DeliverRecipes>) -> AgentDefinition {
    use crate::agents::ActionRecipes;
    use crate::agents::capabilities::*;

    struct Stub(&'static AgentSpec);
    impl CoreCapability for Stub {
        fn spec(&self) -> &'static AgentSpec {
            self.0
        }
    }
    impl HookCapability for Stub {}
    impl LaunchCapability for Stub {}
    impl SessionCapability for Stub {}
    impl TranscriptCapability for Stub {}
    impl ContextCapability for Stub {}
    impl AccountCapability for Stub {}
    impl SpendingCapability for Stub {}
    impl RuntimeControlCapability for Stub {}
    impl InstallationCapability for Stub {}

    let base = find_definition("pi").expect("pi is a built-in").spec();
    let spec = AgentSpec {
        kind: base.kind,
        aliases: base.aliases,
        display_name: base.display_name,
        brand: crate::agents::definition::Brand {
            emblem: base.brand.emblem,
            color: base.brand.color,
            color_rgb: base.brand.color_rgb,
        },
        plan_label: crate::agents::definition::PlanLabel::TitleCaseOnly,
        plan_capacities: None,
        expected_windows: base.expected_windows,
        tools: crate::agents::definition::ToolClassification {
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
        process_names: base.process_names,
        bin_names: base.bin_names,
        bin_identity: base.bin_identity,
        extra_bin_dirs: base.extra_bin_dirs,
        thread_key: base.thread_key,
        launch: base.launch,
        actions: ActionRecipes {
            deliver,
            compact: base.actions.compact,
        },
        host_skills: crate::agents::skills::HostSkills::Unsupported,
        tool_rules: crate::agents::skills::ToolRules::Unsupported,
    };
    AgentDefinition::new(Box::leak(Box::new(Stub(Box::leak(Box::new(spec))))))
}

const VERIFIED_RECIPES: DeliverRecipes = DeliverRecipes {
    send_now: Some(&[KeyStep::now(NamedKey::Enter)]),
    queue: Some(&[KeyStep::now(NamedKey::Enter)]),
    slash_command: Some(&[KeyStep::now(NamedKey::Enter)]),
    interrupt: Some(&[KeyStep::now(NamedKey::Escape)]),
};

#[test]
fn auto_compact_enforcer_requires_verified_interrupt_plan() {
    use crate::agents::{ActionPlan, DeliverRequest};

    let verified = pi_with_deliver(Some(VERIFIED_RECIPES));
    let fallback = pi_with_deliver(None);
    let no_interrupt = pi_with_deliver(Some(DeliverRecipes {
        interrupt: None,
        ..VERIFIED_RECIPES
    }));

    for def in [&verified, &fallback, &no_interrupt] {
        assert_eq!(soft_compact_skip(def), None);
        assert!(def.spec().launch.presets.auto_compact.is_none());
        assert!(!def.spec().launch.native_auto_compact);
    }
    assert_eq!(
        auto_compact_enforcer(&verified),
        Some(AutoCompactEnforcer::Rimz)
    );
    assert_eq!(auto_compact_enforcer(&fallback), None);
    assert_eq!(
        fallback.plan_deliver(DeliverRequest::Interrupt),
        ActionPlan::UnverifiedFallback(&[KeyStep::now(NamedKey::Escape)][..])
    );
    assert_eq!(
        fallback.plan_deliver(DeliverRequest::SendNow).recipe(),
        Some(&[KeyStep::now(NamedKey::Enter)][..])
    );
    assert_eq!(auto_compact_enforcer(&no_interrupt), None);
    assert_eq!(
        no_interrupt.plan_deliver(DeliverRequest::Interrupt),
        ActionPlan::Unsupported
    );
}

#[test]
fn action_report_marks_a_none_deliver_member_adapter_unsupported() {
    use crate::agents::action_report::{
        ActionFamily, ActionSupport, ActionVariant, UnsupportedReason, action_report,
    };

    let no_interrupt = pi_with_deliver(Some(DeliverRecipes {
        interrupt: None,
        ..VERIFIED_RECIPES
    }));
    let deliver: Vec<_> = action_report(&no_interrupt)
        .into_iter()
        .filter(|(variant, _)| variant.family() == ActionFamily::Deliver)
        .collect();
    assert_eq!(
        deliver,
        [
            (ActionVariant::DeliverSendNow, ActionSupport::Available),
            (ActionVariant::DeliverQueue, ActionSupport::Available),
            (ActionVariant::DeliverSlashCommand, ActionSupport::Available),
            (
                ActionVariant::DeliverInterrupt,
                ActionSupport::Unsupported(UnsupportedReason::AdapterUnsupported),
            ),
        ]
    );
}

#[test]
fn native_compaction_reports_rimz_enforced_ceiling_under_window() {
    assert_eq!(
        native_compaction("antigravity", Some(372_000), 1_000_000, None, None),
        Some(NativeCompaction {
            point: 372_000,
            capacity: 1_000_000,
            raw_window: 1_000_000,
            lowered: None,
        })
    );
    for (configured, window) in [
        (None, 1_000_000),
        (Some(0), 1_000_000),
        (Some(1_000_000), 1_000_000),
        (Some(1_200_000), 1_000_000),
        (Some(372_000), 0),
    ] {
        assert_eq!(
            native_compaction("antigravity", configured, window, None, None),
            None,
            "configured={configured:?}, window={window}"
        );
    }
}

#[test]
fn native_compaction_preserves_claude_and_unsupported_kinds() {
    assert_eq!(
        native_compaction("claude", Some(372_000), 1_000_000, Some(400_000), None),
        Some(NativeCompaction {
            point: 372_000,
            capacity: 1_000_000,
            raw_window: 1_000_000,
            lowered: None,
        })
    );
    for (kind, count) in [
        ("claude", None),
        ("claude", Some(200_000)),
        ("claude", Some(272_000)),
        ("amp", Some(100_000)),
        ("process-plugin", Some(100_000)),
    ] {
        assert_eq!(native_compaction(kind, count, 200_000, None, None), None);
    }
}

#[test]
fn native_compaction_answers_nothing_for_a_zero_window() {
    for (kind, configured) in [
        ("claude", Some(100_000)),
        ("codex", None),
        ("opencode", None),
    ] {
        assert_eq!(
            native_compaction(kind, configured, 0, None, None),
            None,
            "{kind}"
        );
    }
}

#[test]
fn opencode_compaction_predicts_the_default_ceiling_and_published_capacity() {
    for configured in [None, Some(1), Some(2_000_000)] {
        let cases = [
            (983_010, Some(1_048_576), 835_559),
            (200_000, Some(400_000), 170_000),
            (20_000, None, 17_000),
            (32_000, None, 16_000),
        ];
        let actual = cases.map(|(window, capacity, _)| {
            native_compaction("opencode", configured, window, capacity, None)
        });
        let expected = cases.map(|(window, capacity, point)| {
            Some(NativeCompaction {
                point,
                capacity: capacity.unwrap_or(window),
                raw_window: window,
                lowered: None,
            })
        });
        assert_eq!(actual, expected);
    }
}

#[test]
fn a_rimz_enforced_ceiling_under_the_window_is_the_compaction_point() {
    assert_eq!(
        native_compaction("pi", Some(272_000), 400_000, None, None),
        Some(NativeCompaction {
            point: 272_000,
            capacity: 400_000,
            raw_window: 400_000,
            lowered: None,
        })
    );
    assert_eq!(
        native_compaction("opencode", Some(272_000), 983_010, Some(1_048_576), None)
            .map(|native| native.point),
        Some(835_559),
        "a kind RimZ does not enforce keeps the provider's own point"
    );
}

#[test]
fn prompt_cache_lifetimes_are_provider_defaults() {
    use crate::agents::context::{PromptCacheLifetime, SignIn};
    use std::time::Duration;
    let sign_ins = [Some(SignIn::Subscription), Some(SignIn::ApiKey), None];
    let actual: Vec<_> = ["claude", "codex", "antigravity", "amp"]
        .into_iter()
        .map(|kind| {
            sign_ins.map(|sign_in| find_definition(kind).unwrap().prompt_cache_ttl(sign_in))
        })
        .collect();
    assert_eq!(
        actual,
        [
            [Some(PromptCacheLifetime::For(Duration::from_secs(3600))); 3],
            [
                Some(PromptCacheLifetime::For(Duration::from_secs(43200))),
                Some(PromptCacheLifetime::For(Duration::from_secs(1800))),
                Some(PromptCacheLifetime::For(Duration::from_secs(1800)))
            ],
            [Some(PromptCacheLifetime::Off); 3],
            [None; 3],
        ]
    );
    for definition in all_definitions() {
        for ttl in sign_ins.into_iter().filter_map(|sign_in| {
            definition
                .prompt_cache_ttl(sign_in)
                .and_then(PromptCacheLifetime::span)
        }) {
            assert!(
                crate::config::HarnessConfig::default().prompt_cache_margin < ttl,
                "{}: idle compaction needs a TTL above the cache margin",
                definition.spec().kind
            );
        }
    }
}

#[test]
fn compact_command_carries_the_brief_for_the_agent_seat() {
    let harness = HarnessConfig::default();
    let mut agent = AgentState::seed(
        AgentKind::new_unchecked("claude"),
        AgentSessionId::from("sess-compact"),
        AgentStatus::Idle,
        jiff::Timestamp::from_second(1_700_000_000).expect("valid timestamp"),
    );
    let solo = compact_command(&agent, &harness).expect("claude compacts");
    assert!(
        solo.starts_with(
            "/compact Summarize the transcript inside <summary></summary> tags. Include"
        ),
        "{solo}"
    );

    agent.team = Some("forge".to_owned());
    let team = compact_command(&agent, &harness).expect("claude compacts");
    assert!(team.starts_with("/compact Summarize the transcript inside <summary></summary> tags so a new context window continues"), "{team}");
    assert!(team.contains("This seat is a team member"), "{team}");
}

#[test]
fn registry_resolves_kinds_without_collisions() {
    for adapter in BUILTINS {
        let kind = adapter.spec().kind;
        assert_eq!(
            definition_by_kind(kind).unwrap().spec().kind,
            kind,
            "registry round-trip for {kind}"
        );
    }
    assert!(definition_by_kind("unknown-agent").is_err());

    let mut kinds: Vec<_> = known_kinds().collect();
    kinds.sort_unstable();
    let before = kinds.len();
    kinds.dedup();
    assert_eq!(kinds.len(), before, "duplicate kind in BUILTINS");
}

#[test]
fn registered_definitions_are_valid_and_names_are_unique() {
    let mut names = std::collections::BTreeSet::new();
    for definition in BUILTINS {
        definition.validate().expect("valid built-in definition");
        for name in
            std::iter::once(definition.spec().kind).chain(definition.spec().aliases.iter().copied())
        {
            assert!(names.insert(name), "duplicate registered name `{name}`");
        }
    }
}

#[test]
fn command_agent_kind_combines_descriptors_with_process_policy() {
    for (command, expected) in [
        ("sudo npm install -g @openai/codex", None),
        ("sudo codex", Some("codex")),
        ("codex-aarch64-apple-darwin", Some("codex")),
        ("/usr/local/bin/codex-x86_64-apple-darwin", Some("codex")),
        ("claude", Some("claude")),
        ("agy", Some("antigravity")),
        ("antigravity", None),
        ("agent", None),
        ("kiro-cli-chat", Some("kiro")),
        ("kiro-cli-term", None),
        ("node /usr/bin/codex", Some("codex")),
        ("node /opt/claude/cli.js", Some("claude")),
        ("node /tmp/claude-test/cli.js", None),
        ("node", None),
        ("bun", None),
        ("bun --version", None),
        ("sudo bun", None),
        ("node /srv/app/server.js", None),
        ("codex app-server", None),
        ("codex remote-control start", None),
        ("codex 'why does the app-server crash'", Some("codex")),
        ("codex --model gpt-5.5 'stop remote-control'", Some("codex")),
        ("dsh-tui", Some("deepseek")),
        ("dst", Some("deepseek")),
        ("node /home/u/.local/bin/dsh-tui", Some("deepseek")),
        ("node /home/u/.local/bin/dst", Some("deepseek")),
        ("dsh-tui -- --backend claude", Some("deepseek")),
        ("dsh-tui doctor", None),
        ("dsh-tui run -p hi", None),
        ("dsh-tui -p hi", None),
        ("dsh-tui cli", None),
        ("dsh-tui dsh", None),
        ("dsh-tui version", None),
        ("dsh-tui help", None),
        ("dsh-tui --backend claude", None),
        ("dsh-tui --backend=codex", None),
        ("node /home/u/.local/bin/dsh-tui --backend claude", None),
        (
            "/home/me/.cargo/bin/rimz agents exec codex --worktree-path /repo/wt",
            Some("codex"),
        ),
        (
            "/bin/rimz agents exec codex --worktree-path /w/codex-app-server-fix \
             --request-file /r/exec.json",
            Some("codex"),
        ),
        ("rimz agents exec unknown", None),
        ("rimz agents exec agy", None),
    ] {
        assert_eq!(command_agent_kind(command), expected, "{command}");
    }
    assert_eq!(
        command_agent_kind(
            "/home/u/.local/lib/qwen-code/node/bin/node --expose-gc /home/u/.local/lib/qwen-code/lib/cli.js"
        ),
        Some("qwen")
    );
    assert!(!command_may_be_agent_kind("agent", "grok"));
    assert!(command_may_be_agent_kind("kiro-cli-chat", "kiro"));
    assert_eq!(command_agent_kind_candidate("kiro-cli-chat"), Some("kiro"));
}

#[test]
fn exec_wrapper_classifies_as_its_kind_for_every_adapter() {
    for definition in all_definitions() {
        let kind = definition.spec().kind;
        let command = format!(
            "/home/me/.cargo/bin/rimz agents exec {kind} --worktree-path /repo/wt \
             --request-file /runtime/exec.json --supervise /tmp/unit/supervise.json"
        );
        assert_eq!(command_agent_kind(&command), Some(kind), "{command}");
        assert!(command_may_be_agent_kind(&command, kind), "{command}");
        assert_eq!(
            command_agent_kind_candidate(&command),
            Some(kind),
            "{command}"
        );
    }
}

#[test]
fn command_agent_kind_uses_precise_comm_without_claiming_launchers() {
    for (comm, expected) in [
        ("claude", Some("claude")),
        ("codex-aarch64-a", Some("codex")),
        ("agy", Some("antigravity")),
        ("kiro-cli-chat", Some("kiro")),
        ("dsh-tui", Some("deepseek")),
        ("node", None),
        ("hermes", Some("hermes")),
        ("python3", None),
        ("bun", None),
        ("zsh", None),
        ("2.1.341", None),
    ] {
        assert_eq!(command_agent_kind_with_comm("", Some(comm)), expected);
    }
}

#[test]
fn claude_2_1_341_versioned_binary_classifies_only_with_trailing_claude_versions_path() {
    let cases = [
        (
            "/home/u/.local/share/claude/versions/2.1.341 --resume 98a5f2b1-0000-4000-8000-000000000001",
            (Some("claude"), true, Some("claude"), Some("claude")),
        ),
        (
            "sudo /home/u/.local/share/claude/versions/2.1.341 --resume sess-1",
            (Some("claude"), true, Some("claude"), Some("claude")),
        ),
        (
            "env CLAUDE_CONFIG_DIR=/tmp/c /opt/claude/versions/2.1.341",
            (Some("claude"), true, Some("claude"), Some("claude")),
        ),
        (
            "claude/versions/2.1.341 --resume sess-1",
            (Some("claude"), true, Some("claude"), Some("claude")),
        ),
        ("2.1.341 --resume sess-1", (None, false, None, None)),
        (
            "/opt/other/versions/2.1.341 --resume sess-1",
            (None, false, None, None),
        ),
        (
            "/x/notclaude/versions/2.1.341 --resume sess-1",
            (None, false, None, None),
        ),
        ("/x/claude/versions/helper.sh", (None, false, None, None)),
        (
            "/x/claude-aarch64/versions/2.1.341",
            (None, false, None, None),
        ),
        (
            "/opt/muse/muse-bin-1.4.9",
            (Some("muse"), false, Some("muse"), Some("muse")),
        ),
        (
            "/usr/bin/kiro-cli-chat",
            (Some("kiro"), false, Some("kiro"), Some("kiro")),
        ),
        (
            "node /opt/other/versions/2.1.341",
            (None, false, None, None),
        ),
    ];

    let actual: Vec<_> = cases
        .iter()
        .map(|&(command, _)| {
            (
                command,
                (
                    command_agent_kind(command),
                    command_may_be_agent_kind(command, "claude"),
                    command_agent_kind_candidate(command),
                    command_agent_kind_with_comm(command, Some("2.1.341")),
                ),
            )
        })
        .collect();
    let expected: Vec<_> = cases
        .iter()
        .map(|&(command, expected)| (command, expected))
        .collect();
    assert_eq!(actual, expected);
    assert!(adapter_for_comm("2.1.341").is_none());
    let versioned_path = "/home/u/.local/share/claude/versions/2.1.341";
    let versioned_cmd = "/home/u/.local/share/claude/versions/2.1.341 --resume sess-1";
    for other in all_definitions().filter(|definition| definition.spec().kind != "claude") {
        let kind = other.spec().kind;
        assert!(
            !other.spec().runs_as(versioned_path),
            "{kind} claimed {versioned_path} via runs_as"
        );
        assert!(
            !other.spec().runs_from_path(versioned_path),
            "{kind} claimed {versioned_path} via runs_from_path"
        );
        assert!(
            !command_may_be_agent_kind(versioned_cmd, kind),
            "{kind} claimed {versioned_cmd}"
        );
    }
}

#[test]
fn ordinary_adapters_accept_default_hook_ingress_ownership() {
    assert_eq!(
        find_definition("amp").unwrap().hook_ingress(Some(42)),
        crate::agents::HookIngressDecision::Accept(crate::agents::HookIngressOwner::agent(Some(
            42
        )))
    );
}

#[test]
fn adapters_without_a_manual_compaction_command_declare_compaction_unsupported() {
    for adapter in BUILTINS {
        if let Some(recipe) = adapter
            .plan_compact(crate::agents::CompactRequest::Plain)
            .recipe()
        {
            assert!(!recipe.token.is_empty() && recipe.token.starts_with('/'));
            continue;
        }
        assert!(
            matches!(
                adapter.spec().coverage.get(IntegrationConcern::Compaction),
                ConcernCoverage::Unsupported { .. }
            ),
            "missing compact command for {} (`--smart-compact` types a slash command into the composer; add a compact recipe or declare Compaction unsupported)",
            adapter.spec().kind
        );
    }
}

#[test]
fn soft_compact_participation_pins_every_builtin_skip_and_reason() {
    let mut skipped: Vec<_> = BUILTINS
        .iter()
        .filter_map(|definition| {
            soft_compact_skip(definition).map(|reason| (definition.spec().kind, reason.to_string()))
        })
        .collect();
    skipped.sort_unstable();
    assert_eq!(
        skipped,
        [
            ("amp", "no compact command".into()),
            ("hermes", "no compaction signal".into()),
            ("kiro", "no compaction signal".into()),
            ("minimax", "no live context reading".into()),
            ("muse", "no compaction signal".into()),
            ("qoder", "no live context reading".into()),
        ]
    );
    let mut unreminded: Vec<_> = BUILTINS
        .iter()
        .filter_map(|definition| {
            reminder_skip(definition).map(|reason| (definition.spec().kind, reason.to_string()))
        })
        .collect();
    unreminded.sort_unstable();
    assert_eq!(
        unreminded,
        [
            ("amp", "no compact command".into()),
            ("deepseek", "no hook context".into()),
            ("hermes", "no compaction signal".into()),
            ("kimi", "no hook context".into()),
            ("kiro", "no compaction signal".into()),
            ("minimax", "no live context reading".into()),
            ("muse", "no compaction signal".into()),
            ("omp", "no hook context".into()),
            ("qoder", "no live context reading".into()),
        ],
        "the mid-turn reminder rides the hook-context reply"
    );

    let no_compaction_manifest = r#"protocol = 1
kind = "nocompactbot"
display-name = "No Compact Bot"
process-names = ["nocompactbot"]
emits = ["session_start", "turn_start", "context", "compaction_end"]
setup-doc = "README.md"
[launch]
bin = "nocompactbot"
compact-command = "/compact"
"#;
    let no_context_manifest = r#"protocol = 1
kind = "nocontextbot"
display-name = "No Context Bot"
process-names = ["nocontextbot"]
emits = ["session_start", "turn_start", "compaction_start", "compaction_end"]
setup-doc = "README.md"
[launch]
bin = "nocontextbot"
compact-command = "/compact"
"#;
    let no_turn_manifest = r#"protocol = 1
kind = "noturnbot"
display-name = "No Turn Bot"
process-names = ["noturnbot"]
emits = ["session_start", "context", "compaction_start", "compaction_end"]
setup-doc = "README.md"
[launch]
bin = "noturnbot"
compact-command = "/compact"
"#;
    let cap_context_manifest = r#"protocol = 1
kind = "capcontextbot"
display-name = "Cap Context Bot"
process-names = ["capcontextbot"]
emits = ["session_start", "turn_start", "compaction_start", "compaction_end"]
setup-doc = "README.md"
[capabilities]
context-usage = true
[launch]
bin = "capcontextbot"
compact-command = "/compact"
"#;
    let _plugins = overlay_test_plugins(&[
        ("testbot", TEST_FULL_PLUGIN_MANIFEST),
        ("minimalbot", TEST_MINIMAL_PLUGIN_MANIFEST),
        ("nocompactbot", no_compaction_manifest),
        ("nocontextbot", no_context_manifest),
        ("noturnbot", no_turn_manifest),
        ("capcontextbot", cap_context_manifest),
    ]);
    let plugin_actual: Vec<_> = [
        "capcontextbot",
        "minimalbot",
        "nocompactbot",
        "nocontextbot",
        "noturnbot",
        "testbot",
    ]
    .into_iter()
    .map(|kind| {
        let definition = find_definition(kind).expect("overlaid test plugin");
        (
            kind,
            soft_compact_skip(definition).map(|reason| reason.to_string()),
            reminder_skip(definition).map(|reason| reason.to_string()),
        )
    })
    .collect();
    assert_eq!(
        plugin_actual,
        [
            ("capcontextbot", None, Some("no hook context".into())),
            (
                "minimalbot",
                Some("no compact command".into()),
                Some("no compact command".into()),
            ),
            (
                "nocompactbot",
                Some("no compaction signal".into()),
                Some("no compaction signal".into()),
            ),
            (
                "nocontextbot",
                Some("no live context reading".into()),
                Some("no live context reading".into()),
            ),
            (
                "noturnbot",
                Some("no turn-start hook".into()),
                Some("no turn-start hook".into()),
            ),
            ("testbot", None, Some("no hook context".into())),
        ]
    );
}

#[test]
fn request_start_records_pin_every_builtin_and_its_version_floor() {
    use crate::agents::definition::RequestStartRecord;
    let recorded: Vec<_> = BUILTINS
        .iter()
        .filter_map(
            |definition| match definition.spec().capabilities.request_start_record {
                RequestStartRecord::Unrecorded => None,
                RequestStartRecord::Recorded { since } => {
                    Some((definition.spec().kind, since.map(|floor| floor.to_string())))
                }
            },
        )
        .collect();
    assert_eq!(recorded, [("claude", Some("2.1.300".to_owned()))]);
    let claude = find_definition("claude").unwrap().spec().capabilities;
    assert_eq!(
        [
            None,
            Some("next"),
            Some("2.1.299"),
            Some("2.1.300"),
            Some("2.1.301 (Claude Code)"),
        ]
        .map(|version| claude.request_start_record.covers(version)),
        [false, false, false, true, true]
    );
    let every_version = RequestStartRecord::Recorded { since: None };
    assert!(every_version.covers(None));
    assert!(!RequestStartRecord::Unrecorded.covers(Some("2.1.300")));
}

#[test]
fn compact_reminder_lets_a_finishing_agent_rest() {
    assert_eq!(
        compact_reminder(false),
        "Your context is getting high. If this turn finishes your work, just finish and rest. Otherwise, take a pause and write down what is left to do, then compact yourself: run `rimz agents compact @me` and end your turn."
    );
    assert_eq!(
        compact_reminder(true),
        "Your context is getting high. If this turn finishes your work, just finish and rest. Otherwise, take a pause and write down what is left to do, then compact yourself: run `mcp(self_compact)` and end your turn."
    );
}

#[test]
fn resume_dispatch_walks_single_child_chains_and_rejects_branches() {
    let session = "sess_11111111-1111-4111-8111-111111111111";
    assert_eq!(
        resumed_session_id_for_root_with(
            1,
            &|pid| (pid == 1).then(|| format!("kiro-cli-chat --resume-id={session}")),
            &|_| Vec::new(),
        )
        .as_deref(),
        Some(session)
    );
    assert_eq!(
        resumed_session_id_for_root_with(
            1,
            &|pid| match pid {
                1 => Some("zsh".to_owned()),
                2 => Some(
                    "kiro-cli-chat --resume-id=sess_11111111-1111-4111-8111-111111111111"
                        .to_owned()
                ),
                _ => None,
            },
            &|pid| (pid == 1).then_some(vec![2]).unwrap_or_default(),
        )
        .as_deref(),
        Some("sess_11111111-1111-4111-8111-111111111111")
    );
    assert_eq!(
        resumed_session_id_for_root_with(
            1,
            &|pid| match pid {
                1 => Some("zsh".to_owned()),
                2 => Some("chezmoi cd".to_owned()),
                3 => Some("/bin/zsh".to_owned()),
                4 => Some(format!("kiro-cli-chat --resume-id={session}")),
                _ => None,
            },
            &|pid| match pid {
                1 => vec![2],
                2 => vec![3],
                3 => vec![4],
                _ => Vec::new(),
            },
        )
        .as_deref(),
        Some(session)
    );
    assert!(
        resumed_session_id_for_root_with(1, &|_| Some("zsh".to_owned()), &|pid| (pid == 1)
            .then_some(vec![2, 3])
            .unwrap_or_default(),)
        .is_none()
    );
}

const CODEX_ID: &str = "019a1699-334b-76a3-a907-f58a8fde9cd6";
const KIRO_ID: &str = "sess_019a1699-334b-76a3-a907-f58a8fde9cd6";
const DUTY: &str = r#"/home/me/.cargo/bin/rimz agents supervise-duty --request {"duty":"compact"}"#;
const DRAINER: &str = "/home/me/.cargo/bin/rimz hooks drain --project-root /repo";

fn exec_wrapper(kind: &str, session: &str) -> String {
    format!(
        "/home/me/.cargo/bin/rimz agents exec {kind} --request-file \
         /runtime/live/prompt/exec.{session}.json"
    )
}

fn parked_exec_wrapper(kind: &str, session: &str) -> String {
    let wrapper = exec_wrapper(kind, session);
    format!("{wrapper} --supervise /tmp/rimz/run/supervise.json")
}

fn walk(tree: &[(u32, Option<&str>, &[u32])]) -> Option<String> {
    let row = |pid| tree.iter().find(|(row, ..)| *row == pid);
    resumed_session_id_for_root_with(
        1,
        &|pid| row(pid).and_then(|(_, cmdline, _)| cmdline.map(str::to_owned)),
        &|pid| {
            row(pid)
                .map(|(.., children)| children.to_vec())
                .unwrap_or_default()
        },
    )
    .as_deref()
    .map(str::to_owned)
}

#[test]
fn resume_walk_sees_past_rimz_helpers_under_the_exec_wrapper() {
    let codex = format!("codex resume {CODEX_ID} --dangerously-bypass-approvals-and-sandbox");
    let kiro = format!("kiro-cli-chat --resume-id={KIRO_ID}");
    let found: Vec<_> = [
        (exec_wrapper("codex", CODEX_ID), &codex, DUTY),
        (parked_exec_wrapper("codex", CODEX_ID), &codex, DRAINER),
        (exec_wrapper("kiro", KIRO_ID), &kiro, DUTY),
    ]
    .iter()
    .map(|(root, provider, helper)| {
        let tree: &[(u32, Option<&str>, &[u32])] = &[
            (1, Some(root), &[2, 5]),
            (2, Some("/usr/bin/bwrap --args 3 --die-with-parent"), &[3]),
            (3, Some("/usr/bin/bwrap --args 4 --unshare-pid"), &[4]),
            (4, Some(provider), &[]),
            (5, Some(helper), &[]),
        ];
        walk(tree)
    })
    .collect();
    assert_eq!(
        found,
        [CODEX_ID, CODEX_ID, KIRO_ID].map(|id| Some(id.to_owned()))
    );
}

#[test]
fn resume_walk_skips_dead_and_unreadable_children() {
    let root = exec_wrapper("codex", CODEX_ID);
    let codex = format!("codex resume {CODEX_ID}");
    let found = [Some(""), None].map(|sibling| {
        let tree: &[(u32, Option<&str>, &[u32])] = &[
            (1, Some(&root), &[2, 3]),
            (2, Some(&codex), &[]),
            (3, sibling, &[]),
        ];
        walk(tree)
    });
    assert_eq!(found, [CODEX_ID, CODEX_ID].map(|id| Some(id.to_owned())));
}

#[test]
fn resume_walk_abstains_between_agent_candidates() {
    let root = exec_wrapper("codex", CODEX_ID);
    let first = format!("codex resume {CODEX_ID}");
    for sibling in [
        "codex resume 019a1699-0000-7000-8000-000000000000",
        "make test",
    ] {
        let tree: &[(u32, Option<&str>, &[u32])] = &[
            (1, Some(&root), &[2, 3, 4]),
            (2, Some(&first), &[]),
            (3, Some(sibling), &[]),
            (4, Some(DUTY), &[]),
        ];
        assert_eq!(walk(tree), None, "resume beside {sibling}");
    }
}

#[test]
fn resume_walk_counts_the_exec_wrapper_as_an_agent() {
    let wrapper = exec_wrapper("kiro", KIRO_ID);
    let kiro = format!("kiro-cli-chat --resume-id={KIRO_ID}");
    let tree: &[(u32, Option<&str>, &[u32])] = &[
        (1, Some("/bin/zsh"), &[2]),
        (2, Some(&wrapper), &[3]),
        (3, Some(&kiro), &[]),
    ];
    assert_eq!(walk(tree).as_deref(), Some(KIRO_ID));
    for root in [
        exec_wrapper("codex", CODEX_ID),
        parked_exec_wrapper("codex", CODEX_ID),
    ] {
        assert_eq!(command_agent_kind(&root), Some("codex"), "{root}");
    }
}

fn probe(tree: &[(u32, Option<&str>, &[u32])], provider: Option<u32>) -> ResumeProbe {
    let row = |pid| tree.iter().find(|(row, ..)| *row == pid);
    resume_probe_for_root_with(
        1,
        &|pid| row(pid).and_then(|(_, command, _)| command.map(str::to_owned)),
        &|pid| {
            assert_ne!(Some(pid), provider, "never list the provider's children");
            row(pid)
                .map(|(.., children)| children.to_vec())
                .unwrap_or_default()
        },
    )
}

#[test]
fn resume_probe_stops_at_fresh_providers_instead_of_their_tools() {
    let tool = format!("codex resume {CODEX_ID}");
    let source_build = format!("xai-grok-pager --resume {CODEX_ID}");
    for command in [
        "claude --resume ignored",
        "codex",
        "kiro-cli-chat",
        "grok",
        "agy",
        &source_build,
        "node /opt/claude/cli.js",
        "node /usr/bin/codex",
        "node /usr/lib/node_modules/@xai-official/grok/bin/grok",
    ] {
        assert_eq!(
            probe(&[(1, Some(command), &[2]), (2, Some(&tool), &[])], Some(1)),
            ResumeProbe::Settled,
            "{command}"
        );
    }
    let wrapper = exec_wrapper("claude", "fresh");
    assert_eq!(
        probe(
            &[
                (1, Some(&wrapper), &[2, 4]),
                (2, Some("bwrap --args 3"), &[3]),
                (3, Some("claude"), &[5]),
                (4, Some(DUTY), &[]),
                (5, Some(&tool), &[]),
            ],
            Some(3),
        ),
        ResumeProbe::Settled
    );
}

#[test]
fn resume_probe_preserves_resumes_through_shells_wrappers_and_launchers() {
    let codex = format!("codex resume {CODEX_ID}");
    let grok = format!("grok --resume {CODEX_ID}");
    let kiro = format!("kiro-cli chat --resume-id={KIRO_ID}");
    let agy = format!("agy --conversation {CODEX_ID}");
    for (command, id) in [
        (codex.clone(), CODEX_ID),
        (format!("node /usr/bin/{codex}"), CODEX_ID),
        (grok.clone(), CODEX_ID),
        (kiro.clone(), KIRO_ID),
        (agy, CODEX_ID),
    ] {
        assert_eq!(
            probe(&[(1, Some(&command), &[])], Some(1)),
            ResumeProbe::Resumed(id.into()),
            "{command}"
        );
    }
    for (parent, child, id) in [
        ("zsh".to_owned(), codex.clone(), CODEX_ID),
        (format!("sudo {grok}"), grok.clone(), CODEX_ID),
        (format!("sh -c '{kiro}; echo done'"), kiro, KIRO_ID),
        (
            format!("node /opt/@openai/codex/bin/codex.js resume {CODEX_ID}"),
            format!("codex-x86_64-unknown-linux-musl resume {CODEX_ID}"),
            CODEX_ID,
        ),
    ] {
        assert_eq!(
            probe(&[(1, Some(&parent), &[2]), (2, Some(&child), &[])], Some(2)),
            ResumeProbe::Resumed(id.into()),
            "{parent}"
        );
    }
    let native = format!("/home/u/.grok/bin/{grok}");
    let shim = format!("node /usr/lib/node_modules/@xai-official/grok/bin/{grok}");
    let npx = format!("npx @xai-official/{grok}");
    let wrapper = exec_wrapper("grok", "shim");
    for tree in [
        [(1, Some(&*shim), &[2][..]), (2, Some(&native), &[])],
        [(1, Some(&npx), &[2]), (2, Some(&native), &[])],
    ] {
        assert_eq!(probe(&tree, Some(1)), ResumeProbe::Resumed(CODEX_ID.into()));
    }
    assert_eq!(
        probe(
            &[
                (1, Some(&wrapper), &[2]),
                (2, Some(&shim), &[3]),
                (3, Some(&native), &[]),
            ],
            Some(2),
        ),
        ResumeProbe::Resumed(CODEX_ID.into())
    );
}

#[test]
fn resume_probe_retries_incomplete_and_changing_prefix_chains() {
    let resumed = format!("codex resume {CODEX_ID}");
    let wrapper = exec_wrapper("codex", CODEX_ID);
    assert_eq!(
        probe(&[(1, None, &[2]), (2, Some(&resumed), &[])], Some(2)),
        ResumeProbe::Resumed(CODEX_ID.into())
    );
    for parent in [
        "sh -c codex --model gpt; codex resume later",
        "sudo codex",
        "doas codex",
        "time codex",
        "timeout 30 codex",
    ] {
        assert_eq!(
            probe(&[(1, Some(parent), &[2]), (2, Some("codex"), &[])], Some(2)),
            ResumeProbe::Unsettled,
            "{parent}"
        );
        assert_eq!(
            probe(
                &[(1, Some(parent), &[3]), (3, Some(&resumed), &[])],
                Some(3)
            ),
            ResumeProbe::Resumed(CODEX_ID.into()),
            "the next provider under {parent} still binds"
        );
    }
    for child in [None, Some("")] {
        assert_eq!(
            probe(&[(1, Some(&wrapper), &[2]), (2, child, &[])], None),
            ResumeProbe::Unsettled
        );
    }
    assert_eq!(probe(&[(1, None, &[])], None), ResumeProbe::Unsettled);
    assert_eq!(
        probe(&[(1, Some(&wrapper), &[2]), (2, Some("bwrap"), &[])], None),
        ResumeProbe::Unsettled
    );
    assert_eq!(
        probe(
            &[
                (1, Some(&wrapper), &[2, 3]),
                (2, Some("codex"), &[]),
                (3, Some("codex"), &[]),
            ],
            None,
        ),
        ResumeProbe::Unsettled
    );
    assert_eq!(
        resume_probe_for_root_with(1, &|_| Some("bwrap".into()), &|pid| vec![pid + 1]),
        ResumeProbe::Unsettled
    );
}

#[cfg(target_os = "linux")]
#[test]
fn resume_provider_stop_avoids_real_multithreaded_proc_children_reads() {
    use crate::testkit::host_pass::{Counter::*, thread_counters};
    std::thread::scope(|scope| {
        let (ready, ready_rx) = std::sync::mpsc::channel();
        let (release, released) = std::sync::mpsc::channel::<()>();
        scope.spawn(move || {
            ready.send(()).unwrap();
            let _ = released.recv();
        });
        ready_rx.recv().unwrap();
        let counts = thread_counters();
        let root = std::process::id();
        counts.reset();
        let outcome =
            resume_probe_for_root_with(root, &|_| Some("claude".into()), &crate::proc::children);
        assert_eq!(outcome, ResumeProbe::Settled);
        assert_eq!(counts.get(ProcTaskDir), 0);
        assert_eq!(counts.get(ProcChildren), 0);
        counts.reset();
        let outcome = resume_probe_for_root_with(
            root,
            &|_| Some(exec_wrapper("claude", "fresh")),
            &crate::proc::children,
        );
        assert_eq!(outcome, ResumeProbe::Unsettled);
        assert!(counts.get(ProcTaskDir) >= 1);
        assert!(counts.get(ProcChildren) >= 2);
        drop(release);
    });
}

#[test]
fn resumes_session_agrees_with_resume_command_on_every_builtin() {
    let cwd = std::path::Path::new("/repo/wt");
    let disagreeing: Vec<_> = BUILTINS
        .iter()
        .flat_map(|adapter| {
            ["4b0c-session", "-dash-led"].map(|id| {
                (
                    adapter.spec().kind,
                    id,
                    adapter.resumes_session(id),
                    adapter.resume_command(id, cwd).is_some(),
                )
            })
        })
        .filter(|(_, _, probe_free, built)| probe_free != built)
        .collect();
    assert_eq!(disagreeing, []);
}

#[test]
fn session_resumable_refuses_a_provisional_id_an_unknown_kind_and_an_id_the_adapter_refuses() {
    let actual = [
        ("claude", "4b0c-session"),
        ("claude", "launch_4b0c"),
        ("no-such-provider", "4b0c-session"),
        ("antigravity", "-dash-led"),
        ("antigravity", "4b0c-session"),
    ]
    .map(|(kind, id)| session_resumable(kind, &crate::ids::AgentSessionId::from(id)));
    assert_eq!(actual, [true, false, false, false, true]);
}

#[test]
fn session_not_recorded_names_only_a_provisional_id_of_a_kind_that_resumes() {
    let actual = [
        ("claude", "launch_4b0c"),
        ("claude", "4b0c-session"),
        ("no-such-provider", "launch_4b0c"),
    ]
    .map(|(kind, id)| session_not_recorded(kind, &crate::ids::AgentSessionId::from(id)));
    assert_eq!(actual, [true, false, false]);
}

#[test]
fn resolve_harness_resolves_kinds_aliases_and_variants_and_refuses_unknown() {
    use clap::Parser;
    use std::error::Error;

    assert_eq!(resolve_harness("pi").unwrap().name(), "pi");
    assert_eq!(
        resolve_harness(" opencode-mini ").unwrap().name(),
        "opencode-mini"
    );
    assert_eq!(resolve_harness("mcode").unwrap().name(), "minimax");
    assert_eq!(resolve_harness("agy").unwrap().name(), "antigravity");

    let err = resolve_harness("nosuch").unwrap_err();
    let msg = err.to_string();
    assert!(msg.contains("nosuch"), "{msg}");
    for name in runtime_names() {
        assert!(msg.contains(name), "missing runtime `{name}` in: {msg}");
    }

    #[derive(Debug, Parser)]
    struct HarnessProbe {
        #[arg(long, value_parser = resolve_harness)]
        harness: Option<Runtime>,
    }

    let ok = HarnessProbe::try_parse_from(["probe", "--harness", "opencode-mini"]).unwrap();
    assert_eq!(ok.harness.map(Runtime::name), Some("opencode-mini"));

    let clap_err = HarnessProbe::try_parse_from(["probe", "--harness", "nosuch"]).unwrap_err();
    let source = clap_err
        .source()
        .and_then(|err| err.downcast_ref::<UnknownHarnessErr>())
        .expect("clap must retain UnknownHarnessErr as Error::source() for the host relay");
    assert_eq!(source, &err);
}

#[test]
fn resolve_optional_harness_treats_absent_and_blank_as_none_and_resolves_trimmed_values() {
    assert_eq!(resolve_optional_harness(None), Ok(None));
    assert_eq!(resolve_optional_harness(Some("")), Ok(None));
    assert_eq!(resolve_optional_harness(Some(" \t\n ")), Ok(None));
    assert_eq!(
        resolve_optional_harness(Some(" opencode-mini "))
            .unwrap()
            .map(Runtime::name),
        Some("opencode-mini")
    );
    assert_eq!(
        resolve_optional_harness(Some("nosuch")).unwrap_err(),
        resolve_harness("nosuch").unwrap_err()
    );
}

#[test]
fn runtime_runs_model_matches_provider_and_keeps_model_rules() {
    let rt = |name: &str| find_runtime(name).unwrap();
    let cases = [
        ("claude", "opus", true),
        ("claude", "gpt-5", false),
        ("claude", "custom-model", true),
        ("codex", "gpt-5", true),
        ("codex", "opus", false),
        ("codex", "custom-model", true),
        ("pi", "opus", true),
        ("pi", "gpt-5", true),
        ("pi", "neon", true),
        ("opencode-mini", "opus", true),
        ("opencode-mini", "gpt-5", true),
        ("antigravity", "neon", true),
        ("antigravity", "claude-sonnet-4-6", true),
        ("antigravity", "gpt-5", false),
        ("claude", "opus[1m]", true),
        ("codex", "opus[1m]", false),
        ("pi", "opus[1m]", true),
        ("antigravity", "opus[1m]", false),
        ("antigravity", "claude-sonnet-4-6[1m]", true),
    ];
    let models = crate::config::models::ModelsConfig::default();
    let actual: Vec<_> = cases
        .iter()
        .map(|&(harness, model, _)| rt(harness).runs_model(model, &models))
        .collect();
    let expected: Vec<_> = cases.iter().map(|&(_, _, want)| want).collect();
    assert_eq!(actual, expected);
}

#[test]
fn runtime_runs_tier_model_skips_unowned_on_single_provider_harnesses() {
    let rt = |name: &str| find_runtime(name).unwrap();
    let cases = [
        ("claude", "opus", true),
        ("claude", "gpt-5", false),
        ("claude", "deepseek-v4.1-flash", false),
        ("codex", "gpt-5.4-mini", true),
        ("codex", "opus", false),
        ("codex", "deepseek-v4.1-flash", false),
        ("pi", "opus", true),
        ("pi", "gpt-5", true),
        ("pi", "deepseek-v4.1-flash", true),
        ("opencode", "deepseek-v4.1-flash", true),
        ("opencode-mini", "deepseek-v4.1-flash", true),
        ("opencode-mini", "opus", true),
        ("antigravity", "neon", true),
        ("antigravity", "claude-sonnet-4-6", true),
        ("antigravity", "gpt-5", false),
        ("antigravity", "deepseek-v4.1-flash", false),
        ("claude", "opus[1m]", true),
        ("codex", "opus[1m]", false),
        ("pi", "opus[1m]", true),
        ("antigravity", "opus[1m]", false),
    ];
    let models = crate::config::models::ModelsConfig::default();
    let actual: Vec<_> = cases
        .iter()
        .map(|&(harness, model, _)| (harness, model, rt(harness).runs_tier_model(model, &models)))
        .collect();
    let expected: Vec<_> = cases.to_vec();
    assert_eq!(actual, expected);
}

#[test]
fn a_shared_process_name_stays_with_the_built_in_then_the_first_plugin() {
    let manifest = |kind: &str| {
        format!(
            "protocol = 1\nkind = \"{kind}\"\ndisplay-name = \"{kind}\"\nprocess-names = [\"codex\", \"sharedbot\"]\nemits = [\"session_start\"]\nsetup-doc = \"README.md\"\n"
        )
    };
    let _plugins = overlay_test_plugins(&[
        ("bbbot", manifest("bbbot").as_str()),
        ("aabot", manifest("aabot").as_str()),
    ]);
    for (command, comm, expected) in [
        ("codex", None, "codex"),
        ("/usr/local/bin/codex resume", None, "codex"),
        ("", Some("codex"), "codex"),
        ("sharedbot", None, "aabot"),
        ("", Some("sharedbot"), "aabot"),
    ] {
        assert_eq!(
            command_agent_kind_with_comm(command, comm),
            Some(expected),
            "{command} {comm:?}"
        );
    }
}

#[test]
fn test_plugin_overlay_scopes_to_thread_and_drops_cleanly() {
    assert!(find_definition("testbot").is_none());
    assert!(spec_by_kind("minimalbot").is_none());
    assert!(!all_definitions().any(|def| def.spec().kind == "testbot"));

    let guard = overlay_standard_test_plugins();
    let root = guard.root().to_path_buf();
    assert!(root.is_dir());
    assert_eq!(
        find_definition("testbot").map(|def| def.spec().kind),
        Some("testbot")
    );
    assert_eq!(
        spec_by_kind("minimalbot").map(|spec| spec.kind),
        Some("minimalbot")
    );
    let listed: Vec<_> = all_definitions().map(|def| def.spec().kind).collect();
    assert!(listed.contains(&"testbot"));
    assert!(listed.contains(&"minimalbot"));

    let other_thread = std::thread::spawn(|| {
        (
            find_definition("testbot").is_some(),
            spec_by_kind("minimalbot").is_some(),
            all_definitions().any(|def| def.spec().kind == "testbot"),
        )
    })
    .join()
    .expect("spawned thread");
    assert_eq!(other_thread, (false, false, false));

    drop(guard);
    assert!(find_definition("testbot").is_none());
    assert!(spec_by_kind("minimalbot").is_none());
    assert!(!all_definitions().any(|def| def.spec().kind == "testbot"));
    assert!(!root.exists());
}

#[test]
fn context_reading_declaration_pins_every_builtin_and_plugins() {
    use crate::agents::context::reading::{
        ChannelReadingShape, ContextReadingShape, OccupancyMeasure,
    };

    let mut actual: Vec<_> = BUILTINS
        .iter()
        .map(|def| (def.spec().kind, def.spec().capabilities.context_reading))
        .collect();
    actual.sort_unstable_by_key(|(kind, _)| *kind);
    let call = ContextReadingShape::Uniform(ChannelReadingShape::Call);
    let provider_and_call = ContextReadingShape::Uniform(ChannelReadingShape::ProviderAndCall {
        occupancy_only_measure: OccupancyMeasure::ProviderFigure,
    });
    let occ_provider = ContextReadingShape::Uniform(ChannelReadingShape::OccupancyOnly(
        OccupancyMeasure::ProviderFigure,
    ));
    assert_eq!(
        actual,
        [
            ("amp", ContextReadingShape::None),
            ("antigravity", provider_and_call),
            (
                "claude",
                ContextReadingShape::PerChannel {
                    push: ChannelReadingShape::Call,
                    hook_observed: ChannelReadingShape::Call,
                    mod_report: ChannelReadingShape::ProviderAndCall {
                        occupancy_only_measure: OccupancyMeasure::CallInput,
                    },
                    local: ChannelReadingShape::None,
                    lifecycle: ChannelReadingShape::Call,
                }
            ),
            ("codex", call),
            (
                "copilot",
                ContextReadingShape::PerChannel {
                    push: ChannelReadingShape::ProviderAndCall {
                        occupancy_only_measure: OccupancyMeasure::ProviderFigure,
                    },
                    hook_observed: ChannelReadingShape::ProviderAndCall {
                        occupancy_only_measure: OccupancyMeasure::ProviderFigure,
                    },
                    mod_report: ChannelReadingShape::None,
                    local: ChannelReadingShape::Call,
                    lifecycle: ChannelReadingShape::None,
                }
            ),
            ("deepseek", call),
            ("droid", call),
            ("grok", occ_provider),
            ("hermes", call),
            ("kimi", call),
            ("kiro", occ_provider),
            ("minimax", ContextReadingShape::None),
            ("muse", ContextReadingShape::None),
            ("omp", provider_and_call),
            ("opencode", call),
            ("pi", call),
            ("qoder", ContextReadingShape::None),
            (
                "qwen",
                ContextReadingShape::PerChannel {
                    push: ChannelReadingShape::OccupancyOnly(OccupancyMeasure::CallInput),
                    hook_observed: ChannelReadingShape::OccupancyOnly(OccupancyMeasure::CallInput),
                    mod_report: ChannelReadingShape::None,
                    local: ChannelReadingShape::None,
                    lifecycle: ChannelReadingShape::Call,
                }
            ),
        ]
    );

    for def in BUILTINS {
        assert_eq!(
            def.spec().capabilities.context_reading.reports_tokens(),
            def.spec().capabilities.reads_live_context,
            "{}",
            def.spec().kind
        );
        assert!(def.validate().is_ok(), "{}", def.spec().kind);
    }

    let _plugins = overlay_standard_test_plugins();
    assert_eq!(
        spec_by_kind("testbot")
            .unwrap()
            .capabilities
            .context_reading,
        ContextReadingShape::Uniform(ChannelReadingShape::PluginWire)
    );
    assert_eq!(
        spec_by_kind("minimalbot")
            .unwrap()
            .capabilities
            .context_reading,
        ContextReadingShape::Uniform(ChannelReadingShape::PluginWire)
    );
    assert!(definition_by_kind("minimalbot").unwrap().validate().is_ok());

    let invalid = pi_with_context_reading(ContextReadingShape::None);
    assert!(invalid.validate().is_err());
    let invalid_uniform =
        pi_with_context_reading(ContextReadingShape::Uniform(ChannelReadingShape::None));
    assert!(invalid_uniform.validate().is_err());
}

fn pi_with_context_reading(
    context_reading: crate::agents::context::reading::ContextReadingShape,
) -> AgentDefinition {
    use crate::agents::capabilities::*;

    struct Stub(&'static AgentSpec);
    impl CoreCapability for Stub {
        fn spec(&self) -> &'static AgentSpec {
            self.0
        }
    }
    impl HookCapability for Stub {}
    impl LaunchCapability for Stub {}
    impl SessionCapability for Stub {}
    impl TranscriptCapability for Stub {}
    impl ContextCapability for Stub {}
    impl AccountCapability for Stub {}
    impl SpendingCapability for Stub {}
    impl RuntimeControlCapability for Stub {}
    impl InstallationCapability for Stub {}

    let base = find_definition("pi").expect("pi is a built-in").spec();
    let spec = AgentSpec {
        capabilities: crate::agents::definition::Capabilities {
            context_reading,
            ..base.capabilities
        },
        brand: crate::agents::definition::Brand {
            emblem: base.brand.emblem,
            color: base.brand.color,
            color_rgb: base.brand.color_rgb,
        },
        plan_label: crate::agents::definition::PlanLabel::TitleCaseOnly,
        plan_capacities: None,
        tools: crate::agents::definition::ToolClassification {
            input_key: base.tools.input_key,
            mutating: base.tools.mutating,
            editing: base.tools.editing,
            blocking: base.tools.blocking,
        },
        host_skills: crate::agents::skills::HostSkills::Unsupported,
        tool_rules: crate::agents::skills::ToolRules::Unsupported,
        ..*base
    };
    AgentDefinition::new(Box::leak(Box::new(Stub(Box::leak(Box::new(spec))))))
}

#[test]
fn runtime_apply_variant_args_replaces_and_clears_leading_variant_prefix() {
    let base = find_runtime("opencode").expect("opencode runtime");
    let mini = find_runtime("opencode-mini").expect("opencode-mini runtime");
    let prefix: Vec<String> = mini
        .variant
        .expect("opencode-mini variant")
        .args
        .iter()
        .map(|arg| (*arg).to_owned())
        .collect();
    assert!(!prefix.is_empty());

    let mut args = vec!["--model".to_owned(), "gpt-5.5".to_owned()];
    mini.apply_variant_args(&mut args);
    let mut expected = prefix.clone();
    expected.extend(["--model".to_owned(), "gpt-5.5".to_owned()]);
    assert_eq!(args, expected);

    mini.apply_variant_args(&mut args);
    assert_eq!(args, expected);

    base.apply_variant_args(&mut args);
    assert_eq!(args, vec!["--model".to_owned(), "gpt-5.5".to_owned()]);
}
