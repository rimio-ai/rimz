//! Latest-wins per-session agent-context sidecar.
//!
//! High-frequency enrichment is written here by the context producers — the
//! statusline, hook ingestion/local transcript refresh, and detached
//! helpers (CLI paths), plus the elder renderer's producer-side triggers (the
//! in-process snapshot-produce backstop and the transcript watcher,
//! `sidebar_pane::app::transcript_watch`) — as one atomic file per
//! `(kind, agent_id)` session under the runtime `agent_context/` dir. The
//! snapshot read-side folds it in through
//! [`crate::store::snapshot::SidebarSnapshot::with_agent_context`]. It never
//! touches the durable event log: this is display-only latency, not truth
//! ("Durability first", `docs/internals/store.md`).
//!
//! A sidecar ends with its session: a session-ending hook (Claude's
//! `SessionEnd` fires on `/clear` and an in-process `/resume` too) removes it in
//! the CLI's lifecycle hook, and the same provider process then writes a fresh
//! sidecar under the new session id. A first reading therefore cannot carry
//! anything from its predecessor; see [`write_observation()`]'s `owner_started_at`.
//!
//! Ownership: every renderer's fetch worker reads this module through the
//! shared enrichment fold; writes stay producer-side (CLI paths and the
//! elder's triggers above) and are cache-class — rename atomicity, no fsync,
//! rebuilt from provider state. "Sidebar is read-only on the store" is about
//! durable truth: nothing here reaches the event log, and the
//! `cargo xtask invariants` greps enforce that boundary.

use std::sync::Arc;

use jiff::Timestamp;

use crate::agents::context::record::AgentContextRecord;
use crate::agents::context::{AgentContext, AgentTurnError, ContextObservation};
use crate::agents::{AgentSpec, AgentState, AgentStatus, LocalContextRefresh};
use crate::disk::atomic;
use crate::disk::parse_cache::KeyedParseCache;
use crate::disk::paths::RuntimePaths;
use crate::ids::MessageId;
use crate::store::sidecar;

#[cfg(any(test, feature = "testkit"))]
pub mod fixture;
#[cfg(any(test, feature = "testkit"))]
pub use fixture::{path_for, write_record};

impl sidecar::SidecarRecord for AgentContextRecord {
    const FILE_PREFIX: &'static str = "ctx";

    fn kind(&self) -> &str {
        self.kind.as_str()
    }

    fn agent_id(&self) -> &str {
        self.agent_id.as_str()
    }
}

pub fn write_observation(
    runtime: &RuntimePaths,
    kind: &str,
    observation: &ContextObservation,
    owner_started_at: Option<Timestamp>,
    mut on_event: impl FnMut(&'static str) -> bool,
) -> Result<bool, atomic::AtomicErr> {
    let observed_at = observation.context.observed_at;
    update_record(
        runtime,
        kind,
        observation.agent_id.as_str(),
        observed_at,
        |record, existed| {
            record.apply_observation(existed, kind, observation, owner_started_at, &mut on_event)
        },
    )
}

#[cfg(any(test, feature = "testkit"))]
pub fn write(
    runtime: &RuntimePaths,
    kind: &str,
    agent_id: &str,
    context: &AgentContext,
    owner_started_at: Option<Timestamp>,
    turn_error_observed: bool,
) -> Result<(), atomic::AtomicErr> {
    let observation = ContextObservation {
        agent_id: agent_id.into(),
        context: context.clone(),
        provider_at_rest: false,
        provider_permission_pending: None,
        turn_error_observed,
        request_retry_observed: false,
        permission_mode_observed: false,
        session_name_observed: false,
    };
    write_observation(runtime, kind, &observation, owner_started_at, |_| true).map(|_| ())
}

/// Attach provider context sidecars to live active or resting roots before a
/// caller makes an ownership or reaping decision. Missing sidecars leave the
/// durable lifecycle status authoritative. A test of a caller stages two live
/// holders of one launch, rests the one the bare rows would pick with
/// `agent_context::write`, and names the expected row outright: an expectation
/// computed by `launch_row` over the same rows passes either way.
pub fn attach_rest_certificates<'a>(
    runtime: &RuntimePaths,
    agents: impl IntoIterator<Item = &'a mut AgentState>,
) {
    for agent in agents {
        if agent.ended_at.is_some()
            || agent.is_provider_subagent()
            || !matches!(
                agent.status,
                AgentStatus::Running
                    | AgentStatus::Waiting
                    | AgentStatus::Idle
                    | AgentStatus::Success
            )
        {
            continue;
        }
        agent.attach_context(
            read_cached_one(runtime, agent.kind.as_str(), agent.agent_id.as_str())
                .map(|record| record.context.clone()),
        );
    }
}

