//! Composed identity and workflow capabilities for one agent integration.
//!
//! One `const` [`AgentSpec`] per private adapter directory; the registry
//! composes it with selected workflow capability objects in an
//! [`AgentDefinition`]. Immutable identity, presentation, process, and launch
//! facts live here. Native parsing and provider mechanics stay in capability
//! implementations behind the adapters boundary.

use std::path::Path;

use serde::{Deserialize, Serialize};
use serde_json::Value;
use sha2::{Digest, Sha256};

use super::lifecycle::{AskKind, LifecycleSignalKind, ToolEffect};
use super::{LaunchPreset, PresetArgMatcher, PresetErr, PresetField};
use crate::pane::keys::KeyStep;

#[cfg(unix)]
const HOOK_ENV_RESTORED: &str = "RIMZ_HOOK_ENV_RESTORED";

/// Resolve a scrubbed hook's owner environment before any RimZ paths are read.
/// Only built-ins can declare this process contract; loading process plugins
/// would itself resolve the RimZ home before the environment is restored.
#[cfg(unix)]
pub fn hook_owner_env(source: &str) -> std::io::Result<Option<Vec<(String, String)>>> {
    let Some(definition) = super::registry::BUILTINS.iter().find(|definition| {
        definition.spec().kind == source || definition.spec().aliases.contains(&source)
    }) else {
        return Ok(None);
    };
    hook_owner_env_with(
        definition.core,
        crate::utils::env::var("RIMZ_AGENT_PID").ok().as_deref(),
        crate::utils::env::var_os(HOOK_ENV_RESTORED).is_some(),
        crate::proc::comm,
        crate::proc::environ,
    )
}

#[cfg(unix)]
fn hook_owner_env_with(
    hook: &dyn super::capabilities::HookCapability,
    owner_pid: Option<&str>,
    restored: bool,
    mut comm: impl FnMut(u32) -> Option<String>,
    environ: impl FnOnce(u32) -> Option<Vec<(String, String)>>,
) -> std::io::Result<Option<Vec<(String, String)>>> {
    if hook.hook_inherits_env() || restored {
        return Ok(None);
    }
    let raw_pid = owner_pid.ok_or_else(|| {
        std::io::Error::new(std::io::ErrorKind::InvalidInput, "missing RIMZ_AGENT_PID")
    })?;
    let pid = raw_pid
        .parse::<u32>()
        .ok()
        .filter(|pid| *pid > 1)
        .ok_or_else(|| {
            std::io::Error::new(std::io::ErrorKind::InvalidInput, "invalid RIMZ_AGENT_PID")
        })?;
    if !comm(pid).is_some_and(|name| hook.spec().runs_as(&name)) {
        return Err(std::io::Error::new(
            std::io::ErrorKind::PermissionDenied,
            "hook owner process does not match the source",
        ));
    }
    let mut env = environ(pid).ok_or_else(|| {
        std::io::Error::new(
            std::io::ErrorKind::PermissionDenied,
            "unreadable hook owner environment",
        )
    })?;
    if !comm(pid).is_some_and(|name| hook.spec().runs_as(&name)) {
        return Err(std::io::Error::new(
            std::io::ErrorKind::PermissionDenied,
            "hook owner process changed while reading its environment",
        ));
    }
    env.retain(|(key, _)| key != "RIMZ_AGENT_PID" && key != HOOK_ENV_RESTORED);
    env.push(("RIMZ_AGENT_PID".to_owned(), raw_pid.to_owned()));
    env.push((HOOK_ENV_RESTORED.to_owned(), "1".to_owned()));
    Ok(Some(env))
}

fn context_owner_start_with(
    spec: &AgentSpec,
    owner_pid: Option<&str>,
    mut comm: impl FnMut(u32) -> Option<String>,
    process_start: impl FnOnce(u32) -> Option<jiff::Timestamp>,
) -> Option<jiff::Timestamp> {
    let pid = owner_pid?.parse::<u32>().ok().filter(|pid| *pid > 1)?;
    if !comm(pid).is_some_and(|name| spec.runs_as(&name)) {
        return None;
    }
    let started_at = process_start(pid)?;
    comm(pid)
        .is_some_and(|name| spec.runs_as(&name))
        .then_some(started_at)
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum PermissionMode {
    Auto,
    #[serde(rename = "auto-approve")]
    AutoApprove,
    Ask,
    Yolo,
    Plan,
}

impl PermissionMode {
    pub(crate) const fn rank(self) -> u8 {
        match self {
            Self::Plan => 0,
            Self::Ask => 1,
            Self::Auto => 2,
            Self::AutoApprove => 3,
            Self::Yolo => 4,
        }
    }
}

impl std::str::FromStr for PermissionMode {
    type Err = String;

    fn from_str(raw: &str) -> Result<Self, Self::Err> {
        match raw {
            "auto" => Ok(Self::Auto),
            "auto-approve" => Ok(Self::AutoApprove),
            "ask" => Ok(Self::Ask),
            "yolo" => Ok(Self::Yolo),
            "plan" => Ok(Self::Plan),
            _ => Err(format!(
                "unknown permission mode `{raw}`; expected auto, auto-approve, ask, plan, or yolo"
            )),
        }
    }
}

impl std::fmt::Display for PermissionMode {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(match self {
            Self::Auto => "auto",
            Self::AutoApprove => "auto-approve",
            Self::Ask => "ask",
            Self::Yolo => "yolo",
            Self::Plan => "plan",
        })
    }
}

/// Downgrade-safe durable wire codec for `Option<PermissionMode>` fields named `mode`.
///
/// Writes `AutoApprove` as `"mode": "auto", "auto_approve": true` so older four-mode binaries
/// still decode `agent.launched`, `agent.attached`, and `records/agents-carryover.json` as
/// `Auto` instead of dropping events to `Other` or failing unversioned carryover reads. All
/// other modes keep their exact existing wire keys with no `auto_approve` key.
pub(crate) mod durable_opt_mode {
    use super::PermissionMode;
    use serde::{Deserialize, Deserializer, Serialize, Serializer};

    #[derive(Serialize, Deserialize)]
    struct Wire {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        mode: Option<PermissionMode>,
        #[serde(default, skip_serializing_if = "std::ops::Not::not")]
        auto_approve: bool,
    }

    pub(crate) fn serialize<S: Serializer>(
        value: &Option<PermissionMode>,
        serializer: S,
    ) -> Result<S::Ok, S::Error> {
        let wire = match *value {
            Some(PermissionMode::AutoApprove) => Wire {
                mode: Some(PermissionMode::Auto),
                auto_approve: true,
            },
            mode => Wire {
                mode,
                auto_approve: false,
            },
        };
        wire.serialize(serializer)
    }

    pub(crate) fn deserialize<'de, D: Deserializer<'de>>(
        deserializer: D,
    ) -> Result<Option<PermissionMode>, D::Error> {
        let wire = Wire::deserialize(deserializer)?;
        if wire.auto_approve
            && matches!(
                wire.mode,
                None | Some(PermissionMode::Auto | PermissionMode::AutoApprove)
            )
        {
            Ok(Some(PermissionMode::AutoApprove))
        } else {
            Ok(wire.mode)
        }
    }
}

/// Downgrade-safe durable wire codec for `PermissionMode` fields named `permission_mode`.
///
/// Writes `AutoApprove` as `"permission_mode": "auto", "auto_approve": true` so older
/// four-mode binaries still decode `owned/runs/<run_id>.json` as `Auto` instead of failing
/// run listing.
pub(crate) mod durable_permission_mode {
    use super::PermissionMode;
    use serde::{Deserialize, Deserializer, Serialize, Serializer};

    #[derive(Serialize, Deserialize)]
    struct Wire {
        permission_mode: PermissionMode,
        #[serde(default, skip_serializing_if = "std::ops::Not::not")]
        auto_approve: bool,
    }

    pub(crate) fn serialize<S: Serializer>(
        value: &PermissionMode,
        serializer: S,
    ) -> Result<S::Ok, S::Error> {
        let wire = match *value {
            PermissionMode::AutoApprove => Wire {
                permission_mode: PermissionMode::Auto,
                auto_approve: true,
            },
            permission_mode => Wire {
                permission_mode,
                auto_approve: false,
            },
        };
        wire.serialize(serializer)
    }

    pub(crate) fn deserialize<'de, D: Deserializer<'de>>(
        deserializer: D,
    ) -> Result<PermissionMode, D::Error> {
        let wire = Wire::deserialize(deserializer)?;
        if wire.auto_approve
            && matches!(
                wire.permission_mode,
                PermissionMode::Auto | PermissionMode::AutoApprove
            )
        {
            Ok(PermissionMode::AutoApprove)
        } else {
            Ok(wire.permission_mode)
        }
    }
}

/// A written three-state launch switch (`fast`, `code-mode`): on, forced off, or `auto`,
/// which stops inheritance and leaves the provider's own default. "Not written" is `None`
/// around it. Reads `true`/`false`, the YAML 1.1 words (`on`, `off`, `yes`, `no`), `"auto"`,
/// and the legacy `"unset"` as `auto`; writes `true`, `false`, and `"auto"`, so absent,
/// `true`, and `false` keep the bytes a boolean had.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Toggle {
    On,
    Off,
    Auto,
}

impl Toggle {
    /// The effective value: `Some(false)` forces the provider's off switch, `None` renders
    /// nothing.
    pub fn enabled(self) -> Option<bool> {
        match self {
            Self::On => Some(true),
            Self::Off => Some(false),
            Self::Auto => None,
        }
    }
}

impl From<bool> for Toggle {
    fn from(on: bool) -> Self {
        if on { Self::On } else { Self::Off }
    }
}

impl Serialize for Toggle {
    fn serialize<S: serde::Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        match self {
            Self::On => serializer.serialize_bool(true),
            Self::Off => serializer.serialize_bool(false),
            Self::Auto => serializer.serialize_str("auto"),
        }
    }
}

impl<'de> Deserialize<'de> for Toggle {
    fn deserialize<D: serde::Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        struct Visitor;
        impl serde::de::Visitor<'_> for Visitor {
            type Value = Toggle;

            fn expecting(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
                f.write_str("`auto`, `on`, `off`, `true`, or `false`")
            }

            fn visit_bool<E: serde::de::Error>(self, on: bool) -> Result<Toggle, E> {
                Ok(on.into())
            }

            fn visit_str<E: serde::de::Error>(self, raw: &str) -> Result<Toggle, E> {
                match raw.to_ascii_lowercase().as_str() {
                    "on" | "true" | "yes" | "y" => Ok(Toggle::On),
                    "off" | "false" | "no" | "n" => Ok(Toggle::Off),
                    "auto" | "unset" => Ok(Toggle::Auto),
                    _ => Err(E::invalid_value(serde::de::Unexpected::Str(raw), &self)),
                }
            }
        }
        deserializer.deserialize_any(Visitor)
    }
}

/// A launch setting omitted because the final provider cannot apply it to this launch.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum SkippedPresetField {
    AutoCompact(String),
    Effort {
        value: String,
        reason: Option<&'static str>,
    },
    /// Effort on a model session-step kind launched without a model.
    EffortNeedsModel(String),
    /// Effort on a model session-step kind resumed without a model switch.
    EffortNeedsModelSwitch(String),
    /// `max` on a kind whose effort list lacks it, launched at the model's highest level.
    EffortLowered {
        value: String,
        level: &'static str,
    },
    /// The provider's fast alternative, when it has one.
    Fast {
        alternative: Option<&'static str>,
    },
    /// Off on a provider that can hold a saved fast mode no launch switch forces out.
    FastOff {
        fix: &'static str,
    },
    CodeMode,
}

/// Static launch shapes shared by built-in and process-plugin adapters.
#[derive(Clone, Copy, Debug)]
pub struct LaunchSpec {
    pub(super) definitions: DefinitionSpec,
    pub program: Option<&'static str>,
    pub fixed_args: &'static [&'static str],
    pub prompt: PromptStyle,
    pub resume: Option<SessionCommand>,
    /// How the resume command takes a prompt the provider submits once the resumed session is
    /// attached; `None` for a resume that takes none.
    pub resume_prompt: PromptStyle,
    pub picker: Option<&'static [&'static str]>,
    pub fork: Option<SessionCommand>,
    pub restores_session_model: bool,
    pub model_session_step: bool,
    /// Value flags that require an explicit model.
    pub model_dependent_flags: &'static [&'static str],
    pub permission: LaunchPermissionArgs,
    pub max_turn_flag: Option<&'static str>,
    /// The provider runs built-in auto-compaction at an unconfigurable threshold, so RimZ does
    /// not layer a second mid-turn `auto-compact` ceiling when `presets.auto_compact` is `None`.
    pub(super) native_auto_compact: bool,
    pub presets: PresetMatchers,
    /// Provider env pair requesting long prompt-cache retention for a keep-warm launch.
    pub long_cache_env: Option<(&'static str, &'static str)>,
    /// CLI flags that switch off the provider's session persistence.
    pub no_session_flags: &'static [&'static str],
}

