//! Focus dwell, synchronous thaw and crash recovery, outside the sidebar producer's path. The
//! sidebar graph reaches this file through `hibernate.rs`'s re-exports, so the sidebar
//! store-write gate searches it.

use super::*;

#[must_use = "callers must handle Woken::Resuming explicitly"]
#[derive(Debug, PartialEq, Eq)]
pub enum Woken {
    NotHibernating,
    Thawed {
        kind: AgentKind,
        agent_id: AgentSessionId,
    },
    /// Resume requested for an unloaded pane; the provider is starting and not yet ready.
    Resuming {
        kind: AgentKind,
        agent_id: AgentSessionId,
    },
}

/// Outcome of the thaw-only entry point used by closing and replacing callers.
#[derive(Debug, PartialEq, Eq)]
pub enum Thawed {
    NotHibernating,
    Thawed {
        kind: AgentKind,
        agent_id: AgentSessionId,
    },
    /// An unloaded entry was withdrawn for close without resuming a provider.
    Withdrawn(Box<crate::store::hibernate::Entry>),
}

/// The unloaded entry a replacing act withdrew before its replacement bound. Dropped
/// unconfirmed, it records the entry again and clears the closing mark, so a restart or molt
/// that fails leaves the agent held and wakeable rather than in a hold that never resumes.
#[must_use]
pub struct ClosingWithdrawal {
    paths: crate::StatePaths,
    entry: Option<crate::store::hibernate::Entry>,
}

impl ClosingWithdrawal {
    pub(crate) fn new(paths: &crate::StatePaths, thawed: Option<Thawed>) -> Self {
        let entry = match thawed {
            Some(Thawed::Withdrawn(entry)) => Some(*entry),
            _ => None,
        };
        Self {
            paths: paths.clone(),
            entry,
        }
    }

    /// The replacement bound, so the withdrawal stands.
    pub fn confirm(mut self) {
        self.entry = None;
    }
}

impl Drop for ClosingWithdrawal {
    fn drop(&mut self) {
        let Some(entry) = self.entry.take() else {
            return;
        };
        let pane = entry.pane_id.clone();
        // Recorded before the mark clears, so the hold never reads a bare withdrawal and
        // resumes; if the record fails, the cleared mark resumes it instead of stranding it.
        if let Err(error) = crate::store::hibernate::record(&self.paths, entry) {
            tracing::warn!(%error, %pane, "failed to restore an unloaded entry after a failed replacement");
        }
        clear_pane_closing(&self.paths, &pane);
    }
}

#[derive(Debug, Default, PartialEq, Eq)]
pub struct ReconcileReport {
    pub thawed: usize,
    pub withdrawn: usize,
}

#[derive(Clone, Debug, serde::Serialize, serde::Deserialize)]
pub struct RefaultHelperRequest {
    workspace_id: WorkspaceId,
    entry: crate::store::hibernate::Entry,
    thawed_at: jiff::Timestamp,
    baseline_anon: u64,
    baseline_file: u64,
}

enum WakeTrigger<'a> {
    Sync,
    Helper {
        requested_at_ms: Option<u64>,
        ready: &'a mut dyn FnMut() -> Option<Dwell>,
    },
}

const FOCUS_DWELL_MS: u64 = 1_000;
const FOCUS_SETTLE_MS: u64 = 250;
const INPUT_POLL_MS: u64 = 50;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Dwell {
    Input,
    Elapsed,
}

trait Clock {
    fn elapsed_ms(&self) -> u64;
    fn sleep(&self, ms: u64);
}

struct SystemClock {
    initial_ms: u64,
    started: std::time::Instant,
}

impl Clock for SystemClock {
    fn elapsed_ms(&self) -> u64 {
        self.initial_ms
            .saturating_add(self.started.elapsed().as_millis() as u64)
    }

    fn sleep(&self, ms: u64) {
        std::thread::sleep(std::time::Duration::from_millis(ms));
    }
}

fn focus_dwell(
    clock: &impl Clock,
    mut queue: impl FnMut() -> Option<u64>,
    focused: impl Fn() -> Option<bool>,
) -> Option<Dwell> {
    if clock.elapsed_ms() >= FOCUS_DWELL_MS {
        return focused().unwrap_or(true).then_some(Dwell::Elapsed);
    }
    clock.sleep(FOCUS_SETTLE_MS.saturating_sub(clock.elapsed_ms()));
    let baseline = queue();
    loop {
        let remaining = FOCUS_DWELL_MS.saturating_sub(clock.elapsed_ms());
        if remaining == 0 {
            return focused().unwrap_or(true).then_some(Dwell::Elapsed);
        }
        clock.sleep(INPUT_POLL_MS.min(remaining));
        if clock.elapsed_ms() >= FOCUS_DWELL_MS {
            return focused().unwrap_or(true).then_some(Dwell::Elapsed);
        }
        if baseline
            .zip(queue())
            .is_some_and(|(before, after)| after > before)
        {
            return focused().unwrap_or(true).then_some(Dwell::Input);
        }
    }
}

