use super::*;
use crate::agents::model_display::model_label_source;
use crate::sidebar_pane::pixel::meter::{MeterPixels, MeterRaster};
use crate::sidebar_pane::pixel::{
    image_id_color, placeholder_cluster, placeholder_columns_supported,
};
use crate::sidebar_pane::render::labels::hour_age_glyph;

/// The session's statusline enrichment, when it published any.
pub(super) fn ctx(row: &SidebarRow) -> Option<&AgentContext> {
    row.as_agent().and_then(|agent| agent.context.as_ref())
}

/// The most specific observed or carried model name; never synthesized.
pub(super) fn display_model(row: &SidebarRow) -> Option<RenderedModel> {
    model_label_source(
        ctx(row).and_then(|context| context.model_display_name.as_deref()),
        ctx(row).and_then(|context| context.model_id.as_deref()),
        row.as_agent().and_then(|agent| agent.model.as_deref()),
    )
    .filter(|model| !model.is_empty())
    .map(|raw| ParsedModel::parse(raw).render(home_series(&row.name)))
}

/// Reasoning configuration: the session's observed live effort is preferred;
/// the hook/store scalar falls back before the first observation, then an
/// explicit live thinking flag supplies the provider-neutral fallback token.
pub(super) fn display_reasoning(row: &SidebarRow) -> Option<&str> {
    ctx(row)
        .and_then(|context| context.effort.as_deref())
        .filter(|effort| !effort.is_empty())
        .or_else(|| {
            row.as_agent()
                .and_then(|agent| agent.effort.as_deref())
                .filter(|effort| !effort.is_empty())
        })
        .or_else(|| {
            (ctx(row).and_then(|context| context.thinking_enabled) == Some(true))
                .then_some("thinking")
        })
}

/// Column widths for the per-row context meter: a one-cell lead-glyph label
/// (`▣`, sharing the column with the `◇`/`◷` glyphs on the lines below it) and a
/// fixed 5-cell right value, with the bar filling the middle. The value
/// (`78.2%`) fits five cells. The provider dashboard's budget bars carry their
/// own label/value widths but the same shape.
const BAR_LABEL_WIDTH: usize = 1;
const BAR_VALUE_WIDTH: usize = 5;

/// One aligned meter row: `<indent><label:1> <bar> <value:5>`; a caller that
/// appends an age slot reserves it out of `width`. The caller's `make_bar` builds the colored bar
/// spans to the supplied width and supplies the `label_style` for the lead glyph (the context meter
/// tints its `▣` with the bar's severity or expired-cache tone); this helper owns the indent, the
/// fixed label and value columns, and the gaps — so every row built through it shares one bar-start
/// column and one value-end column by construction, with no per-call alignment
/// math. The value column reads at the dim chrome weight, matching the token
/// figures below it — the bar's fill carries the urgency.
pub(super) fn bar_row(
    theme: &Theme,
    label: &str,
    label_style: Style,
    value: &str,
    make_bar: impl FnOnce(usize) -> Vec<Span<'static>>,
    width: usize,
) -> Line<'static> {
    // "  "(2) + label(1) + " "(1) + bar + " "(1) + value(5)
    let bar_width = width
        .saturating_sub(2 + BAR_LABEL_WIDTH + 1 + 1 + BAR_VALUE_WIDTH)
        .max(1);
    let mut spans = vec![
        Span::raw("  "),
        Span::styled(format!("{label:<BAR_LABEL_WIDTH$}"), label_style),
        Span::raw(" "),
    ];
    spans.extend(make_bar(bar_width));
    spans.push(Span::raw(" "));
    spans.push(Span::styled(
        format!("{value:>BAR_VALUE_WIDTH$}"),
        theme.muted(),
    ));
    Line::from(trim_spans_to_width(spans, width))
}

/// Space after the percentage: a separator and five-cell age cluster at L2.
/// A gap with a cache keeps it below L2 because its stats line is hidden.
pub(super) fn gauge_age_width(ctx: &RowCtx<'_>, row: &SidebarRow) -> usize {
    if ctx.tier == Tier::L2
        || (row
            .as_agent()
            .is_some_and(|agent| agent.compacted_unmeasured)
            && !matches!(cache_age(ctx, row), CacheAge::NoCache))
    {
        6
    } else {
        0
    }
}

