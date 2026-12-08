use super::*;
use crate::ids::{SidebarInstanceId, WorkspaceId};
use crate::sidebar_pane::host::bind_wake_socket;
use crate::wakeup::events::{SidebarEvent, SidebarEventEnvelope};

fn target(cols: u16) -> NonZeroU16 {
    NonZeroU16::new(cols).expect("nonzero target")
}

fn burst_deadline(controller: &WidthController) -> Instant {
    controller
        .key_burst
        .as_ref()
        .expect("an open key burst")
        .deadline
}

fn width_intents(diag: &DiagSink) -> Vec<(u16, Option<u16>, SidebarWidthIntentVerdict)> {
    std::fs::read_to_string(diag.log_path().unwrap())
        .unwrap()
        .lines()
        .filter_map(|line| {
            match serde_json::from_str::<crate::diag::record::DiagEnvelope>(line)
                .unwrap()
                .event
            {
                crate::diag::record::DiagEvent::SidebarWidthIntent {
                    own_cols,
                    target_cols,
                    verdict,
                    ..
                } => Some((own_cols, target_cols, verdict)),
                _ => None,
            }
        })
        .collect()
}

fn native_step(cols: u16, exact: bool) -> crate::mux::WidthStep {
    crate::mux::WidthStep {
        cols,
        stop_step_cols: cols,
        exact,
        view_cols: 200,
        fullscreen_active: None,
    }
}

#[test]
fn forty_width_backstops_share_topology_but_keep_pane_inputs() {
    use crate::mux::zellij::pane_topology;
    use std::sync::{Arc, Mutex};
    let (_dir, runtime, _) = controller(MuxName::Zellij);
    write_zellij_topology(&runtime);
    let mut cache = pane_topology::read_pane_topology_cache(&runtime, "rimz-test").unwrap();
    let template = std::mem::take(&mut cache.panes);
    cache.panes = (0..40)
        .flat_map(|n| {
            template.iter().cloned().map(move |mut pane| {
                pane.id += 2 * n;
                pane.tab_position = n;
                pane.stable_tab_id = Some(n);
                if pane.id % 2 == 0 {
                    pane.pane_columns = pane.pane_columns.map(|cols| cols + n);
                    pane.is_fullscreen = n == 39;
                }
                pane
            })
        })
        .collect();
    // Distinct view widths exercise the multi-client latch rule.
    cache.clients = Some(
        serde_json::from_value(serde_json::json!({"views": [
            {"client_id": 1, "pane_id": {"kind": "terminal", "id": 2}},
            {"client_id": 2, "pane_id": {"kind": "plugin", "id": 9}}
        ]}))
        .unwrap(),
    );
    pane_topology::write_pane_topology_cache(&runtime, &cache).unwrap();
    let geometry = Arc::new(Mutex::new(crate::mux::zellij::WidthMemo::default()));
    let diag = DiagSink::disabled();
    let mut controllers: Vec<_> = (0..40)
        .map(|n| {
            let mut own = WidthController::new(
                runtime.clone(),
                "rimz-test".to_owned(),
                Some(PaneId::from_parts(
                    MuxName::Zellij,
                    format!("terminal_{}", 2 * n + 1),
                )),
                MuxName::Zellij,
                crate::mux::SidebarWidth::default(),
            );
            own.geometry = geometry.clone();
            own.reload_target(&crate::config::ThemeConfig::default(), None, &diag);
            own
        })
        .collect();
    pane_topology::take_reads();
    crate::mux::zellij::take_width_derivations();
    for (n, own) in controllers.iter_mut().enumerate() {
        own.backstop(
            Some(30 + n as u16),
            Some(n + 1),
            Some(cache.produced_at_ms),
            &diag,
        );
        assert_eq!(own.current_view_cols, Some(200 + n as u16));
        assert_eq!(own.last_siblings, Some(n + 1));
        assert_eq!(own.fullscreen_observed_at_ms, Some(cache.produced_at_ms));
        assert_eq!(own.convergence.is_fullscreen_held(), n == 39);
    }
    assert_eq!(
        pane_topology::take_reads(),
        0,
        "unchanged topology backstops do no JSON reads"
    );
    assert_eq!(crate::mux::zellij::take_width_derivations(), 0);
    assert!(
        controllers[0]
            .refresh_target(Some(cache.produced_at_ms + 1), false)
            .is_none()
    );
    assert!(
        controllers[1]
            .refresh_target(Some(cache.produced_at_ms), false)
            .is_some()
    );
    assert_eq!(
        pane_topology::take_reads(),
        0,
        "each pane's freshness floor is checked against the shared table"
    );
}

#[cfg(unix)]
fn tmux_width_memo(panes: &str) -> (tempfile::TempDir, crate::mux::tmux::WidthMemo) {
    let (dir, program) = crate::mux::zellij::tests::support::zellij_shim(
        r#"#!/bin/sh
dir=$(dirname "$0")
printf '%s\n' "$*" >> "$dir/argv"
case "$4" in
  list-panes) cat "$dir/panes" ;;
  display-message) printf '333\n' ;;
  *) exit 1 ;;
esac
"#,
    );
    std::fs::write(dir.path().join("panes"), panes).unwrap();
    let mut backend = crate::mux::tmux::TmuxBackend::with_socket("/test/socket");
    backend.program = Some(program);
    (dir, crate::mux::tmux::WidthMemo::new(backend))
}

#[cfg(unix)]
#[test]
fn forty_tmux_width_backstops_share_one_session_sample() {
    let panes: String = (1..=40)
        .map(|n| format!("%{n} @{n} 50 {} 1\n", 199 + n))
        .collect();
    let (shim, memo) = tmux_width_memo(&panes);
    let (_dir, runtime, _) = controller(MuxName::Tmux);
    let geometry = Arc::new(Mutex::new(memo));
    let now = Instant::now();
    let diag = DiagSink::disabled();
    for n in 1_u16..=40 {
        let view_cols = 199 + n;
        let own_cols = view_cols.div_ceil(4);
        let mut own = WidthController::new(
            runtime.clone(),
            "rimz-test".to_owned(),
            Some(PaneId::from_parts(MuxName::Tmux, format!("%{n}"))),
            MuxName::Tmux,
            crate::mux::SidebarWidth::default(),
        );
        own.tmux_geometry = geometry.clone();
        own.baseline_probe_deadline = None;
        own.convergence.retarget(Some(target(own_cols)));
        own.convergence.idle = Some(WidthIdle {
            at: own_cols,
            reason: WidthIdleReason::ReachedTolerance,
        });
        own.idle_retry_deadline = Some(now);
        own.backstop_at(Some(own_cols), None, None, &diag, now);
        assert_eq!(own.current_view_cols, Some(view_cols));
    }
    let argv = std::fs::read_to_string(shim.path().join("argv")).unwrap();
    assert_eq!(argv.lines().count(), 1, "one sample serves forty backstops");
    assert!(argv.contains("list-panes -s -t rimz-test"));
}

#[cfg(unix)]
#[test]
fn tmux_width_floor_requires_a_sample_started_after_the_floor() {
    let (shim, memo) = tmux_width_memo("%1 @1 50 200 1\n");
    let (_dir, _runtime, mut own) = controller(MuxName::Tmux);
    own.tmux_geometry = Arc::new(Mutex::new(memo));
    let pane = own.pane.clone().unwrap();
    let _ = own.width_step(&pane, None).unwrap();
    let floor = crate::utils::time::unix_now_ms();
    std::fs::write(shim.path().join("panes"), "%1 @1 50 320 1\n").unwrap();

    let step = own.width_step(&pane, Some(floor)).unwrap();

    assert_eq!(
        step.view_cols, 320,
        "pre-floor geometry cannot serve the event"
    );
    let argv = std::fs::read_to_string(shim.path().join("argv")).unwrap();
    assert_eq!(argv.lines().count(), 2);
}

#[cfg(unix)]
#[test]
fn tmux_width_floorless_request_reprobes_instead_of_reusing_old_geometry() {
    let (shim, memo) = tmux_width_memo("%1 @1 50 200 1\n");
    let (_dir, _runtime, mut own) = controller(MuxName::Tmux);
    own.tmux_geometry = Arc::new(Mutex::new(memo));
    let pane = own.pane.clone().unwrap();
    let _ = own.width_step(&pane, None).unwrap();
    // Equal millisecond stamps may share a sample; this request must be strictly later.
    std::thread::sleep(Duration::from_millis(1));
    std::fs::write(shim.path().join("panes"), "%1 @1 50 319 1\n").unwrap();

    let step = own.width_step(&pane, None).unwrap();

    assert_eq!(
        step.view_cols, 319,
        "a new floorless request needs live geometry"
    );
    assert_eq!(
        std::fs::read_to_string(shim.path().join("argv"))
            .unwrap()
            .lines()
            .count(),
        2,
    );
}

#[cfg(unix)]
#[test]
fn tmux_width_missing_pane_falls_back_to_its_live_window() {
    let (shim, memo) = tmux_width_memo("%2 @2 50 200 1\n");
    let (_dir, _runtime, mut own) = controller(MuxName::Tmux);
    own.tmux_geometry = Arc::new(Mutex::new(memo));
    let pane = own.pane.clone().unwrap();

    let step = own.width_step(&pane, None).unwrap();

    assert_eq!(step.view_cols, 333);
    assert_eq!(step.cols, 2);
    assert_eq!(step.stop_step_cols, 1);
    assert!(step.exact);
    assert_eq!(step.fullscreen_active, None);
    let argv = std::fs::read_to_string(shim.path().join("argv")).unwrap();
    assert_eq!(argv.lines().count(), 2);
    assert!(argv.contains("display-message -p -t %1 #{window_width}"));
}

#[cfg(unix)]
#[test]
fn tmux_width_backstops_share_failed_attempts_until_their_deadline_expires() {
    use crate::mux::tmux::WidthRequest;

    let (shim, mut memo) = tmux_width_memo("");
    std::fs::remove_file(shim.path().join("panes")).unwrap();
    let pane = PaneId::from_parts(MuxName::Tmux, "%1");
    let deadline_ms = crate::utils::time::unix_now_ms();
    for _ in 0..40 {
        let step = memo
            .step(
                "rimz-test",
                &pane,
                WidthRequest::Backstop {
                    deadline_ms,
                    max_age: IDLE_RETRY,
                },
            )
            .unwrap();
        assert_eq!(step.view_cols, 0);
    }
    let argv = std::fs::read_to_string(shim.path().join("argv")).unwrap_or_default();
    assert_eq!(argv.lines().count(), 1, "a failure is also single-flight");
    memo.step(
        "rimz-test",
        &pane,
        WidthRequest::Backstop {
            deadline_ms: crate::utils::time::unix_now_ms() + 5_000,
            max_age: IDLE_RETRY,
        },
    )
    .unwrap();
    assert_eq!(
        std::fs::read_to_string(shim.path().join("argv"))
            .unwrap()
            .lines()
            .count(),
        2,
    );
}

#[cfg(unix)]
#[test]
fn tmux_width_baseline_recovers_after_a_post_floor_probe_failure() {
    let (shim, memo) = tmux_width_memo("");
    std::fs::remove_file(shim.path().join("panes")).unwrap();
    let (_dir, _runtime, mut own) = controller(MuxName::Tmux);
    own.tmux_geometry = Arc::new(Mutex::new(memo));
    own.started_at_ms = crate::utils::time::unix_now_ms().saturating_sub(1_000);
    let now = Instant::now();
    let diag = DiagSink::disabled();
    own.backstop_at(Some(72), None, None, &diag, now);
    assert_eq!(own.current_view_cols, None);

    std::fs::write(shim.path().join("panes"), "%1 @1 72 320 1\n").unwrap();
    own.backstop_at(Some(72), None, None, &diag, now + FEEDBACK_TIMEOUT);

    assert_eq!(own.current_view_cols, Some(320));
    assert_eq!(own.convergence.target(), Some(target(72)));
    assert_eq!(
        std::fs::read_to_string(shim.path().join("argv"))
            .unwrap()
            .lines()
            .count(),
        2,
    );
}

#[test]
fn exact_feedback_never_widens_the_native_tolerance() {
    let now = Instant::now();
    let mut control = WidthControl::new(Some(target(60)));
    control.seed_native_step(native_step(1, true));
    assert_eq!(control.decide(1, now), Some((1, 60)));
    assert_eq!(control.decide(60, now + Duration::from_millis(10)), None);
    assert_eq!(
        control.decide(85, now + Duration::from_millis(20)),
        Some((85, 60))
    );
    assert_eq!(control.stop_step(), 1);
}

#[test]
fn first_post_resize_sibling_count_cannot_prove_a_drag() {
    let (dir, runtime, mut controller) = controller(MuxName::Zellij);
    write_zellij_topology_for_view(&runtime, 240);
    let diag = crate::diag::DiagSink::under(
        dir.path().to_path_buf(),
        runtime.workspace_id.clone(),
        "rimz-test",
        None,
    );
    controller.reload_target(&crate::config::ThemeConfig::default(), None, &diag);
    assert_eq!(controller.convergence.target(), Some(target(60)));
    controller.observe(121, SidebarWidthControlTrigger::ResizeFeedback, &diag);
    controller.classification_deadline = Some(Instant::now());
    controller.backstop(Some(121), Some(1), Some(u64::MAX), &diag);

    assert_eq!(crate::mux::width_target::pinned(&runtime), None);
    assert_eq!(controller.convergence.target(), Some(target(60)));
    assert!(controller.convergence.in_flight());
    let text = std::fs::read_to_string(diag.log_path().unwrap()).unwrap();
    assert!(text.lines().any(|line| matches!(
        serde_json::from_str::<crate::diag::record::DiagEnvelope>(line).unwrap().event,
        crate::diag::record::DiagEvent::SidebarWidthIntent {
            trigger: SidebarWidthIntentTrigger::MouseAdopt,
            verdict: SidebarWidthIntentVerdict::RejectedUnproven,
            ..
        }
    )));
}

fn controller(mux: MuxName) -> (tempfile::TempDir, RuntimePaths, WidthController) {
    let dir = tempfile::tempdir().expect("tempdir");
    let workspace = WorkspaceId::from_project_root(dir.path());
    let runtime = RuntimePaths::under(workspace, dir.path()).expect("runtime");
    runtime.ensure_dirs().expect("runtime dirs");
    let pane = match mux {
        MuxName::Tmux => PaneId::from_parts(mux, "%1"),
        MuxName::Zellij => PaneId::from_parts(mux, "terminal_1"),
    };
    let controller = WidthController::new(
        runtime.clone(),
        "rimz-test".to_owned(),
        Some(pane),
        mux,
        crate::mux::SidebarWidth::default(),
    );
    (dir, runtime, controller)
}

fn write_zellij_topology(runtime: &RuntimePaths) {
    write_zellij_topology_for_view(runtime, 200);
}

fn write_zellij_sidebar_only_topology(runtime: &RuntimePaths, sidebar_cols: u16) {
    write_zellij_topology_panes(
        runtime,
        sidebar_cols,
        None,
        crate::utils::time::unix_now_ms(),
        true,
    );
}

