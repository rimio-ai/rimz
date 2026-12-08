//! The one chooser of an engine: the provider kind, model, tier stamp and variant a definition
//! file, a launch, or a resume runs on.
//!
//! Three entries share the predicates here: [`file`] for a definition's own engine, [`launch`]
//! for a fresh launch under its flags and `--harness`, and [`resume`] for a resume held to the
//! session's kind. None of them reads a table or the disk: whether a kind builds and whether a
//! model can take a launch come in through a [`Probe`]. The variant
//! follows one rule, [`variant`], on every path.

use std::cell::OnceCell;
use std::collections::{BTreeMap, BTreeSet};
use std::path::Path;
use std::sync::Arc;

use crate::agents::{self, TierSkip, TierSkipReason, TierStamp, Variant};

use super::definitions::{DefinitionCause, DefinitionErr};
use super::tiers::{ModelTier, Routing, TierConfig, TierPreference};

#[cfg(test)]
mod tests;

/// The profile `model` value that inherits the launching parent's provider kind and current model.
pub const INHERIT_MODEL: &str = "inherit";

/// Whether a written `model` string is the `inherit` keyword.
pub(super) fn is_inherit_model(model: &str) -> bool {
    model.trim() == INHERIT_MODEL
}

/// The parent's engine carried into a supervised subagent launch so a profile with
/// `model: inherit` resolves against the parent's kind and model.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum ParentEngine {
    /// The parent's kind opted into `model: inherit`; `model` is the parent's launch-ready
    /// spelling when RimZ holds one (`None` -> `Model::FromBase`), and `identity` is the
    /// provider-neutral model id (`AgentState::current_model`, stripping Pi's outer provider
    /// prefix) checked when `--harness` pins a different provider kind.
    Resolved {
        kind: String,
        model: Option<String>,
        identity: Option<String>,
    },
    /// The parent's kind does not support `model: inherit` or lacks the facts to reproduce the
    /// engine; launching an inheriting profile refuses with `reason`.
    Unsupported { kind: String, reason: String },
}

impl ParentEngine {
    fn kind(&self) -> &str {
        match self {
            Self::Resolved { kind, .. } | Self::Unsupported { kind, .. } => kind,
        }
    }
}

/// Why a model on a kind (and optional login) cannot take a launch now, or `None` when it can.
type Availability =
    dyn Fn(&str, Option<&crate::ids::LoginName>, &str) -> Option<TierSkipReason> + Send + Sync;

/// What a launch asks of every agent cell it starts: `--harness`, `--model`, `--tier`, the tier
/// table they walk, which models can take a launch now, and, for a resume, the engine the
/// session's launch recorded. The default is a fresh launch with no flags that reads every model
/// as available.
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

/// The engine a resumed session's launch recorded, which a resume holds every cell to.
#[derive(Clone, Debug)]
struct Recorded {
    kind: String,
    /// The record's model when a record exists; `Some(None)` when it ran with none.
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
    /// A launch with no flags over `tiers`.
    pub fn new(tiers: &TierConfig) -> Self {
        Self {
            tiers: tiers.clone(),
            ..Self::default()
        }
    }

    /// Sets the explicit or replayed runtime pin (`--harness` or converted launch record).
    #[must_use]
    pub fn harness(mut self, harness: Option<agents::Runtime>) -> Self {
        self.harness = harness;
        self
    }

    /// Sets `--model`; a blank value is none.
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

    /// Sets the parent's engine for a supervised subagent launch.
    #[must_use]
    pub(crate) fn parent(mut self, parent: Option<ParentEngine>) -> Self {
        self.parent = parent;
        self
    }

    pub(crate) fn parent_engine(&self) -> Option<&ParentEngine> {
        self.parent.as_ref()
    }

    /// Sets which models can take a launch now.
    #[must_use]
    pub fn availability(
        mut self,
        unavailable: impl Fn(&str, &str) -> Option<TierSkipReason> + Send + Sync + 'static,
    ) -> Self {
        self.availability = Some(Arc::new(move |kind, _login, model| {
            unavailable(kind, model)
        }));
        self
    }

