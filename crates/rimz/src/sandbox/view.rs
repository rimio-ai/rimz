//! Exact Linux mount-view detection and caller view-to-host path translation.

use std::collections::BTreeMap;
use std::ffi::OsString;
use std::io::{BufRead as _, BufReader, Write as _};
use std::path::{Path, PathBuf};
use std::sync::{Mutex, OnceLock};
use std::time::Duration;

use serde::{Deserialize, Serialize};

use super::TmpView;
use crate::config::Isolation;
use crate::harness::check_run::CheckOutcome;

/// Host wrapper or drainer mount-namespace id pinned beside `RIMZ_SANDBOX_HOST_PATHS`.
///
/// Fixed across builds: a client and wrapper can come from different RimZ binaries.
pub const HOST_MNT_NS_ENV: &str = "RIMZ_HOST_MNT_NS";

/// Per-launch host relay socket path pinned in a scoped mount view's environment.
///
/// Fixed across builds: a client and wrapper can come from different RimZ binaries.
pub const HOST_RELAY_ENV: &str = "RIMZ_HOST_RELAY";

/// The current process's Linux mount-namespace identity (`<dev>:<ino>`), or `None` off Linux.
pub fn current_mount_namespace() -> Option<String> {
    #[cfg(target_os = "linux")]
    {
        use std::os::unix::fs::MetadataExt as _;

        let meta = std::fs::metadata("/proc/self/ns/mnt").ok()?;
        Some(format!("{}:{}", meta.dev(), meta.ino()))
    }
    #[cfg(not(target_os = "linux"))]
    {
        None
    }
}

/// Whether `env` describes a process whose filesystem is a RimZ mount view given
/// `current_mnt_ns` (this process's own mount-namespace id).
///
/// True on Linux when `RIMZ_HOST_MNT_NS` differs from `current_mnt_ns`, or when
/// `RIMZ_SANDBOX_HOST_PATHS` is set without a matching `RIMZ_HOST_MNT_NS` (legacy
/// views started before `RIMZ_HOST_MNT_NS` existed). False off Linux.
pub fn in_mount_view_with(env: &BTreeMap<String, String>, current_mnt_ns: Option<&str>) -> bool {
    #[cfg(not(target_os = "linux"))]
    {
        let _ = (env, current_mnt_ns);
        false
    }
    #[cfg(target_os = "linux")]
    {
        if let Some(host_ns) = env.get(HOST_MNT_NS_ENV).filter(|v| !v.is_empty()) {
            return match current_mnt_ns {
                Some(current_ns) => host_ns != current_ns,
                None => true,
            };
        }
        env.contains_key(Isolation::SCOPED_HOST_PATHS_ENV)
    }
}

/// Whether `env` describes a process inside a RimZ mount view on this host.
pub fn in_mount_view(env: &BTreeMap<String, String>) -> bool {
    let current = current_mount_namespace();
    in_mount_view_with(env, current.as_deref())
}

/// Fast path for checking whether the current process itself runs inside a RimZ mount view.
pub fn process_in_mount_view() -> bool {
    #[cfg(not(target_os = "linux"))]
    {
        false
    }
    #[cfg(target_os = "linux")]
    {
        if let Ok(host_ns) = std::env::var(HOST_MNT_NS_ENV)
            && !host_ns.is_empty()
        {
            return match current_mount_namespace() {
                Some(current) => host_ns != current,
                None => true,
            };
        }
        std::env::var_os(Isolation::SCOPED_HOST_PATHS_ENV).is_some()
    }
}

/// Description of the calling agent's mount view, handed from the host wrapper to the
/// host child once at request entry.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct CallerView {
    /// Host directory mounted at `/tmp` and `/var/tmp` in the caller's view, if any.
    pub temp_unit_dir: Option<PathBuf>,
    /// Host-bound roots (`source == target` identity binds in the view).
    pub host_bound_paths: Vec<PathBuf>,
}

impl CallerView {
    /// Translate a path spelled in the caller's view into the host path that backs it.
    ///
    /// Relative paths are returned unchanged so relative `PATH` entries (such as `../bin`
    /// or `.`) keep their meaning.
    pub fn map_path(&self, path: &Path) -> PathBuf {
        if !path.is_absolute() {
            return path.to_path_buf();
        }
        let normalized = crate::utils::path::normalize_path_lexical(path);
        let Some(unit_dir) = &self.temp_unit_dir else {
            return normalized;
        };
        if self
            .host_bound_paths
            .iter()
            .any(|root| normalized.starts_with(root))
        {
            return normalized;
        }
        TmpView::for_unit_dir(unit_dir.clone()).host_path(&normalized)
    }

