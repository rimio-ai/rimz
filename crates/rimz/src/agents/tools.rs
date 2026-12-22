use super::definition::{CodeModeSwitch, DefinitionSpec, DefinitionTools};
use super::{all_definitions, spec_by_kind};

pub(super) const PI_TOOL_NAMES: &[(&str, &str)] = &[
    ("Bash", "bash"),
    ("Read", "read"),
    ("Edit", "edit"),
    ("MultiEdit", "edit"),
    ("Write", "write"),
    ("Grep", "grep"),
    ("Glob", "find"),
    ("LS", "ls"),
    ("AskUserQuestion", "ask_user_question"),
    ("powershell", "powershell"),
];

pub(crate) fn canonical_tool_name(name: &str) -> &str {
    PI_TOOL_NAMES
        .iter()
        .find_map(|&(canonical, native)| (name == native).then_some(canonical))
        .unwrap_or(name)
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ToolSet {
    bases: Vec<String>,
    agent_types: Vec<String>,
    restrictions: Vec<String>,
    rimz: Option<Vec<crate::config::RimzEntry>>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum ToolNotice {
    Dropped(Vec<String>),
    Restrictions(Vec<String>),
    NotApplied,
}

#[derive(Debug, thiserror::Error)]
pub(crate) enum ToolErr {
    #[error("invalid tool entry `{entry}`: expected a tool name")]
    Invalid { entry: String },
    #[error("unknown subagent type `{name}`; known types: {known}")]
    UnknownAgent { name: String, known: String },
    #[error("`{entry}` in `tools:` {reason}")]
    Refused { entry: String, reason: &'static str },
}

impl ToolSet {
    pub(crate) fn parse(entries: &[String]) -> Result<Self, ToolErr> {
        let mut tools = Self {
            bases: Vec::new(),
            agent_types: Vec::new(),
            restrictions: Vec::new(),
            rimz: None,
        };
        for entry in entries {
            let entry_text = entry.trim();
            let (base, suffix) = match entry_text.split_once('(') {
                Some((base, tail)) => {
                    let Some(suffix) = tail.strip_suffix(')') else {
                        return Err(ToolErr::Invalid {
                            entry: entry.clone(),
                        });
                    };
                    if suffix.contains(['(', ')']) {
                        return Err(ToolErr::Invalid {
                            entry: entry.clone(),
                        });
                    }
                    (base.trim(), Some(suffix))
                }
                None => (entry_text, None),
            };
            if !base.starts_with(|c: char| c.is_ascii_alphabetic())
                || !base.chars().all(|c| c.is_ascii_alphanumeric() || c == '_')
            {
                return Err(ToolErr::Invalid {
                    entry: entry.clone(),
                });
            }
            let base = canonical_tool_name(base);
            if !tools.has(base) {
                tools.bases.push(base.to_owned());
            }
            if suffix.is_some() && !tools.restrictions.iter().any(|name| name == base) {
                tools.restrictions.push(base.to_owned());
            }
            if base == "Agent" {
                for name in suffix
                    .into_iter()
                    .flat_map(|s| s.split(','))
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                {
                    if !tools.agent_types.iter().any(|known| known == name) {
                        tools.agent_types.push(name.to_owned());
                    }
                }
            }
        }
        Ok(tools)
    }

    pub(crate) fn has(&self, base: &str) -> bool {
        self.bases.iter().any(|name| name == base)
    }

    pub fn bases(&self) -> &[String] {
        &self.bases
    }

    pub fn rimz(&self) -> Option<&[crate::config::RimzEntry]> {
        self.rimz.as_deref()
    }

    #[must_use]
    pub fn with_rimz(mut self, grant: Vec<crate::config::RimzEntry>) -> Self {
        self.rimz = Some(grant);
        self
    }

    pub(crate) fn agent_types(&self) -> &[String] {
        &self.agent_types
    }

    pub(super) fn restrictions(&self) -> &[String] {
        &self.restrictions
    }
}

fn definitions(kind: &str) -> DefinitionSpec {
    spec_by_kind(kind).map_or(DefinitionSpec::EMPTY, |spec| spec.launch.definitions)
}

pub(super) fn split_variant(spelling: &str) -> Option<(&str, &str)> {
    let trimmed = spelling.strip_suffix(']')?;
    let (base, qualifier) = trimmed.rsplit_once('[')?;
    (!base.is_empty() && !qualifier.is_empty()).then_some((base, qualifier))
}

pub(super) fn strip_variants(mut spelling: &str) -> &str {
    while let Some((base, _)) = split_variant(spelling) {
        spelling = base;
    }
    spelling
}

pub(super) fn find_definition_model<'a>(
    models: &'a [super::definition::DefinitionModel],
    model: &str,
) -> Option<&'a super::definition::DefinitionModel> {
    let mut candidate = model;
    loop {
        if let Some(entry) = models.iter().find(|entry| entry.name == candidate) {
            return Some(entry);
        }
        if let Some(entry) = models.iter().find(|entry| entry.id == candidate) {
            return Some(entry);
        }
        let (base, _) = split_variant(candidate)?;
        candidate = base;
    }
}

pub fn definition_model_kind(model: &str) -> Option<&'static str> {
    let exact = |name: &str| {
        all_definitions().find(|definition| {
            definition
                .spec()
                .launch
                .definitions
                .models
                .iter()
                .any(|entry| entry.name == name || entry.id == name)
        })
    };
    let mut candidate = model;
    loop {
        if let Some(definition) = exact(candidate) {
            return Some(definition.spec().kind);
        }
        let Some((base, _)) = split_variant(candidate) else {
            break;
        };
        candidate = base;
    }
    all_definitions()
        .find(|definition| {
            definition
                .spec()
                .launch
                .definitions
                .prefixes
                .iter()
                .any(|prefix| model.starts_with(prefix))
        })
        .map(|definition| definition.spec().kind)
}

