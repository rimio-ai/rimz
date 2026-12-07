//! Resize holds keep a grow from painting torn width.

use super::*;

#[test]
fn resize_hold_releases_only_on_a_post_engage_pane_stamp() {
    // The hold engages at pane stamp 100; only a pull observed after that
    // proves the resize verdict landed. A producer fold requested for fresh
    // panes before the grow can land after it still counting the closed
    // sibling; its pre-engage stamp keeps the hold, so no wide frame paints.
    for (observed_at_ms, source, releases) in [
        (101, SnapshotSource::Cached, true),
        (99, SnapshotSource::Cached, false),
        (101, SnapshotSource::Produced, true),
        (99, SnapshotSource::Produced, false),
    ] {
        let mut rig = Rig::new();
        rig.view().ctx().current = agent_snapshot(&rig.ws);
        rig.state.pane.self_close.seen_sibling = true;
        rig.state.pane.paint_hold.engage(Instant::now(), 100);

        let snapshot = agent_snapshot_observed(&rig.ws, observed_at_ms);
        rig.fold(snapshot, source);

        assert_eq!(
            !rig.state.pane.paint_hold.is_engaged(),
            releases,
            "{source:?} pane stamp {observed_at_ms} against an engage at 100"
        );
    }
}

#[test]
fn resize_hold_releases_on_escape_hatch_accepting_post_engage_stamp() {
    let mut rig = Rig::new();
    let mut prior = agent_snapshot(&rig.ws);
    prior.panes_observed_at_ms = Some(90);
    rig.view().ctx().current = prior;
    rig.state.pane.paint_hold.engage(Instant::now(), 100);

    let snapshot = process_snapshot(&rig.ws, 150);
    rig.fold(snapshot, SnapshotSource::Cached);
    assert!(
        rig.state.pane.paint_hold.is_engaged(),
        "the rejected fold stays held"
    );
    assert_eq!(rig.view().ctx().gate.reject_streak, 1);
    assert_eq!(
        rig.view()
            .ctx()
            .overlay_baseline
            .as_ref()
            .and_then(|snapshot| snapshot.panes_observed_at_ms),
        Some(150),
        "the held incoming pull becomes the lazy realtime baseline"
    );

    let snapshot = process_snapshot(&rig.ws, 151);
    rig.fold(snapshot, SnapshotSource::Cached);
    assert!(
        rig.state.pane.paint_hold.is_engaged(),
        "the second rejected fold still stays held"
    );
    assert_eq!(rig.view().ctx().gate.reject_streak, 2);
    let now_ms = jiff::Timestamp::now().as_millisecond();
    rig.view().ctx().gate.rejecting_since =
        Some(jiff::Timestamp::from_millisecond(now_ms - 1_000).unwrap());

    let snapshot = process_snapshot(&rig.ws, 152);
    rig.fold(snapshot, SnapshotSource::Cached);
    assert!(
        !rig.state.pane.paint_hold.is_engaged(),
        "the escape-hatch accepted fold releases by pane stamp"
    );
    assert!(
        rig.view().ctx().overlay_baseline.is_none(),
        "an accepted overlay-free pull releases the full baseline"
    );
}

#[test]
fn arm_paint_hold_on_grow_engages_only_beyond_the_legitimate_width() {
    // (label, prev width, sibling seen, grow to, arms)
    let cases = [
        ("grow beyond the cap arms the hold", 60, true, 120, true),
        (
            "same-width paint does not arm the hold",
            120,
            true,
            120,
            false,
        ),
        ("shrink paint does not arm the hold", 120, true, 60, false),
        (
            "startup grow paints immediately before any sibling has been observed",
            60,
            false,
            120,
            false,
        ),
    ];

    for (label, prev_width, seen_sibling, grow_to, arms) in cases {
        let mut rig = Rig::new();
        rig.state.pane.prev_width = Some(prev_width);
        rig.state.pane.self_close.seen_sibling = seen_sibling;

        assert_eq!(
            rig.state.arm_paint_hold_on_grow(grow_to, Instant::now()),
            arms,
            "{label}"
        );
        assert_eq!(rig.state.pane.paint_hold.is_engaged(), arms, "{label}");
        assert_eq!(
            rig.state.pane.prev_width,
            Some(prev_width),
            "resize wakeup still owns prev_width advancement: {label}"
        );
    }
}

#[test]
fn attach_sized_grow_repaints_with_a_seen_sibling() {
    let mut rig = Rig::new().width(57);
    rig.state.pane.prev_width = Some(10);
    rig.state.pane.self_close.seen_sibling = true;
    rig.state.pane.last_heartbeat = Some(Instant::now());

    rig.state
        .on_resize(&mut rig.terminal, Some(57))
        .expect("handle attach resize");

    assert_eq!(
        rig.state.pane.last_heartbeat, None,
        "a resize restamps the heartbeat's pane size on this pass"
    );
    assert!(
        !rig.state.pane.paint_hold.is_engaged(),
        "a grow within the legitimate cap paints immediately"
    );
    assert!(
        !rig.state.pane.dirty,
        "the resize wakeup repaints synchronously"
    );
    assert_eq!(rig.state.pane.prev_width, Some(57));
    assert!(
        rig.next_request()
            .expect("fresh pane request")
            .is_fresh_panes()
    );
}

