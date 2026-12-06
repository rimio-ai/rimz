use std::path::Path;
use std::time::{Duration, Instant};

use rimz::ids::WorkspaceId;
use rimz::mux::{DaemonView, HostPane, MuxBackend, SidebarPaneOptions, ZellijBackend};
use rimz::pane::{DAEMONS_VIEW_NAME, DASHBOARD_VIEW_NAME, PaneRef};
use tempfile::TempDir;

use crate::common::CommandTimeoutExt;

use super::support::*;

fn held_managed_pane(stub_dir: &Path, program: &str, args: &[&str]) -> HostPane {
    use std::os::unix::fs::PermissionsExt;

    let path = stub_dir.join(program);
    if !path.exists() {
        std::fs::write(&path, "#!/bin/sh\nexec sleep 600\n").expect("write held pane stub");
        std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o755))
            .expect("chmod held pane stub");
    }
    let mut argv = vec![path.to_string_lossy().into_owned()];
    argv.extend(args.iter().map(|arg| (*arg).to_owned()));
    HostPane {
        argv,
        cwd: std::env::temp_dir(),
    }
}

fn fixture_sidebar(session: &str, stub: &Path, cwd: &Path) -> SidebarPaneOptions {
    SidebarPaneOptions {
        runtime: rimz::RuntimePaths::for_state_under(
            &rimz::StatePaths::under(
                WorkspaceId::from_project_root(Path::new("/tmp/rimz-bgview")),
                stub.parent().expect("stub directory"),
            )
            .expect("fixture state"),
            stub.parent().expect("stub directory"),
        ),
        session_name: session.to_owned(),
        workspace_id: WorkspaceId::from_project_root(Path::new("/tmp/rimz-bgview")),
        project_root: cwd.to_path_buf(),
        extra_env: Default::default(),
        cwd: cwd.to_path_buf(),
        target: rimz::mux::SidebarTarget {
            share: rimz::mux::WidthPermille::from_percent(25),
            max_cols: std::num::NonZeroU16::new(30).expect("nonzero test width"),
            pinned: false,
        },
        max_percent: 50,
        detected_view_size: None,
        rimz_bin: stub.to_path_buf(),
        pristine_birth: false,
        config: rimz::config::MultiplexerConfig::default(),
        resume_tabs: Vec::new(),
        refresh_ms: None,
    }
}

fn dashboard_fixture_view(stub_dir: &Path) -> DaemonView {
    DaemonView {
        name: DASHBOARD_VIEW_NAME.to_owned(),
        panes: vec![held_managed_pane(
            stub_dir,
            "rimz",
            &[
                "daemon",
                "content",
                "--workspace-id",
                "ws_0123456789abcdef01234567",
            ],
        )],
        lead: true,
    }
}

fn daemons_fixture_view(stub_dir: &Path) -> DaemonView {
    DaemonView {
        name: DAEMONS_VIEW_NAME.to_owned(),
        panes: vec![
            held_managed_pane(stub_dir, "rimz", &["codex", "app-server", "serve"]),
            held_managed_pane(
                stub_dir,
                "rimz",
                &[
                    "daemon",
                    "host",
                    "--workspace-id",
                    "ws_0123456789abcdef01234567",
                    "--",
                    "claude",
                    "remote-control",
                    "--spawn",
                    "worktree",
                ],
            ),
        ],
        lead: false,
    }
}