const CANONICAL_EFFORT_SCALE: &[&str] = &[
    "none", "minimal", "low", "medium", "high", "xhigh", "max", "ultra",
];

impl LaunchSpec {
    pub const EMPTY: Self = Self {
        definitions: DefinitionSpec::EMPTY,
        program: None,
        fixed_args: &[],
        prompt: PromptStyle::None,
        resume: None,
        resume_prompt: PromptStyle::None,
        picker: None,
        fork: None,
        restores_session_model: false,
        model_session_step: false,
        model_dependent_flags: &[],
        permission: LaunchPermissionArgs::EMPTY,
        max_turn_flag: None,
        native_auto_compact: false,
        presets: PresetMatchers::EMPTY,
        long_cache_env: None,
        no_session_flags: &[],
    };

    /// Render argv that forks a prior session under a provider-assigned new id.
    pub fn fork_command(self, session_id: &str) -> Option<Vec<String>> {
        self.fork.map(|command| command.render(session_id))
    }

    /// Render extra launch argv for one supervised permission posture.
    pub fn permission_args(self, mode: PermissionMode) -> Vec<String> {
        let args = match self.permission.transport_mode(mode) {
            PermissionMode::Ask => self.permission.ask,
            PermissionMode::Auto | PermissionMode::AutoApprove => self.permission.auto,
            PermissionMode::Yolo => self.permission.yolo,
            PermissionMode::Plan => self.permission.plan,
        };
        args.iter().map(|arg| (*arg).to_owned()).collect()
    }

    /// Render the environment pair for one supervised permission posture, if the provider carries
    /// permission mode through its launch environment rather than CLI argv.
    pub(crate) fn permission_env(
        self,
        mode: PermissionMode,
    ) -> Option<(&'static str, &'static str)> {
        let env = self.permission.env?;
        env.value(self.permission.transport_mode(mode))
            .map(|value| (env.key, value))
    }

    /// Optional adapter-declared reason why a typed preset field cannot be set per launch.
    pub(crate) fn unsupported_preset_reason(self, field: PresetField) -> Option<&'static str> {
        match field {
            PresetField::Model => self.presets.model_unsupported_reason,
            PresetField::Effort => self.presets.effort_unsupported_reason,
            PresetField::AutoCompact | PresetField::SystemPromptFile => None,
        }
    }

    /// Settle final argv containing the requested mode's rendered vector, if any.
    /// Defaults yield to raw permission markers; one owned vector is excluded
    /// when deciding whether the recorded mode is known.
    pub fn settle_permission_mode(
        self,
        args: &mut Vec<String>,
        requested: Option<PermissionMode>,
        default: Option<PermissionMode>,
    ) -> Option<PermissionMode> {
        let rendered = requested
            .map(|mode| self.permission_args(mode))
            .unwrap_or_default();
        let owned = (!rendered.is_empty())
            .then(|| {
                args.windows(rendered.len())
                    .position(|part| part == rendered)
            })
            .flatten()
            .map(|start| start..start + rendered.len());
        let raw = args.iter().enumerate().any(|(index, arg)| {
            !owned.as_ref().is_some_and(|range| range.contains(&index))
                && (self.permission.flags.iter().any(|flag| {
                    let short = flag.len() == 2 && !flag.starts_with("--");
                    arg.strip_prefix(*flag)
                        .is_some_and(|rest| rest.is_empty() || rest.starts_with('=') || short)
                }) || self
                    .permission
                    .config_keys
                    .iter()
                    .any(|key| arg.contains(*key)))
        });
        if requested.is_none() && raw {
            return None;
        }
        let mode = self.permission.resolve_mode(requested.or(default))?;
        if requested != Some(mode) {
            if let Some(owned) = owned {
                args.drain(owned);
            }
            args.extend(self.permission_args(mode));
        }
        (!raw).then_some(mode)
    }

    /// Remove all exact rendered permission vectors, longest first.
    pub fn strip_permission_args(self, args: &mut Vec<String>) {
        let mut vectors = [
            self.permission.ask,
            self.permission.auto,
            self.permission.yolo,
            self.permission.plan,
        ];
        vectors.sort_by_key(|vector| std::cmp::Reverse(vector.len()));
        for vector in vectors.into_iter().filter(|vector| !vector.is_empty()) {
            while let Some(index) = args.windows(vector.len()).position(|part| part == vector) {
                args.drain(index..index + vector.len());
            }
        }
    }

    /// Render the native supervised-turn cap, when supported.
    pub fn max_turns_args(self, limit: u32) -> Option<Vec<String>> {
        self.max_turn_flag
            .map(|flag| vec![flag.to_owned(), limit.to_string()])
    }

    fn static_preset_matcher(self, field: PresetField) -> Option<StaticPresetMatcher> {
        match field {
            PresetField::Model => self.presets.model,
            PresetField::Effort => self.presets.effort,
            PresetField::AutoCompact => self.presets.auto_compact,
            PresetField::SystemPromptFile => self.presets.system_prompt_file,
        }
    }

    /// Describe the provider-native argv spelling rendered for a preset field.
    pub fn preset_arg_matcher(self, field: PresetField) -> Option<PresetArgMatcher> {
        let matcher = self.static_preset_matcher(field)?;
        Some(match matcher {
            StaticPresetMatcher::Flag(flags) | StaticPresetMatcher::ValueFlag { flags, .. } => {
                PresetArgMatcher::Flag(flags.iter().map(|flag| (*flag).to_owned()).collect())
            }
            StaticPresetMatcher::TextFlag(flags) => {
                PresetArgMatcher::TextFlag(flags.iter().map(|flag| (*flag).to_owned()).collect())
            }
            StaticPresetMatcher::EnvPathVar(key) => PresetArgMatcher::EnvPathVar((*key).to_owned()),
            StaticPresetMatcher::EnvConfigMember { var, member } => {
                PresetArgMatcher::EnvConfigMember {
                    var: var.to_owned(),
                    member: member.to_owned(),
                }
            }
            StaticPresetMatcher::ConfigKey { flags, key } => PresetArgMatcher::ConfigKey {
                flags: flags.iter().map(|flag| (*flag).to_owned()).collect(),
                key: key.to_owned(),
            },
            StaticPresetMatcher::AgentFile(flag) => PresetArgMatcher::AgentFile(flag.to_owned()),
        })
    }

    /// Whether the provider can receive a composed system prompt.
    pub fn takes_system_prompt(self) -> bool {
        self.preset_arg_matcher(PresetField::SystemPromptFile)
            .is_some()
    }

    /// Whether a field is applied through argv or the adapter's session step.
    pub fn supports_preset(self, field: PresetField) -> bool {
        (matches!(field, PresetField::Model | PresetField::Effort) && self.model_session_step)
            || self.preset_arg_matcher(field).is_some()
    }

    /// The provider argv that turns fast mode on or forces it off (empty for an extension,
    /// or where off has nothing to force), or the provider's alternative to on.
    pub fn fast_args(self, on: bool) -> Result<Vec<String>, &'static str> {
        let owned = |args: &[&str]| args.iter().map(|arg| (*arg).to_owned()).collect();
        match self.presets.fast {
            FastSwitch::Args { on: args, .. } if on => Ok(owned(args)),
            FastSwitch::Args { off, .. } => Ok(owned(off)),
            FastSwitch::ExtensionEnv => Ok(Vec::new()),
            FastSwitch::Unsupported { fix, .. } if on => Err(fix),
            FastSwitch::Unsupported { .. } => Ok(Vec::new()),
        }
    }

    /// Omit unsupported tuning settings, leaving model rendering strict.
    ///
    /// Settled fail-fast boundary: tuning settings a provider cannot express (sandbox, effort,
    /// auto-compact where neither the provider nor RimZ enforces a ceiling, fast, and code mode),
    /// and tool lists it cannot apply, warn and launch without that setting (OMP ignores tool
    /// lists silently). Refusals remain for an adapter's own limits (an effort outside Hermes's or
    /// Antigravity's level list, or a model on Droid; Antigravity instead warns and launches `max`
    /// at the model's highest level, and a profile-inherited effort outside a flag-switched
    /// model's catalog range clamps to that range with the same warning), for settings that define
    /// or limit the agent (a system prompt or `--max-turns`), and for invalid auto-compact counts
    /// and relative effort in definitions.
    pub(crate) fn normalize_preset(
        self,
        mut preset: LaunchPreset,
    ) -> (LaunchPreset, Vec<SkippedPresetField>) {
        let model = preset.model.clone();
        let mut skipped: Vec<_> = self
            .lower_max_effort(&mut preset, model.as_deref())
            .into_iter()
            .collect();
        if self.presets.auto_compact.is_none()
            && let Some(value) = preset.auto_compact.take()
        {
            skipped.push(SkippedPresetField::AutoCompact(value));
        }
        if !self.supports_preset(PresetField::Effort)
            && let Some(value) = preset.effort.take()
        {
            skipped.push(SkippedPresetField::Effort {
                value,
                reason: self.presets.effort_unsupported_reason,
            });
        }
        if let FastSwitch::Unsupported { fix, off_fix } = self.presets.fast {
            match preset.fast {
                Some(true) => skipped.push(SkippedPresetField::Fast {
                    alternative: (self.presets.fast != FastSwitch::NONE).then_some(fix),
                }),
                Some(false) => {
                    skipped.extend(off_fix.map(|fix| SkippedPresetField::FastOff { fix }))
                }
                None => {}
            }
            // Nothing renders either way, so the launch records fast as auto.
            preset.fast = None;
        }
        (preset, skipped)
    }

    /// Skip the effort of a catalog `model` that takes none. Only a launch's final model may
    /// drop it: a profile renders its effort for a `--model` override to keep.
    pub(crate) fn drop_refused_effort(
        self,
        preset: &mut LaunchPreset,
        model: Option<&str>,
    ) -> Option<SkippedPresetField> {
        let model = model?;
        super::tools::find_definition_model(self.definitions.models, model)
            .filter(|entry| !entry.takes_effort)?;
        preset
            .effort
            .take()
            .filter(|value| !value.is_empty())
            .map(|value| SkippedPresetField::Effort {
                value,
                reason: None,
            })
    }

    /// Model-specific effort ceiling from the catalog entry's `max_effort` or a matching
    /// `foreign_prefixes` rule, if any.
    pub(super) fn effort_ceiling(self, model: Option<&str>) -> Option<&'static str> {
        let model = model?;
        super::tools::find_definition_model(self.definitions.models, model)
            .and_then(|entry| entry.max_effort)
            .or_else(|| {
                self.definitions
                    .foreign_prefixes
                    .iter()
                    .find(|(prefix, _)| model.starts_with(prefix))
                    .map(|(_, ceiling)| *ceiling)
            })
    }

    pub(super) fn effort_range(self, model: Option<&str>) -> Option<&'static [&'static str]> {
        let Some(StaticPresetMatcher::ValueFlag { values, .. }) =
            self.static_preset_matcher(PresetField::Effort)
        else {
            return None;
        };
        let slice = match self
            .effort_ceiling(model)
            .and_then(|cap| values.iter().position(|level| *level == cap))
        {
            Some(idx) => &values[..=idx],
            None => values,
        };
        (!slice.is_empty()).then_some(slice)
    }

    pub(crate) fn clamp_effort_to_range(
        self,
        preset: &mut LaunchPreset,
        model: Option<&str>,
    ) -> Option<SkippedPresetField> {
        let range = self.effort_range(model)?;
        let current = preset.effort.as_deref()?;
        if range.contains(&current) {
            return None;
        }
        let current_rank = CANONICAL_EFFORT_SCALE
            .iter()
            .position(|level| *level == current)?;
        let target = range
            .iter()
            .copied()
            .filter_map(|level| {
                CANONICAL_EFFORT_SCALE
                    .iter()
                    .position(|known| *known == level)
                    .filter(|&rank| rank <= current_rank)
                    .map(|rank| (rank, level))
            })
            .max_by_key(|(rank, _)| *rank)
            .map_or(range[0], |(_, level)| level);
        let value = preset.effort.replace(target.to_owned())?;
        Some(SkippedPresetField::EffortLowered {
            value,
            level: target,
        })
    }

    /// What `max` effort launches as when the kind's checked effort list lacks `max`:
    /// the catalog entry's ceiling, else its foreign prefix's, else the list's highest level.
    pub(super) fn max_effort_runs_as(self, model: Option<&str>) -> Option<&'static str> {
        let Some(StaticPresetMatcher::ValueFlag { values, .. }) =
            self.static_preset_matcher(PresetField::Effort)
        else {
            return None;
        };
        if values.contains(&"max") {
            return None;
        }
        self.effort_ceiling(model)
            .or_else(|| values.last().copied())
    }

    /// Launch `max` effort at `model`'s highest level when the kind's effort list lacks
    /// `max`: the catalog entry's ceiling, else its foreign prefix's, else the list's highest
    /// level.
    fn lower_max_effort(
        self,
        preset: &mut LaunchPreset,
        model: Option<&str>,
    ) -> Option<SkippedPresetField> {
        if preset.effort.as_deref() != Some("max") {
            return None;
        }
        let level = self.max_effort_runs_as(model)?;
        let value = preset.effort.replace(level.to_owned())?;
        Some(SkippedPresetField::EffortLowered { value, level })
    }

    /// Remove every exact rendered fast switch, on and off, from launch argv.
    pub fn strip_fast_args(self, args: &mut Vec<String>) {
        let FastSwitch::Args { on, off } = self.presets.fast else {
            return;
        };
        strip_exact_args(args, on);
        strip_exact_args(args, off);
    }

    /// Take a fast switch rendered as a `--settings` flag out of launch argv, returning whether
    /// it was on or off (on before off). Plain argv fast switches stay in place.
    pub fn take_fast_settings(self, args: &mut Vec<String>) -> Option<bool> {
        let FastSwitch::Args { on, off } = self.presets.fast else {
            return None;
        };
        let settings_switch = |switch: &'static [&'static str]| -> &'static [&'static str] {
            if switch.first() == Some(&"--settings") {
                switch
            } else {
                &[]
            }
        };
        let saw_on = strip_exact_args(args, settings_switch(on));
        let saw_off = strip_exact_args(args, settings_switch(off));
        if saw_on {
            Some(true)
        } else {
            saw_off.then_some(false)
        }
    }

    fn render_preset(
        self,
        agent_kind: &'static str,
        preset: &LaunchPreset,
    ) -> Result<Vec<String>, PresetErr> {
        let values: [(PresetField, &'static str, Option<String>); 3] = [
            (
                PresetField::Model,
                "model",
                preset.model.clone().filter(|value| !value.is_empty()),
            ),
            (
                PresetField::Effort,
                "effort",
                preset.effort.clone().filter(|value| !value.is_empty()),
            ),
            (
                PresetField::AutoCompact,
                "auto-compact",
                preset
                    .auto_compact
                    .clone()
                    .filter(|value| !value.is_empty()),
            ),
        ];
        let mut argv = Vec::new();
        for (field, field_name, value) in values {
            let Some(value) = value else { continue };
            if let Some(StaticPresetMatcher::ValueFlag { values, .. }) =
                self.static_preset_matcher(field)
                && !values.contains(&value.as_str())
            {
                return Err(PresetErr::UnsupportedValue {
                    agent: agent_kind,
                    field: field_name,
                    value,
                    values,
                });
            }
            let unsupported = || PresetErr::UnsupportedField {
                agent: agent_kind,
                field: field_name,
                reason: self.unsupported_preset_reason(field),
            };
            if !self.supports_preset(field) {
                return Err(unsupported());
            }
            let Some(matcher) = self.preset_arg_matcher(field) else {
                continue;
            };
            match matcher {
                PresetArgMatcher::Flag(flags) => {
                    let flag = flags.first().ok_or_else(unsupported)?;
                    argv.extend([flag.clone(), value]);
                }
                PresetArgMatcher::ConfigKey { flags, key } => {
                    let flag = flags.first().ok_or_else(unsupported)?;
                    argv.extend([flag.clone(), format!("{key}={value}")]);
                }
                PresetArgMatcher::TextFlag(_)
                | PresetArgMatcher::EnvPathVar(_)
                | PresetArgMatcher::EnvConfigMember { .. }
                | PresetArgMatcher::AgentFile(_) => {
                    return Err(unsupported());
                }
            }
        }
        if let Some(on) = preset.fast {
            argv.extend(
                self.fast_args(on)
                    .map_err(|fix| PresetErr::UnsupportedFast {
                        agent: agent_kind,
                        fix,
                    })?,
            );
        }
        Ok(argv)
    }

    pub(super) fn resume_command(self, session_id: &str) -> Option<Vec<String>> {
        self.resume.map(|command| command.render(session_id))
    }

    /// The arguments that follow the resume command to hand it `prompt`, or `None` when the
    /// kind's resume takes no prompt.
    pub fn resume_prompt_args(self, prompt: &str) -> Option<Vec<String>> {
        let mut args = Vec::new();
        self.resume_prompt.render(prompt, &mut args);
        Some(args).filter(|args| !args.is_empty())
    }

    pub(super) fn launch_command(
        self,
        extra_args: &[String],
        prompt: Option<&str>,
    ) -> Option<Vec<String>> {
        let mut argv = vec![self.program?.to_owned()];
        argv.extend(self.fixed_args.iter().map(|arg| (*arg).to_owned()));
        argv.extend(extra_args.iter().cloned());
        if let Some(prompt) = prompt {
            self.prompt.render(prompt, &mut argv);
        }
        Some(argv)
    }
}