/// Attach display context to launched children that have not ended, regardless of stored status.
pub fn attach_child_display_context<'a>(
    runtime: &RuntimePaths,
    agents: impl IntoIterator<Item = &'a mut AgentState>,
) {
    for agent in agents {
        if !agent.is_launched_child() || agent.ended_at.is_some() {
            continue;
        }
        agent.attach_context(
            read_one(runtime, agent.kind.as_str(), agent.agent_id.as_str())
                .map(|record| record.context),
        );
    }
}

/// Mutate one session record against the latest published bytes while holding
/// its per-record lock. The closure receives whether valid prior bytes existed;
/// a `false` result leaves the sidecar untouched. When a write leaves a stored
/// waiting settle (`NativeWait` or `PlanProposed`) cleared or non-waiting, this
/// stamps `context.wait_released_at` monotonically with `observed_at` and
/// clears `context.wait_observed_at` in the same write, while carrying any
/// existing release stamp (including one recorded via `record_wait_release`)
/// across writes that replace the context.
pub fn update_record(
    runtime: &RuntimePaths,
    kind: &str,
    agent_id: &str,
    observed_at: Timestamp,
    update: impl FnOnce(&mut AgentContextRecord, bool) -> bool,
) -> Result<bool, atomic::AtomicErr> {
    sidecar::update(
        runtime,
        &runtime.agent_context_dir,
        kind,
        agent_id,
        |prior: Option<AgentContextRecord>| {
            let existed = prior.is_some();
            let mut record = prior.unwrap_or_else(|| {
                AgentContextRecord::new(kind, agent_id, AgentContext::new(kind, observed_at))
            });
            let had_waiting_settle = record.context.has_waiting_settle();
            let prior_wait_released_at = record.context.wait_released_at;
            if !update(&mut record, existed) {
                return None;
            }
            let released = had_waiting_settle && !record.context.has_waiting_settle();
            let carried = record.context.wait_released_at.max(prior_wait_released_at);
            record.context.wait_released_at = if released {
                carried.max(Some(observed_at))
            } else {
                carried
            };
            if released {
                record.context.wait_observed_at = None;
            }
            Some(record)
        },
    )
}

/// Read one sidecar directly from disk, bypassing the long-lived parse cache.
/// Writers use this before a read-modify-write so they merge against the latest
/// published bytes, not the last value a sidebar consumer happened to parse.
pub fn read_one(runtime: &RuntimePaths, kind: &str, agent_id: &str) -> Option<AgentContextRecord> {
    sidecar::read_one(&runtime.agent_context_dir, kind, agent_id)
}

/// Due-session reads must not evict the projection cache's deferred records.
pub(crate) fn read_cached_one(
    runtime: &RuntimePaths,
    kind: &str,
    agent_id: &str,
) -> Option<Arc<AgentContextRecord>> {
    thread_local! {
        static CACHE: KeyedParseCache<AgentContextRecord> = KeyedParseCache::default();
    }
    let path = sidecar::path(
        &runtime.agent_context_dir,
        <AgentContextRecord as sidecar::SidecarRecord>::FILE_PREFIX,
        kind,
        agent_id,
    );
    let record = CACHE.with(|cache| cache.read_json(&path).ok().flatten())?;
    (record.kind.as_str() == kind && record.agent_id.as_str() == agent_id).then_some(record)
}

/// Merge transcript-derived local context into a sidecar record. Each patch
/// updates tokens, cost, model identity/display, observed reasoning effort, and
/// the transcript stat gate through its `FieldPatch` choices (setting, clearing,
/// or keeping each field); when `LocalContextPatch::model_yields_to_rich` is
/// set, model identity/display and effort yield once a rich-context push has
/// landed (`AgentContextRecord::rich_observed_at`).
pub fn merge_local_context(
    runtime: &RuntimePaths,
    definition: &AgentSpec,
    agent_id: &str,
    refresh: LocalContextRefresh,
    observed_at: Timestamp,
) -> Result<(), atomic::AtomicErr> {
    update_record(
        runtime,
        definition.kind,
        agent_id,
        observed_at,
        |record, _| record.apply_local_refresh(definition, refresh, observed_at),
    )
    .map(|_| ())
}