#[test]
fn open_background_view_defers_when_the_session_is_detached() {
    require_zellij!();
    let room = LiveZellijSession::new("bgdefer");
    let cwd = TempDir::new().unwrap();
    room.create_plain_background(cwd.path(), "120");
    let (stub_dir, stub) = sidebar_command_stub();
    let opts = rimz::mux::BackgroundViewOptions {
        view: dashboard_fixture_view(stub_dir.path()),
        sidebar: fixture_sidebar(room.name(), &stub, cwd.path()),
    };
    let before = PaneSnapshot::expect(room.path(), room.name());
    let launch = room.backend().open_background_view(&opts);
    assert!(
        matches!(launch, Ok(rimz::mux::BackgroundViewLaunch::Deferred)),
        "{launch:?}",
    );
    let after = PaneSnapshot::expect(room.path(), room.name());
    assert_eq!(after.tab_ids(), before.tab_ids(), "{after:?}");
    let output = room
        .command()
        .args(["--session", room.name(), "action", "list-tabs", "--json"])
        .bounded_output()
        .unwrap();
    assert!(output.status.success(), "{output:?}");
    let tabs: Vec<serde_json::Value> = serde_json::from_slice(&output.stdout).unwrap();
    assert_eq!(tabs.len(), 1, "no partial tab was created: {tabs:?}");
    assert_eq!(
        after.panes.iter().filter(|pane| !pane.is_plugin).count(),
        1,
        "{after:?}",
    );
}

#[test]
fn explicit_repair_reopens_a_closed_dashboard_without_moving_focus() {
    require_zellij!();
    let room = LiveZellijSession::new("bgreopen");
    let name = room.name().to_owned();
    let cwd = TempDir::new().unwrap();
    room.create_plain_background(cwd.path(), "120");
    let client = AttachedClient::attach(&room, 120, 40);
    let backend = ZellijBackend::with_runtime_dir(room.path());
    let (stub_dir, stub) = sidebar_command_stub();
    let opts = rimz::mux::BackgroundViewOptions {
        view: dashboard_fixture_view(stub_dir.path()),
        sidebar: fixture_sidebar(&name, &stub, cwd.path()),
    };
    backend.open_background_view(&opts).unwrap();
    wait_for_tab_pane_count(room.path(), &name, DASHBOARD_VIEW_NAME, 2);
    let tab = PaneSnapshot::expect(room.path(), &name)
        .panes
        .into_iter()
        .find(|pane| pane.tab_name.as_deref() == Some(DASHBOARD_VIEW_NAME))
        .unwrap()
        .tab_id;
    let output = room
        .command()
        .args([
            "--session",
            &name,
            "action",
            "close-tab-by-id",
            &tab.to_string(),
        ])
        .bounded_output()
        .unwrap();
    assert!(output.status.success(), "{output:?}");
    poll_until(
        Duration::from_secs(10),
        || list_panes(room.path(), &name),
        |snapshot| !snapshot.panes.iter().any(|pane| pane.tab_id == tab),
        "closed dashboard tab",
    );
    open_new_tab(room.path(), &name);
    let snapshot = PaneSnapshot::expect(room.path(), &name);
    let source_tab = *snapshot.tab_ids().last().unwrap();
    let source = snapshot
        .panes
        .iter()
        .find(|pane| pane.tab_id == source_tab && pane.is_live_terminal())
        .unwrap()
        .pane_ref(&name)
        .pane_id;
    client.wait_until_focused(&source, "non-leading source tab before reopen");
    let record: rimz::workspace::record::WorkspaceRecord =
        serde_json::from_value(serde_json::json!({
            "layout": 2,
            "workspace_id": opts.sidebar.workspace_id,
            "session_name": name,
            "project_root": opts.sidebar.project_root,
            "updated_at": "2026-01-01T00:00:00Z"
        }))
        .unwrap();
    assert_eq!(
        rimz::daemon_view::reopen_daemon_view(
            &backend,
            &opts.sidebar,
            rimz::daemon_view::ReopenTarget::Dashboard,
            || Some((record.clone(), opts.sidebar.rimz_bin.clone())),
            &rimz::config::MachineConfig::default(),
        ),
        rimz::daemon_view::ReopenOutcome::Reopened,
        "explicit repair must reopen a wholly closed dashboard",
    );
    wait_for_tab_pane_count(room.path(), &name, DASHBOARD_VIEW_NAME, 2);
    assert_eq!(client.view().viewed_panes, vec![source]);
}