/// The context meter — the resting card's one bar. A context glyph on the left,
/// the **percent used** on the right, the bar between. A compaction-scaled track
/// ends in a wall, paired with the identity line's point/capacity label; fallback
/// cards keep an open track and the published capacity alone, falling back to
/// the usable window. The fill amount and its calm-blue → continuous OKLab
/// warn/caution/alarm severity ([`row_severity`], bands from
/// `[theme.display.context_meter]`) come from the selected scale's percentage
/// and the absolute tokens. Fill geometry is log-scaled by default, with curve
/// strength scaling from linear at denominators up to 256k to the full curve
/// at 1M, so large-window working ranges stay visible; the displayed percentage
/// remains unwarped. When the statusline reports the per-message token
/// breakdown, every severity splits the fill into cache-read / cache-write /
/// fresh-input segments while the prompt cache is warm. An expired cache draws
/// one flat run in the fixed expired-cache tone. Components below 0.5% of the
/// filled bar fold into the lead run; each remaining accent starts with a
/// gap-fronted `╺` cap, and the segmented fill ends flush at a whole cell. The
/// cache-read run carries severity when present; `▣` follows the fill's tone
/// while the `▤` stats head always keeps severity. The value prefers a
/// precise fraction over the integer gauge and always shows one decimal
/// (`78.2%`, `1.0%`), `<0.1%` for a positive fraction under a tenth. Only an
/// exactly empty drawn fraction reads the hollow `▢`; any usage fills it to
/// `▣`. A completed compaction keeps its own glyph until the first real
/// reading. A provider estimate fills the track flat in its ordinary tone from
/// its own fraction with a percentage; without one, the glyph is healthy green
/// and the empty track stays muted, without a percentage.
///
/// The age slot follows [`gauge_age_width`], shared with the message marks.
/// Below L2 the stats line pins the age instead, except in a compaction gap
/// with a cache, whose meter keeps the cluster at every width.
/// The age appears from five minutes quiet, filling over an hour
/// ([`hour_age_glyph`]) and staying full past it. Its continuous tone is muted
/// until half the known TTL, or the last ten minutes if earlier, and never
/// before the last hour ([`CACHE_WARNING_MAX_SECS`]), then warn through caution
/// to alarm at the ceiling. Past the ceiling it wears the fixed expired-cache
/// tone, while its age face keeps the hour scale. An assumed clock (an agent
/// with no resolved lifetime) stays muted without a countdown until its
/// ceiling, then wears the expired tone and cache line; cards without a clock
/// stay muted at every age. A hollow meter or compaction since the last prompt
/// means no cache: no pin, cache line, or expired tone, even during a keep-warm
/// hold. Other held caches keep the steady held tone ([`cache_age_pin`]).
/// Finished cards follow the same ramp. The clock reads the agent's own cache
/// clock ([`SidebarRow::idle_since`]), not child-folded activity: a parent
/// waiting on children makes no model call, so its cache keeps cooling.
///
/// A `closing` card's bar is the bare track across the whole bar, never the
/// pixel image, a fill, or the wall, while its glyph, value, and age stay; the
/// card's closing repaint gives it the closing tone.
pub(super) fn gauge_line(
    ctx: &RowCtx<'_>,
    row: &SidebarRow,
    closing: bool,
    meter_pixels: Option<&mut MeterPixels>,
) -> Line<'static> {
    let theme = ctx.theme;
    let bands = ctx.bands;
    let width = content_width(ctx.width);
    let compacted_unmeasured = row
        .as_agent()
        .is_some_and(|agent| agent.compacted_unmeasured);
    let meter = row.context_meter(bands.scale);
    let wall = meter
        .compact_at
        .map(|_| theme.component(Component::CompactionPoint));
    let percent = meter.percent;
    let compacted_empty = compacted_unmeasured && percent.is_none();
    let percent = percent.unwrap_or(0);
    let precise = meter.precise_percent;
    let estimate = meter.estimated_percent;
    let value = if compacted_empty {
        String::new()
    } else {
        pct_label(precise.or(estimate), percent)
    };
    let drawn = precise.or(estimate).unwrap_or_else(|| f64::from(percent));
    let fill = if bands.log_scale {
        log_scaled_fill(drawn, meter.compact_at.or(meter.window))
    } else {
        drawn
    };
    let severity = row_severity(row, bands);
    // While warm, one health amount drives the row's `▣` glyph and `▤` line. When present,
    // the cache-read segment carries that same tone; without cache reads the bar
    // keeps the flat cache-write and fresh-input composition tones.
    let amount = severity_heat_amount(severity, percent, row.context_used_tokens(), bands);
    let color = theme.heat_tone(amount);
    let age = cache_age(ctx, row);
    let (bar_color, segments) = if compacted_empty {
        (theme.component(Component::ContextCompacted), None)
    } else if age.expired(ctx.now) {
        (theme.component(Component::CacheExpired), None)
    } else if compacted_unmeasured {
        (color, None)
    } else {
        (color, gauge_segments(theme, row, color))
    };
    let glyph = if compacted_unmeasured {
        theme.glyph(GlyphRole::MeterCompacted)
    } else if empty_context_meter(row, bands) {
        theme.glyph(GlyphRole::MeterContextEmpty)
    } else {
        theme.glyph(GlyphRole::MeterContextFull)
    };
    let glyph_color = if compacted_empty {
        theme.heat_tone(0.0)
    } else {
        bar_color
    };
    let age_width = gauge_age_width(ctx, row);
    let segments = segments
        .as_ref()
        .map(|segments| &segments[..])
        .unwrap_or(&[]);
    let mut line = bar_row(
        theme,
        glyph,
        theme.style(glyph_color, Modifier::empty()),
        &value,
        |bar_width| {
            if closing {
                return vec![Span::styled(
                    theme.glyph(GlyphRole::MeterBarTrack).repeat(bar_width),
                    theme.faint(),
                )];
            }
            if (!compacted_empty || wall.is_some())
                && let Some(pixels) = meter_pixels
                && let Some(spans) = pixel_gauge_spans(
                    theme,
                    (!compacted_empty).then_some(fill),
                    bar_color,
                    segments,
                    bar_width,
                    pixels,
                    wall,
                )
            {
                return spans;
            }
            let track_width = bar_width.saturating_sub(if wall.is_some() {
                text_width(theme.glyph(GlyphRole::MeterCompactionWall))
            } else {
                0
            });
            let mut spans = if compacted_empty {
                vec![Span::styled(
                    theme.glyph(GlyphRole::MeterBarTrack).repeat(track_width),
                    theme.style(bar_color, Modifier::empty()),
                )]
            } else {
                context_gauge_spans(theme, bar_color, segments, fill, track_width)
            };
            if let Some(wall) = wall {
                spans.push(Span::styled(
                    theme.glyph(GlyphRole::MeterCompactionWall).to_owned(),
                    theme.style(wall, Modifier::DIM),
                ));
            }
            spans
        },
        width.saturating_sub(age_width),
    );
    if age_width != 0 {
        line.spans.push(Span::raw(" "));
        line.spans
            .push(cache_age_pin(ctx, row).unwrap_or_else(|| Span::raw("     ")));
    }
    line
}