fn strip_exact_args(args: &mut Vec<String>, switch: &[&str]) -> bool {
    if switch.is_empty() {
        return false;
    }
    let mut found = false;
    while let Some(index) = args
        .windows(switch.len())
        .position(|part| part.iter().zip(switch).all(|(arg, want)| arg == want))
    {
        args.drain(index..index + switch.len());
        found = true;
    }
    found
}

#[derive(Clone, Copy, Debug)]
pub(super) struct DefinitionModel {
    pub name: &'static str,
    pub id: &'static str,
    pub effort: Option<&'static str>,
    /// The highest level this model takes, where `max` launches when the kind's effort list
    /// lacks it; `None` takes the list's highest level.
    pub max_effort: Option<&'static str>,
    /// Whether an effort may launch with this model; when false, any effort is skipped.
    pub takes_effort: bool,
    /// Built-in display tier for the model catalog when the model is not in a `[tiers]` row.
    /// Models in `TierConfig::default()` rows leave this `None` and fall back to their default
    /// row.
    pub display_tier: Option<crate::config::tiers::ModelTier>,
}

/// Renders a tools list, plus provider tool names to append, each once.
type ToolRenderer<T> = fn(&super::tools::ToolSet, &[&str]) -> T;

#[derive(Clone, Copy, Debug)]
pub(super) enum DefinitionTools {
    Unsupported,
    Ignored,
    Required(ToolRenderer<Result<Vec<String>, super::tools::ToolErr>>),
    Optional(ToolRenderer<(Vec<String>, Vec<super::tools::ToolNotice>)>),
    /// Required, and written into the provider's agent file rather than argv: the
    /// renderer returns only the notices for names the file cannot carry.
    RequiredFile(ToolRenderer<Vec<super::tools::ToolNotice>>),
}

#[derive(Clone, Copy, Debug)]
pub(super) struct DefinitionSpec {
    pub variants: &'static [Variant],
    pub effort: Option<&'static str>,
    pub models: &'static [DefinitionModel],
    pub runs_other_providers_models: bool,
    pub prefixes: &'static [&'static str],
    /// Other providers' model prefixes this kind also runs, only for a definition that names it
    /// in `harness:`: routing by model leaves them to the kind that owns the prefix. Each carries
    /// the highest effort its models take here, where `max` launches.
    pub foreign_prefixes: &'static [(&'static str, &'static str)],
    /// The model series this adapter's own identity implies. Model names spell
    /// that series in this casing and paint it in this adapter's dim brand
    /// tone; beside an agent of this kind the series hides only where one of
    /// its `line_names` leads (`Opus 4.8` under Claude, `Sol 6.1` under Codex).
    pub home_series: Option<&'static str>,
    /// The line names of this adapter's models (`Sol` in `gpt-6.1-sol`). In a
    /// model of `home_series`, a declared line leads ahead of the version beside
    /// any agent; an undeclared one trails the version as a child word.
    pub line_names: &'static [&'static str],
    pub tools: DefinitionTools,
    /// Whether the system prompt a definition sends appends to the provider's own prompt
    /// rather than replacing it.
    pub(crate) prompt_appends: bool,
}

impl DefinitionSpec {
    pub const EMPTY: Self = Self {
        variants: &[],
        effort: None,
        models: &[],
        runs_other_providers_models: false,
        prefixes: &[],
        foreign_prefixes: &[],
        home_series: None,
        line_names: &[],
        tools: DefinitionTools::Unsupported,
        prompt_appends: false,
    };
}

/// A named launch form of an existing agent kind.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Variant {
    pub name: &'static str,
    pub args: &'static [&'static str],
}

#[derive(Clone, Copy, Debug)]
pub struct SessionCommand {
    pub before_id: &'static [&'static str],
    pub after_id: &'static [&'static str],
}

impl SessionCommand {
    fn render(self, session_id: &str) -> Vec<String> {
        self.before_id
            .iter()
            .copied()
            .chain(std::iter::once(session_id))
            .chain(self.after_id.iter().copied())
            .map(ToOwned::to_owned)
            .collect()
    }
}

#[derive(Clone, Copy, Debug)]
pub enum PromptStyle {
    None,
    PositionalAfterDoubleDash,
    /// A bare trailing positional, for a CLI whose own parser drops any
    /// argument that follows `--`.
    Positional,
    Flag(&'static str),
    JoinedFlag(&'static str),
    FlagWithSuffix {
        flag: &'static str,
        suffix: &'static [&'static str],
    },
}

impl PromptStyle {
    /// Append the arguments that carry a non-empty `prompt` in this style.
    fn render(self, prompt: &str, argv: &mut Vec<String>) {
        if prompt.is_empty() {
            return;
        }
        match self {
            Self::None => {}
            Self::PositionalAfterDoubleDash => argv.extend(["--".to_owned(), prompt.to_owned()]),
            Self::Positional => argv.push(prompt.to_owned()),
            Self::Flag(flag) => argv.extend([flag.to_owned(), prompt.to_owned()]),
            Self::JoinedFlag(flag) => argv.push(format!("{flag}={prompt}")),
            Self::FlagWithSuffix { flag, suffix } => {
                argv.extend([flag.to_owned(), prompt.to_owned()]);
                argv.extend(suffix.iter().map(|arg| (*arg).to_owned()));
            }
        }
    }
}

/// Environment-variable transport for a provider whose permission mode is selected via env.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) struct PermissionEnv {
    pub(super) key: &'static str,
    pub(super) ask: Option<&'static str>,
    pub(super) auto: Option<&'static str>,
    pub(super) yolo: Option<&'static str>,
    pub(super) plan: Option<&'static str>,
}

impl PermissionEnv {
    /// The raw env value for `mode`, if the provider accepts one without remapping.
    const fn value(self, mode: PermissionMode) -> Option<&'static str> {
        match mode {
            PermissionMode::Ask => self.ask,
            PermissionMode::Auto | PermissionMode::AutoApprove => self.auto,
            PermissionMode::Yolo => self.yolo,
            PermissionMode::Plan => self.plan,
        }
    }
}

/// How an adapter honors `PermissionMode::AutoApprove`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum AutoApproveSupport {
    /// Remaps `AutoApprove` like `Auto` (`mapped_modes[2]`); permission prompts stay manual.
    Unsupported,
    /// Records `AutoApprove`, launches with `Auto` transport, and qualifies for delayed once-allow.
    DelayedPress,
    /// Records `AutoApprove` while launching with the kind's `Yolo` transport (no delayed press).
    RunsAsYolo,
}

