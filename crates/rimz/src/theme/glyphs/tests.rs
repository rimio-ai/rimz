use super::*;
use crate::config::{ThemeGlyphsConfig, ThemeStyle};

#[test]
fn unloaded_badge_has_configurable_presets() {
    let role = GlyphRole::from_namespaced("card", "unloaded");
    let mut readings = Vec::new();
    for set in ["unicode", "nerd_font"] {
        let mut theme = ThemeConfig {
            glyphs: toml::from_str(&format!("set = '{set}'")).unwrap(),
            ..Default::default()
        };
        readings.push(role.map(|role| GlyphSet::resolve(&theme).glyph(role).to_owned()));
        theme.glyphs =
            toml::from_str(&format!("set = '{set}'\n[{set}.card]\nunloaded = 'U'")).unwrap();
        readings.push(role.map(|role| GlyphSet::resolve(&theme).glyph(role).to_owned()));
    }
    assert_eq!(
        readings,
        ["❄\u{FE0E}", "U", "\u{f2dc}", "U"].map(|glyph| Some(glyph.to_owned()))
    );
}

#[test]
fn pr_conflict_has_configurable_presets() {
    let role = GlyphRole::from_namespaced("worktree", "pr_conflict");
    let mut readings = Vec::new();
    for set in ["unicode", "nerd_font"] {
        let mut theme = ThemeConfig {
            glyphs: toml::from_str(&format!("set = '{set}'")).unwrap(),
            ..Default::default()
        };
        readings.push(role.map(|role| GlyphSet::resolve(&theme).glyph(role).to_owned()));
        theme.glyphs = toml::from_str(&format!(
            "set = '{set}'\n[{set}.worktree]\npr_conflict = 'c'"
        ))
        .unwrap();
        readings.push(role.map(|role| GlyphSet::resolve(&theme).glyph(role).to_owned()));
    }
    assert_eq!(
        readings,
        ["↯", "c", "\u{ec6e}", "c"].map(|glyph| Some(glyph.to_owned()))
    );
}

#[test]
fn compacted_meter_has_independent_configurable_presets() {
    let role = GlyphRole::from_namespaced("meter", "context_compacted");
    assert!(
        role.is_some(),
        "meter.context_compacted must be configurable"
    );
    let role = role.unwrap();
    for (set, default) in [("unicode", "↻"), ("nerd_font", "\u{f0e2}")] {
        let mut theme = ThemeConfig {
            glyphs: toml::from_str(&format!("set = '{set}'")).unwrap(),
            ..Default::default()
        };
        assert_eq!(GlyphSet::resolve(&theme).glyph(role), default);
        theme.glyphs = toml::from_str(&format!(
            "set = '{set}'\n[{set}.meter]\ncontext_compacted = 'c'\n[{set}.tokens]\ncompaction = 't'"
        ))
        .unwrap();
        let glyphs = GlyphSet::resolve(&theme);
        assert_eq!(glyphs.glyph(role), "c");
        assert_eq!(glyphs.glyph(GlyphRole::TokensCompaction), "t");
    }
}

#[test]
fn entry_spine_resolves_in_both_sets_and_accepts_overrides() {
    let role = GlyphRole::from_namespaced("chrome", "spine_entry");
    assert!(role.is_some(), "chrome.spine_entry must be configurable");
    let role = role.unwrap();
    for set in ["unicode", "nerd_font"] {
        let mut theme = ThemeConfig {
            glyphs: toml::from_str(&format!("set = '{set}'")).unwrap(),
            ..Default::default()
        };
        assert_eq!(GlyphSet::resolve(&theme).glyph(role), "▏");
        theme.glyphs =
            toml::from_str(&format!("set = '{set}'\n[{set}.chrome]\nspine_entry = '!'")).unwrap();
        assert_eq!(GlyphSet::resolve(&theme).glyph(role), "!");
    }
    assert_eq!(nerd_font_glyph(role), None);
}

