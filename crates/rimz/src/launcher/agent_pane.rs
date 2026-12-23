//! The pane an agent-addressed act wakes and then acts on, found at the point of use.
//!
//! [`find`] reads the hosting lookup for the agent, wakes the pane it answers, and reads
//! again on the first read's backend: the act goes ahead only on the pane both reads
//! answer, and refuses when the agent has no pane, moved during the wake, or the
//! multiplexer could not be read. [`open_writer`] does the same with the pane's write
//! lock taken after the wake, so a command that types reads the lookup again once it holds
//! the lock and types only into the pane both reads answer. [`locate`] is the single read,
//! for an act that wakes nothing or that decides before work of its own, such as delivery,
//! which reads it before its claim, under its own pane lock, and before an interrupt key.
//!
//! One window is accepted after [`find`]: a focus's anchor samples the attached clients
//! between `find` and `focus_pane`. The sample moves no pane, and the anchor's lock
//! forbids the I/O a re-read there would take.

use crate::agents::state::{launch_holder, launch_members};
use crate::ids::{AgentKind, AgentSessionId, MuxName, PaneId};
use crate::mux::{MuxErr, PaneWriter};
use crate::sidebar::produce::hosting::{Hosting, HostingErr, read_hosting};
use crate::{ResolvedWorkspace, Store};

/// The pane the lookup answered for the agent, and the session it found there.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct AgentPane {
    pub pane_id: PaneId,
    pub session_name: String,
    /// The `(kind, session id)` of the agent's row the lookup holds in the pane: the
    /// launch's occupant, which another session of one launch can be after a revival.
    pub holder: (AgentKind, AgentSessionId),
}

/// Why [`find`] or [`open_writer`] found no pane to act on; the act refuses and changes
/// nothing.
#[derive(Debug, thiserror::Error)]
pub enum FindErr {
    #[error(transparent)]
    Read(HostingErr),
    #[error("no listed pane hosts the agent")]
    Nowhere,
    #[error("the agent left pane {pane} while it was woken")]
    Moved { pane: PaneId },
    #[error("waking pane {pane}: {source}")]
    Wake {
        pane: PaneId,
        source: crate::harness::hibernate::HibernateErr,
    },
    #[error("resumed provider in pane {pane} is not ready: {reason}")]
    WakeNotReady { pane: PaneId, reason: String },
    #[error("locking pane {pane} for writing: {source}")]
    Lock { pane: PaneId, source: MuxErr },
}

const DEFAULT_WAKE_READY_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(30);
const WAKE_READY_POLL: std::time::Duration = std::time::Duration::from_millis(50);

fn wake_ready_timeout() -> std::time::Duration {
    #[cfg(any(test, feature = "testkit"))]
    if let Some(ms) = crate::utils::env::var("RIMZ_TEST_HIBERNATE_WAKE_TIMEOUT_MS")
        .ok()
        .and_then(|raw| raw.trim().parse::<u64>().ok())
    {
        return std::time::Duration::from_millis(ms);
    }
    DEFAULT_WAKE_READY_TIMEOUT
}

/// When a readiness wait that started at `started` gives up: its timeout, or, for a kind that
/// reports no start on resume, one poll past the delivery window after the resume stamp, which
/// is when that kind reads ready, whichever is later.
fn wake_ready_deadline(
    started: jiff::Timestamp,
    timeout: std::time::Duration,
    kind: &AgentKind,
    pending: Option<&crate::harness::hibernate::WakePending>,
) -> jiff::Timestamp {
    let from_start = started + timeout;
    let reports_start = crate::agents::spec_by_kind(kind.as_str())
        .is_some_and(|spec| spec.capabilities.reports_start_on_resume);
    match pending.and_then(|pending| pending.stamped_at) {
        Some(stamped_at) if !reports_start => from_start.max(
            stamped_at
                + crate::store::message::MessageBody::Prompt.delivery_window()
                + WAKE_READY_POLL,
        ),
        _ => from_start,
    }
}

#[derive(Debug, PartialEq, Eq)]
enum WakeReadiness {
    Ready,
    Waiting,
    Hibernating,
    Failed(String),
}