    /// Translate a caller-named path, joining relative paths onto `view_cwd` before mapping.
    fn map_path_from(&self, path: &Path, view_cwd: Option<&Path>) -> PathBuf {
        if path.is_absolute() {
            return self.map_path(path);
        }
        match view_cwd {
            Some(cwd) if cwd.is_absolute() => self.map_path(&cwd.join(path)),
            _ => path.to_path_buf(),
        }
    }

    fn map_env_value(
        &self,
        key: &str,
        value: &std::ffi::OsStr,
    ) -> Result<Option<OsString>, std::env::JoinPathsError> {
        if key == "TMUX" {
            return Ok(None);
        }
        if key == "PATH" {
            let joined = std::env::join_paths(
                std::env::split_paths(value).map(|path| self.map_path(&path)),
            )?;
            return Ok(Some(joined));
        }
        if matches!(key, "CLAUDE_CONFIG_DIR" | "PI_AGENT_DIR") {
            let Some(val_str) = value.to_str() else {
                return Ok(None);
            };
            let mapped = val_str
                .split(',')
                .map(str::trim)
                .filter(|path| !path.is_empty())
                .map(|path| self.map_path(Path::new(path)).display().to_string())
                .collect::<Vec<_>>()
                .join(",");
            return Ok(Some(OsString::from(mapped)));
        }
        if Path::new(value).is_absolute() {
            return Ok(Some(self.map_path(Path::new(value)).into_os_string()));
        }
        Ok(None)
    }

    /// Translate view paths inside a UTF-8 environment map (`PATH`, comma-separated provider
    /// config dirs, and any other absolute-path value except `TMUX`).
    pub fn map_env_map(&self, env: &mut BTreeMap<String, String>) -> Result<(), String> {
        for (key, value) in env {
            let Some(mapped) = self
                .map_env_value(key, std::ffi::OsStr::new(value.as_str()))
                .map_err(|err| err.to_string())?
            else {
                continue;
            };
            *value = mapped
                .into_string()
                .map_err(|_| format!("captured {key} is not UTF-8"))?;
        }
        Ok(())
    }

    /// Translate view paths inside an `OsString` environment list in place.
    pub(super) fn map_os_env(&self, env: &mut [(OsString, OsString)]) {
        for (key, value) in env {
            let Some(key_str) = key.to_str() else {
                continue;
            };
            if let Ok(Some(mapped)) = self.map_env_value(key_str, value) {
                *value = mapped;
            }
        }
    }
}

/// Wire request sent from a host execution child to `host-relay` -> client for `--verify <CMD>`.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct VerifyRequestWire {
    pub cwd: PathBuf,
    pub cmd: String,
    pub timeout_ms: u64,
}

/// Wire representation of [`CheckOutcome`].
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct VerifyOutcomeWire {
    pub outcome: CheckOutcome,
}

impl VerifyOutcomeWire {
    pub fn from_outcome(outcome: &CheckOutcome) -> Self {
        Self {
            outcome: outcome.clone(),
        }
    }

    pub fn into_outcome(self) -> CheckOutcome {
        self.outcome
    }
}

/// Wire reply sent from `host-relay` back to the host execution child for `--verify <CMD>`.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct VerifyReplyWire {
    pub outcome: Result<VerifyOutcomeWire, String>,
}

pub struct ForwardedSession {
    caller_view: CallerView,
    view_cwd: Option<PathBuf>,
    #[cfg(unix)]
    verify_stream: Option<Mutex<std::os::unix::net::UnixStream>>,
}

impl ForwardedSession {
    #[cfg(unix)]
    pub fn with_verify(
        caller_view: CallerView,
        view_cwd: Option<PathBuf>,
        verify_stream: std::os::unix::net::UnixStream,
    ) -> Self {
        Self {
            caller_view,
            view_cwd,
            verify_stream: Some(Mutex::new(verify_stream)),
        }
    }

    pub fn without_verify(caller_view: CallerView, view_cwd: Option<PathBuf>) -> Self {
        Self {
            caller_view,
            view_cwd,
            #[cfg(unix)]
            verify_stream: None,
        }
    }
}

