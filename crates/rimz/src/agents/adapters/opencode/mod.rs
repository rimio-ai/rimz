//! OpenCode 2 hook adapter.
//!
//! RimZ launches OpenCode with `--standalone`. Its private serve child loads
//! `index.ts` through `{ id, setup }`; the plugin reads session and model
//! context through the v2 context API, stamps its parent PID as the pane TUI,
//! then shells out to
//! `rimz hooks feed --source opencode`, posts a RimZ-owned snake_case payload
//! on stdin. Current permission and question prompts arrive through
//! `permission.asked` and `form.created` events. The plugin reads RimZ's stdout
//! only on a root `tool_after`, which it marks `reads_reply`: the hook context
//! there (a supervised run's deadline rung, the smart-compaction reminder) joins
//! the system text of that turn's later model requests. Native reply bus events record
//! answers and clear waiting after the user responds in OpenCode's own TUI.
//! A root `session_idle` after a plan-agent turn derives a native plan-approval
//! wait that the next prompt clears after the user switches modes in the TUI.
//! `/new` registers a fresh root inside the same live process; follow-latest
//! succession hands pane and card ownership to the new conversation.
//! `session.deleted` and the activation cleanup sweep normalize to one
//! per-session `session_ended` event, with pane liveness as the crash backstop.
//! Full-TUI shared-service clients use `tui.ts` instead: the selected conversation
//! carries an on-screen stamp, arrivals report state without lifecycle edges,
//! and background tabs report native asks, replies and deletion of an ask's session.
//! The client half discards the feed's stdout, so its `tool_after` claims no
//! smart-compaction reminder.

mod account;
mod database;
pub(in crate::agents) mod go_usage;
mod payloads;
mod session_step;
mod spend;
mod transcript;

use crate::agents::capabilities::*;
use crate::agents::payload::decode_or_default;

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

use jiff::Timestamp;
use serde_json::Value;
#[cfg(test)]
use serde_json::json;

use super::AskKind;
use super::context::reading::{
    CallSplit, ChannelReadingShape, ContextReading, ContextReadingShape,
};
use super::definition::{
    AgentSpec, Brand, Capabilities, CapabilityLevel, ConcernCoverage, CoverageAnnotations,
    DecoderObservations, HookContextReply, HookCoverage, HookInstallSupport, LifecycleAnnotations,
    LocalSessionDiscovery, NativeLifecycleSignals, PlanLabel, RealtimeCostReconciliation,
    RemoteControlCapability, RequestStartRecord, ThreadKey, ToolClassification,
    TurnLifecycleReadiness, UserCoverage,
};
use super::hook_types::{HookEventSpec, decode_catalog_hook};
use super::lifecycle::LifecycleSignal;
use super::managed_source::RIMZ_MANAGED_MARKER;
use super::observation::AgentUsageSummary;
use super::pricing::PriceBook;
use super::{
    AgentContext, AgentErr, AgentLifecycleObservation, HookInstallFilePreview,
    HookInstallFileReport, HookOutput, HookRouting, Result, SanitizedPrompt, SubagentIdentity,
    optional_payload_string, read_optional_file, resolve_subagent_identity, sanitize_user_prompt,
};
#[cfg(test)]
use crate::agents::PermissionMode;
use crate::ids::AgentSessionId;
use crate::transcript::AskAnswer;

const MINI_SUBCOMMAND: &str = "mini";

static OPENCODE_DESCRIPTOR: AgentSpec = AgentSpec {
    tool_rules: crate::agents::skills::ToolRules::Unsupported,
    host_skills: crate::agents::skills::HostSkills::Unsupported,
    kind: "opencode",
    aliases: &[],
    display_name: "Open Code",
    brand: Brand {
        emblem: None,
        color: 247,
        color_rgb: (0xa0, 0xa0, 0xa0),
    },
    plan_label: PlanLabel::TitleCaseOnly,
    plan_capacities: None,
    expected_windows: &[],
    tools: ToolClassification {
        input_key: None,
        mutating: &["shell", "bash", "edit", "write", "apply_patch", "patch"],
        editing: &["edit", "write", "apply_patch", "patch"],
        blocking: &[],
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
            event: "tool_after",
            key: "additional_context",
        }),
        prompt_context: false,
        native_ask_ui: true,
        permission_before_auto_review: false,
        transcript_tail_context: false,
        context_lags_compaction: false,
        lifecycle_reports_fill: true,
        registers_lazily: true,
        reports_start_on_resume: false,
        local_session_discovery: LocalSessionDiscovery::Unsupported,
        daemon_hooked_sessions: false,
        transcript_origin_override: false,
        direct_account_usage: true,
        same_pane_session: super::SamePaneSessionPolicy::FollowLatest,
        remote_control: RemoteControlCapability {
            pane_sessions: false,
            background_sessions: false,
        },
        request_start_record: RequestStartRecord::Unrecorded,
        allows_scenario_set_model: true,
        observations: DecoderObservations {
            pre_tool_activity: true,
            current_tool: false,
            permission_tool: true,
            plan_body: false,
            plan_approval_ask: true,
            question_ask: true,
            queued_questions: false,
            live_permission_mode: false,
            session_end_reason: true,
            request_retry: true,
            native_child_lifecycle: true,
            native_child_outcome: true,
            native_child_cost: false,
            background_shells: false,
            background_scripts: false,
        },
    },
    coverage: OPENCODE_COVERAGE,
    user_coverage: OPENCODE_USER_COVERAGE,
    lifecycle_hooks: OPENCODE_LIFECYCLE_HOOKS,
    default_context_window: None,
    default_model: None,
    process_names: &["opencode", "bun"],
    bin_names: &["opencode"],
    bin_identity: None,
    extra_bin_dirs: &[".opencode/bin"],
    thread_key: ThreadKey::PerFile,
    launch: super::LaunchSpec {
        definitions: crate::agents::definition::DefinitionSpec {
            variants: &[crate::agents::Variant {
                name: "opencode-mini",
                args: &[MINI_SUBCOMMAND],
            }],
            runs_other_providers_models: true,
            ..crate::agents::definition::DefinitionSpec::EMPTY
        },
        restores_session_model: true,
        model_session_step: true,
        program: Some("opencode"),
        fixed_args: &["--standalone"],
        prompt: super::PromptStyle::Flag("--prompt"),
        resume: Some(super::SessionCommand {
            before_id: &["opencode", "--session"],
            after_id: &["--standalone"],
        }),
        fork: None,
        permission: super::LaunchPermissionArgs {
            ask: &[],
            auto: &[],
            yolo: &["--auto"],
            plan: &[],
            default: Some(crate::agents::PermissionMode::Auto),
            mapped_modes: [
                crate::agents::PermissionMode::Auto,
                crate::agents::PermissionMode::Auto,
                crate::agents::PermissionMode::Auto,
                crate::agents::PermissionMode::Yolo,
            ],
            auto_approve: super::AutoApproveSupport::RunsAsYolo,
            // v2.0.27 `PermissionParams`: the hidden spellings act as `--auto`.
            flags: &["--auto", "--yolo", "--dangerously-skip-permissions"],
            ..super::LaunchPermissionArgs::EMPTY
        },
        max_turn_flag: None,
        presets: super::PresetMatchers {
            code_mode: super::CodeModeSwitch::Config {
                marker: "OPENCODE_CONFIG_CONTENT:experimental.full_codemode",
            },
            system_prompt_file: Some(super::StaticPresetMatcher::EnvConfigMember {
                var: "OPENCODE_CONFIG_CONTENT",
                member: "agents.build.system",
            }),
            ..super::PresetMatchers::EMPTY
        },
        ..super::LaunchSpec::EMPTY
    },
    actions: super::ActionRecipes {
        deliver: None,
        compact: Some(super::CompactRecipe {
            token: "/compact",
            guidance: super::CompactGuidance::Bare,
            continuation: super::CompactContinuation::SeparatePrompt,
            mid_turn: super::CompactMidTurn::InterruptThenCommand,
        }),
    },
};