#[derive(Clone, Copy, Debug)]
pub struct LaunchPermissionArgs {
    pub ask: &'static [&'static str],
    pub auto: &'static [&'static str],
    pub yolo: &'static [&'static str],
    pub plan: &'static [&'static str],
    pub(super) env: Option<PermissionEnv>,
    pub(super) default: Option<PermissionMode>,
    pub(super) mapped_modes: [PermissionMode; 4],
    pub(super) auto_approve: AutoApproveSupport,
    pub(super) flags: &'static [&'static str],
    pub(super) config_keys: &'static [&'static str],
}

impl LaunchPermissionArgs {
    pub const EMPTY: Self = Self {
        ask: &[],
        auto: &[],
        yolo: &[],
        plan: &[],
        env: None,
        default: None,
        mapped_modes: [
            PermissionMode::Plan,
            PermissionMode::Ask,
            PermissionMode::Auto,
            PermissionMode::Yolo,
        ],
        auto_approve: AutoApproveSupport::Unsupported,
        flags: &[],
        config_keys: &[],
    };

    /// Whether this adapter qualifies for delayed once-allow `auto-approve` presses.
    pub const fn auto_approve_eligible(self) -> bool {
        matches!(self.auto_approve, AutoApproveSupport::DelayedPress)
    }

    /// The mode whose launch transport (argv or env) carries `mode` for this kind.
    ///
    /// Yolo-group kinds keep `AutoApprove` as their recorded mode while launching with their
    /// `Yolo` transport; every other mode uses its own transport.
    pub const fn transport_mode(self, mode: PermissionMode) -> PermissionMode {
        match (mode, self.auto_approve) {
            (PermissionMode::AutoApprove, AutoApproveSupport::RunsAsYolo) => PermissionMode::Yolo,
            _ => mode,
        }
    }

    /// The kind's permission table, or identity mapping without a default for an unknown kind.
    pub fn of_kind(kind: &str) -> Self {
        super::registry::spec_by_kind(kind).map_or(Self::EMPTY, |spec| spec.launch.permission)
    }

    /// Resolve a requested mode or the provider default to an available mode.
    pub fn resolve_mode(self, requested: Option<PermissionMode>) -> Option<PermissionMode> {
        requested.or(self.default).map(|mode| match mode {
            PermissionMode::Plan => self.mapped_modes[0],
            PermissionMode::Ask => self.mapped_modes[1],
            PermissionMode::Auto => self.mapped_modes[2],
            PermissionMode::AutoApprove
                if !matches!(self.auto_approve, AutoApproveSupport::Unsupported) =>
            {
                PermissionMode::AutoApprove
            }
            PermissionMode::AutoApprove => self.mapped_modes[2],
            PermissionMode::Yolo => self.mapped_modes[3],
        })
    }
}

#[derive(Clone, Copy, Debug)]
pub struct PresetMatchers {
    pub model: Option<StaticPresetMatcher>,
    /// Reason surfaced when `model` is refused because the provider has no per-launch input.
    pub(super) model_unsupported_reason: Option<&'static str>,
    pub effort: Option<StaticPresetMatcher>,
    /// Reason surfaced when `effort` is skipped because the provider has no per-launch input.
    pub(super) effort_unsupported_reason: Option<&'static str>,
    pub auto_compact: Option<StaticPresetMatcher>,
    pub system_prompt_file: Option<StaticPresetMatcher>,
    pub fast: FastSwitch,
    pub code_mode: CodeModeSwitch,
}

impl PresetMatchers {
    pub const EMPTY: Self = Self {
        model: None,
        model_unsupported_reason: None,
        effort: None,
        effort_unsupported_reason: None,
        auto_compact: None,
        system_prompt_file: None,
        fast: FastSwitch::NONE,
        code_mode: CodeModeSwitch::Unsupported,
    };
}

/// How a provider is launched in its fast mode (priority serving).
///
/// Fast takes three states: on renders the provider's on switch or tells RimZ's extension
/// through the launch env; off renders its off switch, so a fast mode saved inside the
/// provider no longer applies; auto renders nothing, so the provider's own default
/// stands. An unsupported provider carries the alternative its skip warning names.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum FastSwitch {
    /// Exact argv appended for on and for off, each stripped when a launch flips it.
    /// Claude's inline `--settings` member is folded into the launch's one `--settings` at
    /// the process boundary. An empty `off` is a provider with nothing saved to force out.
    Args {
        on: &'static [&'static str],
        off: &'static [&'static str],
    },
    /// RimZ's extension requests priority serving through the launch env,
    /// without adding provider argv; off sends no request.
    ExtensionEnv,
    /// No launch switch; `fix` tells the user what to do instead of on. `off_fix`, set
    /// where the provider can hold a saved fast mode no launch forces out, makes off warn
    /// with what to do instead.
    Unsupported {
        fix: &'static str,
        off_fix: Option<&'static str>,
    },
}

impl FastSwitch {
    /// A provider with no fast mode RimZ can reach and no alternative to name.
    pub const NONE: Self = Self::Unsupported {
        fix: "launch without --fast",
        off_fix: None,
    };
}

/// What a provider's code mode adds to a launch.
///
/// Code mode takes three states: on adds the provider's code-mode tools, argv, or env;
/// off forces it off where the provider can turn it on by itself; auto renders nothing.
/// An unsupported provider warns on on and launches without it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum CodeModeSwitch {
    Supported {
        /// Provider tool names appended, each once, to a rendered tools list.
        tools: &'static [&'static str],
        /// Argv added when the launch renders no tools list.
        without_tools: &'static [&'static str],
        /// Env pair an on launch sets; a later launch clears it only where RimZ stamped it.
        env: Option<(&'static str, &'static str)>,
        /// Env pair an off launch sets over any inherited or trusted value, stamped like
        /// `env`.
        off_env: Option<(&'static str, &'static str)>,
        /// `(flags, tool)` an off launch excludes: the tool joins the list of the last of
        /// these flags (one flag's spellings, the first appended when none is present) in
        /// the final argv, since the provider honours only the last.
        off_exclude: Option<(&'static [&'static str], &'static str)>,
    },
    /// Exact argv an on or an off launch appends, with or without a tools list.
    Args {
        on: &'static [&'static str],
        off: &'static [&'static str],
    },
    /// A member the adapter writes into the provider config it composes in
    /// `finalize_launch_env`: the provider's on value or its off value. An on or an off launch
    /// records `marker` in `RIMZ_CODE_MODE_CONFIG`, which launches of other kinds pass through,
    /// so a nested auto launch of this kind can take the member back out of the config it
    /// inherits.
    Config {
        marker: &'static str,
    },
    Unsupported,
}

impl CodeModeSwitch {
    /// The tool names a rendered tools list gains.
    pub(super) fn tools(self, on: bool) -> &'static [&'static str] {
        match self {
            Self::Supported { tools, .. } if on => tools,
            _ => &[],
        }
    }

    /// The env pair a launch in this state sets, on or forced off.
    pub fn env(self, on: bool) -> Option<(&'static str, &'static str)> {
        match self {
            Self::Supported { env, .. } if on => env,
            Self::Supported { off_env, .. } => off_env,
            Self::Args { .. } | Self::Config { .. } | Self::Unsupported => None,
        }
    }

    /// Join an off launch's exclusion into its final `argv`, into the last exclusion list
    /// it carries under any spelling.
    pub fn exclude_off(self, argv: &mut Vec<String>) {
        let Self::Supported {
            off_exclude: Some((flags, tool)),
            ..
        } = self
        else {
            return;
        };
        let last = argv
            .iter()
            .rposition(|arg| flags.contains(&arg.as_str()))
            .filter(|at| at + 1 < argv.len());
        match last {
            Some(at) => {
                let list = &mut argv[at + 1];
                if !list.split(',').any(|entry| entry == tool) {
                    list.push(',');
                    list.push_str(tool);
                }
            }
            None => argv.extend([flags[0].to_owned(), tool.to_owned()]),
        }
    }
}

#[derive(Clone, Copy, Debug)]
pub enum StaticPresetMatcher {
    Flag(&'static [&'static str]),
    ValueFlag {
        flags: &'static [&'static str],
        values: &'static [&'static str],
    },
    TextFlag(&'static [&'static str]),
    EnvPathVar(&'static str),
    EnvConfigMember {
        var: &'static str,
        member: &'static str,
    },
    ConfigKey {
        flags: &'static [&'static str],
        key: &'static str,
    },
    /// A provider agent file selected by name through this flag.
    AgentFile(&'static str),
}

/// Provider-identity check for a [`bin_names`](AgentSpec::bin_names) entry that
/// another provider's installer also ships under the same filename, where a
/// bare filename match cannot prove the located binary is this provider's. No
/// built-in claims such a name today; this is the hook for one that must.
#[derive(Clone, Copy, Debug)]
pub struct BinIdentity {
    /// The subset of [`bin_names`](AgentSpec::bin_names) that collide with
    /// another provider's install alias. A candidate matched by one of these is
    /// accepted only after `verify` confirms it; every other name matches on
    /// filename alone.
    pub ambiguous: &'static [&'static str],
    /// Confirms a candidate is genuinely this provider from its `--version`
    /// stdout and stderr. The adapter's own version parser recognizes only its
    /// own release banner, so a colliding alias fails the check and discovery
    /// skips it.
    pub verify: fn(&str, &str) -> bool,
}

/// Static identity, branding, capabilities, and classification tables for one
/// agent. See the module doc for the definition-vs-trait split.
#[derive(Debug)]
pub struct AgentSpec {
    /// The stable kind string — the `--source` tag, the per-provider bucket
    /// key, the rollup `kind`.
    pub kind: &'static str,
    /// Alternate source spellings accepted by registry lookup.
    pub aliases: &'static [&'static str],
    /// Human display name; the provider dashboard panel title.
    pub display_name: &'static str,
    /// Brand emblem + color for the provider dashboard panel.
    pub brand: Brand,
    /// How a provider display name or raw plan tier becomes a brand label.
    pub plan_label: PlanLabel,
    /// Weekly capacity per subscription plan, keyed by raw plan tier; `None`
    /// when the provider's plans are not sized.
    pub plan_capacities: Option<PlanCapacities>,
    /// Subscription provider ids whose account budget this agent meters, as a
    /// multi-provider client's auth file names them (Pi's `auth.json` keys:
    /// `anthropic`, `openai`, …). Used for account labeling and
    /// provider-specific probes.
    pub sub_providers: &'static [&'static str],
    /// Budget-window labels a metered account of this kind reports, ordered
    /// short-to-long and matching the rendered `window_label` form (`5h`,
    /// `7d`). The dashboard paints these as placeholder tracks before the
    /// first reading; empty when the shape is unknown or unstable.
    pub expected_windows: &'static [&'static str],
    /// Tool-name classification tables for lifecycle and native blocking prompts.
    pub tools: ToolClassification,
    /// What this agent can and cannot do — consumed by the sidebar and doctor
    /// so a missing surface renders as a declared absence, never an
    /// accidental gap.
    pub capabilities: Capabilities,
    /// Declared integration checklist. Every [`IntegrationConcern`] appears
    /// exactly once as wired, partial, or unsupported, and conformance tests
    /// cross-check the declaration against the definition and classification
    /// corpus.
    pub coverage: CoverageAnnotations,
    /// Declared user-facing capability checklist — the six marks the
    /// compatibility matrix prints. Every [`UserCapability`] appears exactly
    /// once as full, partial, or unsupported, phrased in what the user sees;
    /// conformance cross-checks each mark against the concerns backing it.
    pub user_coverage: UserCoverage,
    /// Declared lifecycle-hook checklist. Every [`LifecycleSignalKind`] appears
    /// exactly once as native, derived, or absent; conformance checks the
    /// native event names against the installed hook events and classification
    /// corpus.
    pub lifecycle_hooks: LifecycleAnnotations,
    /// Provider-owned fallback for the model context window shown in an agent
    /// card before a richer runtime source reports the exact value.
    pub default_context_window: Option<u64>,
    /// Provider-owned default model slug. Used as the idle-row display
    /// fallback before a wired agent reports a session model and as the launch
    /// `--model` default when `rimz agents` has no configured model.
    pub default_model: Option<&'static str>,
    /// Process names this agent's instance can run under — its own `comm`,
    /// any launcher (`node`), or a trailing program-path suffix containing `/`.
    /// Drives process classification and `/proc` attribution.
    pub process_names: &'static [&'static str],
    /// `$PATH` probe names in preference order. Most agents expose the bare
    /// kind; some providers ship a distinct executable name (for example `agy`
    /// for Antigravity or `kiro-cli` for Kiro).
    pub bin_names: &'static [&'static str],
    /// Identity check that keeps an ambiguous [`bin_names`](Self::bin_names)
    /// entry from resolving to a different provider's colliding install alias.
    /// `None` when every `bin_names` entry is provider-unique and a filename
    /// match settles identity.
    pub bin_identity: Option<BinIdentity>,
    /// Well-known install directories, relative to `$HOME`, where this agent's
    /// binary lives when its installer has not put
    /// it on `$PATH` — OpenCode's installer drops `opencode` in `~/.opencode/bin`
    /// and edits a shell rc the daemon never sources. Searched after `$PATH` by
    /// [`locate_binary`](super::locate_binary); empty for an agent that only
    /// ever ships on `$PATH`.
    pub extra_bin_dirs: &'static [&'static str],
    /// How this agent's transcript files map to billing threads, for the
    /// spending session count.
    pub thread_key: ThreadKey,
    /// Static process launch contract and its argv renderers.
    pub launch: LaunchSpec,
    /// Static per-family action recipes read by the pure planners on [`AgentDefinition`].
    pub(super) actions: super::ActionRecipes,
    pub host_skills: super::skills::HostSkills,
    pub tool_rules: super::skills::ToolRules,
}

