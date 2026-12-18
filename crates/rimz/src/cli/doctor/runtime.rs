use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::fs;
use std::path::{Path, PathBuf};

use rimz::agents::runtime_control::{self, RuntimeControlLiveness, RuntimeControlReadiness};
use rimz::config::{ColorDepth, HistoryRetention, MachineConfig, ThemeMode};
use rimz::disk::{paths::Class, usage::FolderStorage};
use rimz::ids::MuxName;
use rimz::mux::{
    MuxBackend, SessionHealth, binaries,
    tmux::{self as tmux_mod, MIN_TMUX_VERSION},
    zellij::{self as zellij_mod, MIN_ZELLIJ_VERSION, pane_topology},
};
use rimz::remote_control::RemoteControlHost;
use rimz::sidebar_pane::ZellijKittySupport;
use rimz::store::event::SessionDeathCause;
use rimz::{RuntimePaths, StatePaths};

use super::model;

const TOPOLOGY_CONFLICT_FRESH_MS: u64 = 10 * 60 * 1000;
const UNSWEPT_FOLDER_ENTRY_LIMIT: u64 = 150_000;

pub(super) fn collect_terminal() -> model::Terminal {
    let theme_mode = MachineConfig::load()
        .map(|config| config.theme.effective_theme_mode())
        .unwrap_or_default();
    let signals = rimz::tui::TruecolorSignals::detect();
    let truecolor_advertised = signals.truecolor();
    let depth = theme_mode.depth(truecolor_advertised);
    let resolved_depth = match depth {
        ColorDepth::Truecolor => "truecolor",
        ColorDepth::Indexed => "256",
    };
    let fix = (theme_mode == ThemeMode::Auto && !truecolor_advertised)
        .then(|| "set `[theme] mode = \"truecolor\"` to force RGB".to_owned());
    model::Terminal {
        theme_mode,
        truecolor_advertised,
        resolved_depth,
        colorterm: signals.colorterm,
        term: signals.term,
        terminfo_truecolor: signals.terminfo,
        fix,
    }
}

pub(super) fn collect_host() -> model::Host {
    let uid = nix::unistd::Uid::current().as_raw();
    model::Host {
        user: rimz::proc::user_name(uid),
        uid,
        binary: std::env::current_exe()
            .ok()
            .map(|path| path.display().to_string()),
    }
}

pub(super) fn collect_storage(ws: Option<&rimz::ResolvedWorkspace>) -> model::Storage {
    let paths = ws.and_then(|ws| StatePaths::for_project_root(&ws.project_root).ok());
    let disk_usage = rimz::disk::usage::measure(paths.as_ref());
    let config = crate::cli::machine_config();
    model::Storage {
        total_bytes: disk_usage.total_bytes(),
        roots: disk_usage
            .roots
            .into_iter()
            .map(|root| model::StorageRootView {
                label: root.kind.label(),
                path: root.path.display().to_string(),
                bytes: root.bytes,
                present: root.present,
            })
            .collect(),
        room: disk_usage.room.map(|room| model::StorageRoomView {
            path: room.path.display().to_string(),
            present: room.present,
            entries: room.entries,
            bytes: room.bytes,
            folders: room
                .folders
                .into_iter()
                .map(|folder| storage_folder(folder, config.gc.team_notes_retention))
                .collect(),
        }),
    }
}

fn storage_folder(folder: FolderStorage, retention: HistoryRetention) -> model::StorageFolderView {
    let never_swept = rimz::store::gc::never_swept(folder.class, retention);
    let path = folder.path.display().to_string();
    let fix = (never_swept && folder.entries > UNSWEPT_FOLDER_ENTRY_LIMIT).then(|| {
        let remedy = match folder.class {
            Class::Shared => "remove by hand what no agent still needs",
            Class::Cache => {
                "this cache is rebuildable; `rimz reset` clears it \
                 but restarts the room with no agents"
            }
            Class::TeamNotes => {
                "set a duration with `rimz config set gc.team_notes_retention 30d`, \
                 or delete old runs by hand"
            }
            // never_swept admits only these three state classes.
            _ => unreachable!("only unswept state classes need a remedy"),
        };
        let largest = folder.largest.as_ref().map_or_else(String::new, |largest| {
            format!(
                "; largest subfolder: {path}/{} ({} entries)",
                largest.name.to_string_lossy(),
                largest.entries
            )
        });
        format!("inspect {path}{largest}; {remedy}")
    });
    model::StorageFolderView {
        name: folder.class.dir_name(),
        path,
        present: folder.present,
        entries: folder.entries,
        bytes: folder.bytes,
        never_swept,
        largest: folder.largest.map(|largest| model::StorageLargestView {
            name: largest.name.to_string_lossy().into_owned(),
            entries: largest.entries,
        }),
        fix,
    }
}

pub(super) fn collect_temp_units(audit: bool) -> model::Probe<rimz::harness::tmp_floor::TempUnits> {
    match MachineConfig::load()
        .map_err(|error| error.to_string())
        .and_then(|config| {
            rimz::harness::tmp_floor::inspect(&config.gc, audit).map_err(|error| error.to_string())
        }) {
        Ok(report) => model::Probe::Ready(report),
        Err(error) => model::Probe::Unavailable {
            error,
            diagnosis: None,
        },
    }
}

pub(super) fn collect_last_incident(
    ws: &rimz::ResolvedWorkspace,
    cleared_at: Option<jiff::Timestamp>,
) -> Option<model::LastIncident> {
    let paths = StatePaths::for_project_root(&ws.project_root).ok()?;
    let marker: rimz::store::event::LastDeathMarker =
        serde_json::from_slice(&fs::read(&paths.last_death_marker).ok()?).ok()?;
    if cleared_at.is_some_and(|cleared_at| marker.at <= cleared_at) {
        return None;
    }
    let forensics = (marker.cause == SessionDeathCause::Crash)
        .then(|| newest_crash_archive(&paths.crashes_dir))
        .flatten()
        .map(|path| path.display().to_string());
    let lost_agents = marker
        .lost_agents
        .iter()
        .map(|agent| model::IncidentAgent {
            kind: agent.kind.as_str().to_owned(),
            name: agent.name.clone(),
            agent_id: agent.agent_id.as_str().to_owned(),
        })
        .collect();
    Some(model::LastIncident {
        cause: marker.cause.as_str(),
        at: marker.at,
        lost_agents,
        recovered: marker.recovered,
        forensics,
    })
}

fn newest_crash_archive(crashes_dir: &Path) -> Option<PathBuf> {
    fs::read_dir(crashes_dir)
        .ok()?
        .filter_map(std::result::Result::ok)
        .filter(|entry| entry.file_type().is_ok_and(|kind| kind.is_dir()))
        .map(|entry| entry.path())
        .max_by_key(|path| path.file_name().map(std::ffi::OsStr::to_owned))
}

