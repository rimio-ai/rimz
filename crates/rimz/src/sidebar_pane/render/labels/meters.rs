use super::*;
use crate::agents::context::PaceReading;
use crate::config::ContextMeterConfig;
use crate::config::GlyphRole;
use crate::sidebar_pane::pixel::meter::{BudgetRaster, BudgetTick, MeterPixels};
use crate::sidebar_pane::pixel::{
    image_id_color, placeholder_cluster, placeholder_columns_supported,
};
use crate::sidebar_pane::render::theme::Component;
use crate::theme::{GlyphSet, interpolate_heat};
use std::sync::LazyLock;

/// Token-composition glyphs for the `◇ ↘ ↗ ◌` fleet breakdown: a diamond for
/// the cumulative total (input with cache-write folded in, plus output), the
/// directional arrows for input read in / output generated, and a hollow ring
/// for cache reads. The breakdown reads the same on the cockpit, the provider
/// dashboard, and the W/M store rows — one grammar, built by
/// [`token_breakdown_spans`], each marker in its one color everywhere. The `◍`
/// marker belongs to the agent card's context-composition line, which answers
/// a different question — what is in the window, not what the fleet burned —
/// so it leads with `▤` and reorders the same four columns by how the window
/// filled ([`context_breakdown_spans`]).
pub(in crate::sidebar_pane::render) fn token_total_glyph(theme: &Theme) -> String {
    theme.glyph(GlyphRole::TokensTotal).to_owned()
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(in crate::sidebar_pane::render) enum TokenDetail {
    Full,
    Summary,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(in crate::sidebar_pane::render) struct TokenColumns {
    pub(in crate::sidebar_pane::render) total: usize,
    pub(in crate::sidebar_pane::render) input: usize,
    pub(in crate::sidebar_pane::render) output: usize,
    pub(in crate::sidebar_pane::render) cache_read: usize,
}

/// The `◇ ↘ ↗ ◌` token breakdown as styled spans — the one shape every fleet
/// token line shares (cockpit headline line, provider headline line, W/M store
/// rows). Each marker wears its one color everywhere: the `◇` total in blue,
/// `↘` input in the expense vermilion, `↗` output in blue, and `◌` cache-read
/// in green. The figures read at the soft tier
/// ([`Theme::soft`]) like every stat figure; under `NO_COLOR` the glyph shapes
/// still spell the split. `fmt` chooses the magnitude form (`compact_count` live,
/// `tokens_short` for the precise W/M rows). `total` is the caller's `◇` value
/// (`input` with cache-write folded in, plus output), passed in so a row can
/// read it straight from its accumulated window.
#[allow(clippy::too_many_arguments)]
pub(in crate::sidebar_pane::render) fn token_breakdown_spans(
    theme: &Theme,
    total: u64,
    input: u64,
    output: u64,
    cache_read: u64,
    fmt: fn(u64) -> String,
    detail: TokenDetail,
    cols: &TokenColumns,
) -> Vec<Span<'static>> {
    let mut spans = vec![
        Span::styled(
            token_total_glyph(theme),
            theme.styled(Component::TokenTotal, Modifier::empty()),
        ),
        Span::styled(
            format!(" {:>width$}", fmt(total), width = cols.total),
            theme.body(),
        ),
    ];
    let mut field = |role: GlyphRole, component: Component, value: u64, width: usize| {
        let glyph = theme.glyph(role);
        spans.push(Span::styled(
            format!(" {glyph} "),
            theme.styled(component, Modifier::empty()),
        ));
        spans.push(Span::styled(
            format!("{:>width$}", fmt(value), width = width),
            theme.body(),
        ));
    };
    if detail == TokenDetail::Full {
        field(GlyphRole::TokensInput, Component::Input, input, cols.input);
        field(
            GlyphRole::TokensOutput,
            Component::Output,
            output,
            cols.output,
        );
    }
    field(
        GlyphRole::TokensCacheRead,
        Component::CacheRead,
        cache_read,
        cols.cache_read,
    );
    spans
}

/// The agent card's `▤ · ◌ ◍ ↘ ↗` context line as styled spans: the filled part
/// of the window (the winning `ContextFill::tokens` occupancy — the `▣` meter's
/// numerator, whether a provider figure or a call's input sum, so the meter's
/// percent and this absolute figure are one measurement), a `·` seam, then the
/// latest API call's composition ordered by how the window filled — `◌` read
/// back from cache, `◍` newly written to it, `↘` fresh input, `↗` output
/// generated (which joins the window next turn). A zero column drops whole — the
/// line shows what filled the window, and a row with no reported per-call
/// cache-write simply never grows a `◍`.
/// The `▤` head wears the bar's `severity` tone and each composition marker its
/// bar-segment color, so the line is the bar's color-keyed legend; the figures
/// read at the dim chrome weight — a step under the name line's soft tokens, so
/// the colored markers carry the line.
#[allow(clippy::too_many_arguments)]
pub(in crate::sidebar_pane::render) fn context_breakdown_spans(
    theme: &Theme,
    severity: Color,
    filled: u64,
    cache_read: u64,
    cache_write: u64,
    input: u64,
    output: u64,
    fmt: fn(u64) -> String,
) -> Vec<Span<'static>> {
    let mut spans = context_total_spans(theme, severity, filled, fmt);
    let parts = context_call_parts_spans(theme, cache_read, cache_write, input, output, fmt);
    if !parts.is_empty() {
        spans.push(Span::styled(value_seam(theme), theme.muted()));
        spans.extend(parts);
    }
    spans
}

