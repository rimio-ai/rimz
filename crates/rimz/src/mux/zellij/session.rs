//! Zellij session discovery, topology-cache reads, and serialized-session cache cleanup.

use std::fs;
use std::path::{Path, PathBuf};
use std::sync::Mutex;
use std::time::{Duration, Instant};

use super::pane_topology::{
    PaneTopologyCache, PaneTopologyPane, TopologyClients, TopologyWriter,
    pane_topology_cache_is_fresh, read_pane_topology_cache,
};
use super::parse::{is_no_active_sessions, session_state_from_line};
use super::{TOPOLOGY_CACHE_POLL_STEP, ZellijBackend};
use crate::disk::paths::{self, RuntimePaths, StatePaths};
use crate::ids::{MuxClientId, WorkspaceId};
use crate::mux::{
    ClientFocusOptions, ClientView, CommandSpec, MuxBackend, MuxErr, PaneReadConsistency, Result,
    SessionLiveness,
};
use crate::utils::time::unix_now_ms;
use crate::workspace::{self, KnownWorkspace};

const DETACHED_WRITER_DUMP_INTERVAL: Duration = Duration::from_secs(5);

struct TopologyDumpAttempt {
    runtime: PathBuf,
    session: String,
    writer: TopologyWriter,
    sent_at: Instant,
}

// Backends are reconstructed per read. Share attempts across them, evicting
// entries after the recovery interval so departed rooms retain no state.
static TOPOLOGY_DUMP_ATTEMPTS: Mutex<Vec<TopologyDumpAttempt>> = Mutex::new(Vec::new());

fn detached_writer_dump_due(
    runtime: &RuntimePaths,
    cache: &PaneTopologyCache,
    live_clients: Option<&ClientView>,
) -> bool {
    let Some(writer) = cache.writer.as_ref() else {
        return false;
    };
    let writer_attached = match live_clients {
        Some(view) => writer.client_id.and_then(|client_id| {
            let target = MuxClientId::Zellij(u32::from(client_id));
            (!view.clients.is_empty())
                .then(|| view.clients.iter().any(|client| client.client_id == target))
        }),
        None => {
            let clients = cache.clients.as_ref().filter(|_| !cache.clients_withheld);
            writer.attached_to(clients)
        }
    };
    if writer_attached != Some(false) {
        return false;
    }
    let mut attempts = TOPOLOGY_DUMP_ATTEMPTS
        .lock()
        .unwrap_or_else(|err| err.into_inner());
    let now = Instant::now();
    attempts.retain(|attempt| now.duration_since(attempt.sent_at) < DETACHED_WRITER_DUMP_INTERVAL);
    if attempts.iter().any(|attempt| {
        attempt.runtime == runtime.root
            && attempt.session == cache.session_name
            && &attempt.writer == writer
    }) {
        return false;
    }
    attempts.push(TopologyDumpAttempt {
        runtime: runtime.root.clone(),
        session: cache.session_name.clone(),
        writer: writer.clone(),
        sent_at: now,
    });
    true
}

#[derive(Debug, PartialEq, Eq)]
pub(crate) enum PresenceProbe {
    Silent,
    Stale {
        ghost_panes: Vec<crate::ids::PaneId>,
        produced_at_ms: u64,
        observed_at_ms: u64,
        writer: Option<super::pane_topology::TopologyWriter>,
    },
    Current,
}

pub(super) fn session_listing(spec: &CommandSpec, timeout: Duration) -> Result<String> {
    match spec.run_with_timeout(timeout) {
        Ok(output) => Ok(String::from_utf8_lossy(&output.stdout).into_owned()),
        Err(MuxErr::Command { ref stderr, .. }) if is_no_active_sessions(stderr.as_bytes()) => {
            Ok(String::new())
        }
        Err(MuxErr::Command { ref stderr, .. })
            if stderr.trim() == "Error occurred: PermissionDenied" =>
        {
            Err(MuxErr::SocketConnectDenied {
                mux: crate::ids::MuxName::Zellij,
                socket: super::socket::spec_socket_path(spec, ""),
                reason: "PermissionDenied".to_owned(),
            })
        }
        Err(error) => Err(error),
    }
}