const OPENCODE_COVERAGE: CoverageAnnotations = CoverageAnnotations {
    turn_lifecycle: ConcernCoverage::Wired {
        via: "session_created/chat_message/session_idle",
    },
    permission: ConcernCoverage::Wired {
        via: "permission_ask",
    },
    plan_approval: ConcernCoverage::Wired {
        via: "session_idle + resting plan-agent turn",
    },
    user_question: ConcernCoverage::Wired {
        via: "form.created",
    },
    answer: ConcernCoverage::Unsupported {
        reason: "native answers are observed; RimZ-to-OpenCode answer transport is not mapped",
    },
    compaction: ConcernCoverage::Wired {
        via: "session_compacting/session_compacted",
    },
    subagents: ConcernCoverage::Wired {
        via: "SubagentStart/SubagentStop",
    },
    launch_reminders: ConcernCoverage::Wired {
        via: "plugin session context hook",
    },
    background_parking: ConcernCoverage::Unsupported {
        reason: "no background-task parking",
    },
    background_shells: ConcernCoverage::Unsupported {
        reason: "background shells are not mapped",
    },
    session_end: ConcernCoverage::Wired {
        via: "session_ended (session.deleted + dispose sweep)",
    },
    idle_notification: ConcernCoverage::Partial {
        via: "turn-end + permission.asked/form.created + stall window",
        gap: "no idle Notification hook; no idle-timeout nudge",
    },
    context_usage: ConcernCoverage::Wired {
        via: "session.step.ended token split",
    },
    realtime_cost: ConcernCoverage::Wired {
        via: "authoritative per-session SQLite message spend sum, reconciled at each turn boundary",
    },
    rich_context: ConcernCoverage::Wired {
        via: "in-process plugin session metadata + model catalog",
    },
    hook_install: ConcernCoverage::Wired {
        via: "~/.config/opencode/plugins/rimz/{index.ts,tui.ts}; full-tui clients follow the screen",
    },
    account_spend: ConcernCoverage::Wired {
        via: "SQLite session_message + credential OAuth usage probe",
    },
    tool_stats: ConcernCoverage::Wired {
        via: "tool_after names + SQLite inline tool content",
    },
    remote_control: ConcernCoverage::Unsupported {
        reason: "no remote-control surface",
    },
};

const OPENCODE_USER_COVERAGE: UserCoverage = UserCoverage {
    state: CapabilityLevel::Full {
        note: "full-tui shared-service clients follow the on-screen conversation; background asks take the card until answered; home keeps the last card unless deleted; shared-service mini stays a process row",
    },
    live: CapabilityLevel::Full {
        note: "the selected conversation's token split and session dollars; off-screen cost waits for its next on-screen turn end",
    },
    history: CapabilityLevel::Full {
        note: "stored sessions read end to end, with OpenCode's recorded per-turn tokens and dollars",
    },
    account: CapabilityLevel::Full {
        note: "login and plan with the backing provider's windows, their fill, reset, and credits",
    },
    ask: CapabilityLevel::Full {
        note: "permissions, plans, and questions raise Waiting and reach rimz asks with their options",
    },
    subagents: CapabilityLevel::Full {
        note: "child sessions nest under the parent as they start, with their task and usage",
    },
};

const OPENCODE_LIFECYCLE_HOOKS: LifecycleAnnotations = LifecycleAnnotations {
    registered: HookCoverage::Native {
        event: "session_created",
    },
    turn_started: HookCoverage::Native {
        event: "chat_message",
    },
    turn_ended: HookCoverage::Native {
        event: "session_idle",
    },
    tool_used: HookCoverage::Native {
        event: "tool_after",
    },
    awaiting_input: HookCoverage::Native {
        // One representative installed event names the signal, the Codex
        // precedent; `question_ask` is the other awaiting-user event and
        // rides the separately-wired `UserQuestion` concern.
        event: "permission_ask",
    },
    subagent_started: HookCoverage::Native {
        event: "SubagentStart",
    },
    subagent_stopped: HookCoverage::Native {
        event: "SubagentStop",
    },
    compacting: HookCoverage::Native {
        event: "session_compacting",
    },
    compaction_ended: HookCoverage::Native {
        event: "session_compacted",
    },
    ended: HookCoverage::Native {
        event: "session_ended",
    },
    lost: HookCoverage::Derived {
        via: "rimz exec wrapper",
        gap: "native hooks do not report mux-session death",
    },
};