fn wake_focus_with(
    paths: &crate::StatePaths,
    runtime: &crate::RuntimePaths,
    request: &WakeHelperRequest,
    root: &Path,
    mut wait: impl FnMut() -> Option<Dwell>,
    focused: impl Fn() -> Option<bool>,
    spawn: impl FnMut(RefaultHelperRequest),
) -> Result<Woken, HibernateErr> {
    let mut outcome = if crate::store::hibernate::read(paths)
        .iter()
        .any(|entry| entry.pane_id == request.pane_id)
    {
        let Some(outcome) = wait() else {
            return Ok(Woken::NotHibernating);
        };
        Some(outcome)
    } else {
        None
    };
    let mut ready = || {
        // A record may land while acquiring the lock; that wake still needs a dwell.
        let outcome = outcome.take().or_else(&mut wait)?;
        // Lock acquisition can outlast the decision's focus evidence.
        focused().unwrap_or(true).then_some(outcome)
    };
    wake_with(
        paths,
        runtime,
        &request.pane_id,
        root,
        crate::disk::lock::LOCK_TIMEOUT,
        WakeTrigger::Helper {
            requested_at_ms: request.requested_at_ms,
            ready: &mut ready,
        },
        UnloadedWakePolicy::Resume,
        spawn,
    )
}

pub fn wake_request(
    store: &Store,
    request: &WakeHelperRequest,
    backend: &dyn crate::mux::MuxBackend,
    session_name: &str,
) -> Result<Woken, HibernateErr> {
    let clock = SystemClock {
        initial_ms: request.requested_at_ms.map_or(0, |requested| {
            crate::utils::time::unix_now_ms().saturating_sub(requested)
        }),
        started: std::time::Instant::now(),
    };
    let tty = crate::store::hibernate::read(store.paths())
        .iter()
        .find(|entry| entry.pane_id == request.pane_id)
        .filter(|entry| entry.provider_pid > 0)
        .and_then(|entry| crate::proc::input_tty(entry.provider_pid));
    let focused = || {
        backend
            .client_view(crate::mux::ClientFocusOptions {
                session_name: Some(session_name.to_owned()),
                command_timeout: Some(std::time::Duration::from_millis(250)),
            })
            .ok()
            .map(|view| {
                if view.clients.is_empty() {
                    view.viewed_panes.contains(&request.pane_id)
                } else {
                    view.clients
                        .iter()
                        .any(|client| client.pane_id == request.pane_id)
                }
            })
    };
    wake_focus_with(
        store.paths(),
        store.runtime_paths(),
        request,
        Path::new("/sys/fs/cgroup"),
        || {
            focus_dwell(
                &clock,
                || {
                    tty.as_ref()
                        .and_then(|tty| rustix::io::ioctl_fionread(tty).ok())
                },
                focused,
            )
        },
        focused,
        |request| spawn_refault(store.runtime_paths(), request),
    )
}

pub fn wake_pane(store: &Store, pane: &PaneId) -> Result<Woken, HibernateErr> {
    wake_pane_with_timeout(
        store.paths(),
        store.runtime_paths(),
        pane,
        Path::new("/sys/fs/cgroup"),
        crate::disk::lock::LOCK_TIMEOUT,
    )
}

pub fn wake_pane_at(paths: &crate::StatePaths, pane: &PaneId) -> Result<Woken, HibernateErr> {
    wake_pane_in(paths, pane, Path::new("/sys/fs/cgroup"))
}

/// Thaw a swap-frozen pane without waking an unloaded or resuming pane.
///
/// Returns `Ok(true)` when the pane is loaded (or was swap-frozen and is now thawed), and
/// `Ok(false)` when the pane is unloading, unloaded, or still waking from an unload.
pub(crate) fn wake_swap_pane(store: &Store, pane: &PaneId) -> Result<bool, HibernateErr> {
    Ok(!matches!(
        wake_with(
            store.paths(),
            store.runtime_paths(),
            pane,
            Path::new("/sys/fs/cgroup"),
            crate::disk::lock::LOCK_TIMEOUT,
            WakeTrigger::Sync,
            UnloadedWakePolicy::Decline,
            |request| spawn_refault(store.runtime_paths(), request),
        )?,
        Woken::Resuming { .. }
    ))
}

