//! Memory accounting and serialized launch admission.

use super::{LspErr, Result, history, memory, registry};
use crate::config::LspPolicy;
use crate::utils::size::decimal_bytes;
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

pub(super) fn reserve_bytes(policy: &crate::config::LspConfig, total: u64) -> Result<u64> {
    let minimum =
        crate::utils::size::parse_byte_size(&policy.reserve_min).map_err(LspErr::Configuration)?;
    Ok(
        ((u128::from(total) * u128::from(policy.reserve_percent) / 100).min(u128::from(u64::MAX))
            as u64)
            .max(minimum),
    )
}

pub(super) fn recycle_min_bytes(policy: &crate::config::LspConfig) -> Result<u64> {
    crate::utils::size::parse_byte_size(&policy.recycle_min)
        .map_err(|error| LspErr::Configuration(format!("lsp.recycle-min: {error}")))
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct ServeRequest {
    pub root: PathBuf,
    pub project: PathBuf,
    pub server: String,
    pub config: crate::config::LspServerConfig,
    pub policy: crate::config::LspConfig,
    pub eager: bool,
    pub settings_hash: String,
}

pub struct AdmissionRequest<'a> {
    pub root: &'a Path,
    pub project: &'a Path,
    pub servers: &'a BTreeMap<String, crate::config::LspServerConfig>,
    pub untrusted_servers: &'a [String],
    pub policy: &'a crate::config::LspConfig,
    pub runtime: &'a crate::disk::paths::RuntimePaths,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct Shortfall {
    pub root: PathBuf,
    pub server: String,
    pub estimate_bytes: u64,
    pub available_bytes: u64,
    #[serde(default)]
    pub swap_free_bytes: u64,
    pub reserve_bytes: u64,
    pub holders: Vec<Holder>,
}

#[derive(Clone, Copy, Debug)]
pub struct Headroom {
    pub available_bytes: u64,
    pub swap_free_bytes: u64,
    pub reserve_bytes: u64,
}

impl Headroom {
    pub fn read(policy: &crate::config::LspConfig) -> Result<Self> {
        let memory = memory::sample()?;
        Ok(Self {
            available_bytes: memory.available_bytes,
            swap_free_bytes: memory.swap_free_bytes,
            reserve_bytes: reserve_bytes(policy, memory.total_bytes)?,
        })
    }

    fn free_bytes(&self) -> u64 {
        memory::free_bytes(self.available_bytes, self.swap_free_bytes)
            .saturating_sub(self.reserve_bytes)
    }

    pub fn fits(&self, estimate_bytes: u64) -> bool {
        estimate_bytes
            .checked_add(self.reserve_bytes)
            .is_some_and(|needed| {
                needed <= memory::free_bytes(self.available_bytes, self.swap_free_bytes)
            })
    }
}

impl std::fmt::Display for Headroom {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(
            formatter,
            "{} free ({} available",
            decimal_bytes(self.free_bytes()),
            decimal_bytes(self.available_bytes)
        )?;
        if self.swap_free_bytes > 0 {
            write!(formatter, " + {} swap", decimal_bytes(self.swap_free_bytes))?;
        }
        write!(
            formatter,
            ", {} reserved)",
            decimal_bytes(self.reserve_bytes)
        )
    }
}

impl Shortfall {
    pub fn headroom(&self) -> Headroom {
        Headroom {
            available_bytes: self.available_bytes,
            swap_free_bytes: self.swap_free_bytes,
            reserve_bytes: self.reserve_bytes,
        }
    }

    fn fits(&self) -> bool {
        self.headroom().fits(self.estimate_bytes)
    }

    /// Memory plus swap left after the reserve, the figure admission decided on.
    pub fn free_bytes(&self) -> u64 {
        self.headroom().free_bytes()
    }
}

