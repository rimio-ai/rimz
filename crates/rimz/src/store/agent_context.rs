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
pub use fixture::{merge_observed, path_for, write, write_record};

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

pub fn read_one(runtime: &RuntimePaths, kind: &str, agent_id: &str) -> Option<AgentContextRecord> {
    sidecar::read_one(&runtime.agent_context_dir, kind, agent_id)
}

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

pub(crate) fn merge_turn_error(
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

pub(crate) fn merge_turn_opened_by(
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
    static CONTEXT_PARSE_CACHE: sidecar::ParseCache<AgentContextRecord> =
        sidecar::ParseCache::default();
}

pub fn read_all(runtime: &RuntimePaths) -> Vec<AgentContextRecord> {
    CONTEXT_PARSE_CACHE.with(|cache| sidecar::read_all(&runtime.agent_context_dir, cache))
}

pub(crate) fn read_for_keys<'a>(
    runtime: &RuntimePaths,
    keys: impl IntoIterator<Item = (&'a str, &'a str)>,
) -> Vec<AgentContextRecord> {
    CONTEXT_PARSE_CACHE
        .with(|cache| sidecar::read_for_keys(&runtime.agent_context_dir, keys, cache))
}

pub(crate) fn read_for_keys_with_holds<'a>(
    runtime: &RuntimePaths,
    keys: impl IntoIterator<Item = (&'a str, &'a str, bool)>,
) -> Vec<AgentContextRecord> {
    CONTEXT_PARSE_CACHE
        .with(|cache| sidecar::read_for_keys_with_holds(&runtime.agent_context_dir, keys, cache))
}

pub(crate) fn remove(runtime: &RuntimePaths, kind: &str, agent_id: &str) -> std::io::Result<()> {
    sidecar::remove_locked::<AgentContextRecord>(
        runtime,
        &runtime.agent_context_dir,
        kind,
        agent_id,
    )
    .map_err(|error| match error {
        atomic::AtomicErr::Io { source, .. } => source,
        other => std::io::Error::other(other),
    })
}

#[cfg(test)]
mod tests;
