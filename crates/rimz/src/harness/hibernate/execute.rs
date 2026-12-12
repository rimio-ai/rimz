//! Detached-helper writes, outside the sidebar producer's path. The sidebar graph reaches this
//! file through `hibernate.rs`'s re-exports, so the sidebar store-write gate searches it.

use super::*;
use crate::harness::assist_log::{Assist, AssistRecord};
use crate::proc::cgroup::{self, CgroupErr, ReclaimReport};
use crate::store::hibernate::{Entry, Stage};

/// Stage requested by a caller of [`hibernate_agent`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum RequestedStage {
    /// Enter the first stage the host admits (swap if admitted, else unload).
    Auto,
    /// Enter the unloaded stage directly, thawing first if swap-frozen.
    Unload,
}

/// Stage entered by a successful [`hibernate_agent`] transaction.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum EnteredStage {
    Swap { reclaimed_bytes: u64 },
    Unloaded { reclaimed_bytes: u64 },
}

/// Result of attempting to hibernate one resolved agent.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum HibernateOutcome {
    Entered(EnteredStage),
    Refused(Hold),
}

/// Resolved target passed to [`hibernate_agent`].
pub struct HibernateTarget<'a> {
    pub agent: &'a AgentState,
    pub pane_id: &'a PaneId,
    pub root_pid: u32,
    pub focused: bool,
    pub project_root: &'a Path,
    pub label: &'a str,
    /// Why replaying the agent's recorded launch posture would refuse its resume
    /// (`launcher::swap::restart_posture`), read by the caller: this transaction is in the
    /// sidebar's import graph, which cannot reach the launch planner.
    pub replay_refusal: Option<&'a str>,
}

const UNLOAD_WAIT_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(20);
const UNLOAD_WAIT_POLL: std::time::Duration = std::time::Duration::from_millis(25);

fn unload_wait_timeout() -> std::time::Duration {
    #[cfg(any(test, feature = "testkit"))]
    if let Some(ms) = crate::utils::env::var("RIMZ_TEST_HIBERNATE_UNLOAD_TIMEOUT_MS")
        .ok()
        .and_then(|value| value.parse::<u64>().ok())
    {
        return std::time::Duration::from_millis(ms);
    }
    UNLOAD_WAIT_TIMEOUT
}

/// Shared hibernation/unload transaction for manual `rimz agents hibernate`
/// (`apply_clock = false`) and the automatic idle helper (`apply_clock = true`).
pub fn hibernate_agent(
    store: &Store,
    target: &HibernateTarget<'_>,
    config: &MachineConfig,
    stage: RequestedStage,
    apply_clock: bool,
    mut recheck: impl FnMut() -> Result<Option<(AgentState, bool)>, HibernateErr>,
) -> Result<HibernateOutcome, HibernateErr> {
    if !config.agents.hibernate.enabled() {
        return Ok(HibernateOutcome::Refused(Hold::Disabled));
    }
    // The producer's rows come from the published snapshot, which projects the budget park; a
    // manual row comes from the store, which never does.
    let with_park = |agent: &AgentState| AgentState {
        budget_park: crate::harness::budget::project_park(
            agent,
            store.runtime_paths(),
            Some(store.paths()),
            config,
            jiff::Timestamp::now(),
        ),
        ..agent.clone()
    };
    let manual_row;
    let manual_target;
    let target = if apply_clock {
        target
    } else {
        manual_row = with_park(target.agent);
        manual_target = HibernateTarget {
            agent: &manual_row,
            ..*target
        };
        &manual_target
    };
    let mut recheck = || {
        Ok(recheck()?.map(|(agent, focused)| match apply_clock {
            true => (agent, focused),
            false => (with_park(&agent), focused),
        }))
    };
    let keep_warm = SeatPolicy::load(config, Some(target.project_root));
    let policy = Policy::lenient(config, &keep_warm);
    let use_swap = matches!(stage, RequestedStage::Auto)
        && swap_admitted(store.runtime_paths(), &config.agents.hibernate);
    if use_swap {
        let schedule = config.agents.hibernate.swap_schedule()?;
        hibernate_swap_agent(
            store,
            target,
            &policy,
            schedule,
            apply_clock,
            &mut recheck,
            &mut ScopeView::probe,
            &mut cgroup::reclaim,
        )
    } else {
        let clock = if apply_clock {
            let Some(unload_after) = config.agents.hibernate.unload_after()? else {
                return Ok(HibernateOutcome::Refused(Hold::Disabled));
            };
            Some(unload_after)
        } else {
            None
        };
        hibernate_unload_agent(store, target, config, &policy, clock, &mut recheck)
    }
}

fn swap_admitted(runtime: &crate::RuntimePaths, config: &HibernateConfig) -> bool {
    if !cfg!(target_os = "linux") {
        return false;
    }
    if runtime
        .live_path("hibernate")
        .join("admission.json")
        .exists()
    {
        return Admission::read(runtime).available;
    }
    admit(config).is_ok_and(|admission| admission.available)
}

fn check_swap_holds(
    store: &Store,
    agent: &AgentState,
    pane_id: &PaneId,
    scope: &ScopeView,
    policy: &Policy,
    now: jiff::Timestamp,
    clock: Option<std::time::Duration>,
) -> Result<Option<Hold>, HibernateErr> {
    if crate::store::hibernate::read(store.paths())
        .iter()
        .any(|entry| entry.kind == agent.kind && entry.agent_id == agent.agent_id)
    {
        return Ok(Some(Hold::AlreadyHibernating));
    }
    Ok(swap_holds(
        store,
        agent,
        Some(pane_id),
        scope,
        policy,
        now,
        clock,
    )?)
}

#[allow(clippy::too_many_arguments)]
fn hibernate_swap_agent(
    store: &Store,
    target: &HibernateTarget<'_>,
    policy: &Policy,
    schedule: crate::config::Schedule,
    apply_clock: bool,
    recheck: &mut impl FnMut() -> Result<Option<(AgentState, bool)>, HibernateErr>,
    probe: &mut impl FnMut(&AgentKind, &WorkspaceId, u32, bool) -> ScopeView,
    reclaim: &mut impl FnMut(&ScopePath, u64) -> Result<ReclaimReport, CgroupErr>,
) -> Result<HibernateOutcome, HibernateErr> {
    let clock = apply_clock.then_some(schedule.after);
    let scope = probe(
        &target.agent.kind,
        &store.paths().workspace_id,
        target.root_pid,
        target.focused,
    );
    if let Some(hold) = check_swap_holds(
        store,
        target.agent,
        target.pane_id,
        &scope,
        policy,
        jiff::Timestamp::now(),
        clock,
    )? {
        return Ok(HibernateOutcome::Refused(hold));
    }
    let path = scope
        .scope
        .as_ref()
        .expect("check_swap_holds requires a cgroup scope");
    let provider_pid = scope.provider_pid;
    let entry = Entry {
        kind: target.agent.kind.clone(),
        agent_id: target.agent.agent_id.clone(),
        pane_id: target.pane_id.clone(),
        scope: path.as_path().to_owned(),
        provider_pid,
        frozen_at: jiff::Timestamp::now(),
        anon_at_freeze: 0,
        step: 0,
        wake_error: None,
        reclaimed_bytes: 0,
        stage: Stage::Swap,
        unloaded_at: None,
        wrapper_pid: None,
        wrapper_start: None,
    };
    let mut refused = None;
    let report = freeze_and_record_with(
        store.paths(),
        entry,
        path,
        schedule,
        || {
            let Some((fresh_agent, fresh_focused)) = recheck()? else {
                refused = Some(Hold::Ended);
                return Ok(false);
            };
            let fresh_scope = probe(
                &fresh_agent.kind,
                &store.paths().workspace_id,
                target.root_pid,
                fresh_focused,
            );
            if fresh_scope.scope.as_ref() != Some(path) || fresh_scope.provider_pid != provider_pid
            {
                refused = Some(Hold::ScopeChanged);
                return Ok(false);
            }
            if let Some(hold) = check_swap_holds(
                store,
                &fresh_agent,
                target.pane_id,
                &fresh_scope,
                policy,
                jiff::Timestamp::now(),
                clock,
            )? {
                refused = Some(hold);
                return Ok(false);
            }
            Ok(true)
        },
        |bytes| reclaim(path, bytes),
    )?;
    match report {
        Some(report) => Ok(HibernateOutcome::Entered(EnteredStage::Swap {
            reclaimed_bytes: report.before.saturating_sub(report.after),
        })),
        None => Ok(HibernateOutcome::Refused(
            refused.unwrap_or(Hold::AlreadyHibernating),
        )),
    }
}

