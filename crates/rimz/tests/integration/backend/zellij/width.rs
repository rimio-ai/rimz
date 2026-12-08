use std::num::NonZeroU16;
use std::ops::RangeInclusive;
use std::time::{Duration, Instant};

use rimz::diag::record::{DiagEvent, SidebarWidthControlTrigger, SidebarWidthIntentVerdict};
use rimz::ids::{MuxName, PaneId, WorkspaceId};
use rimz::mux::{
    LayoutPanes, MuxBackend, PaneCmd, SidebarTarget, SidebarWidth, TabOptions, WidthPermille,
    ZellijBackend,
};
use tempfile::TempDir;

use crate::backend::shared_view::wait_frame;
use crate::backend::{
    RoomWidthTargetFile, mouse_adopt_intents, read_diag_events, read_room_width_target,
    wait_for_room_width_target,
};
use crate::common::CommandTimeoutExt;

use super::support::*;

const SETTLE_WINDOW: std::time::Duration = std::time::Duration::from_secs(3);

#[test]
fn renderer_hidden_tabs_follow_one_client_without_reveal() {
    require_zellij!();
    const VIEW_COLS: u16 = 300;
    let room = LiveZellijSession::new("hidden-width");
    let xdg = room.path();
    let name = room.name().to_owned();
    let cwd = TempDir::new().expect("cwd tempdir");
    let rimz = crate::common::cargo_bin("rimz", env!("CARGO_BIN_EXE_rimz"));
    let mut sidebar = sidebar_opts(&name, cwd.path(), rimz, VIEW_COLS);
    sidebar.workspace_id = WorkspaceId::from_project_root(&cwd.path().canonicalize().unwrap());
    sidebar.runtime = rimz::RuntimePaths::under(sidebar.workspace_id.clone(), xdg).unwrap();
    let backend = ZellijBackend::with_runtime_dir(xdg);
    publish_room_bin(xdg, &sidebar);
    backend.open_sidebar(&sidebar, &[]).unwrap();
    wait_for_pane_count(xdg, &name, 2);
    let client = AttachedClient::attach(&room, VIEW_COLS, 80);
    let target = sidebar
        .target
        .zellij_step(
            Some(VIEW_COLS),
            rimz::mux::SidebarWidth::default().max_percent,
        )
        .1;
    let band = settled_band(u64::from(target.get()), u64::from(VIEW_COLS).div_ceil(20));
    assert!(wait_for_sidebar_columns(
        xdg,
        &name,
        std::slice::from_ref(&band)
    ));
    let visible = raw_sidebar_pane(xdg, &name);
    let pane = PaneId::from_parts(MuxName::Zellij, format!("terminal_{}", visible.id));
    std::thread::sleep(SETTLE_WINDOW);

    backend.send_keys(&pane, &name, "<").unwrap();
    let narrower = wait_for_sidebar_columns_matching(
        xdg,
        &name,
        visible.id,
        |cols| cols < visible.pane_columns,
        "visible renderer accepts its first width key",
    );
    std::thread::sleep(SETTLE_WINDOW);
    let before = list_panes(xdg, &name).unwrap().tab_ids();
    backend
        .open_tab(&TabOptions {
            env: Default::default(),
            title: "hidden".to_owned(),
            panes: LayoutPanes {
                columns: vec![tiled_column(vec![PaneCmd {
                    argv: vec!["sleep".to_owned(), "600".to_owned()],
                    name: None,
                }])],
                focused_pane: 0,
            },
            focus: false,
            dock_sidebar: true,
            after: None,
            sidebar: sidebar.clone(),
        })
        .unwrap();
    wait_for_tab_count(xdg, &name, 2);
    let snapshot = list_panes(xdg, &name).unwrap();
    let hidden_tab = snapshot
        .tab_ids()
        .into_iter()
        .find(|id| !before.contains(id))
        .unwrap();
    let hidden = wait_for_tab_sidebar_pane(xdg, &name, hidden_tab, || "hidden sidebar".to_owned());
    assert_eq!(
        hidden.columns, narrower,
        "both tabs begin at the same width"
    );
    for tab in snapshot.tab_ids() {
        assert_eq!(
            snapshot
                .panes
                .iter()
                .filter(|pane| pane.tab_id == tab
                    && !pane.is_plugin
                    && !pane.is_floating
                    && !pane.is_suppressed)
                .map(|pane| pane.pane_x + pane.pane_columns)
                .max(),
            Some(u64::from(VIEW_COLS))
        );
    }
    let visible_panes: Vec<_> = snapshot
        .panes
        .iter()
        .filter(|pane| pane.tab_id == visible.tab_id && !pane.is_plugin)
        .map(|pane| PaneId::from_parts(MuxName::Zellij, format!("terminal_{}", pane.id)))
        .collect();
    let assert_visible_client = || {
        let view = client.view();
        assert_eq!(view.clients.len(), 1);
        assert!(
            view.viewed_panes
                .iter()
                .any(|pane| visible_panes.contains(pane)),
            "the sole client must remain on the visible tab: {view:?}"
        );
    };
    assert_visible_client();

    backend.send_keys(&pane, &name, ">").unwrap();
    let wider = wait_for_sidebar_columns_matching(
        xdg,
        &name,
        visible.id,
        |cols| cols > narrower,
        "visible sidebar grows",
    );
    assert!(band.contains(&wider));
    let followed = wait_for_sidebar_columns_matching(
        xdg,
        &name,
        hidden.id,
        |cols| band.contains(&cols),
        "hidden sidebar follows the room step without a reveal",
    );
    assert!(followed > narrower);
    std::thread::sleep(SETTLE_WINDOW);
    assert_visible_client();
    assert!(
        sidebar_columns_by_tab(xdg, &name)
            .values()
            .all(|cols| band.contains(cols))
    );
}