/// The multiplexer section: which backend RimZ detected, its version, floor, and
/// server socket; once a workspace resolves, its session, duplicate-session, and
/// presence health.
pub(super) fn collect_mux(
    mux_hint: Option<MuxName>,
    ws: Option<&rimz::ResolvedWorkspace>,
    history_cleared_at: Option<jiff::Timestamp>,
    log_text: super::mux_log::LogText,
) -> model::Probe<model::Mux> {
    let mux = match rimz::mux::auto_detect_backend(mux_hint) {
        Ok(mux) => mux,
        Err(err) => {
            return model::Probe::Unavailable {
                diagnosis: None,
                error: err.to_string(),
            };
        }
    };
    let backend = rimz::mux::backend_for(mux);
    let version = match backend.version() {
        Ok(version) if !version.is_empty() => model::Version::Reported { version },
        Ok(_) => model::Version::Unknown,
        Err(err) => model::Version::Unavailable {
            error: err.to_string(),
        },
    };
    let capabilities = match mux {
        MuxName::Zellij => model::Capabilities::Zellij(collect_zellij_capabilities()),
        MuxName::Tmux => model::Capabilities::Tmux(collect_tmux_capabilities()),
    };
    let binaries = collect_mux_binaries(mux);
    let log = super::mux_log::collect(mux, history_cleared_at, log_text);
    let mut report = model::Mux {
        name: mux,
        version,
        capabilities,
        binaries,
        log,
        room: None,
        room_keys: None,
        presence_plugins: None,
        zellij_socket: None,
        socket: None,
        legacy_session: None,
        session_health: None,
        duplicate_sessions: None,
        presence: None,
        topology_writer: None,
        // Disabled web commands refuse to run, so missing ttyd is not a finding.
        ttyd: crate::cli::machine_config().web.enabled.then(collect_ttyd),
    };
    if mux == MuxName::Tmux {
        report.socket = Some(tmux_mod::managed_server_socket_path().display().to_string());
    }
    if let Some(ws) = ws {
        let ownership = rimz::room::session::probe_room_ownership(mux, &ws.session_name);
        report.room = Some(room_view(&ws.session_name, &ownership));
        if let Some(room) = &mut report.room {
            let state = StatePaths::for_project_root(&ws.project_root).ok();
            room.skipped = state
                .as_ref()
                .and_then(|state| {
                    rimz::workspace::record::read_optional(&state.workspace_record)
                        .ok()
                        .flatten()
                })
                .map_or_else(Vec::new, |record| record.skipped);
            room.agent_shell = crate::cli::machine_config()
                .agents
                .shell
                .as_ref()
                .map(|shell| {
                    rimz::harness::launch::resolve_agent_shell(
                        shell,
                        state.as_ref().map(|state| state.workspace_record.as_path()),
                    )
                })
                .filter(|shell| shell.is_bare_name())
                .map(|shell| model::AgentShellLookup {
                    name: shell.name.display().to_string(),
                    path: shell.selected_path().map(|path| path.display().to_string()),
                    saved: shell.saved,
                    missing_saved_path: shell
                        .missing_saved_path()
                        .map(|path| path.display().to_string()),
                    also_on_path: rimz::proc::path_copies(
                        shell.name.as_os_str(),
                        shell.selected_path(),
                    )
                    .into_iter()
                    .map(|(path, _)| path.display().to_string())
                    .collect(),
                });
        }
        if mux == MuxName::Tmux {
            report.legacy_session =
                tmux_mod::legacy_session_conflict(&ws.session_name).map(|conflict| {
                    model::LegacySession {
                        session: conflict.session.clone(),
                        socket: conflict.socket.display().to_string(),
                        fix: conflict.recovery_command(),
                    }
                });
        }
        if mux == MuxName::Zellij {
            report.zellij_socket = Some(collect_zellij_socket_headroom(ws));
        }
        if matches!(
            ownership.selected_state(),
            rimz::room::session::BackendRoomState::Live
                | rimz::room::session::BackendRoomState::Exited
        ) {
            report.session_health =
                Some(collect_session_health(backend.as_ref(), &ws.session_name));
        }
        if matches!(
            ownership.selected_state(),
            rimz::room::session::BackendRoomState::Live
        ) {
            report.room_keys = collect_room_keys(ws, mux);
        }
        report.duplicate_sessions = Some(collect_duplicate_sessions(ws, mux));
        report.presence = Some(collect_presence(ws, mux, &ownership));
        if mux == MuxName::Zellij {
            report.topology_writer = collect_topology_writer(ws);
            if matches!(
                ownership.selected_state(),
                rimz::room::session::BackendRoomState::Live
            ) {
                report.presence_plugins = collect_plugin_presence(ws);
            }
        }
    }
    model::Probe::Ready(report)
}

fn collect_room_keys(ws: &rimz::ResolvedWorkspace, mux: MuxName) -> Option<model::RoomKeys> {
    let runtime = RuntimePaths::for_project_root(&ws.project_root).ok()?;
    let record = rimz::mux::room_settings::applied_keys(&runtime, mux)?;
    let saved = crate::cli::machine_config().room_keymap();
    let checked_at_ms = rimz::utils::time::unix_now_ms();
    let state = room_keys_view(record.state(&saved.fingerprint(), checked_at_ms), || {
        rimz::mux::room_settings::keys_wait_for_a_client(mux, &ws.session_name)
    });
    Some(model::RoomKeys {
        saved: saved.label(),
        bound: record.applied.label(),
        state,
        checked_at_ms,
    })
}

fn room_keys_view(
    state: rimz::mux::room_settings::RoomKeysState,
    keys_wait_for_a_client: impl FnOnce() -> bool,
) -> model::RoomKeysState {
    use rimz::mux::room_settings::RoomKeysState;

    match state {
        RoomKeysState::Bound => model::RoomKeysState::Bound,
        RoomKeysState::Pending => model::RoomKeysState::Pending,
        RoomKeysState::JustSent { sent_at_ms, .. } => model::RoomKeysState::JustSent { sent_at_ms },
        RoomKeysState::NotTaken { .. } if keys_wait_for_a_client() => {
            model::RoomKeysState::AwaitingClient
        }
        RoomKeysState::NotTaken { sent_at_ms } => model::RoomKeysState::NotTaken { sent_at_ms },
    }
}

fn room_view(session_name: &str, ownership: &rimz::room::session::RoomOwnership) -> model::Room {
    model::Room {
        skipped: Vec::new(),
        agent_shell: None,
        session_name: session_name.to_owned(),
        selected_state: room_state_view(ownership.selected_state()),
        live_on: ownership.live_on(),
        conflict: ownership.conflict(),
        zellij: room_state_view(&ownership.zellij),
        tmux: room_state_view(&ownership.tmux),
    }
}

fn room_state_view(state: &rimz::room::session::BackendRoomState) -> model::RoomState {
    match state {
        rimz::room::session::BackendRoomState::Live => model::RoomState::Live,
        rimz::room::session::BackendRoomState::Exited => model::RoomState::Exited,
        rimz::room::session::BackendRoomState::Absent => model::RoomState::Absent,
        rimz::room::session::BackendRoomState::Unavailable { error } => {
            model::RoomState::Unavailable {
                error: error.clone(),
            }
        }
    }
}

pub(super) fn collect_sandbox() -> model::Sandbox {
    let machine = crate::cli::machine_config();
    let diagnostic = rimz::sandbox::diagnose();
    model::Sandbox {
        mode: machine.agents.isolation,
        scoped_fallbacks: machine.notices.scoped_fallbacks.clone(),
        path: diagnostic.path,
        version: diagnostic.version,
        error: diagnostic.error,
    }
}

fn collect_ttyd() -> model::Probe<model::TtydWeb> {
    match rimz::web::ttyd_diagnostic() {
        Ok(diagnostic) => model::Probe::Ready(model::TtydWeb {
            path: diagnostic.path.display().to_string(),
            version: diagnostic.version,
        }),
        Err(err) => model::Probe::Unavailable {
            diagnosis: None,
            error: err.to_string(),
        },
    }
}