fn check_unload_holds(
    store: &Store,
    target: &HibernateTarget<'_>,
    agent: &AgentState,
    focused: bool,
    config: &MachineConfig,
    policy: &Policy,
    clock: Option<std::time::Duration>,
) -> Result<Option<Hold>, HibernateErr> {
    let now = jiff::Timestamp::now();
    if crate::store::hibernate::read(store.paths())
        .iter()
        .any(|entry| {
            entry.kind == agent.kind
                && entry.agent_id == agent.agent_id
                && entry.stage().is_unload()
        })
    {
        return Ok(Some(Hold::AlreadyHibernating));
    }
    let snapshot = store.snapshot_cached().ok();
    let peers = snapshot
        .as_ref()
        .map(|snapshot| snapshot.agents.as_slice())
        .unwrap_or(&[]);
    let reads = RuntimeReads::new(store.runtime_paths()).with_session(
        snapshot
            .as_ref()
            .and_then(|snapshot| snapshot.pane_session_name.as_deref()),
        Some(store.paths()),
    );
    if let Some(hold) = common_holds(
        &reads,
        agent,
        peers,
        Some(target.pane_id),
        focused,
        policy,
        now,
        clock,
    ) {
        return Ok(Some(hold));
    }
    if !wrapper_control_socket_live(store.runtime_paths(), target.pane_id) {
        return Ok(Some(Hold::NoWrapper));
    }
    if agent.agent_id.is_provisional() {
        return Ok(Some(Hold::ProvisionalSession));
    }
    if !crate::agents::registry::session_resumable(agent.kind.as_str(), &agent.agent_id) {
        return Ok(Some(Hold::NotResumable));
    }
    if agent.turn_ended_at.is_none() {
        return Ok(Some(Hold::NoCompletedTurn));
    }
    if agent.is_child_session() {
        return Ok(Some(Hold::LaunchedChild));
    }
    if let Some(hold) = check_session_persistence(agent, target.root_pid) {
        return Ok(Some(hold));
    }
    let messages = store.list_messages()?;
    let runs = crate::harness::run::listing(store.paths()).map_err(StoreErr::from)?;
    if let Some(hold) = crate::harness::idle_stop::debt(store, &messages, &runs, agent)? {
        return Ok(Some(shared_hold(hold)));
    }
    if runs.iter().any(|run| {
        if run.status.is_terminal() {
            run.keep && run.matches_stopped_agent(agent)
        } else {
            run.matches_agent(agent)
        }
    }) {
        return Ok(Some(Hold::SupervisedRun));
    }
    if let Some(reason) =
        unload_resume_preflight(agent, config, target.project_root, target.replay_refusal)
    {
        return Ok(Some(Hold::ResumePreflight { reason }));
    }
    Ok(None)
}

fn proc_argv_lossy(pid: u32) -> Option<Vec<String>> {
    crate::proc::argv(pid).map(|argv| {
        argv.into_iter()
            .map(|arg| arg.to_string_lossy().into_owned())
            .collect()
    })
}

fn check_session_persistence(agent: &AgentState, root_pid: u32) -> Option<Hold> {
    let adapter = crate::agents::find_definition(agent.kind.as_str())?;
    if adapter.spec().launch.no_session_flags.is_empty() {
        return None;
    }
    let (_, provider_pid) = find_wrapper_and_provider_pid(root_pid);
    let provider_argv = provider_pid.and_then(proc_argv_lossy);
    session_persistence_hold_from_argv(agent.kind.as_str(), provider_argv.as_deref())
}

pub(in crate::harness) fn session_persistence_hold_from_argv(
    kind: &str,
    provider_argv: Option<&[String]>,
) -> Option<Hold> {
    let adapter = crate::agents::find_definition(kind)?;
    let flags = adapter.spec().launch.no_session_flags;
    if flags.is_empty() {
        return None;
    }
    let Some(argv) = provider_argv else {
        return Some(Hold::ResumePreflight {
            reason: "could not read running provider arguments to verify session persistence"
                .to_owned(),
        });
    };
    matching_no_session_flag(argv, flags).map(|flag| Hold::SessionPersistenceDisabled { flag })
}

fn matching_no_session_flag(provider_argv: &[String], flags: &[&str]) -> Option<String> {
    let argv = provider_argv_within(provider_argv);
    for token in argv
        .iter()
        .skip(1)
        .take_while(|token| token.as_str() != "--")
    {
        for &flag in flags {
            if token == flag
                || token
                    .strip_prefix(flag)
                    .is_some_and(|rest| rest.starts_with('='))
            {
                return Some(flag.to_owned());
            }
        }
    }
    None
}

/// The provider's own argv within a launch's: after the session step's `--`, wherever a scope,
/// sandbox, or login shell wraps the step, or past the scope, sandbox, and env prefixes of a
/// process the step has already replaced with the provider.
fn provider_argv_within(argv: &[String]) -> &[String] {
    if let Some(step) = argv
        .windows(2)
        .position(|pair| pair == ["agents", "session-step"])
        && let Some(end) = argv[step..].iter().position(|token| token == "--")
    {
        return &argv[step + end + 1..];
    }
    unwrap_launch_prefixes(argv)
}

fn unwrap_launch_prefixes(mut argv: &[String]) -> &[String] {
    while let Some(program) = argv.first() {
        let base = crate::proc::command::basename(program);
        if matches!(base, "systemd-run" | "bwrap") {
            let Some(pos) = argv[1..].iter().position(|token| token == "--") else {
                break;
            };
            argv = &argv[pos + 2..];
            continue;
        }
        if base == "env" {
            let mut idx = 1;
            while let Some(token) = argv.get(idx) {
                if token == "--" {
                    idx += 1;
                    break;
                }
                if token == "-u" || token == "-C" || token == "--unset" || token == "--chdir" {
                    idx += 2;
                    continue;
                }
                if token.starts_with('-') || token.contains('=') {
                    idx += 1;
                    continue;
                }
                break;
            }
            if idx < argv.len() {
                argv = &argv[idx..];
                continue;
            }
        }
        break;
    }
    argv
}

fn is_rimz_exec_argv(argv: &[String]) -> bool {
    let Some(program) = argv.first() else {
        return false;
    };
    if crate::proc::command::basename(program) != "rimz" {
        return false;
    }
    let before_double_dash: Vec<&str> = argv[1..]
        .iter()
        .map(String::as_str)
        .take_while(|token| *token != "--")
        .collect();
    before_double_dash
        .windows(2)
        .any(|pair| pair == ["agents", "exec"])
}

fn find_wrapper_and_provider_pid(root_pid: u32) -> (Option<u32>, Option<u32>) {
    if root_pid == 0 {
        return (None, None);
    }
    let mut pid = root_pid;
    for _ in 0..8 {
        if proc_argv_lossy(pid)
            .as_deref()
            .is_some_and(is_rimz_exec_argv)
        {
            let provider = crate::proc::command::sole_agent_child(
                crate::proc::children(pid),
                &crate::proc::cmdline,
            )
            .map(|(child, _)| child);
            return (Some(pid), provider);
        }
        let Some((child, _)) = crate::proc::command::sole_agent_child(
            crate::proc::children(pid),
            &crate::proc::cmdline,
        ) else {
            return (None, None);
        };
        pid = child;
    }
    (None, None)
}