pub(in crate::sidebar_pane::render) fn context_call_parts_spans(
    theme: &Theme,
    cache_read: u64,
    cache_write: u64,
    input: u64,
    output: u64,
    fmt: fn(u64) -> String,
) -> Vec<Span<'static>> {
    let mut spans = Vec::new();
    for (role, component, value) in [
        (GlyphRole::TokensCacheRead, Component::CacheRead, cache_read),
        (
            GlyphRole::TokensCacheWrite,
            Component::CacheWrite,
            cache_write,
        ),
        (GlyphRole::TokensInput, Component::Input, input),
        (GlyphRole::TokensOutput, Component::Output, output),
    ] {
        if value == 0 {
            continue;
        }
        if !spans.is_empty() {
            spans.push(Span::styled(" ", theme.muted()));
        }
        spans.push(Span::styled(
            theme.glyph(role).to_owned(),
            theme.styled(component, Modifier::empty()),
        ));
        spans.push(Span::styled(format!(" {}", fmt(value)), theme.muted()));
    }
    spans
}

/// The `· ↻ N` compaction tail for the context line, shown from the first
/// completed compaction. The `·` seam reads at the dim chrome like the
/// composition seams; only the marker wears the yellow compaction tone, and the
/// count stays dim like the adjacent context figures.
pub(in crate::sidebar_pane::render) fn context_compaction_spans(
    theme: &Theme,
    count: u32,
) -> Vec<Span<'static>> {
    if count == 0 {
        return Vec::new();
    }
    vec![
        Span::styled(value_seam(theme), theme.muted()),
        Span::styled(
            theme.glyph(GlyphRole::TokensCompaction).to_owned(),
            compacting_style(theme),
        ),
        Span::styled(format!(" {count}"), theme.muted()),
    ]
}

/// The `· ⟲ N` identical-tool tail for the context line. It annotates the
/// card at the warning threshold without changing status or attention rank.
pub(in crate::sidebar_pane::render) fn context_tool_repeat_spans(
    theme: &Theme,
    status: AgentStatus,
    repeat: Option<&crate::agent_activity::ToolRepeat>,
    warn_after: u32,
) -> Vec<Span<'static>> {
    let Some(repeat) =
        repeat.filter(|repeat| status == AgentStatus::Running && repeat.count >= warn_after)
    else {
        return Vec::new();
    };
    vec![
        Span::styled(value_seam(theme), theme.muted()),
        Span::styled(
            theme.glyph(GlyphRole::ToolRepeat).to_owned(),
            theme.warn(Modifier::empty()),
        ),
        Span::styled(format!(" {}", repeat.count), theme.muted()),
    ]
}

/// The `▤ {filled}` head of the card's context line: the filled-square marker +
/// the filled-window figure. The marker wears the caller's `severity` — the
/// same [`severity_color`] tone the bar and the `▣` glyph paint — so the
/// absolute figure and the meter above it read as one measurement at one
/// urgency. A card whose context carries no per-call split (a Codex
/// rollout-only total, or Claude before its first API call) uses it alone, with
/// the provider's rollup total standing in for the filled window. Display-only,
/// never a decision driver.
pub(in crate::sidebar_pane::render) fn context_total_spans(
    theme: &Theme,
    severity: Color,
    filled: u64,
    fmt: fn(u64) -> String,
) -> Vec<Span<'static>> {
    vec![
        Span::styled(
            theme.glyph(GlyphRole::TokensFilled).to_owned(),
            theme.style(severity, Modifier::empty()),
        ),
        Span::styled(format!(" {}", fmt(filled)), theme.muted()),
    ]
}