fn evaluate_wake_readiness(
    entries: &[crate::store::hibernate::Entry],
    pending: Option<&crate::harness::hibernate::WakePending>,
    agent: Option<&crate::agents::AgentState>,
    pane: &PaneId,
    kind: &AgentKind,
    now: jiff::Timestamp,
    wrapper_live: impl Fn(u32, Option<&str>) -> bool,
) -> WakeReadiness {
    use crate::store::hibernate::Stage;

    for entry in entries {
        if &entry.pane_id != pane || &entry.kind != kind {
            continue;
        }
        match entry.stage() {
            Stage::Hibernating => {
                return entry
                    .wake_error
                    .clone()
                    .map_or(WakeReadiness::Hibernating, WakeReadiness::Failed);
            }
            Stage::Stopping => return WakeReadiness::Waiting,
        }
    }
    if agent.is_some_and(|agent| agent.ended_at.is_some()) {
        return WakeReadiness::Failed("agent session ended before resuming".to_owned());
    }
    let reports_start = crate::agents::spec_by_kind(kind.as_str())
        .is_some_and(|spec| spec.capabilities.reports_start_on_resume);
    let delivery_window = crate::store::message::MessageBody::Prompt.delivery_window();
    if let Some(pending) = pending {
        if agent.is_some_and(|agent| pending.started(agent)) {
            return WakeReadiness::Ready;
        }
        if pending
            .wrapper_pid
            .is_some_and(|pid| !wrapper_live(pid, pending.wrapper_start.as_deref()))
        {
            return WakeReadiness::Failed(
                "exec wrapper exited before provider became ready".to_owned(),
            );
        }
        return match pending.stamped_at {
            None => WakeReadiness::Waiting,
            Some(stamped_at) if !reports_start && now >= stamped_at + delivery_window => {
                WakeReadiness::Ready
            }
            Some(_) => WakeReadiness::Waiting,
        };
    }
    if let Some(agent) = agent
        && let Some(resumed_at) = agent.resumed_at
        && (reports_start || now < resumed_at + delivery_window)
    {
        return WakeReadiness::Waiting;
    }
    WakeReadiness::Ready
}

fn wait_for_resumed_provider(
    store: &Store,
    pane: &PaneId,
    kind: &AgentKind,
    agent_id: &AgentSessionId,
) -> Result<(), FindErr> {
    let timeout = wake_ready_timeout();
    let started = jiff::Timestamp::now();
    let mut woke_hibernating = false;
    let mut launch = None;
    loop {
        let _ =
            crate::hook_drain::drain_through(store, 0, None, std::time::Duration::from_millis(200));
        let (entries, pending) = crate::harness::hibernate::read_rest_and_wake(
            store.paths(),
            store.runtime_paths(),
            pane,
        );
        let agent = store.audit_rows().ok().and_then(|rows| {
            if launch.is_none() {
                launch = rows
                    .find(kind.as_str(), agent_id)
                    .map(|row| row.launch_key().clone());
            }
            let members = launch_members(rows.iter(), kind, launch.as_ref().unwrap_or(agent_id));
            launch_holder(&members)
                .into_iter()
                .max_by_key(|row| (row.ended_at.is_none(), row.last_seen))
                .cloned()
        });
        match evaluate_wake_readiness(
            &entries,
            pending.as_ref(),
            agent.as_ref(),
            pane,
            kind,
            jiff::Timestamp::now(),
            |pid, start| {
                crate::proc::process_liveness(pid, start) != crate::proc::ProcessLiveness::Dead
            },
        ) {
            WakeReadiness::Ready => {
                crate::harness::hibernate::clear_wake_pending(store.runtime_paths(), pane);
                return Ok(());
            }
            WakeReadiness::Hibernating if !woke_hibernating => {
                woke_hibernating = true;
                if let Err(source) = crate::harness::hibernate::wake_pane(
                    store,
                    pane,
                    crate::harness::hibernate::WakeCause::Command,
                ) {
                    return Err(FindErr::Wake {
                        pane: pane.clone(),
                        source,
                    });
                }
            }
            WakeReadiness::Hibernating => {
                return Err(FindErr::WakeNotReady {
                    pane: pane.clone(),
                    reason: "pane returned to hibernation hold".to_owned(),
                });
            }
            WakeReadiness::Failed(reason) => {
                return Err(FindErr::WakeNotReady {
                    pane: pane.clone(),
                    reason,
                });
            }
            WakeReadiness::Waiting => {
                let now = jiff::Timestamp::now();
                let deadline = wake_ready_deadline(started, timeout, kind, pending.as_ref());
                if now >= deadline {
                    return Err(FindErr::WakeNotReady {
                        pane: pane.clone(),
                        reason: format!(
                            "timed out after {} ms waiting for resumed provider to report ready",
                            now.duration_since(started).unsigned_abs().as_millis()
                        ),
                    });
                }
                std::thread::sleep(
                    deadline
                        .duration_since(now)
                        .unsigned_abs()
                        .min(WAKE_READY_POLL),
                );
            }
        }
    }
}

