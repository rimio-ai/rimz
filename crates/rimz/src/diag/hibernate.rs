use std::path::Path;

use crate::disk::paths::StatePaths;
use crate::ids::{PaneId, WorkspaceId};

const HIBERNATE_LOG_NAME: &str = "hibernate.log.jsonl";

#[derive(serde::Serialize)]
#[serde(tag = "event", rename = "wake")]
pub(crate) struct WakeEvent<'a> {
    pub(crate) since: jiff::Timestamp,
    pub(crate) reclaimed_bytes: u64,
    pub(crate) trigger: &'a str,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(crate) input_bytes: Option<usize>,
    pub(crate) wake_ms: u64,
    pub(crate) focus_to_wake_ms: Option<u64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(crate) dwell: Option<&'a str>,
    pub(crate) error: Option<&'a str>,
}

pub(crate) fn record(
    paths: &StatePaths,
    pane_id: &PaneId,
    kind: &crate::ids::AgentKind,
    agent_id: &crate::ids::AgentSessionId,
    event: WakeEvent<'_>,
) {
    #[derive(serde::Serialize)]
    struct Record<'a> {
        at: jiff::Timestamp,
        workspace_id: &'a WorkspaceId,
        pane_id: &'a PaneId,
        kind: &'a crate::ids::AgentKind,
        agent_id: &'a crate::ids::AgentSessionId,
        #[serde(flatten)]
        event: WakeEvent<'a>,
    }
    crate::disk::rotating::append(
        &paths.audit_path(HIBERNATE_LOG_NAME),
        crate::disk::retention::ROTATING_LOG_MAX_BYTES,
        &Record {
            at: jiff::Timestamp::now(),
            workspace_id: &paths.workspace_id,
            pane_id,
            kind,
            agent_id,
            event,
        },
    );
}

pub(crate) fn wake_lock_timeout(
    paths: &StatePaths,
    pane_id: &PaneId,
    lock_path: &Path,
    withdrawn: usize,
) {
    #[derive(serde::Serialize)]
    #[serde(tag = "event", rename = "wake_lock_timeout")]
    struct Record<'a> {
        at: jiff::Timestamp,
        workspace_id: &'a WorkspaceId,
        pane_id: &'a PaneId,
        lock_path: &'a Path,
        withdrawn: usize,
    }
    crate::disk::rotating::append(
        &paths.audit_path(HIBERNATE_LOG_NAME),
        crate::disk::retention::ROTATING_LOG_MAX_BYTES,
        &Record {
            at: jiff::Timestamp::now(),
            workspace_id: &paths.workspace_id,
            pane_id,
            lock_path,
            withdrawn,
        },
    );
}
