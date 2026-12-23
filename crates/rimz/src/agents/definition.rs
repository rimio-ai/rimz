use std::path::Path;

use serde::{Deserialize, Serialize};
use serde_json::Value;
use sha2::{Digest, Sha256};

use super::lifecycle::{AskKind, LifecycleSignalKind, ToolEffect};
use super::{LaunchPreset, PresetArgMatcher, PresetErr, PresetField};
use crate::pane::keys::KeyStep;

#[cfg(unix)]
const HOOK_ENV_RESTORED: &str = "RIMZ_HOOK_ENV_RESTORED";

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

fn encode_durable_mode(mode: PermissionMode) -> (PermissionMode, bool) {
    match mode {
        PermissionMode::AutoApprove => (PermissionMode::Auto, true),
        other => (other, false),
    }
}

fn decode_durable_mode(mode: PermissionMode, auto_approve: bool) -> PermissionMode {
    if auto_approve && matches!(mode, PermissionMode::Auto | PermissionMode::AutoApprove) {
        PermissionMode::AutoApprove
    } else {
        mode
    }
}

pub(crate) mod durable_opt_mode {
    use super::{PermissionMode, decode_durable_mode, encode_durable_mode};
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
        let (mode, auto_approve) = value
            .map(encode_durable_mode)
            .map_or((None, false), |(mode, auto_approve)| {
                (Some(mode), auto_approve)
            });
        Wire { mode, auto_approve }.serialize(serializer)
    }

    pub(crate) fn deserialize<'de, D: Deserializer<'de>>(
        deserializer: D,
    ) -> Result<Option<PermissionMode>, D::Error> {
        let wire = Wire::deserialize(deserializer)?;
        Ok(wire
            .mode
            .map(|mode| decode_durable_mode(mode, wire.auto_approve))
            .or_else(|| wire.auto_approve.then_some(PermissionMode::AutoApprove)))
    }
}

pub(crate) mod durable_permission_mode {
    use super::{PermissionMode, decode_durable_mode, encode_durable_mode};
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
        let (permission_mode, auto_approve) = encode_durable_mode(*value);
        Wire {
            permission_mode,
            auto_approve,
        }
        .serialize(serializer)
    }

    pub(crate) fn deserialize<'de, D: Deserializer<'de>>(
        deserializer: D,
    ) -> Result<PermissionMode, D::Error> {
        let wire = Wire::deserialize(deserializer)?;
        Ok(decode_durable_mode(wire.permission_mode, wire.auto_approve))
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Toggle {
    On,
    Off,
    Auto,
}

impl Toggle {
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

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum SkippedPresetField {
    AutoCompact(String),
    Effort {
        value: String,
        reason: Option<&'static str>,
    },
    EffortNeedsModel(String),
    EffortNeedsModelSwitch(String),
    EffortLowered {
        value: String,
        level: &'static str,
    },
    Fast {
        alternative: Option<&'static str>,
    },
    FastOff {
        fix: &'static str,
    },
    CodeMode,
}

#[derive(Clone, Copy, Debug)]
pub struct LaunchSpec {
    pub(super) definitions: DefinitionSpec,
    pub program: Option<&'static str>,
    pub fixed_args: &'static [&'static str],
    pub prompt: PromptStyle,
    pub resume: Option<SessionCommand>,
    pub resume_prompt: PromptStyle,
    pub picker: Option<&'static [&'static str]>,
    pub fork: Option<SessionCommand>,
    pub restores_session_model: bool,
    pub model_session_step: bool,
    pub model_dependent_flags: &'static [&'static str],
    pub permission: LaunchPermissionArgs,
    pub max_turn_flag: Option<&'static str>,
    pub(super) native_auto_compact: bool,
    pub presets: PresetMatchers,
    pub long_cache_env: Option<(&'static str, &'static str)>,
    pub no_session_flags: &'static [&'static str],
}

pub(crate) const CANONICAL_EFFORT_SCALE: &[&str] = &[
    "none", "minimal", "low", "medium", "high", "xhigh", "max", "ultra",
];

