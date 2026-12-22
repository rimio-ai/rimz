//! Unit tests for [`super`]: palette resolution, the gray/brand tone
//! ladder, depth-aware brand emission, and capability gating.

use super::*;
use crate::config::{DEFAULT_SCHEME, Semantic, ThemeColor, ThemeMode, nearest_xterm_index};

/// A theme at the config's own depth, with `NO_COLOR` off — the shape almost
/// every test wants.
fn themed(theme: ThemeConfig) -> Theme {
    Theme::fixed_for_theme(false, &theme)
}

fn truecolor_theme(theme: ThemeConfig) -> Theme {
    themed(ThemeConfig {
        mode: ThemeMode::Truecolor,
        ..theme
    })
}

fn truecolor_default() -> Theme {
    truecolor_theme(ThemeConfig::default())
}

fn indices(palette: Palette) -> [Tone; 13] {
    [
        palette.good,
        palette.warn,
        palette.caution,
        palette.alarm,
        palette.accent,
        palette.cool,
        palette.meta,
        palette.body,
        palette.muted,
        palette.faint,
        palette.rule,
        palette.selection,
        palette.selection_bg,
    ]
}

#[test]
fn default_const_matches_bundled_default() {
    let palette = Palette::resolve(
        &ThemeConfig {
            scheme: Some(DEFAULT_SCHEME.to_owned()),
            ..ThemeConfig::default()
        },
        ColorDepth::Truecolor,
    );
    let semantic = Semantic::DEFAULT;
    assert_eq!(
        indices(palette),
        [
            semantic.good,
            semantic.warn,
            semantic.caution,
            semantic.alarm,
            semantic.accent,
            semantic.cool,
            semantic.meta,
            semantic.body,
            semantic.muted,
            semantic.faint,
            semantic.rule,
            semantic.selection,
            semantic.selection_bg,
        ]
        .map(|(red, green, blue)| Tone::Rgb(red, green, blue)),
        "Semantic::DEFAULT must mirror the bundled `{DEFAULT_SCHEME}` tones"
    );
}

#[test]
fn default_indexed_palette_matches_expected_indices() {
    let palette = Palette::resolve(&ThemeConfig::default(), ColorDepth::Indexed);
    assert_eq!(
        indices(palette),
        [
            Tone::Indexed(149),
            Tone::Indexed(179),
            Tone::Indexed(215),
            Tone::Indexed(210),
            Tone::Indexed(117),
            Tone::Indexed(111),
            Tone::Indexed(141),
            Tone::Indexed(146),
            Tone::Indexed(102),
            Tone::Indexed(59),
            Tone::Indexed(239),
            Tone::Indexed(153),
            Tone::Indexed(235),
        ]
    );
}

#[test]
fn palette_overrides_map_semantic_colors_without_remapping_brand_indices() {
    let theme = themed(ThemeConfig {
        good: Some(ThemeColor::Indexed(34)),
        ..ThemeConfig::default()
    });
    assert_eq!(theme.good(Modifier::empty()).fg, Some(Color::Indexed(34)));
    assert_eq!(theme.alarm(Modifier::empty()).fg, Some(Color::Indexed(210)));
    assert_eq!(
        theme.heat_tone(2.0 / 3.0),
        Color::Indexed(215),
        "the untouched caution slot still anchors the ramp's third stop"
    );
    assert_eq!(
        theme.style(Color::Indexed(173), Modifier::empty()).fg,
        Some(Color::Indexed(173))
    );

    let theme = themed(ThemeConfig {
        caution: Some(ThemeColor::Indexed(214)),
        ..ThemeConfig::default()
    });
    assert_eq!(
        theme.heat_tone(2.0 / 3.0),
        Color::Indexed(214),
        "the caution override flows through the ramp's third stop"
    );
    assert_eq!(
        theme.warn(Modifier::empty()).fg,
        Some(Color::Indexed(179)),
        "warning stays separate from elevated caution"
    );
}

