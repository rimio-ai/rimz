use super::*;

/// The agent handle's spans under the row's card emphasis, sharing the unread
/// treatment with the lead glyph and description so the three move as one group:
/// names wear the provider brand color. An unread row carries the chosen
/// effect as one styled span for blink/bright or one span per character for the
/// flowing shimmer.
pub(super) fn attention_name_spans(
    theme: &Theme,
    display: &str,
    kind: &str,
    attention: CardAttention,
) -> Vec<Span<'static>> {
    let color = Some(theme.provider_brand_tone(kind));
    let text = ellipsize(display, NAME_MAX);
    match attention.emphasis {
        CardEmphasis::Blink => unread_run_spans(theme, color, attention.anim, &text),
        _ => vec![Span::styled(
            text,
            emphasize(theme, color, attention.emphasis, attention.anim),
        )],
    }
}

pub(super) fn identity_line(
    row_ctx: &RowCtx<'_>,
    row: &SidebarRow,
    attention: CardAttention,
    cost_usd: Option<f64>,
    show_marks: bool,
) -> Line<'static> {
    if row.is_process() {
        return process_row_line(row_ctx, row);
    }

    let status = row.status().unwrap_or(AgentStatus::Idle);
    agent_identity_line(row_ctx, row, status, attention, cost_usd, show_marks)
}

pub(super) fn agent_lead_cell(
    theme: &Theme,
    row: &SidebarRow,
    attention: CardAttention,
    head_step: u64,
) -> Span<'static> {
    let role = if row.as_agent().is_some_and(|card| card.wake_error.is_some()) {
        AnimationRole::Failed
    } else {
        row.status_head()
    };
    Span::styled(
        role_glyph(theme, role, head_step),
        agent_lead_style_with_attention(theme, role, attention),
    )
}

/// Line 1 for an agent: the leading cell (the working fill or thinking head
/// while active; attention rows use the card emphasis), the agent name, an
/// optional steady `cool` hibernation badge (`card.hibernating`), then
/// the dim capability tokens (`· model · reasoning · window`), with
/// bold `$cost` (dollar green) pinned right —
/// counting up through the row's stepped [`CostRolls`] roll as a turn lands,
/// with the shared settle brighten.
/// The fast-mode bolt follows the model in bold amber, still at rest and
/// crackling only while running.
/// The context label pairs the compaction point and model capacity (`372k/1M`)
/// when the meter scales to native compaction, else shows the capacity (`872k`,
/// `1M`), falling back to the usable window when unpublished. The usable window
/// takes the context-sidecar reading first, then the row's carried/default
/// fallback. A paired label yields width after the other capabilities and
/// cost: point/capacity, point alone, then nothing, never cut.
/// It rides only non-idle cards; idle cards keep model and reasoning configuration but drop the
/// window until work starts.
/// The whole capability cluster rides behind a resolved model: with none named,
/// reasoning and window tokens drop too (a bare `272k` names nothing). Capability
/// tokens then degrade by width tier: L2 carries model + reasoning + window, L1
/// drops reasoning, L0 — and any model-less row — keeps just the name; cost always
/// pins right. A blocked `?`/`!`/`⏸` glyph holds its fixed status tone — yellow,
/// red, blue — with the unread attention effect, not age, drawing the eye to an
/// unanswered ask. A token (a badge, a mark) yields width before the handle does:
/// the handle draws exactly as on a plain card, and the token drops when it does
/// not fit beside it.
pub(super) fn agent_identity_line(
    row_ctx: &RowCtx<'_>,
    row: &SidebarRow,
    status: AgentStatus,
    attention: CardAttention,
    cost_usd: Option<f64>,
    show_marks: bool,
) -> Line<'static> {
    let theme = row_ctx.theme;
    let width = content_width(row_ctx.width);
    let mut right = cost_spans(row_ctx, row, cost_usd);

    // Left cluster: glyph + name + the capability tokens at the dim chrome —
    // metadata, a step under the soft stat figures — over `·` seams of the
    // same weight. The glyph holds its fixed status tone; the unread attention
    // effect supplies any motion. The display handle reads at normal weight in
    // the provider's brand color (or mid-gray chrome for kinds with no
    // registered definition); the bright slot is saved for the task below.
    let mut left: Vec<Span<'static>> = vec![
        agent_lead_cell(theme, row, attention, row_ctx.head_step),
        Span::raw(" "),
    ];
    left.extend(attention_name_spans(
        theme,
        row.display_name(),
        &row.name,
        attention,
    ));
    let admits_capabilities =
        attach_hibernating_badge_and_marks(row_ctx, row, &mut left, &mut right, width, show_marks);
    // The capability cluster is the model and its properties: effort or thinking
    // configures the model, and the window is the model's window. With no model resolved a
    // bare `xhigh`/`272k` names nothing, so the whole cluster rides behind a
    // known model — a model-less row reads like L0, just the handle.
    if admits_capabilities
        && row_ctx.tier != Tier::L0
        && let Some(model) = display_model(row)
    {
        // Child words drop from the right, whole words only, until the line
        // fits; the series word and the core stay, and `pin_right` cuts past that.
        let base_width = spans_width(&left);
        let mut children = model.children.len();
        let cluster = loop {
            let (cluster, fits) = identity_capability_spans(
                row_ctx, row, status, &model, children, base_width, &right, width,
            );
            if fits || children == 0 {
                break cluster;
            }
            children -= 1;
        };
        left.extend(cluster);
    } else if admits_capabilities
        && row_ctx.tier != Tier::L0
        && let Some(mode) = row.as_agent().and_then(AgentCard::live_permission_mode)
    {
        let (label, component) = live_permission_mode_mark(mode);
        let seam = value_seam(theme);
        let right_reserved = spans_width(&right) + usize::from(!right.is_empty());
        if spans_width(&left) + text_width(&seam) + text_width(label) + right_reserved <= width {
            left.push(Span::styled(seam, theme.muted()));
            left.push(Span::styled(
                label,
                theme.styled(component, Modifier::empty()),
            ));
        }
    }
    pin_right(left, right, width)
}