pub(crate) fn canonical_effort_rank(level: &str) -> Option<(usize, &'static str)> {
    CANONICAL_EFFORT_SCALE
        .iter()
        .enumerate()
        .find_map(|(rank, &known)| (known == level).then_some((rank, known)))
}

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

    pub(crate) fn builtin_models(self) -> &'static [DefinitionModel] {
        self.definitions.models
    }

    pub(crate) fn builtin_prefixes(self) -> &'static [&'static str] {
        self.definitions.prefixes
    }

    pub(crate) fn kind_default_effort(self) -> Option<&'static str> {
        self.definitions.effort
    }

    pub(crate) fn has_dynamic_aliases(self) -> bool {
        self.definitions.dynamic_aliases
    }

    pub(crate) fn foreign_prefix_ceiling(self, model: &str) -> Option<&'static str> {
        self.definitions
            .foreign_prefixes
            .iter()
            .find(|(prefix, _)| model.starts_with(prefix))
            .map(|(_, ceiling)| *ceiling)
    }

    pub(crate) fn checked_effort_values(self) -> Option<&'static [&'static str]> {
        match self.static_preset_matcher(PresetField::Effort) {
            Some(StaticPresetMatcher::ValueFlag { values, .. }) => Some(values),
            _ => None,
        }
    }

    pub fn fork_command(self, session_id: &str) -> Option<Vec<String>> {
        self.fork.map(|command| command.render(session_id))
    }

    pub fn permission_args(self, mode: PermissionMode) -> Vec<String> {
        let args = match self.permission.transport_mode(mode) {
            PermissionMode::Ask => self.permission.ask,
            PermissionMode::Auto | PermissionMode::AutoApprove => self.permission.auto,
            PermissionMode::Yolo => self.permission.yolo,
            PermissionMode::Plan => self.permission.plan,
        };
        args.iter().map(|arg| (*arg).to_owned()).collect()
    }

    pub(crate) fn permission_env(
        self,
        mode: PermissionMode,
    ) -> Option<(&'static str, &'static str)> {
        let env = self.permission.env?;
        env.value(self.permission.transport_mode(mode))
            .map(|value| (env.key, value))
    }

    pub(crate) fn unsupported_preset_reason(self, field: PresetField) -> Option<&'static str> {
        match field {
            PresetField::Model => self.presets.model_unsupported_reason,
            PresetField::Effort => self.presets.effort_unsupported_reason,
            PresetField::AutoCompact | PresetField::SystemPromptFile => None,
        }
    }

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

    pub fn takes_system_prompt(self) -> bool {
        self.preset_arg_matcher(PresetField::SystemPromptFile)
            .is_some()
    }

    pub fn supports_preset(self, field: PresetField) -> bool {
        (matches!(field, PresetField::Model | PresetField::Effort) && self.model_session_step)
            || self.preset_arg_matcher(field).is_some()
    }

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

    pub(crate) fn normalize_preset(
        self,
        kind: &str,
        mut preset: LaunchPreset,
        models: &crate::config::models::ModelsConfig,
    ) -> (LaunchPreset, Vec<SkippedPresetField>) {
        let model = preset.model.clone();
        let mut skipped: Vec<_> = self
            .lower_max_effort(kind, &mut preset, model.as_deref(), models)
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
            preset.fast = None;
        }
        (preset, skipped)
    }

    pub(crate) fn drop_refused_effort(
        self,
        kind: &str,
        preset: &mut LaunchPreset,
        model: Option<&str>,
        models: &crate::config::models::ModelsConfig,
    ) -> Option<SkippedPresetField> {
        let model = model?;
        if !self.supports_preset(PresetField::Effort) || models.takes_effort(kind, Some(model)) {
            return None;
        }
        preset
            .effort
            .take()
            .filter(|value| !value.is_empty())
            .map(|value| SkippedPresetField::Effort {
                value,
                reason: None,
            })
    }

    pub(super) fn effort_range(
        self,
        kind: &str,
        model: Option<&str>,
        models: &crate::config::models::ModelsConfig,
    ) -> Option<&'static [&'static str]> {
        let Some(StaticPresetMatcher::ValueFlag { values, .. }) =
            self.static_preset_matcher(PresetField::Effort)
        else {
            return None;
        };
        let slice = match models
            .effort_ceiling(kind, model)
            .and_then(|cap| values.iter().position(|level| *level == cap))
        {
            Some(idx) => &values[..=idx],
            None => values,
        };
        (!slice.is_empty()).then_some(slice)
    }

    pub(crate) fn clamp_effort_to_range(
        self,
        kind: &str,
        preset: &mut LaunchPreset,
        model: Option<&str>,
        models: &crate::config::models::ModelsConfig,
    ) -> Option<SkippedPresetField> {
        let current = preset.effort.as_deref()?;
        let (current_rank, _) = canonical_effort_rank(current)?;
        if let Some(range) = self.effort_range(kind, model, models) {
            if range.contains(&current) {
                return None;
            }
            let target = range
                .iter()
                .copied()
                .filter_map(|level| {
                    canonical_effort_rank(level)
                        .filter(|&(rank, _)| rank <= current_rank)
                        .map(|(rank, _)| (rank, level))
                })
                .max_by_key(|(rank, _)| *rank)
                .map_or(range[0], |(_, level)| level);
            let value = preset.effort.replace(target.to_owned())?;
            return Some(SkippedPresetField::EffortLowered {
                value,
                level: target,
            });
        }
        if !self.supports_preset(PresetField::Effort) {
            return None;
        }
        let cap = models.effort_ceiling(kind, model)?;
        let (cap_rank, _) = canonical_effort_rank(cap)?;
        if current_rank <= cap_rank {
            return None;
        }
        let value = preset.effort.replace(cap.to_owned())?;
        Some(SkippedPresetField::EffortLowered { value, level: cap })
    }

    pub(super) fn max_effort_runs_as(
        self,
        kind: &str,
        model: Option<&str>,
        models: &crate::config::models::ModelsConfig,
    ) -> Option<&'static str> {
        if !self.supports_preset(PresetField::Effort) {
            return None;
        }
        if let Some(cap) = models.effort_ceiling(kind, model) {
            let (cap_rank, _) = canonical_effort_rank(cap)?;
            let (max_rank, _) = canonical_effort_rank("max")?;
            return (cap_rank < max_rank).then_some(cap);
        }
        let Some(StaticPresetMatcher::ValueFlag { values, .. }) =
            self.static_preset_matcher(PresetField::Effort)
        else {
            return None;
        };
        if values.contains(&"max") {
            return None;
        }
        values.last().copied()
    }

    fn lower_max_effort(
        self,
        kind: &str,
        preset: &mut LaunchPreset,
        model: Option<&str>,
        models: &crate::config::models::ModelsConfig,
    ) -> Option<SkippedPresetField> {
        if preset.effort.as_deref() != Some("max") {
            return None;
        }
        let level = self.max_effort_runs_as(kind, model, models)?;
        let value = preset.effort.replace(level.to_owned())?;
        Some(SkippedPresetField::EffortLowered { value, level })
    }

    pub fn strip_fast_args(self, args: &mut Vec<String>) {
        let FastSwitch::Args { on, off } = self.presets.fast else {
            return;
        };
        strip_exact_args(args, on);
        strip_exact_args(args, off);
    }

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
pub(crate) struct DefinitionModel {
    pub name: &'static str,
    pub id: &'static str,
    pub effort: Option<&'static str>,
    pub max_effort: Option<&'static str>,
    pub takes_effort: bool,
    pub display_tier: Option<crate::config::tiers::ModelTier>,
}