/// `wait_for_resumed_provider` for a caller holding workspace paths rather than an open
/// [`Store`], such as raw `rimz pane send <pane_id>`.
pub fn wait_for_resumed_provider_at(
    paths: &crate::StatePaths,
    runtime: &crate::RuntimePaths,
    pane: &PaneId,
    kind: &AgentKind,
    agent_id: &AgentSessionId,
) -> Result<(), FindErr> {
    let Some(store) = Store::open_existing(paths.clone(), runtime.clone()) else {
        return Err(FindErr::WakeNotReady {
            pane: pane.clone(),
            reason: "workspace store is unavailable while waiting for resumed provider".to_owned(),
        });
    };
    wait_for_resumed_provider(&store, pane, kind, agent_id)
}

/// The pane hosting the agent `(kind, launch)`, `None` when no listed pane hosts it, by
/// one read of the lookup on `mux`, the backend pick's notices pushed to `notices` for
/// the caller to print once.
pub fn locate(
    workspace: &ResolvedWorkspace,
    store: &Store,
    mux: Option<MuxName>,
    kind: &AgentKind,
    launch: &AgentSessionId,
    notices: &mut Vec<String>,
) -> Result<Option<AgentPane>, HostingErr> {
    #[cfg(feature = "testkit")]
    crate::testkit::rendezvous("RIMZ_TEST_AGENT_PANE_BEFORE_READ");
    read_answer(workspace, store, mux, kind, launch, notices).map(|(_, pane)| pane)
}

/// The pane hosting the agent `(kind, launch)`, read, woken, and read again; the
/// notices of both reads are pushed to `notices` for the caller to print once.
/// Focus callers use this entry point and do not block on a hibernated provider's startup.
pub fn find(
    workspace: &ResolvedWorkspace,
    store: &Store,
    mux: Option<MuxName>,
    kind: &AgentKind,
    launch: &AgentSessionId,
    notices: &mut Vec<String>,
) -> Result<AgentPane, FindErr> {
    #[cfg(feature = "testkit")]
    crate::testkit::rendezvous("RIMZ_TEST_AGENT_PANE_BEFORE_READ");
    find_with(
        mux,
        |mux| read_answer(workspace, store, mux, kind, launch, notices),
        |pane| match crate::harness::hibernate::wake_pane(
            store,
            pane,
            crate::harness::hibernate::WakeCause::Focus,
        ) {
            Ok(
                crate::harness::hibernate::Woken::NotHibernating
                | crate::harness::hibernate::Woken::Resuming { .. },
            ) => Ok(()),
            Err(source) => Err(FindErr::Wake {
                pane: pane.clone(),
                source,
            }),
        },
        |_| Ok(()),
    )
    .map(|(pane, ())| pane)
}