/// The provider-neutral registry value for one agent integration.
///
/// Callers resolve a definition and use its workflow methods; the provider
/// implementation remains an internal detail of the catalog.
pub struct AgentDefinition {
    core: &'static dyn super::capabilities::AgentIntegration,
}

#[derive(Debug, thiserror::Error)]
#[error("invalid agent definition `{kind}`: {reason}")]
pub struct DefinitionValidationError {
    kind: &'static str,
    reason: String,
}

impl AgentDefinition {
    pub const fn new(core: &'static dyn super::capabilities::AgentIntegration) -> Self {
        Self { core }
    }

    pub fn spec(&self) -> &'static AgentSpec {
        self.core.spec()
    }

    /// Plan the timed key sequence for one delivery request against this agent's composer.
    pub fn plan_deliver(
        &self,
        request: super::DeliverRequest,
    ) -> super::ActionPlan<&'static [KeyStep]> {
        self.spec().actions.plan_deliver(request)
    }

    /// Plan one interactive compaction command request for this agent.
    ///
    /// Never returns [`super::ActionPlan::UnverifiedFallback`]: an adapter with no native command,
    /// or [`super::CompactRequest::Guided`] on a [`super::CompactGuidance::Bare`] command, plans
    /// [`super::ActionPlan::Unsupported`].
    pub fn plan_compact(
        &self,
        request: super::CompactRequest,
    ) -> super::ActionPlan<super::CompactRecipe> {
        self.spec().actions.plan_compact(request)
    }

    /// Whether the kind's system prompt rides an agent file, which also carries the launch's
    /// `tools` and `mcps` lists, so a launch with no prompt sources applies neither list.
    pub fn rides_agent_file(&self) -> bool {
        matches!(
            self.spec()
                .launch
                .preset_arg_matcher(PresetField::SystemPromptFile),
            Some(PresetArgMatcher::AgentFile(_))
        )
    }

    /// Start of the verified `RIMZ_AGENT_PID` owner, bounding the age of a
    /// statusline's first windows after an in-process session switch.
    /// Missing, mismatched or unreadable owners supply no floor.
    pub fn context_owner_start(&self) -> Option<jiff::Timestamp> {
        context_owner_start_with(
            self.spec(),
            crate::utils::env::var("RIMZ_AGENT_PID").ok().as_deref(),
            crate::proc::comm,
            crate::proc::process_start,
        )
    }

    /// The same floor for a reading reported by a child of the provider
    /// process itself (a mod's `$.process.run`): its parent is the owner.
    pub fn parent_owner_start(&self) -> Option<jiff::Timestamp> {
        context_owner_start_with(
            self.spec(),
            Some(&std::os::unix::process::parent_id().to_string()),
            crate::proc::comm,
            crate::proc::process_start,
        )
    }

    pub fn is_foreign_hook_payload(&self, payload: &Value) -> bool {
        super::registry::all_definitions().any(|definition| {
            definition.spec().kind != self.spec().kind
                && definition.recognizes_hook_payload(payload)
        })
    }

    pub fn validate(&self) -> Result<(), DefinitionValidationError> {
        let spec = self.spec();
        let invalid = |reason: String| DefinitionValidationError {
            kind: spec.kind,
            reason,
        };
        if spec.kind.trim().is_empty() {
            return Err(invalid("kind is empty".to_owned()));
        }
        if spec.display_name.trim().is_empty() {
            return Err(invalid("display name is empty".to_owned()));
        }
        let mut aliases = std::collections::BTreeSet::new();
        for alias in spec.aliases {
            if alias.trim().is_empty() || *alias == spec.kind || !aliases.insert(*alias) {
                return Err(invalid(format!("invalid or duplicate alias `{alias}`")));
            }
        }
        if let Some(tool) = spec
            .tools
            .editing
            .iter()
            .find(|tool| !spec.tools.mutating.contains(tool))
        {
            return Err(invalid(format!(
                "editing tool `{tool}` is absent from the mutating set"
            )));
        }
        if !spec.capabilities.context_reading.is_valid() {
            return Err(invalid("context_reading shape is invalid".to_owned()));
        }
        if spec.capabilities.reads_live_context
            && !spec.capabilities.context_reading.reports_tokens()
        {
            return Err(invalid(
                "reads_live_context requires a token-reporting context_reading shape".to_owned(),
            ));
        }
        Ok(())
    }

    pub fn concern_coverage(&self, concern: IntegrationConcern) -> ConcernCoverage {
        self.core.spec().coverage.get(concern)
    }

    pub fn lifecycle_coverage(&self, signal: LifecycleSignalKind) -> HookCoverage {
        self.core.spec().lifecycle_hooks.get(signal)
    }

    pub fn capability_level(&self, capability: UserCapability) -> CapabilityLevel {
        self.core.spec().user_coverage.get(capability)
    }

    /// Attach additive model context when the decoded native event accepts it,
    /// in the reply shape the spec declares.
    pub fn attach_hook_context(&self, decoded: &mut super::HookOutput, text: &str) -> bool {
        let field = match self.spec().capabilities.hook_context {
            Some(HookContextReply::HookSpecificOutput { event_name })
                if decoded.event_name() == "PostToolUse" =>
            {
                let output = if event_name {
                    serde_json::json!({"hookEventName": "PostToolUse", "additionalContext": text})
                } else {
                    serde_json::json!({"additionalContext": text})
                };
                ("hookSpecificOutput".to_owned(), output)
            }
            Some(HookContextReply::TopLevel { event, key }) if decoded.event_name() == event => {
                (key.to_owned(), Value::from(text))
            }
            Some(HookContextReply::InjectedSystemMessage { event })
                if decoded.event_name() == event =>
            {
                let step = serde_json::json!({"systemMessage": {"systemMessage": text}});
                ("injectSteps".to_owned(), Value::Array(vec![step]))
            }
            _ => return false,
        };
        decoded.merge_reply_object([field]);
        true
    }

    /// Compute the consecutive-repeat tool signature `(tool_name, digest)` for a completed tool
    /// hook, skipping sampled high-rate hooks and tools whose payload carries no input key.
    pub fn tool_call_signature<'a>(
        &self,
        event_name: &str,
        payload: &Value,
        signal: Option<&'a super::LifecycleSignal>,
    ) -> Option<(&'a str, String)> {
        match signal {
            Some(super::LifecycleSignal::ToolUsed {
                name: Some(name), ..
            }) if !name.trim().is_empty()
                && self.sampled_hook_class(event_name, payload).is_none() =>
            {
                self.spec()
                    .tool_signature(payload)
                    .map(|digest| (name.trim(), digest))
            }
            _ => None,
        }
    }

    /// Price `payload` via `context_cost` and merge the dollar total and coverage onto `context`
    /// without overwriting non-dollar cost metrics (elapsed times, lines changed).
    pub fn attach_context_cost(
        &self,
        payload: &Value,
        prices: &dyn Fn() -> std::sync::Arc<super::PriceBook>,
        context: &mut super::AgentContext,
    ) {
        if let Some(cost) = self.context_cost(payload, prices) {
            let merged = context.cost.get_or_insert_with(super::AgentCost::default);
            merged.total_cost_usd = cost.total_cost_usd;
            merged.coverage = cost.coverage;
        }
    }

    /// Fill `observation.usage.context_window` from `context_window_for_model` when the
    /// observation carries a model and no window of its own, and the prior runtime view confirms
    /// the session has no established window yet.
    ///
    /// `prior_agents` is invoked only when the observation carries a model, a session id, and no
    /// window yet. Returning `None` (unreadable prior state) leaves the observation untouched so a
    /// later marker-less hook cannot overwrite an established window.
    pub fn attach_model_context_window(
        &self,
        observation: &mut super::AgentLifecycleObservation,
        prior_agents: impl FnOnce() -> Option<std::sync::Arc<Vec<super::AgentState>>>,
        prices: impl FnOnce() -> std::sync::Arc<super::PriceBook>,
    ) {
        if observation.usage.context_window.is_some() {
            return;
        }
        let Some(model) = observation.launch.model.as_deref() else {
            return;
        };
        let Some(agent_id) = observation.agent_id.as_ref() else {
            return;
        };
        let Some(agents) = prior_agents() else {
            return;
        };
        let kind = self.spec().kind;
        let unset = agents
            .iter()
            .find(|state| state.kind == kind && state.agent_id == *agent_id)
            .is_none_or(|state| state.usage.context_window.is_none());
        if !unset {
            return;
        }
        let prices = prices();
        observation.usage.context_window = self.context_window_for_model(model, &prices);
    }
}

/// Every capability method reaches the adapter directly. The trait default in
/// [`super::capabilities`] is the single home for "this agent does not do that".
impl std::ops::Deref for AgentDefinition {
    type Target = dyn super::capabilities::AgentIntegration;

    fn deref(&self) -> &Self::Target {
        self.core
    }
}

impl std::fmt::Debug for AgentDefinition {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter
            .debug_struct("AgentDefinition")
            .field("kind", &self.spec().kind)
            .finish_non_exhaustive()
    }
}

impl AgentSpec {
    /// Render typed launch profile presets into provider-native argv.
    pub fn render_preset(&self, preset: &LaunchPreset) -> Result<Vec<String>, PresetErr> {
        self.launch.render_preset(self.kind, preset)
    }
}

/// Architecture tokens that open a Rust target triple, so a release binary
/// named `<kind>-<triple>` (`codex-aarch64-apple-darwin`) still reads as
/// `<kind>`. Matching the arch, not the full triple, stays correct under the
/// kernel's 15-char `comm` truncation (`codex-aarch64-a`), where the arch fits
/// and the vendor/os tail does not.
const TARGET_ARCHES: &[&str] = &[
    "x86_64",
    "aarch64",
    "arm64",
    "armv7",
    "arm",
    "i686",
    "i386",
    "riscv64",
    "powerpc64",
    "powerpc",
    "s390x",
    "loongarch64",
];

/// Whether a program `comm`/argv0 basename names `kind`: the bare kind, or the
/// kind under a target-triple release-binary suffix (`codex-aarch64-apple-darwin`,
/// or its `comm`-truncated `codex-aarch64-a`).
pub fn program_names_kind(name: &str, kind: &str) -> bool {
    if name == kind {
        return true;
    }
    let Some(rest) = name
        .strip_prefix(kind)
        .and_then(|rest| rest.strip_prefix('-'))
    else {
        return false;
    };
    TARGET_ARCHES.iter().any(|arch| {
        rest == *arch
            || rest
                .strip_prefix(arch)
                .is_some_and(|tail| tail.starts_with('-'))
    })
}

/// Fallback grouping of transcript files into sessions when neither a row nor
/// its path supplies a native session id.
#[derive(Clone, Copy, Debug)]
pub enum ThreadKey {
    /// One transcript file per session — the file path is the thread.
    PerFile,
    /// The transcript's immediate parent directory is the session.
    SessionDir,
}

/// Brand styling for the provider dashboard panel.
#[derive(Debug)]
pub struct Brand {
    /// Optional plugin-supplied emblem override. Built-in agents resolve their
    /// art from the embedded emblem catalog by kind.
    pub emblem: Option<&'static str>,
    /// 256-color index.
    pub color: u8,
    /// Truecolor brand tone for renderers using RGB depth.
    pub color_rgb: (u8, u8, u8),
}

