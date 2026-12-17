use std::collections::BTreeSet;
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use rimz::config::MultiplexerConfig;
use rimz::ids::{MuxName, PaneId, WorkspaceId};
use rimz::mux::{LayoutPanes, MuxBackend, PaneCmd, TabOptions, ZellijBackend, zellij};
use tempfile::TempDir;

use crate::common::{CommandTimeoutExt, ScrubSessionEnvExt, ZellijNamespace};

use super::support::*;

#[test]
fn detached_writer_hands_off_focus_and_new_panes() {
    assert_detached_writer_handoff(false);
}

#[test]
fn reused_client_writer_hands_off_focus_and_new_panes() {
    require_zellij!();
    if zellij::capabilities().is_ok_and(|caps| {
        caps.parsed_version
            .is_some_and(|version| version >= (0, 46, 0))
    }) {
        crate::common::skip(
            "zellij 0.46+ retires client ids and unloads detached clients' plugin copies",
        );
        return;
    }
    assert_detached_writer_handoff(true);
}

fn assert_detached_writer_handoff(reuse_client: bool) {
    require_zellij!();
    let room = LiveZellijSession::new("writer-handoff");
    // Copy the wasm so every run can remove it before writer detach and prove
    // recovery revives already-loaded copies by pipe name alone.
    let wasm = room.path().join("presence.wasm");
    std::fs::copy(presence_wasm_artifact(), &wasm).unwrap();
    seed_presence_permissions(room.path(), &wasm);
    let cwd = TempDir::new().unwrap();
    let binary = crate::common::cargo_bin("rimz", env!("CARGO_BIN_EXE_rimz"));
    let mut opts = sidebar_opts(room.name(), cwd.path(), binary, 160);
    opts.workspace_id = WorkspaceId::from_project_root(cwd.path());
    opts.extra_env.insert(
        "RIMZ_PRESENCE_PLUGIN".to_owned(),
        wasm.display().to_string(),
    );
    publish_room_bin(room.path(), &opts);
    opts.runtime = rimz::RuntimePaths::under(opts.workspace_id.clone(), room.path()).unwrap();
    room.backend().open_sidebar(&opts, &[]).unwrap();
    wait_for_pane_count(room.path(), room.name(), 2);
    let first = AttachedClient::attach(&room, 160, 45);
    let state = rimz::StatePaths::for_project_root_under(cwd.path(), room.path()).unwrap();
    // Load this identity with only the first human attached, so the second
    // client cannot inherit an older instance retained during session birth.
    room.backend()
        .converge_presence_plugin_for(&rimz::mux::PresencePluginOptions {
            session_name: room.name().to_owned(),
            workspace_id: opts.workspace_id.clone(),
            wasm: wasm.clone(),
            rimz_bin: state.room_bin.clone(),
            keymap: Default::default(),
            project_root: room.path().to_path_buf(),
            session_options: zellij::zellij_session_options(&opts.config.zellij),
        })
        .unwrap();
    let initial = poll_until(
        SPAWN_TIMEOUT,
        || {
            Ok(rimz::mux::zellij::pane_topology::read_pane_topology_cache(
                &opts.runtime,
                room.name(),
            )
            .and_then(|cache| cache.writer))
        },
        Option::is_some,
        "first client's topology writer",
    )
    .unwrap();
    let diag = rimz::diag::DiagSink::under(
        state.root.clone(),
        state.workspace_id.clone(),
        room.name(),
        None,
    );
    let first_id = first.view().clients[0].client_id.clone();
    let second = AttachedClient::attach_beside(&room, 160, 45, 1);
    let second_loaded_at = poll_until(
        SPAWN_TIMEOUT,
        || {
            let records = std::fs::read_to_string(diag.log_path().unwrap()).unwrap_or_default();
            Ok(records.lines().find_map(|line| {
                match serde_json::from_str::<rimz::diag::record::DiagEnvelope>(line)
                    .ok()?
                    .event
                {
                    rimz::diag::record::DiagEvent::TopologyWriterChanged {
                        prior_loaded_at_ms,
                        loaded_at_ms,
                        ..
                    } if prior_loaded_at_ms == initial.loaded_at_ms
                        && loaded_at_ms > initial.loaded_at_ms =>
                    {
                        Some(loaded_at_ms)
                    }
                    _ => None,
                }
            }))
        },
        Option::is_some,
        "second client's newer plugin becomes the topology writer",
    )
    .unwrap();
    // In the reuse case `first` becomes a third client that takes the first
    // client's id and its older retained plugin copy.
    let mut first = if reuse_client {
        let second_id = second
            .view()
            .clients
            .into_iter()
            .find(|client| client.client_id != first_id)
            .unwrap()
            .client_id;
        drop(first);
        poll_until(
            SPAWN_TIMEOUT,
            || Ok(second.view()),
            |view| view.clients.len() == 1 && view.clients[0].client_id == second_id,
            "only the writer remains before reusing the older copy's client id",
        );
        let deadline = Instant::now() + SPAWN_TIMEOUT;
        loop {
            let client = AttachedClient::attach_beside(&room, 160, 45, 1);
            let view = client.view();
            if view
                .clients
                .iter()
                .any(|client| client.client_id == first_id)
            {
                break client;
            }
            assert!(
                Instant::now() < deadline,
                "new client must reuse {first_id:?} before the writer detaches: {view:?}"
            );
            drop(client);
            poll_until(
                deadline.saturating_duration_since(Instant::now()),
                || Ok(second.view()),
                |view| view.clients.len() == 1,
                "transient CLI clients release the older copy's id before another attach",
            );
        }
    } else {
        first
    };
    // Recovery revives the loaded copies by pipe name alone. Removing the wasm
    // pins that a host which cannot locate the artifact still recovers.
    std::fs::remove_file(wasm).unwrap();
    poll_until(
        SPAWN_TIMEOUT,
        || {
            Ok(rimz::mux::zellij::pane_topology::read_pane_topology_cache(
                &opts.runtime,
                room.name(),
            )
            .and_then(|cache| cache.writer))
        },
        |writer| {
            writer
                .as_ref()
                .is_some_and(|writer| writer.loaded_at_ms == second_loaded_at)
        },
        "the second client's copy still writes when its client detaches",
    );
    drop(second);
    let remaining = poll_until(
        SPAWN_TIMEOUT,
        || Ok(first.view()),
        |view| view.clients.len() == 1,
        "only the non-writer client remains attached",
    );
    let client_id = remaining.clients[0].client_id.clone();
    let before = PaneSnapshot::expect(room.path(), room.name());
    let deadline = Instant::now() + Duration::from_secs(20);
    // The room is born locked: Ctrl g takes this native-style client to Zellij's normal
    // mode, where its stock keys live.
    first.send(b"\x07");
    first.press_alt('n');
    let native = poll_until(
        deadline.saturating_duration_since(Instant::now()),
        || Ok(PaneSnapshot::expect(room.path(), room.name()).panes),
        |panes| {
            panes.iter().any(|pane| {
                pane.is_live_terminal()
                    && !before
                        .panes
                        .iter()
                        .any(|old| !old.is_plugin && old.id == pane.id)
            })
        },
        "Alt+n creates a native pane after the writer's client detaches",
    );
    let added_native = native
        .iter()
        .find(|pane| {
            pane.is_live_terminal()
                && !before
                    .panes
                    .iter()
                    .any(|old| !old.is_plugin && old.id == pane.id)
        })
        .unwrap();
    let added = added_native.pane_ref(room.name()).pane_id;
    let focus_key = if added_native.pane_x == 0 { 'l' } else { 'h' };
    poll_until(
        deadline.saturating_duration_since(Instant::now()),
        || {
            std::fs::read(opts.runtime.pane_frame_path())
                .map_err(|error| error.to_string())
                .and_then(|bytes| {
                    serde_json::from_slice::<rimz::sidebar::frame::PaneFrame>(&bytes)
                        .map_err(|error| error.to_string())
                })
        },
        |frame| {
            frame
                .to_pane_refs()
                .iter()
                .any(|pane| pane.pane_id == added)
                && frame
                    .client_views
                    .iter()
                    .any(|view| view.client_id == client_id && view.pane_id == added)
        },
        &format!("host frame includes new pane {added} after the writer's client detaches"),
    );

    let deadline = Instant::now() + Duration::from_secs(20);
    first.press_alt(focus_key);
    let moved = poll_until(
        deadline.saturating_duration_since(Instant::now()),
        || Ok(first.view()),
        |view| {
            view.clients
                .iter()
                .any(|view| view.client_id == client_id && view.pane_id != added)
        },
        &format!("Alt+{focus_key} moves the remaining client away from the new pane"),
    );
    let target = &moved
        .clients
        .iter()
        .find(|view| view.client_id == client_id)
        .unwrap()
        .pane_id;
    poll_until(
        deadline.saturating_duration_since(Instant::now()),
        || {
            std::fs::read(opts.runtime.pane_frame_path())
                .map_err(|error| error.to_string())
                .and_then(|bytes| {
                    serde_json::from_slice::<rimz::sidebar::frame::PaneFrame>(&bytes)
                        .map_err(|error| error.to_string())
                })
        },
        |frame| {
            frame
                .client_views
                .iter()
                .any(|view| view.client_id == client_id && &view.pane_id == target)
        },
        &format!(
            "host frame follows remaining client to {target} after native Alt+{focus_key} confirmation"
        ),
    );
}

#[test]
fn live_work_boundary_resize_is_audited() {
    require_zellij!();

    const VIEW_COLS: u16 = 213;
    let room = LiveZellijSession::new("boundary-audit");
    let xdg = room.path();
    let name = room.name().to_owned();
    let cwd = TempDir::new().expect("cwd tempdir");
    let (_stub_dir, stub) = sidebar_stub_alive_for(600);
    let sidebar = sidebar_opts(&name, cwd.path(), stub, VIEW_COLS);
    let backend = ZellijBackend::with_runtime_dir(xdg);
    publish_room_bin(xdg, &sidebar);
    backend.open_sidebar(&sidebar, &[]).expect("open sidebar");
    wait_for_pane_count(xdg, &name, 2);
    let _client = AttachedClient::attach(&room, VIEW_COLS, 60);
    backend
        .open_tab(&TabOptions {
            env: Default::default(),
            title: "audit".to_owned(),
            panes: LayoutPanes {
                columns: vec![
                    tiled_column(vec![PaneCmd {
                        argv: vec!["sleep".to_owned(), "600".to_owned()],
                        name: Some("architect".into()),
                    }]),
                    tiled_column(vec![PaneCmd {
                        argv: vec!["sleep".to_owned(), "600".to_owned()],
                        name: Some("work".into()),
                    }]),
                ],
                focused_pane: 0,
            },
            focus: true,
            after: None,
            sidebar: sidebar.clone(),
        })
        .expect("open audit tab");
    let before = wait_for_named_work_pane_count(xdg, &name, "audit", 2);
    let state = rimz::StatePaths::under(sidebar.workspace_id.clone(), xdg).expect("state paths");
    let runtime =
        rimz::RuntimePaths::under(sidebar.workspace_id.clone(), xdg).expect("runtime paths");
    state.ensure_dirs().expect("state dirs");
    runtime.ensure_dirs().expect("runtime dirs");
    let mut baseline = topology_cache_from_list_panes(xdg, &name);
    let writer = rimz::mux::zellij::pane_topology::read_pane_topology_cache(&runtime, &name)
        .and_then(|cache| cache.writer);
    baseline.writer = writer.clone();
    rimz::sidebar::presence::ingest_zellij_wake(
        &state,
        &runtime,
        &rimz::sidebar::presence::ZellijWake {
            reason: rimz::sidebar::presence::ZellijWakeReason::Alive,
            session_name: Some(name.clone()),
            pane_id: None,
            active_tab: None,
            focus_generation: None,
            focus_clients: Vec::new(),
            topology: Some(baseline),
            telemetry: None,
        },
    )
    .expect("ingest baseline topology");

    let target = format!("terminal_{}", before[0].id);
    let output = ZellijNamespace::command_at(xdg)
        .args([
            "--session",
            &name,
            "action",
            "resize",
            "decrease",
            "right",
            "--pane-id",
            &target,
        ])
        .bounded_output()
        .expect("resize work boundary");
    assert!(
        output.status.success(),
        "resize work boundary failed: {}",
        String::from_utf8_lossy(&output.stderr),
    );
    wait_for_named_work_pane_state(xdg, &name, "audit", 2, |after| after != &before);
    let mut incoming = topology_cache_from_list_panes(xdg, &name);
    incoming.writer = writer;
    rimz::sidebar::presence::ingest_zellij_wake(
        &state,
        &runtime,
        &rimz::sidebar::presence::ZellijWake {
            reason: rimz::sidebar::presence::ZellijWakeReason::Alive,
            session_name: Some(name.clone()),
            pane_id: None,
            active_tab: None,
            focus_generation: None,
            focus_clients: Vec::new(),
            topology: Some(incoming),
            telemetry: None,
        },
    )
    .expect("ingest moved topology");

    let diag =
        rimz::diag::DiagSink::under(state.root.clone(), state.workspace_id.clone(), &name, None);
    let records = std::fs::read_to_string(diag.log_path().expect("diagnostic path"))
        .expect("boundary diagnostic");
    let moves = records
        .lines()
        .filter_map(|line| serde_json::from_str::<rimz::diag::record::DiagEnvelope>(line).ok())
        .filter(|record| {
            matches!(
                record.event,
                rimz::diag::record::DiagEvent::WorkPaneBoundaryMoved { .. }
            )
        })
        .count();
    assert_eq!(moves, 1, "expected one boundary audit record: {records}");
}