/// An override reaches both the flat accessor and the ramp stop it anchors, and
/// is emitted at the frame's depth: true RGB at truecolor, the nearest xterm
/// bucket on the cube. An explicit xterm index passes through untouched at
/// either depth.
#[test]
fn slot_overrides_follow_depth() {
    const SAGE: (u8, u8, u8) = (0xa3, 0xbe, 0x8c);
    const HOT_RED: (u8, u8, u8) = (0xff, 0x00, 0x00);

    for (color, truecolor_tone, indexed_tone) in [
        (
            ThemeColor::Rgb(SAGE.0, SAGE.1, SAGE.2),
            Color::Rgb(SAGE.0, SAGE.1, SAGE.2),
            Color::Indexed(nearest_xterm_index(SAGE.0, SAGE.1, SAGE.2)),
        ),
        (
            ThemeColor::Indexed(34),
            Color::Indexed(34),
            Color::Indexed(34),
        ),
    ] {
        let config = |mode| ThemeConfig {
            mode,
            good: Some(color),
            ..ThemeConfig::default()
        };
        assert_eq!(
            themed(config(ThemeMode::Truecolor))
                .good(Modifier::empty())
                .fg,
            Some(truecolor_tone),
            "{color:?} at truecolor"
        );
        assert_eq!(
            themed(config(ThemeMode::default()))
                .good(Modifier::empty())
                .fg,
            Some(indexed_tone),
            "{color:?} on the cube"
        );
    }

    // The ramp's `alarm` stop follows the same rule at its 1.0 end.
    for (mode, expected) in [
        (
            ThemeMode::Truecolor,
            Color::Rgb(HOT_RED.0, HOT_RED.1, HOT_RED.2),
        ),
        (
            ThemeMode::default(),
            Color::Indexed(nearest_xterm_index(HOT_RED.0, HOT_RED.1, HOT_RED.2)),
        ),
    ] {
        let theme = themed(ThemeConfig {
            mode,
            alarm: Some(ThemeColor::Rgb(HOT_RED.0, HOT_RED.1, HOT_RED.2)),
            ..ThemeConfig::default()
        });
        assert_eq!(theme.heat_tone(1.0), expected);
    }

    let indexed_alarm = themed(ThemeConfig {
        alarm: Some(ThemeColor::Indexed(196)),
        ..ThemeConfig::default()
    });
    assert_eq!(indexed_alarm.heat_tone(1.0), Color::Indexed(196));
}

#[test]
fn heat_tone_walks_good_to_alarm_across_stops() {
    let theme = Theme::fixed(false);
    // Four stops — good → warn → caution → alarm — at 0, ⅓, ⅔, 1; the
    // default scheme quantizes each tone to its xterm index. Endpoints clamp.
    let (good_r, good_g, good_b) = Semantic::DEFAULT.good;
    let good = Color::Indexed(nearest_xterm_index(good_r, good_g, good_b));
    assert_eq!(theme.heat_tone(-0.1), good);
    assert_eq!(theme.heat_tone(0.0), good);
    assert_eq!(theme.heat_tone(1.0 / 3.0), Color::Indexed(179));
    assert_eq!(theme.heat_tone(2.0 / 3.0), Color::Indexed(215));
    assert_eq!(theme.heat_tone(1.0), Color::Indexed(210));
    assert_eq!(theme.heat_tone(1.1), Color::Indexed(210));
}

#[test]
fn warm_heat_and_calm_tones_pin_indexed_and_truecolor_stops() {
    let indexed = Theme::fixed(false);
    assert_eq!(indexed.warm_heat_tone(-0.1), Color::Indexed(179));
    assert_eq!(indexed.warm_heat_tone(0.0), Color::Indexed(179));
    assert_eq!(indexed.warm_heat_tone(0.5), Color::Indexed(215));
    assert_eq!(indexed.warm_heat_tone(1.0), Color::Indexed(210));
    assert_eq!(indexed.warm_heat_tone(1.1), Color::Indexed(210));

    assert_eq!(indexed.calm_tone(0.0), Color::Indexed(146));
    assert_eq!(indexed.calm_tone(0.5), Color::Indexed(248));
    assert_eq!(indexed.calm_tone(1.0), Color::Indexed(149));

    let truecolor = truecolor_default();
    assert_eq!(truecolor.warm_heat_tone(0.5), Color::Rgb(250, 161, 79));
    assert_eq!(truecolor.calm_tone(0.5), Color::Rgb(158, 188, 161));
}