    /// Sets which models can take a launch now, keyed by provider kind and
    /// optional login (`None` means the room's selected login for that kind).
    #[must_use]
    pub fn availability_by_login(
        mut self,
        unavailable: impl Fn(&str, Option<&crate::ids::LoginName>, &str) -> Option<TierSkipReason>
        + Send
        + Sync
        + 'static,
    ) -> Self {
        self.availability = Some(Arc::new(unavailable));
        self
    }

    /// Pins availability lookups for `kind` to `login`, or clears the pin so
    /// lookups use the room default when `login` is `None`.
    #[must_use]
    pub(crate) fn for_login(&self, kind: &str, login: Option<&crate::ids::LoginName>) -> Self {
        Self {
            login: login.map(|name| (kind.to_owned(), name.clone())),
            ..self.clone()
        }
    }

    /// Holds every cell to the resumed session's `kind`, replaying the model its launch
    /// recorded when a record exists (`Some(None)`: it ran with none) and its tier stamp.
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

    /// The resume this selection asks of a cell with L, when it resumes a session.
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

    pub fn harness_flag(&self) -> Option<agents::Runtime> {
        self.harness
    }

    pub fn model_flag(&self) -> Option<&str> {
        self.model.as_deref()
    }

    pub fn tier_flag(&self) -> Option<ModelTier> {
        self.tier
    }

    /// The fact-free refusal for a fresh launch's pinned harness:
    /// [`HarnessRefusal::NoModelSupport`] whenever the harness takes no per-launch model, else
    /// [`HarnessRefusal::NeedsModelPlain`] when neither `--model` nor `--tier` is set. Always
    /// `None` on a resume.
    pub(crate) fn fresh_harness_fallback(&self) -> Option<HarnessRefusal> {
        if self.session.is_some() {
            return None;
        }
        let harness = self.harness?;
        if let Err(refusal) = HarnessRefusal::check_pin(harness) {
            return Some(refusal);
        }
        (self.model.is_none() && self.tier.is_none())
            .then_some(HarnessRefusal::NeedsModelPlain { harness })
    }

    pub(crate) fn tiers(&self) -> &TierConfig {
        &self.tiers
    }

    /// The same launch with `--harness`, `--model` and `--tier` dropped, for the cells a launch
    /// builds but does not start.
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

/// The engine a definition, a launch or a resume runs on.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct Engine {
    pub kind: String,
    pub variant: Option<&'static Variant>,
    pub model: Model,
    /// Set when a tier chose the model.
    pub tier: Option<TierStamp>,
}

/// Where an engine's model comes from.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum Model {
    /// A written line, a flag, a tier entry or a launch record names it.
    Named(String),
    /// Nothing names one: the final kind's base model fills it, then the provider's default.
    FromBase,
    /// The recorded launch ran with none, so no layer fills one on replay.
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

/// The kind of launch target a [`HarnessRefusal::NeedsModel`] describes.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum HarnessTargetKind {
    /// A configured profile before the launch layer attaches its
    /// [`super::effective::ProfileScope`].
    Profile,
    /// A profile under `subagents/`.
    SubagentProfile,
    /// A profile under `agents/`.
    AgentProfile,
    /// A team's role binding (`<team>.<role>`).
    TeamRole,
    /// A bare provider kind or harness base (`claude`, `pi`, `opencode-mini`).
    BareHarness,
}

/// Surface-specific input names used when rendering a [`HarnessRefusal`] (tool field names vs CLI
/// flags, with or without a tier option).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct HarnessRefusalSurface {
    /// How this surface spells the harness input (for example ``"`harness`"`` or
    /// ``"`--harness`"``).
    pub harness: &'static str,
    /// How this surface spells the model input (for example ``"`model`"`` or ``"`--model`"``).
    pub model: &'static str,
    /// How this surface spells the tier input when it offers one (for example `Some("`--tier`")`).
    pub tier: Option<&'static str>,
}

