use super::*;

#[must_use = "callers must handle Woken::Resuming explicitly"]
#[derive(Debug, PartialEq, Eq)]
pub enum Woken {
    NotHibernating,
    Resuming {
        kind: AgentKind,
        agent_id: AgentSessionId,
    },
}

#[derive(Debug, PartialEq, Eq)]
pub enum PaneWithdrawal {
    NotHibernating,
    Withdrawn(Box<crate::store::hibernate::Entry>),
}

#[must_use]
pub struct ClosingWithdrawal {
    paths: crate::StatePaths,
    entry: Option<crate::store::hibernate::Entry>,
}

impl ClosingWithdrawal {
    pub(crate) fn new(paths: &crate::StatePaths, withdrawal: Option<PaneWithdrawal>) -> Self {
        let entry = match withdrawal {
            Some(PaneWithdrawal::Withdrawn(entry)) => Some(*entry),
            _ => None,
        };
        Self {
            paths: paths.clone(),
            entry,
        }
    }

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
        if let Err(error) = crate::store::hibernate::record(&self.paths, entry) {
            tracing::warn!(%error, %pane, "failed to restore a hibernating entry after a failed replacement");
        }
        clear_pane_closing(&self.paths, &pane);
    }
}

#[derive(Debug, Default, PartialEq, Eq)]
pub struct ReconcileReport {
    pub withdrawn: usize,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum WakeCause {
    Key,
    Focus,
    Message,
    Command,
    MissingRecord,
    Restart,
}

impl WakeCause {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Key => "key",
            Self::Focus => "focus",
            Self::Message => "message",
            Self::Command => "command",
            Self::MissingRecord => "missing_record",
            Self::Restart => "restart",
        }
    }

    pub(super) const fn is_automatic(self) -> bool {
        matches!(self, Self::Focus | Self::Message)
    }
}

enum WakeTrigger<'a> {
    Sync(WakeCause),
    Focus {
        requested_at_ms: Option<u64>,
        ready: &'a mut dyn FnMut() -> bool,
    },
}

