use std::cell::OnceCell;
use std::collections::{BTreeMap, BTreeSet};
use std::path::Path;
use std::sync::Arc;

use crate::agents::{self, TierSkip, TierSkipReason, TierStamp, Variant};

use super::definitions::{DefinitionCause, DefinitionErr};
use super::tiers::{ModelTier, Routing, TierConfig, TierPreference, TierWalkPass};

#[cfg(test)]
mod tests;

pub const INHERIT_MODEL: &str = "inherit";

pub(super) fn is_inherit_model(model: &str) -> bool {
    model.trim() == INHERIT_MODEL
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum ParentEngine {
    Resolved { kind: String, model: Option<String> },
    Unsupported { kind: String, reason: String },
}

impl ParentEngine {
    fn kind(&self) -> &str {
        match self {
            Self::Resolved { kind, .. } | Self::Unsupported { kind, .. } => kind,
        }
    }
}

type Availability =
    dyn Fn(&str, Option<&crate::ids::LoginName>, &str) -> Option<TierSkipReason> + Send + Sync;

#[derive(Clone, Default)]
pub struct Selection {
    harness: Option<agents::Runtime>,
    model: Option<String>,
    tier: Option<ModelTier>,
    tiers: TierConfig,
    availability: Option<Arc<Availability>>,
    login: Option<(String, crate::ids::LoginName)>,
    session: Option<Recorded>,
    parent: Option<ParentEngine>,
}

#[derive(Clone, Debug)]
struct Recorded {
    kind: String,
    model: Option<Option<String>>,
    stamp: Option<TierStamp>,
}

impl std::fmt::Debug for Selection {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Selection")
            .field("harness", &self.harness)
            .field("model", &self.model)
            .field("tier", &self.tier)
            .field("availability", &self.availability.is_some())
            .field("session", &self.session)
            .finish_non_exhaustive()
    }
}

impl Selection {
    pub fn new(tiers: &TierConfig) -> Self {
        Self {
            tiers: tiers.clone(),
            ..Self::default()
        }
    }

    #[must_use]
    pub fn harness(mut self, harness: Option<agents::Runtime>) -> Self {
        self.harness = harness;
        self
    }

    #[must_use]
    pub fn model(mut self, model: Option<&str>) -> Self {
        self.model = nonblank(model);
        self
    }

    #[must_use]
    pub fn tier(mut self, tier: Option<ModelTier>) -> Self {
        self.tier = tier;
        self
    }

    #[must_use]
    pub(crate) fn parent(mut self, parent: Option<ParentEngine>) -> Self {
        self.parent = parent;
        self
    }

    pub(crate) fn parent_engine(&self) -> Option<&ParentEngine> {
        self.parent.as_ref()
    }

    #[must_use]
    pub(crate) fn availability(
        mut self,
        unavailable: impl Fn(&str, &str) -> Option<TierSkipReason> + Send + Sync + 'static,
    ) -> Self {
        self.availability = Some(Arc::new(move |kind, _login, model| {
            unavailable(kind, model)
        }));
        self
    }

    #[must_use]
    pub(crate) fn availability_by_login(
        mut self,
        unavailable: impl Fn(&str, Option<&crate::ids::LoginName>, &str) -> Option<TierSkipReason>
        + Send
        + Sync
        + 'static,
    ) -> Self {
        self.availability = Some(Arc::new(unavailable));
        self
    }

    #[must_use]
    pub(crate) fn for_login(&self, kind: &str, login: Option<&crate::ids::LoginName>) -> Self {
        Self {
            login: login.map(|name| (kind.to_owned(), name.clone())),
            ..self.clone()
        }
    }

    #[must_use]
    pub(crate) fn resume(
        mut self,
        kind: &str,
        recorded: Option<Option<&str>>,
        stamp: Option<&TierStamp>,
    ) -> Self {
        self.session = Some(Recorded {
            kind: kind.to_owned(),
            model: recorded.map(|model| model.map(str::to_owned)),
            stamp: stamp.cloned(),
        });
        self
    }

    pub(crate) fn resume_of<'a>(&'a self, l: Side<'a>) -> Option<Resume<'a>> {
        let session = self.session.as_ref()?;
        Some(Resume {
            session: &session.kind,
            l,
            harness: self.harness,
            model: self.model.as_deref(),
            tier: self.tier,
            recorded: session.model.as_ref().map(Option::as_deref),
            stamp: session.stamp.as_ref(),
        })
    }

    pub(crate) fn harness_flag(&self) -> Option<agents::Runtime> {
        self.harness
    }

    pub(crate) fn model_flag(&self) -> Option<&str> {
        self.model.as_deref()
    }

