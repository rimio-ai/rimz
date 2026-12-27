use super::*;
use crate::harness::assist_log::{Assist, AssistRecord};
use crate::store::hibernate::{Entry, Stage};

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum HibernateOutcome {
    Entered { reclaimed_bytes: u64 },
    Refused(Hold),
}

pub struct HibernateTarget<'a> {
    pub agent: &'a AgentState,
    pub pane_id: &'a PaneId,
    pub root_pid: u32,
    pub focused: bool,
    pub project_root: &'a Path,
    pub label: &'a str,
    pub replay_refusal: Option<&'a str>,
}

const STOP_WAIT_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(20);
const STOP_WAIT_POLL: std::time::Duration = std::time::Duration::from_millis(25);

pub(crate) fn stop_wait_timeout() -> std::time::Duration {
    #[cfg(any(test, feature = "testkit"))]
    if let Some(ms) = crate::utils::env::var("RIMZ_TEST_HIBERNATE_STOP_TIMEOUT_MS")
        .ok()
        .and_then(|value| value.parse::<u64>().ok())
    {
        return std::time::Duration::from_millis(ms);
    }
    STOP_WAIT_TIMEOUT
}

pub fn hibernate_agent(
    store: &Store,
    target: &HibernateTarget<'_>,
    config: &MachineConfig,
    apply_clock: bool,
    mut recheck: impl FnMut() -> Result<Option<(AgentState, bool)>, HibernateErr>,
) -> Result<HibernateOutcome, HibernateErr> {
    if !config.agents.hibernate.enabled() {
        return Ok(HibernateOutcome::Refused(Hold::Disabled));
    }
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
    let policy = Policy::lenient(config, &keep_warm, &store.paths().workspace_record);
    let clock = if apply_clock {
        let Some(after) = config.agents.hibernate.after()? else {
            return Ok(HibernateOutcome::Refused(Hold::Disabled));
        };
        Some(after)
    } else {
        None
    };
    hibernate_stop_agent(store, target, config, &policy, clock, &mut recheck)
}