/// Append the hibernation badge after the handle when it fits beside the handle,
/// right-side cluster, and full message marks, then prepend any message marks
/// onto `right`. Returns `false` only when a hibernating card dropped its badge
/// for width, so lower-priority tail tokens yield ahead of the badge.
fn attach_hibernating_badge_and_marks(
    row_ctx: &RowCtx<'_>,
    row: &SidebarRow,
    left: &mut Vec<Span<'static>>,
    right: &mut Vec<Span<'static>>,
    width: usize,
    show_marks: bool,
) -> bool {
    let trailing_width = spans_width(right) + usize::from(!right.is_empty());
    let mut admits_tail = true;
    if row.as_agent().is_some_and(|card| card.hibernating) {
        let full_marks_width = if show_marks {
            full_message_marks_width(row_ctx, row)
        } else {
            0
        };
        let min_right = if full_marks_width > 0 {
            full_marks_width + trailing_width + 1
        } else {
            trailing_width
        };
        let glyph = row_ctx.theme.glyph(GlyphRole::CardHibernating);
        let badge_width = 1 + text_width(glyph);
        if spans_width(left) + badge_width + min_right <= width {
            left.push(Span::raw(" "));
            left.push(Span::styled(
                glyph.to_owned(),
                row_ctx
                    .theme
                    .styled(Component::CardHibernating, Modifier::empty()),
            ));
        } else {
            admits_tail = false;
        }
    }
    if show_marks {
        let budget = width.saturating_sub(spans_width(left) + trailing_width + 1);
        let mut marks = message_marks(row_ctx, row, budget, trailing_width);
        if !marks.is_empty() {
            if !right.is_empty() {
                marks.push(Span::raw(" "));
            }
            marks.extend(std::mem::take(right));
            *right = marks;
        }
    }
    admits_tail
}

/// Dimmed brand colour of the adapter declaring `series` as its home series,
/// or plain dim when no built-in adapter declares it.
pub(super) fn series_style(theme: &Theme, series: &str) -> Style {
    match home_series_owner(series) {
        Some(owner) => theme.style(theme.provider_brand_tone(owner), Modifier::DIM),
        None => theme.muted(),
    }
}