#[test]
fn breathe_emits_color_depth_fallbacks() {
    let trough = BreathSample::new(
        0,
        24.0,
        crate::sidebar_pane::render::animation::BREATH_DEEP_AMPLITUDE,
    );
    let shallow_peak = BreathSample::new(
        12,
        24.0,
        crate::sidebar_pane::render::animation::BREATH_SHALLOW_AMPLITUDE,
    );
    let peak = BreathSample::new(
        12,
        24.0,
        crate::sidebar_pane::render::animation::BREATH_DEEP_AMPLITUDE,
    );

    let truecolor = truecolor_default();
    let truecolor_trough = truecolor.breathe(Color::Indexed(179), trough);
    let truecolor_peak = truecolor.breathe(Color::Indexed(179), peak);
    assert!(matches!(truecolor_trough.fg, Some(Color::Rgb(..))));
    assert!(matches!(truecolor_peak.fg, Some(Color::Rgb(..))));
    assert_ne!(truecolor_trough.fg, truecolor_peak.fg);
    assert!(truecolor_peak.add_modifier.is_empty());

    let indexed = Theme::fixed(false);
    let indexed_trough = indexed.breathe(Color::Indexed(179), trough);
    let indexed_peak = indexed.breathe(Color::Indexed(179), peak);
    // The cube can't render the sub-cell lift, so indexed breathe holds the base
    // tone and pulses on weight instead: the trough dims, the deep peak bolds.
    assert_eq!(indexed_trough.fg, Some(Color::Indexed(179)));
    assert_eq!(indexed_peak.fg, Some(Color::Indexed(179)));
    assert_eq!(indexed_trough.add_modifier, Modifier::DIM);
    assert_eq!(indexed_peak.add_modifier, Modifier::BOLD);

    let plain = Theme::fixed(true);
    assert_eq!(plain.breathe(Color::Indexed(179), trough).fg, None);
    assert_eq!(
        plain.breathe(Color::Indexed(179), trough).add_modifier,
        Modifier::DIM
    );
    assert_eq!(
        plain
            .breathe(Color::Indexed(179), shallow_peak)
            .add_modifier,
        Modifier::empty()
    );
    assert_eq!(
        plain.breathe(Color::Indexed(179), peak).add_modifier,
        Modifier::BOLD
    );
}

#[test]
fn heat_tone_keeps_scheme_rgb_for_ansi_overrides() {
    let theme = themed(ThemeConfig {
        alarm: Some(ThemeColor::Indexed(1)),
        ..ThemeConfig::default()
    });
    assert_eq!(
        theme.alarm(Modifier::empty()).fg,
        Some(Color::Indexed(1)),
        "flat alarm uses the ANSI override"
    );
    assert_eq!(
        theme.heat_tone(1.0),
        Color::Indexed(210),
        "the ramp uses the scheme alarm because ANSI RGB is terminal-defined"
    );
}

#[test]
fn truecolor_heat_gradient_sweeps_green_to_alarm() {
    let theme = truecolor_default();
    let sample = |amount: f32| match theme.heat_tone(amount) {
        Color::Rgb(red, green, blue) => (red, green, blue),
        other => panic!("truecolor heat tone should be RGB, got {other:?}"),
    };
    // Walk the full health ramp: every step moves, and green falls
    // monotonically from the healthy green start toward the alarm red end —
    // the perceptually-even sweep a filling context rides.
    let samples: Vec<_> = (0..=10).map(|step| sample(step as f32 / 10.0)).collect();
    assert!(
        samples.windows(2).all(|pair| pair[0] != pair[1]),
        "each tenth of the sweep should move: {samples:?}"
    );
    assert!(
        samples.windows(2).all(|pair| pair[0].1 > pair[1].1),
        "green falls from healthy green toward alarm: {samples:?}"
    );
}

