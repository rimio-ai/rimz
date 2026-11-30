//! Booked launches on an agent card: the shared `title_line` layout for both the
//! delegation title (where `▷ booked (N)` counts every booking while the `⚠` fix segment
//! and right-side summaries read unfinished bookings) and the stand-alone booked line a
//! resting shape without a delegation slot keeps while its plan is unfinished, plus one
//! entry per booking. The rows arrive in draw order with their bands, so this module adds
//! no ordering or health rule, and an entry takes `⚠` exactly when the loop gave it a
//! reason; which entries list is the section's paging rule. Only the `⚠` segment of the
//! title takes the warning tone. A fired entry with a live pane targets that pane on each
//! of its lines; every other entry selects the card.

use crate::store::snapshot::{
    BookingBand, BookingBlocker, BookingFire, BookingPr, BookingSibling, BookingStarts,
    BookingState, SiblingState, SidebarBooking,
};

use super::*;
use crate::sidebar_pane::render::labels::value_seam;

/// The card holds a booking whose stage is not finished.
pub(super) fn open_plan(agent: &AgentCard) -> bool {
    unfinished(agent).next().is_some()
}

/// The pane a click or the entry cursor focuses: a fired entry's live launch.
pub(super) fn booking_pane(booking: &SidebarBooking) -> Option<&crate::ids::PaneId> {
    fire(booking)
        .and_then(|fire| fire.live.as_ref())
        .and_then(|live| live.pane.as_ref())
}

/// A fired entry whose live launch is working, for the fast animation grid.
pub(super) fn booking_in_motion(booking: &SidebarBooking) -> bool {
    fire(booking)
        .and_then(|fire| fire.live.as_ref())
        .is_some_and(|live| live.status == AgentStatus::Running)
}

pub(super) fn fire(booking: &SidebarBooking) -> Option<&BookingFire> {
    match &booking.state {
        BookingState::Fired(fire) => Some(fire),
        BookingState::Waiting(_) => None,
    }
}

/// The least of a `⚠` segment that still lands: the glyph, its space, a cell of the words
/// and the ellipsis, or the whole segment when it is shorter.
fn least_fix(theme: &Theme, fix: &str) -> usize {
    text_width(fix).min(text_width(theme.glyph(GlyphRole::ChromeAlert)) + 3)
}

/// The bookings not finished: what the stand-alone booked line counts, what the `⚠`
/// segment names, and what `open_plan` checks.
fn unfinished(agent: &AgentCard) -> impl Iterator<Item = &SidebarBooking> {
    agent
        .bookings
        .iter()
        .filter(|booking| !booking.is_finished())
}