#[test]
fn empty_close_suppresses_widened_paint_until_exit() {
    let mut rig = Rig::new();
    rig.view().ctx().current = agent_snapshot(&rig.ws);
    rig.state.pane.self_close.seen_sibling = true;
    rig.state.pane.paint_hold.engage(Instant::now(), 100);

    let mut empty = agent_snapshot_observed(&rig.ws, 200);
    empty.own_view = Some(empty_own_view());
    rig.fold(empty, SnapshotSource::Produced);

    assert!(
        rig.state.pane.should_exit,
        "seen-sibling zero exits on the producer-verified empty fold"
    );
    assert!(
        !rig.state.pane.self_close.confirming_empty(),
        "seen-sibling empty tabs skip the confirm window"
    );

    rig.paint(true);

    assert!(
        rig.state.pane.dirty,
        "the closing fold suppresses full-width paint instead of clearing dirty"
    );
}

#[test]
fn resize_reprobe_adopts_probed_pet_render_caps() {
    let enabled = PixelRenderCaps {
        pixel_transport: true,
        kitty_clients: true,
    };

    for (label, initial, probed) in [
        (
            "upgrade from the default",
            PixelRenderCaps::default(),
            enabled,
        ),
        (
            "downgrade from enabled",
            enabled,
            PixelRenderCaps::default(),
        ),
    ] {
        let mut rig = Rig::new();
        rig.state.pane.paint.set_caps(initial);
        let mut observed = None;

        rig.state.refresh_pet_render_caps_with(
            crate::MuxName::Tmux,
            "rimz-test",
            &rig.terminal,
            |mux, session, _| {
                observed = Some((mux, session.to_owned()));
                probed
            },
        );

        assert_eq!(
            observed,
            Some((crate::MuxName::Tmux, "rimz-test".to_owned())),
            "the probe receives the live mux and session: {label}"
        );
        assert_eq!(rig.state.pane.paint.caps(), probed, "{label}");
    }
}

#[test]
fn stale_tmux_caps_reprobe_is_bounded_and_adopts_changes() {
    let mut rig = Rig::new();
    let enabled = PixelRenderCaps {
        pixel_transport: true,
        kitty_clients: true,
    };
    let stale = std::time::Instant::now() + std::time::Duration::from_secs(11);

    assert!(rig.state.refresh_pet_render_caps_if_stale_with(
        crate::MuxName::Tmux,
        "rimz-test",
        stale,
        &mut rig.terminal,
        |_, _, _| enabled,
    ));
    assert_eq!(rig.state.pane.paint.caps(), enabled);
    assert!(!rig.state.refresh_pet_render_caps_if_stale_with(
        crate::MuxName::Tmux,
        "rimz-test",
        stale,
        &mut rig.terminal,
        |_, _, _| panic!("fresh caps must not re-probe"),
    ));
    assert!(!rig.state.refresh_pet_render_caps_if_stale_with(
        crate::MuxName::Zellij,
        "rimz-test",
        stale + std::time::Duration::from_secs(11),
        &mut rig.terminal,
        |_, _, _| panic!("Zellij caps must not re-probe"),
    ));
}

#[test]
fn resize_caps_probe_waits_for_quiet_and_dirties_the_changed_frame() {
    // Every instant handed to the refresh is taken from the deadline the resize
    // armed, never from the clock: the settle window is already running while
    // `on_resize` paints. The clock read before each resize only bounds that
    // deadline from below, which is what holds the window's length.
    assert_ne!(RESIZE_CAPS_SETTLE, Duration::ZERO);
    let mut rig = Rig::new();
    let armed = |rig: &Rig| {
        rig.state
            .pane
            .caps_refresh_deadline
            .expect("a resize arms the caps deadline")
    };
    for _ in 0..3 {
        let before = Instant::now();
        rig.state.on_resize(&mut rig.terminal, Some(40)).unwrap();
        let deadline = armed(&rig);
        assert!(
            deadline >= before + RESIZE_CAPS_SETTLE,
            "a resize arms a full settle window"
        );
        assert!(!rig.state.refresh_pet_render_caps_if_stale_with(
            crate::MuxName::Tmux,
            "rimz-test",
            deadline - Duration::from_nanos(1),
            &mut rig.terminal,
            |_, _, _| panic!("resize burst must not probe yet"),
        ));
    }
    rig.state.pane.dirty = false;
    let enabled = PixelRenderCaps {
        pixel_transport: true,
        kitty_clients: true,
    };
    let settled = armed(&rig);
    assert!(rig.state.refresh_pet_render_caps_if_stale_with(
        crate::MuxName::Tmux,
        "rimz-test",
        settled,
        &mut rig.terminal,
        |_, _, _| enabled,
    ));
    assert!(rig.state.pane.dirty);
    assert!(!rig.state.refresh_pet_render_caps_if_stale_with(
        crate::MuxName::Tmux,
        "rimz-test",
        settled,
        &mut rig.terminal,
        |_, _, _| panic!("settled burst must probe only once"),
    ));
}

#[test]
fn settled_resize_probe_dirties_the_frame_when_only_the_cell_aspect_changed() {
    let mut rig = Rig::new();
    let probed = rig.terminal.backend().cell_aspect();
    let stale = match probed {
        Some(_) => None,
        None => crate::config::CellAspect::from_ratio(2.0),
    };
    rig.state.pane.paint.set_probed_aspect(stale);
    rig.state.on_resize(&mut rig.terminal, Some(40)).unwrap();
    rig.state.pane.dirty = false;
    let caps = rig.state.pane.paint.caps();

    assert!(rig.state.refresh_pet_render_caps_if_stale_with(
        crate::MuxName::Tmux,
        "rimz-test",
        Instant::now() + Duration::from_millis(510),
        &mut rig.terminal,
        |_, _, _| caps,
    ));
    assert!(rig.state.pane.dirty);
}