/// Remove Zellij's serialized-session cache for `name` (and its 0.46+
/// `session_id`, when distinct) under `zellij_cache_dir`, across every
/// `contract_version_*` child so it survives a Zellij contract bump.
/// Returns the paths removed; a missing cache removes nothing. Pure over its
/// `zellij_cache_dir` argument so it is testable against a tempdir.
pub(super) fn purge_zellij_session_cache_in(
    zellij_cache_dir: &Path,
    name: &str,
    session_id: Option<&str>,
) -> Vec<PathBuf> {
    let mut removed = Vec::new();
    for entry in zellij_session_cache_paths_in(zellij_cache_dir, name, session_id) {
        if remove_path(&entry) {
            removed.push(entry);
        }
    }
    removed
}

/// Zellij's serialized-session cache paths for `name` (and its 0.46+
/// `session_id`, when distinct) under `zellij_cache_dir`, across every
/// `contract_version_*` child.
pub(super) fn zellij_session_cache_paths_in(
    zellij_cache_dir: &Path,
    name: &str,
    session_id: Option<&str>,
) -> Vec<PathBuf> {
    let mut paths = Vec::new();
    let Ok(versions) = fs::read_dir(zellij_cache_dir) else {
        return paths;
    };
    let id = session_id.filter(|id| !id.is_empty() && *id != name);
    for version in versions.flatten() {
        if !version
            .file_name()
            .to_string_lossy()
            .starts_with("contract_version")
        {
            continue;
        }
        let session_info = version.path().join("session_info");
        for key in std::iter::once(name).chain(id) {
            let entry = session_info.join(key);
            if entry.exists() {
                paths.push(entry);
            }
        }
    }
    paths
}

/// Remove a file or directory, returning whether anything was removed. A path
/// that does not exist is not an error (the goal state is "gone").
fn remove_path(path: &Path) -> bool {
    let Ok(meta) = fs::symlink_metadata(path) else {
        return false;
    };
    let result = if meta.is_dir() {
        fs::remove_dir_all(path)
    } else {
        fs::remove_file(path)
    };
    result.is_ok()
}

impl ZellijBackend {
    /// Compare a new plugin publication with a preceding live pane roster.
    ///
    /// On Zellij 0.46+, non-shared plugins stay unloaded while no client is
    /// attached, so a healthy detached room cannot answer a dump pipe; treat it
    /// as [`PresenceProbe::Current`] without waiting on the probe timeout.
    pub(crate) fn probe_presence(
        &self,
        runtime: &RuntimePaths,
        session: &str,
        timeout: Duration,
    ) -> PresenceProbe {
        if self.unloads_plugins_without_clients()
            && self.session_has_no_attached_clients(session, super::RECONCILE_LIST_TIMEOUT)
        {
            return PresenceProbe::Current;
        }
        let live = match self.authoritative_pane_listing(
            session,
            Some(runtime),
            Some(&runtime.workspace_id),
            super::RECONCILE_LIST_TIMEOUT,
        ) {
            Ok(live) => live,
            Err(err) => {
                tracing::debug!(session, error = %err, "presence roster probe could not read live panes");
                return PresenceProbe::Silent;
            }
        };
        let floor_ms = unix_now_ms();
        if let Err(err) = self.dump_topology_for(session) {
            tracing::debug!(session, error = %err, "presence roster dump request failed");
        }
        let Some(cache) = Self::wait_for_fresh_topology(runtime, session, floor_ms, timeout) else {
            return PresenceProbe::Silent;
        };
        let terminals: std::collections::BTreeSet<_> = live
            .panes
            .iter()
            .filter(|pane| !pane.is_plugin)
            .map(|pane| pane.id)
            .collect();
        let Some(max_id) = terminals.last() else {
            return PresenceProbe::Current;
        };
        let ghost_panes: Vec<_> = cache
            .panes
            .iter()
            .filter(|pane| !pane.is_plugin && pane.id <= *max_id && !terminals.contains(&pane.id))
            .map(|pane| crate::ids::PaneId::from(pane.native_id()))
            .collect();
        if ghost_panes.is_empty() {
            return PresenceProbe::Current;
        }
        PresenceProbe::Stale {
            ghost_panes,
            produced_at_ms: cache.produced_at_ms,
            observed_at_ms: live.produced_at_ms,
            writer: cache.writer,
        }
    }

