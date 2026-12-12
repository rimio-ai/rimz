//! Bare process rows: the shell/build line, its right-pinned resource stats,
//! the full-command detail line, and known reporting gaps.

use crate::config::{AnimationRole, GlyphRole};
use crate::store::snapshot::{ProcessState, SidebarRow};
use ratatui::style::Modifier;
use ratatui::text::{Line, Span};

use crate::sidebar_pane::render::fmt::{fmt_cpu, fmt_io, fmt_rss};
use crate::sidebar_pane::render::labels::{role_glyph, role_style};
use crate::sidebar_pane::render::layout::{ellipsize, ellipsize_words, text_width};
use crate::sidebar_pane::render::theme::{Component, Theme};

use super::{RowCtx, Tier, content_width, pin_right, trim_spans_to_width};

pub(super) fn process_row_line(ctx: &RowCtx<'_>, row: &SidebarRow) -> Line<'static> {
    let theme = ctx.theme;
    let width = content_width(ctx.width);
    let state = row.process_state().unwrap_or(ProcessState::Idle);
    let foreign_user = row
        .as_process()
        .and_then(|process| process.foreign_user.as_deref());
    let mut left = vec![
        process_lead(theme, row, ctx.animation_phase, ctx.head_step),
        Span::raw(" "),
        Span::styled(row.name.clone(), theme.body()),
    ];
    if let Some(user) = foreign_user {
        left.push(Span::raw(" "));
        left.push(Span::styled(format!("({user})"), theme.muted()));
    }
    // At L2 width, active process rows pin resource stats right:
    // `C  11%  M 1.1G  ⇅   3M/s`. Idle shells and editors stay bare; the
    // whole cluster also drops at L0/L1, or until every metric has reported.
    if ctx.tier == Tier::L2 && !state.is_idle() {
        let right = proc_stats_spans(theme, row);
        if !right.is_empty() {
            return pin_right(left, right, width);
        }
    }
    Line::from(trim_spans_to_width(left, width))
}

fn process_lead(
    theme: &Theme,
    row: &SidebarRow,
    animation_phase: u64,
    head_step: u64,
) -> Span<'static> {
    // The row speaks the agent cards' vocabulary one step down: an active
    // pane (a build, a test, a script) gets the running braille spinner in
    // the same work clay a running agent wears, an idle shell or a TUI rests
    // on the neutral hollow `○` of an idle agent, the lead DIM-weighted. That
    // slight step — not a seam line — is what sets process rows apart from
    // the agent cards sharing their order, and under `NO_COLOR` it survives as
    // the lead's DIM weight. A stuck process keeps the bold failure glyph.
    let state = row.process_state().unwrap_or(ProcessState::Idle);
    let foreign_user = row
        .as_process()
        .and_then(|process| process.foreign_user.as_deref());
    let (lead, lead_style) = if foreign_user.is_some() && state.is_idle() {
        let head = AnimationRole::Working;
        (
            theme
                .glyph(crate::theme::status_head_glyph(head))
                .to_owned(),
            role_style(theme, head, animation_phase).add_modifier(Modifier::DIM),
        )
    } else {
        let head = state.status_head();
        let (lead, phase, modifier) = match state {
            ProcessState::Busy => (
                role_glyph(theme, head, head_step),
                animation_phase,
                Modifier::DIM,
            ),
            ProcessState::Stuck => (
                theme
                    .glyph(crate::theme::status_head_glyph(head))
                    .to_owned(),
                0,
                Modifier::BOLD,
            ),
            ProcessState::Idle => (
                theme
                    .glyph(crate::theme::status_head_glyph(head))
                    .to_owned(),
                0,
                Modifier::DIM,
            ),
        };
        (lead, role_style(theme, head, phase).add_modifier(modifier))
    };
    Span::styled(lead, lead_style)
}