type ToolRenderer<T> = fn(&super::tools::ToolSet, &[&str]) -> T;

#[derive(Clone, Copy, Debug)]
pub(super) enum DefinitionTools {
    Unsupported,
    Ignored,
    Required(ToolRenderer<Result<Vec<String>, super::tools::ToolErr>>),
    Optional(ToolRenderer<(Vec<String>, Vec<super::tools::ToolNotice>)>),
    RequiredFile(ToolRenderer<Vec<super::tools::ToolNotice>>),
}

#[derive(Clone, Copy, Debug)]
pub(super) struct DefinitionSpec {
    pub variants: &'static [Variant],
    pub effort: Option<&'static str>,
    pub models: &'static [DefinitionModel],
    pub runs_other_providers_models: bool,
    pub prefixes: &'static [&'static str],
    pub foreign_prefixes: &'static [(&'static str, &'static str)],
    pub home_series: Option<&'static str>,
    pub line_names: &'static [&'static str],
    pub tools: DefinitionTools,
    pub(crate) prompt_appends: bool,
    pub(crate) dynamic_aliases: bool,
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
        dynamic_aliases: false,
    };
}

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
    Positional,
    Flag(&'static str),
    JoinedFlag(&'static str),
    FlagWithSuffix {
        flag: &'static str,
        suffix: &'static [&'static str],
    },
}