/// `open_background_view` opens a dedicated named tab with flat side-by-side
/// panes (`sidebar | pane_0 | pane_1 ...`) and is idempotent on that tab name.
#[test]
fn open_background_view_creates_named_tab_idempotently() {
    require_zellij!();

    let room = LiveZellijSession::new("bgview");
    let name = room.name().to_owned();
    let cwd = TempDir::new().expect("cwd tempdir");
    room.create_plain_background(cwd.path(), "120");
    let _client = AttachedClient::attach(&room, 120, 30);
    let backend = ZellijBackend::with_runtime_dir(room.path());
    let (stub_dir, stub) = sidebar_command_stub();

    let opts = rimz::mux::BackgroundViewOptions {
        view: daemons_fixture_view(stub_dir.path()),
        sidebar: fixture_sidebar(&name, &stub, cwd.path()),
    };

    let first = backend.open_background_view(&opts).expect("first launch");
    assert_eq!(first, rimz::mux::BackgroundViewLaunch::Launched);
    wait_for_tab_pane_count(room.path(), &name, DAEMONS_VIEW_NAME, 3);
    let native = PaneSnapshot::load(room.path(), &name).unwrap();
    let mut daemon_panes: Vec<_> = native
        .panes
        .iter()
        .filter(|pane| !pane.is_plugin && pane.tab_name.as_deref() == Some(DAEMONS_VIEW_NAME))
        .collect();
    daemon_panes.sort_by_key(|pane| pane.pane_x);
    assert_eq!(daemon_panes.len(), 3, "{daemon_panes:?}");
    assert!(
        daemon_panes.iter().all(|pane| pane.pane_y == 0),
        "sidebar and both daemons tile side by side in one row: {daemon_panes:?}",
    );
    assert!(
        daemon_panes[0].pane_x < daemon_panes[1].pane_x
            && daemon_panes[1].pane_x < daemon_panes[2].pane_x,
        "panes must occupy distinct horizontal columns: {daemon_panes:?}",
    );

    let second = backend.open_background_view(&opts).expect("second launch");
    assert_eq!(
        second,
        rimz::mux::BackgroundViewLaunch::AlreadyRunning,
        "relaunching into a session that already carries the view is a no-op",
    );
}

/// Automatic repair opens an absent `rimzd` tab when a host is scheduled, while
/// leaving a wholly closed `dashboard` closed; and restores a missing host pane
/// side by side inside `rimzd`.
#[test]
fn repair_opens_absent_daemons_tab_when_a_host_is_scheduled() {
    require_zellij!();

    let room = LiveZellijSession::new("bgautoopen");
    let name = room.name().to_owned();
    let cwd = TempDir::new().expect("cwd tempdir");
    room.create_plain_background(cwd.path(), "120");
    let _client = AttachedClient::attach(&room, 140, 36);
    let backend = ZellijBackend::with_runtime_dir(room.path());
    let (stub_dir, stub) = sidebar_command_stub();
    let sidebar = fixture_sidebar(&name, &stub, cwd.path());

    // Wholly closed dashboard stays closed under automatic repair.
    assert_eq!(
        rimz::daemon_view::repair_daemon_view(
            &backend,
            &sidebar,
            &dashboard_fixture_view(stub_dir.path()),
        ),
        rimz::daemon_view::RepairOutcome::Converged,
    );
    assert!(
        !tab_names_in_order(&room)
            .iter()
            .any(|tab| tab == DASHBOARD_VIEW_NAME),
        "closed dashboard must stay closed on auto-repair",
    );

    // Absent daemons tab opens when a host is scheduled, trailing the working tab.
    let daemons = daemons_fixture_view(stub_dir.path());
    assert_eq!(
        rimz::daemon_view::repair_daemon_view(&backend, &sidebar, &daemons),
        rimz::daemon_view::RepairOutcome::Converged,
    );
    let panes = wait_for_tab_pane_count(room.path(), &name, DAEMONS_VIEW_NAME, 3);
    assert_eq!(
        tab_names_in_order(&room).last().map(String::as_str),
        Some(DAEMONS_VIEW_NAME),
        "auto-opened rimzd must not lead: {:?}",
        tab_names_in_order(&room),
    );

    // Close one host pane and verify repair recreates it side by side.
    let claude = panes
        .iter()
        .find(|pane| {
            pane.title
                .as_deref()
                .is_some_and(|title| title.contains("remote-control"))
                || pane
                    .spawn_command
                    .as_deref()
                    .is_some_and(|cmd| cmd.contains("remote-control"))
        })
        .expect("Claude host pane");
    backend.close_pane(&name, &claude.pane_id).unwrap();
    wait_for_tab_pane_count(room.path(), &name, DAEMONS_VIEW_NAME, 2);

    assert_eq!(
        rimz::daemon_view::repair_daemon_view(&backend, &sidebar, &daemons),
        rimz::daemon_view::RepairOutcome::Converged,
    );
    wait_for_tab_pane_count(room.path(), &name, DAEMONS_VIEW_NAME, 3);
}