/// The vendored presence-plugin wasm, the file `build.rs` embeds into the
/// `rimz` binary under test. It is tracked, so the live plugin tests never
/// self-skip for a missing artifact; a contributor iterating on the plugin
/// runs `cargo xtask plugin-refresh` to move it.
pub(in crate::backend::zellij) fn presence_wasm_artifact() -> PathBuf {
    // Canonical, because the permission grant the test seeds is keyed on the
    // exact path string Zellij sees.
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("presence/rimz-presence-zellij.wasm")
        .canonicalize()
        .expect("vendored presence wasm is tracked")
}

pub(in crate::backend::zellij) fn seed_presence_permissions(xdg: &Path, wasm: &Path) {
    let cache_dir = xdg.join("zellij");
    std::fs::create_dir_all(&cache_dir).expect("zellij cache dir");
    std::fs::write(
        cache_dir.join("permissions.kdl"),
        format!(
            concat!(
                "\"{}\" {{\n    ReadApplicationState\n    RunCommands\n",
                "    Reconfigure\n    ChangeApplicationState\n    InterceptInput\n",
                "    RunActionsAsUser\n}}\n",
            ),
            wasm.display(),
        ),
    )
    .expect("seed permission grant");
}

fn write_poke_shim(dir: &Path, log: &Path, real_rimz: &Path, focus_exec_log: &Path) -> PathBuf {
    let rimz_shim = dir.join("rimz-poke-shim");
    std::fs::write(
        &rimz_shim,
        format!(
            "#!/bin/sh\n\
             printf '%s\\n' \"$*\" >> {log}\n\
             is_sidebar() {{\n\
               keymap_test_verb=$1; shift\n\
               while [ \"$#\" -ge 2 ]; do\n\
                 case \"$1\" in --mux|--root) shift 2 ;; *) break ;; esac\n\
               done\n\
               [ \"${{1:-}}\" = sidebar ] && [ \"${{2:-}}\" = \"$keymap_test_verb\" ]\n\
             }}\n\
             is_tab() {{\n\
               while [ \"$#\" -ge 2 ]; do\n\
                 case \"$1\" in --mux|--root) shift 2 ;; *) break ;; esac\n\
               done\n\
               [ \"${{1:-}}\" = tab ]\n\
             }}\n\
             if is_sidebar focus \"$@\"; then\n\
               {real_rimz} \"$@\" >> {focus_exec_log} 2>&1\n\
               printf 'exit=%s\\n' \"$?\" >> {focus_exec_log}\n\
             elif is_sidebar serve \"$@\"; then\n\
               exec {real_rimz} \"$@\" 2>> {focus_exec_log}\n\
             elif [ \"${{1:-}}\" = palette ] || is_tab \"$@\"; then\n\
               :\n\
             else\n\
               {real_rimz} \"$@\" >/dev/null 2>> {focus_exec_log}\n\
             fi\n",
            log = sh_quote(&log.display().to_string()),
            real_rimz = sh_quote(&real_rimz.display().to_string()),
            focus_exec_log = sh_quote(&focus_exec_log.display().to_string()),
        ),
    )
    .expect("write poke shim");
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let mut perms = std::fs::metadata(&rimz_shim)
            .expect("metadata")
            .permissions();
        perms.set_mode(0o755);
        std::fs::set_permissions(&rimz_shim, perms).expect("chmod");
    }
    rimz_shim
}

pub(in crate::backend::zellij) fn sh_quote(value: &str) -> String {
    format!("'{}'", value.replace('\'', "'\\''"))
}

/// Poll `log` until it holds at least `at_least` lines (or panic at the
/// deadline). The presence plugin pokes through Zellij's `run_command`, so
/// arrival is asynchronous to the load verb returning.
fn wait_for_poke_lines(log: &Path, at_least: usize) -> Vec<String> {
    let deadline = Instant::now() + SPAWN_TIMEOUT;
    loop {
        let lines = poke_lines(log);
        if lines.len() >= at_least {
            return lines;
        }
        if Instant::now() > deadline {
            panic!(
                "expected {at_least}+ poke lines in {}; got {lines:?}",
                log.display()
            );
        }
        std::thread::sleep(Duration::from_millis(50));
    }
}

fn poke_lines(log: &Path) -> Vec<String> {
    std::fs::read_to_string(log)
        .map(|s| s.lines().map(str::to_owned).collect())
        .unwrap_or_default()
}

fn wait_for_focus_exec_log(log: &Path) -> String {
    let deadline = Instant::now() + SPAWN_TIMEOUT;
    loop {
        let contents = std::fs::read_to_string(log).unwrap_or_default();
        if contents.lines().any(|line| line.starts_with("exit=")) {
            return contents;
        }
        if Instant::now() > deadline {
            panic!(
                "expected focus exec result in {}; got {contents:?}",
                log.display()
            );
        }
        std::thread::sleep(Duration::from_millis(50));
    }
}

fn logged_arg<'a>(line: &'a str, flag: &str) -> Option<&'a str> {
    let mut args = line.split_whitespace();
    while let Some(arg) = args.next() {
        if arg == flag {
            return args.next();
        }
    }
    None
}

fn logged_command_is(line: &str, command: &str) -> bool {
    let mut args = line.split_whitespace().peekable();
    while matches!(args.peek().copied(), Some("--mux" | "--root")) {
        args.next();
        args.next();
    }
    command
        .split_whitespace()
        .all(|word| args.next() == Some(word))
}

fn focus_action_count(log: &Path) -> usize {
    std::fs::read_to_string(log)
        .map(|contents| {
            contents
                .lines()
                .filter(|line| {
                    line.contains("action focus-pane-id")
                        || line.contains("pipe --name rimz:focus_pane")
                })
                .count()
        })
        .unwrap_or_default()
}

fn is_presence_plugin_pane(pane: &ListedPane) -> bool {
    pane.is_plugin
        && pane
            .title
            .as_deref()
            .is_some_and(|title| title.contains("rimz-presence-zellij"))
}

fn presence_plugin_panes(xdg: &Path, session: &str) -> Result<Vec<ListedPane>, String> {
    list_panes(xdg, session).map(|snapshot| {
        snapshot
            .panes
            .into_iter()
            .filter(is_presence_plugin_pane)
            .collect()
    })
}

#[test]
fn birth_keeps_presence_suppressed_across_attach_floating_toggle_and_reentry() {
    require_zellij!();
    let Some(version) = zellij::capabilities()
        .ok()
        .and_then(|caps| caps.parsed_version)
        .filter(|version| *version >= zellij::MIN_ZELLIJ_VERSION)
    else {
        crate::common::skip("zellij below the presence-plugin floor");
        return;
    };
    let client_scoped_plugins = version >= (0, 46, 0);
    let (link_config, expected_link_title) = if client_scoped_plugins {
        (
            "show_startup_tips false\nshow_release_notes false\nload_plugins {\n    \"zellij:bars\" { role \"link\"; }\n}\n",
            "zellij:bars",
        )
    } else {
        (
            "show_startup_tips false\nshow_release_notes false\nload_plugins { zellij:link; }\n",
            "zellij:link",
        )
    };
    let room = LiveZellijSession::new("background-birth");
    let config = room.path().join(".config/zellij/config.kdl");
    std::fs::write(&config, link_config).unwrap();
    let cwd = TempDir::new().unwrap();
    let (_stub_dir, stub) = sidebar_stub_alive_for(600);
    let poke_log = room.path().join("birth-pokes.log");
    std::fs::write(&stub, format!(
        "#!/bin/sh\nprintf '%s\\n' \"$*\" >> {}\nif [ \"${{1:-}}\" = sidebar ] && [ \"${{2:-}}\" = serve ]; then exec sleep 600; fi\n",
        sh_quote(&poke_log.display().to_string()),
    )).unwrap();
    let mut sidebar = sidebar_opts(room.name(), cwd.path(), stub, 120);
    sidebar.extra_env.insert(
        "ZELLIJ_CONFIG_FILE".to_owned(),
        config.display().to_string(),
    );
    publish_room_bin(room.path(), &sidebar);
    let backend = ZellijBackend::with_runtime_dir(room.path());
    assert!(!room.path().join("zellij/permissions.kdl").exists());
    backend
        .open_sidebar(&sidebar, &[])
        .expect("birth seeds its own grant");
    let machine = rimz::config::MachineConfig::load_lenient();
    // The test runner's machine config is the default; match birth's identity.
    assert_eq!(machine.sidebar, rimz::config::SidebarConfig::default());
    let state = rimz::StatePaths::under(sidebar.workspace_id.clone(), room.path()).unwrap();
    let reentry_opts = rimz::mux::PresencePluginOptions {
        session_name: room.name().to_owned(),
        workspace_id: sidebar.workspace_id.clone(),
        wasm: zellij::presence_plugin_path().unwrap(),
        rimz_bin: state.room_bin,
        keymap: machine.room_keymap(),
        project_root: sidebar.project_root.clone(),
        session_options: zellij::zellij_session_options(&sidebar.config.zellij),
    };
    let has_expected_link = |panes: &[ListedPane]| {
        panes.iter().any(|pane| {
            pane.is_plugin
                && pane
                    .title
                    .as_deref()
                    .is_some_and(|title| title.ends_with(expected_link_title))
        })
    };
    let assert_background = || {
        let presence = presence_plugin_panes(room.path(), room.name()).unwrap();
        assert_eq!(presence.len(), 1, "{presence:?}");
        assert!(
            presence[0].is_suppressed && !presence[0].is_floating,
            "{presence:?}"
        );
        let panes = list_panes(room.path(), room.name()).unwrap();
        assert!(has_expected_link(&panes.panes), "{panes:?}");
        presence[0].id
    };
    let wait_for_background_plugins = || {
        poll_until(
            SPAWN_TIMEOUT,
            || list_panes(room.path(), room.name()),
            |snapshot| {
                snapshot.panes.iter().any(is_presence_plugin_pane)
                    && has_expected_link(&snapshot.panes)
            },
            "birth background plugins materialize on first attach",
        );
    };
    let (mut client, original_id) = if client_scoped_plugins {
        let before_attach = presence_plugin_panes(room.path(), room.name()).unwrap();
        assert!(
            before_attach.is_empty(),
            "zellij 0.46+ parks background load_plugins until attach: {before_attach:?}"
        );
        let detached_listing = backend
            .list_panes(rimz::mux::PaneListOptions {
                session_name: Some(room.name().to_owned()),
                runtime_paths: None,
                workspace_id: Some(sidebar.workspace_id.clone()),
                min_topology_produced_at_ms: None,
                consistency: rimz::mux::PaneReadConsistency::Cached,
                command_timeout: None,
            })
            .expect("never-attached 0.46+ room still serves cached pane listing");
        assert!(detached_listing.authoritative);
        assert!(!detached_listing.panes.is_empty(), "{detached_listing:?}");
        backend
            .ensure_presence_plugin(&reentry_opts)
            .expect("detached room re-entry skips duplicate pipe");
        let after_detached_reentry = presence_plugin_panes(room.path(), room.name()).unwrap();
        assert!(
            after_detached_reentry.is_empty(),
            "detached re-entry must not spawn a duplicate presence plugin: {after_detached_reentry:?}"
        );
        let client = AttachedClient::attach(&room, 120, 40);
        wait_for_background_plugins();
        let original_id = assert_background();
        (client, original_id)
    } else {
        // On Zellij < 0.46.0, a RemoveClient(1) landing between ApplyLayout(1) and AddPlugin
        // empties active_tab_ids and parks load_plugins AddPlugin until the first real client
        // attaches. Assert suppression when already materialized, then verify both plugins after
        // attach (preserving the pane id when already materialized).
        let before_attach = presence_plugin_panes(room.path(), room.name()).unwrap();
        assert!(before_attach.len() <= 1, "{before_attach:?}");
        let pre_attach_id = before_attach.first().map(|pane| {
            assert!(pane.is_suppressed && !pane.is_floating, "{before_attach:?}");
            pane.id
        });
        let client = AttachedClient::attach(&room, 120, 40);
        wait_for_background_plugins();
        let original_id = assert_background();
        if let Some(pre_id) = pre_attach_id {
            assert_eq!(original_id, pre_id);
        }
        (client, original_id)
    };
    let before: BTreeSet<_> = work_pane_geometry(room.path(), room.name())
        .into_iter()
        .map(|pane| pane.id)
        .collect();
    let different_cwd = TempDir::new().unwrap();
    spawn_sleep_pane(room.path(), room.name(), different_cwd.path());
    let work = work_pane_geometry(room.path(), room.name())
        .into_iter()
        .find(|pane| !before.contains(&pane.id))
        .unwrap();
    let work = PaneId::from_parts(MuxName::Zellij, format!("terminal_{}", work.id));
    client.press_alt_until('l', &work, "different-cwd birth key source");
    for (key, command) in [('p', "sidebar focus"), ('g', "pane zoom")] {
        poll_until(
            SPAWN_TIMEOUT,
            || {
                client.press_alt(key);
                Ok(poke_lines(&poke_log))
            },
            |lines| {
                lines.iter().any(|line| {
                    logged_command_is(line, command)
                        && logged_arg(line, "--session-name") == Some(room.name())
                })
            },
            "birth plugin receives room keys from a different cwd",
        );
    }
    let output = room.action(&["toggle-floating-panes"]);
    assert!(output.status.success(), "{output:?}");
    poll_until(
        SPAWN_TIMEOUT,
        || list_panes(room.path(), room.name()),
        |snapshot| {
            snapshot
                .panes
                .iter()
                .filter(|pane| !pane.is_plugin && pane.is_floating)
                .count()
                == 1
        },
        "one floating terminal, not a presence pane",
    );
    assert_eq!(assert_background(), original_id);
    backend
        .ensure_presence_plugin(&reentry_opts)
        .expect("room re-entry boot");
    assert_eq!(assert_background(), original_id);
}