/// Thaw a swap-frozen pane or withdraw an unloaded entry for close without resuming its provider.
pub fn thaw_pane(store: &Store, pane: &PaneId) -> Result<Thawed, HibernateErr> {
    thaw_pane_in(store.paths(), pane, Path::new("/sys/fs/cgroup"))
}

/// Thaw-only entry point taking state paths directly.
pub fn thaw_pane_at(paths: &crate::StatePaths, pane: &PaneId) -> Result<Thawed, HibernateErr> {
    thaw_pane_in(paths, pane, Path::new("/sys/fs/cgroup"))
}

pub(crate) fn thaw_pane_in(
    paths: &crate::StatePaths,
    pane: &PaneId,
    root: &Path,
) -> Result<Thawed, HibernateErr> {
    use crate::store::hibernate::Stage;

    if !paths.lock_path("hibernate.lock").exists() && !paths.hibernation.exists() {
        return Ok(Thawed::NotHibernating);
    }
    let lock_path = paths.lock_path("hibernate.lock");
    let _guard = match crate::disk::lock::WorkspaceLock::acquire_with_timeout(
        &lock_path,
        crate::disk::lock::LOCK_TIMEOUT,
    ) {
        Ok(guard) => Some(guard),
        Err(crate::disk::lock::LockErr::Timeout { .. }) => {
            crate::proc::cgroup::thaw_workspace_in(root, &paths.workspace_id)?;
            None
        }
        Err(error) => return Err(StoreErr::from(error).into()),
    };
    let entries: Vec<_> = crate::store::hibernate::read(paths)
        .into_iter()
        .filter(|entry| &entry.pane_id == pane && entry.stage() != Stage::Unloading)
        .collect();
    let mut result = Thawed::NotHibernating;
    for entry in entries {
        if entry.stage() == Stage::Unloaded || entry.is_stripped_unload() {
            mark_pane_closing(paths, pane);
            if let Ok(runtime) = crate::RuntimePaths::for_workspace(paths.workspace_id.clone()) {
                clear_unload_wake_pending(&runtime, pane);
            }
            crate::store::hibernate::withdraw(paths, &entry.kind, &entry.agent_id)?;
            result = Thawed::Withdrawn(Box::new(entry));
            continue;
        }
        if _guard.is_some() {
            let scope = recorded_scope(root, &entry.scope)?;
            if scope
                .as_path()
                .try_exists()
                .map_err(crate::proc::cgroup::CgroupErr::from)?
            {
                crate::proc::cgroup::thaw(&scope)?;
            }
        }
        crate::store::hibernate::withdraw(paths, &entry.kind, &entry.agent_id)?;
        result = Thawed::Thawed {
            kind: entry.kind,
            agent_id: entry.agent_id,
        };
    }
    Ok(result)
}