impl PromptStyle {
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

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) struct PermissionEnv {
    pub(super) key: &'static str,
    pub(super) ask: Option<&'static str>,
    pub(super) auto: Option<&'static str>,
    pub(super) yolo: Option<&'static str>,
    pub(super) plan: Option<&'static str>,
}

impl PermissionEnv {
    const fn value(self, mode: PermissionMode) -> Option<&'static str> {
        match mode {
            PermissionMode::Ask => self.ask,
            PermissionMode::Auto | PermissionMode::AutoApprove => self.auto,
            PermissionMode::Yolo => self.yolo,
            PermissionMode::Plan => self.plan,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum AutoApproveSupport {
    Unsupported,
    DelayedPress,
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

    pub const fn auto_approve_eligible(self) -> bool {
        matches!(self.auto_approve, AutoApproveSupport::DelayedPress)
    }

    pub const fn transport_mode(self, mode: PermissionMode) -> PermissionMode {
        match (mode, self.auto_approve) {
            (PermissionMode::AutoApprove, AutoApproveSupport::RunsAsYolo) => PermissionMode::Yolo,
            _ => mode,
        }
    }

    pub fn of_kind(kind: &str) -> Self {
        super::registry::spec_by_kind(kind).map_or(Self::EMPTY, |spec| spec.launch.permission)
    }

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
    pub(super) model_unsupported_reason: Option<&'static str>,
    pub effort: Option<StaticPresetMatcher>,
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

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum FastSwitch {
    Args {
        on: &'static [&'static str],
        off: &'static [&'static str],
    },
    ExtensionEnv,
    Unsupported {
        fix: &'static str,
        off_fix: Option<&'static str>,
    },
}

impl FastSwitch {
    pub const NONE: Self = Self::Unsupported {
        fix: "launch without --fast",
        off_fix: None,
    };
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum CodeModeSwitch {
    Supported {
        tools: &'static [&'static str],
        without_tools: &'static [&'static str],
        env: Option<(&'static str, &'static str)>,
        off_env: Option<(&'static str, &'static str)>,
        off_exclude: Option<(&'static [&'static str], &'static str)>,
    },
    Args {
        on: &'static [&'static str],
        off: &'static [&'static str],
    },
    Config {
        marker: &'static str,
    },
    Unsupported,
}

impl CodeModeSwitch {
    pub(super) fn tools(self, on: bool) -> &'static [&'static str] {
        match self {
            Self::Supported { tools, .. } if on => tools,
            _ => &[],
        }
    }

    pub fn env(self, on: bool) -> Option<(&'static str, &'static str)> {
        match self {
            Self::Supported { env, .. } if on => env,
            Self::Supported { off_env, .. } => off_env,
            Self::Args { .. } | Self::Config { .. } | Self::Unsupported => None,
        }
    }

    pub fn exclude_off(self, argv: &mut Vec<String>) {
        let Self::Supported {
            off_exclude: Some((flags, tool)),
            ..
        } = self
        else {
            return;
        };
        let is_flag = |arg: &String| flags.contains(&arg.as_str());
        while argv.last().is_some_and(is_flag) {
            argv.pop();
        }
        match argv.iter().rposition(is_flag) {
            Some(at) => {
                let list = &mut argv[at + 1];
                if !list.split(',').any(|entry| entry == tool) {
                    if !list.is_empty() {
                        list.push(',');
                    }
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
    AgentFile(&'static str),
}

#[derive(Clone, Copy, Debug)]
pub struct BinIdentity {
    pub ambiguous: &'static [&'static str],
    pub verify: fn(&str, &str) -> bool,
}

#[derive(Debug)]
pub struct AgentSpec {
    pub kind: &'static str,
    pub aliases: &'static [&'static str],
    pub display_name: &'static str,
    pub brand: Brand,
    pub plan_label: PlanLabel,
    pub plan_capacities: Option<PlanCapacities>,
    pub expected_windows: &'static [&'static str],
    pub tools: ToolClassification,
    pub capabilities: Capabilities,
    pub coverage: CoverageAnnotations,
    pub user_coverage: UserCoverage,
    pub lifecycle_hooks: LifecycleAnnotations,
    pub default_context_window: Option<u64>,
    pub default_model: Option<&'static str>,
    pub process_names: &'static [&'static str],
    pub bin_names: &'static [&'static str],
    pub bin_identity: Option<BinIdentity>,
    pub extra_bin_dirs: &'static [&'static str],
    pub thread_key: ThreadKey,
    pub launch: LaunchSpec,
    pub(super) actions: super::ActionRecipes,
    pub host_skills: super::skills::HostSkills,
    pub tool_rules: super::skills::ToolRules,
}