pub(in crate::sidebar_pane::render) fn scroll_thumb_glyph(theme: &Theme) -> String {
    theme.glyph(GlyphRole::MeterScrollThumb).to_owned()
}

pub(in crate::sidebar_pane::render) fn scroll_track_glyph(theme: &Theme) -> String {
    theme.glyph(GlyphRole::MeterScrollTrack).to_owned()
}

/// Filled-cell count for `percent` of `width`, to the nearest whole cell: 0%
/// stays an unbroken track, 100% fills the whole width.
fn filled_cells(percent: u8, width: usize) -> usize {
    ((percent.min(100) as usize) * width.max(1) + 50) / 100
}

/// The cell a budget tick occupies on a `width`-cell bar: the ends are reserved
/// for exactly 0% and exactly 100%, so any partial budget lands on an interior cell.
fn tick_cell(percent: u8, width: usize) -> usize {
    let last = width.max(1) - 1;
    match percent {
        0 => 0,
        100.. => last,
        partial => filled_cells(partial, width)
            .max(1)
            .min(last.saturating_sub(1)),
    }
}

/// Quantize a percentage to the nearest horizontal half cell.
pub(super) fn filled_half_cells(fill_pct: f64, width: usize) -> (usize, bool) {
    let fill_pct = fill_pct.clamp(0.0, 100.0);
    let half_cells = (fill_pct * width as f64 * 2.0 / 100.0).round() as usize;
    let half_cells = if fill_pct > 0.0 { half_cells.max(1) } else { 0 };
    (half_cells / 2, half_cells % 2 == 1)
}

/// A two-tone bar: `filled` cells of `filled_glyph` in `filled_style`, then
/// `track_glyph` in `track_style` out to `width`. The shared shape behind every
/// text meter — the thin `━`/`─` context gauge and the segmented `▰`/`▱` mana
/// bars — so they read as one family differing only in weight. Styles and fill
/// differ per meter; the shape does not. The pixel tiers draw their own rasters
/// in the same cells.
fn two_tone_bar(
    filled: usize,
    width: usize,
    filled_style: Style,
    track_style: Style,
    filled_glyph: &str,
    track_glyph: &str,
) -> Vec<Span<'static>> {
    let width = width.max(1);
    let filled = filled.min(width);
    let mut spans = Vec::with_capacity(2);
    if filled > 0 {
        spans.push(Span::styled(filled_glyph.repeat(filled), filled_style));
    }
    if filled < width {
        spans.push(Span::styled(
            track_glyph.repeat(width - filled),
            track_style,
        ));
    }
    spans
}

/// The context meter's heat amount for a concrete row, `0.0` (healthy green) →
/// `1.0` (alarm red) along the [`Theme::heat_tone`] ramp. Severity remains the
/// domain verdict, while the renderer uses the row's position inside the
/// configured stops to choose the amount, taking the worse of percent and token
/// axes just like [`ContextSeverity::classify`]. A missing or stale axis falls
/// back to the tier anchor so the tone never understates a stamped severity:
/// green starts warming toward yellow, then yellow toward amber, then amber
/// toward red. This amount drives the `▣` and `▤` glyphs and, when present, the
/// bar's cache-read run.
pub(in crate::sidebar_pane::render) fn severity_heat_amount(
    severity: ContextSeverity,
    percent: u8,
    used_tokens: Option<u64>,
    bands: &ContextMeterConfig,
) -> f32 {
    let anchor = severity_heat_anchor(severity);
    context_heat_amount(percent, used_tokens, bands).map_or(anchor, |amount| amount.max(anchor))
}

/// The [`severity_heat_amount`] resolved through the ramp — the row's severity
/// tone for the `▣` glyph and `▤` line, matching the bar's filled run.
pub(in crate::sidebar_pane::render) fn severity_heat_color(
    theme: &Theme,
    severity: ContextSeverity,
    percent: u8,
    used_tokens: Option<u64>,
    bands: &ContextMeterConfig,
) -> Color {
    theme.heat_tone(severity_heat_amount(severity, percent, used_tokens, bands))
}

fn severity_heat_anchor(severity: ContextSeverity) -> f32 {
    match severity {
        ContextSeverity::Calm | ContextSeverity::Yellow => 0.0,
        ContextSeverity::Amber => 2.0 / 3.0,
        ContextSeverity::Red => 1.0,
    }
}