#[test]
fn search_role_has_configurable_presets() {
    let role = GlyphRole::from_namespaced("chrome", "search");
    assert!(
        role.is_some(),
        "chrome.search must be a configurable glyph role"
    );
    let role = role.unwrap();
    assert_eq!(unicode_glyph(role), "/");
    assert_eq!(nerd_font_glyph(role), Some("\u{f002}"));
    let theme: ThemeConfig = toml::from_str(
        "[glyphs.unicode.chrome]\nsearch = 's'\n[glyphs.nerd_font.chrome]\nsearch = 'n'",
    )
    .unwrap();
    assert_eq!(GlyphSet::resolve(&theme).glyph(role), "s");
    let nerd_theme = ThemeConfig {
        style: Some(ThemeStyle::Modern),
        ..theme
    };
    assert_eq!(GlyphSet::resolve(&nerd_theme).glyph(role), "n");
}

#[test]
fn ceiling_tick_resolves_in_both_sets_and_accepts_overrides() {
    let role = GlyphRole::from_namespaced("meter", "mana_ceiling");
    let actual: Vec<_> = ["unicode", "nerd_font"]
        .into_iter()
        .map(|set| {
            let mut theme = ThemeConfig {
                glyphs: toml::from_str(&format!("set = \"{set}\"\n")).unwrap(),
                ..Default::default()
            };
            let default = role.map(|role| GlyphSet::resolve(&theme).glyph(role).to_owned());
            let configured = toml::from_str(&format!(
                "set = \"{set}\"\n[{set}.meter]\nmana_ceiling = \"!\"\n"
            ));
            let overridden = configured.ok().and_then(|config| {
                theme.glyphs = config;
                role.map(|role| GlyphSet::resolve(&theme).glyph(role).to_owned())
            });
            (default, overridden)
        })
        .collect();
    assert_eq!(
        actual,
        vec![(Some("╎".to_owned()), Some("!".to_owned())); 2]
    );
}

/// One walk of the catalog pinning every per-row invariant: the table is
/// indexed by [`GlyphRole`] discriminant, both presets fit their cell
/// budget, role names round-trip, and a curated Nerd Font icon is a real
/// override rather than a copy of the Unicode glyph it replaces.
#[test]
fn catalog_rows_are_ordered_complete_and_renderable() {
    assert_eq!(
        [GlyphRole::CardMessageQueued, GlyphRole::CardTyping]
            .map(|role| (unicode_glyph(role), nerd_font_glyph(role))),
        [("↧", Some("\u{f10da}")), ("✎", Some("\u{f03eb}"))]
    );
    let fast = GlyphRole::from_namespaced("card", "fast");
    assert_eq!(fast.map(unicode_glyph), Some("ϟ"));
    assert_eq!(fast.and_then(nerd_font_glyph), Some("\u{f0e7}"));
    assert_eq!(unicode_glyph(GlyphRole::StatusSleeping), "\u{263e}");
    assert_eq!(
        nerd_font_glyph(GlyphRole::StatusSleeping),
        Some("\u{f0904}")
    );
    assert_eq!(nerd_font_glyph(GlyphRole::CardWaits), Some("\u{f00a0}"));
    assert_eq!(unicode_glyph(GlyphRole::CardWaitTimer), "◷");
    assert_eq!(nerd_font_glyph(GlyphRole::CardWaitTimer), Some("\u{f051f}"));
    assert_eq!(unicode_glyph(GlyphRole::CardBooked), "▷");
    assert_eq!(nerd_font_glyph(GlyphRole::CardBooked), Some("\u{f00f0}"));
    assert_eq!(unicode_glyph(GlyphRole::Seam), "·");
    assert_eq!(nerd_font_glyph(GlyphRole::Seam), None);
    assert_eq!(unicode_glyph(GlyphRole::CardWaitSignal), "⌁");
    assert_eq!(
        nerd_font_glyph(GlyphRole::CardWaitSignal),
        Some("\u{f1720}")
    );
    assert_eq!(unicode_glyph(GlyphRole::MeterRedeemArmed), "⟳");
    assert_eq!(
        nerd_font_glyph(GlyphRole::MeterRedeemArmed),
        Some("\u{f006a}")
    );
    assert_eq!(unicode_glyph(GlyphRole::MeterRedeemManual), "▬");
    assert_eq!(
        nerd_font_glyph(GlyphRole::MeterRedeemManual),
        Some("\u{f145}")
    );
    assert_eq!(
        agent_status_glyph_role(AgentStatus::Sleeping),
        GlyphRole::StatusSleeping
    );
    assert_eq!(
        GLYPH_CATALOG.len(),
        GlyphRole::ALL.len(),
        "catalog contains a row without a GlyphRole"
    );
    for (index, &role) in GlyphRole::ALL.iter().enumerate() {
        let name = format!("{}.{}", role.namespace(), role.name());
        assert_eq!(
            GLYPH_CATALOG[index].role, role,
            "catalog row for {name} is out of discriminant order"
        );
        assert_eq!(
            GlyphRole::from_namespaced(role.namespace(), role.name()),
            Some(role),
            "{name} maps back to the same role"
        );

        // Most shipped glyphs are one cell. The presence badge's Unicode
        // sleep cue deliberately uses a two-cell "zᶻ" cluster in footer
        // chrome, where the layout measures the whole badge span.
        let unicode = unicode_glyph(role);
        if role == GlyphRole::ChromePresenceAway {
            assert!(
                (1..=2).contains(&ratatui::text::Span::raw(unicode).width()),
                "unicode {name}"
            );
        } else {
            assert_eq!(
                ratatui::text::Span::raw(unicode).width(),
                1,
                "unicode {name}"
            );
        }

        if let Some(nerd) = nerd_font_glyph(role) {
            assert_eq!(
                ratatui::text::Span::raw(nerd).width(),
                1,
                "nerd-font {name}"
            );
            assert_ne!(nerd, unicode, "{name} carries a real Nerd Font icon");
        }
    }
}