fn zellij_pixel_snapshot(ws: &WorkspaceId, pets_enabled: bool) -> SidebarSnapshot {
    let mut snapshot = agent_snapshot(ws);
    snapshot.theme.mode = crate::config::ThemeMode::Truecolor;
    snapshot.theme.pets.enabled = pets_enabled;
    snapshot.theme.pets.pet = "codex".to_owned();
    snapshot.theme.pets.glyphs = crate::config::PetsGlyphMode::Pixel;
    let mut panel = crate::sidebar::test_support::provider_panel(
        "codex",
        vec![crate::agents::RateLimitWindow {
            used_percentage: Some(45),
            duration_mins: Some(300),
            resets_at: Some(jiff::Timestamp::from_second(3600).unwrap()),
            ..Default::default()
        }],
    );
    panel.art = crate::agents::emblem_for("codex").lines;
    panel.color_rgb = Some((0x10, 0xa3, 0x7f));
    snapshot.providers = vec![panel];
    let card = std::sync::Arc::make_mut(
        &mut std::sync::Arc::make_mut(&mut snapshot.worktree_groups)[0].rows,
    )[0]
    .as_agent_mut()
    .unwrap();
    card.usage.context_pct = Some(55);
    card.usage.context_window = Some(200_000);
    snapshot
}

static ZELLIJ_TEST_WINDOW: std::sync::Mutex<(u16, u16, u16, u16)> =
    std::sync::Mutex::new((44, 24, 352, 384));

fn zellij_test_window() -> std::io::Result<ratatui::backend::WindowSize> {
    let (cols, rows, xpixel, ypixel) = *ZELLIJ_TEST_WINDOW.lock().unwrap();
    Ok(ratatui::backend::WindowSize {
        columns_rows: ratatui::layout::Size::new(cols, rows),
        pixels: ratatui::layout::Size::new(xpixel, ypixel),
    })
}

fn set_zellij_test_window(cols: u16, rows: u16, xpixel: u16, ypixel: u16) {
    *ZELLIJ_TEST_WINDOW.lock().unwrap() = (cols, rows, xpixel, ypixel);
}

struct FileDrain {
    file: std::fs::File,
    seen: usize,
}

impl FileDrain {
    fn drain(&mut self) -> Vec<u8> {
        written_since(&self.file, &mut self.seen)
    }
}

fn zellij_file_rig(
    cols: u16,
    rows: u16,
    snapshot: SidebarSnapshot,
) -> (super::scroll::SharedPanes, FileDrain) {
    set_zellij_test_window(cols, rows, cols * 8, rows * 16);
    let mut pair = super::scroll::SharedPanes::new(crate::MuxName::Zellij);
    pair.snapshot = snapshot.clone();
    pair.sample(&[(1, 0)]);
    let file = tempfile::tempfile().unwrap();
    let backend =
        PaneBackend::ambient(file.try_clone().unwrap().into(), zellij_test_window).unwrap();
    let rig = &mut pair.panes[0];
    rig.terminal = Terminal::new(backend).unwrap();
    rig.state.with_view_for_test(Route::READ, |_, v| {
        v.context.current = snapshot;
    });
    (pair, FileDrain { file, seen: 0 })
}