fn unload_resume_preflight(
    agent: &AgentState,
    config: &MachineConfig,
    project_root: &Path,
    replay_refusal: Option<&str>,
) -> Option<String> {
    let cwd = agent
        .worktree_path
        .as_deref()
        .filter(|path| !path.is_empty())
        .map(Path::new)
        .unwrap_or(project_root);
    if !cwd.is_dir() {
        return Some(format!(
            "saved working directory {} does not exist",
            cwd.display()
        ));
    }
    if let Err(error) =
        crate::harness::resume_preflight::relaunch_login(agent, None, true, &config.accounts)
    {
        return Some(error.to_string());
    }
    if !crate::harness::resume_preflight::resume_session_present(agent) {
        return Some("saved provider conversation is missing or empty".to_owned());
    }
    if let Some(reason) = replay_refusal {
        return Some(reason.to_owned());
    }
    crate::harness::launch::preflight_agent_kind(project_root, agent.kind.as_str(), cwd)
        .err()
        .map(|error| error.to_string())
}

fn hibernate_unload_agent(
    store: &Store,
    target: &HibernateTarget<'_>,
    config: &MachineConfig,
    policy: &Policy,
    clock: Option<std::time::Duration>,
    recheck: &mut impl FnMut() -> Result<Option<(AgentState, bool)>, HibernateErr>,
) -> Result<HibernateOutcome, HibernateErr> {
    if let Some(hold) = check_unload_holds(
        store,
        target,
        target.agent,
        target.focused,
        config,
        policy,
        clock,
    )? {
        return Ok(HibernateOutcome::Refused(hold));
    }
    let (wrapper_pid, _) = find_wrapper_and_provider_pid(target.root_pid);
    let wrapper_start = wrapper_pid.and_then(crate::proc::process_start_token);
    let guard =
        crate::disk::lock::WorkspaceLock::acquire(&store.paths().lock_path("hibernate.lock"))
            .map_err(StoreErr::from)?;
    let Some((fresh_agent, fresh_focused)) = recheck()? else {
        return Ok(HibernateOutcome::Refused(Hold::Ended));
    };
    if let Some(hold) = check_unload_holds(
        store,
        target,
        &fresh_agent,
        fresh_focused,
        config,
        policy,
        clock,
    )? {
        return Ok(HibernateOutcome::Refused(hold));
    }
    let existing = crate::store::hibernate::read(store.paths())
        .into_iter()
        .find(|entry| entry.kind == fresh_agent.kind && entry.agent_id == fresh_agent.agent_id);
    let (prior_frozen_at, prior_reclaimed) = match existing {
        Some(entry) if entry.stage().is_unload() || entry.is_stripped_unload() => {
            return Ok(HibernateOutcome::Refused(Hold::AlreadyHibernating));
        }
        Some(entry) => {
            if let Ok(scope) =
                super::wake::recorded_scope(Path::new("/sys/fs/cgroup"), &entry.scope)
            {
                thaw_scope_if_present(&scope)?;
            }
            (Some(entry.frozen_at), entry.reclaimed_bytes)
        }
        None => (None, 0),
    };
    let entering = Entry {
        kind: fresh_agent.kind.clone(),
        agent_id: fresh_agent.agent_id.clone(),
        pane_id: target.pane_id.clone(),
        scope: PathBuf::new(),
        provider_pid: 0,
        frozen_at: prior_frozen_at.unwrap_or_else(jiff::Timestamp::now),
        anon_at_freeze: 0,
        step: 0,
        wake_error: None,
        reclaimed_bytes: prior_reclaimed,
        stage: Stage::Unloading,
        unloaded_at: None,
        wrapper_pid,
        wrapper_start,
    };
    let count_path = unload_count_path(
        store.runtime_paths(),
        &fresh_agent.kind,
        &fresh_agent.agent_id,
    );
    if clock.is_some() {
        let count = UnloadCount {
            kind: fresh_agent.kind.clone(),
            agent_id: fresh_agent.agent_id.clone(),
            label: target.label.to_owned(),
            idle_secs: jiff::Timestamp::now()
                .duration_since(rested_at(&fresh_agent))
                .as_secs()
                .max(0) as u64,
            prior_reclaimed,
        };
        if let Err(error) = crate::disk::atomic::write_temp_then_rename_cache(&count_path, &count) {
            tracing::warn!(%error, "could not record the automatic unload's assist");
        }
    } else {
        let _ = std::fs::remove_file(&count_path);
    }
    clear_pane_closing(store.paths(), target.pane_id);
    crate::store::hibernate::record(store.paths(), entering)?;
    if nudge_wrapper_control_socket(store.runtime_paths(), target.pane_id, b'u').is_err() {
        let _ = std::fs::remove_file(&count_path);
        let _ = crate::store::hibernate::withdraw(
            store.paths(),
            &fresh_agent.kind,
            &fresh_agent.agent_id,
        );
        return Ok(HibernateOutcome::Refused(Hold::WrapperNudgeFailed));
    }
    // Release hibernate.lock before polling so the wrapper can publish Stage::Unloaded
    // under the lock and concurrent wakes on other panes are never stalled.
    drop(guard);
    let deadline = std::time::Instant::now() + unload_wait_timeout();
    loop {
        let entry = crate::store::hibernate::read(store.paths())
            .into_iter()
            .find(|entry| entry.kind == fresh_agent.kind && entry.agent_id == fresh_agent.agent_id);
        match entry {
            Some(entry) if entry.stage() == Stage::Unloaded => {
                return Ok(HibernateOutcome::Entered(EnteredStage::Unloaded {
                    reclaimed_bytes: entry.reclaimed_bytes,
                }));
            }
            Some(entry) if entry.stage() == Stage::Unloading => {
                if let Some(pid) = entry.wrapper_pid
                    && crate::proc::process_liveness(pid, entry.wrapper_start.as_deref())
                        == crate::proc::ProcessLiveness::Dead
                {
                    let _lock = crate::disk::lock::WorkspaceLock::acquire(
                        &store.paths().lock_path("hibernate.lock"),
                    )
                    .map_err(StoreErr::from)?;
                    if crate::store::hibernate::read(store.paths())
                        .iter()
                        .any(|e| {
                            e.kind == fresh_agent.kind
                                && e.agent_id == fresh_agent.agent_id
                                && e.stage() == Stage::Unloading
                                && e.wrapper_pid == Some(pid)
                        })
                    {
                        let _ = std::fs::remove_file(&count_path);
                        let _ = crate::store::hibernate::withdraw(
                            store.paths(),
                            &fresh_agent.kind,
                            &fresh_agent.agent_id,
                        );
                        return Ok(HibernateOutcome::Refused(Hold::NoWrapper));
                    }
                    continue;
                }
                if std::time::Instant::now() >= deadline {
                    // Leave Stage::Unloading standing so the live wrapper finishes draining
                    // behind the hook fence and publishes Stage::Unloaded under hibernate.lock.
                    return Err(HibernateErr::UnloadTimeout);
                }
                std::thread::sleep(UNLOAD_WAIT_POLL);
            }
            _ => {
                return Ok(HibernateOutcome::Refused(Hold::NoWrapper));
            }
        }
    }
}

/// An automatic unload's assist, held from its request until its stage lands. The helper that
/// requested it and the wrapper that publishes it each try to claim it, so an unload that lands
/// after its requester timed out is still counted, and counted once.
#[derive(serde::Serialize, serde::Deserialize)]
struct UnloadCount {
    kind: AgentKind,
    agent_id: AgentSessionId,
    label: String,
    idle_secs: u64,
    prior_reclaimed: u64,
}

