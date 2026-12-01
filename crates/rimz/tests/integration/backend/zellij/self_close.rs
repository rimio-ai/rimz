use std::path::Path;
use std::time::Duration;

use rimz::config::MultiplexerConfig;
use rimz::ids::WorkspaceId;
use rimz::mux::{MuxBackend, SplitPaneOptions, SplitTarget, ZellijBackend, zellij};
use tempfile::TempDir;

use crate::common::CommandTimeoutExt;

use super::presence::{presence_wasm_artifact, seed_presence_permissions};
use super::support::*;

fn wait_for_serve_processes(session: &str, target: usize, timeout: Duration) {
    poll_until(
        timeout,
        || serve_processes_for(session),
        |count| *count == target,
        &format!("{target} sidebar serve processes for {session}"),
    );
}

fn wait_for_no_serve_processes(session: &str, timeout: Duration) {
    wait_for_serve_processes(session, 0, timeout);
}

#[test]
fn sidebar_self_closes_when_its_tab_empties() {
    check_sidebar_self_close(false);
}

#[test]
fn sidebar_self_closes_while_closed_sibling_root_lives() {
    check_sidebar_self_close(true);
}

fn check_sidebar_self_close(lingering_root: bool) {
    require_zellij!();

    let rimz = crate::common::cargo_bin("rimz", env!("CARGO_BIN_EXE_rimz"));
    if !rimz.exists() {
        crate::common::skip("rimz binary not built");
        return;
    }
    let wasm = presence_wasm_artifact();
    match zellij::capabilities() {
        Ok(caps)
            if caps
                .parsed_version
                .is_some_and(|v| v >= zellij::MIN_ZELLIJ_VERSION) => {}
        _ => {
            crate::common::skip("zellij below the presence-plugin floor");
            return;
        }
    }

    let room = LiveZellijSession::new("selfclose");
    let name = room.name().to_owned();
    let cwd = TempDir::new().expect("cwd tempdir");
    let xdg = room.path();
    let workspace_id =
        WorkspaceId::from_project_root(&cwd.path().canonicalize().expect("canonical cwd"));
    record_known_workspace_session(xdg, &workspace_id, cwd.path(), &name);
    seed_presence_permissions(xdg, &wasm);

    let layout = self_close_layout(&name, &rimz, xdg, &workspace_id, lingering_root);
    let layout_path = cwd.path().join("layout.kdl");
    std::fs::write(&layout_path, layout).expect("write layout");

    let created = room
        .command()
        .args(["attach", "--create-background", &name, "options"])
        .arg("--default-cwd")
        .arg(cwd.path())
        .arg("--default-layout")
        .arg(&layout_path)
        .bounded_status()
        .expect("create background session");
    assert!(created.success(), "create-background failed for {name}");
    room.wait_until_ready();

    let _client = AttachedClient::attach(&room, 80, 24);
    ZellijBackend::with_runtime_dir(xdg)
        .ensure_presence_plugin(&rimz::mux::PresencePluginOptions {
            session_name: name.clone(),
            workspace_id: workspace_id.clone(),
            wasm,
            rimz_bin: rimz,
            keymap: Default::default(),
            project_root: cwd.path().to_path_buf(),
            session_options: zellij::zellij_session_options(&MultiplexerConfig::default().zellij),
        })
        .expect("load presence plugin for self-close topology");

    wait_for_nonplugin_panes(&room, 2, Duration::from_secs(15));
    if lingering_root {
        let runtime = rimz::RuntimePaths::under(workspace_id.clone(), xdg).expect("runtime paths");
        let root_pid = poll_until(
            Duration::from_secs(15),
            || {
                std::fs::read_to_string(xdg.join("sibling-pid"))
                    .map_err(|err| err.to_string())
                    .and_then(|pid| pid.parse::<u32>().map_err(|err| err.to_string()))
            },
            |_| true,
            "sibling signal handlers installed",
        );
        let frame = poll_until(
            Duration::from_secs(15),
            || {
                std::fs::read(runtime.pane_frame_path())
                    .map_err(|err| err.to_string())
                    .and_then(|bytes| {
                        serde_json::from_slice::<rimz::sidebar::frame::PaneFrame>(&bytes)
                            .map_err(|err| err.to_string())
                    })
            },
            |frame| {
                frame
                    .tabs
                    .iter()
                    .flat_map(|tab| &tab.panes)
                    .any(|pane| pane.current.pid == Some(root_pid))
            },
            "producer observes the lingering sibling root",
        );
        let sibling = frame
            .tabs
            .iter()
            .flat_map(|tab| &tab.panes)
            .find(|pane| pane.current.pid == Some(root_pid))
            .expect("observed sibling")
            .pane_id
            .clone();
        let closed_at = std::time::Instant::now();
        ZellijBackend::with_runtime_dir(xdg)
            .close_pane(&name, &sibling)
            .expect("close sibling pane");
        assert_eq!(
            rimz::proc::process_liveness(root_pid, None),
            rimz::proc::ProcessLiveness::Live,
            "closed pane root must linger"
        );
        wait_for_no_serve_processes(&name, Duration::from_secs(15));
        wait_for_nonplugin_panes(&room, 0, Duration::from_secs(15));
        assert!(
            closed_at.elapsed() < Duration::from_secs(15),
            "self-close must not wait for the 30s carry TTL"
        );
        assert_eq!(
            rimz::proc::process_liveness(root_pid, None),
            rimz::proc::ProcessLiveness::Live,
            "root must outlive self-close"
        );
        let _ = nix::sys::signal::kill(
            nix::unistd::Pid::from_raw(root_pid as i32),
            nix::sys::signal::Signal::SIGKILL,
        );
        let state = rimz::StatePaths::under(workspace_id.clone(), xdg).expect("state paths");
        let diag = rimz::diag::DiagSink::under(state.root, workspace_id.clone(), &name, None);
        let records = std::fs::read_to_string(diag.log_path().expect("diagnostic path"))
            .expect("self-close diagnostics");
        let events = records
            .lines()
            .map(|line| {
                serde_json::from_str::<rimz::diag::record::DiagEnvelope>(line)
                    .expect("diagnostic record")
                    .event
            })
            .collect::<Vec<_>>();
        assert!(events.iter().any(|event| matches!(event,
            rimz::diag::record::DiagEvent::PaneCarryRefuted { carried, .. } if carried.contains(&sibling)
        )), "missing sibling carry refutation: {records}");
        assert!(
            !events.iter().any(|event| matches!(
                event,
                rimz::diag::record::DiagEvent::CarryForwardExpired { .. }
            )),
            "carry must not expire: {records}"
        );
    }
    wait_for_no_serve_processes(&name, Duration::from_secs(15));
    wait_for_nonplugin_panes(&room, 0, Duration::from_secs(20));

    let heartbeat_dir = rimz::RuntimePaths::under(workspace_id, xdg)
        .expect("runtime paths")
        .heartbeat_dir;
    wait_for_no_sidebar_heartbeat(&heartbeat_dir, Duration::from_secs(15));
}

