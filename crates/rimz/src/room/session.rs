use std::path::{Path, PathBuf};
use std::time::{Duration, Instant, SystemTime};

use super::{LiveRoomErr, LiveRoomResult};
use crate::disk::lock::RoomLock;
use crate::ids::MuxName;
use crate::mux::{LiveSessions, MuxBackend};
use crate::workspace::{KnownWorkspace, record};
use crate::{RuntimePaths, StatePaths, WorkspaceId, workspace::record::WorkspaceRecord};
use anyhow::{Context, Result, bail};

const LIST_SESSIONS_ATTEMPTS: u8 = 3;
const LIST_SESSIONS_RETRY_DELAY: Duration = Duration::from_millis(250);
const SESSION_PROBE_TIMEOUT: Duration = Duration::from_secs(1);
const SESSION_PROBE_RETRY_TIMEOUT: Duration = Duration::from_secs(3);
const TEST_SESSION_PROBE_MS: &str = "RIMZ_TEST_SESSION_PROBE_MS";

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct LiveRoom {
    pub session_name: String,
    pub mux: MuxName,
    pub project_root: PathBuf,
    pub workspace_id: WorkspaceId,
    pub updated_at: jiff::Timestamp,
}

pub struct RoomInventory {
    pub live: Vec<LiveRoom>,
    pub dormant: Vec<KnownWorkspace>,
}

pub fn room_inventory() -> LiveRoomResult<RoomInventory> {
    room_inventory_with(&LiveSessions::probe())
}

pub(crate) fn room_inventory_with(live: &LiveSessions) -> LiveRoomResult<RoomInventory> {
    let known = crate::workspace::known_workspaces()
        .map_err(|source| LiveRoomErr::WorkspaceRecords { source })?;
    Ok(room_inventory_from(known, |session| live.mux_of(session)))
}

fn room_inventory_from(
    known: Vec<KnownWorkspace>,
    mux_of: impl Fn(&str) -> Option<MuxName>,
) -> RoomInventory {
    let mut live = Vec::new();
    let mut dormant = Vec::new();
    for workspace in known {
        match mux_of(&workspace.session_name) {
            Some(mux) => live.push(LiveRoom {
                session_name: workspace.session_name,
                mux,
                project_root: workspace.project_root,
                workspace_id: workspace.workspace_id,
                updated_at: workspace.updated_at,
            }),
            None => dormant.push(workspace),
        }
    }
    live.sort_by(|left, right| left.session_name.cmp(&right.session_name));
    dormant.sort_by_key(|workspace| std::cmp::Reverse(workspace.updated_at));
    RoomInventory { live, dormant }
}

#[derive(Debug, PartialEq, Eq)]
pub struct MuxPick {
    pub mux: MuxName,
    pub notices: Vec<String>,
}