pub struct AgentDefinition {
    core: &'static dyn super::capabilities::AgentIntegration,
}

#[derive(Debug, thiserror::Error)]
#[error("invalid agent definition `{kind}`: {reason}")]
pub(super) struct DefinitionValidationError {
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

    pub fn plan_deliver(
        &self,
        request: super::DeliverRequest,
    ) -> super::ActionPlan<&'static [KeyStep]> {
        self.spec().actions.plan_deliver(request)
    }

    pub fn plan_compact(
        &self,
        request: super::CompactRequest,
    ) -> super::ActionPlan<super::CompactRecipe> {
        self.spec().actions.plan_compact(request)
    }

    pub fn rides_agent_file(&self) -> bool {
        matches!(
            self.spec()
                .launch
                .preset_arg_matcher(PresetField::SystemPromptFile),
            Some(PresetArgMatcher::AgentFile(_))
        )
    }

    pub fn context_owner_start(&self) -> Option<jiff::Timestamp> {
        context_owner_start_with(
            self.spec(),
            crate::utils::env::var("RIMZ_AGENT_PID").ok().as_deref(),
            crate::proc::comm,
            crate::proc::process_start,
        )
    }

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

    pub(super) fn validate(&self) -> Result<(), DefinitionValidationError> {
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
    pub fn render_preset(&self, preset: &LaunchPreset) -> Result<Vec<String>, PresetErr> {
        self.launch.render_preset(self.kind, preset)
    }
}

const TARGET_TRIPLE_ARCH_PREFIXES: &[&str] = &[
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
    TARGET_TRIPLE_ARCH_PREFIXES.iter().any(|arch| {
        rest == *arch
            || rest
                .strip_prefix(arch)
                .is_some_and(|tail| tail.starts_with('-'))
    })
}

#[derive(Clone, Copy, Debug)]
pub enum ThreadKey {
    PerFile,
    SessionDir,
}

#[derive(Debug)]
pub struct Brand {
    pub emblem: Option<&'static str>,
    pub color: u8,
    pub color_rgb: (u8, u8, u8),
}

#[derive(Debug)]
pub enum PlanLabel {
    Prefixed {
        prefix: &'static str,
    },
    NamedTiers {
        prefix: &'static str,
        tiers: &'static [(&'static str, &'static str)],
    },
    TitleCaseOnly,
}

impl PlanLabel {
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

#[derive(Debug)]
pub struct PlanCapacities {
    pub unit: &'static str,
    pub plans: &'static [PlanCapacity],
}

#[derive(Debug)]
pub struct PlanCapacity {
    pub key: &'static str,
    pub tiers: &'static [&'static str],
    pub units: u32,
}

impl PlanCapacities {
    fn resolve(&self, tier: &str) -> Option<&PlanCapacity> {
        self.plans.iter().find(|plan| plan.tiers.contains(&tier))
    }

    pub(crate) fn contains_key(&self, key: &str) -> bool {
        self.plans.iter().any(|plan| plan.key == key)
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum PlanCapacitySource {
    Builtin,
    Override,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ResolvedPlanCapacity {
    pub key: &'static str,
    pub units: u32,
    pub unit: &'static str,
    pub source: PlanCapacitySource,
    pub until: Option<jiff::civil::Date>,
}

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

#[derive(Debug)]
pub struct ToolClassification {
    pub input_key: Option<&'static str>,
    pub mutating: &'static [&'static str],
    pub editing: &'static [&'static str],
    pub blocking: &'static [(&'static str, AskKind)],
}