    pub(super) fn topology_panes(
        &self,
        session: &str,
        min_topology_produced_at_ms: Option<u64>,
        timeout: Duration,
    ) -> Result<Vec<PaneTopologyPane>> {
        self.topology_listing(
            Some(session),
            None,
            None,
            min_topology_produced_at_ms,
            timeout,
        )
        .map(|listing| listing.panes)
    }

    pub(super) fn topology_panes_for_workspace(
        &self,
        session: &str,
        workspace_id: &WorkspaceId,
        min_topology_produced_at_ms: Option<u64>,
        timeout: Duration,
    ) -> Result<Vec<PaneTopologyPane>> {
        self.topology_listing(
            Some(session),
            None,
            Some(workspace_id),
            min_topology_produced_at_ms,
            timeout,
        )
        .map(|listing| listing.panes)
    }

    pub(super) fn topology_listing(
        &self,
        session: Option<&str>,
        runtime_paths: Option<&RuntimePaths>,
        workspace_id: Option<&WorkspaceId>,
        min_topology_produced_at_ms: Option<u64>,
        timeout: Duration,
    ) -> Result<PaneTopologyCache> {
        self.read_topology(
            session,
            runtime_paths,
            workspace_id,
            min_topology_produced_at_ms,
            PaneReadConsistency::Cached,
            timeout,
        )
        .map(|(cache, _, _)| cache)
    }

    pub(super) fn read_topology(
        &self,
        session: Option<&str>,
        runtime_paths: Option<&RuntimePaths>,
        workspace_id: Option<&WorkspaceId>,
        min_topology_produced_at_ms: Option<u64>,
        consistency: PaneReadConsistency,
        timeout: Duration,
    ) -> Result<(PaneTopologyCache, bool, Option<ClientView>)> {
        let session = self.resolve_session(session)?;
        match consistency {
            PaneReadConsistency::Cached => self.cached_topology(
                session,
                runtime_paths,
                workspace_id,
                min_topology_produced_at_ms,
                timeout,
            ),
            PaneReadConsistency::PreferAuthoritative => self
                .authoritative_pane_listing(
                    &session,
                    runtime_paths,
                    workspace_id,
                    timeout,
                )
                .map(|cache| (cache, true, None))
                .or_else(|err| {
                    tracing::debug!(session = %session, error = %err, "authoritative Zellij pane listing failed; falling back to topology cache");
                    self.cached_topology(
                        session,
                        runtime_paths,
                        workspace_id,
                        min_topology_produced_at_ms,
                        timeout,
                    )
                }),
            PaneReadConsistency::RequireAuthoritative => self
                .authoritative_pane_listing(&session, runtime_paths, workspace_id, timeout)
                .map(|cache| (cache, true, None)),
        }
    }