/// Window below which the drawn fill stays linear.
const LOG_SCALE_LINEAR_FLOOR_TOKENS: f64 = 256_000.0;
/// Window at which the curve reaches full strength ([`LOG_SCALE_MAX_K`]).
const LOG_SCALE_FULL_CURVE_TOKENS: f64 = 1_000_000.0;
/// Log-curve strength ceiling (`ln(1 + K·f) / ln(1 + K)` at a 1M window).
const LOG_SCALE_MAX_K: f64 = 4.0;

/// Scale the drawn fill's log-curve strength with the meter's denominator.
fn log_scaled_fill(pct: f64, window: Option<u64>) -> f64 {
    let Some(window) = window else { return pct };
    let ramp = ((window as f64 - LOG_SCALE_LINEAR_FLOOR_TOKENS)
        / (LOG_SCALE_FULL_CURVE_TOKENS - LOG_SCALE_LINEAR_FLOOR_TOKENS))
        .clamp(0.0, 1.0);
    let k = LOG_SCALE_MAX_K * ramp;
    if k == 0.0 {
        // The k→0 limit is the identity; evaluating it directly produces 0/0.
        return pct;
    }
    let fraction = (pct / 100.0).clamp(0.0, 1.0);
    100.0 * (1.0 + k * fraction).ln() / (1.0 + k).ln()
}

fn pixel_gauge_spans(
    theme: &Theme,
    fill_pct: Option<f64>,
    health: Color,
    segments: &[(u64, Color)],
    width: usize,
    pixels: &mut MeterPixels,
    wall: Option<Color>,
) -> Option<Vec<Span<'static>>> {
    if !placeholder_columns_supported(width) {
        return None;
    }
    let health = theme.pixel_rgb(health)?;
    let track = if fill_pct.is_none() {
        health
    } else {
        theme.pixel_rgb(theme.faint().fg?)?
    };
    let wall = match wall {
        Some(wall) => Some(theme.pixel_rgb(wall)?),
        None => None,
    };
    let segments = segments
        .iter()
        .filter(|(weight, _)| *weight > 0)
        .map(|(weight, color)| Some((*weight, theme.pixel_rgb(*color)?)))
        .collect::<Option<Vec<_>>>()?;
    let width_cells = u16::try_from(width).ok()?;
    let image_id = pixels.intern(MeterRaster::new(
        width_cells,
        (fill_pct.unwrap_or(0.0) / 100.0).clamp(0.0, 1.0),
        health,
        segments,
        track,
        wall,
    ))?;
    let style = Style::default().fg(image_id_color(image_id));
    Some(
        (0..width_cells)
            .map(|col| Span::styled(placeholder_cluster(0, col), style))
            .collect(),
    )
}