fn unload_count_path(
    runtime: &crate::RuntimePaths,
    kind: &AgentKind,
    agent_id: &AgentSessionId,
) -> PathBuf {
    runtime.live_path("hibernate").join(format!(
        "unload-count-{}.json",
        crate::store::sidecar::digest(kind.as_str(), agent_id.as_str())
    ))
}

/// The assist of the automatic unload that landed for `(kind, agent_id)` with
/// `reclaimed_bytes` on its entry, when this caller is the one to claim it: removing the
/// claim file is the claim, so of two callers only one appends.
pub fn claim_unload_assist(
    runtime: &crate::RuntimePaths,
    kind: &AgentKind,
    agent_id: &AgentSessionId,
    reclaimed_bytes: u64,
) -> Option<AssistRecord> {
    let path = unload_count_path(runtime, kind, agent_id);
    let count: UnloadCount = serde_json::from_slice(&std::fs::read(&path).ok()?).ok()?;
    std::fs::remove_file(&path).ok()?;
    Some(AssistRecord {
        at: jiff::Timestamp::now(),
        assist: Assist::Hibernate {
            kind: count.kind,
            agent_id: count.agent_id,
            label: count.label,
            idle_secs: count.idle_secs,
            frozen: false,
            unloaded: true,
            reclaimed_bytes: Some(reclaimed_bytes.saturating_sub(count.prior_reclaimed)),
            hold: None,
            error: None,
        },
    })
}

/// Publish `entry` as `Stage::Unloaded` under `hibernate.lock` only if a matching
/// `Stage::Unloading` entry for the same `(kind, agent_id, pane_id)` still stands.
/// Returns `Ok(true)` if published and `Ok(false)` if the unload was withdrawn first.
pub fn publish_unloaded_if_unloading(
    paths: &crate::StatePaths,
    entry: Entry,
) -> Result<bool, HibernateErr> {
    let _lock = crate::disk::lock::WorkspaceLock::acquire(&paths.lock_path("hibernate.lock"))
        .map_err(StoreErr::from)?;
    let still_unloading = crate::store::hibernate::read(paths).iter().any(|standing| {
        standing.kind == entry.kind
            && standing.agent_id == entry.agent_id
            && standing.pane_id == entry.pane_id
            && standing.stage() == Stage::Unloading
    });
    if !still_unloading {
        return Ok(false);
    }
    clear_pane_closing(paths, &entry.pane_id);
    crate::store::hibernate::record(paths, entry)?;
    Ok(true)
}

const BATCH_WALL_BOUND: std::time::Duration = std::time::Duration::from_secs(60);

pub fn run_batch(
    store: &Store,
    project_root: &Path,
    batch: &HibernateBatchRequest,
    config: &MachineConfig,
    replay_refusal: impl FnMut(&AgentState, &[AgentState]) -> Option<String>,
    refresh: impl FnMut() -> crate::store::snapshot::Result<crate::store::snapshot::SidebarSnapshot>,
) -> Result<(), HibernateErr> {
    run_batch_with(
        store,
        Some(project_root),
        batch,
        config,
        BATCH_WALL_BOUND,
        replay_refusal,
        refresh,
        |record| {
            crate::harness::assist_log::append(&record);
        },
        ScopeView::probe,
        cgroup::reclaim,
    )
}

fn resolve_room_project_root(explicit: Option<&Path>, store: &Store) -> Option<PathBuf> {
    explicit
        .filter(|path| !path.as_os_str().is_empty())
        .map(Path::to_path_buf)
        .or_else(|| {
            crate::workspace::record::read_optional(&store.paths().workspace_record)
                .ok()
                .flatten()
                .map(|record| record.project_root)
                .filter(|path| !path.as_os_str().is_empty())
        })
}

#[allow(clippy::too_many_arguments)]
pub(super) fn run_batch_with(
    store: &Store,
    project_root: Option<&Path>,
    batch: &HibernateBatchRequest,
    config: &MachineConfig,
    wall_bound: std::time::Duration,
    mut replay_refusal: impl FnMut(&AgentState, &[AgentState]) -> Option<String>,
    mut refresh: impl FnMut() -> crate::store::snapshot::Result<crate::store::snapshot::SidebarSnapshot>,
    mut append_assist: impl FnMut(AssistRecord),
    mut probe: impl FnMut(&AgentKind, &WorkspaceId, u32, bool) -> ScopeView,
    mut reclaim: impl FnMut(&ScopePath, u64) -> Result<ReclaimReport, CgroupErr>,
) -> Result<(), HibernateErr> {
    if batch.requests.is_empty() {
        return Ok(());
    }
    let Some(_batch_lock) =
        crate::disk::lock::WorkspaceLock::try_acquire(&store.paths().lock_path(BATCH_LOCK_NAME))
            .map_err(StoreErr::from)?
    else {
        return Ok(());
    };
    let admission = Admission::read(store.runtime_paths());
    if !config.agents.hibernate.enabled() || !admission.any_available() {
        return Ok(());
    }
    let mut verdicts = read_verdicts(store.runtime_paths());
    let Some(project_root) = resolve_room_project_root(project_root, store) else {
        let now = jiff::Timestamp::now();
        for request in &batch.requests {
            settle_batch_agent(
                store.runtime_paths(),
                &mut verdicts,
                None,
                request,
                now,
                now,
                BatchAgentOutcome::PrePlanRefused {
                    slot: request.stage.slot(),
                    reason: "room project root unavailable".into(),
                    agent_rested_at: None,
                    evaluated: false,
                },
                &mut append_assist,
            );
        }
        return Ok(());
    };
    let keep_warm = SeatPolicy::load(config, Some(&project_root));
    let policy = Policy::lenient(config, &keep_warm);
    let mut ordered: Vec<&HibernateHelperRequest> = batch.requests.iter().collect();
    ordered.sort_by_key(|request| request.stage);
    let started = std::time::Instant::now();
    for (index, request) in ordered.into_iter().enumerate() {
        if index > 0 && started.elapsed() >= wall_bound {
            break;
        }
        run_batch_agent(
            store,
            &project_root,
            &mut verdicts,
            request,
            config,
            &policy,
            &admission,
            batch.build_id.as_deref(),
            &mut replay_refusal,
            &mut refresh,
            &mut append_assist,
            &mut probe,
            &mut reclaim,
        );
    }
    Ok(())
}

pub(super) enum VerdictInput {
    Structural(StructuralIdentity),
    RestScoped,
    Transient {
        agent_rested_at: Option<jiff::Timestamp>,
    },
}

enum EnteredAssist {
    None,
    ClaimUnload { reclaimed_bytes: u64 },
    Swap { frozen: bool, reclaimed_bytes: u64 },
}

enum RefusalAssist {
    None,
    Hold,
    Error(String),
}

enum SlotDisposition {
    Entered {
        slot: StageSlot,
        assist: EnteredAssist,
    },
    Refused {
        slot: StageSlot,
        reason: String,
        class: VerdictInput,
        assist: RefusalAssist,
    },
}

struct AttemptedOutcome {
    label: String,
    idle_secs: u64,
    first: SlotDisposition,
    second: Option<SlotDisposition>,
}

enum BatchAgentOutcome {
    AlreadySuppressed,
    PrePlanRefused {
        slot: StageSlot,
        reason: String,
        agent_rested_at: Option<jiff::Timestamp>,
        evaluated: bool,
    },
    Attempted(Box<AttemptedOutcome>),
}

struct ClassifiedHold {
    reason: String,
    class: VerdictInput,
    assist: RefusalAssist,
}