    pub(crate) fn tier_flag(&self) -> Option<ModelTier> {
        self.tier
    }

    pub(crate) fn fresh_harness_fallback(&self) -> Option<HarnessRefusal> {
        if self.session.is_some() {
            return None;
        }
        let harness = self.harness?;
        HarnessRefusal::check_bare_harness(harness, self.model.as_deref(), self.tier, None).err()
    }

    pub(crate) fn tiers(&self) -> &TierConfig {
        &self.tiers
    }

    #[must_use]
    pub(crate) fn without_flags(&self) -> Self {
        Self {
            harness: None,
            model: None,
            tier: None,
            ..self.clone()
        }
    }

    pub(crate) fn has_availability(&self) -> bool {
        self.availability.is_some()
    }

    pub(crate) fn unavailable(&self, kind: &str, model: &str) -> Option<TierSkipReason> {
        let login = self
            .login
            .as_ref()
            .filter(|(pinned, _)| pinned == kind)
            .map(|(_, name)| name);
        self.availability.as_ref()?(kind, login, model)
    }
}

fn nonblank(value: Option<&str>) -> Option<String> {
    value
        .map(str::trim)
        .filter(|value| !value.is_empty())
        .map(str::to_owned)
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct Engine {
    pub kind: String,
    pub variant: Option<&'static Variant>,
    pub model: Model,
    pub tier: Option<TierStamp>,
    pub tier_passes: Vec<TierWalkPass>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum Model {
    Named(String),
    FromBase,
    Unset,
}

impl Model {
    fn written(model: Option<&str>) -> Self {
        model.map_or(Self::FromBase, |model| Self::Named(model.to_owned()))
    }

    pub(crate) fn named(&self) -> Option<&str> {
        match self {
            Self::Named(model) => Some(model),
            Self::FromBase | Self::Unset => None,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum HarnessTargetKind {
    Profile,
    SubagentProfile,
    AgentProfile,
    TeamRole,
    BareHarness,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct HarnessRefusalSurface {
    pub harness: &'static str,
    pub model: &'static str,
    pub tier: Option<&'static str>,
}

const TOOL_SURFACE: HarnessRefusalSurface = HarnessRefusalSurface {
    harness: "`harness`",
    model: "`model`",
    tier: None,
};

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum HarnessTargetModel {
    Named {
        model: String,
        provider_kind: Option<&'static str>,
    },
    Inherit,
    Tier(ModelTier),
    ProviderDefault,
}

impl HarnessTargetModel {
    pub fn from_configured(
        model: Option<&str>,
        tier: Option<ModelTier>,
        models: &super::models::ModelsConfig,
    ) -> Self {
        if model.is_some_and(is_inherit_model) {
            Self::Inherit
        } else if let Some(tier) = tier {
            Self::Tier(tier)
        } else if let Some(model) = nonblank(model) {
            let provider_kind = models.infer_kind(&model);
            Self::Named {
                model,
                provider_kind,
            }
        } else {
            Self::ProviderDefault
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct HarnessTarget<'a> {
    pub kind: HarnessTargetKind,
    pub name: &'a str,
    pub runtime_kind: &'a str,
    pub file_backed: bool,
    pub model: HarnessTargetModel,
}

#[derive(Clone, Debug, PartialEq, Eq, thiserror::Error)]
pub enum HarnessRefusal {
    NeedsModel {
        harness: agents::Runtime,
        target_kind: HarnessTargetKind,
        target_name: String,
        runtime_kind: String,
        moves_with_model: bool,
        model: HarnessTargetModel,
    },
    NeedsModelPlain {
        harness: agents::Runtime,
    },
    NoModelSupport {
        harness: agents::Runtime,
    },
    IncompatibleModel {
        harness: agents::Runtime,
        model: String,
        model_kind: &'static str,
    },
}

fn provider_display_name(kind: &str) -> &str {
    agents::spec_by_kind(kind).map_or(kind, |spec| spec.display_name)
}

fn indefinite_article(word: &str) -> &'static str {
    match word.bytes().next().map(|byte| byte.to_ascii_lowercase()) {
        Some(b'a' | b'e' | b'i' | b'o' | b'u') => "an",
        _ => "a",
    }
}

impl HarnessRefusal {
    pub fn check_pin(harness: agents::Runtime) -> Result<(), Self> {
        if harness
            .definition
            .spec()
            .launch
            .supports_preset(agents::PresetField::Model)
        {
            return Ok(());
        }
        Err(Self::NoModelSupport { harness })
    }

    pub fn check_bare_harness(
        harness: agents::Runtime,
        model_flag: Option<&str>,
        tier_flag: Option<ModelTier>,
        target: Option<HarnessTarget<'_>>,
    ) -> Result<(), Self> {
        Self::check_pin(harness)?;
        if nonblank(model_flag).is_some() || tier_flag.is_some() {
            return Ok(());
        }
        match target {
            None => Err(Self::NeedsModelPlain { harness }),
            Some(target) => {
                let runs_any = agents::runs_other_providers_models(target.runtime_kind);
                let moves_with_model =
                    !runs_any && (target.file_backed || target.runtime_kind.is_empty());
                Err(Self::NeedsModel {
                    harness,
                    target_kind: target.kind,
                    target_name: target.name.to_owned(),
                    runtime_kind: target.runtime_kind.to_owned(),
                    moves_with_model,
                    model: target.model,
                })
            }
        }
    }

    pub fn check_model(
        harness: agents::Runtime,
        model: &str,
        models: &super::models::ModelsConfig,
    ) -> Result<(), Self> {
        if harness.runs_model(model, models) {
            return Ok(());
        }
        let model_kind = models
            .infer_kind(model)
            .expect("runs_model returns false only when model names another kind");
        Err(Self::IncompatibleModel {
            harness,
            model: model.to_owned(),
            model_kind,
        })
    }

    pub fn render(&self, surface: HarnessRefusalSurface) -> String {
        let mut out = String::new();
        let _ = self.write_for(surface, &mut out);
        out
    }

    pub(crate) fn apply_scope(&mut self, scope: super::effective::ProfileScope) {
        if let Self::NeedsModel { target_kind, .. } = self
            && *target_kind == HarnessTargetKind::Profile
        {
            *target_kind = match scope {
                super::effective::ProfileScope::Agents => HarnessTargetKind::AgentProfile,
                super::effective::ProfileScope::Subagents => HarnessTargetKind::SubagentProfile,
            };
        }
    }

    fn write_for(
        &self,
        surface: HarnessRefusalSurface,
        f: &mut impl std::fmt::Write,
    ) -> std::fmt::Result {
        let harness_input = surface.harness;
        let model_choice: std::borrow::Cow<'static, str> = match surface.tier {
            Some(tier) => std::borrow::Cow::Owned(format!("{} or {tier}", surface.model)),
            None => std::borrow::Cow::Borrowed(surface.model),
        };
        match self {
            Self::NeedsModel {
                target_kind,
                target_name,
                runtime_kind,
                moves_with_model,
                model,
                ..
            } => {
                let target_name = crate::packs::one_line(super::public_profile_name(target_name));
                let subject = match target_kind {
                    HarnessTargetKind::Profile => format!("Profile `{target_name}`"),
                    HarnessTargetKind::SubagentProfile => {
                        format!("Subagent profile `{target_name}`")
                    }
                    HarnessTargetKind::AgentProfile => format!("Agent profile `{target_name}`"),
                    HarnessTargetKind::TeamRole => format!("Team role `{target_name}`"),
                    HarnessTargetKind::BareHarness => format!("`{target_name}`"),
                };
                let runs_any = agents::runs_other_providers_models(runtime_kind);
                let host_provider = provider_display_name(runtime_kind);
                if runs_any {
                    let clause = match model {
                        HarnessTargetModel::Named { model, .. } => {
                            let model = crate::packs::one_line(model);
                            format!("runs `{model}` on {host_provider}, which")
                        }
                        HarnessTargetModel::Inherit => {
                            format!("inherits your model on {host_provider}, which")
                        }
                        HarnessTargetModel::Tier(tier) => {
                            format!("runs the {tier} tier on {host_provider}, which")
                        }
                        HarnessTargetModel::ProviderDefault => {
                            format!("runs {host_provider}'s default model, and {host_provider}")
                        }
                    };
                    write!(
                        f,
                        "{subject} {clause} keeps its own harness under any model; \
                         {harness_input} alone does not change the model. Pass both \
                         {harness_input} and the {model_choice} you want."
                    )
                } else {
                    let current = match model {
                        HarnessTargetModel::Named {
                            model,
                            provider_kind: Some(kind),
                        } => {
                            let model = crate::packs::one_line(model);
                            let provider = provider_display_name(kind);
                            let article = indefinite_article(provider);
                            format!("runs `{model}`, {article} {provider} model")
                        }
                        HarnessTargetModel::Named {
                            model,
                            provider_kind: None,
                        } => {
                            let model = crate::packs::one_line(model);
                            format!("runs `{model}`")
                        }
                        HarnessTargetModel::Inherit => "inherits your model".to_owned(),
                        HarnessTargetModel::Tier(tier) => format!("runs the {tier} tier"),
                        HarnessTargetModel::ProviderDefault => {
                            if runtime_kind.is_empty() {
                                "runs its default model".to_owned()
                            } else {
                                format!("runs {host_provider}'s default model")
                            }
                        }
                    };
                    if *moves_with_model {
                        write!(
                            f,
                            "{subject} {current}; {harness_input} alone does not change the \
                             model. Pass the {model_choice} you want; it moves `{target_name}` \
                             to that model's provider. Add {harness_input} only to run that model \
                             through another provider's plan."
                        )
                    } else {
                        write!(
                            f,
                            "{subject} {current}; {harness_input} alone does not change the \
                             model. Pass both {harness_input} and the {model_choice} you want."
                        )
                    }
                }
            }
            Self::NeedsModelPlain { harness } => write!(
                f,
                "Harness `{}` alone does not change the model; pass the {model_choice} you want \
                 with it, or drop {harness_input}.",
                harness.name(),
            ),
            Self::NoModelSupport { harness } => write!(
                f,
                "Harness `{name}` takes no model, so {harness_input} cannot pin it; launch \
                 `{name}` by name instead.",
                name = harness.name(),
            ),
            Self::IncompatibleModel {
                harness,
                model,
                model_kind,
            } => {
                let model = crate::packs::one_line(model);
                let model_provider = provider_display_name(model_kind);
                let model_article = indefinite_article(model_provider);
                let harness_provider = harness.definition.spec().display_name;
                let harness_article = indefinite_article(harness_provider);
                let or_drop = if surface.tier.is_some() {
                    ", or drop"
                } else {
                    " or drop"
                };
                write!(
                    f,
                    "`{model}` is {model_article} {model_provider} model, and harness `{}` cannot \
                     run it; pass {harness_article} {harness_provider} {model_choice}{or_drop} \
                     {harness_input}.",
                    harness.name(),
                )
            }
        }
    }
}

impl std::fmt::Display for HarnessRefusal {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        self.write_for(TOOL_SURFACE, f)
    }
}

#[derive(Clone, Debug, PartialEq, Eq, thiserror::Error)]
pub(crate) enum EngineErr {
    #[error("{0}")]
    Conflict(String),
    #[error(transparent)]
    Harness(#[from] HarnessRefusal),
    #[error("{}", .0.message)]
    Unbuildable(DefinitionErr),
    #[error("{reason}")]
    NoEligible {
        reason: String,
        blocked: Option<DefinitionCause>,
    },
    #[error("now resolves to {now}, but this session is {was}")]
    KindChanged { was: String, now: String },
}

impl EngineErr {
    pub(super) fn into_definition_err(self, path: &Path) -> DefinitionErr {
        match self {
            Self::Unbuildable(error) => error,
            Self::NoEligible { reason, blocked } => DefinitionErr::new(path, reason)
                .with_cause(blocked.unwrap_or(DefinitionCause::Invalid)),
            other => DefinitionErr::new(path, other.to_string()),
        }
    }
}

type Build<'a, T> =
    dyn FnMut(&str, Option<&'static Variant>, Option<&str>) -> Result<T, DefinitionErr> + 'a;

pub(crate) struct Probe<'a, T> {
    pub build: &'a mut Build<'a, T>,
    pub unavailable: &'a mut dyn FnMut(&str, &str) -> Option<TierSkipReason>,
}

pub(super) struct Lines<'a> {
    pub kind: &'a str,
    pub variant: Option<&'static Variant>,
    pub model: Option<&'a str>,
    pub family: Option<&'a str>,
}

#[derive(Clone, Debug)]
pub(crate) struct Side<'a> {
    pub name: &'a str,
    pub kind: &'a str,
    pub variant: Option<&'static Variant>,
    pub model: Option<&'a str>,
    pub tier: Option<ModelTier>,
    pub inherit_model: bool,
    pub preference: TierPreference,
    pub file_backed: bool,
}

impl<'a> Side<'a> {
    pub(crate) fn bare(name: &'a str, kind: &'a str, variant: Option<&'static Variant>) -> Self {
        Self {
            name,
            kind,
            variant,
            model: None,
            tier: None,
            inherit_model: false,
            preference: family(kind),
            file_backed: false,
        }
    }
}

pub(crate) struct Launch<'a> {
    pub l: Side<'a>,
    pub target_kind: HarnessTargetKind,
    pub target_name: Option<&'a str>,
    pub base_model: Option<&'a str>,
    pub harness: Option<agents::Runtime>,
    pub role: Option<&'a str>,
    pub model: Option<&'a str>,
    pub tier: Option<ModelTier>,
    pub parent: Option<&'a ParentEngine>,
}

pub(crate) struct Resume<'a> {
    pub session: &'a str,
    pub l: Side<'a>,
    pub harness: Option<agents::Runtime>,
    pub model: Option<&'a str>,
    pub tier: Option<ModelTier>,
    pub recorded: Option<Option<&'a str>>,
    pub stamp: Option<&'a TierStamp>,
}

pub(crate) fn variant(
    kind: &str,
    owner_kind: &str,
    owner_variant: Option<&'static Variant>,
) -> Option<&'static Variant> {
    owner_variant.filter(|_| kind == owner_kind)
}

fn model_moves_to(
    kind: Option<&str>,
    model: &str,
    models: &super::models::ModelsConfig,
) -> Option<&'static str> {
    models
        .infer_kind(model)
        .filter(|_| !kind.is_some_and(|kind| agents::keeps_model(kind, model)))
}