/// CI carries no fonts, so coverage is pinned by Unicode block: every
/// non-ASCII Unicode-set glyph sits in a block that stock fallback fonts
/// (DejaVu, FreeFont, Apple Symbols) carry, or in a justified exception.
#[test]
fn unicode_glyphs_stay_in_fallback_covered_blocks() {
    const COVERED_BLOCKS: &[(&str, std::ops::RangeInclusive<char>)] = &[
        ("Latin-1 Supplement", '\u{00a0}'..='\u{00ff}'),
        ("Phonetic Extensions Supplement", '\u{1d80}'..='\u{1dbf}'),
        ("General Punctuation", '\u{2000}'..='\u{206f}'),
        ("Arrows", '\u{2190}'..='\u{21ff}'),
        ("Mathematical Operators", '\u{2200}'..='\u{22ff}'),
        ("Miscellaneous Technical", '\u{2300}'..='\u{23ff}'),
        ("Control Pictures", '\u{2400}'..='\u{243f}'),
        ("Box Drawing", '\u{2500}'..='\u{257f}'),
        ("Block Elements", '\u{2580}'..='\u{259f}'),
        ("Geometric Shapes", '\u{25a0}'..='\u{25ff}'),
        ("Miscellaneous Symbols", '\u{2600}'..='\u{26ff}'),
        ("Dingbats", '\u{2700}'..='\u{27bf}'),
        ("Braille Patterns", '\u{2800}'..='\u{28ff}'),
        ("Variation Selectors", '\u{fe00}'..='\u{fe0f}'),
    ];
    const EXCEPTIONS: &[(char, &str)] = &[
        (
            'ϟ',
            "Greek and Coptic; DejaVu Sans/Mono, FreeSerif, Liberation",
        ),
        (
            '⟲',
            "Supplemental Arrows-A; DejaVu Sans, FreeMono, Apple Symbols",
        ),
        (
            '⟳',
            "Supplemental Arrows-A; DejaVu Sans, FreeMono, Apple Symbols",
        ),
        ('⑂', "OCR; DejaVu Sans, and the Nerd Font set replaces it"),
        ('⑃', "OCR; DejaVu Sans, and the Nerd Font set replaces it"),
        ('⧉', "Misc Math Symbols-B; the Nerd Font set replaces it"),
        ('⧖', "Misc Math Symbols-B; the Nerd Font set replaces it"),
        ('⧗', "Misc Math Symbols-B; the Nerd Font set replaces it"),
        (
            '🮇',
            "Legacy Computing; terminal sprite renderers and the xtask screenshot renderer draw it",
        ),
    ];
    for row in GLYPH_CATALOG {
        for glyph in row.unicode.chars().filter(|glyph| !glyph.is_ascii()) {
            let covered = COVERED_BLOCKS
                .iter()
                .any(|(_, block)| block.contains(&glyph))
                || EXCEPTIONS.iter().any(|&(exception, _)| exception == glyph);
            assert!(
                covered,
                "{}.{} uses U+{:04X} outside the fallback-covered blocks; swap the glyph \
                 or add a justified exception",
                row.role.namespace(),
                row.role.name(),
                u32::from(glyph),
            );
        }
    }
}

