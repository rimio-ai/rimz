//! Provider-neutral typed answer requests, per-kind adapter capabilities, and
//! pane-action recipes.

use super::definition::AgentDefinition;
use super::lifecycle::AskKind;
use crate::pane::keys::NamedKey;
use crate::transcript::{AskOption, AskQuestion};

/// Semantic decision for a blocking permission prompt.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PermissionDecision {
    /// Approve the current tool call once.
    Allow,
}

/// Semantic decision for a blocking plan-approval prompt.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PlanDecision {
    /// Approve the plan through the single action the adapter offers.
    Approve,
}

/// Backend-neutral pane action emitted when answering a native ask.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum AnswerStep {
    Text(String),
    Key(NamedKey),
    Paste(String),
}

/// Static pane action inside a constant menu-decision recipe.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum StaticAnswerStep {
    Text(&'static str),
    Key(NamedKey),
}

/// Static option metadata displayed for an adapter's offered menu decision.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) struct DecisionOption {
    pub(super) label: &'static str,
    pub(super) description: Option<&'static str>,
    pub(super) caution: Option<&'static str>,
}

/// One semantic menu decision an adapter offers from the shell, pairing the
/// presented option with its constant key recipe and the actions kept in the
/// native pane.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) struct DecisionOffer<D: Copy + 'static> {
    pub(super) decision: D,
    pub(super) option: DecisionOption,
    pub(super) steps: &'static [StaticAnswerStep],
    pub(super) pane_actions: &'static str,
}

impl<D: Copy + 'static> DecisionOffer<D> {
    pub(super) fn ask_option(&self) -> AskOption {
        AskOption {
            label: self.option.label.to_owned(),
            description: self.option.description.map(str::to_owned),
            caution: self.option.caution.map(str::to_owned),
        }
    }

    fn answer_steps(&self) -> Vec<AnswerStep> {
        self.steps
            .iter()
            .map(|step| match *step {
                StaticAnswerStep::Text(text) => AnswerStep::Text(text.to_owned()),
                StaticAnswerStep::Key(key) => AnswerStep::Key(key),
            })
            .collect()
    }
}

/// Validated reference to one option of an open ask's [`AskQuestion`].
///
/// Only minted from that question's options, so its position is always in
/// bounds for that question.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct OptionRef<'a> {
    index: usize,
    option: &'a AskOption,
}

impl<'a> OptionRef<'a> {
    /// Mint a reference to zero-based option `index` on `question`, returning
    /// `None` when `index` is out of range.
    pub fn from_question(question: &'a AskQuestion, index: usize) -> Option<Self> {
        let option = question.options.get(index)?;
        Some(Self { index, option })
    }

    /// Zero-based position in the owning question's option list.
    pub(super) fn index(&self) -> usize {
        self.index
    }

    /// Option metadata for this pick.
    pub fn option(&self) -> &'a AskOption {
        self.option
    }
}

/// Why a candidate question answer could not be bound to its open ask.
#[derive(Clone, Debug, PartialEq, Eq, thiserror::Error)]
pub enum QuestionAnswerErr {
    #[error("question list cannot be empty")]
    NoQuestions,
    #[error("expected {expected} answers, got {actual}")]
    CountMismatch { expected: usize, actual: usize },
    #[error("option pick does not belong to the answered question")]
    ForeignOption,
    #[error("answer is bound to a different question")]
    ForeignQuestion,
    #[error("answer text cannot be empty")]
    BlankText,
    #[error("answer is empty")]
    EmptyAnswer,
    #[error("an option can be selected only once")]
    DuplicatePick,
    #[error("question is single-select")]
    MultipleOnSingleSelect,
}

/// One validated answer bound to a specific [`AskQuestion`].
///
/// Enforces option ownership, non-blank text, at least one pick or text, no
/// duplicate picks (preserving caller order), and at most one pick when the
/// question is single-select.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct QuestionAnswer<'a> {
    question: &'a AskQuestion,
    picks: Vec<OptionRef<'a>>,
    text: Option<String>,
}