pub(super) fn keeps_inherited_model(
    from_kind: &str,
    to_kind: &str,
    model: &str,
    models: &super::models::ModelsConfig,
) -> bool {
    from_kind == to_kind
        || models.infer_kind(model) == Some(to_kind)
        || agents::keeps_model(to_kind, model)
}

pub(super) fn seat_kind<'a>(
    agent_kind: &'a str,
    model: Option<&str>,
    role_writes_model: bool,
    models: &super::models::ModelsConfig,
) -> &'a str {
    model
        .and_then(|model| {
            let kept = if role_writes_model {
                agents::runs_other_providers_models(agent_kind)
            } else {
                agents::keeps_model(agent_kind, model)
            };
            models.infer_kind(model).filter(|_| !kept)
        })
        .unwrap_or(agent_kind)
}

fn family(kind: &str) -> TierPreference {
    TierPreference {
        model: None,
        family: Some(kind.to_owned()),
    }
}

pub(super) fn file_kind<'a>(
    lines: &Lines<'a>,
    models: &super::models::ModelsConfig,
) -> Result<(&'a str, Option<&'static Variant>), EngineErr> {
    if agents::runs_other_providers_models(lines.kind) {
        return Ok((lines.kind, lines.variant));
    }
    let kind = if let Some(owner) = lines
        .model
        .and_then(|model| model_moves_to(Some(lines.kind), model, models))
    {
        owner
    } else if lines.model.is_some() {
        lines.family.ok_or_else(|| {
            EngineErr::Conflict(
                "model names no runtime and the chain has no family; set `harness`".to_owned(),
            )
        })?
    } else {
        lines.kind
    };
    Ok((kind, variant(kind, lines.kind, lines.variant)))
}

