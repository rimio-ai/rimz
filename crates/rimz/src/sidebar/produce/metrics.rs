//! Per-pane process resource metrics on the sampling cadence's own clock: the
//! two-sample pane-tree CPU/IO rates, the persisted pane→root-pid bindings with
//! their starttime pid-reuse guard, and the Zellij pid backfill walk.

use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};

use crate::disk::atomic;
use crate::ids::PaneId;
use crate::mux::zellij::ZellijPaneResolver;
use crate::mux::{MuxBackend, ZellijBackend};
use crate::pane::SIDEBAR_CHROME_TITLE;
use crate::sidebar::frame::{PaneFrame, PaneMetrics, PaneState};
use crate::sidebar::timing::{
    METRICS_BACKGROUND_SAMPLE_TTL, METRICS_FOCUSED_SAMPLE_TTL, PROCESS_D_STATE_STUCK_AFTER,
};
use crate::store::snapshot::ProcessState;
use crate::utils::time::unix_now_ms;

const METRICS_SAMPLE_VERSION: u8 = 3;

/// Per-pane CPU and IO tick counters sampled by the producer on the previous
/// tick, plus the pane's root-pid binding. Two consecutive readings plus the
/// elapsed wall time give rates; the binding lets the next tick restore a
/// Zellij pane's root pid for one guarded stat read instead of the full
/// process-table walk that re-deriving it costs.
#[derive(serde::Serialize, serde::Deserialize, Clone, Default)]
struct MetricsSampleEntry {
    /// Cache shape for sampled counters and process-state tenure. Older shapes
    /// cannot seed every current rate and stall baseline, so version mismatches
    /// force one warmup sample while still allowing guarded root-pid restore.
    #[serde(default)]
    sample_version: u8,
    /// The sampled pane root pid. `0` records an unbound sample
    /// attempt, so pidless panes that cannot be matched still respect the
    /// hot/idle retry cadence.
    stats_pid: u32,
    /// Aggregated pane-tree CPU ticks at sample time. Each live process
    /// contributes self CPU plus waited-child CPU.
    cpu_ticks: u64,
    /// Aggregated pane-tree rchar + wchar bytes at sample time.
    io_bytes: u64,
    /// Whether `io_bytes` came from a complete tree I/O sample. A missing
    /// process I/O read keeps the display hidden and cannot seed the next rate
    /// calculation from zero.
    #[serde(default)]
    io_bytes_valid: bool,
    /// Unix milliseconds when this sample was taken.
    sampled_at_ms: u64,
    /// The pane's root pid (tmux semantics: the direct child of the mux
    /// server), recorded so the next tick restores the binding instead of
    /// re-matching the pane against the whole process table.
    #[serde(default)]
    pane_pid: Option<u32>,
    /// `starttime` ticks (stat field 22) of the root pid at record time — the
    /// exact pid-reuse guard: a recycled pid carries a different start time,
    /// so a stale binding can never latch onto a stranger's process.
    #[serde(default)]
    root_start_ticks: Option<u64>,
    /// The pane's foreground command at sample time — the re-tenancy guard for
    /// the within-TTL carry. A changed command means the values below belong to
    /// the prior tenant (on tmux the root pid is the shell and survives every
    /// foreground change, so pid identity alone cannot tell), and the carry
    /// skips rather than mislabel the fresh process for a sample window.
    #[serde(default)]
    command: Option<String>,
    /// Last computed display values, persisted so a within-TTL produce copies
    /// them onto the matching pane instead of re-reading process metrics.
    /// `cpu_pct` / `io_bps` are `None` on an entry's first sample (no prior
    /// reading to rate); `rss_kb` is the last stat read.
    #[serde(default)]
    cpu_pct: Option<u16>,
    #[serde(default)]
    io_bps: Option<u64>,
    #[serde(default)]
    rss_kb: Option<u64>,
    /// Last stat-readable process states in the tree, keyed by pid and
    /// starttime so repeated `D` detection never aliases a reused pid.
    #[serde(default)]
    state_samples: Vec<ProcessStateSample>,
    /// Last stuck verdict, carried across fresh windows without re-reading
    /// process metrics.
    #[serde(default)]
    process_state: Option<ProcessState>,
}