/// How a provider display name or raw plan tier becomes its brand label.
#[derive(Debug)]
pub enum PlanLabel {
    /// Prefix the display name, or the title-cased tier without one.
    Prefixed { prefix: &'static str },
    /// Prefix the display name, otherwise an exact tier's declared name or title-case.
    NamedTiers {
        prefix: &'static str,
        tiers: &'static [(&'static str, &'static str)],
    },
    /// The display name verbatim, otherwise the title-cased tier — for an agent whose
    /// sessions span many provider accounts, where no single brand prefix is honest.
    TitleCaseOnly,
}

impl PlanLabel {
    /// Prefer the provider's display name verbatim, otherwise its declared tier vocabulary.
    pub fn format(&self, raw: &str, name: Option<&str>) -> String {
        let tier = name.map_or_else(|| crate::theme::provider_title_case(raw), str::to_owned);
        match self {
            Self::Prefixed { prefix } => format!("{prefix} {tier}"),
            Self::NamedTiers { prefix, tiers } => {
                let name = name
                    .or_else(|| {
                        tiers
                            .iter()
                            .find_map(|(key, name)| (*key == raw).then_some(*name))
                    })
                    .unwrap_or(&tier);
                format!("{prefix} {name}")
            }
            Self::TitleCaseOnly => tier,
        }
    }
}

/// A provider's subscription plans sized in one weekly unit.
#[derive(Debug)]
pub struct PlanCapacities {
    /// The unit every plan's `units` counts: 1% of the provider's 1x plan's
    /// week (`claude_pro_week_percent`). Units of different providers never
    /// compare.
    pub unit: &'static str,
    pub plans: &'static [PlanCapacity],
}

/// One subscription plan: its stable key, the raw tiers that name it, and its
/// weekly capacity in the provider's unit.
#[derive(Debug)]
pub struct PlanCapacity {
    pub key: &'static str,
    pub tiers: &'static [&'static str],
    pub units: u32,
}

impl PlanCapacities {
    /// The plan an exact raw tier names; `None` for a tier no plan lists.
    pub(crate) fn resolve(&self, tier: &str) -> Option<&PlanCapacity> {
        self.plans.iter().find(|plan| plan.tiers.contains(&tier))
    }

    /// Whether `key` is a plan key declared in this provider's capacity table.
    pub(crate) fn contains_key(&self, key: &str) -> bool {
        self.plans.iter().any(|plan| plan.key == key)
    }
}

/// Whether a resolved weekly capacity came from the adapter's built-in table
/// or an active `[accounts.capacity.<kind>]` machine-config override.
#[derive(Clone, Copy, Debug, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum PlanCapacitySource {
    Builtin,
    Override,
}

/// Effective weekly plan capacity resolved from the adapter table and any
/// active machine-config override.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ResolvedPlanCapacity {
    pub key: &'static str,
    pub units: u32,
    pub unit: &'static str,
    pub source: PlanCapacitySource,
    pub until: Option<jiff::civil::Date>,
}

/// Resolve `tier` for provider `kind` against its built-in capacity table and
/// any active machine-config override in `overrides` at `now` in `time_zone`.
///
/// An override stays active through the end of its `until` calendar day in
/// `time_zone`. Returns `None` when `kind` has no capacity table or does not
/// list `tier`.
pub fn resolve_plan_capacity(
    kind: &str,
    tier: &str,
    overrides: &crate::config::AccountCapacityOverrides,
    now: jiff::Timestamp,
    time_zone: &jiff::tz::TimeZone,
) -> Option<ResolvedPlanCapacity> {
    let capacities = crate::agents::spec_by_kind(kind)?
        .plan_capacities
        .as_ref()?;
    let builtin = capacities.resolve(tier)?;
    let (units, source, until) = match overrides.active_for(kind, builtin.key, now, time_zone) {
        Some(entry) => (entry.units, PlanCapacitySource::Override, entry.until),
        None => (builtin.units, PlanCapacitySource::Builtin, None),
    };
    Some(ResolvedPlanCapacity {
        key: builtin.key,
        units,
        unit: capacities.unit,
        source,
        until,
    })
}

/// The agent's tool vocabulary, classified for lifecycle and native blocking prompts.
#[derive(Debug)]
pub struct ToolClassification {
    /// Raw provider-payload key that holds a tool call's arguments. `None`
    /// when the protocol exposes no arguments RimZ can compare accurately.
    pub input_key: Option<&'static str>,
    /// Tools that mutate the workspace — write files or run commands. A
    /// mutating tool is proof of real work, so its completed tool signal is
    /// durable even when it does not change state.
    pub mutating: &'static [&'static str],
    /// The file-editing subset of `mutating` — the turn's first edit moves it
    /// from reasoning to acting. A shell tool mutates but does not edit, so a
    /// research turn that only runs commands keeps the thinking head.
    pub editing: &'static [&'static str],
    /// Tools whose pre-use hook is a blocking ask, paired with the ask kind
    /// they raise. Empty when the agent's blocking gate is an event, not a tool.
    pub blocking: &'static [(&'static str, AskKind)],
}

impl ToolClassification {
    /// What the named tool did: editing when it is in `editing`, else
    /// mutating when it is in `mutating`, else observed.
    pub(super) fn effect(&self, name: &str) -> ToolEffect {
        match (self.editing.contains(&name), self.mutating.contains(&name)) {
            (true, _) => ToolEffect::Editing,
            (false, true) => ToolEffect::Mutating,
            (false, false) => ToolEffect::Observed,
        }
    }
}

macro_rules! integration_concerns {
    ($($variant:ident => $label:literal),+ $(,)?) => {
        /// Product-level integration concerns every adapter declares explicitly.
        #[derive(Clone, Copy, Debug, PartialEq, Eq)]
        pub enum IntegrationConcern {
            $($variant),+
        }

        impl IntegrationConcern {
            pub const ALL: [Self; integration_concerns!(@count $($variant),+)] = [
                $(Self::$variant),+
            ];

            pub const fn short_label(self) -> &'static str {
                match self {
                    $(Self::$variant => $label),+
                }
            }
        }
    };
    (@count $($variant:ident),+ $(,)?) => {
        <[()]>::len(&[$(integration_concerns!(@unit $variant)),+])
    };
    (@unit $variant:ident) => {
        ()
    };
}

integration_concerns! {
    TurnLifecycle => "turn",
    Permission => "perm",
    PlanApproval => "plan",
    UserQuestion => "ask",
    Answer => "answer",
    Compaction => "compact",
    Subagents => "sub",
    LaunchReminders => "remind",
    BackgroundParking => "bg",
    BackgroundShells => "bgsh",
    SessionEnd => "end",
    IdleNotification => "idle",
    ContextUsage => "usage",
    RealtimeCost => "live$",
    RichContext => "rich",
    HookInstall => "install",
    AccountSpend => "spend",
    ToolStats => "tools",
    RemoteControl => "remote",
}

/// How an adapter covers a concern: a native signal carries it directly,
/// derivation reconstructs it where the native signal is absent, or it is
/// unreachable from the current protocol surface.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ConcernCoverage {
    /// The concern reaches a user-complete state; `via` names the path. This is
    /// a native signal that carries it directly, or a value RimZ reconciles to
    /// its authoritative figure at each turn boundary so the surface is visually
    /// full — complete to the user even without a continuous native push (for
    /// example the realtime-cost dollar, settled to the session spend sum every
    /// turn). Reserve `Partial` for a surface the user can still see is missing
    /// something between reconciliations.
    Wired { via: &'static str },
    /// Native coverage is incomplete, but RimZ reconstructs the behaviour from
    /// another signal or state: `via` is the combined path, `gap` what it still
    /// lacks.
    Partial {
        via: &'static str,
        gap: &'static str,
    },
    /// Unreachable from the current protocol surface, by any inference; `reason`
    /// says why.
    Unsupported { reason: &'static str },
}

impl ConcernCoverage {
    pub const fn is_wired(self) -> bool {
        matches!(self, Self::Wired { .. })
    }

    /// The reason-like text: the via for wired, the gap for partial, the
    /// unsupported reason — what the matrix prints after the concern label.
    pub const fn detail(self) -> &'static str {
        match self {
            Self::Wired { via } => via,
            Self::Partial { gap, .. } => gap,
            Self::Unsupported { reason } => reason,
        }
    }
}

/// How an adapter covers a lifecycle signal: a native event carries it directly,
/// derivation reconstructs it where the native event is absent, or the agent
/// cannot produce the signal.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum HookCoverage {
    /// A native event carries the lifecycle signal directly.
    Native { event: &'static str },
    /// No native event, but RimZ reconstructs the behaviour from other state:
    /// `via` is the derivation, `gap` what the reconstruction still lacks.
    Derived {
        via: &'static str,
        gap: &'static str,
    },
    /// Unreachable from the current protocol surface; `reason` says why.
    Absent { reason: &'static str },
}

impl HookCoverage {
    #[cfg(test)]
    pub const fn is_native(self) -> bool {
        matches!(self, Self::Native { .. })
    }

    /// The reason-like text: event for native, gap for derived, reason for
    /// absent — what the matrix prints after the signal label.
    pub const fn detail(self) -> &'static str {
        match self {
            Self::Native { event } => event,
            Self::Derived { gap, .. } => gap,
            Self::Absent { reason } => reason,
        }
    }
}

/// Compile-time-complete integration support claims for one adapter.
#[derive(Clone, Copy, Debug)]
pub struct CoverageAnnotations {
    pub turn_lifecycle: ConcernCoverage,
    pub permission: ConcernCoverage,
    pub plan_approval: ConcernCoverage,
    pub user_question: ConcernCoverage,
    pub answer: ConcernCoverage,
    pub compaction: ConcernCoverage,
    pub subagents: ConcernCoverage,
    /// RimZ-composed launch reminders (subagent policy, team launch context)
    /// reaching the agent's system or developer prompt through
    /// `append_system_text_channel`.
    pub launch_reminders: ConcernCoverage,
    pub background_parking: ConcernCoverage,
    /// Background shells listed on the card while they run.
    pub background_shells: ConcernCoverage,
    pub session_end: ConcernCoverage,
    pub idle_notification: ConcernCoverage,
    pub context_usage: ConcernCoverage,
    pub realtime_cost: ConcernCoverage,
    pub rich_context: ConcernCoverage,
    pub hook_install: ConcernCoverage,
    pub account_spend: ConcernCoverage,
    pub tool_stats: ConcernCoverage,
    pub remote_control: ConcernCoverage,
}

impl CoverageAnnotations {
    pub const fn get(self, concern: IntegrationConcern) -> ConcernCoverage {
        match concern {
            IntegrationConcern::TurnLifecycle => self.turn_lifecycle,
            IntegrationConcern::Permission => self.permission,
            IntegrationConcern::PlanApproval => self.plan_approval,
            IntegrationConcern::UserQuestion => self.user_question,
            IntegrationConcern::Answer => self.answer,
            IntegrationConcern::Compaction => self.compaction,
            IntegrationConcern::Subagents => self.subagents,
            IntegrationConcern::LaunchReminders => self.launch_reminders,
            IntegrationConcern::BackgroundParking => self.background_parking,
            IntegrationConcern::BackgroundShells => self.background_shells,
            IntegrationConcern::SessionEnd => self.session_end,
            IntegrationConcern::IdleNotification => self.idle_notification,
            IntegrationConcern::ContextUsage => self.context_usage,
            IntegrationConcern::RealtimeCost => self.realtime_cost,
            IntegrationConcern::RichContext => self.rich_context,
            IntegrationConcern::HookInstall => self.hook_install,
            IntegrationConcern::AccountSpend => self.account_spend,
            IntegrationConcern::ToolStats => self.tool_stats,
            IntegrationConcern::RemoteControl => self.remote_control,
        }
    }

    pub fn iter(self) -> impl Iterator<Item = (IntegrationConcern, ConcernCoverage)> {
        IntegrationConcern::ALL
            .into_iter()
            .map(move |concern| (concern, self.get(concern)))
    }
}

/// The six capabilities the user-facing compatibility matrix names. These are
/// the questions a person asks before picking an agent, coarser than
/// [`IntegrationConcern`] and phrased in what they can see rather than what the
/// adapter reads.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum UserCapability {
    /// The card tracks the agent's whole life: start, working, waiting, idle, end.
    State,
    /// What the card shows mid-turn: context fill, token breakdown, live dollars.
    Live,
    /// Past sessions read end to end, with per-turn tokens and dollars.
    History,
    /// Login, plan, and each usage window with its fill and reset.
    Account,
    /// A blocked agent raising Waiting, and its question reaching `rimz asks`.
    Ask,
    /// Child agents nested under the parent card while they work.
    Subagents,
}

