//! Registry-wide adapter conformance tests.
//!
//! The adapter registry is the production dispatch surface; these tests use the
//! same table so a new adapter inherits the classification/render contracts
//! without adding a second hand-maintained per-agent switch.

use std::collections::BTreeMap;
use std::fs;
use std::path::{Path, PathBuf};

use super::capabilities::ManualSkill;
use super::lifecycle::{
    LifecycleSignal, LifecycleSignalKind, LifecycleState, PriorTurnIds, TurnPhase, step,
};
use super::registry::BUILTINS;
use super::{
    AdapterConformance, AgentDefinition, AgentHookClass, CapabilityLevel, ClassificationSample,
    ClassifiedHook, ConcernCoverage, ContextModelFixture, ContextModelProducer, DerivedAskFixture,
    HookCoverage, IntegrationConcern, LaunchPreset, LocalSessionDiscovery, PermissionMode,
    PresetArgMatcher, PresetField, PriceBook, SpendFixture, SpendFixtureBody, UserCapability,
};
use crate::agents::AgentStatus;
use crate::agents::AskKind;

#[test]
fn routine_rimz_prefixes_match_documented_list() {
    assert!(super::ROUTINE_RIMZ_PREFIXES.contains(&"rimz shell"));
    assert!(super::ROUTINE_RIMZ_PREFIXES.contains(&"rimz watch"));
    assert!(!super::ROUTINE_RIMZ_PREFIXES.contains(&"rimz wait"));
    assert!(super::ROUTINE_RIMZ_PREFIXES.contains(&"rimz lsp show"));
    assert!(super::ROUTINE_RIMZ_PREFIXES.contains(&"rimz packs diff"));
    assert!(super::ROUTINE_RIMZ_PREFIXES.contains(&"rimz workflow run"));
    assert!(super::ROUTINE_RIMZ_PREFIXES.contains(&"rimz workflow catalog"));
    assert!(
        super::ROUTINE_RIMZ_PREFIXES.iter().all(
            |prefix| *prefix != "rimz workflow" && !prefix.starts_with("rimz workflow advance")
        )
    );
    assert!(!super::ROUTINE_RIMZ_PREFIXES.contains(&"rimz packs customize"));
    assert!(!super::ROUTINE_RIMZ_PREFIXES.contains(&"rimz packs reset"));
    let text = include_str!("../../../../docs/reference/agent-support.md");
    let published: Vec<_> = text
        .lines()
        .skip_while(|line| !line.starts_with("- `rimz message`"))
        .take_while(|line| line.starts_with("- "))
        .flat_map(|line| line.split('`').skip(1).step_by(2))
        .collect();
    assert_eq!(published, super::ROUTINE_RIMZ_PREFIXES);
}

/// The MCP tools are granted with the routine commands, so each command a tool
/// runs must already be one an agent runs unasked. A group's tool that stands
/// for no command escapes that check, so the one such tool is named.
#[test]
fn every_mcp_tool_command_is_a_routine_command() {
    let commandless: Vec<&str> = crate::mcp::catalog::TOOLS
        .iter()
        .filter(|tool| tool.capability.is_some() && tool.commands().is_empty())
        .map(|tool| tool.name)
        .collect();
    assert_eq!(commandless, ["schedule"]);
    let commands: Vec<String> = crate::mcp::catalog::TOOLS
        .iter()
        .flat_map(crate::mcp::catalog::Tool::commands)
        .collect();
    assert!(
        commands.contains(&"rimz lsp show".to_owned()),
        "{commands:?}"
    );
    for command in commands {
        assert!(
            super::ROUTINE_RIMZ_PREFIXES
                .iter()
                .any(|prefix| command == *prefix || command.starts_with(&format!("{prefix} "))),
            "`{command}` is not under a routine prefix"
        );
    }
}

#[test]
fn shipped_mcp_servers_agree_with_launch_env_capability_and_round_trip() {
    let temp = tempfile::tempdir().unwrap();
    let home = temp.path().join("home");
    let grok_home = temp.path().join("grok");
    let bin = temp.path().join("bin");
    fs::create_dir_all(&home).unwrap();
    fs::create_dir_all(&grok_home).unwrap();
    fs::create_dir_all(&bin).unwrap();
    let env = BTreeMap::from([
        ("HOME".to_owned(), home.to_string_lossy().into_owned()),
        (
            "GROK_HOME".to_owned(),
            grok_home.to_string_lossy().into_owned(),
        ),
        ("PATH".to_owned(), bin.to_string_lossy().into_owned()),
    ]);
    let mut shipped_kinds = Vec::new();
    for adapter in BUILTINS {
        let kind = adapter.spec().kind;
        let Some(managed) = adapter.managed_integration() else {
            continue;
        };
        if let Some(server) = managed.shipped_mcp_server(&env) {
            assert!(
                adapter.takes_mcp_servers() && adapter.serves_mcp_from_launch_env(),
                "{kind}: a shipped MCP server must declare takes_mcp_servers and serves_mcp_from_launch_env"
            );
            assert_eq!(server.name, adapter.mcp_server_name(), "{kind}");
            shipped_kinds.push(kind);
        }
    }
    assert_eq!(shipped_kinds, ["antigravity", "grok"]);

    let grok = super::find_definition("grok").unwrap();
    let managed = grok.managed_integration().unwrap();
    assert_eq!(
        managed.shipped_mcp_server(&env).unwrap().state,
        super::ShippedMcpState::Missing
    );
    grok.install_hooks(&env, Default::default()).unwrap();
    assert_eq!(
        managed.shipped_mcp_server(&env).unwrap().state,
        super::ShippedMcpState::Current
    );
    grok.uninstall_hooks(&env).unwrap();
    assert_eq!(
        managed.shipped_mcp_server(&env).unwrap().state,
        super::ShippedMcpState::Missing
    );
}

#[test]
fn unsupported_account_spend_exposes_no_spending_sources() {
    let env = std::collections::BTreeMap::from([("HOME".into(), "/fixture/home".into())]);
    for adapter in BUILTINS {
        if matches!(
            adapter.spec().coverage.account_spend,
            ConcernCoverage::Unsupported { .. }
        ) {
            assert!(
                adapter.spending_sources(&env).is_empty(),
                "{}: unsupported account spend exposes spending sources",
                adapter.spec().kind
            );
        }
    }
}

#[test]
fn positional_prompt_refusal_follows_the_definition() {
    use crate::harness::launch::{AgentProcessCompileErr, ExecAction, compile_provider_argv};
    for adapter in BUILTINS {
        if adapter.spec().launch.program.is_none() {
            continue;
        }
        let result = compile_provider_argv(
            adapter,
            adapter.spec().kind,
            &ExecAction::Launch {
                prompt: Some("- fix it".to_owned()),
                extra_args: Vec::new(),
            },
            Path::new("/repo"),
        );
        assert_eq!(
            matches!(
                result,
                Err(AgentProcessCompileErr::PositionalPromptOption { .. })
            ),
            matches!(
                adapter.spec().launch.prompt,
                super::definition::PromptStyle::Positional
            ),
            "{}",
            adapter.spec().kind
        );
    }
}

/// A declared reply variant must match an event the adapter really decodes: a
/// wrong variant, or `Some` on an agent without that event, would route stops
/// to the hook channel and never attach.
#[test]
fn declared_hook_context_reply_attaches_on_a_decoded_event() {
    for adapter in BUILTINS {
        let kind = adapter.spec().kind;
        let mut attached = false;
        for sample in adapter.conformance().classification {
            let mut decoded = adapter
                .decode_hook(sample.event_name, &sample.payload, &BTreeMap::new())
                .unwrap();
            let before = decoded.reply().clone();
            if adapter.attach_hook_context(&mut decoded, "deadline context") {
                attached = true;
                let mut prompt = adapter
                    .decode_hook(sample.event_name, &sample.payload, &BTreeMap::new())
                    .unwrap();
                assert!(
                    !adapter.attach_prompt_context(&mut prompt, "prompt context"),
                    "{kind}: a post-tool event is never a prompt submit"
                );
                assert!(
                    matches!(decoded.reply(), super::HookReply::Json(value) if value.to_string().contains("deadline context")),
                    "{kind}"
                );
            } else {
                assert_eq!(decoded.reply(), &before, "{kind}");
            }
        }
        assert_eq!(
            attached,
            adapter.spec().capabilities.hook_context.is_some(),
            "{kind}"
        );
    }
}

#[test]
fn prompt_context_capability_agrees_with_native_reply_support() {
    for adapter in BUILTINS {
        let kind = adapter.spec().kind;
        let supported = matches!(kind, "claude" | "codex");
        assert_eq!(
            adapter.spec().capabilities.prompt_context,
            supported,
            "{kind}"
        );
        let mut attached = false;
        for sample in adapter.conformance().classification {
            let mut decoded = adapter
                .decode_hook(sample.event_name, &sample.payload, &BTreeMap::new())
                .unwrap();
            let before = decoded.reply().clone();
            if adapter.attach_prompt_context(&mut decoded, "prompt context") {
                attached = true;
                assert!(supported, "{kind}");
                assert!(
                    adapter.waits_for_hook_reply(sample.event_name),
                    "{kind}: prompt context reply requires the feed to wait for the drainer"
                );
                let super::HookReply::Json(reply) = decoded.reply() else {
                    panic!("{kind}: prompt context needs a JSON reply");
                };
                assert_eq!(
                    reply["hookSpecificOutput"],
                    serde_json::json!({
                        "hookEventName": "UserPromptSubmit",
                        "additionalContext": "prompt context",
                    }),
                    "{kind}"
                );
                let mut post_tool = adapter
                    .decode_hook(sample.event_name, &sample.payload, &BTreeMap::new())
                    .unwrap();
                assert!(
                    !adapter.attach_hook_context(&mut post_tool, "deadline context"),
                    "{kind}: a prompt submit is never a post-tool event"
                );
            } else {
                assert_eq!(decoded.reply(), &before, "{kind}");
                assert_eq!(
                    adapter.waits_for_hook_reply(sample.event_name),
                    kind == "antigravity",
                    "{kind}: unexpected receipt wait on {}",
                    sample.event_name
                );
            }
        }
        assert_eq!(attached, supported, "{kind}");
    }
    assert!(
        super::find_definition("agy")
            .unwrap()
            .waits_for_hook_reply("Stop")
    );
}

fn builtin_definition(kind: &str) -> &'static AgentDefinition {
    BUILTINS
        .iter()
        .copied()
        .find(|adapter| adapter.spec().kind == kind)
        .unwrap_or_else(|| panic!("{kind} is a built-in"))
}

#[track_caller]
fn assert_available_deliver(
    kind: &str,
    send_now: &[crate::pane::keys::KeyStep],
    queue: &[crate::pane::keys::KeyStep],
    slash_command: &[crate::pane::keys::KeyStep],
    interrupt: &[crate::pane::keys::KeyStep],
) {
    use super::{ActionPlan, DeliverRequest};

    let adapter = builtin_definition(kind);
    let agent_kind = crate::ids::AgentKind::new_unchecked(kind);
    for (request, expected) in [
        (DeliverRequest::SendNow, send_now),
        (DeliverRequest::Queue, queue),
        (DeliverRequest::SlashCommand, slash_command),
        (DeliverRequest::Interrupt, interrupt),
    ] {
        assert_eq!(
            adapter.plan_deliver(request),
            ActionPlan::Available(expected),
            "{kind} {request:?}"
        );
        assert_eq!(
            super::plan_deliver(&agent_kind, request),
            ActionPlan::Available(expected),
            "registry {kind} {request:?}"
        );
    }
}

#[track_caller]
fn assert_fallback_deliver(adapter: &AgentDefinition) {
    use super::{ActionPlan, DeliverRequest};
    use crate::pane::keys::{KeyStep, NamedKey};

    let kind = adapter.spec().kind;
    assert!(adapter.spec().actions.deliver.is_none(), "{kind}");
    for (request, expected) in [
        (
            DeliverRequest::SendNow,
            &[KeyStep::now(NamedKey::Enter)][..],
        ),
        (DeliverRequest::Queue, &[KeyStep::now(NamedKey::Enter)][..]),
        (
            DeliverRequest::SlashCommand,
            &[KeyStep::now(NamedKey::Enter)][..],
        ),
        (
            DeliverRequest::Interrupt,
            &[KeyStep::now(NamedKey::Escape)][..],
        ),
    ] {
        assert_eq!(
            adapter.plan_deliver(request),
            ActionPlan::UnverifiedFallback(expected),
            "{kind} {request:?}"
        );
    }
}

/// The keys of the first-tier agents, which their live probes checked.
const FIRST_TIER: [&str; 6] = ["claude", "codex", "pi", "antigravity", "grok", "deepseek"];

#[test]
fn claude_sends_now_with_enter_ctrl_x_ctrl_s_and_queues_with_enter() {
    use crate::pane::keys::{KeyStep, NamedKey};

    assert_available_deliver(
        "claude",
        &[
            KeyStep::now(NamedKey::Enter),
            KeyStep::after_ms(1000, NamedKey::CtrlX),
            KeyStep::after_ms(100, NamedKey::CtrlS),
        ],
        &[KeyStep::now(NamedKey::Enter)],
        &[KeyStep::now(NamedKey::Enter)],
        &[KeyStep::now(NamedKey::Escape)],
    );
}

#[test]
fn codex_sends_now_with_enter_and_queues_with_tab() {
    use crate::pane::keys::{KeyStep, NamedKey};

    assert_available_deliver(
        "codex",
        &[KeyStep::now(NamedKey::Enter)],
        &[KeyStep::now(NamedKey::Tab)],
        &[KeyStep::now(NamedKey::Enter)],
        &[KeyStep::now(NamedKey::Escape)],
    );
}

#[test]
fn pi_sends_now_with_enter_and_queues_with_alt_enter() {
    use crate::pane::keys::{KeyStep, NamedKey};

    assert_available_deliver(
        "pi",
        &[KeyStep::now(NamedKey::Enter)],
        &[KeyStep::now(NamedKey::AltEnter)],
        &[KeyStep::now(NamedKey::Enter)],
        &[KeyStep::now(NamedKey::Escape)],
    );
}

#[test]
fn antigravity_sends_now_with_enter_alt_m_and_queues_with_enter() {
    use crate::pane::keys::{KeyStep, NamedKey};

    assert_available_deliver(
        "antigravity",
        &[
            KeyStep::now(NamedKey::Enter),
            KeyStep::after_ms(1000, NamedKey::AltM),
        ],
        &[KeyStep::now(NamedKey::Enter)],
        &[KeyStep::now(NamedKey::Enter)],
        &[KeyStep::now(NamedKey::Escape)],
    );
}

#[test]
fn grok_sends_now_with_enter_enter_queues_with_enter_and_interrupts_with_ctrl_c() {
    use crate::pane::keys::{KeyStep, NamedKey};

    assert_available_deliver(
        "grok",
        &[
            KeyStep::now(NamedKey::Enter),
            KeyStep::after_ms(1000, NamedKey::Enter),
        ],
        &[KeyStep::now(NamedKey::Enter)],
        &[KeyStep::now(NamedKey::Enter)],
        &[KeyStep::now(NamedKey::CtrlC)],
    );
}

#[test]
fn deepseek_sends_now_with_enter_and_queues_with_tab_space_backspace_enter() {
    use crate::pane::keys::{KeyStep, NamedKey};

    assert_available_deliver(
        "deepseek",
        &[KeyStep::now(NamedKey::Enter)],
        &[
            KeyStep::now(NamedKey::Tab),
            KeyStep::after_ms(100, NamedKey::Space),
            KeyStep::after_ms(100, NamedKey::Backspace),
            KeyStep::after_ms(100, NamedKey::Enter),
        ],
        &[KeyStep::now(NamedKey::Enter)],
        &[KeyStep::now(NamedKey::Escape)],
    );
}