pub(crate) fn default_effort(kind: &str, requested_model: Option<&str>) -> Option<&'static str> {
    spec_by_kind(kind).and_then(|spec| defaults_for_launch(&spec.launch, requested_model, None))
}

pub(crate) fn pinned_default_effort(kind: &str, name: &str, pinned: &str) -> Option<&'static str> {
    spec_by_kind(kind).and_then(|spec| defaults_for_launch(&spec.launch, Some(pinned), Some(name)))
}

fn defaults_for_launch(
    launch: &super::LaunchSpec,
    requested_model: Option<&str>,
    pinned_from: Option<&str>,
) -> Option<&'static str> {
    let spec = launch.definitions;
    requested_model
        .map(|model| match pinned_from {
            Some(name)
                if spec.effort.is_some() && find_definition_model(spec.models, model).is_none() =>
            {
                name
            }
            _ => model,
        })
        .and_then(|model| find_definition_model(spec.models, model))
        .and_then(|entry| entry.effort)
        .or(spec.effort)
        .filter(|_| {
            launch
                .preset_arg_matcher(super::PresetField::Effort)
                .is_some()
        })
}

pub(crate) fn tools_required(kind: &str) -> bool {
    matches!(
        definitions(kind).tools,
        DefinitionTools::Required(_) | DefinitionTools::RequiredFile(_)
    )
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum RimzClaim {
    Named,
    Blanket,
}

pub(crate) fn native_tool(capability: crate::mcp::catalog::Capability) -> Option<&'static str> {
    use crate::mcp::catalog::Capability;
    match capability {
        Capability::Subagents => Some("Agent"),
        _ => None,
    }
}

