use std::fmt;

use crate::pane::keys::{KeyStep, NamedKey};

#[derive(Debug, PartialEq, Eq)]
pub enum ActionPlan<R> {
    Available(R),
    UnverifiedFallback(R),
    Unsupported,
}

impl<R> ActionPlan<R> {
    pub fn recipe(self) -> Option<R> {
        match self {
            Self::Available(recipe) | Self::UnverifiedFallback(recipe) => Some(recipe),
            Self::Unsupported => None,
        }
    }

    pub fn is_available(&self) -> bool {
        matches!(self, Self::Available(_))
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum DeliverRequest {
    SendNow,
    Queue,
    SlashCommand,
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

#[derive(Clone, Copy, Debug)]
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

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum CompactRequest {
    Plain,
    Guided,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum CompactGuidance {
    Trailing,
    Bare,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum CompactContinuation {
    SeparatePrompt,
    InlineNextPrompt,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum CompactMidTurn {
    Steer,
    InterruptThenCommand,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct CompactRecipe {
    pub token: &'static str,
    pub guidance: CompactGuidance,
    pub continuation: CompactContinuation,
    pub mid_turn: CompactMidTurn,
}

impl CompactRecipe {
    pub fn render(self, guidance: &str) -> String {
        let mut command = self.token.to_owned();
        if self.guidance == CompactGuidance::Trailing {
            let folded = guidance.split_whitespace().collect::<Vec<_>>().join(" ");
            if !folded.is_empty() {
                command.push(' ');
                command.push_str(&folded);
            }
        }
        command
    }
}

#[derive(Clone, Copy, Debug)]
pub(super) struct ActionRecipes {
    pub(super) deliver: Option<DeliverRecipes>,
    pub(super) compact: Option<CompactRecipe>,
}

impl ActionRecipes {
    pub(super) const EMPTY: Self = Self {
        deliver: None,
        compact: None,
    };

    pub(super) fn plan_deliver(self, request: DeliverRequest) -> ActionPlan<&'static [KeyStep]> {
        match self.deliver {
            Some(recipes) => match recipes.get(request) {
                Some(steps) => ActionPlan::Available(steps),
                None => ActionPlan::Unsupported,
            },
            None => ActionPlan::UnverifiedFallback(fallback_deliver(request)),
        }
    }

    pub(super) fn plan_compact(self, request: CompactRequest) -> ActionPlan<CompactRecipe> {
        let Some(recipe) = self.compact else {
            return ActionPlan::Unsupported;
        };
        if request == CompactRequest::Guided && recipe.guidance == CompactGuidance::Bare {
            return ActionPlan::Unsupported;
        }
        ActionPlan::Available(recipe)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn inline_next_prompt_compact_recipes_use_bare_guidance() {
        let mut checked = 0usize;
        for definition in super::super::registry::BUILTINS {
            let Some(recipe) = definition.plan_compact(CompactRequest::Plain).recipe() else {
                continue;
            };
            if recipe.continuation == CompactContinuation::InlineNextPrompt {
                checked += 1;
                assert_eq!(
                    recipe.guidance,
                    CompactGuidance::Bare,
                    "{}: InlineNextPrompt compact recipe must declare CompactGuidance::Bare",
                    definition.spec().kind
                );
                assert_eq!(
                    definition.plan_compact(CompactRequest::Guided),
                    ActionPlan::Unsupported,
                    "{}: InlineNextPrompt compact recipe must not accept Guided requests",
                    definition.spec().kind
                );
            }
        }
        assert!(checked > 0);
    }

    #[test]
    fn compact_recipe_render_folds_whitespace_drops_blank_and_ignores_bare_guidance() {
        let trailing = CompactRecipe {
            token: "/compact",
            guidance: CompactGuidance::Trailing,
            continuation: CompactContinuation::SeparatePrompt,
            mid_turn: CompactMidTurn::InterruptThenCommand,
        };
        assert_eq!(
            trailing.render("keep\nthe\t plan"),
            "/compact keep the plan"
        );
        assert_eq!(trailing.render(" \t\n "), "/compact");
        assert_eq!(trailing.render(""), "/compact");

        let bare = CompactRecipe {
            guidance: CompactGuidance::Bare,
            ..trailing
        };
        assert_eq!(bare.render("preserve plan"), "/compact");
    }
}
