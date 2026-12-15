use std::io;
use std::os::unix::fs::PermissionsExt;
use std::os::unix::net::UnixDatagram;
use std::path::{Path, PathBuf};

use rimz::RuntimePaths;
use rimz::ids::PaneId;
use serde::{Deserialize, Serialize};

use super::Mode;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
struct TabSelectRequest {
    tab: Mode,
}

pub(super) struct TabSelectEndpoint {
    sock: UnixDatagram,
    path: PathBuf,
}

impl TabSelectEndpoint {
    pub(super) fn bind(rt: &RuntimePaths, pane: &PaneId) -> Option<Self> {
        match try_bind(rt, pane) {
            Ok(endpoint) => Some(endpoint),
            Err(error) => {
                tracing::debug!(
                    path = %rt.palette_socket_path(pane).display(),
                    %error,
                    "palette tab-select: bind skipped"
                );
                None
            }
        }
    }

    pub(super) fn take_latest(&self) -> Option<Mode> {
        let mut buf = [0u8; 256];
        let mut latest = None;
        loop {
            match self.sock.recv(&mut buf) {
                Ok(n) => {
                    if let Ok(req) = serde_json::from_slice::<TabSelectRequest>(&buf[..n]) {
                        latest = Some(req.tab);
                    } else {
                        tracing::debug!(
                            bytes = n,
                            "palette tab-select: ignoring malformed datagram"
                        );
                    }
                }
                Err(error) if error.kind() == io::ErrorKind::WouldBlock => return latest,
                Err(error) if error.kind() == io::ErrorKind::Interrupted => continue,
                Err(error) => {
                    tracing::debug!(%error, "palette tab-select: recv failed");
                    return latest;
                }
            }
        }
    }
}

impl Drop for TabSelectEndpoint {
    fn drop(&mut self) {
        let _ = std::fs::remove_file(&self.path);
    }
}

pub(super) fn send(rt: &RuntimePaths, pane: &PaneId, tab: Mode) {
    let target = rt.palette_socket_path(pane);
    if !target.exists() {
        return;
    }
    let Ok(payload) = serde_json::to_vec(&TabSelectRequest { tab }) else {
        return;
    };
    let result = UnixDatagram::unbound().and_then(|sender| {
        sender.set_nonblocking(true)?;
        sender.send_to(&payload, &target)
    });
    if let Err(error) = result {
        tracing::debug!(?target, %error, "palette tab-select: send failed");
    }
}

fn try_bind(rt: &RuntimePaths, pane: &PaneId) -> io::Result<TabSelectEndpoint> {
    rimz::disk::paths::ensure_private_runtime_dir(&rt.sock_dir).map_err(io::Error::other)?;
    let path = rt.palette_socket_path(pane);
    let sock = bind_or_reclaim_stale(&path)?;
    let endpoint = TabSelectEndpoint { sock, path };
    std::fs::set_permissions(&endpoint.path, std::fs::Permissions::from_mode(0o600))?;
    endpoint.sock.set_nonblocking(true)?;
    Ok(endpoint)
}

fn bind_or_reclaim_stale(path: &Path) -> io::Result<UnixDatagram> {
    match UnixDatagram::bind(path) {
        Ok(sock) => Ok(sock),
        Err(error) if error.kind() == io::ErrorKind::AddrInUse => {
            match UnixDatagram::unbound().and_then(|probe| probe.connect(path)) {
                Ok(()) => Err(error),
                Err(probe_err)
                    if matches!(
                        probe_err.kind(),
                        io::ErrorKind::ConnectionRefused | io::ErrorKind::NotFound
                    ) =>
                {
                    let _ = std::fs::remove_file(path);
                    UnixDatagram::bind(path)
                }
                Err(probe_err) => Err(probe_err),
            }
        }
        Err(error) => Err(error),
    }
}
