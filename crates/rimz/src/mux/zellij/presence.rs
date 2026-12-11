//! Zellij presence-plugin materialization, identity, and pipe helpers.
//!
//! The embedded wasm digest and build-stable room configuration travel into
//! each plugin generation and return in topology, letting reload skip the
//! replace-and-retire path only when a fresh writer proves both identities.

use std::fs;
use std::path::{Path, PathBuf};
use std::sync::LazyLock;
use std::time::{Duration, Instant};

use kdl::{KdlDocument, KdlNode};

use super::backend::RawListedPane;
use super::pane_topology::{
    PaneTopologyCache, PresenceDesired, TopologyWriter, pane_topology_cache_is_fresh,
    read_pane_topology_cache, read_presence_desired, remove_presence_desired,
    write_presence_desired,
};
use super::{
    PRESENCE_BOOT_PIPE, PRESENCE_FOCUS_PANE_PIPE, PRESENCE_PIPE_TIMEOUT, PRESENCE_RETIRE_PIPE,
    PRESENCE_RETIRE_PROOF_TIMEOUT, PRESENCE_TOPOLOGY_PIPE, TOPOLOGY_CACHE_POLL_STEP, ZellijBackend,
};
use crate::disk::{atomic, paths};
use crate::ids::PaneId;
use crate::mux::{MuxBackend, MuxErr, Result};
use crate::utils::env;
use crate::utils::time::unix_now_ms;

const EMBEDDED_PRESENCE_PLUGIN: &[u8] =
    include_bytes!(concat!(env!("OUT_DIR"), "/rimz-presence-zellij.wasm"));
const PRESENCE_PLUGIN_FILE: &str = "rimz-presence-zellij.wasm";
const PRESENCE_PLUGIN_BASE_PERMISSIONS: [&str; 6] = [
    "ReadApplicationState",
    "RunCommands",
    "Reconfigure",
    "ChangeApplicationState",
    "InterceptInput",
    "RunActionsAsUser",
];
static PRESENCE_PLUGIN_BUILD: LazyLock<String> =
    LazyLock::new(|| crate::build_id::of_bytes(EMBEDDED_PRESENCE_PLUGIN));

/// Outcome of upgrading the session's presence plugin.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum PresenceUpgrade {
    Current,
    Reconciled,
    Upgraded,
}

/// Digest of the embedded wasm generation this host loads.
pub fn presence_plugin_build() -> &'static str {
    &PRESENCE_PLUGIN_BUILD
}

/// Locate the presence-plugin wasm without writing: the
/// `RIMZ_PRESENCE_PLUGIN` override, else an already-materialized embedded
/// plugin under the RimZ home's `data/plugins/`, else a development fallback
/// beside the running executable. Owner flows call
/// [`ensure_presence_plugin_artifact`] to create/update the shared artifact.
///
/// Canonical, because Zellij keys the user's one-time permission grant on the
/// exact path string it is handed: one real artifact must read as one string
/// however rimz was invoked (symlinked bin dir, relative exe), or the user is
/// re-prompted per spelling.
pub fn presence_plugin_path() -> Option<PathBuf> {
    if let Some(path) = env::var_os("RIMZ_PRESENCE_PLUGIN") {
        return PathBuf::from(path)
            .canonicalize()
            .ok()
            .filter(|path| path.is_file());
    }
    if let Some(path) = materialized_presence_plugin_path() {
        return Some(path);
    }
    crate::proc::rimz_exe()
        .parent()?
        .join(PRESENCE_PLUGIN_FILE)
        .canonicalize()
        .ok()
        .filter(|path| path.is_file())
}