struct RealPluginWidthRoom {
    room: LiveZellijSession,
    _cwd: TempDir,
    project_root: std::path::PathBuf,
    sidebar: rimz::mux::SidebarPaneOptions,
    state: rimz::StatePaths,
    runtime: rimz::RuntimePaths,
    backend: ZellijBackend,
    client: AttachedClient,
    initial_band: RangeInclusive<u64>,
    stop_step: u64,
}

impl RealPluginWidthRoom {
    fn open(prefix: &str, view_cols: u16, view_rows: u16) -> Self {
        let room = LiveZellijSession::new(prefix);
        let xdg = room.path();
        let name = room.name().to_owned();
        let cwd = TempDir::new().expect("cwd tempdir");
        let project_root = cwd.path().canonicalize().expect("canonical cwd");
        let rimz = crate::common::cargo_bin("rimz", env!("CARGO_BIN_EXE_rimz"));
        let mut sidebar = sidebar_opts(&name, &project_root, rimz, view_cols);
        sidebar.workspace_id = WorkspaceId::from_project_root(&project_root);
        publish_room_bin(xdg, &sidebar);
        let state =
            rimz::StatePaths::for_project_root_under(&project_root, xdg).expect("state paths");
        let runtime = rimz::RuntimePaths::for_state_under(&state, xdg);
        sidebar.runtime = runtime.clone();
        let backend = ZellijBackend::with_runtime_dir(xdg);
        backend
            .open_sidebar(&sidebar, &[])
            .expect("open sidebar with real renderer and presence plugin");
        wait_for_pane_count(xdg, &name, 2);
        let client = AttachedClient::attach(&room, view_cols, view_rows);
        let stop_step = u64::from(view_cols).div_ceil(20);
        let initial_target = default_target_cols(view_cols);
        let initial_band = settled_band(initial_target, stop_step);
        assert!(
            wait_for_sidebar_columns(xdg, &name, std::slice::from_ref(&initial_band)),
            "birth sidebar did not converge to {initial_band:?}: {:?}",
            sidebar_columns_by_tab(xdg, &name),
        );
        Self {
            room,
            _cwd: cwd,
            project_root,
            sidebar,
            state,
            runtime,
            backend,
            client,
            initial_band,
            stop_step,
        }
    }

    fn wait_for_real_plugin_baseline(&self, visible_pane: &PaneId) {
        let name = self.room.name();
        poll_until(
            Duration::from_secs(15),
            || {
                Ok(
                    rimz::mux::zellij::pane_topology::read_pane_topology_cache(&self.runtime, name)
                        .is_some_and(|cache| {
                            cache.writer.is_some() && cache.panes.iter().any(|pane| pane.tab_viewed)
                        }),
                )
            },
            |ready| *ready,
            "real presence plugin publishes viewed topology",
        );
        wait_for_room_width_target(
            &self.runtime,
            Duration::from_secs(15),
            |file| !file.pinned,
            "initial unpinned room width target",
            || {
                format!(
                    "widths={:?}",
                    sidebar_columns_by_tab(self.room.path(), name)
                )
            },
        );
        wait_frame(
            &self.runtime,
            |frame| {
                frame
                    .tabs
                    .iter()
                    .flat_map(|tab| &tab.panes)
                    .any(|pane| pane.pane_id == *visible_pane)
            },
            "host frame includes visible sidebar pane",
        );
    }

    fn width_evidence(&self) -> String {
        let name = self.room.name();
        let widths = sidebar_columns_by_tab(self.room.path(), name);
        let events = read_diag_events(&self.state, name);
        let intents = mouse_adopt_intents(&events);
        format!(
            "widths={widths:?}; width_file={:?}; mouse_intents={intents:?}",
            read_room_width_target(&self.runtime),
        )
    }
}