#[test]
fn zellij_kitty_query_enables_cursor_addressed_meters_and_logos_while_pets_stay_cells() {
    use crate::sidebar_pane::pixel::{BEGIN_SYNC, END_SYNC};

    let caps = crate::sidebar_pane::pixel::probe::RoomCaps::default().detect(
        crate::MuxName::Zellij,
        "rimz-test",
        PixelRenderCaps::default(),
        &PaneId::from_parts(crate::MuxName::Zellij, "sidebar_test"),
    );
    assert_eq!(caps, PixelRenderCaps::default());

    for glyphs in [
        crate::config::PetsGlyphMode::Auto,
        crate::config::PetsGlyphMode::Pixel,
        crate::config::PetsGlyphMode::Sextant,
    ] {
        assert_eq!(
            crate::sidebar_pane::pets::effective_render_tier(
                glyphs,
                crate::config::PixelMode::Auto,
                caps,
                true,
            ),
            crate::sidebar_pane::pets::PetRenderTier::Cell,
            "{glyphs:?} must stay cell art under Zellij"
        );
    }

    let ws = workspace();
    let snapshot = zellij_pixel_snapshot(&ws, false);
    let (mut pair, mut pty) = zellij_file_rig(44, 24, snapshot.clone());
    let now = pair.clock.now();
    let rig = &mut pair.panes[0];

    // Unprobed Zellij stays cells with no pixel slot.
    rig.state.draw_frame(&mut rig.terminal, now, false).unwrap();
    assert!(rig.state.pane.ui.meter_pixels.is_none());
    assert!(!rig.state.pane.paint.holds_slot());
    let unprobed = String::from_utf8_lossy(&pty.drain()).into_owned();
    assert!(!unprobed.contains("\x1b_G"), "no graphics before OK reply");

    // KittyQueryReply { supported: true } enables cursor-addressed meters and logos.
    rig.state
        .on_wakeup(
            &mut rig.terminal,
            Wakeup::KittyQueryReply { supported: true },
        )
        .unwrap();
    assert!(rig.state.pane.paint.zellij_kitty());
    assert!(rig.state.pane.dirty);

    // Resize re-detect must never clobber Zellij's kitty capability.
    rig.state.refresh_pet_render_caps_with(
        crate::MuxName::Zellij,
        "rimz-test",
        &rig.terminal,
        |_, _, _| PixelRenderCaps::default(),
    );
    assert!(
        rig.state.pane.paint.zellij_kitty(),
        "RoomCaps::detect must not clobber zellij_kitty"
    );

    // Paint with pets enabled too: pets stay Cell while meters take a slot.
    let with_pets = zellij_pixel_snapshot(&ws, true);
    rig.state.with_view_for_test(Route::READ, |_, v| {
        v.context.current = with_pets;
    });
    rig.state.draw_frame(&mut rig.terminal, now, false).unwrap();
    assert!(rig.state.pane.paint.holds_slot());
    assert!(
        !matches!(
            rig.state.pane.ui.pet.as_ref().and_then(|p| p.body.as_ref()),
            Some(crate::sidebar_pane::pets::PetBody::Pixel(_))
        ),
        "pets must stay Cell under Zellij even when kitty query replied OK"
    );
    let _ = pty.drain();

    // Switch back to logo dashboard (pets off), settle logo mark, paint, and verify wire bytes.
    rig.state.with_view_for_test(Route::READ, |_, v| {
        v.context.current = snapshot.clone();
    });
    rig.state.draw_frame(&mut rig.terminal, now, false).unwrap();
    assert!(
        rig.state
            .pane
            .ui
            .meter_pixels
            .as_mut()
            .expect("meter pixels")
            .logos
            .settle(Duration::from_secs(10))
    );
    let _ = pty.drain();
    // Force a full clear + repaint so text, context meter, budget bar, and logo all appear in one
    // frame.
    rig.state.pane.ui.clear_pending = true;
    rig.state.draw_frame(&mut rig.terminal, now, false).unwrap();
    let frame = String::from_utf8_lossy(&pty.drain()).into_owned();
    assert!(
        frame.starts_with(std::str::from_utf8(BEGIN_SYNC).unwrap())
            && frame.ends_with(std::str::from_utf8(END_SYNC).unwrap()),
        "graphics frame carries one mode-2026 bracket"
    );
    assert_eq!(frame.matches("\x1b[?2026h").count(), 1, "one sync begin");
    assert_eq!(frame.matches("\x1b[?2026l").count(), 1, "one sync end");
    assert!(!frame.contains("U=1"), "no U=1 in Zellij: {frame}");
    assert!(
        !frame.contains('\u{10eeee}'),
        "no U+10EEEE placeholder cells in Zellij"
    );
    let first_graphics = frame.find("\x1b_G").expect("kitty graphics in frame");
    let text_pos = frame.find("codex").expect("dashboard text in frame");
    assert!(
        text_pos < first_graphics,
        "all graphics bytes stay after text inside the mode-2026 bracket"
    );
    assert!(
        frame.contains("a=p,") && frame.contains(",C=1,q=2;"),
        "cursor-addressed placement with C=1,q=2: {frame}"
    );
    let base = 0x520000_u32;
    let placed_ids: Vec<u32> = frame
        .split("\x1b_G")
        .skip(1)
        .filter_map(|chunk| {
            let control = chunk.split(';').next()?;
            if !control.starts_with("a=p,") {
                return None;
            }
            control
                .split(',')
                .find_map(|kv| kv.strip_prefix("i=")?.parse::<u32>().ok())
        })
        .collect();
    assert!(
        placed_ids
            .iter()
            .any(|id| (0x100..0x200).contains(&((id - base) % 0x200))),
        "meters/budget bars are placed: {placed_ids:x?}"
    );
    assert!(
        placed_ids
            .iter()
            .any(|id| (0x80..0xc0).contains(&((id - base) % 0x200))),
        "provider logo is placed: {placed_ids:x?}"
    );

    // pixel = "off" deletes placements and returns to cells.
    let mut off = snapshot.clone();
    off.theme.display.pixel = crate::config::PixelMode::Off;
    rig.state.with_view_for_test(Route::READ, |_, v| {
        v.context.current = off;
    });
    rig.state.draw_frame(&mut rig.terminal, now, false).unwrap();
    let off_bytes = String::from_utf8_lossy(&pty.drain()).into_owned();
    assert!(
        off_bytes.contains("a=d,d=I,"),
        "pixel=off deletes placements: {off_bytes}"
    );
    assert!(rig.state.pane.ui.meter_pixels.is_none());

    // Turn pixel back on, place again, then KittyQueryReply { supported: false } deletes all.
    rig.state.with_view_for_test(Route::READ, |_, v| {
        v.context.current = snapshot;
    });
    rig.state.draw_frame(&mut rig.terminal, now, false).unwrap();
    let _ = pty.drain();
    rig.state
        .on_wakeup(
            &mut rig.terminal,
            Wakeup::KittyQueryReply { supported: false },
        )
        .unwrap();
    assert!(!rig.state.pane.paint.zellij_kitty());
    rig.state.draw_frame(&mut rig.terminal, now, false).unwrap();
    let cap_off = String::from_utf8_lossy(&pty.drain()).into_owned();
    assert!(
        cap_off.contains("a=d,d=I,"),
        "capability turning off deletes placements: {cap_off}"
    );
}