/// Materialize the embedded presence-plugin artifact for room-owner flows and
/// return the canonical load path. Generic topology reads broadcast by pipe name
/// without finding or materializing an artifact, so a cache refresh works even
/// after the loaded copies' wasm file is removed.
pub fn ensure_presence_plugin_artifact() -> Option<PathBuf> {
    if let Some(path) = env::var_os("RIMZ_PRESENCE_PLUGIN") {
        return PathBuf::from(path)
            .canonicalize()
            .ok()
            .filter(|path| path.is_file());
    }
    match materialize_presence_plugin_bytes(EMBEDDED_PRESENCE_PLUGIN, &paths::cache_dir()) {
        Ok(Some(path)) => path.canonicalize().ok().filter(|path| path.is_file()),
        Ok(None) => None,
        Err(err) => {
            tracing::debug!(error = %err, "materializing embedded presence plugin failed");
            None
        }
    }
    .or_else(|| {
        crate::proc::rimz_exe()
            .parent()?
            .join(PRESENCE_PLUGIN_FILE)
            .canonicalize()
            .ok()
            .filter(|path| path.is_file())
    })
}

fn materialized_presence_plugin_path() -> Option<PathBuf> {
    materialized_presence_plugin_path_under(&paths::cache_dir())
        .canonicalize()
        .ok()
        .filter(|path| path.is_file())
}

fn materialized_presence_plugin_path_under(data_root: &std::path::Path) -> PathBuf {
    data_root.join("plugins").join(PRESENCE_PLUGIN_FILE)
}

fn materialize_presence_plugin_bytes(
    bytes: &[u8],
    data_root: &std::path::Path,
) -> std::result::Result<Option<PathBuf>, atomic::AtomicErr> {
    if bytes.is_empty() {
        return Ok(None);
    }
    let path = materialized_presence_plugin_path_under(data_root);
    if fs::read(&path).is_ok_and(|existing| existing == bytes) {
        return Ok(Some(path));
    }
    atomic::write_bytes_atomically(&path, bytes)?;
    Ok(Some(path))
}

/// The `key=value,key=value` configuration the plugin reads at load. The
/// parse is Zellij's — split on `,` then `=` — so a `rimz` path containing
/// either separator cannot be expressed; `rimz_bin` is omitted and the plugin
/// falls back to `rimz` on the host PATH. Workspace ids are `ws_` + hex by
/// construction, always expressible.
struct PresencePluginIdentity {
    pairs: Vec<(String, String)>,
    configuration: String,
    config_hash: String,
}

fn presence_plugin_identity(opts: &super::super::PresencePluginOptions) -> PresencePluginIdentity {
    let mut pairs = vec![("workspace_id".to_owned(), opts.workspace_id.to_string())];
    if opts.session_name.contains([',', '=']) {
        tracing::debug!(
            session = %opts.session_name,
            "session name contains a plugin-configuration separator; session-scoped topology is disabled",
        );
    } else {
        pairs.push(("session_name".to_owned(), opts.session_name.clone()));
    }
    let bin = opts.rimz_bin.to_string_lossy();
    if bin.contains([',', '=']) {
        tracing::debug!(
            rimz_bin = %bin,
            "rimz path contains a plugin-configuration separator; the plugin resolves `rimz` from PATH instead",
        );
    } else {
        pairs.push(("rimz_bin".to_owned(), bin.into_owned()));
    }
    pairs.push((
        "keymap".to_owned(),
        super::keymap::encode(&opts.keymap, &opts.session_name, &opts.project_root),
    ));
    // Resolved values are bools, digits, or bare enum words: no ',' or '=' by construction.
    for option in &opts.session_options {
        pairs.push((
            format!("opt_{}", option.key),
            option.value.plugin_configuration(),
        ));
    }
    // Pipe-launched identities are background plugins. Changing this marker
    // forces one global re-convergence, repairing identities previously
    // created through the tab-scoped action fallback.
    pairs.push(("launch_scope".to_owned(), "background".to_owned()));
    pairs.push((
        "plugin_build".to_owned(),
        presence_plugin_build().to_owned(),
    ));
    let mut configuration = pairs
        .iter()
        .map(|(key, value)| format!("{key}={value}"))
        .collect::<Vec<_>>()
        .join(",");
    let config_hash = crate::build_id::of_bytes(configuration.as_bytes());
    configuration.push_str(",plugin_config=");
    configuration.push_str(&config_hash);
    pairs.push(("plugin_config".to_owned(), config_hash.clone()));
    PresencePluginIdentity {
        pairs,
        configuration,
        config_hash,
    }
}