#[derive(Debug, thiserror::Error)]
#[error("{source}")]
pub struct MuxPickErr {
    pub notices: Vec<String>,
    #[source]
    pub source: crate::mux::MuxErr,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum BackendRoomState {
    Live,
    Exited,
    Absent,
    Unavailable { error: String },
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct RoomOwnership {
    selected: MuxName,
    pub zellij: BackendRoomState,
    pub tmux: BackendRoomState,
}

impl RoomOwnership {
    pub fn selected_state(&self) -> &BackendRoomState {
        match self.selected {
            MuxName::Zellij => &self.zellij,
            MuxName::Tmux => &self.tmux,
        }
    }

    pub fn live_on(&self) -> Vec<MuxName> {
        [(MuxName::Zellij, &self.zellij), (MuxName::Tmux, &self.tmux)]
            .into_iter()
            .filter_map(|(mux, state)| matches!(state, BackendRoomState::Live).then_some(mux))
            .collect()
    }

    pub fn conflict(&self) -> bool {
        matches!(self.zellij, BackendRoomState::Live) && matches!(self.tmux, BackendRoomState::Live)
    }

    pub fn legacy_stamp_acceptable(&self) -> bool {
        let rival = match self.selected {
            MuxName::Zellij => &self.tmux,
            MuxName::Tmux => &self.zellij,
        };
        matches!(self.selected_state(), BackendRoomState::Live)
            && matches!(rival, BackendRoomState::Absent | BackendRoomState::Exited)
    }
}

pub fn probe_room_ownership(selected: MuxName, session_name: &str) -> RoomOwnership {
    let probe = |mux| match crate::mux::backend_for(mux).session_liveness(session_name) {
        Ok(crate::mux::SessionLiveness::Live) => BackendRoomState::Live,
        Ok(crate::mux::SessionLiveness::Exited) => BackendRoomState::Exited,
        Ok(crate::mux::SessionLiveness::Absent) | Err(crate::mux::MuxErr::NotInstalled { .. }) => {
            BackendRoomState::Absent
        }
        Err(err) => BackendRoomState::Unavailable {
            error: err.to_string(),
        },
    };
    RoomOwnership {
        selected,
        zellij: probe(MuxName::Zellij),
        tmux: probe(MuxName::Tmux),
    }
}

pub fn session_probe_timeout() -> Duration {
    test_session_probe_timeout().unwrap_or(SESSION_PROBE_TIMEOUT)
}

pub fn session_probe_retry_timeout() -> Duration {
    test_session_probe_timeout()
        .map(|duration| duration.saturating_mul(3))
        .unwrap_or(SESSION_PROBE_RETRY_TIMEOUT)
}

fn test_session_probe_timeout() -> Option<Duration> {
    let value = crate::utils::env::var_os(TEST_SESSION_PROBE_MS)?;
    let value = value.to_str()?.parse::<u64>().ok()?;
    Some(Duration::from_millis(value))
}

pub fn pick_mux_for_session(
    session: &str,
    explicit: Option<MuxName>,
) -> std::result::Result<MuxPick, MuxPickErr> {
    if let Some(mux) = explicit {
        return Ok(MuxPick {
            mux,
            notices: Vec::new(),
        });
    }
    let mut notices = Vec::new();
    for candidate in [MuxName::Zellij, MuxName::Tmux] {
        let backend = crate::mux::backend_for(candidate);
        match list_sessions_with_retry(backend.as_ref()) {
            Ok(sessions) if sessions.iter().any(|s| s == session) => {
                return Ok(MuxPick {
                    mux: candidate,
                    notices,
                });
            }
            Ok(_) => {}
            Err(crate::mux::MuxErr::NotInstalled { .. }) => {}
            Err(
                err @ (crate::mux::MuxErr::Timeout { .. }
                | crate::mux::MuxErr::SocketConnectDenied { .. }),
            ) => notices.push(format!("{err}; skipping {candidate} session lookup.")),
            Err(err) => tracing::warn!(mux = %candidate, error = %err, "list_sessions failed"),
        }
    }
    let detected = match crate::mux::auto_detect_backend(None) {
        Ok(detected) => detected,
        Err(source) => return Err(MuxPickErr { notices, source }),
    };
    Ok(MuxPick {
        mux: detected,
        notices,
    })
}

pub fn claim_room(runtime: &RuntimePaths, session_name: &str, wait: Duration) -> Result<RoomLock> {
    if let Some(claim) = RoomLock::claim(&runtime.room_lock(), wait)? {
        return Ok(claim);
    }
    bail!(
        "This project's room `{session_name}` is already held by another running room (another multiplexer, or a renamed session).\n\
         RimZ keeps one room per project.\n\n\
         Attach to the running room:\n    rimz attach\n\n\
         Or close it, then start again:\n    rimz reset --no-start\n\n\
         If this project's session is still open in another multiplexer, or you renamed it, close it from that multiplexer (or rename it back to `{session_name}`), then run the command again."
    );
}

pub(super) fn has_sidebar(runtime: &RuntimePaths, mux: MuxName, session_name: &str) -> bool {
    crate::wakeup::heartbeat::fresh_sidebar_heartbeats(runtime)
        .iter()
        .any(|heartbeat| heartbeat.mux == mux && heartbeat.session_name == session_name)
}

fn has_sidebar_supervisor(
    runtime: &RuntimePaths,
    mux: MuxName,
    session_name: &str,
) -> Result<bool> {
    let path = runtime.sidebar_supervisor_lock(mux, session_name);
    let state = crate::disk::lease::probe(&path)
        .with_context(|| format!("probing sidebar supervisor lock `{}`", path.display()))?;
    Ok(matches!(state, crate::disk::lease::LeaseState::Held(_)))
}

pub fn claim_listed_room(
    runtime: &RuntimePaths,
    mux: MuxName,
    session_name: &str,
    wait: Duration,
) -> Result<Option<RoomLock>> {
    let deadline = Instant::now() + wait;
    loop {
        if has_sidebar(runtime, mux, session_name)
            || has_sidebar_supervisor(runtime, mux, session_name)?
        {
            return Ok(None);
        }
        if let Some(claim) = RoomLock::claim(&runtime.room_lock(), Duration::ZERO)? {
            return Ok(Some(claim));
        }
        if Instant::now() >= deadline {
            return claim_room(runtime, session_name, Duration::ZERO).map(Some);
        }
        std::thread::sleep(Duration::from_millis(25));
    }
}

pub fn session_is_live(mux: MuxName, session: &str) -> bool {
    let backend = crate::mux::backend_for(mux);
    list_sessions_with_retry(backend.as_ref())
        .is_ok_and(|sessions| sessions.iter().any(|name| name == session))
}

fn list_sessions_with_retry(backend: &dyn MuxBackend) -> crate::mux::Result<Vec<String>> {
    list_sessions_retrying(
        || backend.list_sessions_within(session_probe_timeout()),
        LIST_SESSIONS_ATTEMPTS,
        LIST_SESSIONS_RETRY_DELAY,
    )
}

fn list_sessions_retrying(
    mut list_sessions: impl FnMut() -> crate::mux::Result<Vec<String>>,
    attempts: u8,
    retry_delay: Duration,
) -> crate::mux::Result<Vec<String>> {
    let attempts = attempts.max(1);
    for attempt in 0..attempts {
        match list_sessions() {
            Ok(sessions) => return Ok(sessions),
            Err(err @ crate::mux::MuxErr::NotInstalled { .. }) => return Err(err),
            Err(err @ crate::mux::MuxErr::Timeout { .. }) => return Err(err),
            Err(err @ crate::mux::MuxErr::SocketConnectDenied { .. }) => return Err(err),
            Err(err) if attempt + 1 == attempts => return Err(err),
            Err(_) => std::thread::sleep(retry_delay),
        }
    }
    Ok(Vec::new())
}

pub fn workspace_record_for_session(session: &str) -> Result<Option<WorkspaceRecord>> {
    workspace_record_for_session_under(
        session,
        &crate::disk::paths::rimz_home(),
        &crate::disk::paths::runtime_home(),
    )
}

fn workspace_record_for_session_under(
    session: &str,
    state_root: &Path,
    runtime_root: &Path,
) -> Result<Option<WorkspaceRecord>> {
    let root = crate::disk::paths::workspaces_dir_under(state_root);
    let entries = match std::fs::read_dir(&root) {
        Ok(entries) => entries,
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        Err(err) => return Err(err).with_context(|| format!("reading {}", root.display())),
    };
    let mut record_paths = Vec::new();
    for entry in entries {
        let entry = entry.with_context(|| format!("reading {}", root.display()))?;
        let path = entry.path();
        if path.is_dir() {
            record_paths.push(path.join("workspace.json"));
        }
    }
    record_paths.sort();
    let mut matches = Vec::new();
    for path in record_paths {
        let record = match record::read_optional(&path) {
            Ok(Some(record)) => record,
            Ok(None) => continue,
            Err(err) => {
                tracing::warn!(path = %path.display(), error = %err, "skipping unreadable workspace record");
                continue;
            }
        };
        if record.session_name == session {
            matches.push(record);
        }
    }
    if matches.len() <= 1 {
        return Ok(matches.into_iter().next());
    }
    Ok(prefer_live_session_record(
        session,
        matches,
        state_root,
        runtime_root,
    ))
}

fn prefer_live_session_record(
    session: &str,
    records: Vec<WorkspaceRecord>,
    state_root: &Path,
    runtime_root: &Path,
) -> Option<WorkspaceRecord> {
    let mut records = records.into_iter();
    let mut best = records.next()?;
    let mut best_seen =
        freshest_matching_sidebar_heartbeat(session, &best, state_root, runtime_root);
    for record in records {
        let seen = freshest_matching_sidebar_heartbeat(session, &record, state_root, runtime_root);
        if seen > best_seen {
            best = record;
            best_seen = seen;
        }
    }
    Some(best)
}

fn freshest_matching_sidebar_heartbeat(
    session: &str,
    record: &WorkspaceRecord,
    state_root: &Path,
    runtime_root: &Path,
) -> Option<SystemTime> {
    let state = StatePaths::under(record.workspace_id.clone(), state_root).ok()?;
    let runtime = RuntimePaths::for_state_under(&state, runtime_root);
    let heartbeats =
        crate::wakeup::heartbeat::read_fresh_heartbeats(&runtime.heartbeat_dir).ok()?;
    heartbeats
        .into_iter()
        .filter_map(|(modified, heartbeat)| {
            (heartbeat.session_name == session && heartbeat.workspace_id == record.workspace_id)
                .then_some(modified)
        })
        .max()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::ids::WorkspaceId;

    fn known(session: &str, root: &str, updated_at: i64) -> KnownWorkspace {
        KnownWorkspace {
            dir_name: crate::ids::WorkspaceDirName::fallback(&WorkspaceId::from_project_root(
                Path::new(root),
            )),
            workspace_id: WorkspaceId::from_project_root(Path::new(root)),
            project_root: PathBuf::from(root),
            session_name: session.to_owned(),
            rimz_bin: None,
            updated_at: jiff::Timestamp::from_second(updated_at).unwrap(),
        }
    }

    #[test]
    fn live_and_dormant_room_joins_partition_and_sort_workspaces() {
        let workspaces = vec![
            known("rimz-zulu", "/repo/zulu", 30),
            known("rimz-stopped-old", "/repo/stopped-old", 10),
            known("rimz-alpha", "/repo/alpha", 20),
            known("rimz-stopped-new", "/repo/stopped-new", 40),
        ];
        let mux_of = |session: &str| match session {
            "rimz-alpha" => Some(MuxName::Tmux),
            "rimz-zulu" => Some(MuxName::Zellij),
            _ => None,
        };

        let inventory = room_inventory_from(workspaces, mux_of);
        assert_eq!(
            inventory
                .live
                .iter()
                .map(|room| (room.session_name.as_str(), room.mux))
                .collect::<Vec<_>>(),
            vec![
                ("rimz-alpha", MuxName::Tmux),
                ("rimz-zulu", MuxName::Zellij),
            ]
        );

        assert_eq!(
            inventory
                .dormant
                .iter()
                .map(|workspace| workspace.session_name.as_str())
                .collect::<Vec<_>>(),
            ["rimz-stopped-new", "rimz-stopped-old"]
        );
    }

    #[test]
    fn listed_room_admits_only_its_own_live_supervisor_without_a_heartbeat() {
        let dir = tempfile::tempdir().unwrap();
        let workspace = WorkspaceId::parse("ws_0123456789abcdef01234567").unwrap();
        let runtime = RuntimePaths::under(workspace, dir.path()).unwrap();
        let _room = RoomLock::hold(&runtime.room_lock()).unwrap();
        let held_text = claim_room(&runtime, "rimz-held", Duration::ZERO)
            .err()
            .expect("a shared hold must refuse a claim")
            .to_string();
        assert!(held_text.starts_with(
            "This project's room `rimz-held` is already held by another running room"
        ));
        let own_lock = runtime.sidebar_supervisor_lock(MuxName::Tmux, "rimz-held");
        let refusal = || {
            claim_listed_room(&runtime, MuxName::Tmux, "rimz-held", Duration::ZERO)
                .err()
                .map(|err| err.to_string())
        };
        assert_eq!(refusal().as_deref(), Some(held_text.as_str()));
        assert!(
            !own_lock.exists(),
            "probing a missing supervisor lock must not create it"
        );
        {
            let _rival_mux =
                RoomLock::hold(&runtime.sidebar_supervisor_lock(MuxName::Zellij, "rimz-held"))
                    .unwrap();
            let _rival_session =
                RoomLock::hold(&runtime.sidebar_supervisor_lock(MuxName::Tmux, "rimz-renamed"))
                    .unwrap();
            assert_eq!(refusal().as_deref(), Some(held_text.as_str()));
        }
        let first = RoomLock::hold(&own_lock).unwrap();
        let second = RoomLock::hold(&own_lock).unwrap();
        assert!(
            claim_listed_room(&runtime, MuxName::Tmux, "rimz-held", Duration::ZERO)
                .unwrap()
                .is_none(),
            "two held own-session supervisor locks must admit with no claim"
        );
        drop(first);
        assert!(
            claim_listed_room(&runtime, MuxName::Tmux, "rimz-held", Duration::ZERO)
                .unwrap()
                .is_none(),
            "dropping one of two own-session supervisor holds must still admit"
        );
        drop(second);
        let after_drop = crate::disk::lease::assert_waits_for_gate(&own_lock, refusal);
        assert_eq!(after_drop.as_deref(), Some(held_text.as_str()));
    }

    #[test]
    fn listed_room_refuses_a_supervisor_lock_from_another_runtime_domain() {
        let dir = tempfile::tempdir().unwrap();
        let workspace = WorkspaceId::parse("ws_0123456789abcdef01234567").unwrap();
        let state = StatePaths::under(workspace, &dir.path().join("state")).unwrap();
        let runtime_a = RuntimePaths::for_state_under(&state, &dir.path().join("runtime-a"));
        let runtime_b = RuntimePaths::for_state_under(&state, &dir.path().join("runtime-b"));
        let _room = RoomLock::hold(&runtime_b.room_lock()).unwrap();
        let _supervisor_b =
            RoomLock::hold(&runtime_b.sidebar_supervisor_lock(MuxName::Tmux, "rimz-held")).unwrap();
        let held_text = claim_room(&runtime_a, "rimz-held", Duration::ZERO)
            .err()
            .expect("a shared hold on the state room lock must refuse a claim")
            .to_string();
        assert!(
            claim_listed_room(&runtime_b, MuxName::Tmux, "rimz-held", Duration::ZERO)
                .unwrap()
                .is_none(),
            "the supervisor lock's own runtime domain must admit with no claim"
        );
        let refusal = claim_listed_room(&runtime_a, MuxName::Tmux, "rimz-held", Duration::ZERO)
            .err()
            .map(|err| err.to_string());
        assert_eq!(
            refusal.as_deref(),
            Some(held_text.as_str()),
            "a supervisor lock held under another runtime domain must not admit this domain"
        );
    }

    fn ownership(
        selected: MuxName,
        zellij: BackendRoomState,
        tmux: BackendRoomState,
    ) -> RoomOwnership {
        RoomOwnership {
            selected,
            zellij,
            tmux,
        }
    }

    #[test]
    fn room_ownership_derives_live_owners_and_conflicts() {
        let neither = ownership(
            MuxName::Zellij,
            BackendRoomState::Absent,
            BackendRoomState::Exited,
        );
        assert!(neither.live_on().is_empty());
        assert!(!neither.conflict());

        let zellij = ownership(
            MuxName::Tmux,
            BackendRoomState::Live,
            BackendRoomState::Absent,
        );
        assert_eq!(zellij.live_on(), vec![MuxName::Zellij]);
        assert!(!zellij.conflict());

        let both = ownership(
            MuxName::Tmux,
            BackendRoomState::Live,
            BackendRoomState::Live,
        );
        assert_eq!(both.live_on(), vec![MuxName::Zellij, MuxName::Tmux]);
        assert!(both.conflict());
    }

    #[test]
    fn legacy_presence_requires_one_definitive_selected_owner() {
        let states = [
            BackendRoomState::Live,
            BackendRoomState::Exited,
            BackendRoomState::Absent,
            BackendRoomState::Unavailable {
                error: "probe failed".to_owned(),
            },
        ];
        for selected in [MuxName::Zellij, MuxName::Tmux] {
            for selected_state in &states {
                for rival_state in &states {
                    let room = match selected {
                        MuxName::Zellij => {
                            ownership(selected, selected_state.clone(), rival_state.clone())
                        }
                        MuxName::Tmux => {
                            ownership(selected, rival_state.clone(), selected_state.clone())
                        }
                    };
                    let expected = matches!(selected_state, BackendRoomState::Live)
                        && matches!(
                            rival_state,
                            BackendRoomState::Absent | BackendRoomState::Exited
                        );
                    assert_eq!(
                        room.legacy_stamp_acceptable(),
                        expected,
                        "selected={selected:?}, selected_state={selected_state:?}, rival={rival_state:?}",
                    );
                }
            }
        }
    }

    #[test]
    fn list_sessions_retrying_follows_retry_policy() {
        let mut calls = 0;
        let sessions = list_sessions_retrying(
            || {
                calls += 1;
                if calls < 3 {
                    Err(transient_list_sessions_error())
                } else {
                    Ok(vec!["rimz-room".to_owned()])
                }
            },
            3,
            Duration::ZERO,
        )
        .expect("transient list-sessions recovers");

        assert_eq!(sessions, vec!["rimz-room"]);
        assert_eq!(calls, 3);

        let mut calls = 0;
        let sessions = list_sessions_retrying(
            || {
                calls += 1;
                Ok(Vec::new())
            },
            3,
            Duration::ZERO,
        )
        .expect("empty list-sessions succeeds");

        assert!(sessions.is_empty());
        assert_eq!(calls, 1);

        let mut calls = 0;
        let err = list_sessions_retrying(
            || {
                calls += 1;
                Err(crate::mux::MuxErr::NotInstalled {
                    program: "zellij".to_owned(),
                })
            },
            3,
            Duration::ZERO,
        )
        .expect_err("not-installed is definitive");

        assert!(matches!(err, crate::mux::MuxErr::NotInstalled { .. }));
        assert_eq!(calls, 1);

        let mut calls = 0;
        let err = list_sessions_retrying(
            || {
                calls += 1;
                Err(crate::mux::MuxErr::Timeout {
                    program: "zellij".to_owned(),
                    args: "list-sessions".to_owned(),
                    timeout: Duration::from_secs(1),
                })
            },
            3,
            Duration::ZERO,
        )
        .expect_err("timeout is definitive");

        assert!(matches!(err, crate::mux::MuxErr::Timeout { .. }));
        assert_eq!(calls, 1);
    }

    #[test]
    fn list_sessions_retrying_stops_on_socket_denial() {
        let mut calls = 0;
        let result = list_sessions_retrying(
            || {
                calls += 1;
                Err(crate::mux::MuxErr::SocketConnectDenied {
                    mux: MuxName::Tmux,
                    socket: PathBuf::from("/test/socket"),
                    reason: "Operation not permitted".to_owned(),
                })
            },
            3,
            Duration::ZERO,
        );
        assert!(matches!(
            result,
            Err(crate::mux::MuxErr::SocketConnectDenied { .. })
        ));
        assert_eq!(calls, 1, "a deterministic socket denial must not retry");
    }

    #[test]
    fn workspace_record_for_session_prefers_live_heartbeat_then_sorted_fallback() {
        let dir = tempfile::tempdir().unwrap();
        let state_root = dir.path().join("state");
        let runtime_root = dir.path().join("run");
        let stale_id = WorkspaceId::parse("ws_000000000000000000000001").unwrap();
        let live_id = WorkspaceId::parse("ws_ffffffffffffffffffffffff").unwrap();
        let session = "rimz-room";

        write_workspace_record(&state_root, stale_id.clone(), session, "/repo/stale");
        write_workspace_record(&state_root, live_id.clone(), session, "/repo/live");

        let path = write_sidebar_heartbeat(&runtime_root, &live_id, session, None);

        let record = workspace_record_for_session_under(session, &state_root, &runtime_root)
            .unwrap()
            .expect("session record");

        assert_eq!(record.workspace_id, live_id);
        std::fs::remove_file(path).unwrap();
        let record = workspace_record_for_session_under(session, &state_root, &runtime_root)
            .unwrap()
            .expect("session record");

        assert_eq!(record.workspace_id, stale_id);
    }

    #[test]
    fn workspace_record_for_session_ignores_stale_heartbeat_for_sorted_fallback() {
        let dir = tempfile::tempdir().unwrap();
        let state_root = dir.path().join("state");
        let runtime_root = dir.path().join("run");
        let fallback_id = WorkspaceId::parse("ws_000000000000000000000001").unwrap();
        let expired_id = WorkspaceId::parse("ws_ffffffffffffffffffffffff").unwrap();
        let session = "rimz-room";

        write_workspace_record(&state_root, fallback_id.clone(), session, "/repo/fallback");
        write_workspace_record(&state_root, expired_id.clone(), session, "/repo/expired");

        write_sidebar_heartbeat(
            &runtime_root,
            &expired_id,
            session,
            Some(
                SystemTime::now()
                    - crate::wakeup::heartbeat::SIDEBAR_HEARTBEAT_TTL
                    - Duration::from_secs(5),
            ),
        );

        let record = workspace_record_for_session_under(session, &state_root, &runtime_root)
            .unwrap()
            .expect("session record");

        assert_eq!(record.workspace_id, fallback_id);
    }

    #[test]
    fn workspace_record_for_session_prefers_newest_live_heartbeat_in_either_order() {
        let dir = tempfile::tempdir().unwrap();
        let state_root = dir.path().join("state");
        let runtime_root = dir.path().join("run");
        let first_id = WorkspaceId::parse("ws_000000000000000000000001").unwrap();
        let second_id = WorkspaceId::parse("ws_ffffffffffffffffffffffff").unwrap();
        let session = "rimz-room";

        write_workspace_record(&state_root, first_id.clone(), session, "/repo/first");
        write_workspace_record(&state_root, second_id.clone(), session, "/repo/second");

        let older = SystemTime::now() + Duration::from_secs(60);
        let newer = SystemTime::now() + Duration::from_secs(120);
        let first_hb = write_sidebar_heartbeat(&runtime_root, &first_id, session, Some(older));
        let second_hb = write_sidebar_heartbeat(&runtime_root, &second_id, session, Some(newer));
        let winner = workspace_record_for_session_under(session, &state_root, &runtime_root)
            .unwrap()
            .expect("session record");
        assert_eq!(winner.workspace_id, second_id);

        for (path, modified) in [(&first_hb, newer), (&second_hb, older)] {
            std::fs::File::options()
                .write(true)
                .open(path)
                .unwrap()
                .set_modified(modified)
                .unwrap();
        }
        let winner = workspace_record_for_session_under(session, &state_root, &runtime_root)
            .unwrap()
            .expect("session record");
        assert_eq!(winner.workspace_id, first_id);
    }

    #[test]
    fn workspace_record_for_session_resolves_named_state_dir_for_heartbeat_lookup() {
        let dir = tempfile::tempdir().unwrap();
        let (state_root, runtime_root) = (dir.path().join("state"), dir.path().join("run"));
        let first_id = WorkspaceId::parse("ws_000000000000000000000001").unwrap();
        let second_id = WorkspaceId::parse("ws_ffffffffffffffffffffffff").unwrap();
        write_workspace_record(&state_root, first_id, "rimz-room", "/repo/first");
        let named = crate::ids::WorkspaceDirName::parse("zeta-ffff").unwrap();
        let state = StatePaths::under_named(second_id.clone(), named, &state_root);
        state.ensure_dirs().unwrap();
        write_workspace_record_at(&state, second_id.clone(), "rimz-room", "/repo/second");
        let runtime = RuntimePaths::for_state_under(&state, &runtime_root);
        write_sidebar_heartbeat_at(&runtime, &second_id, "rimz-room", None);
        let winner = workspace_record_for_session_under("rimz-room", &state_root, &runtime_root)
            .unwrap()
            .expect("session record");
        assert_eq!(winner.workspace_id, second_id);
    }

    fn write_sidebar_heartbeat(
        runtime_root: &Path,
        workspace_id: &WorkspaceId,
        session: &str,
        modified: Option<SystemTime>,
    ) -> PathBuf {
        let runtime = RuntimePaths::under(workspace_id.clone(), runtime_root).unwrap();
        write_sidebar_heartbeat_at(&runtime, workspace_id, session, modified)
    }

    fn write_sidebar_heartbeat_at(
        runtime: &RuntimePaths,
        workspace_id: &WorkspaceId,
        session: &str,
        modified: Option<SystemTime>,
    ) -> PathBuf {
        runtime.ensure_dirs().unwrap();
        let instance = crate::SidebarInstanceId::new();
        let heartbeat = crate::wakeup::heartbeat::SidebarHeartbeat::new(
            workspace_id.clone(),
            instance.clone(),
            MuxName::Zellij,
            session,
            runtime.sock_dir.join("sidebar.sock"),
            None,
        );
        let path = runtime.sidebar_heartbeat_path(&instance);
        std::fs::write(&path, serde_json::to_vec(&heartbeat).unwrap()).unwrap();
        if let Some(modified) = modified {
            std::fs::File::options()
                .write(true)
                .open(&path)
                .unwrap()
                .set_modified(modified)
                .unwrap();
        }
        path
    }

    fn write_workspace_record(
        state_root: &Path,
        workspace_id: WorkspaceId,
        session_name: &str,
        project_root: &str,
    ) {
        let paths = StatePaths::under(workspace_id.clone(), state_root).unwrap();
        paths.ensure_dirs().unwrap();
        write_workspace_record_at(&paths, workspace_id, session_name, project_root);
    }

    fn write_workspace_record_at(
        paths: &StatePaths,
        workspace_id: WorkspaceId,
        session_name: &str,
        project_root: &str,
    ) {
        let record = WorkspaceRecord {
            layout: 2,
            workspace_id,
            project_root: project_root.into(),
            worktree_root: None,
            session_name: session_name.to_owned(),
            root_class: crate::workspace::RootClass::Repo,
            rimz_bin: None,
            rimz_build: None,
            host_pid_ns: None,
            pins: Default::default(),
            remote_control_off: Default::default(),
            agent_shell: None,
            terminal_path: None,
            skipped: Vec::new(),
            updated_at: jiff::Timestamp::now(),
        };
        record::write(paths, &record).unwrap();
    }

    fn transient_list_sessions_error() -> crate::mux::MuxErr {
        crate::mux::MuxErr::Command {
            program: "zellij".to_owned(),
            args: "list-sessions".to_owned(),
            stderr: "transient".to_owned(),
        }
    }
}