#[test]
fn nerd_font_falls_back_to_unicode_for_drawn_and_spinner_roles() {
    // The Nerd Font preset is the Unicode base plus a curated icon overlay;
    // every other role returns `None` and keeps its Unicode shape. The drawn
    // gauges/spines, the dotted seal, and the wave must keep falling back so
    // they render on the terminal grid, not as a stray tile. The spinner heads
    // keep their Unicode frames in `animation.rs`, and the per-quarter clock
    // roles defer to the elapsed-time slice series in `labels::glyphs`.
    const FALLBACK_ROLES: &[GlyphRole] = &[
        GlyphRole::StatusWorking,
        GlyphRole::StatusThinking,
        GlyphRole::StatusDelegating,
        GlyphRole::StatusCompacting,
        GlyphRole::MeterBarFilled,
        GlyphRole::MeterBarTrack,
        GlyphRole::MeterCompactionWall,
        GlyphRole::MeterBarCap,
        GlyphRole::MeterBarHalf,
        GlyphRole::MeterManaFilled,
        GlyphRole::MeterManaTrack,
        GlyphRole::MeterManaTick,
        GlyphRole::MeterManaCeiling,
        GlyphRole::MeterScrollThumb,
        GlyphRole::MeterScrollTrack,
        GlyphRole::MeterUnlimited,
        GlyphRole::ClockQ1,
        GlyphRole::ClockQ2,
        GlyphRole::ClockQ3,
        GlyphRole::ClockQ4,
        GlyphRole::ClockOver,
        GlyphRole::Seam,
        GlyphRole::WorktreeAhead,
        GlyphRole::WorktreeBehind,
        GlyphRole::WorktreeTrunkEqual,
        GlyphRole::WorktreeExpand,
        GlyphRole::WorktreeDotted,
        GlyphRole::WorktreeInactiveClosed,
        GlyphRole::WorktreeInactiveOpen,
        GlyphRole::PipelinePassed,
        GlyphRole::PipelineCurrent,
        GlyphRole::PipelineFuture,
        GlyphRole::PipelineCheckPassed,
        GlyphRole::PipelineCheckFuture,
        GlyphRole::WorkflowHeld,
        GlyphRole::CardParkedBg,
        GlyphRole::ChromeAlert,
        GlyphRole::ChromeRemoteControl,
        GlyphRole::ChromeHairline,
        GlyphRole::ChromeBoxTopLeft,
        GlyphRole::ChromeBoxTopRight,
        GlyphRole::ChromeBoxBottomLeft,
        GlyphRole::ChromeBoxBottomRight,
        GlyphRole::ChromeBoxVertical,
        GlyphRole::ChromeTabCapLeft,
        GlyphRole::ChromeTabCapRight,
        GlyphRole::ChromeSpineCardLeft,
        GlyphRole::ChromeSpineCardRight,
        GlyphRole::ChromeSpineLaneLeft,
        GlyphRole::ChromeSpineLaneRight,
        GlyphRole::ChromeSpineEntry,
    ];

    for &role in FALLBACK_ROLES {
        assert_eq!(
            nerd_font_glyph(role),
            None,
            "{}.{} keeps its Unicode default in the Nerd Font preset",
            role.namespace(),
            role.name()
        );
    }
}