fn measure_shortfall(
    root: &Path,
    server: &str,
    estimate_bytes: u64,
    entries: &[registry::Entry],
    policy: &crate::config::LspConfig,
) -> Result<Shortfall> {
    let headroom = Headroom::read(policy)?;
    Ok(Shortfall {
        root: root.to_owned(),
        server: server.to_owned(),
        estimate_bytes,
        available_bytes: headroom.available_bytes,
        swap_free_bytes: headroom.swap_free_bytes,
        reserve_bytes: headroom.reserve_bytes,
        holders: running_holders(entries),
    })
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct Holder {
    pub root: PathBuf,
    pub server: String,
    pub rss_bytes: u64,
}

pub struct Wait {
    pub shortfall: Shortfall,
    pub position: usize,
    pub remaining: Duration,
}

#[derive(Default)]
pub struct Admitted {
    pub ignored_untrusted: Vec<String>,
    pub startup_refused: Vec<String>,
    pub admitted: Vec<registry::Entry>,
    pub wait_for_required: Vec<Wait>,
}

/// Keep this guard across five-second polls; dropping a launch removes its queue file.
#[derive(Default)]
pub struct WaitQueue {
    ticket: Option<Ticket>,
    startup_refused: BTreeSet<String>,
}

struct Ticket {
    path: PathBuf,
    started: Instant,
}

impl Drop for Ticket {
    fn drop(&mut self) {
        let _ = std::fs::remove_file(&self.path);
    }
}

#[derive(Serialize, Deserialize)]
struct QueueRecord {
    need_bytes: u64,
    pid: u32,
    start_token: String,
}

/// Upper bound on keeping a queue ticket owned by a process in another PID namespace.
/// Cross-namespace observers cannot verify whether that PID exited, so age bounds cleanup.
const FOREIGN_QUEUE_MAX_AGE_MS: u64 = 15 * 60 * 1_000;

fn queue_paths() -> Result<Vec<PathBuf>> {
    let directory = crate::disk::paths::lsp_runtime_dir().join("queue");
    queue_paths_at(&directory)
}

fn queue_paths_at(directory: &Path) -> Result<Vec<PathBuf>> {
    queue_paths_at_ms(directory, crate::utils::time::unix_now_ms())
}

fn queue_paths_at_ms(directory: &Path, now_ms: u64) -> Result<Vec<PathBuf>> {
    let mut paths = Vec::new();
    let entries = match std::fs::read_dir(directory) {
        Ok(entries) => entries,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(paths),
        Err(error) => return Err(error.into()),
    };
    for entry in entries {
        let entry = entry?;
        let name = entry.file_name();
        let Some((time, nonce)) = name.to_str().and_then(|name| name.split_once('-')) else {
            continue;
        };
        let Ok(created_ms) = time.parse::<u64>() else {
            continue;
        };
        if time.len() != 20
            || uuid::Uuid::parse_str(nonce).is_err()
            || !entry.file_type()?.is_file()
        {
            continue;
        }
        let path = entry.path();
        let bytes = match std::fs::read(&path) {
            Ok(bytes) => bytes,
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => continue,
            Err(error) => return Err(error.into()),
        };
        let record: QueueRecord = serde_json::from_slice(&bytes)?;
        let keep = match crate::proc::process_liveness(record.pid, Some(&record.start_token)) {
            crate::proc::ProcessLiveness::Live => true,
            crate::proc::ProcessLiveness::ForeignNamespace => {
                now_ms.saturating_sub(created_ms) < FOREIGN_QUEUE_MAX_AGE_MS
            }
            crate::proc::ProcessLiveness::Dead => false,
        };
        if keep {
            paths.push(path);
        } else {
            match std::fs::remove_file(path) {
                Ok(()) => {}
                Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
                Err(error) => return Err(error.into()),
            }
        }
    }
    paths.sort();
    Ok(paths)
}

#[derive(Debug, PartialEq, Eq)]
enum RequiredDecision {
    Admit,
    Wait,
    Timeout,
}

fn required_decision(
    fits: bool,
    position: usize,
    elapsed: Duration,
    timeout: Duration,
) -> RequiredDecision {
    if elapsed >= timeout {
        return RequiredDecision::Timeout;
    }
    if fits && position == 1 {
        RequiredDecision::Admit
    } else {
        RequiredDecision::Wait
    }
}

#[derive(Debug)]
pub struct QueueTimeout {
    pub wait_timeout: String,
    pub shortfall: Shortfall,
}

impl std::error::Error for QueueTimeout {}

impl std::fmt::Display for QueueTimeout {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let shortfall = &self.shortfall;
        let holders = shortfall
            .holders
            .iter()
            .map(|holder| {
                format!(
                    "{} {} ({})",
                    holder.root.display(),
                    holder.server,
                    decimal_bytes(holder.rss_bytes)
                )
            })
            .collect::<Vec<_>>()
            .join(", ");
        let held_by = if holders.is_empty() {
            String::new()
        } else {
            format!(", held by {holders}")
        };
        write!(
            formatter,
            "language server {} is required but memory stayed short for {}: needs {}, {}{held_by}; stop one with rimz lsp stop, or lower [lsp] reserve-percent",
            shortfall.server,
            self.wait_timeout,
            decimal_bytes(shortfall.estimate_bytes),
            shortfall.headroom()
        )
    }
}

#[cfg(feature = "testkit")]
pub mod testkit {
    use super::*;

    pub fn queue_order(directory: &Path) -> Result<Vec<PathBuf>> {
        queue_paths_at(directory)
    }

    pub fn enqueue_servers(directory: &Path, estimates: &[u64]) -> Result<WaitQueue> {
        let mut queue = WaitQueue::default();
        let need_bytes = estimates.iter().copied().sum();
        for _ in estimates {
            enqueue_at(directory, need_bytes, &mut queue)?;
        }
        Ok(queue)
    }
}

fn enqueue(need_bytes: u64, queue: &mut WaitQueue) -> Result<&Ticket> {
    enqueue_at(
        &crate::disk::paths::lsp_runtime_dir().join("queue"),
        need_bytes,
        queue,
    )
}

fn enqueue_at<'a>(
    directory: &Path,
    need_bytes: u64,
    queue: &'a mut WaitQueue,
) -> Result<&'a Ticket> {
    let pid = std::process::id();
    let start_token = crate::proc::process_start_token(pid)
        .ok_or_else(|| LspErr::Protocol("cannot identify queue owner".into()))?;
    let ticket = queue.ticket.get_or_insert_with(|| Ticket {
        path: directory.join(format!(
            "{:020}-{}",
            crate::utils::time::unix_now_ms(),
            uuid::Uuid::now_v7()
        )),
        started: Instant::now(),
    });
    crate::disk::atomic::write_temp_then_rename_cache(
        &ticket.path,
        &QueueRecord {
            need_bytes,
            pid,
            start_token,
        },
    )?;
    Ok(ticket)
}

fn parse_timeout(raw: &str) -> Result<Duration> {
    use crate::utils::time::{DurationUnit, parse_duration_units};
    parse_duration_units(
        raw,
        &[
            DurationUnit::Second,
            DurationUnit::Minute,
            DurationUnit::Hour,
        ],
    )
    .map_err(|error| LspErr::Configuration(error.to_string()))
}

pub(super) fn idle_timeout(policy: &crate::config::LspConfig) -> Result<Duration> {
    parse_timeout(&policy.idle_timeout)
        .map_err(|error| LspErr::Configuration(format!("lsp.idle-timeout: {error}; use s/m/h")))
}

fn eviction_candidates(
    mut entries: Vec<registry::Entry>,
    root: &Path,
    server: &str,
    now: u64,
) -> Vec<registry::Entry> {
    const IDLE_FLOOR_MS: u64 = 120_000;
    const YOUNG_PROTECTION_MS: u64 = 300_000;
    entries.retain(|entry| {
        entry.state == registry::State::Ready
            && (entry.root != root || entry.server != server)
            && entry.broker_is_alive()
            && entry.ready_at_ms.is_some_and(|ready| {
                now.saturating_sub(ready) >= YOUNG_PROTECTION_MS
                    && now.saturating_sub(ready.max(entry.last_request_at_ms.unwrap_or(ready)))
                        >= IDLE_FLOOR_MS
            })
    });
    registry::kill_order(&mut entries);
    entries
}