    fn cached_topology(
        &self,
        session: String,
        runtime_paths: Option<&RuntimePaths>,
        workspace_id: Option<&WorkspaceId>,
        min_topology_produced_at_ms: Option<u64>,
        timeout: Duration,
    ) -> Result<(PaneTopologyCache, bool, Option<ClientView>)> {
        let known = self.resolve_topology_workspace(&session, workspace_id)?;
        let runtime_storage;
        let runtime = match runtime_paths {
            Some(runtime) => runtime,
            None => {
                runtime_storage = self.runtime_paths_for_workspace(known.workspace_id.clone())?;
                &runtime_storage
            }
        };
        let now_ms = unix_now_ms();
        if let Some(mut cache) =
            Self::fresh_cached_topology(runtime, &session, now_ms, min_topology_produced_at_ms)
        {
            // Zellij 0.46+ unloads non-shared plugins as soon as the last
            // client detaches, before the plugin can publish an empty client
            // list or any pane changes made while detached. Revalidate caches
            // older than `CLIENT_SCOPED_CACHED_CLIENTS_FRESH` once through
            // `list-clients`: if no client is attached, read the authoritative
            // pane roster; if clients are attached, keep the cached panes and
            // pass the live client view through so callers do not repeat
            // `list-clients`.
            let revalidated_clients = if now_ms.saturating_sub(cache.produced_at_ms)
                > super::CLIENT_SCOPED_CACHED_CLIENTS_FRESH.as_millis() as u64
                && self.unloads_plugins_without_clients()
            {
                match self.client_view(ClientFocusOptions {
                    session_name: Some(session.clone()),
                    command_timeout: Some(timeout),
                }) {
                    Ok(view) if view.presence.human_clients == 0 => {
                        return self
                            .authoritative_pane_listing(
                                &session,
                                Some(runtime),
                                Some(&known.workspace_id),
                                timeout,
                            )
                            .map(|live| (live, true, Some(view)));
                    }
                    Ok(view) => Some(view),
                    Err(MuxErr::SessionNotFound { session }) => {
                        return Err(MuxErr::SessionNotFound { session });
                    }
                    Err(_) => {
                        if cache
                            .clients
                            .as_ref()
                            .is_some_and(TopologyClients::is_non_empty)
                        {
                            cache.clients = None;
                            cache.focused_pane = None;
                        }
                        None
                    }
                }
            } else {
                None
            };
            if detached_writer_dump_due(runtime, &cache, revalidated_clients.as_ref()) {
                self.request_topology_dump(&known);
            }
            return Ok((cache, false, revalidated_clients));
        }
        if self.session_state(&session) != SessionLiveness::Live {
            return Err(MuxErr::SessionNotFound { session });
        }
        let client_scoped_plugins = self.unloads_plugins_without_clients();
        // Zellij 0.46+ runs no plugin while no client is attached, so a dump
        // can never answer there: read the panes from Zellij itself.
        let clientless_listing = || {
            if !client_scoped_plugins {
                return None;
            }
            let view = self
                .client_view(ClientFocusOptions {
                    session_name: Some(session.clone()),
                    command_timeout: Some(timeout),
                })
                .ok()
                .filter(|view| view.presence.human_clients == 0)?;
            Some(
                self.authoritative_pane_listing(
                    &session,
                    Some(runtime),
                    Some(&known.workspace_id),
                    timeout,
                )
                .map(|cache| (cache, true, Some(view))),
            )
        };
        if let Some(listing) = clientless_listing() {
            return listing;
        }
        let floor_ms = min_topology_produced_at_ms.unwrap_or(now_ms);
        self.request_topology_dump(&known);
        if let Some(cache) = Self::wait_for_fresh_topology(runtime, &session, floor_ms, timeout) {
            return Ok((cache, false, None));
        }
        // The last client may have detached during the wait.
        if let Some(listing) = clientless_listing() {
            return listing;
        }
        Err(super::output_error(format!(
            "Zellij topology unavailable for session `{session}`; run `rimz doctor`"
        )))
    }

    pub(crate) fn wait_for_fresh_topology(
        runtime: &RuntimePaths,
        session: &str,
        floor_ms: u64,
        timeout: Duration,
    ) -> Option<PaneTopologyCache> {
        let deadline = Instant::now() + timeout;
        loop {
            let now_ms = unix_now_ms();
            if let Some(cache) =
                Self::fresh_cached_topology(runtime, session, now_ms, Some(floor_ms))
            {
                return Some(cache);
            }
            if Instant::now() >= deadline {
                return None;
            }
            std::thread::sleep(TOPOLOGY_CACHE_POLL_STEP);
        }
    }

    pub(super) fn fresh_cached_topology(
        runtime: &RuntimePaths,
        session: &str,
        now_ms: u64,
        min_topology_produced_at_ms: Option<u64>,
    ) -> Option<PaneTopologyCache> {
        read_pane_topology_cache(runtime, session).filter(|cache| {
            pane_topology_cache_is_fresh(cache, now_ms, min_topology_produced_at_ms)
        })
    }

    /// The session an action addresses: the one the caller names, else the
    /// one the caller's own pane sits in. Every action that may arrive without
    /// a name resolves it here before any `zellij` process is spawned.
    pub(super) fn resolve_session(&self, session: Option<&str>) -> Result<String> {
        if let Some(session) = session.filter(|session| !session.is_empty()) {
            return Ok(session.to_owned());
        }
        #[cfg(test)]
        let ambient = self.ambient_session.clone();
        #[cfg(not(test))]
        let ambient = crate::utils::env::var("ZELLIJ_SESSION_NAME").ok();
        ambient
            .filter(|session| !session.is_empty())
            .ok_or(MuxErr::NoSessionToAddress)
    }