#[test]
fn background_plugin_defaults_match_installed_zellij() {
    require_zellij!();
    if !zellij::capabilities().is_ok_and(|caps| {
        caps.parsed_version
            .is_some_and(|v| v >= zellij::MIN_ZELLIJ_VERSION)
    }) {
        crate::common::skip("zellij below the presence-plugin floor");
        return;
    }
    let namespace = ZellijNamespace::new();
    let output = namespace
        .command()
        .args(["setup", "--dump-config"])
        .bounded_output()
        .unwrap();
    assert!(output.status.success(), "{output:?}");
    let mut installed =
        zellij::background_plugins_for_test(std::str::from_utf8(&output.stdout).unwrap());
    let mut defaults = zellij::background_plugins_for_test("");
    installed.clear_fmt_recursive();
    defaults.clear_fmt_recursive();
    assert_eq!(
        defaults, installed,
        "RimZ's carried defaults must track Zellij"
    );
}

struct FocusRepairLogs<'a> {
    xdg: &'a Path,
    trace: &'a Path,
    renderer: &'a Path,
    pokes: &'a Path,
    pokes_before: usize,
}

impl FocusRepairLogs<'_> {
    fn dump(&self) -> String {
        let mut host_logs = std::fs::read_dir(self.xdg.join("ws"))
            .into_iter()
            .flatten()
            .filter_map(Result::ok)
            .flat_map(|entry| {
                std::fs::read_dir(entry.path().join("log"))
                    .into_iter()
                    .flatten()
            })
            .filter_map(Result::ok)
            .map(|entry| entry.path())
            .filter(|path| {
                path.file_name()
                    .and_then(|name| name.to_str())
                    .is_some_and(|name| name.starts_with("sidebar-host.") && name.ends_with(".log"))
            })
            .collect::<Vec<_>>();
        host_logs.sort();
        let host_logs = host_logs
            .iter()
            .map(|path| {
                format!(
                    "{}:\n{}",
                    path.display(),
                    std::fs::read_to_string(path).unwrap_or_else(|error| error.to_string()),
                )
            })
            .collect::<Vec<_>>()
            .join("\n");
        let pokes = poke_lines(self.pokes)
            .into_iter()
            .skip(self.pokes_before)
            .collect::<Vec<_>>();
        format!(
            "trace {}:\n{}\nrenderer/wake stderr {}:\n{}\nhost logs:\n{host_logs}\nfocus repairs: {:#?}; pokes since switch: {pokes:?}",
            self.trace.display(),
            std::fs::read_to_string(self.trace).unwrap_or_else(|error| error.to_string()),
            self.renderer.display(),
            std::fs::read_to_string(self.renderer).unwrap_or_else(|error| error.to_string()),
            rimz::diag::focus_repair::recent(&self.xdg.join("logs")),
        )
    }

    /// What a missing tab sidebar leaves behind: `close_on_exit` removes its
    /// pane, so the listing, the supervisor's stderr, its spawn pokes, and its
    /// diagnostic records are the only trace of why it went.
    fn missing_sidebar_dump(&self, session: &str, tab_name: &str, tab_id: u64) -> String {
        // Every tab, not only the target: a renamed tab hides a live sidebar
        // from the name match.
        let panes = list_panes(self.xdg, session).map(|snapshot| {
            snapshot
                .panes
                .into_iter()
                .filter(|pane| !pane.is_plugin)
                .map(|pane| {
                    format!(
                        "id={} tab={}:{:?} title={:?} held={} exited={} command={:?}",
                        pane.id,
                        pane.tab_id,
                        pane.tab_name,
                        pane.title,
                        pane.is_held,
                        pane.exited,
                        pane.terminal_command,
                    )
                })
                .collect::<Vec<_>>()
                .join("\n")
        });
        let mut diag_logs = Vec::new();
        let mut dirs = vec![self.xdg.join("ws")];
        while let Some(dir) = dirs.pop() {
            for path in std::fs::read_dir(dir)
                .into_iter()
                .flatten()
                .filter_map(Result::ok)
                .map(|entry| entry.path())
            {
                if path.is_dir() {
                    dirs.push(path);
                } else if path
                    .file_name()
                    .and_then(|name| name.to_str())
                    .is_some_and(|name| name.starts_with("diag.log"))
                {
                    diag_logs.push(path);
                }
            }
        }
        diag_logs.sort();
        let diag_logs = diag_logs
            .iter()
            .map(|path| {
                format!(
                    "{}:\n{}",
                    path.display(),
                    std::fs::read_to_string(path).unwrap_or_else(|error| error.to_string()),
                )
            })
            .collect::<Vec<_>>()
            .join("\n");
        format!(
            "panes in {session}, awaiting tab {tab_id} opened as {tab_name:?}:\n{}\n{}\ndiag records:\n{diag_logs}",
            panes.unwrap_or_else(|error| error),
            self.dump()
        )
    }
}

#[test]
fn focus_repair_timeout_dump_reads_workspace_host_and_renderer_logs() {
    let xdg = TempDir::new().expect("log home");
    let mut host_paths = Vec::new();
    for root in [xdg.path().join("first"), xdg.path().join("second")] {
        let state = rimz::StatePaths::under(WorkspaceId::from_project_root(&root), xdg.path())
            .expect("workspace state paths");
        let log_dir = state.root.join("log");
        std::fs::create_dir_all(&log_dir).expect("workspace log directory");
        let host = log_dir.join("sidebar-host.test.log");
        std::fs::write(&host, "sidebar focus repair deferred").expect("host log");
        host_paths.push(host);
    }
    let trace = xdg.path().join("trace.log");
    let renderer = xdg.path().join("renderer.log");
    let pokes = xdg.path().join("pokes.log");
    std::fs::write(&trace, "shim trace").expect("trace log");
    std::fs::write(&renderer, "renderer stderr").expect("renderer log");
    std::fs::write(&pokes, "before switch\nafter switch\n").expect("poke log");
    let dump = FocusRepairLogs {
        xdg: xdg.path(),
        trace: &trace,
        renderer: &renderer,
        pokes: &pokes,
        pokes_before: 1,
    }
    .dump();
    for host in host_paths {
        assert!(dump.contains(&host.display().to_string()), "{dump}");
    }
    assert!(dump.contains("sidebar focus repair deferred"), "{dump}");
    assert!(dump.contains(&renderer.display().to_string()), "{dump}");
    assert!(dump.contains("renderer stderr"), "{dump}");
}

fn wait_for_accepted_focus_repair(
    logs: &FocusRepairLogs<'_>,
    target_pane: &PaneId,
    generation: u64,
    switched_at: jiff::Timestamp,
) {
    let deadline = Instant::now() + Duration::from_secs(10);
    loop {
        let records = rimz::diag::focus_repair::recent(&logs.xdg.join("logs"));
        if records.iter().any(|record| {
            record.target == *target_pane
                && record.generation == generation
                && record.at >= switched_at
                && record.outcome
                    == rimz::diag::focus_repair::FocusRepairOutcome::AcceptedUnconfirmed
        }) {
            return;
        }
        assert!(
            Instant::now() < deadline,
            "timed out waiting for accepted-unconfirmed focus repair generation {generation} on {target_pane} after {switched_at}; {}",
            logs.dump(),
        );
        std::thread::sleep(Duration::from_millis(50));
    }
}

fn wait_for_reload_baseline(log: &Path, prior_lines: usize, pane: &PaneId) -> Vec<String> {
    let raw = pane.raw();
    let numeric = raw.strip_prefix("terminal_").unwrap_or(raw);
    let deadline = Instant::now() + Duration::from_secs(10);
    loop {
        let lines = poke_lines(log);
        let reloaded = lines[prior_lines..]
            .iter()
            .any(|line| line.contains("sidebar wake --reason alive"));
        let observed = lines[prior_lines..].iter().any(|line| {
            line.contains("\"clients\"")
                && line.contains(&format!("\"kind\":\"terminal\",\"id\":{numeric}"))
        });
        if reloaded && observed {
            return lines;
        }
        assert!(
            Instant::now() < deadline,
            "converged presence plugin established no client baseline; pokes: {lines:?}",
        );
        std::thread::sleep(Duration::from_millis(50));
    }
}

fn wait_for_switch_settled(log: &Path, prior_lines: usize, active_tab: u64) -> String {
    let deadline = Instant::now() + Duration::from_secs(10);
    loop {
        let lines = poke_lines(log);
        if let Some(line) = lines[prior_lines..].iter().find(|line| {
            line.contains("sidebar wake --reason switch-settled")
                && logged_arg(line, "--active-tab").and_then(|tab| tab.parse::<u64>().ok())
                    == Some(active_tab)
        }) {
            return line.clone();
        }
        assert!(
            Instant::now() < deadline,
            "presence plugin emitted no switch-settled wake for tab {active_tab}; pokes: {lines:?}",
        );
        std::thread::sleep(Duration::from_millis(50));
    }
}