pub(super) fn wake_pane_in(
    paths: &crate::StatePaths,
    pane: &PaneId,
    root: &Path,
) -> Result<Woken, HibernateErr> {
    if !paths.lock_path("hibernate.lock").exists() && !paths.hibernation.exists() {
        return Ok(Woken::NotHibernating);
    }
    let runtime =
        crate::RuntimePaths::for_workspace(paths.workspace_id.clone()).map_err(StoreErr::from)?;
    wake_pane_with_timeout(paths, &runtime, pane, root, crate::disk::lock::LOCK_TIMEOUT)
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum UnloadedWakePolicy {
    Resume,
    Decline,
}

#[cfg(all(test, target_os = "linux"))]
pub(super) fn wake_swap_pane_in(
    paths: &crate::StatePaths,
    pane: &PaneId,
    root: &Path,
) -> Result<bool, HibernateErr> {
    let runtime =
        crate::RuntimePaths::for_workspace(paths.workspace_id.clone()).map_err(StoreErr::from)?;
    Ok(!matches!(
        wake_with(
            paths,
            &runtime,
            pane,
            root,
            crate::disk::lock::LOCK_TIMEOUT,
            WakeTrigger::Sync,
            UnloadedWakePolicy::Decline,
            |request| spawn_refault(&runtime, request),
        )?,
        Woken::Resuming { .. }
    ))
}

pub(super) fn wake_pane_with_timeout(
    paths: &crate::StatePaths,
    runtime: &crate::RuntimePaths,
    pane: &PaneId,
    root: &Path,
    timeout: std::time::Duration,
) -> Result<Woken, HibernateErr> {
    wake_with(
        paths,
        runtime,
        pane,
        root,
        timeout,
        WakeTrigger::Sync,
        UnloadedWakePolicy::Resume,
        |request| spawn_refault(runtime, request),
    )
}

#[allow(clippy::too_many_arguments)]
fn wake_with(
    paths: &crate::StatePaths,
    runtime: &crate::RuntimePaths,
    pane: &PaneId,
    root: &Path,
    timeout: std::time::Duration,
    mut trigger: WakeTrigger<'_>,
    unloaded: UnloadedWakePolicy,
    mut spawn: impl FnMut(RefaultHelperRequest),
) -> Result<Woken, HibernateErr> {
    use crate::store::hibernate::Stage;

    let started = std::time::Instant::now();
    if !paths.lock_path("hibernate.lock").exists() && !paths.hibernation.exists() {
        if let Some(pending) =
            active_unload_wake_pending(runtime, pane, None, jiff::Timestamp::now())
        {
            return Ok(Woken::Resuming {
                kind: pending.kind,
                agent_id: pending.agent_id,
            });
        }
        return Ok(Woken::NotHibernating);
    }
    let lock_path = paths.lock_path("hibernate.lock");
    let _guard = match crate::disk::lock::WorkspaceLock::acquire_with_timeout(&lock_path, timeout) {
        Ok(guard) => guard,
        Err(crate::disk::lock::LockErr::Timeout { .. }) => {
            if let WakeTrigger::Helper { ready, .. } = &mut trigger
                && ready().is_none()
            {
                return Ok(Woken::NotHibernating);
            }
            return wake_workspace_unlocked(
                paths, runtime, pane, root, &lock_path, started, unloaded,
            );
        }
        Err(error) => return Err(StoreErr::from(error).into()),
    };
    let entries: Vec<_> = crate::store::hibernate::read(paths)
        .into_iter()
        .filter(|entry| &entry.pane_id == pane)
        .collect();
    if let Some(unloading) = entries
        .iter()
        .find(|entry| entry.stage() == Stage::Unloading)
    {
        return Ok(Woken::Resuming {
            kind: unloading.kind.clone(),
            agent_id: unloading.agent_id.clone(),
        });
    }
    if unloaded == UnloadedWakePolicy::Decline {
        if let Some(entry) = entries.iter().find(|entry| entry.stage().is_unload()) {
            return Ok(Woken::Resuming {
                kind: entry.kind.clone(),
                agent_id: entry.agent_id.clone(),
            });
        }
        if let Some(pending) =
            active_unload_wake_pending(runtime, pane, None, jiff::Timestamp::now())
        {
            return Ok(Woken::Resuming {
                kind: pending.kind,
                agent_id: pending.agent_id,
            });
        }
    }
    if matches!(trigger, WakeTrigger::Sync) {
        crate::disk::atomic::write_temp_then_rename_cache(
            &wake_stamp_path(runtime, Some(pane)),
            &WakeStamp::Sync(jiff::Timestamp::now()),
        )?;
    }
    if entries.is_empty() {
        if let Some(pending) =
            active_unload_wake_pending(runtime, pane, None, jiff::Timestamp::now())
        {
            return Ok(Woken::Resuming {
                kind: pending.kind,
                agent_id: pending.agent_id,
            });
        }
        return Ok(Woken::NotHibernating);
    }
    let dwell = match &mut trigger {
        WakeTrigger::Sync => None,
        WakeTrigger::Helper { ready, .. } => match ready() {
            Some(dwell) => Some(dwell),
            None => return Ok(Woken::NotHibernating),
        },
    };
    let mut result = Woken::NotHibernating;
    for mut entry in entries {
        if entry.stage() == Stage::Unloaded {
            clear_pane_closing(paths, pane);
            let thawed_at = jiff::Timestamp::now();
            let thaw_ms = started.elapsed().as_millis() as u64;
            let (trigger_name, focus_to_thaw_ms) = match &trigger {
                WakeTrigger::Sync => ("sync", None),
                WakeTrigger::Helper {
                    requested_at_ms, ..
                } => (
                    "helper",
                    requested_at_ms.map(|requested| {
                        (thawed_at.as_millisecond().max(0) as u64).saturating_sub(requested)
                    }),
                ),
            };
            entry.wake_error = None;
            record_wake(
                paths,
                &entry,
                trigger_name,
                thaw_ms,
                focus_to_thaw_ms,
                dwell,
            );
            if dwell.is_some()
                && let Err(error) = crate::disk::atomic::write_temp_then_rename_cache(
                    &wake_stamp_path(runtime, Some(pane)),
                    &WakeStamp::Focus { focus: thawed_at },
                )
            {
                tracing::debug!(%error, "failed to record hibernation focus wake stamp");
            }
            record_unload_wake_pending(
                runtime,
                pane,
                &entry.kind,
                &entry.agent_id,
                entry.wrapper_pid,
                entry.wrapper_start.clone(),
            );
            crate::store::hibernate::withdraw(paths, &entry.kind, &entry.agent_id)?;
            if let Err(error) = nudge_wrapper_control_socket(runtime, pane, b'w') {
                tracing::debug!(%error, %pane, "failed to nudge unloaded wrapper on wake");
            }
            result = Woken::Resuming {
                kind: entry.kind,
                agent_id: entry.agent_id,
            };
            continue;
        }
        if entry.is_stripped_unload() {
            // Its hold resumes on its own; the entry names no wrapper, so no wake marker is
            // recorded for a writer to wait on.
            crate::store::hibernate::withdraw(paths, &entry.kind, &entry.agent_id)?;
            if let Err(error) = nudge_wrapper_control_socket(runtime, pane, b'w') {
                tracing::debug!(%error, %pane, "failed to nudge a stripped unload's hold on wake");
            }
            result = Woken::Resuming {
                kind: entry.kind,
                agent_id: entry.agent_id,
            };
            continue;
        }
        let scope = recorded_scope(root, &entry.scope)?;
        let thaw = if scope
            .as_path()
            .try_exists()
            .map_err(crate::proc::cgroup::CgroupErr::from)?
        {
            crate::proc::cgroup::thaw(&scope)
        } else {
            Ok(())
        };
        let thawed_at = jiff::Timestamp::now();
        let thaw_ms = started.elapsed().as_millis() as u64;
        let (trigger, focus_to_thaw_ms) = match &trigger {
            WakeTrigger::Sync => ("sync", None),
            WakeTrigger::Helper {
                requested_at_ms, ..
            } => (
                "helper",
                requested_at_ms.map(|requested| {
                    (thawed_at.as_millisecond().max(0) as u64).saturating_sub(requested)
                }),
            ),
        };
        entry.wake_error = thaw.as_ref().err().map(ToString::to_string);
        record_wake(paths, &entry, trigger, thaw_ms, focus_to_thaw_ms, dwell);
        if let Err(error) = thaw {
            crate::store::hibernate::record(paths, entry)?;
            return Err(error.into());
        }
        // The stamp only grants grace; a failed write must not keep a thawed agent recorded.
        if dwell.is_some()
            && let Err(error) = crate::disk::atomic::write_temp_then_rename_cache(
                &wake_stamp_path(runtime, Some(pane)),
                &WakeStamp::Focus { focus: thawed_at },
            )
        {
            tracing::debug!(%error, "failed to record hibernation focus wake stamp");
        }
        let baseline = crate::proc::cgroup::memory_stat(&scope).ok();
        if let Some(baseline) = baseline {
            spawn(RefaultHelperRequest {
                workspace_id: paths.workspace_id.clone(),
                entry: entry.clone(),
                thawed_at,
                baseline_anon: baseline.workingset_refault_anon,
                baseline_file: baseline.workingset_refault_file,
            });
        }
        crate::store::hibernate::withdraw(paths, &entry.kind, &entry.agent_id)?;
        result = Woken::Thawed {
            kind: entry.kind,
            agent_id: entry.agent_id,
        };
    }
    Ok(result)
}

fn wake_workspace_unlocked(
    paths: &crate::StatePaths,
    runtime: &crate::RuntimePaths,
    pane: &PaneId,
    root: &Path,
    lock_path: &Path,
    started: std::time::Instant,
    unloaded: UnloadedWakePolicy,
) -> Result<Woken, HibernateErr> {
    use crate::store::hibernate::Stage;

    crate::disk::atomic::write_temp_then_rename_cache(
        &wake_stamp_path(runtime, None),
        &jiff::Timestamp::now(),
    )?;
    crate::proc::cgroup::thaw_workspace_in(root, &paths.workspace_id)?;
    let thaw_ms = started.elapsed().as_millis() as u64;
    let mut result = Woken::NotHibernating;
    let mut withdrawn = 0;
    for mut entry in crate::store::hibernate::read(paths) {
        let is_unloaded = entry.stage() == Stage::Unloaded;
        // The workspace thaw rescues every frozen scope, but an unloaded agent has none: only the
        // target pane's resumes, so one send never cold-starts every unloaded provider at once.
        let stands = entry.stage() == Stage::Unloading
            || is_unloaded && (unloaded == UnloadedWakePolicy::Decline || &entry.pane_id != pane);
        if stands {
            if &entry.pane_id == pane {
                result = Woken::Resuming {
                    kind: entry.kind,
                    agent_id: entry.agent_id,
                };
            }
            continue;
        }
        let resumes = is_unloaded || entry.is_stripped_unload();
        if is_unloaded {
            clear_pane_closing(paths, &entry.pane_id);
            record_unload_wake_pending(
                runtime,
                &entry.pane_id,
                &entry.kind,
                &entry.agent_id,
                entry.wrapper_pid,
                entry.wrapper_start.clone(),
            );
        }
        entry.wake_error = None;
        record_wake(paths, &entry, "lock_timeout", thaw_ms, None, None);
        withdrawn += usize::from(crate::store::hibernate::withdraw(
            paths,
            &entry.kind,
            &entry.agent_id,
        )?);
        if resumes {
            let _ = nudge_wrapper_control_socket(runtime, &entry.pane_id, b'w');
        }
        if &entry.pane_id == pane {
            result = if resumes {
                Woken::Resuming {
                    kind: entry.kind,
                    agent_id: entry.agent_id,
                }
            } else {
                Woken::Thawed {
                    kind: entry.kind,
                    agent_id: entry.agent_id,
                }
            };
        }
    }
    if result == Woken::NotHibernating
        && let Some(pending) =
            active_unload_wake_pending(runtime, pane, None, jiff::Timestamp::now())
    {
        result = Woken::Resuming {
            kind: pending.kind,
            agent_id: pending.agent_id,
        };
    }
    crate::diag::hibernate::wake_lock_timeout(paths, pane, lock_path, withdrawn);
    Ok(result)
}

pub(super) fn recorded_scope(root: &Path, path: &Path) -> Result<ScopePath, HibernateErr> {
    let invalid = || crate::proc::cgroup::CgroupErr::InvalidScope(path.to_owned());
    let relative = path.strip_prefix(root).map_err(|_| invalid())?;
    ScopePath::from_cgroup(root, &format!("0::/{}", relative.display()))
        .ok_or_else(|| invalid().into())
}

pub fn reconcile(
    store: &Store,
    workspace_id: &WorkspaceId,
) -> Result<ReconcileReport, HibernateErr> {
    reconcile_at(store.paths(), workspace_id)
}

pub fn reconcile_at(
    paths: &crate::StatePaths,
    workspace_id: &WorkspaceId,
) -> Result<ReconcileReport, HibernateErr> {
    reconcile_in(paths, workspace_id, Path::new("/sys/fs/cgroup"))
}

/// Reconcile hibernation state while shielding dead-wrapper `Stage::Unloaded` entries whose
/// agents are about to re-enter `--hold-unloaded` during rebirth. Every other dead or stranded
/// entry (unrecovered unloaded, `Stage::Unloading`, dead `Stage::Swap`) is withdrawn.
pub(in crate::harness) fn reconcile_keeping_unloaded_at(
    paths: &crate::StatePaths,
    workspace_id: &WorkspaceId,
    keep_unloaded: &std::collections::BTreeSet<(AgentKind, AgentSessionId)>,
) -> Result<ReconcileReport, HibernateErr> {
    reconcile_in_keeping(
        paths,
        workspace_id,
        Path::new("/sys/fs/cgroup"),
        keep_unloaded,
    )
}

/// Withdraw dead-wrapper `Stage::Unloaded` entries for `targets` (used when a rebirth tab fails
/// to open so unconfirmed agents do not retain a stale lifecycle hook fence).
pub(in crate::harness) fn withdraw_dead_unloaded_at(
    paths: &crate::StatePaths,
    targets: &std::collections::BTreeSet<(AgentKind, AgentSessionId)>,
) -> Result<usize, HibernateErr> {
    use crate::store::hibernate::Stage;

    if targets.is_empty() || !paths.hibernation.exists() {
        return Ok(0);
    }
    let _guard = crate::disk::lock::WorkspaceLock::acquire(&paths.lock_path("hibernate.lock"))
        .map_err(StoreErr::from)?;
    let mut withdrawn = 0;
    for entry in crate::store::hibernate::read(paths) {
        if entry.stage() != Stage::Unloaded
            || !targets.contains(&(entry.kind.clone(), entry.agent_id.clone()))
        {
            continue;
        }
        let live = entry.wrapper_pid.is_some_and(|pid| {
            crate::proc::process_liveness(pid, entry.wrapper_start.as_deref())
                != crate::proc::ProcessLiveness::Dead
        });
        if !live {
            withdrawn += usize::from(crate::store::hibernate::withdraw(
                paths,
                &entry.kind,
                &entry.agent_id,
            )?);
        }
    }
    Ok(withdrawn)
}

fn reconcile_in(
    paths: &crate::StatePaths,
    workspace_id: &WorkspaceId,
    root: &Path,
) -> Result<ReconcileReport, HibernateErr> {
    reconcile_in_keeping(
        paths,
        workspace_id,
        root,
        &std::collections::BTreeSet::new(),
    )
}

fn reconcile_in_keeping(
    paths: &crate::StatePaths,
    workspace_id: &WorkspaceId,
    root: &Path,
    keep_unloaded: &std::collections::BTreeSet<(AgentKind, AgentSessionId)>,
) -> Result<ReconcileReport, HibernateErr> {
    use crate::store::hibernate::Stage;

    crate::workspace::record::sync_host_pid_ns_authority(&paths.workspace_record);
    // An unborn room with neither scope nor hibernation record has no transaction to join.
    if !paths.hibernation.exists()
        && crate::proc::cgroup::workspace_scopes_in(root, workspace_id)?.is_empty()
    {
        return Ok(ReconcileReport::default());
    }
    let _guard = crate::disk::lock::WorkspaceLock::acquire(&paths.lock_path("hibernate.lock"))
        .map_err(StoreErr::from)?;
    let entries = crate::store::hibernate::read(paths);
    let mut report = ReconcileReport::default();
    for entry in &entries {
        match entry.stage() {
            Stage::Unloaded => {
                let live = entry.wrapper_pid.is_some_and(|pid| {
                    crate::proc::process_liveness(pid, entry.wrapper_start.as_deref())
                        != crate::proc::ProcessLiveness::Dead
                });
                if !live && !keep_unloaded.contains(&(entry.kind.clone(), entry.agent_id.clone())) {
                    report.withdrawn += usize::from(crate::store::hibernate::withdraw(
                        paths,
                        &entry.kind,
                        &entry.agent_id,
                    )?);
                }
            }
            Stage::Unloading => {
                // Keep an Unloading entry whose wrapper is still live and finishing
                // its drain; withdraw only entries whose wrapper is dead or unknown.
                let live = entry.wrapper_pid.is_some_and(|pid| {
                    crate::proc::process_liveness(pid, entry.wrapper_start.as_deref())
                        != crate::proc::ProcessLiveness::Dead
                });
                if !live {
                    report.withdrawn += usize::from(crate::store::hibernate::withdraw(
                        paths,
                        &entry.kind,
                        &entry.agent_id,
                    )?);
                }
            }
            Stage::Swap if entry.is_stripped_unload() => {
                report.withdrawn += usize::from(crate::store::hibernate::withdraw(
                    paths,
                    &entry.kind,
                    &entry.agent_id,
                )?);
                if let Ok(runtime) = crate::RuntimePaths::for_workspace(workspace_id.clone()) {
                    let _ = nudge_wrapper_control_socket(&runtime, &entry.pane_id, b'w');
                }
            }
            Stage::Swap => {
                if !cfg!(target_os = "linux") {
                    report.withdrawn += usize::from(crate::store::hibernate::withdraw(
                        paths,
                        &entry.kind,
                        &entry.agent_id,
                    )?);
                } else {
                    let scope = recorded_scope(root, &entry.scope)?;
                    if !is_frozen(&scope)? {
                        report.withdrawn += usize::from(crate::store::hibernate::withdraw(
                            paths,
                            &entry.kind,
                            &entry.agent_id,
                        )?);
                    }
                }
            }
        }
    }
    for scope in crate::proc::cgroup::workspace_scopes_in(root, workspace_id)? {
        if entries
            .iter()
            .any(|entry| entry.stage() == Stage::Swap && entry.scope == scope.as_path())
        {
            continue;
        }
        if freeze_requested(&scope)? || is_frozen(&scope)? {
            crate::proc::cgroup::thaw(&scope)?;
            report.thawed += 1;
        }
    }
    Ok(report)
}

fn freeze_requested(scope: &ScopePath) -> Result<bool, HibernateErr> {
    match std::fs::read_to_string(scope.as_path().join("cgroup.freeze")) {
        Ok(value) => Ok(value.trim() == "1"),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound && !scope.as_path().exists() => {
            Ok(false)
        }
        Err(error) => Err(crate::proc::cgroup::CgroupErr::from(error).into()),
    }
}

pub(super) fn is_frozen(scope: &ScopePath) -> Result<bool, HibernateErr> {
    match std::fs::read_to_string(scope.as_path().join("cgroup.events")) {
        Ok(events) => Ok(events.lines().any(|line| line == "frozen 1")),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound && !scope.as_path().exists() => {
            Ok(false)
        }
        Err(error) => Err(crate::proc::cgroup::CgroupErr::from(error).into()),
    }
}

fn record_wake(
    paths: &crate::StatePaths,
    entry: &crate::store::hibernate::Entry,
    trigger: &str,
    thaw_ms: u64,
    focus_to_thaw_ms: Option<u64>,
    dwell: Option<Dwell>,
) {
    crate::diag::hibernate::record(
        paths,
        &entry.pane_id,
        &entry.kind,
        &entry.agent_id,
        crate::diag::hibernate::WakeEvent::Wake {
            frozen_at: entry.frozen_at,
            step: entry.step,
            anon_at_freeze: entry.anon_at_freeze,
            reclaimed_bytes: entry.reclaimed_bytes,
            trigger,
            thaw_ms,
            focus_to_thaw_ms,
            dwell: dwell.map(|dwell| match dwell {
                Dwell::Input => "input",
                Dwell::Elapsed => "elapsed",
            }),
            error: entry.wake_error.as_deref(),
        },
    );
}

fn spawn_refault(runtime: &crate::RuntimePaths, request: RefaultHelperRequest) {
    let args = crate::child_process::agent_helper_argv("wake-refault", &request);
    if let Err(error) =
        crate::child_process::spawn_detached_rimz(runtime, args, "agent-wake-refault")
    {
        tracing::debug!(%error, "failed to spawn wake refault sampler");
    }
}

pub fn sample_wake_refault(request: RefaultHelperRequest) {
    let Ok(paths) = crate::StatePaths::for_workspace(request.workspace_id.clone()) else {
        return;
    };
    let Ok(scope) = recorded_scope(Path::new("/sys/fs/cgroup"), &request.entry.scope) else {
        return;
    };
    let baseline = crate::proc::cgroup::MemoryStat {
        anon: 0,
        file: 0,
        workingset_refault_anon: request.baseline_anon,
        workingset_refault_file: request.baseline_file,
    };
    let initial_ms = crate::utils::time::unix_now_ms()
        .saturating_sub(request.thawed_at.as_millisecond().max(0) as u64);
    let started = std::time::Instant::now();
    let elapsed_ms = || initial_ms.saturating_add(started.elapsed().as_millis() as u64);
    let samples = sample_refaults(&baseline, |deadline_ms| {
        std::thread::sleep(std::time::Duration::from_millis(
            deadline_ms.saturating_sub(elapsed_ms()),
        ));
        crate::proc::cgroup::memory_stat(&scope)
            .ok()
            .map(|stat| (elapsed_ms(), stat))
    });
    crate::diag::hibernate::record(
        &paths,
        &request.entry.pane_id,
        &request.entry.kind,
        &request.entry.agent_id,
        crate::diag::hibernate::WakeEvent::WakeRefault {
            thawed_at: request.thawed_at,
            samples: &samples,
        },
    );
}

fn sample_refaults(
    baseline: &crate::proc::cgroup::MemoryStat,
    mut sample: impl FnMut(u64) -> Option<(u64, crate::proc::cgroup::MemoryStat)>,
) -> Vec<crate::diag::hibernate::RefaultSample> {
    let mut samples = Vec::new();
    for deadline_ms in [1_000, 10_000, 60_000] {
        let Some((after_ms, stat)) = sample(deadline_ms) else {
            break;
        };
        samples.push(crate::diag::hibernate::RefaultSample {
            after_ms,
            refault_anon: stat
                .workingset_refault_anon
                .saturating_sub(baseline.workingset_refault_anon),
            refault_file: stat
                .workingset_refault_file
                .saturating_sub(baseline.workingset_refault_file),
        });
    }
    samples
}

#[cfg(all(test, target_os = "linux"))]
mod tests;
