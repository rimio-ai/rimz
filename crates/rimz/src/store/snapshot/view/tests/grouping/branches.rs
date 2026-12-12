use super::*;

#[test]
fn agents_on_different_branches_in_one_path_form_one_group() {
    // One checkout is one lane whatever branch each row last reported: the
    // group is headed by the checkout and carries a branch beside it.
    let feature = agent("claude", "sess-a", AgentStatus::Idle, 1_000)
        .worktree("/repo/shared")
        .branch("feature");
    let main = agent("claude", "sess-b", AgentStatus::Idle, 1_100)
        .worktree("/repo/shared")
        .branch("main");

    let snapshot = room_with_agent_panes(vec![feature, main]);

    assert_eq!(
        snapshot.worktree_groups.len(),
        1,
        "two branches under one path share one group: {:?}",
        snapshot.worktree_groups
    );
    let group = &snapshot.worktree_groups[0];
    assert_eq!(group.key, "/repo/shared");
    assert_eq!(
        group.label, "shared",
        "the checkout, not a branch, heads it"
    );
    assert_eq!(group.rows.len(), 2);
    assert!(
        matches!(group.branch.as_deref(), Some("feature" | "main")),
        "a row's branch rides beside the label: {:?}",
        group.branch
    );
}

#[test]
fn one_branch_path_keeps_agent_and_shell_in_one_group() {
    // The common case must not fragment: a process/shell row carries no
    // branch, so it stays with the single-branch agent in its worktree.
    let claude = agent("claude", "sess-a", AgentStatus::Running, 1_000)
        .worktree("/repo/main")
        .branch("main")
        .in_pane("%1");

    let snapshot = room(vec![claude]).with_live_panes(
        vec![
            pane("%1", "claude", "/repo/main"),
            pane("%2", "zsh", "/repo/main"),
        ],
        None,
    );

    assert_eq!(
        snapshot.worktree_groups.len(),
        1,
        "agent and its shell share one worktree group: {:?}",
        snapshot.worktree_groups,
    );
    assert_eq!(snapshot.worktree_groups[0].label, "main");
    assert_eq!(snapshot.worktree_groups[0].branch.as_deref(), Some("main"));
    let rows = &snapshot.worktree_groups[0].rows;
    assert!(rows.iter().any(|row| row.is_agent()));
    assert!(rows.iter().any(|row| row.is_process() && row.name == "zsh"));
}

#[test]
fn worktree_and_process_marks_pin_priority_glyphs_and_tones() {
    use crate::config::{AnimationRole, ColorDepth, GlyphRole, ThemeConfig};
    use crate::store::snapshot::{
        ProcessState, WorktreeCi, WorktreeMarker, WorktreePrQueue, WorktreeTrunkSync,
    };
    use crate::theme::Palette;

    let base = room_with_agent_panes(vec![
        agent("claude", "a", AgentStatus::Idle, 0).worktree("/repo/main"),
    ])
    .worktree_groups[0]
        .clone();
    let group_with = |sync, pr_state, pr_queue, pr_conflicting| {
        let mut group = base.clone();
        group.trunk_sync = sync;
        group.pr_state = pr_state;
        group.pr_queue = pr_queue;
        group.pr_conflicting = pr_conflicting;
        group
    };

    assert_eq!(
        group_with(None, Some(WorktreePrState::Open), None, true).trunk_marker(),
        None
    );
    assert_eq!(
        group_with(
            Some(WorktreeTrunkSync::Reconciling),
            Some(WorktreePrState::Open),
            Some(WorktreePrQueue::Dequeued),
            true,
        )
        .trunk_marker(),
        Some(WorktreeMarker::Reconciling)
    );
    assert_eq!(
        group_with(
            Some(WorktreeTrunkSync::Diverged),
            Some(WorktreePrState::Open),
            Some(WorktreePrQueue::Dequeued),
            true,
        )
        .trunk_marker(),
        Some(WorktreeMarker::PrDequeued)
    );
    assert_eq!(
        group_with(
            Some(WorktreeTrunkSync::Diverged),
            Some(WorktreePrState::Open),
            Some(WorktreePrQueue::Queued),
            true,
        )
        .trunk_marker(),
        Some(WorktreeMarker::PrConflict)
    );
    assert_eq!(
        group_with(
            Some(WorktreeTrunkSync::Diverged),
            Some(WorktreePrState::Open),
            Some(WorktreePrQueue::Queued),
            false,
        )
        .trunk_marker(),
        Some(WorktreeMarker::PrQueued)
    );
    assert_eq!(
        group_with(
            Some(WorktreeTrunkSync::Diverged),
            Some(WorktreePrState::Open),
            None,
            false,
        )
        .trunk_marker(),
        Some(WorktreeMarker::PrOpen)
    );
    assert_eq!(
        group_with(
            Some(WorktreeTrunkSync::Diverged),
            Some(WorktreePrState::Merged),
            None,
            true,
        )
        .trunk_marker(),
        Some(WorktreeMarker::PrMerged)
    );
    assert_eq!(
        group_with(
            Some(WorktreeTrunkSync::Diverged),
            Some(WorktreePrState::Closed),
            None,
            true,
        )
        .trunk_marker(),
        Some(WorktreeMarker::PrClosed)
    );
    assert_eq!(
        group_with(Some(WorktreeTrunkSync::Merged), None, None, false).trunk_marker(),
        Some(WorktreeMarker::TrunkMerged)
    );
    assert_eq!(
        group_with(Some(WorktreeTrunkSync::Pristine), None, None, false).trunk_marker(),
        Some(WorktreeMarker::TrunkPristine)
    );
    assert_eq!(
        group_with(Some(WorktreeTrunkSync::Diverged), None, None, false).trunk_marker(),
        Some(WorktreeMarker::TrunkDiverged)
    );

    for depth in [ColorDepth::Truecolor, ColorDepth::Indexed] {
        let palette = Palette::resolve(&ThemeConfig::default(), depth);
        let marker_cases = [
            (
                WorktreeMarker::Reconciling,
                GlyphRole::WorktreeReconciling,
                palette.warn(),
            ),
            (
                WorktreeMarker::PrDequeued,
                GlyphRole::WorktreePrQueue,
                palette.alarm(),
            ),
            (
                WorktreeMarker::PrConflict,
                GlyphRole::WorktreePrConflict,
                palette.caution,
            ),
            (
                WorktreeMarker::PrQueued,
                GlyphRole::WorktreePrQueue,
                palette.cool(),
            ),
            (
                WorktreeMarker::PrOpen,
                GlyphRole::WorktreePrOpen,
                palette.cool(),
            ),
            (
                WorktreeMarker::PrMerged,
                GlyphRole::WorktreeTrunkMerge,
                palette.muted(),
            ),
            (
                WorktreeMarker::PrClosed,
                GlyphRole::WorktreePrClosed,
                palette.alarm(),
            ),
            (
                WorktreeMarker::TrunkMerged,
                GlyphRole::WorktreeTrunkMerge,
                palette.muted(),
            ),
            (
                WorktreeMarker::TrunkPristine,
                GlyphRole::WorktreeTrunkEqual,
                palette.faint(),
            ),
            (
                WorktreeMarker::TrunkDiverged,
                GlyphRole::WorktreeTrunkBranch,
                palette.body(),
            ),
        ];
        for (marker, glyph, tone) in marker_cases {
            assert_eq!(marker.glyph(), glyph, "{marker:?}");
            assert_eq!(marker.tone(&palette), tone, "{marker:?} at {depth:?}");
        }

        let ci_cases = [
            (
                WorktreeCi::Pending,
                GlyphRole::WorktreeCiPending,
                palette.warn(),
            ),
            (
                WorktreeCi::Passing,
                GlyphRole::WorktreeCiPassing,
                palette.good(),
            ),
            (
                WorktreeCi::Failing,
                GlyphRole::WorktreeCiFailing,
                palette.alarm(),
            ),
        ];
        for (ci, glyph, tone) in ci_cases {
            assert_eq!(ci.glyph(), glyph, "{ci:?}");
            assert_eq!(ci.tone(&palette), tone, "{ci:?} at {depth:?}");
        }
    }

    assert_eq!(ProcessState::Busy.status_head(), AnimationRole::Working);
    assert_eq!(ProcessState::Stuck.status_head(), AnimationRole::Failed);
    assert_eq!(ProcessState::Idle.status_head(), AnimationRole::Idle);
}