fn collect_mux_binaries(mux: MuxName) -> model::MuxBinaries {
    let scan = binaries::scan(mux);
    let mut installs = scan.installs.into_iter();
    let active = installs.next().map(binary_row);
    let duplicates = installs.map(binary_row).collect();
    let server_mismatches = scan
        .servers
        .into_iter()
        .filter(|server| !server.matches_active)
        .map(|server| model::ServerMismatchRow {
            pid: server.pid,
            exe: server.exe.display().to_string(),
            deleted: server.deleted,
        })
        .collect();
    model::MuxBinaries {
        active,
        duplicates,
        server_mismatches,
    }
}

fn binary_row(install: binaries::BinaryInstall) -> model::MuxBinaryRow {
    model::MuxBinaryRow {
        path: install.path.display().to_string(),
        version: install.version,
    }
}

fn collect_plugin_presence(
    ws: &rimz::ResolvedWorkspace,
) -> Option<model::Probe<model::PresencePlugins>> {
    let runtime = RuntimePaths::for_project_root(&ws.project_root).ok()?;
    let state = StatePaths::for_project_root(&ws.project_root).ok()?;
    let now_ms = rimz::utils::time::unix_now_ms();
    let cache = pane_topology::read_pane_topology_cache(&runtime, &ws.session_name);
    let cache_writer = cache.as_ref().and_then(|cache| cache.writer.as_ref());
    let conflict = fresh_topology_writer_conflict(&runtime, cache_writer, now_ms);
    let desired = pane_topology::read_presence_desired(&runtime);
    presence_plugins_view(
        zellij_mod::live_presence_plugin_ids(&ws.session_name).map_err(|err| err.to_string()),
        rimz::diag::plugin_presence::recent_generations(&state.root, &ws.session_name),
        cache.as_ref(),
        conflict.as_ref(),
        desired.as_ref(),
        rimz::diag::plugin_presence::history_paths(&state.root)
            .into_iter()
            .map(|path| path.display().to_string())
            .collect(),
        now_ms,
    )
}

fn presence_plugins_view(
    live: Result<Vec<u32>, String>,
    spans: Vec<rimz::diag::plugin_presence::PluginPresenceSpan>,
    cache: Option<&pane_topology::PaneTopologyCache>,
    conflict: Option<&rimz::sidebar::presence::TopologyWriterConflict>,
    desired: Option<&pane_topology::PresenceDesired>,
    history: Vec<String>,
    now_ms: u64,
) -> Option<model::Probe<model::PresencePlugins>> {
    let live_ids = match live {
        Ok(ids) => ids,
        Err(error) => {
            return Some(model::Probe::Unavailable {
                error,
                diagnosis: None,
            });
        }
    };
    let active_writer = cache
        .filter(|cache| pane_topology::pane_topology_cache_is_fresh(cache, now_ms, None))
        .and_then(|cache| cache.writer.as_ref());
    let rejected_writer = conflict.and_then(|conflict| conflict.stale_writer.as_ref());
    let mut spans_by_id = HashMap::<u32, Vec<_>>::new();
    for span in spans {
        spans_by_id.entry(span.plugin_id).or_default().push(span);
    }

    let mut rows = live_ids
        .into_iter()
        .map(|plugin_id| {
            let active = active_writer.filter(|writer| writer.plugin_id == plugin_id);
            let rejected = rejected_writer.filter(|writer| writer.plugin_id == plugin_id);
            let span = if let Some(active) = active {
                spans_by_id.get(&plugin_id).and_then(|spans| {
                    spans
                        .iter()
                        .find(|span| span.loaded_at_ms == active.loaded_at_ms)
                })
            } else {
                spans_by_id
                    .get(&plugin_id)
                    .and_then(|spans| spans.iter().max_by_key(|span| span.loaded_at_ms))
            };
            let writer = active.or_else(|| {
                rejected.filter(|writer| {
                    span.is_none_or(|span| span.loaded_at_ms == writer.loaded_at_ms)
                })
            });
            let loaded_at_ms = span
                .map(|span| span.loaded_at_ms)
                .or_else(|| writer.map(|writer| writer.loaded_at_ms));
            let build = span
                .and_then(|span| span.build.clone())
                .or_else(|| writer.and_then(|writer| writer.build.clone()));
            let (status, rejected_count) = if active.is_some() {
                (model::PresencePluginStatus::Active, None)
            } else if rejected.is_some() {
                (
                    model::PresencePluginStatus::Rejected,
                    conflict.map(|conflict| conflict.rejected_count),
                )
            } else {
                (model::PresencePluginStatus::Inactive, None)
            };
            let outdated =
                desired.is_some_and(|desired| build.as_deref() != Some(desired.build.as_str()));
            let telemetry = span.map(|span| model::PresencePluginTelemetry {
                sample_count: span.sample_count,
                first_at_ms: span.first_at_ms,
                last_at_ms: span.last_at_ms,
                last_seen_age_secs: now_ms.saturating_sub(span.last_at_ms) / 1000,
                zellij_version: span.zellij_version.clone(),
                page_growth: span.page_growth,
                byte_growth: span.byte_growth,
                commands_completed_delta: span.commands_completed_delta,
                commands_succeeded_delta: span.commands_succeeded_delta,
                stale_writer_rejections_delta: span.stale_writer_rejections_delta,
                topology_failures_delta: span.topology_failures_delta,
                other_failures_delta: span.other_failures_delta,
                last_failure: span.last_failure.as_ref().map(|failure| {
                    model::PresenceCommandFailure {
                        exit_code: failure.exit_code,
                        detail: failure.detail.clone(),
                        at_ms: failure.at_ms,
                    }
                }),
            });
            model::PresencePluginRow {
                plugin_id,
                loaded_at_ms,
                build,
                status,
                rejected_count,
                outdated,
                telemetry,
            }
        })
        .collect::<Vec<_>>();
    rows.sort_by(|left, right| {
        right
            .loaded_at_ms
            .cmp(&left.loaded_at_ms)
            .then_with(|| right.plugin_id.cmp(&left.plugin_id))
    });
    if rows.is_empty() && desired.is_none() {
        return None;
    }
    Some(model::Probe::Ready(model::PresencePlugins {
        desired_build: desired.map(|desired| desired.build.clone()),
        rows,
        history,
    }))
}

fn collect_session_health(
    backend: &dyn MuxBackend,
    session_name: &str,
) -> model::Probe<model::SessionHealth> {
    match backend.probe_session_health(session_name) {
        // `probe_session_health` never returns `Reborn` (it does not mutate).
        Ok(SessionHealth::Healthy | SessionHealth::Reborn) => {
            model::Probe::Ready(model::SessionHealth::Ok)
        }
        Ok(SessionHealth::Stuck) => model::Probe::Ready(model::SessionHealth::Stuck {
            fix: "run `rimz reset` to rebuild".to_owned(),
        }),
        Ok(SessionHealth::Unresponsive) => {
            model::Probe::Ready(model::SessionHealth::Unresponsive {
                fix: "run `rimz reset` to rebuild".to_owned(),
            })
        }
        Err(err) => model::Probe::Unavailable {
            diagnosis: None,
            error: err.to_string(),
        },
    }
}