fn context_heat_amount(
    percent: u8,
    used_tokens: Option<u64>,
    bands: &ContextMeterConfig,
) -> Option<f32> {
    let pct_amount = axis_heat_amount(
        u64::from(percent.min(100)),
        u64::from(bands.green.percent),
        u64::from(bands.yellow.percent),
        u64::from(bands.amber.percent),
        u64::from(bands.red.percent),
    );
    let token_amount = used_tokens.and_then(|tokens| {
        axis_heat_amount(
            tokens,
            bands.green.tokens,
            bands.yellow.tokens,
            bands.amber.tokens,
            bands.red.tokens,
        )
    });
    match (pct_amount, token_amount) {
        (Some(percent), Some(tokens)) => Some(percent.max(tokens)),
        (Some(percent), None) => Some(percent),
        (None, Some(tokens)) => Some(tokens),
        (None, None) => None,
    }
}

fn axis_heat_amount(value: u64, green: u64, yellow: u64, amber: u64, red: u64) -> Option<f32> {
    if value >= red {
        Some(1.0)
    } else if value >= amber {
        Some(interpolate_heat(value, amber, red, 2.0 / 3.0, 1.0))
    } else if value >= yellow {
        Some(interpolate_heat(value, yellow, amber, 1.0 / 3.0, 2.0 / 3.0))
    } else if value >= green {
        Some(interpolate_heat(value, green, yellow, 0.0, 1.0 / 3.0))
    } else {
        None
    }
}

/// The window token's tone: subordinate chrome — a capability label, not a
/// status signal; the context-meter severity ramp owns the loud color slot — so
/// the magnitude reads at a glance through a neutral→cool→accent *salience*
/// ramp by size class: faint below 128k, the muted body gray at 128k+, sky blue
/// (cool) at 258k+, and the loud accent at 1m+. The ramp borrows no provider
/// identity, so a big window never reads as a brand. Every band rides the `DIM`
/// modifier so the token stays level with the model/effort tokens beside it and
/// never outshines the meter; under `NO_COLOR` every band collapses to the same
/// bare DIM weight.
pub(in crate::sidebar_pane::render) fn window_style(theme: &Theme, window: u64) -> Style {
    let component = match window {
        1_000_000.. => Component::WindowHuge,
        258_000.. => Component::WindowLarge,
        128_000.. => Component::WindowMedium,
        _ => Component::WindowSmall,
    };
    theme.styled(component, Modifier::DIM)
}

/// Keep a segment at ≥ 1/200th (0.5%) of the filled window; smaller is noise.
const SEGMENT_VISIBILITY_FLOOR: u128 = 200;