fn write_zellij_topology_for_view(runtime: &RuntimePaths, view_cols: u16) {
    write_zellij_topology_for_view_at(runtime, view_cols, crate::utils::time::unix_now_ms());
}

fn write_zellij_fullscreen_topology(runtime: &RuntimePaths, active: bool) -> u64 {
    let mut cache =
        match crate::mux::zellij::pane_topology::read_pane_topology_cache(runtime, "rimz-test") {
            Some(cache) => cache,
            None => {
                write_zellij_topology(runtime);
                crate::mux::zellij::pane_topology::read_pane_topology_cache(runtime, "rimz-test")
                    .expect("topology cache")
            }
        };
    cache.produced_at_ms = cache
        .produced_at_ms
        .saturating_add(1)
        .max(crate::utils::time::unix_now_ms());
    cache.panes[1].is_fullscreen = active;
    crate::mux::zellij::pane_topology::write_pane_topology_cache(runtime, &cache)
        .expect("write fullscreen topology");
    cache.produced_at_ms
}

fn write_zellij_topology_for_view_at(runtime: &RuntimePaths, view_cols: u16, produced_at_ms: u64) {
    write_zellij_topology_panes(
        runtime,
        80.min(view_cols / 2),
        Some(view_cols),
        produced_at_ms,
        true,
    );
}

fn write_zellij_topology_panes(
    runtime: &RuntimePaths,
    sidebar_cols: u16,
    view_cols: Option<u16>,
    produced_at_ms: u64,
    tab_viewed: bool,
) {
    use crate::mux::zellij::pane_topology::{
        PaneTopologyCache, PaneTopologyPane, TopologyClientView, TopologyClients, ZellijPaneId,
    };

    let pane = |id, pane_x, pane_columns, title: &str| PaneTopologyPane {
        id,
        is_plugin: false,
        is_fullscreen: false,
        is_held: false,
        exited: false,
        is_suppressed: false,
        is_floating: false,
        tab_position: 0,
        tab_viewed,
        stable_tab_id: Some(0),
        tab_name: None,
        pane_columns: Some(pane_columns),
        pane_x: Some(pane_x),
        title: Some(title.to_owned()),
        pane_command: None,
        pane_cwd: None,
        pane_pid: None,
        terminal_command: None,
    };
    crate::mux::zellij::pane_topology::write_pane_topology_cache(
        runtime,
        &PaneTopologyCache {
            session_name: "rimz-test".to_owned(),
            produced_at_ms,
            writer: None,
            focused_pane: None,
            clients_withheld: false,
            clients: Some(TopologyClients {
                human_clients: None,
                viewed_panes: None,
                views: if tab_viewed {
                    vec![TopologyClientView {
                        client_id: 1,
                        pane_id: ZellijPaneId::Terminal(if view_cols.is_some() { 2 } else { 1 }),
                    }]
                } else {
                    Vec::new()
                },
            }),
            panes: std::iter::once(pane(1, 0, u64::from(sidebar_cols), "rimz-sidebar"))
                .chain(view_cols.map(|view_cols| {
                    pane(
                        2,
                        u64::from(sidebar_cols),
                        u64::from(view_cols.saturating_sub(sidebar_cols)),
                        "work",
                    )
                }))
                .collect(),
        },
    )
    .expect("write pane topology");
}

fn write_zellij_topology_without_rectangles(runtime: &RuntimePaths, produced_at_ms: u64) {
    use crate::mux::zellij::pane_topology::{PaneTopologyCache, PaneTopologyPane};

    let pane = |id, title: &str| PaneTopologyPane {
        id,
        is_plugin: false,
        is_fullscreen: false,
        is_held: false,
        exited: false,
        is_suppressed: false,
        is_floating: false,
        tab_position: 0,
        tab_viewed: true,
        stable_tab_id: Some(0),
        tab_name: None,
        pane_columns: None,
        pane_x: None,
        title: Some(title.to_owned()),
        pane_command: None,
        pane_cwd: None,
        pane_pid: None,
        terminal_command: None,
    };
    crate::mux::zellij::pane_topology::write_pane_topology_cache(
        runtime,
        &PaneTopologyCache {
            session_name: "rimz-test".to_owned(),
            produced_at_ms,
            writer: None,
            focused_pane: None,
            clients_withheld: true,
            clients: None,
            panes: vec![pane(1, "rimz-sidebar"), pane(2, "work")],
        },
    )
    .expect("write pane topology without rectangles");
}

fn expire_no_progress_cycle(
    controller: &mut WidthController,
    measured_cols: u16,
    diag: &crate::diag::DiagSink,
) {
    for _ in 0..2 {
        controller
            .convergence
            .in_flight
            .as_mut()
            .expect("width nudge in flight")
            .at = Instant::now() - FEEDBACK_TIMEOUT;
        controller.observe(measured_cols, SidebarWidthControlTrigger::Backstop, diag);
    }
}

fn park_after_silent_backend(
    controller: &mut WidthController,
    measured_cols: u16,
    diag: &crate::diag::DiagSink,
) {
    expire_no_progress_cycle(controller, measured_cols, diag);
    assert_eq!(
        controller.convergence.idle.map(|idle| idle.reason),
        Some(WidthIdleReason::NoProgress),
    );
    controller.idle_retry_deadline = Some(Instant::now() - Duration::from_millis(1));
    controller.backstop(Some(measured_cols), Some(1), None, diag);
    expire_no_progress_cycle(controller, measured_cols, diag);
    assert!(controller.convergence.is_unacknowledged());
}

#[test]
fn one_target_converges_from_both_directions_and_none_stays_idle() {
    let now = Instant::now();
    let mut control = WidthControl::new(Some(target(72)));
    assert_eq!(control.decide(80, now), Some((80, 72)));

    let mut control = WidthControl::new(Some(target(72)));
    assert_eq!(control.decide(60, now), Some((60, 72)));

    let mut control = WidthControl::new(None);
    assert_eq!(control.decide(60, now), None);
}

#[test]
fn fullscreen_hold_ignores_width_changes_until_topology_releases() {
    let now = Instant::now();
    let mut control = WidthControl::new(Some(target(72)));

    assert!(!control.observe_fullscreen(true, 200));
    assert!(control.is_fullscreen_held());
    assert!(!control.needs_adjustment(200));
    assert_eq!(control.decide(200, now), None);
    control.rearm();
    assert!(control.is_fullscreen_held());

    assert!(control.observe_fullscreen(false, 200));
    assert!(!control.is_fullscreen_held());
    assert_eq!(control.decide(200, now), Some((200, 72)));
}

#[test]
fn fullscreen_hold_never_arms_idle_retry_and_clear_resumes_convergence() {
    let (_dir, runtime, mut controller) = controller(MuxName::Zellij);
    let diag = crate::diag::DiagSink::disabled();
    let held_at_ms = write_zellij_fullscreen_topology(&runtime, true);

    controller.backstop(Some(200), Some(1), Some(held_at_ms), &diag);
    assert!(controller.convergence.is_fullscreen_held());
    assert!(!controller.convergence.in_flight());
    assert_eq!(controller.idle_retry_deadline, None);

    controller.idle_retry_deadline = Some(Instant::now() - IDLE_RETRY);
    controller.backstop(Some(200), Some(1), Some(held_at_ms), &diag);
    assert_eq!(controller.idle_retry_deadline, None);
    assert!(!controller.convergence.in_flight());

    let released_at_ms = write_zellij_fullscreen_topology(&runtime, false);
    controller.backstop(Some(200), Some(1), Some(released_at_ms), &diag);
    assert!(!controller.convergence.is_fullscreen_held());
    assert!(controller.convergence.in_flight());
}

#[test]
fn fullscreen_hold_rejects_width_intent_without_pinning_the_room_share() {
    let (dir, runtime, mut controller) = controller(MuxName::Zellij);
    let diag = crate::diag::DiagSink::under(
        dir.path().to_path_buf(),
        runtime.workspace_id.clone(),
        "rimz-test",
        None,
    );
    let held_at_ms = write_zellij_fullscreen_topology(&runtime, true);

    controller.backstop(Some(200), Some(1), Some(held_at_ms), &diag);
    controller.adjust(200, WidthAdjust::Wider);
    controller.backstop_at(
        Some(200),
        Some(1),
        Some(held_at_ms),
        &diag,
        burst_deadline(&controller),
    );

    assert!(controller.convergence.is_fullscreen_held());
    assert_eq!(crate::mux::width_target::pinned(&runtime), None);
    let text = std::fs::read_to_string(diag.log_path().expect("diagnostic path"))
        .expect("fullscreen rejection diagnostic");
    let event = serde_json::from_str::<crate::diag::record::DiagEnvelope>(
        text.lines().next().expect("diagnostic event"),
    )
    .expect("diagnostic envelope")
    .event;
    assert!(matches!(
        event,
        crate::diag::record::DiagEvent::SidebarWidthIntent {
            trigger: SidebarWidthIntentTrigger::Wider,
            base_cols: 200,
            verdict: SidebarWidthIntentVerdict::RejectedFullscreen,
            ..
        }
    ));
}

#[test]
fn fullscreen_hold_cancels_pending_classification_across_structural_change() {
    let (_dir, runtime, mut controller) = controller(MuxName::Zellij);
    write_zellij_topology(&runtime);
    let diag = crate::diag::DiagSink::disabled();
    controller.last_siblings = Some(1);
    controller.siblings_stable_since_ms = Some(0);
    controller.reload_target(&crate::config::ThemeConfig::default(), None, &diag);
    controller.observe(83, SidebarWidthControlTrigger::ResizeFeedback, &diag);
    assert!(controller.classification_deadline.is_some());

    let held_at_ms = write_zellij_fullscreen_topology(&runtime, true);
    controller.classification_deadline = Some(Instant::now());
    controller.backstop(Some(200), Some(2), Some(held_at_ms), &diag);

    assert!(controller.convergence.is_fullscreen_held());
    assert_eq!(controller.classification_deadline, None);
    assert_eq!(controller.classification_resize_at_ms, None);
    assert_eq!(crate::mux::width_target::pinned(&runtime), None);
    assert!(!controller.convergence.in_flight());
}

#[test]
fn narrower_after_an_exact_pin_issues_a_resize() {
    let now = Instant::now();
    let step = crate::mux::WidthStep {
        cols: 10,
        stop_step_cols: 11,
        exact: false,
        view_cols: 213,
        fullscreen_active: None,
    };
    let narrowed = crate::mux::width::adjust_target_cols(
        64,
        WidthAdjust::Narrower,
        step,
        crate::mux::width::MIN_ADJUSTABLE_WIDTH,
        107,
    )
    .expect("narrower target");
    let mut control = WidthControl::new(Some(target(64)));
    control.seed_native_step(step);

    control.retarget(Some(narrowed));

    assert_eq!(narrowed, target(53));
    assert_eq!(control.decide(64, now), Some((64, 53)));
}

#[test]
fn width_target_pin_broadcasts_without_a_producer_fetch() {
    let (dir, runtime, _controller) = controller(MuxName::Tmux);
    let instance = SidebarInstanceId::new();
    let socket_path = runtime.sock_dir.join("width-target-test.sock");
    let socket = bind_wake_socket(&socket_path).expect("bind host room socket");
    socket
        .set_read_timeout(Some(Duration::from_secs(1)))
        .expect("set socket timeout");
    crate::wakeup::heartbeat::write_heartbeat(
        &runtime,
        runtime.workspace_id.clone(),
        &instance,
        MuxName::Tmux,
        "rimz-test",
        &socket_path,
        None,
        None,
    )
    .expect("write heartbeat");

    let permille = crate::mux::width_target::pin(
        &runtime,
        crate::mux::SidebarWidth::default(),
        target(82),
        200,
    )
    .expect("pin width target");
    assert_eq!(crate::mux::width_target::pinned(&runtime), Some(permille));
    let mut payload = [0_u8; 1024];
    let received = socket.recv(&mut payload).expect("receive target broadcast");
    let envelope: SidebarEventEnvelope =
        serde_json::from_slice(&payload[..received]).expect("decode target broadcast");
    assert_eq!(envelope.event, SidebarEvent::WidthTargetChanged);
    drop(dir);
}

#[test]
fn relative_press_never_moves_a_converging_target_against_its_direction() {
    let (_dir, _runtime, mut controller) = controller(MuxName::Zellij);
    controller.current_view_cols = Some(200);
    controller
        .convergence
        .seed_native_step(native_step(10, false));

    controller.convergence.retarget(Some(target(40)));
    controller.adjust(80, WidthAdjust::Narrower);
    assert_eq!(controller.convergence.target(), Some(target(40)));

    controller.convergence.retarget(Some(target(80)));
    controller.adjust(40, WidthAdjust::Wider);
    assert_eq!(controller.convergence.target(), Some(target(80)));
}

#[test]
fn zellij_uses_live_step_and_clamps_floor_crossing() {
    let (_dir, runtime, mut controller) = controller(MuxName::Zellij);
    write_zellij_topology(&runtime);
    let diag = crate::diag::DiagSink::disabled();

    controller.adjust(80, WidthAdjust::Wider);
    assert_eq!(controller.convergence.target(), Some(target(90)));
    controller.adjust(80, WidthAdjust::Wider);
    assert_eq!(controller.convergence.target(), Some(target(90)));
    assert_eq!(crate::mux::width_target::pinned(&runtime), None);
    controller.backstop_at(Some(90), None, None, &diag, burst_deadline(&controller));
    let prior = NonZeroU16::new(30).expect("prior target");
    let prior_share =
        crate::mux::width_target::pin(&runtime, crate::mux::SidebarWidth::default(), prior, 200)
            .expect("pin prior target");
    controller.reload_target(&crate::config::ThemeConfig::default(), None, &diag);
    controller.adjust(30, WidthAdjust::Narrower);
    assert_eq!(controller.convergence.target(), Some(target(30)));
    controller.backstop_at(Some(30), None, None, &diag, burst_deadline(&controller));
    assert_eq!(
        crate::mux::width_target::pinned(&runtime),
        Some(prior_share),
        "the first grid step reaching the floor rejects a narrower key",
    );
}

#[test]
fn width_key_burst_reprobes_a_view_resized_since_the_last_proof() {
    let (dir, runtime, mut controller) = controller(MuxName::Zellij);
    let diag = crate::diag::DiagSink::under(
        dir.path().to_path_buf(),
        runtime.workspace_id.clone(),
        "rimz-test",
        None,
    );
    write_zellij_topology_for_view_at(&runtime, 49, controller.started_at_ms);
    controller.backstop(Some(24), Some(1), None, &diag);
    assert_eq!(controller.current_view_cols, Some(49));
    assert_eq!(controller.convergence.target(), Some(target(25)));

    write_zellij_topology_for_view(&runtime, 320);
    controller.adjust(121, WidthAdjust::Wider);
    assert_eq!(
        controller.key_burst.as_ref().unwrap().verdict,
        SidebarWidthIntentVerdict::Accepted,
    );
    assert_eq!(controller.current_view_cols, Some(320));
    assert_eq!(controller.convergence.target(), Some(target(137)));
    controller.backstop_at(Some(137), None, None, &diag, burst_deadline(&controller));

    assert_eq!(
        width_intents(&diag),
        vec![(121, Some(144), SidebarWidthIntentVerdict::Accepted)]
    );
    assert_eq!(
        crate::mux::width_target::pinned(&runtime),
        Some(crate::mux::WidthPermille::from_cols(
            target(137),
            target(320)
        ))
    );
}

