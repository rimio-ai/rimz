mod account;
mod ask;
mod payloads;
mod spend;
mod transcript;

use crate::agents::capabilities::*;
use crate::agents::context::reading::{
    CallSplit, ChannelReadingShape, ContextReading, ContextReadingShape,
};

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

use jiff::Timestamp;
use serde_json::Value;

use super::AskKind;
use super::context::{
    AgentContext, AgentCost, AgentRateLimits, AgentTokenUsage, AgentTurnError, cap_turn_error_label,
};
use super::definition::{
    AgentSpec, Brand, Capabilities, DecoderObservations, HookContextReply, HookInstallSupport,
    LocalSessionDiscovery, NativeLifecycleSignals, PlanLabel, RealtimeCostReconciliation,
    RemoteControlCapability, RequestStartRecord, ThreadKey, ToolClassification,
    TurnLifecycleReadiness,
};
use super::hook_types::{HookEventSpec, decode_catalog_hook};
use super::lifecycle::{LifecycleSignal, ToolEffect};
use super::managed_source::ManagedSource;
use super::observation::AgentUsageSummary;
use super::pricing::PriceBook;
use super::{
    AgentLifecycleObservation, AnswerActions, HookOutput, HookRouting, Result, SanitizedPrompt,
    SubagentIdentity, TranscriptMessage, non_empty_trimmed, optional_payload_string,
    resolve_subagent_identity, sanitize_user_prompt,
};

static PI_DESCRIPTOR: AgentSpec = AgentSpec {
    tool_rules: crate::agents::skills::ToolRules::Unsupported,
    host_skills: crate::agents::skills::HostSkills::Unsupported,
    kind: "pi",
    aliases: &[],
    display_name: "Pi",
    brand: Brand {
        emblem: None,
        color: 29,
        color_rgb: (0x27, 0xa0, 0x77),
    },
    plan_label: PlanLabel::TitleCaseOnly,
    plan_capacities: None,
    expected_windows: &[],
    tools: ToolClassification {
        input_key: None,
        mutating: &["bash", "edit", "write", "powershell"],
        editing: &["edit", "write"],
        blocking: &[("ask_user_question", AskKind::Question)],
    },
    capabilities: Capabilities {
        turn_lifecycle: TurnLifecycleReadiness::Ready,
        native_signals: NativeLifecycleSignals {
            turn_started: true,
            turn_ended: true,
            tool_used: true,
            awaiting_input: true,
            compaction_ended: true,
        },
        observes_compaction: true,
        reads_live_context: true,
        context_reading: ContextReadingShape::Uniform(ChannelReadingShape::Call),
        hook_install: HookInstallSupport::Managed,
        authoritative_account_spend: true,
        realtime_cost_reconciliation: RealtimeCostReconciliation::Supplement,
        account_login_surface: true,
        hook_context: Some(HookContextReply::TopLevel {
            event: "tool_result",
            key: "context",
        }),
        prompt_context: false,
        native_ask_ui: true,
        permission_before_auto_review: false,
        transcript_tail_context: false,
        context_lags_compaction: false,
        lifecycle_reports_fill: true,
        registers_lazily: false,
        reports_start_on_resume: true,
        local_session_discovery: LocalSessionDiscovery::Unsupported,
        daemon_hooked_sessions: false,
        transcript_origin_override: false,
        direct_account_usage: true,
        same_pane_session: super::SamePaneSessionPolicy::KeepPrimary,
        remote_control: RemoteControlCapability {
            pane_sessions: false,
            background_sessions: false,
        },
        request_start_record: RequestStartRecord::Unrecorded,
        allows_scenario_set_model: true,
        observations: DecoderObservations {
            pre_tool_activity: true,
            current_tool: true,
            permission_tool: false,
            plan_body: false,
            plan_approval_ask: false,
            question_ask: true,
            queued_questions: false,
            live_permission_mode: false,
            session_end_reason: true,
            request_retry: false,
            native_child_lifecycle: true,
            native_child_outcome: true,
            native_child_cost: false,
            background_shells: false,
            background_scripts: false,
        },
    },
    default_context_window: None,
    default_model: None,
    process_names: &["pi"],
    bin_names: &["pi"],
    bin_identity: None,
    extra_bin_dirs: &[],
    thread_key: ThreadKey::PerFile,
    launch: super::LaunchSpec {
        long_cache_env: Some(("PI_CACHE_RETENTION", "long")),
        picker: Some(&["pi", "--resume"]),
        definitions: DEFINITIONS,
        program: Some("pi"),
        fixed_args: &[],
        no_session_flags: &["--no-session"],
        prompt: super::PromptStyle::PositionalAfterDoubleDash,
        resume: Some(super::SessionCommand {
            before_id: &["pi", "--session"],
            after_id: &[],
        }),
        fork: Some(super::SessionCommand {
            before_id: &["pi", "--fork"],
            after_id: &[],
        }),
        restores_session_model: true,
        model_dependent_flags: &["--provider"],
        permission: super::LaunchPermissionArgs {
            default: Some(crate::agents::PermissionMode::Auto),
            mapped_modes: [crate::agents::PermissionMode::Yolo; 4],
            auto_approve: super::AutoApproveSupport::RunsAsYolo,
            ..super::LaunchPermissionArgs::EMPTY
        },
        max_turn_flag: None,
        presets: super::PresetMatchers {
            code_mode: super::CodeModeSwitch::Supported {
                tools: &["codemode"],
                without_tools: &["--tools", "+codemode"],
                env: Some(("RIMZ_PI_CODEMODE_ONLY", "1")),
                off_env: None,
                off_exclude: Some((&["--exclude-tools", "-xt"], "codemode")),
            },
            auto_compact: None,
            model: Some(super::StaticPresetMatcher::Flag(&["--model"])),
            effort: Some(super::StaticPresetMatcher::Flag(&["--thinking"])),
            system_prompt_file: Some(super::StaticPresetMatcher::TextFlag(&["--system-prompt"])),
            fast: super::FastSwitch::ExtensionEnv,
            ..super::PresetMatchers::EMPTY
        },
        ..super::LaunchSpec::EMPTY
    },
    actions: super::ActionRecipes {
        deliver: Some(super::DeliverRecipes {
            send_now: Some(&[crate::pane::keys::KeyStep::now(
                crate::pane::keys::NamedKey::Enter,
            )]),
            queue: Some(&[crate::pane::keys::KeyStep::now(
                crate::pane::keys::NamedKey::AltEnter,
            )]),
            slash_command: Some(&[crate::pane::keys::KeyStep::now(
                crate::pane::keys::NamedKey::Enter,
            )]),
            interrupt: Some(&[crate::pane::keys::KeyStep::now(
                crate::pane::keys::NamedKey::Escape,
            )]),
        }),
        compact: Some(super::CompactRecipe {
            token: "/compact",
            guidance: super::CompactGuidance::Bare,
            continuation: super::CompactContinuation::SeparatePrompt,
            mid_turn: super::CompactMidTurn::InterruptThenCommand,
        }),
    },
};