/// The context meter's health bar paints every visible segment in its supplied
/// tone. The caller seeds cache reads with the row's health tone; cache-write
/// and fresh-input segments keep their flat composition tones. Components below
/// 0.5% of the filled window fold into the lead run; each remaining accent starts
/// with a gap-fronted half-rule cap (`╺` by default). A segmented bar quantizes
/// to whole cells so its last cap sits flush against the track, while a flat bar
/// keeps nearest-half-cell resolution. Segments too numerous for the filled run
/// drop smallest-first. The fallback tone covers a bar with no composition data.
/// Under `NO_COLOR` color collapses while the leading gap in each accent cap
/// keeps composition boundaries legible by shape.
pub(in crate::sidebar_pane::render) fn context_gauge_spans(
    theme: &Theme,
    fallback: Color,
    segments: &[(u64, Color)],
    fill_pct: f64,
    width: usize,
) -> Vec<Span<'static>> {
    let width = width.max(1);
    let (filled, trailing_half) = filled_half_cells(fill_pct, width);
    let weight: u128 = segments.iter().map(|(value, _)| u128::from(*value)).sum();
    let survivors: Vec<(usize, u64)> = segments
        .iter()
        .enumerate()
        .filter_map(|(index, (value, _))| {
            (u128::from(*value) * SEGMENT_VISIBILITY_FLOOR >= weight && *value > 0)
                .then_some((index, *value))
        })
        .collect();
    let bar_track = theme.glyph(GlyphRole::MeterBarTrack).to_owned();
    let bar_cap = theme.glyph(GlyphRole::MeterBarCap).to_owned();
    let bar_half = theme.glyph(GlyphRole::MeterBarHalf).to_owned();
    let track = |drawn: usize| -> Option<Span<'static>> {
        (drawn < width).then(|| Span::styled(bar_track.repeat(width - drawn), theme.faint()))
    };
    if filled == 0 || weight == 0 || survivors.len() <= 1 {
        let color = survivors
            .first()
            .map_or(fallback, |(index, _)| segments[*index].1);
        let mut spans = filled_run_spans(theme, color, filled);
        if trailing_half {
            spans.push(Span::styled(
                bar_half.clone(),
                theme.style(color, Modifier::empty()),
            ));
        }
        spans.extend(track(filled + usize::from(trailing_half)));
        return spans;
    }
    let cells = ((fill_pct.clamp(0.0, 100.0) / 100.0) * width as f64).round() as usize;
    let mut active = survivors;
    while active.len() > cells {
        let smallest = active.iter().map(|(_, value)| *value).min().unwrap_or(0);
        let drop = active
            .iter()
            .rposition(|(_, value)| *value == smallest)
            .unwrap_or(active.len() - 1);
        active.remove(drop);
    }

    let budget = cells * 2;
    let active_weight: u128 = active.iter().map(|(_, value)| u128::from(*value)).sum();
    let mut accents: Vec<(usize, u64, usize)> = active
        .iter()
        .skip(1)
        .map(|(index, value)| {
            (
                *index,
                *value,
                nearest_odd_share(*value, budget, active_weight),
            )
        })
        .collect();
    let mut accent_halves: usize = accents.iter().map(|(_, _, ink)| ink + 1).sum();

    // Each accent can yield whole cells back to the lead while retaining its
    // half-cell floor. Fit first, then repair representable weight inversions;
    // minimum-shape inversions remain when the fixed semantic order forces one.
    while accent_halves + 2 > budget {
        let Some((_, _, ink)) = accents
            .iter_mut()
            .max_by_key(|(_, weight, ink)| (*ink, *weight))
        else {
            break;
        };
        if *ink == 1 {
            break;
        }
        *ink -= 2;
        accent_halves -= 2;
    }
    let mut lead_ink = budget - accent_halves;
    loop {
        let mut inks = Vec::with_capacity(active.len());
        inks.push(lead_ink);
        inks.extend(accents.iter().map(|(_, _, ink)| *ink));
        let offender = accents
            .iter()
            .enumerate()
            .filter(|(_, (_, weight, ink))| {
                *ink > 1
                    && active
                        .iter()
                        .zip(&inks)
                        .any(|((_, other_weight), other_ink)| {
                            other_weight > weight && other_ink < ink
                        })
            })
            .max_by_key(|(_, (_, weight, ink))| (*ink, *weight))
            .map(|(index, _)| index);
        let Some(index) = offender else { break };
        accents[index].2 -= 2;
        lead_ink += 2;
    }

    let mut spans = Vec::with_capacity(active.len() * 2 + 1);
    spans.extend(filled_run_spans(
        theme,
        segments[active[0].0].1,
        lead_ink / 2,
    ));
    for (index, _, ink) in accents {
        let color = segments[index].1;
        spans.push(Span::styled(
            bar_cap.clone(),
            theme.style(color, Modifier::empty()),
        ));
        spans.extend(filled_run_spans(theme, color, (ink - 1) / 2));
    }
    spans.extend(track(cells));
    spans
}

/// Quantize one proportional half-cell share to its nearest positive odd ink
/// count. An accent's leading blank half makes `ink + 1` an even cell budget.
fn nearest_odd_share(weight: u64, budget: usize, total_weight: u128) -> usize {
    let exact = u128::from(weight) * budget as u128;
    let quotient = exact / total_weight;
    if quotient % 2 == 1 {
        return quotient as usize;
    }
    let lower = quotient.saturating_sub(1).max(1);
    let upper = (quotient + 1).max(1);
    let lower_distance = exact.abs_diff(lower * total_weight);
    let upper_distance = exact.abs_diff(upper * total_weight);
    if lower_distance <= upper_distance {
        lower as usize
    } else {
        upper as usize
    }
}

fn filled_run_spans(theme: &Theme, color: Color, count: usize) -> Vec<Span<'static>> {
    if count == 0 {
        return Vec::new();
    }
    vec![Span::styled(
        theme.glyph(GlyphRole::MeterBarFilled).repeat(count),
        theme.style(color, Modifier::empty()),
    )]
}

/// A budget tick positioned and toned by its remaining-budget percentage.
pub(in crate::sidebar_pane::render) struct ManaTick {
    pub remaining_pct: u8,
    pub role: GlyphRole,
}