const OPENCODE_HOOKS: &[HookEventSpec] = &[
    HookEventSpec::lifecycle(
        "session_created",
        r#"{"session_id":"ses_1","cwd":"/tmp/repo"}"#,
    )
    .progress(),
    HookEventSpec::lifecycle(
        "chat_message",
        r#"{"session_id":"ses_1","prompt":"fix auth"}"#,
    )
    .progress(),
    HookEventSpec::lifecycle("session_idle", r#"{"session_id":"ses_1"}"#).progress(),
    HookEventSpec::lifecycle(
        "session_error",
        r#"{"session_id":"ses_1","error_message":"boom"}"#,
    )
    .progress(),
    HookEventSpec::lifecycle("tool_after", r#"{"session_id":"ses_1","tool_name":"bash"}"#)
        .progress(),
    HookEventSpec::lifecycle("session_compacting", r#"{"session_id":"ses_1"}"#),
    HookEventSpec::lifecycle("session_compacted", r#"{"session_id":"ses_1"}"#),
    HookEventSpec::lifecycle(
        "SubagentStart",
        r#"{"session_id":"ses_child","parent_session_id":"ses_parent","prompt":"review auth"}"#,
    )
    .progress(),
    HookEventSpec::lifecycle(
        "SubagentStop",
        r#"{"session_id":"ses_child","parent_session_id":"ses_parent"}"#,
    )
    .progress(),
    HookEventSpec::blocking(
        "permission_ask",
        r#"{"session_id":"ses_1","request_id":"r","tool_name":"bash"}"#,
        AskKind::Permission,
    )
    .synchronous(),
    HookEventSpec::blocking(
        "question_ask",
        r#"{"session_id":"ses_1","request_id":"r","title":"Which database?"}"#,
        AskKind::Question,
    )
    .synchronous(),
    HookEventSpec::lifecycle(
        "permission_replied",
        r#"{"session_id":"ses_1","request_id":"r","reply":"once"}"#,
    ),
    HookEventSpec::lifecycle(
        "question_replied",
        r#"{"session_id":"ses_1","request_id":"r","answers":[["Postgres"]]}"#,
    ),
    HookEventSpec::lifecycle(
        "question_rejected",
        r#"{"session_id":"ses_1","request_id":"r"}"#,
    ),
    HookEventSpec::lifecycle(
        "session_ended",
        r#"{"session_id":"ses_1","reason":"deleted"}"#,
    )
    .session_ended(),
];

const PLUGIN_SOURCE: &str = include_str!("index.ts");
const TUI_SOURCE: &str = include_str!("tui.ts");

#[derive(Clone, Debug, Default)]
pub(in crate::agents) struct OpencodeAdapter;

impl crate::agents::capabilities::CoreCapability for OpencodeAdapter {
    fn spec(&self) -> &'static AgentSpec {
        &OPENCODE_DESCRIPTOR
    }

    #[cfg(test)]
    fn conformance(&self) -> super::AdapterConformance {
        use super::{AgentHookClass, ClassificationSample};

        let mut samples = super::hook_types::catalog_classification_corpus(OPENCODE_HOOKS);
        samples.push(ClassificationSample::new(
            "session_idle",
            json!({ "session_id": "ses_1", "plan_proposed": true }),
            AgentHookClass::AwaitingUser,
            Some(AskKind::PlanApproval),
        ));
        super::AdapterConformance {
            classification: samples,
            spend: Some(super::SpendFixture {
                session_id: "ses_1",
                file_name: "opencode.db",
                body: super::SpendFixtureBody::OpencodeSqlite {
                    data: r#"{"cost":0.42,"model":{"id":"gpt-5","providerID":"openai"},"time":{"created":1780394400000},"tokens":{"input":100,"output":50}}"#,
                },
            }),
            // The plugin sends the model's variant as the effort, beside its id.
            context_model: vec![super::ContextModelFixture {
                effort: "xhigh",
                producer: super::ContextModelProducer::Hook {
                    event_name: "session_created",
                    payload: serde_json::json!({
                        "session_id": "ses_1",
                        "model": "gpt-5",
                        "effort": "xhigh",
                        "transcript_path": "/workspace/project/opencode.db"
                    }),
                },
            }],
            ..super::AdapterConformance::default()
        }
    }
}

impl crate::agents::capabilities::LaunchCapability for OpencodeAdapter {
    fn project_skills(&self) -> crate::agents::ProjectSkills {
        crate::agents::ProjectSkills::Native
    }

    fn take_frontend(&self, extra_args: &mut Vec<String>) -> LaunchFrontend {
        let flags = self.spec().launch.permission.flags;
        let Some(index) = extra_args
            .iter()
            .position(|arg| !flags.contains(&arg.as_str()))
        else {
            return LaunchFrontend::default();
        };
        if extra_args[index] != MINI_SUBCOMMAND {
            return LaunchFrontend::default();
        }
        extra_args.remove(index);
        let extension_auto_approve = extra_args.iter().any(|arg| flags.contains(&arg.as_str()));
        extra_args.retain(|arg| !flags.contains(&arg.as_str()));
        LaunchFrontend {
            subcommand: Some(MINI_SUBCOMMAND),
            extension_auto_approve,
        }
    }

    fn session_step(
        &self,
        request: &SessionStepRequest<'_>,
    ) -> Option<std::result::Result<SessionStepOutput, SessionStepRefusal>> {
        Some(session_step::run(request))
    }

    fn min_version(&self) -> Option<super::version::CliVersion> {
        Some(super::version::CliVersion::new(2, 0, 0))
    }

    fn version_upgrade_fix(&self) -> Option<&'static str> {
        Some("run `opencode upgrade --major`")
    }

    fn config_home(&self, env: &BTreeMap<String, String>) -> Option<PathBuf> {
        opencode_config_home(
            env.get("XDG_CONFIG_HOME").map(std::ffi::OsStr::new),
            env.get("HOME").map(std::ffi::OsStr::new),
        )
    }

    fn append_system_text_channel(&self) -> Option<crate::agents::capabilities::SystemTextChannel> {
        Some(crate::agents::capabilities::SystemTextChannel::ExtensionEnv)
    }

    fn finalize_launch_env(
        &self,
        login_env: &BTreeMap<String, String>,
        env: &mut BTreeMap<String, String>,
        unset: &mut std::collections::BTreeSet<String>,
        edit: &LaunchEnvEdit<'_>,
    ) -> Vec<String> {
        let mcp = edit.mcp.map(McpEdit::new).unwrap_or_default();
        let mut warnings = edit_core_config(login_env, env, edit, &mcp.members);
        let loads = (!mcp.loads.is_empty()).then(|| Value::Object(mcp.loads).to_string());
        set_or_unset(env, unset, MCP_TOOL_LOADS_ENV, loads);
        let members = (!mcp.members.is_empty()).then(|| Value::Object(mcp.members).to_string());
        set_or_unset(env, unset, MCP_MEMBERS_ENV, members);
        warnings.extend(hide_tabs(login_env, env));
        warnings
    }

    fn takes_mcp_servers(&self) -> bool {
        true
    }

    /// The `rimz` record, the list's policies, and the grant rule ride `OPENCODE_CONFIG_CONTENT`
    /// (`finalize_launch_env`), which compiles before this runs, so this only reports the marks
    /// the launch cannot apply.
    fn mcp_server_args(
        &self,
        launch: &McpLaunch<'_>,
        _paths: (&Path, &Path),
        _extra_args: &mut Vec<String>,
        _artifact: &mut Option<crate::agents::skills::LaunchSettingsArtifact>,
    ) -> std::result::Result<
        (Vec<String>, Vec<UnappliedMark>),
        crate::agents::skills::LaunchSettingsErr,
    > {
        let mut unapplied = launch.unapplied_marks(
            "OpenCode takes a load mode only for RimZ's server and its capabilities",
            None,
        );
        if launch.server.is_some() && launch.code_mode == Some(false) {
            let deferred = launch.mcps.unwrap_or_default().iter().filter(|entry| {
                entry.user_server().is_none()
                    && entry.mode() == Some(crate::mcp::catalog::LoadMode::Deferred)
            });
            unapplied.extend(deferred.map(|entry| {
                launch.unapplied(
                    entry,
                    "code-mode off sends every RimZ tool native, and OpenCode has no tool search \
                     outside `execute`",
                )
            }));
        }
        Ok((Vec::new(), unapplied))
    }
}

const CONFIG_ENV: &str = "OPENCODE_CONFIG_CONTENT";
/// The RimZ plugin's per-tool loads (`index.ts`), which it claims once.
const MCP_TOOL_LOADS_ENV: &str = "RIMZ_LAUNCH_MCP_TOOLS";
/// The MCP members a launch wrote into `OPENCODE_CONFIG_CONTENT`, so a nested launch can take
/// them back out.
const MCP_MEMBERS_ENV: &str = "RIMZ_OPENCODE_MCP_CONFIG";

/// Sets `key` for the launch, or drops it, inherited or not.
fn set_or_unset(
    env: &mut BTreeMap<String, String>,
    unset: &mut std::collections::BTreeSet<String>,
    key: &str,
    value: Option<String>,
) {
    match value {
        Some(value) => {
            env.insert(key.to_owned(), value);
            unset.remove(key);
        }
        None => {
            env.remove(key);
            unset.insert(key.to_owned());
        }
    }
}

/// How OpenCode loads one of RimZ's tools, as the RimZ plugin sets its `options.codemode`.
#[derive(Clone, Copy, PartialEq, Eq)]
enum ToolLoad {
    Native,
    /// Behind `execute`, its signature always in the initial Code Mode catalog.
    Pinned,
    /// Behind `execute`, found through its `search`.
    Code,
}

impl ToolLoad {
    fn name(self) -> &'static str {
        match self {
            Self::Native => "native",
            Self::Pinned => "pinned",
            Self::Code => "code",
        }
    }
}

/// RimZ's MCP members of one launch's inline config and the plugin's per-tool loads.
#[derive(Default)]
struct McpEdit {
    /// What the launch writes: `server` (the `rimz` record), `policies`, and `permissions`.
    members: serde_json::Map<String, Value>,
    /// Each served tool whose load differs from the record's, by its RimZ name.
    loads: serde_json::Map<String, Value>,
}

impl McpEdit {
    /// The record and loads for the marks the launch applies: `code-mode off`, or auto with
    /// `rimz:always`, makes the record native; per tool, `:always` (or `launch.always` for an
    /// unmarked capability) is native under auto and pinned under on, and a capability's own mark
    /// wins over the `rimz` mark.
    fn new(launch: &McpLaunch<'_>) -> Self {
        use crate::mcp::catalog::{Capability, LoadMode, SERVER_NAME};
        let entries = launch.mcps.unwrap_or_default();
        let mark = |capability: Option<Capability>| {
            capability
                .and_then(|capability| {
                    entries
                        .iter()
                        .find(|entry| entry.capability() == Some(capability))
                })
                .and_then(crate::config::McpName::mode)
                .or_else(|| {
                    capability
                        .is_some_and(|capability| launch.always.contains(&capability))
                        .then_some(LoadMode::Always)
                })
                .or_else(|| {
                    entries
                        .iter()
                        .find(|entry| entry.name() == SERVER_NAME)
                        .and_then(crate::config::McpName::mode)
                })
        };
        let mut edit = Self::default();
        if let Some(server) = &launch.server {
            let native = match launch.code_mode {
                Some(on) => !on,
                None => mark(None) == Some(LoadMode::Always),
            };
            let default = if native {
                ToolLoad::Native
            } else {
                ToolLoad::Code
            };
            // `serve_args` names each served capability after `--only`, and none for all.
            let only: Vec<Capability> = server
                .args
                .windows(2)
                .filter(|pair| pair[0] == "--only")
                .filter_map(|pair| Capability::from_name(&pair[1]))
                .collect();
            for tool in crate::mcp::catalog::tools_for(&only) {
                let load = match (launch.code_mode, mark(tool.capability)) {
                    (Some(false), _) | (None, Some(LoadMode::Always)) => ToolLoad::Native,
                    (Some(true), Some(LoadMode::Always)) => ToolLoad::Pinned,
                    _ => ToolLoad::Code,
                };
                if load != default {
                    edit.loads.insert(tool.name.to_owned(), load.name().into());
                }
            }
            let command = std::iter::once(server.command.to_string_lossy().into_owned())
                .chain(server.args.iter().cloned());
            let mut record =
                serde_json::json!({"type": "local", "command": command.collect::<Vec<_>>()});
            if native {
                record["codemode"] = false.into();
            }
            edit.members.insert("server".to_owned(), record);
            if server.grant {
                // One rule per served tool: OpenCode's action for an MCP tool is the server name,
                // `.` made `_`, then `_<tool>`, so `rimz_*` would also grant a user server
                // named `rimz_docs` or `rimz.dev`.
                let rules = crate::mcp::catalog::tools_for(&only)
                    .map(|tool| {
                        serde_json::json!({
                            "action": format!("{SERVER_NAME}_{}", tool.name),
                            "resource": "*",
                            "effect": "allow",
                        })
                    })
                    .collect();
                edit.members
                    .insert("permissions".to_owned(), Value::Array(rules));
            }
        }
        if crate::config::mcps_limit(launch.mcps) {
            // The legacy spelling `session_step::helper_env` writes: OpenCode reads top-level
            // `policies` from v2.0.29 (under `experimental` on v2.0.25 to v2.0.28) and folds
            // `mcp:<name>` into `mcp.use` from v2.2.3; an older release ignores the key.
            let policy = |resource: String, effect: &str| serde_json::json!({"action": "integration.use", "resource": resource, "effect": effect});
            let kept = launch
                .server
                .as_ref()
                .map(|_| SERVER_NAME)
                .into_iter()
                .chain(
                    entries
                        .iter()
                        .filter_map(crate::config::McpName::user_server),
                );
            let policies = std::iter::once(policy("mcp:*".to_owned(), "deny"))
                .chain(kept.map(|name| policy(format!("mcp:{name}"), "allow")))
                .collect();
            edit.members
                .insert("policies".to_owned(), Value::Array(policies));
        }
        edit
    }
}

/// Removes from `config` each MCP member an outer launch wrote, as its `outer` members record
/// them, returning whether any was there.
fn take_back_mcp_members(
    config: &mut serde_json::Map<String, Value>,
    outer: &serde_json::Map<String, Value>,
) -> bool {
    let mut found = false;
    if let Some(record) = outer.get("server")
        && let Some(servers) = config
            .get_mut("mcp")
            .and_then(|mcp| mcp.get_mut("servers"))
            .and_then(Value::as_object_mut)
        && servers.get(crate::mcp::catalog::SERVER_NAME) == Some(record)
    {
        servers.remove(crate::mcp::catalog::SERVER_NAME);
        found = true;
    }
    for key in ["policies", "permissions"] {
        let (Some(Value::Array(written)), Some(Value::Array(list))) =
            (outer.get(key), config.get_mut(key))
        else {
            continue;
        };
        if written.is_empty() {
            continue;
        }
        // Policies were written first and the grant rule last (`edit_core_config`).
        let mut windows = list.windows(written.len());
        let matches = |window: &[Value]| window == written.as_slice();
        let start = if key == "policies" {
            windows.position(matches)
        } else {
            windows.rposition(matches)
        };
        if let Some(start) = start {
            list.drain(start..start + written.len());
            found = true;
        }
    }
    found
}

/// Writes `OPENCODE_CONFIG_CONTENT` when this launch switches native delegation off,
/// delivers a system prompt, turns Full Code Mode on or forces it off, writes RimZ's MCP
/// `members`, or takes back the Full Code Mode or MCP members an outer launch wrote into the
/// inherited value, keeping every other inherited key.
/// Otherwise the inherited value, valid or not, passes through untouched.
fn edit_core_config(
    login_env: &BTreeMap<String, String>,
    env: &mut BTreeMap<String, String>,
    edit: &LaunchEnvEdit<'_>,
    members: &serde_json::Map<String, Value>,
) -> Vec<String> {
    const SELECTOR: &str = "-opencode.tool.subagent";
    const FULL_CODE_MODE: &str = "/experimental/full_codemode";
    let LaunchEnvEdit {
        disable_native_subagents,
        system_prompt_file,
        code_mode,
        ..
    } = *edit;
    // A value the launch env sets itself (trusted `[[agents]] env` or home definition `env`) is
    // the user's own.
    let inherited = (!env.contains_key(CONFIG_ENV))
        .then(|| login_env.get(CONFIG_ENV))
        .flatten()
        .and_then(|raw| crate::agents::jsonc::from_slice::<Value>(raw.as_bytes()).ok());
    let release_code_mode = edit.release_code_mode
        && inherited.as_ref().is_some_and(|config| {
            config
                .pointer(FULL_CODE_MODE)
                .is_some_and(Value::is_boolean)
        });
    let outer_mcp = login_env
        .get(MCP_MEMBERS_ENV)
        .and_then(|raw| serde_json::from_str::<Value>(raw).ok())
        .and_then(|outer| outer.as_object().cloned())
        .filter(|outer| {
            inherited
                .as_ref()
                .and_then(Value::as_object)
                .is_some_and(|config| take_back_mcp_members(&mut config.clone(), outer))
        });
    if !disable_native_subagents
        && system_prompt_file.is_none()
        && code_mode.is_none()
        && !release_code_mode
        && members.is_empty()
        && outer_mcp.is_none()
    {
        return Vec::new();
    }
    let touched = |key: &str| {
        members.contains_key(key)
            || outer_mcp
                .as_ref()
                .is_some_and(|outer| outer.contains_key(key))
    };
    let mut checked: Vec<InlineConfigMember> = Vec::new();
    if disable_native_subagents {
        checked.push(("/plugins", "an array", Value::is_array));
    }
    if system_prompt_file.is_some() {
        checked.push(("/agents", "an object", Value::is_object));
        checked.push(("/agents/build", "an object", Value::is_object));
    }
    if code_mode.is_some() || release_code_mode {
        checked.push(("/experimental", "an object", Value::is_object));
    }
    if touched("server") {
        checked.push(("/mcp", "an object", Value::is_object));
        checked.push(("/mcp/servers", "an object", Value::is_object));
    }
    if touched("policies") {
        checked.push(("/policies", "an array", Value::is_array));
    }
    if touched("permissions") {
        checked.push(("/permissions", "an array", Value::is_array));
    }
    let (mut config, warning) = parse_inline_config(
        CONFIG_ENV,
        login_env.get(CONFIG_ENV).map(String::as_str),
        &checked,
    );
    let mut warnings = Vec::from_iter(warning);
    if let Some(outer) = &outer_mcp {
        take_back_mcp_members(&mut config, outer);
    }
    if disable_native_subagents {
        let mut plugins = match config.remove("plugins") {
            Some(Value::Array(plugins)) => plugins,
            _ => Vec::new(),
        };
        if plugins.last().and_then(Value::as_str) != Some(SELECTOR) {
            plugins.push(Value::String(SELECTOR.to_owned()));
        }
        config.insert("plugins".to_owned(), Value::Array(plugins));
    }
    let mut config = Value::Object(config);
    if let Some(path) = system_prompt_file {
        if config.pointer("/agents/build/system").is_some() {
            warnings.push(
                "OPENCODE_CONFIG_CONTENT set agents.build.system; RimZ's composed system prompt \
                 replaced it for this launch; move that prompt into agents/opencode.md or a \
                 profile's Markdown body, or remove it from the variable"
                    .to_owned(),
            );
        }
        // parse_inline_config admitted agents and agents.build only as objects or absent,
        // so indexing creates the missing levels and cannot hit a non-object.
        config["agents"]["build"]["system"] = Value::String(format!("{{file:{}}}", path.display()));
    }
    if let Some(on) = code_mode {
        if let Some(prior) = config
            .pointer(FULL_CODE_MODE)
            .filter(|prior| **prior != Value::Bool(on))
        {
            let state = if on { "on" } else { "off" };
            warnings.push(format!(
                "OPENCODE_CONFIG_CONTENT set experimental.full_codemode to {prior}; this launch's \
                 effective code-mode {state} replaced it with {on}; remove it from the variable, \
                 or change code-mode in the profile for new launches"
            ));
        }
        // parse_inline_config admitted experimental only as an object or absent.
        config["experimental"]["full_codemode"] = Value::Bool(on);
    } else if release_code_mode
        && let Some(experimental) = config
            .get_mut("experimental")
            .and_then(Value::as_object_mut)
    {
        experimental.remove("full_codemode");
    }
    // parse_inline_config admitted each member written here only in the shape it is indexed as,
    // or absent.
    if let Some(record) = members.get("server") {
        config["mcp"]["servers"][crate::mcp::catalog::SERVER_NAME] = record.clone();
    }
    // Within one document OpenCode applies the last matching statement: RimZ's policies lead the
    // list so an inherited top-level statement still decides (one under `experimental.policies`
    // comes first and does not), and its grant rules close it so they decide.
    for key in ["policies", "permissions"] {
        let Some(Value::Array(written)) = members.get(key) else {
            continue;
        };
        match &mut config[key] {
            Value::Array(list) if key == "policies" => {
                list.splice(0..0, written.iter().cloned());
            }
            Value::Array(list) => list.extend_from_slice(written),
            absent => *absent = Value::Array(written.clone()),
        }
    }
    env.insert(CONFIG_ENV.to_owned(), config.to_string());
    warnings
}

/// Switches OpenCode's tab bar off, keeping every other key of its CLI config.
fn hide_tabs(
    login_env: &BTreeMap<String, String>,
    env: &mut BTreeMap<String, String>,
) -> Option<String> {
    const CONFIG_ENV: &str = "OPENCODE_CLI_CONFIG_CONTENT";
    // OpenCode reads this variable only when it is non-empty, unlike
    // OPENCODE_CONFIG_CONTENT, so `""` is absent here rather than malformed.
    let raw = login_env
        .get(CONFIG_ENV)
        .map(String::as_str)
        .filter(|raw| !raw.is_empty());
    let (mut config, warning) =
        parse_inline_config(CONFIG_ENV, raw, &[("/tabs", "an object", Value::is_object)]);
    let mut tabs = match config.remove("tabs") {
        Some(Value::Object(tabs)) => tabs,
        _ => serde_json::Map::new(),
    };
    tabs.insert("mode".to_owned(), Value::String("off".to_owned()));
    config.insert("tabs".to_owned(), Value::Object(tabs));
    env.insert(CONFIG_ENV.to_owned(), Value::Object(config).to_string());
    warning
}

type InlineConfigMember = (&'static str, &'static str, fn(&Value) -> bool);

/// Parses inline config against the nonempty list of member pointers this launch edits.
/// Content that fails is replaced by an empty object, with a warning naming the first
/// member that failed, or the first member listed when the content itself is malformed.
fn parse_inline_config(
    name: &str,
    raw: Option<&str>,
    members: &[InlineConfigMember],
) -> (serde_json::Map<String, Value>, Option<String>) {
    let Some(raw) = raw else {
        return (serde_json::Map::new(), None);
    };
    let parsed = crate::agents::jsonc::from_slice::<Value>(raw.as_bytes());
    let invalid = parsed.as_ref().ok().and_then(|config| {
        members
            .iter()
            .find(|(pointer, _, valid)| config.pointer(pointer).is_some_and(|value| !valid(value)))
    });
    let (pointer, shape, _) = invalid.unwrap_or(&members[0]);
    let member = pointer.trim_start_matches('/').replace('/', ".");
    let problem = match parsed {
        Ok(Value::Object(config)) if invalid.is_none() => return (config, None),
        Ok(Value::Object(_)) => format!("sets {member} to a value that is not {shape}"),
        Ok(_) => "is not a JSON object".to_owned(),
        Err(_) => "is not valid JSONC".to_owned(),
    };
    let warning = format!(
        "{name} {problem}; this launch ignored the configured value; \
         set it to a JSON object whose {member} is {shape}, or unset it"
    );
    (serde_json::Map::new(), Some(warning))
}

impl crate::agents::capabilities::HookCapability for OpencodeAdapter {
    /// Only the server plugin (`index.ts`) reads a reply, and it marks the `tool_after` it
    /// awaits; the shared-service client (`tui.ts`) discards the feed's stdout.
    fn reads_hook_reply(&self, payload: &Value) -> bool {
        decode_or_default::<payloads::OpencodeHookPayload>(payload).reads_reply == Some(true)
    }

    fn decode_hook(
        &self,
        event_name: &str,
        payload: &Value,
        login_env: &BTreeMap<String, String>,
    ) -> Result<HookOutput> {
        let parsed: payloads::OpencodeHookPayload = decode_or_default(payload);
        let state_snapshot = matches!(event_name, "client_idle" | "client_running");
        let ask_kind = match event_name {
            "permission_ask" => Some(AskKind::Permission),
            "question_ask" => Some(AskKind::Question),
            "session_idle" if parsed.plan_proposed == Some(true) => Some(AskKind::PlanApproval),
            _ => None,
        };
        let mut decoded = decode_catalog_hook(OPENCODE_HOOKS, event_name, ask_kind);
        decoded.set_routing(
            HookRouting::session(parsed.session_id.clone().map(Into::into))
                .with_worktree(optional_payload_string(payload, &["worktree_path", "cwd"])),
        );
        let mut observed = self.observe_context(self.spec().kind, payload);
        if matches!(event_name, "session_retry" | "session_retry_cleared") {
            let retry = (event_name == "session_retry").then_some(crate::agents::RequestRetry {
                attempt: parsed.retry_attempt.filter(|n| *n > 0),
                wait_ms: parsed.retry_wait_ms.filter(|ms| *ms > 0),
            });
            if observed.is_none()
                && let Some(session_id) = parsed.session_id.as_deref()
            {
                observed = super::ContextObservation::new(
                    session_id,
                    AgentContext::new(self.spec().kind, Timestamp::now()),
                );
            }
            if let Some(entry) = observed.as_mut() {
                entry.context.request_retry = retry;
                entry.request_retry_observed = true;
            }
        }
        decoded.set_observed_context(observed);
        let questions = if event_name == "question_ask" {
            super::question::questions(payload, super::question::PreviewPolicy::None)
                .unwrap_or_default()
        } else {
            Vec::new()
        };
        let total_questions = questions.len();
        decoded.set_ask_with_total(
            questions.into_iter().take(4).collect(),
            total_questions,
            None,
        );
        decoded.set_native_answers(match event_name {
            "permission_replied" => parsed.reply.as_deref().and_then(|reply| {
                let reply = reply.trim().to_owned();
                (!reply.is_empty()).then_some(vec![AskAnswer {
                    question: None,
                    chosen: vec![reply],
                    note: None,
                }])
            }),
            "question_replied" => {
                let answers: Vec<_> = parsed
                    .answers
                    .as_ref()
                    .into_iter()
                    .flatten()
                    .filter_map(|choices| {
                        let chosen: Vec<_> = choices
                            .iter()
                            .map(|choice| choice.trim().to_owned())
                            .filter(|choice| !choice.is_empty())
                            .collect();
                        (!chosen.is_empty()).then_some(AskAnswer {
                            question: None,
                            chosen,
                            note: None,
                        })
                    })
                    .collect();
                (!answers.is_empty()).then_some(answers)
            }
            "question_rejected" => Some(vec![AskAnswer {
                question: None,
                chosen: vec!["(rejected)".to_owned()],
                note: None,
            }]),
            _ => None,
        });
        let signal = match event_name {
            "session_created" | "client_idle" => Some(LifecycleSignal::Registered),
            "permission_ask" => Some(LifecycleSignal::AwaitingInput {
                extra_questions: 0,
                kind: AskKind::Permission,
                ask_id: None,
                detail: parsed.title.clone(),
                native_key: parsed.request_id.clone(),
                granted_mode: None,
                permission_tool: crate::agent_activity::ToolUse::from_name_and_patterns(
                    parsed.tool_name.as_deref(),
                    parsed.patterns.as_deref(),
                ),
                plan_excerpt: None,
            }),
            "question_ask" => Some(LifecycleSignal::AwaitingInput {
                extra_questions: 0,
                kind: AskKind::Question,
                ask_id: None,
                detail: parsed.title.clone(),
                native_key: parsed.request_id.clone(),
                granted_mode: None,
                permission_tool: None,
                plan_excerpt: None,
            }),
            "chat_message" | "client_running" => {
                Some(LifecycleSignal::TurnStarted { turn_id: None })
            }
            "session_idle" if parsed.plan_proposed == Some(true) => {
                Some(LifecycleSignal::AwaitingInput {
                    extra_questions: 0,
                    kind: AskKind::PlanApproval,
                    ask_id: None,
                    detail: None,
                    native_key: None,
                    granted_mode: None,
                    permission_tool: None,
                    plan_excerpt: None,
                })
            }
            "session_idle" => Some(LifecycleSignal::TurnEnded {
                errored: false,
                parked_on_background: false,
                turn_id: None,
            }),
            "session_error" => Some(LifecycleSignal::TurnEnded {
                errored: true,
                parked_on_background: false,
                turn_id: None,
            }),
            "permission_replied" | "question_replied" | "question_rejected" => {
                Some(LifecycleSignal::AskResolved {
                    native_key: parsed.request_id.clone(),
                })
            }
            "tool_after" => Some(LifecycleSignal::ToolUsed {
                effect: self.spec().tool_effect(payload),
                name: optional_payload_string(payload, &["tool_name"]),
                native_key: None,
                turn_id: None,
            }),
            "session_compacting" => Some(LifecycleSignal::Compacting),
            "session_compacted" => Some(LifecycleSignal::CompactionEnded {
                auto: None,
                failed: payloads::errored(&parsed),
                echo: false,
            }),
            "SubagentStart" => Some(LifecycleSignal::SubagentStarted),
            "SubagentStop" => Some(LifecycleSignal::SubagentStopped {
                errored: payloads::errored(&parsed),
            }),
            "session_ended" => Some(LifecycleSignal::Ended),
            _ => None,
        };
        let Some(signal) = signal else {
            return Ok(decoded);
        };
        let (agent_id, parent_agent_id) = if matches!(event_name, "SubagentStart" | "SubagentStop")
        {
            match resolve_subagent_identity(
                self.spec().kind,
                event_name,
                parsed.session_id.as_deref(),
                parsed.parent_session_id.as_deref(),
                payload,
            ) {
                SubagentIdentity::Resolved {
                    agent_id,
                    parent_agent_id,
                } => (Some(agent_id), Some(parent_agent_id)),
                SubagentIdentity::Quarantined => return Ok(decoded),
            }
        } else {
            (parsed.session_id.as_deref().map(AgentSessionId::from), None)
        };
        let mut observation =
            AgentLifecycleObservation::new(agent_id, signal).with_worktree_from_payload(payload);
        observation.on_screen = (parsed.on_screen == Some(true)).then_some(true);
        observation.state_snapshot = state_snapshot.then_some(true);
        observation.transcript_path = optional_payload_string(payload, &["transcript_path"])
            .or_else(|| {
                database::newest_file(login_env).map(|path| path.to_string_lossy().into_owned())
            });
        observation.parent_agent_id = parent_agent_id;
        let errored = payloads::errored(&parsed);
        if event_name == "SubagentStop" {
            observation.subagent_outcome = if errored {
                Some(crate::agents::SubagentOutcome::Failed)
            } else if parsed.interrupted == Some(true) {
                Some(crate::agents::SubagentOutcome::Cancelled)
            } else if parsed.is_error == Some(false) {
                Some(crate::agents::SubagentOutcome::Succeeded)
            } else {
                None
            };
        }
        if event_name == "session_ended" {
            observation.end_reason = parsed
                .reason
                .as_deref()
                .and_then(payloads::decode_end_reason);
        }
        if !state_snapshot {
            observation.task = sanitize_user_prompt(parsed.prompt.as_deref());
            observation.prompt = SanitizedPrompt::new(parsed.prompt.as_deref());
        }
        observation.launch.model = parsed.model.clone();
        observation.launch.effort = parsed.effort;
        let context_window = parsed
            .context_window
            .or_else(|| context_window_for(parsed.model.as_deref()));
        let context_capacity = parsed
            .context_window
            .and(parsed.context_capacity)
            .filter(|capacity| *capacity > 0);
        let call = CallSplit::new(
            parsed.input_tokens,
            parsed.cache_write_input_tokens,
            parsed.cache_read_input_tokens,
            parsed.output_tokens,
        );
        if let Some(call) = call {
            observation.usage = AgentUsageSummary::from_reading(ContextReading::from_call(
                call,
                Timestamp::UNIX_EPOCH,
            ))
            .with_context_window(context_window);
        } else if event_name == "session_compacted" && !errored {
            observation.usage = AgentUsageSummary::cleared().with_context_window(context_window);
        } else {
            observation.usage.context_window = context_window;
        }
        observation.usage.context_capacity = context_capacity;
        decoded.set_final_message(if matches!(event_name, "session_idle" | "session_error") {
            observation.agent_id.as_ref().and_then(|session_id| {
                let path = observation
                    .transcript_path
                    .as_deref()
                    .map(Path::new)
                    .filter(|path| path.is_file())
                    .map(Path::to_path_buf)
                    .or_else(|| database::files(login_env).into_iter().next())?;
                transcript::last_assistant_message(&path, session_id)
            })
        } else {
            None
        });
        decoded.attach_lifecycle(observation);
        Ok(decoded)
    }
}

impl crate::agents::capabilities::InstallationCapability for OpencodeAdapter {
    fn managed_integration(&self) -> Option<&'static dyn super::ManagedIntegration> {
        Some(&OpencodeManagedIntegration)
    }
}