#[test]
fn renderer_manual_resize_is_kept_pinned_and_spreads_quietly() {
    require_zellij!();
    const VIEW_COLS: u16 = 300;
    const VIEW_ROWS: u16 = 80;
    const QUIET_SPREAD_BUDGET: Duration = Duration::from_secs(20);

    let fixture = RealPluginWidthRoom::open("drag-adopt", VIEW_COLS, VIEW_ROWS);
    let xdg = fixture.room.path();
    let name = fixture.room.name().to_owned();
    let visible = raw_sidebar_pane(xdg, &name);
    let visible_pane = PaneId::from_parts(MuxName::Zellij, format!("terminal_{}", visible.id));

    let before_tabs = list_panes(xdg, &name)
        .expect("tabs before hidden")
        .tab_ids();
    fixture
        .backend
        .open_tab(&TabOptions {
            env: Default::default(),
            title: "hidden".to_owned(),
            panes: LayoutPanes {
                columns: vec![tiled_column(vec![PaneCmd {
                    argv: vec!["sleep".to_owned(), "600".to_owned()],
                    name: None,
                }])],
                focused_pane: 0,
            },
            focus: false,
            dock_sidebar: true,
            after: None,
            sidebar: fixture.sidebar.clone(),
        })
        .expect("open hidden tab");
    wait_for_tab_count(xdg, &name, 2);
    let snapshot = list_panes(xdg, &name).expect("list tabs after hidden open");
    let hidden_tab = snapshot
        .tab_ids()
        .into_iter()
        .find(|id| !before_tabs.contains(id))
        .expect("new hidden tab id");
    let hidden = wait_for_tab_sidebar_pane(xdg, &name, hidden_tab, || "hidden sidebar".to_owned());
    assert!(
        wait_for_sidebar_columns(
            xdg,
            &name,
            &[fixture.initial_band.clone(), fixture.initial_band.clone()],
        ),
        "both tabs must settle in {:?}: {:?}",
        fixture.initial_band,
        sidebar_columns_by_tab(xdg, &name),
    );
    fixture.wait_for_real_plugin_baseline(&visible_pane);

    let visible_panes: Vec<_> = snapshot
        .panes
        .iter()
        .filter(|pane| pane.tab_id == visible.tab_id && !pane.is_plugin)
        .map(|pane| PaneId::from_parts(MuxName::Zellij, format!("terminal_{}", pane.id)))
        .collect();
    let assert_visible_client = || {
        let view = fixture.client.view();
        assert_eq!(view.clients.len(), 1);
        assert!(
            view.viewed_panes
                .iter()
                .any(|pane| visible_panes.contains(pane)),
            "the sole client must remain on the visible tab: {view:?}",
        );
    };
    assert_visible_client();

    // Let birth/tab-open structural guards expire so siblings_stable_since_ms
    // strictly precedes the manual resize.
    std::thread::sleep(SETTLE_WINDOW);
    let initial_cols = raw_sidebar_pane(xdg, &name).pane_columns;
    assert!(
        fixture.initial_band.contains(&initial_cols),
        "pre-drag width {initial_cols} left {:?}: {}",
        fixture.initial_band,
        fixture.width_evidence(),
    );
    assert!(
        read_room_width_target(&fixture.runtime).is_some_and(|file| !file.pinned),
        "room width file must start unpinned: {}",
        fixture.width_evidence(),
    );

    let resized_at = Instant::now();
    let resize = fixture.room.action(&[
        "resize",
        "increase",
        "right",
        "--pane-id",
        &format!("terminal_{}", visible.id),
    ]);
    assert!(
        resize.status.success(),
        "zellij native resize action failed: {}",
        String::from_utf8_lossy(&resize.stderr),
    );
    let dragged_cols = wait_for_sidebar_columns_matching(
        xdg,
        &name,
        visible.id,
        |cols| cols > initial_cols && !fixture.initial_band.contains(&cols),
        "visible sidebar widens on Zellij resize action",
    );

    // Stay quiet: send no further actions to the session and wait for the
    // renderer's post-guard verification pull to adopt and pin the width file.
    let pinned = wait_for_room_width_target(
        &fixture.runtime,
        Duration::from_secs(15),
        |file| file.pinned,
        "manual Zellij resize pins sidebar-width.json",
        || fixture.width_evidence(),
    );
    let dragged_pane = raw_sidebar_pane(xdg, &name);
    let dragged_content_u16 =
        u16::try_from(dragged_pane.pane_content_columns).expect("dragged content cols fit u16");
    let expected_share = WidthPermille::from_cols(
        NonZeroU16::new(dragged_content_u16).expect("nonzero dragged content cols"),
        NonZeroU16::new(VIEW_COLS).expect("nonzero view cols"),
    );
    assert_eq!(
        pinned,
        RoomWidthTargetFile {
            permille: expected_share,
            pinned: true,
        },
        "sidebar-width.json must pin the dragged share: {}",
        fixture.width_evidence(),
    );

    let width_policy = SidebarWidth::default();
    let pinned_target = SidebarTarget {
        share: expected_share,
        max_cols: width_policy.max_cols,
        pinned: true,
    }
    .zellij_step(Some(VIEW_COLS), width_policy.max_percent)
    .1;
    let dragged_band = settled_band(u64::from(pinned_target.get()), fixture.stop_step);
    assert!(
        dragged_band.contains(&dragged_cols),
        "dragged width {dragged_cols} must lie in pinned band {dragged_band:?}",
    );

    let followed = wait_for_sidebar_columns_matching(
        xdg,
        &name,
        hidden.id,
        |cols| dragged_band.contains(&cols),
        "hidden tab sidebar follows manual resize",
    );
    let spread_elapsed = resized_at.elapsed();
    assert!(
        spread_elapsed < QUIET_SPREAD_BUDGET,
        "quiet manual resize took {spread_elapsed:?} to spread (expected well inside 60 s keepalive): {}",
        fixture.width_evidence(),
    );
    assert!(
        followed > initial_cols && !fixture.initial_band.contains(&followed),
        "hidden tab followed to {followed}, not past initial {initial_cols}: {}",
        fixture.width_evidence(),
    );

    std::thread::sleep(SETTLE_WINDOW);
    assert_visible_client();
    let final_visible = raw_sidebar_pane(xdg, &name).pane_columns;
    assert_eq!(
        final_visible,
        dragged_cols,
        "visible sidebar snapped back after settling: {}",
        fixture.width_evidence(),
    );
    let final_widths = sidebar_columns_by_tab(xdg, &name);
    assert_eq!(
        final_widths.len(),
        2,
        "final listing must include both tabs: {final_widths:?}; {}",
        fixture.width_evidence(),
    );
    assert!(
        final_widths
            .values()
            .all(|cols| dragged_band.contains(cols)),
        "both tabs must remain in {dragged_band:?}: {final_widths:?}; {}",
        fixture.width_evidence(),
    );
    assert_eq!(
        read_room_width_target(&fixture.runtime),
        Some(pinned),
        "room width pin drifted after settling",
    );
    let cache = rimz::mux::zellij::pane_topology::read_pane_topology_cache(&fixture.runtime, &name)
        .expect("real plugin topology cache");
    assert!(
        cache.writer.is_some(),
        "real presence plugin writer must remain active: {cache:?}",
    );

    let events = read_diag_events(&fixture.state, &name);
    let intents = mouse_adopt_intents(&events);
    assert!(
        intents.iter().any(|&(own_cols, target_cols, verdict)| {
            own_cols == dragged_content_u16
                && target_cols == Some(pinned_target.get())
                && verdict == SidebarWidthIntentVerdict::Accepted
        }),
        "expected accepted mouse-adopt intent for {dragged_content_u16} -> {}: {intents:?}",
        pinned_target.get(),
    );
}