#[test]
fn width_key_burst_narrower_steps_from_the_target_resolved_on_the_live_view() {
    let (dir, runtime, mut controller) = controller(MuxName::Zellij);
    let diag = crate::diag::DiagSink::under(
        dir.path().to_path_buf(),
        runtime.workspace_id.clone(),
        "rimz-test",
        None,
    );
    write_zellij_topology_for_view_at(&runtime, 49, controller.started_at_ms);
    controller.backstop(Some(24), Some(1), None, &diag);
    crate::mux::width_target::pin(
        &runtime,
        crate::mux::SidebarWidth::default(),
        target(24),
        49,
    )
    .expect("pin prior target");

    let own_cols = 154;
    let view_cols = 320;
    let expected_target = target(own_cols - 16);
    write_zellij_topology_panes(
        &runtime,
        own_cols,
        Some(view_cols),
        crate::utils::time::unix_now_ms(),
        true,
    );
    controller.adjust(own_cols, WidthAdjust::Narrower);
    assert_eq!(controller.current_view_cols, Some(view_cols));
    assert_eq!(
        controller.key_burst.as_ref().unwrap().verdict,
        SidebarWidthIntentVerdict::Accepted,
    );
    assert_eq!(controller.convergence.target(), Some(expected_target));
    controller.backstop_at(
        Some(expected_target.get()),
        None,
        None,
        &diag,
        burst_deadline(&controller),
    );

    assert_eq!(
        width_intents(&diag),
        vec![(own_cols, Some(144), SidebarWidthIntentVerdict::Accepted,)]
    );
    assert_eq!(
        crate::mux::width_target::pinned(&runtime),
        Some(crate::mux::WidthPermille::from_cols(
            expected_target,
            target(view_cols),
        ))
    );
}

#[test]
fn width_key_burst_keeps_the_last_proven_view_when_the_probe_fails() {
    let (dir, runtime, mut controller) = controller(MuxName::Zellij);
    let diag = crate::diag::DiagSink::under(
        dir.path().to_path_buf(),
        runtime.workspace_id.clone(),
        "rimz-test",
        None,
    );
    write_zellij_topology_for_view_at(&runtime, 49, controller.started_at_ms);
    controller.backstop(Some(24), Some(1), None, &diag);
    assert_eq!(controller.current_view_cols, Some(49));
    assert_eq!(controller.convergence.target(), Some(target(25)));

    std::fs::remove_file(crate::mux::zellij::pane_topology::pane_topology_cache_path(
        &runtime,
    ))
    .unwrap();
    controller.adjust(121, WidthAdjust::Wider);
    assert_eq!(controller.current_view_cols, Some(49));
    assert_eq!(controller.convergence.target(), Some(target(25)));
    controller.backstop_at(Some(121), None, None, &diag, burst_deadline(&controller));

    assert_eq!(
        width_intents(&diag),
        vec![(121, None, SidebarWidthIntentVerdict::RejectedCeiling)]
    );
    assert_eq!(crate::mux::width_target::pinned(&runtime), None);
}

#[test]
fn width_key_burst_saves_and_broadcasts_only_the_last_target_once() {
    let (dir, runtime, mut controller) = controller(MuxName::Zellij);
    write_zellij_topology(&runtime);
    let diag = crate::diag::DiagSink::under(
        dir.path().to_path_buf(),
        runtime.workspace_id.clone(),
        "rimz-test",
        None,
    );
    controller.reload_target(&crate::config::ThemeConfig::default(), None, &diag);
    // Opening the burst probes the topology, which would replace the exact step
    // seeded below with Zellij's relative one.
    controller.adjust(50, WidthAdjust::Wider);
    controller
        .convergence
        .seed_native_step(native_step(10, true));
    let socket_path = runtime.sock_dir.join("burst.sock");
    let socket = bind_wake_socket(&socket_path).unwrap();
    socket.set_nonblocking(true).unwrap();
    crate::wakeup::heartbeat::write_heartbeat(
        &runtime,
        runtime.workspace_id.clone(),
        &SidebarInstanceId::new(),
        MuxName::Zellij,
        "rimz-test",
        &socket_path,
        None,
        None,
    )
    .unwrap();
    for _ in 0..30 {
        controller.adjust(50, WidthAdjust::Wider);
    }
    assert_eq!(controller.convergence.target(), Some(target(100)));
    assert_eq!(crate::mux::width_target::pinned(&runtime), None);
    let mut payload = [0_u8; 1024];
    assert_eq!(
        socket.recv(&mut payload).unwrap_err().kind(),
        std::io::ErrorKind::WouldBlock
    );
    controller.backstop_at(
        Some(50),
        None,
        None,
        &diag,
        burst_deadline(&controller) - Duration::from_millis(1),
    );
    assert_eq!(crate::mux::width_target::pinned(&runtime), None);
    controller.backstop_at(Some(100), None, None, &diag, burst_deadline(&controller));
    assert_eq!(
        crate::mux::width_target::pinned(&runtime),
        Some(crate::mux::WidthPermille::from_percent(50))
    );
    let received = socket.recv(&mut payload).unwrap();
    let envelope: SidebarEventEnvelope = serde_json::from_slice(&payload[..received]).unwrap();
    assert_eq!(envelope.event, SidebarEvent::WidthTargetChanged);
    controller.backstop(Some(100), None, None, &diag);
    assert_eq!(
        socket.recv(&mut payload).unwrap_err().kind(),
        std::io::ErrorKind::WouldBlock
    );
    let text = std::fs::read_to_string(diag.log_path().unwrap()).unwrap();
    let intents: Vec<_> = text
        .lines()
        .filter_map(|line| {
            match serde_json::from_str::<crate::diag::record::DiagEnvelope>(line)
                .unwrap()
                .event
            {
                crate::diag::record::DiagEvent::SidebarWidthIntent {
                    base_cols,
                    target_cols,
                    verdict,
                    ..
                } => Some((base_cols, target_cols, verdict)),
                _ => None,
            }
        })
        .collect();
    assert_eq!(
        intents,
        vec![(50, Some(100), SidebarWidthIntentVerdict::Accepted)]
    );
}

#[test]
fn zellij_intent_without_topology_never_pins_a_phantom_share() {
    let (_dir, runtime, mut controller) = controller(MuxName::Zellij);

    controller.adjust(80, WidthAdjust::Narrower);
    assert_eq!(crate::mux::width_target::pinned(&runtime), None);
    controller.adjust(80, WidthAdjust::Wider);
    assert_eq!(crate::mux::width_target::pinned(&runtime), None);
}

#[test]
fn burst_commit_caps_against_a_view_resized_during_the_hold() {
    let (_dir, runtime, mut controller) = controller(MuxName::Zellij);
    let diag = crate::diag::DiagSink::disabled();
    write_zellij_topology_for_view(&runtime, 240);
    controller.reload_target(&crate::config::ThemeConfig::default(), None, &diag);
    controller.adjust(60, WidthAdjust::Wider);
    assert_eq!(controller.convergence.target(), Some(target(72)));
    write_zellij_topology_for_view(&runtime, 100);
    controller.backstop_at(Some(72), None, None, &diag, burst_deadline(&controller));
    assert_eq!(controller.convergence.target(), Some(target(50)));
    assert_eq!(
        crate::mux::width_target::pinned(&runtime),
        Some(crate::mux::WidthPermille::from_percent(50))
    );
}

#[test]
fn observation_without_a_controlled_pane_stays_idle() {
    let (_dir, runtime, _) = controller(MuxName::Tmux);
    let mut controller = WidthController::new(
        runtime,
        "rimz-test".to_owned(),
        None,
        MuxName::Tmux,
        crate::mux::SidebarWidth::default(),
    );

    controller.observe(
        80,
        SidebarWidthControlTrigger::ResizeFeedback,
        &crate::diag::DiagSink::disabled(),
    );
    assert!(!controller.note_structural(
        StructuralChange::Roster,
        crate::utils::time::unix_now_ms(),
        Some(80),
        &crate::diag::DiagSink::disabled(),
    ));

    assert_eq!(controller.feedback_deadline(), None);
}

#[test]
fn first_backend_geometry_resolves_the_initial_target() {
    let (_dir, runtime, mut controller) = controller(MuxName::Zellij);
    write_zellij_topology(&runtime);
    let diag = crate::diag::DiagSink::disabled();

    assert_eq!(controller.convergence.target(), None);
    controller.backstop(Some(80), Some(1), None, &diag);

    assert_eq!(controller.convergence.target(), Some(target(50)));
    assert_eq!(controller.current_view_cols, Some(200));
    assert_eq!(controller.last_siblings, Some(1));
}

#[test]
fn sidebar_only_startup_never_latches_the_floor_as_the_view_basis() {
    let (_dir, runtime, mut controller) = controller(MuxName::Zellij);
    write_zellij_sidebar_only_topology(&runtime, 10);
    let diag = crate::diag::DiagSink::disabled();

    controller.backstop(Some(10), Some(0), None, &diag);
    assert_eq!(controller.convergence.target(), None);
    assert_eq!(controller.current_view_cols, None);

    // Model a target poisoned by the former single-pane inference, then prove
    // that a broadcast reload consults the completed tab instead of reusing it.
    controller.convergence.retarget(Some(target(24)));
    controller.current_view_cols = Some(10);
    write_zellij_topology_for_view(&runtime, 320);
    controller.reload_target(&crate::config::ThemeConfig::default(), Some(96), &diag);

    assert_eq!(controller.current_view_cols, Some(320));
    assert_eq!(controller.convergence.target(), Some(target(64)));
}

#[test]
fn zellij_geometry_seeds_the_ceiling_stop_band() {
    let (_dir, runtime, mut controller) = controller(MuxName::Zellij);
    write_zellij_topology_for_view(&runtime, 213);
    let diag = crate::diag::DiagSink::disabled();

    controller.backstop(Some(64), Some(1), None, &diag);

    assert_eq!(controller.convergence.target(), Some(target(54)));
    assert_eq!(controller.convergence.stop_step(), 11);
}

#[test]
fn missing_backend_geometry_retries_the_baseline_at_most_once_per_second() {
    let (_dir, _runtime, mut controller) = controller(MuxName::Zellij);
    let diag = crate::diag::DiagSink::disabled();

    controller.backstop(Some(80), Some(1), None, &diag);
    let retry = controller
        .baseline_probe_deadline
        .expect("failed baseline re-arms the probe");
    assert!(retry > Instant::now());

    controller.backstop(Some(80), Some(1), None, &diag);
    assert_eq!(
        controller.baseline_probe_deadline,
        Some(retry),
        "an immediate render iteration does not probe again",
    );
    assert_eq!(controller.current_view_cols, None);
}

#[test]
fn detached_placeholder_never_proves_the_baseline_without_an_event() {
    let (_dir, runtime, mut controller) = controller(MuxName::Zellij);
    let diag = crate::diag::DiagSink::disabled();
    write_zellij_topology_panes(&runtime, 12, Some(50), controller.started_at_ms + 1, true);

    controller.backstop(Some(12), Some(1), None, &diag);

    assert_eq!(controller.current_view_cols, None);
    assert_eq!(controller.convergence.target(), None);
    assert!(!controller.convergence.in_flight());
    assert!(controller.baseline_probe_deadline.is_some());
    assert!(!runtime.sidebar_width_path().exists());
}

#[test]
fn attach_viewport_change_never_converges_against_the_pre_attach_snapshot() {
    let (_dir, runtime, mut controller) = controller(MuxName::Zellij);
    let diag = crate::diag::DiagSink::disabled();
    write_zellij_topology_panes(&runtime, 25, Some(49), controller.started_at_ms, false);
    controller.backstop(Some(24), Some(1), None, &diag);
    assert_eq!(controller.convergence.target(), None);
    assert_eq!(controller.current_view_cols, None);
    assert!(!controller.convergence.in_flight());
    assert!(!runtime.sidebar_width_path().exists());

    let structural_at_ms = controller.started_at_ms.saturating_add(10);
    write_zellij_topology_panes(&runtime, 80, Some(319), structural_at_ms, false);
    controller.note_structural(StructuralChange::Roster, structural_at_ms, Some(64), &diag);

    assert_eq!(controller.convergence.target(), None);
    assert!(!controller.convergence.in_flight());
    assert!(controller.baseline_probe_deadline.is_some());

    controller.baseline_probe_deadline = Some(Instant::now() - Duration::from_millis(1));
    controller.backstop(Some(64), Some(1), None, &diag);

    assert_eq!(
        controller.convergence.target(),
        None,
        "a fresh zero-client sample still cannot prove a viewport",
    );
    assert!(
        !controller.convergence.in_flight(),
        "the rejected pre-attach snapshot must not issue a delayed shrink",
    );

    write_zellij_topology_for_view_at(&runtime, 319, structural_at_ms);
    controller.note_structural(StructuralChange::Roster, structural_at_ms, Some(32), &diag);

    assert_eq!(controller.current_view_cols, Some(319));
    assert_eq!(controller.convergence.target(), Some(target(64)));
    assert!(controller.convergence.in_flight(), "the correction grows");
}

#[test]
fn parked_controller_repicks_a_changed_viewport_on_idle_retry() {
    let (_dir, runtime, mut controller) = controller(MuxName::Zellij);
    let diag = crate::diag::DiagSink::disabled();
    write_zellij_topology_for_view_at(&runtime, 49, controller.started_at_ms);
    controller.backstop(Some(24), Some(1), None, &diag);
    assert_eq!(controller.current_view_cols, Some(49));
    assert_eq!(controller.convergence.target(), Some(target(25)));
    let adopted_share =
        crate::mux::width_target::resolve(&runtime, crate::mux::SidebarWidth::default(), None)
            .share;
    controller.convergence.learned_step = Some(16);
    controller.convergence.idle = Some(WidthIdle {
        at: 32,
        reason: WidthIdleReason::ReachedTolerance,
    });

    write_zellij_topology_for_view(&runtime, 319);
    controller.idle_retry_deadline = Some(Instant::now() - Duration::from_millis(1));
    controller.backstop(Some(32), Some(1), None, &diag);

    assert_eq!(controller.current_view_cols, Some(319));
    assert_eq!(controller.convergence.target(), Some(target(64)));
    assert!(controller.convergence.in_flight());
    assert_eq!(
        crate::mux::width_target::resolve(&runtime, crate::mux::SidebarWidth::default(), None,)
            .share,
        adopted_share,
        "a floorless recovery reads the share without rewriting it",
    );
}