fn install_blocker_at(path: &Path) -> Option<String> {
    let agent = crate::agents::find_definition("opencode")?;
    super::version::check_launch_version_floor(agent, path)
        .err()
        .map(|error| error.to_string())
}

struct OpencodeManagedIntegration;

impl super::ManagedIntegration for OpencodeManagedIntegration {
    fn install(
        &self,
        env: &BTreeMap<String, String>,
        _options: crate::agents::HookInstallOptions,
    ) -> Result<super::HookInstallReport> {
        if let Some(reason) = self.install_blocker(env) {
            return Err(AgentErr::Install {
                agent: "opencode",
                reason,
            });
        }
        let files = OpencodeBundle::resolve()?.preflight()?;
        for file in &files {
            if file.candidate.is_empty() {
                std::fs::remove_file(&file.path).map_err(|source| AgentErr::InstallIo {
                    agent: "opencode",
                    path: file.path.clone(),
                    source,
                })?;
            } else if file.original.as_deref() != Some(file.candidate.as_str()) {
                crate::agents::provider_file::write_bytes(&file.path, file.candidate.as_bytes())?;
            }
        }
        Ok(super::HookInstallReport {
            plugin_dir: None,
            agent: "opencode",
            files: files
                .into_iter()
                .map(|file| HookInstallFileReport {
                    path: file.path,
                    existed: file.existed,
                })
                .collect(),
            installed_events: opencode_event_names(),
        })
    }

