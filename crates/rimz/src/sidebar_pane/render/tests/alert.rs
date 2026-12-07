use super::*;

fn drainer_snapshot() -> SidebarSnapshot {
    use crate::store::snapshot::{HookDrainerOutage, HookDrainerOutageAgent};

    let mut coder = agent("session", "claude", AgentStatus::Running, None, None, None);
    coder.name = Some("generated-name".into());
    coder.role = Some("coder".into());
    let mut snapshot = snapshot_with(vec![coder]);
    snapshot.providers = vec![provider_panel(
        "claude",
        "Claude",
        173,
        true,
        true,
        Some((25, 40)),
    )];
    snapshot.value_tally = Some(bottom_tally().into());
    snapshot.hook_drainer_outage = Some(HookDrainerOutage {
        since: fixed_now() - Duration::from_secs(40),
        agents: vec![HookDrainerOutageAgent {
            agent_kind: crate::ids::AgentKind::new_unchecked("claude"),
            agent_name: Some("generated-name".into()),
        }],
    });
    snapshot
}

#[test]
fn render_hook_drainer_alert_names_the_card_and_keeps_dashboard_and_footer() {
    let snapshot = drainer_snapshot();
    let screen = snapshot_to_screen(&snapshot, 80, 24);
    let last = screen.lines().last().unwrap();
    assert!(
        last.contains("⚠ drainer down 40s: coder") && last.contains("? for help"),
        "{screen}"
    );
    assert!(screen.contains("Claude"), "{screen}");
    assert_snapshot("hook_drainer_active", screen);
}

#[test]
fn render_hook_drainer_alert_counts_other_cards() {
    use crate::store::snapshot::HookDrainerOutageAgent;

    let mut snapshot = drainer_snapshot();
    snapshot
        .hook_drainer_outage
        .as_mut()
        .unwrap()
        .agents
        .extend([
            HookDrainerOutageAgent {
                agent_kind: crate::ids::AgentKind::new_unchecked("codex"),
                agent_name: Some("reviewer".into()),
            },
            HookDrainerOutageAgent {
                agent_kind: crate::ids::AgentKind::new_unchecked("claude"),
                agent_name: None,
            },
        ]);
    let screen = snapshot_to_screen(&snapshot, 80, 24);
    let last = screen.lines().last().unwrap();
    assert!(
        last.contains("⚠ drainer down 40s: 3 cards") && last.contains("? for help"),
        "{screen}"
    );
    assert!(screen.contains("Claude"), "{screen}");
    assert_snapshot("hook_drainer_multiple", screen);
}

#[test]
fn render_hook_drainer_alert_uses_name_and_provider_fallbacks_without_a_matching_card() {
    let mut snapshot = drainer_snapshot();
    let outage = snapshot.hook_drainer_outage.as_mut().unwrap();
    outage.agents[0].agent_kind = crate::ids::AgentKind::new_unchecked("codex");
    for (name, expected) in [
        // 15-cell label clips to 12 cells with `…`.
        (
            Some("generated-name".to_owned()),
            "⚠ drainer down 40s: @generated-…",
        ),
        (None, "⚠ drainer down 40s: Codex"),
    ] {
        snapshot.hook_drainer_outage.as_mut().unwrap().agents[0].agent_name = name;
        let screen = snapshot_to_screen(&snapshot, 110, 24);
        assert!(
            screen.lines().last().unwrap().contains(expected),
            "{screen}"
        );
    }
}

#[test]
fn render_hook_drainer_alert_is_suppressed_by_active_refresh_alert() {
    let snapshot = drainer_snapshot();
    let refresh = Alert::active("snapshot failed", fixed_now() - Duration::from_secs(20));
    let screen = snapshot_to_screen_with_alert(&snapshot, Some(&refresh), 110, 24);
    assert!(screen.contains("sidebar degraded 20s"), "{screen}");
    assert!(!screen.contains("drainer down"), "{screen}");
}

fn drain_lag_snapshot() -> SidebarSnapshot {
    let mut snapshot = drainer_snapshot();
    snapshot.hook_drainer_outage = None;
    snapshot.hook_drain_lag = Some(crate::store::snapshot::HookDrainLag {
        since: fixed_now() - Duration::from_secs(180),
        applied_frames: Some(400),
    });
    snapshot
}

fn drain_lag_screen(snapshot: &SidebarSnapshot, view: &ViewState, alert: Option<&Alert>) -> String {
    snapshot_to_screen_with_alert_and_ui(snapshot, alert, view, &UiState::default(), 80, 24)
}