const TOOL_SURFACE: HarnessRefusalSurface = HarnessRefusalSurface {
    harness: "`harness`",
    model: "`model`",
    tier: None,
};

/// What model a launch target would have run without an explicit `harness`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum HarnessTargetModel {
    /// An explicit model from the role, profile chain, or harness base, with its owning provider
    /// kind when known.
    Named {
        model: String,
        provider_kind: Option<&'static str>,
    },
    /// `model: inherit` on a subagent profile.
    Inherit,
    /// A configured capability tier.
    Tier(ModelTier),
    /// No written model, tier, or harness-base model: the provider's own default model.
    ProviderDefault,
}

/// Why a launch's harness and model combination cannot run, carried as structured facts so each
/// surface renders in its own terms through [`HarnessRefusal::render`].
///
/// [`std::fmt::Display`] renders in tool-field terms (`harness` and `model`, without CLI flags or
/// `tier`); CLI surfaces supply their own [`HarnessRefusalSurface`].
#[derive(Clone, Debug, PartialEq, Eq, thiserror::Error)]
pub enum HarnessRefusal {
    /// A fresh launch pinned `harness` without also naming a model (or on the CLI, a tier),
    /// naming the target and what model it would have run.
    NeedsModel {
        harness: agents::Runtime,
        target_kind: HarnessTargetKind,
        target_name: String,
        runtime_kind: String,
        moves_with_model: bool,
        model: HarnessTargetModel,
    },
    /// A fresh launch pinned `harness` without a model or tier and no definition facts could be
    /// resolved (lookup failed or layout had no agent cell).
    NeedsModelPlain { harness: agents::Runtime },
    /// A fresh launch pinned a `harness` whose adapter takes no per-launch model, so the
    /// harness-needs-model rule cannot be satisfied on it.
    NoModelSupport { harness: agents::Runtime },
    /// An explicit `harness` cannot run `model`, which belongs to `model_kind`.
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
    /// Refuses when `harness` cannot take a per-launch model override (for example `droid` or
    /// `deepseek`), so a fresh launch cannot satisfy the harness-needs-model rule on it.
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

    /// Refuses when an explicit harness cannot run `model`, returning structured facts for the
    /// calling surface to render.
    pub fn check_model(harness: agents::Runtime, model: &str) -> Result<(), Self> {
        if harness.runs_model(model) {
            return Ok(());
        }
        let model_kind = agents::definition_model_kind(model)
            .expect("runs_model returns false only when model names another kind");
        Err(Self::IncompatibleModel {
            harness,
            model: model.to_owned(),
            model_kind,
        })
    }

    /// Render this refusal using `surface`'s input names.
    pub fn render(&self, surface: HarnessRefusalSurface) -> String {
        let mut out = String::new();
        let _ = self.write_for(surface, &mut out);
        out
    }