#[test]
fn bundled_scheme_resolves_by_name() {
    let theme = themed(ThemeConfig {
        scheme: Some("TokyoNight Night".to_owned()),
        ..ThemeConfig::default()
    });
    let (good_r, good_g, good_b) = Semantic::DEFAULT.good;
    assert_eq!(
        theme.good(Modifier::empty()).fg,
        Some(Color::Indexed(nearest_xterm_index(good_r, good_g, good_b)))
    );
}

/// A brand carries a hand-tuned xterm index beside its truecolor tone, so the
/// cube uses the curated cell rather than whatever quantizing the RGB lands on.
#[test]
fn brand_keeps_its_curated_index_off_truecolor() {
    let brand = (0xd9, 0x77, 0x57);
    assert_eq!(
        Theme::fixed(false).brand_rgb_tone(173, Some(brand)),
        Color::Indexed(173)
    );
    assert_eq!(
        truecolor_default().brand_rgb_tone(173, Some(brand)),
        Color::Rgb(brand.0, brand.1, brand.2)
    );
}

#[test]
fn money_tone_is_its_own_green_apart_from_the_semantic_slot() {
    let truecolor = truecolor_default();
    assert_eq!(truecolor.money_tone(), Color::Rgb(0x85, 0xbb, 0x65));
    assert_ne!(
        truecolor.money_tone(),
        truecolor.heat_tone(0.0),
        "the fixed dollar green never collapses onto the scheme's good slot"
    );
}

/// The DIM policy across the gray ladder. The tones themselves are pinned once
/// in [`default_indexed_palette_matches_expected_indices`]; what matters here is
/// which of them carry a weight modifier.
#[test]
fn gray_ladder_is_plain_when_lit_and_a_dim_weight_under_no_color() {
    let lit = Theme::fixed(false);
    for style in [lit.body(), lit.muted(), lit.faint()] {
        assert!(style.fg.is_some());
        assert!(style.add_modifier.is_empty(), "no DIM attenuation when lit");
    }
    assert!(
        lit.rule().add_modifier.contains(Modifier::DIM),
        "rule keeps a standing DIM over its own darkest gray — the one ladder tone still attenuated when lit"
    );

    let dark = Theme::fixed(true);
    for style in [dark.body(), dark.muted(), dark.faint(), dark.rule()] {
        assert_eq!(style.fg, None);
        assert!(style.add_modifier.contains(Modifier::DIM));
    }
}

#[test]
fn soft_brand_dims_every_built_in_brand_keeping_its_hue() {
    let truecolor = truecolor_default();
    // The three shipped provider brands: clay, Codex blue, Pi green. Pi sits at
    // the body weight, so a recession toward the body tone would vanish — the
    // fixed lightness step must still dim it visibly.
    let brands = [
        Identity::Claude.base_rgb(),
        (0x2f, 0xb1, 0xd1),
        (0x27, 0xa0, 0x77),
    ];
    for (red, green, blue) in brands {
        let brand = Color::Rgb(red, green, blue);
        let dimmed = truecolor.body_brand(brand);
        assert!(matches!(dimmed.fg, Some(Color::Rgb(..))), "keeps a hue");
        assert!(
            dimmed.add_modifier.is_empty(),
            "no DIM attenuation when lit"
        );
        assert_ne!(
            dimmed.fg,
            truecolor.body().fg,
            "the dimmed brand keeps its hue, not the flat soft gray"
        );
        assert_ne!(
            dimmed.fg,
            Some(brand),
            "the dimmed brand is distinguishable from full brand at truecolor"
        );
    }

    let dark = Theme::fixed(true);
    assert_eq!(
        dark.body_brand(Color::Rgb(brands[0].0, brands[0].1, brands[0].2)),
        dark.body(),
        "NO_COLOR keeps the soft DIM fallback — no hue survives"
    );
}

