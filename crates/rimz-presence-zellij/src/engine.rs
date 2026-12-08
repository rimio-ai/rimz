//! Host-testable decision engine for the Zellij presence plugin.
//!
//! The wasm shell projects Zellij events into this module, then executes the
//! returned [`Effect`]s. This keeps room state, poke timing, focus correction,
//! permission gating, and topology publication testable on the host target.

use std::collections::BTreeMap;
use std::collections::BTreeSet;

use crate::policy::{self, ForegroundCommandUpdate, PaneFields, Poke, PokePolicy, TimerGate};
use crate::wire::{self, PluginTelemetry};

pub use crate::policy::{ClientPaneId as ProjectedPaneId, ClientViewEntry as ProjectedClientFocus};

/// Host lookups the engine needs mid-decision.
pub trait Host {
    fn pane_pid(&self, pane_id: u32) -> Option<u32>;
    fn telemetry(&self) -> PluginTelemetry;
}

/// Who sent a `rimz:palette` pipe.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PaletteSender {
    /// A keybind's `MessagePluginId`, addressed to the pressing client's replica.
    OwnClientKey,
    /// Any other sender, such as a CLI `zellij pipe`, which may reach every replica.
    Broadcast,
}

/// What the shell must execute, in order.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Effect {
    /// Fire-and-forget presence wake whose failures can trigger binary recovery.
    /// The shell pins its cwd to `/` so a deleted launch worktree cannot strand the plugin.
    RunCommand {
        argv: Vec<String>,
        topology_issued_at: Option<u64>,
    },
    /// Explicit key actions whose exit status must not change wake-fork recovery.
    RunKeyCommand { argv: Vec<String> },
    /// Suppress this plugin's own pane.
    HideSelf,
    /// Runtime `reconfigure(kdl, false)`.
    Reconfigure(String),
    /// Close this plugin instance.
    CloseSelf,
    /// Arm one host timer, in milliseconds from now.
    SetTimeout(u64),
    /// Ask Zellij to deliver focused client panes via `Event::ListClients`.
    ListClients,
    /// Close this pane by id, for this replica's client.
    ClosePane(ProjectedPaneId),
    /// Focus this pane by id, for this replica's client.
    FocusPane(ProjectedPaneId),
    /// Move this client's focused pane, as the native `MovePane`.
    MovePane(wire::Direction),
    /// Split this client's focused pane, as the native `NewPane`.
    SplitPane(wire::Direction),
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum ClientQueryPurpose {
    General,
    SwitchSettled { generation: u64, tab: usize },
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct InFlightClientQuery {
    purpose: ClientQueryPurpose,
    issued_at: u64,
    roster_invalidated: bool,
    focus_invalidated: bool,
    deadline: u64,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct PendingSwitch {
    generation: u64,
    tab: usize,
    settle_at: u64,
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
enum FocusMode {
    #[default]
    Stable,
    Switching(PendingSwitch),
}

struct SettledSwitch {
    tab: usize,
    generation: u64,
    clients: Vec<ProjectedClientFocus>,
}

#[derive(Default)]
struct FocusUpdate {
    settled: Option<SettledSwitch>,
    sample_changed: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum FocusWork {
    ListClients,
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
enum PanePid {
    #[default]
    Unprobed,
    Missing,
    Known(u32),
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
struct PaneKey {
    is_plugin: bool,
    id: u32,
}

impl From<ProjectedPaneId> for PaneKey {
    fn from(pane: ProjectedPaneId) -> Self {
        match pane {
            ProjectedPaneId::Terminal(id) => Self {
                is_plugin: false,
                id,
            },
            ProjectedPaneId::Plugin(id) => Self {
                is_plugin: true,
                id,
            },
        }
    }
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
struct PaneState {
    manifest: Option<PaneFields>,
    foreground: Option<String>,
    shell: Option<String>,
    cwd: Option<String>,
    pid: PanePid,
}

#[derive(Debug, Default)]
struct RoomState {
    panes: BTreeMap<PaneKey, PaneState>,
    manifest_applied: bool,
}

impl RoomState {
    fn has_manifest(&self) -> bool {
        self.manifest_applied
    }

    fn roster(&self) -> Vec<(PaneKey, Option<usize>)> {
        self.panes
            .iter()
            .map(|(key, state)| (*key, state.tab()))
            .collect()
    }

    fn apply_manifest(
        &mut self,
        projected: BTreeMap<usize, Vec<PaneFields>>,
        host: &impl Host,
    ) -> bool {
        let before = self.panes.clone();
        self.manifest_applied = true;
        for (tab, panes) in projected {
            if panes.is_empty() {
                continue;
            }
            let reported = panes
                .iter()
                .map(|pane| PaneKey {
                    is_plugin: pane.is_plugin,
                    id: pane.id,
                })
                .collect::<BTreeSet<_>>();
            self.panes
                .retain(|key, state| state.tab() != Some(tab) || reported.contains(key));
            for pane in panes {
                let key = PaneKey {
                    is_plugin: pane.is_plugin,
                    id: pane.id,
                };
                match self.panes.get_mut(&key) {
                    Some(state) => state.apply_manifest(pane),
                    None => {
                        self.panes.insert(key, PaneState::from_manifest(pane));
                    }
                }
            }
        }
        self.probe_missing_pids(host);
        self.panes != before
    }

    fn probe_missing_pids(&mut self, host: &impl Host) {
        let live = self
            .panes
            .iter()
            .filter(|(key, state)| state.is_live_terminal(**key))
            .map(|(key, _)| key.id)
            .collect::<Vec<_>>();
        for id in live {
            let key = PaneKey {
                is_plugin: false,
                id,
            };
            if let Some(state) = self.panes.get_mut(&key)
                && state.pid == PanePid::Unprobed
            {
                state.pid = host.pane_pid(id).map_or(PanePid::Missing, PanePid::Known);
            }
        }
    }

    fn update_foreground(&mut self, pane: ProjectedPaneId, command: Option<String>) -> bool {
        let ProjectedPaneId::Terminal(id) = pane else {
            return false;
        };
        let state = self
            .panes
            .entry(PaneKey::terminal(id))
            .or_insert_with(PaneState::pending);
        if state.foreground == command {
            return false;
        }
        state.foreground = command;
        true
    }

    fn update_shell(&mut self, pane: ProjectedPaneId, command: String) -> bool {
        let ProjectedPaneId::Terminal(id) = pane else {
            return false;
        };
        let state = self
            .panes
            .entry(PaneKey::terminal(id))
            .or_insert_with(PaneState::pending);
        if state.foreground.is_none() && state.shell.as_deref() == Some(&command) {
            return false;
        }
        state.foreground = None;
        state.shell = Some(command);
        true
    }

    fn update_cwd(&mut self, pane: ProjectedPaneId, cwd: Option<String>) -> bool {
        let ProjectedPaneId::Terminal(id) = pane else {
            return false;
        };
        let state = self
            .panes
            .entry(PaneKey::terminal(id))
            .or_insert_with(PaneState::pending);
        if state.cwd == cwd {
            return false;
        }
        state.cwd = cwd;
        true
    }

    fn close_pane(&mut self, pane: ProjectedPaneId) -> bool {
        let Some(removed) = self.panes.remove(&pane.into()) else {
            return false;
        };
        let closed_tab = removed.tab();
        for state in self.panes.values_mut() {
            if closed_tab.is_none() || state.tab() == closed_tab {
                state.clear_geometry();
            }
        }
        true
    }

    fn published_panes(&self) -> Vec<PaneFields> {
        let mut panes = self
            .panes
            .iter()
            .filter_map(|(key, state)| state.tab().map(|tab| (tab, key, state)))
            .collect::<Vec<_>>();
        panes.sort_unstable_by_key(|(tab, key, _)| (*tab, **key));
        panes
            .into_iter()
            .filter_map(|(_, _, state)| state.published())
            .collect()
    }
}

impl PaneKey {
    fn terminal(id: u32) -> Self {
        Self {
            is_plugin: false,
            id,
        }
    }
}

impl PaneState {
    fn from_manifest(mut pane: PaneFields) -> Self {
        let foreground = pane.pane_command.take();
        let cwd = pane.pane_cwd.take();
        let pid = pane
            .pane_pid
            .take()
            .map_or(PanePid::Unprobed, PanePid::Known);
        Self {
            manifest: Some(pane),
            foreground,
            shell: None,
            cwd,
            pid,
        }
    }

    fn pending() -> Self {
        Self::default()
    }

    fn apply_manifest(&mut self, pane: PaneFields) {
        self.manifest = Some(pane);
    }

    fn clear_geometry(&mut self) {
        if let Some(manifest) = self.manifest.as_mut() {
            manifest.pane_x = None;
            manifest.pane_columns = None;
        }
    }

    fn tab(&self) -> Option<usize> {
        self.manifest
            .as_ref()
            .and_then(|pane| pane.tab_position.try_into().ok())
    }

    fn is_live_terminal(&self, key: PaneKey) -> bool {
        !key.is_plugin
            && self.manifest.as_ref().is_some_and(|pane| {
                !pane.is_suppressed && !pane.is_floating && !pane.exited && !pane.is_held
            })
    }

    fn published(&self) -> Option<PaneFields> {
        let mut pane = self.manifest.clone()?;
        pane.pane_command = self.foreground.as_ref().or(self.shell.as_ref()).cloned();
        pane.pane_cwd.clone_from(&self.cwd);
        pane.pane_pid = match self.pid {
            PanePid::Known(pid) => Some(pid),
            PanePid::Unprobed | PanePid::Missing => None,
        };
        Some(pane)
    }
}

#[derive(Debug, Default)]
struct FocusSync {
    active_tab: Option<usize>,
    generation: u64,
    mode: FocusMode,
    action_focus_due_at: Option<u64>,
    in_flight: Option<InFlightClientQuery>,
    queued: Option<ClientQueryPurpose>,
    stale_replies: u32,
    connected_clients: Option<usize>,
    client_sample: Option<policy::ClientSample>,
    roster_changed_at: Option<u64>,
    publish_sample_from: Option<u64>,
}

impl FocusSync {
    fn invalidate_client_sample(&mut self, now: u64) {
        self.roster_changed_at = Some(now);
        if let Some(query) = self.in_flight.as_mut() {
            query.roster_invalidated = true;
        }
        self.request_general_observation();
    }

    fn mark_focus_publish(&mut self, now: u64) {
        self.publish_sample_from = Some(
            self.publish_sample_from
                .map_or(now, |existing| existing.max(now)),
        );
        if let Some(query) = self.in_flight.as_mut() {
            query.focus_invalidated = true;
        }
    }

    fn request_focus_observation(&mut self, now: u64) {
        self.mark_focus_publish(now);
        self.request_general_observation();
    }

    fn request_peer_focus_observation(&mut self, now: u64) {
        let settle_at = now.saturating_add(policy::ACTION_FOCUS_SETTLE_MS);
        self.mark_focus_publish(settle_at);
        self.action_focus_due_at = Some(settle_at);
    }

    fn request_action_observation(&mut self, now: u64) {
        self.action_focus_due_at = Some(now.saturating_add(policy::ACTION_FOCUS_SETTLE_MS));
    }

    fn request_general_observation(&mut self) {
        if self.publish_sample_from.is_none() {
            self.action_focus_due_at = None;
        }
        self.queue(ClientQueryPurpose::General);
    }

    fn accept_tab_update(&mut self, active: Option<usize>, tab_focus_changed: bool, now: u64) {
        let previous_active = self.active_tab;
        self.active_tab = active;
        match (previous_active, active) {
            (Some(previous), Some(next)) if previous != next => {
                if self.publish_sample_from.is_none() {
                    self.action_focus_due_at = None;
                }
                self.generation = self.generation.wrapping_add(1);
                let pending = PendingSwitch {
                    generation: self.generation,
                    tab: next,
                    settle_at: now.saturating_add(policy::FOCUS_SETTLE_MS),
                };
                self.mode = FocusMode::Switching(pending);
            }
            (Some(_), None) => {
                self.mode = FocusMode::Stable;
                self.request_general_observation();
            }
            (None, Some(_)) => self.request_general_observation(),
            _ if tab_focus_changed => self.request_general_observation(),
            _ => {}
        }
    }

    fn accept_connected_clients(&mut self, connected_clients: Option<usize>) {
        if let Some(connected_clients) = connected_clients
            && self.connected_clients != Some(connected_clients)
        {
            self.connected_clients = Some(connected_clients);
            self.request_general_observation();
        }
    }

    fn accept_client_sample(
        &mut self,
        clients: Vec<ProjectedClientFocus>,
        now: u64,
    ) -> FocusUpdate {
        let query = self.consume_reply(now);
        if query.is_some_and(|query| query.focus_invalidated) {
            return FocusUpdate::default();
        }
        let sample = client_sample(&clients);
        let sample_changed = self.client_sample.as_ref() != Some(&sample);
        self.client_sample = Some(sample);
        let mut update = self.apply_observation(
            query.map_or(ClientQueryPurpose::General, |query| query.purpose),
            clients,
        );
        let cleared_roster_mark = self.mode == FocusMode::Stable
            && self.roster_changed_at.is_some_and(|at| {
                query.is_some_and(|query| !query.roster_invalidated && query.issued_at >= at)
            });
        if cleared_roster_mark {
            self.roster_changed_at = None;
        }
        let satisfied_focus_publish = self.publish_sample_from.is_some_and(|at| {
            query.is_some_and(|query| !query.focus_invalidated && query.issued_at >= at)
        });
        if satisfied_focus_publish {
            self.publish_sample_from = None;
        }
        update.sample_changed = self.publish_sample_from.is_none()
            && (sample_changed || cleared_roster_mark || satisfied_focus_publish);
        update
    }

    fn drive_due_query(&mut self, now: u64, query_allowed: bool) -> Option<FocusWork> {
        self.expire_query(now);
        if let FocusMode::Switching(pending) = self.mode
            && self.active_tab == Some(pending.tab)
            && now >= pending.settle_at
        {
            let purpose = ClientQueryPurpose::SwitchSettled {
                generation: pending.generation,
                tab: pending.tab,
            };
            if !self.has_query(purpose) {
                self.queue(purpose);
            }
        }
        if self.action_focus_due_at.is_some_and(|due_at| now >= due_at) {
            self.action_focus_due_at = None;
            self.queue(ClientQueryPurpose::General);
        }
        if self.in_flight.is_some() || !query_allowed {
            return None;
        }
        let purpose = self.queued.take()?;
        self.in_flight = Some(InFlightClientQuery {
            purpose,
            issued_at: now,
            roster_invalidated: false,
            focus_invalidated: false,
            deadline: now.saturating_add(policy::KEEPALIVE_MS),
        });
        Some(FocusWork::ListClients)
    }

    fn next_deadline(&self) -> Option<u64> {
        [
            match self.mode {
                FocusMode::Stable => None,
                FocusMode::Switching(pending)
                    if !self.has_query(ClientQueryPurpose::SwitchSettled {
                        generation: pending.generation,
                        tab: pending.tab,
                    }) =>
                {
                    Some(pending.settle_at)
                }
                FocusMode::Switching(_) => None,
            },
            self.action_focus_due_at,
            self.in_flight.map(|query| query.deadline),
        ]
        .into_iter()
        .flatten()
        .min()
    }

    fn clients_withheld(&self) -> bool {
        self.roster_changed_at.is_some() || self.publish_sample_from.is_some()
    }

    fn client_sample(&self) -> Option<&policy::ClientSample> {
        if self.clients_withheld() {
            return None;
        }
        self.client_sample.as_ref()
    }

    fn queue(&mut self, purpose: ClientQueryPurpose) {
        self.queued = Some(match self.queued {
            None => purpose,
            Some(existing) => latest_client_query(existing, purpose),
        });
    }

    fn has_query(&self, purpose: ClientQueryPurpose) -> bool {
        self.queued == Some(purpose) || self.in_flight.is_some_and(|query| query.purpose == purpose)
    }

    fn expire_query(&mut self, now: u64) {
        if let Some(expired) = self.in_flight.filter(|query| now >= query.deadline) {
            self.in_flight = None;
            self.stale_replies = self.stale_replies.saturating_add(1);
            self.queue(expired.purpose);
        }
    }

    fn consume_reply(&mut self, now: u64) -> Option<InFlightClientQuery> {
        self.expire_query(now);
        if self.stale_replies > 0 {
            self.stale_replies -= 1;
            if let Some(query) = self.in_flight.take() {
                // Untagged replies are general evidence; reissue the current
                // query so either response ordering converges.
                self.queue(query.purpose);
            }
            return None;
        }
        self.in_flight.take()
    }

    fn apply_observation(
        &mut self,
        purpose: ClientQueryPurpose,
        clients: Vec<ProjectedClientFocus>,
    ) -> FocusUpdate {
        match purpose {
            ClientQueryPurpose::General => FocusUpdate::default(),
            ClientQueryPurpose::SwitchSettled { generation, tab } => {
                let FocusMode::Switching(pending) = self.mode else {
                    return FocusUpdate::default();
                };
                if pending.generation != generation
                    || pending.tab != tab
                    || self.active_tab != Some(tab)
                {
                    return FocusUpdate::default();
                }
                self.mode = FocusMode::Stable;
                FocusUpdate {
                    settled: Some(SettledSwitch {
                        tab,
                        generation,
                        clients,
                    }),
                    sample_changed: false,
                }
            }
        }
    }
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct EngineConfig {
    pub workspace_id: Option<String>,
    pub session_name: Option<String>,
    pub rimz_bin: Option<String>,
    pub plugin_id: Option<u32>,
    pub client_id: Option<u16>,
    pub plugin_build: Option<String>,
    pub plugin_config: Option<String>,
    pub keymap: Option<wire::Keymap>,
    pub session_options: Vec<(String, String)>,
}

pub struct Engine {
    config: EngineConfig,
    policy: PokePolicy,
    room: RoomState,
    last_raw_stable_hash: Option<u64>,
    last_pane_focus_signature: Option<u64>,
    last_tab_focus_signature: Option<u64>,
    tab_names: BTreeMap<usize, String>,
    viewed_tabs: BTreeSet<u64>,
    focus: FocusSync,
    granted: bool,
    pending_pregrant_change: bool,
    timer_gate: TimerGate,
    loaded_at_ms: u64,
    muted: bool,
    wake_fork_failures: u32,
    stale_writer_rejections: u32,
    /// Rejections of publications issued at or before this stamp do not count;
    /// raised by accepted topology publishes, connected-client drops, and revival.
    stale_writer_rejection_floor: Option<u64>,
    last_input_published_at: Option<u64>,
    pending_input_ms: Option<u64>,
    last_mode: Option<(String, u64)>,
}

const INPUT_PUBLISH_FLOOR_MS: u64 = 1_000;
const WAKE_FORK_FALLBACK_THRESHOLD: u32 = 3;
const STALE_WRITER_MUTE_THRESHOLD: u32 = 3;
impl Engine {
    pub fn new(now: u64, config: EngineConfig) -> Self {
        Self {
            config,
            policy: PokePolicy::new(now),
            room: RoomState::default(),
            last_raw_stable_hash: None,
            last_pane_focus_signature: None,
            last_tab_focus_signature: None,
            tab_names: BTreeMap::new(),
            viewed_tabs: BTreeSet::new(),
            focus: FocusSync::default(),
            granted: false,
            pending_pregrant_change: false,
            timer_gate: TimerGate::default(),
            loaded_at_ms: now,
            muted: false,
            wake_fork_failures: 0,
            stale_writer_rejections: 0,
            stale_writer_rejection_floor: None,
            last_input_published_at: None,
            pending_input_ms: None,
            last_mode: None,
        }
    }

    pub fn tab_names(&self) -> &BTreeMap<usize, String> {
        &self.tab_names
    }

    pub fn session_name(&self) -> Option<&str> {
        self.config.session_name.as_deref()
    }

    pub fn on_load(&mut self, now: u64, host: &impl Host) -> Vec<Effect> {
        self.finish_update(now, host, Vec::new())
    }

    pub fn on_mode_update(&mut self, mode: &str, now: u64) -> Vec<Effect> {
        if !self.granted
            || !self
                .config
                .keymap
                .as_ref()
                .is_some_and(|keymap| keymap.report_modes)
            || self
                .last_mode
                .as_ref()
                .is_some_and(|(prior, _)| prior == mode)
        {
            return Vec::new();
        }
        let Some(client_id) = self.config.client_id else {
            return Vec::new();
        };
        // Distinguish changes within one millisecond before wake children can reorder them.
        let at_ms = self
            .last_mode
            .as_ref()
            .map_or(now, |(_, at)| now.max(at.saturating_add(1)));
        let Some(argv) = wire::wake_argv(
            &self.wake_context(),
            wire::WakeRequest::Mode {
                client_id,
                mode: mode.to_owned(),
                at_ms,
            },
            None,
        ) else {
            return Vec::new();
        };
        self.last_mode = Some((mode.to_owned(), at_ms));
        vec![Effect::RunCommand {
            argv,
            topology_issued_at: None,
        }]
    }

    pub fn on_permission_granted(&mut self, now: u64, host: &impl Host) -> Vec<Effect> {
        let mut effects = vec![Effect::HideSelf];
        self.mark_granted(now, host, &mut effects);
        self.apply_runtime_reconfigure(&mut effects);
        self.finish_update(now, host, effects)
    }

    pub fn on_permission_denied(&mut self, now: u64, host: &impl Host) -> Vec<Effect> {
        self.granted = false;
        self.finish_update(now, host, Vec::new())
    }

    pub fn on_pane_manifest(
        &mut self,
        raw_hash: u64,
        focus_signature: u64,
        project: impl FnOnce(&BTreeMap<usize, String>) -> BTreeMap<usize, Vec<PaneFields>>,
        now: u64,
        host: &impl Host,
    ) -> Vec<Effect> {
        let mut effects = Vec::new();
        // Application state flowing proves the (possibly cached) grant covers
        // us: Zellij sends no PermissionRequestResult when the grant comes from
        // the permission cache, so this path is load-bearing.
        self.mark_granted(now, host, &mut effects);
        let focus_changed = self.last_pane_focus_signature != Some(focus_signature);
        self.last_pane_focus_signature = Some(focus_signature);
        if focus_changed {
            // PaneUpdate carries view-local focus changes while keeping focus
            // fields out of the topology hash; refresh attached-client truth
            // on the baseline manifest and whenever that focus projection moves.
            self.focus.request_general_observation();
        }
        let stable_unchanged =
            self.last_raw_stable_hash == Some(raw_hash) && self.room.has_manifest();
        self.last_raw_stable_hash = Some(raw_hash);
        if !stable_unchanged {
            let projected = project(&self.tab_names);
            let baseline = !self.room.has_manifest();
            let had_premanifest_state = !self.room.panes.is_empty();
            let roster = self.room.roster();
            let changed = self.room.apply_manifest(projected, host);
            if roster != self.room.roster() && (!baseline || self.focus.client_sample.is_some()) {
                self.focus.invalidate_client_sample(now);
            }
            if changed && (!baseline || had_premanifest_state) {
                self.signal_change(now);
            }
        }
        if self
            .config
            .plugin_id
            .and_then(|id| {
                self.room
                    .panes
                    .get(&PaneKey::from(ProjectedPaneId::Plugin(id)))
            })
            .and_then(|pane| pane.manifest.as_ref())
            .is_some_and(|pane| !pane.is_suppressed)
        {
            effects.push(Effect::HideSelf);
        }
        self.finish_update(now, host, effects)
    }

    #[allow(clippy::too_many_arguments)]
    pub fn on_tab_update(
        &mut self,
        active: Option<usize>,
        tab_names: BTreeMap<usize, String>,
        tab_ids: &BTreeMap<usize, u64>,
        other_viewed_tabs: &BTreeSet<u64>,
        tab_focus_signature: u64,
        now: u64,
        host: &impl Host,
    ) -> Vec<Effect> {
        let mut effects = Vec::new();
        self.mark_granted(now, host, &mut effects);
        self.tab_names = tab_names;
        let prior_viewed = self.viewed_tabs.clone();
        self.viewed_tabs
            .retain(|id| tab_ids.values().any(|tab_id| tab_id == id));
        self.viewed_tabs.extend(other_viewed_tabs);
        if let Some(id) = active.and_then(|position| tab_ids.get(&position)) {
            self.viewed_tabs.insert(*id);
        }
        let mut identity_changed = false;
        for pane in self
            .room
            .panes
            .values_mut()
            .filter_map(|state| state.manifest.as_mut())
        {
            let id = tab_ids.get(&(pane.tab_position as usize)).copied();
            if pane.stable_tab_id != id {
                pane.stable_tab_id = id;
                identity_changed = true;
            }
        }
        if identity_changed || self.viewed_tabs != prior_viewed {
            self.signal_change(now);
        }
        let tab_focus_changed = self
            .last_tab_focus_signature
            .is_some_and(|prior| prior != tab_focus_signature);
        self.last_tab_focus_signature = Some(tab_focus_signature);
        self.focus.accept_tab_update(active, tab_focus_changed, now);
        self.finish_update(now, host, effects)
    }

    pub fn on_command_changed(
        &mut self,
        pane: ProjectedPaneId,
        command: Vec<String>,
        is_foreground: bool,
        now: u64,
        host: &impl Host,
    ) -> Vec<Effect> {
        let effects = Vec::new();
        let changed = match policy::foreground_command_update(&command, is_foreground) {
            ForegroundCommandUpdate::Remember(command_text) => {
                self.room.update_foreground(pane, Some(command_text))
            }
            ForegroundCommandUpdate::Shell(command_text) => {
                self.room.update_shell(pane, command_text)
            }
            ForegroundCommandUpdate::Forget => self.room.update_foreground(pane, None),
        };
        if changed {
            self.signal_change(now);
        }
        self.finish_update(now, host, effects)
    }

    pub fn on_cwd_changed(
        &mut self,
        pane: ProjectedPaneId,
        cwd: Option<String>,
        now: u64,
        host: &impl Host,
    ) -> Vec<Effect> {
        let ProjectedPaneId::Terminal(_) = pane else {
            return self.finish_update(now, host, Vec::new());
        };
        let changed = self.room.update_cwd(pane, cwd);
        if changed {
            self.signal_change(now);
        }
        self.finish_update(now, host, Vec::new())
    }

    pub fn on_pane_closed(
        &mut self,
        pane: ProjectedPaneId,
        now: u64,
        host: &impl Host,
    ) -> Vec<Effect> {
        let mut effects = Vec::new();
        self.mark_granted(now, host, &mut effects);
        let changed = self.room.close_pane(pane);
        if changed {
            // A close clears survivor rectangles and can be followed by
            // same-shaped pane ID reuse with the same raw hash; force the next
            // manifest through the canonical reducer to refill both.
            self.last_raw_stable_hash = None;
            self.focus.invalidate_client_sample(now);
            self.signal_change(now);
        }
        self.finish_update(now, host, effects)
    }

    pub fn on_timer(&mut self, now: u64, host: &impl Host) -> Vec<Effect> {
        self.timer_gate.on_fire(now);
        let mut effects = Vec::new();
        self.publish_due_input(now, &mut effects);
        self.finish_update(now, host, effects)
    }

    pub fn on_user_action(
        &mut self,
        client_id: u16,
        cli_client_id: Option<u16>,
        buttonless_motion: bool,
        focus_action: bool,
        now: u64,
        _host: &impl Host,
    ) -> Vec<Effect> {
        if !self.granted {
            return Vec::new();
        }
        let hover_focus = buttonless_motion && self.focus_follows_mouse();
        let track_focus = focus_action || hover_focus;
        let track_input = self.config.client_id == Some(client_id)
            && cli_client_id.is_none()
            && !buttonless_motion;
        if !track_focus && !track_input {
            return Vec::new();
        }
        if track_focus {
            if self.muted {
                self.focus.request_general_observation();
            } else {
                self.focus.request_action_observation(now);
            }
        }
        if track_input {
            self.pending_input_ms = Some(now);
        }
        let mut effects = Vec::new();
        self.publish_due_input(now, &mut effects);
        self.rearm(now, &mut effects);
        effects
    }

    fn focus_follows_mouse(&self) -> bool {
        self.config
            .session_options
            .iter()
            .any(|(key, value)| key == "focus_follows_mouse" && value == "true")
    }

    fn input_deadline(&self) -> Option<u64> {
        self.pending_input_ms.map(|stamp| {
            self.last_input_published_at
                .map_or(stamp, |at| at.saturating_add(INPUT_PUBLISH_FLOOR_MS))
        })
    }

    fn publish_due_input(&mut self, now: u64, effects: &mut Vec<Effect>) {
        if !self.granted || self.input_deadline().is_none_or(|at| at > now) {
            return;
        }
        let (Some(client_id), Some(last_input_ms)) =
            (self.config.client_id, self.pending_input_ms.take())
        else {
            return;
        };
        if let Some(argv) = wire::wake_argv(
            &self.wake_context(),
            wire::WakeRequest::Input {
                client_id,
                last_input_ms,
            },
            None,
        ) {
            effects.push(Effect::RunCommand {
                argv,
                topology_issued_at: None,
            });
            self.last_input_published_at = Some(now);
        }
    }

    pub fn on_session_update(
        &mut self,
        connected_clients: Option<usize>,
        now: u64,
        host: &impl Host,
    ) -> Vec<Effect> {
        let mut effects = Vec::new();
        let previous_clients = self.focus.connected_clients;
        // Attaching reloads the client's config, replacing runtime bindings
        // that a clientless plugin already applied. Replay them once per attach.
        if self.granted
            && connected_clients.is_some_and(|count| count > previous_clients.unwrap_or(0))
        {
            self.apply_runtime_reconfigure(&mut effects);
        }
        self.mark_granted(now, host, &mut effects);
        self.focus.accept_connected_clients(connected_clients);
        if connected_clients == Some(0) && !self.viewed_tabs.is_empty() {
            self.viewed_tabs.clear();
            self.signal_change(now);
        }
        let client_count_dropped = previous_clients
            .zip(connected_clients)
            .is_some_and(|(prior, current)| current < prior);
        if client_count_dropped {
            if self.muted {
                self.revive_muted(now);
                return self.finish_dump(now, host, effects);
            }
            self.fence_stale_writer_rejections(now);
        }
        self.finish_update(now, host, effects)
    }

    pub fn on_list_clients(
        &mut self,
        clients: Vec<ProjectedClientFocus>,
        now: u64,
        host: &impl Host,
    ) -> Vec<Effect> {
        let mut effects = Vec::new();
        let update = self.focus.accept_client_sample(clients, now);
        if let Some(settled) = update.settled {
            self.run_wake(
                wire::WakeRequest::SwitchSettled {
                    tab: settled.tab as u64,
                    generation: settled.generation,
                    clients: settled.clients,
                },
                now,
                &mut effects,
            );
        }
        if update.sample_changed {
            self.signal_change(now);
        }
        self.finish_update(now, host, effects)
    }

    pub fn on_key_pipe(&mut self, payload: Option<&str>) -> Vec<Effect> {
        // MessagePluginId targets this client's replica, not the topology writer.
        // Retiring topology authority must not swallow that client's keys.
        if !self.granted {
            return Vec::new();
        }
        self.config
            .keymap
            .as_ref()
            .and_then(|keymap| keymap.command_argv(payload, self.config.rimz_bin.as_deref()))
            .map(|argv| Effect::RunKeyCommand { argv })
            .into_iter()
            .collect()
    }

    pub fn on_palette_pipe(
        &mut self,
        payload: Option<&str>,
        focus: Option<ProjectedPaneId>,
        sender: PaletteSender,
    ) -> Vec<Effect> {
        // A broadcast reaches every replica, and only the unmuted one may open
        // the palette. A key press reaches the pressing client's replica alone,
        // which topology muting must not silence, as for `on_key_pipe`.
        let muted = self.muted && sender == PaletteSender::Broadcast;
        if muted || !self.granted {
            return Vec::new();
        }
        let mode = match payload {
            Some("commands") => "commands",
            Some("new") => "new",
            _ => "cards",
        };
        vec![Effect::RunKeyCommand {
            argv: wire::palette_argv(&self.wake_context(), mode, focus),
        }]
    }

    /// An indexed command key (`rimz:focused-key`) pressed by this replica's client,
    /// with the pane Zellij reports that client focusing.
    pub fn on_focused_key_pipe(
        &mut self,
        payload: Option<&str>,
        focus: Option<ProjectedPaneId>,
    ) -> Vec<Effect> {
        // Like `on_key_pipe`, this reaches the pressing client's replica alone, so
        // topology muting must not silence it. A press with no focused pane does
        // nothing: the command acts on the pane it names.
        let (Some(keymap), Some(focus)) = (self.config.keymap.as_ref(), focus) else {
            return Vec::new();
        };
        if !self.granted {
            return Vec::new();
        }
        keymap
            .command_argv(payload, self.config.rimz_bin.as_deref())
            .map(|mut argv| {
                argv.extend(["--from-pane".to_owned(), wire::pane_id_arg(focus)]);
                Effect::RunKeyCommand { argv }
            })
            .into_iter()
            .collect()
    }

    /// A guarded key (`rimz:guard`) pressed by this replica's client, with the
    /// pane Zellij reports that client focusing.
    pub fn on_guard_pipe(
        &mut self,
        payload: Option<&str>,
        focus: Option<ProjectedPaneId>,
    ) -> Vec<Effect> {
        // Like `on_key_pipe`, this reaches the pressing client's replica alone,
        // so topology muting must not silence it. A press with no focused pane
        // does nothing, and so does a close on a pane this replica cannot place
        // (no manifest yet, or no sidebar named): close on the sidebar would be
        // destructive. Split and swap there keep the native action.
        let (Some(keymap), Some(focus)) = (self.config.keymap.as_ref(), focus) else {
            return Vec::new();
        };
        let Some(guard) = keymap.guard(payload).filter(|_| self.granted) else {
            return Vec::new();
        };
        let is_sidebar = |pane: &PaneFields| {
            !pane.is_plugin && !pane.is_floating && keymap.sidebar.as_ref() == Some(&pane.title)
        };
        let focused = self
            .room
            .panes
            .get(&PaneKey::from(focus))
            .and_then(|state| state.manifest.as_ref());
        if focused.is_some_and(is_sidebar) {
            let rimz_bin = self.config.rimz_bin.as_deref();
            return guard
                .run
                .and_then(|index| keymap.command(index, rimz_bin))
                .map(|mut argv| {
                    argv.extend(["--from-pane".to_owned(), wire::pane_id_arg(focus)]);
                    Effect::RunKeyCommand { argv }
                })
                .into_iter()
                .collect();
        }
        match guard.action {
            wire::GuardedAction::Close if focused.is_none() || keymap.sidebar.is_none() => {
                Vec::new()
            }
            wire::GuardedAction::Close => vec![Effect::ClosePane(focus)],
            wire::GuardedAction::Split(direction) => vec![Effect::SplitPane(direction)],
            wire::GuardedAction::Move(wire::Direction::Left)
                if focused.is_some_and(|focused| {
                    !focused.is_floating && self.sidebar_meets_left_edge(focused, is_sidebar)
                }) =>
            {
                Vec::new()
            }
            wire::GuardedAction::Move(direction) => vec![Effect::MovePane(direction)],
        }
    }

    /// Zellij's `MovePane Left` partner is the pane whose right edge meets the
    /// focused pane's left edge, with no wrap-around; the sidebar docks at the
    /// left edge at full height, so only `Left` can reach it. Unknown geometry
    /// on either pane blocks the swap until the next manifest places both.
    fn sidebar_meets_left_edge(
        &self,
        focused: &PaneFields,
        is_sidebar: impl Fn(&PaneFields) -> bool,
    ) -> bool {
        self.room
            .panes
            .values()
            .filter_map(|state| state.manifest.as_ref())
            .filter(|pane| pane.tab_position == focused.tab_position && is_sidebar(pane))
            .any(|sidebar| {
                match (
                    sidebar.pane_x,
                    sidebar.pane_columns,
                    focused.pane_x,
                    focused.pane_columns,
                ) {
                    (Some(x), Some(columns), Some(focused_x), Some(_)) => {
                        x.saturating_add(columns) == focused_x
                    }
                    _ => true,
                }
            })
    }

    pub fn on_dump_topology_pipe(&mut self, now: u64, host: &impl Host) -> Vec<Effect> {
        if self.muted {
            self.revive_muted(now);
        }
        if !self.granted {
            self.pending_pregrant_change = true;
            return Vec::new();
        }
        self.finish_dump(now, host, Vec::new())
    }

    /// Focus a target pane only when this replica's client currently focuses
    /// the named source sidebar pane (`rimz:focus_pane`).
    pub fn on_focus_pane_pipe(
        &mut self,
        payload: Option<&str>,
        focused_pane: Option<ProjectedPaneId>,
        now: u64,
        host: &impl Host,
    ) -> Vec<Effect> {
        if !self.granted {
            return Vec::new();
        }
        let Some(request) = wire::focus_pane_request(payload) else {
            return Vec::new();
        };
        if focused_pane == Some(request.source) {
            let effects = vec![Effect::FocusPane(request.target)];
            if self.muted {
                // Topology muting must not silence this client's focus jump;
                // the unmuted writer handles the post-focus client sample.
                return effects;
            }
            self.focus.request_focus_observation(now);
            return self.finish_update(now, host, effects);
        }
        if self.muted {
            return Vec::new();
        }
        // Another (possibly muted) replica may have focused its client; sample
        // clients after the action settle window so even an unchanged sample
        // publishes a post-dispatch observation.
        self.focus.request_peer_focus_observation(now);
        let mut effects = Vec::new();
        self.rearm(now, &mut effects);
        effects
    }

    pub fn on_retire_pipe(&mut self, payload: Option<&str>) -> Vec<Effect> {
        let Some(generation) = wire::retire_generation(payload) else {
            return Vec::new();
        };
        let own = self.writer();
        if let (Some(build), Some(config)) = (&generation.build, &generation.config)
            && (own.build.as_ref() != Some(build) || own.config.as_ref() != Some(config))
        {
            return vec![Effect::CloseSelf];
        }
        if (own.loaded_at_ms, own.plugin_id) >= (generation.loaded_at_ms, generation.plugin_id) {
            return Vec::new();
        }
        if own.plugin_id == generation.plugin_id {
            self.muted = true;
            Vec::new()
        } else {
            vec![Effect::CloseSelf]
        }
    }

    pub fn on_run_command_result(
        &mut self,
        exit_code: Option<i32>,
        topology_issued_at: Option<u64>,
        now: u64,
        host: &impl Host,
        key_command: bool,
    ) -> Vec<Effect> {
        if key_command {
            return Vec::new();
        }
        if let (Some(issued_at), Some(wire::STALE_WRITER_EXIT_CODE)) =
            (topology_issued_at, exit_code)
        {
            if self
                .stale_writer_rejection_floor
                .is_some_and(|floor| issued_at <= floor)
            {
                return Vec::new();
            }
            self.stale_writer_rejections = self.stale_writer_rejections.saturating_add(1);
            if self.stale_writer_rejections >= STALE_WRITER_MUTE_THRESHOLD {
                self.muted = true;
                // `close_self()` unloads the accepted same-id clone too; this
                // muted copy stays revivable through `rimz:dump_topology`, a
                // connected-client drop, or an accepted topology publish.
                return Vec::new();
            }
            return Vec::new();
        }
        if exit_code == Some(0) {
            self.wake_fork_failures = 0;
            if let Some(issued_at) = topology_issued_at {
                self.fence_stale_writer_rejections(issued_at);
                if self.muted {
                    self.muted = false;
                    // Pokes that fell due while muted were spent unpublished.
                    self.signal_change(now);
                }
                return self.finish_update(now, host, Vec::new());
            }
            return Vec::new();
        }
        self.wake_fork_failures = self.wake_fork_failures.saturating_add(1);
        if self.wake_fork_failures < WAKE_FORK_FALLBACK_THRESHOLD || self.config.rimz_bin.is_none()
        {
            return Vec::new();
        }
        self.config.rimz_bin = None;
        self.wake_fork_failures = 0;
        let mut effects = Vec::new();
        self.poke(Poke::Alive, now, host, &mut effects);
        effects
    }

    fn fence_stale_writer_rejections(&mut self, at: u64) {
        self.stale_writer_rejection_floor = Some(
            self.stale_writer_rejection_floor
                .map_or(at, |floor| floor.max(at)),
        );
        self.stale_writer_rejections = 0;
    }

    fn revive_muted(&mut self, now: u64) {
        self.muted = false;
        self.fence_stale_writer_rejections(now);
        self.timer_gate = TimerGate::default();
        self.focus.invalidate_client_sample(now);
        if self.granted {
            self.policy.absorb_revival_dump(now);
        }
    }

    fn finish_dump(&mut self, now: u64, host: &impl Host, mut effects: Vec<Effect>) -> Vec<Effect> {
        self.room.probe_missing_pids(host);
        self.poke(Poke::Alive, now, host, &mut effects);
        if self.focus.drive_due_query(now, !self.muted) == Some(FocusWork::ListClients) {
            effects.push(Effect::ListClients);
        }
        self.rearm(now, &mut effects);
        effects
    }

    fn finish_update(
        &mut self,
        now: u64,
        host: &impl Host,
        mut effects: Vec<Effect>,
    ) -> Vec<Effect> {
        self.dispatch_due(now, host, &mut effects);
        if self.focus.drive_due_query(now, !self.muted) == Some(FocusWork::ListClients) {
            effects.push(Effect::ListClients);
        }
        self.rearm(now, &mut effects);
        effects
    }

    /// Flip into granted mode once: poke an immediate keepalive so the producer
    /// enters event mode now rather than after the first cadence, unless a
    /// pre-grant topology signal is already waiting.
    fn mark_granted(&mut self, now: u64, host: &impl Host, effects: &mut Vec<Effect>) {
        if self.granted {
            self.flush_pregrant_change(now);
            return;
        }
        self.granted = true;
        effects.extend(self.on_mode_update("normal", now));
        self.focus.request_general_observation();
        self.apply_runtime_reconfigure(effects);
        if self.pending_pregrant_change {
            self.flush_pregrant_change(now);
        } else {
            self.poke(Poke::Alive, now, host, effects);
        }
    }

    fn signal_change(&mut self, now: u64) {
        if !self.granted {
            self.pending_pregrant_change = true;
            return;
        }
        self.policy.on_signal(now);
    }

    fn flush_pregrant_change(&mut self, now: u64) {
        if self.pending_pregrant_change {
            self.pending_pregrant_change = false;
            self.policy.on_signal(now);
        }
    }

    fn dispatch_due(&mut self, now: u64, host: &impl Host, effects: &mut Vec<Effect>) {
        for poke in self.policy.due(now) {
            if poke == Poke::Alive {
                self.focus.request_general_observation();
            }
            self.poke(poke, now, host, effects);
        }
    }

    /// Arm one host timer for the policy's next deadline, deduplicated by the
    /// [`TimerGate`]: event bursts arm one timer, an earlier deadline
    /// supersedes, and a superseded timer's fire is a harmless no-op.
    fn rearm(&mut self, now: u64, effects: &mut Vec<Effect>) {
        let policy_at = Some(self.policy.next_wake_at());
        let Some(at) = [policy_at, self.focus.next_deadline(), self.input_deadline()]
            .into_iter()
            .flatten()
            .min()
        else {
            return;
        };
        if self.timer_gate.should_arm(at) {
            effects.push(Effect::SetTimeout(at.saturating_sub(now)));
        }
    }

    /// Dispatch a policy poke through the wire argv builder. Fire-and-forget:
    /// a failed wake means no stamp, and the producer degrades to poll mode on
    /// its own.
    fn poke(&self, poke: Poke, now: u64, host: &impl Host, effects: &mut Vec<Effect>) {
        if !self.granted {
            return;
        }
        let request = match poke {
            Poke::Changed => wire::WakeRequest::Changed,
            Poke::Alive => {
                let mut telemetry = host.telemetry();
                telemetry.plugin_id = self.config.plugin_id;
                telemetry.plugin_build = self.config.plugin_build.clone();
                telemetry.loaded_at_ms = self.loaded_at_ms;
                telemetry.uptime_ms = now.saturating_sub(self.loaded_at_ms);
                wire::WakeRequest::Alive(telemetry)
            }
        };
        self.run_wake(request, now, effects);
    }

    fn wake_context(&self) -> wire::WakeContext<'_> {
        wire::WakeContext {
            rimz_bin: self.config.rimz_bin.as_deref(),
            workspace_id: self.config.workspace_id.as_deref(),
            session_name: self.config.session_name.as_deref(),
        }
    }

    fn run_wake(&self, request: wire::WakeRequest, now: u64, effects: &mut Vec<Effect>) -> bool {
        if !self.granted || self.muted {
            return false;
        }
        let writer = self.config.plugin_id.map(|_| self.writer());
        let mut panes = self.room.published_panes();
        for pane in &mut panes {
            pane.tab_viewed = pane
                .stable_tab_id
                .is_some_and(|id| self.viewed_tabs.contains(&id));
        }
        let topology = wire::topology_json(
            self.config.session_name.as_deref(),
            now,
            writer,
            self.focus.client_sample(),
            self.focus.clients_withheld(),
            &panes,
        );
        let Some(argv) = wire::wake_argv(&self.wake_context(), request, topology.as_deref()) else {
            return false;
        };
        effects.push(Effect::RunCommand {
            topology_issued_at: wire::publishes_topology(&argv).then_some(now),
            argv,
        });
        true
    }

    fn writer(&self) -> policy::TopologyWriter {
        policy::TopologyWriter {
            plugin_id: self.config.plugin_id.unwrap_or_default(),
            client_id: self.config.client_id,
            loaded_at_ms: self.loaded_at_ms,
            build: self.config.plugin_build.clone(),
            config: self.config.plugin_config.clone(),
        }
    }

    /// Apply rimz-owned runtime config in one `reconfigure(..., false)`.
    fn apply_runtime_reconfigure(&self, effects: &mut Vec<Effect>) {
        let config = wire::RuntimeReconfigure {
            plugin_id: self.config.plugin_id,
            keymap: self.config.keymap.as_ref(),
            rimz_bin: self.config.rimz_bin.as_deref(),
            session_options: &self.config.session_options,
        };
        if let Some(kdl) = wire::runtime_reconfigure_kdl(&config) {
            effects.push(Effect::Reconfigure(kdl));
        }
    }
}

fn latest_client_query(
    current: ClientQueryPurpose,
    next: ClientQueryPurpose,
) -> ClientQueryPurpose {
    match (current, next) {
        (current, ClientQueryPurpose::General) => current,
        (ClientQueryPurpose::General, next) => next,
        (
            current @ ClientQueryPurpose::SwitchSettled {
                generation: current_generation,
                ..
            },
            ClientQueryPurpose::SwitchSettled {
                generation: next_generation,
                ..
            },
        ) if current_generation > next_generation => current,
        (_, next) => next,
    }
}

fn client_sample(clients: &[ProjectedClientFocus]) -> policy::ClientSample {
    policy::ClientSample {
        views: clients
            .iter()
            .copied()
            .collect::<BTreeSet<_>>()
            .into_iter()
            .collect(),
    }
}

#[cfg(test)]
mod tests;