#[test]
fn render_hook_drain_lag_shows_behind_or_stuck_without_fps_figure() {
    let snapshot = drain_lag_snapshot();
    use super::super::theme::Component;
    use super::super::ui_state::DrainRate;

    let with_stalled = |stalled| ViewState {
        hook_drain_rate: DrainRate {
            sample: None,
            stalled,
        },
        ..selected_ui()
    };
    let screen = drain_lag_screen(&snapshot, &with_stalled(Some(false)), None);
    let last = screen.lines().last().unwrap();
    assert!(
        last.contains("⚠ drain 3m behind") && last.contains("? for help"),
        "{screen}"
    );
    assert!(!screen.contains("fps"), "{screen}");
    assert!(screen.contains("Claude"), "{screen}");
    assert_snapshot("hook_drain_lag", screen);

    let stuck = drain_lag_screen(&snapshot, &with_stalled(Some(true)), None);
    assert!(
        stuck.lines().last().unwrap().contains("⚠ drain 3m stuck"),
        "{stuck}"
    );
    assert!(!stuck.contains("fps"), "{stuck}");

    let unknown = drain_lag_screen(&snapshot, &with_stalled(None), None);
    assert!(
        unknown
            .lines()
            .last()
            .unwrap()
            .contains("⚠ drain 3m behind"),
        "{unknown}"
    );
    assert!(!unknown.contains("fps"), "{unknown}");

    // Slow progress (100 -> 102 over 5 s = 0.4 fps) is moving, not stuck;
    // zero frames over 5 s (102 -> 102) is stuck.
    let mut observed = DrainRate::default();
    let lag_at = |applied_frames| crate::store::snapshot::HookDrainLag {
        since: fixed_now() - Duration::from_secs(180),
        applied_frames: Some(applied_frames),
    };
    observed.observe(Some(&lag_at(100)), fixed_now() - Duration::from_secs(10));
    observed.observe(Some(&lag_at(102)), fixed_now() - Duration::from_secs(5));
    let slow_view = ViewState {
        hook_drain_rate: observed.clone(),
        ..selected_ui()
    };
    let slow_screen = drain_lag_screen(&snapshot, &slow_view, None);
    assert!(
        slow_screen
            .lines()
            .last()
            .unwrap()
            .contains("⚠ drain 3m behind")
            && !slow_screen.contains("stuck"),
        "slow drain progress must read behind, not stuck:\n{slow_screen}"
    );
    observed.observe(Some(&lag_at(102)), fixed_now());
    let stalled_view = ViewState {
        hook_drain_rate: observed,
        ..selected_ui()
    };
    let stalled_screen = drain_lag_screen(&snapshot, &stalled_view, None);
    assert!(
        stalled_screen
            .lines()
            .last()
            .unwrap()
            .contains("⚠ drain 3m stuck"),
        "zero frames applied over 5 s must read stuck:\n{stalled_screen}"
    );

    let theme = Theme::fixed(false);
    let parts = super::super::chrome::footer_parts(
        &snapshot,
        None,
        &with_stalled(Some(false)),
        &UiState::default(),
        &theme,
    );
    let line = super::super::chrome::footer_line(parts, 80);
    let chip = line
        .spans
        .iter()
        .find(|span| span.content == "drain 3m behind")
        .expect("drain lag chip");
    assert_eq!(
        chip.style,
        theme.styled(Component::NoticeDrainLag, Modifier::empty())
    );
}

#[test]
fn render_hook_drain_lag_ranks_after_drainer_outage_and_hides_under_active_alert() {
    let mut snapshot = drain_lag_snapshot();
    let ui = selected_ui();
    let screen = drain_lag_screen(&snapshot, &ui, None);
    assert!(screen.contains("drain 3m behind"), "{screen}");
    let refresh = Alert::active("snapshot failed", fixed_now());
    let screen = drain_lag_screen(&snapshot, &ui, Some(&refresh));
    assert!(screen.contains("sidebar degraded 0s"), "{screen}");
    assert!(!screen.contains("drain 3m"), "{screen}");
    snapshot.hook_drainer_outage = drainer_snapshot().hook_drainer_outage;
    let screen = drain_lag_screen(&snapshot, &ui, None);
    let last = screen.lines().last().unwrap();
    let outage_pos = last.find("drainer down 40s: coder").expect("outage chip");
    let lag_pos = last.find("drain 3m behind").expect("lag chip");
    assert!(
        outage_pos < lag_pos,
        "drainer down outranks drain behind on the footer: {last}"
    );
}

#[test]
fn throttle_notices_render_as_footer_chips_in_emit_order() {
    use super::super::theme::Component;

    let mut value = serde_json::to_value(snapshot_with(Vec::new())).unwrap();
    value["throttle_notices"] = serde_json::json!([
        {"kind": "check_failed", "reason": "capacity check failing: claude exit 1", "count": 4},
        {"kind": "disk", "reason": "free disk 1G < 2G at /repo", "count": 1},
        {"kind": "store", "reason": "cannot count open agents: broken record", "count": 2}
    ]);
    let mut snapshot: SidebarSnapshot = serde_json::from_value(value.clone()).unwrap();
    snapshot.now = fixed_now();
    let wide = snapshot_to_screen(&snapshot, 110, 24);
    let narrow = snapshot_to_screen(&snapshot, 46, 24);
    value["throttle_notices"] = serde_json::json!([]);
    let mut clear: SidebarSnapshot = serde_json::from_value(value).unwrap();
    clear.now = fixed_now();
    let clear = snapshot_to_screen(&clear, 110, 24);
    let wide_last = wide.lines().last().unwrap();
    let narrow_last = narrow.lines().last().unwrap();
    assert!(
        wide_last.contains(
            "⚠ 4 starts held: capacity check · start held: low disk · 2 starts held: limit check"
        ) && wide_last.contains("? for help")
            && !wide.contains("rimz doctor")
            && !wide.contains("1G < 2G")
            && narrow_last.contains("⚠ 4 starts held · start held · 2 starts held")
            && !clear.contains("starts held"),
        "throttle chips:\n{wide}\n{narrow}\n{clear}"
    );
    for (name, screen) in [
        ("throttle_notices_wide", wide),
        ("throttle_notices_l2", narrow),
        ("throttle_notices_clear", clear),
    ] {
        assert_snapshot(name, screen);
    }
    let theme = Theme::fixed(false);
    let parts = super::super::chrome::footer_parts(
        &snapshot,
        None,
        &selected_ui(),
        &UiState::default(),
        &theme,
    );
    let line = super::super::chrome::footer_line(parts, 110);
    let chip = line
        .spans
        .iter()
        .find(|span| span.content == "4 starts held: capacity check")
        .expect("starts held chip");
    assert_eq!(
        chip.style,
        theme.styled(Component::NoticeStartsHeld, Modifier::empty())
    );
    let alert = Alert::active("unreadable", fixed_now());
    assert!(
        !bottom_chrome_texts(&snapshot, Some(&alert))
            .0
            .iter()
            .any(|line| line.contains("starts held"))
    );
}