#[test]
fn renderer_structural_pane_change_is_not_pinned_and_converges() {
    require_zellij!();
    let version = ZellijBackend::default().version().expect("version");
    if version
        .split('.')
        .nth(1)
        .and_then(|part| part.parse::<u32>().ok())
        .is_none_or(|minor| minor < 45)
    {
        crate::common::skip("zellij below 0.45");
        return;
    }
    const VIEW_COLS: u16 = 300;
    const VIEW_ROWS: u16 = 80;

    let fixture = RealPluginWidthRoom::open("structural-width", VIEW_COLS, VIEW_ROWS);
    let xdg = fixture.room.path();
    let name = fixture.room.name().to_owned();
    let visible = raw_sidebar_pane(xdg, &name);
    let visible_pane = PaneId::from_parts(MuxName::Zellij, format!("terminal_{}", visible.id));
    let work_pane = work_pane_geometry(xdg, &name)
        .into_iter()
        .next()
        .expect("birth work pane");
    fixture.wait_for_real_plugin_baseline(&visible_pane);
    std::thread::sleep(SETTLE_WINDOW);

    // Pair the sidebar with a sibling in its left container, then widen that
    // sibling so the sidebar sits stably in its unpinned target band with
    // both work panes open. Closing that middle sibling then returns its width
    // straight to the sidebar, widening the sidebar well past its target
    // alongside a real PaneClosed roster event.
    let split = fixture
        .room
        .command()
        .env("ZELLIJ_PANE_ID", visible.id.to_string())
        .args([
            "--session",
            &name,
            "action",
            "new-pane",
            "--direction",
            "right",
            "--no-focus",
            "--cwd",
        ])
        .arg(&fixture.project_root)
        .args(["--", "sleep", "600"])
        .bounded_output()
        .expect("split sidebar pane");
    assert!(
        split.status.success(),
        "new-pane splitting sidebar failed: {}",
        String::from_utf8_lossy(&split.stderr),
    );
    wait_for_pane_count(xdg, &name, 3);
    let middle_pane = work_pane_geometry(xdg, &name)
        .into_iter()
        .find(|pane| pane.id != work_pane.id)
        .expect("middle work pane");
    for _ in 0..4 {
        let widen = fixture.room.action(&[
            "resize",
            "increase",
            "right",
            "--pane-id",
            &format!("terminal_{}", middle_pane.id),
        ]);
        assert!(
            widen.status.success(),
            "widen middle pane failed: {}",
            String::from_utf8_lossy(&widen.stderr),
        );
    }
    poll_until(
        Duration::from_secs(15),
        || {
            Ok(list_panes(xdg, &name)?
                .panes
                .iter()
                .find(|pane| !pane.is_plugin && pane.id == visible.id)
                .map(|pane| pane.pane_content_columns))
        },
        |cols| cols.is_some_and(|cols| fixture.initial_band.contains(&cols)),
        "sidebar content width returns to initial band after adding middle sibling",
    );
    std::thread::sleep(SETTLE_WINDOW);
    assert!(
        read_room_width_target(&fixture.runtime).is_some_and(|file| !file.pinned),
        "setup must keep sidebar-width.json unpinned: {}",
        fixture.width_evidence(),
    );
    let pre_close_diag_count = read_diag_events(&fixture.state, &name).len();

    let close = fixture.room.action(&[
        "close-pane",
        "--pane-id",
        &format!("terminal_{}", middle_pane.id),
    ]);
    assert!(
        close.status.success(),
        "close middle work pane failed: {}",
        String::from_utf8_lossy(&close.stderr),
    );
    poll_until(
        Duration::from_secs(10),
        || list_panes(xdg, &name).map(|snapshot| snapshot.pane_refs().len()),
        |count| *count == 2,
        "middle work pane closes leaving sidebar and original work pane",
    );

    // Wait for diag evidence that closing the middle sibling moved the sidebar
    // off target and the controller handled it structurally without adopting.
    let post_close = poll_until(
        Duration::from_secs(15),
        || {
            let all = read_diag_events(&fixture.state, &name);
            Ok(all
                .into_iter()
                .skip(pre_close_diag_count)
                .collect::<Vec<_>>())
        },
        |events| {
            let moved_nudge = events.iter().any(|record| {
                matches!(
                    record.event,
                    DiagEvent::SidebarWidthNudge {
                        trigger: SidebarWidthControlTrigger::Structural
                            | SidebarWidthControlTrigger::Classification,
                        from_cols,
                        ..
                    } if !fixture.initial_band.contains(&u64::from(from_cols))
                )
            });
            let rejected = mouse_adopt_intents(events)
                .iter()
                .any(|&(_, _, verdict)| verdict == SidebarWidthIntentVerdict::RejectedStructural);
            moved_nudge || rejected
        },
        "closing work pane triggers structural convergence or rejection",
    );
    let converged = poll_until(
        Duration::from_secs(15),
        || {
            Ok(list_panes(xdg, &name)?
                .panes
                .iter()
                .find(|pane| !pane.is_plugin && pane.id == visible.id)
                .map(|pane| pane.pane_content_columns))
        },
        |cols| cols.is_some_and(|cols| fixture.initial_band.contains(&cols)),
        "sidebar content width converges back to room target after structural pane close",
    )
    .expect("sidebar pane present after structural close");
    assert!(
        fixture.initial_band.contains(&converged),
        "sidebar did not return to {:?}: {converged}; {}",
        fixture.initial_band,
        fixture.width_evidence(),
    );

    std::thread::sleep(SETTLE_WINDOW);
    let final_cols = raw_sidebar_pane(xdg, &name).pane_content_columns;
    assert!(
        fixture.initial_band.contains(&final_cols),
        "sidebar drifted off {:?} after structural convergence: {final_cols}; {}",
        fixture.initial_band,
        fixture.width_evidence(),
    );
    assert!(
        read_room_width_target(&fixture.runtime).is_some_and(|file| !file.pinned),
        "structural pane close must never pin sidebar-width.json: {}",
        fixture.width_evidence(),
    );
    let cache = rimz::mux::zellij::pane_topology::read_pane_topology_cache(&fixture.runtime, &name)
        .expect("real plugin topology cache");
    assert!(
        cache.writer.is_some(),
        "real presence plugin writer must remain active: {cache:?}",
    );

    let final_events = read_diag_events(&fixture.state, &name);
    let intents = mouse_adopt_intents(&final_events);
    assert!(
        intents
            .iter()
            .all(|&(_, _, verdict)| verdict != SidebarWidthIntentVerdict::Accepted),
        "structural pane close emitted an accepted drag intent: {intents:?}; post_close={post_close:?}",
    );
}