fn classify_hold(
    slot: StageSlot,
    hold: &Hold,
    identity: &StructuralIdentity,
    agent_rested_at: jiff::Timestamp,
) -> ClassifiedHold {
    match (slot, hold) {
        (StageSlot::Unload, Hold::NoWrapper | Hold::SessionPersistenceDisabled { .. }) => {
            ClassifiedHold {
                reason: hold.reason(),
                class: VerdictInput::Structural(identity.clone()),
                assist: RefusalAssist::Hold,
            }
        }
        (StageSlot::Unload, Hold::SupervisedRun | Hold::ResumePreflight { .. }) => ClassifiedHold {
            reason: hold.reason(),
            class: VerdictInput::RestScoped,
            assist: RefusalAssist::Hold,
        },
        (StageSlot::Swap, Hold::NoScope) => ClassifiedHold {
            reason: "NoScope".into(),
            class: VerdictInput::Structural(identity.clone()),
            assist: RefusalAssist::Hold,
        },
        (StageSlot::Swap, Hold::ForeignProcess { .. }) => ClassifiedHold {
            reason: format!("{hold:?}"),
            class: VerdictInput::Transient {
                agent_rested_at: Some(agent_rested_at),
            },
            assist: RefusalAssist::Hold,
        },
        (_, hold) => ClassifiedHold {
            reason: format!("{hold:?}"),
            class: VerdictInput::Transient {
                agent_rested_at: Some(agent_rested_at),
            },
            assist: RefusalAssist::None,
        },
    }
}

struct UnloadAttempt {
    disposition: SlotDisposition,
    fallthrough_to_swap: bool,
}

#[allow(clippy::too_many_arguments)]
fn run_batch_agent(
    store: &Store,
    project_root: &Path,
    verdicts: &mut Verdicts,
    request: &HibernateHelperRequest,
    config: &MachineConfig,
    policy: &Policy,
    admission: &Admission,
    build_id: Option<&str>,
    replay_refusal: &mut impl FnMut(&AgentState, &[AgentState]) -> Option<String>,
    refresh: &mut impl FnMut()
        -> crate::store::snapshot::Result<crate::store::snapshot::SidebarSnapshot>,
    append_assist: &mut impl FnMut(AssistRecord),
    probe: &mut impl FnMut(&AgentKind, &WorkspaceId, u32, bool) -> ScopeView,
    reclaim: &mut impl FnMut(&ScopePath, u64) -> Result<ReclaimReport, CgroupErr>,
) {
    let recorded_at = jiff::Timestamp::now();
    let (outcome, live_agents) = execute_batch_agent(
        store,
        project_root,
        verdicts,
        request,
        config,
        policy,
        admission,
        build_id,
        recorded_at,
        replay_refusal,
        refresh,
        probe,
        reclaim,
    );
    let settled_at = jiff::Timestamp::now().max(recorded_at);
    settle_batch_agent(
        store.runtime_paths(),
        verdicts,
        live_agents.as_deref().map(Vec::as_slice),
        request,
        recorded_at,
        settled_at,
        outcome,
        append_assist,
    );
}

#[allow(clippy::too_many_arguments)]
fn execute_batch_agent(
    store: &Store,
    project_root: &Path,
    verdicts: &Verdicts,
    request: &HibernateHelperRequest,
    config: &MachineConfig,
    policy: &Policy,
    admission: &Admission,
    build_id: Option<&str>,
    now: jiff::Timestamp,
    replay_refusal: &mut impl FnMut(&AgentState, &[AgentState]) -> Option<String>,
    refresh: &mut impl FnMut()
        -> crate::store::snapshot::Result<crate::store::snapshot::SidebarSnapshot>,
    probe: &mut impl FnMut(&AgentKind, &WorkspaceId, u32, bool) -> ScopeView,
    reclaim: &mut impl FnMut(&ScopePath, u64) -> Result<ReclaimReport, CgroupErr>,
) -> (BatchAgentOutcome, Option<std::sync::Arc<Vec<AgentState>>>) {
    let snapshot = match refresh() {
        Ok(snapshot) => snapshot,
        Err(error) => {
            return (
                BatchAgentOutcome::PrePlanRefused {
                    slot: request.stage.slot(),
                    reason: error.to_string(),
                    agent_rested_at: None,
                    evaluated: false,
                },
                None,
            );
        }
    };
    let live_agents = Some(std::sync::Arc::clone(&snapshot.agents));
    let Some(agent) =
        crate::store::snapshot::find_agent(&snapshot.agents, &request.kind, &request.agent_id)
    else {
        return (
            BatchAgentOutcome::PrePlanRefused {
                slot: request.stage.slot(),
                reason: "agent missing from snapshot".into(),
                agent_rested_at: None,
                evaluated: false,
            },
            None,
        );
    };
    let agent_rested_at = rested_at(agent);
    if !snapshot.agent_panes.iter().any(|pane| {
        pane.kind == request.kind
            && pane.agent_id.as_ref() == Some(&request.agent_id)
            && pane.pane_id == request.pane_id
            && pane.pane_pid == Some(request.root_pid)
    }) {
        let suppressed = snapshot
            .agent_panes
            .iter()
            .find(|pane| {
                pane.kind == request.kind && pane.agent_id.as_ref() == Some(&request.agent_id)
            })
            .and_then(|pane| pane.pane_pid.map(|pid| (&pane.pane_id, pid)))
            .is_some_and(|(pane_id, pid)| {
                let identity = StructuralIdentity::from_agent(agent, pane_id, pid, build_id);
                verdicts
                    .get(&request.kind, &request.agent_id)
                    .is_some_and(|existing| {
                        existing.suppresses(request.stage.slot(), &identity, agent_rested_at, now)
                    })
            });
        let outcome = if suppressed {
            BatchAgentOutcome::AlreadySuppressed
        } else {
            BatchAgentOutcome::PrePlanRefused {
                slot: request.stage.slot(),
                reason: "pane or root pid changed".into(),
                agent_rested_at: Some(agent_rested_at),
                evaluated: false,
            }
        };
        return (outcome, live_agents);
    }
    let entries = crate::store::hibernate::read(store.paths());
    let entry = entries
        .iter()
        .find(|entry| entry.kind == request.kind && entry.agent_id == request.agent_id);
    let focused = pane_focused_in(
        store.runtime_paths(),
        Some(store.paths()),
        &snapshot,
        &request.pane_id,
    );
    let identity =
        StructuralIdentity::from_agent(agent, &request.pane_id, request.root_pid, build_id);
    let reads = RuntimeReads::with_verdicts(store.runtime_paths(), verdicts)
        .with_session(snapshot.pane_session_name.as_deref(), Some(store.paths()));
    let Some(action) = plan_agent_action(
        agent,
        &snapshot.agents,
        entry,
        &request.pane_id,
        focused,
        policy,
        admission,
        &reads,
        &identity,
        now,
    ) else {
        let outcome = if reads
            .verdict(&request.kind, &request.agent_id)
            .is_some_and(|existing| {
                existing.suppresses(request.stage.slot(), &identity, agent_rested_at, now)
            }) {
            BatchAgentOutcome::AlreadySuppressed
        } else {
            BatchAgentOutcome::PrePlanRefused {
                slot: request.stage.slot(),
                reason: "no longer due on re-plan".into(),
                agent_rested_at: Some(agent_rested_at),
                evaluated: true,
            }
        };
        return (outcome, live_agents);
    };
    let mut recheck = || {
        let fresh = refresh().map_err(StoreErr::from)?;
        let Some(fresh_agent) =
            crate::store::snapshot::find_agent(&fresh.agents, &request.kind, &request.agent_id)
        else {
            return Ok(None);
        };
        if !fresh.agent_panes.iter().any(|pane| {
            pane.kind == request.kind
                && pane.agent_id.as_ref() == Some(&request.agent_id)
                && pane.pane_id == request.pane_id
                && pane.pane_pid == Some(request.root_pid)
        }) {
            return Ok(None);
        }
        let fresh_focused = pane_focused_in(
            store.runtime_paths(),
            Some(store.paths()),
            &fresh,
            &request.pane_id,
        );
        Ok(Some((fresh_agent.clone(), fresh_focused)))
    };
    let peers = crate::address::addressable_agents(&snapshot);
    let label = crate::address::agent_handle(agent, &peers, false);
    let idle_secs = now.duration_since(agent_rested_at).as_secs().max(0) as u64;
    let (first, second) = match action {
        ProducerAction::Swap(swap) => (
            attempt_swap(
                store,
                project_root,
                request,
                agent,
                &label,
                focused,
                policy,
                &identity,
                agent_rested_at,
                swap,
                &mut recheck,
                probe,
                reclaim,
            ),
            None,
        ),
        ProducerAction::Unload => {
            let refusal = replay_refusal(agent, &snapshot.agents);
            let unload = attempt_unload(
                store,
                project_root,
                request,
                agent,
                &label,
                focused,
                config,
                &identity,
                agent_rested_at,
                refusal.as_deref(),
                &mut recheck,
            );
            let second = if unload.fallthrough_to_swap {
                let entries = crate::store::hibernate::read(store.paths());
                let entry = entries
                    .iter()
                    .find(|entry| entry.kind == request.kind && entry.agent_id == request.agent_id);
                let swap_reads = RuntimeReads::with_verdicts(store.runtime_paths(), verdicts)
                    .with_session(snapshot.pane_session_name.as_deref(), Some(store.paths()));
                plan_swap_action(
                    agent,
                    &snapshot.agents,
                    entry,
                    &request.pane_id,
                    focused,
                    policy,
                    admission,
                    &swap_reads,
                    &identity,
                    now,
                )
                .map(|swap| {
                    attempt_swap(
                        store,
                        project_root,
                        request,
                        agent,
                        &label,
                        focused,
                        policy,
                        &identity,
                        agent_rested_at,
                        swap,
                        &mut recheck,
                        probe,
                        reclaim,
                    )
                })
            } else {
                None
            };
            (unload.disposition, second)
        }
    };
    (
        BatchAgentOutcome::Attempted(Box::new(AttemptedOutcome {
            label,
            idle_secs,
            first,
            second,
        })),
        live_agents,
    )
}