pub fn merge_observed(
    runtime: &RuntimePaths,
    kind: &str,
    agent_id: &str,
    context: AgentContext,
) -> Result<bool, atomic::AtomicErr> {
    let observed_at = context.observed_at;
    update_record(runtime, kind, agent_id, observed_at, |record, _| {
        record.merge_observed(kind, context, observed_at)
    })
}

pub(crate) fn merge_observation(
    runtime: &RuntimePaths,
    kind: &str,
    observation: ContextObservation,
) -> Result<bool, atomic::AtomicErr> {
    let observed_at = observation.context.observed_at;
    let agent_id = observation.agent_id.clone();
    update_record(
        runtime,
        kind,
        agent_id.as_str(),
        observed_at,
        |record, _| record.merge_context_observation(kind, observation, observed_at),
    )
}

pub(crate) fn clear_request_retry(
    runtime: &RuntimePaths,
    kind: &str,
    agent_id: &str,
    observed_at: Timestamp,
) -> Result<bool, atomic::AtomicErr> {
    if read_cached_one(runtime, kind, agent_id)
        .is_none_or(|record| record.context.request_retry.is_none())
    {
        return Ok(false);
    }
    update_record(runtime, kind, agent_id, observed_at, |record, existed| {
        existed && record.clear_request_retry(observed_at)
    })
}

/// Merge one mod reading onto the session's sidecar record (see
/// `AgentContextRecord::merge_mod_reading`); the statusline's whole-record
/// push is [`write_observation()`]. `owner_started_at` floors the first windows as there.
/// Returns whether anything changed and was written.
pub fn merge_mod_reading(
    runtime: &RuntimePaths,
    kind: &str,
    agent_id: &str,
    context: AgentContext,
    owner_started_at: Option<Timestamp>,
) -> Result<bool, atomic::AtomicErr> {
    let observed_at = context.observed_at;
    update_record(runtime, kind, agent_id, observed_at, |record, _| {
        record.merge_mod_reading(kind, context, owner_started_at)
    })
}

/// Merge a provider-native turn-error marker into the latest sidecar record.
/// The marker is display-only enrichment and shares the same self-clear rule as
/// transcript-detected turn errors: any newer lifecycle heartbeat moves
/// `last_activity` past `marker.at`.
pub fn merge_turn_error(
    runtime: &RuntimePaths,
    kind: &str,
    agent_id: &str,
    marker: AgentTurnError,
) -> Result<bool, atomic::AtomicErr> {
    let observed_at = Timestamp::now();
    update_record(runtime, kind, agent_id, observed_at, |record, _| {
        record.merge_turn_error(kind, marker, observed_at)
    })
}

/// Replace the delivered messages that opened the current turn. An empty set
/// is meaningful: a human-opened turn clears causality from the prior turn.
pub fn merge_turn_opened_by(
    runtime: &RuntimePaths,
    kind: &str,
    agent_id: &str,
    message_ids: Vec<MessageId>,
) -> Result<bool, atomic::AtomicErr> {
    let observed_at = Timestamp::now();
    update_record(runtime, kind, agent_id, observed_at, |record, _| {
        if record.context.turn_opened_by == message_ids {
            return false;
        }
        record.context.source = kind.to_owned();
        record.context.turn_opened_by = message_ids;
        record.context.observed_at = observed_at;
        true
    })
}

/// Set or clear the producer-recorded open local-session wait timestamp
/// (`AgentContext::wait_observed_at`) for `(kind, agent_id)`. Checks the
/// stat-gated parse cache before acquiring the per-record lock so steady-state
/// passes whose stored value already matches (or whose pre-probe `pass_at`
/// does not postdate a stored `wait_released_at`) perform no lock or write.
///
/// - `Some(wait_at)`: updates only `wait_observed_at` on an existing record and creates a minimal
///   record when none exists, except when the stored `wait_released_at` is at or after `pass_at`
///   (the observation may have been read before that release; the field is left as it is).
/// - `None`: clears `wait_observed_at` on an existing record without touching `wait_released_at` or
///   any other field, and creates no record when absent.
pub(crate) fn record_wait_observed(
    runtime: &RuntimePaths,
    kind: &str,
    agent_id: &str,
    wait_at: Option<Timestamp>,
    pass_at: Timestamp,
) -> Result<bool, atomic::AtomicErr> {
    let cached = read_cached_one(runtime, kind, agent_id);
    match wait_at {
        Some(wait_at) => {
            let skip = |record: &AgentContextRecord| {
                record.context.wait_observed_at == Some(wait_at)
                    || record
                        .context
                        .wait_released_at
                        .is_some_and(|released_at| released_at >= pass_at)
            };
            if cached.as_deref().is_some_and(skip) {
                return Ok(false);
            }
            update_record(runtime, kind, agent_id, wait_at, |record, _| {
                if skip(record) {
                    return false;
                }
                record.context.wait_observed_at = Some(wait_at);
                true
            })
        }
        None => {
            if cached.is_none_or(|record| record.context.wait_observed_at.is_none()) {
                return Ok(false);
            }
            update_record(
                runtime,
                kind,
                agent_id,
                Timestamp::UNIX_EPOCH,
                |record, existed| existed && record.context.wait_observed_at.take().is_some(),
            )
        }
    }
}