fn stranded_generation(settled: &str, sidebar: &PaneId) -> u64 {
    let clients: Vec<zellij::pane_topology::TopologyClientView> = serde_json::from_str(
        logged_arg(settled, "--focus-clients").expect("settled client evidence"),
    )
    .expect("settled client views");
    assert!(
        !clients.is_empty()
            && clients
                .iter()
                .all(|client| PaneId::from(client.pane_id) == *sidebar),
        "measured switch did not strand focus on {sidebar}: {settled}",
    );
    logged_arg(settled, "--focus-generation")
        .expect("settled generation")
        .parse()
        .expect("numeric settled generation")
}

/// End to end against a live Zellij: the pipe verb loads the presence plugin
/// headlessly, the seeded grant (the test's scoped cache, never the user's)
/// covers it, the load-time configuration reaches the plugin, and its first
/// poke runs the pinned `rimz sidebar wake` argv. Then the converge verb
/// (`rimz reload`'s upgrade path) addresses that same identity through the
/// pipe and requests a fresh topology dump without duplicating the instance.
#[test]
fn presence_plugin_loads_pokes_and_converges_on_a_live_session() {
    require_zellij!();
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

    // Seed the grant before the server is born so its permission cache read —
    // whenever it happens — sees it. Grants key on the wasm's absolute path.
    let namespace = ZellijNamespace::new();
    seed_presence_permissions(namespace.path(), &wasm);

    // A `rimz` stand-in that logs its argv: the poke's whole host surface.
    let poke_log = namespace.path().join("poke.log");
    let focus_exec_log = namespace.path().join("focus-exec.log");
    let real_rimz = crate::common::cargo_bin("rimz", env!("CARGO_BIN_EXE_rimz"));
    let rimz_shim = write_poke_shim(namespace.path(), &poke_log, &real_rimz, &focus_exec_log);

    // Born on the pre-seeded dir with a PTY client attached: application
    // state flows only while a client is connected, and the cached grant is
    // proven to the plugin by exactly that flow (Zellij sends no explicit
    // permission result for a cached grant).
    let name = unique_session_name("presence");
    let room = LiveZellijSession::from_namespace(namespace, name.clone());
    let _client = AttachedClient::create_and_attach(&room, 80, 24);

    let backend = ZellijBackend::with_runtime_dir(room.path());
    let workspace_id = WorkspaceId::parse("ws_0123456789abcdef01234567").expect("fixed id");
    let opts = rimz::mux::PresencePluginOptions {
        session_name: name.clone(),
        workspace_id: workspace_id.clone(),
        wasm,
        rimz_bin: rimz_shim,
        keymap: Default::default(),
        project_root: room.path().to_path_buf(),
        session_options: zellij::zellij_session_options(&MultiplexerConfig::default().zellij),
    };
    backend
        .ensure_presence_plugin(&opts)
        .expect("pipe load against a live session");

    let lines = wait_for_poke_lines(&poke_log, 1);
    assert!(
        lines[0]
            .starts_with("sidebar wake --reason alive --workspace-id ws_0123456789abcdef01234567"),
        "the first poke is the granted plugin's immediate keepalive, with the \
         load-time configuration threaded through: {:?}",
        lines[0],
    );
    assert_eq!(
        logged_arg(&lines[0], "--session-name"),
        Some(name.as_str()),
        "the first poke carries the session name: {:?}",
        lines[0],
    );
    let telemetry: serde_json::Value = serde_json::from_str(
        logged_arg(&lines[0], "--plugin-telemetry").expect("telemetry payload"),
    )
    .expect("telemetry JSON parses");
    assert!(
        telemetry["mem_pages"]
            .as_u64()
            .is_some_and(|pages| pages > 0),
        "the first poke carries WASM page telemetry: {:?}",
        lines[0],
    );
    assert!(telemetry["uptime_ms"].as_u64().is_some());
    assert_eq!(
        telemetry["commands_completed"], 0,
        "the first poke has not yet completed a run_command reply: {:?}",
        lines[0],
    );
    assert!(
        telemetry["zellij_version"]
            .as_str()
            .is_some_and(|version| !version.is_empty()),
        "the first poke carries the Zellij version: {:?}",
        lines[0],
    );
    let runtime = rimz::disk::paths::RuntimePaths::under(workspace_id, room.path())
        .expect("presence runtime paths");
    let deadline = Instant::now() + SPAWN_TIMEOUT;
    let writer = loop {
        if let Some(writer) =
            rimz::mux::zellij::pane_topology::read_pane_topology_cache(&runtime, &name)
                .and_then(|cache| cache.writer)
        {
            break writer;
        }
        assert!(
            Instant::now() <= deadline,
            "presence plugin never echoed its writer identity",
        );
        std::thread::sleep(Duration::from_millis(50));
    };
    assert_eq!(
        writer.build.as_deref(),
        Some(rimz::mux::zellij::presence_plugin_build())
    );
    assert!(
        writer
            .config
            .as_deref()
            .is_some_and(|hash| !hash.is_empty())
    );

    let plugins_before =
        presence_plugin_panes(room.path(), &name).expect("presence plugin roster before converge");
    assert_eq!(plugins_before.len(), 1);

    // Production reaches this path only for an identity change. The same-
    // identity case proves the pipe stays idempotent and the explicit dump,
    // rather than an in-place reload, republishes topology.
    let before = lines.len();
    backend
        .converge_presence_plugin_for(&opts)
        .expect("converge against a live session");
    let lines = wait_for_poke_lines(&poke_log, before + 1);
    assert!(
        lines[before..]
            .iter()
            .any(|line| line.contains("--reason alive")),
        "a converged plugin republishes topology; got {lines:?}",
    );
    let plugins_after =
        presence_plugin_panes(room.path(), &name).expect("presence plugin roster after converge");
    assert_eq!(plugins_after.len(), 1);
    let current_writer =
        rimz::mux::zellij::pane_topology::read_pane_topology_cache(&runtime, &name)
            .and_then(|cache| cache.writer)
            .expect("writer after same-identity converge");
    assert_eq!(current_writer, writer);
}

#[test]
fn presence_loaded_before_first_attach_hides_and_leaves_floating_toggle_to_terminals() {
    assert_presence_hides_and_leaves_floating_toggle_to_terminals(true);
}

#[test]
fn presence_loaded_after_attach_hides_and_leaves_floating_toggle_to_terminals() {
    assert_presence_hides_and_leaves_floating_toggle_to_terminals(false);
}

fn assert_presence_hides_and_leaves_floating_toggle_to_terminals(load_before_attach: bool) {
    require_zellij!();
    let wasm = presence_wasm_artifact();
    match zellij::capabilities() {
        Ok(caps)
            if caps
                .parsed_version
                .is_some_and(|version| version >= zellij::MIN_ZELLIJ_VERSION) => {}
        _ => {
            crate::common::skip("zellij below the presence-plugin floor");
            return;
        }
    }

    let room = LiveZellijSession::new("presence-hide");
    let xdg = room.path();
    seed_presence_permissions(xdg, &wasm);
    let cwd = TempDir::new().expect("session cwd tempdir");
    room.create_plain_background(cwd.path(), "600");
    let mut client = None;
    if !load_before_attach {
        client = Some(AttachedClient::attach(&room, 160, 45));
    }
    let backend = ZellijBackend::with_runtime_dir(xdg);
    let opts = rimz::mux::PresencePluginOptions {
        session_name: room.name().to_owned(),
        workspace_id: WorkspaceId::parse("ws_0123456789abcdef01234567").expect("fixed id"),
        wasm,
        rimz_bin: crate::common::cargo_bin("rimz", env!("CARGO_BIN_EXE_rimz")),
        keymap: Default::default(),
        project_root: room.path().to_path_buf(),
        session_options: zellij::zellij_session_options(&MultiplexerConfig::default().zellij),
    };
    backend
        .ensure_presence_plugin(&opts)
        .expect("load presence");
    if load_before_attach {
        let presence = presence_plugin_panes(xdg, room.name()).expect("detached roster");
        assert!(
            presence.is_empty(),
            "presence pane already materialized: no longer exercising deferred AddPlugin: {presence:?}"
        );
        client = Some(AttachedClient::attach(&room, 160, 45));
    }
    let presence = poll_until(
        SPAWN_TIMEOUT,
        || presence_plugin_panes(xdg, room.name()),
        |panes| panes.len() == 1 && panes[0].is_suppressed && !panes[0].is_floating,
        "exactly one suppressed, non-floating presence pane after attach",
    );
    let presence_id = presence[0].id;

    let output = room.action(&["toggle-floating-panes"]);
    assert!(output.status.success(), "toggle failed: {output:?}");
    poll_until(
        SPAWN_TIMEOUT,
        || list_panes(xdg, room.name()).map(|snapshot| snapshot.panes),
        |panes| {
            panes.iter().any(|pane| {
                pane.is_plugin && pane.id == presence_id && pane.is_suppressed && !pane.is_floating
            }) && panes
                .iter()
                .any(|pane| !pane.is_plugin && pane.is_floating && !pane.is_suppressed)
        },
        "floating terminal from toggle while presence stays suppressed",
    );
    drop(client);
}