#[allow(clippy::too_many_arguments)]
fn attempt_unload(
    store: &Store,
    project_root: &Path,
    request: &HibernateHelperRequest,
    agent: &AgentState,
    label: &str,
    focused: bool,
    config: &MachineConfig,
    identity: &StructuralIdentity,
    agent_rested_at: jiff::Timestamp,
    replay_refusal: Option<&str>,
    recheck: &mut impl FnMut() -> Result<Option<(AgentState, bool)>, HibernateErr>,
) -> UnloadAttempt {
    let target = HibernateTarget {
        agent,
        pane_id: &request.pane_id,
        root_pid: request.root_pid,
        focused,
        project_root,
        label,
        replay_refusal,
    };
    match hibernate_agent(
        store,
        &target,
        config,
        RequestedStage::Unload,
        true,
        recheck,
    ) {
        Ok(HibernateOutcome::Entered(EnteredStage::Unloaded { reclaimed_bytes })) => {
            UnloadAttempt {
                disposition: SlotDisposition::Entered {
                    slot: StageSlot::Unload,
                    assist: EnteredAssist::ClaimUnload { reclaimed_bytes },
                },
                fallthrough_to_swap: false,
            }
        }
        Ok(HibernateOutcome::Entered(EnteredStage::Swap { .. })) => UnloadAttempt {
            disposition: SlotDisposition::Entered {
                slot: StageSlot::Swap,
                assist: EnteredAssist::None,
            },
            fallthrough_to_swap: false,
        },
        Ok(HibernateOutcome::Refused(hold)) => {
            let classified = classify_hold(StageSlot::Unload, &hold, identity, agent_rested_at);
            UnloadAttempt {
                disposition: SlotDisposition::Refused {
                    slot: StageSlot::Unload,
                    reason: classified.reason,
                    class: classified.class,
                    assist: classified.assist,
                },
                fallthrough_to_swap: true,
            }
        }
        Err(error) => {
            tracing::debug!(%error, agent_id = %request.agent_id, "hibernation unload failed");
            let reason = error.to_string();
            UnloadAttempt {
                disposition: SlotDisposition::Refused {
                    slot: StageSlot::Unload,
                    reason: reason.clone(),
                    class: VerdictInput::Transient {
                        agent_rested_at: Some(agent_rested_at),
                    },
                    assist: RefusalAssist::Error(reason),
                },
                fallthrough_to_swap: false,
            }
        }
    }
}

#[allow(clippy::too_many_arguments)]
fn attempt_swap(
    store: &Store,
    project_root: &Path,
    request: &HibernateHelperRequest,
    agent: &AgentState,
    label: &str,
    focused: bool,
    policy: &Policy,
    identity: &StructuralIdentity,
    agent_rested_at: jiff::Timestamp,
    swap: SwapAction,
    recheck: &mut impl FnMut() -> Result<Option<(AgentState, bool)>, HibernateErr>,
    probe: &mut impl FnMut(&AgentKind, &WorkspaceId, u32, bool) -> ScopeView,
    reclaim: &mut impl FnMut(&ScopePath, u64) -> Result<ReclaimReport, CgroupErr>,
) -> SlotDisposition {
    let Some(schedule) = policy.swap_schedule else {
        return SlotDisposition::Refused {
            slot: StageSlot::Swap,
            reason: "swap schedule unavailable".into(),
            class: VerdictInput::Transient {
                agent_rested_at: Some(agent_rested_at),
            },
            assist: RefusalAssist::None,
        };
    };
    match swap {
        SwapAction::Freeze => {
            let target = HibernateTarget {
                agent,
                pane_id: &request.pane_id,
                root_pid: request.root_pid,
                focused,
                project_root,
                label,
                replay_refusal: None,
            };
            match hibernate_swap_agent(
                store, &target, policy, schedule, true, recheck, probe, reclaim,
            ) {
                Ok(HibernateOutcome::Entered(EnteredStage::Swap { reclaimed_bytes })) => {
                    SlotDisposition::Entered {
                        slot: StageSlot::Swap,
                        assist: EnteredAssist::Swap {
                            frozen: true,
                            reclaimed_bytes,
                        },
                    }
                }
                Ok(HibernateOutcome::Entered(EnteredStage::Unloaded { .. })) => {
                    SlotDisposition::Entered {
                        slot: StageSlot::Unload,
                        assist: EnteredAssist::None,
                    }
                }
                Ok(HibernateOutcome::Refused(hold)) => {
                    let classified =
                        classify_hold(StageSlot::Swap, &hold, identity, agent_rested_at);
                    SlotDisposition::Refused {
                        slot: StageSlot::Swap,
                        reason: classified.reason,
                        class: classified.class,
                        assist: classified.assist,
                    }
                }
                Err(error) => {
                    tracing::debug!(%error, agent_id = %request.agent_id, "hibernation freeze failed");
                    swap_error_disposition(&error, agent_rested_at)
                }
            }
        }
        SwapAction::Deepen { .. } => {
            let Some(entry) = crate::store::hibernate::read(store.paths())
                .into_iter()
                .find(|entry| entry.kind == request.kind && entry.agent_id == request.agent_id)
            else {
                return SlotDisposition::Refused {
                    slot: StageSlot::Swap,
                    reason: "hibernation entry withdrawn".into(),
                    class: VerdictInput::Transient {
                        agent_rested_at: Some(agent_rested_at),
                    },
                    assist: RefusalAssist::None,
                };
            };
            let path = match super::wake::recorded_scope(Path::new("/sys/fs/cgroup"), &entry.scope)
            {
                Ok(path) => path,
                Err(error) => {
                    tracing::debug!(%error, agent_id = %request.agent_id, "hibernation recorded scope failed");
                    return swap_error_disposition(&error, agent_rested_at);
                }
            };
            match deepen_and_record_with(
                store.paths(),
                &entry,
                &path,
                schedule,
                jiff::Timestamp::now(),
                |bytes| reclaim(&path, bytes),
            ) {
                Ok(None) => SlotDisposition::Refused {
                    slot: StageSlot::Swap,
                    reason: "deepen skipped".into(),
                    class: VerdictInput::Transient {
                        agent_rested_at: Some(agent_rested_at),
                    },
                    assist: RefusalAssist::None,
                },
                Ok(Some(report)) => SlotDisposition::Entered {
                    slot: StageSlot::Swap,
                    assist: EnteredAssist::Swap {
                        frozen: false,
                        reclaimed_bytes: report.before.saturating_sub(report.after),
                    },
                },
                Err(error) => {
                    tracing::debug!(%error, agent_id = %request.agent_id, "hibernation deepen failed");
                    swap_error_disposition(&error, agent_rested_at)
                }
            }
        }
    }
}