/// Killing only the leading Codex broker while the Claude host survives repairs
/// the broker by splitting the surviving Claude host rather than the narrow
/// sidebar. Because Zellij cannot insert a split to the left of an anchor
/// (v0.45.0 source / 0.46.1 live probe), the broker lands to Claude's right at
/// full height and half of Claude's width, preserving the surviving Claude pane
/// without restarting it.
#[test]
fn repair_restores_missing_leading_broker_beside_surviving_claude() {
    require_zellij!();

    let room = LiveZellijSession::new("bgleadrep");
    let name = room.name().to_owned();
    let cwd = TempDir::new().expect("cwd tempdir");
    room.create_plain_background(cwd.path(), "140");
    let _client = AttachedClient::attach(&room, 140, 36);
    let backend = ZellijBackend::with_runtime_dir(room.path());
    let (stub_dir, stub) = sidebar_command_stub();
    let sidebar = fixture_sidebar(&name, &stub, cwd.path());
    let daemons = daemons_fixture_view(stub_dir.path());

    assert_eq!(
        backend
            .open_background_view(&rimz::mux::BackgroundViewOptions {
                view: daemons.clone(),
                sidebar: sidebar.clone(),
            })
            .expect("open rimzd"),
        rimz::mux::BackgroundViewLaunch::Launched,
    );
    wait_for_tab_pane_count(room.path(), &name, DAEMONS_VIEW_NAME, 3);

    let is_broker = |pane: &ListedPane| {
        pane.title
            .as_deref()
            .is_some_and(|title| title.contains("app-server"))
            || pane
                .terminal_command
                .as_deref()
                .is_some_and(|cmd| cmd.contains("app-server"))
    };
    let is_claude = |pane: &ListedPane| {
        pane.title
            .as_deref()
            .is_some_and(|title| title.contains("remote-control"))
            || pane
                .terminal_command
                .as_deref()
                .is_some_and(|cmd| cmd.contains("remote-control"))
    };

    let before = PaneSnapshot::expect(room.path(), &name);
    let before_rimzd: Vec<_> = before
        .panes
        .iter()
        .filter(|pane| !pane.is_plugin && pane.tab_name.as_deref() == Some(DAEMONS_VIEW_NAME))
        .collect();
    let broker_pane = before_rimzd
        .iter()
        .copied()
        .find(|pane| is_broker(pane))
        .expect("initial Codex broker")
        .pane_ref(&name)
        .pane_id;
    let original_claude_id = before_rimzd
        .iter()
        .copied()
        .find(|pane| is_claude(pane))
        .expect("initial Claude host")
        .id;

    backend.close_pane(&name, &broker_pane).unwrap();
    wait_for_tab_pane_count(room.path(), &name, DAEMONS_VIEW_NAME, 2);

    assert_eq!(
        rimz::daemon_view::repair_daemon_view(&backend, &sidebar, &daemons),
        rimz::daemon_view::RepairOutcome::Converged,
    );
    wait_for_tab_pane_count(room.path(), &name, DAEMONS_VIEW_NAME, 3);

    let after = PaneSnapshot::expect(room.path(), &name);
    let after_rimzd: Vec<_> = after
        .panes
        .iter()
        .filter(|pane| !pane.is_plugin && pane.tab_name.as_deref() == Some(DAEMONS_VIEW_NAME))
        .collect();
    assert_eq!(after_rimzd.len(), 3, "{after_rimzd:?}");
    assert!(
        after_rimzd
            .iter()
            .all(|pane| pane.pane_y == 0 && pane.pane_rows == after_rimzd[0].pane_rows),
        "repaired rimzd panes must stay full height in one row: {after_rimzd:?}",
    );
    let sidebar_pane = after_rimzd
        .iter()
        .copied()
        .find(|pane| pane.is_sidebar())
        .expect("sidebar pane");
    let claude_pane = after_rimzd
        .iter()
        .copied()
        .find(|pane| is_claude(pane))
        .expect("surviving Claude host");
    let broker_pane = after_rimzd
        .iter()
        .copied()
        .find(|pane| is_broker(pane))
        .expect("repaired Codex broker");
    assert_eq!(
        claude_pane.id, original_claude_id,
        "repair must preserve the surviving Claude host without restarting it",
    );
    assert!(
        sidebar_pane.pane_x < claude_pane.pane_x && claude_pane.pane_x < broker_pane.pane_x,
        "Zellij right-split fallback must place sidebar < claude < broker: {after_rimzd:?}",
    );
    assert!(
        broker_pane.pane_columns >= 20
            && broker_pane.pane_columns.abs_diff(claude_pane.pane_columns) <= 1,
        "broker must split Claude's width rather than the narrow sidebar: {after_rimzd:?}",
    );
}

