use std::path::PathBuf;

use jiff::Timestamp;

use crate::agents::context::record::AgentContextRecord;
use crate::agents::context::{AgentContext, ContextObservation};
use crate::disk::atomic;
use crate::disk::paths::RuntimePaths;
use crate::store::sidecar;

use super::{update_record, write_observation};

/// Sidecar file for one session's record; test fixture access only.
pub fn path_for(runtime: &RuntimePaths, kind: &str, agent_id: &str) -> PathBuf {
    sidecar::path(
        &runtime.agent_context_dir,
        <AgentContextRecord as sidecar::SidecarRecord>::FILE_PREFIX,
        kind,
        agent_id,
    )
}

/// Persist a fully-shaped sidecar fixture while preserving concurrently owned
/// cost and spend state. Production mutations use [`update_record`].
#[doc(hidden)]
pub fn write_record(
    runtime: &RuntimePaths,
    record: &AgentContextRecord,
) -> Result<(), atomic::AtomicErr> {
    let observed_at = record.context.observed_at;
    update_record(
        runtime,
        record.kind.as_str(),
        record.agent_id.as_str(),
        observed_at,
        |current, existed| current.apply_fixture(record.clone(), existed),
    )
    .map(|_| ())
}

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