fn swap_error_disposition(
    error: &HibernateErr,
    agent_rested_at: jiff::Timestamp,
) -> SlotDisposition {
    SlotDisposition::Refused {
        slot: StageSlot::Swap,
        reason: swap_error_reason(error),
        class: VerdictInput::Transient {
            agent_rested_at: Some(agent_rested_at),
        },
        assist: RefusalAssist::Error(error.to_string()),
    }
}

#[allow(clippy::too_many_arguments)]
fn settle_batch_agent(
    runtime: &crate::RuntimePaths,
    verdicts: &mut Verdicts,
    live_agents: Option<&[AgentState]>,
    request: &HibernateHelperRequest,
    recorded_at: jiff::Timestamp,
    settled_at: jiff::Timestamp,
    outcome: BatchAgentOutcome,
    append_assist: &mut impl FnMut(AssistRecord),
) {
    match outcome {
        BatchAgentOutcome::AlreadySuppressed => {}
        BatchAgentOutcome::PrePlanRefused {
            slot,
            reason,
            agent_rested_at,
            evaluated,
        } => {
            let latched = verdicts
                .get(&request.kind, &request.agent_id)
                .and_then(|record| record.slot(slot))
                .is_some_and(|standing| {
                    standing.is_latch() && request.planned_past != Some(standing.recorded_at)
                });
            if !evaluated && latched {
                return;
            }
            settle_slot(
                runtime,
                verdicts,
                live_agents,
                request,
                "",
                0,
                recorded_at,
                settled_at,
                SlotDisposition::Refused {
                    slot,
                    reason,
                    class: VerdictInput::Transient { agent_rested_at },
                    assist: RefusalAssist::None,
                },
                append_assist,
            );
        }
        BatchAgentOutcome::Attempted(attempted) => {
            let AttemptedOutcome {
                label,
                idle_secs,
                first,
                second,
            } = *attempted;
            settle_slot(
                runtime,
                verdicts,
                live_agents,
                request,
                &label,
                idle_secs,
                recorded_at,
                settled_at,
                first,
                append_assist,
            );
            if let Some(second) = second {
                settle_slot(
                    runtime,
                    verdicts,
                    live_agents,
                    request,
                    &label,
                    idle_secs,
                    recorded_at,
                    settled_at,
                    second,
                    append_assist,
                );
            }
        }
    }
}

#[allow(clippy::too_many_arguments)]
fn settle_slot(
    runtime: &crate::RuntimePaths,
    verdicts: &mut Verdicts,
    live_agents: Option<&[AgentState]>,
    request: &HibernateHelperRequest,
    label: &str,
    idle_secs: u64,
    recorded_at: jiff::Timestamp,
    settled_at: jiff::Timestamp,
    disposition: SlotDisposition,
    append_assist: &mut impl FnMut(AssistRecord),
) {
    match disposition {
        SlotDisposition::Entered { slot, assist } => {
            clear_verdict_in(
                runtime,
                verdicts,
                live_agents,
                &request.kind,
                &request.agent_id,
                slot,
            );
            match assist {
                EnteredAssist::None => {}
                EnteredAssist::ClaimUnload { reclaimed_bytes } => {
                    if let Some(record) = claim_unload_assist(
                        runtime,
                        &request.kind,
                        &request.agent_id,
                        reclaimed_bytes,
                    ) {
                        append_assist(record);
                    }
                }
                EnteredAssist::Swap {
                    frozen,
                    reclaimed_bytes,
                } => {
                    append_assist(AssistRecord {
                        at: jiff::Timestamp::now(),
                        assist: Assist::Hibernate {
                            kind: request.kind.clone(),
                            agent_id: request.agent_id.clone(),
                            label: label.to_owned(),
                            idle_secs,
                            frozen,
                            unloaded: false,
                            reclaimed_bytes: Some(reclaimed_bytes),
                            hold: None,
                            error: None,
                        },
                    });
                }
            }
        }
        SlotDisposition::Refused {
            slot,
            reason,
            class,
            assist,
        } => {
            let append = record_verdict_in(
                runtime,
                verdicts,
                live_agents,
                &request.kind,
                &request.agent_id,
                slot,
                &reason,
                class,
                !matches!(assist, RefusalAssist::None),
                recorded_at,
                settled_at,
            );
            if !append {
                return;
            }
            let error = match assist {
                RefusalAssist::None => return,
                RefusalAssist::Hold => None,
                RefusalAssist::Error(error) => Some(error),
            };
            append_assist(AssistRecord {
                at: jiff::Timestamp::now(),
                assist: Assist::Hibernate {
                    kind: request.kind.clone(),
                    agent_id: request.agent_id.clone(),
                    label: label.to_owned(),
                    idle_secs,
                    frozen: false,
                    unloaded: false,
                    reclaimed_bytes: None,
                    hold: Some(reason),
                    error,
                },
            });
        }
    }
}

fn swap_error_reason(error: &HibernateErr) -> String {
    if matches!(error, HibernateErr::Cgroup(CgroupErr::FreezeTimeout)) {
        "FreezeTimeout".into()
    } else {
        error.to_string()
    }
}

fn prune_verdicts(verdicts: &mut Verdicts, live_agents: Option<&[AgentState]>) {
    let Some(agents) = live_agents else {
        return;
    };
    if verdicts.0.is_empty() {
        return;
    }
    let live_keys: std::collections::HashSet<String> = agents
        .iter()
        .map(|agent| verdict_key(&agent.kind, &agent.agent_id))
        .collect();
    verdicts.0.retain(|key, _| live_keys.contains(key));
}

fn write_verdicts(runtime: &crate::RuntimePaths, verdicts: &Verdicts) {
    let path = verdicts_path(runtime);
    if verdicts.is_empty() {
        let _ = std::fs::remove_file(&path);
    } else if let Err(error) = crate::disk::atomic::write_temp_then_rename_cache(&path, verdicts) {
        tracing::debug!(%error, "failed to record hibernation verdicts");
    }
}