    fn resolve_topology_workspace(
        &self,
        session: &str,
        workspace_id: Option<&WorkspaceId>,
    ) -> Result<KnownWorkspace> {
        if let Some(workspace_id) = workspace_id {
            return Ok(KnownWorkspace {
                dir_name: self
                    .runtime_paths_for_workspace(workspace_id.clone())?
                    .dir_name,
                workspace_id: workspace_id.clone(),
                project_root: std::path::PathBuf::new(),
                session_name: session.to_owned(),
                root_class: workspace::RootClass::Directory,
                rimz_bin: self.recorded_rimz_bin(workspace_id),
                updated_at: jiff::Timestamp::now(),
            });
        }
        self.known_workspaces()
            .map_err(|err| super::output_error(format!("reading RimZ workspace registry: {err}")))?
            .into_iter()
            .find(|known| known.session_name == session)
            .ok_or_else(|| super::output_error(format!(
                    "pane listing on Zellij needs a RimZ room; found no workspace for session `{session}`"
                )))
    }

    fn known_workspaces(&self) -> std::io::Result<Vec<KnownWorkspace>> {
        match &self.runtime_dir {
            Some(root) => workspace::known_workspaces_under(&paths::workspaces_dir_under(root)),
            None => workspace::known_workspaces(),
        }
    }

    pub(super) fn runtime_paths_for_workspace(
        &self,
        workspace_id: WorkspaceId,
    ) -> Result<RuntimePaths> {
        match &self.runtime_dir {
            Some(dir) => {
                let state = self.state_paths_for_workspace(workspace_id)?;
                Ok(RuntimePaths::for_state_under(&state, dir))
            }
            None => RuntimePaths::for_workspace(workspace_id)
                .map_err(|err| super::output_error(format!("resolving RimZ runtime paths: {err}"))),
        }
    }

    pub(super) fn runtime_paths_for_session(&self, session: &str) -> Result<RuntimePaths> {
        let known = self.resolve_topology_workspace(session, None)?;
        self.runtime_paths_for_workspace(known.workspace_id)
    }

    pub(super) fn state_paths_for_workspace(
        &self,
        workspace_id: WorkspaceId,
    ) -> Result<StatePaths> {
        match &self.runtime_dir {
            Some(dir) => StatePaths::under(workspace_id, dir),
            None => StatePaths::for_workspace(workspace_id),
        }
        .map_err(|err| super::output_error(format!("resolving RimZ state paths: {err}")))
    }

    fn recorded_rimz_bin(&self, workspace_id: &WorkspaceId) -> Option<std::path::PathBuf> {
        let paths = self.state_paths_for_workspace(workspace_id.clone()).ok()?;
        crate::workspace::record::read(&paths.workspace_record)
            .ok()
            .and_then(|record| record.rimz_bin)
    }

    fn request_topology_dump(&self, known: &KnownWorkspace) {
        if let Err(err) = self.dump_topology_for(&known.session_name) {
            tracing::debug!(
                session = %known.session_name,
                error = %err,
                "Zellij topology refresh pipe failed",
            );
        }
    }

    /// Prove `name`'s live room can be inspected through a bounded pane listing.
    /// A failed or timed-out listing preserves the uninspectable room; any
    /// successful inspection lets the slow-path caller rebirth it.
    pub(super) fn inspect_session_panes(
        &self,
        name: &str,
        workspace_id: &WorkspaceId,
    ) -> Result<()> {
        self.topology_panes_for_workspace(name, workspace_id, None, self.health_probe_timeout())
            .map(drop)
    }

    /// Lossy birth-path classification. A probe failure leaves the existing
    /// fail-open birth behaviour intact by reading as absence.
    pub(super) fn session_state(&self, name: &str) -> SessionLiveness {
        self.session_state_checked(name)
            .unwrap_or(SessionLiveness::Absent)
    }

    /// An accepting socket or full backlog proves `name` live without a CLI
    /// probe. Otherwise classify it from `zellij list-sessions`, preserving
    /// command failures and denied socket connects.
    pub(super) fn session_state_checked(&self, name: &str) -> Result<SessionLiveness> {
        let spec = self.cmd().args(["list-sessions", "--no-formatting"]);
        if self.check_socket_connect(super::socket::spec_socket_path(&spec, name))? {
            return Ok(SessionLiveness::Live);
        }
        let listing = session_listing(&spec, super::super::COMMAND_TIMEOUT)?;
        let state = listing
            .lines()
            .find_map(|line| session_state_from_line(line, name))
            .unwrap_or(SessionLiveness::Absent);
        Ok(state)
    }

