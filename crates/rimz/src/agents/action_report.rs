//! Pure, typed action support report across the nine RimZ-to-agent action families.
//!
//! [`action_report`] evaluates one [`AgentDefinition`] and returns an ordered
//! `(ActionVariant, ActionSupport)` entry for every member of [`ActionVariant::ALL`].
//! Each status is derived directly from the typed planners and pure static facts that
//! production execution reads.
//!
//! # Meaning of [`ActionSupport::Available`]
//!
//! `Available` means the adapter has an implemented transport for that request, read by a
//! production path through the cited fact. It is not a guarantee about one launch or turn:
//! per-launch conditions (such as an agent file written only on certain launches, or a
//! model carried by a session step) and runtime eligibility (such as smart-compaction
//! participation or hook install state) are not graded here.
//!
//! # Purity and reporting-only contract
//!
//! [`action_report`] is total and pure: it reads only static recipes and argument-free
//! typed facts on the [`AgentDefinition`] it receives, never resolves a kind through the
//! registry, performs no I/O, reads no environment or store, and executes no capability
//! (`configure_launch_settings`, reset-credit redeemers, `preview_hook_install`, and
//! `session_step` are never invoked).
//!
//! This report is for reporting and verification only. Runtime execution decisions must
//! read the underlying typed planners and facts directly rather than branching on
//! [`action_report`].

use super::PresetField;
use super::actions::{ActionPlan, CompactRequest, DeliverRequest};
use super::capabilities::AddedDirs;
use super::definition::{
    AgentDefinition, CodeModeSwitch, DefinitionTools, HookContextReply, LaunchSpec, PermissionMode,
};
use super::lifecycle::AskKind;
use super::skills::{HostSkills, ToolRules};

/// The nine RimZ-to-agent action families covered by [`action_report`].
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum ActionFamily {
    /// Key-driven message, slash-command, and interrupt delivery into the pane.
    Deliver,
    /// Interactive context-compaction commands.
    Compact,
    /// Additive context injected through native hook replies.
    InjectContext,
    /// Blocking ask answers driven from outside the agent's pane.
    Answer,
    /// Operations targeting a provider-native child agent.
    NativeChild,
    /// Operations targeting a provider-native background task.
    BackgroundTask,
    /// Launch-time tuning, prompt, tool, skill, sandbox, and conversation switches.
    LaunchSettings,
    /// Managed RimZ hook integration setup (install, preview, and uninstall).
    IntegrationSetup,
    /// Provider-owned reset-credit redemption.
    CreditRedemption,
}

impl ActionFamily {
    /// All nine action families in specification order.
    pub const ALL: [Self; 9] = [
        Self::Deliver,
        Self::Compact,
        Self::InjectContext,
        Self::Answer,
        Self::NativeChild,
        Self::BackgroundTask,
        Self::LaunchSettings,
        Self::IntegrationSetup,
        Self::CreditRedemption,
    ];

    /// Stable machine identifier for this family.
    pub const fn id(self) -> &'static str {
        match self {
            Self::Deliver => "deliver",
            Self::Compact => "compact",
            Self::InjectContext => "inject_context",
            Self::Answer => "answer",
            Self::NativeChild => "native_child",
            Self::BackgroundTask => "background_task",
            Self::LaunchSettings => "launch_settings",
            Self::IntegrationSetup => "integration_setup",
            Self::CreditRedemption => "credit_redemption",
        }
    }
}