const PI_HOOKS: &[HookEventSpec] = &[
    HookEventSpec::lifecycle( "session_start", r#"{"session_id":"sess-1"}"#).progress(),
    HookEventSpec::lifecycle( "before_agent_start", r#"{"session_id":"sess-1","prompt":"fix auth"}"#).progress(),
    HookEventSpec::lifecycle( "agent_end", r#"{"session_id":"sess-1","stop_reason":"stop"}"#).progress(),
    HookEventSpec::lifecycle( "agent_settled", r#"{"session_id":"sess-1","stop_reason":"stop"}"#),
    HookEventSpec::lifecycle( "turn_end", r#"{"session_id":"sess-1"}"#).progress(),
    HookEventSpec::lifecycle( "after_provider_response", r#"{"session_id":"sess-1"}"#),
    HookEventSpec::lifecycle( "message_update", r#"{"session_id":"sess-1"}"#).progress(),
    HookEventSpec::lifecycle( "session_info_changed", r#"{"session_id":"sess-1","session_name":"Parser cleanup"}"#),
    HookEventSpec::lifecycle( "tool_execution_end", r#"{"session_id":"sess-1","tool_call_id":"sibling-call","tool_name":"bash"}"#).progress(),
    HookEventSpec::lifecycle( "tool_result", r#"{"session_id":"sess-1","tool_call_id":"sibling-call","tool_name":"bash"}"#),
    HookEventSpec::blocking( "ui_prompt_start", r#"{"session_id":"sess-1","ui_prompt_id":"ui_prompt:1","ui_prompt_kind":"confirm","ui_prompt_title":"Allow rm -rf build?","has_ui":true}"#, AskKind::Question),
    HookEventSpec::lifecycle( "ui_prompt_end", r#"{"session_id":"sess-1","ui_prompt_id":"ui_prompt:1"}"#).progress(),
    HookEventSpec::lifecycle( "model_select", r#"{"session_id":"sess-1","model":"gpt-5.5"}"#),
    HookEventSpec::lifecycle( "thinking_level_select", r#"{"session_id":"sess-1","effort":"high"}"#),
    HookEventSpec::lifecycle( "session_before_compact", r#"{"session_id":"sess-1"}"#),
    HookEventSpec::lifecycle( "session_compact", r#"{"session_id":"sess-1"}"#),
    HookEventSpec::lifecycle( "session_compact_failed", r#"{"session_id":"sess-1","compaction_reason":"manual"}"#),
    HookEventSpec::lifecycle( "session_shutdown", r#"{"session_id":"sess-1"}"#).session_ended(),
    HookEventSpec::lifecycle( "subagent_started", r#"{"session_id":"sess-1","cwd":"/work/project","subagent_id":"run-1#0","subagent_label":"scout","subagent_source":"pi-session"}"#),
    HookEventSpec::lifecycle( "subagent_stopped", r#"{"session_id":"sess-1","cwd":"/work/project","subagent_id":"run-1#0","subagent_label":"scout","subagent_source":"pi-session","errored":true,"total_tokens":1200}"#),
    HookEventSpec::blocking( "tool_call", r#"{"session_id":"sess-1","tool_call_id":"ask-call","tool_name":"ask_user_question","tool_input":{"questions":[{"question":"Which route?","header":"Route","options":[{"label":"Safe","description":"Stage it"},{"label":"Fast","description":"Ship it"}]}]}}"#, AskKind::Question)
        .synchronous(),
];

const EXTENSION_SOURCE: &str = include_str!("extension.ts");

const PI_MANAGED_SOURCE: ManagedSource = ManagedSource::new(
    "pi",
    EXTENSION_SOURCE,
    PI_HOOKS,
    "extension",
    pi_extension_path,
);

pub(in crate::agents) struct PiAdapter;

const DEFINITIONS: crate::agents::definition::DefinitionSpec =
    crate::agents::definition::DefinitionSpec {
        variants: &[],
        runs_other_providers_models: true,
        home_series: None,
        line_names: &[],
        effort: Some("xhigh"),
        models: &[],
        prefixes: &[],
        foreign_prefixes: &[],
        tools: crate::agents::definition::DefinitionTools::Optional(render_definition_tools),
        prompt_appends: false,
        dynamic_aliases: false,
    };

fn render_definition_tools(
    tools: &crate::agents::ToolSet,
    extra: &[&str],
) -> (Vec<String>, Vec<crate::agents::ToolNotice>) {
    use crate::agents::ToolNotice;

    let mut mapped = Vec::new();
    let mut dropped = Vec::new();
    let mut restrictions = tools.restrictions().to_vec();
    let skills_load = tools.has("Skill") && (tools.has("Read") || tools.has("Bash"));
    for name in tools.bases() {
        if (skills_load && name == "Skill") || extra.contains(&name.as_str()) {
            continue;
        }
        let Some(tool) = crate::agents::tools::PI_TOOL_NAMES
            .iter()
            .find_map(|&(canonical, native)| (name == canonical).then_some(native))
        else {
            dropped.push(name.clone());
            restrictions.retain(|base| base != name);
            continue;
        };
        if !mapped.contains(&tool) {
            mapped.push(tool);
        }
    }
    for &tool in extra {
        if !mapped.contains(&tool) {
            mapped.push(tool);
        }
    }
    let mut notices = Vec::new();
    if !dropped.is_empty() {
        notices.push(ToolNotice::Dropped(dropped));
    }
    if !restrictions.is_empty() {
        notices.push(ToolNotice::Restrictions(restrictions));
    }
    let mut argv = if mapped.is_empty() {
        vec!["--no-tools".to_owned()]
    } else {
        vec!["--tools".to_owned(), mapped.join(",")]
    };
    if !tools.has("Skill") {
        argv.push("--no-skills".to_owned());
    }
    (argv, notices)
}

impl crate::agents::capabilities::CoreCapability for PiAdapter {
    fn spec(&self) -> &'static AgentSpec {
        &PI_DESCRIPTOR
    }

    #[cfg(test)]
    fn conformance(&self) -> super::AdapterConformance {
        let mut samples = super::hook_types::catalog_classification_corpus(PI_HOOKS);
        samples.push(super::ClassificationSample::new(
            "tool_execution_end",
            serde_json::json!({
                "session_id": "sess-1",
                "tool_call_id": "ask-call",
                "tool_name": "ask_user_question"
            }),
            super::AgentHookClass::Lifecycle,
            None,
        ));
        super::AdapterConformance {
            classification: samples,
            spend: Some(super::SpendFixture {
                session_id: "sess-1",
                file_name: "2026-06-02T10-00-00-000Z_sess-1.jsonl",
                body: super::SpendFixtureBody::Jsonl(concat!(
                    r#"{"type":"message","timestamp":"2026-06-02T10:00:00.000Z","message":{"role":"assistant","model":"gpt-5","usage":{"input":100,"output":50,"cost":{"total":0.42}}}}"#,
                    "\n",
                    r#"{"type":"message","timestamp":"2026-06-02T10:01:00.000Z","message":{"role":"toolResult","usage":{"output":10,"cost":{"total":0.08}}}}"#,
                    "\n",
                    r#"{"type":"compaction","timestamp":"2026-06-02T10:02:00.000Z","usage":{"output":20,"cost":{"total":0.12}}}"#,
                )),
            }),
            context_model: vec![
                super::ContextModelFixture {
                    effort: "high",
                    producer: super::ContextModelProducer::Push {
                        source: "pi",
                        payload: serde_json::json!({
                            "session_id": "sess-1",
                            "model": "gpt-5.5",
                            "provider": "openai-codex",
                            "effort": "high"
                        }),
                    },
                },
                super::ContextModelFixture {
                    effort: "high",
                    producer: super::ContextModelProducer::Hook {
                        event_name: "session_start",
                        payload: serde_json::json!({
                            "session_id": "sess-1",
                            "model": "gpt-5.5",
                            "effort": "high"
                        }),
                    },
                },
            ],
            ..super::AdapterConformance::default()
        }
    }
}

impl crate::agents::capabilities::LaunchCapability for PiAdapter {
    fn inherit_model(
        &self,
        parent: &crate::agents::AgentState,
    ) -> std::result::Result<Option<String>, String> {
        let Some(model) = parent.current_model() else {
            return Ok(None);
        };
        let Some(provider) = parent
            .context
            .as_ref()
            .and_then(|ctx| ctx.model_provider.as_deref())
            .map(str::trim)
            .filter(|provider| !provider.is_empty())
        else {
            return Err(
                "`model: inherit` cannot map the pi parent's model without its selected provider; \
                 pass `model` at launch"
                    .to_owned(),
            );
        };
        Ok(Some(format!("{provider}/{model}")))
    }

    fn project_skills(&self) -> crate::agents::ProjectSkills {
        crate::agents::ProjectSkills::Native
    }

    fn shared_home_entries(&self) -> &'static [SharedHomeEntry] {
        use crate::agents::capabilities::SharedHomeKind::{Dir, File};
        &[
            SharedHomeEntry {
                name: "settings.json",
                kind: File,
            },
            SharedHomeEntry {
                name: "models.json",
                kind: File,
            },
            SharedHomeEntry {
                name: "mcp.json",
                kind: File,
            },
            SharedHomeEntry {
                name: "keybindings.json",
                kind: File,
            },
            SharedHomeEntry {
                name: "trust.json",
                kind: File,
            },
            SharedHomeEntry {
                name: "AGENTS.md",
                kind: File,
            },
            SharedHomeEntry {
                name: "CLAUDE.md",
                kind: File,
            },
            SharedHomeEntry {
                name: "SYSTEM.md",
                kind: File,
            },
            SharedHomeEntry {
                name: "APPEND_SYSTEM.md",
                kind: File,
            },
            SharedHomeEntry {
                name: "extensions",
                kind: Dir,
            },
            SharedHomeEntry {
                name: "skills",
                kind: Dir,
            },
            SharedHomeEntry {
                name: "prompts",
                kind: Dir,
            },
            SharedHomeEntry {
                name: "themes",
                kind: Dir,
            },
            SharedHomeEntry {
                name: "npm",
                kind: Dir,
            },
            SharedHomeEntry {
                name: "git",
                kind: Dir,
            },
        ]
    }

    fn private_home_entries(&self) -> &'static [&'static str] {
        &[
            "auth.json",
            "models-store.json",
            "mcp-auth.json",
            "oauth.json",
            "mcp.log",
            "crashes.json",
            "pi-debug.log",
            "pi-tui-debug.log",
            "pi-tui-crash.log",
        ]
    }

    fn history_home_entries(&self) -> &'static [&'static str] {
        &["sessions"]
    }

    fn append_system_text_channel(&self) -> Option<crate::agents::capabilities::SystemTextChannel> {
        Some(crate::agents::capabilities::SystemTextChannel::ExtensionEnv)
    }

    fn config_home_env_keys(&self) -> &'static [&'static str] {
        &["PI_CODING_AGENT_DIR"]
    }

    fn config_home(&self, env: &BTreeMap<String, String>) -> Option<PathBuf> {
        env.get("PI_CODING_AGENT_DIR")
            .filter(|configured| !configured.is_empty())
            .map(PathBuf::from)
            .or_else(|| {
                env.get("HOME")
                    .filter(|home| !home.is_empty())
                    .map(|home| Path::new(home).join(".pi/agent"))
            })
    }

    fn manual_skill(&self) -> ManualSkill {
        ManualSkill::Frontmatter
    }

    fn takes_mcp_servers(&self) -> bool {
        true
    }

    fn serves_mcp_from_launch_env(&self) -> bool {
        true
    }

    fn rimz_server_switched_off<'a>(&self, extra_args: &'a [String]) -> Option<(&'a str, &'a str)> {
        extra_args
            .iter()
            .find(|arg| matches!(arg.as_str(), "--no-mcp" | "--no-extensions" | "-ne"))
            .map(|flag| (flag.as_str(), ""))
    }

    fn launch_env_server_stale(&self, login_env: &BTreeMap<String, String>) -> Option<String> {
        let path = PI_MANAGED_SOURCE
            .outdated_files(login_env)
            .into_iter()
            .next()?;
        Some(format!(
            "the installed Pi extension {} differs from the one this rimz ships, so this launch \
             reaches RimZ through its skills: run `rimz hooks install pi`",
            path.display()
        ))
    }

    fn mcp_launch_env(
        &self,
        served: Option<&[crate::mcp::launch_env::Served]>,
        server_mark: Option<crate::mcp::catalog::LoadMode>,
        code_mode: Option<bool>,
    ) -> Vec<(&'static str, Option<String>)> {
        vec![(
            ENV_MCP_EXPOSURE,
            served.map(|served| mcp_registration(served, server_mark, code_mode).to_string()),
        )]
    }

    fn mcp_tool_load(&self, env: &BTreeMap<String, String>, tool: &str) -> Option<&'static str> {
        let fields: Value = serde_json::from_str(env.get(ENV_MCP_EXPOSURE)?).ok()?;
        let exposure = fields["toolExposure"]
            .get(tool)
            .or_else(|| fields.get("exposure"))
            .and_then(Value::as_str)
            .unwrap_or(DEFAULT_EXPOSURE);
        ["direct", "codemode", "deferred", "hidden"]
            .into_iter()
            .find(|name| *name == exposure)
    }

    fn mcp_server_args(
        &self,
        launch: &crate::agents::capabilities::McpLaunch<'_>,
        _paths: (&Path, &Path),
        extra_args: &mut Vec<String>,
        _artifact: &mut Option<crate::agents::skills::LaunchSettingsArtifact>,
    ) -> std::result::Result<
        (Vec<String>, Vec<crate::agents::capabilities::UnappliedMark>),
        crate::agents::skills::LaunchSettingsErr,
    > {
        let warnings = crate::config::mcps_limit(launch.mcps)
            .then(|| {
                "Pi cannot limit its own MCP servers per launch: the profile's mcps list applies \
                 to RimZ's capabilities only, and Pi loads every server it configures"
                    .to_owned()
            })
            .into_iter()
            .collect();
        let unapplied = launch.unapplied_marks(
            "Pi takes a load mode only for RimZ's server and its capabilities",
            None,
        );
        if launch.rendered_tools.is_some() && self.rimz_server_switched_off(extra_args).is_none() {
            let server_mark = crate::config::server_mark(launch.mcps);
            keep_mcp_tools(extra_args, launch.served, server_mark, launch.code_mode);
        }
        Ok((warnings, unapplied))
    }
}

const ENV_MCP_EXPOSURE: &str = "RIMZ_PI_MCP_EXPOSURE";

const DEFAULT_EXPOSURE: &str = "codemode";

fn tool_exposures(
    served: &[crate::mcp::launch_env::Served],
    server_mark: Option<crate::mcp::catalog::LoadMode>,
    code_mode: Option<bool>,
) -> Vec<(&'static str, &'static str)> {
    use crate::mcp::catalog::LoadMode;
    let exposure = |mark| match mark {
        LoadMode::Always => "direct",
        LoadMode::Deferred => "deferred",
    };
    let unmarked = server_mark
        .map(exposure)
        .unwrap_or(if code_mode == Some(false) {
            "deferred"
        } else {
            DEFAULT_EXPOSURE
        });
    if served.is_empty() {
        return Vec::new();
    }
    let capabilities: Vec<_> = served.iter().map(|(capability, _)| *capability).collect();
    crate::mcp::catalog::tools_for(&capabilities)
        .map(|tool| {
            let mark = served
                .iter()
                .find(|(capability, _)| Some(*capability) == tool.capability)
                .and_then(|(_, mark)| *mark);
            (tool.name, mark.map_or(unmarked, exposure))
        })
        .collect()
}

fn mcp_registration(
    served: &[crate::mcp::launch_env::Served],
    server_mark: Option<crate::mcp::catalog::LoadMode>,
    code_mode: Option<bool>,
) -> Value {
    let tools = tool_exposures(served, server_mark, code_mode);
    let takers = |exposure: &&str| tools.iter().filter(|(_, taken)| taken == exposure).count();
    let server = ["deferred", "direct", DEFAULT_EXPOSURE]
        .into_iter()
        .max_by_key(takers)
        .unwrap_or(DEFAULT_EXPOSURE);
    let mut fields = serde_json::Map::new();
    if server != DEFAULT_EXPOSURE {
        fields.insert("exposure".to_owned(), server.into());
    }
    let tools: serde_json::Map<String, Value> = tools
        .into_iter()
        .filter(|(_, exposure)| *exposure != server)
        .map(|(tool, exposure)| (tool.to_owned(), exposure.into()))
        .collect();
    if !tools.is_empty() {
        fields.insert("toolExposure".to_owned(), Value::Object(tools));
    }
    Value::Object(fields)
}

fn keep_mcp_tools(
    args: &mut Vec<String>,
    served: &[crate::mcp::launch_env::Served],
    server_mark: Option<crate::mcp::catalog::LoadMode>,
    code_mode: Option<bool>,
) {
    let Some(at) = args
        .iter()
        .position(|arg| arg == "--tools" || arg == "--no-tools")
    else {
        return;
    };
    if args[at] == "--no-tools" {
        args.splice(at..=at, ["--tools".to_owned(), String::new()]);
    }
    let Some(list) = args.get_mut(at + 1) else {
        return;
    };
    let tools = tool_exposures(served, server_mark, code_mode);
    let exposed = |wanted: &str| tools.iter().any(|(_, exposure)| *exposure == wanted);
    let discovery = [
        ("codemode", exposed("codemode")),
        ("tool_search", exposed("deferred")),
    ];
    let names = [
        "mcp__*",
        "list_mcp_resources",
        "list_mcp_resource_templates",
        "read_mcp_resource",
    ]
    .into_iter()
    .chain(
        discovery
            .into_iter()
            .filter(|(_, on)| *on)
            .map(|(name, _)| name),
    );
    for name in names {
        if list.split(',').any(|listed| listed == name) {
            continue;
        }
        if !list.is_empty() {
            list.push(',');
        }
        list.push_str(name);
    }
}

impl crate::agents::capabilities::HookCapability for PiAdapter {
    fn hook_env_keys(&self) -> &'static [&'static str] {
        &["PI_AGENT_DIR", "PI_CODING_AGENT_SESSION_DIR"]
    }

    fn decode_hook(
        &self,
        event_name: &str,
        payload: &Value,
        _login_env: &BTreeMap<String, String>,
    ) -> Result<HookOutput> {
        let has_ui = payload.get("has_ui").and_then(Value::as_bool) != Some(false);
        let tool_name = payload.get("tool_name").and_then(Value::as_str);
        let ask_kind = match event_name {
            "tool_call" if has_ui => self.spec().blocking_tool_kind(tool_name),
            "ui_prompt_start" if has_ui => Some(AskKind::Question),
            _ => None,
        };
        let mut decoded = decode_catalog_hook(PI_HOOKS, event_name, ask_kind);
        let agent_id = optional_payload_string(payload, &["session_id"]);
        decoded.set_routing(
            HookRouting::session(agent_id.map(Into::into))
                .with_worktree(optional_payload_string(payload, &["worktree_path", "cwd"])),
        );
        let questions =
            if event_name == "tool_call" && has_ui && tool_name == Some("ask_user_question") {
                payload
                    .get("tool_input")
                    .and_then(|input| {
                        super::question::questions(
                            input,
                            super::question::PreviewPolicy::NonEmptyString,
                        )
                    })
                    .unwrap_or_default()
            } else {
                Vec::new()
            };
        let ui_prompt_title = (event_name == "ui_prompt_start" && has_ui)
            .then(|| payload.get("ui_prompt_title").and_then(Value::as_str))
            .flatten()
            .and_then(non_empty_trimmed);
        decoded.set_ask(questions, ui_prompt_title.clone());
        decoded.set_native_answers(
            (event_name == "tool_execution_end" && tool_name == Some("ask_user_question"))
                .then(|| ask::answer_detail(payload))
                .flatten(),
        );
        if matches!(event_name, "subagent_started" | "subagent_stopped") {
            let (signal, subagent_outcome) = if event_name == "subagent_started" {
                (LifecycleSignal::SubagentStarted, None)
            } else {
                let payload_errored = payload
                    .get("errored")
                    .and_then(Value::as_bool)
                    .unwrap_or(false);
                let stop_reason = optional_payload_string(payload, &["stop_reason"]);
                let outcome = match stop_reason.as_deref() {
                    Some("aborted") => Some(crate::agents::SubagentOutcome::Cancelled),
                    Some("error" | "length") => Some(crate::agents::SubagentOutcome::Failed),
                    Some("stop" | "toolUse") if !payload_errored => {
                        Some(crate::agents::SubagentOutcome::Succeeded)
                    }
                    _ => None,
                };
                let errored = match outcome {
                    Some(crate::agents::SubagentOutcome::Failed) => true,
                    Some(
                        crate::agents::SubagentOutcome::Succeeded
                        | crate::agents::SubagentOutcome::Cancelled,
                    ) => false,
                    None => payload_errored,
                };
                (LifecycleSignal::SubagentStopped { errored }, outcome)
            };
            let (agent_id, parent_agent_id) = match resolve_subagent_identity(
                self.spec().kind,
                event_name,
                payload.get("subagent_id").and_then(Value::as_str),
                payload.get("session_id").and_then(Value::as_str),
                payload,
            ) {
                SubagentIdentity::Resolved {
                    agent_id,
                    parent_agent_id,
                } => (agent_id, parent_agent_id),
                SubagentIdentity::Quarantined => return Ok(decoded),
            };
            let mut observation = AgentLifecycleObservation::new(Some(agent_id), signal)
                .with_worktree_from_payload(payload);
            observation.parent_agent_id = Some(parent_agent_id);
            observation.subagent_outcome = subagent_outcome;
            observation.task = payload
                .get("subagent_label")
                .and_then(Value::as_str)
                .and_then(non_empty_trimmed);
            decoded.attach_lifecycle(observation);
            return Ok(decoded);
        }
        let parsed = payloads::parse_payload(payload);
        decoded.set_observed_context(pi_observed_context_for_event(
            self.spec().kind,
            Some(event_name),
            payload,
            &parsed,
        ));

        if event_name == "tool_call" && ask_kind.is_none() {
            let cwd = decoded.routing().worktree_path().map(str::to_owned);
            decoded.set_tool_start(crate::agent_activity::ToolUse::from_parts(
                tool_name,
                payload.get("tool_input"),
                cwd.as_deref(),
            ));
        }
        let signal = match event_name {
            "session_start" => Some(LifecycleSignal::Registered),
            "before_agent_start" => Some(LifecycleSignal::TurnStarted { turn_id: None }),
            "agent_settled" if parsed.stop_reason.as_deref() == Some("aborted") => {
                Some(LifecycleSignal::TurnInterrupted { turn_id: None })
            }
            "agent_settled" => Some(LifecycleSignal::TurnEnded {
                errored: payloads::agent_end_errored(&parsed),
                parked_on_background: false,
                turn_id: None,
            }),
            "tool_call" | "ui_prompt_start" => {
                ask_kind.map(|kind| LifecycleSignal::AwaitingInput {
                    extra_questions: 0,
                    kind,
                    ask_id: None,
                    detail: ui_prompt_title,
                    native_key: optional_payload_string(
                        payload,
                        &[if event_name == "tool_call" {
                            "tool_call_id"
                        } else {
                            "ui_prompt_id"
                        }],
                    ),
                    granted_mode: None,
                    permission_tool: None,
                    plan_excerpt: None,
                })
            }
            "ui_prompt_end" => Some(LifecycleSignal::ToolUsed {
                effect: ToolEffect::Observed,
                name: None,
                native_key: optional_payload_string(payload, &["ui_prompt_id"]),
                turn_id: None,
            }),
            "tool_execution_end" => Some(LifecycleSignal::ToolUsed {
                effect: self.spec().tool_effect(payload),
                name: tool_name.map(ToOwned::to_owned),
                native_key: optional_payload_string(payload, &["tool_call_id"]),
                turn_id: None,
            }),
            "session_before_compact" => Some(LifecycleSignal::Compacting),
            "session_compact" | "session_compact_failed" => {
                Some(LifecycleSignal::CompactionEnded {
                    auto: parsed
                        .compaction_reason
                        .as_ref()
                        .and_then(payloads::PiCompactionReason::auto_flag),
                    failed: event_name == "session_compact_failed",
                    echo: false,
                })
            }
            "session_shutdown" => Some(LifecycleSignal::Ended),
            _ => None,
        };
        let Some(signal) = signal else {
            return Ok(decoded);
        };
        let agent_id = decoded.event_agent_id().cloned();
        let mut observation =
            AgentLifecycleObservation::new(agent_id, signal).with_worktree_from_payload(payload);
        if event_name == "session_start" {
            observation.origin = parsed
                .reason
                .as_deref()
                .and_then(payloads::decode_session_origin);
        } else if event_name == "session_shutdown" {
            observation.end_reason = parsed
                .reason
                .as_deref()
                .and_then(payloads::decode_end_reason);
        }
        observation.task = sanitize_user_prompt(parsed.prompt.as_deref());
        observation.prompt = SanitizedPrompt::new(parsed.prompt.as_deref());
        if let Some(reading) = pi_reading(&parsed, Timestamp::UNIX_EPOCH) {
            observation.usage =
                AgentUsageSummary::from_reading(reading).with_context_window(parsed.context_window);
        } else if event_name == "session_compact" {
            observation.usage =
                AgentUsageSummary::cleared().with_context_window(parsed.context_window);
        } else {
            observation.usage.context_window = parsed.context_window;
        }
        observation.launch.model = parsed.model;
        observation.launch.effort = parsed.effort;
        decoded.set_final_message(
            (event_name == "agent_settled")
                .then_some(parsed.last_assistant_message)
                .flatten()
                .as_deref()
                .and_then(non_empty_trimmed),
        );
        decoded.set_turn_error(
            (event_name == "agent_settled" && parsed.stop_reason.as_deref() != Some("aborted"))
                .then_some(parsed.error_message.as_deref())
                .flatten()
                .and_then(cap_turn_error_label)
                .map(|label| AgentTurnError::classified(Timestamp::now(), Some(label), None)),
        );
        decoded.attach_lifecycle(observation);
        Ok(decoded)
    }

    fn answer_actions(&self) -> AnswerActions {
        ask::ANSWER_ACTIONS
    }
}

impl crate::agents::capabilities::InstallationCapability for PiAdapter {
    fn managed_integration(&self) -> Option<&'static dyn super::ManagedIntegration> {
        Some(&PI_MANAGED_SOURCE)
    }
}

impl crate::agents::capabilities::TranscriptCapability for PiAdapter {
    fn parse_transcript_messages(&self, lines: &str) -> Vec<TranscriptMessage> {
        transcript::parse_messages(lines)
    }
}

impl crate::agents::capabilities::ContextCapability for PiAdapter {
    fn observe_context(&self, source: &str, payload: &Value) -> Option<super::ContextObservation> {
        let event_name = payload.get("hook_event_name").and_then(Value::as_str);
        let parsed = payloads::parse_payload(payload);
        pi_observed_context_for_event(source, event_name, payload, &parsed)
    }
}

impl crate::agents::capabilities::AccountCapability for PiAdapter {
    fn has_quota_surface(&self, sub_provider: &str) -> bool {
        crate::agents::delegated_account::Adapter::Pi.has_quota_surface(sub_provider)
    }

    fn probe_account(
        &self,
        login_env: &BTreeMap<String, String>,
    ) -> crate::agents::account::AccountProbe {
        account::probe(login_env)
    }

    #[cfg(test)]
    fn probe_used_provider(
        &self,
        login_env: &BTreeMap<String, String>,
    ) -> Option<(&'static str, Option<String>)> {
        Some(account::used_provider(login_env).into_trace_tuple())
    }

    fn account_inputs_stamp(&self, login_env: &BTreeMap<String, String>) -> Option<u64> {
        account::inputs_stamp(login_env)
    }

    fn probe_account_usage(
        &self,
        login_env: &BTreeMap<String, String>,
    ) -> crate::agents::AccountUsageProbe {
        account::probe_usage(login_env, None)
    }

    fn probe_account_usage_for(
        &self,
        login_env: &BTreeMap<String, String>,
        sub_provider: Option<&str>,
    ) -> crate::agents::AccountUsageProbe {
        account::probe_usage(login_env, sub_provider)
    }
}

impl crate::agents::capabilities::SpendingCapability for PiAdapter {
    fn spending_session_id<'p>(&self, path: &'p Path) -> Option<&'p str> {
        let (_, id) = path.file_stem()?.to_str()?.rsplit_once('_')?;
        uuid::Uuid::parse_str(id).ok().map(|_| id)
    }

    fn spending_sources(
        &self,
        login_env: &BTreeMap<String, String>,
    ) -> Vec<crate::agents::spending::SpendingSource> {
        spend::pi_session_roots(login_env)
            .into_iter()
            .flat_map(|root| crate::agents::spending::SpendingSource::tree(root, "**/*.jsonl"))
            .collect()
    }

    fn parse_spend(
        &self,
        path: &Path,
        resume: Option<&crate::agents::spending::SpendCursor>,
        prices: &PriceBook,
    ) -> crate::agents::spending::SpendParse {
        spend::parse(path, resume, prices)
    }
}

fn pi_reading(parsed: &payloads::PiHookPayload, observed_at: Timestamp) -> Option<ContextReading> {
    CallSplit::new(
        parsed.input_tokens,
        parsed.cache_write_input_tokens,
        parsed.cache_read_input_tokens,
        parsed.output_tokens,
    )
    .map(|call| ContextReading::from_call(call, observed_at))
}

fn pi_observed_context_for_event(
    source: &str,
    event_name: Option<&str>,
    payload: &Value,
    parsed: &payloads::PiHookPayload,
) -> Option<super::ContextObservation> {
    let agent_id = parsed.session_id.clone()?;
    let session_name = parsed.session_name.as_deref().and_then(non_empty_trimmed);
    let session_name_observed = event_name == Some("session_info_changed")
        && payload
            .get("session_name")
            .is_none_or(|value| value.is_null() || value.is_string());
    let model_provider = parsed.model_provider.as_deref().and_then(non_empty_trimmed);
    let sub_provider = parsed.provider.as_deref().and_then(non_empty_trimmed);
    let observed_at = Timestamp::now();
    let tokens = if let Some(reading) = pi_reading(parsed, observed_at) {
        Some(AgentTokenUsage::from_reading(reading).with_context_window(parsed.context_window))
    } else if event_name == Some("session_compact") {
        Some(AgentTokenUsage::cleared(observed_at).with_context_window(parsed.context_window))
    } else {
        parsed
            .context_window
            .map(|window| AgentTokenUsage::default().with_context_window(Some(window)))
    };
    let cost = parsed
        .total_cost_usd
        .filter(|cost| *cost > 0.0)
        .map(|total_cost_usd| AgentCost {
            total_cost_usd: Some(total_cost_usd),
            ..AgentCost::default()
        });
    let windows = parsed
        .rate_limits
        .iter()
        .map(payloads::PiRateLimitWindow::to_domain)
        .collect::<Vec<_>>();
    let rate_limits = (!windows.is_empty()).then_some(AgentRateLimits { windows });
    if parsed.model.is_none()
        && model_provider.is_none()
        && sub_provider.is_none()
        && session_name.is_none()
        && !session_name_observed
        && parsed.effort.is_none()
        && parsed.fast.is_none()
        && parsed.last_cache_write.is_none()
        && tokens.is_none()
        && cost.is_none()
        && rate_limits.is_none()
    {
        return None;
    }
    let context = AgentContext {
        session_name,
        model_id: parsed.model.clone(),
        model_provider,
        sub_provider,
        effort: parsed.effort.clone(),
        fast: parsed.fast,
        last_cache_write: parsed.last_cache_write,
        cost,
        tokens,
        rate_limits,
        ..AgentContext::new(source, observed_at)
    };
    let mut observation = super::ContextObservation::new(agent_id, context)?;
    observation.session_name_observed = session_name_observed;
    Some(observation)
}

fn pi_extension_path(login_env: &BTreeMap<String, String>) -> Result<PathBuf> {
    if let Some(path) = login_env
        .get("RIMZ_PI_EXTENSION")
        .filter(|path| !path.is_empty())
    {
        return Ok(PathBuf::from(path));
    }
    PiAdapter
        .config_home(login_env)
        .map(|home| home.join("extensions/rimz.ts"))
        .ok_or_else(|| super::AgentErr::Install {
            agent: "pi",
            reason: "$PI_CODING_AGENT_DIR and $HOME are not set; cannot resolve Pi extension"
                .to_owned(),
        })
}

impl crate::agents::capabilities::RuntimeControlCapability for PiAdapter {}
impl crate::agents::capabilities::SessionCapability for PiAdapter {}

#[cfg(test)]
mod tests;
