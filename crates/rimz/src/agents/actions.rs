//! Typed action requests, planner results, and per-adapter static recipes.
//!
//! Callers outside `agents` plan actions through [`super::AgentDefinition`] or the
//! kind-keyed lookup in [`super::registry`] rather than reading raw recipes on
//! [`super::AgentSpec`].

use std::fmt;

use crate::pane::keys::{KeyStep, NamedKey};

/// Outcome of planning one action request for an agent.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ActionPlan<R> {
    /// Backed by a recipe verified against the agent.
    Available(R),
    /// Executable default for an adapter with no verified recipe for this action family.
    ///
    /// Delivery executes this like [`Self::Available`], while policies that require verified
    /// support (such as [`crate::agents::auto_compact_enforcer`]) must not rely on it.
    UnverifiedFallback(R),
    /// The adapter cannot perform this request variant.
    Unsupported,
}

impl<R> ActionPlan<R> {
    /// The executable recipe carried by [`Self::Available`] or [`Self::UnverifiedFallback`],
    /// or `None` when [`Self::Unsupported`].
    pub fn recipe(self) -> Option<R> {
        match self {
            Self::Available(recipe) | Self::UnverifiedFallback(recipe) => Some(recipe),
            Self::Unsupported => None,
        }
    }

    /// Whether the plan is backed by a recipe verified against the agent.
    pub fn is_available(&self) -> bool {
        matches!(self, Self::Available(_))
    }
}

/// One key-driven delivery request against an agent's composer.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum DeliverRequest {
    /// Submits typed text for the running turn, or opens a turn on a resting agent.
    ///
    /// A steer, and an interrupt after its stop, request this; a forced steer onto an open
    /// prompt drops a leading [`Self::Queue`] prefix when a chord follows it
    /// (`message::prompt_chord`). A key that acts on an earlier key's effect carries a pause,
    /// since a busy agent can read both before it applies the first.
    SendNow,
    /// Submits typed text behind a running turn, or opens a turn on a resting agent.
    ///
    /// A boundary prompt delivery requests this.
    Queue,
    /// Submits a typed slash command, or a slash-led boundary prompt.
    SlashCommand,
    /// Stops the running turn.
    Interrupt,
}

impl fmt::Display for DeliverRequest {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self {
            Self::SendNow => "send now",
            Self::Queue => "queue",
            Self::SlashCommand => "slash command",
            Self::Interrupt => "interrupt",
        })
    }
}

/// Verified timed key sequences an adapter declares for delivery requests.
///
/// Each member is `Option` so a variant an adapter cannot perform is `None` and plans
/// [`ActionPlan::Unsupported`]. An adapter whose keys have not been verified against the live
/// agent leaves [`ActionRecipes::deliver`] `None` instead, planning
/// [`ActionPlan::UnverifiedFallback`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) struct DeliverRecipes {
    pub(super) send_now: Option<&'static [KeyStep]>,
    pub(super) queue: Option<&'static [KeyStep]>,
    pub(super) slash_command: Option<&'static [KeyStep]>,
    pub(super) interrupt: Option<&'static [KeyStep]>,
}

impl DeliverRecipes {
    fn get(self, request: DeliverRequest) -> Option<&'static [KeyStep]> {
        match request {
            DeliverRequest::SendNow => self.send_now,
            DeliverRequest::Queue => self.queue,
            DeliverRequest::SlashCommand => self.slash_command,
            DeliverRequest::Interrupt => self.interrupt,
        }
    }
}

const FALLBACK_ENTER: &[KeyStep] = &[KeyStep::now(NamedKey::Enter)];
const FALLBACK_ESCAPE: &[KeyStep] = &[KeyStep::now(NamedKey::Escape)];

fn fallback_deliver(request: DeliverRequest) -> &'static [KeyStep] {
    match request {
        DeliverRequest::SendNow | DeliverRequest::Queue | DeliverRequest::SlashCommand => {
            FALLBACK_ENTER
        }
        DeliverRequest::Interrupt => FALLBACK_ESCAPE,
    }
}

/// Static per-adapter action recipes read by pure planners on [`super::AgentDefinition`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) struct ActionRecipes {
    /// Verified delivery recipes, or `None` when composer keys have not been verified against
    /// the agent (every [`DeliverRequest`] plans [`ActionPlan::UnverifiedFallback`]).
    pub(super) deliver: Option<DeliverRecipes>,
}

impl ActionRecipes {
    /// No verified recipes for any action family.
    pub(super) const EMPTY: Self = Self { deliver: None };

    pub(super) fn plan_deliver(self, request: DeliverRequest) -> ActionPlan<&'static [KeyStep]> {
        match self.deliver {
            Some(recipes) => match recipes.get(request) {
                Some(steps) => ActionPlan::Available(steps),
                None => ActionPlan::Unsupported,
            },
            None => ActionPlan::UnverifiedFallback(fallback_deliver(request)),
        }
    }
}