    fn preview(
        &self,
        env: &BTreeMap<String, String>,
        _options: crate::agents::HookInstallOptions,
    ) -> Result<super::HookInstallPreview> {
        if let Some(reason) = self.install_blocker(env) {
            return Err(AgentErr::Install {
                agent: "opencode",
                reason,
            });
        }
        Ok(super::HookInstallPreview {
            agent: "opencode",
            files: OpencodeBundle::resolve()?.preflight()?,
            planned_events: opencode_event_names(),
            status_line_change: None,
            plugin_dir: None,
        })
    }

    fn uninstall(&self, _env: &BTreeMap<String, String>) -> Result<super::HookUninstallReport> {
        let bundle = OpencodeBundle::resolve()?;
        let mut files = Vec::new();
        for file in bundle.inspect()? {
            if !file
                .original
                .as_deref()
                .is_some_and(opencode_managed_source)
            {
                continue;
            }
            std::fs::remove_file(&file.path).map_err(|source| AgentErr::InstallIo {
                agent: "opencode",
                path: file.path.clone(),
                source,
            })?;
            files.push(HookInstallFileReport {
                path: file.path,
                existed: true,
            });
        }
        match std::fs::remove_dir(&bundle.directory) {
            Ok(()) => {}
            Err(error)
                if matches!(
                    error.kind(),
                    std::io::ErrorKind::NotFound | std::io::ErrorKind::DirectoryNotEmpty
                ) => {}
            Err(source) => {
                return Err(AgentErr::InstallIo {
                    agent: "opencode",
                    path: bundle.directory,
                    source,
                });
            }
        }
        Ok(super::HookUninstallReport {
            agent: "opencode",
            removed_events: if files.is_empty() {
                Vec::new()
            } else {
                opencode_event_names()
            },
            files,
        })
    }