impl UserCapability {
    pub const ALL: [Self; 6] = [
        Self::State,
        Self::Live,
        Self::History,
        Self::Account,
        Self::Ask,
        Self::Subagents,
    ];

    pub const fn short_label(self) -> &'static str {
        match self {
            Self::State => "state",
            Self::Live => "live",
            Self::History => "history",
            Self::Account => "account",
            Self::Ask => "ask",
            Self::Subagents => "subagents",
        }
    }
}

/// What a user gets for one capability. The mark answers what they see and when
/// they see it; how RimZ obtains the figure stays out of it. A value folded from
/// a transcript tail and a value pushed by a native hook both read [`Full`] when
/// the surface is complete and current, and a native signal carrying half the
/// story reads [`Partial`].
///
/// [`Full`]: CapabilityLevel::Full
/// [`Partial`]: CapabilityLevel::Partial
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum CapabilityLevel {
    /// Complete and live: the capability reads the way it does on Claude Code.
    /// `note` names what the user gets, in their own terms.
    Full { note: &'static str },
    /// A working version with a stated limit — part of the detail, or the whole
    /// of it a beat late. `shows` is what lands, `limit` what the user can still
    /// see is missing.
    Partial {
        shows: &'static str,
        limit: &'static str,
    },
    /// Nothing to render for this capability; `reason` says why.
    Unsupported { reason: &'static str },
}

impl CapabilityLevel {
    pub const fn is_full(self) -> bool {
        matches!(self, Self::Full { .. })
    }

    pub const fn is_unsupported(self) -> bool {
        matches!(self, Self::Unsupported { .. })
    }

    /// The text the matrix prints after the capability label: what a full cell
    /// gives, what a partial cell still lacks, why an unsupported cell is empty.
    pub const fn detail(self) -> &'static str {
        match self {
            Self::Full { note } => note,
            Self::Partial { limit, .. } => limit,
            Self::Unsupported { reason } => reason,
        }
    }
}

/// Compile-time-complete user-facing capability claims for one adapter. Every
/// [`UserCapability`] appears exactly once; conformance checks each mark against
/// the [`CoverageAnnotations`] that back it, so a full claim always rests on
/// wired mechanism while a wired mechanism may still roll up to partial when the
/// user-visible result is incomplete or late.
#[derive(Clone, Copy, Debug)]
pub struct UserCoverage {
    pub state: CapabilityLevel,
    pub live: CapabilityLevel,
    pub history: CapabilityLevel,
    pub account: CapabilityLevel,
    pub ask: CapabilityLevel,
    pub subagents: CapabilityLevel,
}

impl UserCoverage {
    pub const fn get(self, capability: UserCapability) -> CapabilityLevel {
        match capability {
            UserCapability::State => self.state,
            UserCapability::Live => self.live,
            UserCapability::History => self.history,
            UserCapability::Account => self.account,
            UserCapability::Ask => self.ask,
            UserCapability::Subagents => self.subagents,
        }
    }

    pub fn iter(self) -> impl Iterator<Item = (UserCapability, CapabilityLevel)> {
        UserCapability::ALL
            .into_iter()
            .map(move |capability| (capability, self.get(capability)))
    }
}

/// Compile-time-complete lifecycle-signal support claims for one adapter.
#[derive(Clone, Copy, Debug)]
pub struct LifecycleAnnotations {
    pub registered: HookCoverage,
    pub turn_started: HookCoverage,
    pub turn_ended: HookCoverage,
    pub tool_used: HookCoverage,
    pub awaiting_input: HookCoverage,
    pub subagent_started: HookCoverage,
    pub subagent_stopped: HookCoverage,
    pub compacting: HookCoverage,
    pub compaction_ended: HookCoverage,
    pub ended: HookCoverage,
    pub lost: HookCoverage,
}

impl LifecycleAnnotations {
    pub const fn get(self, signal: LifecycleSignalKind) -> HookCoverage {
        match signal {
            LifecycleSignalKind::Registered => self.registered,
            LifecycleSignalKind::TurnStarted => self.turn_started,
            LifecycleSignalKind::TurnEnded => self.turn_ended,
            LifecycleSignalKind::ToolUsed => self.tool_used,
            LifecycleSignalKind::AwaitingInput => self.awaiting_input,
            LifecycleSignalKind::SubagentStarted => self.subagent_started,
            LifecycleSignalKind::SubagentStopped => self.subagent_stopped,
            LifecycleSignalKind::Compacting => self.compacting,
            LifecycleSignalKind::CompactionEnded => self.compaction_ended,
            LifecycleSignalKind::Ended => self.ended,
            LifecycleSignalKind::Lost => self.lost,
        }
    }

    pub fn iter(self) -> impl Iterator<Item = (LifecycleSignalKind, HookCoverage)> {
        LifecycleSignalKind::ALL
            .into_iter()
            .map(move |signal| (signal, self.get(signal)))
    }
}

/// How a native hook reply carries additive model context.
#[derive(Clone, Copy, Debug)]
pub enum HookContextReply {
    /// `PostToolUse` nests the text under `hookSpecificOutput.additionalContext`,
    /// echoing `hookEventName` when the agent requires it.
    HookSpecificOutput { event_name: bool },
    /// The post-tool `event` carries the text at the top level under `key`.
    TopLevel {
        event: &'static str,
        key: &'static str,
    },
    /// The pre-model-call `event` injects the text as one `systemMessage` step
    /// under `injectSteps`, which the next model call reads.
    InjectedSystemMessage { event: &'static str },
}

impl HookContextReply {
    /// The post-tool or pre-model-call event whose reply carries the context.
    pub fn event(self) -> &'static str {
        match self {
            Self::HookSpecificOutput { .. } => "PostToolUse",
            Self::TopLevel { event, .. } | Self::InjectedSystemMessage { event } => event,
        }
    }

    /// Whether the hook carries the stop rung too. An injected system message
    /// does not: Claude models under Antigravity read it and ignore it (agy 1.5.17
    /// capture), so the host keeps its interrupt at the deadline.
    pub fn carries_stop(self) -> bool {
        !matches!(self, Self::InjectedSystemMessage { .. })
    }
}

/// Static operational policy and runtime capability facts declared by each adapter.
///
/// A new field also takes a row in the capabilities table of `docs/internals/agents/adapter.md`
/// and a place in the derived spec table of `docs/internals/agents/plugin.md`.
#[derive(Clone, Copy, Debug)]
pub struct Capabilities {
    /// Whether the adapter reports session start and turn boundaries so RimZ
    /// can track turns across hooks, timers, and workflow runs.
    pub turn_lifecycle: TurnLifecycleReadiness,
    /// Which runtime-read lifecycle signals arrive from a native provider event
    /// rather than a derived source or not at all.
    pub native_signals: NativeLifecycleSignals,
    /// RimZ observes the agent's compactions (natively or derived), so soft
    /// compaction can track whether a reminder led to a compaction.
    pub observes_compaction: bool,
    /// RimZ reads the agent's live context fill (from hooks, statuslines,
    /// transcripts, or plugin context declarations).
    pub reads_live_context: bool,
    pub(in crate::agents) context_reading: super::context::reading::ContextReadingShape,
    /// Whether RimZ installs and manages the adapter's hooks, or hook wiring is
    /// self-managed with a user-facing reason.
    pub hook_install: HookInstallSupport,
    /// Whether the adapter publishes authoritative account-level dollars safe
    /// to enforce a provider-account budget.
    pub authoritative_account_spend: bool,
    /// Turn-end realtime-cost reconciliation policy when the hook carried no
    /// live dollar figure of its own.
    pub realtime_cost_reconciliation: RealtimeCostReconciliation,
    /// Whether RimZ reads the adapter's login state for account rows (logged-out
    /// status, login remediation, and plan labels).
    pub account_login_surface: bool,
    /// The reply shape when the agent accepts additive model context in a
    /// native hook reply; `None` when it has no such channel.
    pub hook_context: Option<HookContextReply>,
    /// Accepts additive model context in a native prompt-submit hook reply.
    pub prompt_context: bool,
    /// Renders its own ask UI in the pane — permission prompts, plan
    /// approvals, questions — so RimZ can mark the agent waiting while the
    /// prompt stays in the native UI. An agent without one (a process plugin
    /// whose manifest declares none) resolves the same ask neutrally with no
    /// waiting state: there is no native prompt to route the human to.
    /// Whether RimZ sees the agent's questions at all is its
    /// `IntegrationConcern::UserQuestion` coverage, not this flag.
    pub native_ask_ui: bool,
    /// Permission hooks precede the provider's automatic reviewer, rather
    /// than necessarily opening a human prompt.
    pub permission_before_auto_review: bool,
    /// Local transcript/rollout tail is a live context source refreshable
    /// outside hooks. Drives producer ticks and renderer transcript watches.
    pub transcript_tail_context: bool,
    /// The provider's context sidecar keeps its pre-compaction reading across
    /// a compaction until a later turn updates it, so an unbracketed non-auto
    /// usage-retiring close event falls back to sampling that sidecar onto
    /// `compaction_evidence` for the fold and `AgentState::attach_context` to
    /// retire by occupancy and call split when no opener captured it.
    pub context_lags_compaction: bool,
    /// Lifecycle hook events report context fill during the turn, so the
    /// smart-compaction reminder's repeat guard requires a fold-observed
    /// low-water reading under the seat's line in addition to a moved
    /// compaction count.
    pub lifecycle_reports_fill: bool,
    /// Registers its session lazily and/or routes hooks through a daemon, so
    /// an instance can be present without a stamped session. The sidebar binds
    /// such a session to its pane by cwd.
    pub registers_lazily: bool,
    /// A resume reports the provider's session start (a lifecycle hook under the resumed session
    /// id) before its first prompt, so a resume follow-up waits for that report instead of a
    /// timed hold, and fails at its deadline without it.
    pub reports_start_on_resume: bool,
    /// How the room host reads provider-local session observations, without
    /// executable hooks or RimZ store writes.
    pub local_session_discovery: LocalSessionDiscovery,
    /// Sessions route hooks through a per-user daemon that outlives any one
    /// conversation, so a new session may succeed another in the same pane
    /// before the reaper clears the stamp.
    pub daemon_hooked_sessions: bool,
    pub transcript_origin_override: bool,
    /// Provides an authoritative, identity-bearing direct account-usage
    /// probe. Scheduling uses this static declaration before provider work.
    pub direct_account_usage: bool,
    /// How co-resident roots are ordered when one agent process carries
    /// more than one conversation. Every same-instance conversation carries
    /// launch identity; only the selected occupant claims launch-derived
    /// handles. Without on-screen evidence, rested roots follow latest
    /// activity, independent of this policy.
    pub same_pane_session: SamePaneSessionPolicy,
    /// Remote-control surfaces the provider can host.
    pub remote_control: RemoteControlCapability,
    /// Whether the provider records each turn's model request as it starts, which the
    /// sidebar reads to tell a turn that reached the model from one held in the pane.
    pub request_start_record: RequestStartRecord,
    pub(in crate::agents) observations: DecoderObservations,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(in crate::agents) struct DecoderObservations {
    pub(in crate::agents) pre_tool_activity: bool,
    pub(in crate::agents) current_tool: bool,
    pub(in crate::agents) permission_tool: bool,
    pub(in crate::agents) plan_body: bool,
    pub(in crate::agents) plan_approval_ask: bool,
    pub(in crate::agents) question_ask: bool,
    pub(in crate::agents) queued_questions: bool,
    pub(in crate::agents) live_permission_mode: bool,
    pub(in crate::agents) session_end_reason: bool,
    pub(in crate::agents) request_retry: bool,
    pub(in crate::agents) native_child_lifecycle: bool,
    pub(in crate::agents) native_child_outcome: bool,
    pub(in crate::agents) native_child_cost: bool,
    pub(in crate::agents) background_shells: bool,
    pub(in crate::agents) background_scripts: bool,
}

/// Whether an adapter reports session start and turn boundaries so RimZ can
/// track turns across hooks, timers, and workflow runs.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum TurnLifecycleReadiness {
    /// The adapter reports session start and every turn boundary.
    Ready,
    /// Required lifecycle reporting is missing; `reason` is the user-facing
    /// gap shown in preflight refusals and plugin capability views.
    Unavailable { reason: &'static str },
}

impl TurnLifecycleReadiness {
    /// Whether the adapter reports session start and turn boundaries.
    pub const fn is_ready(self) -> bool {
        matches!(self, Self::Ready)
    }
}

/// Which runtime-read lifecycle signals arrive from a native provider event.
///
/// Covers only the five signals runtime policy reads; display checklists keep
/// their own full lifecycle-hook annotations on [`AgentSpec::lifecycle_hooks`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct NativeLifecycleSignals {
    /// A native provider hook reports each turn start.
    pub turn_started: bool,
    /// A native provider hook reports each turn end.
    pub turn_ended: bool,
    /// A native provider hook reports tool use.
    pub tool_used: bool,
    /// A native provider hook reports blocking user prompts.
    pub awaiting_input: bool,
    /// A native provider hook reports compaction completion.
    pub compaction_ended: bool,
}

/// Whether RimZ installs and manages an adapter's hooks, or the user wires
/// hooks outside RimZ.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum HookInstallSupport {
    /// RimZ installs, previews, audits, and uninstalls the adapter's hooks.
    Managed,
    /// Hooks are wired outside RimZ; `reason` is the user-facing message shown
    /// when an install, uninstall, or doctor check asks about hook wiring.
    SelfManaged { reason: &'static str },
}

/// How a turn end reconciles realtime session cost when the hook delivered no
/// dollar total of its own.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum RealtimeCostReconciliation {
    /// Do not price or reconcile realtime cost from the transcript.
    None,
    /// Recompute session cost from the transcript on turn end and replace any
    /// prior live figure, even when the transcript stat is unchanged.
    Replace,
    /// Reconcile upward from the transcript when the transcript stat changed
    /// or no live cost was recorded yet, without dragging down a higher live
    /// figure.
    Supplement,
}