static FORWARDED_SESSION: OnceLock<ForwardedSession> = OnceLock::new();

/// Install the caller-view description (and optional `--verify` callback channel) once at
/// forwarded request entry. Nothing spawned by this process inherits it.
pub fn install_forwarded_session(session: ForwardedSession) {
    let _ = FORWARDED_SESSION.set(session);
}

/// The calling agent's mount view when this process is serving a forwarded request.
pub fn current_caller_view() -> Option<&'static CallerView> {
    FORWARDED_SESSION.get().map(|session| &session.caller_view)
}

/// Whether this process is a host child serving a request forwarded from a scoped view.
pub fn is_forwarded() -> bool {
    FORWARDED_SESSION.get().is_some()
}

/// Translate a caller-named path through the installed forwarded `CallerView`.
///
/// Relative paths join onto the caller's view cwd before mapping. Outside a
/// forwarded request the path is returned unchanged.
pub fn map_caller_path(path: &Path) -> PathBuf {
    match FORWARDED_SESSION.get() {
        Some(session) => session
            .caller_view
            .map_path_from(path, session.view_cwd.as_deref()),
        None => path.to_path_buf(),
    }
}

/// Ask the in-view client to run a `--verify <CMD>` check in its view context, when this
/// process is serving a forwarded CLI request with a verify channel.
pub fn request_forwarded_verify(
    cwd: &Path,
    cmd: &str,
    cap: Duration,
) -> Option<Result<CheckOutcome, String>> {
    #[cfg(not(unix))]
    {
        let _ = (cwd, cmd, cap);
        None
    }
    #[cfg(unix)]
    {
        let session = FORWARDED_SESSION.get()?;
        let stream = session.verify_stream.as_ref()?;
        let mut guard = stream
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let request = VerifyRequestWire {
            cwd: cwd.to_path_buf(),
            cmd: cmd.to_owned(),
            timeout_ms: u64::try_from(cap.as_millis()).unwrap_or(u64::MAX),
        };
        let encoded = match serde_json::to_string(&request) {
            Ok(encoded) => encoded,
            Err(err) => return Some(Err(format!("encoding verify request: {err}"))),
        };
        if let Err(err) = writeln!(&mut *guard, "{encoded}") {
            return Some(Err(format!("sending verify request to caller view: {err}")));
        }
        if let Err(err) = guard.flush() {
            return Some(Err(format!(
                "flushing verify request to caller view: {err}"
            )));
        }
        let mut line = String::new();
        let mut reader = BufReader::new(&*guard);
        match reader.read_line(&mut line) {
            Ok(0) => Some(Err(
                "caller view closed before answering verify check".to_owned()
            )),
            Ok(_) => match serde_json::from_str::<VerifyReplyWire>(line.trim()) {
                Ok(reply) => Some(reply.outcome.map(VerifyOutcomeWire::into_outcome)),
                Err(err) => Some(Err(format!(
                    "decoding verify reply from caller view: {err}"
                ))),
            },
            Err(err) => Some(Err(format!("reading verify reply from caller view: {err}"))),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn in_mount_view_requires_host_paths_and_differing_or_absent_namespace() {
        let empty = BTreeMap::new();
        assert!(!in_mount_view_with(&empty, Some("5:100")));

        let isolation_only = BTreeMap::from([(Isolation::ENV.to_owned(), "scoped".to_owned())]);
        assert!(!in_mount_view_with(&isolation_only, Some("5:100")));

        let legacy_view =
            BTreeMap::from([(Isolation::SCOPED_HOST_PATHS_ENV.to_owned(), "[]".to_owned())]);
        assert_eq!(
            in_mount_view_with(&legacy_view, Some("5:100")),
            cfg!(target_os = "linux")
        );

        let same_ns = BTreeMap::from([
            (Isolation::SCOPED_HOST_PATHS_ENV.to_owned(), "[]".to_owned()),
            (HOST_MNT_NS_ENV.to_owned(), "5:100".to_owned()),
        ]);
        assert!(!in_mount_view_with(&same_ns, Some("5:100")));

        let diff_ns = BTreeMap::from([
            (Isolation::SCOPED_HOST_PATHS_ENV.to_owned(), "[]".to_owned()),
            (HOST_MNT_NS_ENV.to_owned(), "5:999".to_owned()),
        ]);
        assert_eq!(
            in_mount_view_with(&diff_ns, Some("5:100")),
            cfg!(target_os = "linux")
        );
    }

    #[test]
    fn caller_view_maps_tmp_and_preserves_host_bound_roots() {
        let view = CallerView {
            temp_unit_dir: Some(PathBuf::from("/state/tmp/parent")),
            host_bound_paths: vec![PathBuf::from("/tmp/shared-runtime")],
        };
        assert_eq!(
            view.map_path(Path::new("/tmp/brief.md")),
            PathBuf::from("/state/tmp/parent/brief.md")
        );
        assert_eq!(
            view.map_path(Path::new("/var/tmp/sub/a.txt")),
            PathBuf::from("/state/tmp/parent/sub/a.txt")
        );
        assert_eq!(
            view.map_path(Path::new("/tmp/shared-runtime/sock")),
            PathBuf::from("/tmp/shared-runtime/sock")
        );
        assert_eq!(
            view.map_path(Path::new("/home/user/repo")),
            PathBuf::from("/home/user/repo")
        );
        let no_tmp = CallerView {
            temp_unit_dir: None,
            host_bound_paths: Vec::new(),
        };
        assert_eq!(
            no_tmp.map_path(Path::new("/tmp/brief.md")),
            PathBuf::from("/tmp/brief.md")
        );
    }

    #[test]
    fn caller_view_maps_env_map_and_skips_tmux() {
        let view = CallerView {
            temp_unit_dir: Some(PathBuf::from("/state/tmp/parent")),
            host_bound_paths: vec![PathBuf::from("/tmp/kept")],
        };
        let mut env = BTreeMap::from([
            ("TMUX".to_owned(), "/tmp/tmux-1000/default,1,0".to_owned()),
            (
                "PATH".to_owned(),
                "/tmp/bin:/tmp/kept/bin:/usr/bin".to_owned(),
            ),
            (
                "CLAUDE_CONFIG_DIR".to_owned(),
                "/tmp/cfg,/home/user/.claude".to_owned(),
            ),
            ("CUSTOM_FILE".to_owned(), "/tmp/notes.md".to_owned()),
            ("PLAIN".to_owned(), "hello".to_owned()),
        ]);
        view.map_env_map(&mut env).unwrap();
        assert_eq!(env["TMUX"], "/tmp/tmux-1000/default,1,0");
        assert_eq!(env["PATH"], "/state/tmp/parent/bin:/tmp/kept/bin:/usr/bin");
        assert_eq!(
            env["CLAUDE_CONFIG_DIR"],
            "/state/tmp/parent/cfg,/home/user/.claude"
        );
        assert_eq!(env["CUSTOM_FILE"], "/state/tmp/parent/notes.md");
        assert_eq!(env["PLAIN"], "hello");
    }

    #[test]
    fn caller_view_maps_relative_paths_against_view_cwd() {
        let view = CallerView {
            temp_unit_dir: Some(PathBuf::from("/state/tmp/parent")),
            host_bound_paths: vec![PathBuf::from("/tmp/project")],
        };
        assert_eq!(
            view.map_path_from(Path::new("project/note"), Some(Path::new("/tmp"))),
            PathBuf::from("/tmp/project/note")
        );
        assert_eq!(
            view.map_path_from(Path::new("../brief.md"), Some(Path::new("/tmp/project"))),
            PathBuf::from("/state/tmp/parent/brief.md")
        );
        assert_eq!(
            view.map_path_from(Path::new("brief.md"), Some(Path::new("/tmp"))),
            PathBuf::from("/state/tmp/parent/brief.md")
        );
    }

    #[test]
    fn caller_view_map_env_preserves_relative_parent_entries() {
        let view = CallerView {
            temp_unit_dir: Some(PathBuf::from("/state/tmp/parent")),
            host_bound_paths: vec![PathBuf::from("/tmp/kept")],
        };
        let mut env = BTreeMap::from([(
            "PATH".to_owned(),
            "../bin:.:/tmp/bin:/tmp/kept/bin:/usr/bin".to_owned(),
        )]);
        view.map_env_map(&mut env).unwrap();
        assert_eq!(
            env["PATH"],
            "../bin:.:/state/tmp/parent/bin:/tmp/kept/bin:/usr/bin"
        );
    }
}
