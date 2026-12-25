use std::path::PathBuf;

use serde::{Deserialize, Serialize};

use crate::agents::state::IdleStop;
use crate::disk::atomic;
use crate::disk::lock::{self, WorkspaceLock};
use crate::disk::paths::StatePaths;
use crate::ids::{AgentKind, AgentSessionId};

const IDLE_STOP_VERSION: u32 = 1;

#[derive(Debug, thiserror::Error)]
pub enum IdleStopErr {
    #[error(transparent)]
    Lock(#[from] lock::LockErr),
    #[error(transparent)]
    Atomic(#[from] atomic::AtomicErr),
    #[error(
        "the idle-stop record {} exists but cannot be read, so it was left unchanged",
        path.display()
    )]
    Unreadable { path: PathBuf },
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct IdleStopRequest {
    pub kind: AgentKind,
    pub agent_id: AgentSessionId,
    #[serde(flatten)]
    pub stop: IdleStop,
}

#[derive(Serialize, Deserialize)]
struct IdleStopRecord {
    version: u32,
    requests: Vec<IdleStopRequest>,
}

pub fn read(paths: &StatePaths) -> Vec<IdleStopRequest> {
    read_checked(paths).unwrap_or_default()
}

fn read_checked(paths: &StatePaths) -> Option<Vec<IdleStopRequest>> {
    match std::fs::read(&paths.idle_stop_requests) {
        Ok(bytes) => serde_json::from_slice::<IdleStopRecord>(&bytes)
            .ok()
            .filter(|record| record.version == IDLE_STOP_VERSION)
            .map(|record| record.requests),
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => Some(Vec::new()),
        Err(_) => None,
    }
}

pub fn arm(paths: &StatePaths, request: IdleStopRequest) -> Result<(), IdleStopErr> {
    edit(paths, |requests| {
        requests
            .retain(|pending| pending.kind != request.kind || pending.agent_id != request.agent_id);
        requests.push(request);
        (true, ())
    })
}

pub(crate) fn arm_unless_pending(
    paths: &StatePaths,
    request: IdleStopRequest,
) -> Result<bool, IdleStopErr> {
    edit(paths, |requests| {
        if has_request(requests, &request.kind, &request.agent_id) {
            return (false, false);
        }
        requests.push(request);
        (true, true)
    })
}

pub(crate) fn withdraw(
    paths: &StatePaths,
    kind: &AgentKind,
    agent_id: &AgentSessionId,
) -> Result<bool, IdleStopErr> {
    if !has_request(&read(paths), kind, agent_id) {
        return Ok(false);
    }
    edit(paths, |requests| {
        let before = requests.len();
        requests.retain(|request| request.kind != *kind || request.agent_id != *agent_id);
        let dropped = requests.len() != before;
        (dropped, dropped)
    })
}

pub(crate) fn withdraw_before(
    paths: &StatePaths,
    kind: &AgentKind,
    agent_id: &AgentSessionId,
    at: jiff::Timestamp,
) -> Result<Option<IdleStop>, IdleStopErr> {
    if !has_request(&read(paths), kind, agent_id) {
        return Ok(None);
    }
    edit(paths, |requests| {
        let mut dropped = None;
        requests.retain(|request| {
            let drop = request.kind == *kind
                && request.agent_id == *agent_id
                && request.stop.requested_at < at;
            if drop {
                dropped = Some(request.stop.clone());
            }
            !drop
        });
        (dropped.is_some(), dropped)
    })
}

fn has_request(requests: &[IdleStopRequest], kind: &AgentKind, agent_id: &AgentSessionId) -> bool {
    requests
        .iter()
        .any(|request| request.kind == *kind && request.agent_id == *agent_id)
}

fn edit<T>(
    paths: &StatePaths,
    mutate: impl FnOnce(&mut Vec<IdleStopRequest>) -> (bool, T),
) -> Result<T, IdleStopErr> {
    let _guard = WorkspaceLock::acquire(&paths.workspace_lock)?;
    let mut requests = read_checked(paths).ok_or_else(|| IdleStopErr::Unreadable {
        path: paths.idle_stop_requests.clone(),
    })?;
    let (changed, output) = mutate(&mut requests);
    if changed {
        atomic::write_temp_then_rename(
            &paths.idle_stop_requests,
            &IdleStopRecord {
                version: IDLE_STOP_VERSION,
                requests,
            },
        )?;
    }
    Ok(output)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::ids::WorkspaceId;
    use jiff::Timestamp;

    fn request(id: &str, after_secs: u64) -> IdleStopRequest {
        IdleStopRequest {
            kind: AgentKind::new_unchecked("claude"),
            agent_id: AgentSessionId::from(id),
            stop: IdleStop {
                after_secs,
                requested_at: Timestamp::UNIX_EPOCH,
                requested_by: (after_secs == 180).then(|| "@lead".to_owned()),
            },
        }
    }

    #[test]
    fn a_request_round_trips_is_replaced_and_withdraws() {
        let dir = tempfile::tempdir().expect("tempdir");
        let paths = StatePaths::under(WorkspaceId::from_project_root(dir.path()), dir.path())
            .expect("paths");
        let kind = AgentKind::new_unchecked("claude");

        assert!(read(&paths).is_empty());
        let held = WorkspaceLock::acquire(&paths.workspace_lock).expect("hold the lock");
        assert!(!withdraw(&paths, &kind, &"a".into()).expect("withdraw nothing, lock-free"));
        assert_eq!(
            withdraw_before(&paths, &kind, &"a".into(), Timestamp::MAX).expect("lock-free"),
            None
        );
        drop(held);
        assert!(!paths.idle_stop_requests.exists());

        arm(&paths, request("a", 180)).expect("arm a");
        arm(&paths, request("b", 60)).expect("arm b");
        assert_eq!(read(&paths), [request("a", 180), request("b", 60)]);
        assert_eq!(
            serde_json::from_slice::<serde_json::Value>(
                &std::fs::read(&paths.idle_stop_requests).expect("record")
            )
            .expect("json"),
            serde_json::json!({"version": 1, "requests": [
                {"kind": "claude", "agent_id": "a", "after_secs": 180,
                 "requested_at": "1970-01-01T00:00:00Z", "requested_by": "@lead"},
                {"kind": "claude", "agent_id": "b", "after_secs": 60,
                 "requested_at": "1970-01-01T00:00:00Z"},
            ]})
        );

        arm(&paths, request("a", 0)).expect("replace a");
        assert_eq!(read(&paths), [request("b", 60), request("a", 0)]);

        assert!(!withdraw(&paths, &AgentKind::new_unchecked("codex"), &"a".into()).expect("kind"));
        assert!(withdraw(&paths, &kind, &"a".into()).expect("withdraw a"));
        assert_eq!(read(&paths), [request("b", 60)]);
    }

    #[test]
    fn human_turn_withdraws_only_an_earlier_request_for_its_session() {
        let dir = tempfile::tempdir().expect("tempdir");
        let paths = StatePaths::under(WorkspaceId::from_project_root(dir.path()), dir.path())
            .expect("paths");
        let kind = AgentKind::new_unchecked("claude");
        arm(&paths, request("a", 180)).unwrap();
        arm(&paths, request("b", 60)).unwrap();
        let before = std::fs::read(&paths.idle_stop_requests).unwrap();
        for at in [Timestamp::UNIX_EPOCH, Timestamp::from_second(-1).unwrap()] {
            assert_eq!(
                withdraw_before(&paths, &kind, &"a".into(), at).unwrap(),
                None
            );
            assert_eq!(std::fs::read(&paths.idle_stop_requests).unwrap(), before);
        }
        let after = Timestamp::from_nanosecond(1).unwrap();
        assert_eq!(
            withdraw_before(&paths, &kind, &"a".into(), after).unwrap(),
            Some(request("a", 180).stop)
        );
        assert_eq!(read(&paths), [request("b", 60)]);
        assert_eq!(
            withdraw_before(&paths, &kind, &"a".into(), after).unwrap(),
            None
        );
    }

    #[test]
    fn bad_or_unknown_version_reads_empty() {
        let dir = tempfile::tempdir().expect("tempdir");
        let paths = StatePaths::under(WorkspaceId::from_project_root(dir.path()), dir.path())
            .expect("paths");
        arm(&paths, request("a", 180)).expect("arm");
        assert_eq!(read(&paths).len(), 1);

        std::fs::write(&paths.idle_stop_requests, b"not json").expect("write bad json");
        assert!(read(&paths).is_empty());

        std::fs::write(
            &paths.idle_stop_requests,
            r#"{"version":999,"requests":[]}"#,
        )
        .expect("write unknown version");
        assert!(read(&paths).is_empty());
    }

    #[test]
    fn arm_unless_pending_stores_when_absent_and_preserves_existing_bytes() {
        let dir = tempfile::tempdir().expect("tempdir");
        let paths = StatePaths::under(WorkspaceId::from_project_root(dir.path()), dir.path())
            .expect("paths");

        assert!(arm_unless_pending(&paths, request("a", 180)).expect("arm absent"));
        assert_eq!(read(&paths), [request("a", 180)]);
        let mut before = std::fs::read(&paths.idle_stop_requests).expect("bytes before");
        before.extend_from_slice(b"\n \n");
        std::fs::write(&paths.idle_stop_requests, &before).expect("a layout RimZ never writes");

        assert!(!arm_unless_pending(&paths, request("a", 60)).expect("skip existing"));
        assert_eq!(
            std::fs::read(&paths.idle_stop_requests).expect("bytes after"),
            before
        );
        assert_eq!(read(&paths), [request("a", 180)]);

        assert!(arm_unless_pending(&paths, request("b", 60)).expect("arm second session"));
        assert_eq!(read(&paths), [request("a", 180), request("b", 60)]);
    }

    #[test]
    fn arm_and_arm_unless_pending_refuse_unreadable_or_unknown_version_record() {
        let dir = tempfile::tempdir().expect("tempdir");
        let paths = StatePaths::under(WorkspaceId::from_project_root(dir.path()), dir.path())
            .expect("paths");
        arm(&paths, request("a", 180)).expect("seed record");

        for payload in [
            b"not json".as_slice(),
            br#"{"version":999,"requests":[{"kind":"claude","agent_id":"a"}]}"#.as_slice(),
        ] {
            std::fs::write(&paths.idle_stop_requests, payload).expect("write unreadable");
            assert!(matches!(
                arm(&paths, request("b", 60)),
                Err(IdleStopErr::Unreadable { ref path }) if path == &paths.idle_stop_requests
            ));
            assert_eq!(
                std::fs::read(&paths.idle_stop_requests).expect("bytes after arm"),
                payload
            );
            assert!(matches!(
                arm_unless_pending(&paths, request("b", 60)),
                Err(IdleStopErr::Unreadable { ref path }) if path == &paths.idle_stop_requests
            ));
            assert_eq!(
                std::fs::read(&paths.idle_stop_requests).expect("bytes after arm_unless_pending"),
                payload
            );
        }

        std::fs::remove_file(&paths.idle_stop_requests).expect("remove file");
        std::fs::create_dir(&paths.idle_stop_requests).expect("create dir at record path");
        assert!(matches!(
            arm(&paths, request("b", 60)),
            Err(IdleStopErr::Unreadable { ref path }) if path == &paths.idle_stop_requests
        ));
        assert!(paths.idle_stop_requests.is_dir());
    }
}