/// The row's severity verdict: the tier the producer classified and stamped
/// ([`SidebarRow::context_severity`]) when present, else classified locally
/// from the same inputs and bands — the fallback for a snapshot produced
/// before the stamp (an older producer mid-upgrade). Either way it is
/// [`ContextSeverity::classify`]'s verdict, never a renderer-private ramp.
pub(super) fn row_severity(row: &SidebarRow, bands: &ContextMeterConfig) -> ContextSeverity {
    row.as_agent()
        .and_then(|agent| agent.context_severity)
        .unwrap_or_else(|| {
            ContextSeverity::classify(
                row.context_meter(bands.scale).percent.unwrap_or(0),
                row.context_used_tokens(),
                bands,
            )
        })
}

fn row_severity_color(
    theme: &Theme,
    row: &SidebarRow,
    bands: &ContextMeterConfig,
    severity: ContextSeverity,
) -> Color {
    severity_heat_color(
        theme,
        severity,
        row.context_meter(bands.scale).percent.unwrap_or(0),
        row.context_used_tokens(),
        bands,
    )
}

/// The context bar's color segments, when the per-message breakdown is known,
/// left to right: cache reads (the row health tone), cache writes
/// (compaction/delegation violet), fresh `input` (the expense vermilion). The
/// flat composition tones match the context line's markers, so the line legends
/// the bar by construction. The composition is the latest call's
/// [`SidebarRow::call_split`]; `None` when it is unknown or empty (a fresh
/// session, or a post-compaction reading with no split), so a measured bar
/// falls back to a single-color ramp.
pub(super) fn gauge_segments(
    theme: &Theme,
    row: &SidebarRow,
    health: Color,
) -> Option<[(u64, Color); 3]> {
    let split = row.call_split()?;
    (split.filled() > 0).then_some([
        (split.cache_read, health),
        (split.cache_write, theme.component(Component::CacheWrite)),
        (split.fresh_input, theme.component(Component::Input)),
    ])
}

/// What the card's prompt-cache clock says at the snapshot time.
enum CacheAge {
    /// A hollow meter or compaction since the last prompt, even while held.
    NoCache,
    /// A keep-warm horizon holds the phase, not the age origin.
    Held,
    /// Count from the displayed idle origin (`SidebarRow::idle_since`); a card
    /// without a clock (`ceiling: None`) stays [`CachePhase::Unknown`].
    Aging {
        since: jiff::Timestamp,
        ceiling: Option<i64>,
    },
    /// Assumed ceiling for an agent with no resolved lifetime: stays
    /// [`CachePhase::Unknown`] until `ceiling`, then [`CachePhase::Expired`],
    /// with no closing band, hold, or countdown.
    Assumed {
        since: jiff::Timestamp,
        ceiling: i64,
    },
}

/// The earliest the cache warning starts before expiry. A long lifetime (a
/// 12-hour Codex cache) would otherwise warn from half of it, hours before
/// anything needs doing, so the countdown line never reads past `60m`.
const CACHE_WARNING_MAX_SECS: i64 = 3_600;

#[derive(Clone, Copy, Debug, PartialEq)]
enum CachePhase {
    NoCache,
    Held,
    Unknown,
    Calm,
    Closing { remaining: i64, amount: f32 },
    Expired,
}

/// Cold at `since + ceiling` exactly, the instant keep-warm's hold calls cold.
fn past_ceiling(since: jiff::Timestamp, ceiling: i64, now: jiff::Timestamp) -> bool {
    now.duration_since(since).as_millis() >= i128::from(ceiling) * 1000
}