#[test]
fn sidebar_self_closes_when_plugin_roster_omits_its_pane() {
    with_stale_roster_room("staleclose", 3, |room, name, workspace_id| {
        wait_for_no_serve_processes(name, Duration::from_secs(15));
        wait_for_nonplugin_panes(room, 0, Duration::from_secs(20));
        wait_for_no_sidebar_heartbeat(
            &rimz::RuntimePaths::under(workspace_id.clone(), room.path())
                .expect("runtime paths")
                .heartbeat_dir,
            Duration::from_secs(15),
        );
    });
}

#[test]
fn sidebar_keeps_open_with_stale_roster_while_a_sibling_lives() {
    with_stale_roster_room("stalekeep", 60, |room, name, _| {
        std::thread::sleep(Duration::from_secs(8));

        assert!(
            serve_processes_for(name).expect("scan sidebar serve processes") > 0,
            "sidebar serve process should remain while its sibling lives",
        );
        assert_eq!(
            session_nonplugin_count(room).expect("list non-plugin panes"),
            2,
            "sidebar and live sibling should both remain",
        );
    });
}

#[test]
fn split_pane_close_on_exit_removes_a_failed_command() {
    require_zellij!();

    let room = LiveZellijSession::new("paneclose");
    let _client = AttachedClient::create_and_attach(&room, 80, 24);
    let xdg = room.path();
    let target = wait_for_pane_count(xdg, room.name(), 1)[0].pane_id.clone();
    let marker_dir = TempDir::new().expect("marker tempdir");
    let marker = marker_dir.path().join("started");

    ZellijBackend::with_runtime_dir(xdg)
        .split_pane(SplitPaneOptions {
            target: SplitTarget::SessionPane {
                session_name: room.name().to_owned(),
                pane_id: target,
            },
            command: Some(vec![
                "sh".to_owned(),
                "-c".to_owned(),
                "printf started > \"$1\"; exit 7".to_owned(),
                "rimz-close-on-exit".to_owned(),
                marker.to_string_lossy().into_owned(),
            ]),
            title: Some("rimz-close-on-exit".into()),
            close_on_exit: true,
            focus: false,
            ..Default::default()
        })
        .expect("split self-closing pane");

    poll_until(
        Duration::from_secs(10),
        || Ok::<_, String>(marker.exists()),
        |exists| *exists,
        "self-closing command start",
    );
    poll_until(
        Duration::from_secs(10),
        || {
            list_panes(xdg, room.name())
                .map(|snapshot| snapshot.panes.iter().filter(|pane| !pane.is_plugin).count())
        },
        |count| *count == 1,
        "failed split pane removal",
    );
}