pub(super) fn not_tracked_lines(
    ctx: &RowCtx<'_>,
    row: &SidebarRow,
    fix: &str,
) -> [Line<'static>; 2] {
    let theme = ctx.theme;
    let width = content_width(ctx.width);
    let lead = process_lead(theme, row, ctx.animation_phase, ctx.head_step);
    let suffix = format!(" {} not tracked", theme.glyph(GlyphRole::Seam));
    let label_width = width.saturating_sub(lead.width() + 1 + text_width(&suffix));
    let title = Line::from(vec![
        lead,
        Span::raw(" "),
        Span::styled(ellipsize(&row.name, label_width), theme.body()),
        Span::styled(
            suffix,
            theme.styled(Component::NotTrackedSuffix, theme.muted().add_modifier),
        ),
    ]);
    let mut tip = vec![Span::raw("  ")];
    let label = if ctx.tier == Tier::L0 { "" } else { "tip: " };
    if !label.is_empty() {
        tip.push(Span::styled(
            label,
            theme.styled(Component::NotTrackedTip, theme.muted().add_modifier),
        ));
    }
    tip.push(Span::styled(
        ellipsize_words(fix, width.saturating_sub(2 + text_width(label))),
        theme.styled(Component::NotTrackedFix, theme.body().add_modifier),
    ));
    [title, Line::from(tip)]
}

/// The figure slot widths of the fixed stats grid: each figure right-aligns
/// into the slot its formatter guarantees (`100%` · `512M` / `1.1G` ·
/// `450k/s`), so a changing magnitude never walks the cluster sideways.
const CPU_SLOT: usize = 4;
const RSS_SLOT: usize = 4;
const IO_SLOT: usize = 6;

/// Build the right-pinned resource stats for a process row as one fixed grid —
/// `C  34%  M 512M  ⇅   8M/s`. Each metric owns a fixed slot (marker, space,
/// right-aligned figure), and the whole cluster appears only after CPU,
/// memory, and IO have all reported. Each marker wears its own tone (`C` sky,
/// `M` sage, `⇅` violet, DIM-weighted like the clay lead so the row stays a
/// step below the agent cards). Figures and seams stay dim — the stats are
/// secondary chrome, and the lead glyph carries the row's liveness. Empty
/// before the second rate sample, on partial reads, and on non-Linux.
pub(in crate::sidebar_pane::render) fn proc_stats_spans(
    theme: &Theme,
    row: &SidebarRow,
) -> Vec<Span<'static>> {
    let Some(process) = row.as_process() else {
        return Vec::new();
    };
    let (Some(cpu_pct), Some(rss_kb), Some(io_bps)) =
        (process.cpu_pct, process.rss_kb, process.io_bps)
    else {
        return Vec::new();
    };
    let slots: [(GlyphRole, Component, usize, String); 3] = [
        (
            GlyphRole::ProcessCpu,
            Component::ProcCpu,
            CPU_SLOT,
            fmt_cpu(cpu_pct),
        ),
        (
            GlyphRole::ProcessMem,
            Component::ProcMem,
            RSS_SLOT,
            fmt_rss(rss_kb),
        ),
        (
            GlyphRole::ProcessIo,
            Component::ProcIo,
            IO_SLOT,
            fmt_io(io_bps),
        ),
    ];
    let mut spans = Vec::with_capacity(3 * slots.len());
    for (i, (role, tone, width, figure)) in slots.into_iter().enumerate() {
        if i > 0 {
            spans.push(Span::styled("  ", theme.muted()));
        }
        spans.push(Span::styled(
            format!("{} ", theme.glyph(role)),
            theme.styled(tone, Modifier::DIM),
        ));
        spans.push(Span::styled(format!("{figure:>width$}"), theme.muted()));
    }
    spans
}

/// Line 2 for an *active* process row: the foreground command with its program
/// path trimmed and arguments verbatim in the row's [`Theme::soft`] tone,
/// indented under the shell anchor, so a build or a `sudo` install reads in
/// full while the primary line keeps the stable shell label. `None` when the
/// producer left no detail (an idle pane, or a command already shown whole on
/// line 1).
pub(super) fn process_detail_line(
    theme: &Theme,
    row: &SidebarRow,
    width: usize,
) -> Option<Line<'static>> {
    let detail = row.as_process()?.command_detail.as_deref()?;
    let left = vec![
        Span::raw("  "),
        Span::styled(detail.to_owned(), theme.body()),
    ];
    Some(Line::from(trim_spans_to_width(left, width)))
}