    /// Force-delete a session (exited or live) so the next create births a clean
    /// one from the layout rather than resurrecting a stale serialized layout or
    /// attaching to a sidebar-less leftover. `--force` also kills a live session.
    /// A session that vanished between the liveness check and here is already in
    /// the state we want, so "not found" is success. Zellij's delete ignores a
    /// denied connect and still removes the resurrection cache, so the socket
    /// is probed first.
    pub(super) fn delete_session(&self, name: &str) -> Result<()> {
        let spec = self.cmd().args(["delete-session", name, "--force"]);
        self.check_socket_connect(super::socket::spec_socket_path(&spec, name))?;
        match spec.run() {
            Ok(_) => Ok(()),
            Err(MuxErr::Command { stderr, .. })
                if stderr.to_ascii_lowercase().contains("not found") =>
            {
                Ok(())
            }
            Err(err) => Err(err),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const SESSION: &str = "rimz-home-user-workspace-project-rimz-rimz";

    #[test]
    fn cache_purge_removes_every_contract_version_and_ignores_absent() {
        let dir = tempfile::tempdir().expect("tempdir");
        let root = dir.path();
        // Two contract versions hold this session; a third dir is unrelated.
        for version in ["contract_version_1", "contract_version_2"] {
            let entry = root.join("zellij").join(version).join("session_info");
            fs::create_dir_all(&entry).expect("mkdir");
            fs::write(entry.join(SESSION), b"serialized").expect("write");
        }
        fs::create_dir_all(root.join("zellij").join("permissions")).expect("mkdir");

        let mut removed = purge_zellij_session_cache_in(&root.join("zellij"), SESSION, None);
        removed.sort();
        assert_eq!(
            removed.len(),
            2,
            "both contract versions purged: {removed:?}"
        );
        assert!(
            !root
                .join("zellij/contract_version_1/session_info")
                .join(SESSION)
                .exists()
        );

        // A second run finds nothing to remove and does not error.
        assert!(purge_zellij_session_cache_in(&root.join("zellij"), SESSION, None).is_empty());
        // An absent cache root is a no-op.
        assert!(purge_zellij_session_cache_in(&root.join("missing"), SESSION, None).is_empty());
    }

    #[test]
    fn cache_purge_and_paths_cover_046_session_id_and_legacy_name() {
        let dir = tempfile::tempdir().expect("tempdir");
        let zellij_cache = dir.path().join("org.Zellij-Contributors.Zellij");
        let v1 = zellij_cache.join("contract_version_1/session_info");
        let v2 = zellij_cache.join("contract_version_2/session_info");
        fs::create_dir_all(&v1).expect("mkdir v1");
        fs::create_dir_all(&v2).expect("mkdir v2");

        let id_entry = v1.join("ee17a3f16811");
        let legacy_entry = v2.join(SESSION);
        let unrelated = v1.join("aabbccddeeff");
        fs::create_dir_all(&id_entry).expect("mkdir id entry");
        fs::write(id_entry.join("session-layout.kdl"), b"layout").expect("write id layout");
        fs::write(&legacy_entry, b"serialized").expect("write legacy");
        fs::write(&unrelated, b"other").expect("write other");

        let mut paths = zellij_session_cache_paths_in(&zellij_cache, SESSION, Some("ee17a3f16811"));
        paths.sort();
        let mut expected = vec![id_entry.clone(), legacy_entry.clone()];
        expected.sort();
        assert_eq!(paths, expected);

        // When session_id equals the session name (legacy NULL-id row), never duplicate.
        assert_eq!(
            zellij_session_cache_paths_in(&zellij_cache, SESSION, Some(SESSION)),
            vec![legacy_entry.clone()]
        );

        let mut removed =
            purge_zellij_session_cache_in(&zellij_cache, SESSION, Some("ee17a3f16811"));
        removed.sort();
        assert_eq!(removed, expected);
        assert!(!id_entry.exists());
        assert!(!legacy_entry.exists());
        assert!(unrelated.exists(), "unrelated session cache must survive");
    }
}
