use super::PresetField;
use super::actions::{ActionPlan, CompactRequest, DeliverRequest};
use super::capabilities::AddedDirs;
use super::definition::{
    AgentDefinition, CodeModeSwitch, DefinitionTools, HookContextReply, LaunchSpec, PermissionMode,
};
use super::lifecycle::AskKind;
use super::skills::{HostSkills, ToolRules};

#[derive(PartialEq)]
pub enum ActionFamily {
    Deliver,
    Compact,
    InjectContext,
    Answer,
    NativeChild,
    BackgroundTask,
    LaunchSettings,
    IntegrationSetup,
    CreditRedemption,
}

impl ActionFamily {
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
        #[derive(Clone, Copy, Debug, PartialEq, Eq)]
        pub enum ActionVariant {
            $(
                $(#[$meta])*
                $variant,
            )+
        }

        impl ActionVariant {
            pub const ALL: [Self; action_variants!(@count $($variant),+)] = [
                $(Self::$variant),+
            ];

            pub const fn family(self) -> ActionFamily {
                match self {
                    $(Self::$variant => ActionFamily::$family),+
                }
            }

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
    DeliverSendNow => (Deliver, "deliver.send_now"),
    DeliverQueue => (Deliver, "deliver.queue"),
    DeliverSlashCommand => (Deliver, "deliver.slash_command"),
    DeliverInterrupt => (Deliver, "deliver.interrupt"),

    CompactPlain => (Compact, "compact.plain"),
    CompactGuided => (Compact, "compact.guided"),

    InjectPromptEnvironment => (InjectContext, "inject_context.prompt_environment"),
    InjectMidTurnNotice => (InjectContext, "inject_context.mid_turn_notice"),
    InjectDeadlineStop => (InjectContext, "inject_context.deadline_stop"),

    AnswerPermission => (Answer, "answer.permission"),
    AnswerPlanApproval => (Answer, "answer.plan_approval"),
    AnswerQuestion => (Answer, "answer.question"),

    NativeChildOpen => (NativeChild, "native_child.open"),
    NativeChildSend => (NativeChild, "native_child.send"),
    NativeChildStop => (NativeChild, "native_child.stop"),

    BackgroundTaskCancel => (BackgroundTask, "background_task.cancel"),
    BackgroundTaskInput => (BackgroundTask, "background_task.input"),

    LaunchModel => (LaunchSettings, "launch_settings.model"),
    LaunchEffort => (LaunchSettings, "launch_settings.effort"),
    LaunchNativeAutoCompactWindow => (LaunchSettings, "launch_settings.native_auto_compact_window"),
    LaunchSystemPrompt => (LaunchSettings, "launch_settings.system_prompt"),
    LaunchSystemText => (LaunchSettings, "launch_settings.system_text"),
    LaunchFast => (LaunchSettings, "launch_settings.fast"),
    LaunchCodeMode => (LaunchSettings, "launch_settings.code_mode"),
    LaunchMaxTurns => (LaunchSettings, "launch_settings.max_turns"),
    LaunchLongPromptCache => (LaunchSettings, "launch_settings.long_prompt_cache"),
    LaunchPermissionMode => (LaunchSettings, "launch_settings.permission_mode"),
    LaunchTools => (LaunchSettings, "launch_settings.tools"),
    LaunchToolRules => (LaunchSettings, "launch_settings.tool_rules"),
    LaunchHostSkills => (LaunchSettings, "launch_settings.host_skills"),
    LaunchRimzMcpServer => (LaunchSettings, "launch_settings.rimz_mcp_server"),
    LaunchAddedDirs => (LaunchSettings, "launch_settings.added_dirs"),
    LaunchNativeSandbox => (LaunchSettings, "launch_settings.native_sandbox"),
    LaunchResume => (LaunchSettings, "launch_settings.resume"),
    LaunchFork => (LaunchSettings, "launch_settings.fork"),
    LaunchSessionPicker => (LaunchSettings, "launch_settings.session_picker"),

    SetupHooks => (IntegrationSetup, "integration_setup.hooks"),

    RedeemResetCredit => (CreditRedemption, "credit_redemption.reset_credit"),
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub enum ActionSupport {
    Available,
    Unsupported(UnsupportedReason),
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub enum UnsupportedReason {
    UnverifiedFallback,
    AdapterUnsupported,
    NoRequestPath,
}

impl UnsupportedReason {
    pub const fn id(self) -> &'static str {
        match self {
            Self::UnverifiedFallback => "unverified_fallback",
            Self::AdapterUnsupported => "adapter_unsupported",
            Self::NoRequestPath => "no_request_path",
        }
    }
}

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