#[test]
fn legacy_workflow_parks_do_not_draw_attention_notices() {
    for count in [1, 3] {
        let snapshot = legacy_workflow_snapshot(count);
        for width in [46, 80] {
            let screen = snapshot_to_screen(&snapshot, width, 18);
            assert!(!screen.contains("rimz workflow list"), "{screen}");
            assert!(!screen.contains("runs parked"), "{screen}");
        }
    }
}

fn legacy_workflow_snapshot(count: usize) -> SidebarSnapshot {
    let mut value = serde_json::to_value(snapshot_with(Vec::new())).unwrap();
    value["parked_workflows"] = (1..=count)
        .map(|n| {
            serde_json::json!({
                "run": format!("wf_0190b8172c007000800000000000000{n}"),
                "address": "land#dollar-align",
                "since": fixed_now() - Duration::from_secs(60 * (count + 1 - n) as u64)
            })
        })
        .collect();
    let mut snapshot: SidebarSnapshot = serde_json::from_value(value).unwrap();
    snapshot.now = fixed_now();
    snapshot
}

#[test]
fn render_active_alert_shows_banner_below_snapshot() {
    let snapshot = snapshot_with(Vec::new());
    let alert = Alert::active(
        "snapshot failed: store not found",
        fixed_now() - Duration::from_secs(8),
    );

    assert_snapshot(
        "degraded_banner",
        snapshot_to_screen_with_alert(&snapshot, Some(&alert), 80, 18),
    );
}
#[test]
fn render_no_alert_omits_banner() {
    let snapshot = snapshot_with(Vec::new());
    let rendered = snapshot_to_screen_with_alert(&snapshot, None, 80, 18);
    assert!(
        !rendered.contains("sidebar degraded"),
        "no alert must not render the banner:\n{rendered}"
    );
}

#[test]
fn render_truth_degraded_notice_keeps_room_chrome() {
    let mut snapshot = snapshot_with(Vec::new());
    snapshot.truth_degraded = Some(crate::store::snapshot::TruthNotice {
        carried: 2,
        since_ms: (fixed_now() - Duration::from_secs(8)).as_millisecond() as u64,
        pane_ids: Vec::new(),
    });
    let rendered = snapshot_to_screen_with_alert(&snapshot, None, 80, 18);
    let last = rendered.lines().last().unwrap();

    assert!(last.contains("⚠ 2 panes stale 8s"), "{rendered}");
    assert!(last.contains("? for help"), "{rendered}");

    snapshot.truth_degraded.as_mut().unwrap().carried = 1;
    let one = snapshot_to_screen_with_alert(&snapshot, None, 80, 18);
    assert!(
        one.lines().last().unwrap().contains("⚠ 1 pane stale 8s"),
        "{one}"
    );
}

#[test]
fn bottom_chrome_active_alert_suppresses_dashboard_store_and_snapshot_badges() {
    let mut snapshot = snapshot_with(Vec::new());
    snapshot.stall = serde_json::from_value(serde_json::json!([
        {"resource":"memory", "percent":34, "phase":"active"}
    ]))
    .unwrap();
    snapshot.providers = vec![provider_panel(
        "claude",
        "Claude",
        173,
        true,
        true,
        Some((25, 40)),
    )];
    snapshot.value_tally = Some(bottom_tally().into());
    let alert = Alert::active("snapshot failed", snapshot.now);

    let (lines, hits) = bottom_chrome_texts(&snapshot, Some(&alert));
    assert_eq!(
        lines.len(),
        1,
        "active alarm owns one footer row: {lines:?}"
    );
    let text = lines[0].trim();

    assert!(text.starts_with("⚠ sidebar degraded 0s: "), "{text}");
    assert!(text.ends_with('?'), "{text}");
    assert!(!text.contains("Claude"), "{text}");
    assert!(!text.contains("W:"), "{text}");
    assert!(!text.contains("stall"), "{text}");
    assert!(hits.is_empty());
}