pub(super) fn file<T>(
    lines: &Lines<'_>,
    tier: Option<ModelTier>,
    preference: &TierPreference,
    tiers: &TierConfig,
    probe: &mut Probe<'_, T>,
) -> Result<(Engine, T), EngineErr> {
    let (kind, variant) = file_kind(lines, tiers.models())?;
    match tier {
        Some(tier) => walk_tier(tiers, tier, preference, kind, variant, None, probe),
        None => build(kind, variant, Model::written(lines.model), None, probe),
    }
}

fn launch_harness_target<'a>(
    req: &'a Launch<'a>,
    models: &super::models::ModelsConfig,
) -> HarnessTarget<'a> {
    let model = if req.l.inherit_model {
        HarnessTargetModel::Inherit
    } else if let Some(role_model) = req.role {
        HarnessTargetModel::Named {
            model: role_model.to_owned(),
            provider_kind: models.infer_kind(role_model),
        }
    } else {
        HarnessTargetModel::from_configured(req.l.model.or(req.base_model), req.l.tier, models)
    };
    HarnessTarget {
        kind: req.target_kind,
        name: req.target_name.unwrap_or(req.l.name),
        runtime_kind: req.l.kind,
        file_backed: req.l.file_backed,
        model,
    }
}

pub(crate) fn check_tier_model_conflict(
    model: Option<&str>,
    tier: Option<ModelTier>,
) -> Result<(), String> {
    if tier.is_some() && model.is_some() {
        return Err("choose one of --tier and --model".to_owned());
    }
    if let Some(tier) = model.and_then(ModelTier::from_model) {
        return Err(format!("use `--tier {tier}`"));
    }
    Ok(())
}