#[test]
fn presence_identity_transition_keeps_global_background_updates() {
    require_zellij!();
    let wasm = presence_wasm_artifact();
    match zellij::capabilities() {
        Ok(caps)
            if caps
                .parsed_version
                .is_some_and(|version| version >= zellij::MIN_ZELLIJ_VERSION) => {}
        _ => {
            crate::common::skip("zellij below the presence-plugin floor");
            return;
        }
    }

    let room = LiveZellijSession::new("presence-upgrade");
    let xdg = room.path();
    seed_presence_permissions(xdg, &wasm);
    let cwd = TempDir::new().expect("session cwd tempdir");
    let name = room.name().to_owned();
    room.create_plain_background(cwd.path(), "600");
    let mut client = AttachedClient::attach(&room, 160, 45);

    let backend = ZellijBackend::with_runtime_dir(xdg);
    let workspace_id = WorkspaceId::parse("ws_0123456789abcdef01234567").expect("fixed id");
    let mut opts = rimz::mux::PresencePluginOptions {
        session_name: name.clone(),
        workspace_id: workspace_id.clone(),
        wasm,
        rimz_bin: crate::common::cargo_bin("rimz", env!("CARGO_BIN_EXE_rimz")),
        keymap: Default::default(),
        project_root: room.path().to_path_buf(),
        session_options: zellij::zellij_session_options(&MultiplexerConfig::default().zellij),
    };
    backend
        .ensure_presence_plugin(&opts)
        .expect("load initial presence identity");
    let runtime =
        rimz::disk::paths::RuntimePaths::under(workspace_id, xdg).expect("presence runtime paths");
    let initial_cache = poll_until(
        SPAWN_TIMEOUT,
        || {
            Ok(rimz::mux::zellij::pane_topology::read_pane_topology_cache(
                &runtime, &name,
            ))
        },
        |cache| {
            cache
                .as_ref()
                .and_then(|cache| cache.writer.as_ref())
                .is_some()
        },
        "initial presence writer",
    )
    .expect("initial topology cache");
    let initial_writer = initial_cache.writer.expect("initial writer");

    open_new_tab(xdg, &name);
    let snapshot = expect_list_panes(xdg, &name);
    let mut tab_work = snapshot
        .panes
        .iter()
        .filter(|pane| pane.is_live_terminal())
        .map(|pane| (pane.tab_position.unwrap_or(u64::MAX), pane.tab_id, pane.id))
        .collect::<Vec<_>>();
    tab_work.sort_unstable();
    tab_work.dedup_by_key(|(position, _, _)| *position);
    assert_eq!(tab_work.len(), 2, "expected one work pane in each tab");
    let (_, _, first_work) = tab_work[0];
    let (_, second_tab_id, second_work) = tab_work[1];
    let first_work = PaneId::from_parts(MuxName::Zellij, format!("terminal_{first_work}"));
    let second_work_pane = PaneId::from_parts(MuxName::Zellij, format!("terminal_{second_work}"));
    client.go_to_tab_until(1, &first_work, "first tab");

    // A configuration change is the same Zellij identity transition as a wasm
    // upgrade. Converge while tab one owns the attached client's focus.
    opts.keymap = rimz::config::MachineConfig::default().room_keymap();
    backend
        .converge_presence_plugin_for(&opts)
        .expect("converge changed presence identity");
    let changed_cache = poll_until(
        SPAWN_TIMEOUT,
        || {
            Ok(rimz::mux::zellij::pane_topology::read_pane_topology_cache(
                &runtime, &name,
            ))
        },
        |cache| {
            cache
                .as_ref()
                .and_then(|cache| cache.writer.as_ref())
                .is_some_and(|writer| writer.config != initial_writer.config)
        },
        "changed presence writer",
    )
    .expect("changed topology cache");
    let changed_writer = changed_cache.writer.expect("changed writer");
    assert_ne!(changed_writer.config, initial_writer.config);
    assert!(changed_writer.generation() > initial_writer.generation());

    let plugins = poll_until(
        SPAWN_TIMEOUT,
        || presence_plugin_panes(xdg, &name),
        |plugins| plugins.len() == 1,
        "one presence plugin after identity convergence",
    );
    assert!(
        plugins[0].is_suppressed,
        "the background writer must not occupy a visible tiled pane: {plugins:?}",
    );
    assert_eq!(u64::from(changed_writer.plugin_id), plugins[0].id);

    // Move away from the tab active during convergence, then create and focus
    // a pane. A tab-scoped writer starves here; a background writer publishes
    // both the new topology and the attached client's selection.
    client.go_to_tab_until(2, &second_work_pane, "second tab");
    let before_ids = expect_list_panes(xdg, &name)
        .panes
        .into_iter()
        .filter(|pane| pane.is_live_terminal())
        .map(|pane| pane.id)
        .collect::<BTreeSet<_>>();
    spawn_sleep_pane(xdg, &name, cwd.path());
    let fresh = expect_list_panes(xdg, &name)
        .panes
        .into_iter()
        .find(|pane| {
            pane.is_live_terminal()
                && pane.tab_id == second_tab_id
                && !before_ids.contains(&pane.id)
        })
        .expect("fresh pane in the second tab");
    let updated = poll_until(
        SPAWN_TIMEOUT,
        || {
            Ok(rimz::mux::zellij::pane_topology::read_pane_topology_cache(
                &runtime, &name,
            ))
        },
        |cache| {
            cache.as_ref().is_some_and(|cache| {
                cache.writer.as_ref() == Some(&changed_writer)
                    && cache
                        .panes
                        .iter()
                        .any(|pane| !pane.is_plugin && pane.id == fresh.id)
                    && cache.clients.as_ref().is_some_and(|clients| {
                        clients
                            .views
                            .iter()
                            .any(|view| view.pane_id.terminal_id() == Some(fresh.id))
                    })
            })
        },
        "background topology and focus update from the second tab",
    )
    .expect("updated topology cache");
    assert_eq!(updated.writer.as_ref(), Some(&changed_writer));
}

#[test]
fn tab_switch_repairs_sidebar_focus_from_attached_client_views() {
    require_zellij!();
    let real_rimz = crate::common::cargo_bin("rimz", env!("CARGO_BIN_EXE_rimz"));
    if !real_rimz.exists() {
        crate::common::skip("rimz binary not built");
        return;
    }
    match zellij::capabilities() {
        Ok(caps)
            if caps
                .parsed_version
                .is_some_and(|version| version >= zellij::MIN_ZELLIJ_VERSION) => {}
        _ => {
            crate::common::skip("zellij below the presence-plugin floor");
            return;
        }
    }

    let room = LiveZellijSession::new("switch-repair");
    let xdg = room.path();
    let name = room.name().to_owned();
    let cwd = TempDir::new().expect("session cwd tempdir");
    let poke_log = xdg.join("poke.log");
    let focus_exec_log = xdg.join("focus-exec.log");
    let rimz_shim = write_poke_shim(xdg, &poke_log, &real_rimz, &focus_exec_log);
    let trace = TempDir::new().expect("zellij trace tempdir");
    let trace_log = trace.path().join("zellij.log");
    let zellij_shim = trace.path().join("zellij");
    let real_zellij = which::which("zellij").expect("zellij path");
    std::fs::write(
        &zellij_shim,
        format!(
            "#!/bin/sh\nprintf '%s\\n' \"$*\" >> {}\nexec {} \"$@\"\n",
            sh_quote(&trace_log.display().to_string()),
            sh_quote(&real_zellij.display().to_string()),
        ),
    )
    .expect("write zellij trace shim");
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let mut permissions = std::fs::metadata(&zellij_shim)
            .expect("zellij trace shim metadata")
            .permissions();
        permissions.set_mode(0o755);
        std::fs::set_permissions(&zellij_shim, permissions).expect("chmod zellij trace shim");
    }

    let wasm = zellij::ensure_presence_plugin_artifact().expect("materialized presence plugin");
    let mut sidebar = sidebar_opts(&name, cwd.path(), rimz_shim.clone(), 160);
    sidebar.workspace_id =
        WorkspaceId::from_project_root(&cwd.path().canonicalize().expect("canonical cwd"));
    sidebar.extra_env.insert(
        "RIMZ_ZELLIJ_BIN".to_owned(),
        zellij_shim.display().to_string(),
    );
    sidebar.extra_env.insert(
        "RIMZ_PRESENCE_PLUGIN".to_owned(),
        wasm.display().to_string(),
    );
    sidebar
        .extra_env
        .insert("RUST_LOG".to_owned(), "rimz=debug".to_owned());
    let backend = ZellijBackend::with_runtime_dir(xdg);
    publish_room_bin(xdg, &sidebar);
    sidebar.runtime =
        rimz::RuntimePaths::under(sidebar.workspace_id.clone(), xdg).expect("runtime paths");
    backend.open_sidebar(&sidebar, &[]).expect("open sidebar");
    wait_for_pane_count(xdg, &name, 2);

    let mut client = AttachedClient::attach(&room, 160, 45);
    // The room is born locked: Ctrl g takes this native-style client to Zellij's normal
    // mode, where its stock keys live.
    client.send(b"\x07");
    let birth_sidebar = raw_sidebar_pane(xdg, &name);
    let birth_work = expect_list_panes(xdg, &name)
        .panes
        .iter()
        .find(|pane| {
            pane.is_live_terminal()
                && pane.tab_id == birth_sidebar.tab_id
                && pane.id != birth_sidebar.id
        })
        .map(|pane| PaneId::from_parts(MuxName::Zellij, format!("terminal_{}", pane.id)))
        .expect("birth work pane");
    client.press_alt_until('l', &birth_work, "birth work pane");

    let target_tab = "switch target";
    let input_log = cwd.path().join("routed-input.log");
    let pokes_before_target = poke_lines(&poke_log).len();
    let before_tabs = expect_list_panes(xdg, &name).tab_ids();
    backend
        .open_tab(&TabOptions {
            env: Default::default(),
            title: target_tab.to_owned(),
            panes: LayoutPanes {
                columns: vec![tiled_column(vec![PaneCmd {
                    argv: vec![
                        "sh".to_owned(),
                        "-c".to_owned(),
                        format!(
                            "while IFS= read -r line; do printf '%s\\n' \"$line\" >> {}; done",
                            sh_quote(&input_log.display().to_string()),
                        ),
                    ],
                    name: None,
                }])],
                focused_pane: 0,
            },
            focus: true,
            after: None,
            sidebar: sidebar.clone(),
        })
        .expect("open switch target tab");
    let logs = FocusRepairLogs {
        xdg,
        trace: &trace_log,
        renderer: &focus_exec_log,
        pokes: &poke_log,
        pokes_before: pokes_before_target,
    };
    let target_work = poll_until(
        Duration::from_secs(30),
        || {
            list_panes(xdg, &name).map(|snapshot| {
                snapshot
                    .panes
                    .iter()
                    .filter(|pane| {
                        !before_tabs.contains(&pane.tab_id)
                            && pane.is_live_terminal()
                            && !pane.is_sidebar()
                    })
                    .map(|pane| pane.geometry())
                    .collect::<Vec<_>>()
            })
        },
        |work| work.len() == 1,
        "one work pane in the new tab",
    )[0];
    let target_sidebar = wait_for_tab_sidebar_pane(xdg, &name, target_work.tab_id, || {
        logs.missing_sidebar_dump(&name, target_tab, target_work.tab_id)
    });
    let target_work = PaneId::from_parts(MuxName::Zellij, format!("terminal_{}", target_work.id));
    let target_sidebar =
        PaneId::from_parts(MuxName::Zellij, format!("terminal_{}", target_sidebar.id));
    client.go_to_tab_until(2, &target_work, "target work pane");
    // Let the setup switch sample the work pane before staging a strand.
    // Presence positions are zero-based; the client's tab key is one-based.
    wait_for_switch_settled(&poke_log, pokes_before_target, 1);

    client.press_alt_once_until('h', &target_sidebar, "stranded target sidebar");

    let pokes_before_birth = poke_lines(&poke_log).len();
    client.go_to_tab_until(1, &birth_work, "birth work pane before switch repair");
    wait_for_switch_settled(&poke_log, pokes_before_birth, 0);
    assert!(
        rimz::diag::focus_repair::recent(&xdg.join("logs"))
            .iter()
            .all(|record| record.target != target_work),
        "setup unexpectedly repaired the target tab; {}",
        logs.dump(),
    );
    let pokes_before = poke_lines(&poke_log).len();
    let logs = FocusRepairLogs {
        pokes_before,
        ..logs
    };
    let switched_at = jiff::Timestamp::now();
    client.go_to_tab(2);
    let settled = wait_for_switch_settled(&poke_log, pokes_before, 1);
    let generation = stranded_generation(&settled, &target_sidebar);
    wait_for_accepted_focus_repair(&logs, &target_work, generation, switched_at);

    // Zellij hands typed keys to the pane only in the base mode, locked here, so Ctrl g
    // returns the client there for the input and back to normal for the stock keys after.
    client.send(b"\x07");
    client.assert_input_reaches(&target_work, "repaired target work pane");

    client.send(b"\x07");
    client.press_alt_once_until(
        'h',
        &target_sidebar,
        "stranded target sidebar before reload",
    );
    let pokes_before_birth = poke_lines(&poke_log).len();
    client.go_to_tab_until(1, &birth_work, "birth work pane before presence reload");
    wait_for_switch_settled(&poke_log, pokes_before_birth, 0);
    let pokes_before_reload = poke_lines(&poke_log).len();
    let room_bin = rimz::StatePaths::under(sidebar.workspace_id.clone(), xdg)
        .expect("room state paths")
        .room_bin;
    backend
        .converge_presence_plugin_for(&rimz::mux::PresencePluginOptions {
            session_name: name.clone(),
            workspace_id: sidebar.workspace_id.clone(),
            wasm,
            rimz_bin: room_bin,
            keymap: rimz::config::MachineConfig::default().room_keymap(),
            project_root: sidebar.project_root.clone(),
            session_options: zellij::zellij_session_options(&MultiplexerConfig::default().zellij),
        })
        .expect("converge presence plugin");
    wait_for_reload_baseline(&poke_log, pokes_before_reload, &birth_work);
    let pokes_before = poke_lines(&poke_log).len();
    let logs = FocusRepairLogs {
        pokes_before,
        ..logs
    };
    let switched_at = jiff::Timestamp::now();
    client.go_to_tab(2);
    let settled = wait_for_switch_settled(&poke_log, pokes_before, 1);
    let generation = stranded_generation(&settled, &target_sidebar);
    wait_for_accepted_focus_repair(&logs, &target_work, generation, switched_at);
    client.send(b"\x07");
    client.assert_input_reaches(&target_work, "repaired target after plugin reload");

    client.send(b"\x07");
    client.press_alt_once_until(
        'h',
        &target_sidebar,
        "stranded target sidebar before detach",
    );
    let pokes_before_birth = poke_lines(&poke_log).len();
    client.go_to_tab_until(1, &birth_work, "birth work pane before detach");
    wait_for_switch_settled(&poke_log, pokes_before_birth, 0);
    let actions_before = focus_action_count(&trace_log);
    client.go_to_tab(2);
    drop(client);
    let detached = wait_for_human_client_count(&backend, &name, 0);
    assert!(detached.viewed_panes.is_empty());
    std::thread::sleep(Duration::from_millis(500));
    assert_eq!(
        focus_action_count(&trace_log),
        actions_before,
        "a settled switch observation acted after the client detached; trace: {}",
        std::fs::read_to_string(&trace_log).unwrap_or_default(),
    );
}