impl<'a> QuestionAnswer<'a> {
    /// Validate and bind `picks` and optional `text` to `question`.
    pub fn new(
        question: &'a AskQuestion,
        picks: Vec<OptionRef<'a>>,
        text: Option<String>,
    ) -> Result<Self, QuestionAnswerErr> {
        if text.as_deref().is_some_and(|value| value.trim().is_empty()) {
            return Err(QuestionAnswerErr::BlankText);
        }
        if picks.is_empty() && text.is_none() {
            return Err(QuestionAnswerErr::EmptyAnswer);
        }
        for pick in &picks {
            let owned = question
                .options
                .get(pick.index)
                .is_some_and(|option| std::ptr::eq(option, pick.option));
            if !owned {
                return Err(QuestionAnswerErr::ForeignOption);
            }
        }
        let mut unique = picks.iter().map(OptionRef::index).collect::<Vec<_>>();
        unique.sort_unstable();
        unique.dedup();
        if unique.len() != picks.len() {
            return Err(QuestionAnswerErr::DuplicatePick);
        }
        if picks.len() > 1 && !question.multi_select {
            return Err(QuestionAnswerErr::MultipleOnSingleSelect);
        }
        Ok(Self {
            question,
            picks,
            text,
        })
    }

    /// Question this answer is bound to.
    pub fn question(&self) -> &'a AskQuestion {
        self.question
    }

    /// Validated picks in caller order.
    pub fn picks(&self) -> &[OptionRef<'a>] {
        &self.picks
    }

    /// Validated non-blank free-text answer, if supplied.
    pub fn text(&self) -> Option<&str> {
        self.text.as_deref()
    }
}

/// Non-empty, count-checked question answers bound one-to-one to an open ask's
/// questions.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct QuestionAnswers<'a> {
    answers: &'a [QuestionAnswer<'a>],
}

impl<'a> QuestionAnswers<'a> {
    /// Bind `answers` positionally to `questions`, rejecting an empty question
    /// list, a count mismatch, or an answer bound to a different question.
    pub fn new(
        questions: &'a [AskQuestion],
        answers: &'a [QuestionAnswer<'a>],
    ) -> Result<Self, QuestionAnswerErr> {
        if questions.is_empty() {
            return Err(QuestionAnswerErr::NoQuestions);
        }
        if questions.len() != answers.len() {
            return Err(QuestionAnswerErr::CountMismatch {
                expected: questions.len(),
                actual: answers.len(),
            });
        }
        for (question, answer) in questions.iter().zip(answers) {
            if !std::ptr::eq(question, answer.question) {
                return Err(QuestionAnswerErr::ForeignQuestion);
            }
        }
        Ok(Self { answers })
    }

    pub(super) fn items(&self) -> &'a [QuestionAnswer<'a>] {
        self.answers
    }
}

/// Typed answer request crossing the adapter boundary, one variant per
/// shell-answerable [`AskKind`] (excluding pane-only [`AskKind::DiffReview`]).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum AnswerRequest<'a> {
    Permission(PermissionDecision),
    PlanApproval(PlanDecision),
    Question(QuestionAnswers<'a>),
}

/// Typed failure when planning an [`AnswerRequest`] for an adapter.
#[derive(Clone, Debug, PartialEq, Eq, thiserror::Error)]
pub enum AnswerErr {
    /// The adapter offers no shell answer for this ask kind or decision.
    #[error("{kind} does not support answering {} asks", ask_kind.short_label())]
    Unsupported {
        kind: &'static str,
        ask_kind: AskKind,
    },
    /// The adapter answers this ask kind, but refuses this request shape.
    #[error("{0}")]
    Invalid(String),
}