#[test]
fn resolves_named_set_and_explicit_overrides() {
    let config: ThemeGlyphsConfig = toml::from_str(
        "set = \"nerd_font\"\n\
         [nerd_font.status]\n\
         working = \"⢿\"\n\
         [nerd_font.meter]\n\
         bar_half = \"H\"\n\
         [nerd_font.clock]\n\
         q4 = \"Q\"\n\
         [nerd_font.keys]\n\
         focus = \"F\"\n\
         [nerd_font.chrome]\n\
         box_vertical = \"|\"\n",
    )
    .expect("glyph config");
    let glyphs = GlyphSet::resolve(&ThemeConfig {
        glyphs: config,
        ..ThemeConfig::default()
    });
    assert_eq!(glyphs.kind(), GlyphSetKind::NerdFont);
    assert_eq!(glyphs.glyph(GlyphRole::StatusWorking), "⢿");
    assert_eq!(glyphs.glyph(GlyphRole::MeterBarHalf), "H");
    assert_eq!(glyphs.glyph(GlyphRole::ClockQ4), "Q");
    assert_eq!(glyphs.glyph(GlyphRole::PipelinePassed), "●");
    assert_eq!(glyphs.glyph(GlyphRole::KeysFocus), "F");
    assert_eq!(glyphs.glyph(GlyphRole::ChromeBoxVertical), "|");
    assert_eq!(
        glyphs.glyph(GlyphRole::WorktreeBranch),
        nerd_font_glyph(GlyphRole::WorktreeBranch).expect("branch icon")
    );
    assert_eq!(
        glyphs.glyph(GlyphRole::MeterBarFilled),
        unicode_glyph(GlyphRole::MeterBarFilled)
    );
}

#[test]
fn status_suffix_strip_covers_both_presets_and_overrides() {
    let config: ThemeGlyphsConfig = toml::from_str(
        "[unicode.status]\n\
         waiting = \"W\"\n\
         [nerd_font.status]\n\
         attention = \"A\"\n",
    )
    .expect("glyph config");
    let theme = ThemeConfig {
        glyphs: config,
        ..ThemeConfig::default()
    };

    for (name, expected) in [
        ("manual ?", "manual"),
        ("manual \u{f12a}", "manual"),
        ("manual W", "manual"),
        ("manual A", "manual"),
        ("manual name", "manual name"),
    ] {
        assert_eq!(strip_status_glyph_suffix(name, &theme), expected);
    }
}

#[test]
fn explicit_set_wins_over_style_preset() {
    let modern = GlyphSet::resolve(&ThemeConfig {
        style: Some(ThemeStyle::Modern),
        ..ThemeConfig::default()
    });
    assert_eq!(modern.kind(), GlyphSetKind::NerdFont);

    let explicit = GlyphSet::resolve(&ThemeConfig {
        style: Some(ThemeStyle::Modern),
        glyphs: ThemeGlyphsConfig {
            set: Some("unicode".to_owned()),
            ..ThemeGlyphsConfig::default()
        },
        ..ThemeConfig::default()
    });
    assert_eq!(explicit.kind(), GlyphSetKind::Unicode);
    assert_eq!(
        explicit.glyph(GlyphRole::CockpitWorkspace),
        unicode_glyph(GlyphRole::CockpitWorkspace)
    );
}

#[test]
fn template_glyph_defaults_match_presets() {
    #[derive(serde::Deserialize)]
    struct ThemeFile {
        theme: crate::config::ThemeConfig,
    }

    let files = crate::config::ConfigEditor::machine().files().ordered();
    let mut in_glyph_section = false;
    let documented = files[1]
        .template()
        .lines()
        .map(|line| {
            if line.starts_with('[') {
                in_glyph_section = line.starts_with("[theme.glyphs.");
            }
            if in_glyph_section {
                line.strip_prefix("## ").unwrap_or(line)
            } else {
                line
            }
        })
        .collect::<Vec<_>>()
        .join("\n");
    let parsed: ThemeFile = toml::from_str(&documented).expect("theme template parses");
    let mut unicode_theme = parsed.theme.clone();
    unicode_theme.glyphs.set = Some("unicode".to_owned());
    let from_template = GlyphSet::resolve(&unicode_theme);
    let default = GlyphSet::default();
    for &role in GlyphRole::ALL {
        assert_eq!(
            from_template.glyph(role),
            default.glyph(role),
            "active template default for {}.{} equals the Unicode preset",
            role.namespace(),
            role.name()
        );
    }

    let mut nerd_theme = parsed.theme;
    nerd_theme.glyphs.set = Some("nerd_font".to_owned());
    let from_template = GlyphSet::resolve(&nerd_theme);
    let expected_config = ThemeGlyphsConfig {
        set: Some("nerd_font".to_owned()),
        ..ThemeGlyphsConfig::default()
    };
    let expected = GlyphSet::resolve(&ThemeConfig {
        glyphs: expected_config,
        ..ThemeConfig::default()
    });
    for &role in GlyphRole::ALL {
        assert_eq!(
            from_template.glyph(role),
            expected.glyph(role),
            "active template default for {}.{} equals the Nerd Font preset",
            role.namespace(),
            role.name()
        );
    }
}

