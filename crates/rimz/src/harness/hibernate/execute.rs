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
        hibernate_swap_agent(store, target, &policy, schedule, apply_clock, &mut recheck)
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

fn hibernate_swap_agent(
    store: &Store,
    target: &HibernateTarget<'_>,
    policy: &Policy,
    schedule: crate::config::Schedule,
    apply_clock: bool,
    recheck: &mut impl FnMut() -> Result<Option<(AgentState, bool)>, HibernateErr>,
) -> Result<HibernateOutcome, HibernateErr> {
    hibernate_swap_agent_with(
        store,
        target,
        policy,
        schedule,
        apply_clock,
        recheck,
        &mut ScopeView::probe,
        &mut cgroup::reclaim,
    )
}

#[allow(clippy::too_many_arguments)]
fn hibernate_swap_agent_with(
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
                refused = Some(Hold::NoScope);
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
    let peers = store
        .snapshot_cached()
        .map(|snapshot| snapshot.agents)
        .unwrap_or_default();
    if let Some(hold) = common_holds(
        store.runtime_paths(),
        agent,
        &peers,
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
            let provider =
                crate::proc::sole_agent_child(crate::proc::children(pid), &crate::proc::cmdline)
                    .map(|(child, _)| child);
            return (Some(pid), provider);
        }
        let Some((child, _)) =
            crate::proc::sole_agent_child(crate::proc::children(pid), &crate::proc::cmdline)
        else {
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
                && scope.as_path().try_exists().unwrap_or(false)
            {
                cgroup::thaw(&scope)?;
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
        return Ok(HibernateOutcome::Refused(Hold::NoWrapper));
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

pub fn run_request(
    store: &Store,
    project_root: &Path,
    snapshot: &crate::store::snapshot::SidebarSnapshot,
    request: &HibernateHelperRequest,
    config: &MachineConfig,
    replay_refusal: Option<&str>,
    refresh: impl FnMut() -> crate::store::snapshot::Result<crate::store::snapshot::SidebarSnapshot>,
) -> Result<(), HibernateErr> {
    run_request_with(
        store,
        Some(project_root),
        snapshot,
        request,
        config,
        replay_refusal,
        refresh,
        |record| {
            crate::harness::assist_log::append(&record);
        },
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
pub(super) fn run_request_with(
    store: &Store,
    project_root: Option<&Path>,
    snapshot: &crate::store::snapshot::SidebarSnapshot,
    request: &HibernateHelperRequest,
    config: &MachineConfig,
    replay_refusal: Option<&str>,
    refresh: impl FnMut() -> crate::store::snapshot::Result<crate::store::snapshot::SidebarSnapshot>,
    append_assist: impl FnMut(AssistRecord),
) -> Result<(), HibernateErr> {
    run_request_with_swap(
        store,
        project_root,
        snapshot,
        request,
        config,
        replay_refusal,
        refresh,
        append_assist,
        ScopeView::probe,
        cgroup::reclaim,
    )
}

#[allow(clippy::too_many_arguments)]
pub(super) fn run_request_with_swap(
    store: &Store,
    project_root: Option<&Path>,
    snapshot: &crate::store::snapshot::SidebarSnapshot,
    request: &HibernateHelperRequest,
    config: &MachineConfig,
    replay_refusal: Option<&str>,
    mut refresh: impl FnMut() -> crate::store::snapshot::Result<crate::store::snapshot::SidebarSnapshot>,
    mut append_assist: impl FnMut(AssistRecord),
    mut probe: impl FnMut(&AgentKind, &WorkspaceId, u32, bool) -> ScopeView,
    mut reclaim: impl FnMut(&ScopePath, u64) -> Result<ReclaimReport, CgroupErr>,
) -> Result<(), HibernateErr> {
    let admission = Admission::read(store.runtime_paths());
    if !config.agents.hibernate.enabled() || !admission.any_available() {
        return Ok(());
    }
    let Some(project_root) = resolve_room_project_root(project_root, store) else {
        return Ok(());
    };
    let keep_warm = SeatPolicy::load(config, Some(&project_root));
    let policy = Policy::lenient(config, &keep_warm);
    let Some(agent) =
        crate::store::snapshot::find_agent(&snapshot.agents, &request.kind, &request.agent_id)
    else {
        return Ok(());
    };
    if !snapshot.agent_panes.iter().any(|pane| {
        pane.kind == request.kind
            && pane.agent_id.as_ref() == Some(&request.agent_id)
            && pane.pane_id == request.pane_id
            && pane.pane_pid == Some(request.root_pid)
    }) {
        return Ok(());
    }
    let entries = crate::store::hibernate::read(store.paths());
    let entry = entries
        .iter()
        .find(|entry| entry.kind == request.kind && entry.agent_id == request.agent_id);
    let focused = pane_focused(store.runtime_paths(), snapshot, &request.pane_id);
    let now = jiff::Timestamp::now();
    let Some(action) = plan_agent_action(
        agent,
        &snapshot.agents,
        entry,
        &request.pane_id,
        focused,
        &policy,
        &admission,
        store.runtime_paths(),
        now,
    ) else {
        return Ok(());
    };
    let target = HibernateTarget {
        agent,
        pane_id: &request.pane_id,
        root_pid: request.root_pid,
        focused,
        project_root: &project_root,
        label: &request.label,
        replay_refusal,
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
        let fresh_focused = pane_focused(store.runtime_paths(), &fresh, &request.pane_id);
        Ok(Some((fresh_agent.clone(), fresh_focused)))
    };
    let idle_secs = now.duration_since(rested_at(agent)).as_secs().max(0) as u64;
    let swap = match action {
        ProducerAction::Swap(swap) => swap,
        ProducerAction::Unload => {
            match hibernate_agent(
                store,
                &target,
                config,
                RequestedStage::Unload,
                true,
                &mut recheck,
            ) {
                Ok(HibernateOutcome::Entered(EnteredStage::Unloaded { reclaimed_bytes })) => {
                    clear_hold_pacing(store.runtime_paths(), &request.kind, &request.agent_id);
                    if let Some(assist) = claim_unload_assist(
                        store.runtime_paths(),
                        &request.kind,
                        &request.agent_id,
                        reclaimed_bytes,
                    ) {
                        append_assist(assist);
                    }
                    return Ok(());
                }
                Ok(HibernateOutcome::Refused(
                    hold @ (Hold::NoWrapper
                    | Hold::SessionPersistenceDisabled { .. }
                    | Hold::SupervisedRun
                    | Hold::ResumePreflight { .. }),
                )) => {
                    report_hold_with(
                        store.runtime_paths(),
                        request,
                        &hold.reason(),
                        None,
                        &mut append_assist,
                    );
                    record_unload_refusal(
                        store.runtime_paths(),
                        &request.kind,
                        &request.agent_id,
                        now,
                    );
                    // A refused unload may have thawed and withdrawn a swap entry.
                    let entries = crate::store::hibernate::read(store.paths());
                    let entry = entries.iter().find(|entry| {
                        entry.kind == request.kind && entry.agent_id == request.agent_id
                    });
                    let Some(swap) = plan_swap_action(
                        agent,
                        &snapshot.agents,
                        entry,
                        &request.pane_id,
                        focused,
                        &policy,
                        &admission,
                        store.runtime_paths(),
                        now,
                    ) else {
                        return Ok(());
                    };
                    swap
                }
                Ok(
                    HibernateOutcome::Entered(EnteredStage::Swap { .. })
                    | HibernateOutcome::Refused(_),
                ) => return Ok(()),
                Err(error) => {
                    report_hold_with(
                        store.runtime_paths(),
                        request,
                        &error.to_string(),
                        Some(error.to_string()),
                        &mut append_assist,
                    );
                    return Err(error);
                }
            }
        }
    };
    match swap {
        SwapAction::Freeze => {
            let Some(schedule) = policy.swap_schedule else {
                return Ok(());
            };
            match hibernate_swap_agent_with(
                store,
                &target,
                &policy,
                schedule,
                true,
                &mut recheck,
                &mut probe,
                &mut reclaim,
            ) {
                Ok(HibernateOutcome::Entered(EnteredStage::Swap { reclaimed_bytes })) => {
                    clear_hold_pacing(store.runtime_paths(), &request.kind, &request.agent_id);
                    append_assist(AssistRecord {
                        at: jiff::Timestamp::now(),
                        assist: Assist::Hibernate {
                            kind: request.kind.clone(),
                            agent_id: request.agent_id.clone(),
                            label: request.label.clone(),
                            idle_secs,
                            frozen: true,
                            unloaded: false,
                            reclaimed_bytes: Some(reclaimed_bytes),
                            hold: None,
                            error: None,
                        },
                    });
                    Ok(())
                }
                Ok(HibernateOutcome::Entered(EnteredStage::Unloaded { .. })) => Ok(()),
                Ok(HibernateOutcome::Refused(
                    hold @ (Hold::NoScope | Hold::ForeignProcess { .. }),
                )) => {
                    report_hold_with(
                        store.runtime_paths(),
                        request,
                        &format!("{hold:?}"),
                        None,
                        &mut append_assist,
                    );
                    Ok(())
                }
                Ok(HibernateOutcome::Refused(_)) => Ok(()),
                Err(error) => {
                    let reason = if matches!(error, HibernateErr::Cgroup(CgroupErr::FreezeTimeout))
                    {
                        "FreezeTimeout".into()
                    } else {
                        error.to_string()
                    };
                    report_hold_with(
                        store.runtime_paths(),
                        request,
                        &reason,
                        Some(error.to_string()),
                        &mut append_assist,
                    );
                    Err(error)
                }
            }
        }
        SwapAction::Deepen { .. } => {
            let Some(schedule) = policy.swap_schedule else {
                return Ok(());
            };
            let Some(entry) = crate::store::hibernate::read(store.paths())
                .into_iter()
                .find(|entry| entry.kind == request.kind && entry.agent_id == request.agent_id)
            else {
                return Ok(());
            };
            let path = super::wake::recorded_scope(Path::new("/sys/fs/cgroup"), &entry.scope)?;
            let result = deepen_and_record_with(
                store.paths(),
                &entry,
                &path,
                schedule,
                jiff::Timestamp::now(),
                |bytes| reclaim(&path, bytes),
            );
            match result {
                Ok(None) => Ok(()),
                Ok(Some(report)) => {
                    clear_hold_pacing(store.runtime_paths(), &request.kind, &request.agent_id);
                    append_assist(AssistRecord {
                        at: jiff::Timestamp::now(),
                        assist: Assist::Hibernate {
                            kind: request.kind.clone(),
                            agent_id: request.agent_id.clone(),
                            label: request.label.clone(),
                            idle_secs,
                            frozen: false,
                            unloaded: false,
                            reclaimed_bytes: Some(report.before.saturating_sub(report.after)),
                            hold: None,
                            error: None,
                        },
                    });
                    Ok(())
                }
                Err(error) => {
                    let reason = if matches!(error, HibernateErr::Cgroup(CgroupErr::FreezeTimeout))
                    {
                        "FreezeTimeout".into()
                    } else {
                        error.to_string()
                    };
                    report_hold_with(
                        store.runtime_paths(),
                        request,
                        &reason,
                        Some(error.to_string()),
                        &mut append_assist,
                    );
                    Err(error)
                }
            }
        }
    }
}

fn record_unload_refusal(
    runtime: &crate::RuntimePaths,
    kind: &AgentKind,
    agent_id: &AgentSessionId,
    at: jiff::Timestamp,
) {
    let path = fire_record_path(runtime, kind, agent_id);
    let mut record = read_fire_record(&path);
    record.unload_refused_at = Some(at);
    if let Err(error) = crate::disk::atomic::write_temp_then_rename_cache(&path, &record) {
        tracing::debug!(%error, "failed to record the refused unload");
    }
}

fn clear_hold_pacing(runtime: &crate::RuntimePaths, kind: &AgentKind, agent_id: &AgentSessionId) {
    let record_path = fire_record_path(runtime, kind, agent_id);
    let mut pacing = read_fire_record(&record_path);
    pacing.hold = None;
    if let Err(error) = crate::disk::atomic::write_temp_then_rename_cache(&record_path, &pacing) {
        tracing::debug!(%error, "failed to clear hibernation hold pacing");
    }
}

fn pane_focused(
    runtime: &crate::RuntimePaths,
    snapshot: &crate::store::snapshot::SidebarSnapshot,
    pane: &PaneId,
) -> bool {
    snapshot.focused_pane.as_ref() == Some(pane) || pane_focus_anchor_active(runtime, pane)
}

fn report_hold_with(
    runtime: &crate::RuntimePaths,
    request: &HibernateHelperRequest,
    reason: &str,
    error: Option<String>,
    append_assist: &mut impl FnMut(AssistRecord),
) {
    if !hold_changed(runtime, request, reason) {
        return;
    }
    append_assist(AssistRecord {
        at: jiff::Timestamp::now(),
        assist: Assist::Hibernate {
            kind: request.kind.clone(),
            agent_id: request.agent_id.clone(),
            label: request.label.clone(),
            idle_secs: request.idle_secs,
            frozen: false,
            unloaded: false,
            reclaimed_bytes: None,
            hold: Some(reason.into()),
            error,
        },
    });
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

fn hold_changed(
    runtime: &crate::RuntimePaths,
    request: &HibernateHelperRequest,
    reason: &str,
) -> bool {
    let path = fire_record_path(runtime, &request.kind, &request.agent_id);
    let mut record = read_fire_record(&path);
    if record.hold.as_deref() == Some(reason) {
        return false;
    }
    record.hold = Some(reason.into());
    if let Err(error) = crate::disk::atomic::write_temp_then_rename_cache(&path, &record) {
        tracing::debug!(%error, "failed to record hibernation hold pacing");
    }
    true
}

#[cfg(all(test, target_os = "linux"))]
mod tests {
    use super::*;

    #[test]
    fn exec_wrapper_argv_names_rimz_by_any_path() {
        let argv = |program: &str| -> Vec<String> {
            [program, "agents", "exec", "--", "claude"]
                .map(String::from)
                .to_vec()
        };
        for program in [
            "rimz",
            "/usr/local/bin/rimz",
            "./target/debug/rimz",
            "target/debug/rimz",
        ] {
            assert!(is_rimz_exec_argv(&argv(program)), "{program}");
        }
        assert!(!is_rimz_exec_argv(&argv("./target/debug/rimz-dev")));
    }

    #[test]
    fn an_automatic_unloads_assist_is_claimed_once() {
        let dir = tempfile::tempdir().unwrap();
        let id = WorkspaceId::from_project_root(dir.path());
        let runtime = crate::RuntimePaths::under(id, dir.path()).unwrap();
        let kind = AgentKind::new_unchecked("claude");
        let agent_id = AgentSessionId::from("sess-1");
        assert!(
            claim_unload_assist(&runtime, &kind, &agent_id, 500).is_none(),
            "a manual unload records no claim"
        );
        crate::disk::atomic::write_temp_then_rename_cache(
            &unload_count_path(&runtime, &kind, &agent_id),
            &UnloadCount {
                kind: kind.clone(),
                agent_id: agent_id.clone(),
                label: "@worker".into(),
                idle_secs: 60,
                prior_reclaimed: 200,
            },
        )
        .unwrap();
        let assist = claim_unload_assist(&runtime, &kind, &agent_id, 500).expect("first claim");
        assert!(matches!(
            assist.assist,
            Assist::Hibernate {
                unloaded: true,
                reclaimed_bytes: Some(300),
                ..
            }
        ));
        assert!(
            claim_unload_assist(&runtime, &kind, &agent_id, 500).is_none(),
            "the wrapper and the helper never both count one unload"
        );
    }

    #[test]
    fn current_focus_intent_holds_before_the_published_frame_catches_up() {
        use crate::mux::focus_anchor::{FocusAnchor, FocusIntentState, FocusOrigin};
        let dir = tempfile::tempdir().unwrap();
        let id = WorkspaceId::from_project_root(dir.path());
        let runtime = crate::RuntimePaths::under(id.clone(), dir.path()).unwrap();
        let pane: PaneId = "tmux:%3".parse().unwrap();
        let now = crate::utils::time::unix_now_ms();
        let snapshot = crate::store::snapshot::SidebarSnapshot::build_with_agents(
            id,
            vec![],
            jiff::Timestamp::now(),
        );
        let anchor = FocusAnchor {
            nonce: crate::ids::FocusNonce::new(),
            session_name: "room".into(),
            pane_id: pane.clone(),
            origin: FocusOrigin::User,
            repair_generation: None,
            input_at_ms: None,
            issued_at_ms: now,
            applied_at_ms: None,
            state: FocusIntentState::Requested,
            pre_action: vec![],
            source_pane: None,
            placement: None,
            order: None,
        };
        crate::mux::focus_anchor::store(&runtime, &anchor).unwrap();
        assert!(
            pane_focused(&runtime, &snapshot, &pane),
            "locked decision must see focus intent absent from the raw store snapshot"
        );
    }

    fn fixture() -> (
        tempfile::TempDir,
        crate::StatePaths,
        crate::RuntimePaths,
        ScopePath,
        Entry,
        HibernateHelperRequest,
    ) {
        let dir = tempfile::tempdir().unwrap();
        let id = WorkspaceId::from_project_root(dir.path());
        let paths = crate::StatePaths::under(id.clone(), &dir.path().join("state")).unwrap();
        let runtime = crate::RuntimePaths::under(id.clone(), &dir.path().join("runtime")).unwrap();
        let uid = nix::unistd::Uid::current().as_raw();
        let scope = ScopePath::from_cgroup(
            dir.path(),
            &format!(
                "0::/user.slice/user-{uid}.slice/user@{uid}.service/app.slice/{}test.scope",
                scope_prefix(&id)
            ),
        )
        .unwrap();
        std::fs::create_dir_all(scope.as_path()).unwrap();
        std::fs::write(scope.as_path().join("cgroup.freeze"), "0").unwrap();
        std::fs::write(scope.as_path().join("cgroup.events"), "frozen 1\n").unwrap();
        std::fs::write(
            scope.as_path().join("memory.stat"),
            "anon 600\nfile 20\nworkingset_refault_anon 0\nworkingset_refault_file 0\n",
        )
        .unwrap();
        let request = HibernateHelperRequest {
            workspace_id: id,
            kind: AgentKind::new_unchecked("claude"),
            agent_id: "session".into(),
            pane_id: "tmux:%3".parse().unwrap(),
            label: "@coder".into(),
            root_pid: 10,
            idle_secs: 600,
        };
        let entry = Entry {
            kind: request.kind.clone(),
            agent_id: request.agent_id.clone(),
            pane_id: request.pane_id.clone(),
            scope: scope.as_path().into(),
            provider_pid: 10,
            frozen_at: jiff::Timestamp::UNIX_EPOCH,
            anon_at_freeze: 0,
            step: 0,
            wake_error: None,
            reclaimed_bytes: 0,
            stage: Stage::Swap,
            unloaded_at: None,
            wrapper_pid: None,
            wrapper_start: None,
        };
        (dir, paths, runtime, scope, entry, request)
    }

    #[test]
    fn wake_during_reclaim_waits_for_publication_and_thaws() {
        let (dir, paths, _runtime, scope, entry, _request) = fixture();
        std::thread::scope(|threads| {
            let (started_tx, started_rx) = std::sync::mpsc::channel();
            let (done_tx, done_rx) = std::sync::mpsc::channel();
            let pane = entry.pane_id.clone();
            freeze_and_record_with(
                &paths,
                entry,
                &scope,
                HibernateConfig::default().schedule().unwrap(),
                || Ok(true),
                |_| {
                    let paths = &paths;
                    let root = dir.path();
                    threads.spawn(move || {
                        started_tx.send(()).unwrap();
                        let result = super::super::wake::wake_pane_in(paths, &pane, root);
                        done_tx.send(result).unwrap();
                    });
                    started_rx.recv().unwrap();
                    // Let the wake reach the transaction while reclaim is still in flight.
                    assert!(
                        done_rx
                            .recv_timeout(std::time::Duration::from_millis(100))
                            .is_err()
                    );
                    Ok(ReclaimReport {
                        before: 400,
                        after: 100,
                    })
                },
            )
            .unwrap();
            assert!(matches!(
                done_rx.recv().unwrap().unwrap(),
                super::super::wake::Woken::Thawed { .. }
            ));
        });
        assert_eq!(
            std::fs::read_to_string(scope.as_path().join("cgroup.freeze")).unwrap(),
            "0"
        );
        assert!(crate::store::hibernate::read(&paths).is_empty());
    }

    #[test]
    fn record_is_published_only_after_freeze_and_successful_reclaim() {
        let (_dir, paths, _runtime, scope, entry, _request) = fixture();
        let report = freeze_and_record_with(
            &paths,
            entry,
            &scope,
            HibernateConfig::default().schedule().unwrap(),
            || Ok(true),
            |bytes| {
                assert_eq!(bytes, 300);
                assert_eq!(
                    std::fs::read_to_string(scope.as_path().join("cgroup.freeze")).unwrap(),
                    "1"
                );
                assert!(crate::store::hibernate::read(&paths).is_empty());
                Ok(ReclaimReport {
                    before: 400,
                    after: 100,
                })
            },
        )
        .unwrap()
        .unwrap();
        let records = crate::store::hibernate::read(&paths);
        assert_eq!(records.len(), 1);
        assert_eq!(records[0].reclaimed_bytes, 300);
        assert_eq!(records[0].anon_at_freeze, 600);
        assert_eq!(records[0].step, 0);
        assert!(records[0].frozen_at > jiff::Timestamp::UNIX_EPOCH);
        assert_eq!(
            report,
            ReclaimReport {
                before: 400,
                after: 100
            }
        );
    }

    #[test]
    fn reclaim_and_publication_failures_thaw_without_a_record() {
        for publication in [false, true] {
            let (_dir, paths, _runtime, scope, entry, _request) = fixture();
            if publication {
                std::fs::create_dir_all(&paths.hibernation).unwrap();
            }
            let result = freeze_and_record_with(
                &paths,
                entry,
                &scope,
                HibernateConfig::default().schedule().unwrap(),
                || Ok(true),
                |_| {
                    if publication {
                        Ok(ReclaimReport {
                            before: 400,
                            after: 100,
                        })
                    } else {
                        Err(std::io::Error::other("reclaim failed").into())
                    }
                },
            );
            assert!(result.is_err());
            assert_eq!(
                std::fs::read_to_string(scope.as_path().join("cgroup.freeze")).unwrap(),
                "0"
            );
            assert!(crate::store::hibernate::read(&paths).is_empty());
        }
    }

    #[test]
    fn assists_for_holds_are_paced_by_changes_in_reason() {
        let (_dir, _paths, runtime, _scope, _entry, request) = fixture();
        assert!(hold_changed(&runtime, &request, "NoScope"));
        assert!(!hold_changed(&runtime, &request, "NoScope"));
        assert!(hold_changed(&runtime, &request, "ForeignProcess"));
        assert!(!hold_changed(&runtime, &request, "ForeignProcess"));
        assert!(hold_changed(&runtime, &request, "NoScope"));
    }

    #[test]
    fn deepen_advances_once_per_due_step_and_preserves_the_stretch() {
        let (_dir, paths, _runtime, scope, mut entry, _request) = fixture();
        entry.anon_at_freeze = 600;
        entry.reclaimed_bytes = 300;
        crate::store::hibernate::record(&paths, entry.clone()).unwrap();
        let schedule = HibernateConfig::default().schedule().unwrap();
        for (step, seconds, bytes) in [(1, 1800, 400), (2, 3600, 500), (3, 5400, 600)] {
            let now = jiff::Timestamp::from_second(seconds).unwrap();
            assert!(
                deepen_and_record_with(&paths, &entry, &scope, schedule, now, |requested| {
                    assert_eq!(requested, bytes);
                    Ok(ReclaimReport {
                        before: 100,
                        after: 50,
                    })
                })
                .unwrap()
                .is_some()
            );
            let recorded = crate::store::hibernate::read(&paths).remove(0);
            assert_eq!(recorded.step, step);
            assert_eq!(recorded.reclaimed_bytes, 300 + 50 * u64::from(step));
            assert_eq!(recorded.frozen_at, entry.frozen_at);
            assert!(
                deepen_and_record_with(&paths, &entry, &scope, schedule, now, |_| panic!(
                    "duplicate step"
                ))
                .unwrap()
                .is_none()
            );
        }
    }

    #[test]
    fn equal_schedule_reclaims_all_at_freeze_and_zero_requests_advance() {
        let (_dir, paths, _runtime, scope, entry, _request) = fixture();
        let immediate = HibernateConfig {
            after: "30m".into(),
            deep_after: "30m".into(),
            ..Default::default()
        }
        .schedule()
        .unwrap();
        freeze_and_record_with(
            &paths,
            entry,
            &scope,
            immediate,
            || Ok(true),
            |bytes| {
                assert_eq!(bytes, 600);
                Ok(ReclaimReport {
                    before: 600,
                    after: 0,
                })
            },
        )
        .unwrap();
        let mut entry = crate::store::hibernate::read(&paths).remove(0);
        entry.frozen_at = jiff::Timestamp::UNIX_EPOCH;
        crate::store::hibernate::record(&paths, entry.clone()).unwrap();
        std::fs::write(
            scope.as_path().join("memory.stat"),
            "anon 0\nfile 20\nworkingset_refault_anon 0\nworkingset_refault_file 0\n",
        )
        .unwrap();
        assert!(
            deepen_and_record_with(
                &paths,
                &entry,
                &scope,
                HibernateConfig::default().schedule().unwrap(),
                jiff::Timestamp::from_second(1800).unwrap(),
                |bytes| {
                    assert_eq!(bytes, 0);
                    Ok(ReclaimReport {
                        before: 20,
                        after: 20,
                    })
                }
            )
            .unwrap()
            .is_some()
        );
        assert_eq!(crate::store::hibernate::read(&paths)[0].step, 1);
    }

    #[test]
    fn deepen_does_not_republish_after_a_wake_during_reclaim() {
        let (_dir, paths, _runtime, scope, entry, _request) = fixture();
        crate::store::hibernate::record(&paths, entry.clone()).unwrap();
        let result = deepen_and_record_with(
            &paths,
            &entry,
            &scope,
            HibernateConfig::default().schedule().unwrap(),
            jiff::Timestamp::from_second(5400).unwrap(),
            |_| {
                std::fs::write(scope.as_path().join("cgroup.events"), "frozen 0\n").unwrap();
                crate::store::hibernate::withdraw(&paths, &entry.kind, &entry.agent_id).unwrap();
                Ok(ReclaimReport {
                    before: 600,
                    after: 0,
                })
            },
        )
        .unwrap();
        assert!(
            result.is_none(),
            "a thawed scope must not complete a deepen"
        );
        assert!(crate::store::hibernate::read(&paths).is_empty());
    }

    #[test]
    fn deepen_withdraws_stale_entries_and_never_recreates_a_woken_entry() {
        for state in ["thawed", "missing", "withdrawn"] {
            let (_dir, paths, _runtime, scope, entry, _request) = fixture();
            crate::store::hibernate::record(&paths, entry.clone()).unwrap();
            match state {
                "thawed" => {
                    std::fs::write(scope.as_path().join("cgroup.events"), "frozen 0\n").unwrap()
                }
                "missing" => std::fs::remove_dir_all(scope.as_path()).unwrap(),
                _ => {
                    crate::store::hibernate::withdraw(&paths, &entry.kind, &entry.agent_id)
                        .unwrap();
                }
            }
            assert!(
                deepen_and_record_with(
                    &paths,
                    &entry,
                    &scope,
                    HibernateConfig::default().schedule().unwrap(),
                    jiff::Timestamp::from_second(1800).unwrap(),
                    |_| panic!("stale entry reclaimed")
                )
                .unwrap()
                .is_none()
            );
            assert!(crate::store::hibernate::read(&paths).is_empty(), "{state}");
        }
    }
}