/// The provider dashboard's draining budget ("mana / stamina") bar:
/// `remaining_pct` of the width in `▰`, the rest a `▱` track, with no brackets.
/// A full bar means budget *left*: it shortens as the window is spent, and the
/// reset countdown beside it says when it refills. Slides continuously green →
/// gold → clay-amber → red along the health ramp by how much remains, with the
/// `[theme.display.budget_bar]` zones as the warm stops ([`mana_style`]), so a near-spent
/// window reddens regardless of which window it is. The drained `▱` run rides
/// [`Component::BudgetSpent`], one step below the dim chrome, so the budget left
/// leads and the spent share recedes. At 0% remaining — the budget fully spent
/// — the whole empty track turns red; any nonzero remaining budget keeps at
/// least one filled cell.
/// Ticks use their 0–100 remaining axis across the full width,
/// independently of the parent fill, but never on a fully spent track. The end
/// cells belong to exactly 0% and exactly 100%; any partial reading sits inside.
/// Ceilings win cell collisions; otherwise keep the lowest remaining percentage.
/// This is the text bar; [`budget_bar_spans`] draws its pixel twin when it can.
pub(in crate::sidebar_pane::render) fn mana_bar_spans(
    theme: &Theme,
    remaining_pct: u8,
    width: usize,
    zones: &BudgetBarConfig,
    ticks: &[ManaTick],
) -> Vec<Span<'static>> {
    let width = width.max(1);
    let filled = filled_cells(remaining_pct, width).max(usize::from(remaining_pct > 0));
    let mut ticks: Vec<_> = ticks
        .iter()
        .filter(|_| remaining_pct > 0)
        .map(|tick| (tick_cell(tick.remaining_pct, width), tick))
        .collect();
    ticks.sort_unstable_by_key(|(cell, tick)| {
        (
            *cell,
            tick.role != GlyphRole::MeterManaCeiling,
            tick.remaining_pct,
        )
    });
    ticks.dedup_by_key(|(cell, _)| *cell);
    let fill_style = mana_style(theme, remaining_pct, zones);
    let track_style = if remaining_pct == 0 {
        fill_style
    } else {
        budget_spent_style(theme)
    };
    let fill_glyph = theme.glyph(GlyphRole::MeterManaFilled);
    let track_glyph = theme.glyph(GlyphRole::MeterManaTrack);
    let mut spans = Vec::with_capacity(ticks.len() * 2 + 2);
    let mut next_cell = 0;
    for (cell, tick) in ticks {
        if cell > next_cell {
            spans.extend(two_tone_bar(
                filled.saturating_sub(next_cell),
                cell - next_cell,
                fill_style,
                track_style,
                fill_glyph,
                track_glyph,
            ));
        }
        spans.push(Span::styled(
            theme.glyph(tick.role).to_owned(),
            mana_style(theme, tick.remaining_pct, zones),
        ));
        next_cell = cell + 1;
    }
    if next_cell < width {
        spans.extend(two_tone_bar(
            filled.saturating_sub(next_cell),
            width - next_cell,
            fill_style,
            track_style,
            fill_glyph,
            track_glyph,
        ));
    }
    spans
}

/// An unknown provider budget: the window identity is known (`5h`, `7d`, …) but
/// the account reading is older than the longest reset. Paint a plain empty
/// track in the spent tone, distinct from a full green bar and from the
/// fully-spent red track. This is the text track; [`budget_bar_spans`] draws
/// its pixel twin, the whole strip in the same tone, when it can.
pub(in crate::sidebar_pane::render) fn unknown_mana_bar_spans(
    theme: &Theme,
    width: usize,
) -> Vec<Span<'static>> {
    vec![Span::styled(
        theme.glyph(GlyphRole::MeterManaTrack).repeat(width.max(1)),
        budget_spent_style(theme),
    )]
}

/// The mana glyphs the pixel bar is drawn to match. Neither glyph set gives
/// them another form, so the built-in set stands for both.
const MANA_GLYPHS: [GlyphRole; 4] = [
    GlyphRole::MeterManaFilled,
    GlyphRole::MeterManaTrack,
    GlyphRole::MeterManaTick,
    GlyphRole::MeterManaCeiling,
];

static PRESET_GLYPHS: LazyLock<GlyphSet> = LazyLock::new(GlyphSet::default);

/// A user's own mana glyph: every budget bar of the frame keeps its text form,
/// since the pixels would swap against it.
pub(in crate::sidebar_pane::render) fn mana_glyphs_overridden(theme: &Theme) -> bool {
    MANA_GLYPHS
        .iter()
        .any(|role| theme.glyph(*role) != PRESET_GLYPHS.glyph(*role))
}