#[test]
fn zellij_kitty_query_triggers_at_attach_debounced_resize_client_growth_and_10s_backstop() {
    use crate::sidebar_pane::pixel::probe::{CAPS_REFRESH_INTERVAL, KITTY_GRAPHICS_QUERY};

    let ws = workspace();
    let snapshot = zellij_pixel_snapshot(&ws, false);
    let (mut pair, mut pty) = zellij_file_rig(0, 0, snapshot);
    pair.panes[0].state.pane.clock = LoopClock::wall();

    let (_tx, rx) = std::sync::mpsc::sync_channel(8);
    let mut inbox = crate::sidebar_pane::app::inbox::WakeupInbox::new(rx);
    {
        let rig = &mut pair.panes[0];
        // Skew guard: disabled reply recognition sends zero queries.
        assert!(!rig.state.send_zellij_kitty_query(&mut rig.terminal));
        assert!(pty.drain().is_empty());

        // Enabled on unsized pane: defers until sized.
        rig.state.enable_kitty_query_replies(true);
        assert!(!rig.state.send_zellij_kitty_query(&mut rig.terminal));
        assert!(pty.drain().is_empty());

        // Sizing the pane lets advance send the initial query once.
        set_zellij_test_window(44, 24, 352, 384);
        rig.state.advance(&mut inbox, &mut rig.terminal).unwrap();
        let after_size = pty.drain();
        assert_eq!(
            after_size
                .windows(KITTY_GRAPHICS_QUERY.len())
                .filter(|w| *w == KITTY_GRAPHICS_QUERY)
                .count(),
            1,
            "initial query sent once upon sizing"
        );

        // Debounced resize: does not query before settle, queries once when settled.
        rig.state.on_resize(&mut rig.terminal, Some(44)).unwrap();
        let _ = pty.drain();
        let deadline = rig
            .state
            .pane
            .caps_refresh_deadline
            .expect("resize arms settle deadline");
        rig.state.refresh_pet_render_caps_if_stale_with(
            crate::MuxName::Zellij,
            "rimz-test",
            deadline - Duration::from_nanos(1),
            &mut rig.terminal,
            |_, _, _| PixelRenderCaps::default(),
        );
        assert!(pty.drain().is_empty(), "must wait for resize settle");
        rig.state.refresh_pet_render_caps_if_stale_with(
            crate::MuxName::Zellij,
            "rimz-test",
            deadline,
            &mut rig.terminal,
            |_, _, _| PixelRenderCaps::default(),
        );
        let resize_query = pty.drain();
        assert_eq!(
            resize_query
                .windows(KITTY_GRAPHICS_QUERY.len())
                .filter(|w| *w == KITTY_GRAPHICS_QUERY)
                .count(),
            1,
            "settled resize sends one query"
        );

        // 10s backstop: silent before CAPS_REFRESH_INTERVAL, sends one query at +10s.
        let base = deadline;
        rig.state.refresh_pet_render_caps_if_stale_with(
            crate::MuxName::Zellij,
            "rimz-test",
            base + CAPS_REFRESH_INTERVAL - Duration::from_millis(1),
            &mut rig.terminal,
            |_, _, _| panic!("Zellij backstop must not call tmux detect"),
        );
        assert!(pty.drain().is_empty());
        rig.state.refresh_pet_render_caps_if_stale_with(
            crate::MuxName::Zellij,
            "rimz-test",
            base + CAPS_REFRESH_INTERVAL,
            &mut rig.terminal,
            |_, _, _| panic!("Zellij backstop must not call tmux detect"),
        );
        let backstop = pty.drain();
        assert_eq!(
            backstop
                .windows(KITTY_GRAPHICS_QUERY.len())
                .filter(|w| *w == KITTY_GRAPHICS_QUERY)
                .count(),
            1,
            "10s backstop sends one query"
        );

        // Client-set growth sends query AND re-places without PNG retransmit.
        rig.state
            .on_wakeup(
                &mut rig.terminal,
                Wakeup::KittyQueryReply { supported: true },
            )
            .unwrap();
        let now = rig.state.pane.clock.now();
        rig.state.draw_frame(&mut rig.terminal, now, false).unwrap();
        let _ = pty.drain();
    }
    // Bump client_attaches by sampling a new client id.
    pair.sample(&[(1, 0), (2, 0)]);
    let rig = &mut pair.panes[0];
    rig.state.advance(&mut inbox, &mut rig.terminal).unwrap();
    let attach_bytes = pty.drain();
    let attach_text = String::from_utf8_lossy(&attach_bytes);
    assert_eq!(
        attach_bytes
            .windows(KITTY_GRAPHICS_QUERY.len())
            .filter(|w| *w == KITTY_GRAPHICS_QUERY)
            .count(),
        1,
        "client attach re-asks query"
    );
    assert!(
        attach_text.contains("a=p,"),
        "client attach re-places visible placements: {attach_text}"
    );
    assert!(
        !attach_text.contains("a=t,"),
        "client attach does not retransmit PNGs under Zellij: {attach_text}"
    );
}

