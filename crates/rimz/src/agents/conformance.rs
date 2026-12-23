use std::collections::BTreeMap;
use std::fs;
use std::path::{Path, PathBuf};

use super::capabilities::ManualSkill;
use super::definition::RealtimeCostReconciliation;
use super::lifecycle::{
    LifecycleSignal, LifecycleSignalKind, LifecycleState, PriorTurnIds, TurnPhase, step,
};
use super::registry::BUILTINS;
use super::{
    AdapterConformance, AgentDefinition, AgentHookClass, ClassificationSample, ClassifiedHook,
    ContextModelFixture, ContextModelProducer, DerivedAskFixture, LaunchPreset,
    LocalSessionDiscovery, PermissionMode, PresetArgMatcher, PresetField, PriceBook, SpendFixture,
    SpendFixtureBody,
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
fn builtins_without_spending_sources_match_named_list() {
    let home = tempfile::tempdir().expect("tempdir");
    let opencode_dir = home.path().join(".local/share/opencode");
    fs::create_dir_all(&opencode_dir).expect("opencode data dir");
    fs::write(opencode_dir.join("opencode.db"), b"").expect("opencode db fixture");
    let env = std::collections::BTreeMap::from([
        ("HOME".into(), home.path().to_string_lossy().into_owned()),
        (
            "XDG_DATA_HOME".into(),
            home.path()
                .join(".local/share")
                .to_string_lossy()
                .into_owned(),
        ),
    ]);
    let actual: Vec<&str> = BUILTINS
        .iter()
        .filter(|adapter| adapter.spending_sources(&env).is_empty())
        .map(|adapter| adapter.spec().kind)
        .collect();
    assert_eq!(
        actual,
        ["amp", "droid", "kiro", "hermes", "qoder", "muse", "minimax"]
    );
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

const LIVE_PROBED_DELIVER_KINDS: [&str; 6] =
    ["claude", "codex", "pi", "antigravity", "grok", "deepseek"];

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
        .filter(|adapter| !LIVE_PROBED_DELIVER_KINDS.contains(&adapter.spec().kind))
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
        let adapter = super::find_definition(kind).unwrap();
        let mut login_env = ambient.clone();
        login_env.insert(
            adapter.config_home_env_keys()[0].to_owned(),
            named.to_string_lossy().into_owned(),
        );
        for path in adapter.wiring_input_paths(&login_env) {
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
    fn reads_prompt_from_transcript(kind: &str) -> bool {
        kind == "antigravity"
    }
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
        if !adapter.spec().capabilities.native_signals.turn_started {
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
                if reads_prompt_from_transcript(kind) {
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
fn capabilities_match_conformance_corpus() {
    for adapter in BUILTINS {
        let conformance = adapter.conformance();
        assert_capabilities_honest(adapter, &conformance, true);
    }
}

#[test]
fn native_lifecycle_signals_match_conformance_corpus() {
    for adapter in BUILTINS {
        let conformance = adapter.conformance();
        assert_native_signals_honest(adapter, &conformance.classification);
    }
}

#[test]
fn session_end_policy_follows_native_catalog_event() {
    for adapter in BUILTINS {
        let kind = adapter.spec().kind;
        let conformance = adapter.conformance();
        let mut outcomes_by_event: BTreeMap<&'static str, Vec<bool>> = BTreeMap::new();
        for sample in &conformance.classification {
            let decoded = adapter
                .decode_hook(sample.event_name, &sample.payload, &BTreeMap::new())
                .expect("catalog payload decodes");
            let ended_signal = decoded
                .lifecycle()
                .is_some_and(|obs| matches!(obs.signal, LifecycleSignal::Ended));
            assert_eq!(
                decoded.ends_session(),
                ended_signal,
                "{kind} sample {}: ends_session policy must match LifecycleSignal::Ended",
                sample.event_name
            );
            outcomes_by_event
                .entry(sample.event_name)
                .or_default()
                .push(decoded.ends_session());
        }
        for (event, ended) in outcomes_by_event {
            if ended.contains(&true) {
                assert!(
                    !ended.contains(&false),
                    "{kind} must end on every {event} sample: {ended:?}"
                );
            }
        }
    }
}

#[test]
fn wiring_inputs_cover_every_provider_file_used_for_admission() {
    let login_env = BTreeMap::from([("HOME".to_owned(), "/home/user".to_owned())]);
    for adapter in BUILTINS {
        let kind = adapter.spec().kind;
        let paths = crate::utils::env::with_frame(login_env.clone(), PathBuf::from("/"), || {
            adapter.wiring_input_paths(&login_env)
        });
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
    assert_capabilities_honest(adapter, &conformance, false);
    assert_native_signals_honest(adapter, &conformance.classification);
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

fn assert_capabilities_honest(
    adapter: &AgentDefinition,
    conformance: &AdapterConformance,
    check_builtin_observations: bool,
) {
    let spec = adapter.spec();
    let kind = spec.kind;
    let caps = &spec.capabilities;
    let samples = &conformance.classification;

    assert_eq!(
        caps.turn_lifecycle.is_ready(),
        observes_turn_lifecycle(adapter, samples),
        "{kind} turn_lifecycle readiness must match observed lifecycle samples"
    );
    assert_eq!(
        caps.observes_compaction,
        observes_compaction(adapter, samples),
        "{kind} observes_compaction must match observed compaction lifecycle samples"
    );
    assert_eq!(
        caps.realtime_cost_reconciliation != RealtimeCostReconciliation::None,
        realtime_cost_from_fixture(adapter, conformance),
        "{kind} realtime_cost_reconciliation must match session_cost_usd fixture output"
    );
    if observes_subagent_lifecycle(adapter, samples) {
        assert!(
            caps.observations.native_child_lifecycle,
            "{kind} emits subagent lifecycle samples without observations.native_child_lifecycle"
        );
    }
    if check_builtin_observations {
        assert_eq!(
            caps.observations.plan_approval_ask,
            has_ask_kind(samples, AskKind::PlanApproval)
                || has_blocking_tool_kind(spec, AskKind::PlanApproval)
                || derived_ask_kind(adapter, conformance.derived_ask.as_ref())
                    == Some(AskKind::PlanApproval),
            "{kind} observations.plan_approval_ask must match blocking plan ask/tool classification"
        );
        assert_eq!(
            caps.observations.background_shells,
            reports_background_shells(adapter, samples),
            "{kind} observations.background_shells must match background-shell reports in its corpus"
        );
        let observes_question = has_ask_kind(samples, AskKind::Question)
            || has_blocking_tool_kind(spec, AskKind::Question);
        if observes_question {
            assert!(
                caps.observations.question_ask,
                "{kind} classifies blocking question ask/tool without observations.question_ask"
            );
        }
        if caps.native_signals.awaiting_input {
            assert_eq!(
                caps.observations.question_ask, observes_question,
                "{kind} observations.question_ask must match blocking question ask/tool classification"
            );
        }
    }
}

fn assert_native_signals_honest(adapter: &AgentDefinition, samples: &[ClassificationSample]) {
    let kind = adapter.spec().kind;
    let signals = adapter.spec().capabilities.native_signals;
    for (declared, signal_kind) in [
        (signals.turn_started, LifecycleSignalKind::TurnStarted),
        (signals.turn_ended, LifecycleSignalKind::TurnEnded),
        (signals.tool_used, LifecycleSignalKind::ToolUsed),
    ] {
        assert_eq!(
            declared,
            samples
                .iter()
                .any(|sample| sample_produces_signal(adapter, sample, signal_kind)),
            "{kind} native_signals.{signal_kind:?} must match corpus signal output"
        );
    }
    for (declared, signal_kind) in [
        (
            signals.compaction_ended,
            LifecycleSignalKind::CompactionEnded,
        ),
        (signals.awaiting_input, LifecycleSignalKind::AwaitingInput),
    ] {
        if declared {
            assert!(
                samples
                    .iter()
                    .any(|sample| sample_produces_signal(adapter, sample, signal_kind)),
                "{kind} native_signals.{signal_kind:?} must produce a matching corpus sample"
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

const HOOK_PAYLOAD_EFFORT_KINDS: &[&str] = &[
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
        if HOOK_PAYLOAD_EFFORT_KINDS.contains(&kind) && !declares_hook {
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
    use super::action_report::{ActionSupport, ActionVariant, UnsupportedReason, action_report};
    use super::capabilities::AddedDirs;
    use super::definition::{CodeModeSwitch, DefinitionTools, HookContextReply};
    use super::skills::{HostSkills, ToolRules};
    use super::{
        ActionPlan, AnswerErr, AnswerRequest, CompactRequest, DeliverRequest, OptionRef,
        PermissionDecision, PlanDecision, QuestionAnswer, QuestionAnswers,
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
                matches!(planned, ActionSupport::Available),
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

    use super::action_report::{
        ActionFamily, ActionSupport, ActionVariant, UnsupportedReason, action_report,
    };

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

#[test]
fn native_hook_signals_characterization() {
    let mut lines = Vec::new();
    for adapter in BUILTINS {
        let kind = adapter.spec().kind;
        let mut by_event: Vec<(&str, Vec<String>)> = Vec::new();
        for sample in adapter.conformance().classification {
            let decoded = adapter
                .decode_hook(sample.event_name, &sample.payload, &BTreeMap::new())
                .unwrap_or_else(|err| panic!("{kind}.{} decode: {err}", sample.event_name));
            let label = match decoded.lifecycle().map(|obs| &obs.signal) {
                Some(LifecycleSignal::AwaitingInput { kind, .. }) => {
                    format!("awaiting_input({})", kind.short_label())
                }
                Some(signal) => signal.tag().to_owned(),
                None => match decoded.ask_kind() {
                    Some(ask) => format!("awaiting_user({})", ask.short_label()),
                    None => continue,
                },
            };
            let labels = match by_event
                .iter_mut()
                .find(|(event, _)| *event == sample.event_name)
            {
                Some((_, labels)) => labels,
                None => {
                    by_event.push((sample.event_name, Vec::new()));
                    &mut by_event.last_mut().expect("just pushed").1
                }
            };
            if !labels.contains(&label) {
                labels.push(label);
            }
        }
        for (event, labels) in by_event {
            lines.push(format!("{kind}.{event}: {}", labels.join(", ")));
        }
    }
    insta::assert_snapshot!(lines.join("\n"), @"
    claude.SessionStart: registered
    claude.SessionEnd: ended
    claude.UserPromptSubmit: turn_started
    claude.Stop: turn_ended
    claude.StopFailure: turn_ended
    claude.PermissionRequest: awaiting_input(permission)
    claude.PreToolUse: tool_used, awaiting_input(plan approval), awaiting_input(question)
    claude.PostToolUse: tool_used
    claude.SubagentStart: subagent_started
    claude.SubagentStop: subagent_stopped
    claude.PreCompact: compacting
    claude.PostCompact: compaction_ended
    codex.SessionStart: registered
    codex.UserPromptSubmit: turn_started
    codex.SubagentStart: subagent_started
    codex.SubagentStop: subagent_stopped
    codex.Stop: turn_ended
    codex.Interrupt: turn_interrupted
    codex.PermissionRequest: awaiting_input(permission)
    codex.PreToolUse: tool_used, awaiting_input(question)
    codex.PostToolUse: tool_used
    codex.PreCompact: compacting
    codex.PostCompact: compaction_ended
    amp.session_start: registered
    amp.agent_start: turn_started
    amp.tool_result: tool_used
    amp.agent_end: turn_ended
    amp.permission_ask: awaiting_input(permission)
    copilot.sessionStart: registered
    copilot.userPromptSubmitted: turn_started
    copilot.preToolUse: awaiting_input(question), tool_used
    copilot.notification: awaiting_input(question)
    copilot.postToolUse: tool_used
    copilot.postToolUseFailure: tool_used
    copilot.permissionRequest: awaiting_input(permission)
    copilot.agentStop: turn_ended
    copilot.preCompact: compacting
    copilot.sessionEnd: ended
    kimi.SessionStart: registered
    kimi.UserPromptSubmit: turn_started
    kimi.TurnStarted: turn_started
    kimi.PreToolUse: awaiting_input(question)
    kimi.PostToolUse: tool_used
    kimi.PostToolUseFailure: tool_used
    kimi.PermissionRequest: awaiting_input(permission), awaiting_input(plan approval)
    kimi.PermissionResult: ask_resolved
    kimi.Stop: turn_ended
    kimi.StopFailure: turn_ended
    kimi.Interrupt: turn_ended
    kimi.SessionEnd: ended
    kimi.PreCompact: compacting
    kimi.PostCompact: compaction_ended
    pi.session_start: registered
    pi.before_agent_start: turn_started
    pi.agent_settled: turn_ended
    pi.tool_execution_end: tool_used
    pi.ui_prompt_start: awaiting_input(question)
    pi.ui_prompt_end: tool_used
    pi.session_before_compact: compacting
    pi.session_compact: compaction_ended
    pi.session_compact_failed: compaction_ended
    pi.session_shutdown: ended
    pi.subagent_started: subagent_started
    pi.subagent_stopped: subagent_stopped
    pi.tool_call: awaiting_input(question)
    opencode.session_created: registered
    opencode.chat_message: turn_started
    opencode.session_idle: turn_ended, awaiting_input(plan approval)
    opencode.session_error: turn_ended
    opencode.tool_after: tool_used
    opencode.session_compacting: compacting
    opencode.session_compacted: compaction_ended
    opencode.SubagentStart: subagent_started
    opencode.SubagentStop: subagent_stopped
    opencode.permission_ask: awaiting_input(permission)
    opencode.question_ask: awaiting_input(question)
    opencode.permission_replied: ask_resolved
    opencode.question_replied: ask_resolved
    opencode.question_rejected: ask_resolved
    opencode.session_ended: ended
    antigravity.PreInvocation: turn_started, compacting
    antigravity.PostToolUse:edit: tool_used
    antigravity.PostToolUse:mutating: tool_used
    antigravity.PostToolUse:observed: tool_used
    antigravity.Stop: turn_ended, compaction_ended
    antigravity.RimzProviderPermissionAsk: awaiting_input(permission), ask_resolved
    droid.SessionStart: registered, compaction_ended
    droid.UserPromptSubmit: turn_started
    droid.PostToolUse: tool_used
    droid.Notification: awaiting_input(permission), awaiting_input(question), turn_interrupted
    droid.Stop: turn_ended
    droid.PreCompact: compacting
    droid.SessionEnd: ended
    kiro.SessionStart: registered
    kiro.UserPromptSubmit: turn_started
    kiro.PostToolUse: tool_used
    kiro.Stop: turn_ended
    kiro.SessionEnd: ended
    qwen.SessionStart: registered
    qwen.SessionEnd: ended
    qwen.UserPromptSubmit: turn_started
    qwen.Stop: turn_ended
    qwen.StopFailure: turn_ended
    qwen.PreToolUse: awaiting_input(question), awaiting_input(plan approval)
    qwen.PermissionRequest: awaiting_input(permission), awaiting_input(question), awaiting_input(plan approval)
    qwen.PostToolUse: tool_used
    qwen.PostToolUseFailure: tool_used
    qwen.SubagentStart: subagent_started
    qwen.SubagentStop: subagent_stopped
    qwen.PreCompact: compacting
    qwen.PostCompact: compaction_ended
    grok.SessionStart: registered
    grok.UserPromptSubmit: turn_started
    grok.PostToolUse: tool_used
    grok.PostToolUseFailure: tool_used
    grok.Notification: awaiting_input(permission)
    grok.StopFailure: turn_ended
    grok.StopCancelled: turn_interrupted
    grok.Stop: turn_ended
    grok.SubagentStart: subagent_started
    grok.SubagentStop: turn_ended
    grok.PreCompact: compacting
    grok.PostCompact: compaction_ended
    grok.SessionEnd: ended
    grok.notification: awaiting_input(plan approval), awaiting_input(diff review), awaiting_input(question)
    grok.postToolUse: tool_used
    grok.session_start: registered
    hermes.on_session_start: registered
    hermes.on_session_reset: registered
    hermes.pre_llm_call: turn_started
    hermes.post_tool_call: tool_used
    hermes.on_session_end: turn_ended
    hermes.on_human_input_request: awaiting_input(permission)
    hermes.on_human_input_resolved: ask_resolved
    hermes.subagent_start: subagent_started
    hermes.subagent_stop: subagent_stopped
    qoder.SessionStart: registered
    qoder.SessionEnd: ended
    qoder.UserPromptSubmit: turn_started
    qoder.Stop: turn_ended
    qoder.StopFailure: turn_ended
    qoder.QueryEnd: turn_interrupted
    qoder.PostToolUse: tool_used
    qoder.PostToolUseFailure: tool_used
    qoder.SubagentStart: subagent_started
    qoder.SubagentStop: subagent_stopped
    qoder.PreCompact: compacting
    qoder.PostCompact: compaction_ended
    qoder.PermissionRequest: awaiting_input(permission), awaiting_input(question), awaiting_input(plan approval)
    omp.session_start: registered
    omp.before_agent_start: turn_started
    omp.agent_end: turn_ended
    omp.tool_call: awaiting_input(question)
    omp.tool_execution_end: tool_used
    omp.tool_approval_requested: awaiting_input(permission)
    omp.tool_approval_resolved: tool_used
    omp.session_before_compact: compacting
    omp.session_compact: compaction_ended
    omp.auto_compaction_end: compaction_ended
    omp.session_shutdown: ended
    muse.SessionStart: registered
    muse.UserPromptSubmit: turn_started
    muse.PreToolUse: tool_used
    muse.PermissionRequest: awaiting_input(permission)
    muse.PostToolUse: tool_used
    muse.PostToolUseFailure: tool_used
    muse.Stop: turn_ended
    muse.StopFailure: turn_ended
    muse.Interrupt: turn_interrupted
    muse.SessionEnd: ended
    minimax.SessionStart: registered
    minimax.SessionEnd: ended
    minimax.UserPromptSubmit: turn_started
    minimax.PreToolUse: tool_used
    minimax.PermissionRequest: awaiting_input(permission)
    minimax.PostToolUse: tool_used
    minimax.Stop: turn_ended
    minimax.PreCompact: compacting
    minimax.PostCompact: compaction_ended
    deepseek.session_start: registered
    deepseek.turn_start: turn_started
    deepseek.tool_start: tool_used
    deepseek.tool_end: tool_used
    deepseek.approval_request: awaiting_input(permission)
    deepseek.approval_resolved: ask_resolved
    deepseek.user_questions_request: awaiting_input(question), awaiting_input(plan approval), awaiting_input(permission)
    deepseek.user_questions_resolved: ask_resolved
    deepseek.compaction_start: compacting
    deepseek.compaction_end: compaction_ended
    deepseek.subagent_start: subagent_started
    deepseek.subagent_end: subagent_stopped
    deepseek.turn_end: turn_ended
    deepseek.session_end: ended
    ");
}