#[test]
fn presence_plugin_keepalive_survives_deleted_launch_cwd() {
    require_zellij!();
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

    let namespace = ZellijNamespace::new();
    seed_presence_permissions(namespace.path(), &wasm);
    let real_rimz = crate::common::cargo_bin("rimz", env!("CARGO_BIN_EXE_rimz"));
    let name = unique_session_name("presence-cwd");
    let room = LiveZellijSession::from_namespace(namespace, name.clone());
    let _client = AttachedClient::create_and_attach(&room, 80, 24);
    let launch_cwd = TempDir::new().expect("plugin launch cwd");
    let workspace_id = WorkspaceId::parse("ws_0123456789abcdef01234567").expect("fixed id");
    let runtime = rimz::disk::paths::RuntimePaths::under(workspace_id, room.path())
        .expect("presence runtime paths");
    let stamp_path = rimz::sidebar::cache::presence_stamp_path(&runtime);
    let plugin_url = format!("file:{}", wasm.display());
    let configuration = format!(
        "workspace_id=ws_0123456789abcdef01234567,session_name={name},rimz_bin={},opt_auto_layout=false,opt_stacked_resize=true,opt_stacked_pane_list=false,opt_serialize_pane_viewport=false,opt_mouse_click_through=true,opt_focus_follows_mouse=false,opt_session_serialization=false,opt_disable_session_metadata=true",
        real_rimz.display(),
    );

    let loaded = room
        .command()
        .current_dir(launch_cwd.path())
        .args([
            "--session",
            &name,
            "pipe",
            "--plugin",
            &plugin_url,
            "--plugin-configuration",
            &configuration,
            "--name",
            "rimz_presence_boot",
            "--",
            "load",
        ])
        .bounded_status()
        .expect("load presence plugin from disposable cwd");
    assert!(loaded.success(), "presence plugin load command failed");
    let mut last_written_at_ms = None;
    let mut stable_observations = 0;
    let before = poll_until(
        SPAWN_TIMEOUT,
        || {
            let bytes = std::fs::read(&stamp_path).map_err(|err| err.to_string())?;
            serde_json::from_slice::<rimz::sidebar::cache::PresenceStamp>(&bytes)
                .map_err(|err| err.to_string())
        },
        |stamp| {
            if last_written_at_ms == Some(stamp.written_at_ms) {
                stable_observations += 1;
            } else {
                last_written_at_ms = Some(stamp.written_at_ms);
                stable_observations = 1;
            }
            stable_observations == 10
        },
        "settled initial presence stamp",
    )
    .written_at_ms;

    launch_cwd.close().expect("delete plugin launch cwd");
    let after = poll_until(
        Duration::from_secs(150),
        || {
            let bytes = std::fs::read(&stamp_path).map_err(|err| err.to_string())?;
            serde_json::from_slice::<rimz::sidebar::cache::PresenceStamp>(&bytes)
                .map_err(|err| err.to_string())
        },
        |stamp| stamp.written_at_ms > before,
        "presence keepalive after deleting the plugin launch cwd",
    );
    assert!(
        after.written_at_ms > before,
        "presence keepalive stopped after its launch cwd was deleted: before={before}, after={}",
        after.written_at_ms,
    );
}

#[test]
fn room_key_presses_from_different_cwd_reach_the_plugin() {
    require_zellij!();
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

    let namespace = ZellijNamespace::new();
    seed_presence_permissions(namespace.path(), &wasm);
    let poke_log = namespace.path().join("poke.log");
    let focus_exec_log = namespace.path().join("focus-exec.log");
    let real_rimz = crate::common::cargo_bin("rimz", env!("CARGO_BIN_EXE_rimz"));
    let rimz_shim = write_poke_shim(namespace.path(), &poke_log, &real_rimz, &focus_exec_log);
    let name = unique_session_name("focuskey");
    let room = LiveZellijSession::from_namespace(namespace, name.clone());
    let mut client = AttachedClient::create_and_attach(&room, 80, 24);

    let backend = ZellijBackend::with_runtime_dir(room.path());
    backend
        .ensure_presence_plugin(&rimz::mux::PresencePluginOptions {
            session_name: name.clone(),
            workspace_id: WorkspaceId::parse("ws_0123456789abcdef01234567").expect("fixed id"),
            wasm,
            rimz_bin: rimz_shim,
            keymap: rimz::config::MachineConfig::default().room_keymap(),
            project_root: room.path().to_path_buf(),
            session_options: zellij::zellij_session_options(&MultiplexerConfig::default().zellij),
        })
        .expect("pipe load against a live session");

    wait_for_poke_lines(&poke_log, 1);

    // Regression shape: the plugin loads from the test process cwd, then the
    // user presses the key from a pane with a different cwd. Url-targeted
    // keybinds miss that running instance; id-targeted keybinds reach it.
    let before: BTreeSet<u64> = work_pane_geometry(room.path(), &name)
        .into_iter()
        .map(|pane| pane.id)
        .collect();
    let pane_cwd = TempDir::new().expect("different cwd tempdir");
    spawn_sleep_pane(room.path(), &name, pane_cwd.path());
    let work_pane = work_pane_geometry(room.path(), &name)
        .into_iter()
        .find(|pane| !before.contains(&pane.id))
        .unwrap_or_else(|| panic!("new different-cwd pane not found; before ids were {before:?}"));
    let work_pane = PaneId::from_parts(MuxName::Zellij, format!("terminal_{}", work_pane.id));
    client.press_alt_until('l', &work_pane, "different-cwd focus-key source pane");

    let deadline = Instant::now() + SPAWN_TIMEOUT;
    let focus_line = loop {
        client.press_alt('p');
        std::thread::sleep(Duration::from_millis(150));

        let lines = poke_lines(&poke_log);
        if let Some(line) = lines
            .into_iter()
            .find(|line| line.contains("sidebar focus"))
        {
            break line;
        }
        if Instant::now() > deadline {
            panic!(
                "Alt+p never piped sidebar focus through the presence plugin; log: {:?}",
                poke_lines(&poke_log)
            );
        }
    };

    assert!(
        focus_line.contains("sidebar focus --toggle"),
        "focus pipe should toggle the sidebar; got {focus_line:?}",
    );
    assert!(
        focus_line.contains(&format!("--session-name {name}")),
        "focus pipe should target the pressing session; got {focus_line:?}",
    );
    assert!(
        focus_line.contains("--mux zellij"),
        "focus pipe should force the Zellij backend; got {focus_line:?}",
    );
    assert!(
        !focus_line.contains("--workspace-id"),
        "focus pipe should not pass a flag sidebar focus rejects; got {focus_line:?}",
    );

    let focus_exec_log = wait_for_focus_exec_log(&focus_exec_log);
    assert!(
        !focus_exec_log.contains("unexpected argument"),
        "real rimz clap rejected the plugin focus argv: {focus_exec_log}",
    );

    let deadline = Instant::now() + SPAWN_TIMEOUT;
    let zoom_line = loop {
        client.press_alt('g');
        std::thread::sleep(Duration::from_millis(150));

        let lines = poke_lines(&poke_log);
        if let Some(line) = lines.into_iter().find(|line| line.contains("pane zoom")) {
            break line;
        }
        if Instant::now() > deadline {
            panic!(
                "Alt+g never piped pane zoom through the presence plugin; log: {:?}",
                poke_lines(&poke_log)
            );
        }
    };
    assert!(
        zoom_line.contains(&format!("--session-name {name}")),
        "zoom pipe should target the pressing session; got {zoom_line:?}",
    );
    assert!(
        zoom_line.contains("--mux zellij"),
        "zoom pipe should force the Zellij backend; got {zoom_line:?}",
    );
}