#[test]
fn active_alert_suppresses_truth_degraded_notice() {
    let mut snapshot = snapshot_with(Vec::new());
    snapshot.truth_degraded = Some(crate::store::snapshot::TruthNotice {
        carried: 1,
        since_ms: snapshot.now.as_millisecond() as u64,
        pane_ids: Vec::new(),
    });
    let alert = Alert::active("snapshot failed", snapshot.now);

    let (lines, _) = bottom_chrome_texts(&snapshot, Some(&alert));
    let text = lines.join("\n");

    assert!(text.contains("sidebar degraded 0s"), "{text}");
    assert!(!text.contains("pane stale"), "{text}");
}

#[test]
fn render_gate_hold_notice_keeps_room_chrome() {
    let snapshot = snapshot_with(Vec::new());
    let ui = ViewState {
        selected_index: Some(0),
        ..Default::default()
    };
    let pane_ui = UiState {
        gate_held: true,
        ..UiState::default()
    };

    let (lines, _) = bottom_chrome_texts_with_ui(&snapshot, None, &ui, &pane_ui);
    let last = lines.last().unwrap();

    assert!(last.contains("⚠ pane updates held"), "{lines:?}");
    assert!(last.contains("? for help"), "{lines:?}");
    assert!(!last.contains("empty pane frame"), "{lines:?}");
}

#[test]
fn active_alert_suppresses_gate_hold_notice() {
    let snapshot = snapshot_with(Vec::new());
    let ui = ViewState {
        selected_index: Some(0),
        ..Default::default()
    };
    let pane_ui = UiState {
        gate_held: true,
        ..UiState::default()
    };
    let alert = Alert::active("snapshot failed", snapshot.now);

    let (lines, _) = bottom_chrome_texts_with_ui(&snapshot, Some(&alert), &ui, &pane_ui);
    let text = lines.join("\n");

    assert!(text.contains("sidebar degraded 0s"), "{text}");
    assert!(!text.contains("updates held"), "{text}");
}

#[test]
fn mode_row_shows_only_while_a_viewer_is_in_a_room_mode_directly_above_the_footer() {
    let snapshot = snapshot_with(Vec::new());
    let view = ViewState::default();
    let (normal, _) = bottom_chrome_texts_with_ui(&snapshot, None, &view, &UiState::default());
    assert!(
        !normal.iter().any(|line| line.contains("PREFIX")),
        "{normal:?}"
    );
    let pane_ui = UiState {
        room_modes: vec![crate::pane::RoomMode::Prefix],
        ..UiState::default()
    };
    let (prefix, _) = bottom_chrome_texts_with_ui(&snapshot, None, &view, &pane_ui);
    assert_eq!(prefix.len(), normal.len() + 1, "{prefix:?}");
    assert_eq!(prefix[..normal.len() - 1], normal[..normal.len() - 1]);
    assert_eq!(prefix[prefix.len() - 2].trim(), "PREFIX");
    assert_eq!(prefix.last(), normal.last());
}

#[test]
fn footer_chip_severities_and_no_color_weights_separate_alarm_warning_refusal_and_leftover() {
    use super::super::theme::Component;
    use crate::diag::record::SidebarKeyAction;
    use crate::store::snapshot::SkippedSettings;

    let mut snapshot = snapshot_with(Vec::new());
    snapshot.theme = toml::from_str("alarm=1\ncaution=2\nmuted=3\nfaint=4\n").unwrap();
    snapshot.skipped_settings = Some(SkippedSettings {
        count: 2,
        digest: "aa".into(),
    });

    for no_color in [false, true] {
        let theme = Theme::fixed_for_theme(no_color, &snapshot.theme);
        let expect_style = |component: Component, modifier: Modifier| {
            let style = Style::default().add_modifier(modifier);
            if no_color {
                style
            } else {
                style.fg(theme.component(component))
            }
        };

        // Quiet group: refusal + skipped only -> dim muted lead, regular muted refusal in color
        // (dim under NO_COLOR), dim muted skipped, faint seam.
        let quiet_view = ViewState {
            notice: Some(PaneNotice::Refused(PaneRefusal::NoPreviousCard)),
            ..Default::default()
        };
        let parts = super::super::chrome::footer_parts(
            &snapshot,
            None,
            &quiet_view,
            &UiState::default(),
            &theme,
        );
        let line = super::super::chrome::footer_line(parts, 80);
        let find = |text: &str| {
            line.spans
                .iter()
                .find(|span| span.content == text)
                .unwrap_or_else(|| panic!("missing {text:?} in {line:?}"))
                .style
        };
        assert_eq!(
            find("⚠"),
            expect_style(Component::NoticeLeadQuiet, Modifier::DIM)
        );
        assert_eq!(
            find("no previous card"),
            expect_style(
                Component::NoticeKeyRefused,
                if no_color {
                    Modifier::DIM
                } else {
                    Modifier::empty()
                }
            )
        );
        assert_eq!(
            find(" · "),
            expect_style(
                Component::NoticeSeparator,
                if no_color {
                    Modifier::DIM
                } else {
                    Modifier::empty()
                }
            )
        );
        assert_eq!(
            find("2 settings skipped"),
            expect_style(Component::NoticeSkipped, Modifier::DIM)
        );

        // Warning present directly: lead turns bold caution, failed key chip is regular caution.
        let warn_view = ViewState {
            notice: Some(PaneNotice::Failed {
                action: SidebarKeyAction::Focus,
            }),
            ..Default::default()
        };
        let parts = super::super::chrome::footer_parts(
            &snapshot,
            None,
            &warn_view,
            &UiState::default(),
            &theme,
        );
        let wide = super::super::chrome::footer_line(parts, 80);
        assert_eq!(
            wide.spans.iter().find(|s| s.content == "⚠").unwrap().style,
            expect_style(Component::NoticeLead, Modifier::BOLD)
        );
        assert_eq!(
            wide.spans
                .iter()
                .find(|s| s.content == "focus failed")
                .unwrap()
                .style,
            expect_style(Component::NoticeKeyFailed, Modifier::empty())
        );

        // Warning chip hidden behind +N under a visible refusal: lead still turns bold caution.
        let hidden_warn_ui = UiState {
            gate_held: true,
            ..Default::default()
        };
        let hidden_warn_parts = super::super::chrome::footer_parts(
            &snapshot,
            None,
            &quiet_view,
            &hidden_warn_ui,
            &theme,
        );
        let collapsed = super::super::chrome::footer_line(hidden_warn_parts, 24);
        assert!(
            collapsed
                .spans
                .iter()
                .any(|s| s.content == "no previous card")
                && !collapsed.spans.iter().any(|s| s.content.contains("held")),
            "expected refusal visible with warning hidden behind +N: {collapsed:?}"
        );
        assert_eq!(
            collapsed
                .spans
                .iter()
                .find(|s| s.content == "⚠")
                .unwrap()
                .style,
            expect_style(Component::NoticeLead, Modifier::BOLD)
        );
        assert_eq!(
            collapsed
                .spans
                .iter()
                .find(|s| s.content == " +2")
                .unwrap()
                .style,
            expect_style(Component::NoticeOverflow, Modifier::DIM)
        );

        // Active alarm: bold alarm red.
        let alarm = Alert::active("store not found", fixed_now() - Duration::from_secs(8));
        let parts = super::super::chrome::footer_parts(
            &snapshot,
            Some(&alarm),
            &warn_view,
            &UiState::default(),
            &theme,
        );
        let alarm_line = super::super::chrome::footer_line(parts, 80);
        assert_eq!(
            alarm_line.spans[0].style,
            expect_style(Component::FooterAlarm, Modifier::BOLD)
        );
    }
}

