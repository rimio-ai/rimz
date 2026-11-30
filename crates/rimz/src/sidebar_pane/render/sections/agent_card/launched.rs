//! Launched peers on an agent card: the `▶ launched (N)` half of the section line and one
//! single-line entry per agent or team the card's agent launched directly. A live entry
//! reads an agent's card text or a team's board stage and targets its pane; a starting
//! entry reads `starting` in the headline position; a finished entry pins its pull request
//! reading when read (`no PR` included), else its frozen runtime. A closed reopenable solo
//! agent keeps its verdict mark and name tone, mutes its text, and reopens on click or
//! `Enter`; a closed team or non-reopenable agent draws dimmed and inert.

use crate::store::snapshot::{BookingStarts, LaunchedVerdict, SidebarLaunched};

use super::bookings::{finished_right, runtime_since};
use super::*;

/// A running entry whose lead is working, for the fast animation grid.
pub(super) fn launched_in_motion(entry: &SidebarLaunched) -> bool {
    entry
        .live
        .as_ref()
        .is_some_and(|live| live.status == AgentStatus::Running)
}

/// The `▶ launched (N)` half, `▶ N` unless `long`.
pub(super) fn launched_half(theme: &Theme, count: usize, long: bool) -> [Span<'static>; 2] {
    let label = if long {
        format!(" launched ({count})")
    } else {
        format!(" {count}")
    };
    [
        Span::styled(
            theme.glyph(GlyphRole::CardLaunched).to_owned(),
            theme.styled(Component::LaunchedHeader, Modifier::empty()),
        ),
        Span::styled(label, theme.body()),
    ]
}

pub(super) fn launched_cursor(launched: &SidebarLaunched) -> Option<EntryCursor> {
    launched
        .live_pane()
        .map(|pane| EntryCursor::SubAgent(pane.clone()))
        .or_else(|| {
            launched
                .reopen_session
                .as_ref()
                .map(|session| EntryCursor::ReopenSubAgent(session.to_string()))
        })
}

fn launched_target(launched: &SidebarLaunched) -> Option<HitTarget> {
    launched
        .live_pane()
        .map(|pane| HitTarget::SubAgentPane(pane.clone()))
        .or_else(|| {
            launched
                .reopen_session
                .as_ref()
                .map(|session| HitTarget::ReopenSubAgent(session.to_string()))
        })
}

/// One single-line entry per launch in `rows`, named for what it starts (`coder#lane`,
/// `team forge#lane`).
pub(super) fn launched_entry_lines(
    ctx: &RowCtx<'_>,
    rows: &[&SidebarLaunched],
    selected: bool,
) -> Vec<CardLine> {
    let mut lines = Vec::new();
    for launched in rows {
        let target = launched_target(launched);
        let closed_inert =
            launched.live.is_none() && !launched.starting && launched.reopen_session.is_none();
        let focused = selected
            && launched_cursor(launched)
                .as_ref()
                .is_some_and(|stop| ctx.entry_cursor == Some(stop));
        let mut entry_lines = Vec::new();
        push_entry(
            ctx,
            &mut entry_lines,
            launched_entry(ctx, launched, focused),
        );
        if closed_inert {
            let inert_style = ctx.theme.styled(Component::LaunchedInert, Modifier::DIM);
            for line in &mut entry_lines {
                for span in &mut line.spans {
                    span.style.fg = inert_style.fg;
                    span.style = span.style.add_modifier(Modifier::DIM);
                }
            }
        }
        lines.extend(entry_lines.into_iter().map(|line| CardLine {
            line,
            target: target.clone(),
        }));
    }
    lines
}

fn launched_entry(ctx: &RowCtx<'_>, launched: &SidebarLaunched, focused: bool) -> Entry {
    let theme = ctx.theme;
    let live = launched.live.as_ref();
    let lead = match live {
        Some(live) => Span::styled(
            agent_glyph(theme, live.status, live.phase, ctx.head_step),
            agent_role_style_at(theme, live.status, live.phase, ctx.animation_phase),
        ),
        None if launched.starting => Span::styled(
            theme.glyph(GlyphRole::CardLaunched).to_owned(),
            theme.styled(Component::LaunchedStarting, Modifier::empty()),
        ),
        None => match launched.verdict {
            Some(LaunchedVerdict::Success) => Span::styled(
                theme.glyph(GlyphRole::StatusDone).to_owned(),
                theme.styled(Component::LaunchedSuccess, Modifier::empty()),
            ),
            Some(LaunchedVerdict::Failed) => Span::styled(
                theme.glyph(GlyphRole::StatusAttention).to_owned(),
                theme.styled(Component::LaunchedFailed, Modifier::empty()),
            ),
            None => Span::styled(
                theme.glyph(GlyphRole::CardBookingEnded).to_owned(),
                theme.styled(Component::LaunchedEnded, Modifier::empty()),
            ),
        },
    };
    let headline_style = if live.is_some_and(|live| live.pane.is_some()) {
        theme.body()
    } else {
        theme.muted()
    };
    let lane = launched.lane.as_deref();
    let who = match &launched.starts {
        BookingStarts::Team(name) => team_who(theme, Some(name), lane),
        BookingStarts::Profile(name) => agent_who(
            theme,
            Span::styled(
                crate::config::display_profile_name(name).to_owned(),
                match launched.kind.as_ref() {
                    Some(kind) => theme.body_brand(theme.provider_brand_tone(kind.as_str())),
                    None => theme.styled(Component::EntryAgentName, Modifier::empty()),
                },
            ),
            lane,
        ),
    };
    let text = |text: Option<&str>| {
        text.map(|text| Span::styled(text.to_owned(), headline_style))
            .into_iter()
            .collect::<Vec<_>>()
    };
    let headline = match (live, &launched.starts) {
        (None, _) if launched.starting => vec![Span::styled("starting", theme.muted())],
        (Some(live), BookingStarts::Team(_)) => match &live.stage {
            Some(stage) => stage_spans(theme, &stage.stage, stage.done),
            None => vec![Span::styled("stage unknown", theme.muted())],
        },
        (Some(live), BookingStarts::Profile(_)) => text(
            live.description
                .as_deref()
                .or(launched.description.as_deref()),
        ),
        (None, _) => text(launched.description.as_deref()),
    };
    let right = if launched.is_finished() {
        finished_right(
            ctx,
            launched.at,
            launched.finished_at,
            launched.pr,
            theme.muted(),
        )
    } else if live.is_some() {
        runtime_since(ctx, launched.at, true, None)
    } else {
        None
    };
    Entry {
        focused,
        lead,
        who,
        headline,
        marker: Vec::new(),
        clip_who: live.is_some() && matches!(launched.starts, BookingStarts::Team(_)),
        right: right.into_iter().collect(),
        detail: None,
    }
}