#[test]
fn rimz_keymap_clears_bindings_and_keeps_modes_per_client() {
    use rimz::ids::MuxClientId;
    use rimz::mux::ClientFocusOptions;
    use rimz::pane::RoomMode;
    use std::collections::BTreeMap;

    require_zellij!();
    let room = LiveZellijSession::new("room-modes");
    let zellij_config = room.path().join(".config/zellij/config.kdl");
    std::fs::write(
        &zellij_config,
        format!(
            "{}\ndefault_mode \"locked\"\n",
            std::fs::read_to_string(&zellij_config).unwrap()
        ),
    )
    .unwrap();
    let wasm = presence_wasm_artifact();
    seed_presence_permissions(room.path(), &wasm);
    let real_rimz = crate::common::cargo_bin("rimz", env!("CARGO_BIN_EXE_rimz"));
    let log = room.path().join("keys.log");
    let shim = write_poke_shim(room.path(), &log, &real_rimz, &room.path().join("exec.log"));
    let opts = sidebar_opts(room.name(), room.path(), real_rimz, 120);
    let mut opts = opts;
    opts.workspace_id = WorkspaceId::from_project_root(room.path());
    let state = rimz::StatePaths::for_project_root_under(room.path(), room.path()).unwrap();
    opts.runtime = rimz::RuntimePaths::for_state_under(&state, room.path());
    publish_room_bin(room.path(), &opts);
    let config = "[room]\nstyle='rimz'\n[keys.bind.normal]\n\
                  \"Alt+x\"={run='rimz config set sidebar.focus_key Alt+u'}\n";
    let config_path = room.path().join("config.toml");
    std::fs::write(&config_path, config).unwrap();
    let machine: rimz::config::MachineConfig = toml::from_str(config).unwrap();
    let presence = rimz::mux::PresencePluginOptions {
        session_name: room.name().to_owned(),
        workspace_id: opts.workspace_id,
        wasm,
        rimz_bin: shim,
        keymap: machine.room_keymap(),
        project_root: room.path().to_path_buf(),
        session_options: Vec::new(),
    };
    let mut first = AttachedClient::create_and_attach(&room, 120, 40);
    room.backend()
        .converge_presence_plugin_for(&presence)
        .unwrap();
    let initial_fp = machine.room_keymap().fingerprint();
    let initial_keys = poll_until(
        SPAWN_TIMEOUT,
        || {
            Ok(rimz::mux::room_settings::applied_keys(
                &opts.runtime,
                MuxName::Zellij,
            ))
        },
        |record| {
            record
                .as_ref()
                .is_some_and(|record| record.applied.fingerprint == initial_fp)
        },
        "presence plugin echo promotes Zellij applied-keys record to saved fingerprint",
    )
    .expect("applied keys record after initial convergence");
    assert_eq!(
        initial_keys.applied.room_style,
        rimz::config::RoomStyle::Rimz
    );
    assert_eq!(initial_keys.applied.keymap_name.as_deref(), Some("rimz"));
    assert_eq!(
        initial_keys.sent_fingerprint.as_deref(),
        Some(initial_fp.as_str())
    );
    first.send(b"\x07\x1bx");
    let key_runs = || {
        poke_lines(&log)
            .iter()
            .filter(|line| logged_command_is(line, "config set sidebar.focus_key"))
            .count()
    };
    poll_until(
        SPAWN_TIMEOUT,
        || Ok(key_runs()),
        |count| *count > 0,
        "Ctrl g is inert and the locked-mode command runs",
    );
    assert_eq!(key_runs(), 1, "one press runs one indexed command");

    let first_id = first.view().clients[0].client_id.clone();
    let mut second = AttachedClient::attach_beside(&room, 120, 40, 1);
    let second_id = second
        .view()
        .clients
        .into_iter()
        .find(|client| client.client_id != first_id)
        .unwrap()
        .client_id;
    let MuxClientId::Zellij(second_client) = &second_id else {
        panic!("Zellij client id");
    };
    // Zellij can replay cached mode events to every replica still loading.
    poll_until(
        SPAWN_TIMEOUT,
        || {
            let lanes =
                std::fs::read_dir(&opts.runtime.lanes_dir).map_err(|err| err.to_string())?;
            Ok(lanes.flatten().any(|entry| {
                let Some(mode) = std::fs::read(entry.path())
                    .ok()
                    .and_then(|bytes| serde_json::from_slice::<serde_json::Value>(&bytes).ok())
                else {
                    return false;
                };
                mode["session_name"] == room.name()
                    && mode["client_id"].as_u64() == Some(u64::from(*second_client))
                    && mode["mode"].is_string()
            }))
        },
        |published| *published,
        "second replica publishes its load-time normal mode",
    );
    let wait_modes = |expected: BTreeMap<MuxClientId, RoomMode>| {
        let context = format!("client-local room modes {expected:?}");
        poll_until(
            SPAWN_TIMEOUT,
            || {
                room.backend()
                    .client_view(ClientFocusOptions {
                        session_name: Some(room.name().to_owned()),
                        ..Default::default()
                    })
                    .map_err(|err| err.to_string())
            },
            |view| view.presence.client_modes == expected,
            &context,
        )
    };
    first.press_alt('p');
    wait_modes([(first_id.clone(), RoomMode::Prefix)].into());
    second.press_alt('p');
    wait_modes(
        [
            (first_id.clone(), RoomMode::Prefix),
            (second_id.clone(), RoomMode::Prefix),
        ]
        .into(),
    );
    second.send(b"r");
    wait_modes(
        [
            (first_id.clone(), RoomMode::Prefix),
            (second_id, RoomMode::Resize),
        ]
        .into(),
    );
    second.send(b"\x1b");
    wait_modes([(first_id, RoomMode::Prefix)].into());
    first.send(b"z");
    wait_modes(BTreeMap::new());
    poll_until(
        SPAWN_TIMEOUT,
        || Ok(poke_lines(&log)),
        |lines| {
            lines
                .iter()
                .any(|line| logged_command_is(line, "pane zoom"))
        },
        "prefix z dispatches zoom and returns to locked",
    );

    // The shim logs these without running them, so no tab opens or moves focus.
    for (key, verb) in [('3', "tab terminal 3"), ('0', "tab dashboard")] {
        first.press_alt(key);
        let pressed = format!("{verb} --session-name {}", room.name());
        poll_until(
            SPAWN_TIMEOUT,
            || {
                let mut lines = poke_lines(&log);
                lines.retain(|line| !logged_command_is(line, "sidebar wake"));
                Ok(lines)
            },
            |lines| lines.iter().any(|line| logged_command_is(line, &pressed)),
            &format!("Alt+{key} runs `{pressed}` for the pressing room"),
        );
    }

    let runs = key_runs();
    second.press_alt('x');
    poll_until(
        SPAWN_TIMEOUT,
        || Ok(key_runs()),
        |count| *count > runs,
        "the second client installs the same keymap",
    );
    assert_eq!(
        key_runs(),
        runs + 1,
        "the pressing client's replica runs the command exactly once"
    );
    // On 0.44.2 the second client's replica is muted for topology. Its own
    // palette key must still open the palette, and no other replica a second.
    let palettes = || {
        poke_lines(&log)
            .iter()
            .filter(|line| logged_command_is(line, "palette --popup --mode new"))
            .count()
    };
    second.press_alt('n');
    poll_until(
        SPAWN_TIMEOUT,
        || Ok(palettes()),
        |count| *count > 0,
        "the second client's palette key opens the palette",
    );
    assert_eq!(palettes(), 1, "one palette key opens one palette");
    drop(second);
    let heartbeat = crate::common::room::seed_sidebar_heartbeat(
        &opts.runtime,
        MuxName::Zellij,
        room.name(),
        "keys",
    );
    let mut claim: rimz::wakeup::heartbeat::SidebarHeartbeat =
        serde_json::from_slice(&std::fs::read(&heartbeat).unwrap()).unwrap();
    claim.build = Some(rimz::build_id::of_file(&opts.rimz_bin).unwrap());
    claim.pane_id = Some(first.view().clients[0].pane_id.clone());
    rimz::disk::atomic::write_temp_then_rename_cache(&heartbeat, &claim).unwrap();
    crate::common::room::date_heartbeat_as_live(&heartbeat);
    let reloaded_config = "[room]\nstyle='rimz'\n[keys.bind.normal]\n\"Alt+x\"='none'\n\
         \"Alt+y\"={run='rimz config set sidebar.focus_key Alt+v'}\n";
    let reloaded_machine: rimz::config::MachineConfig = toml::from_str(reloaded_config).unwrap();
    let reloaded_fp = reloaded_machine.room_keymap().fingerprint();
    assert_ne!(reloaded_fp, initial_fp);
    std::fs::write(&config_path, reloaded_config).unwrap();
    let fixture = room.command();
    let output = std::process::Command::new(&opts.rimz_bin)
        .scrub_session_env()
        .envs(
            fixture
                .get_envs()
                .filter_map(|(key, value)| value.map(|value| (key, value))),
        )
        .env("RIMZ_PRESENCE_PLUGIN", &presence.wasm)
        .arg("reload")
        .bounded_output_within(Duration::from_secs(30))
        .unwrap();
    assert!(
        output.status.success(),
        "reload failed; stdout: {}; stderr: {}",
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr),
    );
    let reloaded_keys = poll_until(
        SPAWN_TIMEOUT,
        || {
            Ok(rimz::mux::room_settings::applied_keys(
                &opts.runtime,
                MuxName::Zellij,
            ))
        },
        |record| {
            record
                .as_ref()
                .is_some_and(|record| record.applied.fingerprint == reloaded_fp)
        },
        "reload plugin echo updates Zellij applied-keys record to new fingerprint",
    )
    .expect("applied keys record after reload");
    assert_eq!(
        reloaded_keys.sent_fingerprint.as_deref(),
        Some(reloaded_fp.as_str())
    );
    let focus_key = || {
        let config = std::fs::read_to_string(&config_path).map_err(|err| err.to_string())?;
        toml::from_str::<rimz::config::MachineConfig>(&config)
            .map(|config| config.sidebar.focus_key)
            .map_err(|err| err.to_string())
    };
    first.press_alt('y');
    poll_until(
        SPAWN_TIMEOUT,
        focus_key,
        |key| key == "Alt+v",
        "reload installs the replacement keymap on the attached client",
    );
    let cwd = room.path().join("tab cwd");
    std::fs::create_dir(&cwd).unwrap();
    let before: BTreeSet<_> = work_pane_geometry(room.path(), room.name())
        .into_iter()
        .map(|pane| pane.id)
        .collect();
    let unbound_input = room.path().join("unbound-key");
    let receiver = format!(
        "cat > {}; exec sleep 600",
        sh_quote(&unbound_input.display().to_string())
    );
    let output = room.action(&[
        "new-pane",
        "--cwd",
        cwd.to_str().unwrap(),
        "--",
        "sh",
        "-c",
        &receiver,
    ]);
    assert!(output.status.success(), "receiver spawn: {output:?}");
    poll_until(
        SPAWN_TIMEOUT,
        || Ok(unbound_input.exists()),
        |ready| *ready,
        "removed-chord input receiver",
    );
    let source = work_pane_geometry(room.path(), room.name())
        .into_iter()
        .find(|pane| !before.contains(&pane.id))
        .unwrap();
    let source = PaneId::from_parts(MuxName::Zellij, format!("terminal_{}", source.id));
    first.press_alt_until(
        'l',
        &source,
        "removed-chord receiver and tab.new source pane",
    );
    first.press_alt('x');
    first.send(b"\n");
    poll_until(
        SPAWN_TIMEOUT,
        || std::fs::read(&unbound_input).map_err(|err| err.to_string()),
        |input| input == b"\x1bx\n",
        "reload unbinds Alt+x so it reaches the pane",
    );
    first.send(b"\x04");
    assert_eq!(
        focus_key().unwrap(),
        "Alt+v",
        "clear-defaults must drop the removed chord"
    );

    let before = PaneSnapshot::expect(room.path(), room.name()).tab_ids();
    first.press_alt('t');
    let after = poll_until(
        SPAWN_TIMEOUT,
        || list_panes(room.path(), room.name()),
        |snapshot| snapshot.tab_ids().iter().any(|id| !before.contains(id)),
        "tab.new opens a fresh tab",
    );
    let target = after
        .panes
        .iter()
        .find(|pane| pane.is_live_terminal() && !before.contains(&pane.tab_id))
        .unwrap();
    let target = PaneId::from_parts(MuxName::Zellij, format!("terminal_{}", target.id));
    first.wait_until_focused(&target, "tab.new target pane");
    first.assert_input_reaches(&target, "tab.new target pane");
    let marker = room.path().join("new-tab-cwd");
    first.send_line(&format!(
        "pwd > {}",
        sh_quote(&marker.display().to_string())
    ));
    poll_until(
        SPAWN_TIMEOUT,
        || std::fs::read_to_string(&marker).map_err(|err| err.to_string()),
        |observed| observed.trim() == cwd.to_str().unwrap(),
        "tab.new inherits the focused pane cwd",
    );
}

#[test]
fn zellij_keymap_holds_pane_mode_across_motions_and_exits_to_normal() {
    use rimz::mux::ClientFocusOptions;
    use rimz::pane::RoomMode;
    use std::collections::BTreeMap;

    require_zellij!();
    let room = LiveZellijSession::new("zellij-keys");
    let zellij_config = room.path().join(".config/zellij/config.kdl");
    std::fs::write(
        &zellij_config,
        format!(
            "{}\ndefault_mode \"locked\"\n",
            std::fs::read_to_string(&zellij_config).unwrap()
        ),
    )
    .unwrap();
    let wasm = presence_wasm_artifact();
    seed_presence_permissions(room.path(), &wasm);
    let real_rimz = crate::common::cargo_bin("rimz", env!("CARGO_BIN_EXE_rimz"));
    let mut opts = sidebar_opts(room.name(), room.path(), real_rimz.clone(), 120);
    opts.workspace_id = WorkspaceId::from_project_root(room.path());
    let state = rimz::StatePaths::for_project_root_under(room.path(), room.path()).unwrap();
    opts.runtime = rimz::RuntimePaths::for_state_under(&state, room.path());
    publish_room_bin(room.path(), &opts);
    let machine: rimz::config::MachineConfig =
        toml::from_str("[room]\nstyle='rimz'\n[keys]\nkeymap='zellij'").unwrap();
    let presence = rimz::mux::PresencePluginOptions {
        session_name: room.name().to_owned(),
        workspace_id: opts.workspace_id,
        wasm,
        rimz_bin: real_rimz,
        keymap: machine.room_keymap(),
        project_root: room.path().to_path_buf(),
        session_options: Vec::new(),
    };
    let mut client = AttachedClient::create_and_attach(&room, 120, 40);
    room.backend()
        .converge_presence_plugin_for(&presence)
        .unwrap();
    let id = client.view().clients[0].client_id.clone();
    let wait_modes = |expected: BTreeMap<_, RoomMode>| {
        let context = format!("client-local room modes {expected:?}");
        poll_until(
            SPAWN_TIMEOUT,
            || {
                room.backend()
                    .client_view(ClientFocusOptions {
                        session_name: Some(room.name().to_owned()),
                        ..Default::default()
                    })
                    .map_err(|err| err.to_string())
            },
            |view| view.presence.client_modes == expected,
            &context,
        )
    };
    client.send(b"\x07");
    wait_modes([(id.clone(), RoomMode::Prefix)].into());
    client.send(b"p");
    wait_modes([(id.clone(), RoomMode::Pane)].into());
    client.send(b"h");
    std::thread::sleep(Duration::from_millis(500));
    wait_modes([(id, RoomMode::Pane)].into());
    client.send(b"\x1b");
    wait_modes(BTreeMap::new());
}

