//! Zellij IPC socket path budgeting and liveness evidence.
//!
//! Zellij derives an AF_UNIX socket path from its socket base, protocol
//! contract directory, and session identifier (the display name through 0.45,
//! or a 12-character hex session ID from 0.46 onward). On macOS the path
//! budget is especially tight, so RimZ checks the path before asking Zellij to
//! birth a room and classifies the matching stderr if a different environment
//! reaches Zellij first.
//!
//! One nonblocking connect proves liveness when the socket accepts or reports
//! a full backlog. A permission denial is an error; other outcomes leave
//! Zellij's listing to distinguish absence from an exited session.

use std::path::{Path, PathBuf};
use std::process::Output;

use crate::mux::command::CommandSpec;
use crate::mux::{MuxErr, Result};

const ZELLIJ_SOCKET_PATH_LIMIT: usize = crate::sock::AF_UNIX_PATH_LIMIT;

/// Placeholder for Zellij 0.46+'s 12-character session ID floor when budgeting
/// headroom for a new session or a shorter migrated legacy ID.
const NEW_SESSION_ID_PLACEHOLDER: &str = "<session-id>";
const _: () = assert!(NEW_SESSION_ID_PLACEHOLDER.len() == super::session_index::SESSION_ID_LENGTH);

fn connect_socket(path: &Path) -> std::io::Result<()> {
    use nix::fcntl::{FcntlArg, FdFlag, fcntl};
    use nix::sys::socket::{AddressFamily, SockFlag, SockType, UnixAddr, connect, socket};
    use std::os::fd::AsRawFd;
    use std::os::unix::net::UnixStream;

    let socket = socket(
        AddressFamily::Unix,
        SockType::Stream,
        SockFlag::empty(),
        None,
    )?;
    fcntl(&socket, FcntlArg::F_SETFD(FdFlag::FD_CLOEXEC))?;
    let stream = UnixStream::from(socket);
    // A full accept backlog must not turn a diagnostic probe into a wait.
    stream.set_nonblocking(true)?;
    let address = UnixAddr::new(path)?;
    connect(stream.as_raw_fd(), &address).map_err(std::io::Error::from)
}

impl super::ZellijBackend {
    pub(super) fn check_socket_connect(&self, socket: PathBuf) -> Result<bool> {
        use std::os::unix::fs::FileTypeExt;

        if !socket
            .symlink_metadata()
            .is_ok_and(|meta| meta.file_type().is_socket())
        {
            return Ok(false);
        }
        #[cfg(test)]
        let connect = self.socket_connect.unwrap_or(connect_socket);
        #[cfg(not(test))]
        let connect = connect_socket;
        match connect(&socket) {
            Ok(()) => Ok(true),
            Err(error) if error.kind() == std::io::ErrorKind::WouldBlock => Ok(true),
            Err(error) if error.kind() == std::io::ErrorKind::PermissionDenied => {
                Err(MuxErr::SocketConnectDenied {
                    mux: crate::ids::MuxName::Zellij,
                    socket,
                    reason: error.to_string(),
                })
            }
            Err(_) => Ok(false),
        }
    }

    pub(super) fn check_unlisted_sockets(
        &self,
        spec: &CommandSpec,
        live: &mut Vec<String>,
    ) -> Result<()> {
        let directory = spec_socket_path(spec, "");
        let entries = match std::fs::read_dir(&directory) {
            Ok(entries) => entries,
            Err(error) if error.kind() == std::io::ErrorKind::PermissionDenied => {
                return Err(MuxErr::SocketConnectDenied {
                    mux: crate::ids::MuxName::Zellij,
                    socket: directory,
                    reason: error.to_string(),
                });
            }
            Err(_) => return Ok(()),
        };
        let names_by_id = super::session_index::names_by_id_for_spec(spec);
        for entry in entries.flatten() {
            let Ok(entry_name) = entry.file_name().into_string() else {
                continue;
            };
            // Skip Zellij internal entries (`<id>` lock files, `.desk/`,
            // `.zj-panel`, and the web server bus socket).
            if entry_name.starts_with('.') || entry_name == "web_server_bus" {
                continue;
            }
            let session_name = names_by_id
                .get(&entry_name)
                .map_or(entry_name.as_str(), String::as_str);
            if live.iter().any(|known| known == session_name) {
                continue;
            }
            if self.check_socket_connect(entry.path())? {
                live.push(session_name.to_owned());
            }
        }
        Ok(())
    }