#[test]
fn no_color_strips_colors_from_styles_and_chips_but_keeps_modifiers() {
    let theme = Theme::fixed_for_theme(
        true,
        &ThemeConfig {
            alarm: Some(ThemeColor::Indexed(196)),
            ..ThemeConfig::default()
        },
    );
    let style = theme.alarm(Modifier::BOLD);
    assert_eq!(style.fg, None, "NO_COLOR suppresses even a themed tone");
    assert!(style.add_modifier.contains(Modifier::BOLD));

    let lit = Theme::fixed(false).chip(Color::Indexed(173), Modifier::BOLD);
    assert_eq!(
        lit.fg,
        Some(Color::Indexed(16)),
        "the chip lays the fixed near-black ink over the fill"
    );
    assert_eq!(
        lit.bg,
        Some(Color::Indexed(173)),
        "brand fill passes through unmapped"
    );
    assert!(lit.add_modifier.contains(Modifier::BOLD));

    let dark = Theme::fixed(true).chip(Color::Indexed(173), Modifier::BOLD);
    assert_eq!(dark.fg, None);
    assert_eq!(dark.bg, None, "NO_COLOR suppresses the chip fill too");
    assert!(dark.add_modifier.contains(Modifier::BOLD));
}

/// Every component token resolves to a concrete tone at either depth — never
/// `Reset` or a raw terminal carrier — and drops to modifier-only under
/// `NO_COLOR`, so the gauge still reads by weight. Which slot each token names
/// is the no-wildcard match in [`Component::resolve`]; a new variant fails to
/// compile there until it is mapped, so restating that table here would only
/// mirror it.
#[test]
fn components_resolve_concretely_and_collapse_under_no_color() {
    for theme in [Theme::fixed(false), truecolor_default()] {
        assert_eq!(
            [
                Component::MessageQueued,
                Component::CardHibernating,
                Component::Typing,
            ]
            .map(|component| theme.component(component)),
            [
                tone_color(theme.palette.cool),
                tone_color(theme.palette.cool),
                tone_color(theme.palette.accent),
            ]
        );
        assert_eq!(
            theme.component(Component::WorktreePrConflict),
            tone_color(theme.palette.caution)
        );
        assert_eq!(
            theme.component(Component::ValueUnsupported),
            tone_color(theme.palette.faint)
        );
        assert_eq!(
            theme.component(Component::CurrentTool),
            tone_color(theme.palette.muted)
        );
        assert_eq!(
            theme.component(Component::PermissionTool),
            tone_color(theme.palette.warn)
        );
        assert_eq!(
            theme.component(Component::PlanBody),
            tone_color(theme.palette.warn)
        );
        for &component in Component::ALL {
            let tone = theme.component(component);
            assert!(
                matches!(tone, Color::Indexed(_) | Color::Rgb(..)),
                "{component:?} resolves to a concrete tone, got {tone:?}"
            );
        }
    }

    let plain = Theme::fixed(true);
    for &component in Component::ALL {
        let style = plain.styled(component, Modifier::BOLD);
        assert_eq!(style.fg, None, "{component:?} drops its hue under NO_COLOR");
        assert!(
            style.add_modifier.contains(Modifier::BOLD),
            "{component:?} keeps its modifier under NO_COLOR"
        );
    }
}

/// The fresh-input `expense` tone is the reddest marker in the sidebar: it sits
/// past the ramp's rose `alarm` stop, so the input read always reads redder than
/// the context bar's scaled-to-red cache-read run. Locks it deeper and more
/// saturated than `alarm` — a hotter red on the same hue family — so a future
/// retune can't soften it back under the danger rose.
#[test]
fn expense_reads_redder_than_alarm() {
    let p = truecolor_default().palette;
    let expense = color_to_rgb(tone_color(p.expense)).expect("expense is a concrete tone");
    let alarm = color_to_rgb(tone_color(p.alarm)).expect("alarm is a concrete tone");

    assert_ne!(expense, alarm, "expense is not the danger rose alarm");

    // Redder: a higher red share of total channel weight than the lighter rose.
    let red_share = |(r, g, b): (u8, u8, u8)| {
        f32::from(r) / (f32::from(r) + f32::from(g) + f32::from(b)).max(1.0)
    };
    assert!(
        red_share(expense) > red_share(alarm),
        "expense reads redder than alarm: {expense:?} vs {alarm:?}"
    );
    // Deeper and more saturated: a hotter red drops both green and blue.
    assert!(
        expense.1 < alarm.1 && expense.2 < alarm.2,
        "expense is a deeper, more saturated red than alarm: {expense:?} vs {alarm:?}"
    );

    // Held on alarm's hue family — a hotter step rather than a rotation into
    // orange or magenta, so the marker reads as red, not as a warmer cost tier.
    use crate::theme::oklab::hue_angle;
    use std::f32::consts::{PI, TAU};
    let mut arc = hue_angle(expense) - hue_angle(alarm);
    while arc > PI {
        arc -= TAU;
    }
    while arc < -PI {
        arc += TAU;
    }
    assert!(
        arc.abs() < 0.20,
        "expense holds alarm's red hue family (arc {arc:.3}rad)"
    );
}