/// The broker owns admission.lock until it publishes its new Starting entry.
pub(super) fn admit_query(
    request: &ServeRequest,
    estimate_bytes: u64,
) -> Result<Option<Shortfall>> {
    let mut candidates = eviction_candidates(
        registry::sweep_locked()?,
        &request.root,
        &request.server,
        crate::utils::time::unix_now_ms(),
    )
    .into_iter();
    loop {
        let entries = registry::read_entries()?;
        let shortfall = measure_shortfall(
            &request.root,
            &request.server,
            estimate_bytes,
            &entries,
            &request.policy,
        )?;
        if shortfall.fits() {
            return Ok(None);
        }
        let Some(victim) = candidates.next().filter(|_| super::installed::may_stop()) else {
            record_shortfall("refused", &shortfall)?;
            return Ok(Some(shortfall));
        };
        let current = entries
            .into_iter()
            .filter(|entry| entry.nonce == victim.nonce)
            .collect();
        let Some(victim) = eviction_candidates(
            current,
            &request.root,
            &request.server,
            crate::utils::time::unix_now_ms(),
        )
        .pop() else {
            continue;
        };
        let rss = victim
            .server_pid
            .and_then(crate::proc::tree_totals)
            .map_or(0, |totals| totals.rss_kb);
        if super::broker::watchdog::stop_victim(&victim, registry::StopReason::Evicted, false)? {
            let after = memory::sample()?;
            let pressure = crate::proc::memory::pressure();
            crate::diag::lsp::append(&crate::diag::lsp::Record {
                at: jiff::Timestamp::now(),
                root: victim.root,
                server: victim.server,
                event: "evicted".into(),
                details: serde_json::json!({"reason": registry::StopReason::Evicted, "peak_rss_kb": victim.peak_rss_kb,
                    "estimate_bytes": shortfall.estimate_bytes, "reserve_bytes": shortfall.reserve_bytes,
                    "free_before_bytes": shortfall.available_bytes, "free_after_bytes": after.available_bytes,
                    "swap_free_before_bytes": shortfall.swap_free_bytes, "swap_free_after_bytes": after.swap_free_bytes,
                    "pressure_some_avg10": pressure.map(|p| p.some_avg10), "pressure_full_avg10": pressure.map(|p| p.full_avg10),
                    "victim_rss_kb": rss, "for": {"root": request.root, "server": request.server}}),
            });
        }
    }
}

fn record_shortfall(event: &str, shortfall: &Shortfall) -> Result<()> {
    crate::diag::lsp::append(&crate::diag::lsp::Record {
        at: jiff::Timestamp::now(),
        root: shortfall.root.clone(),
        server: shortfall.server.clone(),
        event: event.to_owned(),
        details: serde_json::to_value(shortfall)?,
    });
    Ok(())
}

fn running_holders(entries: &[registry::Entry]) -> Vec<Holder> {
    let mut holders = Vec::new();
    for entry in entries
        .iter()
        .filter(|entry| entry.state.is_running() && entry.broker_is_alive())
    {
        holders.push(Holder {
            root: entry.root.clone(),
            server: entry.server.clone(),
            rss_bytes: tree_rss_bytes(entry),
        });
    }
    holders
}

fn tree_rss_bytes(entry: &registry::Entry) -> u64 {
    entry
        .server_pid
        .filter(|pid| {
            crate::proc::process_liveness(*pid, entry.server_start_token.as_deref())
                == crate::proc::ProcessLiveness::Live
        })
        .and_then(crate::proc::tree_totals)
        .map_or(0, |totals| totals.rss_kb.saturating_mul(1024))
}

/// What other starting or indexing servers have left to grow toward their admitted estimate.
/// MemAvailable already excludes what they have made resident, so only the remainder is owed.
/// Their resident size is the one `shortfall` read for its holders.
fn pending_growth(entries: &[registry::Entry], shortfall: &Shortfall) -> u64 {
    let rss_bytes = |entry: &registry::Entry| {
        shortfall
            .holders
            .iter()
            .find(|holder| holder.root == entry.root && holder.server == entry.server)
            .map_or(0, |holder| holder.rss_bytes)
    };
    entries
        .iter()
        .filter(|entry| {
            matches!(
                entry.state,
                registry::State::Starting | registry::State::Indexing
            ) && (entry.root != shortfall.root || entry.server != shortfall.server)
                && entry.broker_is_alive()
        })
        .map(|entry| entry.estimate_bytes.saturating_sub(rss_bytes(entry)))
        .fold(0, u64::saturating_add)
}

/// Whether a warm server starts at launch. A deferral is recorded, never refused.
fn warm_start(
    root: &Path,
    server: &str,
    estimate_bytes: u64,
    entries: &[registry::Entry],
    policy: &crate::config::LspConfig,
) -> bool {
    let details = match warm_deferral(root, server, estimate_bytes, entries, policy) {
        Ok(None) => return true,
        Ok(Some(details)) => details,
        Err(error) => serde_json::json!({"cause": "error", "reason": error.to_string()}),
    };
    crate::diag::lsp::append(&crate::diag::lsp::Record {
        at: jiff::Timestamp::now(),
        root: root.to_owned(),
        server: server.to_owned(),
        event: "warm_deferred".into(),
        details,
    });
    false
}

fn warm_deferral(
    root: &Path,
    server: &str,
    estimate_bytes: u64,
    entries: &[registry::Entry],
    policy: &crate::config::LspConfig,
) -> Result<Option<serde_json::Value>> {
    if !queue_paths()?.is_empty() {
        return Ok(Some(serde_json::json!({"cause": "required queue"})));
    }
    let shortfall = measure_shortfall(root, server, estimate_bytes, entries, policy)?;
    warm_verdict(&shortfall, entries)
}