pub(crate) fn check_flags(
    harness: Option<agents::Runtime>,
    model: Option<&str>,
    tier: Option<ModelTier>,
    models: &super::models::ModelsConfig,
) -> Result<(), EngineErr> {
    if let Some(harness) = harness {
        HarnessRefusal::check_pin(harness)?;
    }
    check_tier_model_conflict(model, tier).map_err(EngineErr::Conflict)?;
    if model.is_some_and(is_inherit_model) {
        return Err(EngineErr::Conflict(
            "`--model inherit` is not a launch model: `inherit` belongs in a subagent profile's \
             `model:`; pass a concrete model or omit `--model`"
                .to_owned(),
        ));
    }
    if let (Some(harness), Some(model)) = (harness, model) {
        HarnessRefusal::check_model(harness, model, models)?;
    }
    Ok(())
}

pub(crate) fn launch<T>(
    req: &Launch<'_>,
    tiers: &TierConfig,
    probe: &mut Probe<'_, T>,
) -> Result<(Engine, T), EngineErr> {
    let models = tiers.models();
    check_flags(req.harness, req.model, req.tier, models)?;
    if let Some(harness) = req.harness {
        HarnessRefusal::check_bare_harness(
            harness,
            req.model,
            req.tier,
            Some(launch_harness_target(req, models)),
        )?;
    }
    if let Some(tier) = req.tier {
        return walk_tier(
            tiers,
            tier,
            &req.l.preference,
            req.l.kind,
            req.l.variant,
            req.harness,
            probe,
        );
    }
    let (kind, chosen_variant, model) = if let Some(model) = req.model {
        match req.harness {
            Some(harness) => (
                harness.kind(),
                harness.variant,
                Model::Named(model.to_owned()),
            ),
            None => {
                let kind = if req.l.file_backed || req.l.kind.is_empty() {
                    let from = (!req.l.kind.is_empty()).then_some(req.l.kind);
                    match model_moves_to(from, model, models) {
                        Some(owner) => owner,
                        None if !req.l.kind.is_empty() => req.l.kind,
                        None => {
                            return Err(EngineErr::Conflict(format!(
                                "profile `{}` has `model: inherit` and no `harness`, and `--model \
                                 {model}` names no runtime; pass `--harness`",
                                req.l.name
                            )));
                        }
                    }
                } else {
                    req.l.kind
                };
                (
                    kind,
                    variant(kind, req.l.kind, req.l.variant),
                    Model::Named(model.to_owned()),
                )
            }
        }
    } else if req.l.inherit_model {
        if let Some(parent) = req.parent {
            return inherit_from_parent(&req.l, parent, probe);
        } else if !req.l.kind.is_empty() {
            (req.l.kind, req.l.variant, Model::FromBase)
        } else {
            return Err(EngineErr::Conflict(format!(
                "profile `{}` has `model: inherit` and no `harness`, and this launch has no \
                 parent; pass `--model`",
                req.l.name
            )));
        }
    } else if let Some(model) = req.role {
        let kind = seat_kind(req.l.kind, Some(model), true, models);
        (
            kind,
            variant(kind, req.l.kind, req.l.variant),
            Model::Named(model.to_owned()),
        )
    } else if let Some(tier) = req.l.tier {
        return walk_tier(
            tiers,
            tier,
            &req.l.preference,
            req.l.kind,
            req.l.variant,
            None,
            probe,
        );
    } else {
        (req.l.kind, req.l.variant, Model::written(req.l.model))
    };
    build(kind, chosen_variant, model, None, probe)
}