#[test]
fn footer_is_always_the_last_painted_row_in_every_state_with_and_without_pet() {
    use crate::config::keys::sidebar::{SidebarChord, SidebarKey};
    use crate::diag::record::SidebarKeyAction;
    use crate::pane::RoomMode;
    use crate::store::snapshot::{
        HookDrainLag, HookDrainerOutage, HookDrainerOutageAgent, SidebarUpload, SkippedSettings,
        TruthNotice,
    };

    let make_base = |with_pet: bool| {
        let mut snapshot = tabbed_provider_snapshot();
        snapshot.theme.pets.enabled = with_pet;
        snapshot.value_tally = Some(bottom_tally().into());
        let pane_ui = UiState {
            pet: with_pet.then(|| cell_pet(8, 12, "ready")),
            ..UiState::default()
        };
        (snapshot, pane_ui)
    };

    let pending_f = vec![SidebarChord {
        key: SidebarKey::Char('f'),
        ctrl: false,
        alt: false,
    }];

    const WIDTH: u16 = 80;
    const HEIGHT: u16 = 34;
    const LAST_ROW: usize = HEIGHT as usize - 1;

    let render_rows =
        |snapshot: &SidebarSnapshot, alert: Option<&Alert>, view: &ViewState, ui: &UiState| {
            let rows = snapshot_to_rows_with_alert_and_ui(snapshot, alert, view, ui, WIDTH, HEIGHT);
            assert_eq!(rows.len(), usize::from(HEIGHT));
            rows
        };

    for with_pet in [false, true] {
        // 1. Clean state (folded with pet, unfolded without)
        let (snapshot, pane_ui) = make_base(with_pet);
        let rows = render_rows(&snapshot, None, &selected_ui(), &pane_ui);
        assert!(
            rows[LAST_ROW].contains("? for help"),
            "clean (pet={with_pet}): physical row {LAST_ROW} must be footer:\n{}",
            rows.join("\n")
        );

        // 2. Chips present (drainer, drain lag, truth, gate, throttle, skipped, failed key, failed
        //    upload)
        let (mut chips_snap, mut chips_ui) = make_base(with_pet);
        chips_snap.upload = Some(SidebarUpload::Failed {
            reason: "over limit".into(),
        });
        chips_snap.hook_drainer_outage = Some(HookDrainerOutage {
            since: fixed_now() - Duration::from_secs(40),
            agents: vec![HookDrainerOutageAgent {
                agent_kind: crate::ids::AgentKind::new_unchecked("claude"),
                agent_name: None,
            }],
        });
        chips_snap.hook_drain_lag = Some(HookDrainLag {
            since: fixed_now() - Duration::from_secs(180),
            applied_frames: Some(10),
        });
        chips_snap.truth_degraded = Some(TruthNotice {
            carried: 2,
            since_ms: (fixed_now() - Duration::from_secs(8)).as_millisecond() as u64,
            pane_ids: Vec::new(),
        });
        chips_snap.skipped_settings = Some(SkippedSettings {
            count: 2,
            digest: "aa".into(),
        });
        chips_ui.gate_held = true;
        let chips_view = ViewState {
            notice: Some(PaneNotice::Failed {
                action: SidebarKeyAction::Reopen,
            }),
            ..selected_ui()
        };
        let rows = render_rows(&chips_snap, None, &chips_view, &chips_ui);
        let last = &rows[LAST_ROW];
        assert!(
            last.contains('⚠') && last.contains("reopen failed"),
            "chips (pet={with_pet}): footer with chips must be on physical row {LAST_ROW}:\n{}",
            rows.join("\n")
        );
        if !with_pet {
            assert!(
                last.contains('?'),
                "unfolded 80-col footer keeps help:\n{}",
                rows.join("\n")
            );
        }
        // Chips never add rows or unfold a folded pet footer.
        if with_pet {
            let clean_h = compose_lines(
                &snapshot,
                None,
                &selected_ui(),
                &pane_ui,
                &Theme::fixed(false),
                WIDTH,
                HEIGHT,
            )
            .bottom_height;
            let chips_h = compose_lines(
                &chips_snap,
                None,
                &chips_view,
                &chips_ui,
                &Theme::fixed(false),
                WIDTH,
                HEIGHT,
            )
            .bottom_height;
            assert_eq!(
                chips_h, clean_h,
                "chips must not unfold a folded pet footer"
            );
        }

        // 3. Running upload row sits above footer and unfolds a folded pet footer
        let (mut upload_snap, upload_ui) = make_base(with_pet);
        upload_snap.upload = Some(SidebarUpload::Running {
            received: 3,
            total: 8,
        });
        let rows = render_rows(&upload_snap, None, &selected_ui(), &upload_ui);
        assert!(
            rows[LAST_ROW].contains("? for help"),
            "running upload (pet={with_pet}): footer must be on physical row {LAST_ROW}:\n{}",
            rows.join("\n")
        );
        assert!(
            rows[LAST_ROW - 1].contains("(⌃V cancel)"),
            "running upload (pet={with_pet}): upload row directly above footer:\n{}",
            rows.join("\n")
        );

        // 4. Pending keys unfold folded footer and sit directly above footer
        let pending_view = ViewState {
            pending_keys: pending_f.clone(),
            ..selected_ui()
        };
        let rows = render_rows(&snapshot, None, &pending_view, &pane_ui);
        assert!(
            rows[LAST_ROW].contains("? for help"),
            "pending keys (pet={with_pet}): footer must be on physical row {LAST_ROW}:\n{}",
            rows.join("\n")
        );
        assert!(
            rows[LAST_ROW - 1].contains("d done"),
            "pending keys (pet={with_pet}): key row directly above footer:\n{}",
            rows.join("\n")
        );

        // 5. Room mode unfolds folded footer and sits directly above footer
        let mode_ui = UiState {
            room_modes: vec![RoomMode::Prefix],
            ..pane_ui.clone()
        };
        let rows = render_rows(&snapshot, None, &selected_ui(), &mode_ui);
        assert!(
            rows[LAST_ROW].contains("? for help"),
            "room mode (pet={with_pet}): footer must be on physical row {LAST_ROW}:\n{}",
            rows.join("\n")
        );
        assert!(
            rows[LAST_ROW - 1].trim() == "PREFIX",
            "room mode (pet={with_pet}): mode row directly above footer:\n{}",
            rows.join("\n")
        );

        // 6. Running upload + key row together: blank, upload, key row, footer
        let rows = render_rows(&upload_snap, None, &pending_view, &mode_ui);
        assert!(
            rows[LAST_ROW].contains("? for help"),
            "upload+key (pet={with_pet}): footer must be on physical row {LAST_ROW}:\n{}",
            rows.join("\n")
        );
        assert!(
            rows[LAST_ROW - 1].contains("PREFIX") && rows[LAST_ROW - 1].contains("d done"),
            "upload+key (pet={with_pet}): key row directly above footer:\n{}",
            rows.join("\n")
        );
        assert!(
            rows[LAST_ROW - 2].contains("(⌃V cancel)"),
            "upload+key (pet={with_pet}): upload row above key row:\n{}",
            rows.join("\n")
        );
        assert!(
            rows[LAST_ROW - 3].trim().is_empty(),
            "upload+key (pet={with_pet}): blank above upload row:\n{}",
            rows.join("\n")
        );

        // 7. Active alarm (with key chip + room mode): alarm footer is last, key row directly above
        let alarm = Alert::active("store not found", fixed_now() - Duration::from_secs(8));
        let rows = render_rows(&upload_snap, Some(&alarm), &chips_view, &mode_ui);
        let screen = rows.join("\n");
        let last = &rows[LAST_ROW];
        assert!(
            last.contains("⚠ sidebar degraded 8s: store not found")
                && last.contains("reopen failed")
                && last.contains("? for help"),
            "alarm (pet={with_pet}): alarm footer must be on physical row {LAST_ROW}:\n{screen}"
        );
        assert!(
            rows[LAST_ROW - 1].trim() == "PREFIX",
            "alarm (pet={with_pet}): key row sits above alarm footer:\n{screen}"
        );
        assert!(
            !screen.contains("(⌃V cancel)"),
            "alarm (pet={with_pet}): running upload is hidden under active alarm:\n{screen}"
        );
    }
}