/// Record that a watched wait for `(kind, agent_id)` ended at `released_at`,
/// clearing any stored `wait_observed_at` in the same write. Keeps
/// `wait_released_at` monotonic (an existing stamp at or after `released_at`
/// still clears a set `wait_observed_at`, and leaves the sidecar untouched
/// when `wait_observed_at` is already absent) and changes no other field on an
/// existing record; when no sidecar exists yet, writes a minimal record
/// carrying the stamp so live readers see it on the same pass.
pub(crate) fn record_wait_release(
    runtime: &RuntimePaths,
    kind: &str,
    agent_id: &str,
    released_at: Timestamp,
) -> Result<bool, atomic::AtomicErr> {
    update_record(runtime, kind, agent_id, released_at, |record, _| {
        let stamp_advances = !record
            .context
            .wait_released_at
            .is_some_and(|existing| existing >= released_at);
        let clears_observed = record.context.wait_observed_at.take().is_some();
        if !stamp_advances && !clears_observed {
            return false;
        }
        if stamp_advances {
            record.context.wait_released_at = Some(released_at);
        }
        true
    })
}

thread_local! {
    /// Per-thread parse cache keyed by the full file stamp, including inode.
    /// Normal reads cost one stat per file; deferred caller checks retain
    /// the parse without metadata IO.
    static CONTEXT_PARSE_CACHE: sidecar::ParseCache<AgentContextRecord> =
        sidecar::ParseCache::default();
}

/// Read every session's context sidecar. Tolerant: an unreadable or malformed
/// file is skipped, never fatal — enrichment, not correctness. Liveness gating
/// happens at the rollup join.
/// Steady-state cost on a long-lived thread is one stat per file; only a
/// changed file re-reads and re-parses (see `CONTEXT_PARSE_CACHE`).
pub fn read_all(runtime: &RuntimePaths) -> Vec<AgentContextRecord> {
    CONTEXT_PARSE_CACHE.with(|cache| sidecar::read_all(&runtime.agent_context_dir, cache))
}

/// Read context only for identities already present in the snapshot.
pub(crate) fn read_for_keys<'a>(
    runtime: &RuntimePaths,
    keys: impl IntoIterator<Item = (&'a str, &'a str)>,
) -> Vec<AgentContextRecord> {
    CONTEXT_PARSE_CACHE
        .with(|cache| sidecar::read_for_keys(&runtime.agent_context_dir, keys, cache))
}

/// Deferred keys retain the last parse without a stat; cadence belongs to the caller.
pub(crate) fn read_for_keys_with_holds<'a>(
    runtime: &RuntimePaths,
    keys: impl IntoIterator<Item = (&'a str, &'a str, bool)>,
) -> Vec<AgentContextRecord> {
    CONTEXT_PARSE_CACHE
        .with(|cache| sidecar::read_for_keys_with_holds(&runtime.agent_context_dir, keys, cache))
}

/// Remove a session's sidecar on `SessionEnd` or reap. Best-effort:
/// a missing file is success.
pub fn remove(runtime: &RuntimePaths, kind: &str, agent_id: &str) -> std::io::Result<()> {
    sidecar::remove_locked::<AgentContextRecord>(
        runtime,
        &runtime.agent_context_dir,
        kind,
        agent_id,
    )
    .map_err(|error| match error {
        atomic::AtomicErr::Io { source, .. } => source,
        atomic::AtomicErr::Json(source) => std::io::Error::other(source),
        error @ atomic::AtomicErr::Exists { .. } => {
            std::io::Error::new(std::io::ErrorKind::AlreadyExists, error)
        }
    })
}

#[cfg(test)]
mod tests;
