//! Layer 3 — component tokens: the specific UI uses of color. Each names a
//! role (the sessions glyph, a token-total marker) and resolves to a
//! semantic token, so the call site states intent while the hue stays one
//! central decision. Resolution reads the already-resolved [`Palette`] slots,
//! so a scheme or per-slot override flows through every component that aliases
//! it.
//!
//! The `resolve` match below is the single mapping from UI role to meaning.
//! Two kinds of color stay off this layer: runtime-severity tones (the health
//! ramp, breathing pulses) are amount-driven and live on [`Theme`](super::Theme)
//! methods — context, mana, link, and age slide the green→red ramp through
//! [`heat_tone`](super::Theme::heat_tone), while pace also has a soft→green
//! under-run tail — and the flat
//! `good`/`warn`/`alarm` accessors name the fixed positive/floor/negative chrome
//! (diff churn, trunk markers, unread banners), where naming the tier is the
//! intent. Component tokens are for the fixed categorical and neutral roles,
//! where the slot alone would not say why.
//!
//! Categorical slots (`accent`/`cool`/`meta`) are never emitted bare — every
//! such use names a component here, so intent is visible where color is used.

use crate::store::snapshot::{WorktreeCi, WorktreeMarker};
use ratatui::style::Color;

use super::Palette;
use super::tone_color;