/// A dashboard budget bar: the pixel twin of [`mana_bar_spans`] when the frame
/// lends `pixels`, else the text bar in the same cells. `None` is an unknown
/// reading, the twin of [`unknown_mana_bar_spans`].
pub(in crate::sidebar_pane::render) fn budget_bar_spans(
    theme: &Theme,
    remaining_pct: Option<u8>,
    width: usize,
    zones: &BudgetBarConfig,
    ticks: &[ManaTick],
    pixels: Option<&mut MeterPixels>,
) -> Vec<Span<'static>> {
    pixels
        .and_then(|pixels| {
            pixel_budget_bar_spans(theme, remaining_pct, width, zones, ticks, pixels)
        })
        .unwrap_or_else(|| match remaining_pct {
            Some(remaining_pct) => mana_bar_spans(theme, remaining_pct, width, zones, ticks),
            None => unknown_mana_bar_spans(theme, width),
        })
}

/// A paste upload's progress bar, filled to `received_pct`: the pixel bar when
/// the frame lends `pixels` and the budget bar could paint there, else the
/// `▰`/`▱` text bar in the same cells.
pub(in crate::sidebar_pane::render) fn progress_bar_spans(
    theme: &Theme,
    received_pct: u8,
    width: usize,
    pixels: Option<&mut MeterPixels>,
) -> Vec<Span<'static>> {
    let fill = theme.styled(Component::UploadProgress, Modifier::empty());
    let track = theme.styled(Component::UploadTrack, theme.faint().add_modifier);
    pixels
        .and_then(|pixels| {
            pixel_progress_bar_spans(theme, received_pct, width, fill, track, pixels)
        })
        .unwrap_or_else(|| {
            two_tone_bar(
                filled_cells(received_pct, width),
                width,
                fill,
                track,
                theme.glyph(GlyphRole::MeterManaFilled),
                theme.glyph(GlyphRole::MeterManaTrack),
            )
        })
}

/// The progress bar as one budget raster: `received_pct` in the fill tone,
/// the rest as track. An empty bar is the raster's unknown reading, the whole
/// strip in the track, since its spent reading paints the strip in the fill.
fn pixel_progress_bar_spans(
    theme: &Theme,
    received_pct: u8,
    width: usize,
    fill: Style,
    track: Style,
    pixels: &mut MeterPixels,
) -> Option<Vec<Span<'static>>> {
    let width = width.max(1);
    if !placeholder_columns_supported(width) || mana_glyphs_overridden(theme) {
        return None;
    }
    let width_cells = u16::try_from(width).ok()?;
    let image_id = pixels.intern(BudgetRaster::new(
        width_cells,
        (received_pct > 0).then_some(received_pct),
        theme.pixel_rgb(fill.fg?)?,
        theme.pixel_rgb(track.fg?)?,
        Vec::new(),
    ))?;
    let style = Style::default().fg(image_id_color(image_id));
    Some(
        (0..width_cells)
            .map(|col| Span::styled(placeholder_cluster(0, col), style))
            .collect(),
    )
}

/// One continuous slanted bar over the text bar's cells, cut at the exact
/// percent, with each tick at its own percent; a spent bar is the strip in
/// [`Component::BudgetExhausted`]. `None` keeps the text bar: a user's own
/// mana glyph (the pixels would swap against it), a tone without a truecolor
/// value, a width past the placeholder limit, or a full id table.
fn pixel_budget_bar_spans(
    theme: &Theme,
    remaining_pct: Option<u8>,
    width: usize,
    zones: &BudgetBarConfig,
    ticks: &[ManaTick],
    pixels: &mut MeterPixels,
) -> Option<Vec<Span<'static>>> {
    let width = width.max(1);
    if !placeholder_columns_supported(width) || mana_glyphs_overridden(theme) {
        return None;
    }
    let tone = |remaining_pct| theme.pixel_rgb(mana_style(theme, remaining_pct, zones).fg?);
    let fill = match remaining_pct {
        Some(0) => theme.pixel_rgb(theme.component(Component::BudgetExhausted))?,
        _ => tone(remaining_pct.unwrap_or(0))?,
    };
    let spent = theme.pixel_rgb(theme.component(Component::BudgetSpent))?;
    let ticks = ticks
        .iter()
        .map(|tick| {
            Some(BudgetTick {
                ceiling: tick.role == GlyphRole::MeterManaCeiling,
                remaining: tick.remaining_pct,
                color: tone(tick.remaining_pct)?,
            })
        })
        .collect::<Option<Vec<_>>>()?;
    let width_cells = u16::try_from(width).ok()?;
    let image_id = pixels.intern(BudgetRaster::new(
        width_cells,
        remaining_pct,
        fill,
        spent,
        ticks,
    ))?;
    let style = Style::default().fg(image_id_color(image_id));
    Some(
        (0..width_cells)
            .map(|col| Span::styled(placeholder_cluster(0, col), style))
            .collect(),
    )
}