impl ToolClassification {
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

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ConcernCoverage {
    Wired {
        via: &'static str,
    },
    Partial {
        via: &'static str,
        gap: &'static str,
    },
    Unsupported {
        reason: &'static str,
    },
}

impl ConcernCoverage {
    #[cfg(test)]
    pub(super) const fn is_wired(self) -> bool {
        matches!(self, Self::Wired { .. })
    }

    #[cfg(test)]
    pub(super) const fn detail(self) -> &'static str {
        match self {
            Self::Wired { via } => via,
            Self::Partial { gap, .. } => gap,
            Self::Unsupported { reason } => reason,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum HookCoverage {
    Native {
        event: &'static str,
    },
    Derived {
        via: &'static str,
        gap: &'static str,
    },
    Absent {
        reason: &'static str,
    },
}

impl HookCoverage {
    #[cfg(test)]
    pub const fn is_native(self) -> bool {
        matches!(self, Self::Native { .. })
    }

    #[cfg(test)]
    pub(super) const fn detail(self) -> &'static str {
        match self {
            Self::Native { event } => event,
            Self::Derived { gap, .. } => gap,
            Self::Absent { reason } => reason,
        }
    }
}

#[derive(Clone, Copy, Debug)]
pub struct CoverageAnnotations {
    pub turn_lifecycle: ConcernCoverage,
    pub permission: ConcernCoverage,
    pub plan_approval: ConcernCoverage,
    pub user_question: ConcernCoverage,
    pub answer: ConcernCoverage,
    pub compaction: ConcernCoverage,
    pub subagents: ConcernCoverage,
    pub launch_reminders: ConcernCoverage,
    pub background_parking: ConcernCoverage,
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
    pub(super) const fn get(self, concern: IntegrationConcern) -> ConcernCoverage {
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

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum UserCapability {
    State,
    Live,
    History,
    Account,
    Ask,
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

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum CapabilityLevel {
    Full {
        note: &'static str,
    },
    Partial {
        shows: &'static str,
        limit: &'static str,
    },
    Unsupported {
        reason: &'static str,
    },
}

impl CapabilityLevel {
    #[cfg(test)]
    pub(super) const fn is_full(self) -> bool {
        matches!(self, Self::Full { .. })
    }

    #[cfg(test)]
    pub(super) const fn is_unsupported(self) -> bool {
        matches!(self, Self::Unsupported { .. })
    }

    #[cfg(test)]
    pub(super) const fn detail(self) -> &'static str {
        match self {
            Self::Full { note } => note,
            Self::Partial { limit, .. } => limit,
            Self::Unsupported { reason } => reason,
        }
    }
}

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
    pub(super) const fn get(self, capability: UserCapability) -> CapabilityLevel {
        match capability {
            UserCapability::State => self.state,
            UserCapability::Live => self.live,
            UserCapability::History => self.history,
            UserCapability::Account => self.account,
            UserCapability::Ask => self.ask,
            UserCapability::Subagents => self.subagents,
        }
    }

    #[cfg(test)]
    pub(super) fn iter(self) -> impl Iterator<Item = (UserCapability, CapabilityLevel)> {
        UserCapability::ALL
            .into_iter()
            .map(move |capability| (capability, self.get(capability)))
    }
}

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
    pub(super) const fn get(self, signal: LifecycleSignalKind) -> HookCoverage {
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

#[derive(Clone, Copy, Debug)]
pub enum HookContextReply {
    HookSpecificOutput {
        event_name: bool,
    },
    TopLevel {
        event: &'static str,
        key: &'static str,
    },
    InjectedSystemMessage {
        event: &'static str,
    },
}

impl HookContextReply {
    pub fn event(self) -> &'static str {
        match self {
            Self::HookSpecificOutput { .. } => "PostToolUse",
            Self::TopLevel { event, .. } | Self::InjectedSystemMessage { event } => event,
        }
    }

    pub fn carries_stop(self) -> bool {
        !matches!(self, Self::InjectedSystemMessage { .. })
    }
}

#[derive(Clone, Copy, Debug)]
pub struct Capabilities {
    pub turn_lifecycle: TurnLifecycleReadiness,
    pub native_signals: NativeLifecycleSignals,
    pub observes_compaction: bool,
    pub reads_live_context: bool,
    pub(in crate::agents) context_reading: super::context::reading::ContextReadingShape,
    pub hook_install: HookInstallSupport,
    pub authoritative_account_spend: bool,
    pub realtime_cost_reconciliation: RealtimeCostReconciliation,
    pub account_login_surface: bool,
    pub hook_context: Option<HookContextReply>,
    pub prompt_context: bool,
    pub native_ask_ui: bool,
    pub permission_before_auto_review: bool,
    pub transcript_tail_context: bool,
    pub context_lags_compaction: bool,
    pub lifecycle_reports_fill: bool,
    pub registers_lazily: bool,
    pub reports_start_on_resume: bool,
    pub local_session_discovery: LocalSessionDiscovery,
    pub daemon_hooked_sessions: bool,
    pub transcript_origin_override: bool,
    pub direct_account_usage: bool,
    pub same_pane_session: SamePaneSessionPolicy,
    pub remote_control: RemoteControlCapability,
    pub request_start_record: RequestStartRecord,
    #[cfg_attr(
        not(feature = "testkit"),
        expect(dead_code, reason = "read only by sidebar::scenario under testkit")
    )]
    pub(in crate::agents) allows_scenario_set_model: bool,
    pub(in crate::agents) observations: DecoderObservations,
}

#[cfg(feature = "testkit")]
impl Capabilities {
    pub(crate) const fn allows_scenario_set_model(&self) -> bool {
        self.allows_scenario_set_model
    }

