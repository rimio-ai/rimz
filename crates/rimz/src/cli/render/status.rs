//! Semantic state → palette mapping, centralized so every command colors a
//! given state identically. Each helper matches on the typed enum, so adding or
//! renaming a variant is a compile error here rather than a silent fall-through
//! to the default tone in one command and a different tone in another.

use rimz::agents::AccountStatus;
use rimz::agents::AgentStatus;
use rimz::agents::TurnPhase;
use rimz::agents::account::ProviderStatus;
use rimz::store::message::MessageStatus;
use rimz::store::run::RunStatus;
use rimz::trust::ItemState;

use super::palette;

pub(crate) fn forward(state: &rimz::remote::forward::ForwardState) -> anstyle::Style {
    use rimz::remote::forward::ForwardState;
    role(match state {
        ForwardState::Forwarded => StateRole::Success,
        ForwardState::Reopening => StateRole::Working,
        ForwardState::Limit => StateRole::Waiting,
        ForwardState::Refused { .. } | ForwardState::NoLocalPort => StateRole::Unavailable,
        ForwardState::Unknown => StateRole::Neutral,
    })
}

pub(crate) fn worktree(verdict: rimz::worktree::LandedVerdict) -> anstyle::Style {
    match verdict {
        rimz::worktree::LandedVerdict::Landed => role(StateRole::Success),
        rimz::worktree::LandedVerdict::Unlanded => role(StateRole::Waiting),
        rimz::worktree::LandedVerdict::Unknown => role(StateRole::Neutral),
    }
}

pub(crate) fn pr(state: rimz::store::snapshot::WorktreePrState) -> anstyle::Style {
    match state {
        rimz::store::snapshot::WorktreePrState::Open => role(StateRole::Working),
        rimz::store::snapshot::WorktreePrState::Merged => role(StateRole::Success),
        rimz::store::snapshot::WorktreePrState::Closed => role(StateRole::Neutral),
    }
}

pub(crate) fn ci(state: rimz::store::snapshot::WorktreeCi) -> anstyle::Style {
    match state {
        rimz::store::snapshot::WorktreeCi::Passing => role(StateRole::Success),
        rimz::store::snapshot::WorktreeCi::Pending => role(StateRole::Waiting),
        rimz::store::snapshot::WorktreeCi::Failing => role(StateRole::Failed),
    }
}

/// A shared language server's registry state. Returns the role because verdict glyphs and doctor's
/// health tally both start from it.
pub(crate) fn lsp(state: &rimz::lsp::registry::State) -> StateRole {
    use rimz::lsp::registry::{State, StopReason};
    match state {
        State::Ready => StateRole::Success,
        State::Starting | State::Indexing => StateRole::Working,
        State::Dormant { reason, .. } => match reason {
            Some(StopReason::Crashed) => StateRole::Failed,
            None
            | Some(
                StopReason::Idle
                | StopReason::Recycled
                | StopReason::MemoryPressure
                | StopReason::Evicted
                | StopReason::TeamDone
                | StopReason::StoppedByHand
                | StopReason::Released
                | StopReason::NeverLeased
                | StopReason::CheckoutRemoved
                | StopReason::Untrusted,
            ) => StateRole::Neutral,
        },
        State::Stopped { .. } => StateRole::Neutral,
    }
}