#[test]
fn zellij_pixel_only_resize_replaces_and_whole_clear_retransmits() {
    let ws = workspace();
    let snapshot = zellij_pixel_snapshot(&ws, false);
    let (mut pair, mut pty) = zellij_file_rig(44, 24, snapshot);
    let now = pair.clock.now();
    let rig = &mut pair.panes[0];
    rig.state
        .on_wakeup(
            &mut rig.terminal,
            Wakeup::KittyQueryReply { supported: true },
        )
        .unwrap();
    rig.state.draw_frame(&mut rig.terminal, now, false).unwrap();
    let first = String::from_utf8_lossy(&pty.drain()).into_owned();
    assert!(first.contains("a=t,") && first.contains("a=p,"), "{first}");

    // Steady frame emits zero graphics.
    rig.state.draw_frame(&mut rig.terminal, now, false).unwrap();
    let steady = String::from_utf8_lossy(&pty.drain()).into_owned();
    assert!(
        !steady.contains("\x1b_G"),
        "steady frame emits no graphics: {steady}"
    );

    // Pixel-only winsize change: same cols/rows, new pixels -> re-places without clear or
    // retransmit.
    set_zellij_test_window(44, 24, 528, 576);
    rig.state
        .on_wakeup(&mut rig.terminal, Wakeup::Resize)
        .unwrap();
    let px_resize = String::from_utf8_lossy(&pty.drain()).into_owned();
    assert!(
        !px_resize.contains("\x1b[2J"),
        "no clear on pixel-only resize"
    );
    assert!(
        !px_resize.contains("a=t,"),
        "no retransmit on pixel-only resize: {px_resize}"
    );
    assert!(
        px_resize.contains("a=p,"),
        "re-places on pixel-only resize: {px_resize}"
    );

    // Whole-pane clear (Ctrl+L): clears, retransmits, and re-places every visible image.
    rig.state.pane.ui.clear_pending = true;
    rig.state.draw_frame(&mut rig.terminal, now, false).unwrap();
    let cleared = String::from_utf8_lossy(&pty.drain()).into_owned();
    assert!(
        cleared.contains("\x1b[2J\x1b[3J"),
        "whole-pane clear emitted"
    );
    assert!(
        cleared.contains("a=t,"),
        "whole-pane clear retransmits image data: {cleared}"
    );
    assert!(cleared.contains("a=p,"), "re-places on clear: {cleared}");
    assert!(
        !cleared.contains("a=d,"),
        "no redundant deletes after whole-pane clear: {cleared}"
    );

    // Shrink then restore to the original width: both clears retransmit and re-place
    // even though the original width's meter id stayed in MeterPixels' table.
    set_zellij_test_window(36, 20, 288, 320);
    rig.state
        .on_wakeup(&mut rig.terminal, Wakeup::Resize)
        .unwrap();
    let shrunk = String::from_utf8_lossy(&pty.drain()).into_owned();
    assert!(shrunk.contains("\x1b[2J\x1b[3J"), "shrink clears");
    assert!(
        shrunk.contains("a=t,") && shrunk.contains("a=p,"),
        "shrink transmits and places: {shrunk}"
    );

    set_zellij_test_window(44, 24, 352, 384);
    rig.state
        .on_wakeup(&mut rig.terminal, Wakeup::Resize)
        .unwrap();
    let restored = String::from_utf8_lossy(&pty.drain()).into_owned();
    assert!(restored.contains("\x1b[2J\x1b[3J"), "restore clears");
    assert!(
        restored.contains("a=t,"),
        "restore retransmits cached-id meters after clear: {restored}"
    );
    assert!(
        restored.contains("a=p,"),
        "restore re-places meters after clear: {restored}"
    );
    assert!(
        !restored.contains("a=d,"),
        "no redundant deletes after resize clear: {restored}"
    );
}

#[test]
fn zellij_deletes_pane_local_placements_on_lost_permit_mirror_slot_release_and_teardown() {
    let ws = workspace();
    let snapshot = zellij_pixel_snapshot(&ws, false);

    // 1. Lost permit deletes pane-local placements inside the single sync bracket.
    {
        let (mut pair, mut pty) = zellij_file_rig(44, 24, snapshot.clone());
        let now = pair.clock.now();
        {
            let rig = &mut pair.panes[0];
            rig.state
                .on_wakeup(
                    &mut rig.terminal,
                    Wakeup::KittyQueryReply { supported: true },
                )
                .unwrap();
            rig.state.draw_frame(&mut rig.terminal, now, false).unwrap();
            assert!(rig.state.pane.paint.holds_slot());
            let _ = pty.drain();
        }
        // Focus moves away -> permit is lost; next routed frame deletes placements and frees slot.
        pair.sample(&[]);
        let rig = &mut pair.panes[0];
        rig.state.draw_frame(&mut rig.terminal, now, false).unwrap();
        let lost = String::from_utf8_lossy(&pty.drain()).into_owned();
        assert!(
            lost.contains("a=d,d=I,"),
            "lost permit deletes pane placements: {lost}"
        );
        assert_eq!(lost.matches("\x1b[?2026h").count(), 1);
        assert_eq!(lost.matches("\x1b[?2026l").count(), 1);
        assert!(!rig.state.pane.paint.holds_slot());
    }

    // 2. release_slot_without_mirror deletes pane-local placements and releases slot.
    {
        let (mut pair, mut pty) = zellij_file_rig(44, 24, snapshot.clone());
        let now = pair.clock.now();
        {
            let rig = &mut pair.panes[0];
            rig.state
                .on_wakeup(
                    &mut rig.terminal,
                    Wakeup::KittyQueryReply { supported: true },
                )
                .unwrap();
            rig.state.draw_frame(&mut rig.terminal, now, false).unwrap();
            let _ = pty.drain();
        }
        // Hide pane with no mirror target: sample empty clears mirror_target.
        pair.sample(&[]);
        assert!(pair.plane.views.read().mirror_target.is_none());
        let rig = &mut pair.panes[0];
        rig.state.pane.optimistic_watch_until = None;
        rig.state.release_slot_without_mirror(&mut rig.terminal);
        let released = String::from_utf8_lossy(&pty.drain()).into_owned();
        assert!(
            released.contains("a=d,d=I,"),
            "slot release deletes placements: {released}"
        );
        assert!(!rig.state.pane.paint.holds_slot());
    }

    // 3. Hidden mirror paint deletes pane-local placements inside the sync bracket and frees slot.
    {
        let (mut pair, mut pty) = zellij_file_rig(44, 24, snapshot.clone());
        let now = pair.clock.now();
        {
            let rig = &mut pair.panes[0];
            rig.state
                .on_wakeup(
                    &mut rig.terminal,
                    Wakeup::KittyQueryReply { supported: true },
                )
                .unwrap();
            rig.state.draw_frame(&mut rig.terminal, now, false).unwrap();
            assert!(rig.state.pane.paint.holds_slot());
            let _ = pty.drain();
        }
        // Client moves to pane 1 and paints pane 1 so pane 0 becomes an unmapped mirror candidate.
        pair.sample(&[(1, 1)]);
        pair.panes[0].state.pane.optimistic_watch_until = None;
        pair.paint(1);
        pair.clock.advance(Duration::from_secs(1));
        let _ = pair.plane.views.mirrors.step(
            pair.clock.now(),
            vec![pair.panes[0].state.pane.config.own_pane.clone()],
        );
        let rig = &mut pair.panes[0];
        rig.state
            .paint_hidden_mirror_if_due(&mut rig.terminal, true)
            .unwrap();
        let mirrored = String::from_utf8_lossy(&pty.drain()).into_owned();
        assert!(
            mirrored.contains("a=d,d=I,"),
            "mirror deletes placements: {mirrored}"
        );
        assert_eq!(mirrored.matches("\x1b[?2026h").count(), 1);
        assert_eq!(mirrored.matches("\x1b[?2026l").count(), 1);
        assert!(!rig.state.pane.paint.holds_slot());
    }

    // 4. Unpermitted teardown clear_pixel deletes pane-local placements.
    {
        let (mut pair, mut pty) = zellij_file_rig(44, 24, snapshot);
        let now = pair.clock.now();
        {
            let rig = &mut pair.panes[0];
            rig.state
                .on_wakeup(
                    &mut rig.terminal,
                    Wakeup::KittyQueryReply { supported: true },
                )
                .unwrap();
            rig.state.draw_frame(&mut rig.terminal, now, false).unwrap();
            let _ = pty.drain();
        }
        pair.sample(&[]);
        let rig = &mut pair.panes[0];
        assert!(rig.state.image_permit(now).is_none());
        rig.state.clear_pixel(&mut rig.terminal);
        let torn = String::from_utf8_lossy(&pty.drain()).into_owned();
        assert!(
            torn.contains("a=d,d=I,"),
            "unpermitted teardown deletes placements: {torn}"
        );
        assert!(!rig.state.pane.paint.holds_slot());
    }
}