/// The deferral record for a warm start that does not fit beside other servers' pending growth.
fn warm_verdict(
    shortfall: &Shortfall,
    entries: &[registry::Entry],
) -> Result<Option<serde_json::Value>> {
    let pending = pending_growth(entries, shortfall);
    if shortfall
        .headroom()
        .fits(shortfall.estimate_bytes.saturating_add(pending))
    {
        return Ok(None);
    }
    let mut details = serde_json::to_value(shortfall)?;
    details["cause"] = "memory".into();
    details["pending_bytes"] = pending.into();
    Ok(Some(details))
}

fn validate_options(server: &str, config: &crate::config::LspServerConfig) -> Result<()> {
    use crate::config::LspServerKind;
    let kind = config.resolved_kind();
    if config.editor_check_on_save && kind != LspServerKind::RustAnalyzer {
        return Err(LspErr::Configuration(format!(
            "language server {server}: editor-check-on-save needs rust-analyzer; set kind = \"rust-analyzer\" or remove it"
        )));
    }
    let Some(options) = &config.init_options else {
        return Ok(());
    };
    let options = options.as_object().ok_or_else(|| {
        LspErr::Configuration(format!(
            "language server {server}: init-options must be a table"
        ))
    })?;
    let keys: &[&str] = match kind {
        LspServerKind::Pyright => &["python", "pyright"],
        LspServerKind::Basedpyright => &["python", "basedpyright", "pyright"],
        LspServerKind::Ruff => &["settings", "globalSettings"],
        LspServerKind::Ty => &[
            "logLevel",
            "logFile",
            "untrustedWorkspace",
            "diagnosticMode",
            "experimental",
            "showSyntaxErrors",
            "configuration",
            "configurationFile",
            "disableLanguageServices",
            "inlayHints",
            "completions",
            "pythonExtension",
        ],
        LspServerKind::RustAnalyzer | LspServerKind::Generic => return Ok(()),
    };
    if let Some(key) = options.keys().find(|key| !keys.contains(&key.as_str())) {
        return Err(LspErr::Configuration(format!(
            "language server {server}: init-options key {key} is not read by {kind}; use one of: {}",
            keys.join(", ")
        )));
    }
    Ok(())
}

/// Validate one configuration and select it when a checkout marker exists.
pub(super) fn select_server(
    root: &Path,
    server: &str,
    config: &crate::config::LspServerConfig,
) -> Result<bool> {
    registry::directory(root, server).map_err(|error| match error {
        LspErr::Configuration(message) => LspErr::Configuration(format!(
            "language server {server}: {message}; rename [lsp.servers.{server}]"
        )),
        error => error,
    })?;
    if config.root_markers.is_empty()
        || config.extensions.is_empty()
        || config.command.first().is_none_or(String::is_empty)
    {
        return Err(LspErr::Configuration(format!(
            "language server {server} needs command, extensions, and root-markers"
        )));
    }
    for marker in &config.root_markers {
        if Path::new(marker)
            .components()
            .any(|component| !matches!(component, std::path::Component::Normal(_)))
        {
            return Err(LspErr::Configuration(format!(
                "language server {server}: root-markers must be relative to the checkout"
            )));
        }
    }
    if !config.matches_root(root) {
        return Ok(false);
    }
    validate_options(server, config)?;
    Ok(true)
}

/// One bounded admission pass. The CLI prints outcomes and polls required waits every five seconds.
pub fn admit_launch(request: &AdmissionRequest<'_>, queue: &mut WaitQueue) -> Result<Admitted> {
    let root = std::fs::canonicalize(request.root)?;
    let mut result = Admitted::default();
    for server in request.untrusted_servers {
        if queue.startup_refused.insert(format!("untrusted:{server}")) {
            let message = format!(
                "project config declares language server {server}: project entry ignored until trusted; run rimz trust"
            );
            // The diagnostic record keeps the name raw; the line shown on a terminal escapes it.
            record_refusal(&root, server, &message);
            result
                .ignored_untrusted
                .push(crate::packs::one_line(&message));
        }
    }
    match validate_policy(request.policy) {
        Ok(()) => {}
        Err(LspErr::Configuration(message)) => {
            if request
                .servers
                .values()
                .any(|config| config.policy == LspPolicy::Required && config.matches_root(&root))
            {
                return Err(LspErr::Configuration(message));
            }
            if queue.startup_refused.insert("policy:".into()) {
                record_refusal(&root, "[lsp]", &message);
                result.startup_refused.push(message);
            }
            queue.ticket = None;
            return Ok(result);
        }
        Err(error) => return Err(error),
    };
    let mut matched = Vec::new();
    for (server, config) in request.servers {
        if queue.startup_refused.contains(&format!("server:{server}")) {
            continue;
        }
        let (estimate, wait_timeout) = match validate_server(&root, server, config) {
            Ok(Some(validated)) => validated,
            Ok(None) => continue,
            Err(LspErr::Configuration(message)) if config.policy != LspPolicy::Required => {
                queue.startup_refused.insert(format!("server:{server}"));
                record_refusal(&root, server, &message);
                result.startup_refused.push(message);
                continue;
            }
            Err(error) => return Err(error),
        };
        let hash = history::settings_hash(config);
        let estimate = history::estimate(request.project, server, &hash, estimate);
        matched.push((server, config, hash, estimate, wait_timeout));
    }
    if matched.is_empty() {
        queue.ticket = None;
        return Ok(result);
    }
    matched.sort_by_key(|(_, config, ..)| config.policy != LspPolicy::Required);
    let _lock = registry::lock()?;
    let mut entries = registry::sweep_locked()?;
    let required_need = matched
        .iter()
        .filter(|(server, config, ..)| {
            config.policy == LspPolicy::Required
                && !entries
                    .iter()
                    .any(|entry| entry.root == root && entry.server == **server)
        })
        .fold(0_u64, |need, (_, _, _, estimate, _)| {
            need.saturating_add(*estimate)
        });
    for (server, config, settings_hash, estimate_bytes, wait_timeout) in matched {
        if let Some(entry) = entries
            .iter()
            .find(|entry| entry.root == root && entry.server == *server)
        {
            result.admitted.push(entry.clone());
            continue;
        }
        if config.policy == LspPolicy::Required {
            let shortfall =
                measure_shortfall(&root, server, estimate_bytes, &entries, request.policy)?;
            let fits = shortfall.fits();
            if !fits || !queue_paths()?.is_empty() {
                let ticket = enqueue(required_need, queue)?;
                let position = queue_paths()?
                    .iter()
                    .position(|path| path == &ticket.path)
                    .map_or(1, |position| position + 1);
                let required =
                    required_decision(fits, position, ticket.started.elapsed(), wait_timeout);
                if required == RequiredDecision::Timeout {
                    record_shortfall("queue_timeout", &shortfall)?;
                    return Err(LspErr::QueueTimeout(Box::new(QueueTimeout {
                        wait_timeout: config.wait_timeout.clone(),
                        shortfall,
                    })));
                }
                if required == RequiredDecision::Wait {
                    result.wait_for_required.push(Wait {
                        shortfall,
                        position,
                        remaining: wait_timeout.saturating_sub(ticket.started.elapsed()),
                    });
                    continue;
                }
            }
        }
        let eager = match config.policy {
            LspPolicy::Optional => false,
            LspPolicy::Warm => warm_start(&root, server, estimate_bytes, &entries, request.policy),
            LspPolicy::Required => true,
        };
        let serve = ServeRequest {
            root: root.clone(),
            project: request.project.into(),
            server: server.clone(),
            config: config.clone(),
            policy: request.policy.clone(),
            eager,
            settings_hash,
        };
        let Some(entry) = spawn_broker(request.runtime, &serve, config.policy, &mut result)? else {
            queue.startup_refused.insert(format!("server:{server}"));
            continue;
        };
        entries.push(entry.clone());
        result.admitted.push(entry);
    }
    if result.wait_for_required.is_empty() {
        queue.ticket = None;
    }
    Ok(result)
}

