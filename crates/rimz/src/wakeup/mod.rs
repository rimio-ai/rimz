//! Best-effort datagram transport to live sidebar consumers.
//!
//! The wire is a leaf over `ids`, `pane`, `disk`, `utils`, and `build_id`,
//! reached downward by the store's write tail, the mux seam, remote control,
//! the sidebar graph and its renderer, and the CLI. No production line here
//! imports upward; the inline tests borrow `agents` and `store::event`
//! vocabulary.
//!
//! Typed broadcasts fan out to the per-host room wake sockets (`host.<digest>.wake.sock`)
//! in `sock_dir` without reading renderer heartbeats. Reload walks fresh
//! current-protocol heartbeats and posts the control word once per distinct
//! socket. Per-target failures are absorbed; only directory reads and envelope
//! serialization propagate. Wakeups cut latency but never carry truth. Which
//! events overlay pulled truth, how they supersede, and when they expire are
//! the sidebar's policy (`sidebar/fuse.rs`), not the wire's.
//!
//! An optional field that older readers ignore and newer readers default needs
//! no version bump. A change an older reader would reject or misread carries the
//! envelope or heartbeat protocol version with it.

pub mod events;
pub mod heartbeat;

use std::collections::HashSet;
use std::fs;
use std::io;
use std::os::unix::net::UnixDatagram;
use std::path::{Path, PathBuf};
use tracing::debug;

use self::events::{RELOAD_CONTROL_WORD, SidebarEvent, SidebarEventEnvelope};
use self::heartbeat::{SidebarHeartbeat, mtime_within_ttl, read_current_heartbeats};
use crate::disk::paths::RuntimePaths;

#[derive(Debug, thiserror::Error)]
pub enum WakeupErr {
    #[error("reading sidebar runtime dir {path}: {source}")]
    ReadDir {
        path: PathBuf,
        #[source]
        source: io::Error,
    },
    #[error("serializing wakeup frame: {0}")]
    Serialize(#[from] serde_json::Error),
}

/// Post a semantic store-delta event to each bound sidebar host wake socket.
pub fn wake_store_delta(
    rt: &RuntimePaths,
    event_method: Option<String>,
    agent_signal: Option<String>,
) -> std::result::Result<(), WakeupErr> {
    broadcast(
        rt,
        None,
        SidebarEvent::StoreDelta {
            event_method,
            agent_signal,
        },
    )
}

/// Nudge every fresh sidebar to observe the durable build target. The host drains attachments on a
/// changed build; supervisors own their later exec. Reload uses the bare control word to reach
/// older typed-event schemas.
pub fn reload_all(rt: &RuntimePaths) -> std::result::Result<usize, WakeupErr> {
    let sidebars = collect_fresh_sidebars(rt)?;
    let signaled = sidebars.len();
    let Some(sender) = sender_socket() else {
        return Ok(signaled);
    };
    send_datagrams_with(
        &sender,
        RELOAD_CONTROL_WORD.as_bytes(),
        sidebars
            .iter()
            .map(|heartbeat| heartbeat.wakeup_socket.as_path())
            .collect::<HashSet<_>>(),
    );
    Ok(signaled)
}

/// Post one typed event to every bound sidebar host wake socket. A session
/// name scopes pane-bearing events to one mux session; `None` is workspace-wide.
pub fn broadcast(
    rt: &RuntimePaths,
    session_name: Option<&str>,
    event: SidebarEvent,
) -> std::result::Result<(), WakeupErr> {
    broadcast_with_observation(rt, session_name, event, None)
}

/// Broadcast an event with the observation stamp of its accepted topology.
/// Send time remains the sender's current wall clock, independent of the
/// optional structural-width proof floor.
pub fn broadcast_with_observation(
    rt: &RuntimePaths,
    session_name: Option<&str>,
    event: SidebarEvent,
    panes_observed_at_ms: Option<u64>,
) -> std::result::Result<(), WakeupErr> {
    let targets = collect_host_wake_sockets(rt)?;
    if targets.is_empty() {
        return Ok(());
    }
    let Some(sender) = sender_socket() else {
        return Ok(());
    };
    let mut envelope = SidebarEventEnvelope::new(
        rt.workspace_id.clone(),
        session_name.map(str::to_owned),
        crate::utils::time::unix_now_ms(),
        event,
    );
    envelope.panes_observed_at_ms = panes_observed_at_ms;
    let payload = serde_json::to_vec(&envelope)?;
    send_datagrams_with(&sender, &payload, targets.iter().map(PathBuf::as_path));
    Ok(())
}

fn is_host_wake_socket(path: &Path) -> bool {
    path.file_name()
        .and_then(|name| name.to_str())
        .and_then(|name| name.strip_prefix("host."))
        .and_then(|rest| rest.strip_suffix(".wake.sock"))
        .is_some_and(|key| !key.is_empty())
}

fn collect_host_wake_sockets(rt: &RuntimePaths) -> std::result::Result<Vec<PathBuf>, WakeupErr> {
    let entries = match fs::read_dir(&rt.sock_dir) {
        Ok(entries) => entries,
        Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(Vec::new()),
        Err(source) => {
            return Err(WakeupErr::ReadDir {
                path: rt.sock_dir.clone(),
                source,
            });
        }
    };
    let mut targets = Vec::new();
    for entry in entries {
        let Ok(entry) = entry else {
            continue;
        };
        let path = entry.path();
        if is_host_wake_socket(&path) {
            targets.push(path);
        }
    }
    Ok(targets)
}

fn collect_fresh_sidebars(
    rt: &RuntimePaths,
) -> std::result::Result<Vec<SidebarHeartbeat>, WakeupErr> {
    let heartbeats =
        read_current_heartbeats(&rt.heartbeat_dir).map_err(|source| WakeupErr::ReadDir {
            path: rt.heartbeat_dir.clone(),
            source,
        })?;

    Ok(heartbeats
        .into_iter()
        .filter(|(path, _)| mtime_within_ttl(path))
        .map(|(_, heartbeat)| heartbeat)
        .collect())
}

fn send_datagrams_with<'a>(
    sender: &UnixDatagram,
    payload: &[u8],
    targets: impl IntoIterator<Item = &'a Path>,
) {
    for target in targets {
        send_datagram_with(sender, payload, target);
    }
}