    /// Refine a scope-neutral [`HarnessTargetKind::Profile`] refusal once the caller knows its
    /// [`super::effective::ProfileScope`].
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
                let target_name = crate::packs::one_line(target_name);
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

/// Why no engine could be chosen.
#[derive(Clone, Debug, PartialEq, Eq, thiserror::Error)]
pub(crate) enum EngineErr {
    /// The written lines or the flags contradict each other.
    #[error("{0}")]
    Conflict(String),
    /// A launch-time harness and model combination cannot run.
    #[error(transparent)]
    Harness(#[from] HarnessRefusal),
    /// A definition the build under the chosen engine depends on failed: the chain or the final
    /// kind's base.
    #[error("{}", .0.message)]
    DependsOnFailed(DefinitionErr),
    /// The build under the chosen engine failed for another reason.
    #[error("{}", .0.message)]
    Unbuildable(DefinitionErr),
    /// No entry at the tier, or above it where the walk climbs, builds and takes a launch.
    /// `blocked` is the first failed definition an entry depended on, the one to fix.
    #[error("{reason}")]
    NoEligible {
        tier: ModelTier,
        reason: String,
        exclusions: BTreeMap<String, DefinitionErr>,
        blocked: Option<DefinitionCause>,
    },
    /// L now runs on another kind and does not build under the session's.
    #[error("now resolves to {now}, but this session is {was}")]
    KindChanged { was: String, now: String },
}

impl EngineErr {
    /// The refusal of the definition at `path` that asked for this engine.
    pub(super) fn into_definition_err(self, path: &Path) -> DefinitionErr {
        match self {
            Self::DependsOnFailed(error) | Self::Unbuildable(error) => error,
            Self::NoEligible {
                reason, blocked, ..
            } => DefinitionErr::new(path, reason)
                .with_cause(blocked.unwrap_or(DefinitionCause::Invalid)),
            other => DefinitionErr::new(path, other.to_string()),
        }
    }
}

/// Builds a launch under a kind and variant with a model (`None`: the harness base's).
pub(crate) type Build<'a, T> =
    dyn FnMut(&str, Option<&'static Variant>, Option<&str>) -> Result<T, DefinitionErr> + 'a;

/// What one choice is told about the world. `T` is what a build yields, handed back with the
/// engine it was built under.
pub(crate) struct Probe<'a, T> {
    /// Builds the launch under a kind and variant with a model (`None`: the harness base's), or
    /// says why it cannot.
    pub build: &'a mut Build<'a, T>,
    /// Why a model on a kind cannot take a launch now, or `None` when it can.
    pub unavailable: &'a mut dyn FnMut(&str, &str) -> Option<TierSkipReason>,
}

/// The lines a definition's chain writes about its kind, merged leaf first, before the harness
/// base.
pub(super) struct Lines<'a> {
    /// The kind and variant the chain's `harness` lines end on, before a model moves them; empty
    /// for a chain rooted in a tier alone.
    pub kind: &'a str,
    pub variant: Option<&'static Variant>,
    pub model: Option<&'a str>,
    /// The family a model no provider owns runs on.
    pub family: Option<&'a str>,
}

/// The launched name L as the engine reads it.
#[derive(Clone, Debug)]
pub(crate) struct Side<'a> {
    /// The name as the user gave it, for messages.
    pub name: &'a str,
    /// The kind and variant it runs on with no flag.
    pub kind: &'a str,
    pub variant: Option<&'static Variant>,
    /// The model or tier its written lines set, merged over its chain before the harness base.
    pub model: Option<&'a str>,
    pub tier: Option<ModelTier>,
    /// Whether this profile wrote (or inherited along its definition chain) `model: inherit`.
    pub inherit_model: bool,
    pub preference: TierPreference,
    /// Whether it names a definition file, a harness base included; a bare provider name does not.
    pub file: bool,
}

impl<'a> Side<'a> {
    /// A bare provider name: no file and no written lines.
    pub(crate) fn bare(name: &'a str, kind: &'a str, variant: Option<&'static Variant>) -> Self {
        Self {
            name,
            kind,
            variant,
            model: None,
            tier: None,
            inherit_model: false,
            preference: family(kind),
            file: false,
        }
    }
}

/// A fresh launch: L, an optional `--harness` pin, the model the launched team role writes, the
/// `--model` and `--tier` flags, and the parent's engine on a supervised subagent launch.
pub(crate) struct Launch<'a> {
    pub l: Side<'a>,
    pub target_kind: HarnessTargetKind,
    pub target_name: Option<&'a str>,
    /// The model the launched target's harness base supplies when the target's own lines set none.
    /// Read only by [`needs_model_refusal`] so refusals name that model instead of the provider
    /// default; [`launch`] keeps reading [`Side::model`] and `Model::FromBase`.
    pub base_model: Option<&'a str>,
    pub harness: Option<agents::Runtime>,
    pub role: Option<&'a str>,
    pub model: Option<&'a str>,
    pub tier: Option<ModelTier>,
    pub parent: Option<&'a ParentEngine>,
}