fn check_hibernate_holds(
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
        .any(|entry| entry.kind == agent.kind && entry.agent_id == agent.agent_id)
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
        hibernate_resume_preflight(agent, config, target.project_root, target.replay_refusal)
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

fn hibernate_resume_preflight(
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

fn hibernate_stop_agent(
    store: &Store,
    target: &HibernateTarget<'_>,
    config: &MachineConfig,
    policy: &Policy,
    clock: Option<std::time::Duration>,
    recheck: &mut impl FnMut() -> Result<Option<(AgentState, bool)>, HibernateErr>,
) -> Result<HibernateOutcome, HibernateErr> {
    release_frozen::release_frozen_if_legacy(store.paths())?;
    if let Some(hold) = check_hibernate_holds(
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
    if let Some(hold) = check_hibernate_holds(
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
    let entering = Entry {
        kind: fresh_agent.kind.clone(),
        agent_id: fresh_agent.agent_id.clone(),
        pane_id: target.pane_id.clone(),
        since: jiff::Timestamp::now(),
        wake_error: None,
        wake_retry: None,
        restart: None,
        reclaimed_bytes: 0,
        stage: Stage::Stopping,
        wrapper_pid,
        wrapper_start,
    };
    let count_path = pending_assist_path(
        store.runtime_paths(),
        &fresh_agent.kind,
        &fresh_agent.agent_id,
    );
    if clock.is_some() {
        let count = PendingHibernateAssist {
            kind: fresh_agent.kind.clone(),
            agent_id: fresh_agent.agent_id.clone(),
            label: target.label.to_owned(),
            idle_secs: jiff::Timestamp::now()
                .duration_since(rested_at(&fresh_agent))
                .as_secs()
                .max(0) as u64,
            prior_reclaimed: 0,
        };
        if let Err(error) = crate::disk::atomic::write_temp_then_rename_cache(&count_path, &count) {
            tracing::warn!(%error, "could not record the automatic hibernation assist");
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
    drop(guard);
    let deadline = std::time::Instant::now() + stop_wait_timeout();
    loop {
        let entry = crate::store::hibernate::read(store.paths())
            .into_iter()
            .find(|entry| entry.kind == fresh_agent.kind && entry.agent_id == fresh_agent.agent_id);
        match entry {
            Some(entry) if entry.stage == Stage::Hibernating => {
                return Ok(HibernateOutcome::Entered {
                    reclaimed_bytes: entry.reclaimed_bytes,
                });
            }
            Some(entry) if entry.stage == Stage::Stopping => {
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
                                && e.stage == Stage::Stopping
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
                    return Err(HibernateErr::StopTimeout);
                }
                std::thread::sleep(STOP_WAIT_POLL);
            }
            _ => {
                return Ok(HibernateOutcome::Refused(Hold::NoWrapper));
            }
        }
    }
}

#[derive(serde::Serialize, serde::Deserialize)]
struct PendingHibernateAssist {
    kind: AgentKind,
    agent_id: AgentSessionId,
    label: String,
    idle_secs: u64,
    #[serde(default)]
    prior_reclaimed: u64,
}

fn pending_assist_path(
    runtime: &crate::RuntimePaths,
    kind: &AgentKind,
    agent_id: &AgentSessionId,
) -> PathBuf {
    runtime.live_path("hibernate").join(format!(
        "unload-count-{}.json",
        crate::store::sidecar::digest(kind.as_str(), agent_id.as_str())
    ))
}

pub fn claim_hibernate_assist(
    runtime: &crate::RuntimePaths,
    kind: &AgentKind,
    agent_id: &AgentSessionId,
    reclaimed_bytes: u64,
) -> Option<AssistRecord> {
    let path = pending_assist_path(runtime, kind, agent_id);
    let count: PendingHibernateAssist = serde_json::from_slice(&std::fs::read(&path).ok()?).ok()?;
    std::fs::remove_file(&path).ok()?;
    Some(AssistRecord {
        at: jiff::Timestamp::now(),
        assist: Assist::Hibernate {
            kind: count.kind,
            agent_id: count.agent_id,
            label: count.label,
            idle_secs: count.idle_secs,
            legacy_stage: false,
            hibernated: true,
            reclaimed_bytes: Some(reclaimed_bytes.saturating_sub(count.prior_reclaimed)),
            hold: None,
            error: None,
        },
    })
}

pub(crate) fn order_restart(
    store: &Store,
    agent: &AgentState,
    pane: &PaneId,
    order: &mut crate::agents::state::RestartOrder,
) -> Result<bool, HibernateErr> {
    let runtime = store.runtime_paths();
    release_frozen::release_frozen_if_legacy(store.paths())?;
    let deadline = std::time::Instant::now() + stop_wait_timeout();
    loop {
        let guard =
            crate::disk::lock::WorkspaceLock::acquire(&store.paths().lock_path("hibernate.lock"))
                .map_err(StoreErr::from)?;
        let standing = crate::store::hibernate::read(store.paths())
            .into_iter()
            .find(|entry| {
                entry.kind == agent.kind
                    && entry.agent_id == agent.agent_id
                    && entry.pane_id == *pane
            });
        let now = jiff::Timestamp::now();
        let waking = standing
            .is_none()
            .then(|| active_wake_pending(runtime, pane, None, now))
            .flatten();
        let other =
            |restart: &crate::agents::state::RestartOrder| restart.ordered_at != order.ordered_at;
        let resting = standing
            .as_ref()
            .and_then(|entry| entry.restart.as_ref())
            .is_some_and(|restart| !restart.tried && other(restart));
        let starting = waking.as_ref().is_some_and(|pending| {
            pending.restart.as_ref().is_some_and(other)
                && !pending
                    .stamped_at
                    .is_some_and(|since| ran_without_report(&pending.kind, since, now))
        });
        if resting || starting {
            return Err(HibernateErr::RestartPending);
        }
        if !wrapper_control_socket_live(runtime, pane) {
            if waking.is_none() {
                return Ok(false);
            }
            if std::time::Instant::now() >= deadline {
                return Err(HibernateErr::StopTimeout);
            }
            drop(guard);
            std::thread::sleep(STOP_WAIT_POLL);
            continue;
        }
        let _ = std::fs::remove_file(pending_assist_path(runtime, &agent.kind, &agent.agent_id));
        clear_pane_closing(store.paths(), pane);
        crate::disk::atomic::write_temp_then_rename_cache(
            &wake_stamp_path(runtime, Some(pane)),
            &jiff::Timestamp::now(),
        )?;
        let stops = standing.is_none();
        let recorded_at = jiff::Timestamp::now();
        order.ordered_at = recorded_at;
        let entry = standing.unwrap_or_else(|| {
            let wrapper_pid = agent
                .pane
                .as_ref()
                .and_then(|pane| pane.pane_pid)
                .and_then(|pid| find_wrapper_and_provider_pid(pid).0);
            Entry {
                kind: agent.kind.clone(),
                agent_id: agent.agent_id.clone(),
                pane_id: pane.clone(),
                since: recorded_at,
                wake_error: None,
                wake_retry: None,
                restart: None,
                reclaimed_bytes: 0,
                stage: Stage::Stopping,
                wrapper_pid,
                wrapper_start: wrapper_pid.and_then(crate::proc::process_start_token),
            }
        });
        let handed_over = order
            .run
            .as_ref()
            .map(|run| {
                let before = crate::harness::run::load(store.paths(), run)?;
                crate::harness::run::hand_over(store.paths(), run, Some(pane.clone()))?;
                Ok::<_, HibernateErr>(before)
            })
            .transpose()?;
        let undo = || {
            if let Some(before) = &handed_over {
                let _ = crate::harness::run::hand_over(
                    store.paths(),
                    &before.run_id,
                    before.handed_over_from.clone(),
                );
            }
        };
        crate::store::hibernate::record(
            store.paths(),
            Entry {
                restart: Some(order.clone()),
                ..entry
            },
        )
        .inspect_err(|_| undo())?;
        if stops {
            clear_wake_pending(runtime, pane);
        }
        let nudged = nudge_wrapper_control_socket(runtime, pane, if stops { b'u' } else { b'w' });
        if stops && nudged.is_err() {
            undo();
            crate::store::hibernate::withdraw(store.paths(), &agent.kind, &agent.agent_id)?;
            return Ok(false);
        }
        return Ok(true);
    }
}

pub fn publish_hibernating_if_stopping(
    paths: &crate::StatePaths,
    entry: Entry,
) -> Result<Option<Entry>, HibernateErr> {
    let _lock = crate::disk::lock::WorkspaceLock::acquire(&paths.lock_path("hibernate.lock"))
        .map_err(StoreErr::from)?;
    let (standing, _) = crate::store::hibernate::read_with_legacy(paths).ok_or_else(|| {
        crate::store::hibernate::HibernateRecordErr::Unreadable {
            path: paths.hibernation.clone(),
        }
    })?;
    let stopping = standing.into_iter().find(|standing| {
        standing.kind == entry.kind
            && standing.agent_id == entry.agent_id
            && standing.pane_id == entry.pane_id
            && standing.stage == Stage::Stopping
    });
    let Some(stopping) = stopping else {
        return Ok(None);
    };
    clear_pane_closing(paths, &entry.pane_id);
    let published = Entry {
        restart: stopping.restart,
        ..entry
    };
    crate::store::hibernate::record(paths, published.clone())?;
    Ok(Some(published))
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
) -> Result<(), HibernateErr> {
    release_frozen::release_frozen_if_legacy(store.paths())?;
    if batch.requests.is_empty() {
        return Ok(());
    }
    let Some(_batch_lock) =
        crate::disk::lock::WorkspaceLock::try_acquire(&store.paths().lock_path(BATCH_LOCK_NAME))
            .map_err(StoreErr::from)?
    else {
        return Ok(());
    };
    if !config.agents.hibernate.enabled() {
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
                    reason: "room project root unavailable".into(),
                    agent_rested_at: None,
                    evaluated: false,
                },
                &mut append_assist,
            );
        }
        return Ok(());
    };
    if config.agents.hibernate.after().ok().flatten().is_none() {
        return Ok(());
    }
    let keep_warm = SeatPolicy::load(config, Some(&project_root));
    let policy = Policy::lenient(config, &keep_warm, &store.paths().workspace_record);
    let started = std::time::Instant::now();
    for (index, request) in batch.requests.iter().enumerate() {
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
            batch.build_id.as_deref(),
            &mut replay_refusal,
            &mut refresh,
            &mut append_assist,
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

enum RefusalAssist {
    None,
    Hold,
    Error(String),
}

enum Disposition {
    Entered {
        reclaimed_bytes: u64,
    },
    Refused {
        reason: String,
        class: VerdictInput,
        assist: RefusalAssist,
    },
}

struct AttemptedOutcome {
    label: String,
    idle_secs: u64,
    disposition: Disposition,
}

enum BatchAgentOutcome {
    AlreadySuppressed,
    PrePlanRefused {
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
    hold: &Hold,
    identity: &StructuralIdentity,
    agent_rested_at: jiff::Timestamp,
) -> ClassifiedHold {
    match hold {
        Hold::NoWrapper | Hold::SessionPersistenceDisabled { .. } => ClassifiedHold {
            reason: hold.reason(),
            class: VerdictInput::Structural(identity.clone()),
            assist: RefusalAssist::Hold,
        },
        Hold::SupervisedRun | Hold::ResumePreflight { .. } => ClassifiedHold {
            reason: hold.reason(),
            class: VerdictInput::RestScoped,
            assist: RefusalAssist::Hold,
        },
        hold => ClassifiedHold {
            reason: format!("{hold:?}"),
            class: VerdictInput::Transient {
                agent_rested_at: Some(agent_rested_at),
            },
            assist: RefusalAssist::None,
        },
    }
}

#[allow(clippy::too_many_arguments)]
fn run_batch_agent(
    store: &Store,
    project_root: &Path,
    verdicts: &mut Verdicts,
    request: &HibernateHelperRequest,
    config: &MachineConfig,
    policy: &Policy,
    build_id: Option<&str>,
    replay_refusal: &mut impl FnMut(&AgentState, &[AgentState]) -> Option<String>,
    refresh: &mut impl FnMut()
        -> crate::store::snapshot::Result<crate::store::snapshot::SidebarSnapshot>,
    append_assist: &mut impl FnMut(AssistRecord),
) {
    let recorded_at = jiff::Timestamp::now();
    let (outcome, live_agents) = execute_batch_agent(
        store,
        project_root,
        verdicts,
        request,
        config,
        policy,
        build_id,
        recorded_at,
        replay_refusal,
        refresh,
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
    build_id: Option<&str>,
    now: jiff::Timestamp,
    replay_refusal: &mut impl FnMut(&AgentState, &[AgentState]) -> Option<String>,
    refresh: &mut impl FnMut()
        -> crate::store::snapshot::Result<crate::store::snapshot::SidebarSnapshot>,
) -> (BatchAgentOutcome, Option<std::sync::Arc<Vec<AgentState>>>) {
    let snapshot = match refresh() {
        Ok(snapshot) => snapshot,
        Err(error) => {
            return (
                BatchAgentOutcome::PrePlanRefused {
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
                    .is_some_and(|existing| existing.suppresses(&identity, agent_rested_at, now))
            });
        let outcome = if suppressed {
            BatchAgentOutcome::AlreadySuppressed
        } else {
            BatchAgentOutcome::PrePlanRefused {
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
    if !should_hibernate_agent(
        agent,
        &snapshot.agents,
        entry,
        &request.pane_id,
        focused,
        policy,
        &reads,
        &identity,
        now,
    ) {
        let outcome = if reads
            .verdict(&request.kind, &request.agent_id)
            .is_some_and(|existing| existing.suppresses(&identity, agent_rested_at, now))
        {
            BatchAgentOutcome::AlreadySuppressed
        } else {
            BatchAgentOutcome::PrePlanRefused {
                reason: "no longer due on re-plan".into(),
                agent_rested_at: Some(agent_rested_at),
                evaluated: true,
            }
        };
        return (outcome, live_agents);
    }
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
    let refusal = replay_refusal(agent, &snapshot.agents);
    let target = HibernateTarget {
        agent,
        pane_id: &request.pane_id,
        root_pid: request.root_pid,
        focused,
        project_root,
        label: &label,
        replay_refusal: refusal.as_deref(),
    };
    let disposition = match hibernate_agent(store, &target, config, true, &mut recheck) {
        Ok(HibernateOutcome::Entered { reclaimed_bytes }) => {
            Disposition::Entered { reclaimed_bytes }
        }
        Ok(HibernateOutcome::Refused(hold)) => {
            let classified = classify_hold(&hold, &identity, agent_rested_at);
            Disposition::Refused {
                reason: classified.reason,
                class: classified.class,
                assist: classified.assist,
            }
        }
        Err(error) => {
            tracing::debug!(%error, agent_id = %request.agent_id, "hibernation failed");
            let reason = error.to_string();
            Disposition::Refused {
                reason: reason.clone(),
                class: VerdictInput::Transient {
                    agent_rested_at: Some(agent_rested_at),
                },
                assist: RefusalAssist::Error(reason),
            }
        }
    };
    (
        BatchAgentOutcome::Attempted(Box::new(AttemptedOutcome {
            label,
            idle_secs,
            disposition,
        })),
        live_agents,
    )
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
            reason,
            agent_rested_at,
            evaluated,
        } => {
            let latched = verdicts
                .get(&request.kind, &request.agent_id)
                .is_some_and(|standing| {
                    standing.is_latch() && request.planned_past != Some(standing.recorded_at)
                });
            if !evaluated && latched {
                return;
            }
            settle_disposition(
                runtime,
                verdicts,
                live_agents,
                request,
                "",
                0,
                recorded_at,
                settled_at,
                Disposition::Refused {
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
                disposition,
            } = *attempted;
            settle_disposition(
                runtime,
                verdicts,
                live_agents,
                request,
                &label,
                idle_secs,
                recorded_at,
                settled_at,
                disposition,
                append_assist,
            );
        }
    }
}

#[allow(clippy::too_many_arguments)]
fn settle_disposition(
    runtime: &crate::RuntimePaths,
    verdicts: &mut Verdicts,
    live_agents: Option<&[AgentState]>,
    request: &HibernateHelperRequest,
    label: &str,
    idle_secs: u64,
    recorded_at: jiff::Timestamp,
    settled_at: jiff::Timestamp,
    disposition: Disposition,
    append_assist: &mut impl FnMut(AssistRecord),
) {
    match disposition {
        Disposition::Entered { reclaimed_bytes } => {
            clear_verdict_in(
                runtime,
                verdicts,
                live_agents,
                &request.kind,
                &request.agent_id,
            );
            if let Some(record) =
                claim_hibernate_assist(runtime, &request.kind, &request.agent_id, reclaimed_bytes)
            {
                append_assist(record);
            }
        }
        Disposition::Refused {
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
                    legacy_stage: false,
                    hibernated: false,
                    reclaimed_bytes: None,
                    hold: Some(reason),
                    error,
                },
            });
        }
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
    reason: &str,
    input: VerdictInput,
    assist_bearing: bool,
    recorded_at: jiff::Timestamp,
    settled_at: jiff::Timestamp,
) -> bool {
    let key = verdict_key(kind, agent_id);
    let previous = verdicts.0.get(&key);
    let previous_assisted = previous.and_then(|prev| prev.assisted_reason.as_deref());
    let should_append_assist = assist_bearing && previous_assisted != Some(reason);
    let assisted_reason = if assist_bearing {
        Some(reason.to_owned())
    } else {
        previous.and_then(|prev| prev.assisted_reason.clone())
    };
    let class = match input {
        VerdictInput::Structural(identity) => VerdictClass::Structural { identity },
        VerdictInput::RestScoped => VerdictClass::RestScoped,
        VerdictInput::Transient { agent_rested_at } => {
            let attempts = match previous {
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
    if verdicts.0.get(&key) != Some(&next) {
        verdicts.0.insert(key, next);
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
) {
    let key = verdict_key(kind, agent_id);
    if verdicts.0.remove(&key).is_none() {
        return;
    }
    prune_verdicts(verdicts, live_agents);
    write_verdicts(runtime, verdicts);
}

#[cfg(feature = "testkit")]
pub(super) fn seed_structural_verdicts<'a>(
    runtime: &crate::RuntimePaths,
    targets: impl IntoIterator<Item = (&'a AgentState, &'a PaneId, u32)>,
    build_id: Option<&str>,
    now: jiff::Timestamp,
) {
    let mut verdicts = read_verdicts(runtime);
    for (agent, pane_id, pane_pid) in targets {
        let identity = StructuralIdentity::from_agent(agent, pane_id, pane_pid, build_id);
        let reason = Hold::NoWrapper.reason();
        verdicts.0.insert(
            verdict_key(&agent.kind, &agent.agent_id),
            StageVerdict {
                reason: reason.clone(),
                assisted_reason: Some(reason),
                recorded_at: now,
                class: VerdictClass::Structural { identity },
            },
        );
    }
    write_verdicts(runtime, &verdicts);
}

#[cfg(test)]
pub(super) fn record_verdict(
    runtime: &crate::RuntimePaths,
    kind: &AgentKind,
    agent_id: &AgentSessionId,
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
        reason,
        input,
        true,
        now,
        now,
    )
}

#[cfg(test)]
pub(super) fn clear_verdict(
    runtime: &crate::RuntimePaths,
    kind: &AgentKind,
    agent_id: &AgentSessionId,
) {
    let mut verdicts = read_verdicts(runtime);
    clear_verdict_in(runtime, &mut verdicts, None, kind, agent_id);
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

#[cfg(test)]
mod tests;