#[test]
fn unproven_viewport_never_rewrites_the_room_share() {
    let (_dir, runtime, mut controller) = controller(MuxName::Zellij);
    let diag = crate::diag::DiagSink::disabled();
    write_zellij_topology_for_view_at(&runtime, 49, controller.started_at_ms.saturating_sub(1));

    controller.backstop(Some(24), Some(1), None, &diag);

    assert_eq!(controller.convergence.target(), None);
    assert!(!runtime.sidebar_width_path().exists());
}

#[test]
fn legitimate_paint_width_tracks_the_target_or_falls_back_to_the_cap() {
    let (_dir, _runtime, mut controller) = controller(MuxName::Zellij);

    assert_eq!(controller.max_legit_cols(), controller.width.max_cols.get(),);
    controller.convergence.retarget(Some(target(50)));
    assert_eq!(controller.max_legit_cols(), 50);
    controller.convergence.retarget(Some(target(90)));
    assert_eq!(controller.max_legit_cols(), 90);
}

#[test]
fn settled_drag_pins_once_after_the_debounce() {
    let (_dir, runtime, mut controller) = controller(MuxName::Zellij);
    write_zellij_topology(&runtime);
    controller.last_siblings = Some(1);
    controller.siblings_stable_since_ms = Some(0);
    let diag = crate::diag::DiagSink::disabled();
    controller.reload_target(&crate::config::ThemeConfig::default(), None, &diag);

    controller.observe(83, SidebarWidthControlTrigger::ResizeFeedback, &diag);
    controller.classification_deadline = Some(Instant::now());
    controller.backstop(Some(83), Some(1), Some(u64::MAX), &diag);

    assert_eq!(controller.convergence.target(), Some(target(80)));
    assert_eq!(
        crate::mux::width_target::pinned(&runtime),
        Some(crate::mux::WidthPermille::from_cols(
            target(83),
            target(200)
        )),
    );
    assert_eq!(controller.classification_deadline, None);
    assert!(
        !controller.convergence.in_flight(),
        "adopting a drag inside the seeded band must not nudge it",
    );
    controller.backstop(Some(83), Some(1), Some(u64::MAX), &diag);
    assert_eq!(
        crate::mux::width_target::pinned(&runtime),
        Some(crate::mux::WidthPermille::from_cols(
            target(83),
            target(200)
        )),
    );
    assert!(
        !controller.convergence.in_flight(),
        "the next backstop must leave the adopted width parked",
    );
    let mut peer = WidthController::new(
        runtime,
        "rimz-test".to_owned(),
        controller.pane.clone(),
        MuxName::Zellij,
        controller.width,
    );
    peer.reload_target(&crate::config::ThemeConfig::default(), Some(50), &diag);
    assert_eq!(peer.convergence.target(), Some(target(80)));
    assert!(
        peer.convergence.in_flight(),
        "a peer converges to the room's step"
    );
}

#[test]
fn capped_zellij_controller_targets_the_grid_and_keys_keep_it() {
    let (_dir, runtime, mut controller) = controller(MuxName::Zellij);
    write_zellij_topology_for_view(&runtime, 300);
    let mut theme = crate::config::ThemeConfig::default();
    theme.display.width_percent = Some(25);
    theme.display.max_cols = target(64);
    let diag = DiagSink::disabled();
    controller.reload_target(&theme, Some(60), &diag);
    assert_eq!(controller.convergence.target(), Some(target(60)));
    assert!(!controller.convergence.in_flight());
    controller.adjust(60, WidthAdjust::Wider);
    controller.commit_key_burst(&diag);
    assert_eq!(controller.convergence.target(), Some(target(75)));
}

#[test]
fn floor_excluded_drag_keeps_the_pin_but_targets_the_first_allowed_step() {
    let (_dir, runtime, mut controller) = controller(MuxName::Zellij);
    write_zellij_topology(&runtime);
    controller.last_siblings = Some(1);
    controller.siblings_stable_since_ms = Some(0);
    let diag = DiagSink::disabled();
    controller.reload_target(&crate::config::ThemeConfig::default(), None, &diag);
    controller.observe(24, SidebarWidthControlTrigger::ResizeFeedback, &diag);
    controller.classification_deadline = Some(Instant::now());
    controller.backstop(Some(24), Some(1), Some(u64::MAX), &diag);

    assert_eq!(controller.convergence.target(), Some(target(30)));
    assert_eq!(
        crate::mux::width_target::pinned(&runtime),
        Some(crate::mux::WidthPermille::from_cols(
            target(24),
            target(200)
        ))
    );
    assert!(controller.convergence.in_flight());
}

#[test]
fn zellij_width_keys_reject_steps_past_the_bounded_grid() {
    for (view, cols, maximum, direction, verdict) in [
        (
            200,
            30,
            50,
            WidthAdjust::Narrower,
            SidebarWidthIntentVerdict::RejectedFloor,
        ),
        (
            300,
            120,
            44,
            WidthAdjust::Wider,
            SidebarWidthIntentVerdict::RejectedCeiling,
        ),
        // A tab one column under the end step's ceiling estimate (40% of 271
        // is 108.4, estimate 109) already sits on that step.
        (
            271,
            108,
            40,
            WidthAdjust::Wider,
            SidebarWidthIntentVerdict::RejectedCeiling,
        ),
    ] {
        let (_dir, runtime, mut controller) = controller(MuxName::Zellij);
        let mut theme = crate::config::ThemeConfig::default();
        theme.display.max_percent = maximum;
        theme.display.max_cols = target(view);
        write_zellij_topology_for_view(&runtime, view);
        crate::mux::width_target::pin(
            &runtime,
            crate::mux::SidebarWidth::from_config(&theme),
            target(cols),
            view,
        )
        .unwrap();
        controller.reload_target(&theme, Some(cols), &DiagSink::disabled());
        let settled = controller.convergence.target();

        controller.adjust(cols, direction);

        let burst = controller.key_burst.as_ref().unwrap();
        assert_eq!(
            burst.verdict, verdict,
            "view {view}, width {cols}, maximum {maximum}"
        );
        assert_eq!(burst.target, None);
        assert_eq!(controller.convergence.target(), settled);
    }
}

#[test]
fn zellij_width_key_back_to_the_end_step_reverses_a_pending_press() {
    let (_dir, runtime, mut controller) = controller(MuxName::Zellij);
    let mut theme = crate::config::ThemeConfig::default();
    theme.display.max_percent = 40;
    theme.display.max_cols = target(271);
    write_zellij_topology_for_view(&runtime, 271);
    let width = crate::mux::SidebarWidth::from_config(&theme);
    crate::mux::width_target::pin(&runtime, width, target(108), 271).unwrap();
    controller.reload_target(&theme, Some(108), &DiagSink::disabled());

    controller.adjust(108, WidthAdjust::Narrower);
    controller.adjust(108, WidthAdjust::Wider);

    let burst = controller.key_burst.as_ref().unwrap();
    assert_eq!(burst.verdict, SidebarWidthIntentVerdict::Accepted);
    assert_eq!(burst.target, Some(target(109)));
}

#[test]
fn broadcast_reload_uses_the_seeded_native_band() {
    let (_dir, runtime, mut controller) = controller(MuxName::Zellij);
    write_zellij_topology(&runtime);
    let diag = crate::diag::DiagSink::disabled();

    controller.backstop(Some(50), Some(1), None, &diag);
    crate::mux::width_target::pin(
        &runtime,
        crate::mux::SidebarWidth::default(),
        target(83),
        200,
    )
    .expect("pin external target");
    controller.reload_target(&crate::config::ThemeConfig::default(), Some(83), &diag);

    assert_eq!(controller.convergence.target(), Some(target(80)));
    assert_eq!(controller.convergence.stop_step(), 10);
    assert!(!controller.convergence.in_flight());
}

#[test]
fn drag_inside_the_native_band_never_arms_classification() {
    let (_dir, runtime, mut controller) = controller(MuxName::Zellij);
    write_zellij_topology(&runtime);
    let diag = crate::diag::DiagSink::disabled();

    controller.backstop(Some(50), Some(1), None, &diag);
    controller.observe(54, SidebarWidthControlTrigger::ResizeFeedback, &diag);

    assert_eq!(controller.classification_deadline, None);
    assert_eq!(controller.classification_resize_at_ms, None);
    assert_eq!(crate::mux::width_target::pinned(&runtime), None);
}

#[test]
fn settled_structural_resize_converges_without_adopting() {
    let (_dir, runtime, mut controller) = controller(MuxName::Zellij);
    write_zellij_topology(&runtime);
    controller.last_siblings = Some(1);
    controller.siblings_stable_since_ms = Some(0);
    let diag = crate::diag::DiagSink::disabled();
    controller.reload_target(&crate::config::ThemeConfig::default(), None, &diag);

    controller.observe(83, SidebarWidthControlTrigger::ResizeFeedback, &diag);
    controller.classification_deadline = Some(Instant::now());
    let structural_at_ms = crate::utils::time::unix_now_ms();
    write_zellij_topology_for_view_at(&runtime, 200, structural_at_ms);
    controller.backstop(Some(83), Some(2), Some(structural_at_ms), &diag);

    assert_eq!(crate::mux::width_target::pinned(&runtime), None);
    assert_eq!(controller.convergence.target(), Some(target(50)));
}

#[test]
fn sibling_change_backstop_converges_without_resize_feedback() {
    let (_dir, runtime, mut controller) = controller(MuxName::Zellij);
    write_zellij_topology(&runtime);
    let diag = crate::diag::DiagSink::disabled();

    controller.backstop(Some(50), Some(3), None, &diag);
    let structural_at_ms = crate::utils::time::unix_now_ms();
    write_zellij_topology_for_view_at(&runtime, 200, structural_at_ms);
    controller.backstop(Some(80), Some(2), Some(structural_at_ms), &diag);

    assert_eq!(controller.structural_at_ms, Some(structural_at_ms));
    assert_eq!(controller.convergence.target(), Some(target(50)));
    assert!(controller.convergence.in_flight());
    assert_eq!(crate::mux::width_target::pinned(&runtime), None);
}

#[test]
fn structural_event_converges_without_resize_feedback() {
    let (_dir, runtime, mut controller) = controller(MuxName::Zellij);
    write_zellij_topology(&runtime);
    let diag = crate::diag::DiagSink::disabled();

    controller.backstop(Some(50), Some(3), None, &diag);
    let structural_at_ms = crate::utils::time::unix_now_ms();
    write_zellij_topology_for_view_at(&runtime, 200, structural_at_ms);
    controller.note_structural(StructuralChange::Roster, structural_at_ms, Some(80), &diag);

    assert_eq!(controller.structural_at_ms, Some(structural_at_ms));
    assert_eq!(controller.convergence.target(), Some(target(50)));
    assert!(controller.convergence.in_flight());
    assert_eq!(crate::mux::width_target::pinned(&runtime), None);
}

#[test]
fn stalled_structural_resize_is_not_adopted_on_later_feedback() {
    let (_dir, runtime, mut controller) = controller(MuxName::Zellij);
    write_zellij_topology(&runtime);
    let diag = crate::diag::DiagSink::disabled();

    controller.backstop(Some(50), Some(3), None, &diag);
    let structural_at_ms = crate::utils::time::unix_now_ms();
    write_zellij_topology_for_view_at(&runtime, 200, structural_at_ms);
    controller.backstop(Some(83), Some(2), Some(structural_at_ms), &diag);
    controller
        .convergence
        .in_flight
        .as_mut()
        .expect("structural correction in flight")
        .at = Instant::now() - FEEDBACK_TIMEOUT;
    controller.observe(83, SidebarWidthControlTrigger::Backstop, &diag);
    controller
        .convergence
        .in_flight
        .as_mut()
        .expect("no-progress retry in flight")
        .at = Instant::now() - FEEDBACK_TIMEOUT;
    controller.observe(83, SidebarWidthControlTrigger::Backstop, &diag);
    assert!(controller.convergence.is_idle());

    controller.observe(83, SidebarWidthControlTrigger::ResizeFeedback, &diag);
    controller.classification_deadline = Some(Instant::now());
    controller.backstop(Some(83), Some(2), Some(u64::MAX), &diag);

    assert_eq!(crate::mux::width_target::pinned(&runtime), None);
    assert_eq!(controller.convergence.target(), Some(target(50)));
    assert!(controller.convergence.in_flight());
}

#[cfg(unix)]
#[test]
fn topology_change_keeps_the_step_budget_park_on_both_backends() {
    for mux in [MuxName::Zellij, MuxName::Tmux] {
        let (_dir, runtime, mut controller) = controller(mux);
        let (_shim, memo) = tmux_width_memo("%1 @1 83 200 1\n");
        controller.tmux_geometry = Arc::new(Mutex::new(memo));
        write_zellij_topology(&runtime);
        let diag = DiagSink::disabled();
        controller.reload_target(&crate::config::ThemeConfig::default(), None, &diag);
        controller.convergence.steps_issued = MAX_STEPS;
        controller.observe(83, SidebarWidthControlTrigger::Backstop, &diag);
        assert_eq!(
            controller.convergence.idle.unwrap().reason,
            WidthIdleReason::StepBudget
        );

        let observed_at_ms = crate::utils::time::unix_now_ms();
        write_zellij_topology_for_view_at(&runtime, 200, observed_at_ms);
        controller.note_structural(StructuralChange::Topology, observed_at_ms, Some(83), &diag);

        assert!(!controller.convergence.in_flight(), "{mux:?}");
        assert_eq!(
            controller.convergence.idle.unwrap().reason,
            WidthIdleReason::StepBudget
        );
        assert_eq!(controller.convergence.steps_issued, MAX_STEPS);
        assert_eq!(controller.structural_at_ms, None);
    }
}

#[test]
fn topology_change_allows_drag_adoption_after_settle() {
    let (dir, runtime, mut controller) = controller(MuxName::Zellij);
    write_zellij_topology(&runtime);
    controller.last_siblings = Some(1);
    controller.siblings_stable_since_ms = Some(0);
    let diag = crate::diag::DiagSink::under(
        dir.path().to_path_buf(),
        runtime.workspace_id.clone(),
        "rimz-test",
        None,
    );
    controller.reload_target(&crate::config::ThemeConfig::default(), None, &diag);
    controller.observe(83, SidebarWidthControlTrigger::ResizeFeedback, &diag);
    let classification = controller.classification_deadline;
    let resize_at_ms = controller
        .classification_resize_at_ms
        .expect("resize arms classification");
    assert!(classification.is_some());

    let observed_at_ms = crate::utils::time::unix_now_ms();
    write_zellij_topology_for_view_at(&runtime, 200, observed_at_ms);
    controller.note_structural(StructuralChange::Topology, observed_at_ms, Some(83), &diag);

    assert!(!controller.convergence.in_flight());
    assert_eq!(controller.classification_deadline, classification);
    assert_eq!(controller.structural_at_ms, None);

    controller.classification_deadline = Some(Instant::now());
    controller.backstop(
        Some(83),
        Some(1),
        Some(resize_at_ms.saturating_add(STRUCTURAL_GUARD_MS)),
        &diag,
    );
    assert!(!controller.convergence.in_flight());
    assert_eq!(controller.classification_deadline, None);
    assert_eq!(
        crate::mux::width_target::pinned(&runtime),
        Some(crate::mux::WidthPermille::from_cols(
            target(83),
            target(200),
        )),
    );
    assert_eq!(controller.convergence.target(), Some(target(80)));
    assert_eq!(
        width_intents(&diag),
        vec![(83, Some(80), SidebarWidthIntentVerdict::Accepted)],
    );
}