/// Lay out a delegation title or stand-alone booked line: `halves(true)` at `Tier::L2` when
/// the long halves fit beside the full `⚠` segment, the widest unfinished booking summary,
/// optional `✓ done (N)`, and subagent cost, else `halves(false)`; then any unfinished
/// booking's `⚠` fix segment and, pinned right, the widest unfinished booking summary
/// fitting beside the full `⚠` segment, `done_mark`, and `cost`. As width narrows: long
/// labels shorten together first, the booking summary steps down and drops (`N running`,
/// then the next entry's reading, then `K ended, no PR` shortens), the `⚠` reason clips to
/// its glyph and a cell, the cost drops, `done_mark` drops, the `⚠` segment drops once it
/// cannot keep its glyph and a cell, and last the halves trim at the pane edge.
pub(super) fn title_line(
    ctx: &RowCtx<'_>,
    agent: &AgentCard,
    halves: impl Fn(bool) -> Vec<Span<'static>>,
    done_mark: Option<Span<'static>>,
    cost: Vec<Span<'static>>,
) -> Line<'static> {
    let theme = ctx.theme;
    let width = content_width(ctx.width);
    let fix = fix_segment(ctx, agent);
    let fix_seam = if fix.is_some() {
        text_width(&value_seam(theme))
    } else {
        0
    };
    let fix_full = fix.as_deref().map_or(0, text_width);
    let fix_least = fix.as_deref().map_or(0, |fix| least_fix(theme, fix));
    let right_room = |right: &[Span<'static>]| {
        if right.is_empty() {
            0
        } else {
            1 + spans_width(right)
        }
    };

    let base_right = join_title_right(None, done_mark.as_ref(), &cost);
    let summary_rights: Vec<_> = summaries(ctx, agent)
        .into_iter()
        .map(|summary| {
            join_title_right(
                Some(Span::styled(summary, theme.muted())),
                done_mark.as_ref(),
                &cost,
            )
        })
        .collect();
    let widest_right = summary_rights.first().unwrap_or(&base_right);
    let mut left = if ctx.tier == Tier::L2 {
        let long_halves = halves(true);
        if spans_width(&long_halves) + fix_seam + fix_full + right_room(widest_right) <= width {
            long_halves
        } else {
            halves(false)
        }
    } else {
        halves(false)
    };

    let fixed = spans_width(&left) + fix_seam;
    let fits =
        |right: &[Span<'static>], fix_width: usize| fixed + fix_width + right_room(right) <= width;
    let done_only = join_title_right(None, done_mark.as_ref(), &[]);
    let right = summary_rights
        .into_iter()
        .chain([base_right.clone()])
        .find(|right| fits(right, fix_full))
        .unwrap_or_else(|| {
            if fits(&base_right, fix_least) {
                base_right
            } else if !done_only.is_empty() && fits(&done_only, fix_least) {
                done_only
            } else {
                Vec::new()
            }
        });

    if let Some(fix) = fix {
        let room = width.saturating_sub(fixed + right_room(&right));
        if room >= fix_least {
            left.push(Span::styled(value_seam(theme), theme.muted()));
            left.push(Span::styled(
                ellipsize(&fix, room),
                theme.styled(Component::BookingFix, Modifier::empty()),
            ));
        }
    }
    pin_right(left, right, width)
}

/// Join the right-side clusters of a title line in order: optional booking summary,
/// optional `✓ done (N)`, and optional subagent cost, separated by two spaces.
fn join_title_right(
    summary: Option<Span<'static>>,
    done_mark: Option<&Span<'static>>,
    cost: &[Span<'static>],
) -> Vec<Span<'static>> {
    let mut right = Vec::new();
    if let Some(summary) = summary {
        right.push(summary);
    }
    if let Some(done_mark) = done_mark {
        if !right.is_empty() {
            right.push(Span::raw("  "));
        }
        right.push(done_mark.clone());
    }
    if !cost.is_empty() {
        if !right.is_empty() {
            right.push(Span::raw("  "));
        }
        right.extend(cost.iter().cloned());
    }
    right
}