#[test]
fn pr_marker_reads_pr_fields_without_trunk_sync() {
    use crate::store::snapshot::{WorktreeMarker, WorktreePrQueue, WorktreeTrunkSync};

    let base = room_with_agent_panes(vec![
        agent("claude", "a", AgentStatus::Idle, 0).worktree("/repo/main"),
    ])
    .worktree_groups[0]
        .clone();
    let group_with = |sync, pr_state, pr_queue, pr_conflicting| {
        let mut group = base.clone();
        group.trunk_sync = sync;
        group.pr_state = pr_state;
        group.pr_queue = pr_queue;
        group.pr_conflicting = pr_conflicting;
        group
    };

    let cold_open = group_with(None, Some(WorktreePrState::Open), None, false);
    assert_eq!(cold_open.pr_marker(), Some(WorktreeMarker::PrOpen));
    assert_eq!(cold_open.trunk_marker(), None);

    let reconciling_open = group_with(
        Some(WorktreeTrunkSync::Reconciling),
        Some(WorktreePrState::Open),
        None,
        false,
    );
    assert_eq!(reconciling_open.pr_marker(), Some(WorktreeMarker::PrOpen));
    assert_eq!(
        reconciling_open.trunk_marker(),
        Some(WorktreeMarker::Reconciling)
    );

    let cases = [
        (None, None, false, None),
        (
            Some(WorktreePrState::Open),
            Some(WorktreePrQueue::Dequeued),
            true,
            Some(WorktreeMarker::PrDequeued),
        ),
        (
            Some(WorktreePrState::Open),
            Some(WorktreePrQueue::Queued),
            true,
            Some(WorktreeMarker::PrConflict),
        ),
        (
            Some(WorktreePrState::Open),
            Some(WorktreePrQueue::Queued),
            false,
            Some(WorktreeMarker::PrQueued),
        ),
        (
            Some(WorktreePrState::Open),
            None,
            false,
            Some(WorktreeMarker::PrOpen),
        ),
        (
            Some(WorktreePrState::Merged),
            None,
            true,
            Some(WorktreeMarker::PrMerged),
        ),
        (
            Some(WorktreePrState::Closed),
            None,
            true,
            Some(WorktreeMarker::PrClosed),
        ),
    ];
    for (pr_state, pr_queue, pr_conflicting, expected) in cases {
        assert_eq!(
            group_with(None, pr_state, pr_queue, pr_conflicting).pr_marker(),
            expected,
            "{pr_state:?} {pr_queue:?} {pr_conflicting}"
        );
    }
}