#[test]
fn roster_event_and_sibling_change_reject_with_rejected_structural_record() {
    // Case 1: Roster event in the guard window rejects with RejectedStructural.
    {
        let (dir, runtime, mut controller) = controller(MuxName::Zellij);
        write_zellij_topology(&runtime);
        controller.last_siblings = Some(1);
        controller.siblings_stable_since_ms = Some(0);
        let diag = crate::diag::DiagSink::under(
            dir.path().to_path_buf(),
            runtime.workspace_id.clone(),
            "rimz-test",
            None,
        );
        controller.reload_target(&crate::config::ThemeConfig::default(), None, &diag);
        controller.observe(83, SidebarWidthControlTrigger::ResizeFeedback, &diag);
        let resize_at_ms = controller
            .classification_resize_at_ms
            .expect("resize arms classification");
        let roster_at_ms = resize_at_ms.saturating_sub(500);
        write_zellij_topology_for_view_at(&runtime, 200, roster_at_ms);
        assert!(controller.note_structural(
            StructuralChange::Roster,
            roster_at_ms,
            Some(83),
            &diag,
        ));
        controller.classification_deadline = Some(Instant::now());
        controller.backstop(
            Some(83),
            Some(1),
            Some(resize_at_ms.saturating_add(STRUCTURAL_GUARD_MS)),
            &diag,
        );
        assert_eq!(crate::mux::width_target::pinned(&runtime), None);
        assert_eq!(controller.convergence.target(), Some(target(50)));
        assert_eq!(
            width_intents(&diag),
            vec![(83, Some(50), SidebarWidthIntentVerdict::RejectedStructural)],
        );
    }

    // Case 2: Sibling-count change in the guard window rejects with
    // RejectedStructural (taking precedence over RejectedUnproven).
    {
        let (dir, runtime, mut controller) = controller(MuxName::Zellij);
        write_zellij_topology(&runtime);
        controller.last_siblings = Some(1);
        controller.siblings_stable_since_ms = Some(0);
        let diag = crate::diag::DiagSink::under(
            dir.path().to_path_buf(),
            runtime.workspace_id.clone(),
            "rimz-test",
            None,
        );
        controller.reload_target(&crate::config::ThemeConfig::default(), None, &diag);
        controller.observe(83, SidebarWidthControlTrigger::ResizeFeedback, &diag);
        controller.classification_deadline = Some(Instant::now());
        let change_at_ms = crate::utils::time::unix_now_ms();
        write_zellij_topology_for_view_at(&runtime, 200, change_at_ms);
        controller.backstop(Some(83), Some(2), Some(change_at_ms), &diag);
        assert_eq!(crate::mux::width_target::pinned(&runtime), None);
        assert_eq!(controller.convergence.target(), Some(target(50)));
        assert_eq!(
            width_intents(&diag),
            vec![(83, Some(50), SidebarWidthIntentVerdict::RejectedStructural)],
        );
    }

    // Case 3: Concurrent view change stays silent even when structurally changed
    // and unproven.
    {
        let (dir, runtime, mut controller) = controller(MuxName::Zellij);
        write_zellij_topology(&runtime);
        let diag = crate::diag::DiagSink::under(
            dir.path().to_path_buf(),
            runtime.workspace_id.clone(),
            "rimz-test",
            None,
        );
        controller.reload_target(&crate::config::ThemeConfig::default(), None, &diag);
        write_zellij_topology_for_view(&runtime, 240);
        controller.observe(80, SidebarWidthControlTrigger::ResizeFeedback, &diag);
        controller.structural_at_ms = Some(u64::MAX);
        controller.classification_deadline = Some(Instant::now());
        controller.backstop(Some(80), Some(1), Some(u64::MAX), &diag);
        assert_eq!(crate::mux::width_target::pinned(&runtime), None);
        assert_eq!(controller.convergence.target(), Some(target(60)));
        assert!(
            width_intents(&diag).is_empty(),
            "view change must stay silent even when structural and unproven",
        );
    }
}

#[test]
fn quick_fullscreen_enter_and_exit_before_deadline_never_adopts() {
    let (_dir, runtime, mut controller) = controller(MuxName::Zellij);
    write_zellij_topology(&runtime);
    controller.last_siblings = Some(1);
    controller.siblings_stable_since_ms = Some(0);
    let diag = DiagSink::disabled();
    controller.reload_target(&crate::config::ThemeConfig::default(), None, &diag);

    // Fullscreen entry widens the pane and arms drag classification before
    // topology catches up.
    controller.observe(200, SidebarWidthControlTrigger::ResizeFeedback, &diag);
    assert!(controller.classification_deadline.is_some());
    assert!(controller.classification_resize_at_ms.is_some());

    // Entering fullscreen clears pending classification immediately.
    let held_at_ms = write_zellij_fullscreen_topology(&runtime, true);
    controller.backstop(Some(200), Some(1), Some(held_at_ms), &diag);
    assert!(controller.convergence.is_fullscreen_held());
    assert_eq!(controller.classification_deadline, None);
    assert_eq!(controller.classification_resize_at_ms, None);

    // Leaving fullscreen before the 1s classification window cannot revive or
    // adopt the entry resize.
    let released_at_ms = write_zellij_fullscreen_topology(&runtime, false);
    controller.backstop(Some(200), Some(1), Some(released_at_ms), &diag);
    assert!(!controller.convergence.is_fullscreen_held());
    assert_eq!(controller.classification_deadline, None);
    assert_eq!(controller.classification_resize_at_ms, None);
    assert_eq!(crate::mux::width_target::pinned(&runtime), None);
    assert_eq!(controller.convergence.target(), Some(target(50)));
    assert!(controller.convergence.in_flight());
}

#[test]
fn classify_settled_resize_refuses_when_latest_topology_reports_fullscreen() {
    let (_dir, runtime, mut controller) = controller(MuxName::Zellij);
    let initial_ms = crate::utils::time::unix_now_ms();
    write_zellij_topology_for_view_at(&runtime, 200, initial_ms);
    controller.last_siblings = Some(1);
    controller.siblings_stable_since_ms = Some(0);
    let diag = DiagSink::disabled();
    controller.reload_target(&crate::config::ThemeConfig::default(), None, &diag);
    controller.backstop(Some(50), Some(1), Some(initial_ms), &diag);
    assert_eq!(controller.fullscreen_observed_at_ms, Some(initial_ms));

    // Resize feedback arms classification, then fullscreen topology lands on
    // disk while the mirror's panes_observed_at_ms stays stale (dropped wake).
    controller.observe(200, SidebarWidthControlTrigger::ResizeFeedback, &diag);
    let _held_at_ms = write_zellij_fullscreen_topology(&runtime, true);
    let resize_at_ms = crate::utils::time::unix_now_ms().saturating_sub(STRUCTURAL_GUARD_MS);
    controller.classification_resize_at_ms = Some(resize_at_ms);
    controller.classification_deadline = Some(Instant::now());

    let pull = controller.backstop(Some(200), Some(1), Some(initial_ms), &diag);

    assert_eq!(pull, None, "fullscreen resize must not request a pull");
    assert!(controller.convergence.is_fullscreen_held());
    assert_eq!(controller.classification_deadline, None);
    assert_eq!(controller.classification_resize_at_ms, None);
    assert_eq!(crate::mux::width_target::pinned(&runtime), None);
    assert!(!controller.convergence.in_flight());
}

#[test]
fn settled_drag_requests_verification_pull_once_and_adopts_on_answer() {
    let (_dir, runtime, mut controller) = controller(MuxName::Zellij);
    write_zellij_topology(&runtime);
    controller.last_siblings = Some(1);
    controller.siblings_stable_since_ms = Some(0);
    let diag = DiagSink::disabled();
    controller.reload_target(&crate::config::ThemeConfig::default(), None, &diag);

    controller.observe(83, SidebarWidthControlTrigger::ResizeFeedback, &diag);
    let fresh_resize_ms = controller
        .classification_resize_at_ms
        .expect("drag arms classification");
    controller.classification_deadline = Some(Instant::now());
    assert_eq!(
        controller.backstop(Some(83), Some(1), Some(fresh_resize_ms), &diag),
        None,
        "must not request a pull before STRUCTURAL_GUARD_MS elapses",
    );

    // Once the guard has elapsed with a stale observation, request one pull
    // floored at resize_at_ms + STRUCTURAL_GUARD_MS.
    let resize_at_ms = crate::utils::time::unix_now_ms().saturating_sub(STRUCTURAL_GUARD_MS);
    let expected_floor = resize_at_ms.saturating_add(STRUCTURAL_GUARD_MS);
    controller.classification_resize_at_ms = Some(resize_at_ms);
    controller.classification_deadline = Some(Instant::now());
    assert_eq!(
        controller.backstop(Some(83), Some(1), Some(resize_at_ms), &diag),
        Some(expected_floor),
    );
    assert_eq!(crate::mux::width_target::pinned(&runtime), None);
    assert!(!controller.convergence.in_flight());

    // A second due backstop before the pull answers does not re-request.
    controller.classification_deadline = Some(Instant::now());
    assert_eq!(
        controller.backstop(Some(83), Some(1), Some(resize_at_ms), &diag),
        None,
        "at most one verification pull per settled resize",
    );

    // The answering snapshot adopts immediately.
    write_zellij_topology_for_view_at(&runtime, 200, expected_floor);
    assert_eq!(
        controller.backstop(Some(83), Some(1), Some(expected_floor), &diag),
        None,
    );
    assert_eq!(
        crate::mux::width_target::pinned(&runtime),
        Some(crate::mux::WidthPermille::from_cols(
            target(83),
            target(200),
        )),
    );
    assert_eq!(controller.convergence.target(), Some(target(80)));
    assert!(!controller.convergence.in_flight());
    assert_eq!(controller.classification_deadline, None);
    assert_eq!(controller.classification_resize_at_ms, None);
}

#[test]
fn failed_verification_pull_fails_closed_until_natural_observation() {
    let (_dir, runtime, mut controller) = controller(MuxName::Zellij);
    write_zellij_topology(&runtime);
    controller.last_siblings = Some(1);
    controller.siblings_stable_since_ms = Some(0);
    let diag = DiagSink::disabled();
    controller.reload_target(&crate::config::ThemeConfig::default(), None, &diag);

    controller.observe(83, SidebarWidthControlTrigger::ResizeFeedback, &diag);
    let resize_at_ms = crate::utils::time::unix_now_ms().saturating_sub(STRUCTURAL_GUARD_MS);
    let expected_floor = resize_at_ms.saturating_add(STRUCTURAL_GUARD_MS);
    controller.classification_resize_at_ms = Some(resize_at_ms);
    controller.classification_deadline = Some(Instant::now());

    assert_eq!(
        controller.backstop(Some(83), Some(1), Some(resize_at_ms), &diag),
        Some(expected_floor),
    );

    // Pull fails or times out: mirror stays stale across subsequent deadlines,
    // failing closed with no adopt, no nudge, and no retry pull.
    for _ in 0..3 {
        controller.classification_deadline = Some(Instant::now());
        assert_eq!(
            controller.backstop(Some(83), Some(1), Some(resize_at_ms), &diag),
            None,
        );
        assert_eq!(crate::mux::width_target::pinned(&runtime), None);
        assert!(!controller.convergence.in_flight());
        assert!(controller.classification_deadline.is_some());
        assert_eq!(controller.classification_resize_at_ms, Some(resize_at_ms));
    }

    // Later natural observation (e.g. plugin keepalive) adopts.
    let keepalive_ms = expected_floor.saturating_add(60_000);
    write_zellij_topology_for_view_at(&runtime, 200, keepalive_ms);
    assert_eq!(
        controller.backstop(Some(83), Some(1), Some(keepalive_ms), &diag),
        None,
    );
    assert_eq!(
        crate::mux::width_target::pinned(&runtime),
        Some(crate::mux::WidthPermille::from_cols(
            target(83),
            target(200),
        )),
    );
    assert_eq!(controller.convergence.target(), Some(target(80)));
}

#[cfg(unix)]
#[test]
fn answered_pull_missing_geometry_waits_for_deadline_without_reprobing() {
    let (shim, memo) = tmux_width_memo("%1 @1 50 200 1\n");
    let (_dir, runtime, mut controller) = controller(MuxName::Tmux);
    controller.tmux_geometry = Arc::new(Mutex::new(memo));
    let diag = DiagSink::disabled();

    let before_ms = crate::utils::time::unix_now_ms().saturating_sub(5_000);
    controller.backstop(Some(50), Some(1), Some(before_ms), &diag);
    assert_eq!(controller.convergence.target(), Some(target(50)));
    controller.siblings_stable_since_ms = Some(0);

    // Drag to 83 cols, let the guard elapse with a stale observation, and
    // request the single verification pull.
    controller.observe(83, SidebarWidthControlTrigger::ResizeFeedback, &diag);
    let resize_at_ms = crate::utils::time::unix_now_ms().saturating_sub(STRUCTURAL_GUARD_MS);
    let expected_floor = resize_at_ms.saturating_add(STRUCTURAL_GUARD_MS);
    controller.classification_resize_at_ms = Some(resize_at_ms);
    controller.classification_deadline = Some(Instant::now());
    assert_eq!(
        controller.backstop(Some(83), Some(1), Some(resize_at_ms), &diag),
        Some(expected_floor),
    );
    assert!(controller.classification_pull_requested);

    // Geometry disappears before the pull answer arrives.
    std::fs::remove_file(shim.path().join("panes")).unwrap();
    let argv_path = shim.path().join("argv");
    std::fs::write(&argv_path, "").unwrap();
    let shim_calls = || {
        std::fs::read_to_string(&argv_path)
            .unwrap_or_default()
            .lines()
            .count()
    };

    // The answering snapshot triggers one classification attempt, which fails
    // geometry and re-arms the 1 s deadline.
    assert_eq!(
        controller.backstop(Some(83), Some(1), Some(expected_floor), &diag),
        None,
    );
    assert_eq!(shim_calls(), 1, "answered pull probes geometry once");
    assert_eq!(crate::mux::width_target::pinned(&runtime), None);
    let deadline = controller
        .classification_deadline
        .expect("missing geometry keeps classification pending");

    // Two more backstop passes before the deadline must not re-run
    // classification or invoke the tmux shim again.
    let before_deadline = deadline - Duration::from_millis(500);
    assert_eq!(
        controller.backstop_at(
            Some(83),
            Some(1),
            Some(expected_floor),
            &diag,
            before_deadline
        ),
        None,
    );
    assert_eq!(
        controller.backstop_at(
            Some(83),
            Some(1),
            Some(expected_floor),
            &diag,
            before_deadline + Duration::from_millis(100),
        ),
        None,
    );
    assert_eq!(
        shim_calls(),
        1,
        "passes before the re-armed deadline must not re-probe missing geometry",
    );

    // Once geometry returns and the deadline arrives in a newer millisecond,
    // classification adopts without requesting another pull.
    std::fs::write(shim.path().join("panes"), "%1 @1 83 200 1\n").unwrap();
    std::thread::sleep(Duration::from_millis(2));
    assert_eq!(
        controller.backstop_at(Some(83), Some(1), Some(expected_floor), &diag, deadline),
        None,
    );
    assert_eq!(
        crate::mux::width_target::pinned(&runtime),
        Some(crate::mux::WidthPermille::from_cols(
            target(83),
            target(200),
        )),
    );
    assert_eq!(controller.classification_deadline, None);
}