pub fn find_loaded(
    workspace: &ResolvedWorkspace,
    store: &Store,
    mux: Option<MuxName>,
    kind: &AgentKind,
    launch: &AgentSessionId,
    notices: &mut Vec<String>,
) -> Result<Option<AgentPane>, FindErr> {
    #[cfg(feature = "testkit")]
    crate::testkit::rendezvous("RIMZ_TEST_AGENT_PANE_BEFORE_READ");
    let (mux, first) =
        read_answer(workspace, store, mux, kind, launch, notices).map_err(FindErr::Read)?;
    let first = first.ok_or(FindErr::Nowhere)?;
    let loaded =
        crate::harness::hibernate::ensure_loaded_pane(store, &first.pane_id).map_err(|source| {
            FindErr::Wake {
                pane: first.pane_id.clone(),
                source,
            }
        })?;
    if !loaded {
        return Ok(None);
    }
    #[cfg(feature = "testkit")]
    crate::testkit::rendezvous("RIMZ_TEST_AGENT_PANE_AFTER_WAKE");
    let (_, second) =
        read_answer(workspace, store, Some(mux), kind, launch, notices).map_err(FindErr::Read)?;
    match second {
        Some(second)
            if second.pane_id == first.pane_id && second.session_name == first.session_name =>
        {
            Ok(Some(second))
        }
        _ => Err(FindErr::Moved {
            pane: first.pane_id,
        }),
    }
}

pub(super) fn find_for_close(
    workspace: &ResolvedWorkspace,
    store: &Store,
    mux: Option<MuxName>,
    kind: &AgentKind,
    launch: &AgentSessionId,
    notices: &mut Vec<String>,
) -> Result<(AgentPane, crate::harness::hibernate::ClosingWithdrawal), FindErr> {
    #[cfg(feature = "testkit")]
    crate::testkit::rendezvous("RIMZ_TEST_AGENT_PANE_BEFORE_READ");
    let mut withdrawn = None;
    let found = find_with(
        mux,
        |mux| read_answer(workspace, store, mux, kind, launch, notices),
        |pane| {
            withdrawn = Some(
                crate::harness::hibernate::withdraw_pane_for_close(store.paths(), pane).map_err(
                    |source| FindErr::Wake {
                        pane: pane.clone(),
                        source,
                    },
                )?,
            );
            Ok(())
        },
        |_| Ok(()),
    );
    let withdrawal = crate::harness::hibernate::ClosingWithdrawal::new(store.paths(), withdrawn);
    found.map(|(pane, ())| (pane, withdrawal))
}

pub fn open_writer(
    workspace: &ResolvedWorkspace,
    store: &Store,
    mux: Option<MuxName>,
    kind: &AgentKind,
    launch: &AgentSessionId,
    notices: &mut Vec<String>,
) -> Result<(AgentPane, PaneWriter), FindErr> {
    open_writer_with(
        workspace,
        store,
        mux,
        kind,
        launch,
        notices,
        WriterWake::Wake,
    )?
    .ok_or(FindErr::Nowhere)
}

pub fn open_loaded_writer(
    workspace: &ResolvedWorkspace,
    store: &Store,
    mux: Option<MuxName>,
    kind: &AgentKind,
    launch: &AgentSessionId,
    notices: &mut Vec<String>,
) -> Result<Option<(AgentPane, PaneWriter)>, FindErr> {
    open_writer_with(
        workspace,
        store,
        mux,
        kind,
        launch,
        notices,
        WriterWake::SkipSleeping,
    )
}

#[derive(Clone, Copy)]
enum WriterWake {
    Wake,
    SkipSleeping,
}