/// A perceptual-luminance proxy so the lit-band assertions can read "darker"
/// without reaching into the private OKLab type.
fn luminance(color: Color) -> f32 {
    let (red, green, blue) = color_to_rgb(color).expect("a concrete band tone");
    0.2126 * f32::from(red) + 0.7152 * f32::from(green) + 0.0722 * f32::from(blue)
}

#[test]
fn fast_mode_is_amber_between_warn_and_caution() {
    use crate::theme::oklab::hue_angle;
    use std::f32::consts::{PI, TAU};

    let palette = truecolor_default().palette;
    let fast_mode = tone_color(palette.fast_mode);
    for tone in [
        palette.good,
        palette.warn,
        palette.caution,
        palette.alarm,
        palette.cool,
        palette.accent,
    ] {
        assert_ne!(fast_mode, tone_color(tone));
    }
    assert!(luminance(fast_mode) > luminance(tone_color(palette.warn)));
    let hue = |color| hue_angle(color_to_rgb(color).unwrap());
    let arc = |from, to| (hue(to) - hue(from) + PI).rem_euclid(TAU) - PI;
    let bolt_arc = arc(tone_color(palette.warn), fast_mode);
    let caution_arc = arc(tone_color(palette.warn), tone_color(palette.caution));
    assert!(
        bolt_arc * caution_arc > 0.0 && bolt_arc.abs() < caution_arc.abs(),
        "the bolt lies strictly between warn and caution: {bolt_arc:.3}, {caution_arc:.3}"
    );

    let indexed = Theme::fixed(false).palette;
    assert_ne!(indexed.fast_mode, indexed.cool);
    assert_ne!(indexed.fast_mode, indexed.warn);
    // Indexed amber may share caution's cell; the bold glyph and placement distinguish it.
}

#[test]
fn fast_mode_follows_warn_but_not_accent_overrides_at_both_depths() {
    for color in [ThemeColor::Rgb(32, 160, 176), ThemeColor::Indexed(30)] {
        let config = ThemeConfig {
            warn: Some(color),
            ..Default::default()
        };
        for depth in [ColorDepth::Truecolor, ColorDepth::Indexed] {
            let palette = Palette::resolve(&config, depth);
            let baseline = Palette::resolve(&ThemeConfig::default(), depth);
            assert_ne!(palette.fast_mode, baseline.fast_mode);
            let accent_only = ThemeConfig {
                accent: Some(color),
                ..Default::default()
            };
            assert_eq!(
                Palette::resolve(&accent_only, depth).fast_mode,
                baseline.fast_mode,
                "accent does not recolor the bolt at {depth:?}"
            );
        }
    }
}

#[test]
fn cache_expired_reads_as_greyed_alarm() {
    for theme in [truecolor_default(), Theme::fixed(false)] {
        let expired = theme.component(Component::CacheExpired);
        for tone in [
            theme.palette.alarm,
            theme.palette.expense,
            theme.palette.muted,
            theme.palette.caution,
            theme.palette.faint,
        ] {
            assert_ne!(expired, tone_color(tone), "expired has its own tone");
        }
    }

    use crate::theme::oklab::{chroma, hue_angle};
    use std::f32::consts::{PI, TAU};
    let theme = truecolor_default();
    let expired = color_to_rgb(theme.component(Component::CacheExpired)).unwrap();
    let alarm = color_to_rgb(tone_color(theme.palette.alarm)).unwrap();
    let muted = color_to_rgb(tone_color(theme.palette.muted)).unwrap();
    assert!(chroma(expired) < chroma(alarm), "less chromatic than alarm");
    assert!(chroma(expired) > chroma(muted), "redder than muted");
    let arc = (hue_angle(expired) - hue_angle(alarm) + PI).rem_euclid(TAU) - PI;
    assert!(arc.abs() < 0.3, "expired holds alarm's hue: {arc:.3}rad");
}