/// A resume of a session: its kind, L as its lines stand now, an optional `--harness` pin, the
/// flags, and what the session's launch recorded.
pub(crate) struct Resume<'a> {
    pub session: &'a str,
    pub l: Side<'a>,
    pub harness: Option<agents::Runtime>,
    pub model: Option<&'a str>,
    pub tier: Option<ModelTier>,
    /// The recorded launch's model when a record exists; `Some(None)` when it ran with none.
    pub recorded: Option<Option<&'a str>>,
    pub stamp: Option<&'a TierStamp>,
}

/// The variant a launch runs: its owner's, kept only when the final kind is the owner's kind.
pub(crate) fn variant(
    kind: &str,
    owner_kind: &str,
    owner_variant: Option<&'static Variant>,
) -> Option<&'static Variant> {
    owner_variant.filter(|_| kind == owner_kind)
}

/// The kind `model` moves an engine on `kind` to: the model's provider, unless `kind` keeps
/// the model.
pub(super) fn model_moves_to(kind: Option<&str>, model: &str) -> Option<&'static str> {
    agents::definition_model_kind(model)
        .filter(|_| !kind.is_some_and(|kind| agents::keeps_model(kind, model)))
}

/// Whether a model inherited from `from_kind` survives a switch to `to_kind`.
pub(crate) fn keeps_inherited_model(from_kind: &str, to_kind: &str, model: &str) -> bool {
    from_kind == to_kind
        || agents::definition_model_kind(model) == Some(to_kind)
        || agents::keeps_model(to_kind, model)
}

/// The kind a team seat runs on: a model its role writes moves it to the model's provider
/// unless the agent runs every provider's models, and a model its chain wrote moves it unless
/// the agent keeps that model.
pub(crate) fn seat_kind<'a>(
    agent_kind: &'a str,
    model: Option<&str>,
    role_writes_model: bool,
) -> &'a str {
    model
        .and_then(|model| {
            let kept = if role_writes_model {
                agents::runs_other_providers_models(agent_kind)
            } else {
                agents::keeps_model(agent_kind, model)
            };
            agents::definition_model_kind(model).filter(|_| !kept)
        })
        .unwrap_or(agent_kind)
}

fn family(kind: &str) -> TierPreference {
    TierPreference {
        model: None,
        family: Some(kind.to_owned()),
    }
}