#[test]
fn footer_chip_ladder_walks_down_monotonically_and_matches_design_frames() {
    use crate::store::snapshot::{
        HookDrainLag, SidebarLinkFreshness, SidebarLinkHealth, SidebarPresence, SidebarStallItem,
        SidebarStallPhase, SidebarStallResource, SkippedSettings,
    };

    let mut value = serde_json::to_value(snapshot_with(Vec::new())).unwrap();
    value["throttle_notices"] = serde_json::json!([
        {"kind": "check_failed", "reason": "capacity check failing: claude exit 1", "count": 4}
    ]);
    let mut snapshot: SidebarSnapshot = serde_json::from_value(value).unwrap();
    snapshot.now = fixed_now();
    snapshot.hook_drain_lag = Some(HookDrainLag {
        since: fixed_now() - Duration::from_secs(180),
        applied_frames: Some(400),
    });
    snapshot.skipped_settings = Some(SkippedSettings {
        count: 2,
        digest: "aa".into(),
    });
    snapshot.stall = vec![
        SidebarStallItem {
            resource: SidebarStallResource::Memory,
            percent: 34,
            phase: SidebarStallPhase::Active,
        },
        SidebarStallItem {
            resource: SidebarStallResource::Cpu,
            percent: 81,
            phase: SidebarStallPhase::Active,
        },
    ];
    snapshot.presence = Some(SidebarPresence::Detached);

    let view = selected_ui();
    let ui = UiState::default();
    let theme = Theme::fixed(true);

    for bad_link in [false, true] {
        snapshot.link = Some(SidebarLinkHealth {
            rtt_ms: Some(if bad_link { 950 } else { 210 }),
            miss_pct: if bad_link { 30 } else { 0 },
            tier: if bad_link {
                crate::ids::LinkTier::Bad
            } else {
                crate::ids::LinkTier::Good
            },
            freshness: SidebarLinkFreshness::Fresh,
            sampled_at_ms: 1_700_000_000_000,
        });

        let render_at = |pane_width: usize| -> String {
            let block = build_bottom_chrome(
                &snapshot,
                None,
                &theme,
                pane_width,
                &view,
                &ui,
                &view.visible_roster(&snapshot),
                None,
            );
            block
                .lines
                .last()
                .unwrap()
                .to_string()
                .strip_prefix(' ')
                .unwrap()
                .trim_end()
                .to_owned()
        };

        // Design §9 frame (b) exact widths
        if !bad_link {
            assert_eq!(
                render_at(80),
                "⇄  ⧗ stall mem 34% · cpu 81%  ⚠ drain 3m · 4 starts held · 2 skipped         ?"
            );
            assert_eq!(
                render_at(64),
                "⇄  ⧗ stall mem 34% +cpu  ⚠ drain 3m · 4 starts held +1       ?"
            );
            assert_eq!(
                render_at(46),
                "⇄  ⧗ stall mem 34% +cpu  ⚠ drain 3m +2     ?"
            );
            assert_eq!(render_at(32), "⇄  ⧗ mem 34% +1  ⚠ drain 3m +2");
            assert_eq!(render_at(24), "⇄  ⧗ mem 34% +1  ⚠   ?");

            // Exact drop widths (±1 column) across every new chip and stall step.
            for (first_drop, before_has, after_has, after_lacks) in [
                (
                    104,
                    "drain 3m behind",
                    "drain 3m · 4 starts held · 2 skipped",
                    "behind",
                ),
                (64, "2 skipped", "4 starts held +1", "2 skipped"),
                (55, "4 starts held +1", "drain 3m +2", "4 starts held"),
                (31, "drain 3m +2", "⧗ mem 34% +1  ⚠", "drain 3m"),
                (19, "mem 34%", "⇄  ⧗  ⚠", "mem 34%"),
            ] {
                let wider = render_at(first_drop + 1);
                let at = render_at(first_drop);
                let narrower = render_at(first_drop - 1);
                assert!(
                    wider.contains(before_has),
                    "pane_width={}: expected {before_has:?} in {wider:?}",
                    first_drop + 1
                );
                for (w, line) in [(first_drop, &at), (first_drop - 1, &narrower)] {
                    assert!(
                        line.contains(after_has) && !line.contains(after_lacks),
                        "pane_width={w}: expected {after_has:?} without {after_lacks:?} in {line:?}"
                    );
                }
            }
        } else {
            assert_eq!(
                render_at(80),
                "⇄ 950ms 30%  ⧗ stall mem 34% · cpu 81%  ⚠ drain 3m · 4 starts held · 2 skipped"
            );
            assert_eq!(
                render_at(64),
                "⇄ 950ms 30%  ⧗ stall mem 34% +cpu  ⚠ drain 3m +2             ?"
            );
            assert_eq!(
                render_at(46),
                "⇄ 950ms 30%  ⧗ mem 34% +1  ⚠ drain 3m +2   ?"
            );
            assert_eq!(render_at(32), "⇄ 950ms 30%  ⧗ mem 34% +1  ⚠");
            assert_eq!(render_at(24), "⇄ 950ms 30%  ⧗  ⚠    ?");
        }

        // Walk down one column at a time: every element drawn at `w` is drawn at `w + 1`.
        let features = |line: &str| {
            [
                line.contains("zᶻ away"),
                line.contains("? for help"),
                line.contains(if bad_link { "950ms 30%" } else { "210ms" }),
                line.contains("drain 3m behind"),
                line.contains("capacity check"),
                line.contains("2 settings skipped"),
                line.contains("cpu 81%"),
                line.contains("2 settings skipped") || line.contains("2 skipped"),
                line.contains("4 starts held"),
                line.contains("cpu 81%") || line.contains("+cpu"),
                line.contains("stall"),
                line.contains("drain 3m"),
                line.contains("mem 34%"),
            ]
        };
        let mut prev = features(&render_at(140));
        for pane_width in (18..140).rev() {
            let line = render_at(pane_width);
            assert!(
                layout::text_width(&line) <= pane_width - 2,
                "overflow at pane_width={pane_width}: {line:?}"
            );
            let curr = features(&line);
            for (idx, (had, has)) in prev.iter().zip(curr.iter()).enumerate() {
                assert!(
                    !(*has && !*had),
                    "feature {idx} reappeared walking down to pane_width={pane_width} (bad_link={bad_link}): {line:?}"
                );
            }
            prev = curr;
        }
    }
}