/// The stand-alone `▷ booked (N)` line for a card shape without a `Delegation` slot
/// (stale, fresh, or compact unselected) while `open_plan` holds: unfinished count only,
/// its `⚠` segment, and the right-side summary, with no done mark or subagent cost.
pub(super) fn booked_line(ctx: &RowCtx<'_>, agent: &AgentCard) -> Line<'static> {
    let count = unfinished(agent).count();
    title_line(
        ctx,
        agent,
        |long| title_halves(ctx.theme, 0, 0, 0, count, long),
        None,
        Vec::new(),
    )
}

/// `⚠ <task>: <reason>` for one unfinished entry needing a fix, `⚠ N need a fix` for more;
/// the reason and the words go below 32 columns.
fn fix_segment(ctx: &RowCtx<'_>, agent: &AgentCard) -> Option<String> {
    let alert = ctx.theme.glyph(GlyphRole::ChromeAlert);
    let mut needs =
        unfinished(agent).filter_map(|booking| Some((booking, booking.needs_fix.as_deref()?)));
    let (first, reason) = needs.next()?;
    let more = needs.count();
    Some(match (more, ctx.tier) {
        (0, Tier::L0) => format!("{alert} {}", first.task),
        (0, _) => format!("{alert} {}: {reason}", first.task),
        (more, Tier::L0) => format!("{alert} {}", more + 1),
        (more, _) => format!("{alert} {} need a fix", more + 1),
    })
}

/// The right-side summaries, widest first, each the next to try when the one before
/// does not fit.
fn summaries(ctx: &RowCtx<'_>, agent: &AgentCard) -> Vec<String> {
    let running = agent
        .bookings
        .iter()
        .filter(|booking| booking.is_running())
        .count();
    let ended = agent
        .bookings
        .iter()
        .filter(|booking| booking.ended_without_pr() && !booking.is_finished())
        .count();
    let running = (running > 0).then(|| {
        if ctx.tier == Tier::L0 {
            format!(
                "{running} {}",
                role_glyph(ctx.theme, AnimationRole::Working, ctx.head_step)
            )
        } else {
            format!("{running} running")
        }
    });
    let ended_short = (ended > 0).then(|| format!("{ended} no PR"));
    let ended_long = if ctx.tier == Tier::L0 {
        ended_short.clone()
    } else {
        (ended > 0).then(|| format!("{ended} ended, no PR"))
    };
    let reading = (running.is_none() && ended == 0)
        .then(|| {
            agent
                .bookings
                .iter()
                .find(|booking| booking.band == BookingBand::Next && !after_unfired(booking))
                .and_then(waiting_reading)
        })
        .flatten();
    let mut summaries = Vec::new();
    match (running, &ended_long) {
        (Some(running), Some(ended)) => {
            summaries.push(format!("{running}{}{ended}", value_seam(ctx.theme)));
        }
        (Some(running), None) => summaries.push(running),
        (None, _) => {}
    }
    summaries.extend(reading);
    summaries.extend(ended_long);
    summaries.extend(ended_short);
    summaries.dedup();
    summaries
}

/// A waiting entry that fires after a sibling that has not fired: not the next to fire.
fn after_unfired(booking: &SidebarBooking) -> bool {
    matches!(&booking.state, BookingState::Waiting(wait) if wait.after_unfired)
}

/// What a waiting entry is waiting for, in the summary's words: its blocker's reading
/// or its trigger's timing.
fn waiting_reading(booking: &SidebarBooking) -> Option<String> {
    let BookingState::Waiting(wait) = &booking.state else {
        return None;
    };
    wait.blocker
        .as_ref()
        .and_then(blocker_reading)
        .or_else(|| wait.timing.clone())
}

/// A forge term's reading in the card's words (`no PR`, `#1640 open`, `PR closed`);
/// any other term's reading as the loop wrote it. `None` while the term is unread.
fn blocker_reading(blocker: &BookingBlocker) -> Option<String> {
    let reading = blocker.reading.as_deref()?;
    Some(if blocker.key.starts_with("pr[") {
        pr_words(reading, blocker.pr)
    } else {
        reading.to_owned()
    })
}

fn pr_words(reading: &str, number: Option<u64>) -> String {
    match (reading, number) {
        ("none", _) => "no PR".to_owned(),
        (state, Some(number)) => format!("#{number} {state}"),
        (state, None) => format!("PR {state}"),
    }
}

fn own_pr_words(pr: BookingPr) -> Option<String> {
    match pr {
        BookingPr::Unread => None,
        BookingPr::None => Some(pr_words("none", None)),
        BookingPr::Open { number } => Some(pr_words("open", number)),
        BookingPr::Merged { number } => Some(pr_words("merged", number)),
        BookingPr::Closed { number } => Some(pr_words("closed", number)),
    }
}

/// One entry per booking, named for what it starts (`coder#lane`, `team forge#lane`) and
/// what it is doing: a fired launch on one line (live with its card's text or board stage
/// and runtime, starting with `starting` in the headline position, or ended with its pull
/// request reading else frozen runtime pinned right); a waiting booking or one needing a
/// fix over its second line saying what blocks it or the loop's reason. Only an entry
/// needing a fix names its task.
pub(super) fn booking_entry_lines(
    ctx: &RowCtx<'_>,
    rows: &[&SidebarBooking],
    selected: bool,
) -> Vec<CardLine> {
    let mut lines = Vec::new();
    for booking in rows {
        let pane = booking_pane(booking);
        let focused = selected
            && pane
                .is_some_and(|pane| ctx.entry_cursor == Some(&EntryCursor::SubAgent(pane.clone())));
        let mut entry_lines = Vec::new();
        push_entry(ctx, &mut entry_lines, booking_entry(ctx, booking, focused));
        lines.extend(entry_lines.into_iter().map(|line| CardLine {
            line,
            target: pane.cloned().map(HitTarget::SubAgentPane),
        }));
    }
    lines
}

fn booking_entry(ctx: &RowCtx<'_>, booking: &SidebarBooking, focused: bool) -> Entry {
    let theme = ctx.theme;
    let fired = fire(booking);
    let live = fired.and_then(|fire| fire.live.as_ref());
    let lead = match (&booking.needs_fix, fired, live) {
        (Some(_), _, _) => Span::styled(
            theme.glyph(GlyphRole::ChromeAlert).to_owned(),
            theme.styled(Component::BookingFix, Modifier::empty()),
        ),
        (None, None, _) | (None, Some(BookingFire { starting: true, .. }), None) => Span::styled(
            theme.glyph(GlyphRole::CardBooked).to_owned(),
            theme.styled(Component::BookingWaiting, Modifier::empty()),
        ),
        (None, Some(_), Some(live)) => Span::styled(
            agent_glyph(theme, live.status, live.phase, ctx.head_step),
            agent_role_style_at(theme, live.status, live.phase, ctx.animation_phase),
        ),
        (None, Some(_), None) => Span::styled(
            theme.glyph(GlyphRole::CardBookingEnded).to_owned(),
            theme.styled(Component::BookingEnded, Modifier::empty()),
        ),
    };
    let bright = booking.needs_fix.is_some()
        || live.is_some_and(|live| live.pane.is_some())
        || fired.is_some_and(|fire| fire.live.is_none() && fire.depended_on);
    let headline_style = if bright { theme.body() } else { theme.muted() };
    let lane = booking.lane.as_deref();
    let who = match &booking.starts {
        BookingStarts::Team(name) => team_who(theme, Some(name), lane),
        BookingStarts::Profile(name) => agent_who(
            theme,
            Span::styled(
                name.clone(),
                theme.styled(Component::EntryAgentName, Modifier::empty()),
            ),
            lane,
        ),
    };
    let text = |text: Option<&str>| {
        text.map(|text| Span::styled(text.to_owned(), headline_style))
            .into_iter()
            .collect::<Vec<_>>()
    };
    let headline = match (&booking.needs_fix, live, &booking.starts) {
        (Some(_), _, _) => text(Some(&booking.task)),
        (None, Some(live), BookingStarts::Team(_)) => match &live.stage {
            Some(stage) => stage_spans(theme, &stage.stage, stage.done),
            None => vec![Span::styled("stage unknown", theme.muted())],
        },
        (None, Some(live), BookingStarts::Profile(_)) => text(
            live.description
                .as_deref()
                .or(booking.description.as_deref()),
        ),
        (None, None, _) if fired.is_some_and(|fire| fire.starting) => {
            vec![Span::styled("starting", theme.muted())]
        }
        (None, None, _) => text(booking.description.as_deref()),
    };
    let one_line = booking.needs_fix.is_none() && fired.is_some();
    let team = matches!(booking.starts, BookingStarts::Team(_));
    let right = fired
        .filter(|_| one_line)
        .and_then(|fire| {
            if fire.live.is_some() {
                runtime(ctx, fire)
            } else if fire.starting {
                None
            } else {
                let style = if fire.depended_on {
                    theme.body()
                } else {
                    theme.muted()
                };
                finished_right(ctx, fire.at, fire.ended_at, fire.pr, style)
            }
        })
        .into_iter()
        .collect();
    Entry {
        focused,
        lead,
        who,
        headline,
        marker: Vec::new(),
        clip_who: team && booking.needs_fix.is_none() && live.is_some(),
        right,
        detail: (!one_line)
            .then(|| detail_line(ctx, booking, focused))
            .flatten(),
    }
}

fn detail_line(ctx: &RowCtx<'_>, booking: &SidebarBooking, focused: bool) -> Option<Line<'static>> {
    let theme = ctx.theme;
    let clock = fire(booking).and_then(|fire| runtime(ctx, fire));
    let mut left = entry_indent(theme, focused);
    left.push(Span::raw("  "));
    let budget = content_width(ctx.width)
        .saturating_sub(spans_width(&left) + clock.as_ref().map_or(0, |clock| clock.width() + 1));
    let (text, style) = detail_text(ctx, booking, budget)?;
    left.push(Span::styled(text, style));
    Some(pin_right(
        left,
        clock.into_iter().collect(),
        content_width(ctx.width),
    ))
}

/// Plain muted runtime since the fire, frozen at the end stamp once nothing is alive.
fn runtime(ctx: &RowCtx<'_>, fire: &BookingFire) -> Option<Span<'static>> {
    runtime_since(ctx, fire.at, fire.live.is_some(), fire.ended_at)
}

/// Plain muted runtime since `at`, running while `alive` and frozen at `ended_at` after.
pub(super) fn runtime_since(
    ctx: &RowCtx<'_>,
    at: jiff::Timestamp,
    alive: bool,
    ended_at: Option<jiff::Timestamp>,
) -> Option<Span<'static>> {
    let until = match (alive, ended_at) {
        (true, _) => ctx.now,
        (false, Some(ended_at)) => ended_at,
        (false, None) => return None,
    };
    let secs = until.as_second().saturating_sub(at.as_second()).max(0);
    Some(Span::styled(
        format!("{:>5}", elapsed_label(secs)),
        ctx.theme.muted(),
    ))
}

/// A finished launch's right-side reading: its pull request reading when read (`no PR`
/// included), else its frozen runtime since `at`, styled with `style`; `None` when neither
/// is known.
pub(super) fn finished_right(
    ctx: &RowCtx<'_>,
    at: jiff::Timestamp,
    finished_at: Option<jiff::Timestamp>,
    pr: BookingPr,
    style: Style,
) -> Option<Span<'static>> {
    if let Some(pr) = own_pr_words(pr) {
        return Some(Span::styled(pr, style));
    }
    runtime_since(ctx, at, false, finished_at).map(|span| Span::styled(span.content, style))
}

fn detail_text(
    ctx: &RowCtx<'_>,
    booking: &SidebarBooking,
    budget: usize,
) -> Option<(String, Style)> {
    let theme = ctx.theme;
    if let Some(reason) = &booking.needs_fix {
        return Some((ellipsize(reason, budget), theme.body()));
    }
    match &booking.state {
        BookingState::Waiting(wait) => {
            if let Some(blocker) = &wait.blocker {
                return Some(blocker_text(ctx, blocker, budget));
            }
            wait.timing
                .as_deref()
                .map(|timing| (ellipsize(timing, budget), theme.muted()))
        }
        BookingState::Fired(_) => None,
    }
}

/// `after <sibling> · <reading>`, `<sibling> ended · <reading>`, `<sibling> starting ·
/// <reading>`, or the raw
/// `<key>: <reading>`, then ` +N`; the name gives way so its state word and the reading never
/// clip.
fn blocker_text(ctx: &RowCtx<'_>, blocker: &BookingBlocker, budget: usize) -> (String, Style) {
    let theme = ctx.theme;
    let seam = value_seam(theme);
    let (name, state, joiner, style) = match &blocker.after {
        Some(sibling) if sibling.state == SiblingState::Ended => {
            (sibling_who(sibling), " ended", seam.as_str(), theme.body())
        }
        Some(sibling) if sibling.state == SiblingState::Starting => (
            sibling_who(sibling),
            " starting",
            seam.as_str(),
            theme.muted(),
        ),
        Some(sibling) if ctx.tier == Tier::L0 => {
            (sibling_who(sibling), "", seam.as_str(), theme.muted())
        }
        Some(sibling) => (
            format!("after {}", sibling_who(sibling)),
            "",
            seam.as_str(),
            theme.muted(),
        ),
        None => (blocker.key.clone(), "", ": ", theme.muted()),
    };
    let mut tail = state.to_owned();
    if let Some(reading) = blocker_reading(blocker) {
        tail.push_str(&format!("{joiner}{reading}"));
    }
    if blocker.more > 0 {
        tail.push_str(&format!(" +{}", blocker.more));
    }
    let name = ellipsize(&name, budget.saturating_sub(text_width(&tail)).max(1));
    (format!("{name}{tail}"), style)
}

/// A sibling as its own entry names it, without a team's tag: `writer`, `forge#lane`.
fn sibling_who(sibling: &BookingSibling) -> String {
    let name = match &sibling.starts {
        BookingStarts::Team(name) | BookingStarts::Profile(name) => name,
    };
    match &sibling.lane {
        Some(lane) => format!("{name}#{lane}"),
        None => name.clone(),
    }
}