/// `open_sidebar` with both managed background views places `dashboard` first,
/// the working tab in the middle, and `rimzd` last.
#[test]
fn open_sidebar_leads_with_dashboard_and_trails_with_daemons() {
    require_zellij!();

    let room = LiveZellijSession::new("bgfirst");
    let xdg = room.path();
    let name = room.name().to_owned();
    let cwd = TempDir::new().expect("cwd tempdir");
    let (stub_dir, stub) = sidebar_command_stub();

    let background_views = vec![
        dashboard_fixture_view(stub_dir.path()),
        daemons_fixture_view(stub_dir.path()),
    ];
    let backend = ZellijBackend::with_runtime_dir(xdg);
    let sidebar = SidebarPaneOptions {
        runtime: rimz::RuntimePaths::for_state_under(
            &rimz::StatePaths::under(
                WorkspaceId::from_project_root(Path::new("/tmp/rimz-bgfirst")),
                cwd.path(),
            )
            .expect("fixture state"),
            cwd.path(),
        ),
        session_name: name.clone(),
        workspace_id: WorkspaceId::from_project_root(Path::new("/tmp/rimz-bgfirst")),
        project_root: cwd.path().to_path_buf(),
        extra_env: Default::default(),
        cwd: cwd.path().to_path_buf(),
        target: rimz::mux::SidebarTarget {
            share: rimz::mux::WidthPermille::from_percent(25),
            max_cols: std::num::NonZeroU16::new(30).expect("nonzero test width"),
            pinned: false,
        },
        max_percent: 50,
        detected_view_size: None,
        rimz_bin: stub,
        pristine_birth: false,
        config: rimz::config::MultiplexerConfig::default(),
        resume_tabs: Vec::new(),
        refresh_ms: None,
    };
    publish_room_bin(xdg, &sidebar);
    backend
        .open_sidebar(&sidebar, &background_views)
        .expect("open_sidebar with background views");

    assert!(
        wait_for_tab_named(&room, DASHBOARD_VIEW_NAME),
        "expected a dashboard tab after birth",
    );
    assert!(
        wait_for_tab_named(&room, DAEMONS_VIEW_NAME),
        "expected a rimzd tab after birth",
    );
    assert!(
        wait_for_first_tab(&room, DASHBOARD_VIEW_NAME),
        "dashboard tab must lead the session; saw {:?}",
        tab_names_in_order(&room),
    );
    wait_for_tab_count(xdg, &name, 3);
    let tab_names = poll_until(
        Duration::from_secs(10),
        || Ok(tab_names_in_order(&room)),
        |names| names.len() >= 3,
        "dashboard, working, and rimzd tab names",
    );
    assert_eq!(tab_names.len(), 3, "expected 3 tabs: {tab_names:?}");
    assert_eq!(tab_names[0], DASHBOARD_VIEW_NAME, "{tab_names:?}");
    assert_eq!(
        tab_names[2], DAEMONS_VIEW_NAME,
        "rimzd must trail: {tab_names:?}"
    );

    let dashboard_panes = wait_for_tab_pane_count(xdg, &name, DASHBOARD_VIEW_NAME, 2);
    assert_eq!(
        dashboard_panes.len(),
        2,
        "dashboard should be born sidebar | stats: {dashboard_panes:?}",
    );
    let daemon_panes = wait_for_tab_pane_count(xdg, &name, DAEMONS_VIEW_NAME, 3);
    assert_eq!(
        daemon_panes.len(),
        3,
        "rimzd should be born sidebar | codex | claude: {daemon_panes:?}",
    );
}