fn collect_zellij_capabilities() -> model::Probe<model::ZellijCaps> {
    match zellij_mod::capabilities() {
        Ok(caps) => {
            let kitty_graphics = match rimz::sidebar_pane::probe_zellij_kitty(caps.parsed_version) {
                ZellijKittySupport::Supported => model::ZellijKittyGraphics::Supported,
                ZellijKittySupport::Unsupported => model::ZellijKittyGraphics::Unsupported,
                ZellijKittySupport::NoReply => model::ZellijKittyGraphics::NoReply,
                ZellijKittySupport::BelowMinimum => model::ZellijKittyGraphics::BelowMinimum,
                ZellijKittySupport::NotProbed => model::ZellijKittyGraphics::NotProbed,
            };
            let pixel_mode = MachineConfig::load()
                .map(|config| config.theme.display.pixel)
                .unwrap_or_default();
            model::Probe::Ready(model::ZellijCaps {
                meets_min_version: caps.meets_min_version,
                min_version: MIN_ZELLIJ_VERSION,
                kitty_graphics,
                pixel_mode,
            })
        }
        Err(err) => model::Probe::Unavailable {
            diagnosis: None,
            error: err.to_string(),
        },
    }
}

fn collect_tmux_capabilities() -> model::Probe<model::TmuxCaps> {
    match tmux_mod::capabilities() {
        Ok(caps) => model::Probe::Ready(model::TmuxCaps {
            meets_min_version: caps.meets_min_version,
            min_version: MIN_TMUX_VERSION,
            // Popup landed in 3.2; the floor gate covers it.
            popup_supported: caps.popup_supported,
        }),
        Err(err) => model::Probe::Unavailable {
            diagnosis: None,
            error: err.to_string(),
        },
    }
}

fn collect_zellij_socket_headroom(ws: &rimz::ResolvedWorkspace) -> model::ZellijSocket {
    let headroom = zellij_mod::socket_headroom(&ws.session_name);
    let fits = headroom.len < headroom.limit;
    model::ZellijSocket {
        fits,
        len: headroom.len,
        limit: headroom.limit,
        path: headroom.path.display().to_string(),
        fix: (!fits).then(|| "export ZELLIJ_SOCKET_DIR=/tmp/zellij and rerun rimz".to_owned()),
    }
}

/// Live sidebar sessions that share this workspace. Multiple sessions can
/// survive a failed sidebar launch or a pre-lock room, and share runtime caches.
fn collect_duplicate_sessions(
    ws: &rimz::ResolvedWorkspace,
    selected: MuxName,
) -> model::Probe<model::DuplicateSessions> {
    let runtime = match RuntimePaths::for_project_root(&ws.project_root) {
        Ok(runtime) => runtime,
        Err(err) => {
            return model::Probe::Unavailable {
                diagnosis: None,
                error: err.to_string(),
            };
        }
    };
    let heartbeats = match fresh_sidebar_heartbeats_for_doctor(&runtime) {
        Ok(heartbeats) => heartbeats,
        Err(err) => {
            return model::Probe::Unavailable {
                diagnosis: None,
                error: err.to_string(),
            };
        }
    };
    let groups: Vec<model::SidebarGroup> = duplicate_sidebar_session_groups(&heartbeats)
        .into_iter()
        .map(|group| model::SidebarGroup {
            is_current: group.mux == selected && group.session_name == ws.session_name,
            mux: group.mux,
            session_name: group.session_name,
            sidebar_count: group.sidebar_count,
            pane_ids: group.pane_ids,
        })
        .collect();
    let advice = (!groups.is_empty())
        .then(|| "close stale sidebars or retire stale sessions when safe".to_owned());
    model::Probe::Ready(model::DuplicateSessions { groups, advice })
}

#[derive(Clone, Debug, PartialEq, Eq)]
struct SidebarSessionGroup {
    mux: MuxName,
    session_name: String,
    sidebar_count: usize,
    pane_ids: Vec<String>,
}

fn duplicate_sidebar_session_groups(
    heartbeats: &[rimz::wakeup::heartbeat::SidebarHeartbeat],
) -> Vec<SidebarSessionGroup> {
    let mut by_session: BTreeMap<
        (MuxName, String),
        Vec<&rimz::wakeup::heartbeat::SidebarHeartbeat>,
    > = BTreeMap::new();
    for heartbeat in heartbeats {
        by_session
            .entry((heartbeat.mux, heartbeat.session_name.clone()))
            .or_default()
            .push(heartbeat);
    }
    if by_session.len() < 2 {
        return Vec::new();
    }
    by_session
        .into_iter()
        .map(|((mux, session_name), mut heartbeats)| {
            heartbeats
                .sort_by(|left, right| left.instance_id.as_str().cmp(right.instance_id.as_str()));
            let sidebar_count = heartbeats.len();
            let mut pane_ids = heartbeats
                .into_iter()
                .filter_map(|heartbeat| heartbeat.pane_id.as_ref().map(ToString::to_string))
                .collect::<Vec<_>>();
            pane_ids.sort();
            pane_ids.dedup();
            SidebarSessionGroup {
                mux,
                session_name,
                sidebar_count,
                pane_ids,
            }
        })
        .collect()
}

pub(super) fn fresh_sidebar_heartbeats_for_doctor(
    runtime: &RuntimePaths,
) -> std::io::Result<Vec<rimz::wakeup::heartbeat::SidebarHeartbeat>> {
    let fresh = rimz::wakeup::heartbeat::read_fresh_heartbeats(&runtime.heartbeat_dir)?;
    Ok(fresh
        .into_iter()
        .filter_map(|(_, heartbeat)| {
            (heartbeat.workspace_id == runtime.workspace_id).then_some(heartbeat)
        })
        .collect())
}

/// The producer's pane-discovery mode for this workspace — event when the
/// backend's presence channel pokes. Zellij treats a missing plugin as a
/// failed precondition; tmux names whether polling is expected for the current
/// sidebar state.
fn collect_presence(
    ws: &rimz::ResolvedWorkspace,
    mux: MuxName,
    ownership: &rimz::room::session::RoomOwnership,
) -> model::Presence {
    use rimz::sidebar::cache::read_presence_stamp;

    if !matches!(
        ownership.selected_state(),
        rimz::room::session::BackendRoomState::Live
    ) {
        return model::Presence::NotApplicable {
            reason: presence_not_applicable_reason(mux, ownership),
        };
    }

    let runtime = match RuntimePaths::for_project_root(&ws.project_root) {
        Ok(runtime) => runtime,
        Err(err) => {
            return model::Presence::Unavailable {
                error: err.to_string(),
            };
        }
    };
    let stamp = read_presence_stamp(&runtime);
    let age = stamp
        .as_ref()
        .map(|stamp| rimz::utils::time::unix_now_ms().saturating_sub(stamp.written_at_ms));
    if presence_stamp_is_event(stamp.as_ref(), age, mux, &ws.session_name, ownership) {
        return model::Presence::Event {
            poked_secs: age.unwrap_or(0) / 1000,
        };
    }
    if mux == MuxName::Tmux {
        let sidebar_running = fresh_sidebar_heartbeats_for_doctor(&runtime)
            .map(|heartbeats| !heartbeats.is_empty())
            .unwrap_or(true);
        let watch_attached = tmux_watch_client_attached(&ws.session_name);
        return tmux_poll_presence(age, sidebar_running, watch_attached);
    }
    if zellij_mod::presence_plugin_path().is_none() {
        return model::Presence::Unavailable {
            error: "embedded plugin unavailable or could not materialize; reinstall rimz or use the tmux backend"
                .to_owned(),
        };
    }
    let meets_floor = zellij_mod::capabilities().is_ok_and(|caps| caps.meets_min_version);
    if !meets_floor {
        let (maj, min, patch) = zellij_mod::MIN_ZELLIJ_VERSION;
        return model::Presence::Unavailable {
            error: format!(
                "zellij below the RimZ floor; upgrade to >= {maj}.{min}.{patch} or use the tmux backend"
            ),
        };
    }
    let reason = match age {
        Some(age) => format!(
            "last plugin poke {}s ago (plugin gone or `rimz` not runnable from Zellij; \
             reattach or run `rimz reload`)",
            age / 1000,
        ),
        None => "no plugin poke yet (approve the one-time permission prompt in the Zellij session)"
            .to_owned(),
    };
    model::Presence::Unavailable { error: reason }
}