impl CacheAge {
    fn phase(&self, now: jiff::Timestamp) -> CachePhase {
        let (since, ceiling) = match *self {
            Self::NoCache => return CachePhase::NoCache,
            Self::Held => return CachePhase::Held,
            Self::Assumed { since, ceiling } => {
                return if past_ceiling(since, ceiling, now) {
                    CachePhase::Expired
                } else {
                    CachePhase::Unknown
                };
            }
            Self::Aging { since, ceiling } => (since, ceiling),
        };
        let Some(ceiling) = ceiling else {
            return CachePhase::Unknown;
        };
        if past_ceiling(since, ceiling, now) {
            return CachePhase::Expired;
        }
        let age = age_secs(since, now);
        let band = (ceiling / 2)
            .max(ceiling.min(600))
            .min(CACHE_WARNING_MAX_SECS);
        let band_start = ceiling - band;
        if age <= band_start {
            return CachePhase::Calm;
        }
        CachePhase::Closing {
            remaining: ceiling - age,
            amount: (age - band_start) as f32 / band as f32,
        }
    }
    /// Past a known or assumed ceiling, never held or without a clock.
    fn expired(&self, now: jiff::Timestamp) -> bool {
        self.phase(now) == CachePhase::Expired
    }
}

impl CachePhase {
    fn style(self, theme: &Theme) -> Style {
        match self {
            Self::Held => theme.good(Modifier::empty()),
            Self::Closing { amount, .. } => {
                theme.style(theme.warm_heat_tone(amount), Modifier::empty())
            }
            Self::Expired => {
                theme.style(theme.component(Component::CacheExpired), Modifier::empty())
            }
            Self::NoCache | Self::Unknown | Self::Calm => theme.muted(),
        }
    }
}

fn empty_context_meter(row: &SidebarRow, bands: &ContextMeterConfig) -> bool {
    if row.as_agent().is_some_and(|card| card.compacted_unmeasured) {
        return false;
    }
    let meter = row.context_meter(bands.scale);
    meter
        .precise_percent
        .or(meter.estimated_percent)
        .unwrap_or_else(|| f64::from(meter.percent.unwrap_or(0)))
        == 0.0
}

fn cache_age(ctx: &RowCtx<'_>, row: &SidebarRow) -> CacheAge {
    let agent = row.as_agent();
    if agent.is_some_and(|agent| agent.compacted_since_prompt)
        || empty_context_meter(row, ctx.bands)
    {
        return CacheAge::NoCache;
    }
    let cache = agent.and_then(|agent| agent.cache);
    if let Some(clock) = cache {
        if clock.assumed {
            return CacheAge::Assumed {
                since: row.idle_since(),
                ceiling: i64::from(clock.ceiling_secs),
            };
        }
        if clock.warm_until.is_some_and(|until| ctx.now < until) {
            return CacheAge::Held;
        }
    }
    CacheAge::Aging {
        since: row.idle_since(),
        ceiling: cache.map(|clock| i64::from(clock.ceiling_secs)),
    }
}

/// The cache-clock tone every card age wears, muted when the card has no cache.
pub(super) fn cache_age_style(ctx: &RowCtx<'_>, row: &SidebarRow) -> Style {
    cache_age(ctx, row).phase(ctx.now).style(ctx.theme)
}