    fn installed(&self, _env: &BTreeMap<String, String>) -> bool {
        OpencodeBundle::resolve().is_ok_and(|bundle| bundle.installed())
    }

    fn outdated_files(
        &self,
        _env: &BTreeMap<String, String>,
        _options: crate::agents::HookInstallOptions,
    ) -> Vec<PathBuf> {
        OpencodeBundle::resolve().map_or_else(|_| Vec::new(), |bundle| bundle.outdated_files())
    }

    fn managed_artifacts_present(&self, _env: &BTreeMap<String, String>) -> bool {
        OpencodeBundle::resolve().is_ok_and(|bundle| bundle.managed_artifacts_present())
    }

    fn wiring_input_paths(
        &self,
        _descriptor: &AgentSpec,
        _env: &BTreeMap<String, String>,
    ) -> Vec<PathBuf> {
        OpencodeBundle::resolve()
            .map(|bundle| bundle.wiring_input_paths())
            .unwrap_or_default()
    }

    fn install_blocker(&self, _login_env: &BTreeMap<String, String>) -> Option<String> {
        install_blocker_at(&crate::agents::locate_binary(&OPENCODE_DESCRIPTOR)?)
    }
}

struct OpencodeBundle {
    directory: PathBuf,
    legacy: Option<PathBuf>,
}