/// OpenCode waits on a live probe of its composer, so it takes the unverified fallback until then.
#[test]
fn every_other_agent_takes_the_default_message_keys() {
    use super::{ActionPlan, ActionRecipes, DeliverRequest};
    use crate::pane::keys::{KeyStep, NamedKey};

    let unknown = crate::ids::AgentKind::new_unchecked("uninstalled-plugin");
    for (request, expected) in [
        (
            DeliverRequest::SendNow,
            &[KeyStep::now(NamedKey::Enter)][..],
        ),
        (DeliverRequest::Queue, &[KeyStep::now(NamedKey::Enter)][..]),
        (
            DeliverRequest::SlashCommand,
            &[KeyStep::now(NamedKey::Enter)][..],
        ),
        (
            DeliverRequest::Interrupt,
            &[KeyStep::now(NamedKey::Escape)][..],
        ),
    ] {
        assert_eq!(
            ActionRecipes::EMPTY.plan_deliver(request),
            ActionPlan::UnverifiedFallback(expected),
            "EMPTY {request:?}"
        );
        assert_eq!(
            super::plan_deliver(&unknown, request),
            ActionPlan::UnverifiedFallback(expected),
            "unknown {request:?}"
        );
    }
    let others = BUILTINS
        .iter()
        .copied()
        .filter(|adapter| !FIRST_TIER.contains(&adapter.spec().kind))
        .collect::<Vec<_>>();
    assert!(
        others
            .iter()
            .any(|adapter| adapter.spec().kind == "opencode")
    );
    for adapter in others {
        assert_fallback_deliver(adapter);
    }
}

#[test]
fn builtin_compact_command_instruction_and_steer_checked_facts_are_pinned() {
    use super::{
        ActionPlan, CompactContinuation, CompactGuidance, CompactMidTurn, CompactRecipe,
        CompactRequest,
    };
    use CompactContinuation::{InlineNextPrompt, SeparatePrompt};
    use CompactGuidance::{Bare, Trailing};

    let interrupting = |token, guidance| {
        Some(CompactRecipe {
            token,
            guidance,
            continuation: SeparatePrompt,
            mid_turn: CompactMidTurn::InterruptThenCommand,
        })
    };
    let steering = |guidance, continuation| {
        Some(CompactRecipe {
            token: "/compact",
            guidance,
            continuation,
            mid_turn: CompactMidTurn::Steer,
        })
    };
    let expected = [
        ("claude", steering(Trailing, SeparatePrompt)),
        ("codex", interrupting("/compact", Bare)),
        ("amp", None),
        ("copilot", interrupting("/compact", Bare)),
        ("kimi", interrupting("/compact", Bare)),
        ("pi", interrupting("/compact", Bare)),
        ("opencode", interrupting("/compact", Bare)),
        ("antigravity", steering(Bare, InlineNextPrompt)),
        ("droid", interrupting("/compress", Trailing)),
        ("kiro", interrupting("/compact", Bare)),
        ("qwen", interrupting("/compress", Bare)),
        ("grok", interrupting("/compact", Trailing)),
        ("hermes", interrupting("/compress", Trailing)),
        ("qoder", interrupting("/compact", Trailing)),
        ("omp", interrupting("/compact", Trailing)),
        ("muse", interrupting("/compact", Bare)),
        ("minimax", interrupting("/compact", Trailing)),
        ("deepseek", interrupting("/compact", Bare)),
    ];
    let kinds: Vec<_> = BUILTINS.iter().map(|adapter| adapter.spec().kind).collect();
    assert_eq!(kinds, expected.map(|(name, _)| name));
    for (name, recipe) in expected {
        let kind = crate::ids::AgentKind::new_unchecked(name);
        // Guidance a bare command cannot carry is refused, never dropped.
        let guided = recipe.filter(|recipe| recipe.guidance == Trailing);
        for (request, recipe) in [
            (CompactRequest::Plain, recipe),
            (CompactRequest::Guided, guided),
        ] {
            assert_eq!(
                super::plan_compact(&kind, request),
                recipe.map_or(ActionPlan::Unsupported, ActionPlan::Available),
                "{name} {request:?}"
            );
        }
    }

    // Trailing guidance folds onto one line; a bare command drops an automatic brief.
    let rendered = |name, guidance| {
        super::plan_compact(
            &crate::ids::AgentKind::new_unchecked(name),
            CompactRequest::Plain,
        )
        .recipe()
        .map(|recipe| recipe.render(guidance))
    };
    assert_eq!(
        rendered("claude", "focus\n  on\ttests ").as_deref(),
        Some("/compact focus on tests")
    );
    for blank in ["", " \n\t "] {
        assert_eq!(rendered("claude", blank).as_deref(), Some("/compact"));
    }
    assert_eq!(
        rendered("codex", "focus on tests").as_deref(),
        Some("/compact")
    );
    assert_eq!(
        rendered("antigravity", "focus on tests").as_deref(),
        Some("/compact")
    );
    let unknown = crate::ids::AgentKind::new_unchecked("uninstalled-plugin");
    for request in [CompactRequest::Plain, CompactRequest::Guided] {
        assert_eq!(
            super::plan_compact(&unknown, request),
            ActionPlan::Unsupported
        );
    }
}

#[test]
fn builtin_host_skill_switches_are_declared() {
    for adapter in BUILTINS {
        let spec = adapter.spec();
        assert_eq!(
            matches!(spec.host_skills, super::skills::HostSkills::Switch { .. }),
            matches!(spec.kind, "claude" | "codex"),
            "{}",
            spec.kind
        );
    }
}

#[test]
fn named_login_env_resolves_hook_install_under_the_named_home() {
    for (kind, filename) in [
        ("claude", "settings.json"),
        ("codex", "config.toml"),
        ("pi", "extensions/rimz.ts"),
        ("qwen", "settings.json"),
        ("qoder", "settings.json"),
        ("grok", "hooks/rimz.json"),
        ("minimax", "plugins/rimz/hooks/rimz.json"),
        ("deepseek", "profiles/dsh-tui/cordis.patch.yml"),
    ] {
        let temp = tempfile::tempdir().unwrap();
        let home = temp.path().join("home");
        let named = temp.path().join("named");
        fs::create_dir_all(&named).unwrap();
        let ambient = std::collections::BTreeMap::from([(
            "HOME".to_owned(),
            home.to_string_lossy().into_owned(),
        )]);
        let login_env = super::ProviderLogin::named(
            crate::ids::AgentKind::new_unchecked(kind),
            "work".parse().unwrap(),
            named.clone(),
        )
        .unwrap()
        .env(&ambient);
        let adapter = super::find_definition(kind).unwrap();
        for path in adapter.wiring_input_paths(&login_env) {
            // Grok also watches machine policy outside every home; its complete
            // path set is pinned by the installer's wiring-input test.
            assert!(
                path.starts_with(&named) || (kind == "grok" && !path.starts_with(temp.path())),
                "{kind}: {path:?}"
            );
            assert!(!path.starts_with(&home), "{kind}: {path:?}");
        }
        adapter
            .install_hooks(&login_env, Default::default())
            .unwrap();
        assert!(named.join(filename).is_file(), "{kind}");
        assert!(adapter.hooks_installed(&login_env), "{kind}");
        assert!(!adapter.hooks_installed(&ambient), "{kind}");
    }
}

#[test]
fn builtin_config_homes_resolve_only_the_explicit_launch_env() {
    let defaults = [
        ("claude", ".claude"),
        ("codex", ".codex"),
        ("amp", ".config/amp"),
        ("copilot", ".copilot"),
        ("kimi", ".kimi-code"),
        ("pi", ".pi/agent"),
        ("opencode", ".config/opencode"),
        ("antigravity", ".gemini/antigravity-cli"),
        ("droid", ".factory"),
        ("kiro", ".kiro"),
        ("qwen", ".qwen"),
        ("qoder", ".qoder"),
        ("grok", ".grok"),
        ("hermes", ".hermes"),
        ("omp", ".omp/agent"),
        ("muse", ".config/muse"),
        ("minimax", ".minimax"),
        ("deepseek", ".dsh"),
    ];
    assert_eq!(defaults.len(), BUILTINS.len());
    for adapter in BUILTINS {
        let kind = adapter.spec().kind;
        let suffix = defaults.iter().find(|(name, _)| *name == kind).unwrap().1;
        for home in ["/fixture/home", "/another/home"] {
            let env = std::collections::BTreeMap::from([("HOME".into(), home.into())]);
            assert_eq!(
                adapter.config_home(&env),
                Some(Path::new(home).join(suffix)),
                "{kind}"
            );
        }
        assert_eq!(adapter.config_home(&Default::default()), None, "{kind}");
    }
}

#[test]
fn builtin_skills_homes_follow_config_homes() {
    use super::ProjectSkills::{Native, Own, Unread};
    let own = |folder, user_first| Own {
        folder,
        main_checkout: false,
        user_first,
    };
    let table = [
        (
            "claude",
            Some(".claude/skills"),
            ManualSkill::Frontmatter,
            Own {
                folder: ".claude/skills",
                main_checkout: true,
                user_first: true,
            },
        ),
        (
            "codex",
            Some(".agents/skills"),
            ManualSkill::OpenAiPolicy,
            Native,
        ),
        (
            "amp",
            Some(".agents/skills"),
            ManualSkill::Unsupported,
            Native,
        ),
        (
            "copilot",
            Some(".agents/skills"),
            ManualSkill::Frontmatter,
            Native,
        ),
        (
            "kimi",
            Some(".agents/skills"),
            ManualSkill::Frontmatter,
            Native,
        ),
        (
            "pi",
            Some(".agents/skills"),
            ManualSkill::Frontmatter,
            Native,
        ),
        (
            "opencode",
            Some(".agents/skills"),
            ManualSkill::Unsupported,
            Native,
        ),
        (
            "antigravity",
            Some(".gemini/config/skills"),
            ManualSkill::Frontmatter,
            Native,
        ),
        (
            "droid",
            Some(".agents/skills"),
            ManualSkill::Frontmatter,
            Native,
        ),
        (
            "kiro",
            Some(".kiro/skills"),
            ManualSkill::Unsupported,
            own(".kiro/skills", false),
        ),
        (
            "qwen",
            Some(".qwen/skills"),
            ManualSkill::Frontmatter,
            Native,
        ),
        (
            "qoder",
            Some(".qoder/skills"),
            ManualSkill::Frontmatter,
            own(".qoder/skills", true),
        ),
        (
            "grok",
            Some(".agents/skills"),
            ManualSkill::Unsupported,
            Native,
        ),
        // Hermes reads project skills only under a repo root its own
        // `skills.trusted_project_dirs` lists, and that list starts empty.
        (
            "hermes",
            Some(".hermes/skills"),
            ManualSkill::Unsupported,
            Unread,
        ),
        (
            "omp",
            Some(".omp/agent/skills"),
            ManualSkill::Frontmatter,
            Native,
        ),
        (
            "muse",
            Some(".config/muse/skills"),
            ManualSkill::Unsupported,
            Native,
        ),
        ("minimax", None, ManualSkill::Unsupported, Native),
        ("deepseek", None, ManualSkill::Unsupported, Native),
    ];
    assert_eq!(table.len(), BUILTINS.len());
    for adapter in BUILTINS {
        let kind = adapter.spec().kind;
        let (_, suffix, manual, project) = table.iter().find(|(name, ..)| *name == kind).unwrap();
        assert_eq!(adapter.manual_skill(), *manual, "{kind}");
        assert_eq!(adapter.project_skills(), *project, "{kind}");
        for home in ["/fixture/home", "/another/home"] {
            let env = std::collections::BTreeMap::from([("HOME".into(), home.into())]);
            assert_eq!(
                adapter.skills_home(&env),
                suffix.map(|suffix| Path::new(home).join(suffix)),
                "{kind}"
            );
        }
        assert_eq!(adapter.skills_home(&Default::default()), None, "{kind}");
        assert_eq!(
            adapter.skills_home(&std::collections::BTreeMap::from([(
                "HOME".into(),
                String::new()
            )])),
            None,
            "{kind}"
        );
    }
    for (kind, key, value) in [
        ("claude", "CLAUDE_CONFIG_DIR", " /selected , /archive "),
        ("qwen", "QWEN_HOME", "/selected"),
        ("qoder", "QODER_CONFIG_DIR", "/selected"),
        ("kiro", "KIRO_HOME", "/selected"),
        ("hermes", "HERMES_HOME", "/selected"),
    ] {
        let adapter = BUILTINS
            .iter()
            .find(|adapter| adapter.spec().kind == kind)
            .unwrap();
        let env = std::collections::BTreeMap::from([(key.into(), value.into())]);
        assert_eq!(
            adapter.skills_home(&env),
            Some(PathBuf::from("/selected/skills")),
            "{kind}"
        );
    }
}

#[test]
fn builtin_config_homes_honor_provider_overrides() {
    let overrides = [
        (
            "claude",
            "CLAUDE_CONFIG_DIR",
            " /selected , /archive ",
            "/selected",
        ),
        ("codex", "CODEX_HOME", "/selected", "/selected"),
        ("amp", "XDG_CONFIG_HOME", "/selected", "/selected/amp"),
        ("copilot", "COPILOT_HOME", "/selected", "/selected"),
        ("kimi", "KIMI_CODE_HOME", "/selected", "/selected"),
        ("pi", "PI_CODING_AGENT_DIR", "/selected", "/selected"),
        (
            "opencode",
            "XDG_CONFIG_HOME",
            "/selected",
            "/selected/opencode",
        ),
        ("kiro", "KIRO_HOME", "/selected", "/selected"),
        ("qwen", "QWEN_HOME", "/selected", "/selected"),
        ("qoder", "QODER_CONFIG_DIR", "/selected", "/selected"),
        ("grok", "GROK_HOME", "/selected", "/selected"),
        ("hermes", "HERMES_HOME", "/selected", "/selected"),
        ("minimax", "MINIMAX_DATA_DIR", "/selected", "/selected"),
        ("deepseek", "DSH_HOME", "/selected", "/selected"),
        (
            "antigravity",
            "RIMZ_ANTIGRAVITY_HOME",
            "/selected",
            "/selected",
        ),
    ];
    for adapter in BUILTINS {
        let kind = adapter.spec().kind;
        let expected: Vec<_> = overrides
            .iter()
            .filter(|(name, key, _, _)| *name == kind && *key != "HOME" && !key.starts_with("XDG_"))
            .map(|(_, key, _, _)| *key)
            .collect();
        assert_eq!(
            adapter.config_home_env_keys(),
            expected.as_slice(),
            "{kind}"
        );
    }
    for (kind, key, value, expected) in overrides {
        let adapter = BUILTINS
            .iter()
            .find(|adapter| adapter.spec().kind == kind)
            .unwrap();
        let mut env = std::collections::BTreeMap::from([(key.into(), value.into())]);
        assert_eq!(
            adapter.config_home(&env),
            Some(PathBuf::from(expected)),
            "{kind}"
        );
        env.insert("HOME".into(), "/fixture/home".into());
        assert_eq!(
            adapter.config_home(&env),
            Some(PathBuf::from(expected)),
            "{kind}"
        );
        env.insert(key.into(), String::new());
        let empty_override = adapter.config_home(&env);
        env.remove(key);
        assert_eq!(empty_override, adapter.config_home(&env), "{kind}");
    }
}

#[test]
fn builtin_config_homes_do_not_follow_runtime_or_rimz_overrides() {
    for (kind, key) in [
        ("qwen", "QWEN_RUNTIME_DIR"),
        ("droid", "RIMZ_DROID_SETTINGS"),
        ("claude", "RIMZ_CLAUDE_SETTINGS"),
        ("copilot", "RIMZ_COPILOT_SETTINGS"),
        ("pi", "RIMZ_PI_EXTENSION"),
        ("omp", "RIMZ_OMP_EXTENSION"),
        ("qwen", "RIMZ_QWEN_SETTINGS"),
        ("qoder", "RIMZ_QODER_SETTINGS"),
        ("opencode", "RIMZ_OPENCODE_PLUGIN"),
    ] {
        let adapter = BUILTINS
            .iter()
            .find(|adapter| adapter.spec().kind == kind)
            .unwrap();
        let mut env = std::collections::BTreeMap::from([("HOME".into(), "/fixture/home".into())]);
        assert!(
            !adapter.config_home_env_keys().contains(&key),
            "{kind}: {key}"
        );
        let expected = adapter.config_home(&env);
        env.insert(key.into(), "/not-provider-config".into());
        assert_eq!(adapter.config_home(&env), expected, "{kind}");
    }
}

#[test]
fn rendered_preset_flags_have_matching_argv_declarations() {
    let fields = [
        (PresetField::Model, "model"),
        (PresetField::Effort, "high"),
        (PresetField::AutoCompact, "200000"),
    ];
    for adapter in BUILTINS {
        let definition = adapter.spec();
        for (field, value) in fields {
            let preset = field.launch_preset(value.to_owned());
            match definition.render_preset(&preset) {
                Ok(argv) => {
                    if matches!(field, PresetField::Model | PresetField::Effort)
                        && definition.launch.model_session_step
                    {
                        assert!(argv.is_empty(), "{}: {argv:?}", definition.kind);
                        assert!(definition.launch.preset_arg_matcher(field).is_none());
                        continue;
                    }
                    let matcher =
                        definition
                            .launch
                            .preset_arg_matcher(field)
                            .unwrap_or_else(|| {
                                panic!(
                                    "{} renders {field:?} without declaring its argv matcher",
                                    definition.kind
                                )
                            });
                    assert!(
                        matcher
                            .occurrences(&argv)
                            .iter()
                            .any(|occurrence| occurrence.argv_range == (0..argv.len())),
                        "{} {field:?} matcher {matcher:?} does not consume {argv:?}",
                        definition.kind
                    );
                }
                Err(_) => assert!(
                    !definition.launch.supports_preset(field),
                    "{} declares a matcher for unsupported {field:?}",
                    definition.kind
                ),
            }
        }
    }
}