/// Pure planner mapping validated question answers to native pane actions.
pub(super) type QuestionPlanner = fn(QuestionAnswers<'_>) -> Result<Vec<AnswerStep>, String>;

/// Per-kind shell answer capability declared by an adapter. `None` marks a
/// kind as unsupported.
#[derive(Clone, Copy, Debug)]
pub struct AnswerActions {
    pub(super) permission: Option<&'static DecisionOffer<PermissionDecision>>,
    pub(super) plan_approval: Option<&'static DecisionOffer<PlanDecision>>,
    pub(super) question: Option<QuestionPlanner>,
}

impl AnswerActions {
    pub(super) const UNSUPPORTED: Self = Self {
        permission: None,
        plan_approval: None,
        question: None,
    };

    pub(super) fn supports(&self, kind: AskKind) -> bool {
        match kind {
            AskKind::Permission => self.permission.is_some(),
            AskKind::DiffReview => false,
            AskKind::PlanApproval => self.plan_approval.is_some(),
            AskKind::Question => self.question.is_some(),
        }
    }

    /// Whether the adapter answers at least one ask kind from the shell.
    #[cfg(any(test, feature = "testkit"))]
    pub(crate) fn supports_any(&self) -> bool {
        self.permission.is_some() || self.plan_approval.is_some() || self.question.is_some()
    }

    pub(super) fn options(&self, kind: AskKind) -> Vec<AskOption> {
        match kind {
            AskKind::Permission => self
                .permission
                .map(|offer| vec![offer.ask_option()])
                .unwrap_or_default(),
            AskKind::PlanApproval => self
                .plan_approval
                .map(|offer| vec![offer.ask_option()])
                .unwrap_or_default(),
            AskKind::DiffReview | AskKind::Question => Vec::new(),
        }
    }

    pub(super) fn pane_actions(&self, kind: AskKind) -> Option<&'static str> {
        match kind {
            AskKind::Permission => self.permission.map(|offer| offer.pane_actions),
            AskKind::PlanApproval => self.plan_approval.map(|offer| offer.pane_actions),
            AskKind::DiffReview | AskKind::Question => None,
        }
    }

    /// Resolve a selected permission option label to its semantic decision.
    pub fn permission_decision(&self, label: &str) -> Option<PermissionDecision> {
        self.permission
            .filter(|offer| offer.option.label.eq_ignore_ascii_case(label))
            .map(|offer| offer.decision)
    }

    /// Resolve a selected plan-approval option label to its semantic decision.
    pub fn plan_decision(&self, label: &str) -> Option<PlanDecision> {
        self.plan_approval
            .filter(|offer| offer.option.label.eq_ignore_ascii_case(label))
            .map(|offer| offer.decision)
    }

    pub(super) fn plan(
        &self,
        kind: &'static str,
        request: &AnswerRequest<'_>,
    ) -> Result<Vec<AnswerStep>, AnswerErr> {
        match *request {
            AnswerRequest::Permission(decision) => match self.permission {
                Some(offer) if offer.decision == decision => Ok(offer.answer_steps()),
                _ => Err(AnswerErr::Unsupported {
                    kind,
                    ask_kind: AskKind::Permission,
                }),
            },
            AnswerRequest::PlanApproval(decision) => match self.plan_approval {
                Some(offer) if offer.decision == decision => Ok(offer.answer_steps()),
                _ => Err(AnswerErr::Unsupported {
                    kind,
                    ask_kind: AskKind::PlanApproval,
                }),
            },
            AnswerRequest::Question(answers) => match self.question {
                Some(planner) => planner(answers).map_err(AnswerErr::Invalid),
                None => Err(AnswerErr::Unsupported {
                    kind,
                    ask_kind: AskKind::Question,
                }),
            },
        }
    }
}