#[test]
fn zellij_kitty_query_skips_while_pixel_off_and_asks_on_reload_to_auto() {
    use crate::sidebar_pane::pixel::probe::{CAPS_REFRESH_INTERVAL, KITTY_GRAPHICS_QUERY};

    let count_queries = |bytes: &[u8]| {
        bytes
            .windows(KITTY_GRAPHICS_QUERY.len())
            .filter(|w| *w == KITTY_GRAPHICS_QUERY)
            .count()
    };

    let ws = workspace();
    let mut off = zellij_pixel_snapshot(&ws, false);
    off.theme.display.pixel = crate::config::PixelMode::Off;
    let mut auto = off.clone();
    auto.theme.display.pixel = crate::config::PixelMode::Auto;

    let (mut pair, mut pty) = zellij_file_rig(44, 24, off.clone());
    pair.panes[0].state.pane.clock = LoopClock::wall();
    let (_tx, rx) = std::sync::mpsc::sync_channel(8);
    let mut inbox = crate::sidebar_pane::app::inbox::WakeupInbox::new(rx);

    {
        let rig = &mut pair.panes[0];
        rig.state.enable_kitty_query_replies(true);

        // Initial advance with pixel = "off" sends no query.
        rig.state.advance(&mut inbox, &mut rig.terminal).unwrap();
        assert_eq!(count_queries(&pty.drain()), 0, "no initial query while off");

        // Settled resize with pixel = "off" sends no query.
        rig.state.on_resize(&mut rig.terminal, Some(44)).unwrap();
        let _ = pty.drain();
        let deadline = rig
            .state
            .pane
            .caps_refresh_deadline
            .expect("resize arms settle deadline");
        rig.state.refresh_pet_render_caps_if_stale_with(
            crate::MuxName::Zellij,
            "rimz-test",
            deadline,
            &mut rig.terminal,
            |_, _, _| PixelRenderCaps::default(),
        );
        assert_eq!(count_queries(&pty.drain()), 0, "no resize query while off");

        // 10s backstop with pixel = "off" sends no query.
        rig.state.refresh_pet_render_caps_if_stale_with(
            crate::MuxName::Zellij,
            "rimz-test",
            deadline + CAPS_REFRESH_INTERVAL,
            &mut rig.terminal,
            |_, _, _| PixelRenderCaps::default(),
        );
        assert_eq!(
            count_queries(&pty.drain()),
            0,
            "no 10s backstop query while off"
        );
    }

    // Client-set growth while pixel = "off" sends no query.
    pair.sample(&[(1, 0), (2, 0)]);
    {
        let rig = &mut pair.panes[0];
        rig.state.advance(&mut inbox, &mut rig.terminal).unwrap();
        assert_eq!(
            count_queries(&pty.drain()),
            0,
            "no client-attach query while off"
        );

        // Reloading config to pixel = "auto" asks before painting the frame.
        rig.state.with_view_for_test(Route::READ, |_, v| {
            v.context.current = auto.clone();
        });
        rig.state.advance(&mut inbox, &mut rig.terminal).unwrap();
        assert_eq!(
            count_queries(&pty.drain()),
            1,
            "turning pixel back on asks immediately"
        );

        // Toggling auto -> off -> auto asks again when re-enabled.
        rig.state.with_view_for_test(Route::READ, |_, v| {
            v.context.current = off;
        });
        rig.state.advance(&mut inbox, &mut rig.terminal).unwrap();
        assert_eq!(count_queries(&pty.drain()), 0, "no query after turning off");

        rig.state.with_view_for_test(Route::READ, |_, v| {
            v.context.current = auto;
        });
        rig.state.advance(&mut inbox, &mut rig.terminal).unwrap();
        assert_eq!(
            count_queries(&pty.drain()),
            1,
            "re-enabling pixel after an off period asks again"
        );
    }
}