/// A specific UI use of color. Resolves through [`Component::resolve`] to a
/// semantic tone; never to a raw terminal color. A new variant also names the
/// element it paints in the Color slots table of `docs/guide/theme.md`, on the
/// row of the slot `resolve` maps it to.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Component {
    /// `◎` sessions glyph — the cockpit summary and the W/M store rows.
    Sessions,
    /// The active needs-you lens's row count below the make-up buckets.
    NeedsYouFilter,
    /// The selected worktree's lane bracket spine — the dim selection tone, so
    /// the bracket, band, and bright card spine read as one selection language.
    LaneSpine,
    /// The light `▏` beside the selected card's cursor entry — the selection
    /// tone without bold, lighter than the card spine it sits inside.
    EntrySpine,
    /// A worktree group header — a neutral, authoritative heading (`body`) that
    /// anchors the group without competing with attention or selection.
    WorktreeHeader,
    /// The quiet `root ·` label and seam on the root lane's header when its
    /// branch is shown beside it in header weight.
    WorktreeRootLabel,
    /// The dim repo qualifier after a colliding worktree group label.
    WorktreeQualifier,
    /// The dim `· branch` after a group label that differs from its branch.
    WorktreeBranchName,
    /// The `· team` cohort label on a pipeline line or worktree header.
    TeamLabel,
    /// A completed pipeline stage — the passed dots and the `Done` seal alike;
    /// stage completion in its own right, not a borrowed agent status.
    PipelinePassed,
    /// A hollow future dot for a stage this run already entered: shape says not done, tone says
    /// been there.
    PipelineRevisited,
    /// The workflow name leading a workflow run's line (`meta`).
    WorkflowBadge,
    /// The `+N` count of a run line's other open steps (`muted`).
    WorkflowOpenSteps,
    /// The no-card word on a workflow run's line: what its step waits on (`body`).
    WorkflowState,
    /// The `asking` word on a run's line whose step waits on the user (`warn`).
    WorkflowParked,
    /// The `#N` linked-PR badge after a worktree name — steady cool link tone;
    /// state stays on the right marker.
    WorktreePrBadge,
    /// The `⇡/⇣` commit-delta cluster on a worktree header — the branch facts
    /// rhyme with the worktree name's neutral heading tone.
    BranchDelta,
    /// A pristine worktree at the trunk tip — faint baseline chrome.
    WorktreePristine,
    /// A landed worktree ready to remove — muted resting verdict; the merge
    /// glyph carries the state and dollar green stays the right rail's green.
    WorktreeMerged,
    /// The inactive chip's quiet fill, marking the history toggle as a control.
    InactiveChip,
    /// A local rebase/merge/cherry-pick in progress — warning tone.
    WorktreeReconciling,
    /// An open pull request for the worktree branch — cool link tone.
    WorktreePrOpen,
    /// A closed, unmerged pull request for the worktree branch — alarm verdict.
    WorktreePrClosed,
    /// A current-head PR conflict on the worktree header and cockpit PR count.
    WorktreePrConflict,
    /// A passing CI verdict for the worktree — the trunk's branch CI, or the
    /// branch's open or merged pull request — success tone.
    WorktreeCiPassing,
    /// A still-running CI verdict for the worktree — warning tone.
    WorktreeCiPending,
    /// A failing CI verdict for the worktree — alarm tone.
    WorktreeCiFailing,
    /// The `◌` cache-read token marker.
    CacheRead,
    /// The `W:`/`M:` timeframe label on a store row.
    StoreLabel,
    /// The `◇` token-total marker.
    TokenTotal,
    /// The process `C` (CPU) marker.
    ProcCpu,
    /// The process `M` (memory) marker.
    ProcMem,
    /// The process `⇅` (I/O) marker.
    ProcIo,
    /// The reporting-gap suffix on a not-tracked process row.
    NotTrackedSuffix,
    /// The `tip:` label before a reporting fix.
    NotTrackedTip,
    /// The action text that enables an untracked pane's reporting.
    NotTrackedFix,
    /// The `↗` output token marker.
    Output,
    /// The `↘` fresh-input token marker — the costliest read wears the `expense`
    /// red, the reddest marker in the sidebar: `alarm` saturated and deepened a
    /// step past the ramp's red stop, so the input read always reads redder than
    /// the context bar's scaled-to-red cache-read run.
    Input,
    /// The `◍` cache-write token marker — the compaction/delegation violet.
    CacheWrite,
    /// The `↻` completed-compaction count marker.
    Compaction,
    /// The `⧉` subagents header.
    SubagentHeader,
    /// The `▸ +N done` / `+M more` line that pages a card's finished delegation entries.
    DelegationPager,
    /// The dimmed `✓ done (N)` count on a delegation section's title whenever at least one
    /// finished entry exists.
    DelegationDone,
    /// A paneless subagent entry that cannot be reopened (provider-native, or a launched child
    /// whose recorded session cannot resume).
    SubagentInert,
    SubagentCancelled,
    /// A paneless reopenable subagent entry while `rimz agents resume` is in flight.
    SubagentReopening,
    /// The `⧖` pending-waits header.
    WaitHeader,
    /// The booked-launches header glyph.
    BookedHeader,
    /// The `▶` launched-peers header glyph.
    LaunchedHeader,
    /// The `–` lead of a closed launched entry with no recorded verdict.
    LaunchedEnded,
    /// The `✓` lead of a closed launched entry whose last record succeeded (or a team whose
    /// board read `Done`).
    LaunchedSuccess,
    /// The `!` lead of a closed launched entry whose last record failed.
    LaunchedFailed,
    /// A closed launched entry that cannot be reopened (a team, or a solo agent whose
    /// session cannot resume or whose working directory is gone).
    LaunchedInert,
    /// The `▶` lead of a launched entry whose card has not landed yet.
    LaunchedStarting,
    /// The `▷` lead of a booking that has not fired.
    BookingWaiting,
    /// The `–` lead of a fired booking with nothing it launched alive.
    BookingEnded,
    /// The `⚠` segment of the delegation title and the lead of a booking that needs a fix.
    BookingFix,
    /// An agent entry's profile word (`coder`, or `agent` with none known) when no provider
    /// brand applies (awaited agents, booked launches, and kindless launched solos).
    EntryAgentName,
    /// An entry's `#lane` after its profile or team name.
    EntryLane,
    /// The `team` tag leading a team entry.
    EntryTeamTag,
    /// A team entry's team name, in the tone of the pipeline line's team badge.
    EntryTeamName,
    /// A team entry's current-stage mark; the stage name beside it takes the body tone.
    EntryStage,
    /// The `⋯ bg` background-work marker on a nested entry whose turn parked.
    EntryParkedBg,
    /// The `⇅ rc` remote-control flag.
    RemoteControl,
    /// The `⇅ rc` remote-control flag when its managed server is down.
    RemoteControlDown,
    /// The `⇅ rc` remote-control flag when the user started the room without it.
    RemoteControlOff,
    /// Which-key chord text inside the help overlay.
    HelpKey,
    /// The pending prefix and continuation keys on the bottom which-key row.
    KeyHint,
    /// A room-mode mark (`PREFIX`, `RESIZE`, `SCROLL`, `MOVE`) on the left of
    /// the key row above the footer.
    RoomModeMark,
    /// The active "sidebar degraded" alarm chip owning the left of the footer.
    FooterAlarm,
    /// The `⚠` notice-group lead when any warning or failure chip is present.
    NoticeLead,
    /// The `⚠` notice-group lead when only refusals or skipped settings are present.
    NoticeLeadQuiet,
    /// A failed sidebar key-action chip (`reopen failed`, `close failed`, …).
    NoticeKeyFailed,
    /// A refused sidebar key-action chip (`no previous card`, `slot N empty`, …).
    NoticeKeyRefused,
    /// The `upload failed` chip for a failed paste upload.
    NoticeUploadFailed,
    /// The `drainer down` chip for an unreachable hook drainer.
    NoticeDrainerDown,
    /// The `drain … behind` / `drain … stuck` chip for hook-drain lag.
    NoticeDrainLag,
    /// The `N panes stale` chip for carried panes after a partial read.
    NoticePanesStale,
    /// The `pane updates held` chip while the regression gate holds updates.
    NoticeUpdatesHeld,
    /// The `starts held` chip for throttled launches needing a fix.
    NoticeStartsHeld,
    /// The `N settings skipped` chip for unusable settings skipped at start.
    NoticeSkipped,
    /// The value seam separating footer notice chips.
    NoticeSeparator,
    /// The `+N` overflow tag for hidden footer notice chips.
    NoticeOverflow,
    /// The capability-line window token, by size class: a neutral→cool→accent
    /// salience ramp so a bigger window reads louder without borrowing any
    /// provider identity. Small (`<128k`).
    WindowSmall,
    /// Window token, `128k`+ tier.
    WindowMedium,
    /// Window token, `258k`+ tier.
    WindowLarge,
    /// Window token, `1M`+ tier — the loudest, an accent (never a brand clay).
    WindowHuge,
    /// The spent share of a provider budget bar, and the whole track of a
    /// budget with no reading: one step below the dim chrome beside it.
    BudgetSpent,
    /// The context meter's expired prompt-cache fill: greyed `alarm`, red
    /// enough to read as lost without looking like the full bar.
    CacheExpired,
    /// A fully spent provider budget bar's pixel strip: `alarm` dimmed toward
    /// the background, quieter than a red fill. The text bar keeps `alarm`.
    BudgetExhausted,
    /// The compacted-context empty track while its size is unknown.
    ContextCompacted,
    /// The native-compaction wall and its matching identity-line point label.
    CompactionPoint,
    /// Provider fast mode: a scheme-derived amber, independent of lifecycle state.
    FastMode,
    PermissionModePlan,
    PermissionModeAsk,
    PermissionModeAcceptEdits,
    PermissionModeAuto,
    PermissionModeYolo,
    PredecessorEnded,
    RequestRetry,
    /// Due-message glyph on an agent card.
    MessageQueued,
    /// Active per-pane typing hold on an agent card.
    Typing,
    /// Unloaded-hibernation badge on an agent card.
    CardUnloaded,
    /// A card whose close began: every line of it takes this tone until it leaves.
    CardClosing,
    /// The stall glyph and word while any resource is active.
    StallLeadActive,
    /// The stall glyph and word once every resource is fading.
    StallLeadFading,
    /// An active stall's resource word, distinct from its caution figure.
    StallWord,
    /// An active resource's current whole-percent stall.
    StallFigure,
    /// A fading resource's word, figure and downward marker.
    StallFading,
    /// The seam between stall items.
    StallSeparator,
    /// The named or counted overflow of hidden stall items.
    StallOverflow,
    /// A paste upload's glyph and the received share of its progress bar.
    UploadProgress,
    /// The share of a paste upload's progress bar still to arrive.
    UploadTrack,
    ValueUnsupported,
    CurrentTool,
    PermissionTool,
    PlanBody,
}