#[test]
fn keyless_reattach_cross_tab_sidebar_focus_lands_via_presence_pipe() {
    use rimz::mux::ClientFocusOptions;

    require_zellij!();
    let room = LiveZellijSession::new("keyless-focus");
    let wasm = presence_wasm_artifact();
    seed_presence_permissions(room.path(), &wasm);
    let cwd = TempDir::new().unwrap();
    let binary = crate::common::cargo_bin("rimz", env!("CARGO_BIN_EXE_rimz"));
    let mut opts = sidebar_opts(room.name(), cwd.path(), binary, 160);
    opts.workspace_id = WorkspaceId::from_project_root(cwd.path());
    opts.extra_env.insert(
        "RIMZ_PRESENCE_PLUGIN".to_owned(),
        wasm.display().to_string(),
    );
    publish_room_bin(room.path(), &opts);
    opts.runtime = rimz::RuntimePaths::under(opts.workspace_id.clone(), room.path()).unwrap();
    let state = rimz::StatePaths::for_project_root_under(cwd.path(), room.path()).unwrap();
    room.backend().open_sidebar(&opts, &[]).unwrap();
    wait_for_pane_count(room.path(), room.name(), 2);

    let mut first = AttachedClient::attach(&room, 160, 40);
    let presence = rimz::mux::PresencePluginOptions {
        session_name: room.name().to_owned(),
        workspace_id: opts.workspace_id.clone(),
        wasm: wasm.clone(),
        rimz_bin: state.room_bin.clone(),
        keymap: Default::default(),
        project_root: cwd.path().to_path_buf(),
        session_options: zellij::zellij_session_options(&opts.config.zellij),
    };
    room.backend()
        .converge_presence_plugin_for(&presence)
        .unwrap();

    let before_tabs = PaneSnapshot::expect(room.path(), room.name()).tab_ids();
    room.backend()
        .open_tab(&TabOptions {
            env: Default::default(),
            title: "target".to_owned(),
            panes: crate::backend::shared_view::agent_layout(room.path()),
            focus: false,
            after: None,
            sidebar: opts.clone(),
        })
        .unwrap();
    let snapshot = PaneSnapshot::expect(room.path(), room.name());
    let birth_work = snapshot
        .panes
        .iter()
        .find(|pane| {
            pane.is_live_terminal() && !pane.is_sidebar() && before_tabs.contains(&pane.tab_id)
        })
        .expect("birth work pane")
        .pane_ref(room.name())
        .pane_id;
    let target_ref = snapshot
        .panes
        .iter()
        .find(|pane| {
            pane.is_live_terminal() && !pane.is_sidebar() && !before_tabs.contains(&pane.tab_id)
        })
        .expect("cross-tab work pane")
        .pane_ref(room.name());
    let target_work = target_ref.pane_id.clone();
    crate::backend::shared_view::seed_agents(&state, &[target_ref], cwd.path());

    // Put the first client on tab 1's work pane, then detach so Zellij clears
    // its last-active client record (and unloads client-scoped plugins on 0.46+).
    first.send(b"\x07");
    first.go_to_tab(1);
    first.press_alt_until('l', &birth_work, "birth work pane before detach");
    drop(first);
    wait_for_human_client_count(room.backend(), room.name(), 0);

    // Re-attach a fresh client and send ZERO keys to it.
    let mut reattached = AttachedClient::attach(&room, 160, 40);
    let client_id = reattached.view().clients[0].client_id.clone();
    // Wait until the re-attached client's presence replica has loaded and
    // published a fresh topology cache carrying this client id.
    poll_until(
        SPAWN_TIMEOUT,
        || {
            Ok(rimz::mux::zellij::pane_topology::read_pane_topology_cache(
                &opts.runtime,
                room.name(),
            ))
        },
        |cache| {
            cache.as_ref().is_some_and(|cache| {
                cache.writer.is_some()
                    && cache.clients.as_ref().is_some_and(|clients| {
                        clients
                            .views
                            .iter()
                            .any(|view| rimz::ids::MuxClientId::Zellij(view.client_id) == client_id)
                    })
            })
        },
        "re-attached presence replica publishes topology for the new client",
    );
    let screen = crate::backend::shared_view::wait_screen(
        || reattached.screen(),
        |screen| screen.contains("view-card-00"),
        "re-attached sidebar renders cross-tab target card",
    );
    let row = screen
        .lines()
        .position(|line| line.contains("view-card-00"))
        .expect("card row")
        + 1;

    // Click the cross-tab card with SGR mouse bytes alone (no keystroke).
    reattached.send(format!("\x1b[<0;2;{row}M\x1b[<0;2;{row}m").as_bytes());
    let landed = poll_until(
        SPAWN_TIMEOUT,
        || {
            room.backend()
                .client_view(ClientFocusOptions {
                    session_name: Some(room.name().to_owned()),
                    ..Default::default()
                })
                .map_err(|err| err.to_string())
        },
        |view| {
            view.clients
                .iter()
                .any(|client| client.client_id == client_id && client.pane_id == target_work)
        },
        "key-less re-attached client lands on cross-tab target pane after sidebar click",
    );
    assert_eq!(landed.clients.len(), 1);
    assert_eq!(landed.clients[0].pane_id, target_work);
}

#[test]
fn two_clients_focus_pane_from_moves_only_client_on_source_sidebar() {
    use rimz::mux::ClientFocusOptions;

    require_zellij!();
    let room = LiveZellijSession::new("two-client-focus");
    let wasm = presence_wasm_artifact();
    seed_presence_permissions(room.path(), &wasm);
    let cwd = TempDir::new().unwrap();
    let binary = crate::common::cargo_bin("rimz", env!("CARGO_BIN_EXE_rimz"));
    let mut opts = sidebar_opts(room.name(), cwd.path(), binary, 160);
    opts.workspace_id = WorkspaceId::from_project_root(cwd.path());
    opts.extra_env.insert(
        "RIMZ_PRESENCE_PLUGIN".to_owned(),
        wasm.display().to_string(),
    );
    publish_room_bin(room.path(), &opts);
    opts.runtime = rimz::RuntimePaths::under(opts.workspace_id.clone(), room.path()).unwrap();
    let state = rimz::StatePaths::for_project_root_under(cwd.path(), room.path()).unwrap();
    room.backend().open_sidebar(&opts, &[]).unwrap();
    wait_for_pane_count(room.path(), room.name(), 2);

    let mut first = AttachedClient::attach(&room, 160, 40);
    let presence = rimz::mux::PresencePluginOptions {
        session_name: room.name().to_owned(),
        workspace_id: opts.workspace_id.clone(),
        wasm: wasm.clone(),
        rimz_bin: state.room_bin.clone(),
        keymap: Default::default(),
        project_root: cwd.path().to_path_buf(),
        session_options: zellij::zellij_session_options(&opts.config.zellij),
    };
    room.backend()
        .converge_presence_plugin_for(&presence)
        .unwrap();

    let before_tabs = PaneSnapshot::expect(room.path(), room.name()).tab_ids();
    room.backend()
        .open_tab(&TabOptions {
            env: Default::default(),
            title: "target".to_owned(),
            panes: crate::backend::shared_view::agent_layout(room.path()),
            focus: false,
            after: None,
            sidebar: opts.clone(),
        })
        .unwrap();
    let snapshot = PaneSnapshot::expect(room.path(), room.name());
    let birth_sidebar = snapshot
        .panes
        .iter()
        .find(|pane| pane.is_sidebar() && before_tabs.contains(&pane.tab_id))
        .expect("birth sidebar")
        .pane_ref(room.name())
        .pane_id;
    let birth_work = snapshot
        .panes
        .iter()
        .find(|pane| {
            pane.is_live_terminal() && !pane.is_sidebar() && before_tabs.contains(&pane.tab_id)
        })
        .expect("birth work pane")
        .pane_ref(room.name())
        .pane_id;
    let target_sidebar = snapshot
        .panes
        .iter()
        .find(|pane| pane.is_sidebar() && !before_tabs.contains(&pane.tab_id))
        .expect("target sidebar")
        .pane_ref(room.name())
        .pane_id;
    let target_work = snapshot
        .panes
        .iter()
        .find(|pane| {
            pane.is_live_terminal() && !pane.is_sidebar() && !before_tabs.contains(&pane.tab_id)
        })
        .expect("target work pane")
        .pane_ref(room.name())
        .pane_id;

    // Client 1 focuses tab 1's sidebar; client 2 attaches and focuses tab 1's work pane.
    let first_id = first.view().clients[0].client_id.clone();
    first.send(b"\x07");
    first.go_to_tab(1);
    first.press_alt_until('h', &birth_sidebar, "first client on birth sidebar");

    let mut second = AttachedClient::attach_beside(&room, 160, 40, 1);
    let second_id = second
        .view()
        .clients
        .into_iter()
        .find(|client| client.client_id != first_id)
        .expect("second distinct client id")
        .client_id;
    second.send(b"\x07");
    second.go_to_tab(1);
    second.press_alt_until('l', &birth_work, "second client on birth work pane");

    // Ensure both clients are in the expected panes before dispatching.
    let before = poll_until(
        SPAWN_TIMEOUT,
        || {
            room.backend()
                .client_view(ClientFocusOptions {
                    session_name: Some(room.name().to_owned()),
                    ..Default::default()
                })
                .map_err(|err| err.to_string())
        },
        |view| {
            view.clients
                .iter()
                .any(|c| c.client_id == first_id && c.pane_id == birth_sidebar)
                && view
                    .clients
                    .iter()
                    .any(|c| c.client_id == second_id && c.pane_id == birth_work)
        },
        "two clients positioned on sidebar and work pane",
    );
    assert_eq!(before.clients.len(), 2);

    // Focus cross-tab from `birth_sidebar`: ONLY client 1 (on `birth_sidebar`) moves.
    room.backend()
        .focus_pane_from(&target_work, &birth_sidebar, room.name(), &opts.runtime)
        .expect("focus_pane_from via presence pipe");
    let after = poll_until(
        SPAWN_TIMEOUT,
        || {
            room.backend()
                .client_view(ClientFocusOptions {
                    session_name: Some(room.name().to_owned()),
                    ..Default::default()
                })
                .map_err(|err| err.to_string())
        },
        |view| {
            view.clients
                .iter()
                .any(|c| c.client_id == first_id && c.pane_id == target_work)
        },
        "client on source sidebar moves cross-tab to target work pane",
    );
    let second_pane = after
        .clients
        .iter()
        .find(|c| c.client_id == second_id)
        .expect("second client still attached")
        .pane_id
        .clone();
    assert_eq!(
        second_pane, birth_work,
        "client focused on another pane must stay put; clients: {:?}",
        after.clients
    );

    // A pipe naming a source sidebar nobody is focused on moves neither client.
    room.backend()
        .focus_pane_from(&birth_work, &target_sidebar, room.name(), &opts.runtime)
        .expect("non-matching focus_pane_from succeeds at pipe level");
    std::thread::sleep(Duration::from_millis(300));
    let steady = room
        .backend()
        .client_view(ClientFocusOptions {
            session_name: Some(room.name().to_owned()),
            ..Default::default()
        })
        .expect("list-clients after non-matching focus pipe");
    assert!(
        steady
            .clients
            .iter()
            .any(|c| c.client_id == first_id && c.pane_id == target_work),
        "first client stays on target_work: {:?}",
        steady.clients
    );
    assert!(
        steady
            .clients
            .iter()
            .any(|c| c.client_id == second_id && c.pane_id == birth_work),
        "second client stays on birth_work: {:?}",
        steady.clients
    );
}