/// Mirror the symmetric half-step tolerance in `sidebar_width_off_spec`.
fn settled_band(target_cols: u64, stop_step: u64) -> RangeInclusive<u64> {
    let half_step = stop_step.max(1) / 2;
    target_cols.saturating_sub(half_step)..=target_cols.saturating_add(half_step)
}

fn default_target_cols(view_cols: u16) -> u64 {
    let width = rimz::mux::SidebarWidth::default();
    let target = rimz::mux::SidebarTarget {
        share: rimz::mux::WidthPermille::from_percent(
            width.percent.resolve(Some(u64::from(view_cols))),
        ),
        max_cols: width.max_cols,
        pinned: false,
    };
    u64::from(
        target
            .zellij_step(Some(view_cols), width.max_percent)
            .1
            .get(),
    )
}

#[test]
fn renderer_width_keys_hold_their_live_zellij_step() {
    require_zellij!();

    const VIEW_COLS: u16 = 320;
    const VIEW_ROWS: u16 = 80;

    let room = LiveZellijSession::new("renderer-width");
    let xdg = room.path();
    let name = room.name().to_owned();
    let cwd = TempDir::new().expect("cwd tempdir");
    let rimz = crate::common::cargo_bin("rimz", env!("CARGO_BIN_EXE_rimz"));
    let mut sidebar = sidebar_opts(&name, cwd.path(), rimz, VIEW_COLS);
    sidebar.workspace_id =
        WorkspaceId::from_project_root(&cwd.path().canonicalize().expect("canonical cwd"));
    let backend = ZellijBackend::with_runtime_dir(xdg);
    publish_room_bin(xdg, &sidebar);
    sidebar.runtime =
        rimz::RuntimePaths::under(sidebar.workspace_id.clone(), xdg).expect("runtime paths");
    backend.open_sidebar(&sidebar, &[]).expect("open sidebar");
    wait_for_pane_count(xdg, &name, 2);
    let _client = AttachedClient::attach(&room, VIEW_COLS, VIEW_ROWS);
    write_topology_cache_from_list_panes(xdg, &sidebar.workspace_id, &name);
    let _mirror = topology_cache_mirror(xdg, &sidebar.workspace_id, &name);

    let target_cols = default_target_cols(VIEW_COLS);
    let band = settled_band(target_cols, u64::from(VIEW_COLS).div_ceil(20));
    assert!(
        wait_for_sidebar_columns(xdg, &name, std::slice::from_ref(&band)),
        "renderer did not converge against the attached viewport: {:?}",
        sidebar_columns_by_tab(xdg, &name),
    );
    std::thread::sleep(SETTLE_WINDOW);
    let widths = sidebar_columns_by_tab(xdg, &name);
    assert!(
        widths.len() == 1 && widths.values().all(|width| band.contains(width)),
        "renderer left the half-step band around {target_cols} after settling: {widths:?}",
    );

    let listed = raw_sidebar_pane(xdg, &name);
    let pane = PaneId::from_parts(MuxName::Zellij, format!("terminal_{}", listed.id));
    let initial = listed.pane_columns;

    backend
        .send_keys(&pane, &name, ">")
        .expect("send wider key");
    let wider = wait_for_sidebar_columns_matching(
        xdg,
        &name,
        listed.id,
        |columns| columns > initial,
        "renderer wider key",
    );
    std::thread::sleep(SETTLE_WINDOW);
    let held_wider = raw_sidebar_pane(xdg, &name).pane_columns;
    assert_eq!(
        held_wider, wider,
        "the renderer convergence loop reverted the wider key after settling",
    );

    backend
        .send_keys(&pane, &name, "<")
        .expect("send narrower key");
    let narrower = wait_for_sidebar_columns_matching(
        xdg,
        &name,
        listed.id,
        |columns| columns < held_wider,
        "renderer narrower key",
    );
    std::thread::sleep(SETTLE_WINDOW);
    assert_eq!(
        raw_sidebar_pane(xdg, &name).pane_columns,
        narrower,
        "the renderer convergence loop reverted the narrower key after settling",
    );
}