#[cfg(test)]
impl Component {
    /// Every variant, for the exhaustive coverage tests. Keep in sync with the
    /// enum; the no-wildcard match in [`Component::resolve`] makes a new
    /// variant a compile error until it is mapped.
    pub(crate) const ALL: &'static [Component] = &[
        Component::Sessions,
        Component::NeedsYouFilter,
        Component::LaneSpine,
        Component::EntrySpine,
        Component::WorktreeHeader,
        Component::WorktreeRootLabel,
        Component::WorktreeQualifier,
        Component::WorktreeBranchName,
        Component::TeamLabel,
        Component::PipelinePassed,
        Component::PipelineRevisited,
        Component::WorkflowBadge,
        Component::WorkflowOpenSteps,
        Component::WorkflowState,
        Component::WorkflowParked,
        Component::WorktreePrBadge,
        Component::BranchDelta,
        Component::WorktreePristine,
        Component::WorktreeMerged,
        Component::InactiveChip,
        Component::WorktreeReconciling,
        Component::WorktreePrOpen,
        Component::WorktreePrClosed,
        Component::WorktreePrConflict,
        Component::WorktreeCiPassing,
        Component::WorktreeCiPending,
        Component::WorktreeCiFailing,
        Component::CacheRead,
        Component::StoreLabel,
        Component::TokenTotal,
        Component::ProcCpu,
        Component::ProcMem,
        Component::ProcIo,
        Component::NotTrackedSuffix,
        Component::NotTrackedTip,
        Component::NotTrackedFix,
        Component::Output,
        Component::Input,
        Component::CacheWrite,
        Component::Compaction,
        Component::SubagentHeader,
        Component::DelegationPager,
        Component::DelegationDone,
        Component::SubagentInert,
        Component::SubagentCancelled,
        Component::SubagentReopening,
        Component::WaitHeader,
        Component::BookedHeader,
        Component::LaunchedHeader,
        Component::LaunchedEnded,
        Component::LaunchedSuccess,
        Component::LaunchedFailed,
        Component::LaunchedInert,
        Component::LaunchedStarting,
        Component::BookingWaiting,
        Component::BookingEnded,
        Component::BookingFix,
        Component::EntryAgentName,
        Component::EntryLane,
        Component::EntryTeamTag,
        Component::EntryTeamName,
        Component::EntryStage,
        Component::EntryParkedBg,
        Component::RemoteControl,
        Component::RemoteControlDown,
        Component::RemoteControlOff,
        Component::HelpKey,
        Component::KeyHint,
        Component::RoomModeMark,
        Component::FooterAlarm,
        Component::NoticeLead,
        Component::NoticeLeadQuiet,
        Component::NoticeKeyFailed,
        Component::NoticeKeyRefused,
        Component::NoticeUploadFailed,
        Component::NoticeDrainerDown,
        Component::NoticeDrainLag,
        Component::NoticePanesStale,
        Component::NoticeUpdatesHeld,
        Component::NoticeStartsHeld,
        Component::NoticeSkipped,
        Component::NoticeSeparator,
        Component::NoticeOverflow,
        Component::WindowSmall,
        Component::WindowMedium,
        Component::WindowLarge,
        Component::WindowHuge,
        Component::BudgetSpent,
        Component::CacheExpired,
        Component::BudgetExhausted,
        Component::ContextCompacted,
        Component::CompactionPoint,
        Component::FastMode,
        Component::PermissionModePlan,
        Component::PermissionModeAsk,
        Component::PermissionModeAcceptEdits,
        Component::PermissionModeAuto,
        Component::PermissionModeYolo,
        Component::PredecessorEnded,
        Component::RequestRetry,
        Component::MessageQueued,
        Component::Typing,
        Component::CardUnloaded,
        Component::CardClosing,
        Component::StallLeadActive,
        Component::StallLeadFading,
        Component::StallWord,
        Component::StallFigure,
        Component::StallFading,
        Component::StallSeparator,
        Component::StallOverflow,
        Component::UploadProgress,
        Component::UploadTrack,
        Component::ValueUnsupported,
        Component::CurrentTool,
        Component::PermissionTool,
        Component::PlanBody,
    ];
}