/// A provider's own record of a turn's model request starting, read from its local
/// transcript into `AgentContext::recorded_request_at`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum RequestStartRecord {
    /// The provider writes no such record.
    Unrecorded,
    /// The provider writes the record from version `since` on, or from every version
    /// when `since` is `None`.
    Recorded {
        since: Option<crate::agents::version::CliVersion>,
    },
}

impl RequestStartRecord {
    /// Whether a session reporting `version` writes the record. A floor holds only for a
    /// reported version that parses and meets it.
    pub(super) fn covers(self, version: Option<&str>) -> bool {
        match self {
            Self::Unrecorded => false,
            Self::Recorded { since: None } => true,
            Self::Recorded { since: Some(floor) } => version
                .and_then(|version| version.parse::<crate::agents::version::CliVersion>().ok())
                .is_some_and(|version| version >= floor),
        }
    }
}

/// Provider-local session discovery performed by the room host.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum LocalSessionDiscovery {
    /// No provider-local discovery.
    Unsupported,
    /// Scan the provider store for admitted workspaces through
    /// `SessionCapability::discover_local_sessions`.
    FullScan,
    /// Read only what `PaneSessionDemand` names through
    /// `SessionCapability::discover_pane_sessions`. The full scan remains
    /// available to `rimz agents resume`.
    PerPane,
}

/// Pane ownership for root sessions hosted by one live agent process. The
/// policy selects the launch's current occupant; without on-screen evidence
/// it orders open turns and leaves rested-root ordering to activity.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SamePaneSessionPolicy {
    /// Among open turns, keep the earliest registered as the current occupant.
    KeepPrimary,
    /// With on-screen evidence, prefer open asks, then the later claim.
    /// Otherwise select the most recently registered among open turns.
    FollowLatest,
}

/// Static remote-control capability. Dynamic "enabled on this machine" state
/// lives on [`AgentDefinition`], because it may read provider
/// settings.
#[derive(Clone, Copy, Debug)]
pub struct RemoteControlCapability {
    /// Living pane sessions can be driven remotely.
    pub pane_sessions: bool,
    /// The provider can spawn background remote sessions without a local pane.
    pub background_sessions: bool,
}

impl AgentSpec {
    /// Declared support for one product concern.
    pub const fn concern_coverage(&self, concern: IntegrationConcern) -> ConcernCoverage {
        self.coverage.get(concern)
    }

    /// Whether RimZ installs and manages hooks this adapter executes.
    pub const fn has_wired_hook_install(&self) -> bool {
        matches!(self.capabilities.hook_install, HookInstallSupport::Managed)
    }

    /// User-facing reason shown when hook installation is unavailable.
    pub const fn hook_install_failure_detail(&self) -> Option<&'static str> {
        match self.capabilities.hook_install {
            HookInstallSupport::Managed => None,
            HookInstallSupport::SelfManaged { reason } => Some(reason),
        }
    }

    /// Whether this adapter publishes authoritative account-level dollars that
    /// can safely enforce a provider-account budget.
    pub fn has_authoritative_account_spend(&self) -> bool {
        self.capabilities.authoritative_account_spend
    }

    /// The kind as a typed identity — the one sanctioned mint of an
    /// [`AgentKind`](crate::ids::AgentKind) for a known adapter.
    pub fn kind_id(&self) -> crate::ids::AgentKind {
        crate::ids::AgentKind::new_unchecked(self.kind)
    }

    /// Whether a process `comm`/argv0 basename belongs to this agent: one of
    /// its declared process names (its own binary plus any launcher), including
    /// a declared name under a target-triple release-binary suffix. A name
    /// ending in `<version>` opts into a numeric version prefix, including
    /// the kernel's truncated process name.
    pub fn runs_as(&self, name: &str) -> bool {
        self.process_names
            .iter()
            .filter(|program| !program.contains('/'))
            .any(|program| names_process(name, program))
    }

    pub(super) fn runs_from_path(&self, program: &str) -> bool {
        let path = Path::new(program);
        let Some(parent) = path.parent() else {
            return false;
        };
        let Some(file) = path.file_name().and_then(|file| file.to_str()) else {
            return false;
        };
        self.process_names.iter().any(|entry| {
            entry
                .rsplit_once('/')
                .filter(|(dir, leaf)| !dir.is_empty() && !leaf.is_empty())
                .is_some_and(|(dir, leaf)| parent.ends_with(dir) && names_process(file, leaf))
        })
    }

    /// Whether a command basename launches this agent. This is distinct from
    /// [`runs_as`](Self::runs_as): a resolved executable may expose one name
    /// (`kiro-cli` for Kiro) while its kernel `comm` names the runtime
    /// instead. Target-triple suffix matching applies to each declared
    /// name rather than implicitly accepting the kind, so `antigravity` does
    /// not shadow the actual `agy` process. Only RimZ's `rimz agents exec
    /// <kind>` wrapper is matched by kind, in the registry's classifiers.
    pub fn launches_as(&self, name: &str) -> bool {
        self.bin_names
            .iter()
            .any(|program| program_names_kind(name, program))
    }

    /// The identity check to run against a candidate located by `name`, when
    /// `name` is one of this agent's ambiguous [`bin_names`](Self::bin_names).
    /// `None` for a provider-unique name, which discovery accepts on filename
    /// alone.
    pub(crate) fn ambiguous_bin_identity(&self, name: &str) -> Option<&BinIdentity> {
        self.bin_identity
            .as_ref()
            .filter(|identity| identity.ambiguous.contains(&name))
    }

    /// What the tool a tool-use payload names did to the workspace. The tool
    /// name rides `tool_name` in every provider's payload; a payload without
    /// one is [`ToolEffect::Observed`].
    pub(super) fn tool_effect(&self, payload: &Value) -> ToolEffect {
        payload
            .get("tool_name")
            .and_then(Value::as_str)
            .map_or(ToolEffect::Observed, |name| self.tools.effect(name))
    }

    /// A stable digest of a tool call's identity: its name plus its arguments.
    /// Returns `None` when the adapter declares no input key or the payload
    /// carries neither a name nor input there, keeping repeat detection off
    /// instead of falling back to an imprecise name-only key.
    pub fn tool_signature(&self, payload: &Value) -> Option<String> {
        let name = payload.get("tool_name").and_then(Value::as_str)?.trim();
        if name.is_empty() {
            return None;
        }
        let input = payload.get(self.tools.input_key?)?;
        let mut hasher = Sha256::new();
        hasher.update(name.as_bytes());
        hasher.update([0]);
        hasher.update(serde_json::to_vec(input).ok()?);
        let digest = hasher.finalize();
        Some(
            digest[..8]
                .iter()
                .map(|byte| format!("{byte:02x}"))
                .collect(),
        )
    }

    /// Whether a pre-tool-use payload names a blocking ask tool.
    pub fn blocking_tool_kind(&self, tool_name: Option<&str>) -> Option<AskKind> {
        let name = tool_name?;
        self.tools
            .blocking
            .iter()
            .find_map(|(tool, kind)| (*tool == name).then_some(*kind))
    }

    pub fn may_supply(&self, class: ValueClass) -> bool {
        match class {
            ValueClass::Card(CardValue::ContextGauge | CardValue::ContextTokens) => !matches!(
                self.capabilities.context_reading,
                super::context::reading::ContextReadingShape::None
            ),
            ValueClass::Card(CardValue::QueuedQuestion) => {
                self.capabilities.observations.queued_questions
            }
            ValueClass::Card(CardValue::CurrentTool) => self.capabilities.observations.current_tool,
            ValueClass::Card(CardValue::PermissionTool) => {
                self.capabilities.observations.permission_tool
            }
            ValueClass::Card(CardValue::PlanBody) => self.capabilities.observations.plan_body,
            ValueClass::Card(CardValue::LivePermissionMode) => {
                self.capabilities.observations.live_permission_mode
            }
            ValueClass::Card(CardValue::SessionEndReason) => {
                self.capabilities.observations.session_end_reason
            }
            ValueClass::Card(CardValue::RequestRetry) => {
                self.capabilities.observations.request_retry
            }
            ValueClass::Card(
                CardValue::Model
                | CardValue::Effort
                | CardValue::ContextWindow
                | CardValue::Cost
                | CardValue::Description
                | CardValue::CacheGuidance,
            ) => true,
            ValueClass::SubAgent(
                SubAgentValue::Model
                | SubAgentValue::Effort
                | SubAgentValue::Tokens
                | SubAgentValue::Cost,
            ) => true,
            ValueClass::SubAgent(SubAgentValue::Outcome) => {
                self.capabilities.observations.native_child_outcome
            }
            ValueClass::Panel(ProviderPanelValue::Plan) => {
                self.capabilities.account_login_surface
                    || matches!(
                        self.capabilities.context_reading,
                        super::context::reading::ContextReadingShape::Uniform(
                            super::context::reading::ChannelReadingShape::PluginWire
                        )
                    )
            }
            ValueClass::Panel(
                ProviderPanelValue::Version
                | ProviderPanelValue::UsageWindows
                | ProviderPanelValue::Credits
                | ProviderPanelValue::SpendingStats
                | ProviderPanelValue::ResetForecast,
            ) => true,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ValueState {
    Unsupported,
    Pending,
    Reported,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum CardValue {
    ContextGauge,
    ContextTokens,
    Model,
    Effort,
    ContextWindow,
    Cost,
    Description,
    CacheGuidance,
    QueuedQuestion,
    CurrentTool,
    PermissionTool,
    PlanBody,
    LivePermissionMode,
    SessionEndReason,
    RequestRetry,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SubAgentValue {
    Model,
    Effort,
    Tokens,
    Cost,
    Outcome,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ProviderPanelValue {
    Version,
    Plan,
    UsageWindows,
    Credits,
    SpendingStats,
    ResetForecast,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ValueClass {
    Card(CardValue),
    SubAgent(SubAgentValue),
    Panel(ProviderPanelValue),
}

pub fn value_state_for_kind(kind: &str, class: ValueClass, reported: bool) -> ValueState {
    if reported {
        return ValueState::Reported;
    }
    if super::registry::spec_by_kind(kind).is_none_or(|spec| spec.may_supply(class)) {
        ValueState::Pending
    } else {
        ValueState::Unsupported
    }
}

fn names_process(name: &str, pattern: &str) -> bool {
    match pattern.strip_suffix("<version>") {
        Some(prefix) => name
            .strip_prefix(prefix)
            .is_some_and(|version| version.starts_with(|ch: char| ch.is_ascii_digit())),
        None => program_names_kind(name, pattern),
    }
}

#[cfg(test)]
mod tests;