#[test]
fn status_head_maps_every_agent_status_and_animation_role() {
    use crate::config::{AnimationColor, AnimationRole, ColorDepth};

    let status_cases = [
        (AgentStatus::Waiting, AnimationRole::Waiting),
        (AgentStatus::Failed, AnimationRole::Failed),
        (AgentStatus::Running, AnimationRole::Working),
        (AgentStatus::Idle, AnimationRole::Idle),
        (AgentStatus::Success, AnimationRole::Success),
        (AgentStatus::Paused, AnimationRole::Paused),
        (AgentStatus::Sleeping, AnimationRole::Sleeping),
    ];
    for (status, expected_head) in status_cases {
        let head = agent_status_head(status);
        assert_eq!(head, expected_head, "{status:?}");
        assert_eq!(
            agent_status_glyph_role(status),
            status_head_glyph(head),
            "{status:?}"
        );
    }

    let role_cases = [
        (
            AnimationRole::Thinking,
            GlyphRole::StatusWorking,
            Some(AnimationColor::Clay),
        ),
        (
            AnimationRole::Working,
            GlyphRole::StatusWorking,
            Some(AnimationColor::Clay),
        ),
        (
            AnimationRole::Compacting,
            GlyphRole::StatusCompacting,
            Some(AnimationColor::Meta),
        ),
        (
            AnimationRole::Delegating,
            GlyphRole::StatusWorking,
            Some(AnimationColor::Clay),
        ),
        (AnimationRole::Idle, GlyphRole::StatusIdle, None),
        (
            AnimationRole::Success,
            GlyphRole::StatusDone,
            Some(AnimationColor::Good),
        ),
        (
            AnimationRole::Paused,
            GlyphRole::StatusPaused,
            Some(AnimationColor::Cool),
        ),
        (
            AnimationRole::Sleeping,
            GlyphRole::StatusSleeping,
            Some(AnimationColor::Cool),
        ),
        (
            AnimationRole::Waiting,
            GlyphRole::StatusWaiting,
            Some(AnimationColor::Warn),
        ),
        (
            AnimationRole::Failed,
            GlyphRole::StatusAttention,
            Some(AnimationColor::Alarm),
        ),
    ];
    assert_eq!(role_cases.len(), AnimationRole::ALL.len());
    for (index, &(role, expected_glyph, expected_color)) in role_cases.iter().enumerate() {
        assert_eq!(AnimationRole::ALL[index], role);
        assert_eq!(status_head_glyph(role), expected_glyph, "{role:?}");
        for depth in [ColorDepth::Truecolor, ColorDepth::Indexed] {
            let palette = Palette::resolve(&ThemeConfig::default(), depth);
            let expected_tone = expected_color.map(|color| palette.animation_color(color));
            assert_eq!(
                status_head_tone(role, &palette),
                expected_tone,
                "{role:?} at {depth:?}"
            );
        }
    }
}

#[test]
fn agent_phase_head_distinguishes_reasoning_only_while_running() {
    use crate::config::AnimationRole;

    assert_eq!(
        agent_phase_head(AgentStatus::Running, TurnPhase::Reasoning),
        AnimationRole::Thinking
    );
    for phase in [TurnPhase::Idle, TurnPhase::Acting, TurnPhase::Parked] {
        assert_eq!(
            agent_phase_head(AgentStatus::Running, phase),
            AnimationRole::Working,
            "running {phase:?}"
        );
    }
    for status in [
        AgentStatus::Waiting,
        AgentStatus::Failed,
        AgentStatus::Idle,
        AgentStatus::Success,
        AgentStatus::Paused,
        AgentStatus::Sleeping,
    ] {
        for phase in [
            TurnPhase::Idle,
            TurnPhase::Reasoning,
            TurnPhase::Acting,
            TurnPhase::Parked,
        ] {
            assert_eq!(
                agent_phase_head(status, phase),
                agent_status_head(status),
                "{status:?} {phase:?}"
            );
        }
    }
}
