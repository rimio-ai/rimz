//! Zellij topology and per-client input and mode caches published by the presence plugin through
//! `rimz sidebar wake`.
//!
//! The cache is Zellij's pushed pane projection, not proof of absence: it
//! carries the topology fields RimZ needs for pane projection, the
//! attached-client view when the plugin has sampled it, plus the
//! plugin-retained live foreground command.
//! `terminal_command` remains the pane's spawn command; `pane_command` is the
//! foreground display command.
//! `pane_cwd` follows Zellij's cwd events and `pane_pid` identifies each pane's
//! root process; targeted `/proc` reads supply cwd and resource enrichment.
//! Input records retain only each client's last action time, independently of topology writers.

use std::collections::{BTreeSet, HashSet};
use std::path::PathBuf;

use serde::{Deserialize, Serialize};

use crate::RuntimePaths;
use crate::ids::{MuxClientId, MuxName, PaneId};
use crate::mux::{ClientView, PRESENCE_STAMP_FRESH, PaneListing};
use crate::pane::{ClientPaneView, PaneRef, SIDEBAR_CHROME_TITLE};

#[derive(Debug, thiserror::Error)]
pub enum ClientInputWriteError {
    #[error("could not lock the client input record: {0}")]
    Lock(#[from] crate::disk::lock::LockErr),
    #[error("could not publish the client input record: {0}")]
    Write(#[from] crate::disk::atomic::AtomicErr),
}

#[derive(Serialize, Deserialize)]
struct ClientInput {
    session_name: String,
    client_id: u32,
    last_input_ms: u64,
}

#[derive(Debug, thiserror::Error)]
pub enum ClientModeWriteError {
    #[error("could not lock the client mode record: {0}")]
    Lock(#[from] crate::disk::lock::LockErr),
    #[error("could not publish the client mode record: {0}")]
    Write(#[from] crate::disk::atomic::AtomicErr),
}

pub(crate) fn write_client_mode(
    runtime: &RuntimePaths,
    session: &str,
    client_id: u32,
    mode: &str,
    at_ms: u64,
) -> Result<(), ClientModeWriteError> {
    let (path, lock) = runtime.zellij_client_mode_paths(session, client_id);
    let _guard = crate::disk::lock::WorkspaceLock::acquire_with_timeout(
        &lock,
        std::time::Duration::from_secs(1),
    )?;
    if read_client_mode_record(runtime, session, client_id)
        .is_some_and(|record| record.at_ms >= at_ms)
    {
        return Ok(());
    }
    crate::disk::atomic::write_temp_then_rename_cache(
        &path,
        &ClientMode {
            session_name: session.to_owned(),
            client_id,
            mode: mode.to_owned(),
            at_ms,
        },
    )?;
    Ok(())
}

pub(super) fn read_client_mode(
    runtime: &RuntimePaths,
    session: &str,
    client_id: u32,
) -> Option<crate::pane::RoomMode> {
    use crate::pane::RoomMode;
    match read_client_mode_record(runtime, session, client_id)?
        .mode
        .as_str()
    {
        "tmux" => Some(RoomMode::Prefix),
        "pane" => Some(RoomMode::Pane),
        "tab" => Some(RoomMode::Tab),
        "resize" => Some(RoomMode::Resize),
        "move" => Some(RoomMode::Move),
        "scroll" | "search" | "entersearch" => Some(RoomMode::Scrollback),
        _ => None,
    }
}

#[derive(Serialize, Deserialize)]
struct ClientMode {
    session_name: String,
    client_id: u32,
    mode: String,
    at_ms: u64,
}

fn read_client_mode_record(
    runtime: &RuntimePaths,
    session: &str,
    client_id: u32,
) -> Option<ClientMode> {
    let bytes = std::fs::read(runtime.zellij_client_mode_paths(session, client_id).0).ok()?;
    let record: ClientMode = serde_json::from_slice(&bytes).ok()?;
    (record.session_name == session && record.client_id == client_id).then_some(record)
}

pub(super) fn read_client_modes(
    runtime: Option<&RuntimePaths>,
    session: &str,
    clients: &[ClientPaneView],
) -> std::collections::BTreeMap<MuxClientId, crate::pane::RoomMode> {
    let Some(runtime) = runtime else {
        return Default::default();
    };
    clients
        .iter()
        .filter_map(|client| {
            let MuxClientId::Zellij(id) = &client.client_id else {
                return None;
            };
            Some((
                client.client_id.clone(),
                read_client_mode(runtime, session, *id)?,
            ))
        })
        .collect()
}

pub(crate) fn write_client_input(
    runtime: &RuntimePaths,
    session: &str,
    client_id: u32,
    last_input_ms: u64,
) -> Result<(), ClientInputWriteError> {
    let (path, lock) = runtime.zellij_client_input_paths(session, client_id);
    let _guard = crate::disk::lock::WorkspaceLock::acquire_with_timeout(
        &lock,
        std::time::Duration::from_secs(1),
    )?;
    if read_client_input_ms(runtime, session, client_id).is_some_and(|at| at >= last_input_ms) {
        return Ok(());
    }
    crate::disk::atomic::write_temp_then_rename_cache(
        &path,
        &ClientInput {
            session_name: session.to_owned(),
            client_id,
            last_input_ms,
        },
    )?;
    Ok(())
}

pub(super) fn read_client_input_ms(
    runtime: &RuntimePaths,
    session: &str,
    client_id: u32,
) -> Option<u64> {
    let bytes = std::fs::read(runtime.zellij_client_input_paths(session, client_id).0).ok()?;
    let record: ClientInput = serde_json::from_slice(&bytes).ok()?;
    (record.session_name == session && record.client_id == client_id)
        .then_some(record.last_input_ms)
}

#[cfg(test)]
thread_local! {
    static READS: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
}

#[cfg(test)]
pub(crate) fn take_reads() -> usize {
    READS.with(|reads| reads.replace(0))
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PaneTopologyCache {
    pub session_name: String,
    pub produced_at_ms: u64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub writer: Option<TopologyWriter>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub focused_pane: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub clients: Option<TopologyClients>,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub clients_withheld: bool,
    #[serde(default)]
    pub panes: Vec<PaneTopologyPane>,
}

impl PaneTopologyCache {
    pub(crate) fn projected_session_focus(&self) -> Option<PaneId> {
        let clients = self
            .clients
            .clone()
            .map(|clients| clients.into_client_view(|_| None));
        project_session_focus(&self.panes, clients.as_ref(), self.focused_pane)
    }

    pub(super) fn into_pane_listing(
        self,
        session_name: String,
        authoritative: bool,
        runtime: Option<&RuntimePaths>,
    ) -> PaneListing {
        let Self {
            session_name: cache_session,
            produced_at_ms,
            focused_pane,
            clients,
            clients_withheld,
            panes,
            ..
        } = self;
        let client_view =
            clients.map(|clients| clients.into_client_view_with_runtime(runtime, &cache_session));
        let session_focus = project_session_focus(&panes, client_view.as_ref(), focused_pane);
        PaneListing {
            authoritative,
            views: Vec::new(),
            positions: panes
                .iter()
                .filter(|pane| pane.is_listed_pane())
                .filter_map(|pane| {
                    let position = u32::try_from(pane.view_position()).ok()?;
                    Some((format!("tab_{}", pane.view_position()), position))
                })
                .collect::<BTreeSet<_>>()
                .into_iter()
                .collect(),
            panes: panes
                .into_iter()
                .filter_map(|mut pane| {
                    if !pane.is_listed_pane() {
                        return None;
                    }
                    let command = pane.display_command();
                    Some(PaneRef {
                        pane_id: PaneId::from(pane.native_id()),
                        session_name: session_name.clone(),
                        view_id: Some(format!("tab_{}", pane.view_position())),
                        view_kind: Some(crate::mux::view_kind(MuxName::Zellij)),
                        view_name: pane.tab_name.take(),
                        title: pane.title.take(),
                        is_floating: pane.is_floating,
                        pane_pid: pane.pane_pid,
                        pane_process_start: None,
                        hosted_agent_kind: None,
                        hosted_agent_process_start: None,
                        command,
                        foreground_cmdline: None,
                        spawn_command: pane.spawn_command().map(str::to_owned),
                        cwd: pane.pane_cwd.take(),
                        resumed_session_id: None,
                        elevated_agent: None,
                        first_seen_at_ms: None,
                    })
                })
                .collect(),
            observed_at_ms: produced_at_ms,
            session_focus,
            client_view,
            client_sample_withheld: clients_withheld,
        }
    }
}

fn project_session_focus(
    panes: &[PaneTopologyPane],
    clients: Option<&ClientView>,
    legacy_focus: Option<u64>,
) -> Option<PaneId> {
    let live = panes
        .iter()
        .filter(|pane| pane.is_listed_pane())
        .map(|pane| PaneId::from(pane.native_id()))
        .collect::<HashSet<_>>();
    match clients {
        Some(clients) => {
            ClientView::unique_live_focus(&clients.clients, &clients.viewed_panes, &live)
        }
        None => legacy_focus
            .map(|id| PaneId::from(ZellijPaneId::Terminal(id)))
            .filter(|pane| live.contains(pane)),
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct TopologyClients {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub human_clients: Option<u32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub viewed_panes: Option<Vec<u64>>,
    #[serde(default)]
    pub views: Vec<TopologyClientView>,
}

impl TopologyClients {
    fn into_client_view_with_runtime(
        self,
        runtime: Option<&RuntimePaths>,
        session: &str,
    ) -> ClientView {
        let mut view = self.into_client_view(|id| {
            runtime.and_then(|runtime| read_client_input_ms(runtime, session, id))
        });
        view.presence.client_modes = read_client_modes(runtime, session, &view.clients);
        view
    }

    fn into_client_view(self, mut input_ms: impl FnMut(u32) -> Option<u64>) -> ClientView {
        let human_clients = self.human_clients.map_or_else(
            || {
                self.views
                    .iter()
                    .map(|view| view.client_id)
                    .collect::<BTreeSet<_>>()
                    .len()
            },
            |count| count as usize,
        );
        let viewed_panes = self.viewed_panes.unwrap_or_else(|| {
            self.views
                .iter()
                .filter_map(|view| view.pane_id.terminal_id())
                .collect::<BTreeSet<_>>()
                .into_iter()
                .collect()
        });
        let client_input_ms = self
            .views
            .iter()
            .filter_map(|view| {
                Some((
                    MuxClientId::Zellij(view.client_id),
                    input_ms(view.client_id)?,
                ))
            })
            .collect();
        ClientView {
            clients: self
                .views
                .into_iter()
                .map(|view| ClientPaneView {
                    client_id: MuxClientId::Zellij(view.client_id),
                    pane_id: PaneId::from(view.pane_id),
                })
                .collect(),
            presence: crate::mux::ClientPresence {
                human_clients,
                client_input_ms,
                ..Default::default()
            },
            viewed_panes: viewed_panes
                .into_iter()
                .map(|id| PaneId::from(ZellijPaneId::Terminal(id)))
                .collect(),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct TopologyClientView {
    pub client_id: u32,
    pub pane_id: ZellijPaneId,
}

/// One native Zellij pane identity. Terminal and plugin ordinals occupy
/// separate namespaces even when their numeric values match.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(tag = "kind", content = "id", rename_all = "snake_case")]
pub enum ZellijPaneId {
    Terminal(u64),
    Plugin(u64),
}

impl ZellijPaneId {
    pub const fn terminal_id(self) -> Option<u64> {
        match self {
            Self::Terminal(id) => Some(id),
            Self::Plugin(_) => None,
        }
    }

    /// Native target syntax accepted by Zellij actions.
    pub(super) fn action_target(self) -> String {
        match self {
            Self::Terminal(id) => format!("terminal_{id}"),
            Self::Plugin(id) => format!("plugin_{id}"),
        }
    }
}

impl From<ZellijPaneId> for PaneId {
    fn from(value: ZellijPaneId) -> Self {
        Self::from_parts(MuxName::Zellij, value.action_target())
    }
}

#[derive(Debug, thiserror::Error, PartialEq, Eq)]
#[error("pane `{0}` is not an exact Zellij terminal_<id> or plugin_<id>")]
pub struct InvalidZellijPaneId(PaneId);

impl TryFrom<&PaneId> for ZellijPaneId {
    type Error = InvalidZellijPaneId;

    fn try_from(value: &PaneId) -> Result<Self, Self::Error> {
        if value.mux() != MuxName::Zellij {
            return Err(InvalidZellijPaneId(value.clone()));
        }
        let parsed = value
            .raw()
            .strip_prefix("terminal_")
            .and_then(|raw| raw.parse::<u64>().ok())
            .map(Self::Terminal)
            .or_else(|| {
                value
                    .raw()
                    .strip_prefix("plugin_")
                    .and_then(|raw| raw.parse::<u64>().ok())
                    .map(Self::Plugin)
            });
        parsed.ok_or_else(|| InvalidZellijPaneId(value.clone()))
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct TopologyWriter {
    pub plugin_id: u32,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub client_id: Option<u16>,
    pub loaded_at_ms: u64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub build: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub config: Option<String>,
}

impl TopologyWriter {
    pub(crate) fn attached_to(&self, clients: Option<&TopologyClients>) -> Option<bool> {
        let client_id = self.client_id?;
        let views = &clients?.views;
        (!views.is_empty()).then(|| {
            views
                .iter()
                .any(|view| view.client_id == u32::from(client_id))
        })
    }

    pub fn generation(&self) -> (u64, u32) {
        (self.loaded_at_ms, self.plugin_id)
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PaneTopologyPane {
    pub id: u64,
    #[serde(default)]
    pub is_plugin: bool,
    #[serde(default)]
    pub is_fullscreen: bool,
    #[serde(default)]
    pub is_held: bool,
    #[serde(default)]
    pub exited: bool,
    #[serde(default)]
    pub is_suppressed: bool,
    #[serde(default)]
    pub is_floating: bool,
    #[serde(alias = "tab_id")]
    pub tab_position: u64,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub tab_viewed: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub stable_tab_id: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub tab_name: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub pane_columns: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub pane_x: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub title: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub pane_command: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub pane_cwd: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub pane_pid: Option<u32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub terminal_command: Option<String>,
}

impl PaneTopologyPane {
    pub(crate) fn native_id(&self) -> ZellijPaneId {
        if self.is_plugin {
            ZellijPaneId::Plugin(self.id)
        } else {
            ZellijPaneId::Terminal(self.id)
        }
    }

    /// A tiled terminal pane for geometry and sidebar reconcile: not plugin
    /// chrome, not suppressed, and not a floating overlay. Held and exited panes
    /// still occupy layout cells until Zellij closes them.
    pub(super) fn is_terminal(&self) -> bool {
        !self.is_plugin && !self.is_suppressed && !self.is_floating
    }

    /// A live terminal pane that belongs in the listing feed. Floating panes are
    /// included because agent discovery follows visible terminals, while
    /// geometry and reconcile use [`Self::is_terminal`] to exclude overlays.
    pub(super) fn is_listed_pane(&self) -> bool {
        !self.is_plugin && !self.is_suppressed && !self.is_held && !self.exited
    }

    /// A terminal pane Zellij reads and writes by id: held and exited panes
    /// count, plugin and suppressed panes do not. Pane I/O targets this set,
    /// since Zellij takes a write or capture on a plugin id, or on a pane
    /// another pane replaced in place, exits 0, and does nothing. A room pins
    /// `stacked_pane_list false`, so replacement is its one source of a
    /// suppressed pane.
    pub(super) fn holds_terminal(&self) -> bool {
        !self.is_plugin && !self.is_suppressed
    }

    /// A live tiled terminal pane. Command fields may still be absent for an
    /// implicit shell; the producer repairs raced-null fields when possible.
    pub(crate) fn is_live_terminal(&self) -> bool {
        self.is_listed_pane() && !self.is_floating
    }

    /// The live foreground command last observed by the presence plugin.
    pub(super) fn foreground_command(&self) -> Option<&str> {
        self.pane_command
            .as_deref()
            .filter(|value| !value.is_empty())
    }

    /// The launch command Zellij received when the pane was spawned.
    pub(super) fn spawn_command(&self) -> Option<&str> {
        self.terminal_command
            .as_deref()
            .filter(|command| !command.is_empty())
    }

    /// The display command for pane projection. Title-identified sidebar
    /// chrome wins because Zellij can omit its command fields.
    pub(super) fn display_command(&self) -> Option<String> {
        if !self.is_plugin && self.title.as_deref() == Some(SIDEBAR_CHROME_TITLE) {
            return Some(SIDEBAR_CHROME_TITLE.to_owned());
        }
        self.foreground_command().map(str::to_owned)
    }

    pub(super) fn view_position(&self) -> u64 {
        self.tab_position
    }
}

/// The plugin identity owner flows most recently asked Zellij to run. The
/// topology writer gate uses it to converge overlapping build generations.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PresenceDesired {
    pub build: String,
    pub config: String,
    pub recorded_at_ms: u64,
}

fn presence_desired_path(runtime: &RuntimePaths) -> PathBuf {
    runtime.lane_path("presence-desired.json")
}

pub fn read_presence_desired(runtime: &RuntimePaths) -> Option<PresenceDesired> {
    let bytes = std::fs::read(presence_desired_path(runtime)).ok()?;
    serde_json::from_slice(&bytes).ok()
}

pub(crate) fn write_presence_desired(
    runtime: &RuntimePaths,
    desired: &PresenceDesired,
) -> crate::disk::atomic::Result<()> {
    crate::disk::atomic::write_temp_then_rename_cache(&presence_desired_path(runtime), desired)
}

/// Path of the Zellij presence-plugin topology cache, beside the producer's
/// `snapshot.json` pane frame. The topology cache is Zellij's pane roster; the
/// normal producer frame still carries the rendered view-model.
pub(crate) fn pane_topology_cache_path(runtime: &RuntimePaths) -> PathBuf {
    runtime.lane_path("pane-topology.json")
}

/// Publish the plugin-provided pane topology. Cache-class: rename atomic, no
/// fsync, rebuilt by the next presence event or by the CLI fallback.
pub fn write_pane_topology_cache(
    runtime: &RuntimePaths,
    cache: &PaneTopologyCache,
) -> crate::disk::atomic::Result<()> {
    crate::disk::atomic::write_temp_then_rename_cache(&pane_topology_cache_path(runtime), cache)
}

/// Read a same-session topology cache regardless of freshness. `None` means
/// absent, unreadable, or for another session.
pub fn read_pane_topology_cache(
    runtime: &RuntimePaths,
    session: &str,
) -> Option<PaneTopologyCache> {
    #[cfg(test)]
    READS.with(|reads| reads.set(reads.get() + 1));
    let bytes = std::fs::read(pane_topology_cache_path(runtime)).ok()?;
    let cache: PaneTopologyCache = serde_json::from_slice(&bytes).ok()?;
    (cache.session_name == session).then_some(cache)
}

#[derive(Deserialize)]
struct PaneTopologyClientsOnly {
    session_name: String,
    produced_at_ms: u64,
    #[serde(default)]
    clients: Option<TopologyClients>,
    #[serde(default)]
    clients_withheld: bool,
}

fn produced_at_is_fresh(produced_at_ms: u64, now_ms: u64, min_produced_at_ms: Option<u64>) -> bool {
    let fresh = now_ms.saturating_sub(produced_at_ms) <= PRESENCE_STAMP_FRESH.as_millis() as u64;
    let new_enough = min_produced_at_ms.is_none_or(|min| produced_at_ms >= min);
    fresh && new_enough
}

/// Read only the pushed client view and `produced_at_ms` from
/// `pane-topology.json`, skipping pane-roster deserialization, and join
/// per-client input and mode records when fresh and not withheld.
pub(super) fn read_fresh_cached_client_view(
    runtime: &RuntimePaths,
    session: &str,
    now_ms: u64,
) -> Option<(u64, ClientView)> {
    #[cfg(test)]
    READS.with(|reads| reads.set(reads.get() + 1));
    let bytes = std::fs::read(pane_topology_cache_path(runtime)).ok()?;
    let cache: PaneTopologyClientsOnly = serde_json::from_slice(&bytes).ok()?;
    if cache.session_name != session
        || cache.clients_withheld
        || !produced_at_is_fresh(cache.produced_at_ms, now_ms, None)
    {
        return None;
    }
    let view = cache
        .clients?
        .into_client_view_with_runtime(Some(runtime), &cache.session_name);
    Some((cache.produced_at_ms, view))
}

/// Whether a same-session plugin topology payload is young enough to use as
/// Zellij's roster. The window matches the presence liveness window so one
/// normal keepalive jitter does not fail a read. Normal verification pulls use
/// no topology floor: the wake that asks for verification has already written
/// the topology payload it carries. The optional floor requires a topology at
/// least as new as the observation the caller reacts to; structural reconcile
/// reads the live pane list instead.
pub fn pane_topology_cache_is_fresh(
    cache: &PaneTopologyCache,
    now_ms: u64,
    min_produced_at_ms: Option<u64>,
) -> bool {
    produced_at_is_fresh(cache.produced_at_ms, now_ms, min_produced_at_ms)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn client_input_records_are_session_and_client_scoped() {
        let temp = tempfile::TempDir::new().unwrap();
        let runtime = RuntimePaths::under(
            crate::ids::WorkspaceId::from_project_root(temp.path()),
            temp.path(),
        )
        .unwrap();
        let path = runtime.zellij_client_input_paths("room-a", 7).0;
        let mut observed = Vec::new();
        for (session, client) in [("room-a", 7), ("room-b", 7), ("room-a", 8)] {
            crate::disk::atomic::write_temp_then_rename_cache(
                &path,
                &serde_json::json!({
                    "session_name": session, "client_id": client, "last_input_ms": 1_234,
                }),
            )
            .unwrap();
            observed.push(read_client_input_ms(&runtime, "room-a", 7));
        }
        assert_eq!(observed, [Some(1_234), None, None]);
    }
    use crate::ids::WorkspaceId;
    use crate::sidebar::FRESH_PANE_GRACE;
    use crate::utils::time::unix_now_ms;

    #[test]
    fn pane_topology_cache_freshness_honors_requested_floor() {
        let cache = PaneTopologyCache {
            session_name: "rimz-test".to_owned(),
            produced_at_ms: 100,
            writer: None,
            focused_pane: None,
            clients_withheld: false,
            clients: None,
            panes: Vec::new(),
        };

        assert!(pane_topology_cache_is_fresh(&cache, 101, Some(100)));
        assert!(!pane_topology_cache_is_fresh(&cache, 101, Some(101)));
    }

    #[test]
    fn topology_listing_carries_native_tab_positions() {
        let cache: PaneTopologyCache = serde_json::from_value(serde_json::json!({
            "session_name": "rimz-test", "produced_at_ms": 42,
            "panes": [{"id": 7, "tab_position": 4}, {"id": 8, "tab_position": 4}]
        }))
        .unwrap();
        assert_eq!(
            cache
                .into_pane_listing("rimz-test".to_owned(), false, None)
                .positions,
            vec![("tab_4".to_owned(), 4)],
        );
    }

    #[test]
    fn withheld_clients_marker_survives_cache_and_listing() {
        let mut payload = serde_json::json!({
            "session_name": "rimz-test",
            "produced_at_ms": 42,
            "panes": []
        });
        let old: PaneTopologyCache = serde_json::from_value(payload.clone()).unwrap();
        assert!(
            !old.clone()
                .into_pane_listing("rimz-test".to_owned(), false, None)
                .client_sample_withheld
        );
        assert!(
            serde_json::to_value(old)
                .unwrap()
                .get("clients_withheld")
                .is_none()
        );

        payload["clients_withheld"] = true.into();
        let cache: PaneTopologyCache = serde_json::from_value(payload.clone()).unwrap();
        assert_eq!(serde_json::to_value(&cache).unwrap(), payload);
        let listing = cache.into_pane_listing("rimz-test".to_owned(), false, None);
        assert!(listing.client_sample_withheld);
        assert!(listing.client_view.is_none());
        assert!(listing.session_focus.is_none());
    }

    #[test]
    fn pane_topology_reap_floor_rejects_cache_older_than_fresh_pane_grace() {
        let now = unix_now_ms();
        let grace_ms = FRESH_PANE_GRACE.as_millis() as u64;
        let floor = now.saturating_sub(grace_ms);
        let old_cache = PaneTopologyCache {
            session_name: "rimz-test".to_owned(),
            produced_at_ms: floor.saturating_sub(1),
            writer: None,
            focused_pane: None,
            clients_withheld: false,
            clients: None,
            panes: Vec::new(),
        };
        let fresh_cache = PaneTopologyCache {
            produced_at_ms: floor,
            ..old_cache.clone()
        };

        assert!(!pane_topology_cache_is_fresh(&old_cache, now, Some(floor)));
        assert!(pane_topology_cache_is_fresh(&fresh_cache, now, Some(floor)));
    }

    #[test]
    fn desired_presence_identity_round_trips() {
        let dir = tempfile::tempdir().unwrap();
        let workspace = WorkspaceId::from_project_root(dir.path());
        let runtime = RuntimePaths::under(workspace, dir.path()).unwrap();
        runtime.ensure_dirs().unwrap();
        let desired = PresenceDesired {
            build: "wasm-build".to_owned(),
            config: "config-hash".to_owned(),
            recorded_at_ms: 42,
        };

        write_presence_desired(&runtime, &desired).unwrap();

        assert_eq!(read_presence_desired(&runtime), Some(desired));
    }

    fn test_pane(id: u64, tab_position: u64, title: &str) -> PaneTopologyPane {
        PaneTopologyPane {
            id,
            is_plugin: false,
            is_fullscreen: false,
            is_held: false,
            exited: false,
            is_suppressed: false,
            is_floating: false,
            tab_position,
            tab_viewed: false,
            stable_tab_id: None,
            tab_name: None,
            pane_columns: None,
            pane_x: None,
            title: Some(title.to_owned()),
            pane_command: None,
            pane_cwd: None,
            pane_pid: None,
            terminal_command: None,
        }
    }

    #[test]
    fn native_identity_enforces_exact_namespace_grammar() {
        let terminal = ZellijPaneId::Terminal(7);
        let plugin = ZellijPaneId::Plugin(7);
        assert_ne!(terminal, plugin);
        assert_eq!(PaneId::from(terminal).as_str(), "zellij:terminal_7");
        assert_eq!(PaneId::from(plugin).as_str(), "zellij:plugin_7");
        assert_eq!(terminal.action_target(), "terminal_7");
        assert_eq!(plugin.action_target(), "plugin_7");

        for invalid in [
            PaneId::from_parts(MuxName::Tmux, "%7"),
            PaneId::from_parts(MuxName::Zellij, "terminal_"),
            PaneId::from_parts(MuxName::Zellij, "terminal_7x"),
            PaneId::from_parts(MuxName::Zellij, "plugin_-1"),
            PaneId::from_parts(MuxName::Zellij, "terminal_18446744073709551616"),
        ] {
            assert!(ZellijPaneId::try_from(&invalid).is_err(), "{invalid}");
        }
    }

    #[test]
    fn current_clients_override_conflicting_legacy_focus() {
        let mut cache = PaneTopologyCache {
            session_name: "rimz-test".to_owned(),
            produced_at_ms: 42,
            writer: None,
            focused_pane: Some(1),
            clients_withheld: false,
            clients: Some(TopologyClients {
                human_clients: None,
                viewed_panes: None,
                views: vec![TopologyClientView {
                    client_id: 3,
                    pane_id: ZellijPaneId::Terminal(2),
                }],
            }),
            panes: vec![test_pane(1, 0, "one"), test_pane(2, 0, "two")],
        };
        assert_eq!(
            cache.projected_session_focus(),
            Some(PaneId::from(ZellijPaneId::Terminal(2)))
        );

        cache.clients = None;
        assert_eq!(
            cache.projected_session_focus(),
            Some(PaneId::from(ZellijPaneId::Terminal(1)))
        );
    }

    /// The topology cache is a wire format shared with the
    /// `rimz-presence-zellij` wasm plugin, which keeps its own deployment
    /// lifetime: a running older plugin writes payloads this host must read, and
    /// a newer plugin writes fields an older host must tolerate. Each row parses
    /// a payload, re-serializes it, and checks every pointer survives the trip —
    /// `None` meaning the key must not be emitted at all.
    #[test]
    fn topology_wire_format_survives_plugin_generation_skew() {
        use serde_json::{Value, json};

        /// Pointers into the re-serialized payload, each with the value it must
        /// carry — `None` when the key must not be emitted at all.
        type Pointers<'a> = &'a [(&'a str, Option<Value>)];

        let cases: &[(&str, &str, Pointers)] = &[
            (
                "a legacy payload leaves every optional absent",
                r#"{"session_name":"rimz-test","produced_at_ms":42,"panes":[{"id":7,"tab_position":0}]}"#,
                &[
                    ("/focused_pane", None),
                    ("/writer", None),
                    ("/clients", None),
                    ("/panes/0/pane_pid", None),
                    ("/panes/0/pane_cwd", None),
                    ("/panes/0/tab_viewed", None),
                ],
            ),
            (
                "a viewed tab round-trips",
                r#"{"session_name":"rimz-test","produced_at_ms":42,"panes":[{"id":7,"tab_position":0,"tab_viewed":true}]}"#,
                &[("/panes/0/tab_viewed", Some(json!(true)))],
            ),
            (
                "an unviewed tab omits the field",
                r#"{"session_name":"rimz-test","produced_at_ms":42,"panes":[{"id":7,"tab_position":0,"tab_viewed":false}]}"#,
                &[("/panes/0/tab_viewed", None)],
            ),
            (
                "the focused pane round-trips",
                r#"{"session_name":"rimz-test","produced_at_ms":42,"focused_pane":7,"panes":[]}"#,
                &[("/focused_pane", Some(json!(7)))],
            ),
            (
                "a writer without identity fields omits them",
                r#"{"session_name":"rimz-test","produced_at_ms":42,"writer":{"plugin_id":9,"loaded_at_ms":1000},"panes":[]}"#,
                &[
                    ("/writer/plugin_id", Some(json!(9))),
                    ("/writer/loaded_at_ms", Some(json!(1000))),
                    ("/writer/build", None),
                    ("/writer/config", None),
                ],
            ),
            (
                "a writer carrying build and config round-trips both",
                r#"{"session_name":"rimz-test","produced_at_ms":42,"writer":{"plugin_id":9,"loaded_at_ms":1000,"build":"wasm-build","config":"config-hash"},"panes":[]}"#,
                &[
                    ("/writer/build", Some(json!("wasm-build"))),
                    ("/writer/config", Some(json!("config-hash"))),
                ],
            ),
            (
                "clients round-trip, tagging each pane id with its namespace",
                r#"{"session_name":"rimz-test","produced_at_ms":42,"clients":{"human_clients":2,"viewed_panes":[7],"views":[{"client_id":3,"pane_id":{"kind":"terminal","id":7}},{"client_id":4,"pane_id":{"kind":"plugin","id":9}}]},"panes":[]}"#,
                &[
                    ("/clients/human_clients", Some(json!(2))),
                    ("/clients/viewed_panes", Some(json!([7]))),
                    ("/clients/views/0/pane_id/kind", Some(json!("terminal"))),
                    ("/clients/views/1/pane_id/kind", Some(json!("plugin"))),
                    ("/clients/views/1/pane_id/id", Some(json!(9))),
                ],
            ),
            (
                "a pane pid round-trips",
                r#"{"session_name":"rimz-test","produced_at_ms":42,"panes":[{"id":7,"tab_position":0,"pane_pid":707}]}"#,
                &[("/panes/0/pane_pid", Some(json!(707)))],
            ),
            (
                "a pane cwd round-trips",
                r#"{"session_name":"rimz-test","produced_at_ms":42,"panes":[{"id":7,"tab_position":0,"pane_command":"zsh","pane_cwd":"/repo/main"}]}"#,
                &[("/panes/0/pane_cwd", Some(json!("/repo/main")))],
            ),
            (
                "a retired focus-resolution field is dropped rather than echoed",
                r#"{"session_name":"rimz-test","produced_at_ms":42,"active_panes":{"0":7,"1":11},"panes":[]}"#,
                &[("/active_panes", None)],
            ),
        ];

        for (skew, payload, pointers) in cases {
            let cache: PaneTopologyCache =
                serde_json::from_str(payload).unwrap_or_else(|err| panic!("{skew}: {err}"));
            let encoded = serde_json::to_value(&cache).expect("topology serializes");
            for (pointer, expected) in *pointers {
                assert_eq!(
                    encoded.pointer(pointer),
                    expected.as_ref(),
                    "{skew}: {pointer}"
                );
            }
        }
    }

    #[test]
    fn client_view_derives_presence_from_distinct_views() {
        // Neither `human_clients` nor `viewed_panes` is published, so both
        // derive from `views` — and the repeated client_id counts once.
        let cache: PaneTopologyCache = serde_json::from_str(
            r#"{"session_name":"rimz-test","produced_at_ms":42,"clients":{"views":[
                {"client_id":3,"pane_id":{"kind":"terminal","id":7}},
                {"client_id":3,"pane_id":{"kind":"terminal","id":7}},
                {"client_id":4,"pane_id":{"kind":"plugin","id":9}}
            ]},"panes":[]}"#,
        )
        .expect("views-only topology parses");

        let view = cache
            .clients
            .expect("client sample")
            .into_client_view(|_| None);

        assert_eq!(view.presence.human_clients, 2);
        assert_eq!(
            view.viewed_panes,
            vec![PaneId::from(ZellijPaneId::Terminal(7))]
        );
    }

    #[test]
    fn cached_client_view_joins_attached_clients_and_rejects_withheld_or_stale_cache() {
        use std::collections::BTreeMap;

        use super::super::ZellijBackend;
        use crate::mux::MuxBackend;

        let dir = tempfile::tempdir().unwrap();
        let workspace = WorkspaceId::from_project_root(dir.path());
        let runtime = RuntimePaths::under(workspace, dir.path()).unwrap();
        runtime.ensure_dirs().unwrap();
        let now = unix_now_ms();
        let panes = vec![test_pane(7, 0, "zsh"), test_pane(8, 0, "zsh")];
        for (id, stamp) in [(1, 1_000), (2, 2_000), (99, 99_000)] {
            write_client_input(&runtime, "rimz-test", id, stamp).unwrap();
            write_client_mode(&runtime, "rimz-test", id, "tmux", stamp).unwrap();
        }
        let backend = ZellijBackend::default();

        assert!(backend.cached_client_view(&runtime, "rimz-test").is_none());

        let mut cache = PaneTopologyCache {
            session_name: "rimz-test".to_owned(),
            produced_at_ms: now,
            writer: None,
            focused_pane: None,
            clients: Some(TopologyClients {
                human_clients: None,
                viewed_panes: None,
                views: vec![
                    TopologyClientView {
                        client_id: 1,
                        pane_id: ZellijPaneId::Terminal(7),
                    },
                    TopologyClientView {
                        client_id: 2,
                        pane_id: ZellijPaneId::Terminal(8),
                    },
                ],
            }),
            clients_withheld: false,
            panes,
        };
        write_pane_topology_cache(&runtime, &cache).unwrap();

        let _ = take_reads();
        let (produced_at_ms, view) = backend
            .cached_client_view(&runtime, "rimz-test")
            .expect("fresh non-withheld cache produces a client view");
        assert_eq!(take_reads(), 1);
        assert_eq!(produced_at_ms, now);
        assert_eq!(view.presence.human_clients, 2);
        assert_eq!(
            view.presence.client_input_ms,
            BTreeMap::from([
                (MuxClientId::Zellij(1), 1_000),
                (MuxClientId::Zellij(2), 2_000),
            ])
        );
        assert_eq!(
            view.presence.client_modes,
            BTreeMap::from([
                (MuxClientId::Zellij(1), crate::pane::RoomMode::Prefix),
                (MuxClientId::Zellij(2), crate::pane::RoomMode::Prefix),
            ])
        );
        assert!(
            backend
                .cached_client_view(&runtime, "other-session")
                .is_none()
        );
        assert!(
            crate::mux::tmux::TmuxBackend::default()
                .cached_client_view(&runtime, "rimz-test")
                .is_none()
        );

        cache.clients = Some(TopologyClients {
            human_clients: None,
            viewed_panes: None,
            views: Vec::new(),
        });
        write_pane_topology_cache(&runtime, &cache).unwrap();
        let (detached_at, detached) = backend
            .cached_client_view(&runtime, "rimz-test")
            .expect("empty attached-client list stays Some");
        assert_eq!(detached_at, now);
        assert_eq!(detached.presence.human_clients, 0);
        assert!(detached.clients.is_empty());

        cache.clients = None;
        write_pane_topology_cache(&runtime, &cache).unwrap();
        assert!(backend.cached_client_view(&runtime, "rimz-test").is_none());

        cache.clients = Some(TopologyClients {
            human_clients: None,
            viewed_panes: None,
            views: vec![TopologyClientView {
                client_id: 1,
                pane_id: ZellijPaneId::Terminal(7),
            }],
        });
        cache.clients_withheld = true;
        write_pane_topology_cache(&runtime, &cache).unwrap();
        assert!(backend.cached_client_view(&runtime, "rimz-test").is_none());

        cache.clients_withheld = false;
        cache.produced_at_ms = now.saturating_sub(PRESENCE_STAMP_FRESH.as_millis() as u64 + 1);
        write_pane_topology_cache(&runtime, &cache).unwrap();
        assert!(backend.cached_client_view(&runtime, "rimz-test").is_none());

        // Clients-only deserialization skips `panes`: even malformed pane
        // entries still produce `(produced_at_ms, ClientView)` and count one
        // topology cache read.
        crate::disk::atomic::write_temp_then_rename_cache(
            &pane_topology_cache_path(&runtime),
            &serde_json::json!({
                "session_name": "rimz-test",
                "produced_at_ms": now,
                "clients": {
                    "views": [
                        {"client_id": 1, "pane_id": {"kind": "terminal", "id": 7}}
                    ]
                },
                "panes": [{"not_a_pane": true}]
            }),
        )
        .unwrap();
        let _ = take_reads();
        let (clients_only_at, clients_only_view) = backend
            .cached_client_view(&runtime, "rimz-test")
            .expect("clients-only cached read must skip deserializing panes");
        assert_eq!(take_reads(), 1);
        assert_eq!(clients_only_at, now);
        assert_eq!(clients_only_view.presence.human_clients, 1);
    }
}