fn presence_not_applicable_reason(
    selected: MuxName,
    ownership: &rimz::room::session::RoomOwnership,
) -> String {
    if let Some(owner) = ownership
        .live_on()
        .into_iter()
        .find(|owner| *owner != selected)
    {
        return format!("this workspace room is live on {owner}, not {selected}");
    }
    match ownership.selected_state() {
        rimz::room::session::BackendRoomState::Exited => {
            format!("this workspace room is exited on {selected}")
        }
        rimz::room::session::BackendRoomState::Absent => {
            format!("this workspace room is absent on {selected}")
        }
        rimz::room::session::BackendRoomState::Unavailable { error } => {
            format!("{selected} room probe unavailable: {error}")
        }
        rimz::room::session::BackendRoomState::Live => {
            unreachable!("caller handles live selected rooms")
        }
    }
}

fn presence_stamp_is_event(
    stamp: Option<&rimz::sidebar::cache::PresenceStamp>,
    age_ms: Option<u64>,
    selected: MuxName,
    session_name: &str,
    ownership: &rimz::room::session::RoomOwnership,
) -> bool {
    if !rimz::sidebar::cache::presence_event_mode(age_ms) {
        return false;
    }
    let Some(stamp) = stamp else {
        return false;
    };
    match stamp.mux {
        Some(mux) => {
            mux == selected
                && stamp
                    .session_name
                    .as_deref()
                    .is_none_or(|stamp_session| stamp_session == session_name)
        }
        None => ownership.legacy_stamp_acceptable(),
    }
}

fn tmux_watch_client_attached(session: &str) -> bool {
    let output = rimz::mux::tmux::managed_cmd()
        .args(["list-clients", "-t", session, "-F", "#{client_flags}"])
        .run()
        .ok();
    let Some(output) = output else {
        return false;
    };
    String::from_utf8_lossy(&output.stdout)
        .lines()
        .any(|line| line.split(',').any(|flag| flag.trim() == "ignore-size"))
}

/// The tmux polling verdict once the presence stamp is not fresh: expected
/// while no sidebar producer runs (the watch starts with the sidebar) or the
/// watch is attached but idle (no keepalive; events re-arm on activity), a
/// warning only while a sidebar runs without a watch client.
fn tmux_poll_presence(
    stamp_age_ms: Option<u64>,
    sidebar_running: bool,
    watch_attached: bool,
) -> model::Presence {
    if watch_attached {
        let age = stamp_age_ms
            .map(|age| format!(", last poke {}s ago", age / 1000))
            .unwrap_or_default();
        return model::Presence::Poll {
            reason: format!(
                "live tmux watch attached, session idle{age}; events resume on activity"
            ),
            expected: true,
            summary: None,
            fix: None,
        };
    }

    if !sidebar_running {
        return model::Presence::Poll {
            reason: "no sidebar running in this workspace; the live pane watch starts with the sidebar (`rimz start`)"
                .to_owned(),
            expected: true,
            summary: None,
            fix: None,
        };
    }

    model::Presence::Poll {
        reason:
            "sidebar running but the live tmux watch is not attached; reattach or run `rimz reload`"
                .to_owned(),
        expected: false,
        summary: Some("sidebar running but the live tmux watch is not attached"),
        fix: Some("reattach or run `rimz reload`"),
    }
}

fn collect_topology_writer(ws: &rimz::ResolvedWorkspace) -> Option<model::TopologyWriterHealth> {
    let recorded_bin = StatePaths::for_project_root(&ws.project_root)
        .ok()
        .and_then(|state| rimz::workspace::record::read(&state.workspace_record).ok())
        .and_then(|record| record.rimz_bin)
        .map(|path| {
            let exists = path.is_file();
            model::RecordedRoomBin {
                path: path.display().to_string(),
                exists,
                fix: (!exists).then(|| "run `rimz reload`".to_owned()),
            }
        });
    let conflict = RuntimePaths::for_project_root(&ws.project_root)
        .ok()
        .and_then(|runtime| {
            let now_ms = rimz::utils::time::unix_now_ms();
            let cache_writer = pane_topology::read_pane_topology_cache(&runtime, &ws.session_name)
                .and_then(|cache| cache.writer);
            fresh_topology_writer_conflict(&runtime, cache_writer.as_ref(), now_ms).map(
                |conflict| model::TopologyWriterConflict {
                    stale: conflict.stale_writer.map(topology_writer_id),
                    accepted: conflict
                        .accepted_writer
                        .or(cache_writer)
                        .map(topology_writer_id),
                    rejected_count: conflict.rejected_count,
                    age_secs: now_ms.saturating_sub(conflict.last_ms) / 1000,
                    fix: "run `rimz reload`".to_owned(),
                },
            )
        });
    (recorded_bin.is_some() || conflict.is_some()).then_some(model::TopologyWriterHealth {
        recorded_bin,
        conflict,
    })
}

fn fresh_topology_writer_conflict(
    runtime: &RuntimePaths,
    cache_writer: Option<&pane_topology::TopologyWriter>,
    now_ms: u64,
) -> Option<rimz::sidebar::presence::TopologyWriterConflict> {
    let conflict = rimz::sidebar::presence::read_topology_writer_conflict(runtime)?;
    if topology_conflict_superseded(cache_writer, conflict.accepted_writer.as_ref())
        || now_ms.saturating_sub(conflict.last_ms) > TOPOLOGY_CONFLICT_FRESH_MS
    {
        return None;
    }
    Some(conflict)
}

fn topology_conflict_superseded(
    cache_writer: Option<&pane_topology::TopologyWriter>,
    accepted_writer: Option<&pane_topology::TopologyWriter>,
) -> bool {
    cache_writer != accepted_writer
}

fn topology_writer_id(writer: pane_topology::TopologyWriter) -> model::TopologyWriterId {
    model::TopologyWriterId {
        plugin_id: writer.plugin_id,
        loaded_at_ms: writer.loaded_at_ms,
    }
}

fn remote_control_status(
    host: RemoteControlHost,
    readiness: &RuntimeControlReadiness,
    liveness: Option<RuntimeControlLiveness>,
) -> (&'static str, bool) {
    use RemoteControlHost::{Claude, Codex};
    use RuntimeControlLiveness::{Down, Up};
    use RuntimeControlReadiness::{Blocked, Disabled, Ready, Uninstalled};

    match (host, readiness, liveness) {
        (Claude, Ready { .. }, Some(Up)) => ("ready, host serving", true),
        (Claude, Ready { .. }, Some(Down)) => {
            ("ready, but the host stopped serving this project", false)
        }
        (Claude, Uninstalled(_), _) => ("enabled, not on PATH", false),
        (Claude, Blocked(_), _) => ("enabled, blocked", false),
        (Codex, Uninstalled(_) | Blocked(_), _) => ("enabled, managed install missing", false),
        (_, Ready { .. } | Disabled, _) => ("ready", true),
    }
}