#[test]
fn peer_width_reload_clears_pending_drag_classification_mid_convergence() {
    let (_dir, runtime, mut controller) = controller(MuxName::Zellij);
    write_zellij_topology(&runtime);
    controller.last_siblings = Some(1);
    controller.siblings_stable_since_ms = Some(0);
    let diag = DiagSink::disabled();
    controller.reload_target(&crate::config::ThemeConfig::default(), None, &diag);

    let socket_path = runtime.sock_dir.join("peer-reload.sock");
    let socket = bind_wake_socket(&socket_path).unwrap();
    socket.set_nonblocking(true).unwrap();
    crate::wakeup::heartbeat::write_heartbeat(
        &runtime,
        runtime.workspace_id.clone(),
        &SidebarInstanceId::new(),
        MuxName::Zellij,
        "rimz-test",
        &socket_path,
        None,
        None,
    )
    .unwrap();

    // Drag to 83 cols, arming classification.
    controller.observe(83, SidebarWidthControlTrigger::ResizeFeedback, &diag);
    let drag_deadline = controller
        .classification_deadline
        .expect("drag arms classification");
    let resize_at_ms = controller
        .classification_resize_at_ms
        .expect("drag records resize time");

    // Before the deadline, a peer pins a 60-col room target and broadcasts it.
    let peer_share =
        crate::mux::width_target::pin(&runtime, controller.width, target(60), 200).unwrap();
    let mut payload = [0_u8; 1024];
    let received = socket.recv(&mut payload).expect("peer pin broadcast");
    let envelope: SidebarEventEnvelope = serde_json::from_slice(&payload[..received]).unwrap();
    assert_eq!(envelope.event, SidebarEvent::WidthTargetChanged);

    // Reloading the peer target must supersede the pending drag classification.
    controller.reload_target(&crate::config::ThemeConfig::default(), Some(83), &diag);
    assert_eq!(controller.convergence.target(), Some(target(60)));

    // A due backstop while still mid-convergence (73 cols, off the 60-col band)
    // with a fresh post-guard observation must neither overwrite the peer pin
    // nor broadcast.
    let observed_at_ms = resize_at_ms.saturating_add(STRUCTURAL_GUARD_MS);
    write_zellij_topology_for_view_at(&runtime, 200, observed_at_ms);
    controller.backstop_at(
        Some(73),
        Some(1),
        Some(observed_at_ms),
        &diag,
        drag_deadline,
    );

    assert_eq!(
        crate::mux::width_target::pinned(&runtime),
        Some(peer_share),
        "mid-convergence width must not overwrite peer pin",
    );
    assert_eq!(controller.convergence.target(), Some(target(60)));
    assert_eq!(controller.classification_deadline, None);
    assert_eq!(controller.classification_resize_at_ms, None);
    assert_eq!(
        socket.recv(&mut payload).unwrap_err().kind(),
        std::io::ErrorKind::WouldBlock,
        "superseded drag must not broadcast WidthTargetChanged",
    );
}

#[test]
fn stale_pre_close_topology_note_cannot_pay_newer_owed_roster_proof() {
    let (_dir, runtime, mut controller) = controller(MuxName::Zellij);
    let pre_close_ms = crate::utils::time::unix_now_ms();
    write_zellij_topology_for_view_at(&runtime, 200, pre_close_ms);
    let diag = DiagSink::disabled();
    controller.backstop(Some(50), Some(2), Some(pre_close_ms), &diag);
    assert_eq!(controller.convergence.target(), Some(target(50)));

    let close_at_ms = pre_close_ms.saturating_add(100);
    write_zellij_topology_without_rectangles(&runtime, close_at_ms);
    assert!(!controller.note_structural(StructuralChange::Roster, close_at_ms, Some(50), &diag));
    assert!(controller.pending_roster_proof);
    assert_eq!(controller.structural_at_ms, Some(close_at_ms));

    // A stale pre-close topology cache and pre-close Topology note cannot pay
    // the newer owed roster proof.
    write_zellij_topology_for_view_at(&runtime, 200, pre_close_ms);
    assert!(!controller.note_structural(StructuralChange::Topology, pre_close_ms, Some(83), &diag));
    assert!(controller.pending_roster_proof);
    assert!(!controller.convergence.in_flight());
    assert_eq!(controller.structural_at_ms, Some(close_at_ms));

    // A post-close proving Topology note pays the debt once without advancing
    // structural_at_ms.
    let refill_at_ms = close_at_ms.saturating_add(100);
    write_zellij_topology_for_view_at(&runtime, 200, refill_at_ms);
    assert!(controller.note_structural(StructuralChange::Topology, refill_at_ms, Some(83), &diag));
    assert!(!controller.pending_roster_proof);
    assert!(controller.convergence.in_flight());
    assert_eq!(controller.structural_at_ms, Some(close_at_ms));
}

#[test]
fn failed_roster_proof_rearms_and_steps_on_the_next_proving_topology_note() {
    let (_dir, runtime, mut controller) = controller(MuxName::Zellij);
    write_zellij_topology(&runtime);
    let diag = DiagSink::disabled();
    controller.backstop(Some(50), Some(2), None, &diag);
    assert_eq!(controller.convergence.target(), Some(target(50)));

    let close_at_ms = crate::utils::time::unix_now_ms().saturating_add(10);
    write_zellij_topology_without_rectangles(&runtime, close_at_ms);
    assert!(!controller.note_structural(StructuralChange::Roster, close_at_ms, Some(50), &diag,));
    assert!(!controller.convergence.in_flight());

    controller.observe(83, SidebarWidthControlTrigger::ResizeFeedback, &diag);
    assert!(controller.classification_deadline.is_some());

    let refill_at_ms = close_at_ms.saturating_add(100);
    write_zellij_topology_for_view_at(&runtime, 200, refill_at_ms);
    assert!(controller.note_structural(StructuralChange::Topology, refill_at_ms, Some(83), &diag,));
    assert!(
        controller.convergence.in_flight(),
        "paying the owed roster proof must re-arm and step at once, not wait for classification",
    );

    // The debt is paid once: parking again after the paying proof and sending
    // another Topology note must neither re-arm nor disturb drag classification.
    controller.convergence.in_flight = None;
    controller.convergence.steps_issued = MAX_STEPS;
    controller.observe(83, SidebarWidthControlTrigger::Backstop, &diag);
    assert_eq!(
        controller.convergence.idle.unwrap().reason,
        WidthIdleReason::StepBudget
    );
    let later_ms = refill_at_ms.saturating_add(100);
    write_zellij_topology_for_view_at(&runtime, 200, later_ms);
    assert!(controller.note_structural(StructuralChange::Topology, later_ms, Some(83), &diag,));
    assert!(
        !controller.convergence.in_flight(),
        "a Topology note after the debt was paid must not re-arm convergence",
    );
    assert_eq!(
        controller.convergence.idle.unwrap().reason,
        WidthIdleReason::StepBudget
    );
}

#[test]
fn failed_sibling_backstop_owes_roster_proof_paid_by_baseline_probe() {
    let (_dir, runtime, mut controller) = controller(MuxName::Zellij);
    write_zellij_topology(&runtime);
    let diag = DiagSink::disabled();
    controller.backstop(Some(83), Some(1), None, &diag);
    park_after_silent_backend(&mut controller, 83, &diag);
    assert!(controller.convergence.is_unacknowledged());

    let close_at_ms = crate::utils::time::unix_now_ms().saturating_add(10);
    write_zellij_topology_without_rectangles(&runtime, close_at_ms);
    controller.backstop(Some(83), Some(2), Some(close_at_ms), &diag);
    assert!(controller.convergence.is_unacknowledged());
    assert!(!controller.convergence.in_flight());
    assert!(controller.baseline_probe_deadline.is_some());

    // A still-unproven baseline probe never steps and keeps the debt owed.
    controller.observe(83, SidebarWidthControlTrigger::ResizeFeedback, &diag);
    assert!(controller.classification_deadline.is_some());
    let still_unproven = controller.baseline_probe_deadline.unwrap();
    controller.backstop_at(Some(83), Some(2), Some(close_at_ms), &diag, still_unproven);
    assert!(!controller.convergence.in_flight());
    assert!(controller.convergence.is_unacknowledged());

    // Once complete rectangles arrive, the baseline probe pays the debt,
    // unparks convergence, and steps at once, before the later classification
    // deadline arrives.
    let refill_at_ms = close_at_ms.saturating_add(100);
    write_zellij_topology_for_view_at(&runtime, 200, refill_at_ms);
    let due = controller.baseline_probe_deadline.unwrap();
    controller.classification_deadline = Some(due + Duration::from_secs(1));
    controller.backstop_at(Some(83), Some(2), Some(refill_at_ms), &diag, due);
    assert!(
        !controller.convergence.is_unacknowledged(),
        "baseline probe must re-arm convergence when paying a failed roster proof",
    );
    assert!(controller.convergence.in_flight());
    assert_eq!(controller.baseline_probe_deadline, None);
}

#[test]
fn owed_roster_proof_is_consumed_even_when_pane_stays_on_target() {
    let (_dir, runtime, mut controller) = controller(MuxName::Zellij);
    write_zellij_topology(&runtime);
    let diag = DiagSink::disabled();
    controller.backstop(Some(50), Some(2), None, &diag);

    let close_at_ms = crate::utils::time::unix_now_ms().saturating_add(10);
    write_zellij_topology_without_rectangles(&runtime, close_at_ms);
    assert!(!controller.note_structural(StructuralChange::Roster, close_at_ms, Some(50), &diag,));

    // Refill proves while the sidebar is still on target (50 cols): debt paid,
    // no step issued.
    let refill_at_ms = close_at_ms.saturating_add(100);
    write_zellij_topology_for_view_at(&runtime, 200, refill_at_ms);
    assert!(controller.note_structural(StructuralChange::Topology, refill_at_ms, Some(50), &diag,));
    assert!(!controller.convergence.in_flight());

    // A later drag classification must not be interrupted by a Topology note.
    controller.observe(83, SidebarWidthControlTrigger::ResizeFeedback, &diag);
    let classification = controller.classification_deadline;
    assert!(classification.is_some());
    let later_ms = refill_at_ms.saturating_add(100);
    write_zellij_topology_for_view_at(&runtime, 200, later_ms);
    assert!(controller.note_structural(StructuralChange::Topology, later_ms, Some(83), &diag,));
    assert!(!controller.convergence.in_flight());
    assert_eq!(controller.classification_deadline, classification);
}

#[test]
fn proving_roster_note_consumes_owed_roster_proof_so_later_wakes_do_not_repay() {
    let (_dir, runtime, mut controller) = controller(MuxName::Zellij);
    write_zellij_topology(&runtime);
    let diag = DiagSink::disabled();
    controller.backstop(Some(50), Some(2), None, &diag);
    assert_eq!(controller.convergence.target(), Some(target(50)));

    let close_at_ms = crate::utils::time::unix_now_ms().saturating_add(10);
    write_zellij_topology_without_rectangles(&runtime, close_at_ms);
    assert!(!controller.note_structural(StructuralChange::Roster, close_at_ms, Some(50), &diag));

    // A proving Roster note pays the debt: re-arms and steps immediately.
    let refill_at_ms = close_at_ms.saturating_add(100);
    write_zellij_topology_for_view_at(&runtime, 200, refill_at_ms);
    assert!(controller.note_structural(StructuralChange::Roster, refill_at_ms, Some(83), &diag));
    assert!(controller.convergence.in_flight());

    // Park convergence on step budget and arm a drag classification off target.
    controller.convergence.in_flight = None;
    controller.convergence.steps_issued = MAX_STEPS;
    controller.observe(83, SidebarWidthControlTrigger::Backstop, &diag);
    assert_eq!(
        controller.convergence.idle.unwrap().reason,
        WidthIdleReason::StepBudget,
    );
    controller.observe(83, SidebarWidthControlTrigger::ResizeFeedback, &diag);
    let classification = controller.classification_deadline;
    assert!(classification.is_some());
    let structural_before_stamped = controller.structural_at_ms;
    assert_eq!(structural_before_stamped, Some(refill_at_ms));

    // A later stamped non-structural event must not re-arm, step, disturb
    // classification, or advance structural_at_ms.
    let stamped_ms = refill_at_ms.saturating_add(100);
    write_zellij_topology_for_view_at(&runtime, 200, stamped_ms);
    assert!(
        !controller.note_topology_observation(stamped_ms, Some(83), &diag),
        "stamped wake must ignore an already-paid roster debt",
    );
    assert!(!controller.convergence.in_flight());
    assert_eq!(
        controller.convergence.idle.unwrap().reason,
        WidthIdleReason::StepBudget,
    );
    assert_eq!(controller.classification_deadline, classification);
    assert_eq!(controller.structural_at_ms, structural_before_stamped);

    // A later Topology note must also neither re-arm nor step nor disturb classification.
    let topology_ms = stamped_ms.saturating_add(100);
    write_zellij_topology_for_view_at(&runtime, 200, topology_ms);
    assert!(controller.note_structural(StructuralChange::Topology, topology_ms, Some(83), &diag));
    assert!(!controller.convergence.in_flight());
    assert_eq!(
        controller.convergence.idle.unwrap().reason,
        WidthIdleReason::StepBudget,
    );
    assert_eq!(controller.classification_deadline, classification);
}