fn sender_socket() -> Option<UnixDatagram> {
    match UnixDatagram::unbound() {
        Ok(sender) => match sender.set_nonblocking(true) {
            Ok(()) => Some(sender),
            Err(error) => {
                debug!(%error, "wakeup: making sender socket non-blocking failed");
                None
            }
        },
        Err(error) => {
            debug!(%error, "wakeup: creating sender socket failed");
            None
        }
    }
}

fn send_datagram_with(sender: &UnixDatagram, payload: &[u8], target: &Path) {
    match sender.send_to(payload, target) {
        Ok(_) => {}
        Err(error) if error.kind() == io::ErrorKind::WouldBlock => {
            debug!(?target, "wakeup: receiver queue full; dropping wakeup");
        }
        Err(error) => {
            debug!(?target, %error, "wakeup: send_to failed (target may have exited)");
        }
    }
}

#[cfg(test)]
mod tests {
    use std::time::Duration;

    use super::*;
    use crate::ids::{MuxName, WorkspaceId};

    #[test]
    fn host_wake_socket_matcher_agrees_with_runtime_paths() {
        let dir = tempfile::tempdir().unwrap();
        let ws = WorkspaceId::from_project_root(dir.path());
        let rt = RuntimePaths::under(ws, dir.path()).unwrap();

        for mux in [MuxName::Tmux, MuxName::Zellij] {
            assert!(is_host_wake_socket(
                &rt.sidebar_host_wake_socket_path(mux, "rimz-room")
            ));
            assert!(!is_host_wake_socket(
                &rt.sidebar_host_socket_path(mux, "rimz-room")
            ));
        }
        assert!(!is_host_wake_socket(&rt.sock_dir.join("host..wake.sock")));
        assert!(!is_host_wake_socket(&rt.sock_dir.join("event.a.sock")));
        assert!(!is_host_wake_socket(&rt.sock_dir.join("wrap.pane.sock")));
    }

    #[test]
    fn broadcast_skips_heartbeat_dir_and_delivers_to_host_wake_socket() {
        let dir = tempfile::Builder::new()
            .prefix("wk")
            .tempdir_in("/tmp")
            .unwrap();
        let ws = WorkspaceId::from_project_root(dir.path());
        let rt = RuntimePaths::under(ws, dir.path()).unwrap();
        fs::create_dir_all(&rt.sock_dir).unwrap();
        fs::create_dir_all(rt.heartbeat_dir.parent().unwrap()).unwrap();
        fs::write(&rt.heartbeat_dir, b"not a directory").unwrap();

        let wake_path = rt.sidebar_host_wake_socket_path(MuxName::Tmux, "rimz-test");
        let recv = match UnixDatagram::bind(&wake_path) {
            Ok(sock) => sock,
            Err(error) if error.kind() == io::ErrorKind::PermissionDenied => return,
            Err(error) => panic!("bind host wake socket: {error}"),
        };
        recv.set_read_timeout(Some(Duration::from_secs(2))).unwrap();

        wake_store_delta(&rt, None, None).unwrap();

        let mut buf = [0u8; 4096];
        let n = recv.recv(&mut buf).unwrap();
        let envelope: SidebarEventEnvelope = serde_json::from_slice(&buf[..n]).unwrap();
        assert_eq!(
            envelope.event,
            SidebarEvent::StoreDelta {
                event_method: None,
                agent_signal: None,
            }
        );
    }

    #[test]
    fn broadcast_succeeds_when_sock_dir_is_absent() {
        let dir = tempfile::tempdir().unwrap();
        let ws = WorkspaceId::from_project_root(dir.path());
        let rt = RuntimePaths::under(ws, dir.path()).unwrap();

        wake_store_delta(&rt, None, None).unwrap();
    }
}