impl OpencodeBundle {
    fn outdated_files(&self) -> Vec<PathBuf> {
        if !self.managed_artifacts_present() {
            return Vec::new();
        }
        self.preflight()
            .unwrap_or_default()
            .into_iter()
            .filter(|file| file.original.as_deref() != Some(file.candidate.as_str()))
            .map(|file| file.path)
            .collect()
    }

    fn resolve() -> Result<Self> {
        if let Some(raw) =
            crate::utils::env::var_os("RIMZ_OPENCODE_PLUGIN").filter(|value| !value.is_empty())
        {
            return Ok(Self {
                directory: PathBuf::from(raw),
                legacy: None,
            });
        }
        let home = opencode_config_home(
            crate::utils::env::var_os("XDG_CONFIG_HOME").as_deref(),
            crate::utils::env::var_os("HOME").as_deref(),
        )
        .ok_or_else(|| AgentErr::Install {
            agent: "opencode",
            reason: "$HOME is not set; cannot resolve ~/.config/opencode/plugins/rimz".into(),
        })?;
        Ok(Self {
            directory: home.join("plugins/rimz"),
            legacy: Some(home.join("plugin/rimz.ts")),
        })
    }

    fn check_directory(&self) -> Result<()> {
        match std::fs::symlink_metadata(&self.directory) {
            Ok(metadata) if !metadata.is_dir() => Err(AgentErr::Install {
                agent: "opencode",
                reason: format!(
                    "{} must be a real directory, not a symlink or file",
                    self.directory.display()
                ),
            }),
            Ok(_) => Ok(()),
            Err(source) if source.kind() == std::io::ErrorKind::NotFound => Ok(()),
            Err(source) => Err(AgentErr::InstallIo {
                agent: "opencode",
                path: self.directory.clone(),
                source,
            }),
        }
    }

    fn inspect(&self) -> Result<Vec<HookInstallFilePreview>> {
        self.check_directory()?;
        let mut files = Vec::new();
        for (name, source) in [("index.ts", PLUGIN_SOURCE), ("tui.ts", TUI_SOURCE)] {
            let path = self.directory.join(name);
            let original = read_opencode_source(&path)?;
            files.push(HookInstallFilePreview {
                path,
                existed: original.is_some(),
                original,
                candidate: source.into(),
            });
        }
        if let Some(path) = &self.legacy
            && let Some(original) = read_opencode_source(path)?
        {
            files.push(HookInstallFilePreview {
                path: path.clone(),
                original: Some(original),
                existed: true,
                candidate: String::new(),
            });
        }
        Ok(files)
    }