    pub(super) fn socket_headroom_for_spec(
        &self,
        spec: &CommandSpec,
        session_name: &str,
    ) -> ZellijSocketHeadroom {
        socket_headroom_for_spec_with(
            spec,
            session_name,
            self.supports_session_ids(),
            &current_uid(),
            env_path,
        )
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ZellijSocketHeadroom {
    pub path: PathBuf,
    pub len: usize,
    pub limit: usize,
}

pub fn socket_headroom(session_name: &str) -> ZellijSocketHeadroom {
    let backend = super::ZellijBackend::default();
    let spec = backend.cmd();
    backend.socket_headroom_for_spec(&spec, session_name)
}

pub fn socket_preflight(session_name: &str) -> Result<()> {
    let backend = super::ZellijBackend::default();
    let spec = backend.cmd();
    preflight_for_spec_with(
        &spec,
        session_name,
        || backend.supports_session_ids(),
        &current_uid(),
        env_path,
    )
}

pub(super) fn stderr_reports_socket_overflow(stderr: &str) -> bool {
    let lower = stderr.to_ascii_lowercase();
    lower.contains("session name must be less than")
        || (lower.contains("socket") && lower.contains("too long"))
        || lower.contains("zellij_socket_dir")
}

/// Whether `output` is Zellij's client refusing a session whose socket is
/// still on disk. The client probes every socket before it dispatches
/// anything and counts a server too busy to answer as absent (`assert_socket`
/// in `zellij-utils`, observed on 0.45.1), so the refusal proves nothing ran.
/// A session that is really gone has no socket, and its refusal stands.
pub(super) fn refused_live_session(spec: &CommandSpec, output: &Output) -> bool {
    use std::os::unix::fs::FileTypeExt;

    if output.status.success() || !super::parse::is_session_not_found(&output.stderr) {
        return false;
    }
    let session = spec
        .args
        .iter()
        .position(|arg| arg == "--session")
        .and_then(|flag| spec.args.get(flag + 1));
    let socket = spec_socket_path(spec, session.map_or("", String::as_str));
    if session.is_some() {
        return socket.symlink_metadata().is_ok();
    }
    // No `--session`: every action carries one, so this is a verb that names
    // its session another way. Only actual session sockets count — Zellij 0.46
    // keeps `.<id>.lock` regular files alongside sockets in this directory.
    std::fs::read_dir(socket).is_ok_and(|entries| {
        entries.flatten().any(|entry| {
            let name = entry.file_name();
            let Some(name) = name.to_str() else {
                return false;
            };
            !name.starts_with('.')
                && name != "web_server_bus"
                && entry.file_type().is_ok_and(|kind| kind.is_socket())
        })
    })
}

/// Where the Zellij child `spec` starts looks for `session`'s socket.
///
/// When `session` is non-empty, resolves its 0.46+ socket ID from the SQLite
/// session index that `spec`'s child environment opens, falling back to
/// `session` itself when no mapping exists (pre-0.46 behaviour).
pub(super) fn spec_socket_path(spec: &CommandSpec, session: &str) -> PathBuf {
    let dir = spec_socket_dir_with(spec, &current_uid(), &env_path);
    if session.is_empty() {
        return dir;
    }
    let segment = super::session_index::session_id_for_spec(spec, session);
    dir.join(segment.as_deref().unwrap_or(session))
}

fn spec_socket_dir_with(
    spec: &CommandSpec,
    uid: &str,
    process_env: &dyn Fn(&str) -> Option<PathBuf>,
) -> PathBuf {
    let child_env = |key: &str| child_env_path(spec, key, process_env);
    socket_base_from(
        child_env("ZELLIJ_SOCKET_DIR").as_deref(),
        child_env("XDG_RUNTIME_DIR").as_deref(),
        &child_env("TMPDIR").unwrap_or_else(|| PathBuf::from("/tmp")),
        uid,
    )
    .join("contract_version_1")
}

/// Effective path value for `key` in the child environment `spec` spawns:
/// `spec.env` outranks `spec.env_remove`, which outranks the inherited
/// process environment. Empty values count as absent.
pub(super) fn child_env_path(
    spec: &CommandSpec,
    key: &str,
    process_env: &dyn Fn(&str) -> Option<PathBuf>,
) -> Option<PathBuf> {
    match spec.env.get(key) {
        Some(value) => (!value.is_empty()).then(|| PathBuf::from(value)),
        None if spec.env_remove.contains(key) => None,
        None => process_env(key),
    }
}

fn socket_headroom_from(
    session_name: &str,
    zellij_socket_dir: Option<&Path>,
    xdg_runtime_dir: Option<&Path>,
    temp_dir: &Path,
    uid: &str,
) -> ZellijSocketHeadroom {
    let path = expected_socket_path_from(
        session_name,
        zellij_socket_dir,
        xdg_runtime_dir,
        temp_dir,
        uid,
    );
    ZellijSocketHeadroom {
        len: crate::sock::path_len(&path),
        path,
        limit: ZELLIJ_SOCKET_PATH_LIMIT,
    }
}

fn expected_socket_path_from(
    session_name: &str,
    zellij_socket_dir: Option<&Path>,
    xdg_runtime_dir: Option<&Path>,
    temp_dir: &Path,
    uid: &str,
) -> PathBuf {
    socket_base_from(zellij_socket_dir, xdg_runtime_dir, temp_dir, uid)
        .join("contract_version_1")
        .join(session_name)
}

pub(in crate::mux) fn socket_base_from(
    zellij_socket_dir: Option<&Path>,
    xdg_runtime_dir: Option<&Path>,
    temp_dir: &Path,
    uid: &str,
) -> PathBuf {
    if let Some(dir) = zellij_socket_dir {
        dir.to_path_buf()
    } else if cfg!(target_os = "linux") {
        xdg_runtime_dir
            .map(|dir| dir.join("zellij"))
            .unwrap_or_else(|| temp_dir.join(format!("zellij-{uid}")))
    } else {
        temp_dir.join(format!("zellij-{uid}"))
    }
}

fn validate_headroom(headroom: ZellijSocketHeadroom) -> Result<()> {
    if headroom.len >= headroom.limit {
        return Err(MuxErr::SocketPathTooLong {
            path: headroom.path,
            len: headroom.len,
            limit: headroom.limit,
        });
    }
    Ok(())
}

pub(super) fn env_path(key: &str) -> Option<PathBuf> {
    crate::utils::env::var_os(key)
        .filter(|value| !value.is_empty())
        .map(PathBuf::from)
}

/// Drop `ZELLIJ_SOCKET_DIR` from `spec` when it names the same socket base
/// the child's environment already resolves without it.
///
/// Zellij 0.46 switches its SQLite session index from `session_index.sqlite`
/// to `session_index-<hash>.sqlite` whenever `ZELLIJ_SOCKET_DIR` is present,
/// even when it points at the default base. Stripping a redundant value keeps
/// the room server, RimZ's control clients, and a user's plain shell (without
/// `ZELLIJ_SOCKET_DIR` set) on one index while preserving non-default
/// overrides.
pub(super) fn normalize_socket_dir(spec: &mut CommandSpec) {
    normalize_socket_dir_with(spec, &current_uid(), env_path);
}

fn normalize_socket_dir_with(
    spec: &mut CommandSpec,
    uid: &str,
    process_env: impl Fn(&str) -> Option<PathBuf>,
) {
    let child_env = |key: &str| child_env_path(spec, key, &process_env);
    let Some(explicit) = child_env("ZELLIJ_SOCKET_DIR") else {
        return;
    };
    let default_base = socket_base_from(
        None,
        child_env("XDG_RUNTIME_DIR").as_deref(),
        &child_env("TMPDIR").unwrap_or_else(|| PathBuf::from("/tmp")),
        uid,
    );
    if explicit == default_base {
        spec.env.remove("ZELLIJ_SOCKET_DIR");
        spec.env_remove.insert("ZELLIJ_SOCKET_DIR".to_owned());
    }
}

fn socket_headroom_for_spec_with(
    spec: &CommandSpec,
    session_name: &str,
    uses_session_ids: bool,
    uid: &str,
    process_env: impl Fn(&str) -> Option<PathBuf>,
) -> ZellijSocketHeadroom {
    let segment = if uses_session_ids {
        // Zellij 0.46's client startup check (`sock_dir_ipc_pipe_length_error`)
        // always budgets 12 bytes even when a migrated row keeps a shorter
        // legacy name, while a longer legacy name binds its full path.
        super::session_index::session_id_for_spec_with(spec, session_name, &process_env)
            .filter(|id| id.len() >= NEW_SESSION_ID_PLACEHOLDER.len())
            .unwrap_or_else(|| NEW_SESSION_ID_PLACEHOLDER.to_owned())
    } else {
        session_name.to_owned()
    };
    let child_env = |key: &str| child_env_path(spec, key, &process_env);
    socket_headroom_from(
        &segment,
        child_env("ZELLIJ_SOCKET_DIR").as_deref(),
        child_env("XDG_RUNTIME_DIR").as_deref(),
        &child_env("TMPDIR").unwrap_or_else(|| PathBuf::from("/tmp")),
        uid,
    )
}

fn preflight_for_spec_with(
    spec: &CommandSpec,
    session_name: &str,
    supports_session_ids: impl FnOnce() -> bool,
    uid: &str,
    process_env: impl Fn(&str) -> Option<PathBuf>,
) -> Result<()> {
    let name_headroom = socket_headroom_for_spec_with(spec, session_name, false, uid, &process_env);
    let id_headroom = socket_headroom_for_spec_with(spec, session_name, true, uid, &process_env);
    let name_fits = name_headroom.len < name_headroom.limit;
    let id_fits = id_headroom.len < id_headroom.limit;
    if name_fits && id_fits {
        return Ok(());
    }
    if !name_fits && !id_fits {
        // Overflows under every Zellij version, so fail without spawning
        // `zellij --version`.
        return validate_headroom(name_headroom);
    }
    let headroom = if supports_session_ids() {
        id_headroom
    } else {
        name_headroom
    };
    validate_headroom(headroom)
}

#[cfg(unix)]
fn current_uid() -> String {
    nix::unistd::Uid::current().as_raw().to_string()
}

#[cfg(not(unix))]
fn current_uid() -> String {
    "0".to_owned()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn socket_connect_probe_reaches_a_listener_and_preserves_refusal() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("socket");
        let listener = std::os::unix::net::UnixListener::bind(&path).unwrap();
        assert!(connect_socket(&path).is_ok());
        drop(listener);
        assert_eq!(
            connect_socket(&path).unwrap_err().kind(),
            std::io::ErrorKind::ConnectionRefused
        );
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn socket_connect_probe_never_waits_for_a_full_backlog() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("socket");
        let listener = std::os::unix::net::UnixListener::bind(&path).unwrap();
        nix::sys::socket::listen(&listener, nix::sys::socket::Backlog::new(0).unwrap()).unwrap();
        let _pending = std::os::unix::net::UnixStream::connect(&path).unwrap();
        let start = std::time::Instant::now();
        assert_eq!(
            connect_socket(&path).unwrap_err().kind(),
            std::io::ErrorKind::WouldBlock
        );
        assert!(start.elapsed() < std::time::Duration::from_secs(1));
    }

    #[test]
    fn explicit_socket_dir_wins_verbatim() {
        let path = expected_socket_path_from(
            "rimz-room",
            Some(Path::new("/short/socket")),
            Some(Path::new("/runtime")),
            Path::new("/tmp"),
            "1000",
        );

        assert_eq!(
            path,
            Path::new("/short/socket/contract_version_1/rimz-room")
        );
    }

    #[test]
    fn xdg_runtime_dir_is_used_on_linux_only() {
        let path = expected_socket_path_from(
            "rimz-room",
            None,
            Some(Path::new("/run/user/1000")),
            Path::new("/tmp"),
            "1000",
        );

        if cfg!(target_os = "linux") {
            assert_eq!(
                path,
                Path::new("/run/user/1000/zellij/contract_version_1/rimz-room")
            );
        } else {
            assert_eq!(
                path,
                Path::new("/tmp/zellij-1000/contract_version_1/rimz-room")
            );
        }
    }

    #[test]
    fn temp_dir_fallback_includes_uid() {
        let path =
            expected_socket_path_from("rimz-room", None, None, Path::new("/tmp/base"), "501");

        assert_eq!(
            path,
            Path::new("/tmp/base/zellij-501/contract_version_1/rimz-room")
        );
    }

    #[test]
    fn path_equal_to_limit_is_rejected() {
        let base = Path::new("/tmp/z");
        let fixed = crate::sock::path_len(&base.join("contract_version_1"));
        let session_len = ZELLIJ_SOCKET_PATH_LIMIT - fixed - 1;
        let headroom = socket_headroom_from(
            &"s".repeat(session_len),
            Some(base),
            None,
            Path::new("/tmp"),
            "1000",
        );

        assert_eq!(headroom.len, ZELLIJ_SOCKET_PATH_LIMIT);
        assert!(matches!(
            validate_headroom(headroom),
            Err(MuxErr::SocketPathTooLong { .. })
        ));
    }

    #[test]
    fn socket_overflow_stderr_matcher_covers_known_shapes() {
        assert!(stderr_reports_socket_overflow(
            "session name must be less than 20 characters"
        ));
        assert!(stderr_reports_socket_overflow(
            "failed to bind socket: File name too long"
        ));
        assert!(stderr_reports_socket_overflow(
            "try setting ZELLIJ_SOCKET_DIR to a shorter path"
        ));
        assert!(stderr_reports_socket_overflow(
            "Error: the IPC socket path is too long (112 bytes, max 103):\n  \
             /var/folders/g_/w_mkp3kj0jnbzm398bln58rm0000gn/T/zellij-501/contract_version_1/000000000000\n\n\
             This is usually caused by a long $TMPDIR path.\n\
             To fix this, set a shorter socket directory, eg.:\n  \
             ZELLIJ_SOCKET_DIR=/tmp/zellij zellij"
        ));
        assert!(!stderr_reports_socket_overflow("session already exists"));
        assert!(!stderr_reports_socket_overflow("session not found"));
    }

    #[test]
    fn normalize_socket_dir_strips_default_base_and_keeps_overrides() {
        let env_from = |pairs: &[(&str, &str)]| {
            let map: std::collections::HashMap<String, PathBuf> = pairs
                .iter()
                .map(|(k, v)| ((*k).to_owned(), PathBuf::from(v)))
                .collect();
            move |key: &str| map.get(key).cloned()
        };

        let default_base = if cfg!(target_os = "linux") {
            "/run/user/1000/zellij"
        } else {
            "/var/folders/a/b/T/zellij-1000"
        };

        // Inherited launch pin matching default base is stripped.
        let mut inherited_default = CommandSpec::new("zellij");
        normalize_socket_dir_with(
            &mut inherited_default,
            "1000",
            env_from(&[
                ("XDG_RUNTIME_DIR", "/run/user/1000"),
                ("TMPDIR", "/var/folders/a/b/T/"),
                ("ZELLIJ_SOCKET_DIR", default_base),
            ]),
        );
        assert!(inherited_default.env_remove.contains("ZELLIJ_SOCKET_DIR"));
        assert!(!inherited_default.env.contains_key("ZELLIJ_SOCKET_DIR"));

        // Explicit spec env matching default base (even with trailing slash) is stripped.
        let mut explicit_default =
            CommandSpec::new("zellij").env("ZELLIJ_SOCKET_DIR", format!("{default_base}/"));
        normalize_socket_dir_with(
            &mut explicit_default,
            "1000",
            env_from(&[
                ("XDG_RUNTIME_DIR", "/run/user/1000"),
                ("TMPDIR", "/var/folders/a/b/T/"),
            ]),
        );
        assert!(explicit_default.env_remove.contains("ZELLIJ_SOCKET_DIR"));
        assert!(!explicit_default.env.contains_key("ZELLIJ_SOCKET_DIR"));

        // After restore_user_tmpdir restores TMPDIR=/tmp, a launch pin naming
        // /tmp/zellij-1000 matches the restored default base and is stripped.
        let mut restored_tmpdir =
            CommandSpec::new("zellij").restore_user_tmpdir(Some("/tmp"), None);
        normalize_socket_dir_with(
            &mut restored_tmpdir,
            "1000",
            env_from(&[
                ("TMPDIR", "/run/rimz-temp/unit-1"),
                ("ZELLIJ_SOCKET_DIR", "/tmp/zellij-1000"),
            ]),
        );
        assert!(restored_tmpdir.env_remove.contains("ZELLIJ_SOCKET_DIR"));
        assert!(!restored_tmpdir.env.contains_key("ZELLIJ_SOCKET_DIR"));

        // Non-default ZELLIJ_SOCKET_DIR is kept intact.
        let mut custom = CommandSpec::new("zellij");
        normalize_socket_dir_with(
            &mut custom,
            "1000",
            env_from(&[
                ("XDG_RUNTIME_DIR", "/run/user/1000"),
                ("TMPDIR", "/tmp"),
                ("ZELLIJ_SOCKET_DIR", "/tmp/custom-zellij"),
            ]),
        );
        assert!(!custom.env_remove.contains("ZELLIJ_SOCKET_DIR"));
        assert!(!custom.env.contains_key("ZELLIJ_SOCKET_DIR"));
    }

    #[test]
    fn headroom_and_preflight_on_046_measure_session_id_and_short_circuit_overflow() {
        let dir = tempfile::tempdir().expect("tempdir");
        // Choose a socket base where a 12-char ID fits under the platform limit
        // but a 60-char session name overflows.
        let target_base_len = ZELLIJ_SOCKET_PATH_LIMIT - "/contract_version_1/".len() - 16;
        let prefix = "/tmp/";
        let base_str = format!(
            "{prefix}{}",
            "s".repeat(target_base_len.saturating_sub(prefix.len()))
        );
        let long_name = "n".repeat(60);

        let spec = CommandSpec::new("zellij")
            .env("ZELLIJ_SOCKET_DIR", &base_str)
            .env("HOME", dir.path().to_string_lossy())
            .env("XDG_CACHE_HOME", dir.path().to_string_lossy());
        let no_env = |_: &str| None;

        // Pre-0.46 measures the 60-char session name and overflows.
        let legacy = socket_headroom_for_spec_with(&spec, &long_name, false, "1000", no_env);
        assert!(legacy.len >= legacy.limit, "{legacy:?}");
        assert!(
            preflight_for_spec_with(&spec, &long_name, || false, "1000", no_env).is_err(),
            "pre-0.46 preflight rejects long session name"
        );

        // 0.46+ for a new session (no index row) measures a 12-char ID and fits.
        let v046_new = socket_headroom_for_spec_with(&spec, &long_name, true, "1000", no_env);
        assert!(v046_new.len < v046_new.limit, "{v046_new:?}");
        assert_eq!(
            v046_new.len,
            crate::sock::path_len(
                &Path::new(&base_str)
                    .join("contract_version_1")
                    .join("000000000000")
            )
        );
        assert!(
            preflight_for_spec_with(&spec, &long_name, || true, "1000", no_env).is_ok(),
            "0.46+ preflight admits long session name when 12-char ID fits"
        );

        // 0.46+ with an indexed session measures its actual registered ID.
        let index_path =
            super::super::session_index::index_path_for_spec(&spec).expect("index path for spec");
        super::super::session_index::seed_for_test(
            &index_path,
            &[
                (&long_name, Some("ee17a3f16811")),
                (
                    "legacy-null-id-long-session-name-that-overflows-limit",
                    None,
                ),
            ],
        );
        let v046_indexed = socket_headroom_for_spec_with(&spec, &long_name, true, "1000", no_env);
        assert_eq!(
            v046_indexed.path,
            Path::new(&base_str)
                .join("contract_version_1")
                .join("ee17a3f16811")
        );
        assert!(v046_indexed.len < v046_indexed.limit);

        // A migrated pre-0.46 row (id IS NULL) keeps its name as its socket.
        let v046_null_id = socket_headroom_for_spec_with(
            &spec,
            "legacy-null-id-long-session-name-that-overflows-limit",
            true,
            "1000",
            no_env,
        );
        assert!(v046_null_id.len >= v046_null_id.limit, "{v046_null_id:?}");

        // A socket dir that overflows even with a 12-char ID fails without
        // invoking the version probe (matching the no-zellij-call preflight rule).
        let huge_spec = CommandSpec::new("zellij")
            .env("ZELLIJ_SOCKET_DIR", format!("/tmp/{}", "x".repeat(140)))
            .env("HOME", dir.path().to_string_lossy())
            .env("XDG_CACHE_HOME", dir.path().to_string_lossy());
        let err = preflight_for_spec_with(
            &huge_spec,
            "short",
            || panic!("version probe must not run when even a 12-char ID overflows"),
            "1000",
            no_env,
        );
        assert!(matches!(err, Err(MuxErr::SocketPathTooLong { .. })));
    }

    #[test]
    fn headroom_and_preflight_on_046_enforce_12_char_floor_for_short_legacy_ids() {
        let dir = tempfile::tempdir().expect("tempdir");
        // Choose a socket base where a 5-char legacy name fits under the limit
        // (limit - 4), while Zellij 0.46's 12-char startup check overflows
        // (limit + 3).
        let target_base_len = ZELLIJ_SOCKET_PATH_LIMIT - "/contract_version_1/".len() - 9;
        let prefix = "/tmp/";
        let base_str = format!(
            "{prefix}{}",
            "b".repeat(target_base_len.saturating_sub(prefix.len()))
        );
        let short_name = "short";

        let spec = CommandSpec::new("zellij")
            .env("ZELLIJ_SOCKET_DIR", &base_str)
            .env("HOME", dir.path().to_string_lossy())
            .env("XDG_CACHE_HOME", dir.path().to_string_lossy());
        let index_path =
            super::super::session_index::index_path_for_spec(&spec).expect("index path for spec");
        super::super::session_index::seed_for_test(&index_path, &[(short_name, None)]);
        let no_env = |_: &str| None;

        // Pre-0.46 measures the 5-char name and fits.
        let legacy = socket_headroom_for_spec_with(&spec, short_name, false, "1000", no_env);
        assert!(legacy.len < legacy.limit, "{legacy:?}");

        // 0.46+ always budgets at least the 12-char session ID length, matching
        // upstream `sock_dir_ipc_pipe_length_error`, even for a migrated short ID.
        let v046 = socket_headroom_for_spec_with(&spec, short_name, true, "1000", no_env);
        assert_eq!(
            v046.len,
            crate::sock::path_len(
                &Path::new(&base_str)
                    .join("contract_version_1")
                    .join("000000000000")
            ),
            "{v046:?}"
        );
        assert!(v046.len >= v046.limit, "{v046:?}");
        assert!(
            matches!(
                preflight_for_spec_with(&spec, short_name, || true, "1000", no_env),
                Err(MuxErr::SocketPathTooLong { .. })
            ),
            "0.46+ preflight must reject a short legacy ID when a 12-char ID overflows"
        );
    }
}