fn wait_for_no_sidebar_heartbeat(dir: &Path, timeout: Duration) {
    poll_until(
        timeout,
        || match std::fs::read_dir(dir) {
            Ok(entries) => Ok(entries
                .filter_map(Result::ok)
                .filter_map(|entry| entry.file_name().into_string().ok())
                .filter(|name| name.starts_with("sidebar.") && name.ends_with(".json"))
                .collect::<Vec<_>>()),
            Err(err) if err.kind() == std::io::ErrorKind::NotFound => Ok(Vec::new()),
            Err(err) => Err(format!("read {}: {err}", dir.display())),
        },
        Vec::is_empty,
        "sidebar heartbeat removal",
    );
}

fn self_close_layout(
    session: &str,
    rimz: &Path,
    xdg: &Path,
    workspace_id: &WorkspaceId,
    lingering_root: bool,
) -> String {
    let q = |s: String| serde_json::to_string(&s).expect("kdl escape");
    let serve = sidebar_serve_command_with_tick(session, rimz, xdg, workspace_id, 2);
    let sibling = if lingering_root {
        let marker = xdg.join("sibling-pid");
        let marker = shlex::try_quote(marker.to_str().expect("marker path"))
            .expect("quote marker")
            .into_owned();
        format!("trap '' HUP TERM; printf '%s' \"$$\" > {marker}; exec sleep 60")
    } else {
        "exec sleep 6".to_owned()
    };
    format!(
        r#"layout {{
    default_tab_template split_direction="vertical" {{
        pane size="30%" name="rimz-sidebar" {{
            command "sh"
            args "-c" {serve}
            close_on_exit true
        }}
        children
    }}
        tab name="rimz" {{
        pane focus=true {{
            command "sh"
            args "-c" {sibling}
            close_on_exit true
        }}
    }}
}}
"#,
        serve = q(serve),
        sibling = q(sibling),
    )
}

fn with_stale_roster_room(
    prefix: &str,
    sibling_seconds: u64,
    check: impl FnOnce(&LiveZellijSession, &str, &WorkspaceId),
) {
    require_zellij!();

    let rimz = crate::common::cargo_bin("rimz", env!("CARGO_BIN_EXE_rimz"));
    if !rimz.exists() {
        crate::common::skip("rimz binary not built");
        return;
    }

    let room = LiveZellijSession::new(prefix);
    let name = room.name().to_owned();
    let cwd = TempDir::new().expect("cwd tempdir");
    let xdg = room.path();
    let workspace_id =
        WorkspaceId::from_project_root(&cwd.path().canonicalize().expect("canonical cwd"));
    record_known_workspace_session(xdg, &workspace_id, cwd.path(), &name);
    let start_marker = xdg.join("start-sidebar");
    let layout = stale_roster_layout(
        &name,
        &rimz,
        xdg,
        &workspace_id,
        &start_marker,
        sibling_seconds,
    );
    let layout_path = cwd.path().join("layout.kdl");
    std::fs::write(&layout_path, layout).expect("write layout");

    let created = room
        .command()
        .args(["attach", "--create-background", &name, "options"])
        .arg("--default-cwd")
        .arg(cwd.path())
        .arg("--default-layout")
        .arg(&layout_path)
        .bounded_status()
        .expect("create background session");
    assert!(created.success(), "create-background failed for {name}");
    room.wait_until_ready();

    let _client = AttachedClient::attach(&room, 80, 24);
    wait_for_nonplugin_panes(&room, 2, Duration::from_secs(15));
    let mut stale_roster = PaneSnapshot::expect(xdg, &name);
    let sidebar = stale_roster.sidebar().expect("sidebar pane").id;
    stale_roster.panes.retain(|pane| pane.id != sidebar);
    let _keepalive = stale_topology_keepalive(xdg, &workspace_id, &name, stale_roster);

    std::fs::write(&start_marker, []).expect("release sidebar and sibling");
    let runtime = rimz::RuntimePaths::under(workspace_id.clone(), xdg).expect("runtime paths");
    poll_until(
        Duration::from_secs(15),
        || {
            Ok::<_, String>(
                rimz::sidebar::live_sidebars(&runtime)
                    .into_iter()
                    .map(|sidebar| sidebar.heartbeat)
                    .collect::<Vec<_>>(),
            )
        },
        |heartbeats| {
            heartbeats
                .iter()
                .any(|heartbeat| heartbeat.session_name == name)
        },
        "attached sidebar heartbeat",
    );
    check(&room, &name, &workspace_id);
}