fn open_writer_with(
    workspace: &ResolvedWorkspace,
    store: &Store,
    mux: Option<MuxName>,
    kind: &AgentKind,
    launch: &AgentSessionId,
    notices: &mut Vec<String>,
    wake: WriterWake,
) -> Result<Option<(AgentPane, PaneWriter)>, FindErr> {
    #[cfg(feature = "testkit")]
    crate::testkit::rendezvous("RIMZ_TEST_AGENT_PANE_BEFORE_READ");
    let (mux, first) =
        read_answer(workspace, store, mux, kind, launch, notices).map_err(FindErr::Read)?;
    let first = first.ok_or(FindErr::Nowhere)?;
    match wake {
        WriterWake::Wake => match crate::harness::hibernate::wake_pane(
            store,
            &first.pane_id,
            crate::harness::hibernate::WakeCause::Command,
        ) {
            Ok(crate::harness::hibernate::Woken::NotHibernating) => {}
            Ok(crate::harness::hibernate::Woken::Resuming { kind, agent_id }) => {
                wait_for_resumed_provider(store, &first.pane_id, &kind, &agent_id)?;
            }
            Err(source) => {
                return Err(FindErr::Wake {
                    pane: first.pane_id,
                    source,
                });
            }
        },
        WriterWake::SkipSleeping => {
            let loaded = crate::harness::hibernate::ensure_loaded_pane(store, &first.pane_id)
                .map_err(|source| FindErr::Wake {
                    pane: first.pane_id.clone(),
                    source,
                })?;
            if !loaded {
                return Ok(None);
            }
        }
    }
    let writer = PaneWriter::open(
        Some(store.runtime_paths()),
        &first.pane_id,
        &first.session_name,
    )
    .map_err(|source| FindErr::Lock {
        pane: first.pane_id.clone(),
        source,
    })?;
    #[cfg(feature = "testkit")]
    crate::testkit::rendezvous("RIMZ_TEST_AGENT_PANE_AFTER_WAKE");
    let (_, second) =
        read_answer(workspace, store, Some(mux), kind, launch, notices).map_err(FindErr::Read)?;
    match second {
        Some(second)
            if second.pane_id == first.pane_id && second.session_name == first.session_name =>
        {
            Ok(Some((second, writer)))
        }
        _ => Err(FindErr::Moved {
            pane: first.pane_id,
        }),
    }
}

fn read_answer(
    workspace: &ResolvedWorkspace,
    store: &Store,
    mux: Option<MuxName>,
    kind: &AgentKind,
    launch: &AgentSessionId,
    notices: &mut Vec<String>,
) -> Result<(MuxName, Option<AgentPane>), HostingErr> {
    match read_hosting(workspace, store, mux) {
        Ok(mut read) => {
            notices.extend(read.take_notices());
            let answer = read.agent_hosting(kind, launch);
            let pane = match (answer.hosting, answer.holder) {
                (
                    Hosting::Pane {
                        pane_id,
                        session_name,
                    },
                    Some(holder),
                ) => Some(AgentPane {
                    pane_id,
                    session_name,
                    holder: (holder.kind.clone(), holder.agent_id.clone()),
                }),
                _ => None,
            };
            Ok((read.mux(), pane))
        }
        Err(mut err) => {
            notices.append(&mut err.notices);
            Err(err)
        }
    }
}

/// Read, wake the answered pane, `hold` it, and read again on the first read's backend:
/// the hold comes back with the second read's answer only when both reads answer the same
/// pane and session, and is dropped otherwise.
fn find_with<H>(
    mux: Option<MuxName>,
    mut read: impl FnMut(Option<MuxName>) -> Result<(MuxName, Option<AgentPane>), HostingErr>,
    wake: impl FnOnce(&PaneId) -> Result<(), FindErr>,
    hold: impl FnOnce(&AgentPane) -> Result<H, MuxErr>,
) -> Result<(AgentPane, H), FindErr> {
    let (mux, first) = read(mux).map_err(FindErr::Read)?;
    let first = first.ok_or(FindErr::Nowhere)?;
    wake(&first.pane_id)?;
    let held = hold(&first).map_err(|source| FindErr::Lock {
        pane: first.pane_id.clone(),
        source,
    })?;
    #[cfg(feature = "testkit")]
    crate::testkit::rendezvous("RIMZ_TEST_AGENT_PANE_AFTER_WAKE");
    let (_, second) = read(Some(mux)).map_err(FindErr::Read)?;
    match second {
        Some(second)
            if second.pane_id == first.pane_id && second.session_name == first.session_name =>
        {
            Ok((second, held))
        }
        _ => Err(FindErr::Moved {
            pane: first.pane_id,
        }),
    }
}

#[cfg(test)]
mod tests;