#[derive(serde::Serialize, serde::Deserialize, Clone, Copy, Debug, PartialEq, Eq)]
struct ProcessStateSample {
    pid: u32,
    start_ticks: u64,
    state: char,
    #[serde(default)]
    cpu_ticks: u64,
    #[serde(default)]
    io_bytes: Option<u64>,
    /// First sample time in the current no-progress `D` run. Progress resets
    /// the clock even while the process remains in `D`.
    #[serde(default)]
    d_stalled_since_ms: Option<u64>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
struct PaneTreeSample {
    direct_children: Vec<u32>,
    cpu_ticks: u64,
    io_bytes: Option<u64>,
    rss_kb: u64,
    root_start_ticks: u64,
    state_samples: Vec<ProcessStateSample>,
}

#[derive(serde::Serialize, serde::Deserialize, Default)]
pub(super) struct MetricsSampleCache {
    /// Unix ms of the last process sample written by this cache shape. The
    /// per-pane entry stamps own the cadence gate; this top-level stamp stays
    /// as a cheap diagnostic and a stable field for older cache readers.
    #[serde(default)]
    sampled_at_ms: u64,
    entries: HashMap<String, MetricsSampleEntry>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) struct PaneRootBinding {
    pub(super) pid: u32,
    pub(super) start_ticks: u64,
}

pub(super) fn read_metrics_sample_cache(path: &Path) -> MetricsSampleCache {
    let Ok(bytes) = std::fs::read(path) else {
        return MetricsSampleCache::default();
    };
    serde_json::from_slice(&bytes).unwrap_or_default()
}

pub(super) fn write_metrics_sample_cache(
    runtime: &crate::RuntimePaths,
    history: &MetricsSampleCache,
) {
    if let Err(err) =
        atomic::write_temp_then_rename_cache(&runtime.lane_path("metrics-sample.json"), history)
    {
        tracing::warn!(error = %err, "metrics sample cache write failed");
    }
}

/// The cached pane-root bindings the pane producer can use as a pid-reuse
/// guard when the mux source drops a pane. Entries without a root pid or
/// recorded start ticks are omitted rather than guessed.
pub(super) fn pane_root_bindings(history: &MetricsSampleCache) -> HashMap<PaneId, PaneRootBinding> {
    history
        .entries
        .iter()
        .filter_map(|(pane_id, entry)| {
            let pane_id = PaneId::parse(pane_id).ok()?;
            Some((
                pane_id,
                PaneRootBinding {
                    pid: entry.pane_pid?,
                    start_ticks: entry.root_start_ticks?,
                },
            ))
        })
        .collect()
}

/// Whether any pane in `frame` needs a fresh process sample. Used by the pane
/// cache fast path so metrics can refresh from a topology-fresh frame without
/// paying another mux roster read.
pub(super) fn pane_metrics_due(
    frame: &PaneFrame,
    prior: &MetricsSampleCache,
    hibernated: &HashSet<PaneId>,
    skipped: &HashSet<PaneId>,
) -> bool {
    let now_ms = unix_now_ms();
    let viewed: HashSet<&PaneId> = frame.viewed_panes.iter().collect();
    frame.pane_states().any(|pane| {
        pane_sampleable(pane)
            && !skipped.contains(&pane.pane_id)
            && (hibernated.contains(&pane.pane_id)
                || metric_entry_due(
                    prior.entries.get(&pane.pane_id.to_string()),
                    &pane.current.command,
                    now_ms,
                    viewed.contains(&pane.pane_id),
                ))
    })
}

/// Retain each agent pane's root binding and enrich process rows with tree metrics, on the
/// sampling cadence's own clock: viewed panes sample on
/// [`METRICS_FOCUSED_SAMPLE_TTL`], background panes on
/// [`METRICS_BACKGROUND_SAMPLE_TTL`]. Verified hibernated panes share the caller's
/// repair check: skipped panes retain their samples; due panes sample regardless
/// of sample age. Fresh entries carry their stored display values and the
/// pane→root-pid binding the process-row name anchors on with zero process IO. Due process
/// rows read counters to compute two-sample rates (CPU%, IO bytes/s) and
/// write a fresh stamped sample for the next window. Platforms without a
/// process backend leave every pane's metric fields as `None`.
///
/// A bound agent pane costs one root stat and no child or IO reads; its display
/// does not consume tree metrics. Process rows still sample their full trees.
/// Zellij root pids restore from guarded bindings ([`restore_cached_bindings`]);
/// the production's process-read memo shares that guard's stat with sampling.
/// Descendants use a child map already paid for, or direct-child queries (one
/// children file for a single-threaded process, a task scan otherwise). A full
/// process-table walk is needed only when a due pane's binding is unknown.
pub(super) fn enrich_pane_metrics(
    frame: &mut PaneFrame,
    session_name: &str,
    prior: &mut MetricsSampleCache,
    hibernated: &HashSet<PaneId>,
    skipped: &HashSet<PaneId>,
    agent_panes: &HashSet<PaneId>,
) -> bool {
    let now_ms = unix_now_ms();
    let viewed: HashSet<PaneId> = frame.viewed_panes.iter().cloned().collect();

    let mut due = HashSet::new();
    for pane in frame.pane_states_mut() {
        let pane_key = pane.pane_id.to_string();
        let prior_entry = prior.entries.get(&pane_key);
        if !pane_sampleable(pane) {
            continue;
        }
        if !skipped.contains(&pane.pane_id)
            && (hibernated.contains(&pane.pane_id)
                || metric_entry_due(
                    prior_entry,
                    &pane.current.command,
                    now_ms,
                    viewed.contains(&pane.pane_id),
                ))
        {
            due.insert(pane_key);
        } else if let Some(entry) = prior_entry {
            apply_cached_entry(pane, entry);
        }
    }

    if due.is_empty() {
        return false;
    }

    // Published backend pids are authoritative. Restore each due pidless pane's root pid from the
    // prior tick's starttime-guarded binding before falling back to the process-table walk.
    let needs_walk = restore_cached_bindings(frame, prior, &due, &|pid| {
        crate::proc::stat_metrics(pid).map(|stat| stat.start_ticks)
    });

    // The walk's ppid→children map also serves the shell→tree descent;
    // a walk-free tick asks the process backend for direct children instead.
    let mut children: HashMap<u32, Vec<u32>> = HashMap::new();
    if needs_walk {
        children = backfill_zellij_pane_pids_from_proc(frame, session_name);
    }

    let clk_tck = crate::proc::clk_tck() as f64;
    let mut new_entries: HashMap<String, MetricsSampleEntry> = HashMap::new();

    for pane in frame.pane_states_mut() {
        let pane_key = pane.pane_id.to_string();
        if !due.contains(&pane_key) {
            if let Some(entry) = prior.entries.get(&pane_key) {
                new_entries.insert(pane_key, entry.clone());
            }
            continue;
        }
        let entry = if agent_panes.contains(&pane.pane_id) {
            sample_agent_root(pane, now_ms)
        } else {
            sample_due_pane(
                pane, prior, &pane_key, &children, needs_walk, clk_tck, now_ms,
            )
        };
        new_entries.insert(pane_key, entry);
    }

    // Every due key names a frame pane, so a non-empty `due` always sampled
    // at least one entry: stamp the cache and report the change.
    *prior = MetricsSampleCache {
        sampled_at_ms: now_ms,
        entries: new_entries,
    };
    true
}

fn sample_agent_root(pane: &mut PaneState, now_ms: u64) -> MetricsSampleEntry {
    pane.metrics = PaneMetrics::default();
    let mut entry = unbound_entry(pane.current.command.clone(), now_ms);
    if let Some(pid) = pane.current.pid {
        entry.stats_pid = pid;
        entry.pane_pid = Some(pid);
        entry.root_start_ticks = crate::proc::stat_metrics(pid).map(|stat| stat.start_ticks);
    }
    entry
}

fn sample_due_pane(
    pane: &mut PaneState,
    prior: &MetricsSampleCache,
    pane_key: &str,
    children: &HashMap<u32, Vec<u32>>,
    needs_walk: bool,
    clk_tck: f64,
    now_ms: u64,
) -> MetricsSampleEntry {
    pane.metrics = PaneMetrics::default();
    let Some(shell_pid) = pane.current.pid else {
        return unbound_entry(pane.current.command.clone(), now_ms);
    };
    let Some(mut sample) = sample_pane_tree(
        shell_pid,
        children,
        needs_walk,
        &crate::proc::stat_metrics,
        &crate::proc::io_bytes,
        &crate::proc::children,
    ) else {
        return MetricsSampleEntry {
            sample_version: METRICS_SAMPLE_VERSION,
            stats_pid: shell_pid,
            sampled_at_ms: now_ms,
            pane_pid: Some(shell_pid),
            command: pane.current.command.clone(),
            ..MetricsSampleEntry::default()
        };
    };
    pane.children = sample.direct_children.clone();
    let (cpu_pct, io_bps) =
        rate_metrics(prior.entries.get(pane_key), pane, &sample, clk_tck, now_ms);
    let prior_entry = prior
        .entries
        .get(pane_key)
        .filter(|entry| entry_matches_tenant(entry, pane, sample.root_start_ticks));
    let prior_states = prior_entry
        .map(|entry| entry.state_samples.as_slice())
        .unwrap_or_default();
    let process_state = process_state_from_tree(
        &mut sample.state_samples,
        prior_states,
        prior_entry.map(|entry| entry.sampled_at_ms),
        now_ms,
    );
    if display_metrics_ready(cpu_pct, io_bps, Some(sample.rss_kb)) {
        pane.metrics.rss_kb = Some(sample.rss_kb);
        pane.metrics.cpu_pct = cpu_pct;
        pane.metrics.io_bps = io_bps;
    }
    pane.metrics.process_state = process_state;

    MetricsSampleEntry {
        sample_version: METRICS_SAMPLE_VERSION,
        stats_pid: shell_pid,
        cpu_ticks: sample.cpu_ticks,
        io_bytes: sample.io_bytes.unwrap_or(0),
        io_bytes_valid: sample.io_bytes.is_some(),
        sampled_at_ms: now_ms,
        pane_pid: Some(shell_pid),
        root_start_ticks: Some(sample.root_start_ticks),
        command: pane.current.command.clone(),
        cpu_pct: pane.metrics.cpu_pct,
        io_bps: pane.metrics.io_bps,
        rss_kb: pane.metrics.rss_kb,
        state_samples: sample.state_samples,
        process_state,
    }
}

fn sample_pane_tree(
    root_pid: u32,
    children: &HashMap<u32, Vec<u32>>,
    needs_walk: bool,
    stat_metrics: &dyn Fn(u32) -> Option<crate::proc::StatMetrics>,
    io_bytes: &dyn Fn(u32) -> Option<u64>,
    proc_children: &dyn Fn(u32) -> Vec<u32>,
) -> Option<PaneTreeSample> {
    let root_stat = stat_metrics(root_pid)?;
    let root_children = direct_children(root_pid, children, needs_walk, proc_children);
    let mut sample = PaneTreeSample {
        direct_children: root_children.clone(),
        cpu_ticks: 0,
        io_bytes: Some(0),
        rss_kb: 0,
        root_start_ticks: root_stat.start_ticks,
        state_samples: Vec::new(),
    };
    add_process_to_sample(root_pid, root_stat, io_bytes, &mut sample);

    let mut seen = HashSet::from([root_pid]);
    let mut stack = root_children;
    while let Some(pid) = stack.pop() {
        if !seen.insert(pid) {
            continue;
        }
        let Some(stat) = stat_metrics(pid) else {
            continue;
        };
        add_process_to_sample(pid, stat, io_bytes, &mut sample);
        stack.extend(direct_children(pid, children, needs_walk, proc_children));
    }
    Some(sample)
}

fn direct_children(
    pid: u32,
    children: &HashMap<u32, Vec<u32>>,
    needs_walk: bool,
    proc_children: &dyn Fn(u32) -> Vec<u32>,
) -> Vec<u32> {
    match children.get(&pid) {
        Some(kids) => kids.clone(),
        None if !needs_walk => proc_children(pid),
        None => Vec::new(),
    }
}

fn add_process_to_sample(
    pid: u32,
    stat: crate::proc::StatMetrics,
    io_bytes: &dyn Fn(u32) -> Option<u64>,
    sample: &mut PaneTreeSample,
) {
    sample.cpu_ticks = sample
        .cpu_ticks
        .saturating_add(stat.cpu_ticks)
        .saturating_add(stat.child_cpu_ticks);
    sample.rss_kb = sample.rss_kb.saturating_add(stat.rss_kb);
    let process_io_bytes = io_bytes(pid);
    sample.io_bytes = match (sample.io_bytes, process_io_bytes) {
        (Some(total), Some(bytes)) => Some(total.saturating_add(bytes)),
        _ => None,
    };
    sample.state_samples.push(ProcessStateSample {
        pid,
        start_ticks: stat.start_ticks,
        state: stat.state,
        cpu_ticks: stat.cpu_ticks,
        io_bytes: process_io_bytes,
        d_stalled_since_ms: None,
    });
}

/// A repeated zombie is stuck. Uninterruptible sleep becomes stuck only after
/// one same-tenant process remains there without CPU or I/O progress for the
/// full stall window; ordinary large-file copies and link steps can spend
/// several samples in `D` while one blocking syscall completes.
fn process_state_from_tree(
    current: &mut [ProcessStateSample],
    prior: &[ProcessStateSample],
    prior_sampled_at_ms: Option<u64>,
    now_ms: u64,
) -> Option<ProcessState> {
    let prior_abnormal: HashMap<(u32, u64), &ProcessStateSample> = prior
        .iter()
        .filter(|sample| matches!(sample.state, 'Z' | 'D'))
        .map(|sample| ((sample.pid, sample.start_ticks), sample))
        .collect();
    let mut stuck = false;
    for sample in current {
        let prior = prior_abnormal
            .get(&(sample.pid, sample.start_ticks))
            .copied();
        let sample_stuck = match (sample.state, prior) {
            ('Z', Some(prior)) => prior.state == 'Z',
            ('D', Some(prior)) if prior.state == 'D' => {
                let cpu_progress = sample.cpu_ticks > prior.cpu_ticks;
                let io_progress = matches!(
                    (sample.io_bytes, prior.io_bytes),
                    (Some(current), Some(prior)) if current > prior
                );
                if cpu_progress || io_progress {
                    sample.d_stalled_since_ms = Some(now_ms);
                    false
                } else {
                    let stalled_since_ms = prior
                        .d_stalled_since_ms
                        .or(prior_sampled_at_ms)
                        .unwrap_or(now_ms);
                    sample.d_stalled_since_ms = Some(stalled_since_ms);
                    now_ms.saturating_sub(stalled_since_ms)
                        >= PROCESS_D_STATE_STUCK_AFTER.as_millis() as u64
                }
            }
            ('D', _) => {
                sample.d_stalled_since_ms = Some(now_ms);
                false
            }
            _ => false,
        };
        stuck |= sample_stuck;
    }
    stuck.then_some(ProcessState::Stuck)
}

/// Whether a cached sample belongs to the pane tenant being sampled now.
/// tmux keeps the shell pid stable while foreground commands come and go, so
/// command identity is part of the guard alongside the pid and its starttime.
fn entry_matches_tenant(
    entry: &MetricsSampleEntry,
    pane: &PaneState,
    root_start_ticks: u64,
) -> bool {
    entry.sample_version == METRICS_SAMPLE_VERSION
        && entry.command == pane.current.command
        && entry.pane_pid == pane.current.pid
        && entry.root_start_ticks == Some(root_start_ticks)
}

fn rate_metrics(
    prior_entry: Option<&MetricsSampleEntry>,
    pane: &PaneState,
    sample: &PaneTreeSample,
    clk_tck: f64,
    now_ms: u64,
) -> (Option<u16>, Option<u64>) {
    let Some(prior_entry) = prior_entry else {
        return (None, None);
    };
    if !entry_matches_tenant(prior_entry, pane, sample.root_start_ticks) {
        return (None, None);
    }
    let elapsed_ms = now_ms.saturating_sub(prior_entry.sampled_at_ms);
    let elapsed_secs = elapsed_ms as f64 / 1_000.0;
    if elapsed_secs < 0.1 {
        return (None, None);
    }
    let delta = sample.cpu_ticks.saturating_sub(prior_entry.cpu_ticks);
    let pct = (delta as f64 / elapsed_secs / clk_tck * 100.0).round();
    let cpu_pct = Some(pct.clamp(0.0, u16::MAX as f64) as u16);
    let io_bps = if prior_entry.io_bytes_valid {
        sample.io_bytes.map(|bytes| {
            let delta = bytes.saturating_sub(prior_entry.io_bytes);
            (delta as f64 / elapsed_secs) as u64
        })
    } else {
        None
    };
    (cpu_pct, io_bps)
}

/// The entry recorded for a due pidless pane the walk could not match: no
/// binding and no counters (`stats_pid` 0), just the sample-time command and
/// stamp, so the retry rides the hot/idle cadence instead of re-walking the
/// process table every produce.
fn unbound_entry(command: Option<String>, sampled_at_ms: u64) -> MetricsSampleEntry {
    MetricsSampleEntry {
        sample_version: METRICS_SAMPLE_VERSION,
        sampled_at_ms,
        command,
        ..MetricsSampleEntry::default()
    }
}

/// Whether the metrics cadence tracks this pane at all: the sidebar's own
/// chrome stays out (both backends name it through the shared chrome
/// predicate), and a pane with neither command nor pid offers nothing to
/// sample or match.
fn pane_sampleable(pane: &PaneState) -> bool {
    match pane.current.command.as_deref() {
        Some(command) => !crate::pane::command_is_sidebar_chrome(command),
        None => pane.current.pid.is_some(),
    }
}

/// Whether a pane needs a fresh process sample this produce: immediately when
/// it has no entry or its foreground command changed (the warmup sample for a
/// new tenant), otherwise on the viewed or background cadence.
/// Saturating, so a clock that ran backwards reads fresh rather than
/// re-sampling every tick.
fn metric_entry_due(
    entry: Option<&MetricsSampleEntry>,
    command: &Option<String>,
    now_ms: u64,
    is_viewed: bool,
) -> bool {
    let Some(entry) = entry else {
        return true;
    };
    if entry.sample_version != METRICS_SAMPLE_VERSION {
        return true;
    }
    if entry.command != *command {
        return true;
    }
    let ttl = if is_viewed {
        METRICS_FOCUSED_SAMPLE_TTL
    } else {
        METRICS_BACKGROUND_SAMPLE_TTL
    };
    now_ms.saturating_sub(entry.sampled_at_ms) > ttl.as_millis() as u64
}

/// The all-or-nothing display gate: CPU, memory, and IO reach the pane
/// together or not at all, so the rendered cluster reads whole from its first
/// appearance (rates need a second same-tenant sample; RSS alone never shows).
fn display_metrics_ready(cpu_pct: Option<u16>, io_bps: Option<u64>, rss_kb: Option<u64>) -> bool {
    cpu_pct.is_some() && io_bps.is_some() && rss_kb.is_some()
}

/// Carry a fresh entry's stored values onto its pane: the root-pid binding,
/// the display figures (complete sets only), and the stuck verdict — the
/// zero-process-IO arm of the cadence.
fn apply_cached_entry(pane: &mut PaneState, entry: &MetricsSampleEntry) {
    // The root-pid binding rides with the values: the reducer anchors an active
    // process row's name on the root's comm, so a pidless (Zellij) pane left
    // unbound here would flip its label between shell and program across windows.
    if pane.current.pid.is_none() {
        pane.current.pid = entry.pane_pid;
    }
    pane.metrics = PaneMetrics::default();
    if display_metrics_ready(entry.cpu_pct, entry.io_bps, entry.rss_kb) {
        pane.metrics.cpu_pct = entry.cpu_pct;
        pane.metrics.io_bps = entry.io_bps;
        pane.metrics.rss_kb = entry.rss_kb;
    }
    pane.metrics.process_state = entry.process_state;
}

/// Restore the cached pane→root-pid bindings for pidless (Zellij) panes due a
/// fresh sample, and report whether any of them still needs the full process
/// table walk. A pane hits when its cached entry carries a binding and the
/// root pid is alive with the same `starttime` ticks (the pid-reuse guard) —
/// `read_start_ticks` is injected so the guard unit-tests over fixtures.
/// Panes outside `due` never trigger the walk: a fresh entry's binding already
/// rode [`apply_cached_entry`], and an unbound pane between samples retries on
/// its own cadence ([`unbound_entry`]) instead of dragging the walk onto every
/// produce. `due` holds only sampleable panes, so the panes the walk could
/// never bind — no command to match, the sidebar's own chrome — sit outside it
/// by construction ([`pane_sampleable`]). Steady state — stable panes with
/// live root pids — restores every binding and walks nothing.
fn restore_cached_bindings(
    frame: &mut PaneFrame,
    prior: &MetricsSampleCache,
    due: &HashSet<String>,
    read_start_ticks: &dyn Fn(u32) -> Option<u64>,
) -> bool {
    let mut needs_walk = false;
    for pane in frame.pane_states_mut() {
        if pane.current.pid.is_some() || !due.contains(&pane.pane_id.to_string()) {
            continue;
        }
        match prior
            .entries
            .get(&pane.pane_id.to_string())
            .and_then(|entry| cached_root_pid(entry, read_start_ticks))
        {
            Some(pid) => pane.current.pid = Some(pid),
            None => needs_walk = true,
        }
    }
    needs_walk
}

/// The still-valid root pid a cache entry binds, or `None` when the binding
/// must be re-derived through the table walk: no binding recorded (an old
/// cache shape), the pid is gone, or the pid was recycled (`starttime`
/// mismatch).
fn cached_root_pid(
    entry: &MetricsSampleEntry,
    read_start_ticks: &dyn Fn(u32) -> Option<u64>,
) -> Option<u32> {
    let pid = entry.pane_pid?;
    let recorded = entry.root_start_ticks?;
    (read_start_ticks(pid) == Some(recorded)).then_some(pid)
}

pub(super) fn backfill_zellij_pane_pids_from_proc(
    frame: &mut PaneFrame,
    session_name: &str,
) -> HashMap<u32, Vec<u32>> {
    let all_procs = crate::proc::list_processes();
    let mut children: HashMap<u32, Vec<u32>> = HashMap::new();
    for p in &all_procs {
        children.entry(p.ppid).or_default().push(p.pid);
    }
    let server_socket_name = (!frame.pane_states().all(|pane| pane.current.pid.is_some()))
        .then(|| ZellijBackend::default().server_socket_name(session_name))
        .flatten();
    backfill_zellij_pane_pids(
        frame,
        &all_procs,
        &children,
        session_name,
        server_socket_name.as_deref(),
        crate::proc::own_uid(),
        &|pid| crate::proc::cwd(pid),
    );
    children
}

/// Backfill `pane_pid` for panes whose backend reported none. Published Zellij
/// topology pids and tmux's `#{pane_pid}` are authoritative; this fallback
/// resolves pidless Zellij panes to the direct child of the session's
/// `zellij --server <socket>` process so both backends carry the same semantics.
///
/// Zellij reports a pane's *foreground* command as that process's `/proc`
/// cmdline (argv joined by spaces — the same form as
/// [`ProcInfo`](crate::proc::ProcInfo)`::cmdline`), so a pane matches the forest
/// process with that exact cmdline, then walks up to the direct server child.
/// The cwd narrow only breaks ties between same-cmdline candidates: a unique
/// match is taken as-is, since a foreground process may legitimately sit in
/// another directory than the pane reports (an agent that chdir'd into its
/// worktree). Pure over its inputs — the caller injects the process table, any
/// non-display server socket name, and the `/proc` cwd lookup — so the matcher
/// unit-tests over fixtures.
///
/// Abstention is the failure mode: a pane stays pidless (no stats beats a
/// stranger's stats) when its command matches nothing or stays ambiguous after
/// the narrow — e.g. two idle `zsh` panes in one cwd. An *active* pane's
/// foreground cmdline is almost always unique, so real work still reads.
/// Sidebar chrome panes are skipped outright: every sidebar shares one
/// cmdline, and they are excluded from rows anyway.
fn backfill_zellij_pane_pids(
    frame: &mut PaneFrame,
    procs: &[crate::proc::ProcInfo],
    children: &HashMap<u32, Vec<u32>>,
    session_name: &str,
    server_socket_name: Option<&str>,
    own_uid: Option<u32>,
    proc_cwd: &dyn Fn(u32) -> Option<PathBuf>,
) {
    // Nothing to backfill (tmux, or an empty room): skip the server scan.
    if frame.pane_states().all(|pane| pane.current.pid.is_some()) {
        return;
    }
    let Some(mut resolver) =
        ZellijPaneResolver::new(procs, children, session_name, server_socket_name, own_uid)
    else {
        return;
    };
    for root in frame.pane_states().filter_map(|pane| pane.current.pid) {
        resolver.claim(root);
    }
    for pane in frame.pane_states_mut() {
        if pane.current.pid.is_some() {
            continue;
        }
        let Some(command) = pane.current.command.as_deref() else {
            continue;
        };
        if command == SIDEBAR_CHROME_TITLE {
            continue;
        }
        if let Some(root) = resolver.resolve(command, pane.current.cwd.as_deref(), proc_cwd) {
            pane.current.pid = Some(root);
        }
    }
}

#[cfg(test)]
mod tests;