/// Respawn a dormant broker for each lost row at the checkout, so a query starts it through
/// memory admission and `rimz lsp status` reports it dormant. Returns whether the caller's
/// entries are stale.
pub(super) fn revive(request: &AdmissionRequest<'_>) -> Result<bool> {
    let root = std::fs::canonicalize(request.root)?;
    let lost: Vec<String> = registry::read_entries()?
        .into_iter()
        .filter(|entry| {
            entry.root == root && !entry.broker_is_alive() && entry.has_live_lease_holder()
        })
        .map(|entry| entry.server)
        .filter(|server| {
            request
                .servers
                .get(server)
                .is_some_and(|config| matches!(select_server(&root, server, config), Ok(true)))
        })
        .collect();
    if lost.is_empty() {
        return Ok(false);
    }
    let _lock = registry::lock()?;
    let live = registry::sweep_locked()?;
    let mut result = Admitted::default();
    for server in lost {
        let swept = !registry::directory(&root, &server)?
            .join("entry.json")
            .exists();
        if swept
            || live
                .iter()
                .any(|entry| entry.root == root && entry.server == server)
        {
            continue;
        }
        let config = &request.servers[&server];
        let serve = ServeRequest {
            root: root.clone(),
            project: request.project.into(),
            settings_hash: history::settings_hash(config),
            server,
            config: config.clone(),
            policy: request.policy.clone(),
            eager: false,
        };
        spawn_broker(request.runtime, &serve, LspPolicy::Optional, &mut result)?;
    }
    Ok(true)
}

fn spawn_broker(
    runtime: &crate::disk::paths::RuntimePaths,
    serve: &ServeRequest,
    policy: LspPolicy,
    result: &mut Admitted,
) -> Result<Option<registry::Entry>> {
    let payload = serde_json::to_string(serve)?;
    crate::disk::paths::ensure_private_runtime_dir(&runtime.shared_root)?;
    crate::child_process::spawn_detached_rimz(
        runtime,
        ["lsp", "serve", "--request", &payload],
        "lsp-broker",
    )?;
    let path = registry::directory(&serve.root, &serve.server)?.join("entry.json");
    await_startup(
        &serve.root,
        &serve.server,
        policy,
        &path,
        Duration::from_secs(5),
        result,
    )
}

fn validate_policy(policy: &crate::config::LspConfig) -> Result<()> {
    idle_timeout(policy)?;
    if policy.reserve_percent > 100 {
        return Err(LspErr::Configuration(
            "lsp reserve-percent must be between 0 and 100".into(),
        ));
    }
    reserve_bytes(policy, 0)?;
    recycle_min_bytes(policy).map(|_| ())
}

fn validate_server(
    root: &Path,
    server: &str,
    config: &crate::config::LspServerConfig,
) -> Result<Option<(u64, Duration)>> {
    if !select_server(root, server, config)? {
        return Ok(None);
    }
    if which::which_in(&config.command[0], std::env::var_os("PATH"), root).is_err() {
        return Err(LspErr::Configuration(format!(
            "language server {server}: {} not found on PATH; install it or remove [lsp.servers.{server}]",
            config.command[0]
        )));
    }
    Ok(Some((
        crate::utils::size::parse_byte_size(&config.memory_estimate)
            .map_err(LspErr::Configuration)?,
        parse_timeout(&config.wait_timeout)?,
    )))
}

fn record_refusal(root: &Path, server: &str, message: &str) {
    crate::diag::lsp::append(&crate::diag::lsp::Record {
        at: jiff::Timestamp::now(),
        root: root.to_owned(),
        server: server.to_owned(),
        event: "refused".into(),
        details: serde_json::json!({"reason": message}),
    });
}