impl WakeTrigger<'_> {
    fn cause(&self) -> WakeCause {
        match self {
            Self::Sync(cause) => *cause,
            Self::Focus { .. } => WakeCause::Focus,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum WakeMode {
    Resume,
    CheckLoaded,
}

const FOCUS_DWELL_MS: u64 = 1_000;
const UNREADABLE_WAKE_WAIT: std::time::Duration = std::time::Duration::from_millis(500);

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

fn focus_dwell(clock: &impl Clock, focused: impl Fn() -> Option<bool>) -> bool {
    let remaining = FOCUS_DWELL_MS.saturating_sub(clock.elapsed_ms());
    if remaining > 0 {
        clock.sleep(remaining);
    }
    focused().unwrap_or(true)
}

fn wake_focus_with(
    paths: &crate::StatePaths,
    runtime: &crate::RuntimePaths,
    request: &WakeHelperRequest,
    mut wait: impl FnMut() -> bool,
    focused: impl Fn() -> Option<bool>,
) -> Result<Woken, HibernateErr> {
    let mut waited = if crate::store::hibernate::read(paths)
        .iter()
        .any(|entry| entry.pane_id == request.pane_id)
    {
        if !wait() {
            return Ok(Woken::NotHibernating);
        }
        true
    } else {
        false
    };
    let mut ready = || {
        if !waited {
            waited = true;
            if !wait() {
                return false;
            }
        }
        focused().unwrap_or(true)
    };
    wake_with(
        paths,
        runtime,
        &request.pane_id,
        crate::disk::lock::LOCK_TIMEOUT,
        WakeTrigger::Focus {
            requested_at_ms: request.requested_at_ms,
            ready: &mut ready,
        },
        WakeMode::Resume,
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
        || focus_dwell(&clock, focused),
        focused,
    )
}

pub fn wake_pane(store: &Store, pane: &PaneId, cause: WakeCause) -> Result<Woken, HibernateErr> {
    wake_pane_with_timeout(
        store.paths(),
        store.runtime_paths(),
        pane,
        cause,
        crate::disk::lock::LOCK_TIMEOUT,
    )
}

pub fn wake_pane_at(
    paths: &crate::StatePaths,
    pane: &PaneId,
    cause: WakeCause,
) -> Result<Woken, HibernateErr> {
    if !paths.lock_path("hibernate.lock").exists() && !paths.hibernation.exists() {
        return Ok(Woken::NotHibernating);
    }
    let runtime =
        crate::RuntimePaths::for_workspace(paths.workspace_id.clone()).map_err(StoreErr::from)?;
    wake_pane_with_timeout(
        paths,
        &runtime,
        pane,
        cause,
        crate::disk::lock::LOCK_TIMEOUT,
    )
}

pub(crate) fn ensure_loaded_pane(store: &Store, pane: &PaneId) -> Result<bool, HibernateErr> {
    Ok(!matches!(
        wake_with(
            store.paths(),
            store.runtime_paths(),
            pane,
            crate::disk::lock::LOCK_TIMEOUT,
            WakeTrigger::Sync(WakeCause::Command),
            WakeMode::CheckLoaded,
        )?,
        Woken::Resuming { .. }
    ))
}

pub fn withdraw_pane_for_close(
    paths: &crate::StatePaths,
    pane: &PaneId,
) -> Result<PaneWithdrawal, HibernateErr> {
    use crate::store::hibernate::Stage;

    if !paths.lock_path("hibernate.lock").exists() && !paths.hibernation.exists() {
        return Ok(PaneWithdrawal::NotHibernating);
    }
    let lock_path = paths.lock_path("hibernate.lock");
    let _guard = match crate::disk::lock::WorkspaceLock::acquire_with_timeout(
        &lock_path,
        crate::disk::lock::LOCK_TIMEOUT,
    ) {
        Ok(guard) => Some(guard),
        Err(crate::disk::lock::LockErr::Timeout { .. }) => None,
        Err(error) => return Err(StoreErr::from(error).into()),
    };
    let (entries, has_legacy) =
        crate::store::hibernate::read_with_legacy(paths).unwrap_or_default();
    let entries: Vec<_> = entries
        .into_iter()
        .filter(|entry| &entry.pane_id == pane && entry.stage() == Stage::Hibernating)
        .collect();
    if has_legacy {
        mark_pane_closing(paths, pane);
        let (_, stripped) = release_frozen::release_frozen_returning_stripped(paths, None)?;
        if entries.is_empty() && !stripped.iter().any(|(p, _, _)| p == pane) {
            clear_pane_closing(paths, pane);
        }
    }
    let mut result = PaneWithdrawal::NotHibernating;
    for entry in entries {
        mark_pane_closing(paths, pane);
        if let Ok(runtime) = crate::RuntimePaths::for_workspace(paths.workspace_id.clone()) {
            clear_wake_pending(&runtime, pane);
        }
        crate::store::hibernate::withdraw(paths, &entry.kind, &entry.agent_id)?;
        result = PaneWithdrawal::Withdrawn(Box::new(entry));
    }
    Ok(result)
}

pub(super) fn wake_pane_with_timeout(
    paths: &crate::StatePaths,
    runtime: &crate::RuntimePaths,
    pane: &PaneId,
    cause: WakeCause,
    timeout: std::time::Duration,
) -> Result<Woken, HibernateErr> {
    wake_with(
        paths,
        runtime,
        pane,
        timeout,
        WakeTrigger::Sync(cause),
        WakeMode::Resume,
    )
}

fn wake_with(
    paths: &crate::StatePaths,
    runtime: &crate::RuntimePaths,
    pane: &PaneId,
    timeout: std::time::Duration,
    mut trigger: WakeTrigger<'_>,
    mode: WakeMode,
) -> Result<Woken, HibernateErr> {
    use crate::store::hibernate::Stage;

    let started = std::time::Instant::now();
    if !paths.lock_path("hibernate.lock").exists() && !paths.hibernation.exists() {
        if let Some(pending) = active_wake_pending(runtime, pane, None, jiff::Timestamp::now()) {
            return Ok(Woken::Resuming {
                kind: pending.kind,
                agent_id: pending.agent_id,
            });
        }
        return Ok(Woken::NotHibernating);
    }
    let lock_path = paths.lock_path("hibernate.lock");
    let guard = match crate::disk::lock::WorkspaceLock::acquire_with_timeout(&lock_path, timeout) {
        Ok(guard) => guard,
        Err(crate::disk::lock::LockErr::Timeout { .. }) => {
            if let WakeTrigger::Focus { ready, .. } = &mut trigger
                && !ready()
            {
                return Ok(Woken::NotHibernating);
            }
            return wake_workspace_unlocked(
                paths,
                runtime,
                pane,
                &lock_path,
                started,
                trigger.cause(),
                mode,
            );
        }
        Err(error) => return Err(StoreErr::from(error).into()),
    };
    let Some((all_entries, has_legacy)) = crate::store::hibernate::read_with_legacy(paths) else {
        if let WakeTrigger::Focus { ready, .. } = &mut trigger
            && !ready()
        {
            return Ok(Woken::NotHibernating);
        }
        drop(guard);
        return Ok(wake_unreadable(runtime, pane, mode));
    };
    let stripped = if has_legacy {
        release_frozen::release_frozen_returning_stripped(paths, Some(runtime))?
            .1
            .into_iter()
            .find_map(|(p, kind, agent_id)| (&p == pane).then_some((kind, agent_id)))
    } else {
        None
    };
    let entries: Vec<_> = all_entries
        .into_iter()
        .filter(|entry| &entry.pane_id == pane)
        .collect();
    if let Some(stopping) = entries
        .iter()
        .find(|entry| entry.stage() == Stage::Stopping)
    {
        return Ok(Woken::Resuming {
            kind: stopping.kind.clone(),
            agent_id: stopping.agent_id.clone(),
        });
    }
    if mode == WakeMode::CheckLoaded {
        if let Some(entry) = entries.first() {
            return Ok(Woken::Resuming {
                kind: entry.kind.clone(),
                agent_id: entry.agent_id.clone(),
            });
        }
        if let Some((kind, agent_id)) = stripped {
            return Ok(Woken::Resuming { kind, agent_id });
        }
        if let Some(pending) = active_wake_pending(runtime, pane, None, jiff::Timestamp::now()) {
            return Ok(Woken::Resuming {
                kind: pending.kind,
                agent_id: pending.agent_id,
            });
        }
    }
    if let Some(refused) = entries
        .iter()
        .find(|entry| !wake_is_due(entry, trigger.cause(), jiff::Timestamp::now()))
    {
        return Ok(Woken::Resuming {
            kind: refused.kind.clone(),
            agent_id: refused.agent_id.clone(),
        });
    }
    if matches!(trigger, WakeTrigger::Sync(_)) {
        crate::disk::atomic::write_temp_then_rename_cache(
            &wake_stamp_path(runtime, Some(pane)),
            &jiff::Timestamp::now(),
        )?;
    }
    if entries.is_empty() {
        if let Some((kind, agent_id)) = stripped {
            return Ok(Woken::Resuming { kind, agent_id });
        }
        if let Some(pending) = active_wake_pending(runtime, pane, None, jiff::Timestamp::now()) {
            return Ok(Woken::Resuming {
                kind: pending.kind,
                agent_id: pending.agent_id,
            });
        }
        return Ok(Woken::NotHibernating);
    }
    let dwelt = match &mut trigger {
        WakeTrigger::Sync(_) => false,
        WakeTrigger::Focus { ready, .. } => {
            if !ready() {
                return Ok(Woken::NotHibernating);
            }
            true
        }
    };
    let mut result = Woken::NotHibernating;
    for entry in entries {
        clear_pane_closing(paths, pane);
        let woken_at = jiff::Timestamp::now();
        let wake_ms = started.elapsed().as_millis() as u64;
        let focus_to_wake_ms = match &trigger {
            WakeTrigger::Sync(_) => None,
            WakeTrigger::Focus {
                requested_at_ms, ..
            } => requested_at_ms.map(|requested| {
                (woken_at.as_millisecond().max(0) as u64).saturating_sub(requested)
            }),
        };
        record_wake(
            paths,
            &entry,
            trigger.cause().as_str(),
            wake_ms,
            focus_to_wake_ms,
            dwelt.then_some("elapsed"),
        );
        if dwelt
            && let Err(error) = crate::disk::atomic::write_temp_then_rename_cache(
                &wake_stamp_path(runtime, Some(pane)),
                &woken_at,
            )
        {
            tracing::debug!(%error, "failed to record hibernation focus wake stamp");
        }
        record_wake_pending(
            runtime,
            pane,
            &entry.kind,
            &entry.agent_id,
            entry.wrapper_pid,
            entry.wrapper_start.clone(),
            trigger.cause().is_automatic(),
            entry.restart.clone(),
        );
        crate::store::hibernate::withdraw(paths, &entry.kind, &entry.agent_id)?;
        if let Err(error) = nudge_wrapper_control_socket(runtime, pane, b'w') {
            tracing::debug!(%error, %pane, "failed to nudge hibernating wrapper on wake");
        }
        result = Woken::Resuming {
            kind: entry.kind,
            agent_id: entry.agent_id,
        };
    }
    Ok(result)
}

fn wake_unreadable(runtime: &crate::RuntimePaths, pane: &PaneId, mode: WakeMode) -> Woken {
    let deadline = std::time::Instant::now() + UNREADABLE_WAKE_WAIT;
    let nudged =
        mode == WakeMode::Resume && nudge_wrapper_control_socket(runtime, pane, b'w').is_ok();
    loop {
        if let Some(pending) = active_wake_pending(runtime, pane, None, jiff::Timestamp::now()) {
            return Woken::Resuming {
                kind: pending.kind,
                agent_id: pending.agent_id,
            };
        }
        if !nudged || std::time::Instant::now() >= deadline {
            return Woken::NotHibernating;
        }
        std::thread::sleep(std::time::Duration::from_millis(10));
    }
}

fn wake_workspace_unlocked(
    paths: &crate::StatePaths,
    runtime: &crate::RuntimePaths,
    pane: &PaneId,
    lock_path: &Path,
    started: std::time::Instant,
    cause: WakeCause,
    mode: WakeMode,
) -> Result<Woken, HibernateErr> {
    use crate::store::hibernate::Stage;

    crate::disk::atomic::write_temp_then_rename_cache(
        &wake_stamp_path(runtime, None),
        &jiff::Timestamp::now(),
    )?;
    let (all_entries, has_legacy) =
        crate::store::hibernate::read_with_legacy(paths).unwrap_or_default();
    let stripped = if has_legacy {
        release_frozen::release_frozen_returning_stripped(paths, Some(runtime))?
            .1
            .into_iter()
            .find_map(|(p, kind, agent_id)| (&p == pane).then_some((kind, agent_id)))
    } else {
        None
    };
    let wake_ms = started.elapsed().as_millis() as u64;
    let mut result = Woken::NotHibernating;
    let mut withdrawn = 0;
    for entry in all_entries {
        if &entry.pane_id != pane {
            continue;
        }
        if entry.stage() == Stage::Stopping
            || mode == WakeMode::CheckLoaded
            || !wake_is_due(&entry, cause, jiff::Timestamp::now())
        {
            result = Woken::Resuming {
                kind: entry.kind,
                agent_id: entry.agent_id,
            };
            continue;
        }
        clear_pane_closing(paths, &entry.pane_id);
        record_wake_pending(
            runtime,
            &entry.pane_id,
            &entry.kind,
            &entry.agent_id,
            entry.wrapper_pid,
            entry.wrapper_start.clone(),
            cause.is_automatic(),
            entry.restart.clone(),
        );
        record_wake(paths, &entry, "lock_timeout", wake_ms, None, None);
        withdrawn += usize::from(crate::store::hibernate::withdraw(
            paths,
            &entry.kind,
            &entry.agent_id,
        )?);
        let _ = nudge_wrapper_control_socket(runtime, &entry.pane_id, b'w');
        result = Woken::Resuming {
            kind: entry.kind,
            agent_id: entry.agent_id,
        };
    }
    if result == Woken::NotHibernating {
        if let Some((kind, agent_id)) = stripped {
            result = Woken::Resuming { kind, agent_id };
        } else if let Some(pending) =
            active_wake_pending(runtime, pane, None, jiff::Timestamp::now())
        {
            result = Woken::Resuming {
                kind: pending.kind,
                agent_id: pending.agent_id,
            };
        }
    }
    crate::diag::hibernate::wake_lock_timeout(paths, pane, lock_path, withdrawn);
    Ok(result)
}

pub fn reconcile_at(paths: &crate::StatePaths) -> Result<ReconcileReport, HibernateErr> {
    reconcile_keeping_hibernating_at(paths, &std::collections::BTreeSet::new())
}

pub(in crate::harness) fn reconcile_keeping_hibernating_at(
    paths: &crate::StatePaths,
    keep_hibernating: &std::collections::BTreeSet<(AgentKind, AgentSessionId)>,
) -> Result<ReconcileReport, HibernateErr> {
    crate::workspace::record::sync_host_pid_ns_authority(&paths.workspace_record);
    release_frozen::release_frozen(paths)?;
    reconcile_entries(paths, keep_hibernating)
}

pub fn withdraw_dead_entries_at(
    paths: &crate::StatePaths,
    targets: &std::collections::BTreeSet<(AgentKind, AgentSessionId)>,
) -> Result<usize, HibernateErr> {
    let dead = |entry: &crate::store::hibernate::Entry| {
        targets.contains(&(entry.kind.clone(), entry.agent_id.clone()))
            && entry.wrapper_pid.is_none_or(|pid| {
                crate::proc::process_liveness(pid, entry.wrapper_start.as_deref())
                    == crate::proc::ProcessLiveness::Dead
            })
    };
    if !crate::store::hibernate::read(paths).iter().any(dead) {
        return Ok(0);
    }
    let _guard = crate::disk::lock::WorkspaceLock::acquire(&paths.lock_path("hibernate.lock"))
        .map_err(StoreErr::from)?;
    let mut withdrawn = 0;
    for entry in crate::store::hibernate::read(paths)
        .iter()
        .filter(|entry| dead(entry))
    {
        withdrawn += usize::from(crate::store::hibernate::withdraw(
            paths,
            &entry.kind,
            &entry.agent_id,
        )?);
    }
    Ok(withdrawn)
}

fn reconcile_entries(
    paths: &crate::StatePaths,
    keep_hibernating: &std::collections::BTreeSet<(AgentKind, AgentSessionId)>,
) -> Result<ReconcileReport, HibernateErr> {
    use crate::store::hibernate::Stage;

    if !paths.hibernation.exists() {
        return Ok(ReconcileReport::default());
    }
    let _guard = crate::disk::lock::WorkspaceLock::acquire(&paths.lock_path("hibernate.lock"))
        .map_err(StoreErr::from)?;
    let entries = crate::store::hibernate::read(paths);
    let mut report = ReconcileReport::default();
    for entry in &entries {
        let live = entry.wrapper_pid.is_some_and(|pid| {
            crate::proc::process_liveness(pid, entry.wrapper_start.as_deref())
                != crate::proc::ProcessLiveness::Dead
        });
        let keep = match entry.stage() {
            Stage::Hibernating => {
                live || keep_hibernating.contains(&(entry.kind.clone(), entry.agent_id.clone()))
            }
            Stage::Stopping => live,
        };
        if !keep {
            report.withdrawn += usize::from(crate::store::hibernate::withdraw(
                paths,
                &entry.kind,
                &entry.agent_id,
            )?);
        }
    }
    Ok(report)
}

const OWN_REST_LOCK_WAIT: std::time::Duration = std::time::Duration::from_secs(2);

fn own_rest_lock(paths: &crate::StatePaths) -> Option<crate::disk::lock::WorkspaceLock> {
    crate::disk::lock::WorkspaceLock::acquire_with_timeout(
        &paths.lock_path("hibernate.lock"),
        OWN_REST_LOCK_WAIT,
    )
    .inspect_err(|error| tracing::debug!(%error, "going on without the hibernation lock"))
    .ok()
}

pub fn record_rest(
    paths: &crate::StatePaths,
    runtime: &crate::RuntimePaths,
    entry: &mut crate::store::hibernate::Entry,
) -> Result<(), HibernateErr> {
    let _guard = own_rest_lock(paths);
    let known = entry.restart.as_ref().map(|order| order.ordered_at);
    if let Some(newer) = crate::store::hibernate::read(paths)
        .into_iter()
        .find(|standing| standing.pane_id == entry.pane_id)
        .and_then(|standing| standing.restart)
        .filter(|order| !order.tried && Some(order.ordered_at) != known)
    {
        entry.restart = Some(newer);
    }
    crate::store::hibernate::record(paths, entry.clone())?;
    clear_wake_pending(runtime, &entry.pane_id);
    Ok(())
}

pub fn record_hold_wake(
    paths: &crate::StatePaths,
    runtime: &crate::RuntimePaths,
    entry: &crate::store::hibernate::Entry,
    cause: WakeCause,
    input_bytes: Option<usize>,
) {
    let _guard = own_rest_lock(paths);
    let decided = matches!(cause, WakeCause::Key | WakeCause::Restart);
    let recorded = crate::store::hibernate::read(paths)
        .into_iter()
        .find(|own| {
            own.kind == entry.kind && own.agent_id == entry.agent_id && own.pane_id == entry.pane_id
        });
    let pending = active_wake_pending(runtime, &entry.pane_id, None, jiff::Timestamp::now())
        .filter(|pending| pending.kind == entry.kind && pending.agent_id == entry.agent_id);
    let orders = [
        recorded.as_ref().and_then(|own| own.restart.as_ref()),
        pending
            .as_ref()
            .and_then(|pending| pending.restart.as_ref()),
        entry.restart.as_ref(),
    ];
    let restart = orders
        .into_iter()
        .flatten()
        .find(|order| !order.tried)
        .or_else(|| orders.into_iter().flatten().next())
        .cloned();
    if decided
        || pending
            .as_ref()
            .is_none_or(|pending| pending.restart != restart)
    {
        let pid = std::process::id();
        record_wake_pending(
            runtime,
            &entry.pane_id,
            &entry.kind,
            &entry.agent_id,
            Some(pid),
            crate::proc::process_start_token(pid),
            false,
            restart,
        );
    }
    if decided {
        clear_pane_closing(paths, &entry.pane_id);
    }
    if recorded.is_some() {
        let _ = crate::store::hibernate::withdraw(paths, &entry.kind, &entry.agent_id);
    }
    if pending.is_some() {
        return;
    }
    crate::diag::hibernate::record(
        paths,
        &entry.pane_id,
        &entry.kind,
        &entry.agent_id,
        crate::diag::hibernate::WakeEvent {
            since: entry.since,
            reclaimed_bytes: entry.reclaimed_bytes,
            trigger: cause.as_str(),
            input_bytes,
            wake_ms: 0,
            focus_to_wake_ms: None,
            dwell: None,
            error: entry.wake_error.as_deref(),
        },
    );
}

pub fn take_over_rest(
    paths: &crate::StatePaths,
    kind: &AgentKind,
    agent_id: &AgentSessionId,
    pane: &PaneId,
) {
    let _guard = own_rest_lock(paths);
    let replaced = crate::store::hibernate::read(paths)
        .into_iter()
        .find(|entry| entry.kind == *kind && entry.agent_id == *agent_id && entry.pane_id != *pane);
    if let Some(replaced) = replaced {
        mark_pane_closing(paths, &replaced.pane_id);
        let _ = crate::store::hibernate::withdraw(paths, kind, agent_id);
    }
}

fn record_wake(
    paths: &crate::StatePaths,
    entry: &crate::store::hibernate::Entry,
    trigger: &str,
    wake_ms: u64,
    focus_to_wake_ms: Option<u64>,
    dwell: Option<&str>,
) {
    crate::diag::hibernate::record(
        paths,
        &entry.pane_id,
        &entry.kind,
        &entry.agent_id,
        crate::diag::hibernate::WakeEvent {
            since: entry.since,
            reclaimed_bytes: entry.reclaimed_bytes,
            trigger,
            input_bytes: None,
            wake_ms,
            focus_to_wake_ms,
            dwell,
            error: entry.wake_error.as_deref(),
        },
    );
}

#[cfg(test)]
mod tests;