#[test]
fn selection_band_recesses_flat_below_selection_bg_at_truecolor() {
    let theme = truecolor_default();
    let band = theme.selection_band().expect("a band at truecolor");
    // One flat tone, no gradient: the band recesses below the raw `selection_bg`, so
    // the selected card sinks into a well rather than rising as a bright panel.
    assert!(
        luminance(band) < luminance(tone_color(theme.palette.selection_bg)),
        "the band recesses below the raw selection_bg: {} !< {}",
        luminance(band),
        luminance(tone_color(theme.palette.selection_bg)),
    );
}

#[test]
fn highlight_steps_config_recesses_selection_band_deeper_at_truecolor() {
    let default = truecolor_default();
    let mut config = ThemeConfig::default();
    config.display.highlight_steps.band = 10;
    let deeper = truecolor_theme(config);

    assert!(
        luminance(deeper.selection_band().expect("configured band"))
            < luminance(default.selection_band().expect("default band")),
        "larger band step recesses deeper than the default"
    );
}

#[test]
fn indexed_band_and_wash_step_one_cell_either_side_of_the_panel() {
    let theme = Theme::fixed(false);
    let panel = tone_color(theme.palette.selection_bg);
    let band = theme.selection_band().expect("a band at indexed depth");
    let wash = theme.unread_wash().expect("a wash at indexed depth");

    // The cube is too coarse for the truecolor sub-cell steps, so indexed depth
    // steps a whole xterm cell instead of collapsing onto the panel: the band one
    // cell darker, the wash one cell lighter, the panel's own cell between them.
    // Three distinct, ordered cells carry the truecolor ordering at the cube's
    // resolution. Pinned to the default scheme's gray-ramp neighbours so a retune of
    // `highlight_steps.indexed` that re-collapses or overshoots fails here.
    assert_eq!(
        panel,
        Color::Indexed(235),
        "default panel lands on gray 235"
    );
    assert_eq!(band, Color::Indexed(234), "band steps one gray cell darker");
    assert_eq!(
        wash,
        Color::Indexed(236),
        "wash steps one gray cell lighter"
    );
    assert!(
        luminance(band) < luminance(panel) && luminance(panel) < luminance(wash),
        "band < panel < wash: {} < {} < {}",
        luminance(band),
        luminance(panel),
        luminance(wash),
    );
}

#[test]
fn selection_band_and_unread_wash_drop_under_no_color() {
    let plain = Theme::fixed(true);
    assert_eq!(plain.selection_band(), None);
    assert_eq!(plain.unread_wash(), None);
}

#[test]
fn unread_wash_is_a_lighter_tint_of_the_selection_blue() {
    let theme = truecolor_default();
    let selection = theme
        .selection_band()
        .expect("a selection band at truecolor");
    let wash = theme
        .unread_wash()
        .expect("an unread card washes at truecolor");

    // One uniform tone for every unread row — the status rides the glyph, not the
    // panel — and it is its own surface, never the selection band itself.
    assert_ne!(
        wash, selection,
        "the unread wash is not the selection panel"
    );

    // It is a *lighter* tint of the same blue: the unread marker takes the brighter
    // fill — the "needs you" surface — while the selection stays marked by its
    // bright spine rather than by the brightest fill. The wash also lifts above the
    // raw panel itself, not merely above the recessed band.
    assert!(
        luminance(wash) > luminance(selection),
        "the unread wash is a lighter tint than the selection band"
    );
    assert!(
        luminance(wash) > luminance(tone_color(theme.palette.selection_bg)),
        "the truecolor wash lifts above the panel"
    );

    // And it holds the selection's cool blue rather than drifting to a neutral gray
    // or a green cast: blue leads, green sits between, red trails — the panel's own
    // channel order, just lifted.
    let (red, green, blue) = color_to_rgb(wash).expect("a concrete wash tone");
    assert!(
        blue > green && green > red,
        "the wash stays in the scheme's cool-blue family: {wash:?}"
    );
}