#[test]
fn renderer_repicks_the_viewport_after_a_wider_attach() {
    require_zellij!();

    const ATTACHED_VIEW_COLS: u16 = 319;
    const ATTACHED_VIEW_ROWS: u16 = 80;

    let room = LiveZellijSession::new("renderer-attach-width");
    let xdg = room.path();
    let name = room.name().to_owned();
    let cwd = TempDir::new().expect("cwd tempdir");
    let rimz = crate::common::cargo_bin("rimz", env!("CARGO_BIN_EXE_rimz"));
    let mut sidebar = sidebar_opts(&name, cwd.path(), rimz, ATTACHED_VIEW_COLS);
    sidebar.workspace_id =
        WorkspaceId::from_project_root(&cwd.path().canonicalize().expect("canonical cwd"));
    let backend = ZellijBackend::with_runtime_dir(xdg);
    publish_room_bin(xdg, &sidebar);
    sidebar.runtime =
        rimz::RuntimePaths::under(sidebar.workspace_id.clone(), xdg).expect("runtime paths");
    backend.open_sidebar(&sidebar, &[]).expect("open sidebar");
    wait_for_pane_count(xdg, &name, 2);

    // Outlast the real plugin's 60-second keepalive and the renderer's first backstop.
    // No synthetic cache or mirror may mask the birth client's departure.
    std::thread::sleep(Duration::from_secs(65));
    let runtime =
        rimz::RuntimePaths::under(sidebar.workspace_id.clone(), xdg).expect("runtime paths");
    if let Some(cache) = rimz::mux::zellij::pane_topology::read_pane_topology_cache(&runtime, &name)
    {
        assert!(
            cache.panes.iter().all(|pane| !pane.tab_viewed),
            "the birth client's viewed proof survived its departure: {cache:?}",
        );
    }

    let target_cols = default_target_cols(ATTACHED_VIEW_COLS);
    let stop_step = u64::from(ATTACHED_VIEW_COLS).div_ceil(20);
    let band = settled_band(target_cols, stop_step);
    let attach_at_ms = rimz::utils::time::unix_now_ms();
    let mut sampled_widths = Vec::new();
    let _client = std::thread::scope(|scope| {
        let attaching =
            scope.spawn(|| AttachedClient::attach(&room, ATTACHED_VIEW_COLS, ATTACHED_VIEW_ROWS));
        let mut attached_at = None;
        loop {
            let snapshot = list_panes(xdg, &name).expect("list panes during attach");
            let view_cols = snapshot
                .panes
                .iter()
                .filter(|pane| !pane.is_floating && !pane.is_suppressed)
                .map(|pane| pane.pane_x + pane.pane_columns)
                .max();
            if view_cols == Some(u64::from(ATTACHED_VIEW_COLS)) {
                let widths: Vec<_> = snapshot
                    .panes
                    .iter()
                    .filter(|pane| pane.is_sidebar())
                    .map(|pane| pane.pane_columns)
                    .collect();
                assert!(
                    widths.len() == 1 && widths.iter().all(|width| band.contains(width)),
                    "sidebar walked outside {band:?} after attach: {widths:?}; earlier samples: {sampled_widths:?}",
                );
                sampled_widths.extend(widths);
            }
            if attaching.is_finished()
                && attached_at.get_or_insert_with(Instant::now).elapsed() >= SETTLE_WINDOW
            {
                break;
            }
            std::thread::sleep(Duration::from_millis(25));
        }
        attaching.join().expect("attached client thread")
    });
    assert!(
        !sampled_widths.is_empty(),
        "no attached sidebar geometry was sampled",
    );
    let state = rimz::StatePaths::under(sidebar.workspace_id.clone(), xdg).expect("state paths");
    let diag =
        rimz::diag::DiagSink::under(state.root.clone(), state.workspace_id.clone(), &name, None);
    // A room that never nudged may never have written a diagnostic record at all.
    let records = match std::fs::read_to_string(diag.log_path().expect("diagnostic path")) {
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => String::new(),
        records => records.expect("room diagnostics"),
    };
    let premature_nudges: Vec<_> = records
        .lines()
        .map(|line| {
            serde_json::from_str::<rimz::diag::record::DiagEnvelope>(line)
                .expect("diagnostic record")
        })
        .filter(|record| {
            record.at_ms < attach_at_ms
                && matches!(
                    record.event,
                    rimz::diag::record::DiagEvent::SidebarWidthNudge { .. }
                )
        })
        .collect();
    assert!(
        premature_nudges.is_empty(),
        "renderer nudged a detached tab before {attach_at_ms}: {premature_nudges:?}",
    );
    let cache = rimz::mux::zellij::pane_topology::read_pane_topology_cache(&runtime, &name)
        .expect("real plugin topology after attach");
    assert!(cache.writer.is_some() && cache.panes.iter().any(|pane| pane.tab_viewed));
    eprintln!(
        "attach_at_ms={attach_at_ms}; no detached nudges; sidebar samples={sampled_widths:?}"
    );
}