#[test]
fn session_step_declarations_have_an_implementation() {
    for definition in BUILTINS {
        let supported = definition.session_step(&super::capabilities::SessionStepRequest {
            session: None,
            model: "model",
            effort: None,
            provider_argv: &[],
            cwd: std::path::Path::new("/"),
            env: &Default::default(),
        });
        assert_eq!(
            definition.spec().launch.model_session_step,
            supported.is_some(),
            "{}",
            definition.spec().kind
        );
    }
}

#[test]
fn per_pane_discovery_declarations_have_an_implementation() {
    let env = Default::default();
    for definition in BUILTINS {
        assert_eq!(
            definition.spec().capabilities.local_session_discovery
                == LocalSessionDiscovery::PerPane,
            definition
                .discover_pane_sessions(&[], &env, jiff::Timestamp::UNIX_EPOCH)
                .is_some(),
            "{}",
            definition.spec().kind
        );
    }
}

#[test]
fn preset_matchers_find_split_joined_and_config_key_occurrences() {
    let flags = PresetArgMatcher::Flag(vec!["--model".to_owned(), "-m".to_owned()]);
    let argv = strings(&[
        "--debug",
        "--model",
        "split",
        "-m",
        "short",
        "-m=short-joined",
        "--model=joined",
        "--model",
    ]);
    let occurrences = flags.occurrences(&argv);
    assert_eq!(
        occurrences
            .iter()
            .map(|occurrence| (occurrence.argv_range.clone(), occurrence.value.as_str()))
            .collect::<Vec<_>>(),
        vec![
            (1..3, "split"),
            (3..5, "short"),
            (5..6, "short-joined"),
            (6..7, "joined"),
        ]
    );

    let config = PresetArgMatcher::ConfigKey {
        flags: vec!["-c".to_owned(), "--config".to_owned()],
        key: "model_reasoning_effort".to_owned(),
    };
    let argv = strings(&[
        "-c",
        "web_search=cached",
        "-c",
        "model_reasoning_effort=high",
        "--config=model_reasoning_effort=low",
        "--config",
    ]);
    let occurrences = config.occurrences(&argv);
    assert_eq!(
        occurrences
            .iter()
            .map(|occurrence| (occurrence.argv_range.clone(), occurrence.value.as_str()))
            .collect::<Vec<_>>(),
        vec![(2..4, "high"), (4..5, "low")]
    );
}