#[cfg(unix)]
#[test]
fn tmux_failed_roster_proof_owes_nothing_to_the_baseline_probe() {
    let (shim, memo) = tmux_width_memo("%1 @1 83 200 1\n");
    let (_dir, _runtime, mut controller) = controller(MuxName::Tmux);
    controller.tmux_geometry = Arc::new(Mutex::new(memo));
    let diag = DiagSink::disabled();
    controller.backstop(Some(83), Some(1), None, &diag);
    park_after_silent_backend(&mut controller, 83, &diag);
    assert!(controller.convergence.is_unacknowledged());

    // Simulate a transient list-panes failure on a tmux Roster note.
    std::fs::remove_file(shim.path().join("panes")).unwrap();
    let roster_at_ms = crate::utils::time::unix_now_ms();
    assert!(!controller.note_structural(StructuralChange::Roster, roster_at_ms, Some(83), &diag));
    let due = controller
        .baseline_probe_deadline
        .expect("failed roster proof arms baseline probe");
    assert!(controller.convergence.is_unacknowledged());

    // Restore list-panes after the floor; the baseline probe proves and
    // observes without re-arming the parked convergence.
    std::fs::write(shim.path().join("panes"), "%1 @1 83 200 1\n").unwrap();
    while crate::utils::time::unix_now_ms() <= roster_at_ms {
        std::thread::sleep(Duration::from_millis(1));
    }
    controller.backstop_at(Some(83), Some(1), None, &diag, due);
    assert_eq!(
        controller.baseline_probe_deadline, None,
        "baseline probe must succeed once list-panes recovers",
    );
    assert!(
        controller.convergence.is_unacknowledged(),
        "tmux baseline probe must not re-arm a parked convergence after a failed roster proof",
    );
    assert!(!controller.convergence.in_flight());
}

#[test]
fn roster_event_releases_unacknowledged_park() {
    let (_dir, runtime, mut controller) = controller(MuxName::Zellij);
    write_zellij_topology(&runtime);
    let diag = DiagSink::disabled();
    controller.backstop(Some(83), Some(1), None, &diag);
    park_after_silent_backend(&mut controller, 83, &diag);
    let observed_at_ms = crate::utils::time::unix_now_ms();
    write_zellij_topology_for_view_at(&runtime, 200, observed_at_ms);

    controller.note_structural(StructuralChange::Roster, observed_at_ms, Some(83), &diag);

    assert!(!controller.convergence.is_unacknowledged());
    assert!(controller.convergence.in_flight());
    assert_eq!(controller.convergence.no_progress_cycles, 0);
}

#[test]
fn proving_roster_note_leaves_pending_drag_classification_armed() {
    let (_dir, runtime, mut controller) = controller(MuxName::Zellij);
    write_zellij_topology(&runtime);
    let diag = DiagSink::disabled();
    controller.backstop(Some(50), Some(1), None, &diag);

    controller.observe(83, SidebarWidthControlTrigger::ResizeFeedback, &diag);
    let classification = controller.classification_deadline;
    assert!(classification.is_some());

    let observed_at_ms = crate::utils::time::unix_now_ms();
    write_zellij_topology_for_view_at(&runtime, 200, observed_at_ms);
    assert!(controller.note_structural(StructuralChange::Roster, observed_at_ms, Some(83), &diag));
    assert!(controller.convergence.in_flight());
    assert_eq!(controller.classification_deadline, classification);
}

#[test]
fn idle_off_spec_controller_retries_after_the_backstop_deadline() {
    let (_dir, runtime, mut controller) = controller(MuxName::Zellij);
    write_zellij_topology(&runtime);
    let diag = crate::diag::DiagSink::disabled();

    controller.backstop(Some(50), Some(1), None, &diag);
    controller.convergence.idle = Some(WidthIdle {
        at: 83,
        reason: WidthIdleReason::NoProgress,
    });
    controller.idle_retry_deadline = Some(Instant::now() - Duration::from_millis(1));

    controller.backstop(Some(83), Some(1), Some(u64::MAX), &diag);

    assert!(controller.convergence.in_flight());
    assert!(
        controller
            .idle_retry_deadline
            .is_some_and(|deadline| deadline > Instant::now())
    );
}

#[test]
fn pending_mouse_classification_suppresses_a_due_idle_retry() {
    let (_dir, runtime, mut controller) = controller(MuxName::Zellij);
    write_zellij_topology(&runtime);
    let diag = crate::diag::DiagSink::disabled();

    controller.backstop(Some(50), Some(1), None, &diag);
    controller.observe(83, SidebarWidthControlTrigger::ResizeFeedback, &diag);
    let resize_at_ms = controller
        .classification_resize_at_ms
        .expect("resize starts classification");
    controller.classification_deadline = Some(Instant::now());
    controller.idle_retry_deadline = Some(Instant::now() - Duration::from_millis(1));

    controller.backstop(
        Some(83),
        Some(1),
        Some(resize_at_ms.saturating_add(1)),
        &diag,
    );

    assert!(controller.classification_deadline.is_some());
    assert_eq!(controller.idle_retry_deadline, None);
    assert!(!controller.convergence.in_flight());
    assert_eq!(crate::mux::width_target::pinned(&runtime), None);
}

#[test]
fn settled_view_resize_reresolves_an_unpinned_target() {
    let (_dir, runtime, mut controller) = controller(MuxName::Zellij);
    write_zellij_topology(&runtime);
    controller.last_siblings = Some(1);
    controller.siblings_stable_since_ms = Some(0);
    let diag = crate::diag::DiagSink::disabled();
    controller.reload_target(&crate::config::ThemeConfig::default(), None, &diag);
    write_zellij_topology_for_view(&runtime, 240);

    controller.observe(80, SidebarWidthControlTrigger::ResizeFeedback, &diag);
    controller.classification_deadline = Some(Instant::now());
    controller.backstop(Some(80), Some(1), Some(u64::MAX), &diag);

    assert_eq!(crate::mux::width_target::pinned(&runtime), None);
    assert_eq!(controller.convergence.target(), Some(target(60)));
}

#[test]
fn structural_marker_does_not_swallow_a_concurrent_view_change() {
    let (_dir, runtime, mut controller) = controller(MuxName::Zellij);
    write_zellij_topology(&runtime);
    controller.last_siblings = Some(1);
    controller.siblings_stable_since_ms = Some(0);
    let diag = crate::diag::DiagSink::disabled();
    controller.reload_target(&crate::config::ThemeConfig::default(), None, &diag);
    write_zellij_topology_for_view(&runtime, 240);

    controller.observe(80, SidebarWidthControlTrigger::ResizeFeedback, &diag);
    controller.structural_at_ms = Some(u64::MAX);
    controller.classification_deadline = Some(Instant::now());
    controller.backstop(Some(80), Some(1), Some(u64::MAX), &diag);

    assert_eq!(crate::mux::width_target::pinned(&runtime), None);
    assert_eq!(controller.current_view_cols, Some(240));
    assert_eq!(controller.convergence.target(), Some(target(60)));
}

#[test]
fn settled_view_resize_scales_a_pinned_target() {
    let (_dir, runtime, mut controller) = controller(MuxName::Zellij);
    write_zellij_topology(&runtime);
    controller.last_siblings = Some(1);
    controller.siblings_stable_since_ms = Some(0);
    let share = crate::mux::width_target::pin(
        &runtime,
        crate::mux::SidebarWidth::default(),
        target(80),
        200,
    )
    .expect("pin width target");
    let diag = crate::diag::DiagSink::disabled();
    controller.reload_target(&crate::config::ThemeConfig::default(), None, &diag);
    write_zellij_topology_for_view(&runtime, 240);

    controller.observe(96, SidebarWidthControlTrigger::ResizeFeedback, &diag);
    controller.classification_deadline = Some(Instant::now());
    controller.backstop(Some(96), Some(1), Some(u64::MAX), &diag);

    assert_eq!(crate::mux::width_target::pinned(&runtime), Some(share));
    assert_eq!(controller.convergence.target(), Some(target(96)));
}

#[test]
fn settled_resize_without_geometry_never_adopts() {
    let (_dir, runtime, mut controller) = controller(MuxName::Zellij);
    controller.current_view_cols = Some(200);
    controller.last_siblings = Some(1);
    controller.siblings_stable_since_ms = Some(0);
    controller.convergence.retarget(Some(target(50)));
    let diag = crate::diag::DiagSink::disabled();
    controller.reload_target(&crate::config::ThemeConfig::default(), None, &diag);

    controller.observe(83, SidebarWidthControlTrigger::ResizeFeedback, &diag);
    controller.classification_deadline = Some(Instant::now());
    controller.backstop(Some(83), Some(1), Some(u64::MAX), &diag);

    assert_eq!(crate::mux::width_target::pinned(&runtime), None);
    assert!(controller.classification_deadline.is_some());
    assert!(!controller.convergence.in_flight());
}

#[test]
fn stale_pane_observation_waits_without_adopting_or_nudging() {
    let (_dir, runtime, mut controller) = controller(MuxName::Zellij);
    write_zellij_topology(&runtime);
    controller.last_siblings = Some(1);
    controller.siblings_stable_since_ms = Some(0);
    let diag = crate::diag::DiagSink::disabled();
    controller.reload_target(&crate::config::ThemeConfig::default(), None, &diag);

    controller.observe(83, SidebarWidthControlTrigger::ResizeFeedback, &diag);
    let resize_at_ms = controller
        .classification_resize_at_ms
        .expect("resize starts classification");
    controller.classification_deadline = Some(Instant::now());
    controller.backstop(Some(83), Some(1), Some(resize_at_ms), &diag);

    assert_eq!(crate::mux::width_target::pinned(&runtime), None);
    assert!(controller.classification_deadline.is_some());
    assert_eq!(controller.classification_resize_at_ms, Some(resize_at_ms));
    assert!(!controller.convergence.in_flight());
}

#[test]
fn merely_newer_sibling_observation_waits_without_adopting_or_nudging() {
    let (_dir, runtime, mut controller) = controller(MuxName::Zellij);
    write_zellij_topology(&runtime);
    controller.last_siblings = Some(1);
    controller.siblings_stable_since_ms = Some(0);
    let diag = crate::diag::DiagSink::disabled();
    controller.reload_target(&crate::config::ThemeConfig::default(), None, &diag);

    controller.observe(83, SidebarWidthControlTrigger::ResizeFeedback, &diag);
    let resize_at_ms = controller
        .classification_resize_at_ms
        .expect("resize starts classification");
    controller.classification_deadline = Some(Instant::now());
    controller.backstop(
        Some(83),
        Some(1),
        Some(resize_at_ms.saturating_add(1)),
        &diag,
    );

    assert_eq!(crate::mux::width_target::pinned(&runtime), None);
    assert!(controller.classification_deadline.is_some());
    assert_eq!(controller.classification_resize_at_ms, Some(resize_at_ms));
    assert!(
        !controller.convergence.in_flight(),
        "pending adoption evidence must not fight a genuine mouse drag",
    );
}

#[test]
fn observed_step_sets_the_nearest_reachable_band() {
    let now = Instant::now();
    let mut control = WidthControl::new(Some(target(72)));
    assert_eq!(control.decide(50, now), Some((50, 72)));
    assert_eq!(
        control.decide(60, now + Duration::from_millis(10)),
        Some((60, 72))
    );
    assert_eq!(control.decide(68, now + Duration::from_millis(20)), None);
}

#[test]
fn seeded_native_step_parks_within_half_a_step_of_the_target() {
    let now = Instant::now();
    let mut control = WidthControl::new(Some(target(80)));
    control.seed_native_step(native_step(10, false));

    assert_eq!(control.stop_step(), 10);
    assert_eq!(control.decide(83, now), None);

    let mut below = WidthControl::new(Some(target(80)));
    below.seed_native_step(native_step(10, false));
    assert_eq!(below.decide(79, now), None);

    let mut outside = WidthControl::new(Some(target(80)));
    outside.seed_native_step(native_step(10, false));
    assert_eq!(outside.decide(74, now), Some((74, 80)));
    assert_eq!(outside.decide(79, now + Duration::from_millis(10)), None);
}

#[test]
fn native_step_seed_survives_retargeting() {
    let now = Instant::now();
    let mut control = WidthControl::new(Some(target(80)));
    control.seed_native_step(native_step(10, false));

    control.retarget(Some(target(90)));

    assert_eq!(control.stop_step(), 10);
    assert_eq!(control.decide(94, now), None);
}

#[test]
fn a_short_learned_step_does_not_narrow_the_seeded_band() {
    let now = Instant::now();
    let mut control = WidthControl::new(Some(target(80)));
    control.seed_native_step(native_step(10, false));
    assert_eq!(control.decide(60, now), Some((60, 80)));

    assert_eq!(
        control.decide(66, now + Duration::from_millis(10)),
        Some((66, 80)),
    );
    assert_eq!(control.stop_step(), 10);
}

#[test]
fn step_estimate_uses_a_symmetric_band() {
    let now = Instant::now();
    let mut inside = WidthControl::new(Some(target(80)));
    inside.seed_native_step(native_step(2, false));
    assert_eq!(inside.decide(81, now), None);

    let mut below = WidthControl::new(Some(target(80)));
    below.seed_native_step(native_step(2, false));
    assert_eq!(below.decide(79, now), None);

    let mut next_step = WidthControl::new(Some(target(80)));
    next_step.seed_native_step(native_step(2, false));
    assert_eq!(next_step.decide(82, now), Some((82, 80)));
}

#[test]
fn one_column_stop_step_keeps_exact_backends_exact() {
    let now = Instant::now();
    let mut control = WidthControl::new(Some(target(80)));
    control.seed_native_step(native_step(1, true));

    assert_eq!(control.decide(80, now), None);
    assert_eq!(control.decide(81, now), Some((81, 80)));
}

#[test]
fn upward_crossing_stops_inside_the_reachable_band() {
    let now = Instant::now();
    let mut control = WidthControl::new(Some(target(72)));
    assert_eq!(control.decide(68, now), Some((68, 72)));
    assert_eq!(control.decide(76, now + Duration::from_millis(10)), None);
    assert_eq!(control.decide(76, now + FEEDBACK_TIMEOUT * 2), None);
}

#[test]
fn upward_crossing_inside_the_band_parks_without_a_reverse() {
    let now = Instant::now();
    let mut control = WidthControl::new(Some(target(80)));
    assert_eq!(control.decide(60, now), Some((60, 80)));

    assert_eq!(control.decide(85, now + Duration::from_millis(10)), None);
    assert!(control.reverse_max_distance.is_none());
    assert_eq!(
        control.take_trace(),
        Some(WidthTransition::StepIssued {
            from: 60,
            target: 80,
        }),
    );
    assert_eq!(
        control.take_trace(),
        Some(WidthTransition::FeedbackLearned {
            settled: 85,
            learned_step: 25,
        }),
    );
    assert_eq!(
        control.take_trace(),
        Some(WidthTransition::Idle {
            at: 85,
            reason: WidthIdleReason::ReachedTolerance,
        }),
    );
}