/// The row order both LSP tables share: running servers first, then those
/// needing attention, then the rest, ties broken by checkout and server.
pub(crate) fn lsp_order(entry: &rimz::lsp::registry::Entry) -> (u8, &std::path::Path, &str) {
    let rank = if entry.state.is_running() {
        0
    } else if entry.state.is_alarm() {
        1
    } else {
        2
    };
    (rank, &entry.root, &entry.server)
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum StateRole {
    Success,
    Working,
    Waiting,
    Paused,
    Failed,
    Unavailable,
    Neutral,
    Unknown,
}

pub(crate) fn role(role: StateRole) -> anstyle::Style {
    match role {
        StateRole::Success => palette::good(),
        StateRole::Working => palette::cool(),
        StateRole::Waiting => palette::warn(),
        StateRole::Paused => palette::warn(),
        StateRole::Failed | StateRole::Unavailable => palette::alarm(),
        StateRole::Neutral | StateRole::Unknown => palette::muted(),
    }
}

/// An agent's lifecycle status, refined by its turn phase: a reasoning agent
/// reads cool, an acting one healthy-green.
pub(crate) fn agent(status: AgentStatus, phase: TurnPhase) -> anstyle::Style {
    match status {
        AgentStatus::Running if phase == TurnPhase::Reasoning => role(StateRole::Working),
        AgentStatus::Running | AgentStatus::Success => role(StateRole::Success),
        AgentStatus::Idle => role(StateRole::Neutral),
        AgentStatus::Sleeping => role(StateRole::Working),
        AgentStatus::Waiting => role(StateRole::Waiting),
        AgentStatus::Paused => role(StateRole::Paused),
        AgentStatus::Failed => role(StateRole::Failed),
    }
}

/// A supervised run's terminal/working status.
pub(crate) fn run(status: RunStatus) -> anstyle::Style {
    match status {
        RunStatus::Completed => role(StateRole::Success),
        RunStatus::Running | RunStatus::Pending => role(StateRole::Working),
        RunStatus::Failed
        | RunStatus::VerifyFailed
        | RunStatus::TimedOut
        | RunStatus::BudgetExceeded => role(StateRole::Failed),
        RunStatus::Canceled => role(StateRole::Neutral),
    }
}

/// A queued message's delivery status.
pub(crate) fn message(status: MessageStatus) -> anstyle::Style {
    match status {
        MessageStatus::Delivered => role(StateRole::Success),
        MessageStatus::Queued | MessageStatus::Claimed | MessageStatus::Sent => {
            role(StateRole::Working)
        }
        MessageStatus::TimedOut
        | MessageStatus::Errored
        | MessageStatus::Abandoned
        | MessageStatus::Expired => role(StateRole::Waiting),
        MessageStatus::Canceled | MessageStatus::Archived => role(StateRole::Neutral),
    }
}

pub(crate) fn trust_item(state: ItemState) -> anstyle::Style {
    match state {
        ItemState::Granted => role(StateRole::Success),
        ItemState::New => role(StateRole::Waiting),
        ItemState::Changed | ItemState::Unreadable => role(StateRole::Failed),
        ItemState::Removed => role(StateRole::Neutral),
    }
}

pub(crate) fn trust_items_summary(
    states: impl IntoIterator<Item = ItemState>,
    extra_unreadable: usize,
) -> (String, StateRole) {
    let mut granted = 0usize;
    let mut new = 0usize;
    let mut changed = 0usize;
    let mut unreadable = 0usize;
    let mut removed = 0usize;
    for state in states {
        match state {
            ItemState::Granted => granted += 1,
            ItemState::New => new += 1,
            ItemState::Changed => changed += 1,
            ItemState::Unreadable => unreadable += 1,
            ItemState::Removed => removed += 1,
        }
    }
    unreadable += extra_unreadable;
    let mut parts = Vec::new();
    for (count, label) in [
        (granted, "granted"),
        (new, "new"),
        (changed, "changed"),
        (unreadable, "unreadable"),
        (removed, "removed"),
    ] {
        if count > 0 {
            parts.push(format!("{count} {label}"));
        }
    }
    if parts.is_empty() {
        return ("no project items".to_owned(), StateRole::Neutral);
    }
    let state_role = if changed > 0 || unreadable > 0 {
        StateRole::Failed
    } else if new > 0 || removed > 0 {
        StateRole::Waiting
    } else {
        StateRole::Success
    };
    (parts.join(", "), state_role)
}

/// Whether a room can launch into an account; every problem reads as a warning.
pub(crate) fn account(status: AccountStatus) -> anstyle::Style {
    match status {
        AccountStatus::Ready => role(StateRole::Success),
        AccountStatus::LoginUnknown
        | AccountStatus::HomeMissing
        | AccountStatus::HooksMissing
        | AccountStatus::HooksUntrusted
        | AccountStatus::HooksDisabled
        | AccountStatus::LoggedOut
        | AccountStatus::Unavailable => role(StateRole::Waiting),
    }
}

pub(crate) fn provider(status: ProviderStatus) -> anstyle::Style {
    match status {
        ProviderStatus::LoggedIn => role(StateRole::Success),
        ProviderStatus::LoggedOut => role(StateRole::Paused),
        ProviderStatus::Unavailable => role(StateRole::Unavailable),
    }
}

pub(crate) fn loop_task(status: &rimz::harness::schedule::attention::Status) -> StateRole {
    use rimz::harness::schedule::attention::Status;
    match status {
        Status::Ok => StateRole::Success,
        Status::Running => StateRole::Working,
        Status::Paused { .. } | Status::Off | Status::NotEnabled | Status::Waiting => {
            StateRole::Neutral
        }
        Status::Late { .. }
        | Status::Asking(_)
        | Status::NeedsTrust(_)
        | Status::NeedsFix(_)
        | Status::NoRoom(_) => StateRole::Waiting,
        Status::Failing(_)
        | Status::Disabled { .. }
        | Status::Invalid(_)
        | Status::CheckoutGone(_)
        | Status::Lost(_)
        | Status::PrClosed(_)
        | Status::NoForge(_) => StateRole::Failed,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use rimz::lsp::registry::{State, StopReason};

    #[test]
    fn lsp_roles_cover_states_and_stop_reasons() {
        for (state, expected) in [
            (State::Ready, StateRole::Success),
            (State::Starting, StateRole::Working),
            (State::Indexing, StateRole::Working),
            (
                State::Dormant {
                    since_ms: 0,
                    reason: None,
                },
                StateRole::Neutral,
            ),
            (
                State::Stopped {
                    at_ms: 0,
                    reason: StopReason::Released,
                },
                StateRole::Neutral,
            ),
        ] {
            assert_eq!(lsp(&state), expected, "{state:?}");
        }
        for (reason, expected) in [
            (StopReason::Crashed, StateRole::Failed),
            (StopReason::MemoryPressure, StateRole::Neutral),
            (StopReason::Idle, StateRole::Neutral),
            (StopReason::Recycled, StateRole::Neutral),
            (StopReason::Evicted, StateRole::Neutral),
            (StopReason::TeamDone, StateRole::Neutral),
            (StopReason::StoppedByHand, StateRole::Neutral),
            (StopReason::Released, StateRole::Neutral),
            (StopReason::NeverLeased, StateRole::Neutral),
            (StopReason::CheckoutRemoved, StateRole::Neutral),
            (StopReason::Untrusted, StateRole::Neutral),
        ] {
            assert_eq!(
                lsp(&State::Dormant {
                    since_ms: 0,
                    reason: Some(reason)
                }),
                expected,
                "{reason}"
            );
        }
    }

    #[test]
    fn trust_items_summary_counts_per_item_states_and_roles() {
        assert_eq!(
            trust_items_summary([], 0),
            ("no project items".to_owned(), StateRole::Neutral)
        );
        assert_eq!(
            trust_items_summary([], 2),
            ("2 unreadable".to_owned(), StateRole::Failed)
        );
        assert_eq!(
            trust_items_summary([ItemState::Granted, ItemState::Granted], 0),
            ("2 granted".to_owned(), StateRole::Success)
        );
        assert_eq!(
            trust_items_summary([ItemState::Granted, ItemState::New], 0),
            ("1 granted, 1 new".to_owned(), StateRole::Waiting)
        );
        assert_eq!(
            trust_items_summary([ItemState::Granted, ItemState::Changed], 0),
            ("1 granted, 1 changed".to_owned(), StateRole::Failed)
        );
        assert_eq!(
            trust_items_summary([ItemState::Removed], 0),
            ("1 removed".to_owned(), StateRole::Waiting)
        );
    }

    #[test]
    fn trust_items_summary_adds_extra_unreadable_to_unreadable_items() {
        assert_eq!(
            trust_items_summary([ItemState::Unreadable], 1),
            ("2 unreadable".to_owned(), StateRole::Failed)
        );
        assert_eq!(
            trust_items_summary([ItemState::Granted], 1),
            ("1 granted, 1 unreadable".to_owned(), StateRole::Failed)
        );
    }
}