#[allow(clippy::too_many_arguments)]
fn record_verdict_in(
    runtime: &crate::RuntimePaths,
    verdicts: &mut Verdicts,
    live_agents: Option<&[AgentState]>,
    kind: &AgentKind,
    agent_id: &AgentSessionId,
    slot: StageSlot,
    reason: &str,
    input: VerdictInput,
    assist_bearing: bool,
    recorded_at: jiff::Timestamp,
    settled_at: jiff::Timestamp,
) -> bool {
    let key = verdict_key(kind, agent_id);
    let record = verdicts.0.entry(key).or_default();
    let target = record.slot_mut(slot);
    let previous_assisted = target
        .as_ref()
        .and_then(|prev| prev.assisted_reason.as_deref());
    let should_append_assist = assist_bearing && previous_assisted != Some(reason);
    let assisted_reason = if assist_bearing {
        Some(reason.to_owned())
    } else {
        target
            .as_ref()
            .and_then(|prev| prev.assisted_reason.clone())
    };
    let class = match input {
        VerdictInput::Structural(identity) => VerdictClass::Structural { identity },
        VerdictInput::RestScoped => VerdictClass::RestScoped,
        VerdictInput::Transient { agent_rested_at } => {
            let attempts = match target.as_ref() {
                Some(StageVerdict {
                    recorded_at: prev_recorded_at,
                    class: VerdictClass::Transient { attempts, .. },
                    ..
                }) if agent_rested_at.is_none_or(|rested| *prev_recorded_at >= rested) => {
                    attempts.saturating_add(1)
                }
                _ => 1,
            };
            let retry_at = settled_at
                .checked_add(transient_backoff(attempts))
                .unwrap_or(jiff::Timestamp::MAX);
            VerdictClass::Transient { attempts, retry_at }
        }
    };
    let next = StageVerdict {
        reason: reason.to_owned(),
        assisted_reason,
        recorded_at,
        class,
    };
    if target.as_ref() != Some(&next) {
        *target = Some(next);
        prune_verdicts(verdicts, live_agents);
        write_verdicts(runtime, verdicts);
    }
    should_append_assist
}

fn clear_verdict_in(
    runtime: &crate::RuntimePaths,
    verdicts: &mut Verdicts,
    live_agents: Option<&[AgentState]>,
    kind: &AgentKind,
    agent_id: &AgentSessionId,
    slot: StageSlot,
) {
    let key = verdict_key(kind, agent_id);
    let Some(record) = verdicts.0.get_mut(&key) else {
        return;
    };
    if record.slot(slot).is_none() {
        return;
    }
    *record.slot_mut(slot) = None;
    if record.is_empty() {
        verdicts.0.remove(&key);
    }
    prune_verdicts(verdicts, live_agents);
    write_verdicts(runtime, verdicts);
}

#[cfg(feature = "testkit")]
pub(super) fn seed_structural_swap_verdicts<'a>(
    runtime: &crate::RuntimePaths,
    targets: impl IntoIterator<Item = (&'a AgentState, &'a PaneId, u32)>,
    build_id: Option<&str>,
    now: jiff::Timestamp,
) {
    let mut verdicts = read_verdicts(runtime);
    for (agent, pane_id, pane_pid) in targets {
        let identity = StructuralIdentity::from_agent(agent, pane_id, pane_pid, build_id);
        let record = verdicts
            .0
            .entry(verdict_key(&agent.kind, &agent.agent_id))
            .or_default();
        record.swap = Some(StageVerdict {
            reason: "NoScope".to_owned(),
            assisted_reason: Some("NoScope".to_owned()),
            recorded_at: now,
            class: VerdictClass::Structural { identity },
        });
    }
    write_verdicts(runtime, &verdicts);
}

#[cfg(test)]
pub(super) fn record_verdict_slot(
    runtime: &crate::RuntimePaths,
    kind: &AgentKind,
    agent_id: &AgentSessionId,
    slot: StageSlot,
    reason: &str,
    input: VerdictInput,
    now: jiff::Timestamp,
) -> bool {
    let mut verdicts = read_verdicts(runtime);
    record_verdict_in(
        runtime,
        &mut verdicts,
        None,
        kind,
        agent_id,
        slot,
        reason,
        input,
        true,
        now,
        now,
    )
}

#[cfg(test)]
pub(super) fn clear_verdict_slot(
    runtime: &crate::RuntimePaths,
    kind: &AgentKind,
    agent_id: &AgentSessionId,
    slot: StageSlot,
) {
    let mut verdicts = read_verdicts(runtime);
    clear_verdict_in(runtime, &mut verdicts, None, kind, agent_id, slot);
}

fn pane_focused_in(
    runtime: &crate::RuntimePaths,
    paths: Option<&crate::StatePaths>,
    snapshot: &crate::store::snapshot::SidebarSnapshot,
    pane: &PaneId,
) -> bool {
    snapshot.focused_pane.as_ref() == Some(pane)
        || pane_focus_anchor_active(runtime, snapshot.pane_session_name.as_deref(), paths, pane)
}

fn freeze_and_record_with(
    paths: &crate::StatePaths,
    mut entry: Entry,
    scope: &ScopePath,
    schedule: crate::config::Schedule,
    recheck: impl FnOnce() -> Result<bool, HibernateErr>,
    reclaim: impl FnOnce(u64) -> Result<ReclaimReport, CgroupErr>,
) -> Result<Option<ReclaimReport>, HibernateErr> {
    let _guard = crate::disk::lock::WorkspaceLock::acquire(&paths.lock_path("hibernate.lock"))
        .map_err(StoreErr::from)?;
    if !recheck()? {
        return Ok(None);
    }
    cgroup::freeze(scope)?;
    let result = (|| {
        entry.anon_at_freeze = cgroup::memory_stat(scope)?.anon;
        let report = reclaim(
            entry
                .anon_at_freeze
                .saturating_sub(schedule.target(entry.anon_at_freeze, 0)),
        )?;
        entry.reclaimed_bytes = report.before.saturating_sub(report.after);
        entry.frozen_at = jiff::Timestamp::now();
        crate::store::hibernate::record(paths, entry)?;
        Ok(Some(report))
    })();
    if result.is_err()
        && let Err(error) = cgroup::thaw(scope)
    {
        tracing::warn!(%error, "failed to thaw after unsuccessful hibernation");
    }
    result
}

fn deepen_and_record_with(
    paths: &crate::StatePaths,
    expected: &Entry,
    scope: &ScopePath,
    schedule: crate::config::Schedule,
    now: jiff::Timestamp,
    reclaim: impl FnOnce(u64) -> Result<ReclaimReport, CgroupErr>,
) -> Result<Option<ReclaimReport>, HibernateErr> {
    let _guard = crate::disk::lock::WorkspaceLock::acquire(&paths.lock_path("hibernate.lock"))
        .map_err(StoreErr::from)?;
    let Some(mut entry) = crate::store::hibernate::read(paths)
        .into_iter()
        .find(|entry| entry.kind == expected.kind && entry.agent_id == expected.agent_id)
    else {
        return Ok(None);
    };
    if entry.scope != expected.scope || entry.frozen_at != expected.frozen_at {
        return Ok(None);
    }
    if !super::wake::is_frozen(scope)? {
        crate::store::hibernate::withdraw(paths, &entry.kind, &entry.agent_id)?;
        return Ok(None);
    }
    let Some(step) = next_step(&entry, schedule, now) else {
        return Ok(None);
    };
    let anon = cgroup::memory_stat(scope)?.anon;
    let report = reclaim(anon.saturating_sub(schedule.target(entry.anon_at_freeze, step)))?;
    if !super::wake::is_frozen(scope)? {
        crate::store::hibernate::withdraw(paths, &entry.kind, &entry.agent_id)?;
        return Ok(None);
    }
    entry.step = step;
    entry.reclaimed_bytes = entry
        .reclaimed_bytes
        .saturating_add(report.before.saturating_sub(report.after));
    crate::store::hibernate::record(paths, entry)?;
    Ok(Some(report))
}

fn thaw_scope_if_present(scope: &cgroup::ScopePath) -> Result<(), cgroup::CgroupErr> {
    thaw_scope_if_present_with(scope, cgroup::thaw)
}

fn thaw_scope_if_present_with(
    scope: &cgroup::ScopePath,
    thaw_scope: impl FnOnce(&cgroup::ScopePath) -> Result<(), cgroup::CgroupErr>,
) -> Result<(), cgroup::CgroupErr> {
    match thaw_scope(scope) {
        Err(cgroup::CgroupErr::Io(err))
            if err.kind() == std::io::ErrorKind::NotFound
                && matches!(scope.as_path().try_exists(), Ok(false)) =>
        {
            Ok(())
        }
        other => other,
    }
}

#[cfg(all(test, target_os = "linux"))]
mod tests;
