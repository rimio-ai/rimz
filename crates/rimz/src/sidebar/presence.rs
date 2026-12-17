//! Zellij presence-plugin wake ingestion.
//!
//! `rimz sidebar wake` normalizes the plugin payload at the CLI boundary, then
//! this module owns the accepted-or-rejected transaction: topology writer
//! fencing and publication, presence stamping, plugin telemetry, and event
//! mapping. A stale writer returns before any accepted-topology side effect;
//! client input publication bypasses writer election entirely.

use std::collections::{BTreeMap, BTreeSet};
use std::time::Duration;

use serde::{Deserialize, Serialize};

use crate::diag::DiagSink;
use crate::diag::plugin_presence::{PluginCommandFailure, PluginPresenceSample, WASM_PAGE_BYTES};
use crate::diag::record::{DiagEvent, WorkPaneBoundaryMove};
use crate::ids::{MuxName, PaneId, ViewId};
use crate::mux::zellij::pane_topology::{
    PaneTopologyCache, PaneTopologyPane, PresenceDesired, TopologyClients, TopologyWriter,
    ZellijPaneId, pane_topology_cache_is_fresh, read_pane_topology_cache, read_presence_desired,
    write_pane_topology_cache,
};
use crate::pane::{SIDEBAR_CHROME_TITLE, command_is_launch_chrome};
use crate::sidebar::cache::write_presence_stamp;
use crate::utils::time::unix_now_ms;
use crate::wakeup::events::SidebarEvent;
use crate::{RuntimePaths, StatePaths};

pub(crate) mod projector;
pub(crate) mod tmux;

use projector::{
    PaneEventEligibility, PaneObservation, PresencePaneRole, PresenceTransition, project_presence,
};

const TOPOLOGY_CONFLICT_DIAG_MS: u64 = 60_000;
/// Private `rimz sidebar wake` status consumed by the Zellij plugin. Three
/// consecutive publishes rejected with this code mute the losing writer.
pub const STALE_WRITER_EXIT_CODE: i32 = 73;

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ZellijWakeReason {
    Input {
        client_id: u32,
        last_input_ms: u64,
    },
    Mode {
        client_id: u32,
        mode: String,
        at_ms: u64,
    },
    Announced,
    Alive,
    FocusStranded,
    SwitchSettled,
}