#[test]
fn worktree_marker_and_ci_components_resolve_to_shared_tone() {
    use crate::store::snapshot::{WorktreeCi, WorktreeMarker};

    let markers = [
        WorktreeMarker::Reconciling,
        WorktreeMarker::PrDequeued,
        WorktreeMarker::PrConflict,
        WorktreeMarker::PrQueued,
        WorktreeMarker::PrOpen,
        WorktreeMarker::PrMerged,
        WorktreeMarker::PrClosed,
        WorktreeMarker::TrunkMerged,
        WorktreeMarker::TrunkPristine,
        WorktreeMarker::TrunkDiverged,
    ];
    let cis = [
        WorktreeCi::Pending,
        WorktreeCi::Passing,
        WorktreeCi::Failing,
    ];
    let custom = truecolor_theme(ThemeConfig {
        body: Some(ThemeColor::Rgb(0x11, 0x22, 0x33)),
        muted: Some(ThemeColor::Rgb(0x22, 0x33, 0x44)),
        faint: Some(ThemeColor::Rgb(0x33, 0x44, 0x55)),
        good: Some(ThemeColor::Rgb(0x44, 0x55, 0x66)),
        warn: Some(ThemeColor::Rgb(0x55, 0x66, 0x77)),
        caution: Some(ThemeColor::Rgb(0x66, 0x77, 0x88)),
        alarm: Some(ThemeColor::Rgb(0x77, 0x88, 0x99)),
        cool: Some(ThemeColor::Rgb(0x88, 0x99, 0xaa)),
        ..ThemeConfig::default()
    });
    for theme in [Theme::fixed(false), truecolor_default(), custom] {
        for marker in markers {
            match marker {
                WorktreeMarker::Reconciling
                | WorktreeMarker::PrDequeued
                | WorktreeMarker::PrConflict
                | WorktreeMarker::PrQueued
                | WorktreeMarker::PrOpen
                | WorktreeMarker::PrMerged
                | WorktreeMarker::PrClosed
                | WorktreeMarker::TrunkMerged
                | WorktreeMarker::TrunkPristine
                | WorktreeMarker::TrunkDiverged => {}
            }
            let component = Component::from_worktree_marker(marker);
            assert_eq!(
                theme.component(component),
                tone_color(marker.tone(&theme.palette)),
                "{marker:?} -> {component:?}"
            );
        }
        for ci in cis {
            match ci {
                WorktreeCi::Pending | WorktreeCi::Passing | WorktreeCi::Failing => {}
            }
            let component = Component::from_worktree_ci(ci);
            assert_eq!(
                theme.component(component),
                tone_color(ci.tone(&theme.palette)),
                "{ci:?} -> {component:?}"
            );
        }
    }
}

#[test]
fn default_animations_match_shared_status_head_tones() {
    use crate::config::AnimationRole;

    let custom = truecolor_theme(ThemeConfig {
        good: Some(ThemeColor::Rgb(0x11, 0x44, 0x22)),
        warn: Some(ThemeColor::Rgb(0x55, 0x44, 0x11)),
        alarm: Some(ThemeColor::Rgb(0x66, 0x11, 0x22)),
        cool: Some(ThemeColor::Rgb(0x11, 0x33, 0x66)),
        meta: Some(ThemeColor::Rgb(0x44, 0x22, 0x66)),
        ..ThemeConfig::default()
    });
    for theme in [Theme::fixed(false), truecolor_default(), custom] {
        for &role in AnimationRole::ALL {
            assert_eq!(
                theme.animations.natural_color(role),
                crate::theme::status_head_color(role)
                    .map(|color| tone_color(theme.palette.animation_color(color))),
                "{role:?}"
            );
        }
    }
}