/// The card's cache-age pin fills over the first hour of its label's age
/// and stays full past it, never ringed. Held or not, the pin counts from own
/// activity or the last cache request. A hold stays steady `good`; otherwise
/// tone follows the known TTL: muted until its warning band, then warn through
/// caution to alarm. An assumed clock stays muted until its ceiling with no
/// warning band, then wears the expired tone; cards without a clock stay muted.
/// Expired caches wear the meter's expired tone. No-cache cards have no pin,
/// even held.
fn cache_age_pin(ctx: &RowCtx<'_>, row: &SidebarRow) -> Option<Span<'static>> {
    let theme = ctx.theme;
    let now = ctx.now;
    let phase = cache_age(ctx, row).phase(now);
    if phase == CachePhase::NoCache {
        return None;
    }
    let style = phase.style(theme);
    let since = row.idle_since();
    let label = activity_short(since, now)?;
    let glyph = hour_age_glyph(theme, age_secs(since, now));
    Some(Span::styled(format!("{glyph} {label:>3}"), style))
}

/// Whole seconds left, rounded up, in the last minute of a cache whose clock is the
/// provider's own record of the request; `None` on an estimated clock, which keeps minutes.
fn recorded_seconds_left(ctx: &RowCtx<'_>, row: &SidebarRow) -> Option<i64> {
    let clock = row.as_agent()?.cache.filter(|clock| clock.recorded)?;
    let cold_at = clock
        .last_request_at?
        .checked_add(jiff::SignedDuration::from_secs(i64::from(
            clock.ceiling_secs,
        )))
        .ok()?;
    let left_ms = i64::try_from(cold_at.duration_since(ctx.now).as_millis()).ok()?;
    (0 < left_ms && left_ms < 60_000).then(|| (left_ms + 999) / 1000)
}

/// Cache expiry guidance follows the template's stats, including held cards,
/// but stays hidden on no-cache cards, even during a keep-warm hold. A
/// recorded clock counts its last minute in seconds, held or not.
pub(super) fn cache_line(ctx: &RowCtx<'_>, row: &SidebarRow) -> Option<Line<'static>> {
    let theme = ctx.theme;
    let wide = ctx.tier == Tier::L2;
    let phase = cache_age(ctx, row).phase(ctx.now);
    let mut spans = vec![Span::raw("  ")];
    let seconds = matches!(phase, CachePhase::Closing { .. } | CachePhase::Held)
        .then(|| recorded_seconds_left(ctx, row))
        .flatten();
    let left = match (seconds, phase) {
        (Some(seconds), _) => Some(format!("{seconds}s")),
        (None, CachePhase::Closing { remaining, .. }) => {
            Some(format!("{}m", ((remaining + 59) / 60).max(1)))
        }
        _ => None,
    };
    match phase {
        CachePhase::Closing { .. } | CachePhase::Held => {
            let left = left?;
            let subject = if wide { "cache expires" } else { "expires" };
            spans.push(Span::styled(
                format!(
                    "{} {subject} in {left}",
                    theme.glyph(GlyphRole::CardWaitTimer)
                ),
                phase.style(theme),
            ));
        }
        CachePhase::Expired => {
            let subject = if wide { "cache expired" } else { "expired" };
            spans.push(Span::styled(
                format!("{} {subject}", theme.glyph(GlyphRole::ClockOver)),
                phase.style(theme),
            ));
            if let Some(cost) = row
                .as_agent()
                .and_then(|card| card.cache)
                .and_then(|cache| cache.rewarm_cost_usd)
                .and_then(crate::theme::fmt::dollars_estimate)
            {
                spans.push(Span::styled(value_seam(theme), theme.muted()));
                let suffix = if wide { " to re-warm" } else { "" };
                spans.push(Span::styled(
                    format!(
                        "{} {cost}{suffix}",
                        theme.glyph(GlyphRole::TokensCacheWrite)
                    ),
                    theme.style(theme.component(Component::CacheWrite), Modifier::empty()),
                ));
            }
        }
        _ => return None,
    }
    Some(Line::from(trim_spans_to_width(
        spans,
        content_width(ctx.width),
    )))
}

/// The selected or held card's stats line, also shown on every engaged card
/// under expanded density. Current-window
/// truth retains the `▤` form: `▤` is
/// `input + cache_write + cache_read` of the latest API call — exactly the
/// numerator the `▣` meter scales — so the bar's percent and this absolute
/// figure read as one measurement. The `▤` head always wears the row severity
/// tone, matching the bar when it has a cache-read run and keeping severity
/// visible beside a reads-absent composition. A `·` seam separates the headline
/// from the latest call's composition, ordered by how the window filled: `◌`
/// read back from cache, `◍` newly written to it, `↘` fresh input, `↗` output
/// generated (which joins the window next turn) — each marker in its
/// bar-segment color, so the line doubles as the bar's legend. The `◇` totals
/// stay the cockpit / fleet-store / subagent vocabulary. An authoritative
/// occupancy scalar with no matching composition renders as a bare `▤` total
/// and flat meter. When no current-window occupancy is available but the
/// provider exposes cumulative session counters, the line instead uses that
/// shared `◇ ↘ ↗ ◌` grammar without implying occupancy. The composition is
/// the latest call's [`SidebarRow::call_split`] from the joined reading, drawn
/// beside the row's occupancy; it wins over cumulative `◇` session totals.
/// Falls back to the bare `▤` rollup total when no categorized source exists,
/// using zero before the first token measurement. At L2 the age rides the
/// meter; below L2 the meter has no room for it, so this line pins it right.
pub(super) fn context_tokens_line(row_ctx: &RowCtx<'_>, row: &SidebarRow) -> Line<'static> {
    let theme = row_ctx.theme;
    let bands = row_ctx.bands;
    let width = content_width(row_ctx.width);
    // The `▤` head carries row severity, matching a cache-read run when present
    // and retaining urgency beside a reads-absent composition. A row with no
    // gauge percent folds to 0 and lets the token overlay alone speak.
    let severity = row_severity_color(theme, row, bands, row_severity(row, bands));
    let mut left = vec![Span::raw("  ")];
    if let Some(split) = row.call_split() {
        left.extend(context_breakdown_spans(
            theme,
            severity,
            row.context_used_tokens().unwrap_or_else(|| split.filled()),
            split.cache_read,
            split.cache_write,
            split.fresh_input,
            split.output,
            compact_count,
        ));
    } else if let Some(total) = ctx(row)
        .and_then(|context| context.tokens.as_ref())
        .and_then(|tokens| tokens.current_context_tokens)
    {
        left.extend(context_total_spans(theme, severity, total, compact_count));
    } else if let Some(usage) = ctx(row)
        .and_then(|context| context.tokens.as_ref())
        .and_then(|tokens| tokens.session_usage.as_ref())
    {
        left.extend(token_breakdown_spans(
            theme,
            usage.displayed_total_tokens(),
            usage.displayed_input_tokens(),
            usage.displayed_output_tokens(),
            usage.cache_read_tokens(),
            compact_count,
            TokenDetail::Full,
            &TokenColumns::default(),
        ));
    } else {
        let total = row
            .context_used_tokens()
            .or_else(|| row.as_agent().and_then(|agent| agent.usage.total_tokens))
            .unwrap_or(0);
        left.extend(context_total_spans(theme, severity, total, compact_count));
    }
    if let Some(percent) = ctx(row)
        .and_then(|context| context.tokens.as_ref())
        .and_then(|tokens| tokens.session_usage.as_ref())
        .and_then(crate::agents::AgentSessionUsage::cache_hit_percent)
    {
        let style = match CacheHealth::classify(percent) {
            CacheHealth::Good => theme.good(Modifier::empty()),
            CacheHealth::Caution => theme.warn(Modifier::empty()),
            CacheHealth::Alarm => theme.alarm(Modifier::empty()),
        };
        left.push(Span::styled(value_seam(theme), theme.muted()));
        left.push(Span::styled(format!("{percent}%"), style));
    }
    left.extend(context_compaction_spans(
        theme,
        row.as_agent().map_or(0, |agent| agent.compaction_count),
    ));
    left.extend(context_tool_repeat_spans(
        theme,
        row.status().unwrap_or(AgentStatus::Idle),
        row.as_agent().and_then(|agent| agent.tool_repeat.as_ref()),
        row_ctx.tool_repeat_warn_after,
    ));
    if row_ctx.tier == Tier::L2 {
        return Line::from(trim_spans_to_width(left, width));
    }
    let age = cache_age_pin(row_ctx, row).into_iter().collect::<Vec<_>>();
    pin_right(left, age, width)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn cache_phase_owns_the_expiry_band_and_expires_at_the_ttl() {
        let now = jiff::Timestamp::from_second(10000).unwrap();
        let phase = |age, ceiling| {
            CacheAge::Aging {
                since: now - std::time::Duration::from_secs(age),
                ceiling,
            }
            .phase(now)
        };
        for (ceiling, start) in [
            (43_200_u64, 39_600_u64),
            (7_200, 3_600),
            (3600, 1800),
            (1800, 900),
            (300, 0),
        ] {
            let band = ceiling - start;
            assert_eq!(
                phase(start.saturating_sub(1), Some(ceiling as i64)),
                CachePhase::Calm
            );
            assert_eq!(phase(start, Some(ceiling as i64)), CachePhase::Calm);
            assert_eq!(
                phase(start + 1, Some(ceiling as i64)),
                CachePhase::Closing {
                    remaining: (band - 1) as i64,
                    amount: 1.0 / band as f32
                }
            );
            if band > 1 {
                assert_eq!(
                    phase(ceiling - 1, Some(ceiling as i64)),
                    CachePhase::Closing {
                        remaining: 1,
                        amount: (band - 1) as f32 / band as f32
                    }
                );
            }
            // Half a second before the TTL is still warm; the TTL itself is cold.
            let half_second_left = CacheAge::Aging {
                since: now - std::time::Duration::from_millis(ceiling * 1000 - 500),
                ceiling: Some(ceiling as i64),
            }
            .phase(now);
            assert!(
                matches!(half_second_left, CachePhase::Closing { remaining: 1, .. }),
                "{half_second_left:?}"
            );
            assert_eq!(phase(ceiling, Some(ceiling as i64)), CachePhase::Expired);
            assert_eq!(
                phase(ceiling + 1, Some(ceiling as i64)),
                CachePhase::Expired
            );
        }
        assert_eq!(phase(0, Some(0)), CachePhase::Expired);
        assert_eq!(phase(1, Some(0)), CachePhase::Expired);
        for age in [0, 300, 1800, 10000] {
            assert_eq!(phase(age, None), CachePhase::Unknown);
        }
        assert_eq!(CacheAge::Held.phase(now), CachePhase::Held);
        let no_cache = CacheAge::NoCache;
        assert_eq!(no_cache.phase(now), CachePhase::NoCache);
        assert!(!no_cache.expired(now));
        assert_eq!(
            no_cache.phase(now).style(&Theme::fixed(false)),
            Theme::fixed(false).muted()
        );
    }

    #[test]
    fn assumed_cache_phase_stays_unknown_until_ceiling_then_expires() {
        let now = jiff::Timestamp::from_second(10_000).unwrap();
        let phase = |age_ms: u64, ceiling: i64| {
            CacheAge::Assumed {
                since: now - std::time::Duration::from_millis(age_ms),
                ceiling,
            }
            .phase(now)
        };
        // Including well inside what would be the closing band and half a second before expiry.
        for age_ms in [0, 300_000, 1_800_000, 2_700_000, 3_599_000, 3_599_500] {
            assert_eq!(
                phase(age_ms, 3_600),
                CachePhase::Unknown,
                "assumed clock at {age_ms}ms stays Unknown"
            );
        }
        assert_eq!(phase(3_600_000, 3_600), CachePhase::Expired);
        assert_eq!(phase(3_601_000, 3_600), CachePhase::Expired);
        assert_eq!(phase(0, 0), CachePhase::Expired);
    }

    #[test]
    fn closing_cache_style_uses_the_full_warm_ramp() {
        let theme = Theme::fixed(false);
        for amount in [0.0, 0.5, 1.0] {
            assert_eq!(
                CachePhase::Closing {
                    remaining: 0,
                    amount,
                }
                .style(&theme)
                .fg,
                Some(theme.warm_heat_tone(amount)),
                "closing cache at {amount} of its warning band"
            );
        }
    }

    #[test]
    fn card_projection_model_prefers_id_over_friendly_name() {
        let now = jiff::Timestamp::UNIX_EPOCH;
        let mut state = crate::testkit::agent_state("claude", "model", now);
        state.model = Some("claude-opus-5".into());
        state.pane = Some(crate::pane::PaneRef::from_id(
            crate::ids::PaneId::from_parts(crate::MuxName::Tmux, "%1"),
        ));
        let mut context = AgentContext::new("claude", now);
        context.model_id = state.model.clone();
        context.model_display_name = Some("Opus".into());
        state.context = Some(context);
        let project = |state: &crate::agents::AgentState| {
            let snapshot = crate::store::snapshot::SidebarSnapshot::build_with_agents(
                crate::WorkspaceId::from_project_root(std::path::Path::new("/repo")),
                vec![state.clone()],
                now,
            )
            .with_live_panes(
                vec![crate::pane::PaneRef {
                    command: Some("claude".to_owned()),
                    ..state.pane.clone().unwrap()
                }],
                None,
            );
            display_model(snapshot.rows().next().unwrap()).map(|model| model.full())
        };
        assert_eq!(project(&state).as_deref(), Some("Opus 5"));
        state.context.as_mut().unwrap().model_id = None;
        assert_eq!(project(&state).as_deref(), Some("Opus 5"));
        state.model = None;
        assert_eq!(project(&state).as_deref(), Some("Opus"));
    }

    fn assert_close(actual: f64, expected: f64) {
        assert!(
            (actual - expected).abs() <= 0.1,
            "expected {expected:.1}, got {actual:.3}"
        );
    }

    #[test]
    fn log_scaled_fill_at_one_million_preserves_bounds_and_known_points() {
        assert_close(log_scaled_fill(0.0, Some(1_000_000)), 0.0);
        assert_close(log_scaled_fill(10.0, Some(1_000_000)), 20.9);
        assert_close(log_scaled_fill(40.0, Some(1_000_000)), 59.4);
        assert_close(log_scaled_fill(80.0, Some(1_000_000)), 89.2);
        assert_close(log_scaled_fill(100.0, Some(1_000_000)), 100.0);
    }

    #[test]
    fn log_scaled_fill_is_linear_for_small_or_unknown_windows() {
        for window in [None, Some(200_000), Some(256_000)] {
            assert_eq!(log_scaled_fill(40.0, window), 40.0);
        }
    }

    #[test]
    fn log_scaled_fill_is_monotonic_in_fill() {
        for pct in 0..100 {
            assert!(
                log_scaled_fill(f64::from(pct), Some(1_000_000))
                    < log_scaled_fill(f64::from(pct + 1), Some(1_000_000))
            );
        }
    }

    #[test]
    fn log_scaled_fill_is_monotonic_in_window() {
        let fills = [256_000, 384_000, 512_000, 1_000_000]
            .map(|window| log_scaled_fill(40.0, Some(window)));

        assert!(fills.windows(2).all(|pair| pair[0] <= pair[1]));
        assert!(fills[0] < fills[1]);
        assert!(fills[1] < fills[3]);
    }
}