fn await_startup(
    root: &Path,
    server: &str,
    policy: LspPolicy,
    path: &Path,
    timeout: Duration,
    result: &mut Admitted,
) -> Result<Option<registry::Entry>> {
    let started = Instant::now();
    loop {
        match std::fs::read(path) {
            Ok(bytes) => {
                let entry: registry::Entry = serde_json::from_slice(&bytes)?;
                if entry.broker_is_alive() {
                    return Ok(Some(entry));
                }
            }
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
            Err(error) => return Err(error.into()),
        }
        if started.elapsed() >= timeout {
            break;
        }
        std::thread::sleep(Duration::from_millis(20));
    }
    let message = format!(
        "language server {server} did not start within 5s; check the server command, or remove [lsp.servers.{server}]"
    );
    if policy == LspPolicy::Required {
        return Err(LspErr::Configuration(message));
    }
    record_refusal(root, server, &message);
    result.startup_refused.push(message);
    Ok(None)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn idle_timeout_validation_names_machine_key_and_units() {
        let policy = crate::config::LspConfig {
            idle_timeout: "tomorrow".into(),
            ..Default::default()
        };
        let error = idle_timeout(&policy).unwrap_err().to_string();
        assert!(error.contains("idle-timeout"), "{error}");
        assert!(error.contains("s/m/h"), "{error}");
    }

    #[test]
    fn recycle_min_validation_names_machine_key_and_units() {
        for raw in ["lots", "2X"] {
            let policy = serde_json::from_value(serde_json::json!({"recycle-min": raw})).unwrap();
            let result = validate_policy(&policy);
            assert!(result.is_err(), "invalid recycle-min must reject policy");
            let error = result.unwrap_err().to_string();
            assert!(error.contains("lsp.recycle-min"), "{error}");
            assert_eq!(
                error.matches("B/KB/KiB/MB/MiB/GB/GiB").count(),
                1,
                "{error}"
            );
        }
    }

    #[test]
    fn server_arms_refuse_unread_settings() {
        for (kind, options, expected) in [
            (
                "ty",
                serde_json::json!({"ty":{}}),
                Some(
                    "language server python: init-options key ty is not read by ty; use one of: logLevel, logFile, untrustedWorkspace, diagnosticMode, experimental, showSyntaxErrors, configuration, configurationFile, disableLanguageServices, inlayHints, completions, pythonExtension",
                ),
            ),
            (
                "ty",
                serde_json::json!({"python":{}}),
                Some(
                    "language server python: init-options key python is not read by ty; use one of: logLevel, logFile, untrustedWorkspace, diagnosticMode, experimental, showSyntaxErrors, configuration, configurationFile, disableLanguageServices, inlayHints, completions, pythonExtension",
                ),
            ),
            (
                "ty",
                serde_json::json!({"logLevel":"info","logFile":"ty.log","untrustedWorkspace":true,"diagnosticMode":"openFilesOnly","experimental":{},"showSyntaxErrors":true,"configuration":{},"configurationFile":"ty.toml","disableLanguageServices":false,"inlayHints":{},"completions":{},"pythonExtension":{}}),
                None,
            ),
            (
                "pyright",
                serde_json::json!({"analysis":{}}),
                Some(
                    "language server python: init-options key analysis is not read by pyright; use one of: python, pyright",
                ),
            ),
            (
                "ruff",
                serde_json::json!({"lineLength":100}),
                Some(
                    "language server python: init-options key lineLength is not read by ruff; use one of: settings, globalSettings",
                ),
            ),
            (
                "basedpyright",
                serde_json::json!({"analysis":{}}),
                Some(
                    "language server python: init-options key analysis is not read by basedpyright; use one of: python, basedpyright, pyright",
                ),
            ),
            (
                "ruff",
                serde_json::json!({"settings":{"lineLength":100}}),
                None,
            ),
            (
                "basedpyright",
                serde_json::json!({"python":{},"basedpyright":{},"pyright":{}}),
                None,
            ),
            ("rust-analyzer", serde_json::json!({"anything":true}), None),
            ("generic", serde_json::json!({"anything":true}), None),
        ] {
            let config = serde_json::from_value(serde_json::json!({"kind":kind,"command":["stub"],"extensions":["py"],"root-markers":["pyproject.toml"],"init-options":options})).unwrap();
            let error = validate_options("python", &config)
                .err()
                .map(|e| e.to_string());
            match expected {
                Some(expected) => assert!(
                    error.as_deref().is_some_and(|e| e.contains(expected)),
                    "{error:?}"
                ),
                None => assert!(error.is_none(), "{error:?}"),
            }
        }
    }

    #[test]
    fn editor_check_on_save_requires_rust_analyzer() {
        for kind in [
            "ty",
            "pyright",
            "basedpyright",
            "ruff",
            "generic",
            "rust-analyzer",
        ] {
            let config = serde_json::from_value(serde_json::json!({"kind":kind,"command":["stub"],"extensions":["rs"],"root-markers":["Cargo.toml"],"editor-check-on-save":true})).unwrap();
            let error = validate_options("rust", &config)
                .err()
                .map(|e| e.to_string());
            if kind == "rust-analyzer" {
                assert!(error.is_none());
            } else {
                assert!(error.as_deref().is_some_and(|e| e.contains("language server rust: editor-check-on-save needs rust-analyzer; set kind = \"rust-analyzer\" or remove it")), "{kind}: {error:?}");
            }
        }
    }

    #[test]
    fn eviction_protects_busy_young_unready_and_own_servers_then_uses_lru() {
        let pid = std::process::id();
        let base: registry::Entry = serde_json::from_value(serde_json::json!({
            "root": "/victim", "server": "rust", "nonce": "n", "broker_pid": pid,
            "broker_start_token": crate::proc::process_start_token(pid).unwrap(),
            "server_pid": null, "server_start_token": null, "state": "ready",
            "started_at_ms": 0, "ready_at_ms": 100_000, "estimate_bytes": 100,
            "settings_hash": "s", "request_count": 1, "last_request_at_ms": 480_000,
            "peak_rss_kb": 0, "leases": []
        }))
        .unwrap();
        let mut entries = vec![base; 8];
        for (index, entry) in entries.iter_mut().enumerate() {
            entry.server = index.to_string();
        }
        entries[1].last_request_at_ms = Some(480_001);
        entries[2].ready_at_ms = Some(300_001);
        entries[3].ready_at_ms = None;
        entries[4].state = registry::State::Indexing;
        entries[5].root = "/self".into();
        entries[6].last_request_at_ms = Some(300_000);
        entries[7].broker_start_token = "dead".into();
        let candidates = eviction_candidates(entries, Path::new("/self"), "5", 600_000);
        assert_eq!(
            candidates
                .iter()
                .map(|entry| entry.server.as_str())
                .collect::<Vec<_>>(),
            ["6", "0"]
        );
    }

    #[test]
    fn warm_start_charges_other_starting_servers_their_remaining_growth() {
        let pid = std::process::id();
        let other: registry::Entry = serde_json::from_value(serde_json::json!({
            "root": "/other", "server": "rust", "nonce": "n", "broker_pid": pid,
            "broker_start_token": crate::proc::process_start_token(pid).unwrap(),
            "server_pid": null, "server_start_token": null, "state": "starting",
            "started_at_ms": 0, "ready_at_ms": null, "estimate_bytes": 1000,
            "settings_hash": "s", "request_count": 0, "last_request_at_ms": null,
            "peak_rss_kb": 0, "leases": []
        }))
        .unwrap();
        let verdict = |entries: &[registry::Entry], rss_bytes: u64| {
            let shortfall = Shortfall {
                root: "/new".into(),
                server: "rust".into(),
                estimate_bytes: 1000,
                available_bytes: 1500,
                swap_free_bytes: 0,
                reserve_bytes: 0,
                holders: vec![Holder {
                    root: "/other".into(),
                    server: "rust".into(),
                    rss_bytes,
                }],
            };
            warm_verdict(&shortfall, entries).unwrap()
        };
        let fits =
            |entries: &[registry::Entry], rss_bytes: u64| verdict(entries, rss_bytes).is_none();
        assert!(fits(&[], 0), "no other server: start");
        let deferred = verdict(std::slice::from_ref(&other), 0).expect("a fresh start: defer");
        assert_eq!(deferred["cause"], "memory");
        assert_eq!(deferred["pending_bytes"], 1000);
        let mut indexing = other.clone();
        indexing.state = registry::State::Indexing;
        let deferred = verdict(&[indexing.clone()], 400).expect("indexing short of its estimate");
        assert_eq!(deferred["pending_bytes"], 600);
        assert!(fits(&[indexing], 1000), "indexing at its estimate");
        assert!(
            fits(std::slice::from_ref(&other), 1000),
            "starting at its estimate"
        );
        let mut ready = other.clone();
        ready.state = registry::State::Ready;
        assert!(fits(&[ready], 0), "ready servers are not counted");
        let mut dead = other.clone();
        dead.broker_start_token = "dead".into();
        assert!(fits(&[dead], 0), "a dead broker is not counted");
        let mut own = other;
        own.root = "/new".into();
        assert!(fits(&[own], 0), "its own key is not counted");
    }

    #[test]
    fn missing_publication_refuses_optional_but_errors_required_with_fix() {
        let mut result = Admitted::default();
        let root = tempfile::tempdir().unwrap();
        let path = root.path().join("entry.json");
        assert!(
            await_startup(
                root.path(),
                "rust",
                LspPolicy::Optional,
                &path,
                Duration::ZERO,
                &mut result,
            )
            .unwrap()
            .is_none()
        );
        assert_eq!(result.startup_refused.len(), 1);
        assert!(result.startup_refused[0].contains("language server rust did not start within 5s"));
        let dead = serde_json::json!({
            "root": root.path(), "server": "rust", "nonce": "n", "broker_pid": std::process::id(),
            "broker_start_token": "reused-pid", "server_pid": null, "server_start_token": null,
            "state": "ready", "started_at_ms": 0, "ready_at_ms": 0, "estimate_bytes": 100,
            "settings_hash": "s", "request_count": 0, "last_request_at_ms": null,
            "peak_rss_kb": 0, "leases": []
        });
        std::fs::write(&path, serde_json::to_vec(&dead).unwrap()).unwrap();
        let mut stale_result = Admitted::default();
        assert!(
            await_startup(
                root.path(),
                "rust",
                LspPolicy::Optional,
                &path,
                Duration::ZERO,
                &mut stale_result
            )
            .unwrap()
            .is_none(),
            "a dead publication is not a successful startup"
        );
        let dead: registry::Entry = serde_json::from_value(dead).unwrap();
        assert!(
            running_holders(&[dead]).is_empty(),
            "a lost row must not report a stale server as a memory holder"
        );
        let error = await_startup(
            root.path(),
            "rust",
            LspPolicy::Required,
            &path,
            Duration::ZERO,
            &mut result,
        )
        .unwrap_err()
        .to_string();
        assert!(error.contains("check the server command"));
        assert!(error.contains("[lsp.servers.rust]"));
        assert_eq!(result.startup_refused.len(), 1);
        assert!(
            crate::diag::lsp::recent()
                .iter()
                .any(|record| record.root == root.path()
                    && record.event == "refused"
                    && record.details["reason"] == result.startup_refused[0])
        );
    }

    #[test]
    fn required_queue_admits_only_the_oldest_when_memory_frees_and_times_out_with_holders() {
        let limit = Duration::from_secs(20);
        for position in [1, 2] {
            assert_eq!(
                required_decision(false, position, Duration::ZERO, limit),
                RequiredDecision::Wait
            );
        }
        assert_eq!(
            required_decision(true, 1, Duration::from_secs(5), limit),
            RequiredDecision::Admit
        );
        assert_eq!(
            required_decision(true, 2, Duration::from_secs(5), limit),
            RequiredDecision::Wait
        );
        assert_eq!(
            required_decision(true, 1, limit, limit),
            RequiredDecision::Timeout
        );
        let shortfall = Shortfall {
            root: "/new".into(),
            server: "rust".into(),
            estimate_bytes: 8000,
            available_bytes: 5000,
            swap_free_bytes: 0,
            reserve_bytes: 1000,
            holders: vec![Holder {
                root: "/held".into(),
                server: "rust".into(),
                rss_bytes: 6000,
            }],
        };
        assert_eq!(
            LspErr::QueueTimeout(Box::new(QueueTimeout {
                wait_timeout: "20s".into(),
                shortfall: shortfall.clone(),
            }))
            .to_string(),
            "language server rust is required but memory stayed short for 20s: needs 8 KB, 4 KB free (5 KB available, 1 KB reserved), held by /held rust (6 KB); stop one with rimz lsp stop, or lower [lsp] reserve-percent"
        );
        let record = serde_json::to_value(&shortfall).unwrap();
        assert_eq!(record["available_bytes"], 5000);
        assert_eq!(record["reserve_bytes"], 1000);
        assert_eq!(record["swap_free_bytes"], 0);
        assert_eq!(record.as_object().unwrap().len(), 7);
    }

    #[test]
    fn memory_admission_preserves_reserve_and_rejects_overflow() {
        for (available, swap, estimate, reserve, expected) in [
            (40, 0, 20, 20, true),
            (39, 0, 20, 20, false),
            (1, 0, 20, 0, false),
            (1, 0, 2, 0, false),
            (u64::MAX, 0, u64::MAX, 1, false),
            (10, 30, 20, 20, true),
            (10, 29, 20, 20, false),
            (u64::MAX, 1, 1, 0, true),
        ] {
            assert_eq!(
                Headroom {
                    available_bytes: available,
                    swap_free_bytes: swap,
                    reserve_bytes: reserve
                }
                .fits(estimate),
                expected
            );
            assert_eq!(
                Shortfall {
                    root: "/new".into(),
                    server: "rust".into(),
                    available_bytes: available,
                    swap_free_bytes: swap,
                    estimate_bytes: estimate,
                    reserve_bytes: reserve,
                    holders: vec![Holder {
                        root: "/held".into(),
                        server: "rust".into(),
                        rss_bytes: 6000,
                    }],
                }
                .fits(),
                expected
            );
        }
    }

    #[test]
    fn headroom_fragment_uses_admission_free_and_omits_zero_swap() {
        for (available, swap, reserve, free, fragment) in [
            (
                5000,
                50_000,
                1000,
                54_000,
                "54 KB free (5 KB available + 50 KB swap, 1 KB reserved)",
            ),
            (
                5000,
                0,
                1000,
                4000,
                "4 KB free (5 KB available, 1 KB reserved)",
            ),
            (5000, 0, 6000, 0, "0 B free (5 KB available, 6 KB reserved)"),
        ] {
            let headroom = Headroom {
                available_bytes: available,
                swap_free_bytes: swap,
                reserve_bytes: reserve,
            };
            assert_eq!(headroom.to_string(), fragment);
            assert_eq!(headroom.free_bytes(), free);
        }
    }

    #[test]
    fn refusal_without_swap_field_deserializes_with_zero_swap() {
        let shortfall: Shortfall = serde_json::from_value(serde_json::json!({
            "root": "/new", "server": "rust", "estimate_bytes": 8, "available_bytes": 3,
            "reserve_bytes": 1, "holders": []
        }))
        .unwrap();
        assert_eq!(shortfall.swap_free_bytes, 0);
    }

    #[test]
    fn queue_timeout_free_figure_counts_swap_beyond_the_reserve() {
        let shortfall = Shortfall {
            root: "/new".into(),
            server: "rust".into(),
            estimate_bytes: 90_000,
            available_bytes: 5000,
            swap_free_bytes: 50_000,
            reserve_bytes: 1000,
            holders: vec![],
        };
        assert_eq!(shortfall.free_bytes(), 54_000);
        assert!(
            LspErr::QueueTimeout(Box::new(QueueTimeout {
                wait_timeout: "20s".into(),
                shortfall,
            }))
            .to_string()
            .contains("needs 90 KB, 54 KB free (5 KB available + 50 KB swap, 1 KB reserved)")
        );
    }

    #[test]
    fn policy_reserve_uses_percentage_or_minimum_and_rejects_invalid_size() {
        let mut policy = crate::config::LspConfig {
            reserve_percent: 10,
            reserve_min: "8".into(),
            ..Default::default()
        };
        assert_eq!(reserve_bytes(&policy, 100).unwrap(), 10);
        policy.reserve_min = "20".into();
        assert_eq!(reserve_bytes(&policy, 100).unwrap(), 20);
        policy.reserve_min = "invalid".into();
        assert!(reserve_bytes(&policy, 100).is_err());
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn queue_paths_keeps_fresh_foreign_ticket_and_expires_old_foreign_ticket() {
        let dir = tempfile::tempdir().unwrap();
        let current_ns = crate::proc::pid_namespace_id().unwrap();
        let foreign_token = format!("ns:{current_ns}9:42");
        let now_ms: u64 = 2_000_000_000_000;
        let fresh_ms = now_ms - (FOREIGN_QUEUE_MAX_AGE_MS - 1_000);
        let expired_ms = now_ms - FOREIGN_QUEUE_MAX_AGE_MS;

        let fresh_path = dir
            .path()
            .join(format!("{fresh_ms:020}-{}", uuid::Uuid::now_v7()));
        let expired_path = dir
            .path()
            .join(format!("{expired_ms:020}-{}", uuid::Uuid::now_v7()));
        let dead_path = dir
            .path()
            .join(format!("{now_ms:020}-{}", uuid::Uuid::now_v7()));

        for (path, token) in [
            (&fresh_path, foreign_token.as_str()),
            (&expired_path, foreign_token.as_str()),
            (&dead_path, "dead-token"),
        ] {
            std::fs::write(
                path,
                serde_json::to_vec(&QueueRecord {
                    need_bytes: 1024,
                    pid: 999_999,
                    start_token: token.to_owned(),
                })
                .unwrap(),
            )
            .unwrap();
        }

        let kept = queue_paths_at_ms(dir.path(), now_ms).unwrap();
        assert_eq!(kept, vec![fresh_path.clone()]);
        assert!(fresh_path.exists());
        assert!(!expired_path.exists());
        assert!(!dead_path.exists());
    }
}