fn current_presence_writer<'a>(
    cache: Option<&'a PaneTopologyCache>,
    now_ms: u64,
    build: &str,
    config: &str,
) -> Option<&'a TopologyWriter> {
    let cache = cache.filter(|cache| pane_topology_cache_is_fresh(cache, now_ms, None))?;
    cache
        .writer
        .as_ref()
        .filter(|writer| writer_matches(writer, build, config))
}

pub(super) fn presence_plugin_entry(opts: &super::super::PresencePluginOptions) -> KdlNode {
    let location = format!("file:{}", opts.wasm.display());
    let mut node = KdlNode::new(location.clone());
    node.name_mut()
        .set_repr(kdl::KdlValue::String(location).to_string());
    let mut children = KdlDocument::new();
    for (key, value) in presence_plugin_identity(opts).pairs {
        let mut setting = KdlNode::new(key);
        setting.push(value);
        children.nodes_mut().push(setting);
    }
    node.set_children(children);
    node
}

fn writer_matches(writer: &TopologyWriter, build: &str, config: &str) -> bool {
    writer.build.as_deref() == Some(build) && writer.config.as_deref() == Some(config)
}

fn restore_presence_desired(
    runtime: Option<&paths::RuntimePaths>,
    session_name: &str,
    prior: Option<&PresenceDesired>,
) {
    let Some(runtime) = runtime else {
        return;
    };
    match prior {
        Some(prior) => {
            if let Err(err) = write_presence_desired(runtime, prior) {
                tracing::debug!(
                    session = %session_name,
                    error = %err,
                    "restoring prior desired presence-plugin identity failed",
                );
            }
        }
        None => {
            if let Err(err) = remove_presence_desired(runtime) {
                tracing::debug!(
                    session = %session_name,
                    error = %err,
                    "removing unconfirmed desired presence-plugin identity failed",
                );
            }
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum PresenceEnsure {
    /// Piped into a session that executes plugins immediately (attached, or pre-0.46).
    Piped,
    /// Piped once into a clientless 0.46+ session whose desired identity did not
    /// match; a second `--plugin` pipe (`dump`) would park a duplicate copy.
    PipedDetached,
    /// Skipped piping on a clientless 0.46+ session whose desired identity
    /// already matched the parked plugin metadata.
    DeferredDetached,
}

impl ZellijBackend {
    pub(super) fn live_presence_plugin_ids(&self, session_name: &str) -> Result<Vec<u32>> {
        let mut ids = self
            .raw_listed_panes(session_name, super::super::COMMAND_TIMEOUT)?
            .into_iter()
            .filter(is_presence_plugin_pane)
            .filter_map(|pane| u32::try_from(pane.id).ok())
            .collect::<Vec<_>>();
        ids.sort_unstable();
        ids.dedup();
        Ok(ids)
    }

    pub(crate) fn upgrade_presence_plugin(
        &self,
        opts: &super::super::PresencePluginOptions,
    ) -> Result<PresenceUpgrade> {
        self.upgrade_presence_plugin_with(
            opts,
            PRESENCE_RETIRE_PROOF_TIMEOUT,
            TOPOLOGY_CACHE_POLL_STEP,
        )
    }

    fn upgrade_presence_plugin_with(
        &self,
        opts: &super::super::PresencePluginOptions,
        timeout: Duration,
        poll_step: Duration,
    ) -> Result<PresenceUpgrade> {
        let identity = presence_plugin_identity(opts);
        let current = self
            .runtime_paths_for_workspace(opts.workspace_id.clone())
            .and_then(|runtime| {
                let cache = read_pane_topology_cache(&runtime, &opts.session_name);
                current_presence_writer(
                    cache.as_ref(),
                    unix_now_ms(),
                    presence_plugin_build(),
                    &identity.config_hash,
                )
                .map(|writer| self.cleanup_current_presence_plugin_for(opts, writer))
                .transpose()
            });
        match current {
            Ok(Some(outcome)) => return Ok(outcome),
            Ok(None) => {}
            Err(err) => tracing::debug!(
                session = %opts.session_name,
                error = &err as &dyn std::error::Error,
                "presence live-id inspection failed; falling back to full convergence",
            ),
        }
        let ensured = self.converge_presence_plugin_for_with(opts, timeout, poll_step)?;
        Ok(match ensured {
            PresenceEnsure::DeferredDetached => PresenceUpgrade::Current,
            PresenceEnsure::Piped | PresenceEnsure::PipedDetached => PresenceUpgrade::Upgraded,
        })
    }

    /// Explicit convergence for reload and live-session callers.
    #[cfg(feature = "testkit")]
    #[doc(hidden)]
    pub fn converge_presence_plugin_for(
        &self,
        opts: &super::super::PresencePluginOptions,
    ) -> Result<()> {
        self.converge_presence_plugin_for_with(
            opts,
            PRESENCE_RETIRE_PROOF_TIMEOUT,
            TOPOLOGY_CACHE_POLL_STEP,
        )
        .map(|_| ())
    }

    fn converge_presence_plugin_for_with(
        &self,
        opts: &super::super::PresencePluginOptions,
        timeout: Duration,
        poll_step: Duration,
    ) -> Result<PresenceEnsure> {
        let floor_ms = unix_now_ms();
        let ensured = self.ensure_presence_plugin_outcome(opts)?;
        if ensured != PresenceEnsure::Piped {
            // While clientless on 0.46+, plugins stay parked/unloaded: a second
            // `--plugin` pipe (`dump`) queues another parked copy instead of
            // waking the existing one, and no plugin runs to prove replacement
            // until a client attaches.
            return Ok(ensured);
        }
        match self.pipe_to_presence_plugin(opts, PRESENCE_TOPOLOGY_PIPE, "dump") {
            Ok(()) | Err(MuxErr::Timeout { .. }) => {}
            Err(err) => return Err(err),
        }

        self.retire_proven_presence_plugin_for(opts, floor_ms, timeout, poll_step);
        Ok(ensured)
    }

    pub(super) fn record_presence_desired(&self, opts: &super::super::PresencePluginOptions) {
        let identity = presence_plugin_identity(opts);
        self.record_presence_identity(opts, &identity.config_hash);
    }

    fn record_presence_identity(
        &self,
        opts: &super::super::PresencePluginOptions,
        config_hash: &str,
    ) {
        let desired = PresenceDesired {
            build: presence_plugin_build().to_owned(),
            config: config_hash.to_owned(),
            recorded_at_ms: unix_now_ms(),
        };
        match self.runtime_paths_for_workspace(opts.workspace_id.clone()) {
            Ok(runtime) => {
                if let Err(err) =
                    super::super::room_settings::record_live(&runtime, &opts.session_options)
                {
                    tracing::debug!(error = %err, "recording live room settings failed");
                }
                if let Err(err) = write_presence_desired(&runtime, &desired) {
                    tracing::debug!(
                        session = %opts.session_name,
                        error = %err,
                        "recording desired presence-plugin identity failed",
                    );
                }
            }
            Err(err) => tracing::debug!(
                session = %opts.session_name,
                error = %err,
                "desired presence-plugin identity paths are unavailable",
            ),
        }
    }

    pub(super) fn ensure_presence_plugin_for(
        &self,
        opts: &super::super::PresencePluginOptions,
    ) -> Result<()> {
        self.ensure_presence_plugin_outcome(opts).map(|_| ())
    }

    fn ensure_presence_plugin_outcome(
        &self,
        opts: &super::super::PresencePluginOptions,
    ) -> Result<PresenceEnsure> {
        let identity = presence_plugin_identity(opts);
        let runtime = self
            .runtime_paths_for_workspace(opts.workspace_id.clone())
            .ok();
        let prior = runtime.as_ref().and_then(read_presence_desired);
        let already_desired = prior.as_ref().is_some_and(|prior| {
            prior.build == presence_plugin_build() && prior.config == identity.config_hash
        });
        self.record_presence_identity(opts, &identity.config_hash);
        let detached_046 = self.unloads_plugins_without_clients()
            && self
                .session_has_no_attached_clients(&opts.session_name, super::super::COMMAND_TIMEOUT);
        if already_desired && detached_046 {
            // Zellij 0.46+ parks background plugins before first attach and
            // unloads them once detached while retaining `plugin_metadata` for
            // the next client. Piping `--plugin` while detached cannot
            // deduplicate against unloaded metadata and spawns another copy.
            self.seed_presence_permissions(opts);
            return Ok(PresenceEnsure::DeferredDetached);
        }
        match self.pipe_to_presence_plugin(opts, PRESENCE_BOOT_PIPE, "load") {
            Ok(()) => {}
            // The held-CLI kill: the launch is delivered, the plugin is
            // waiting on the user's one-time permission answer (or the
            // session has no client yet to surface it). Expected, not an
            // error — pokes start once the grant lands.
            Err(MuxErr::Timeout { .. }) => {
                tracing::debug!(
                    session = %opts.session_name,
                    "presence boot pipe held past its deadline (permission pending or no client attached yet); launch delivered",
                );
            }
            Err(err) => {
                restore_presence_desired(runtime.as_ref(), &opts.session_name, prior.as_ref());
                return Err(err);
            }
        }
        Ok(if detached_046 {
            PresenceEnsure::PipedDetached
        } else {
            PresenceEnsure::Piped
        })
    }

    /// Ask existing presence-plugin instances to publish topology. Readers
    /// broadcast by name and degrade when none runs; only owner flows launch.
    pub(super) fn dump_topology_for(&self, session_name: &str) -> Result<()> {
        // Generic readers reach whichever presence-plugin instances already
        // serve the session and degrade if none do; owner flows launch them.
        match self.broadcast_presence_pipe(session_name, PRESENCE_TOPOLOGY_PIPE, "dump") {
            Ok(()) | Err(MuxErr::Timeout { .. }) => Ok(()),
            Err(err) => Err(err),
        }
    }

    pub(super) fn retire_proven_presence_plugin_for(
        &self,
        opts: &super::super::PresencePluginOptions,
        floor_ms: u64,
        timeout: Duration,
        poll_step: Duration,
    ) {
        let runtime = match self.runtime_paths_for_workspace(opts.workspace_id.clone()) {
            Ok(runtime) => runtime,
            Err(err) => {
                tracing::debug!(
                    session = %opts.session_name,
                    error = %err,
                    "presence retire skipped because replacement proof paths are unavailable",
                );
                return;
            }
        };
        let identity = presence_plugin_identity(opts);
        let Some(writer) = wait_for_presence_replacement(
            &runtime,
            &opts.session_name,
            floor_ms,
            presence_plugin_build(),
            &identity.config_hash,
            timeout,
            poll_step,
        ) else {
            tracing::debug!(
                session = %opts.session_name,
                "presence retire skipped because the replacement was not proven live",
            );
            return;
        };
        self.retire_accepted_presence_plugin_for(opts, &writer);
    }

    /// Reconcile stale loaded ids around a fresh, identity-matching writer
    /// without reloading that accepted writer. The live roster closes the gap
    /// between "the writer is current" and "only the writer is loaded".
    fn cleanup_current_presence_plugin_for(
        &self,
        opts: &super::super::PresencePluginOptions,
        writer: &crate::mux::zellij::pane_topology::TopologyWriter,
    ) -> Result<PresenceUpgrade> {
        let live_ids = self.live_presence_plugin_ids(&opts.session_name)?;
        if live_ids.as_slice() == [writer.plugin_id] {
            return Ok(PresenceUpgrade::Current);
        }
        if live_ids.is_empty()
            && self.unloads_plugins_without_clients()
            && self
                .session_has_no_attached_clients(&opts.session_name, super::super::COMMAND_TIMEOUT)
        {
            // Zellij 0.46+ unloads plugins on full detach while keeping
            // `plugin_metadata` for the next attach. Piping `--plugin` here
            // would park a duplicate beside the unloaded instance.
            return Ok(PresenceUpgrade::Current);
        }
        self.retire_accepted_presence_plugin_for(opts, writer);
        Ok(PresenceUpgrade::Reconciled)
    }

    fn retire_accepted_presence_plugin_for(
        &self,
        opts: &super::super::PresencePluginOptions,
        writer: &crate::mux::zellij::pane_topology::TopologyWriter,
    ) {
        if let Err(err) = self.broadcast_presence_retire_for(&opts.session_name, writer) {
            tracing::debug!(
                session = %opts.session_name,
                error = %err,
                "presence retire broadcast failed",
            );
        }
        if let Err(err) = self.sweep_stale_presence_plugins(
            &opts.session_name,
            writer.plugin_id,
            PRESENCE_PIPE_TIMEOUT,
        ) {
            tracing::debug!(
                session = %opts.session_name,
                error = %err,
                "presence force sweep skipped because plugin panes could not be listed",
            );
        }
        if let Err(err) = self.pipe_to_presence_plugin(opts, PRESENCE_BOOT_PIPE, "load") {
            tracing::debug!(
                session = %opts.session_name,
                error = %err,
                "presence boot pipe after retire failed",
            );
        }
    }

    fn broadcast_presence_retire_for(
        &self,
        session_name: &str,
        writer: &crate::mux::zellij::pane_topology::TopologyWriter,
    ) -> Result<()> {
        let payload = serde_json::to_string(writer).map_err(|err| {
            super::output_error(format!(
                "serializing presence retire generation failed: {err}"
            ))
        })?;
        self.broadcast_presence_pipe(session_name, PRESENCE_RETIRE_PIPE, &payload)
    }

    fn sweep_stale_presence_plugins(
        &self,
        session_name: &str,
        accepted_plugin_id: u32,
        timeout: Duration,
    ) -> Result<()> {
        let listed = self.raw_listed_panes(session_name, timeout)?;
        for pane in listed.into_iter().filter(|pane| {
            pane.id != u64::from(accepted_plugin_id) && is_presence_plugin_pane(pane)
        }) {
            let pane_id = PaneId::from(crate::mux::zellij::pane_topology::ZellijPaneId::Plugin(
                pane.id,
            ));
            if let Err(err) = self.close_pane(session_name, &pane_id) {
                tracing::debug!(
                    session = %session_name,
                    pane = %pane_id,
                    error = %err,
                    "closing stale presence-plugin pane failed",
                );
            }
        }
        Ok(())
    }

    fn broadcast_presence_pipe(
        &self,
        session_name: &str,
        pipe_name: &str,
        payload: &str,
    ) -> Result<()> {
        self.cmd()
            .args([
                "--session",
                session_name,
                "pipe",
                "--name",
                pipe_name,
                "--",
                payload,
            ])
            .run_with_timeout(PRESENCE_PIPE_TIMEOUT)
            .map(|_| ())
    }

    pub(super) fn focus_pane_via_presence_pipe(
        &self,
        session_name: &str,
        runtime: &paths::RuntimePaths,
        target: &str,
        source: &str,
    ) -> Result<()> {
        let expected = presence_plugin_build();
        if let Some(running) = super::pane_topology::read_fresh_cached_writer_build(
            runtime,
            session_name,
            unix_now_ms(),
        ) && running != expected
        {
            return Err(MuxErr::PresenceBuildSkew {
                running,
                expected: expected.to_owned(),
            });
        }
        #[derive(serde::Serialize)]
        struct FocusPanePipePayload<'a> {
            target: &'a str,
            source: &'a str,
        }
        let payload = serde_json::to_string(&FocusPanePipePayload { target, source })
            .map_err(|err| super::output_error(format!("encoding focus pipe payload: {err}")))?;
        self.broadcast_presence_pipe(session_name, PRESENCE_FOCUS_PANE_PIPE, &payload)
    }

    pub(super) fn seed_presence_permissions(&self, opts: &super::super::PresencePluginOptions) {
        let cache_root = self.runtime_dir.clone().unwrap_or_else(paths::cache_home);
        seed_presence_permissions_in(&cache_root, opts);
    }

    fn pipe_to_presence_plugin(
        &self,
        opts: &super::super::PresencePluginOptions,
        pipe_name: &str,
        payload: &str,
    ) -> Result<()> {
        self.seed_presence_permissions(opts);
        // The owner pipe remains the birth safety net and the load route for
        // re-entry and convergence: it launches a missing identity without an
        // attached client and otherwise routes to the live instance. Skip-cache
        // defeats Zellij's path-keyed compiled-module cache when owner flows
        // replace the wasm bytes at the canonical artifact path.
        let url = format!("file:{}", opts.wasm.display());
        let identity = presence_plugin_identity(opts);
        self.zellij_action(&opts.session_name)
            .args([
                "pipe",
                "--plugin",
                &url,
                "--plugin-configuration",
                &identity.configuration,
                "--skip-plugin-cache",
                "--name",
                pipe_name,
                "--",
                payload,
            ])
            .run_with_timeout(PRESENCE_PIPE_TIMEOUT)
            .map(|_| ())
    }
}

fn is_presence_plugin_pane(pane: &RawListedPane) -> bool {
    pane.is_plugin
        && pane
            .title
            .as_deref()
            .is_some_and(|title| title.contains(PRESENCE_PLUGIN_FILE.trim_end_matches(".wasm")))
}

fn wait_for_presence_replacement(
    runtime: &crate::disk::paths::RuntimePaths,
    session_name: &str,
    floor_ms: u64,
    expected_build: &str,
    expected_config: &str,
    timeout: Duration,
    poll_step: Duration,
) -> Option<crate::mux::zellij::pane_topology::TopologyWriter> {
    let deadline = Instant::now() + timeout;
    loop {
        if let Some(writer) = read_pane_topology_cache(runtime, session_name)
            .and_then(|cache| cache.writer)
            .filter(|writer| {
                writer.loaded_at_ms >= floor_ms
                    && writer_matches(writer, expected_build, expected_config)
            })
        {
            return Some(writer);
        }
        if Instant::now() >= deadline {
            return None;
        }
        let remaining = deadline.saturating_duration_since(Instant::now());
        std::thread::sleep(remaining.min(poll_step));
    }
}

fn seed_presence_permissions_in(cache_root: &Path, opts: &super::super::PresencePluginOptions) {
    let path = cache_root.join("zellij").join("permissions.kdl");
    // Zellij 0.44.3 keys the permission cache on the plugin path string, not
    // the `file:` URL accepted by `zellij pipe --plugin`; the live integration
    // test seeds this bare path and proves the grant is honored.
    let key = opts.wasm.display().to_string();
    let Some(mut document) = read_presence_permissions_document(&path) else {
        return;
    };
    if !ensure_presence_permissions_document(&mut document, &key) {
        return;
    }
    document.fmt();
    if let Err(err) = atomic::write_bytes_atomically(&path, document.to_string().as_bytes()) {
        tracing::debug!(
            path = %path.display(),
            error = %err,
            "seeding Zellij presence-plugin permissions failed",
        );
    }
}

fn read_presence_permissions_document(path: &Path) -> Option<KdlDocument> {
    match fs::read_to_string(path) {
        Ok(raw) => match raw.parse() {
            Ok(document) => Some(document),
            Err(err) => {
                tracing::debug!(
                    path = %path.display(),
                    error = %err,
                    "parsing Zellij permission cache failed; rebuilding RimZ presence grant only",
                );
                Some(KdlDocument::new())
            }
        },
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => Some(KdlDocument::new()),
        Err(err) => {
            tracing::debug!(
                path = %path.display(),
                error = %err,
                "reading Zellij permission cache failed",
            );
            None
        }
    }
}

fn ensure_presence_permissions_document(document: &mut KdlDocument, key: &str) -> bool {
    let mut found = false;
    let mut changed = false;
    for node in document
        .nodes_mut()
        .iter_mut()
        .filter(|node| node.name().value() == key)
    {
        found = true;
        changed |= ensure_presence_permissions_node(node);
    }
    if found {
        return changed;
    }

    let mut node = KdlNode::new(key);
    ensure_presence_permissions_node(&mut node);
    document.nodes_mut().push(node);
    true
}

fn ensure_presence_permissions_node(node: &mut KdlNode) -> bool {
    let had_children = node.children().is_some();
    let children = node.ensure_children();
    let mut changed = !had_children;
    for permission in PRESENCE_PLUGIN_BASE_PERMISSIONS {
        if children.get(permission).is_none() {
            children.nodes_mut().push(KdlNode::new(permission));
            changed = true;
        }
    }
    changed
}

#[cfg(test)]
mod tests;