/// One host's row. A host skipped at birth is off for this room whatever its
/// readiness; its blocker stays visible.
fn remote_agent(
    host: RemoteControlHost,
    readiness: &RuntimeControlReadiness,
    waived: bool,
    liveness: Option<RuntimeControlLiveness>,
) -> model::RemoteAgent {
    if waived {
        return model::RemoteAgent {
            kind: host.kind(),
            detail: "off for this run (skipped at room birth)".to_owned(),
            ready: true,
            blocker: match readiness {
                RuntimeControlReadiness::Blocked(issue) => Some(issue.to_string()),
                _ => None,
            },
        };
    }
    let (detail, ready) = remote_control_status(host, readiness, liveness);
    model::RemoteAgent {
        kind: host.kind(),
        detail: detail.to_owned(),
        ready,
        blocker: None,
    }
}

/// Per-machine remote-control auto-launch posture. Doctor separates installed
/// host blockers from enabled hosts whose agent is not installed.
pub(super) fn collect_remote_control(
    project_root: Option<&std::path::Path>,
) -> model::RemoteControl {
    let machine = match MachineConfig::load() {
        Ok(config) => config,
        Err(err) => {
            return model::RemoteControl::Unavailable {
                diagnosis: err.diagnosis().cloned(),
                error: super::config_file_error_detail(&err, err.diagnosis()),
            };
        }
    };
    let config = &machine.remote_control;
    let mut hosts = [RemoteControlHost::Claude, RemoteControlHost::Codex]
        .into_iter()
        .filter(|host| config.enabled_for(host.kind()))
        .peekable();
    if hosts.peek().is_none() {
        return model::RemoteControl::Off;
    }

    let state = project_root
        .and_then(|root| rimz::workspace::WorkspaceResolver::persisted_project_root(root).ok())
        .and_then(|root| StatePaths::for_project_root(&root).ok());
    let room_config = state
        .as_ref()
        .map(|state| rimz::remote_control::room_config_at(config, &state.workspace_record));
    let envs = match state {
        Some(state) => {
            match rimz::remote_control::HostLoginEnvs::for_room(&state.workspace_record, &machine) {
                Ok(envs) => envs,
                Err(err) => {
                    return model::RemoteControl::Unavailable {
                        diagnosis: None,
                        error: err.to_string(),
                    };
                }
            }
        }
        None => rimz::remote_control::HostLoginEnvs::ambient(),
    };
    let readiness = rimz::remote_control::ReadinessSnapshot::probe(config, &envs, project_root);
    let advisories = rimz::remote_control::advisories(config, &envs);
    let mut agents = Vec::new();
    let mut waived = Vec::new();
    for host in hosts {
        let host_readiness = readiness.for_host(host);
        let is_waived = room_config
            .as_ref()
            .is_some_and(|room| !room.enabled_for(host.kind()));
        waived.extend(is_waived.then_some(host));
        // A ready host is one that *can* start. Whether one is serving right
        // now is a separate question the provider's own record answers, and
        // doctor is the place a stalled host should become visible.
        let liveness = match (host, host_readiness, project_root) {
            (RemoteControlHost::Claude, RuntimeControlReadiness::Ready { .. }, Some(root)) => envs
                .for_host(host)
                .ok()
                .map(|env| runtime_control::host_liveness("claude", root, env)),
            _ => None,
        };
        agents.push(remote_agent(host, host_readiness, is_waived, liveness));
    }

    let skipped = match readiness.for_host(RemoteControlHost::Codex) {
        RuntimeControlReadiness::Uninstalled(issue) => {
            vec![issue.to_string()]
        }
        _ => Vec::new(),
    };
    let refusals = match readiness.for_host(RemoteControlHost::Claude) {
        RuntimeControlReadiness::Blocked(issue) if !waived.contains(&RemoteControlHost::Claude) => {
            vec![issue.to_string()]
        }
        _ => Vec::new(),
    };
    model::RemoteControl::On {
        agents,
        refusals,
        skipped,
        advisories,
    }
}

pub(super) fn collect_socket_headroom(
    ws: &rimz::ResolvedWorkspace,
) -> model::Probe<model::SockBudget> {
    // Unbudgeted on purpose: an over-budget root is the row this probe renders.
    let runtime = match rimz::StatePaths::for_project_root(&ws.project_root) {
        Ok(state) => RuntimePaths::for_state_under(&state, &rimz::disk::paths::runtime_home()),
        Err(err) => {
            return model::Probe::Unavailable {
                diagnosis: None,
                error: err.to_string(),
            };
        }
    };
    let budget = rimz::sock::SockBudget::for_sock_dir(&runtime.sock_dir);
    let fits = budget.fits();
    model::Probe::Ready(model::SockBudget {
        fits,
        used: budget.used,
        limit: budget.limit,
        dir: budget.sock_dir.display().to_string(),
        remedy: (!fits).then(|| format!("{} and rerun rimz", rimz::sock::XDG_REMEDY)),
    })
}

struct DiagnosticSummary {
    incidents: Vec<model::DiagIncident>,
    omitted_investigate: usize,
    omitted_settled: usize,
    settled_counts: BTreeMap<String, usize>,
}

pub(super) fn collect_diagnostics(
    ws: &rimz::ResolvedWorkspace,
    cleared_at: Option<jiff::Timestamp>,
) -> model::Diagnostics {
    const RECENT_DIAG_INCIDENTS: usize = 12;
    let Ok(state) = rimz::StatePaths::for_project_root(&ws.project_root) else {
        return model::Diagnostics::Unavailable;
    };
    let (path, records) = rimz::diag::recent_records(&state);
    let cleared_at_ms = cleared_at.and_then(|at| u64::try_from(at.as_millisecond()).ok());
    let summary = diagnostic_incidents(
        records,
        RECENT_DIAG_INCIDENTS,
        cleared_at_ms,
        rimz::utils::time::unix_now_ms(),
    );
    model::Diagnostics::Ready {
        path: path.display().to_string(),
        incidents: summary.incidents,
        omitted_investigate: summary.omitted_investigate,
        omitted_settled: summary.omitted_settled,
        settled_counts: summary.settled_counts,
    }
}

fn diagnostic_incidents(
    mut records: Vec<rimz::diag::record::DiagEnvelope>,
    limit: usize,
    cleared_at_ms: Option<u64>,
    now_ms: u64,
) -> DiagnosticSummary {
    const EPISODE_GAP_MS: u64 = 60_000;
    records.retain(|record| cleared_at_ms.is_none_or(|cleared_at| record.at_ms > cleared_at));
    records.sort_by_key(|record| record.at_ms);

    let mut builders = Vec::<IncidentBuilder>::new();
    let mut latest_by_key = HashMap::<String, usize>::new();
    for record in records {
        let (key, exact_frame) = incident_key(&record);
        let existing = latest_by_key.get(&key).copied().filter(|index| {
            let gap_ms = record.at_ms.saturating_sub(builders[*index].last_at_ms);
            exact_frame
                || diagnostic_quiet_period_ms(record.event.family())
                    .map_or(gap_ms <= EPISODE_GAP_MS, |quiet_ms| gap_ms < quiet_ms)
        });
        match existing {
            Some(index) => builders[index].merge(record),
            None => {
                let index = builders.len();
                builders.push(IncidentBuilder::new(record));
                latest_by_key.insert(key, index);
            }
        }
    }
    // Finish every episode before partitioning so quiet `hook_drain_lag`
    // incidents settle to Recovered instead of spending investigative slots.
    let mut finished: Vec<_> = builders
        .into_iter()
        .map(|incident| incident.finish(now_ms))
        .collect();
    finished.sort_by_key(|incident| incident.last_at_ms);

    let (mut investigate, mut settled): (Vec<_>, Vec<_>) = finished
        .into_iter()
        .enumerate()
        .partition(|(_, incident)| incident.state == model::DoctorState::Investigate);

    let mut settled_counts = BTreeMap::new();
    for (_, incident) in &settled {
        *settled_counts.entry(incident.kind.clone()).or_insert(0) += 1;
    }

    let omitted_investigate = investigate.len().saturating_sub(limit);
    if omitted_investigate > 0 {
        investigate.drain(..omitted_investigate);
    }
    let omitted_settled = settled.len().saturating_sub(limit);
    if omitted_settled > 0 {
        settled.drain(..omitted_settled);
    }

    investigate.extend(settled);
    investigate.sort_by_key(|(order, _)| *order);
    let incidents = investigate
        .into_iter()
        .map(|(_, incident)| incident)
        .collect();

    DiagnosticSummary {
        incidents,
        omitted_investigate,
        omitted_settled,
        settled_counts,
    }
}