#[test]
fn zellij_cursor_slot_sweep_runs_once_per_attachment() {
    let ws = workspace();
    let snapshot = zellij_pixel_snapshot(&ws, false);
    let (mut pair, mut pty) = zellij_file_rig(44, 24, snapshot);
    let now = pair.clock.now();

    // First slot take on this attachment runs the 512-id sweep once.
    {
        let rig = &mut pair.panes[0];
        rig.state
            .on_wakeup(
                &mut rig.terminal,
                Wakeup::KittyQueryReply { supported: true },
            )
            .unwrap();
        rig.state.draw_frame(&mut rig.terminal, now, false).unwrap();
        let first = String::from_utf8_lossy(&pty.drain()).into_owned();
        assert_eq!(
            first.matches("a=d,d=I,").count(),
            512,
            "first take sweeps the 512-id slot once"
        );
        assert!(first.contains("a=t,") && first.contains("a=p,"));
    }

    // Losing the permit deletes pane-local placements and releases the slot.
    pair.sample(&[]);
    {
        let rig = &mut pair.panes[0];
        rig.state.draw_frame(&mut rig.terminal, now, false).unwrap();
        assert!(!rig.state.pane.paint.holds_slot());
        let _ = pty.drain();
    }

    // Retaking a slot on the same attachment transmits and places without re-sweeping 512 ids.
    pair.sample(&[(1, 0)]);
    {
        let rig = &mut pair.panes[0];
        rig.state.draw_frame(&mut rig.terminal, now, false).unwrap();
        assert!(rig.state.pane.paint.holds_slot());
        let retake = String::from_utf8_lossy(&pty.drain()).into_owned();
        assert_eq!(
            retake.matches("a=d,d=I,").count(),
            0,
            "retaking a slot in cursor mode must not re-run the 512-id sweep: {retake}"
        );
        assert!(retake.contains("a=t,") && retake.contains("a=p,"));
    }
}

/// The screen `bytes` alone draw on a blank 80x24 terminal.
fn screen_of(bytes: &[u8]) -> String {
    let mut parser = vt100::Parser::new(24.try_into().unwrap(), 80.try_into().unwrap(), 0);
    parser.process(bytes);
    parser.screen().contents()
}

fn pane_80x24() -> std::io::Result<ratatui::backend::WindowSize> {
    Ok(ratatui::backend::WindowSize {
        columns_rows: ratatui::layout::Size::new(80, 24),
        pixels: ratatui::layout::Size::default(),
    })
}

/// The bytes written to `file` since the last call.
fn written_since(file: &std::fs::File, seen: &mut usize) -> Vec<u8> {
    use std::os::unix::fs::FileExt;
    let len = usize::try_from(file.metadata().unwrap().len()).unwrap();
    let mut bytes = vec![0; len - *seen];
    file.read_exact_at(&mut bytes, *seen as u64).unwrap();
    *seen = len;
    bytes
}

#[test]
fn ctrl_l_clears_the_pane_and_repaints_an_unchanged_frame_whole() {
    let mut rig = Rig::new();
    rig.view().ctx().current = agent_snapshot(&rig.ws);
    let file = tempfile::tempfile().unwrap();
    let backend = PaneBackend::ambient(file.try_clone().unwrap().into(), pane_80x24).unwrap();
    rig.terminal = Terminal::new(backend).unwrap();
    let mut seen = 0;
    let now = rig.state.pane.clock.now();
    rig.state.draw_frame(&mut rig.terminal, now, false).unwrap();
    let first = screen_of(&written_since(&file, &mut seen));
    assert!(first.contains("claude"), "{first}");

    rig.input(KeyAction::Redraw);
    rig.state.pane.dirty = true;
    rig.state.paint_now(&mut rig.terminal, now).unwrap();
    let bytes = written_since(&file, &mut seen);
    assert!(
        bytes.windows(8).any(|window| window == b"\x1b[2J\x1b[3J"),
        "the pane is cleared and scrollback purged: {bytes:?}"
    );
    assert_eq!(screen_of(&bytes), first, "every cell is written again");
}

#[test]
fn a_spawn_failure_notice_reaches_the_pane_notice() {
    use crate::diag::record::SidebarKeyAction;

    let mut rig = Rig::new();
    let notice = render::PaneNotice::Failed {
        action: SidebarKeyAction::Commands,
    };
    rig.state
        .on_wakeup(&mut rig.terminal, Wakeup::Notice(notice.clone()))
        .unwrap();
    assert_eq!(rig.view().ui().notice, Some(notice));
    assert_eq!(
        rig.view().ui().notice.as_ref().unwrap().chip_text(),
        "commands failed"
    );
    assert!(rig.state.pane.dirty, "the notice paints");
}