fn inherit_from_parent<T>(
    l: &Side<'_>,
    parent: &ParentEngine,
    probe: &mut Probe<'_, T>,
) -> Result<(Engine, T), EngineErr> {
    let parent_kind = parent.kind();
    if !l.kind.is_empty() && l.kind != parent_kind {
        return Err(EngineErr::Conflict(format!(
            "profile `{}` pins harness `{}` with `model: inherit`, which cannot inherit \
             from a {parent_kind} parent; pass `--model` or remove `harness`",
            l.name, l.kind
        )));
    }
    match parent {
        ParentEngine::Unsupported { reason, .. } => Err(EngineErr::Conflict(reason.clone())),
        ParentEngine::Resolved { kind, model } => build(
            kind,
            variant(kind, l.kind, l.variant),
            Model::written(model.as_deref()),
            None,
            probe,
        ),
    }
}

pub(crate) fn cross_kind_resume(session: &str, harness: agents::Runtime) -> Option<String> {
    (harness.kind() != session).then(|| {
        format!(
            "this session is {session}, but --harness {} is {}; resume with the same harness \
             (or a launch variant of it) or launch fresh",
            harness.name(),
            harness.kind()
        )
    })
}

pub(crate) fn resume<T>(
    req: &Resume<'_>,
    tiers: &TierConfig,
    probe: &mut Probe<'_, T>,
) -> Result<(Engine, T), EngineErr> {
    let session = req.session;
    if let Some(reason) = req
        .harness
        .and_then(|harness| cross_kind_resume(session, harness))
    {
        return Err(EngineErr::Conflict(reason));
    }
    let models = tiers.models();
    check_flags(None, req.model, req.tier, models)?;
    if let Some(model) = req.model
        && let Some(owner) =
            model_moves_to(Some(session), model, models).filter(|owner| *owner != session)
    {
        return Err(EngineErr::Conflict(format!(
            "this session is {session}, but --model {model} runs on {owner}; resume with a \
             {session} model or launch fresh"
        )));
    }
    let variant = match req.harness {
        Some(harness) => harness.variant,
        None => variant(session, req.l.kind, req.l.variant),
    };
    let (model, tier) = if let Some(tier) = req.tier {
        let stamp = session_tier(tiers, tier, session, &mut *probe.unavailable)?;
        (Model::Named(stamp.model.clone()), Some(stamp))
    } else if let Some(model) = req.model {
        (Model::Named(model.to_owned()), None)
    } else if let Some(recorded) = req.recorded {
        let model = recorded.map_or(Model::Unset, |model| Model::Named(model.to_owned()));
        let tier = req
            .stamp
            .filter(|stamp| model.named() == Some(stamp.model.as_str()))
            .cloned();
        (model, tier)
    } else if let Some(stamp) = req.stamp {
        (Model::Named(stamp.model.clone()), Some(stamp.clone()))
    } else if let Some(tier) = req.l.tier {
        let stamp = session_tier(tiers, tier, session, &mut *probe.unavailable)?;
        (Model::Named(stamp.model.clone()), Some(stamp))
    } else {
        let model = req
            .l
            .model
            .filter(|model| keeps_inherited_model(req.l.kind, session, model, models));
        (Model::written(model), None)
    };
    let changed = (!req.l.kind.is_empty() && req.l.kind != session).then(|| req.l.kind.to_owned());
    build(session, variant, model, tier, probe).map_err(|error| match changed {
        Some(now) => EngineErr::KindChanged {
            was: session.to_owned(),
            now,
        },
        None => error,
    })
}