impl Component {
    pub(in crate::sidebar_pane::render) fn from_worktree_marker(marker: WorktreeMarker) -> Self {
        match marker {
            WorktreeMarker::Reconciling => Self::WorktreeReconciling,
            WorktreeMarker::PrDequeued => Self::WorktreeCiFailing,
            WorktreeMarker::PrConflict => Self::WorktreePrConflict,
            WorktreeMarker::PrQueued | WorktreeMarker::PrOpen => Self::WorktreePrOpen,
            WorktreeMarker::PrMerged | WorktreeMarker::TrunkMerged => Self::WorktreeMerged,
            WorktreeMarker::PrClosed => Self::WorktreePrClosed,
            WorktreeMarker::TrunkPristine => Self::WorktreePristine,
            WorktreeMarker::TrunkDiverged => Self::BranchDelta,
        }
    }

    pub(in crate::sidebar_pane::render) fn from_worktree_ci(ci: WorktreeCi) -> Self {
        match ci {
            WorktreeCi::Pending => Self::WorktreeCiPending,
            WorktreeCi::Passing => Self::WorktreeCiPassing,
            WorktreeCi::Failing => Self::WorktreeCiFailing,
        }
    }

    /// The one mapping from UI role to a resolved palette tone.
    pub(crate) fn resolve(self, palette: &Palette) -> Color {
        use Component::*;
        tone_color(match self {
            Sessions | Output | HelpKey | KeyHint | WindowHuge | Typing | UploadProgress => {
                palette.accent
            }
            LaneSpine | EntrySpine => palette.selection,
            BranchDelta => WorktreeMarker::TrunkDiverged.tone(palette),
            WorktreePristine => WorktreeMarker::TrunkPristine.tone(palette),
            WorktreeMerged => WorktreeMarker::TrunkMerged.tone(palette),
            WorktreeReconciling => WorktreeMarker::Reconciling.tone(palette),
            WorktreePrOpen => WorktreeMarker::PrOpen.tone(palette),
            WorktreePrClosed => WorktreeMarker::PrClosed.tone(palette),
            WorktreePrConflict => WorktreeMarker::PrConflict.tone(palette),
            WorktreeCiPassing => WorktreeCi::Passing.tone(palette),
            WorktreeCiPending => WorktreeCi::Pending.tone(palette),
            WorktreeCiFailing => WorktreeCi::Failing.tone(palette),
            WorktreeHeader | WorkflowState | StallWord | NotTrackedFix | EntryAgentName => {
                palette.body
            }
            WindowSmall | StallSeparator | NoticeSeparator | BudgetSpent | UploadTrack
            | EntryParkedBg | SubagentInert | LaunchedInert | ValueUnsupported => palette.faint,
            StallLeadActive | StallFigure | RoomModeMark | NoticeLead | NoticeKeyFailed
            | NoticeUploadFailed | NoticeDrainerDown | NoticeDrainLag | NoticePanesStale
            | NoticeUpdatesHeld | NoticeStartsHeld => palette.caution,
            ProcMem | CacheRead | RemoteControl | PipelinePassed | LaunchedSuccess => palette.good,
            Compaction | PipelineRevisited | WorkflowParked | BookingFix | PermissionTool
            | PlanBody | PermissionModeAuto => palette.warn,
            WorktreePrBadge | StoreLabel | TokenTotal | ProcCpu | WindowLarge | MessageQueued
            | CardUnloaded | PermissionModePlan => palette.cool,
            TeamLabel
            | SubagentHeader
            | WaitHeader
            | BookedHeader
            | LaunchedHeader
            | ProcIo
            | CacheWrite
            | CompactionPoint
            | WorkflowBadge
            | EntryTeamName
            | PermissionModeAcceptEdits => palette.meta,
            RemoteControlDown | FooterAlarm | LaunchedFailed | PermissionModeYolo => palette.alarm,
            Input => palette.expense,
            CacheExpired => palette.cache_expired,
            BudgetExhausted => palette.budget_exhausted,
            FastMode => palette.fast_mode,
            WorktreeRootLabel | WorktreeQualifier | WorktreeBranchName | InactiveChip
            | WindowMedium | RemoteControlOff | ContextCompacted | WorkflowOpenSteps
            | StallLeadFading | StallFading | StallOverflow | NoticeLeadQuiet
            | NoticeKeyRefused | NoticeSkipped | NoticeOverflow | NotTrackedSuffix
            | NotTrackedTip | NeedsYouFilter | BookingWaiting | BookingEnded | LaunchedEnded
            | LaunchedStarting | EntryLane | EntryTeamTag | EntryStage | CardClosing
            | DelegationPager | DelegationDone | SubagentReopening | CurrentTool
            | SubagentCancelled | PermissionModeAsk | PredecessorEnded | RequestRetry => {
                palette.muted
            }
        })
    }
}