#[test]
fn sidebar_width_steps_resize_birth_and_explicit_layout_panes() {
    require_zellij!();

    let room = LiveZellijSession::new("widthstep");
    let xdg = room.path();
    let name = room.name().to_owned();
    let cwd = TempDir::new().expect("cwd tempdir");
    let (_stub_dir, stub) = sidebar_stub_alive_for(600);
    let sidebar = sidebar_opts(&name, cwd.path(), stub, 120);
    let backend = ZellijBackend::with_runtime_dir(xdg);
    publish_room_bin(xdg, &sidebar);
    backend.open_sidebar(&sidebar, &[]).expect("open sidebar");
    wait_for_pane_count(xdg, &name, 2);
    let _client = AttachedClient::attach(&room, 120, 40);
    let listed = raw_sidebar_pane(xdg, &name);
    let pane = PaneId::from_parts(MuxName::Zellij, format!("terminal_{}", listed.id));
    let initial = listed.pane_columns;
    let initial_cols = u16::try_from(initial).expect("sidebar width fits u16");

    backend
        .nudge_sidebar_width(&name, &pane, initial_cols, u16::MAX)
        .expect("widen sidebar");
    let wider = wait_for_sidebar_columns_matching(
        xdg,
        &name,
        listed.id,
        |columns| columns > initial,
        "native wider sidebar step",
    );
    assert!(
        wider > initial,
        "native wider step did not grow {initial}: {wider}"
    );

    let wider_cols = u16::try_from(wider).expect("sidebar width fits u16");
    backend
        .nudge_sidebar_width(&name, &pane, wider_cols, 1)
        .expect("narrow sidebar");
    let narrower = wait_for_sidebar_columns_matching(
        xdg,
        &name,
        listed.id,
        |columns| columns < wider,
        "native narrower sidebar step",
    );
    assert!(
        narrower < wider,
        "native narrower step did not shrink {wider}",
    );

    // Explicit `new-tab --layout` sidebars must also remain resizable. Zellij
    // pins panes whose KDL size is a bare integer, which was the old spelling
    // on this path even though template-born panes already used a percentage.
    let tab_name = "explicit width";
    backend
        .open_tab(&TabOptions {
            env: Default::default(),
            title: tab_name.to_owned(),
            panes: LayoutPanes {
                columns: vec![tiled_column(vec![PaneCmd {
                    argv: vec!["sleep".to_owned(), "600".to_owned()],
                    name: None,
                }])],
                focused_pane: 0,
            },
            focus: true,
            dock_sidebar: true,
            after: None,
            sidebar: sidebar.clone(),
        })
        .expect("open explicit tab");
    let explicit_tab_id = wait_for_named_work_pane_count(xdg, &name, tab_name, 1)[0].tab_id;
    let explicit = wait_for_tab_sidebar_pane(xdg, &name, explicit_tab_id, || {
        "explicit tab carries sidebar".to_owned()
    });
    let pane = PaneId::from_parts(MuxName::Zellij, format!("terminal_{}", explicit.id));
    let explicit_cols = u16::try_from(explicit.columns).expect("sidebar width fits u16");
    backend
        .nudge_sidebar_width(&name, &pane, explicit_cols, u16::MAX)
        .expect("widen explicit-layout sidebar");
    let resized = wait_for_sidebar_columns_matching(
        xdg,
        &name,
        explicit.id,
        |columns| columns > explicit.columns,
        "explicit-layout wider sidebar step",
    );
    assert!(
        resized > explicit.columns,
        "explicit-layout sidebar stayed resize-pinned at {} columns",
        explicit.columns,
    );
}

fn wait_for_sidebar_columns_matching(
    xdg: &std::path::Path,
    session: &str,
    pane_id: u64,
    mut ready: impl FnMut(u64) -> bool,
    label: &str,
) -> u64 {
    poll_until(
        std::time::Duration::from_secs(15),
        || {
            Ok(list_panes(xdg, session)?
                .panes
                .iter()
                .find(|pane| !pane.is_plugin && pane.id == pane_id)
                .map(|pane| pane.pane_columns))
        },
        |columns| columns.as_ref().is_some_and(|columns| ready(*columns)),
        label,
    )
    .unwrap_or_else(|| panic!("sidebar pane terminal_{pane_id} disappeared from {session}"))
}

#[test]
fn sidebar_widths_converge_after_resize_new_tab_and_shared_target() {
    require_zellij!();

    let room = LiveZellijSession::new("fixedw");
    let xdg = room.path();
    let name = room.name().to_owned();
    let cwd = TempDir::new().expect("cwd tempdir");

    let (_stub_dir, stub) = sidebar_stub_alive_for(600);
    let sidebar = sidebar_opts(&name, cwd.path(), stub, 340);
    let backend = ZellijBackend::with_runtime_dir(xdg);
    publish_room_bin(xdg, &sidebar);
    backend.open_sidebar(&sidebar, &[]).expect("open_sidebar");
    wait_for_pane_count(xdg, &name, 2);

    // The launch seed came from a 340-column terminal, but this attached client
    // is only 210 columns wide. The detached percentage seed therefore lands
    // near 42 columns while the live narrow-view step rounds up to 53.
    const VIEW_COLS: u64 = 210;
    let target_cols = u16::try_from(default_target_cols(u16::try_from(VIEW_COLS).unwrap()))
        .expect("target fits u16");
    let stop_step = VIEW_COLS.div_ceil(20);
    let target_band = || settled_band(u64::from(target_cols), stop_step);
    let _client =
        AttachedClient::attach(&room, u16::try_from(VIEW_COLS).expect("view fits u16"), 60);
    write_topology_cache_from_list_panes(xdg, &sidebar.workspace_id, &name);
    let _mirror = topology_cache_mirror(xdg, &sidebar.workspace_id, &name);
    assert!(
        wait_for_sidebar_columns(xdg, &name, &[42..=46]),
        "the capped launch seed rescales onto the smaller client, got {:?}",
        sidebar_columns_by_tab(xdg, &name),
    );

    assert_eq!(
        converge_each_sidebar_with_nudges(&backend, xdg, &name, target_cols, stop_step),
        1,
    );
    assert!(
        wait_for_sidebar_columns(xdg, &name, &[target_band()]),
        "the birth pane converges within half a step of the smaller view's {target_cols}-column target, got {:?}",
        sidebar_columns_by_tab(xdg, &name),
    );

    // A native tab inherits the 340-column launch probe's 5% grid seed,
    // then live convergence applies the narrow-view policy.
    open_new_tab(xdg, &name);
    wait_for_tab_count(xdg, &name, 2);
    assert!(
        wait_for_sidebar_columns(xdg, &name, &[target_band(), 42..=46]),
        "the native template births the new tab from the cap-aware launch seed, got {:?}",
        sidebar_columns_by_tab(xdg, &name),
    );
    assert_eq!(
        converge_each_sidebar_with_nudges(&backend, xdg, &name, target_cols, stop_step),
        1,
    );
    assert!(
        wait_for_sidebar_columns(xdg, &name, &[target_band(), target_band()]),
        "both tabs converge within half a step of the 25% live target, got {:?}",
        sidebar_columns_by_tab(xdg, &name),
    );

    // Keep one tab active while the two converged tabs need the room target;
    // the launch-seeded tab is within its tolerance unless it seeds at 46.
    open_new_tab(xdg, &name);
    wait_for_tab_count(xdg, &name, 3);
    assert!(
        wait_for_sidebar_columns(xdg, &name, &[target_band(), target_band(), 42..=46]),
        "the new tab starts at the launch seed while converged tabs stay narrow, got {:?}",
        sidebar_columns_by_tab(xdg, &name),
    );

    // A shared target applies to every existing tab, including the two
    // background tabs, and every future tab.
    let shared_band = || settled_band(40, stop_step);
    let off_shared_target = sidebar_columns_by_tab(xdg, &name)
        .values()
        .filter(|width| !shared_band().contains(width))
        .count();
    assert_eq!(
        converge_each_sidebar_with_nudges(&backend, xdg, &name, 40, stop_step),
        off_shared_target,
    );
    assert!(wait_for_sidebar_columns(
        xdg,
        &name,
        &[shared_band(), shared_band(), shared_band()]
    ));
    open_new_tab(xdg, &name);
    wait_for_tab_count(xdg, &name, 4);
    assert_eq!(
        converge_each_sidebar_with_nudges(&backend, xdg, &name, 40, stop_step),
        0,
    );
    assert!(
        wait_for_sidebar_columns(
            xdg,
            &name,
            &[shared_band(), shared_band(), shared_band(), shared_band()],
        ),
        "the shared target propagates to every tab, got {:?}",
        sidebar_columns_by_tab(xdg, &name),
    );
}