    fn preflight(&self) -> Result<Vec<HookInstallFilePreview>> {
        let files = self.inspect()?;
        for file in &files {
            if file
                .original
                .as_deref()
                .is_some_and(|text| !opencode_managed_source(text))
            {
                return Err(AgentErr::Install {
                    agent: "opencode",
                    reason: format!(
                        "refusing an unmarked user plugin at {}; move it aside or remove it to let RimZ manage this file",
                        file.path.display()
                    ),
                });
            }
        }
        Ok(files)
    }

    fn installed(&self) -> bool {
        self.inspect().is_ok_and(|files| {
            files.len() == 2
                && files.iter().all(|file| {
                    file.original
                        .as_deref()
                        .is_some_and(opencode_managed_source)
                })
        })
    }

    fn managed_artifacts_present(&self) -> bool {
        let bundle_owned = self.check_directory().is_ok()
            && ["index.ts", "tui.ts"].iter().any(|name| {
                read_opencode_source(&self.directory.join(name))
                    .is_ok_and(|text| text.as_deref().is_some_and(opencode_managed_source))
            });
        bundle_owned
            || self.legacy.as_ref().is_some_and(|path| {
                read_opencode_source(path)
                    .is_ok_and(|text| text.as_deref().is_some_and(opencode_managed_source))
            })
    }

    fn wiring_input_paths(self) -> Vec<PathBuf> {
        let mut paths = vec![
            self.directory.join("index.ts"),
            self.directory.join("tui.ts"),
        ];
        paths.extend(self.legacy);
        paths.push(self.directory);
        paths
    }
}

fn read_opencode_source(path: &Path) -> Result<Option<String>> {
    match std::fs::symlink_metadata(path) {
        Ok(metadata) if !metadata.is_file() => {
            return Err(AgentErr::Install {
                agent: "opencode",
                reason: format!(
                    "{} must be a real file, not a symlink or directory; move it aside",
                    path.display()
                ),
            });
        }
        Ok(_) => {}
        Err(source) if source.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        Err(source) => {
            return Err(AgentErr::InstallIo {
                agent: "opencode",
                path: path.to_owned(),
                source,
            });
        }
    }
    read_optional_file("opencode", path)
}

fn opencode_managed_source(text: &str) -> bool {
    text.lines()
        .next()
        .is_some_and(|line| line.contains(RIMZ_MANAGED_MARKER))
}

fn opencode_event_names() -> Vec<String> {
    OPENCODE_HOOKS
        .iter()
        .map(|hook| hook.event.to_owned())
        .collect()
}

impl crate::agents::capabilities::TranscriptCapability for OpencodeAdapter {
    fn read_transcript_messages(
        &self,
        path: &Path,
        session_id: Option<&AgentSessionId>,
    ) -> std::io::Result<Vec<crate::agents::TranscriptMessage>> {
        transcript::read_messages(path, session_id)
    }

    fn transcript_position(
        &self,
        path: &Path,
        session_id: Option<&AgentSessionId>,
    ) -> Option<crate::agents::TranscriptPosition> {
        transcript::position(path, session_id)
    }

    fn read_assistant_transcript_page(
        &self,
        path: &Path,
        session_id: Option<&AgentSessionId>,
        position: crate::agents::TranscriptPosition,
    ) -> Option<crate::agents::TranscriptPage> {
        transcript::read_assistant_page(path, session_id, position)
    }
}

impl crate::agents::capabilities::ContextCapability for OpencodeAdapter {
    // OpenCode v2.2.5's default ceiling (`calculateCeiling` with no buffer configured).
    fn native_compaction(
        &self,
        _configured: Option<u64>,
        window: u64,
        capacity: Option<u64>,
        _limits: Option<&crate::agents::context::ModelContextLimits>,
    ) -> Option<crate::agents::registry::NativeCompaction> {
        let buffer = (u128::from(window) * 15 / 100) as u64;
        let reserve = if window >= 32_000 { 16_000 } else { 0 };
        Some(crate::agents::registry::NativeCompaction {
            point: window - buffer.max(reserve),
            capacity: capacity.unwrap_or(window),
            raw_window: window,
            lowered: None,
        })
    }

    fn observe_context(&self, source: &str, payload: &Value) -> Option<super::ContextObservation> {
        let parsed: payloads::OpencodeHookPayload = decode_or_default(payload);
        if parsed.session_name.is_none()
            && parsed.model_display_name.is_none()
            && parsed.agent_version.is_none()
        {
            return None;
        }
        let context = AgentContext {
            session_name: parsed.session_name,
            model_display_name: parsed.model_display_name,
            agent_version: parsed.agent_version,
            ..AgentContext::new(source, Timestamp::now())
        };
        super::ContextObservation::new(parsed.session_id?, context)
    }
}

impl crate::agents::capabilities::AccountCapability for OpencodeAdapter {
    fn has_quota_surface(&self, sub_provider: &str) -> bool {
        crate::agents::delegated_account::Adapter::OpenCode.has_quota_surface(sub_provider)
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

impl crate::agents::capabilities::SpendingCapability for OpencodeAdapter {
    fn transcript_stat(&self, path: &Path) -> Option<crate::agents::TranscriptStat> {
        database::logical_stat(path)
    }

    fn spending_sources(
        &self,
        login_env: &BTreeMap<String, String>,
    ) -> Vec<crate::agents::spending::SpendingSource> {
        database::files(login_env)
            .into_iter()
            .map(crate::agents::spending::SpendingSource::exact)
            .collect()
    }

    fn session_transcript(
        &self,
        _session_id: &str,
        prior_path: Option<&Path>,
        login_env: &BTreeMap<String, String>,
    ) -> Option<PathBuf> {
        if let Some(path) = prior_path.filter(|path| path.is_file()) {
            return Some(path.to_path_buf());
        }
        self.transcript_files(login_env).into_iter().next()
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

/// Offline fallback window when the plugin's catalog-resolved
/// [`context_window`](payloads::OpencodeHookPayload::context_window) is absent —
/// Claude-family only. Every other model resolves through the plugin's model
/// catalog ([`index.ts`](./index.ts) or [`tui.ts`](./tui.ts)); a bare id here stays unknown.
fn context_window_for(model: Option<&str>) -> Option<u64> {
    let model = model?.trim().to_ascii_lowercase();
    if model.is_empty() {
        return None;
    }
    if model.contains("[1m]") || (model.contains("1m") && model.contains("claude")) {
        return Some(1_000_000);
    }
    if model.starts_with("claude-") || model.contains("/claude-") {
        return Some(200_000);
    }
    None
}

fn opencode_config_home(
    configured: Option<&std::ffi::OsStr>,
    home: Option<&std::ffi::OsStr>,
) -> Option<PathBuf> {
    configured
        .filter(|v| !v.is_empty())
        .map(PathBuf::from)
        .or_else(|| {
            home.filter(|v| !v.is_empty())
                .map(PathBuf::from)
                .map(|home| home.join(".config"))
        })
        .map(|home| home.join("opencode"))
}

impl crate::agents::capabilities::SessionCapability for OpencodeAdapter {
    fn is_untracked_frontend(&self, cmdline: &str) -> bool {
        let Some(args) = shlex::split(cmdline) else {
            return false;
        };
        let Some(index) = args
            .iter()
            .position(|arg| Path::new(arg).file_name() == Some(std::ffi::OsStr::new("opencode")))
        else {
            return false;
        };
        let args = &args[index + 1..];
        if args.iter().any(|arg| arg == "--standalone") {
            return false;
        }
        args.iter()
            .find(|arg| !arg.starts_with('-'))
            .is_some_and(|arg| arg == MINI_SUBCOMMAND)
    }
}

// Capabilities this agent has no behavior for; every method keeps its
// default from `agents::capabilities`.
impl crate::agents::capabilities::RuntimeControlCapability for OpencodeAdapter {}

#[cfg(test)]
mod tests;
