use super::*;
use crate::ids::LinkTier;
use ratatui::style::Color;

fn footer_text(snapshot: &SidebarSnapshot, width: usize) -> String {
    let theme = crate::sidebar_pane::render::theme::Theme::fixed(true);
    let parts = crate::sidebar_pane::render::chrome::footer_parts(
        snapshot,
        None,
        &ViewState::default(),
        &UiState::default(),
        &theme,
    );
    crate::sidebar_pane::render::chrome::footer_line(parts, width)
        .spans
        .iter()
        .map(|span| span.content.as_ref())
        .collect()
}

fn footer_spans(snapshot: &SidebarSnapshot, width: usize) -> Vec<ratatui::text::Span<'static>> {
    let theme = crate::sidebar_pane::render::theme::Theme::fixed(false);
    let parts = crate::sidebar_pane::render::chrome::footer_parts(
        snapshot,
        None,
        &ViewState::default(),
        &UiState::default(),
        &theme,
    );
    crate::sidebar_pane::render::chrome::footer_line(parts, width).spans
}

fn with_presence(presence: Option<crate::store::snapshot::SidebarPresence>) -> SidebarSnapshot {
    let mut snapshot = snapshot_with(Vec::new());
    snapshot.now = Timestamp::from_millisecond(3_600_000).unwrap();
    snapshot.presence = presence;
    snapshot
}

#[test]
fn idle_presence_badge_renders_muted_elapsed_time() {
    let mut snapshot = with_presence(Some(crate::store::snapshot::SidebarPresence::Idle {
        last_input_ms: 3_600_000 - 17 * 60_000,
    }));

    let text = footer_text(&snapshot, 32);

    assert!(text.starts_with("zᶻ idle · 17m"));
    assert!(text.ends_with("? for help"));
    let spans = footer_spans(&snapshot, 32);
    let badge = spans
        .iter()
        .find(|span| span.content.contains("idle"))
        .unwrap();
    assert_eq!(badge.style.fg, Some(Color::Indexed(102)));
    snapshot.now += jiff::SignedDuration::from_secs(60);
    assert!(footer_text(&snapshot, 32).starts_with("zᶻ idle · 18m"));
}

#[test]
fn idle_presence_badge_omits_sub_minute_elapsed_time() {
    let snapshot = with_presence(Some(crate::store::snapshot::SidebarPresence::Idle {
        last_input_ms: 3_600_000 - 17_000,
    }));

    let text = footer_text(&snapshot, 32);

    assert!(text.starts_with("zᶻ idle"));
    assert!(!text.contains('·'));
    assert!(text.ends_with("? for help"));
}

#[test]
fn idle_presence_badge_floors_elapsed_time_to_minutes() {
    let snapshot = with_presence(Some(crate::store::snapshot::SidebarPresence::Idle {
        last_input_ms: 3_600_000 - 90_000,
    }));

    let text = footer_text(&snapshot, 32);

    assert!(text.starts_with("zᶻ idle · 1m"));
    assert!(text.ends_with("? for help"));
}

#[test]
fn detached_presence_badge_renders_away() {
    let snapshot = with_presence(Some(crate::store::snapshot::SidebarPresence::Detached));

    let text = footer_text(&snapshot, 28);

    assert!(text.starts_with("zᶻ away"));
    assert!(text.ends_with("? for help"));
}

#[test]
fn active_and_unknown_presence_render_no_badge() {
    let active = with_presence(Some(crate::store::snapshot::SidebarPresence::Active));
    let unknown = with_presence(None);

    assert_eq!(footer_text(&active, 20), "          ? for help");
    assert_eq!(footer_text(&unknown, 20), "          ? for help");
}

#[test]
fn remote_anchor_precedes_presence_badge_when_both_fit() {
    let mut snapshot = with_presence(Some(crate::store::snapshot::SidebarPresence::Detached));
    snapshot.link = Some(crate::store::snapshot::SidebarLinkHealth {
        rtt_ms: Some(42),
        miss_pct: 0,
        tier: LinkTier::Good,
        freshness: crate::store::snapshot::SidebarLinkFreshness::Fresh,
        sampled_at_ms: 1_700_000_000_000,
    });

    let text = footer_text(&snapshot, 44);

    assert!(text.starts_with("⇄ 42ms  zᶻ away"));
    assert!(text.ends_with("? for help"));
}

#[test]
fn presence_badge_drops_before_remote_anchor_when_footer_is_narrow() {
    let mut snapshot = with_presence(Some(crate::store::snapshot::SidebarPresence::Detached));
    snapshot.link = Some(crate::store::snapshot::SidebarLinkHealth {
        rtt_ms: Some(42),
        miss_pct: 0,
        tier: LinkTier::Good,
        freshness: crate::store::snapshot::SidebarLinkFreshness::Fresh,
        sampled_at_ms: 1_700_000_000_000,
    });

    let text = footer_text(&snapshot, 24);

    assert!(text.starts_with("⇄ 42ms"));
    assert!(!text.contains("away"));
    assert!(text.ends_with("? for help"));
}

#[test]
fn stale_anchor_outlasts_presence_when_only_the_anchor_fits() {
    let mut snapshot = with_presence(Some(crate::store::snapshot::SidebarPresence::Idle {
        last_input_ms: 3_600_000 - 17 * 60_000,
    }));
    snapshot.link = Some(crate::store::snapshot::SidebarLinkHealth {
        rtt_ms: None,
        miss_pct: 0,
        tier: LinkTier::Good,
        freshness: crate::store::snapshot::SidebarLinkFreshness::Stale,
        sampled_at_ms: 1_700_000_000_000,
    });

    let text = footer_text(&snapshot, 22);

    assert_eq!(text, "⇄ stale     ? for help");
    assert!(!text.contains("idle"));
}