#[test]
fn regressed_step_reverses_once_then_parks() {
    let now = Instant::now();
    let mut control = WidthControl::new(Some(target(80)));
    assert_eq!(control.decide(83, now), Some((83, 80)));
    assert_eq!(
        control.decide(70, now + Duration::from_millis(10)),
        Some((70, 80)),
    );
    assert!(control.reverse_max_distance.is_some());

    assert_eq!(control.decide(83, now + Duration::from_millis(20)), None);
    assert_eq!(control.decide(83, now + FEEDBACK_TIMEOUT * 2), None);
    assert_eq!(
        control.take_trace(),
        Some(WidthTransition::StepIssued {
            from: 83,
            target: 80,
        }),
    );
    assert_eq!(
        control.take_trace(),
        Some(WidthTransition::FeedbackLearned {
            settled: 70,
            learned_step: 13,
        }),
    );
    assert_eq!(
        control.take_trace(),
        Some(WidthTransition::StepIssued {
            from: 70,
            target: 80,
        }),
    );
    assert_eq!(
        control.take_trace(),
        Some(WidthTransition::FeedbackLearned {
            settled: 83,
            learned_step: 13,
        }),
    );
    assert_eq!(
        control.take_trace(),
        Some(WidthTransition::Idle {
            at: 83,
            reason: WidthIdleReason::ReverseParked,
        }),
    );
}

#[test]
fn reverse_step_that_lands_farther_keeps_converging() {
    let now = Instant::now();
    let mut control = WidthControl::new(Some(target(80)));
    assert_eq!(control.decide(83, now), Some((83, 80)));
    assert_eq!(
        control.decide(70, now + Duration::from_millis(10)),
        Some((70, 80)),
    );

    assert_eq!(
        control.decide(95, now + Duration::from_millis(20)),
        Some((95, 80)),
    );
    assert_eq!(control.stop_step(), 25);
    assert_eq!(
        control.traces.back(),
        Some(&WidthTransition::StepIssued {
            from: 95,
            target: 80,
        }),
    );
}

#[test]
fn reverse_step_that_improves_but_stays_below_target_keeps_converging() {
    let now = Instant::now();
    let mut control = WidthControl::new(Some(target(80)));
    assert_eq!(control.decide(83, now), Some((83, 80)));
    assert_eq!(
        control.decide(70, now + Duration::from_millis(10)),
        Some((70, 80)),
    );
    assert!(control.reverse_max_distance.is_some());

    assert_eq!(
        control.decide(75, now + Duration::from_millis(20)),
        Some((75, 80)),
    );
    assert!(control.reverse_max_distance.is_none());
    assert_eq!(
        control.traces.back(),
        Some(&WidthTransition::StepIssued {
            from: 75,
            target: 80,
        }),
    );
}

#[test]
fn unchanged_measurement_retries_once_then_stops() {
    let now = Instant::now();
    let mut control = WidthControl::new(Some(target(72)));
    assert_eq!(control.decide(50, now), Some((50, 72)));
    assert_eq!(control.decide(50, now + FEEDBACK_TIMEOUT / 2), None);
    assert_eq!(control.decide(50, now + FEEDBACK_TIMEOUT), Some((50, 72)));
    assert_eq!(control.decide(50, now + FEEDBACK_TIMEOUT * 2), None);
    assert_eq!(control.decide(50, now + FEEDBACK_TIMEOUT * 3), None);
}

#[test]
fn no_progress_cycle_retries_once_then_parks_unacknowledged() {
    let now = Instant::now();
    let mut control = WidthControl::new(Some(target(72)));
    let mut nudges = 0;

    nudges += usize::from(control.decide(50, now).is_some());
    nudges += usize::from(control.decide(50, now + FEEDBACK_TIMEOUT).is_some());
    assert_eq!(control.decide(50, now + FEEDBACK_TIMEOUT * 2), None);
    assert_eq!(
        control.idle.map(|idle| idle.reason),
        Some(WidthIdleReason::NoProgress),
    );

    control.retry_idle();
    nudges += usize::from(control.decide(50, now + FEEDBACK_TIMEOUT * 3).is_some());
    nudges += usize::from(control.decide(50, now + FEEDBACK_TIMEOUT * 4).is_some());
    assert_eq!(control.decide(50, now + FEEDBACK_TIMEOUT * 5), None);
    assert_eq!(nudges, 4);
    assert!(control.is_unacknowledged());
    assert_eq!(control.decide(50, now + FEEDBACK_TIMEOUT * 10), None);

    assert_eq!(
        control.decide(60, now + FEEDBACK_TIMEOUT * 11),
        Some((60, 72)),
    );
    assert!(!control.is_unacknowledged());
    assert!(
        control
            .traces
            .iter()
            .any(|transition| matches!(transition, WidthTransition::LateFeedback { settled: 60 }))
    );
}

#[test]
fn silent_backend_parks_after_four_nudges_without_further_idle_retries() {
    let (dir, runtime, mut controller) = controller(MuxName::Zellij);
    write_zellij_topology(&runtime);
    let diag = crate::diag::DiagSink::under(
        dir.path().to_path_buf(),
        runtime.workspace_id.clone(),
        "rimz-test",
        None,
    );

    controller.backstop(Some(83), Some(1), None, &diag);
    park_after_silent_backend(&mut controller, 83, &diag);
    for _ in 0..3 {
        controller.idle_retry_deadline = Some(Instant::now() - Duration::from_millis(1));
        controller.backstop(Some(83), Some(1), None, &diag);
    }

    assert!(controller.convergence.is_unacknowledged());
    assert!(!controller.convergence.in_flight());
    let events = std::fs::read_to_string(diag.log_path().expect("diagnostic path"))
        .expect("width diagnostics")
        .lines()
        .map(|line| {
            serde_json::from_str::<crate::diag::record::DiagEnvelope>(line)
                .expect("diagnostic envelope")
                .event
        })
        .collect::<Vec<_>>();
    assert_eq!(
        events
            .iter()
            .filter(|event| matches!(
                event,
                crate::diag::record::DiagEvent::SidebarWidthNudge { .. }
            ))
            .count(),
        4,
    );
    assert!(events.iter().any(|event| matches!(
        event,
        crate::diag::record::DiagEvent::SidebarWidthSettle {
            outcome: SidebarWidthSettleOutcome::Unacknowledged,
            ..
        }
    )));
}

#[test]
fn late_landing_nudge_is_feedback_not_mouse_intent() {
    let (dir, runtime, mut controller) = controller(MuxName::Zellij);
    write_zellij_topology(&runtime);
    let diag = crate::diag::DiagSink::under(
        dir.path().to_path_buf(),
        runtime.workspace_id.clone(),
        "rimz-test",
        None,
    );

    controller.backstop(Some(83), Some(1), None, &diag);
    park_after_silent_backend(&mut controller, 83, &diag);
    controller.observe(60, SidebarWidthControlTrigger::ResizeFeedback, &diag);

    assert_eq!(controller.classification_deadline, None);
    assert_eq!(crate::mux::width_target::pinned(&runtime), None);
    assert!(!controller.convergence.is_unacknowledged());
    assert!(controller.convergence.in_flight());
    let text = std::fs::read_to_string(diag.log_path().expect("diagnostic path"))
        .expect("width diagnostics");
    assert!(text.lines().any(|line| {
        matches!(
            serde_json::from_str::<crate::diag::record::DiagEnvelope>(line)
                .expect("diagnostic envelope")
                .event,
            crate::diag::record::DiagEvent::SidebarWidthSettle {
                outcome: SidebarWidthSettleOutcome::LateFeedback,
                learned_step: None,
                ..
            }
        )
    }));
}

#[test]
fn opposite_resize_after_timeout_still_arms_mouse_classification() {
    let (_dir, runtime, mut controller) = controller(MuxName::Zellij);
    write_zellij_topology(&runtime);
    let diag = crate::diag::DiagSink::disabled();

    controller.backstop(Some(83), Some(1), None, &diag);
    park_after_silent_backend(&mut controller, 83, &diag);
    controller.observe(95, SidebarWidthControlTrigger::ResizeFeedback, &diag);

    assert!(controller.classification_deadline.is_some());
    assert_eq!(crate::mux::width_target::pinned(&runtime), None);
    assert!(controller.convergence.unacknowledged.is_none());
}

#[test]
fn stale_step_memory_is_consumed_once_after_retargeted_settlement() {
    let (_dir, runtime, mut controller) = controller(MuxName::Zellij);
    write_zellij_topology(&runtime);
    let diag = crate::diag::DiagSink::disabled();

    controller.backstop(Some(83), Some(1), None, &diag);
    park_after_silent_backend(&mut controller, 83, &diag);
    crate::mux::width_target::pin(
        &runtime,
        crate::mux::SidebarWidth::default(),
        target(83),
        200,
    )
    .expect("pin new target");
    controller.reload_target(&crate::config::ThemeConfig::default(), Some(83), &diag);

    assert_eq!(controller.convergence.target(), Some(target(80)));
    assert!(controller.convergence.unacknowledged.is_some());
    controller.observe(70, SidebarWidthControlTrigger::ResizeFeedback, &diag);
    assert_eq!(controller.classification_deadline, None);
    assert!(controller.convergence.unacknowledged.is_none());
    assert!(controller.convergence.in_flight());

    controller.observe(83, SidebarWidthControlTrigger::ResizeFeedback, &diag);
    controller.observe(65, SidebarWidthControlTrigger::ResizeFeedback, &diag);
    assert!(controller.classification_deadline.is_some());
}

#[test]
fn structural_change_releases_unacknowledged_park() {
    let (_dir, runtime, mut controller) = controller(MuxName::Zellij);
    write_zellij_topology(&runtime);
    let diag = crate::diag::DiagSink::disabled();

    controller.backstop(Some(83), Some(1), None, &diag);
    park_after_silent_backend(&mut controller, 83, &diag);
    let structural_at_ms = crate::utils::time::unix_now_ms();
    write_zellij_topology_for_view_at(&runtime, 200, structural_at_ms);
    controller.backstop(Some(83), Some(2), Some(structural_at_ms), &diag);

    assert!(!controller.convergence.is_unacknowledged());
    assert!(controller.convergence.in_flight());
    assert_eq!(controller.convergence.no_progress_cycles, 0);
}

#[test]
fn one_step_stays_in_flight_until_feedback() {
    let now = Instant::now();
    let mut control = WidthControl::new(Some(target(72)));
    assert_eq!(control.decide(50, now), Some((50, 72)));
    assert_eq!(control.decide(50, now + Duration::from_millis(999)), None);
    assert_eq!(control.feedback_deadline(), Some(now + FEEDBACK_TIMEOUT));
}

#[test]
fn retarget_resets_progress_guards() {
    let now = Instant::now();
    let mut control = WidthControl::new(Some(target(72)));
    assert_eq!(control.decide(50, now), Some((50, 72)));
    assert_eq!(control.decide(80, now + Duration::from_millis(10)), None);
    control.retarget(Some(target(60)));
    assert_eq!(
        control.decide(50, now + Duration::from_millis(20)),
        Some((50, 60))
    );
}

#[test]
fn retarget_keeps_an_issued_step_in_flight() {
    let now = Instant::now();
    let mut control = WidthControl::new(Some(target(72)));
    assert_eq!(control.decide(50, now), Some((50, 72)));
    control.retarget(Some(target(60)));
    assert_eq!(control.decide(50, now + Duration::from_millis(10)), None);
}

#[test]
fn unchanged_retarget_preserves_progress() {
    let now = Instant::now();
    let mut control = WidthControl::new(Some(target(72)));
    assert_eq!(control.decide(50, now), Some((50, 72)));
    control.retarget(Some(target(72)));
    assert_eq!(control.decide(50, now + Duration::from_millis(10)), None);
    assert_eq!(control.steps_issued, 1);
}

#[test]
fn transitions_cover_issue_feedback_and_idle_outcomes() {
    let now = Instant::now();
    let mut control = WidthControl::new(Some(target(72)));
    assert_eq!(control.decide(50, now), Some((50, 72)));
    assert_eq!(
        control.take_trace(),
        Some(WidthTransition::StepIssued {
            from: 50,
            target: 72,
        })
    );

    assert_eq!(
        control.decide(60, now + Duration::from_millis(10)),
        Some((60, 72))
    );
    assert_eq!(
        control.take_trace(),
        Some(WidthTransition::FeedbackLearned {
            settled: 60,
            learned_step: 10,
        })
    );
    assert_eq!(
        control.take_trace(),
        Some(WidthTransition::StepIssued {
            from: 60,
            target: 72,
        })
    );

    assert_eq!(control.decide(68, now + Duration::from_millis(20)), None);
    assert_eq!(
        control.take_trace(),
        Some(WidthTransition::FeedbackLearned {
            settled: 68,
            learned_step: 8,
        })
    );
    assert_eq!(
        control.take_trace(),
        Some(WidthTransition::Idle {
            at: 68,
            reason: WidthIdleReason::ReachedTolerance,
        })
    );
}

#[test]
fn step_budget_bounds_continuous_progress() {
    let now = Instant::now();
    let mut control = WidthControl::new(Some(target(200)));
    assert_eq!(control.decide(10, now), Some((10, 200)));
    for step in 1..MAX_STEPS {
        let width = 10 + u16::from(step);
        assert_eq!(
            control.decide(width, now + Duration::from_millis(u64::from(step))),
            Some((width, 200))
        );
    }
    assert_eq!(
        control.decide(10 + u16::from(MAX_STEPS), now + Duration::from_secs(1)),
        None
    );
}

#[test]
fn width_reset_drops_a_pending_burst_writes_an_unpinned_target_and_broadcasts() {
    let (dir, runtime, mut controller) = controller(MuxName::Tmux);
    controller.current_view_cols = Some(200);
    controller
        .convergence
        .seed_native_step(native_step(10, true));
    crate::mux::width_target::pin(&runtime, controller.width, target(82), 200).unwrap();
    controller.adjust(50, WidthAdjust::Wider);
    controller.classification_deadline = Some(Instant::now() + FEEDBACK_TIMEOUT);
    controller.classification_resize_at_ms = Some(crate::utils::time::unix_now_ms());
    let socket_path = runtime.sock_dir.join("reset.sock");
    let socket = bind_wake_socket(&socket_path).unwrap();
    socket
        .set_read_timeout(Some(Duration::from_secs(1)))
        .unwrap();
    crate::wakeup::heartbeat::write_heartbeat(
        &runtime,
        runtime.workspace_id.clone(),
        &SidebarInstanceId::new(),
        MuxName::Tmux,
        "rimz-test",
        &socket_path,
        None,
        None,
    )
    .unwrap();

    controller.reset();

    assert!(controller.key_burst.is_none(), "the burst cannot pin later");
    assert!(
        controller.classification_deadline.is_none()
            && controller.classification_resize_at_ms.is_none(),
        "an earlier drag cannot be classified into a pin after the reset"
    );
    assert_eq!(crate::mux::width_target::pinned(&runtime), None);
    let expected = crate::mux::width_target::resolve(&runtime, controller.width, Some(200));
    assert!(!expected.pinned);
    assert_eq!(
        controller.convergence.target(),
        Some(expected.cols(Some(200)))
    );
    let mut payload = [0_u8; 1024];
    let received = socket.recv(&mut payload).expect("receive reset broadcast");
    let envelope: SidebarEventEnvelope = serde_json::from_slice(&payload[..received]).unwrap();
    assert_eq!(envelope.event, SidebarEvent::WidthTargetChanged);
    drop(dir);
}