    pub(crate) const fn observes_native_child_lifecycle(&self) -> bool {
        self.observations.native_child_lifecycle
    }

    pub(crate) const fn observes_question_ask(&self) -> bool {
        self.observations.question_ask
    }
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

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum TurnLifecycleReadiness {
    Ready,
    Unavailable { reason: &'static str },
}

impl TurnLifecycleReadiness {
    pub const fn is_ready(self) -> bool {
        matches!(self, Self::Ready)
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct NativeLifecycleSignals {
    pub turn_started: bool,
    pub turn_ended: bool,
    pub tool_used: bool,
    pub awaiting_input: bool,
    pub compaction_ended: bool,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum HookInstallSupport {
    Managed,
    SelfManaged { reason: &'static str },
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum RealtimeCostReconciliation {
    None,
    Replace,
    Supplement,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum RequestStartRecord {
    Unrecorded,
    Recorded {
        since: Option<crate::agents::version::CliVersion>,
    },
}

impl RequestStartRecord {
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

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum LocalSessionDiscovery {
    Unsupported,
    FullScan,
    PerPane,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SamePaneSessionPolicy {
    KeepPrimary,
    FollowLatest,
}

#[derive(Clone, Copy, Debug)]
pub struct RemoteControlCapability {
    pub pane_sessions: bool,
    pub background_sessions: bool,
}

impl AgentSpec {
    pub const fn has_wired_hook_install(&self) -> bool {
        matches!(self.capabilities.hook_install, HookInstallSupport::Managed)
    }

    pub const fn hook_install_failure_detail(&self) -> Option<&'static str> {
        match self.capabilities.hook_install {
            HookInstallSupport::Managed => None,
            HookInstallSupport::SelfManaged { reason } => Some(reason),
        }
    }

    pub fn has_authoritative_account_spend(&self) -> bool {
        self.capabilities.authoritative_account_spend
    }

    pub fn kind_id(&self) -> crate::ids::AgentKind {
        crate::ids::AgentKind::new_unchecked(self.kind)
    }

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

    pub fn launches_as(&self, name: &str) -> bool {
        self.bin_names
            .iter()
            .any(|program| program_names_kind(name, program))
    }

    pub(crate) fn ambiguous_bin_identity(&self, name: &str) -> Option<&BinIdentity> {
        self.bin_identity
            .as_ref()
            .filter(|identity| identity.ambiguous.contains(&name))
    }

    pub(super) fn tool_effect(&self, payload: &Value) -> ToolEffect {
        payload
            .get("tool_name")
            .and_then(Value::as_str)
            .map_or(ToolEffect::Observed, |name| self.tools.effect(name))
    }

    pub(super) fn tool_signature(&self, payload: &Value) -> Option<String> {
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