#[test]
fn render_preset_characterization() {
    let root = tempfile::TempDir::new().expect("plugin root");
    let plugin_dir = root.path().join("fixturebot");
    fs::create_dir(&plugin_dir).expect("plugin dir");
    fs::write(plugin_dir.join("README.md"), "hook setup").expect("setup doc");
    fs::write(
        plugin_dir.join("agent.toml"),
        r#"protocol = 1
kind = "fixturebot"
display-name = "Fixture Bot"
process-names = ["fixturebot"]
emits = ["session_start", "turn_start", "turn_end"]
setup-doc = "README.md"

[launch]
bin = "fixturebot"
model-flag = "--model"
effort-flag = "--effort"
system-prompt-file-flag = "--system-prompt-file"
"#,
    )
    .expect("manifest");
    let loaded = super::plugins::load_from_root(root.path());
    assert!(loaded.errors.is_empty(), "{:?}", loaded.errors);
    assert_fallback_deliver(loaded.definitions[0]);
    assert_eq!(
        loaded.definitions[0]
            .spec()
            .launch
            .preset_arg_matcher(PresetField::SystemPromptFile),
        Some(PresetArgMatcher::Flag(vec![
            "--system-prompt-file".to_owned()
        ]))
    );

    let mut cases = Vec::new();
    for adapter in BUILTINS
        .iter()
        .copied()
        .chain(loaded.definitions.iter().copied())
    {
        for (field, value) in [
            (PresetField::Model, "model-x"),
            (PresetField::Effort, "high"),
            (PresetField::AutoCompact, "200000"),
        ] {
            cases.push(format!(
                "{}.{field:?}={:?}",
                adapter.spec().kind,
                adapter
                    .spec()
                    .render_preset(&field.launch_preset(value.to_owned()))
            ));
        }
        for field in [
            PresetField::Model,
            PresetField::Effort,
            PresetField::AutoCompact,
        ] {
            cases.push(format!(
                "{}.empty-{field:?}={:?}",
                adapter.spec().kind,
                adapter
                    .spec()
                    .render_preset(&field.launch_preset(String::new()))
            ));
        }
        // Model and effort together pin flag order and which field an adapter
        // rejects first — the composition the per-field cases cannot show.
        cases.push(format!(
            "{}.all={:?}",
            adapter.spec().kind,
            adapter.spec().render_preset(&LaunchPreset {
                model: Some("model-x".to_owned()),
                effort: Some("high".to_owned()),
                ..Default::default()
            })
        ));
    }
    insta::assert_snapshot!(cases.join("\n"), @r#"
    claude.Model=Ok(["--model", "model-x"])
    claude.Effort=Ok(["--effort", "high"])
    claude.AutoCompact=Ok(["--autocompact", "200000"])
    claude.empty-Model=Ok([])
    claude.empty-Effort=Ok([])
    claude.empty-AutoCompact=Ok([])
    claude.all=Ok(["--model", "model-x", "--effort", "high"])
    codex.Model=Ok(["--model", "model-x"])
    codex.Effort=Ok(["-c", "model_reasoning_effort=high"])
    codex.AutoCompact=Ok(["-c", "model_auto_compact_token_limit=200000"])
    codex.empty-Model=Ok([])
    codex.empty-Effort=Ok([])
    codex.empty-AutoCompact=Ok([])
    codex.all=Ok(["--model", "model-x", "-c", "model_reasoning_effort=high"])
    amp.Model=Ok(["--mode", "model-x"])
    amp.Effort=Err(UnsupportedField { agent: "amp", field: "effort", reason: None })
    amp.AutoCompact=Err(UnsupportedField { agent: "amp", field: "auto-compact", reason: None })
    amp.empty-Model=Ok([])
    amp.empty-Effort=Ok([])
    amp.empty-AutoCompact=Ok([])
    amp.all=Err(UnsupportedField { agent: "amp", field: "effort", reason: None })
    copilot.Model=Ok(["--model", "model-x"])
    copilot.Effort=Ok(["--reasoning-effort", "high"])
    copilot.AutoCompact=Err(UnsupportedField { agent: "copilot", field: "auto-compact", reason: None })
    copilot.empty-Model=Ok([])
    copilot.empty-Effort=Ok([])
    copilot.empty-AutoCompact=Ok([])
    copilot.all=Ok(["--model", "model-x", "--reasoning-effort", "high"])
    kimi.Model=Ok(["--model", "model-x"])
    kimi.Effort=Err(UnsupportedField { agent: "kimi", field: "effort", reason: None })
    kimi.AutoCompact=Err(UnsupportedField { agent: "kimi", field: "auto-compact", reason: None })
    kimi.empty-Model=Ok([])
    kimi.empty-Effort=Ok([])
    kimi.empty-AutoCompact=Ok([])
    kimi.all=Err(UnsupportedField { agent: "kimi", field: "effort", reason: None })
    pi.Model=Ok(["--model", "model-x"])
    pi.Effort=Ok(["--thinking", "high"])
    pi.AutoCompact=Err(UnsupportedField { agent: "pi", field: "auto-compact", reason: None })
    pi.empty-Model=Ok([])
    pi.empty-Effort=Ok([])
    pi.empty-AutoCompact=Ok([])
    pi.all=Ok(["--model", "model-x", "--thinking", "high"])
    opencode.Model=Ok([])
    opencode.Effort=Ok([])
    opencode.AutoCompact=Err(UnsupportedField { agent: "opencode", field: "auto-compact", reason: None })
    opencode.empty-Model=Ok([])
    opencode.empty-Effort=Ok([])
    opencode.empty-AutoCompact=Ok([])
    opencode.all=Ok([])
    antigravity.Model=Ok(["--model", "model-x"])
    antigravity.Effort=Ok(["--effort", "high"])
    antigravity.AutoCompact=Err(UnsupportedField { agent: "antigravity", field: "auto-compact", reason: None })
    antigravity.empty-Model=Ok([])
    antigravity.empty-Effort=Ok([])
    antigravity.empty-AutoCompact=Ok([])
    antigravity.all=Ok(["--model", "model-x", "--effort", "high"])
    droid.Model=Err(UnsupportedField { agent: "droid", field: "model", reason: None })
    droid.Effort=Err(UnsupportedField { agent: "droid", field: "effort", reason: None })
    droid.AutoCompact=Err(UnsupportedField { agent: "droid", field: "auto-compact", reason: None })
    droid.empty-Model=Ok([])
    droid.empty-Effort=Ok([])
    droid.empty-AutoCompact=Ok([])
    droid.all=Err(UnsupportedField { agent: "droid", field: "model", reason: None })
    kiro.Model=Ok(["--model", "model-x"])
    kiro.Effort=Ok(["--effort", "high"])
    kiro.AutoCompact=Err(UnsupportedField { agent: "kiro", field: "auto-compact", reason: None })
    kiro.empty-Model=Ok([])
    kiro.empty-Effort=Ok([])
    kiro.empty-AutoCompact=Ok([])
    kiro.all=Ok(["--model", "model-x", "--effort", "high"])
    qwen.Model=Ok(["--model", "model-x"])
    qwen.Effort=Err(UnsupportedField { agent: "qwen", field: "effort", reason: None })
    qwen.AutoCompact=Err(UnsupportedField { agent: "qwen", field: "auto-compact", reason: None })
    qwen.empty-Model=Ok([])
    qwen.empty-Effort=Ok([])
    qwen.empty-AutoCompact=Ok([])
    qwen.all=Err(UnsupportedField { agent: "qwen", field: "effort", reason: None })
    grok.Model=Ok(["--model", "model-x"])
    grok.Effort=Ok(["--reasoning-effort", "high"])
    grok.AutoCompact=Err(UnsupportedField { agent: "grok", field: "auto-compact", reason: None })
    grok.empty-Model=Ok([])
    grok.empty-Effort=Ok([])
    grok.empty-AutoCompact=Ok([])
    grok.all=Ok(["--model", "model-x", "--reasoning-effort", "high"])
    hermes.Model=Ok(["--model", "model-x"])
    hermes.Effort=Ok(["--reasoning", "high"])
    hermes.AutoCompact=Err(UnsupportedField { agent: "hermes", field: "auto-compact", reason: None })
    hermes.empty-Model=Ok([])
    hermes.empty-Effort=Ok([])
    hermes.empty-AutoCompact=Ok([])
    hermes.all=Ok(["--model", "model-x", "--reasoning", "high"])
    qoder.Model=Ok(["--model", "model-x"])
    qoder.Effort=Ok(["--reasoning-effort", "high"])
    qoder.AutoCompact=Err(UnsupportedField { agent: "qoder", field: "auto-compact", reason: None })
    qoder.empty-Model=Ok([])
    qoder.empty-Effort=Ok([])
    qoder.empty-AutoCompact=Ok([])
    qoder.all=Ok(["--model", "model-x", "--reasoning-effort", "high"])
    omp.Model=Ok(["--model", "model-x"])
    omp.Effort=Ok(["--thinking", "high"])
    omp.AutoCompact=Err(UnsupportedField { agent: "omp", field: "auto-compact", reason: None })
    omp.empty-Model=Ok([])
    omp.empty-Effort=Ok([])
    omp.empty-AutoCompact=Ok([])
    omp.all=Ok(["--model", "model-x", "--thinking", "high"])
    muse.Model=Ok(["--model", "model-x"])
    muse.Effort=Ok(["--reasoning-effort", "high"])
    muse.AutoCompact=Err(UnsupportedField { agent: "muse", field: "auto-compact", reason: None })
    muse.empty-Model=Ok([])
    muse.empty-Effort=Ok([])
    muse.empty-AutoCompact=Ok([])
    muse.all=Ok(["--model", "model-x", "--reasoning-effort", "high"])
    minimax.Model=Ok(["--model", "model-x"])
    minimax.Effort=Err(UnsupportedField { agent: "minimax", field: "effort", reason: None })
    minimax.AutoCompact=Err(UnsupportedField { agent: "minimax", field: "auto-compact", reason: None })
    minimax.empty-Model=Ok([])
    minimax.empty-Effort=Ok([])
    minimax.empty-AutoCompact=Ok([])
    minimax.all=Err(UnsupportedField { agent: "minimax", field: "effort", reason: None })
    deepseek.Model=Err(UnsupportedField { agent: "deepseek", field: "model", reason: Some("dsh-tui reads ~/.dsh-tui/model.json globally with no per-launch override") })
    deepseek.Effort=Err(UnsupportedField { agent: "deepseek", field: "effort", reason: Some("dsh-tui reads ~/.dsh-tui/effort.json globally with no per-launch override") })
    deepseek.AutoCompact=Err(UnsupportedField { agent: "deepseek", field: "auto-compact", reason: None })
    deepseek.empty-Model=Ok([])
    deepseek.empty-Effort=Ok([])
    deepseek.empty-AutoCompact=Ok([])
    deepseek.all=Err(UnsupportedField { agent: "deepseek", field: "model", reason: Some("dsh-tui reads ~/.dsh-tui/model.json globally with no per-launch override") })
    fixturebot.Model=Ok(["--model", "model-x"])
    fixturebot.Effort=Ok(["--effort", "high"])
    fixturebot.AutoCompact=Err(UnsupportedField { agent: "fixturebot", field: "auto-compact", reason: None })
    fixturebot.empty-Model=Ok([])
    fixturebot.empty-Effort=Ok([])
    fixturebot.empty-AutoCompact=Ok([])
    fixturebot.all=Ok(["--model", "model-x", "--effort", "high"])
    "#);
}

/// `launch_plan::compile` expects an agent file from every adapter whose system prompt
/// rides one. A process plugin's `system-prompt-file-flag` renders a plain flag matcher
/// (`render_preset_characterization`) and its adapter renders no agent file.
#[test]
fn agent_file_matcher_comes_with_an_agent_file() {
    let env = std::collections::BTreeMap::new();
    let input = super::AgentFileInput {
        profile: None,
        prompt: "prompt",
        reminder: "",
        tools: None,
        native_subagents: true,
        native_ask: true,
        env: &env,
        mcp: super::capabilities::McpLaunch {
            server: None,
            mcps: None,
            granted: false,
            login_env: &env,
            rendered_tools: None,
            code_mode: None,
            served: &[],
            always: &[],
        },
    };
    for adapter in BUILTINS {
        assert_eq!(
            adapter.rides_agent_file(),
            adapter.agent_file(&input).is_some(),
            "{}",
            adapter.spec().kind
        );
    }
}

/// An adapter whose system prompt rides an agent file applies a limiting `mcps` list only
/// there, so its file must change with the list; one that dropped it would launch with every
/// server while the layout refusal promised a limit.
#[test]
fn agent_file_kinds_write_a_limiting_mcps_list() {
    let home = tempfile::tempdir().unwrap();
    let plugin = home.path().join(".gemini/config/plugins/rimz");
    fs::create_dir_all(&plugin).unwrap();
    fs::write(
        plugin.join("plugin.json"),
        r#"{"name":"rimz","author":"RimZ"}"#,
    )
    .unwrap();
    let env =
        std::collections::BTreeMap::from([("HOME".to_owned(), home.path().display().to_string())]);
    let limited: Vec<crate::config::McpName> = vec!["github".parse().unwrap()];
    let bytes = |mcps: Option<&[crate::config::McpName]>, adapter: &AgentDefinition| {
        adapter
            .agent_file(&super::AgentFileInput {
                profile: None,
                prompt: "prompt",
                reminder: "",
                tools: None,
                native_subagents: true,
                native_ask: true,
                env: &env,
                mcp: super::capabilities::McpLaunch {
                    server: None,
                    mcps,
                    granted: false,
                    login_env: &env,
                    rendered_tools: None,
                    code_mode: None,
                    served: &[],
                    always: &[],
                },
            })
            .map(|file| file.unwrap().bytes)
    };
    for adapter in BUILTINS {
        let Some(open) = bytes(None, adapter) else {
            continue;
        };
        assert_ne!(
            Some(open),
            bytes(Some(&limited), adapter),
            "{}",
            adapter.spec().kind
        );
    }
}

/// Every built-in adapter and a minimal process plugin, whose root the guard keeps.
fn registry_with_fixture_plugin() -> (tempfile::TempDir, Vec<&'static AgentDefinition>) {
    let root = tempfile::TempDir::new().expect("plugin root");
    let plugin_dir = root.path().join("fixturebot");
    fs::create_dir(&plugin_dir).expect("plugin dir");
    fs::write(plugin_dir.join("README.md"), "hook setup").expect("setup doc");
    fs::write(
        plugin_dir.join("agent.toml"),
        "protocol = 1\nkind = \"fixturebot\"\ndisplay-name = \"Fixture Bot\"\nprocess-names = [\"fixturebot\"]\nemits = [\"session_start\", \"turn_start\", \"turn_end\"]\nsetup-doc = \"README.md\"\n\n[launch]\nbin = \"fixturebot\"\nmodel-flag = \"--model\"\n",
    )
    .expect("manifest");
    let loaded = super::plugins::load_from_root(root.path());
    assert!(loaded.errors.is_empty(), "{:?}", loaded.errors);
    let adapters = BUILTINS
        .iter()
        .copied()
        .chain(loaded.definitions.iter().copied())
        .collect();
    (root, adapters)
}

#[test]
fn fast_switch_characterization() {
    let (_root, adapters) = registry_with_fixture_plugin();
    let mut cases = Vec::new();
    for adapter in adapters {
        let spec = adapter.spec();
        let on = spec.render_preset(&LaunchPreset {
            fast: Some(true),
            ..Default::default()
        });
        let off = spec.render_preset(&LaunchPreset {
            fast: Some(false),
            ..Default::default()
        });
        cases.push(format!(
            "{}: on={} off={off:?}",
            spec.kind,
            match on {
                Ok(argv) => format!("{argv:?}"),
                Err(err) => err.to_string(),
            }
        ));
    }
    insta::assert_snapshot!(cases.join("\n"), @r#"
    claude: on=["--settings", "{\"fastMode\":true}"] off=Ok(["--settings", "{\"fastMode\":false}"])
    codex: on=["-c", "service_tier=fast", "-c", "features.fast_mode=true"] off=Ok(["-c", "service_tier=default"])
    amp: on=["--fast"] off=Ok([])
    copilot: on=agent `copilot` has no fast-mode launch switch; launch without --fast off=Ok([])
    kimi: on=agent `kimi` has no fast-mode launch switch; use --model kimi-for-coding-highspeed off=Ok([])
    pi: on=[] off=Ok([])
    opencode: on=agent `opencode` has no fast-mode launch switch; launch without --fast off=Ok([])
    antigravity: on=agent `antigravity` has no fast-mode launch switch; launch without --fast off=Ok([])
    droid: on=agent `droid` has no fast-mode launch switch; toggle /fast inside the session off=Ok([])
    kiro: on=agent `kiro` has no fast-mode launch switch; launch without --fast off=Ok([])
    qwen: on=agent `qwen` has no fast-mode launch switch; launch without --fast off=Ok([])
    grok: on=agent `grok` has no fast-mode launch switch; launch without --fast off=Ok([])
    hermes: on=agent `hermes` has no fast-mode launch switch; launch without --fast off=Ok([])
    qoder: on=agent `qoder` has no fast-mode launch switch; launch without --fast off=Ok([])
    omp: on=agent `omp` has no fast-mode launch switch; launch without --fast off=Ok([])
    muse: on=agent `muse` has no fast-mode launch switch; launch without --fast off=Ok([])
    minimax: on=agent `minimax` has no fast-mode launch switch; launch without --fast off=Ok([])
    deepseek: on=agent `deepseek` has no fast-mode launch switch; launch without --fast off=Ok([])
    fixturebot: on=agent `fixturebot` has no fast-mode launch switch; launch without --fast off=Ok([])
    "#);
}

#[test]
fn code_mode_switch_characterization() {
    let (_root, adapters) = registry_with_fixture_plugin();
    let cases: Vec<_> = adapters
        .into_iter()
        .map(|adapter| {
            let spec = adapter.spec();
            format!("{}: {:?}", spec.kind, spec.launch.presets.code_mode)
        })
        .collect();
    insta::assert_snapshot!(cases.join("\n"), @r#"
    claude: Supported { tools: ["REPL", "Poll"], without_tools: [], env: Some(("CLAUDE_CODE_EXPERIMENTAL_CODE_MODE", "1")), off_env: Some(("CLAUDE_CODE_EXPERIMENTAL_CODE_MODE", "0")), off_exclude: None }
    codex: Args { on: ["-c", "features.code_mode_only=true"], off: ["-c", "features.code_mode=false", "-c", "features.code_mode_only=false"] }
    amp: Unsupported
    copilot: Unsupported
    kimi: Unsupported
    pi: Supported { tools: ["codemode"], without_tools: ["--tools", "+codemode"], env: Some(("RIMZ_PI_CODEMODE_ONLY", "1")), off_env: None, off_exclude: Some((["--exclude-tools", "-xt"], "codemode")) }
    opencode: Config { marker: "OPENCODE_CONFIG_CONTENT:experimental.full_codemode" }
    antigravity: Unsupported
    droid: Unsupported
    kiro: Unsupported
    qwen: Unsupported
    grok: Unsupported
    hermes: Unsupported
    qoder: Unsupported
    omp: Unsupported
    muse: Unsupported
    minimax: Unsupported
    deepseek: Unsupported
    fixturebot: Unsupported
    "#);
}

fn strings(values: &[&str]) -> Vec<String> {
    values.iter().map(|value| (*value).to_owned()).collect()
}

#[test]
fn turn_start_control_blocks_never_become_prompts() {
    // Hermes nests the turn's prompt under `extra.user_message`.
    fn set_prompt(payload: &mut serde_json::Value, prompt: &str) {
        payload["prompt"] = serde_json::json!(prompt);
        payload["submitted_prompt"] = serde_json::json!(prompt);
        if payload["extra"].is_object() {
            payload["extra"]["user_message"] = serde_json::json!(prompt);
        }
    }
    let root = tempfile::tempdir().unwrap();
    let plugin_dir = root.path().join("fixturebot");
    fs::create_dir(&plugin_dir).unwrap();
    fs::write(plugin_dir.join("README.md"), "hook setup").unwrap();
    fs::write(
        plugin_dir.join("agent.toml"),
        "protocol = 1\nkind = \"fixturebot\"\ndisplay-name = \"Fixture Bot\"\nprocess-names = [\"fixturebot\"]\nemits = [\"session_start\", \"turn_start\", \"turn_end\"]\nsetup-doc = \"README.md\"\n",
    )
    .unwrap();
    let loaded = super::plugins::load_from_root(root.path());
    assert!(loaded.errors.is_empty(), "{:?}", loaded.errors);
    for adapter in BUILTINS.iter().copied().chain(loaded.definitions) {
        let kind = adapter.spec().kind;
        let conformance = adapter.conformance();
        if !matches!(
            adapter.spec().lifecycle_hooks.turn_started,
            HookCoverage::Native { .. }
        ) {
            assert!(
                !conformance.classification.iter().any(|sample| {
                    sample_produces_signal(adapter, sample, LifecycleSignalKind::TurnStarted)
                }),
                "{kind}: derived/absent turn_started must not emit a hook TurnStarted fixture"
            );
            continue;
        }
        let sample = conformance
            .classification
            .iter()
            .find(|sample| {
                if !sample_produces_signal(adapter, sample, LifecycleSignalKind::TurnStarted) {
                    return false;
                }
                // Antigravity reads its transcript, not the hook's prompt fields; its injected
                // reader is covered in the adapter tests.
                if kind == "antigravity" {
                    return true;
                }
                let mut payload = sample.payload.clone();
                set_prompt(&mut payload, "a real request");
                adapter
                    .decode_hook(sample.event_name, &payload, &BTreeMap::new())
                    .unwrap()
                    .lifecycle()
                    .is_some_and(|observation| {
                        observation.prompt.as_deref() == Some("a real request")
                    })
            })
            .unwrap_or_else(|| panic!("{kind}: no turn-start fixture"));
        for tag in super::CONTROL_TAG_PREFIXES {
            let mut payload = sample.payload.clone();
            set_prompt(&mut payload, &format!("{tag}synthetic control text"));
            let decoded = adapter
                .decode_hook(sample.event_name, &payload, &BTreeMap::new())
                .unwrap();
            let observation = decoded.lifecycle().unwrap();
            assert_eq!(observation.signal.kind(), LifecycleSignalKind::TurnStarted);
            assert!(observation.prompt.is_none(), "{kind}: {tag}");
        }
    }
}

#[test]
fn classify_matches_corpus() {
    for adapter in BUILTINS {
        let kind = adapter.spec().kind;
        let conformance = adapter.conformance();
        for sample in conformance.classification {
            let decoded = adapter
                .decode_hook(sample.event_name, &sample.payload, &BTreeMap::new())
                .expect("corpus payload decodes");
            let actual = ClassifiedHook {
                class: decoded.class(),
                ask_kind: decoded.ask_kind(),
                event_name: decoded.event_name().to_owned(),
            };
            assert_eq!(
                actual, sample.expected,
                "{kind} classification sample {}",
                sample.event_name
            );
        }
    }
}

#[test]
fn classification_corpus_samples_decode_to_declared_channels() {
    for adapter in BUILTINS {
        let kind = adapter.spec().kind;
        let conformance = adapter.conformance();
        for sample in conformance.classification {
            assert_ne!(
                sample.expected.class,
                AgentHookClass::Unknown,
                "{kind} corpus sample {} must expect a real channel",
                sample.event_name
            );
            assert_ne!(
                adapter
                    .decode_hook(sample.event_name, &sample.payload, &BTreeMap::new())
                    .expect("corpus payload decodes")
                    .class(),
                AgentHookClass::Unknown,
                "{kind} native sample {} classified as unknown",
                sample.event_name
            );
        }
    }
}

#[test]
fn capability_honesty() {
    for adapter in BUILTINS {
        let kind = adapter.spec().kind;
        let capabilities = adapter.spec().capabilities;
        let conformance = adapter.conformance();
        let samples = &conformance.classification;
        let ask_kinds = producible_ask_kinds(samples);
        let has_blocking = samples
            .iter()
            .any(|sample| sample.expected.class == AgentHookClass::AwaitingUser);

        assert_eq!(
            has_blocking,
            [
                IntegrationConcern::Permission,
                IntegrationConcern::PlanApproval,
                IntegrationConcern::UserQuestion,
            ]
            .into_iter()
            .any(|concern| adapter.spec().concern_coverage(concern).is_wired()),
            "{kind} blocking classification must match ask coverage"
        );

        // Subagent honesty (capability ⟹ an observed subagent lifecycle sample) is
        // enforced by `coverage_is_complete_and_honest`'s Subagents arm.

        if !capabilities.native_ask_ui {
            assert!(
                !ask_kinds.iter().any(|kind| matches!(
                    kind,
                    AskKind::DiffReview | AskKind::PlanApproval | AskKind::Question
                )),
                "{kind} declares no native ask UI but classifies native ask kinds"
            );
        }

        assert_eq!(
            capabilities.local_session_discovery != LocalSessionDiscovery::Unsupported,
            conformance.local_session.is_some(),
            "{kind} local-session discovery requires fixture-backed behavior"
        );
        if let Some(observation) = conformance.local_session {
            assert_eq!(observation.kind.as_str(), kind);
            assert!(!observation.session_id.as_str().is_empty());
            assert!(observation.workspace.is_absolute());
            assert!(observation.transcript_path.is_absolute());
            assert!(observation.last_activity >= observation.created_at);
        }
    }
}

#[test]
fn coverage_is_complete_and_honest() {
    for adapter in BUILTINS {
        let definition = adapter.spec();
        let kind = definition.kind;
        let conformance = adapter.conformance();
        let native_events = conformance.native_event_names();

        for concern in IntegrationConcern::ALL {
            let coverage = definition.concern_coverage(concern);
            assert!(
                !coverage.detail().trim().is_empty(),
                "{kind} {concern:?} coverage must explain its wire, derivation gap, or unsupported reason"
            );
            if let ConcernCoverage::Partial { via, .. } = coverage {
                assert!(
                    !via.trim().is_empty(),
                    "{kind} {concern:?} partial coverage must name the derivation that reconstructs it"
                );
            }
            assert_coverage_honest(adapter, &conformance, &native_events, concern, coverage);
        }
    }
}

/// The six user-facing marks are the compatibility matrix a person reads before
/// picking an agent. They answer what lands on screen and when, so a mark may
/// sit below its mechanism — a wired concern that still arrives late or
/// incomplete rolls up to partial. It may never sit above it: a full mark
/// always rests on wired mechanism, and an unsupported mark always rests on
/// unsupported mechanism. Those two directions are what this pins.
#[test]
fn user_capabilities_are_complete_and_grounded() {
    for adapter in BUILTINS {
        let spec = adapter.spec();
        let kind = spec.kind;
        let coverage = spec.coverage;

        for (capability, level) in spec.user_coverage.iter() {
            let label = capability.short_label();
            assert!(
                !level.detail().trim().is_empty(),
                "{kind} {label} must say what the user gets, what it still lacks, or why it is empty"
            );
            if let CapabilityLevel::Partial { shows, .. } = level {
                assert!(
                    !shows.trim().is_empty(),
                    "{kind} {label} partial must name what does land, not only what is missing"
                );
            }
        }

        let backing: [(UserCapability, &[ConcernCoverage]); 5] = [
            (UserCapability::State, &[coverage.turn_lifecycle]),
            (
                UserCapability::Live,
                &[coverage.context_usage, coverage.realtime_cost],
            ),
            (UserCapability::History, &[coverage.account_spend]),
            (
                UserCapability::Ask,
                &[
                    coverage.permission,
                    coverage.plan_approval,
                    coverage.user_question,
                ],
            ),
            (UserCapability::Subagents, &[coverage.subagents]),
        ];

        for (capability, concerns) in backing {
            let level = spec.user_coverage.get(capability);
            let label = capability.short_label();
            if level.is_full() {
                // Ask is satisfied by any one blocking-prompt concern; the rest
                // need every concern behind them wired.
                let grounded = if matches!(capability, UserCapability::Ask) {
                    concerns.iter().any(|concern| concern.is_wired())
                } else {
                    concerns.iter().all(|concern| concern.is_wired())
                };
                assert!(
                    grounded,
                    "{kind} claims full {label} without wired mechanism behind it"
                );
            }
            if level.is_unsupported() {
                assert!(
                    concerns
                        .iter()
                        .all(|concern| matches!(concern, ConcernCoverage::Unsupported { .. })),
                    "{kind} claims unsupported {label} while mechanism behind it still reports"
                );
            }
        }
    }
}

#[test]
fn lifecycle_hooks_are_complete_and_honest() {
    for adapter in BUILTINS {
        let definition = adapter.spec();
        let kind = definition.kind;
        let conformance = adapter.conformance();
        let native_events = conformance.native_event_names();

        for signal_kind in LifecycleSignalKind::ALL {
            let coverage = definition.lifecycle_hooks.get(signal_kind);
            assert!(
                !coverage.detail().trim().is_empty(),
                "{kind} {signal_kind:?} hook coverage must name its native event, derivation gap, or absent reason"
            );
            if let HookCoverage::Derived { via, .. } = coverage {
                assert!(
                    !via.trim().is_empty(),
                    "{kind} {signal_kind:?} derived hook coverage must name the derivation that reconstructs it"
                );
            }
            assert_lifecycle_hook_honest(
                adapter,
                &conformance.classification,
                &native_events,
                signal_kind,
                coverage,
            );
        }

        assert_hook_matches_concern(
            adapter,
            LifecycleSignalKind::Ended,
            IntegrationConcern::SessionEnd,
        );
        assert_hook_matches_concern(
            adapter,
            LifecycleSignalKind::SubagentStarted,
            IntegrationConcern::Subagents,
        );
        assert_hook_matches_concern(
            adapter,
            LifecycleSignalKind::SubagentStopped,
            IntegrationConcern::Subagents,
        );
        assert_compaction_hooks_match_concern(adapter);
    }
}

#[test]
fn session_end_policy_follows_native_catalog_event() {
    for adapter in BUILTINS {
        let definition = adapter.spec();
        let conformance = adapter.conformance();
        let samples = &conformance.classification;
        let decoded_ends = |event: &str| {
            samples
                .iter()
                .find(|sample| sample.event_name == event)
                .is_some_and(|sample| {
                    adapter
                        .decode_hook(sample.event_name, &sample.payload, &BTreeMap::new())
                        .expect("catalog payload decodes")
                        .ends_session()
                })
        };
        match definition.lifecycle_hooks.ended {
            HookCoverage::Native { event } => assert!(
                decoded_ends(event),
                "{} must end on {event}",
                definition.kind
            ),
            HookCoverage::Derived { .. } | HookCoverage::Absent { .. } => assert!(
                !samples.iter().any(|sample| decoded_ends(sample.event_name)),
                "{} derived/absent end must stay false",
                definition.kind
            ),
        }
    }
}

#[test]
fn realtime_cost_matches_coverage() {
    for adapter in BUILTINS {
        let kind = adapter.spec().kind;
        let coverage = coverage_for(adapter, IntegrationConcern::RealtimeCost);
        let conformance = adapter.conformance();
        assert_eq!(
            !matches!(coverage, ConcernCoverage::Unsupported { .. }),
            realtime_cost_from_fixture(adapter, &conformance),
            "{kind} RealtimeCost coverage must match session_cost_usd fixture output"
        );
    }
}

#[test]
fn wiring_inputs_cover_every_provider_file_used_for_admission() {
    let login_env = crate::agents::ambient_env();
    for adapter in BUILTINS {
        let kind = adapter.spec().kind;
        let paths = adapter.wiring_input_paths(&login_env);
        match kind {
            "claude" | "deepseek" | "grok" | "kiro" => assert!(
                paths.is_empty(),
                "{kind} local discovery needs no provider wiring input"
            ),
            "antigravity" => assert_eq!(paths.len(), 7, "Antigravity plugin, hooks and settings"),
            "codex" => assert_eq!(paths.len(), 1, "Codex model config input"),
            "copilot" => assert_eq!(paths.len(), 2, "Copilot hook and settings inputs"),
            "hermes" => assert_eq!(paths.len(), 2, "Hermes hooks and trust inputs"),
            _ if adapter.spec().capabilities.local_session_discovery
                == LocalSessionDiscovery::Unsupported
                && adapter.spec().has_wired_hook_install() =>
            {
                assert!(!paths.is_empty(), "{kind} hook admission input")
            }
            _ => {}
        }
    }
}

#[test]
fn bare_agent_commands_have_no_untracked_mode_fix() {
    for adapter in BUILTINS {
        for command in adapter.spec().bin_names {
            assert_eq!(adapter.untracked_mode_fix(command), None, "{command}");
        }
    }
}

#[test]
fn awaiting_input_projects_to_waiting() {
    for adapter in BUILTINS {
        let kind = adapter.spec().kind;
        let conformance = adapter.conformance();
        for ask_kind in producible_ask_kinds(&conformance.classification) {
            let prior = LifecycleState {
                status: AgentStatus::Running,
                phase: TurnPhase::Reasoning,
                compacting: false,
            };
            let transition = step(
                Some(&prior),
                None,
                PriorTurnIds::default(),
                &LifecycleSignal::AwaitingInput {
                    extra_questions: 0,
                    kind: ask_kind,
                    ask_id: None,
                    detail: None,
                    native_key: None,
                    granted_mode: None,
                    permission_tool: None,
                    plan_excerpt: None,
                },
            );

            assert_eq!(
                transition.next.status,
                AgentStatus::Waiting,
                "{kind} pending {ask_kind:?} should project to waiting"
            );
            assert_eq!(
                transition.next.phase,
                TurnPhase::Idle,
                "{kind} waiting phase"
            );
        }
    }
}

#[test]
fn loaded_plugin_uses_the_same_descriptor_cross_checks() {
    let root = tempfile::TempDir::new().expect("plugin root");
    let plugin_dir = root.path().join("fixturebot");
    fs::create_dir(&plugin_dir).expect("plugin dir");
    fs::write(plugin_dir.join("README.md"), "hook setup").expect("setup doc");
    fs::write(
        plugin_dir.join("agent.toml"),
        r#"protocol = 1
kind = "fixturebot"
display-name = "Fixture Bot"
process-names = ["fixturebot"]
emits = ["session_start", "turn_start", "turn_end"]
setup-doc = "README.md"
"#,
    )
    .expect("manifest");
    let loaded = super::plugins::load_from_root(root.path());
    assert!(loaded.errors.is_empty(), "{:?}", loaded.errors);
    let adapter = loaded.definitions[0];
    assert_fallback_deliver(adapter);
    let conformance = adapter.conformance();
    let native_events = conformance.native_event_names();

    for concern in IntegrationConcern::ALL {
        let coverage = coverage_for(adapter, concern);
        assert_coverage_honest(adapter, &conformance, &native_events, concern, coverage);
    }

    for signal_kind in LifecycleSignalKind::ALL {
        let coverage = hook_coverage_for(adapter, signal_kind);
        assert_lifecycle_hook_honest(
            adapter,
            &conformance.classification,
            &native_events,
            signal_kind,
            coverage,
        );
    }
    assert_hook_matches_concern(
        adapter,
        LifecycleSignalKind::Ended,
        IntegrationConcern::SessionEnd,
    );
    assert_hook_matches_concern(
        adapter,
        LifecycleSignalKind::SubagentStarted,
        IntegrationConcern::Subagents,
    );
    assert_hook_matches_concern(
        adapter,
        LifecycleSignalKind::SubagentStopped,
        IntegrationConcern::Subagents,
    );
    assert_compaction_hooks_match_concern(adapter);
}

fn producible_ask_kinds(samples: &[ClassificationSample]) -> Vec<AskKind> {
    let mut kinds = Vec::new();
    for sample in samples {
        if let Some(kind) = sample.expected.ask_kind
            && !kinds.contains(&kind)
        {
            kinds.push(kind);
        }
    }
    kinds
}

fn assert_coverage_honest(
    adapter: &AgentDefinition,
    conformance: &AdapterConformance,
    native_events: &[&str],
    concern: IntegrationConcern,
    coverage: ConcernCoverage,
) {
    let definition = adapter.spec();
    let kind = definition.kind;
    let samples = &conformance.classification;
    // `Partial` and `Unsupported` generally assert no native signal carries
    // the concern. Compaction and subagents are the exceptions: a partial can
    // expose only part of their multi-signal or multi-provider surface.
    let wired = coverage.is_wired();
    match concern {
        IntegrationConcern::TurnLifecycle => assert_eq!(
            wired,
            observes_turn_lifecycle(adapter, samples),
            "{kind} TurnLifecycle coverage must match observed lifecycle samples"
        ),
        IntegrationConcern::Permission => assert_eq!(
            wired,
            has_ask_kind(samples, AskKind::Permission),
            "{kind} Permission coverage must match classified permission ask samples"
        ),
        IntegrationConcern::PlanApproval => assert_eq!(
            wired,
            has_ask_kind(samples, AskKind::PlanApproval)
                || has_blocking_tool_kind(definition, AskKind::PlanApproval)
                || derived_ask_kind(adapter, conformance.derived_ask.as_ref())
                    == Some(AskKind::PlanApproval),
            "{kind} PlanApproval coverage must match blocking plan ask/tool classification"
        ),
        IntegrationConcern::UserQuestion => assert_eq!(
            wired,
            has_ask_kind(samples, AskKind::Question)
                || has_blocking_tool_kind(definition, AskKind::Question),
            "{kind} UserQuestion coverage must match blocking question ask/tool classification"
        ),
        IntegrationConcern::Answer => assert_eq!(
            wired,
            adapter.answer_actions().supports_any(),
            "{kind} Answer coverage must match adapter answer_actions"
        ),
        IntegrationConcern::Compaction => {
            let opener = hook_coverage_for(adapter, LifecycleSignalKind::Compacting);
            let closer = hook_coverage_for(adapter, LifecycleSignalKind::CompactionEnded);
            let expected = match (opener, closer) {
                (HookCoverage::Native { .. }, HookCoverage::Native { .. }) => "wired",
                (HookCoverage::Absent { .. }, HookCoverage::Absent { .. }) => "unsupported",
                _ => "partial",
            };
            let actual = match coverage {
                ConcernCoverage::Wired { .. } => "wired",
                ConcernCoverage::Partial { .. } => "partial",
                ConcernCoverage::Unsupported { .. } => "unsupported",
            };
            assert_eq!(
                actual, expected,
                "{kind} Compaction coverage must match its opener/closer hook coverage"
            );
            assert_eq!(
                !matches!(coverage, ConcernCoverage::Unsupported { .. }),
                observes_compaction(adapter, samples),
                "{kind} Compaction coverage must match observed compaction lifecycle samples"
            );
        }
        IntegrationConcern::Subagents => {
            let observes_natively = [
                LifecycleSignalKind::SubagentStarted,
                LifecycleSignalKind::SubagentStopped,
            ]
            .into_iter()
            .any(|signal| {
                matches!(
                    hook_coverage_for(adapter, signal),
                    HookCoverage::Native { .. }
                )
            });
            assert_eq!(
                observes_natively,
                observes_subagent_lifecycle(adapter, samples),
                "{kind} Subagents coverage must match observed subagent lifecycle samples"
            );
        }
        IntegrationConcern::LaunchReminders => {
            assert!(
                !matches!(coverage, ConcernCoverage::Partial { .. }),
                "{kind} LaunchReminders coverage cannot be partial"
            );
            assert_eq!(
                wired,
                adapter.append_system_text_channel().is_some(),
                "{kind} LaunchReminders coverage must match append_system_text_channel"
            );
        }
        IntegrationConcern::BackgroundParking => {}
        IntegrationConcern::BackgroundShells => assert_eq!(
            wired,
            reports_background_shells(adapter, samples),
            "{kind} BackgroundShells coverage must match background-shell reports in its corpus"
        ),
        IntegrationConcern::SessionEnd => assert_eq!(
            wired,
            samples
                .iter()
                .filter(|sample| native_events.contains(&sample.event_name))
                .any(|sample| {
                    adapter
                        .decode_hook(sample.event_name, &sample.payload, &BTreeMap::new())
                        .expect("native event decodes")
                        .ends_session()
                }),
            "{kind} SessionEnd coverage must match a native session-ending event"
        ),
        IntegrationConcern::IdleNotification => {
            if wired {
                assert!(
                    native_event_classifies(adapter, samples, native_events, "Notification"),
                    "{kind} wired IdleNotification coverage requires a native Notification event"
                );
            }
        }
        IntegrationConcern::RichContext | IntegrationConcern::HookInstall => {}
        IntegrationConcern::RemoteControl => assert_eq!(
            wired,
            definition.capabilities.remote_control.pane_sessions
                || definition.capabilities.remote_control.background_sessions,
            "{kind} RemoteControl coverage must match remote-control capabilities"
        ),
        IntegrationConcern::ContextUsage => {}
        IntegrationConcern::RealtimeCost => assert_eq!(
            !matches!(coverage, ConcernCoverage::Unsupported { .. }),
            realtime_cost_from_fixture(adapter, conformance),
            "{kind} RealtimeCost coverage must match session_cost_usd fixture output"
        ),
        IntegrationConcern::AccountSpend | IntegrationConcern::ToolStats => {}
    }
}

fn coverage_for(adapter: &AgentDefinition, concern: IntegrationConcern) -> ConcernCoverage {
    adapter.spec().concern_coverage(concern)
}

fn hook_coverage_for(adapter: &AgentDefinition, signal_kind: LifecycleSignalKind) -> HookCoverage {
    adapter.spec().lifecycle_hooks.get(signal_kind)
}

fn assert_lifecycle_hook_honest(
    adapter: &AgentDefinition,
    samples: &[ClassificationSample],
    native_events: &[&str],
    signal_kind: LifecycleSignalKind,
    coverage: HookCoverage,
) {
    let kind = adapter.spec().kind;
    match coverage {
        HookCoverage::Native { event } => {
            assert!(
                native_events.contains(&event),
                "{kind} {signal_kind:?} native event {event} must be declared"
            );
            assert!(
                samples.iter().any(|sample| {
                    sample.event_name == event
                        && sample_produces_signal(adapter, sample, signal_kind)
                }),
                "{kind} {signal_kind:?} native event {event} must produce the declared lifecycle signal in the corpus"
            );
        }
        // A derived hook may also have a native path (Droid closes a
        // `/handoff` natively, an in-place compaction by derivation); `via`
        // must then name that event, so no native mapping goes undeclared.
        HookCoverage::Derived { via, .. } => {
            for sample in samples
                .iter()
                .filter(|sample| sample_produces_signal(adapter, sample, signal_kind))
            {
                assert!(
                    via.split(|c: char| !c.is_alphanumeric() && c != '_')
                        .any(|word| word == sample.event_name),
                    "{kind} {signal_kind:?} is derived but corpus event {} produces it without being named in `via`",
                    sample.event_name
                );
            }
        }
        HookCoverage::Absent { .. } => {
            assert!(
                !samples
                    .iter()
                    .any(|sample| sample_produces_signal(adapter, sample, signal_kind)),
                "{kind} {signal_kind:?} is declared absent but a corpus sample produces it"
            );
        }
    }
}

fn sample_produces_signal(
    adapter: &AgentDefinition,
    sample: &ClassificationSample,
    signal_kind: LifecycleSignalKind,
) -> bool {
    if signal_kind == LifecycleSignalKind::AwaitingInput {
        return adapter.spec().capabilities.native_ask_ui
            && adapter
                .decode_hook(sample.event_name, &sample.payload, &BTreeMap::new())
                .expect("corpus payload decodes")
                .class()
                == AgentHookClass::AwaitingUser;
    }
    adapter
        .decode_hook(sample.event_name, &sample.payload, &BTreeMap::new())
        .expect("corpus payload decodes")
        .lifecycle()
        .is_some_and(|observation| observation.signal.kind() == signal_kind)
}

fn assert_hook_matches_concern(
    adapter: &AgentDefinition,
    signal_kind: LifecycleSignalKind,
    concern: IntegrationConcern,
) {
    let kind = adapter.spec().kind;
    let hook = hook_coverage_for(adapter, signal_kind);
    let concern_coverage = coverage_for(adapter, concern);
    let matches = if matches!(
        concern,
        IntegrationConcern::Compaction | IntegrationConcern::Subagents
    ) {
        matches!(
            (hook, concern_coverage),
            (
                HookCoverage::Native { .. }
                    | HookCoverage::Derived { .. }
                    | HookCoverage::Absent { .. },
                ConcernCoverage::Partial { .. }
            ) | (HookCoverage::Native { .. }, ConcernCoverage::Wired { .. })
                | (
                    HookCoverage::Absent { .. },
                    ConcernCoverage::Unsupported { .. }
                )
        )
    } else {
        matches!(
            (hook, concern_coverage),
            (HookCoverage::Native { .. }, ConcernCoverage::Wired { .. })
                | (
                    HookCoverage::Derived { .. },
                    ConcernCoverage::Partial { .. }
                )
                | (
                    HookCoverage::Absent { .. },
                    ConcernCoverage::Unsupported { .. }
                )
        )
    };
    assert!(
        matches,
        "{kind} {signal_kind:?} hook coverage must agree with {concern:?} concern coverage"
    );
}

fn assert_compaction_hooks_match_concern(adapter: &AgentDefinition) {
    let opening = hook_coverage_for(adapter, LifecycleSignalKind::Compacting);
    let closing = hook_coverage_for(adapter, LifecycleSignalKind::CompactionEnded);
    let concern = coverage_for(adapter, IntegrationConcern::Compaction);
    let matches = match (opening, closing) {
        (HookCoverage::Native { .. }, HookCoverage::Native { .. }) => {
            matches!(concern, ConcernCoverage::Wired { .. })
        }
        (HookCoverage::Absent { .. }, HookCoverage::Absent { .. }) => {
            matches!(concern, ConcernCoverage::Unsupported { .. })
        }
        _ => matches!(concern, ConcernCoverage::Partial { .. }),
    };
    assert!(
        matches,
        "{} compaction hook pair must agree with Compaction concern coverage",
        adapter.spec().kind
    );
}

/// Every adapter that reports an effort, through a push payload, a local refresh, or a hook.
const CONTEXT_EFFORT_KINDS: &[&str] = &[
    "amp",
    "antigravity",
    "claude",
    "codex",
    "copilot",
    "deepseek",
    "droid",
    "grok",
    "kimi",
    "kiro",
    "omp",
    "opencode",
    "pi",
];

/// Every adapter whose `decode_hook` reads an effort from the hook payload itself. Grok, Droid,
/// and Kimi also set a launch effort from a hook, but read it from a provider file.
const HOOK_EFFORT_KINDS: &[&str] = &[
    "amp",
    "antigravity",
    "claude",
    "codex",
    "omp",
    "opencode",
    "pi",
];

#[test]
fn context_model_fields_never_carry_the_effort() {
    let mut failures = Vec::new();
    for adapter in BUILTINS {
        let kind = adapter.spec().kind;
        let fixtures = adapter.conformance().context_model;
        if CONTEXT_EFFORT_KINDS.contains(&kind) && fixtures.is_empty() {
            failures.push(format!(
                "{kind} reports effort in its context and declares no context model fixture"
            ));
        }
        let declares_hook = fixtures
            .iter()
            .any(|fixture| matches!(fixture.producer, ContextModelProducer::Hook { .. }));
        if HOOK_EFFORT_KINDS.contains(&kind) && !declares_hook {
            failures.push(format!(
                "{kind} reports effort from its hook payload and declares no hook fixture"
            ));
        }
        for fixture in &fixtures {
            let Some((model_id, display_name, effort)) = produced_model_fields(adapter, fixture)
            else {
                failures.push(format!("{kind} context model fixture produced nothing"));
                continue;
            };
            for name in [&model_id, &display_name].into_iter().flatten() {
                if carries_effort(name, fixture.effort) {
                    failures.push(format!(
                        "{kind} model `{name}` carries its effort `{}`",
                        fixture.effort
                    ));
                }
            }
            let effort = effort.map(|effort| effort.to_ascii_lowercase());
            if effort.as_deref() != Some(fixture.effort) {
                failures.push(format!(
                    "{kind} fixture produced effort {effort:?}, not its declared `{}`",
                    fixture.effort
                ));
            }
        }
    }
    assert!(failures.is_empty(), "{}", failures.join("\n"));
}

/// A trailing `-<effort>`, `(<effort>)`, or `[<effort>]`, compared against the effort
/// itself so window qualifiers (`[1m]`) and model variants (`(Neon)`) pass.
fn carries_effort(name: &str, effort: &str) -> bool {
    let name = name.trim_end().to_ascii_lowercase();
    let effort = effort.to_ascii_lowercase();
    [
        format!("-{effort}"),
        format!("({effort})"),
        format!("[{effort}]"),
    ]
    .iter()
    .any(|suffix| name.ends_with(suffix.as_str()))
}

/// The model id, display name, and effort one fixture's producer reports.
fn produced_model_fields(
    adapter: &AgentDefinition,
    fixture: &ContextModelFixture,
) -> Option<(Option<String>, Option<String>, Option<String>)> {
    let kind = adapter.spec().kind;
    match &fixture.producer {
        ContextModelProducer::Push { source, payload } => {
            let context = adapter.observe_context(source, payload)?.context;
            Some((context.model_id, context.model_display_name, context.effort))
        }
        ContextModelProducer::Local {
            agent_id,
            files,
            home_env,
        } => {
            let dir = tempfile::TempDir::new().expect("context model fixture tempdir");
            for (name, body) in files {
                let path = dir.path().join(name);
                fs::create_dir_all(path.parent().expect("fixture file parent"))
                    .expect("context model fixture parent");
                fs::write(&path, body).expect("write context model fixture");
            }
            let transcript = dir
                .path()
                .join(files.first().expect("local fixture names its transcript").0)
                .to_string_lossy()
                .into_owned();
            let root = dir.path().to_string_lossy().into_owned();
            let login_env = home_env
                .iter()
                .map(|key| ((*key).to_owned(), root.clone()))
                .collect();
            let refresh = adapter.local_context_refresh(
                super::RefreshTrigger::Tick,
                &super::LocalContextRefreshCtx {
                    login_env: &login_env,
                    agent_id,
                    model_hint: None,
                    prior_session_name: None,
                    prior_model_display_name: None,
                    current_transcript_path: Some(&transcript),
                    prior_transcript_path: Some(&transcript),
                    prior_transcript_stat: None,
                    prior_model_context_limits_key: None,
                    prior_spend_fold: None,
                    open_permission_since: None,
                    prior_permission_settle: None,
                    shared_pricing_cache_path: &dir.path().join("pricing.v1.sqlite"),
                },
            )?;
            let mut context = super::AgentContext::new(kind, jiff::Timestamp::now());
            refresh.context.apply(&mut context, adapter.spec());
            Some((context.model_id, context.model_display_name, context.effort))
        }
        ContextModelProducer::Hook {
            event_name,
            payload,
        } => {
            let decoded = adapter
                .decode_hook(event_name, payload, &BTreeMap::new())
                .ok()?;
            let launch = &decoded.lifecycle()?.launch;
            Some((launch.model.clone(), None, launch.effort.clone()))
        }
    }
}

fn realtime_cost_from_fixture(adapter: &AgentDefinition, conformance: &AdapterConformance) -> bool {
    let prices = PriceBook::fixture();
    if let Some(fixture) = conformance.context_cost.as_ref() {
        return adapter
            .context_cost(&fixture.payload, &|| std::sync::Arc::new(prices.clone()))
            .and_then(|cost| cost.total_cost_usd)
            .is_some_and(|cost| cost > 0.0);
    }
    conformance.spend.as_ref().is_some_and(|fixture| {
        let dir = tempfile::TempDir::new().expect("spend fixture tempdir");
        let path = materialize_spend_fixture(dir.path(), fixture);
        super::spending::session_cost_usd(adapter, fixture.session_id, &path, &prices)
            .and_then(|cost| cost.total_cost_usd)
            .is_some_and(|cost| cost > 0.0)
    })
}

fn materialize_spend_fixture(dir: &Path, fixture: &SpendFixture) -> PathBuf {
    let path = dir.join(fixture.file_name);
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent).expect("spend fixture parent");
    }
    match fixture.body {
        SpendFixtureBody::Jsonl(body) => {
            fs::write(&path, format!("{body}\n")).expect("write spend JSONL fixture");
        }
        SpendFixtureBody::OpencodeSqlite { data } => {
            let db = crate::testkit::opencode::OpenCodeDb::new(&path, false, false);
            db.message(
                "msg",
                fixture.session_id,
                "assistant",
                1_780_394_400_000,
                data,
            );
        }
    }
    path
}

fn derived_ask_kind(
    adapter: &AgentDefinition,
    fixture: Option<&DerivedAskFixture>,
) -> Option<AskKind> {
    let fixture = fixture?;
    let dir = tempfile::TempDir::new().expect("derived ask fixture tempdir");
    let path = materialize_derived_ask_fixture(dir.path(), fixture);
    let mut payload = fixture.payload.clone();
    payload.as_object_mut()?.insert(
        "transcript_path".to_owned(),
        serde_json::json!(path.to_string_lossy()),
    );
    let observed = adapter
        .decode_hook(fixture.event_name, &payload, &BTreeMap::new())
        .expect("derived ask payload decodes")
        .lifecycle()
        .and_then(|observation| match &observation.signal {
            LifecycleSignal::AwaitingInput { kind, .. } => Some(*kind),
            _ => None,
        });
    assert_eq!(
        observed,
        Some(fixture.expected_kind),
        "{} derived ask fixture must produce its declared kind",
        adapter.spec().kind
    );
    observed
}

fn materialize_derived_ask_fixture(dir: &Path, fixture: &DerivedAskFixture) -> PathBuf {
    let path = dir.join(fixture.transcript_file_name);
    fs::write(&path, format!("{}\n", fixture.transcript_body))
        .expect("write derived ask JSONL fixture");
    path
}

fn has_ask_kind(samples: &[ClassificationSample], ask_kind: AskKind) -> bool {
    samples
        .iter()
        .any(|sample| sample.expected.ask_kind == Some(ask_kind))
}

fn has_blocking_tool_kind(definition: &super::AgentSpec, ask_kind: AskKind) -> bool {
    definition
        .tools
        .blocking
        .iter()
        .any(|(_, kind)| *kind == ask_kind)
}

fn observes_turn_lifecycle(adapter: &AgentDefinition, samples: &[ClassificationSample]) -> bool {
    samples.iter().any(|sample| {
        sample.expected.class == AgentHookClass::Lifecycle
            && adapter
                .decode_hook(sample.event_name, &sample.payload, &BTreeMap::new())
                .expect("corpus payload decodes")
                .lifecycle()
                .is_some_and(|obs| {
                    matches!(
                        obs.signal,
                        LifecycleSignal::Registered
                            | LifecycleSignal::TurnStarted { .. }
                            | LifecycleSignal::TurnEnded { .. }
                    )
                })
    })
}

fn observes_compaction(adapter: &AgentDefinition, samples: &[ClassificationSample]) -> bool {
    samples.iter().any(|sample| {
        sample.expected.class == AgentHookClass::Lifecycle
            && adapter
                .decode_hook(sample.event_name, &sample.payload, &BTreeMap::new())
                .expect("corpus payload decodes")
                .lifecycle()
                .is_some_and(|obs| {
                    matches!(
                        obs.signal,
                        LifecycleSignal::Compacting | LifecycleSignal::CompactionEnded { .. }
                    )
                })
    })
}

fn reports_background_shells(adapter: &AgentDefinition, samples: &[ClassificationSample]) -> bool {
    samples.iter().any(|sample| {
        adapter
            .decode_hook(sample.event_name, &sample.payload, &BTreeMap::new())
            .expect("corpus payload decodes")
            .lifecycle()
            .is_some_and(|obs| obs.background_shells.is_some())
    })
}

fn observes_subagent_lifecycle(
    adapter: &AgentDefinition,
    samples: &[ClassificationSample],
) -> bool {
    samples.iter().any(|sample| {
        sample.expected.class == AgentHookClass::Lifecycle
            && sample.event_name.to_ascii_lowercase().contains("subagent")
            && adapter
                .decode_hook(sample.event_name, &sample.payload, &BTreeMap::new())
                .expect("corpus payload decodes")
                .lifecycle()
                .is_some_and(|obs| {
                    obs.parent_agent_id.is_some()
                        && matches!(
                            obs.signal,
                            LifecycleSignal::SubagentStarted
                                | LifecycleSignal::SubagentStopped { .. }
                        )
                })
    })
}

fn native_event_classifies(
    adapter: &AgentDefinition,
    samples: &[ClassificationSample],
    native_events: &[&str],
    event_name: &str,
) -> bool {
    native_events.contains(&event_name)
        && samples.iter().any(|sample| {
            sample.event_name == event_name
                && adapter
                    .decode_hook(sample.event_name, &sample.payload, &BTreeMap::new())
                    .expect("corpus payload decodes")
                    .class()
                    == AgentHookClass::Lifecycle
        })
}

#[test]
fn permission_mode_table_matches_the_declared_arguments() {
    const DOC: &str = "docs/reference/agent-support.md";
    const AGENTS: [(&str, &str); 18] = [
        ("Claude Code", "claude"),
        ("Codex", "codex"),
        ("Pi", "pi"),
        ("OpenCode", "opencode"),
        ("Antigravity", "antigravity"),
        ("Copilot", "copilot"),
        ("Droid", "droid"),
        ("Amp", "amp"),
        ("Kiro", "kiro"),
        ("Qwen", "qwen"),
        ("Kimi", "kimi"),
        ("Grok", "grok"),
        ("Hermes", "hermes"),
        ("Qoder", "qoder"),
        ("OMP", "omp"),
        ("Muse", "muse"),
        ("MiniMax Code", "minimax"),
        ("DeepSeek", "deepseek"),
    ];
    let text = include_str!("../../../../docs/reference/agent-support.md");

    let mut mapped: Vec<&str> = AGENTS.iter().map(|(_, kind)| *kind).collect();
    let mut builtins: Vec<&str> = BUILTINS.iter().map(|adapter| adapter.spec().kind).collect();
    mapped.sort_unstable();
    builtins.sort_unstable();
    assert_eq!(
        mapped, builtins,
        "every built-in needs a label here and a row in {DOC} Permission modes"
    );

    let cells = |line: &str| -> Vec<String> {
        let inner = line.trim().trim_start_matches('|').trim_end_matches('|');
        inner
            .split('|')
            .map(|cell| cell.trim().to_owned())
            .collect()
    };
    let rows: Vec<Vec<String>> = text
        .lines()
        .skip_while(|line| line.trim() != "### Permission modes")
        .skip(1)
        .take_while(|line| !line.starts_with('#'))
        .filter(|line| line.starts_with('|'))
        .map(cells)
        .collect();
    let (header, body) = rows
        .split_first()
        .unwrap_or_else(|| panic!("{DOC} has no Permission modes table"));
    assert_eq!(
        header[0], "Agent",
        "{DOC} Permission modes header: {header:?}"
    );
    let modes: Vec<(&str, PermissionMode)> = header[1..]
        .iter()
        .map(|label| {
            let mode = label
                .to_lowercase()
                .parse()
                .unwrap_or_else(|err| panic!("{DOC} Permission modes column {label}: {err}"));
            (label.as_str(), mode)
        })
        .collect();
    for expected in [
        PermissionMode::Ask,
        PermissionMode::Auto,
        PermissionMode::AutoApprove,
        PermissionMode::Plan,
        PermissionMode::Yolo,
    ] {
        assert!(
            modes.iter().any(|(_, mode)| *mode == expected),
            "{DOC} Permission modes is missing a column for {expected}"
        );
    }
    let body: Vec<&Vec<String>> = body
        .iter()
        .filter(|row| !row.iter().all(|cell| cell.chars().all(|c| c == '-')))
        .collect();

    for row in &body {
        let label = row[0].as_str();
        assert!(
            label == "Process plugin" || AGENTS.iter().any(|(display, _)| *display == label),
            "{DOC} Permission modes has a row for {label}, which is no built-in"
        );
        assert_eq!(
            row.len(),
            header.len(),
            "{DOC} Permission modes: the {label} row has {} cells; the header has {}",
            row.len(),
            header.len()
        );
    }
    for (display, kind) in AGENTS {
        let matches: Vec<_> = body.iter().filter(|row| row[0] == display).collect();
        let [row] = matches.as_slice() else {
            panic!(
                "{DOC} Permission modes has {} rows for {display}; expected one",
                matches.len()
            );
        };
        let adapter = BUILTINS
            .iter()
            .find(|adapter| adapter.spec().kind == kind)
            .unwrap_or_else(|| panic!("no built-in adapter of kind {kind}"));
        for (column, (label, mode)) in modes.iter().enumerate() {
            let launch = adapter.spec().launch;
            let mapped = launch.permission.resolve_mode(Some(*mode)).unwrap();
            let args = launch.permission_args(mapped);
            let declared = match (args.is_empty(), launch.permission_env(mapped)) {
                (true, None) => "none".to_owned(),
                (false, None) => format!("`{}`", args.join(" ")),
                (true, Some((key, value))) => format!("`{key}={value}`"),
                (false, Some((key, value))) => format!("`{key}={value}` `{}`", args.join(" ")),
            };
            let declared = if mapped == *mode {
                declared
            } else {
                format!("{mapped}: {declared}")
            };
            let published = row[column + 1].as_str();
            assert_eq!(
                published, declared,
                "{DOC} Permission modes: {display} {label} publishes {published}; \
                 the adapter declares {declared}. Update the table or the adapter."
            );
        }
    }
}

#[test]
fn auto_approve_eligibility_requires_once_allow_and_auto_argv() {
    use super::PermissionDecision;
    use super::definition::AutoApproveSupport;

    let mut eligible_kinds = Vec::new();
    let mut yolo_group_kinds = Vec::new();
    let mut unsupported_kinds = Vec::new();
    for adapter in BUILTINS {
        let kind = adapter.spec().kind;
        let launch = adapter.spec().launch;
        match launch.permission.auto_approve {
            AutoApproveSupport::DelayedPress => {
                eligible_kinds.push(kind);
                assert!(launch.permission.auto_approve_eligible(), "{kind}");
                let offer = adapter.answer_actions().permission.unwrap_or_else(|| {
                    panic!("{kind}: auto-approve eligibility requires a declared permission action")
                });
                assert_eq!(
                    offer.decision,
                    PermissionDecision::Allow,
                    "{kind}: auto-approve requires a once-allow permission action"
                );
                assert!(
                    !launch.permission.auto.is_empty(),
                    "{kind}: auto-approve requires non-empty Auto argv"
                );
                assert_eq!(
                    launch.permission.resolve_mode(Some(PermissionMode::Auto)),
                    Some(PermissionMode::Auto),
                    "{kind}: auto-approve requires Auto to resolve to Auto"
                );
                assert_eq!(
                    launch
                        .permission
                        .resolve_mode(Some(PermissionMode::AutoApprove)),
                    Some(PermissionMode::AutoApprove),
                    "{kind}: eligible adapter must resolve AutoApprove to AutoApprove"
                );
                assert_eq!(
                    launch
                        .permission
                        .transport_mode(PermissionMode::AutoApprove),
                    PermissionMode::AutoApprove,
                    "{kind}: delayed-press adapter must keep Auto transport"
                );
            }
            AutoApproveSupport::RunsAsYolo => {
                yolo_group_kinds.push(kind);
                assert!(!launch.permission.auto_approve_eligible(), "{kind}");
                assert_eq!(
                    launch
                        .permission
                        .resolve_mode(Some(PermissionMode::AutoApprove)),
                    Some(PermissionMode::AutoApprove),
                    "{kind}: yolo-group adapter must record AutoApprove"
                );
                assert_eq!(
                    launch
                        .permission
                        .transport_mode(PermissionMode::AutoApprove),
                    PermissionMode::Yolo,
                    "{kind}: yolo-group adapter must use Yolo transport"
                );
                assert_eq!(
                    launch.permission_args(PermissionMode::AutoApprove),
                    launch.permission_args(PermissionMode::Yolo),
                    "{kind}: yolo-group AutoApprove argv must equal Yolo argv"
                );
                assert_eq!(
                    launch.permission_env(PermissionMode::AutoApprove),
                    launch.permission_env(PermissionMode::Yolo),
                    "{kind}: yolo-group AutoApprove env must equal Yolo env"
                );
            }
            AutoApproveSupport::Unsupported => {
                unsupported_kinds.push(kind);
                assert!(!launch.permission.auto_approve_eligible(), "{kind}");
                assert_eq!(
                    launch
                        .permission
                        .resolve_mode(Some(PermissionMode::AutoApprove)),
                    launch.permission.resolve_mode(Some(PermissionMode::Auto)),
                    "{kind}: unsupported adapter must map AutoApprove like Auto"
                );
                assert_eq!(
                    launch
                        .permission
                        .transport_mode(PermissionMode::AutoApprove),
                    PermissionMode::AutoApprove,
                    "{kind}: unsupported adapter must not use Yolo transport"
                );
            }
        }
    }
    yolo_group_kinds.sort_unstable();
    unsupported_kinds.sort_unstable();
    assert_eq!(
        eligible_kinds,
        vec!["claude", "antigravity"],
        "Claude and Antigravity qualify for delayed auto-approve presses today"
    );
    assert_eq!(
        yolo_group_kinds,
        vec![
            "copilot", "deepseek", "hermes", "kimi", "kiro", "muse", "omp", "opencode", "pi",
            "qoder", "qwen",
        ],
        "yolo-group built-ins run auto-approve with Yolo transport"
    );
    assert_eq!(
        unsupported_kinds,
        vec!["amp", "codex", "droid", "grok", "minimax"],
        "non-group ineligible built-ins map auto-approve like Auto"
    );
}

#[test]
fn inherit_model_mapping_per_kind() {
    use crate::agents::find_definition;
    let claude = find_definition("claude").expect("claude adapter");
    let mut parent =
        crate::agents::AgentState::stub("claude", "p1", crate::agents::AgentStatus::Running);
    assert_eq!(claude.inherit_model(&parent), Ok(None));
    parent.model = Some("claude-opus-4-8".to_owned());
    assert_eq!(
        claude.inherit_model(&parent),
        Ok(Some("claude-opus-4-8".to_owned()))
    );
    parent.attach_context(Some(crate::agents::AgentContext {
        model_id: Some("claude-sonnet-4-6".to_owned()),
        ..crate::agents::AgentContext::new("claude", jiff::Timestamp::UNIX_EPOCH)
    }));
    assert_eq!(
        claude.inherit_model(&parent),
        Ok(Some("claude-sonnet-4-6".to_owned()))
    );

    let codex = find_definition("codex").expect("codex adapter");
    let mut parent =
        crate::agents::AgentState::stub("codex", "p2", crate::agents::AgentStatus::Running);
    assert_eq!(codex.inherit_model(&parent), Ok(None));
    parent.model = Some("gpt-5.5-codex".to_owned());
    assert_eq!(
        codex.inherit_model(&parent),
        Ok(Some("gpt-5.5-codex".to_owned()))
    );
    parent.attach_context(Some(crate::agents::AgentContext {
        model_id: Some("gpt-6.1-sol".to_owned()),
        ..crate::agents::AgentContext::new("codex", jiff::Timestamp::UNIX_EPOCH)
    }));
    assert_eq!(
        codex.inherit_model(&parent),
        Ok(Some("gpt-6.1-sol".to_owned()))
    );

    let pi = find_definition("pi").expect("pi adapter");
    let mut parent =
        crate::agents::AgentState::stub("pi", "p3", crate::agents::AgentStatus::Running);
    assert_eq!(pi.inherit_model(&parent), Ok(None));
    // Virtual router: selected provider (`router`) wins over physical answering provider
    // (`anthropic`).
    parent.attach_context(Some(crate::agents::AgentContext {
        model_id: Some("routed-model".to_owned()),
        model_provider: Some("router".to_owned()),
        sub_provider: Some("anthropic".to_owned()),
        ..crate::agents::AgentContext::new("pi", jiff::Timestamp::UNIX_EPOCH)
    }));
    assert_eq!(
        pi.inherit_model(&parent),
        Ok(Some("router/routed-model".to_owned()))
    );
    // A model id carrying `/` still prefixes its selected provider (`openrouter/openrouter/auto`).
    parent.attach_context(Some(crate::agents::AgentContext {
        model_id: Some("openrouter/auto".to_owned()),
        model_provider: Some("openrouter".to_owned()),
        sub_provider: Some("openrouter".to_owned()),
        ..crate::agents::AgentContext::new("pi", jiff::Timestamp::UNIX_EPOCH)
    }));
    assert_eq!(
        pi.inherit_model(&parent),
        Ok(Some("openrouter/openrouter/auto".to_owned()))
    );
    // Physical `sub_provider` alone (unknown selected provider) must refuse, even if model has `/`.
    for model_id in ["claude-opus-4-6", "openrouter/auto"] {
        let mut pi_unknown =
            crate::agents::AgentState::stub("pi", "p4", crate::agents::AgentStatus::Running);
        pi_unknown.attach_context(Some(crate::agents::AgentContext {
            model_id: Some(model_id.to_owned()),
            model_provider: None,
            sub_provider: Some("anthropic".to_owned()),
            ..crate::agents::AgentContext::new("pi", jiff::Timestamp::UNIX_EPOCH)
        }));
        let err = pi
            .inherit_model(&pi_unknown)
            .expect_err("unknown selected provider must refuse");
        assert!(
            err.contains("pi") && err.contains("model"),
            "{model_id}: {err}"
        );
    }

    for kind in ["opencode", "antigravity", "droid"] {
        let adapter = find_definition(kind).expect("adapter");
        let mut parent =
            crate::agents::AgentState::stub(kind, "p", crate::agents::AgentStatus::Running);
        assert_eq!(
            adapter.inherit_model(&parent),
            Ok(None),
            "{kind} parent holding no model runs on its harness base"
        );
        parent.model = Some("some-model".to_owned());
        let err = adapter
            .inherit_model(&parent)
            .expect_err("unopted kind holding a model must refuse model: inherit");
        assert!(err.contains(kind) && err.contains("model"), "{kind}: {err}");
    }
}

#[test]
fn action_report_matches_typed_planners_and_facts_for_every_builtin() {
    use super::capabilities::AddedDirs;
    use super::definition::{CodeModeSwitch, DefinitionTools, HookContextReply};
    use super::skills::{HostSkills, ToolRules};
    use super::{
        ActionPlan, ActionSupport, ActionVariant, AnswerErr, AnswerRequest, CompactRequest,
        DeliverRequest, OptionRef, PermissionDecision, PlanDecision, QuestionAnswer,
        QuestionAnswers, UnsupportedReason, action_report,
    };
    use crate::transcript::{AskOption, AskQuestion};

    let deliver_variant = |request: DeliverRequest| match request {
        DeliverRequest::SendNow => ActionVariant::DeliverSendNow,
        DeliverRequest::Queue => ActionVariant::DeliverQueue,
        DeliverRequest::SlashCommand => ActionVariant::DeliverSlashCommand,
        DeliverRequest::Interrupt => ActionVariant::DeliverInterrupt,
    };
    let compact_variant = |request: CompactRequest| match request {
        CompactRequest::Plain => ActionVariant::CompactPlain,
        CompactRequest::Guided => ActionVariant::CompactGuided,
    };
    let answer_variant = |kind: AskKind| match kind {
        AskKind::Permission => Some(ActionVariant::AnswerPermission),
        AskKind::PlanApproval => Some(ActionVariant::AnswerPlanApproval),
        AskKind::Question => Some(ActionVariant::AnswerQuestion),
        AskKind::DiffReview => None,
    };
    let preset_variant = |field: PresetField| match field {
        PresetField::Model => ActionVariant::LaunchModel,
        PresetField::Effort => ActionVariant::LaunchEffort,
        PresetField::AutoCompact => ActionVariant::LaunchNativeAutoCompactWindow,
        PresetField::SystemPromptFile => ActionVariant::LaunchSystemPrompt,
    };
    let all_permission_modes = [
        PermissionMode::Auto,
        PermissionMode::AutoApprove,
        PermissionMode::Ask,
        PermissionMode::Yolo,
        PermissionMode::Plan,
    ];
    for mode in all_permission_modes {
        match mode {
            PermissionMode::Auto
            | PermissionMode::AutoApprove
            | PermissionMode::Ask
            | PermissionMode::Yolo
            | PermissionMode::Plan => {}
        }
    }

    let witness_questions = [AskQuestion {
        question: "Choose a mode".to_owned(),
        options: vec![
            AskOption {
                label: "Safe".to_owned(),
                description: None,
                caution: None,
            },
            AskOption {
                label: "Fast".to_owned(),
                description: None,
                caution: None,
            },
        ],
        multi_select: false,
        has_option_previews: false,
    }];
    let pick = OptionRef::from_question(&witness_questions[0], 0).expect("witness option 0");
    let witness_items = [QuestionAnswer::new(&witness_questions[0], vec![pick], None)
        .expect("valid single-select witness answer")];
    let witness_answers =
        QuestionAnswers::new(&witness_questions, &witness_items).expect("bound witness answers");

    let support_of = |available: bool| {
        if available {
            ActionSupport::Available
        } else {
            ActionSupport::Unsupported(UnsupportedReason::AdapterUnsupported)
        }
    };

    let mut actual_all = Vec::new();
    let mut expected_all = Vec::new();

    for adapter in BUILTINS {
        let kind = adapter.spec().kind;
        let spec = adapter.spec();
        let report = action_report(adapter);
        let reported_variants: Vec<_> = report.iter().map(|(variant, _)| *variant).collect();
        assert_eq!(
            reported_variants,
            ActionVariant::ALL,
            "{kind}: action_report must return every ActionVariant::ALL member in order"
        );
        let actual: BTreeMap<&'static str, ActionSupport> = report
            .iter()
            .map(|(variant, support)| (variant.id(), *support))
            .collect();

        let mut expected = BTreeMap::<&'static str, ActionSupport>::new();
        for request in [
            DeliverRequest::SendNow,
            DeliverRequest::Queue,
            DeliverRequest::SlashCommand,
            DeliverRequest::Interrupt,
        ] {
            let support = match adapter.plan_deliver(request) {
                ActionPlan::Available(_) => ActionSupport::Available,
                ActionPlan::UnverifiedFallback(_) => {
                    ActionSupport::Unsupported(UnsupportedReason::UnverifiedFallback)
                }
                ActionPlan::Unsupported => {
                    ActionSupport::Unsupported(UnsupportedReason::AdapterUnsupported)
                }
            };
            expected.insert(deliver_variant(request).id(), support);
        }

        for request in [CompactRequest::Plain, CompactRequest::Guided] {
            let support = match adapter.plan_compact(request) {
                ActionPlan::Available(_) => ActionSupport::Available,
                ActionPlan::Unsupported => {
                    ActionSupport::Unsupported(UnsupportedReason::AdapterUnsupported)
                }
                ActionPlan::UnverifiedFallback(_) => {
                    panic!("{kind}: plan_compact must never plan UnverifiedFallback")
                }
            };
            expected.insert(compact_variant(request).id(), support);
        }

        expected.insert(
            ActionVariant::InjectPromptEnvironment.id(),
            support_of(spec.capabilities.prompt_context),
        );
        expected.insert(
            ActionVariant::InjectMidTurnNotice.id(),
            support_of(spec.capabilities.hook_context.is_some()),
        );
        expected.insert(
            ActionVariant::InjectDeadlineStop.id(),
            support_of(
                spec.capabilities
                    .hook_context
                    .is_some_and(HookContextReply::carries_stop),
            ),
        );

        for (ask_kind, request) in [
            (
                AskKind::Permission,
                AnswerRequest::Permission(PermissionDecision::Allow),
            ),
            (
                AskKind::PlanApproval,
                AnswerRequest::PlanApproval(PlanDecision::Approve),
            ),
            (AskKind::Question, AnswerRequest::Question(witness_answers)),
        ] {
            let planned = match adapter.plan_answer(&request) {
                Ok(_) => ActionSupport::Available,
                Err(AnswerErr::Unsupported { .. }) => {
                    ActionSupport::Unsupported(UnsupportedReason::AdapterUnsupported)
                }
                Err(AnswerErr::Invalid(reason)) => {
                    panic!(
                        "{kind} {ask_kind:?}: answer witness returned Invalid instead of Ok/Unsupported: {reason}"
                    )
                }
            };
            assert_eq!(
                planned.is_available(),
                adapter.answer_actions().supports(ask_kind),
                "{kind} {ask_kind:?}: plan_answer disagrees with AnswerActions::supports"
            );
            expected.insert(
                answer_variant(ask_kind)
                    .expect("shell-answerable ask kind has an ActionVariant")
                    .id(),
                planned,
            );
        }
        assert!(
            !adapter.answer_actions().supports(AskKind::DiffReview),
            "{kind}: diff review must stay pane-only with no shell answer offer"
        );

        for variant in [
            ActionVariant::NativeChildOpen,
            ActionVariant::NativeChildSend,
            ActionVariant::NativeChildStop,
            ActionVariant::BackgroundTaskCancel,
            ActionVariant::BackgroundTaskInput,
        ] {
            expected.insert(
                variant.id(),
                ActionSupport::Unsupported(UnsupportedReason::NoRequestPath),
            );
        }

        assert_eq!(
            spec.launch.takes_system_prompt(),
            spec.launch.supports_preset(PresetField::SystemPromptFile),
            "{kind}: takes_system_prompt must agree with supports_preset(SystemPromptFile)"
        );
        for field in [
            PresetField::Model,
            PresetField::Effort,
            PresetField::AutoCompact,
            PresetField::SystemPromptFile,
        ] {
            let appended = matches!(field, PresetField::SystemPromptFile)
                && spec.launch.definitions.prompt_appends;
            expected.insert(
                preset_variant(field).id(),
                support_of(spec.launch.supports_preset(field) && !appended),
            );
        }
        expected.insert(
            ActionVariant::LaunchSystemText.id(),
            support_of(adapter.append_system_text_channel().is_some()),
        );
        expected.insert(
            ActionVariant::LaunchFast.id(),
            support_of(spec.launch.fast_args(true).is_ok()),
        );
        expected.insert(
            ActionVariant::LaunchCodeMode.id(),
            support_of(spec.launch.presets.code_mode != CodeModeSwitch::Unsupported),
        );
        expected.insert(
            ActionVariant::LaunchMaxTurns.id(),
            support_of(spec.launch.max_turn_flag.is_some()),
        );
        expected.insert(
            ActionVariant::LaunchLongPromptCache.id(),
            support_of(spec.launch.long_cache_env.is_some()),
        );
        expected.insert(
            ActionVariant::LaunchPermissionMode.id(),
            support_of(all_permission_modes.into_iter().any(|mode| {
                !spec.launch.permission_args(mode).is_empty()
                    || spec.launch.permission_env(mode).is_some()
            })),
        );
        expected.insert(
            ActionVariant::LaunchTools.id(),
            support_of(matches!(
                spec.launch.definitions.tools,
                DefinitionTools::Required(_)
                    | DefinitionTools::Optional(_)
                    | DefinitionTools::RequiredFile(_)
            )),
        );
        expected.insert(
            ActionVariant::LaunchToolRules.id(),
            support_of(!matches!(spec.tool_rules, ToolRules::Unsupported)),
        );
        expected.insert(
            ActionVariant::LaunchHostSkills.id(),
            support_of(!matches!(spec.host_skills, HostSkills::Unsupported)),
        );
        expected.insert(
            ActionVariant::LaunchRimzMcpServer.id(),
            support_of(adapter.takes_mcp_servers()),
        );
        expected.insert(
            ActionVariant::LaunchAddedDirs.id(),
            support_of(adapter.added_dirs() != AddedDirs::Unsupported),
        );
        expected.insert(
            ActionVariant::LaunchNativeSandbox.id(),
            support_of(adapter.has_native_sandbox()),
        );
        expected.insert(
            ActionVariant::LaunchResume.id(),
            support_of(adapter.supports_resume()),
        );
        expected.insert(
            ActionVariant::LaunchFork.id(),
            support_of(spec.launch.fork.is_some()),
        );
        expected.insert(
            ActionVariant::LaunchSessionPicker.id(),
            support_of(spec.launch.picker.is_some()),
        );
        expected.insert(
            ActionVariant::SetupHooks.id(),
            support_of(adapter.managed_integration().is_some()),
        );
        expected.insert(
            ActionVariant::RedeemResetCredit.id(),
            support_of(adapter.reset_credit_redeemer().is_some()),
        );

        assert_eq!(
            expected.len(),
            ActionVariant::ALL.len(),
            "{kind}: comparison test must cover every ActionVariant"
        );
        actual_all.push((kind, actual));
        expected_all.push((kind, expected));
    }

    assert_eq!(actual_all, expected_all);
}

#[test]
fn action_report_pins_variant_ids_reasons_and_checked_spot_values() {
    use std::collections::BTreeSet;

    use super::{ActionFamily, ActionSupport, ActionVariant, UnsupportedReason, action_report};

    assert_eq!(
        ActionFamily::ALL.map(ActionFamily::id),
        [
            "deliver",
            "compact",
            "inject_context",
            "answer",
            "native_child",
            "background_task",
            "launch_settings",
            "integration_setup",
            "credit_redemption",
        ]
    );
    assert_eq!(
        [
            UnsupportedReason::UnverifiedFallback,
            UnsupportedReason::AdapterUnsupported,
            UnsupportedReason::NoRequestPath,
        ]
        .map(UnsupportedReason::id),
        [
            "unverified_fallback",
            "adapter_unsupported",
            "no_request_path"
        ]
    );
    assert!(ActionSupport::Available.is_available());
    assert!(!ActionSupport::Unsupported(UnsupportedReason::UnverifiedFallback).is_available());
    assert!(!ActionSupport::Unsupported(UnsupportedReason::AdapterUnsupported).is_available());
    assert!(!ActionSupport::Unsupported(UnsupportedReason::NoRequestPath).is_available());

    let expected_ids = [
        "deliver.send_now",
        "deliver.queue",
        "deliver.slash_command",
        "deliver.interrupt",
        "compact.plain",
        "compact.guided",
        "inject_context.prompt_environment",
        "inject_context.mid_turn_notice",
        "inject_context.deadline_stop",
        "answer.permission",
        "answer.plan_approval",
        "answer.question",
        "native_child.open",
        "native_child.send",
        "native_child.stop",
        "background_task.cancel",
        "background_task.input",
        "launch_settings.model",
        "launch_settings.effort",
        "launch_settings.native_auto_compact_window",
        "launch_settings.system_prompt",
        "launch_settings.system_text",
        "launch_settings.fast",
        "launch_settings.code_mode",
        "launch_settings.max_turns",
        "launch_settings.long_prompt_cache",
        "launch_settings.permission_mode",
        "launch_settings.tools",
        "launch_settings.tool_rules",
        "launch_settings.host_skills",
        "launch_settings.rimz_mcp_server",
        "launch_settings.added_dirs",
        "launch_settings.native_sandbox",
        "launch_settings.resume",
        "launch_settings.fork",
        "launch_settings.session_picker",
        "integration_setup.hooks",
        "credit_redemption.reset_credit",
    ];
    let actual_ids: Vec<_> = ActionVariant::ALL.iter().map(|v| v.id()).collect();
    assert_eq!(actual_ids, expected_ids);
    let unique: BTreeSet<_> = actual_ids.iter().copied().collect();
    assert_eq!(unique.len(), ActionVariant::ALL.len());
    for variant in ActionVariant::ALL {
        let prefix = format!("{}.", variant.family().id());
        assert!(
            variant.id().starts_with(&prefix),
            "{:?} id `{}` must start with `{prefix}`",
            variant,
            variant.id()
        );
    }

    let lookup = |kind: &str, variant: ActionVariant| {
        action_report(builtin_definition(kind))
            .into_iter()
            .find_map(|(entry, support)| (entry == variant).then_some(support))
    };

    let avail = Some(ActionSupport::Available);
    let fallback = Some(ActionSupport::Unsupported(
        UnsupportedReason::UnverifiedFallback,
    ));
    let unsupported = Some(ActionSupport::Unsupported(
        UnsupportedReason::AdapterUnsupported,
    ));

    let spots = [
        ("claude", ActionVariant::DeliverInterrupt, avail),
        ("kimi", ActionVariant::DeliverSendNow, fallback),
        ("amp", ActionVariant::CompactPlain, unsupported),
        ("codex", ActionVariant::CompactGuided, unsupported),
        ("codex", ActionVariant::AnswerPermission, unsupported),
        ("codex", ActionVariant::AnswerQuestion, avail),
        ("pi", ActionVariant::AnswerPlanApproval, unsupported),
        ("antigravity", ActionVariant::InjectMidTurnNotice, avail),
        (
            "antigravity",
            ActionVariant::InjectDeadlineStop,
            unsupported,
        ),
        ("pi", ActionVariant::LaunchTools, avail),
        ("antigravity", ActionVariant::LaunchTools, avail),
        ("omp", ActionVariant::LaunchTools, unsupported),
        ("hermes", ActionVariant::LaunchPermissionMode, avail),
        ("pi", ActionVariant::LaunchPermissionMode, unsupported),
        ("pi", ActionVariant::LaunchLongPromptCache, avail),
        ("claude", ActionVariant::LaunchLongPromptCache, unsupported),
        ("claude", ActionVariant::LaunchSystemPrompt, avail),
        ("minimax", ActionVariant::LaunchSystemPrompt, unsupported),
        ("minimax", ActionVariant::LaunchSystemText, avail),
        ("claude", ActionVariant::RedeemResetCredit, avail),
        ("codex", ActionVariant::RedeemResetCredit, avail),
        ("pi", ActionVariant::RedeemResetCredit, unsupported),
    ];
    let actual_spots: Vec<_> = spots
        .iter()
        .map(|(kind, variant, _)| (*kind, *variant, lookup(kind, *variant)))
        .collect();
    assert_eq!(actual_spots, spots);

    let hooks_per_builtin: Vec<_> = BUILTINS
        .iter()
        .map(|adapter| {
            let kind = adapter.spec().kind;
            (kind, lookup(kind, ActionVariant::SetupHooks))
        })
        .collect();
    let expected_hooks: Vec<_> = BUILTINS
        .iter()
        .map(|adapter| (adapter.spec().kind, avail))
        .collect();
    assert_eq!(hooks_per_builtin, expected_hooks);
}

/// Transitional conformance check between the typed lifecycle facts on
/// [`super::definition::Capabilities`] and the legacy display annotations on
/// [`super::AgentSpec`]. Delete this test when the legacy annotations are
/// retired.
#[test]
fn lifecycle_facts_agree_with_legacy_annotations() {
    use super::definition::TurnLifecycleReadiness;

    let (_fixture_root, mut adapters) = registry_with_fixture_plugin();
    let extra_root = tempfile::TempDir::new().expect("plugin root");
    for (dir_name, manifest) in [
        (
            "minimalbot",
            "protocol = 1\nkind = \"minimalbot\"\ndisplay-name = \"Minimal Bot\"\nprocess-names = [\"minimalbot\"]\nemits = [\"session_start\"]\nsetup-doc = \"README.md\"\n",
        ),
        (
            "fullbot",
            "protocol = 1\nkind = \"fullbot\"\ndisplay-name = \"Full Bot\"\nprocess-names = [\"fullbot\"]\nemits = [\"session_start\", \"turn_start\", \"turn_end\", \"tool_use\", \"awaiting_input\", \"subagent_start\", \"subagent_end\", \"compaction_start\", \"compaction_end\", \"session_end\", \"context\"]\nsetup-doc = \"README.md\"\n\n[capabilities]\ncontext-usage = true\nnative-ask-ui = true\n",
        ),
        (
            "partialbot",
            "protocol = 1\nkind = \"partialbot\"\ndisplay-name = \"Partial Bot\"\nprocess-names = [\"partialbot\"]\nemits = [\"session_start\", \"turn_start\", \"compaction_end\"]\nsetup-doc = \"README.md\"\n\n[capabilities]\ncontext-usage = true\n",
        ),
    ] {
        let plugin_dir = extra_root.path().join(dir_name);
        fs::create_dir(&plugin_dir).expect("plugin dir");
        fs::write(plugin_dir.join("README.md"), "hook setup").expect("setup doc");
        fs::write(plugin_dir.join("agent.toml"), manifest).expect("manifest");
    }
    let loaded = super::plugins::load_from_root(extra_root.path());
    assert!(loaded.errors.is_empty(), "{:?}", loaded.errors);
    adapters.extend(loaded.definitions.iter().copied());

    for adapter in adapters {
        let spec = adapter.spec();
        let kind = spec.kind;
        let caps = &spec.capabilities;

        match (caps.turn_lifecycle, spec.coverage.turn_lifecycle) {
            (TurnLifecycleReadiness::Ready, ConcernCoverage::Wired { .. }) => {}
            (
                TurnLifecycleReadiness::Unavailable {
                    reason: fact_reason,
                },
                ConcernCoverage::Unsupported {
                    reason: annotation_reason,
                },
            ) => assert_eq!(
                fact_reason, annotation_reason,
                "{kind}: turn_lifecycle reason"
            ),
            (fact, annotation) => panic!(
                "{kind}: turn_lifecycle fact {fact:?} disagrees with coverage {annotation:?}"
            ),
        }

        assert_eq!(
            caps.native_signals.turn_started,
            spec.lifecycle_hooks.turn_started.is_native(),
            "{kind}: turn_started"
        );
        assert_eq!(
            caps.native_signals.turn_ended,
            spec.lifecycle_hooks.turn_ended.is_native(),
            "{kind}: turn_ended"
        );
        assert_eq!(
            caps.native_signals.tool_used,
            spec.lifecycle_hooks.tool_used.is_native(),
            "{kind}: tool_used"
        );
        assert_eq!(
            caps.native_signals.awaiting_input,
            spec.lifecycle_hooks.awaiting_input.is_native(),
            "{kind}: awaiting_input"
        );
        assert_eq!(
            caps.native_signals.compaction_ended,
            spec.lifecycle_hooks.compaction_ended.is_native(),
            "{kind}: compaction_ended"
        );

        assert_eq!(
            caps.observes_compaction,
            !matches!(
                spec.coverage.compaction,
                ConcernCoverage::Unsupported { .. }
            ),
            "{kind}: observes_compaction"
        );
        assert_eq!(
            caps.reads_live_context,
            !matches!(
                spec.coverage.context_usage,
                ConcernCoverage::Unsupported { .. }
            ),
            "{kind}: reads_live_context"
        );
        assert_eq!(
            adapter.answer_actions().supports_any(),
            !matches!(spec.coverage.answer, ConcernCoverage::Unsupported { .. }),
            "{kind}: answer_actions.supports_any"
        );
    }
}

/// Transitional conformance check between the typed hook-install, account-spend,
/// realtime-cost, and account-login facts on [`super::definition::Capabilities`]
/// and the legacy display annotations on [`super::AgentSpec`]. Delete this test
/// when the legacy annotations are retired.
#[test]
fn account_facts_agree_with_legacy_annotations() {
    use super::definition::{HookInstallSupport, RealtimeCostReconciliation};

    let (_fixture_root, mut adapters) = registry_with_fixture_plugin();
    let extra_root = tempfile::TempDir::new().expect("plugin root");
    for (dir_name, manifest, files) in [
        (
            "minimalbot",
            "protocol = 1\nkind = \"minimalbot\"\ndisplay-name = \"Minimal Bot\"\nprocess-names = [\"minimalbot\"]\nemits = [\"session_start\"]\nsetup-doc = \"README.md\"\n",
            &[][..],
        ),
        (
            "fullbot",
            "protocol = 1\nkind = \"fullbot\"\ndisplay-name = \"Full Bot\"\nprocess-names = [\"fullbot\"]\nemits = [\"session_start\", \"turn_start\", \"turn_end\", \"tool_use\", \"awaiting_input\", \"subagent_start\", \"subagent_end\", \"compaction_start\", \"compaction_end\", \"session_end\", \"context\"]\nsetup-doc = \"README.md\"\n\n[capabilities]\ncontext-usage = true\nnative-ask-ui = true\n",
            &[][..],
        ),
        (
            "probebot",
            "protocol = 1\nkind = \"probebot\"\ndisplay-name = \"Probe Bot\"\nprocess-names = [\"probebot\"]\nemits = [\"session_start\", \"context\"]\nsetup-doc = \"README.md\"\n\n[probes]\nspend = [\"./spend\"]\naccount = [\"./account\"]\n",
            &["spend", "account"][..],
        ),
    ] {
        let plugin_dir = extra_root.path().join(dir_name);
        fs::create_dir(&plugin_dir).expect("plugin dir");
        fs::write(plugin_dir.join("README.md"), "hook setup").expect("setup doc");
        for file in files {
            fs::write(plugin_dir.join(file), "").expect("probe stub");
        }
        fs::write(plugin_dir.join("agent.toml"), manifest).expect("manifest");
    }
    let loaded = super::plugins::load_from_root(extra_root.path());
    assert!(loaded.errors.is_empty(), "{:?}", loaded.errors);
    adapters.extend(loaded.definitions.iter().copied());

    for adapter in adapters {
        let spec = adapter.spec();
        let kind = spec.kind;
        let caps = &spec.capabilities;

        match (caps.hook_install, spec.coverage.hook_install) {
            (HookInstallSupport::Managed, ConcernCoverage::Wired { .. }) => {}
            (
                HookInstallSupport::SelfManaged {
                    reason: fact_reason,
                },
                ConcernCoverage::Unsupported {
                    reason: annotation_reason,
                },
            ) => assert_eq!(
                fact_reason, annotation_reason,
                "{kind}: hook_install reason"
            ),
            (fact, annotation) => {
                panic!("{kind}: hook_install fact {fact:?} disagrees with coverage {annotation:?}")
            }
        }

        assert_eq!(
            caps.authoritative_account_spend,
            spec.coverage.account_spend.is_wired(),
            "{kind}: authoritative_account_spend"
        );

        match (
            caps.realtime_cost_reconciliation,
            spec.coverage.realtime_cost,
        ) {
            (RealtimeCostReconciliation::None, ConcernCoverage::Unsupported { .. })
            | (RealtimeCostReconciliation::Replace, ConcernCoverage::Partial { .. })
            | (RealtimeCostReconciliation::Supplement, ConcernCoverage::Wired { .. }) => {}
            (fact, annotation) => panic!(
                "{kind}: realtime_cost_reconciliation fact {fact:?} disagrees with coverage {annotation:?}"
            ),
        }

        assert_eq!(
            caps.account_login_surface,
            !spec.user_coverage.account.is_unsupported(),
            "{kind}: account_login_surface"
        );
    }
}

/// Every adapter declaring RimZ-managed hook installation supplies a
/// [`super::ManagedIntegration`] implementation, and every self-managed adapter
/// omits one.
#[test]
fn managed_hook_install_matches_managed_integration() {
    let (_fixture_root, adapters) = registry_with_fixture_plugin();
    for adapter in adapters {
        let spec = adapter.spec();
        assert_eq!(
            spec.has_wired_hook_install(),
            adapter.managed_integration().is_some(),
            "{}: hook_install fact disagrees with managed_integration()",
            spec.kind
        );
    }
}