/// The spent share of a budget bar: [`Component::BudgetSpent`], a bare `DIM`
/// weight under `NO_COLOR` like the chrome it sits beside.
fn budget_spent_style(theme: &Theme) -> Style {
    theme.styled(Component::BudgetSpent, theme.faint().add_modifier)
}

/// The mana bar's tone at `remaining_pct` budget left: the shared budget tone
/// ([`Theme::budget_tone`]), anchored green at a brimming window and warming
/// smoothly to red as it drains. Shared by the bar fill and the `5h`/`7d` label
/// beside it so the label mirrors its bar's tone.
pub(in crate::sidebar_pane::render) fn mana_style(
    theme: &Theme,
    remaining_pct: u8,
    zones: &BudgetBarConfig,
) -> Style {
    theme.style(theme.budget_tone(remaining_pct, zones), Modifier::empty())
}

/// The reset countdown marker's tone at a burn-rate reading. Sustainable pace
/// rests at the countdown's soft tier. Beyond the configured yellow threshold
/// the marker slides gold through amber to red; below green it slides from soft
/// toward good green, once enough of the window has elapsed for a meaningful
/// underspend signal. Each side checks its most visible stop first so
/// misordered config degrades toward visibility. With color off the marker
/// keeps the soft tier — the countdown beside it carries the pace.
pub(in crate::sidebar_pane::render) fn pace_style(
    theme: &Theme,
    reading: PaceReading,
    pace: &BudgetBurnRateConfig,
) -> Style {
    theme
        .pace_tone(reading, pace)
        .map(|tone| theme.style(tone, Modifier::empty()))
        .filter(|style| style.fg.is_some())
        .unwrap_or_else(|| theme.body())
}

/// A test-only branded empty `▱` track over `width` cells in `color`. No
/// production row draws it: the dashboard's unmetered and lifted rows draw a
/// full [`mana_bar_spans`] bar with `∞`, through [`budget_bar_spans`].
#[cfg(test)]
pub(in crate::sidebar_pane::render) fn infinite_bar_spans(
    theme: &Theme,
    color: Color,
    width: usize,
) -> Vec<Span<'static>> {
    vec![Span::styled(
        theme.glyph(GlyphRole::MeterManaTrack).repeat(width.max(1)),
        theme.style(color, Modifier::empty()),
    )]
}

/// `⇡3 ⇣1`-style commit delta against the trunk: ahead then behind, zero
/// components omitted. Both the dim accent — commit-level branch facts rhyme
/// with the worktree name's accent and stay a category apart from the green/red
/// line-level churn; the `⇡`/`⇣` shape carries the direction under `NO_COLOR`.
pub(in crate::sidebar_pane::render) fn branch_delta_spans(
    theme: &Theme,
    ahead: u32,
    behind: u32,
) -> Vec<Span<'static>> {
    let style = theme.styled(Component::BranchDelta, Modifier::DIM);
    let mut spans = Vec::new();
    if ahead > 0 {
        spans.push(Span::styled(
            format!("{}{ahead}", theme.glyph(GlyphRole::WorktreeAhead)),
            style,
        ));
    }
    if behind > 0 {
        if !spans.is_empty() {
            spans.push(Span::raw(" "));
        }
        spans.push(Span::styled(
            format!("{}{behind}", theme.glyph(GlyphRole::WorktreeBehind)),
            style,
        ));
    }
    spans
}

/// Render a trunk marker as `<glyph> <trunk>` in the component tone named by
/// the caller. Used by the trunk-state ladder after branch/diff stats.
pub(in crate::sidebar_pane::render) fn trunk_glyph_spans(
    theme: &Theme,
    role: GlyphRole,
    trunk: &str,
    component: Component,
) -> Vec<Span<'static>> {
    vec![Span::styled(
        format!("{} {trunk}", theme.glyph(role)),
        theme.styled(component, Modifier::empty()),
    )]
}

/// `+127 -43`-style diff stat. Added in green, removed in red, both dim to
/// stay chrome — the gauge ramp owns the loud color slots.
pub(in crate::sidebar_pane::render) fn diff_spans(
    theme: &Theme,
    added: u32,
    removed: u32,
) -> Vec<Span<'static>> {
    vec![
        Span::styled(format!("+{added}"), theme.good(Modifier::DIM)),
        Span::raw(" "),
        Span::styled(format!("-{removed}"), theme.alarm(Modifier::DIM)),
    ]
}