pub(crate) fn native_claim(
    kind: &str,
    bases: &[String],
    capability: crate::mcp::catalog::Capability,
) -> Option<&'static str> {
    let tool = native_tool(capability).filter(|tool| bases.iter().any(|base| base == tool))?;
    applied_tools(kind, &[tool.to_owned()])
        .is_some_and(|applied| !applied.is_empty())
        .then_some(tool)
}

pub fn skills_lack_skill_tool(kind: &str, tools: Option<&ToolSet>) -> bool {
    tools.is_some_and(|tools| !tools.has("Skill"))
        && matches!(
            definitions(kind).tools,
            DefinitionTools::Required(_)
                | DefinitionTools::Optional(_)
                | DefinitionTools::RequiredFile(_)
        )
}

pub(crate) fn tools_ride_prompt(kind: &str) -> bool {
    matches!(definitions(kind).tools, DefinitionTools::RequiredFile(_))
}

pub(crate) fn system_prompt_appends(kind: &str) -> bool {
    definitions(kind).prompt_appends
}

pub fn runs_other_providers_models(kind: &str) -> bool {
    definitions(kind).runs_other_providers_models
}

pub(crate) fn keeps_model(kind: &str, model: &str) -> bool {
    let definition = definitions(kind);
    definition.runs_other_providers_models
        || definition
            .foreign_prefixes
            .iter()
            .any(|(prefix, _)| model.starts_with(prefix))
}

pub(crate) fn render_launch_tool_args(
    kind: &str,
    tools: Option<&ToolSet>,
    code_mode: Option<bool>,
) -> Result<(Vec<String>, Vec<ToolNotice>), ToolErr> {
    let switch = spec_by_kind(kind).map(|spec| spec.launch.presets.code_mode);
    let switch_args = match (switch, code_mode) {
        (Some(CodeModeSwitch::Args { on, .. }), Some(true)) => on,
        (Some(CodeModeSwitch::Args { off, .. }), Some(false)) => off,
        _ => &[],
    };
    let code_mode = code_mode == Some(true);
    let Some(tools) = tools else {
        let argv = match switch {
            Some(CodeModeSwitch::Supported { without_tools, .. }) if code_mode => without_tools,
            _ => switch_args,
        };
        return Ok((
            argv.iter().map(|arg| (*arg).to_owned()).collect(),
            Vec::new(),
        ));
    };
    let extra = switch.map_or(&[][..], |switch| switch.tools(code_mode));
    let (mut argv, notices) = match definitions(kind).tools {
        DefinitionTools::Required(render) => (render(tools, extra)?, Vec::new()),
        DefinitionTools::Optional(render) => render(tools, extra),
        DefinitionTools::RequiredFile(render) => (Vec::new(), render(tools, extra)),
        DefinitionTools::Unsupported => (Vec::new(), vec![ToolNotice::NotApplied]),
        DefinitionTools::Ignored => (Vec::new(), Vec::new()),
    };
    argv.extend(switch_args.iter().map(|arg| (*arg).to_owned()));
    Ok((argv, notices))
}

pub fn applied_tools(kind: &str, tools: &[String]) -> Option<Vec<String>> {
    let notices = ToolSet::parse(tools)
        .and_then(|set| render_launch_tool_args(kind, Some(&set), None))
        .map_or_else(|_| Vec::new(), |(_, notices)| notices);
    if matches!(definitions(kind).tools, DefinitionTools::Ignored)
        || notices.contains(&ToolNotice::NotApplied)
    {
        return None;
    }
    let dropped: Vec<&String> = notices
        .iter()
        .flat_map(|notice| match notice {
            ToolNotice::Dropped(bases) => bases.as_slice(),
            _ => &[],
        })
        .collect();
    Some(
        tools
            .iter()
            .filter(|entry| {
                let base = entry
                    .split_once('(')
                    .map_or(entry.as_str(), |(base, _)| base);
                !dropped.iter().any(|name| *name == base.trim())
            })
            .cloned()
            .collect(),
    )
}

#[cfg(test)]
mod tests;