#[test]
fn sidebar_widths_agree_across_tabs_after_a_pinned_retarget() {
    require_zellij!();

    const VIEW_COLS: u16 = 213;
    const VIEW_ROWS: u16 = 60;

    let room = LiveZellijSession::new("nearest-width");
    let xdg = room.path();
    let name = room.name().to_owned();
    let cwd = TempDir::new().expect("cwd tempdir");
    let (_stub_dir, stub) = sidebar_stub_alive_for(600);
    let mut sidebar = sidebar_opts(&name, cwd.path(), stub, VIEW_COLS);
    let backend = ZellijBackend::with_runtime_dir(xdg);
    publish_room_bin(xdg, &sidebar);
    backend.open_sidebar(&sidebar, &[]).expect("open sidebar");
    wait_for_pane_count(xdg, &name, 2);
    let _client = AttachedClient::attach(&room, VIEW_COLS, VIEW_ROWS);

    let native_step = u64::from(VIEW_COLS).div_ceil(20);
    let initial_target = sidebar
        .target
        .zellij_step(Some(VIEW_COLS), sidebar.max_percent)
        .1
        .get();
    converge_each_sidebar_with_nudges(&backend, xdg, &name, initial_target, native_step);
    let settled = sidebar_columns_by_tab(xdg, &name)
        .into_values()
        .next()
        .expect("birth sidebar");
    let target_cols = u16::try_from(settled + 2).expect("pinned target fits u16");
    sidebar.target = rimz::mux::SidebarTarget {
        share: rimz::mux::WidthPermille::from_cols(
            std::num::NonZeroU16::new(target_cols).expect("nonzero target"),
            std::num::NonZeroU16::new(VIEW_COLS).expect("nonzero view"),
        ),
        max_cols: sidebar.target.max_cols,
        pinned: true,
    };

    converge_each_sidebar_with_nudges(&backend, xdg, &name, target_cols, native_step);
    backend
        .open_tab(&TabOptions {
            env: Default::default(),
            title: "retargeted".to_owned(),
            panes: LayoutPanes {
                columns: vec![tiled_column(vec![PaneCmd {
                    argv: vec!["sleep".to_owned(), "600".to_owned()],
                    name: None,
                }])],
                focused_pane: 0,
            },
            focus: true,
            dock_sidebar: true,
            after: None,
            sidebar: sidebar.clone(),
        })
        .expect("open retargeted tab");
    wait_for_tab_count(xdg, &name, 2);
    converge_each_sidebar_with_nudges(&backend, xdg, &name, target_cols, native_step);

    let widths: Vec<_> = sidebar_columns_by_tab(xdg, &name).into_values().collect();
    let spread = widths.iter().max().expect("widest sidebar")
        - widths.iter().min().expect("narrowest sidebar");
    assert!(
        widths
            .iter()
            .all(|width| settled_band(u64::from(target_cols), native_step).contains(width)),
        "nearest-reachable convergence overshot target {target_cols}: {widths:?}",
    );
    assert!(
        spread <= 3,
        "nearest-reachable convergence left cross-tab widths {widths:?}",
    );
}

fn converge_each_sidebar_with_nudges(
    backend: &ZellijBackend,
    xdg: &std::path::Path,
    session: &str,
    target_cols: u16,
    step_cols: u64,
) -> usize {
    let band = settled_band(u64::from(target_cols), step_cols);
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(10);
    let mut resized = std::collections::HashSet::new();
    loop {
        let snapshot = list_panes(xdg, session).expect("list panes while nudging widths");
        let sidebars: Vec<_> = snapshot
            .panes
            .iter()
            .filter(|pane| pane.is_sidebar())
            .collect();
        let pending: Vec<_> = sidebars
            .into_iter()
            .filter(|pane| !band.contains(&pane.pane_columns))
            .collect();
        if pending.is_empty() {
            return resized.len();
        }
        assert!(
            std::time::Instant::now() < deadline,
            "sidebars did not converge to {target_cols} columns",
        );
        for pane in pending {
            let pane_id = PaneId::from_parts(MuxName::Zellij, format!("terminal_{}", pane.id));
            let current_cols = u16::try_from(pane.pane_columns).expect("sidebar width fits u16");
            backend
                .nudge_sidebar_width(session, &pane_id, current_cols, target_cols)
                .expect("nudge sidebar width");
            resized.insert(pane.id);
        }
        std::thread::sleep(std::time::Duration::from_millis(100));
    }
}