/// The text after the series word: the core and the first `children` child
/// words, led by a space when a series word precedes it.
pub(super) fn model_name_text(model: &RenderedModel, children: usize) -> String {
    let name = model.name(children);
    if model.series.is_some() && !name.is_empty() {
        format!(" {name}")
    } else {
        name
    }
}

#[expect(
    clippy::too_many_arguments,
    reason = "measuring with each count of child words shares the exact layout inputs"
)]
fn identity_capability_spans(
    row_ctx: &RowCtx<'_>,
    row: &SidebarRow,
    status: AgentStatus,
    model: &RenderedModel,
    children: usize,
    base_width: usize,
    right: &[Span<'static>],
    width: usize,
) -> (Vec<Span<'static>>, bool) {
    let theme = row_ctx.theme;
    let right_reserved = spans_width(right) + usize::from(!right.is_empty());
    let mut cluster: Vec<Span<'static>> = Vec::new();
    let mut fits_intact = true;

    cluster.push(Span::styled(value_seam(theme), theme.muted()));
    if let Some(series) = model.series.as_deref() {
        cluster.push(Span::styled(series.to_owned(), series_style(theme, series)));
    }
    let name = model_name_text(model, children);
    let bolt = theme.glyph(GlyphRole::CardFast);
    // An empty name fits a budget of zero, so the bolt shows at its exact fit.
    let model_budget = width
        .checked_sub(base_width + spans_width(&cluster) + right_reserved + 1 + text_width(bolt))
        .filter(|budget| *budget > 0 || name.is_empty());
    if row.as_agent().is_some_and(|agent| agent.fast)
        && let Some(model_budget) = model_budget
    {
        if text_width(&name) > model_budget {
            fits_intact = false;
        }
        cluster.push(Span::styled(ellipsize(&name, model_budget), theme.muted()));
        cluster.push(Span::styled(
            format!(" {bolt}"),
            fast_mode_style(row_ctx, row, status),
        ));
    } else {
        if row.as_agent().is_some_and(|agent| agent.fast) {
            fits_intact = false;
        }
        cluster.push(Span::styled(name, theme.muted()));
    }
    if row.as_agent().is_some_and(|card| card.tier_moved) {
        cluster.push(Span::styled(
            format!(" {}", theme.glyph(GlyphRole::CardTierMove)),
            theme.muted(),
        ));
    }
    let mode_mark = row
        .as_agent()
        .and_then(AgentCard::live_permission_mode)
        .map(live_permission_mode_mark);
    let mode_cost = mode_mark.map_or(0, |(label, _)| {
        text_width(&value_seam(theme)) + text_width(label)
    });
    if row_ctx.tier == Tier::L2
        && let Some(reasoning) = row.display_reasoning()
    {
        let seam = value_seam(theme);
        let available = width.saturating_sub(base_width + spans_width(&cluster) + right_reserved);
        let reasoning_cost = text_width(&seam) + text_width(reasoning);
        if mode_mark.is_none() || reasoning_cost + mode_cost <= available {
            cluster.push(Span::styled(seam, theme.muted()));
            cluster.push(Span::styled(reasoning.to_owned(), theme.muted()));
        } else {
            fits_intact = false;
        }
    }
    if let Some((label, component)) = mode_mark {
        let seam = value_seam(theme);
        let available = width.saturating_sub(base_width + spans_width(&cluster) + right_reserved);
        if mode_cost <= available {
            cluster.push(Span::styled(seam, theme.muted()));
            cluster.push(Span::styled(
                label,
                theme.styled(component, Modifier::empty()),
            ));
        } else {
            fits_intact = false;
        }
    }
    let meter = row.context_meter(row_ctx.bands.scale);
    if status != AgentStatus::Idle
        && let Some(window) = meter.window
    {
        if let Some(point) = meter.compact_at {
            let point = window_short(point);
            let window = format!("/{}", window_short(meter.capacity.unwrap_or(window)));
            let available = width.saturating_sub(
                base_width
                    + spans_width(&cluster)
                    + right_reserved
                    + text_width(&value_seam(theme)),
            );
            if text_width(&point) <= available {
                cluster.push(Span::styled(value_seam(theme), theme.muted()));
                let full = text_width(&point) + text_width(&window) <= available;
                if !full {
                    fits_intact = false;
                }
                cluster.push(Span::styled(
                    point,
                    theme.styled(Component::CompactionPoint, Modifier::DIM),
                ));
                if full {
                    cluster.push(Span::styled(window, theme.muted()));
                }
            } else {
                fits_intact = false;
            }
        } else {
            let capacity = meter.capacity.unwrap_or(window);
            cluster.push(Span::styled(value_seam(theme), theme.muted()));
            cluster.push(Span::styled(
                window_short(capacity),
                window_style(theme, capacity),
            ));
        }
    }
    if base_width + spans_width(&cluster) + right_reserved > width {
        fits_intact = false;
    }
    (cluster, fits_intact)
}

fn live_permission_mode_mark(mode: crate::agents::LivePermissionMode) -> (&'static str, Component) {
    use crate::agents::LivePermissionMode;
    match mode {
        LivePermissionMode::Plan => ("plan", Component::PermissionModePlan),
        LivePermissionMode::Ask => ("ask", Component::PermissionModeAsk),
        LivePermissionMode::AcceptEdits => ("edits", Component::PermissionModeAcceptEdits),
        LivePermissionMode::Auto => ("auto", Component::PermissionModeAuto),
        LivePermissionMode::Yolo => ("yolo", Component::PermissionModeYolo),
    }
}

/// One animation phase in this many flashes a running fast card's bolt.
const CRACKLE_ONE_IN: u64 = 8;
/// How far a flash lifts the bolt's tone toward white.
const CRACKLE_LIFT: f32 = 0.20;

fn fast_mode_style(row_ctx: &RowCtx<'_>, row: &SidebarRow, status: AgentStatus) -> Style {
    use std::hash::{DefaultHasher, Hash, Hasher};

    let theme = row_ctx.theme;
    let rest = theme.styled(Component::FastMode, Modifier::BOLD);
    if status != AgentStatus::Running {
        return rest;
    }
    let mut offset = DefaultHasher::new();
    row.id.hash(&mut offset);
    let mut spark = DefaultHasher::new();
    row_ctx
        .animation_phase
        .wrapping_add(offset.finish())
        .hash(&mut spark);
    if !spark.finish().is_multiple_of(CRACKLE_ONE_IN) {
        return rest;
    }
    theme.lifted(
        rest.fg,
        CRACKLE_LIFT,
        Modifier::BOLD,
        Modifier::BOLD | Modifier::UNDERLINED,
    )
}

fn cost_spans(row_ctx: &RowCtx<'_>, row: &SidebarRow, cost_usd: Option<f64>) -> Vec<Span<'static>> {
    let theme = row_ctx.theme;
    // Right cluster, built first so the left trims to whatever's left: the
    // resolved card cost, bold in dollar green: session-scoped while live and
    // seat-lifetime once its finished cohort collapses. The row's stepped roll
    // makes an increase tick up rather than jump. A cost that rounds to $0.00 is
    // omitted, not printed as zero (the filter reads the authoritative target,
    // never a mid-climb value).
    let mut right: Vec<Span<'static>> = Vec::new();
    if let Some(target) = cost_usd.filter(|usd| *usd >= 0.005) {
        let usd = row_ctx
            .cost_rolls
            .display(&row.id, target, row_ctx.money_ms, row_ctx.refresh_ms);
        let style = if row_ctx
            .cost_rolls
            .flashing(&row.id, row_ctx.money_ms, row_ctx.refresh_ms)
        {
            theme.value_flash()
        } else {
            theme.money_style(Modifier::BOLD)
        };
        right.push(Span::styled(dollars2(usd), style));
    }

    right
}

/// Cells a stale line reserves for its cost, so the age keeps one column across costs up
/// to `$99.99` and with none.
const STALE_COST_SLOT: usize = 6;

pub(super) fn stale_line(
    ctx: &RowCtx<'_>,
    row: &SidebarRow,
    attention: CardAttention,
    cost_usd: Option<f64>,
) -> Line<'static> {
    let theme = ctx.theme;
    let width = content_width(ctx.width);
    let age = crate::sidebar_pane::render::fmt::age_label(age_secs(row.idle_since(), ctx.now));
    let cost = cost_spans(ctx, row, cost_usd);
    let mut right = vec![
        // The pin supplies the other cell of the two-cell gap before the age.
        Span::raw(" "),
        Span::styled(age, cache_age_style(ctx, row)),
        Span::raw(" ".repeat(2 + STALE_COST_SLOT.saturating_sub(spans_width(&cost)))),
    ];
    right.extend(cost);
    let mut left = vec![
        agent_lead_cell(theme, row, attention, ctx.head_step),
        Span::raw(" "),
    ];
    left.extend(attention_name_spans(
        theme,
        row.display_name(),
        &row.name,
        attention,
    ));
    let admits_description =
        attach_hibernating_badge_and_marks(ctx, row, &mut left, &mut right, width, true);
    if admits_description {
        left.push(Span::styled(value_seam(theme), theme.muted()));
        let mut remaining = width.saturating_sub(spans_width(&left) + spans_width(&right) + 1);
        for mut span in description_spans(ctx, row, attention) {
            span.content = ellipsize(&span.content, remaining).into();
            remaining = remaining.saturating_sub(span.width());
            left.push(span);
        }
    }
    pin_right(left, right, width)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::config::{ThemeConfig, ThemeMode};

    fn normal_attention() -> CardAttention {
        CardAttention {
            emphasis: CardEmphasis::Normal,
            anim: None,
        }
    }

    fn truecolor_theme() -> Theme {
        Theme::fixed_for_theme(
            false,
            &ThemeConfig {
                mode: ThemeMode::Truecolor,
                ..ThemeConfig::default()
            },
        )
    }

    #[test]
    fn attention_name_keeps_kind_role_handle_in_full() {
        let theme = truecolor_theme();

        let spans = attention_name_spans(&theme, "claude-docsmith", "claude", normal_attention());

        assert_eq!(spans.len(), 1);
        assert_eq!(spans[0].content.as_ref(), "claude-docsmith");
    }

    #[test]
    fn attention_name_clips_long_profile_with_single_cell_ellipsis() {
        let theme = truecolor_theme();

        let spans = attention_name_spans(
            &theme,
            "opencode-docsmithery",
            "opencode",
            normal_attention(),
        );

        assert_eq!(spans.len(), 1);
        assert_eq!(spans[0].content.as_ref(), "opencode-docsmith…");
        assert_eq!(spans[0].width(), NAME_MAX);
    }

    #[test]
    fn attention_name_registered_kind_uses_descriptor_brand_without_provider_panel() {
        let theme = truecolor_theme();

        let spans = attention_name_spans(&theme, "claude", "claude", normal_attention());

        assert_eq!(spans.len(), 1);
        assert_eq!(spans[0].style.fg, Some(theme.clay()));
        assert_ne!(spans[0].style.fg, Some(Color::Indexed(244)));
    }

    #[test]
    fn attention_name_unregistered_kind_without_provider_panel_uses_unknown_brand() {
        let theme = truecolor_theme();

        let spans = attention_name_spans(&theme, "nope", "nope", normal_attention());

        assert_eq!(spans.len(), 1);
        assert_eq!(spans[0].style.fg, Some(Color::Indexed(244)));
    }

    #[test]
    fn attention_name_uses_override_without_provider_panel() {
        let mut theme_config = ThemeConfig {
            mode: ThemeMode::Truecolor,
            ..ThemeConfig::default()
        };
        theme_config.providers.insert(
            "claude".to_owned(),
            crate::config::ThemeProviderStyle {
                color: Some(crate::config::ThemeColor::Rgb(1, 2, 3)),
                ..Default::default()
            },
        );
        let theme = Theme::fixed_for_theme(false, &theme_config);
        let spans = attention_name_spans(&theme, "claude", "claude", normal_attention());
        assert_eq!(spans[0].style.fg, Some(Color::Rgb(1, 2, 3)));
    }
}