fn stale_roster_layout(
    session: &str,
    rimz: &Path,
    xdg: &Path,
    workspace_id: &WorkspaceId,
    start_marker: &Path,
    sibling_seconds: u64,
) -> String {
    let q = |s: String| serde_json::to_string(&s).expect("kdl escape");
    let marker = start_marker.display().to_string();
    let marker = shlex::try_quote(&marker).expect("shell quote marker");
    let wait = format!("while [ ! -f {marker} ]; do sleep 0.05; done; ");
    let serve = format!(
        "{wait}{}",
        sidebar_serve_command_with_tick(session, rimz, xdg, workspace_id, 2)
    );
    let sibling = format!("{wait}exec sleep {sibling_seconds}");
    format!(
        r#"layout {{
    default_tab_template split_direction="vertical" {{
        pane size="30%" name="rimz-sidebar" {{
            command "sh"
            args "-c" {serve}
            close_on_exit true
        }}
        children
    }}
    tab name="rimz" {{
        pane focus=true {{
            command "sh"
            args "-c" {sibling}
            close_on_exit true
        }}
    }}
}}
"#,
        serve = q(serve),
        sibling = q(sibling),
    )
}

fn sidebar_serve_command_with_tick(
    session: &str,
    rimz: &Path,
    xdg: &Path,
    workspace_id: &WorkspaceId,
    tick_seconds: u64,
) -> String {
    format!(
        "HOME={xdg} RIMZ_HOME={xdg} XDG_CONFIG_HOME={xdg} XDG_STATE_HOME={xdg} XDG_RUNTIME_DIR={xdg} \
         RIMZ_BIN={rimz} \
         exec {rimz} sidebar serve --mux zellij --workspace-id {workspace_id} \
         --session-name {session} --tick-seconds {tick_seconds}",
        xdg = xdg.display(),
        rimz = rimz.display(),
    )
}

fn session_nonplugin_count(session: &LiveZellijSession) -> Result<usize, String> {
    let name = session.name();
    let output = session
        .command()
        .args(["--session", name, "action", "list-panes", "-j", "-a"])
        .bounded_output()
        .map_err(|err| format!("list panes for {name}: {err}"))?;
    if !output.status.success() {
        let stderr = String::from_utf8_lossy(&output.stderr);
        if stderr.contains("There is no active session") {
            return Ok(0);
        }
        return Err(format!(
            "list panes for {name} exited {}: {}",
            output.status, stderr,
        ));
    }
    let panes: serde_json::Value = serde_json::from_slice(&output.stdout)
        .map_err(|err| format!("parse panes for {name}: {err}"))?;
    let panes = panes
        .as_array()
        .ok_or_else(|| format!("pane listing for {name} was not an array"))?;
    Ok(panes
        .iter()
        .filter(|pane| {
            pane.get("is_plugin").and_then(|b| b.as_bool()) == Some(false)
                && pane.get("is_suppressed").and_then(|b| b.as_bool()) != Some(true)
        })
        .count())
}

fn wait_for_nonplugin_panes(session: &LiveZellijSession, target: usize, timeout: Duration) {
    poll_until(
        timeout,
        || session_nonplugin_count(session),
        |count| *count == target,
        &format!("{target} non-plugin panes in {}", session.name()),
    );
}