/// The session's tab names in visual tab order (`list-tabs --json` sorted by
/// `position`; `query-tab-names` iterates Zellij's `BTreeMap` by `tab_id`,
/// which diverges from visual order after `move-tab`).
fn tab_names_in_order(session: &LiveZellijSession) -> Vec<String> {
    let out = session
        .command()
        .args(["--session", session.name(), "action", "list-tabs", "--json"])
        .bounded_output();
    out.ok()
        .filter(|out| out.status.success())
        .and_then(|out| serde_json::from_slice::<Vec<serde_json::Value>>(&out.stdout).ok())
        .map(|mut tabs| {
            tabs.sort_by_key(|tab| tab["position"].as_u64().unwrap_or(u64::MAX));
            tabs.into_iter()
                .filter_map(|tab| tab["name"].as_str().map(str::to_owned))
                .collect()
        })
        .unwrap_or_default()
}

/// Poll `list_panes` until `tab_name` has `want` terminal panes, or time out.
fn wait_for_tab_pane_count(xdg: &Path, session: &str, tab_name: &str, want: usize) -> Vec<PaneRef> {
    poll_until(
        Duration::from_secs(20),
        || {
            Ok(list_panes(xdg, session)?
                .pane_refs()
                .into_iter()
                .filter(|pane| pane.view_name.as_deref() == Some(tab_name))
                .collect())
        },
        |panes: &Vec<PaneRef>| panes.len() == want,
        &format!("{want} terminal panes in {session}/{tab_name}"),
    )
}

/// Poll until the session's first tab is `expected`, or time out.
fn wait_for_first_tab(session: &LiveZellijSession, expected: &str) -> bool {
    let deadline = Instant::now() + Duration::from_secs(10);
    loop {
        if tab_names_in_order(session).first().map(String::as_str) == Some(expected) {
            return true;
        }
        if Instant::now() >= deadline {
            return false;
        }
        std::thread::sleep(Duration::from_millis(150));
    }
}

/// Poll `query-tab-names` until a tab named `tab_name` appears, or time out.
fn wait_for_tab_named(session: &LiveZellijSession, tab_name: &str) -> bool {
    let deadline = Instant::now() + Duration::from_secs(10);
    loop {
        let listed = session
            .command()
            .args(["--session", session.name(), "action", "query-tab-names"])
            .bounded_output();
        if let Ok(out) = listed
            && out.status.success()
            && String::from_utf8_lossy(&out.stdout)
                .lines()
                .any(|line| line.trim() == tab_name)
        {
            return true;
        }
        if Instant::now() >= deadline {
            return false;
        }
        std::thread::sleep(Duration::from_millis(100));
    }
}