#[derive(Clone, Debug, PartialEq, Eq, serde::Deserialize)]
pub struct ZellijPluginTelemetry {
    pub plugin_id: Option<u32>,
    #[serde(rename = "plugin_build")]
    pub build: Option<String>,
    pub loaded_at_ms: u64,
    #[serde(rename = "mem_pages")]
    pub pages: u64,
    pub uptime_ms: u64,
    #[serde(rename = "commands_completed")]
    pub commands: u64,
    pub commands_succeeded: Option<u64>,
    pub stale_writer_rejections: Option<u64>,
    pub topology_failures: Option<u64>,
    pub other_failures: Option<u64>,
    pub zellij_version: Option<String>,
    #[serde(default)]
    pub last_failure: Option<PluginCommandFailure>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ZellijWake {
    pub reason: ZellijWakeReason,
    pub session_name: Option<String>,
    pub pane_id: Option<PaneId>,
    pub active_tab: Option<u64>,
    pub focus_generation: Option<u64>,
    pub focus_clients: Vec<crate::pane::ClientPaneView>,
    pub topology: Option<PaneTopologyCache>,
    pub telemetry: Option<ZellijPluginTelemetry>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ZellijWakeOutcome {
    RejectedStaleWriter,
    Accepted {
        events: Vec<SidebarEvent>,
        panes_observed_at_ms: Option<u64>,
    },
}

#[derive(Debug, thiserror::Error)]
pub enum ZellijWakeError {
    #[error("could not retain Zellij client input: {0}")]
    ClientInput(#[from] crate::mux::zellij::pane_topology::ClientInputWriteError),
    #[error("could not retain Zellij client mode: {0}")]
    ClientMode(#[from] crate::mux::zellij::pane_topology::ClientModeWriteError),
    #[error("could not serialize topology writer selection: {0}")]
    TopologyLock(#[from] crate::disk::lock::LockErr),
    #[error("could not publish accepted topology: {0}")]
    TopologyWrite(#[source] crate::disk::atomic::AtomicErr),
    #[error("could not publish topology focus observation: {0}")]
    FocusObservationWrite(#[source] crate::disk::atomic::AtomicErr),
    #[error("could not publish topology writer conflict: {0}")]
    ConflictWrite(#[source] crate::disk::atomic::AtomicErr),
    #[error("could not clear topology writer conflict {path}: {source}")]
    ConflictClear {
        path: std::path::PathBuf,
        #[source]
        source: std::io::Error,
    },
}

/// Apply one normalized Zellij presence poke as a single policy transaction.
pub fn ingest_zellij_wake(
    state: &StatePaths,
    runtime: &RuntimePaths,
    wake: &ZellijWake,
) -> Result<ZellijWakeOutcome, ZellijWakeError> {
    if let ZellijWakeReason::Input {
        client_id,
        last_input_ms,
    } = wake.reason
    {
        if let Some(session) = wake.session_name.as_deref() {
            crate::mux::zellij::pane_topology::write_client_input(
                runtime,
                session,
                client_id,
                last_input_ms,
            )?;
        }
        return Ok(ZellijWakeOutcome::Accepted {
            events: Vec::new(),
            panes_observed_at_ms: None,
        });
    }
    if let ZellijWakeReason::Mode {
        client_id,
        mode,
        at_ms,
    } = &wake.reason
    {
        if let Some(session) = wake.session_name.as_deref() {
            crate::mux::zellij::pane_topology::write_client_mode(
                runtime, session, *client_id, mode, *at_ms,
            )?;
        }
        return Ok(ZellijWakeOutcome::Accepted {
            events: Vec::new(),
            panes_observed_at_ms: None,
        });
    }
    let mut transitions = Vec::new();
    let mut accepted_topology = None;
    'topology: {
        let Some(incoming) = wake.topology.as_ref() else {
            break 'topology;
        };
        let _guard = crate::disk::lock::WorkspaceLock::acquire_with_timeout(
            &runtime.topology_writer_lock(),
            Duration::from_secs(1),
        )?;
        let now_ms = unix_now_ms();
        let existing = read_pane_topology_cache(runtime, &incoming.session_name);
        let desired = read_presence_desired(runtime);
        match topology_decision(existing.as_ref(), incoming, desired.as_ref(), now_ms) {
            TopologyDecision::Accept => {}
            TopologyDecision::Reject => {
                // Reject is reachable only with a fresh same-session cache.
                if let Some(existing) = existing.as_ref() {
                    record_topology_write_rejected(state, runtime, incoming, existing, now_ms)?;
                }
                return Ok(ZellijWakeOutcome::RejectedStaleWriter);
            }
            TopologyDecision::Stale => {
                tracing::debug!(
                    produced_at_ms = incoming.produced_at_ms,
                    "presence poke: ignored older same-writer topology",
                );
                // The wake's own evidence (a switch-settled strand) still counts.
                break 'topology;
            }
        }
        let writer_changed = existing
            .as_ref()
            .is_none_or(|existing| incoming.writer != existing.writer);
        let mut cache = incoming.clone();
        sanitize_topology_cache(&mut cache);
        let saved_observation = existing
            .as_ref()
            .filter(|cache| cache.clients.is_none() && cache.focused_pane.is_none())
            .and_then(|_| read_focus_observation(runtime, &cache));
        transitions = derive_zellij_transitions(
            existing.as_ref(),
            &cache,
            saved_observation.as_ref().or(existing.as_ref()),
            wake.reason == ZellijWakeReason::Announced,
        );
        let boundary_moves = existing
            .as_ref()
            .map(|existing| derive_work_boundary_moves(existing, &cache))
            .unwrap_or_default();
        if cache.clients.is_none()
            && cache.focused_pane.is_none()
            && let Some(observed) = existing
                .as_ref()
                .filter(|cache| cache.clients.is_some() || cache.focused_pane.is_some())
        {
            crate::disk::atomic::write_temp_then_rename_cache(
                &focus_observation_path(runtime),
                observed,
            )
            .map_err(ZellijWakeError::FocusObservationWrite)?;
        }
        write_pane_topology_cache(runtime, &cache).map_err(ZellijWakeError::TopologyWrite)?;
        if !boundary_moves.is_empty() {
            let diag = DiagSink::under(
                state.root.clone(),
                state.workspace_id.clone(),
                &incoming.session_name,
                None,
            );
            for event in boundary_moves {
                diag.emit(event);
            }
        }
        accepted_topology = Some(cache);
        if let Some(existing) = existing.as_ref()
            && incoming.writer != existing.writer
        {
            emit_topology_writer_changed(
                state,
                &incoming.session_name,
                existing.writer.as_ref(),
                incoming.writer.as_ref(),
            );
        }
        if writer_changed {
            clear_superseded_conflict(runtime, incoming.writer.as_ref())?;
        }
        if let Some(config_hash) = incoming
            .writer
            .as_ref()
            .and_then(|writer| writer.config.as_deref())
            && let Err(err) =
                crate::mux::room_settings::promote_zellij_keys(runtime, config_hash, now_ms)
        {
            tracing::debug!(
                session = %incoming.session_name,
                error = %err,
                "promoting applied room keys failed",
            );
        }
    }

    write_presence_stamp(runtime, MuxName::Zellij, wake.session_name.as_deref());
    if let Some(telemetry) = wake.telemetry.as_ref() {
        write_plugin_presence_sample(state, wake.session_name.clone(), telemetry);
    }
    if wake.topology.is_none() && wake.reason == ZellijWakeReason::Announced {
        transitions.push(PresenceTransition::Nudge);
    }
    if wake.reason == ZellijWakeReason::FocusStranded
        && let (Some(pane_id), Some(generation)) = (&wake.pane_id, wake.focus_generation)
    {
        transitions.push(PresenceTransition::ViewSwitched {
            focused: Some(PaneObservation {
                pane_id: pane_id.clone(),
                view: String::new(),
                command: None,
                role: PresencePaneRole::Sidebar,
                events: zellij_event_eligibility(PresencePaneRole::Sidebar),
            }),
            prior: None,
            has_working: true,
            generation,
            clients: wake.focus_clients.clone(),
        });
    }
    let panes_observed_at_ms = accepted_topology.as_ref().map(|cache| cache.produced_at_ms);
    if wake.reason == ZellijWakeReason::SwitchSettled
        && let (Some(active_tab), Some(generation), Some(session_name)) = (
            wake.active_tab,
            wake.focus_generation,
            wake.session_name.as_deref(),
        )
    {
        let switching_client = wake
            .topology
            .as_ref()
            .and_then(|topology| topology.writer.as_ref())
            .and_then(|writer| writer.client_id)
            .map(|id| crate::ids::MuxClientId::Zellij(u32::from(id)));
        let topology = accepted_topology
            .filter(|topology| topology.session_name == session_name)
            .or_else(|| read_pane_topology_cache(runtime, session_name));
        if let Some(transition) = topology.as_ref().and_then(|topology| {
            switch_settled_transition(
                topology,
                active_tab,
                generation,
                switching_client,
                &wake.focus_clients,
            )
        }) {
            transitions.push(transition);
        }
    }
    Ok(ZellijWakeOutcome::Accepted {
        events: project_presence(transitions),
        panes_observed_at_ms,
    })
}

fn derive_work_boundary_moves(
    existing: &PaneTopologyCache,
    incoming: &PaneTopologyCache,
) -> Vec<DiagEvent> {
    let tabs = existing
        .panes
        .iter()
        .chain(&incoming.panes)
        .filter(|pane| pane.is_live_terminal())
        .map(|pane| pane.tab_position)
        .collect::<BTreeSet<_>>();
    let mut events = Vec::new();

    for tab_position in tabs {
        let old = existing
            .panes
            .iter()
            .filter(|pane| pane.tab_position == tab_position && pane.is_live_terminal())
            .map(|pane| (pane.id, pane))
            .collect::<BTreeMap<_, _>>();
        let new = incoming
            .panes
            .iter()
            .filter(|pane| pane.tab_position == tab_position && pane.is_live_terminal())
            .map(|pane| (pane.id, pane))
            .collect::<BTreeMap<_, _>>();
        if old.keys().ne(new.keys()) {
            continue;
        }
        let Some(view_cols) = zellij_view_cols(&existing.panes, tab_position)
            .filter(|old_view| Some(*old_view) == zellij_view_cols(&incoming.panes, tab_position))
        else {
            continue;
        };
        let mut sidebars = old
            .values()
            .copied()
            .filter(|pane| topology_pane_is_sidebar(pane));
        let Some(sidebar) = sidebars.next() else {
            continue;
        };
        if sidebars.next().is_some()
            || new.get(&sidebar.id).is_none_or(|pane| {
                (pane.pane_x, pane.pane_columns) != (sidebar.pane_x, sidebar.pane_columns)
            })
        {
            continue;
        }
        let moves = old
            .into_iter()
            .filter(|(_, pane)| !topology_pane_is_sidebar(pane))
            .filter_map(|(id, pane)| {
                let next = new.get(&id)?;
                let (from_x, from_cols, to_x, to_cols) = (
                    pane.pane_x?,
                    pane.pane_columns?,
                    next.pane_x?,
                    next.pane_columns?,
                );
                ((from_x, from_cols) != (to_x, to_cols)).then(|| WorkPaneBoundaryMove {
                    pane: PaneId::from(pane.native_id()),
                    from_x,
                    from_cols,
                    to_x,
                    to_cols,
                })
            })
            .collect::<Vec<_>>();
        if !moves.is_empty() {
            events.push(DiagEvent::WorkPaneBoundaryMoved {
                view_id: ViewId::new_unchecked(tab_position.to_string()),
                view_cols,
                moves,
            });
        }
    }
    events
}

const DETACHED_SEED_COLS: u64 = 50;

fn zellij_view_cols(panes: &[PaneTopologyPane], tab_position: u64) -> Option<u64> {
    // A single pane is a mid-layout snapshot during sidebar birth, not proof
    // of the viewport, so require two extents before accepting the maximum.
    let mut extents = panes
        .iter()
        .filter(|pane| {
            pane.tab_position == tab_position
                && !pane.is_plugin
                && !pane.is_suppressed
                && !pane.is_floating
        })
        .filter_map(|pane| pane.pane_x?.checked_add(pane.pane_columns?));
    let first = extents.next()?;
    let second = extents.next()?;
    let cols = extents.fold(first.max(second), u64::max);
    (cols != DETACHED_SEED_COLS).then_some(cols)
}

fn derive_zellij_transitions(
    existing: Option<&PaneTopologyCache>,
    incoming: &PaneTopologyCache,
    last_observed: Option<&PaneTopologyCache>,
    announced: bool,
) -> Vec<PresenceTransition> {
    if !announced {
        return Vec::new();
    }
    let Some(existing) = existing.filter(|cache| cache.writer == incoming.writer) else {
        return vec![PresenceTransition::Nudge];
    };
    let old = panes_by_native_id(existing);
    let new = panes_by_native_id(incoming);
    let mut transitions = Vec::new();

    for (id, pane) in &old {
        if id.terminal_id().is_some() && !new.contains_key(id) {
            transitions.push(PresenceTransition::PaneRemoved(pane_observation(pane)));
        }
    }
    for (id, pane) in &new {
        if !old.contains_key(id) && id.terminal_id().is_some() && pane.is_live_terminal() {
            let mut current = pane_observation(pane);
            current.command = pane
                .pane_command
                .as_deref()
                .or(pane.terminal_command.as_deref())
                .filter(|command| !command.is_empty() && !command_is_launch_chrome(command))
                .map(str::to_owned);
            transitions.push(PresenceTransition::PaneObserved {
                current,
                previous: None,
            });
        }
    }
    for (id, pane) in &new {
        let Some(previous) = old.get(id) else {
            continue;
        };
        if id.terminal_id().is_some()
            && previous.is_live_terminal()
            && pane.is_live_terminal()
            && previous.pane_command != pane.pane_command
        {
            transitions.push(PresenceTransition::PaneObserved {
                current: pane_observation(pane),
                previous: Some(pane_observation(previous)),
            });
        }
    }
    let prior_focus = last_observed.and_then(PaneTopologyCache::projected_session_focus);
    let current_focus = incoming.projected_session_focus();
    if (incoming.clients.is_some() || incoming.focused_pane.is_some())
        && prior_focus != current_focus
    {
        transitions.push(PresenceTransition::PaneFocused {
            focused: current_focus
                .as_ref()
                .and_then(|pane| observation_for_id(incoming, pane)),
            prior: prior_focus
                .as_ref()
                .and_then(|pane| observation_for_id(last_observed?, pane)),
        });
    }
    transitions.push(PresenceTransition::Nudge);
    transitions
}

fn focus_observation_path(runtime: &RuntimePaths) -> std::path::PathBuf {
    runtime.lane_path("topology-focus-observation.json")
}

fn read_focus_observation(
    runtime: &RuntimePaths,
    incoming: &PaneTopologyCache,
) -> Option<PaneTopologyCache> {
    let bytes = std::fs::read(focus_observation_path(runtime)).ok()?;
    let observed: PaneTopologyCache = serde_json::from_slice(&bytes).ok()?;
    (observed.session_name == incoming.session_name && observed.writer == incoming.writer)
        .then_some(observed)
}

fn panes_by_native_id(cache: &PaneTopologyCache) -> BTreeMap<ZellijPaneId, &PaneTopologyPane> {
    cache
        .panes
        .iter()
        .map(|pane| (pane.native_id(), pane))
        .collect()
}

fn pane_observation(pane: &PaneTopologyPane) -> PaneObservation {
    let role = if topology_pane_is_sidebar(pane) {
        PresencePaneRole::Sidebar
    } else if pane
        .pane_command
        .as_deref()
        .or(pane.terminal_command.as_deref())
        .is_some_and(command_is_launch_chrome)
    {
        PresencePaneRole::LaunchChrome
    } else {
        PresencePaneRole::Working
    };
    PaneObservation {
        pane_id: PaneId::from(pane.native_id()),
        view: pane.tab_position.to_string(),
        command: pane
            .pane_command
            .as_deref()
            .filter(|command| !command.is_empty())
            .map(str::to_owned),
        role,
        events: zellij_event_eligibility(role),
    }
}

const fn zellij_event_eligibility(role: PresencePaneRole) -> PaneEventEligibility {
    match role {
        PresencePaneRole::Sidebar => PaneEventEligibility {
            open: false,
            ..PaneEventEligibility::ALL
        },
        PresencePaneRole::Working | PresencePaneRole::LaunchChrome => PaneEventEligibility::ALL,
    }
}

fn observation_for_id(cache: &PaneTopologyCache, pane_id: &PaneId) -> Option<PaneObservation> {
    let native = ZellijPaneId::try_from(pane_id).ok()?;
    cache
        .panes
        .iter()
        .find(|pane| pane.native_id() == native)
        .map(pane_observation)
}

fn switch_settled_transition(
    topology: &PaneTopologyCache,
    active_tab: u64,
    generation: u64,
    switching_client: Option<crate::ids::MuxClientId>,
    clients: &[crate::pane::ClientPaneView],
) -> Option<PresenceTransition> {
    if clients.is_empty() {
        return None;
    }
    let mut sidebars = topology.panes.iter().filter(|pane| {
        pane.tab_position == active_tab && pane.is_live_terminal() && topology_pane_is_sidebar(pane)
    });
    let sidebar = sidebars.next()?;
    if sidebars.next().is_some()
        || !topology.panes.iter().any(|pane| {
            pane.tab_position == active_tab
                && pane.is_live_terminal()
                && !topology_pane_is_sidebar(pane)
        })
    {
        return None;
    }
    let sidebar_id = sidebar.native_id();
    let stranded = match switching_client {
        Some(client_id) => clients.iter().any(|client| {
            client.client_id == client_id
                && ZellijPaneId::try_from(&client.pane_id).ok() == Some(sidebar_id)
        }),
        None => matches!(
            clients,
            [client] if ZellijPaneId::try_from(&client.pane_id).ok() == Some(sidebar_id)
        ),
    };
    if !stranded {
        return None;
    }
    Some(PresenceTransition::ViewSwitched {
        focused: Some(pane_observation(sidebar)),
        prior: None,
        has_working: true,
        generation,
        clients: clients.to_vec(),
    })
}

fn topology_pane_is_sidebar(pane: &PaneTopologyPane) -> bool {
    !pane.is_plugin && pane.title.as_deref() == Some(SIDEBAR_CHROME_TITLE)
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum TopologyDecision {
    Accept,
    Reject,
    Stale,
}

fn topology_decision(
    existing: Option<&PaneTopologyCache>,
    incoming: &PaneTopologyCache,
    desired: Option<&PresenceDesired>,
    now_ms: u64,
) -> TopologyDecision {
    let Some(existing) = existing else {
        return TopologyDecision::Accept;
    };
    if !pane_topology_cache_is_fresh(existing, now_ms, None) {
        return TopologyDecision::Accept;
    }
    if incoming.writer != existing.writer {
        let clients = [existing, incoming]
            .into_iter()
            .filter(|cache| !cache.clients_withheld)
            .filter_map(|cache| {
                cache
                    .clients
                    .as_ref()
                    .filter(|clients| !clients.views.is_empty())
                    .map(|clients| (cache.produced_at_ms, clients))
            })
            .max_by_key(|(stamp, _)| *stamp)
            .map(|(_, clients)| clients);
        let incoming_rank = writer_rank(incoming.writer.as_ref(), desired, clients);
        let existing_rank = writer_rank(existing.writer.as_ref(), desired, clients);
        if incoming_rank < existing_rank {
            return TopologyDecision::Reject;
        }
        if incoming_rank > existing_rank {
            return TopologyDecision::Accept;
        }
    }
    // A future-stamped cache (the wall clock stepped back) fences nothing.
    if incoming.produced_at_ms < existing.produced_at_ms && existing.produced_at_ms <= now_ms {
        return TopologyDecision::Stale;
    }
    TopologyDecision::Accept
}

fn writer_rank(
    writer: Option<&TopologyWriter>,
    desired: Option<&PresenceDesired>,
    clients: Option<&TopologyClients>,
) -> (bool, bool, u64, u32) {
    let attached = writer.and_then(|writer| writer.attached_to(clients)) == Some(true);
    let matches_desired = desired.is_some_and(|desired| {
        writer.is_some_and(|writer| {
            writer.build.as_deref() == Some(desired.build.as_str())
                && writer.config.as_deref() == Some(desired.config.as_str())
        })
    });
    let (loaded_at_ms, plugin_id) = writer_generation(writer);
    (attached, matches_desired, loaded_at_ms, plugin_id)
}

fn writer_generation(writer: Option<&TopologyWriter>) -> (u64, u32) {
    writer.map_or((0, 0), |writer| writer.generation())
}

fn emit_topology_writer_changed(
    state: &StatePaths,
    session_name: &str,
    prior: Option<&TopologyWriter>,
    incoming: Option<&TopologyWriter>,
) {
    let (prior_loaded_at_ms, prior_plugin_id) = writer_generation(prior);
    let (loaded_at_ms, plugin_id) = writer_generation(incoming);
    DiagSink::under(
        state.root.clone(),
        state.workspace_id.clone(),
        session_name,
        None,
    )
    .emit(DiagEvent::TopologyWriterChanged {
        prior_plugin_id,
        prior_loaded_at_ms,
        plugin_id,
        loaded_at_ms,
    });
}

fn record_topology_write_rejected(
    state: &StatePaths,
    runtime: &RuntimePaths,
    incoming: &PaneTopologyCache,
    existing: &PaneTopologyCache,
    now_ms: u64,
) -> Result<(), ZellijWakeError> {
    let mut conflict = read_topology_writer_conflict(runtime).unwrap_or_default();
    if conflict.stale_writer != incoming.writer || conflict.accepted_writer != existing.writer {
        conflict.rejected_count = 0;
    }
    conflict.stale_writer = incoming.writer.clone();
    conflict.accepted_writer = existing.writer.clone();
    conflict.rejected_count = conflict.rejected_count.saturating_add(1);
    conflict.last_ms = now_ms;
    let emit_diag = now_ms.saturating_sub(conflict.last_diag_ms) >= TOPOLOGY_CONFLICT_DIAG_MS;
    if emit_diag {
        conflict.last_diag_ms = now_ms;
    }
    write_topology_writer_conflict(runtime, &conflict).map_err(ZellijWakeError::ConflictWrite)?;
    if emit_diag {
        let (loaded_at_ms, plugin_id) = writer_generation(incoming.writer.as_ref());
        let (accepted_loaded_at_ms, accepted_plugin_id) =
            writer_generation(existing.writer.as_ref());
        DiagSink::under(
            state.root.clone(),
            state.workspace_id.clone(),
            &incoming.session_name,
            None,
        )
        .emit_unlimited(DiagEvent::TopologyWriteRejected {
            plugin_id,
            loaded_at_ms,
            accepted_plugin_id,
            accepted_loaded_at_ms,
            rejected_count: conflict.rejected_count,
        });
    }
    Ok(())
}

fn clear_superseded_conflict(
    runtime: &RuntimePaths,
    writer: Option<&TopologyWriter>,
) -> Result<(), ZellijWakeError> {
    let Some(conflict) = read_topology_writer_conflict(runtime) else {
        return Ok(());
    };
    if writer == conflict.accepted_writer.as_ref() {
        return Ok(());
    }
    let path = topology_writer_conflict_path(runtime);
    match std::fs::remove_file(&path) {
        Ok(()) => {}
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => {}
        Err(source) => return Err(ZellijWakeError::ConflictClear { path, source }),
    }
    Ok(())
}

fn sanitize_topology_cache(cache: &mut PaneTopologyCache) {
    for pane in &mut cache.panes {
        if pane
            .pane_command
            .as_deref()
            .is_some_and(command_is_launch_chrome)
        {
            pane.pane_command = None;
        }
    }
}

fn write_plugin_presence_sample(
    state: &StatePaths,
    session_name: Option<String>,
    telemetry: &ZellijPluginTelemetry,
) {
    crate::diag::plugin_presence::append(
        &state.root,
        &PluginPresenceSample {
            at_ms: unix_now_ms(),
            session_name,
            plugin_id: telemetry.plugin_id,
            build: telemetry.build.clone(),
            loaded_at_ms: telemetry.loaded_at_ms,
            pages: telemetry.pages,
            bytes: telemetry.pages.saturating_mul(WASM_PAGE_BYTES),
            uptime_ms: telemetry.uptime_ms,
            commands: telemetry.commands,
            commands_succeeded: telemetry.commands_succeeded,
            stale_writer_rejections: telemetry.stale_writer_rejections,
            topology_failures: telemetry.topology_failures,
            other_failures: telemetry.other_failures,
            zellij_version: telemetry.zellij_version.clone(),
            last_failure: telemetry.last_failure.clone(),
        },
    );
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct TopologyWriterConflict {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub stale_writer: Option<TopologyWriter>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub accepted_writer: Option<TopologyWriter>,
    #[serde(default)]
    pub rejected_count: u64,
    #[serde(default)]
    pub last_ms: u64,
    #[serde(default)]
    pub last_diag_ms: u64,
}

fn topology_writer_conflict_path(runtime: &RuntimePaths) -> std::path::PathBuf {
    runtime.lane_path("topology-writer-conflict.json")
}

pub fn read_topology_writer_conflict(runtime: &RuntimePaths) -> Option<TopologyWriterConflict> {
    let bytes = std::fs::read(topology_writer_conflict_path(runtime)).ok()?;
    serde_json::from_slice(&bytes).ok()
}

fn write_topology_writer_conflict(
    runtime: &RuntimePaths,
    conflict: &TopologyWriterConflict,
) -> crate::disk::atomic::Result<()> {
    crate::disk::atomic::write_temp_then_rename_cache(
        &topology_writer_conflict_path(runtime),
        conflict,
    )
}

#[cfg(test)]
mod tests;