macro_rules! action_variants {
    ($($(#[$meta:meta])* $variant:ident => ($family:ident, $id:literal)),+ $(,)?) => {
        /// Every action variant evaluated by [`action_report`].
        ///
        /// Each variant names the typed planner or fact that [`action_report`] reads.
        #[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
        pub enum ActionVariant {
            $(
                $(#[$meta])*
                $variant,
            )+
        }

        impl ActionVariant {
            /// Every action variant, once each, in canonical family and variant order.
            pub const ALL: [Self; action_variants!(@count $($variant),+)] = [
                $(Self::$variant),+
            ];

            /// The [`ActionFamily`] this variant belongs to.
            pub const fn family(self) -> ActionFamily {
                match self {
                    $(Self::$variant => ActionFamily::$family),+
                }
            }

            /// Stable dotted machine identifier (`<family>.<variant>`).
            pub const fn id(self) -> &'static str {
                match self {
                    $(Self::$variant => $id),+
                }
            }
        }
    };
    (@count $($variant:ident),+ $(,)?) => {
        <[()]>::len(&[$(action_variants!(@unit $variant)),+])
    };
    (@unit $variant:ident) => {
        ()
    };
}

action_variants! {
    /// Verified key recipe for `DeliverRequest::SendNow`, read from
    /// `AgentDefinition::plan_deliver(DeliverRequest::SendNow)`.
    DeliverSendNow => (Deliver, "deliver.send_now"),
    /// Verified key recipe for `DeliverRequest::Queue`, read from
    /// `AgentDefinition::plan_deliver(DeliverRequest::Queue)`.
    DeliverQueue => (Deliver, "deliver.queue"),
    /// Verified key recipe for `DeliverRequest::SlashCommand`, read from
    /// `AgentDefinition::plan_deliver(DeliverRequest::SlashCommand)`.
    DeliverSlashCommand => (Deliver, "deliver.slash_command"),
    /// Verified key recipe for `DeliverRequest::Interrupt`, read from
    /// `AgentDefinition::plan_deliver(DeliverRequest::Interrupt)`.
    DeliverInterrupt => (Deliver, "deliver.interrupt"),

    /// Plain manual compaction recipe, read from
    /// `AgentDefinition::plan_compact(CompactRequest::Plain)`.
    CompactPlain => (Compact, "compact.plain"),
    /// Guided manual compaction recipe, read from
    /// `AgentDefinition::plan_compact(CompactRequest::Guided)`.
    CompactGuided => (Compact, "compact.guided"),

    /// Prompt-submit environment block injection, read from
    /// `spec().capabilities.prompt_context`.
    InjectPromptEnvironment => (InjectContext, "inject_context.prompt_environment"),
    /// Mid-turn notice injection (deadline warnings and smart-compaction reminders),
    /// read from `spec().capabilities.hook_context.is_some()`.
    InjectMidTurnNotice => (InjectContext, "inject_context.mid_turn_notice"),
    /// Deadline stop rung carried inside a hook reply, read from
    /// `spec().capabilities.hook_context.is_some_and(HookContextReply::carries_stop)`.
    /// Unsupported means the hook reply does not carry the stop; the host still stops the run.
    InjectDeadlineStop => (InjectContext, "inject_context.deadline_stop"),

    /// Answering a blocking permission ask from outside the pane, read from
    /// `answer_actions().supports(AskKind::Permission)`.
    AnswerPermission => (Answer, "answer.permission"),
    /// Answering a blocking plan-approval ask from outside the pane, read from
    /// `answer_actions().supports(AskKind::PlanApproval)`.
    AnswerPlanApproval => (Answer, "answer.plan_approval"),
    /// Answering a blocking questionnaire ask from outside the pane, read from
    /// `answer_actions().supports(AskKind::Question)`.
    AnswerQuestion => (Answer, "answer.question"),

    /// Opening a provider-native child agent. RimZ has no request path for any adapter.
    NativeChildOpen => (NativeChild, "native_child.open"),
    /// Sending input to a provider-native child agent. RimZ has no request path for any adapter.
    NativeChildSend => (NativeChild, "native_child.send"),
    /// Stopping a provider-native child agent. RimZ has no request path for any adapter.
    NativeChildStop => (NativeChild, "native_child.stop"),

    /// Cancelling a provider-native background task. RimZ has no request path for any adapter.
    BackgroundTaskCancel => (BackgroundTask, "background_task.cancel"),
    /// Sending input to a provider-native background task. RimZ has no request path for any
    /// adapter.
    BackgroundTaskInput => (BackgroundTask, "background_task.input"),

    /// Model selection at launch (argv or session step), read from
    /// `spec().launch.supports_preset(PresetField::Model)`.
    LaunchModel => (LaunchSettings, "launch_settings.model"),
    /// Effort selection at launch (argv or session step), read from
    /// `spec().launch.supports_preset(PresetField::Effort)`.
    LaunchEffort => (LaunchSettings, "launch_settings.effort"),
    /// Provider-native auto-compaction token window switch, read from
    /// `spec().launch.supports_preset(PresetField::AutoCompact)`.
    LaunchNativeAutoCompactWindow => (LaunchSettings, "launch_settings.native_auto_compact_window"),
    /// Replacement system prompt at launch, read from `spec().launch.takes_system_prompt()` where
    /// the definition's `prompt_appends` is false: an appended prompt keeps the provider's own.
    LaunchSystemPrompt => (LaunchSettings, "launch_settings.system_prompt"),
    /// Additive system or developer text channel at launch, read from
    /// `append_system_text_channel().is_some()`.
    LaunchSystemText => (LaunchSettings, "launch_settings.system_text"),
    /// Fast mode switch at launch, read from `spec().launch.fast_args(true).is_ok()`.
    LaunchFast => (LaunchSettings, "launch_settings.fast"),
    /// Code mode switch at launch, read from
    /// `spec().launch.presets.code_mode != CodeModeSwitch::Unsupported`.
    LaunchCodeMode => (LaunchSettings, "launch_settings.code_mode"),
    /// Maximum-turns switch at launch, read from `spec().launch.max_turn_flag.is_some()`.
    LaunchMaxTurns => (LaunchSettings, "launch_settings.max_turns"),
    /// Long prompt-cache environment switch at launch, read from
    /// `spec().launch.long_cache_env.is_some()`.
    LaunchLongPromptCache => (LaunchSettings, "launch_settings.long_prompt_cache"),
    /// Setting a permission posture at launch, read from whether any `PermissionMode` renders
    /// non-empty `spec().launch.permission_args(mode)` or a `spec().launch.permission_env(mode)`.
    LaunchPermissionMode => (LaunchSettings, "launch_settings.permission_mode"),
    /// Applying a definition's tools list at launch, read from whether
    /// `spec().launch.definitions.tools` is `Required`, `Optional`, or `RequiredFile`.
    LaunchTools => (LaunchSettings, "launch_settings.tools"),
    /// Translating definition tool rules into provider settings, read from whether
    /// `spec().tool_rules` is not `ToolRules::Unsupported`.
    LaunchToolRules => (LaunchSettings, "launch_settings.tool_rules"),
    /// Host-side skills list switch at launch, read from whether
    /// `spec().host_skills` is not `HostSkills::Unsupported`.
    LaunchHostSkills => (LaunchSettings, "launch_settings.host_skills"),
    /// Serving RimZ's MCP server on launch, read from `takes_mcp_servers()`.
    LaunchRimzMcpServer => (LaunchSettings, "launch_settings.rimz_mcp_server"),
    /// Passing added directories at launch, read from
    /// `added_dirs() != AddedDirs::Unsupported`.
    LaunchAddedDirs => (LaunchSettings, "launch_settings.added_dirs"),
    /// Launch-time mapping of the `sandbox` isolation level to a provider-native sandbox switch,
    /// read from `LaunchCapability::has_native_sandbox()`.
    LaunchNativeSandbox => (LaunchSettings, "launch_settings.native_sandbox"),
    /// Resuming a recorded conversation at launch, read from `supports_resume()`.
    LaunchResume => (LaunchSettings, "launch_settings.resume"),
    /// Forking a recorded conversation at launch, read from `spec().launch.fork.is_some()`.
    LaunchFork => (LaunchSettings, "launch_settings.fork"),
    /// Opening the provider's interactive session picker, read from
    /// `spec().launch.picker.is_some()`.
    LaunchSessionPicker => (LaunchSettings, "launch_settings.session_picker"),

    /// Managed hook install, preview, and uninstall, read from
    /// `managed_integration().is_some()`.
    SetupHooks => (IntegrationSetup, "integration_setup.hooks"),

    /// Provider-owned reset-credit redemption, read from `reset_credit_redeemer().is_some()`.
    RedeemResetCredit => (CreditRedemption, "credit_redemption.reset_credit"),
}

/// Whether one [`ActionVariant`] has an implemented transport on an [`AgentDefinition`].
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum ActionSupport {
    /// The adapter has a verified or typed transport for this action variant.
    Available,
    /// The action variant is not available, with the typed reason why.
    Unsupported(UnsupportedReason),
}

impl ActionSupport {
    /// Whether this entry is [`Self::Available`].
    pub const fn is_available(self) -> bool {
        matches!(self, Self::Available)
    }
}

/// Why an [`ActionVariant`] is reported as [`ActionSupport::Unsupported`].
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum UnsupportedReason {
    /// RimZ still executes a default key sequence, but it has not been verified against this
    /// agent.
    UnverifiedFallback,
    /// The adapter's typed fact reports no recipe, channel, switch, or implementation.
    AdapterUnsupported,
    /// RimZ has no request path for this variant on any adapter.
    NoRequestPath,
}

impl UnsupportedReason {
    /// Stable machine identifier for this reason.
    pub const fn id(self) -> &'static str {
        match self {
            Self::UnverifiedFallback => "unverified_fallback",
            Self::AdapterUnsupported => "adapter_unsupported",
            Self::NoRequestPath => "no_request_path",
        }
    }
}

/// Compute the pure action support report for `definition`, one entry per
/// [`ActionVariant::ALL`] member in order.
pub fn action_report(definition: &AgentDefinition) -> Vec<(ActionVariant, ActionSupport)> {
    ActionVariant::ALL
        .into_iter()
        .map(|variant| (variant, variant_support(definition, variant)))
        .collect()
}

fn variant_support(definition: &AgentDefinition, variant: ActionVariant) -> ActionSupport {
    let spec = definition.spec();
    match variant {
        ActionVariant::DeliverSendNow => {
            support_from_plan(definition.plan_deliver(DeliverRequest::SendNow))
        }
        ActionVariant::DeliverQueue => {
            support_from_plan(definition.plan_deliver(DeliverRequest::Queue))
        }
        ActionVariant::DeliverSlashCommand => {
            support_from_plan(definition.plan_deliver(DeliverRequest::SlashCommand))
        }
        ActionVariant::DeliverInterrupt => {
            support_from_plan(definition.plan_deliver(DeliverRequest::Interrupt))
        }
        ActionVariant::CompactPlain => {
            support_from_plan(definition.plan_compact(CompactRequest::Plain))
        }
        ActionVariant::CompactGuided => {
            support_from_plan(definition.plan_compact(CompactRequest::Guided))
        }
        ActionVariant::InjectPromptEnvironment => {
            support_from_bool(spec.capabilities.prompt_context)
        }
        ActionVariant::InjectMidTurnNotice => {
            support_from_bool(spec.capabilities.hook_context.is_some())
        }
        ActionVariant::InjectDeadlineStop => support_from_bool(
            spec.capabilities
                .hook_context
                .is_some_and(HookContextReply::carries_stop),
        ),
        ActionVariant::AnswerPermission => {
            support_from_bool(definition.answer_actions().supports(AskKind::Permission))
        }
        ActionVariant::AnswerPlanApproval => {
            support_from_bool(definition.answer_actions().supports(AskKind::PlanApproval))
        }
        ActionVariant::AnswerQuestion => {
            support_from_bool(definition.answer_actions().supports(AskKind::Question))
        }
        ActionVariant::NativeChildOpen
        | ActionVariant::NativeChildSend
        | ActionVariant::NativeChildStop
        | ActionVariant::BackgroundTaskCancel
        | ActionVariant::BackgroundTaskInput => {
            ActionSupport::Unsupported(UnsupportedReason::NoRequestPath)
        }
        ActionVariant::LaunchModel => {
            support_from_bool(spec.launch.supports_preset(PresetField::Model))
        }
        ActionVariant::LaunchEffort => {
            support_from_bool(spec.launch.supports_preset(PresetField::Effort))
        }
        ActionVariant::LaunchNativeAutoCompactWindow => {
            support_from_bool(spec.launch.supports_preset(PresetField::AutoCompact))
        }
        ActionVariant::LaunchSystemPrompt => support_from_bool(
            spec.launch.takes_system_prompt() && !spec.launch.definitions.prompt_appends,
        ),
        ActionVariant::LaunchSystemText => {
            support_from_bool(definition.append_system_text_channel().is_some())
        }
        ActionVariant::LaunchFast => support_from_bool(spec.launch.fast_args(true).is_ok()),
        ActionVariant::LaunchCodeMode => support_from_bool(match spec.launch.presets.code_mode {
            CodeModeSwitch::Supported { .. }
            | CodeModeSwitch::Args { .. }
            | CodeModeSwitch::Config { .. } => true,
            CodeModeSwitch::Unsupported => false,
        }),
        ActionVariant::LaunchMaxTurns => support_from_bool(spec.launch.max_turn_flag.is_some()),
        ActionVariant::LaunchLongPromptCache => {
            support_from_bool(spec.launch.long_cache_env.is_some())
        }
        ActionVariant::LaunchPermissionMode => {
            support_from_bool(supports_permission_mode(spec.launch))
        }
        ActionVariant::LaunchTools => support_from_bool(match spec.launch.definitions.tools {
            DefinitionTools::Required(_)
            | DefinitionTools::Optional(_)
            | DefinitionTools::RequiredFile(_) => true,
            DefinitionTools::Unsupported | DefinitionTools::Ignored => false,
        }),
        ActionVariant::LaunchToolRules => support_from_bool(match spec.tool_rules {
            ToolRules::Settings { .. } => true,
            ToolRules::Unsupported => false,
        }),
        ActionVariant::LaunchHostSkills => support_from_bool(match spec.host_skills {
            HostSkills::Switch { .. } => true,
            HostSkills::Unsupported => false,
        }),
        ActionVariant::LaunchRimzMcpServer => support_from_bool(definition.takes_mcp_servers()),
        ActionVariant::LaunchAddedDirs => support_from_bool(match definition.added_dirs() {
            AddedDirs::FileAccess { .. } | AddedDirs::Workspace => true,
            AddedDirs::Unsupported => false,
        }),
        ActionVariant::LaunchNativeSandbox => support_from_bool(definition.has_native_sandbox()),
        ActionVariant::LaunchResume => support_from_bool(definition.supports_resume()),
        ActionVariant::LaunchFork => support_from_bool(spec.launch.fork.is_some()),
        ActionVariant::LaunchSessionPicker => support_from_bool(spec.launch.picker.is_some()),
        ActionVariant::SetupHooks => support_from_bool(definition.managed_integration().is_some()),
        ActionVariant::RedeemResetCredit => {
            support_from_bool(definition.reset_credit_redeemer().is_some())
        }
    }
}

fn support_from_plan<R>(plan: ActionPlan<R>) -> ActionSupport {
    match plan {
        ActionPlan::Available(_) => ActionSupport::Available,
        ActionPlan::UnverifiedFallback(_) => {
            ActionSupport::Unsupported(UnsupportedReason::UnverifiedFallback)
        }
        ActionPlan::Unsupported => {
            ActionSupport::Unsupported(UnsupportedReason::AdapterUnsupported)
        }
    }
}

fn support_from_bool(available: bool) -> ActionSupport {
    if available {
        ActionSupport::Available
    } else {
        ActionSupport::Unsupported(UnsupportedReason::AdapterUnsupported)
    }
}

fn supports_permission_mode(launch: LaunchSpec) -> bool {
    [
        PermissionMode::Auto,
        PermissionMode::AutoApprove,
        PermissionMode::Ask,
        PermissionMode::Yolo,
        PermissionMode::Plan,
    ]
    .into_iter()
    .any(|mode| !launch.permission_args(mode).is_empty() || launch.permission_env(mode).is_some())
}