fn diagnostic_quiet_period_ms(kind: &str) -> Option<u64> {
    match kind {
        "hook_drain_lag" => Some(15 * 60 * 1_000),
        _ => None,
    }
}

struct IncidentBuilder {
    kind: String,
    source_severity: rimz::diag::record::DiagSeverity,
    state: model::DoctorState,
    impact: model::DoctorImpact,
    first_at_ms: u64,
    last_at_ms: u64,
    record_count: usize,
    observer_ids: BTreeSet<String>,
    sink_suppressed: u64,
    dropped_messages: u64,
    drain_lag: Option<model::DrainLag>,
    summary: String,
    build: Option<String>,
    evidence_refs: BTreeSet<String>,
}

impl IncidentBuilder {
    fn new(record: rimz::diag::record::DiagEnvelope) -> Self {
        let at_ms = record.at_ms;
        let mut incident = Self {
            kind: record.event.family().to_owned(),
            source_severity: record.severity,
            state: model::DoctorState::Investigate,
            impact: model::DoctorImpact::Warn,
            first_at_ms: at_ms,
            last_at_ms: at_ms,
            record_count: 0,
            observer_ids: BTreeSet::new(),
            sink_suppressed: 0,
            dropped_messages: 0,
            drain_lag: None,
            summary: String::new(),
            build: record.build.clone(),
            evidence_refs: BTreeSet::new(),
        };
        incident.merge(record);
        incident
    }

    fn merge(&mut self, record: rimz::diag::record::DiagEnvelope) {
        self.source_severity = max_severity(self.source_severity, record.severity);
        (self.state, self.impact) = classify_diagnostic(&record.event, self.source_severity);
        self.last_at_ms = self.last_at_ms.max(record.at_ms);
        self.record_count = self.record_count.saturating_add(1);
        if let Some(instance_id) = &record.instance_id {
            self.observer_ids.insert(instance_id.as_str().to_owned());
        }
        self.sink_suppressed = self
            .sink_suppressed
            .saturating_add(u64::from(record.suppressed_since_last));
        if let rimz::diag::record::DiagEvent::FrameAnomaly { dropped_msgs, .. } = &record.event {
            self.dropped_messages = self
                .dropped_messages
                .saturating_add(u64::from(*dropped_msgs));
        }
        if let rimz::diag::record::DiagEvent::HookDrainLag {
            lag_ms,
            pending_bytes,
            ..
        } = &record.event
        {
            let lag = self.drain_lag.get_or_insert(model::DrainLag {
                worst_lag_ms: 0,
                peak_pending_bytes: 0,
            });
            lag.worst_lag_ms = lag.worst_lag_ms.max(*lag_ms);
            lag.peak_pending_bytes = lag.peak_pending_bytes.max(*pending_bytes);
        }
        self.summary = record.event.summary();
        self.evidence_refs.extend(record.event.evidence_refs());
    }

    fn finish(mut self, now_ms: u64) -> model::DiagIncident {
        if diagnostic_quiet_period_ms(&self.kind)
            .is_some_and(|quiet_ms| now_ms.saturating_sub(self.last_at_ms) >= quiet_ms)
        {
            self.state = model::DoctorState::Recovered;
            self.impact = model::DoctorImpact::Info;
        }
        if let Some(lag) = &self.drain_lag {
            self.summary = format!(
                "worst lag {}; peak pending {}",
                crate::cli::render::format_compact_duration(lag.worst_lag_ms / 1_000),
                crate::cli::render::fmt_bytes(lag.peak_pending_bytes),
            );
        }
        let stale_build = stale_build(self.build.as_deref(), rimz::build_id::current());
        let observer_ids = self.observer_ids.into_iter().collect::<Vec<_>>();
        model::DiagIncident {
            kind: self.kind,
            source_severity: self.source_severity,
            state: self.state,
            impact: self.impact,
            first_at_ms: self.first_at_ms,
            last_at_ms: self.last_at_ms,
            record_count: self.record_count,
            distinct_observer_count: observer_ids.len(),
            observer_ids,
            sink_suppressed: self.sink_suppressed,
            dropped_messages: self.dropped_messages,
            drain_lag: self.drain_lag,
            summary: self.summary,
            build: self.build,
            stale_build,
            evidence_refs: self.evidence_refs.into_iter().collect(),
        }
    }
}

fn incident_key(record: &rimz::diag::record::DiagEnvelope) -> (String, bool) {
    let build = record.build.as_deref().unwrap_or("unknown");
    if let rimz::diag::record::DiagEvent::FrameAnomaly {
        frame:
            rimz::diag::record::FrameStamp {
                produced_at_ms: Some(produced_at_ms),
                ..
            },
        ..
    } = &record.event
    {
        return (
            format!(
                "{}:{build}:{}:{produced_at_ms}",
                record.session_name,
                record.event.identity_key(),
            ),
            true,
        );
    }
    (
        format!(
            "{}:{build}:{}",
            record.session_name,
            record.event.family_key()
        ),
        false,
    )
}