#[test]
fn active_alarm_footer_walks_down_monotonically_and_matches_design_frame_c() {
    use crate::diag::record::SidebarKeyAction;

    let snapshot = snapshot_with(Vec::new());
    let alarm = Alert::active("store not found", fixed_now() - Duration::from_secs(8));
    let theme = Theme::fixed(true);
    let ui = UiState::default();

    let render_at = |pane_width: usize, view: &ViewState| -> String {
        let block = build_bottom_chrome(
            &snapshot,
            Some(&alarm),
            &theme,
            pane_width,
            view,
            &ui,
            &view.visible_roster(&snapshot),
            None,
        );
        assert_eq!(block.lines.len(), 1, "alarm footer is always one row");
        block.lines[0]
            .to_string()
            .strip_prefix(' ')
            .unwrap()
            .trim_end()
            .to_owned()
    };

    // Frame (c) without key chip
    let plain = selected_ui();
    assert_eq!(
        render_at(80, &plain),
        "⚠ sidebar degraded 8s: store not found                              ? for help"
    );
    assert_eq!(
        render_at(64, &plain),
        "⚠ sidebar degraded 8s: store not found              ? for help"
    );
    assert_eq!(
        render_at(46, &plain),
        "⚠ sidebar degraded 8s: store not found     ?"
    );
    assert_eq!(
        render_at(40, &plain),
        "⚠ sidebar degraded 8s: store not f…  ?"
    );
    assert_eq!(render_at(32, &plain), "⚠ sidebar degraded 8s        ?");
    assert_eq!(render_at(24, &plain), "⚠ degraded 8s        ?");

    // With key chip: walk down monotonically from 100 to 4
    let with_key = ViewState {
        notice: Some(PaneNotice::Failed {
            action: SidebarKeyAction::Reopen,
        }),
        ..selected_ui()
    };
    assert!(
        render_at(80, &with_key)
            .starts_with("⚠ sidebar degraded 8s: store not found · reopen failed")
            && render_at(80, &with_key).ends_with("? for help")
    );
    // Exact drop widths (±1 column) across every alarm ladder step.
    for (first_drop, before_has, after_has, after_lacks) in [
        (67, "reopen failed", "? for help", "reopen failed"),
        (51, "? for help", "store not found", "? for help"),
        (42, "store not found", "…", "store not found"),
        (35, "store n…", "⚠ sidebar degraded 8s", "8s:"),
        (25, "sidebar degraded", "⚠ degraded 8s", "sidebar"),
        (17, "?", "⚠ degraded 8s", "?"),
        (14, "8s", "⚠ degraded", "8s"),
        (11, "degraded", "⚠", "degraded"),
    ] {
        let wider = render_at(first_drop + 1, &with_key);
        let at = render_at(first_drop, &with_key);
        let narrower = render_at(first_drop - 1, &with_key);
        assert!(
            wider.contains(before_has),
            "alarm pane_width={}: expected {before_has:?} in {wider:?}",
            first_drop + 1
        );
        for (w, line) in [(first_drop, &at), (first_drop - 1, &narrower)] {
            assert!(
                line.contains(after_has) && !line.contains(after_lacks),
                "alarm pane_width={w}: expected {after_has:?} without {after_lacks:?} in {line:?}"
            );
        }
    }
    let features = |line: &str| {
        [
            line.contains("reopen failed"),
            line.contains("? for help"),
            line.contains("store not found"),
            line.contains("8s:"),
            line.contains("sidebar degraded"),
            line.contains("8s"),
            line.contains("degraded"),
            line.contains('⚠'),
        ]
    };
    let mut prev = features(&render_at(100, &with_key));
    for pane_width in (4..100).rev() {
        let line = render_at(pane_width, &with_key);
        assert!(
            layout::text_width(&line) <= pane_width - 2,
            "alarm overflow at pane_width={pane_width}: {line:?}"
        );
        let curr = features(&line);
        for (idx, (had, has)) in prev.iter().zip(curr.iter()).enumerate() {
            assert!(
                !(*has && !*had),
                "alarm feature {idx} reappeared walking down to pane_width={pane_width}: {line:?}"
            );
        }
        prev = curr;
    }
}