fn build<T>(
    kind: &str,
    variant: Option<&'static Variant>,
    model: Model,
    tier: Option<TierStamp>,
    probe: &mut Probe<'_, T>,
) -> Result<(Engine, T), EngineErr> {
    let built = (probe.build)(kind, variant, model.named()).map_err(EngineErr::Unbuildable)?;
    Ok((
        Engine {
            kind: kind.to_owned(),
            variant,
            model,
            tier,
            tier_passes: Vec::new(),
        },
        built,
    ))
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct TierExclusion {
    pub tier: ModelTier,
    pub model: String,
    pub kind: String,
    pub reason: String,
}

fn client(preference: &TierPreference) -> Option<&str> {
    preference
        .family
        .as_deref()
        .filter(|kind| agents::runs_other_providers_models(kind))
}

fn tier_builds<T>(
    tiers: &TierConfig,
    tier: ModelTier,
    preference: &TierPreference,
    (owner_kind, owner_variant): (&str, Option<&'static Variant>),
    pinned: Option<agents::Runtime>,
    probe: &mut Probe<'_, T>,
) -> (BTreeMap<String, T>, BTreeMap<String, DefinitionErr>) {
    let candidates: Vec<(&str, Option<&str>)> = if let Some(harness) = pinned {
        tiers
            .entries(tier)
            .find(|(_, _, model)| harness.runs_tier_model(model, tiers.models()))
            .map(|(_, _, model)| vec![(harness.kind(), Some(model))])
            .unwrap_or_default()
    } else if let Some(client) = client(preference) {
        vec![(client, None)]
    } else {
        tiers
            .entries(tier)
            .filter_map(|(_, kind, model)| kind.map(|kind| (kind, Some(model))))
            .collect()
    };
    let mut built = BTreeMap::new();
    let mut exclusions = BTreeMap::new();
    for (kind, model) in candidates {
        if built.contains_key(kind) || exclusions.contains_key(kind) {
            continue;
        }
        match (probe.build)(kind, variant(kind, owner_kind, owner_variant), model) {
            Ok(render) => {
                built.insert(kind.to_owned(), render);
            }
            Err(error) => {
                exclusions.insert(kind.to_owned(), error);
            }
        }
    }
    (built, exclusions)
}

pub(super) fn tier_exclusions<T>(
    tiers: &TierConfig,
    tier: ModelTier,
    preference: &TierPreference,
    owner: (&str, Option<&'static Variant>),
    probe: &mut Probe<'_, T>,
) -> Vec<TierExclusion> {
    let client = client(preference);
    let (_, exclusions) = tier_builds(tiers, tier, preference, owner, None, probe);
    exclusions
        .into_iter()
        .filter_map(|(kind, error)| {
            let (listed, _, model) = tiers
                .entries(tier)
                .find(|(_, entry, _)| client.is_some() || *entry == Some(kind.as_str()))?;
            Some(TierExclusion {
                tier: listed,
                model: model.to_owned(),
                kind,
                reason: error.message,
            })
        })
        .collect()
}

fn walk_tier<T>(
    tiers: &TierConfig,
    tier: ModelTier,
    preference: &TierPreference,
    owner_kind: &str,
    owner_variant: Option<&'static Variant>,
    pinned: Option<agents::Runtime>,
    probe: &mut Probe<'_, T>,
) -> Result<(Engine, T), EngineErr> {
    let owner = pinned.map_or((owner_kind, owner_variant), |harness| {
        (harness.kind(), harness.variant)
    });
    let builds = tier_builds(tiers, tier, preference, owner, pinned, probe);
    pick_tier(
        tiers,
        tier,
        preference,
        owner,
        pinned,
        builds,
        &mut *probe.unavailable,
    )
}

fn pick_tier<T>(
    tiers: &TierConfig,
    tier: ModelTier,
    preference: &TierPreference,
    (owner_kind, owner_variant): (&str, Option<&'static Variant>),
    pinned: Option<agents::Runtime>,
    (mut built, exclusions): (BTreeMap<String, T>, BTreeMap<String, DefinitionErr>),
    unavailable: &mut dyn FnMut(&str, &str) -> Option<TierSkipReason>,
) -> Result<(Engine, T), EngineErr> {
    let blocked = OnceCell::new();
    let pick = tiers
        .walk(
            tier,
            preference,
            pinned,
            |kind| {
                let error: &DefinitionErr = exclusions.get(kind)?;
                if matches!(
                    error.cause,
                    DefinitionCause::DependsOnFailed { .. } | DefinitionCause::HeldItem(_)
                ) {
                    blocked.get_or_init(|| error.cause.clone());
                }
                Some(error.message.as_str())
            },
            |kind, model| unavailable(kind, model),
        )
        .map_err(|error| EngineErr::NoEligible {
            reason: match pinned {
                Some(harness) => format!(
                    "--harness {} has {error}; pass a {} `--model` or `--tier`, or omit \
                     `--harness`",
                    harness.name(),
                    harness.kind()
                ),
                None => error.to_string(),
            },
            blocked: blocked.get().cloned(),
        })?;
    let render = built
        .remove(&pick.kind)
        .ok_or_else(|| EngineErr::Conflict(format!("no eligible build for {}", pick.kind)))?;
    let engine = Engine {
        variant: variant(&pick.kind, owner_kind, owner_variant),
        model: Model::Named(pick.model.clone()),
        tier: Some(TierStamp {
            tier,
            model: pick.model,
            used_tier: pick.used_tier,
            skipped: pick
                .skipped
                .into_iter()
                .map(|(model, reason)| TierSkip { model, reason })
                .collect(),
            unbuildable: pick.unbuildable,
        }),
        tier_passes: pick.passes,
        kind: pick.kind,
    };
    Ok((engine, render))
}

fn session_tier(
    tiers: &TierConfig,
    tier: ModelTier,
    kind: &str,
    unavailable: &mut dyn FnMut(&str, &str) -> Option<TierSkipReason>,
) -> Result<TierStamp, EngineErr> {
    let runtime = agents::resolve_harness(kind).ok();
    let accepts = |family: Option<&str>, model: &str| {
        runtime.map_or_else(
            || family == Some(kind) || agents::keeps_model(kind, model),
            |rt| rt.runs_tier_model(model, tiers.models()),
        )
    };
    let mut skipped = Vec::new();
    let mut first = None;
    let model = tiers
        .entries(tier)
        .filter(|(row, family, model)| *row == tier && accepts(*family, model))
        .find_map(|(_, _, model)| {
            first.get_or_insert_with(|| model.to_owned());
            if tiers.routing == Routing::Fallback
                && let Some(reason) = unavailable(kind, model)
            {
                skipped.push(TierSkip {
                    model: model.to_owned(),
                    reason,
                });
                return None;
            }
            Some(model.to_owned())
        })
        .or_else(|| {
            skipped.clear();
            first
        })
        .ok_or_else(|| {
            let working = tiers
                .entries(ModelTier::Intern)
                .filter_map(|(tier, family, model)| accepts(family, model).then_some(tier))
                .collect::<BTreeSet<_>>()
                .into_iter()
                .map(|tier| tier.to_string())
                .collect::<Vec<_>>();
            EngineErr::NoEligible {
                reason: format!(
                    "tier {tier} has no entry for {kind}; tiers carrying {kind}: {}",
                    if working.is_empty() {
                        "none".into()
                    } else {
                        working.join(", ")
                    }
                ),
                blocked: None,
            }
        })?;
    Ok(TierStamp {
        tier,
        model,
        used_tier: None,
        unbuildable: Vec::new(),
        skipped,
    })
}