/// An Investigate verdict raises a warn or alarm incident in the room whose diagnostic log
/// holds the record, since doctor reads only that workspace's recent records. A read pointed
/// at other rooms (a per-room snapshot in a machine-wide list) that emits such a record
/// therefore raises a false health warning in each of those rooms, on every doctor run.
fn classify_diagnostic(
    event: &rimz::diag::record::DiagEvent,
    severity: rimz::diag::record::DiagSeverity,
) -> (model::DoctorState, model::DoctorImpact) {
    use rimz::diag::record::{DiagEvent, HostedCarryDropReason, RendererExitCause};
    let state = match event {
        DiagEvent::FrameAnomaly {
            anomaly:
                rimz::diag::record::AnomalyKind::ClickedRowDisplaced {
                    cause: rimz::diag::record::ClickedRowDisplacementCause::NoRoomClamp,
                    ..
                },
            ..
        } => model::DoctorState::Expected,
        // `severity` is the incident's maximum, so a repeat merged earlier in the
        // episode keeps it Investigate after a quieter record lands.
        DiagEvent::AccountLinksMaintained { repeated, .. } => {
            if repeated.is_empty() && severity == rimz::diag::record::DiagSeverity::Info {
                model::DoctorState::Contained
            } else {
                model::DoctorState::Investigate
            }
        }
        // A baked fallback merged earlier keeps the incident Investigate after a
        // cached-catalog record for the same account lands.
        DiagEvent::ModelCatalogRefreshFailed { rung, .. } => {
            if *rung == rimz::diag::record::ModelCatalogFallback::CachedCatalog
                && severity == rimz::diag::record::DiagSeverity::Info
            {
                model::DoctorState::Contained
            } else {
                model::DoctorState::Investigate
            }
        }
        DiagEvent::HookDrainerReconnected { .. }
        | DiagEvent::HookIngressTruncated { .. }
        | DiagEvent::HookIngressDropped { .. }
        | DiagEvent::WorkflowRetry { .. }
        | DiagEvent::WorkflowRerun { .. }
        | DiagEvent::WorkflowRunsEnded { .. }
        | DiagEvent::StrandVerdict {
            outcome: rimz::diag::record::StrandVerdictOutcome::Completed,
            ..
        }
        | DiagEvent::FrameRejected { .. }
        | DiagEvent::PaneCarryForward { .. }
        | DiagEvent::GateHold { .. }
        | DiagEvent::TopologyWriteRejected { .. }
        | DiagEvent::NewbornQuarantined { .. }
        | DiagEvent::LocalSessionBindRejected { .. }
        | DiagEvent::SubagentDigestBackstopped { .. }
        | DiagEvent::SoftCompactReminderWithheld { .. }
        | DiagEvent::LegacyAgentOverrideDiscarded { .. }
        | DiagEvent::LiveRosterHeld { .. }
        | DiagEvent::ClientReaped { settled: true, .. } => model::DoctorState::Contained,
        DiagEvent::FrameShrinkVerified { .. }
        | DiagEvent::PaneCarryRefuted { .. }
        | DiagEvent::GateRelease { .. }
        | DiagEvent::TopologyWriterChanged { .. }
        | DiagEvent::RecoverySeatRefilled { .. }
        | DiagEvent::RecoveryChildEnded { .. }
        | DiagEvent::PaneWinsizeRepaired { .. }
        | DiagEvent::SidebarViewRepaired { .. }
        | DiagEvent::ScopedBindRestored { .. }
        | DiagEvent::HealthAlert {
            recovered_after_ms: Some(_),
            ..
        }
        | DiagEvent::LinkAlert {
            recovered_after_ms: Some(_),
            ..
        }
        | DiagEvent::TickBudgetBreach {
            recovered_after_ms: Some(_),
            ..
        } => model::DoctorState::Recovered,
        DiagEvent::PaneCountDrop {
            evidence: Some(evidence),
            ..
        } if pane_drop_is_expected(evidence) => model::DoctorState::Expected,
        DiagEvent::RendererExit {
            cause: RendererExitCause::SelfCloseEmptyTab,
        }
        | DiagEvent::HostedCarryDropped {
            reason: HostedCarryDropReason::ProbeReportsAbsent | HostedCarryDropReason::CarryExpired,
            ..
        }
        | DiagEvent::SidebarWidthIntent { .. }
        | DiagEvent::SidebarWidthNudge { .. }
        | DiagEvent::SidebarWidthSettle { .. }
        | DiagEvent::WorkPaneBoundaryMoved { .. }
        | DiagEvent::HiddenViewsFitted { .. }
        | DiagEvent::FetchCycleStats { .. }
        | DiagEvent::FetchReductionStats { .. }
        | DiagEvent::ToolLoopEscalated { .. }
        | DiagEvent::GroupMigration { .. } => model::DoctorState::Expected,
        DiagEvent::HookDrainerUnreachable { .. }
        | DiagEvent::HookDrainLag { .. }
        | DiagEvent::HookApplyFailed { .. }
        | DiagEvent::HookIngressSkipped { .. }
        | DiagEvent::ResolutionFallback { .. }
        | DiagEvent::PaneCountDrop { .. }
        | DiagEvent::CarryForwardExpired { .. }
        | DiagEvent::HostedCarryDropped {
            reason:
                HostedCarryDropReason::StartRegressed | HostedCarryDropReason::ForegroundKindMismatch,
            ..
        }
        | DiagEvent::FetchFailure { .. }
        | DiagEvent::HealthAlert {
            recovered_after_ms: None,
            ..
        }
        | DiagEvent::LinkAlert {
            recovered_after_ms: None,
            ..
        }
        | DiagEvent::ClientReaped { settled: false, .. }
        | DiagEvent::ClientReattached { .. }
        | DiagEvent::TickBudgetBreach {
            recovered_after_ms: None,
            ..
        }
        | DiagEvent::RowConflict { .. }
        | DiagEvent::DuplicatePaneId { .. }
        | DiagEvent::ForeignSessionPane { .. }
        | DiagEvent::GhostSessionBind { .. }
        | DiagEvent::MixedBuildWriters { .. }
        | DiagEvent::RendererPanic { .. }
        | DiagEvent::SidebarHostUnavailable { .. }
        | DiagEvent::SupervisorPaneGone { .. }
        | DiagEvent::SidebarOrphanReaped { .. }
        | DiagEvent::SubagentOrphanReaped { .. }
        | DiagEvent::SubagentOrphanRepairFailed { .. }
        | DiagEvent::SubagentZoneLookupFailed { .. }
        | DiagEvent::SubagentPaneBindTimeout { .. }
        | DiagEvent::StrandVerdict {
            outcome: rimz::diag::record::StrandVerdictOutcome::Failed,
            ..
        }
        | DiagEvent::ProviderStartupExit { .. }
        | DiagEvent::ScopedBindRestoreFailed { .. }
        | DiagEvent::HostRelayRefused { .. }
        | DiagEvent::SidebarViewRepairFailed { .. }
        | DiagEvent::PaneCacheDivergence { .. }
        | DiagEvent::PresenceRosterStale { .. }
        | DiagEvent::SupervisorConvergence { .. }
        | DiagEvent::SupervisorPreflightRejected { .. }
        | DiagEvent::SelfCloseRejected { .. }
        | DiagEvent::RendererExit {
            cause: RendererExitCause::DegradedGaveUp,
        }
        | DiagEvent::SidebarKeyFailed { .. }
        | DiagEvent::UploadFailed { .. }
        | DiagEvent::LoopProjectTasksFailed { .. }
        | DiagEvent::FrameAnomaly { .. } => model::DoctorState::Investigate,
    };
    let impact = if state == model::DoctorState::Investigate {
        match severity {
            rimz::diag::record::DiagSeverity::Error => model::DoctorImpact::Alarm,
            rimz::diag::record::DiagSeverity::Warn | rimz::diag::record::DiagSeverity::Info => {
                model::DoctorImpact::Warn
            }
        }
    } else {
        model::DoctorImpact::Info
    };
    (state, impact)
}

fn pane_drop_is_expected(evidence: &rimz::diag::record::PaneDropEvidence) -> bool {
    !evidence.mass_shrink
        && evidence.affected_views.len() == 1
        && evidence.affected_views[0].removed_completely()
        && evidence.affected_views[0].managed_panes.is_empty()
}

fn max_severity(
    left: rimz::diag::record::DiagSeverity,
    right: rimz::diag::record::DiagSeverity,
) -> rimz::diag::record::DiagSeverity {
    use rimz::diag::record::DiagSeverity;
    match (left, right) {
        (DiagSeverity::Error, _) | (_, DiagSeverity::Error) => DiagSeverity::Error,
        (DiagSeverity::Warn, _) | (_, DiagSeverity::Warn) => DiagSeverity::Warn,
        _ => DiagSeverity::Info,
    }
}

fn stale_build(record_build: Option<&str>, current_build: Option<&str>) -> bool {
    matches!((record_build, current_build), (Some(record), Some(current)) if record != current)
}

#[cfg(test)]
mod tests;