impl AgentDefinition {
    /// Plan a typed [`AnswerRequest`] into native pane actions for this agent.
    pub fn plan_answer(&self, request: &AnswerRequest<'_>) -> Result<Vec<AnswerStep>, AnswerErr> {
        self.answer_actions().plan(self.spec().kind, request)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::agents::definition_by_kind;

    fn sample_question(labels: &[&str], multi_select: bool) -> AskQuestion {
        AskQuestion {
            question: "Choose?".to_owned(),
            options: labels
                .iter()
                .map(|label| AskOption::from((*label).to_owned()))
                .collect(),
            multi_select,
            has_option_previews: false,
        }
    }

    #[test]
    fn option_ref_checks_bounds_and_exposes_option() {
        let q = sample_question(&["safe", "fast"], false);
        let first = OptionRef::from_question(&q, 0).expect("in range");
        assert_eq!(first.index(), 0);
        assert_eq!(first.option().label, "safe");
        assert_eq!(OptionRef::from_question(&q, 2), None);
    }

    #[test]
    fn question_answer_enforces_invariants_and_preserves_order() {
        let single = sample_question(&["safe", "fast"], false);
        let multi = sample_question(&["safe", "fast", "canary"], true);
        let twin = sample_question(&["safe", "fast"], false);

        for blank in ["", "   ", "\t\n"] {
            assert_eq!(
                QuestionAnswer::new(&single, Vec::new(), Some(blank.to_owned())),
                Err(QuestionAnswerErr::BlankText)
            );
        }
        assert_eq!(
            QuestionAnswer::new(&single, Vec::new(), None),
            Err(QuestionAnswerErr::EmptyAnswer)
        );
        let foreign = OptionRef::from_question(&twin, 0).unwrap();
        assert_eq!(
            QuestionAnswer::new(&single, vec![foreign], None),
            Err(QuestionAnswerErr::ForeignOption)
        );
        let p0 = OptionRef::from_question(&single, 0).unwrap();
        let p1 = OptionRef::from_question(&single, 1).unwrap();
        // Duplicate check fires before single-select cardinality check.
        assert_eq!(
            QuestionAnswer::new(&single, vec![p0, p0], None),
            Err(QuestionAnswerErr::DuplicatePick)
        );
        assert_eq!(
            QuestionAnswer::new(&single, vec![p0, p1], None),
            Err(QuestionAnswerErr::MultipleOnSingleSelect)
        );

        let m2 = OptionRef::from_question(&multi, 2).unwrap();
        let m0 = OptionRef::from_question(&multi, 0).unwrap();
        let valid = QuestionAnswer::new(&multi, vec![m2, m0], Some("note".to_owned())).unwrap();
        assert_eq!(
            valid
                .picks()
                .iter()
                .map(OptionRef::index)
                .collect::<Vec<_>>(),
            vec![2, 0]
        );
        assert_eq!(valid.text(), Some("note"));
    }

    #[test]
    fn question_answers_checks_non_empty_count_and_identity() {
        let questions = [sample_question(&["a"], false)];
        let other = [sample_question(&["a"], false)];
        assert_eq!(
            QuestionAnswers::new(&[], &[]),
            Err(QuestionAnswerErr::NoQuestions)
        );
        assert_eq!(
            QuestionAnswers::new(&questions, &[]),
            Err(QuestionAnswerErr::CountMismatch {
                expected: 1,
                actual: 0,
            })
        );
        let wrong_answer = [QuestionAnswer::new(
            &other[0],
            vec![OptionRef::from_question(&other[0], 0).unwrap()],
            None,
        )
        .unwrap()];
        assert_eq!(
            QuestionAnswers::new(&questions, &wrong_answer),
            Err(QuestionAnswerErr::ForeignQuestion)
        );
    }

    #[test]
    fn decision_labels_resolve_to_offered_decisions() {
        let claude = definition_by_kind("claude").unwrap();
        assert_eq!(
            claude.answer_actions().permission_decision("ALLOW"),
            Some(PermissionDecision::Allow)
        );
        assert_eq!(claude.answer_actions().permission_decision("deny"), None);
        assert_eq!(
            claude.answer_actions().plan_decision("approve"),
            Some(PlanDecision::Approve)
        );

        let codex = definition_by_kind("codex").unwrap();
        assert_eq!(
            codex.answer_actions().plan_decision("implement"),
            Some(PlanDecision::Approve)
        );
        assert_eq!(codex.answer_actions().plan_decision("approve"), None);
    }

    #[test]
    fn plan_answer_distinguishes_unsupported_from_invalid() {
        let codex = definition_by_kind("codex").unwrap();
        let questions = vec![sample_question(&["A", "B"], false)];
        let free_text = vec![
            QuestionAnswer::new(&questions[0], Vec::new(), Some("custom".to_owned())).unwrap(),
        ];
        let request =
            AnswerRequest::Question(QuestionAnswers::new(&questions, &free_text).unwrap());
        assert_eq!(
            codex.plan_answer(&request),
            Err(AnswerErr::Invalid(
                "free-text question answers require the Codex pane".to_owned()
            ))
        );

        let qwen = definition_by_kind("qwen").unwrap();
        for (req, ask_kind) in [
            (
                AnswerRequest::Permission(PermissionDecision::Allow),
                AskKind::Permission,
            ),
            (
                AnswerRequest::PlanApproval(PlanDecision::Approve),
                AskKind::PlanApproval,
            ),
            (request, AskKind::Question),
        ] {
            assert_eq!(
                qwen.plan_answer(&req),
                Err(AnswerErr::Unsupported {
                    kind: "qwen",
                    ask_kind,
                })
            );
        }
    }
}