/// The kind and variant a definition's lines run on before any tier walk: a provider that runs
/// every provider's models keeps them, a model of another provider moves them there, and a model
/// no provider owns runs on the chain's family.
pub(super) fn file_kind<'a>(
    lines: &Lines<'a>,
) -> Result<(&'a str, Option<&'static Variant>), EngineErr> {
    if agents::runs_other_providers_models(lines.kind) {
        return Ok((lines.kind, lines.variant));
    }
    let kind = if let Some(owner) = lines
        .model
        .and_then(|model| model_moves_to(Some(lines.kind), model))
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

/// A definition's own engine: its lines' kind, or the walk of its tier over the kinds that
/// build.
pub(super) fn file<T>(
    lines: &Lines<'_>,
    tier: Option<ModelTier>,
    preference: &TierPreference,
    tiers: &TierConfig,
    probe: &mut Probe<'_, T>,
) -> Result<(Engine, T), EngineErr> {
    let (kind, variant) = file_kind(lines)?;
    match tier {
        Some(tier) => walk_tier(tiers, tier, preference, kind, variant, None, probe),
        None => build(kind, variant, Model::written(lines.model), None, probe),
    }
}

/// Refuses when an explicit harness cannot run `model`, returning structured facts for the
/// calling surface to render.
pub(crate) fn check_harness_model(
    harness: agents::Runtime,
    model: &str,
) -> Result<(), HarnessRefusal> {
    HarnessRefusal::check_model(harness, model)
}

fn needs_model_refusal(harness: agents::Runtime, req: &Launch<'_>) -> HarnessRefusal {
    let runs_any = agents::runs_other_providers_models(req.l.kind);
    let moves_with_model = !runs_any && (req.l.file || req.l.kind.is_empty());
    let model = if req.l.inherit_model {
        HarnessTargetModel::Inherit
    } else if let Some(role_model) = req.role {
        HarnessTargetModel::Named {
            model: role_model.to_owned(),
            provider_kind: agents::definition_model_kind(role_model),
        }
    } else if let Some(tier) = req.l.tier {
        HarnessTargetModel::Tier(tier)
    } else if let Some(model) = req.l.model.or(req.base_model) {
        HarnessTargetModel::Named {
            model: model.to_owned(),
            provider_kind: agents::definition_model_kind(model),
        }
    } else {
        HarnessTargetModel::ProviderDefault
    };
    HarnessRefusal::NeedsModel {
        harness,
        target_kind: req.target_kind,
        target_name: req.target_name.unwrap_or(req.l.name).to_owned(),
        runtime_kind: req.l.kind.to_owned(),
        moves_with_model,
        model,
    }
}

/// Refuses flags that contradict each other or an explicit harness, including pinning a harness
/// whose adapter takes no per-launch model.
pub(crate) fn check_flags(
    harness: Option<agents::Runtime>,
    model: Option<&str>,
    tier: Option<ModelTier>,
) -> Result<(), EngineErr> {
    if let Some(harness) = harness {
        HarnessRefusal::check_pin(harness)?;
    }
    if tier.is_some() && model.is_some() {
        return Err(EngineErr::Conflict(
            "choose one of --tier and --model".to_owned(),
        ));
    }
    if let Some(tier) = model.and_then(ModelTier::from_model) {
        return Err(EngineErr::Conflict(format!("use `--tier {tier}`")));
    }
    if model.is_some_and(super::is_inherit_model) {
        return Err(EngineErr::Conflict(
            "`--model inherit` is not a launch model: `inherit` belongs in a subagent profile's \
             `model:`; pass a concrete model or omit `--model`"
                .to_owned(),
        ));
    }
    if let (Some(harness), Some(model)) = (harness, model) {
        check_harness_model(harness, model)?;
    }
    Ok(())
}

/// A fresh launch's engine, flags first: pinning a harness whose adapter takes no per-launch model
/// refuses with [`HarnessRefusal::NoModelSupport`]; any other explicit harness H must also be
/// given a model (or on the CLI, a tier), otherwise it refuses with [`HarnessRefusal::NeedsModel`].
/// With H and a tier, the tier walks entries H owns or keeps
/// ([`agents::Runtime::runs_tier_model`]); with H and an explicit model, H runs it if
/// [`agents::Runtime::runs_model`] accepts it. Without H, a model moves the seat unless its chain
/// keeps it. The chosen engine is built through `probe`.
pub(crate) fn launch<T>(
    req: &Launch<'_>,
    tiers: &TierConfig,
    probe: &mut Probe<'_, T>,
) -> Result<(Engine, T), EngineErr> {
    check_flags(req.harness, req.model, req.tier)?;
    if let Some(harness) = req.harness
        && req.model.is_none()
        && req.tier.is_none()
    {
        return Err(EngineErr::Harness(needs_model_refusal(harness, req)));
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
                let kind = if req.l.file || req.l.kind.is_empty() {
                    let from = (!req.l.kind.is_empty()).then_some(req.l.kind);
                    match model_moves_to(from, model) {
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
            return inherit_from_parent(&req.l, req.harness, parent, probe);
        } else if let Some(harness) = req.harness {
            (harness.kind(), harness.variant, Model::FromBase)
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
        match req.harness {
            Some(harness) => {
                check_harness_model(harness, model)?;
                (
                    harness.kind(),
                    harness.variant,
                    Model::Named(model.to_owned()),
                )
            }
            None => {
                let kind = seat_kind(req.l.kind, Some(model), true);
                (
                    kind,
                    variant(kind, req.l.kind, req.l.variant),
                    Model::Named(model.to_owned()),
                )
            }
        }
    } else if let Some(tier) = req.l.tier {
        return walk_tier(
            tiers,
            tier,
            &req.l.preference,
            req.l.kind,
            req.l.variant,
            req.harness,
            probe,
        );
    } else {
        match req.harness {
            Some(harness) => {
                if let Some(model) = req.l.model {
                    check_harness_model(harness, model)?;
                    (
                        harness.kind(),
                        harness.variant,
                        Model::Named(model.to_owned()),
                    )
                } else {
                    (harness.kind(), harness.variant, Model::FromBase)
                }
            }
            None => (req.l.kind, req.l.variant, Model::written(req.l.model)),
        }
    };
    build(kind, chosen_variant, model, None, probe)
}

fn inherit_from_parent<T>(
    l: &Side<'_>,
    harness: Option<agents::Runtime>,
    parent: &ParentEngine,
    probe: &mut Probe<'_, T>,
) -> Result<(Engine, T), EngineErr> {
    let parent_kind = parent.kind();
    if harness.is_none() && !l.kind.is_empty() && l.kind != parent_kind {
        return Err(EngineErr::Conflict(format!(
            "profile `{}` pins harness `{}` with `model: inherit`, which cannot inherit \
             from a {parent_kind} parent; pass `--model` or remove `harness`",
            l.name, l.kind
        )));
    }
    match parent {
        ParentEngine::Unsupported { reason, .. } => Err(EngineErr::Conflict(reason.clone())),
        ParentEngine::Resolved {
            kind,
            model,
            identity,
        } => match harness {
            None => build(
                kind,
                variant(kind, l.kind, l.variant),
                Model::written(model.as_deref()),
                None,
                probe,
            ),
            Some(harness) if harness.kind() == kind => build(
                harness.kind(),
                harness.variant,
                Model::written(model.as_deref()),
                None,
                probe,
            ),
            Some(harness) => {
                let Some(id) = identity.as_deref() else {
                    return Err(EngineErr::Conflict(format!(
                        "--harness {} cannot inherit from a {kind} parent whose model is \
                         unknown; pass `--model` or omit `--harness`",
                        harness.name()
                    )));
                };
                check_harness_model(harness, id)?;
                build(
                    harness.kind(),
                    harness.variant,
                    Model::Named(id.to_owned()),
                    None,
                    probe,
                )
            }
        },
    }
}

/// Why `harness` cannot resume a session of kind `session`, or `None` when it is of that kind.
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

/// A resume's engine, held to the session's kind: `--harness` of another kind refuses; `--tier`
/// takes its own row on that kind and never climbs; `--model` runs as given unless it names a
/// tier or a model the session's kind does not run; then the record's model when a record exists,
/// none included, keeping the stamp only when it names that model; else the stamp's; else L's
/// tier, never climbing, or L's model where the session's kind keeps it. A failed build under the
/// session's kind reads as [`EngineErr::KindChanged`] only when L now runs on another kind.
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
    check_flags(None, req.model, req.tier)?;
    if let Some(model) = req.model
        && let Some(owner) = model_moves_to(Some(session), model).filter(|owner| *owner != session)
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
            .filter(|model| keeps_inherited_model(req.l.kind, session, model));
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
    let built = (probe.build)(kind, variant, model.named()).map_err(|error| {
        if matches!(error.cause, DefinitionCause::DependsOnFailed { .. }) {
            EngineErr::DependsOnFailed(error)
        } else {
            EngineErr::Unbuildable(error)
        }
    })?;
    Ok((
        Engine {
            kind: kind.to_owned(),
            variant,
            model,
            tier,
        },
        built,
    ))
}

/// A tier entry a definition cannot run: the first entry of its kind at the tier or above, and
/// why the build under that kind and model failed.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct TierExclusion {
    pub tier: ModelTier,
    pub model: String,
    pub kind: String,
    pub reason: String,
}

/// The family that runs every provider's models, when `preference` names one.
fn client(preference: &TierPreference) -> Option<&str> {
    preference
        .family
        .as_deref()
        .filter(|kind| agents::runs_other_providers_models(kind))
}

/// Builds each kind a walk of `tier` under `preference` (or a pinned `--harness`) tries, once:
/// the pinned harness under its first eligible entry ([`agents::Runtime::runs_tier_model`]), else
/// the one engine when the family runs every provider's models, else each kind the tier table
/// names from `tier` up under its first entry's model. Returns the builds and the refusals, by
/// kind.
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
            .find(|(_, _, model)| harness.runs_tier_model(model))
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

/// The entries of `tier` and the tiers above it that a definition cannot run, one per kind a
/// walk of `tier` under `preference` builds through `probe` and that refuses.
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

/// Walks `tier` upward under `preference` and an optional `--harness` pin: builds each candidate
/// kind once, as [`tier_builds`] does, then picks as [`pick_tier`] does.
pub(super) fn walk_tier<T>(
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

/// Walks `tier` upward under `preference` (and an optional `--harness` pin) over kinds already
/// built (`built`) or refused (`exclusions`): passes over the refused kinds and the models
/// `unavailable` names, takes the first buildable eligible entry when every one is unavailable,
/// and never descends. The variant is the pin's or owner's, by [`variant`].
fn pick_tier<T>(
    tiers: &TierConfig,
    tier: ModelTier,
    preference: &TierPreference,
    (owner_kind, owner_variant): (&str, Option<&'static Variant>),
    pinned: Option<agents::Runtime>,
    (mut built, exclusions): (BTreeMap<String, T>, BTreeMap<String, DefinitionErr>),
    unavailable: &mut dyn FnMut(&str, &str) -> Option<TierSkipReason>,
) -> Result<(Engine, T), EngineErr> {
    // Any one model clears the tier, so the first failed dependency met is the one to fix.
    let blocked = OnceCell::new();
    let pick = tiers
        .walk(
            tier,
            preference,
            pinned,
            |kind| {
                let error: &DefinitionErr = exclusions.get(kind)?;
                if matches!(error.cause, DefinitionCause::DependsOnFailed { .. }) {
                    blocked.get_or_init(|| error.cause.clone());
                }
                Some(error.message.as_str())
            },
            |kind, model| unavailable(kind, model),
        )
        .map_err(|error| EngineErr::NoEligible {
            tier,
            reason: match pinned {
                Some(harness) => format!(
                    "--harness {} has {error}; pass a {} `--model` or `--tier`, or omit \
                     `--harness`",
                    harness.name(),
                    harness.kind()
                ),
                None => error.to_string(),
            },
            exclusions,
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
        kind: pick.kind,
    };
    Ok((engine, render))
}

/// The model `tier` gives a resume on `kind`: the first entry of that tier alone, on `kind` or
/// any provider when `kind` runs every provider's models, that can take a launch, else that
/// tier's first such entry. It never climbs.
pub(super) fn session_tier(
    tiers: &TierConfig,
    tier: ModelTier,
    kind: &str,
    unavailable: &mut dyn FnMut(&str, &str) -> Option<TierSkipReason>,
) -> Result<TierStamp, EngineErr> {
    let runs_any = agents::runs_other_providers_models(kind);
    let mut skipped = Vec::new();
    let mut first = None;
    let model = tiers
        .entries(tier)
        .filter(|(row, family, _)| *row == tier && (runs_any || *family == Some(kind)))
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
            // Match the fresh walk's best-effort availability, without climbing.
            skipped.clear();
            first
        })
        .ok_or_else(|| {
            let working = tiers
                .entries(ModelTier::Intern)
                .filter_map(|(tier, family, _)| (runs_any || family == Some(kind)).then_some(tier))
                .collect::<BTreeSet<_>>()
                .into_iter()
                .map(|tier| tier.to_string())
                .collect::<Vec<_>>();
            EngineErr::NoEligible {
                tier,
                reason: format!(
                    "tier {tier} has no entry for {kind}; tiers carrying {kind}: {}",
                    if working.is_empty() {
                        "none".into()
                    } else {
                        working.join(", ")
                    }
                ),
                exclusions: BTreeMap::new(),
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
