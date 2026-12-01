//! Workspace metadata stored beside the store.
//!
//! `workspace.json` lets maintenance commands reason about known stores
//! after the project root has moved or disappeared. The store event log
//! remains the correctness source; this record is an index for
//! operator workflows such as `rimz gc` — and, in [`WorkspaceRecord::pins`],
//! the room's account pins for future launches. Each allocated identity carries
//! the account stamp its exec wrapper resolves instead.
//! There is no version upgrade path: an incompatible layout is refused.

use std::collections::BTreeSet;
use std::io;
use std::path::{Path, PathBuf};

use jiff::Timestamp;
use serde::{Deserialize, Serialize};

use crate::disk::atomic::{self, write_temp_then_rename};
use crate::disk::paths::StatePaths;
use crate::ids::{AgentKind, RoomLogins, WorkspaceId};
use crate::workspace::{ResolvedWorkspace, RootClass};

#[derive(Debug, thiserror::Error)]
pub enum WorkspaceRecordErr {
    #[error(transparent)]
    Layout(#[from] crate::disk::paths::PathErr),
    #[error(transparent)]
    Atomic(#[from] atomic::AtomicErr),
    #[error("cannot access {path}: {source}")]
    Io {
        path: PathBuf,
        #[source]
        source: io::Error,
    },
    #[error("json parse error on {path}: {source}")]
    Json {
        path: PathBuf,
        #[source]
        source: serde_json::Error,
    },
}

pub type Result<T> = std::result::Result<T, WorkspaceRecordErr>;

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct SkippedSetting {
    pub setting: String,
    pub message: String,
}

/// A bare agent-shell name and the PATH hit saved for one room session.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct AgentShell {
    pub name: PathBuf,
    pub path: PathBuf,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(try_from = "WorkspaceRecordRead")]
pub struct WorkspaceRecord {
    #[serde(default = "crate::disk::paths::legacy_layout")]
    pub layout: u32,
    pub workspace_id: WorkspaceId,
    pub project_root: PathBuf,
    /// Active worktree cwd for room-local helper panes. Older records fall
    /// back to [`Self::project_root`] and self-heal on the next owner re-record.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub worktree_root: Option<PathBuf>,
    /// The mux session this room was last born under.
    pub session_name: String,
    /// Which ladder tier the root is. Records predating the field decode as
    /// [`RootClass::Repo`] — today's behavior — and self-heal on the next
    /// start/attach re-record.
    #[serde(default = "default_root_class")]
    pub root_class: RootClass,
    /// Room-owning RimZ binary used for session-local helpers such as the
    /// Zellij presence plugin. Generic re-records preserve it; owner flows
    /// (`start`, cwd-based `attach`, `reload`) set it explicitly.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub rimz_bin: Option<PathBuf>,
    /// Digest of [`Self::rimz_bin`]. The pair is the verified executable target
    /// for long-lived room processes; legacy records omit it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub rimz_build: Option<String>,
    /// Linux `/proc/self/ns/pid` inode of the room's host namespace, stamped by
    /// `Store::record_room_bin` on room entry (`start`, `attach`, `reload`).
    /// Generic re-records preserve it; off Linux it stays `None`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub host_pid_ns: Option<String>,
    /// Provider accounts pinned for future launches; absent kinds inherit live.
    /// Empty pins are omitted. Legacy `logins`, when `pins` is absent, contributes
    /// only named entries; explicit `pins` wins, including a `default` pin.
    /// Writers emit only `pins`, without changing the workspace layout.
    /// Generic re-records preserve pins; `rimz reset` clears them.
    #[serde(skip_serializing_if = "RoomLogins::is_empty")]
    pub pins: RoomLogins,
    /// Remote-control hosts skipped for this room's life at birth.
    /// Machine config still says on; the
    /// room's readers apply this through `remote_control::room_config`.
    /// Omitted when empty. Generic re-records preserve it; every stopped birth
    /// sets it and `rimz reset` clears it.
    #[serde(skip_serializing_if = "BTreeSet::is_empty")]
    pub remote_control_off: BTreeSet<AgentKind>,
    /// Successful bare-name lookup taken before this session's panes start.
    /// Re-records keep it; a new session replaces it and reset clears it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub agent_shell: Option<AgentShell>,
    /// The `PATH` of the terminal that last ran `rimz start` or `rimz attach` here, verbatim:
    /// the one hosted workflow checks, tests, and command steps search. Re-records keep it;
    /// reset clears it, and no other entry writes it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub terminal_path: Option<String>,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub skipped: Vec<SkippedSetting>,
    pub updated_at: Timestamp,
}

#[derive(Deserialize)]
struct WorkspaceRecordRead {
    #[serde(default = "crate::disk::paths::legacy_layout")]
    layout: u32,
    workspace_id: WorkspaceId,
    project_root: PathBuf,
    #[serde(default)]
    worktree_root: Option<PathBuf>,
    session_name: String,
    #[serde(default = "default_root_class")]
    root_class: RootClass,
    #[serde(default)]
    rimz_bin: Option<PathBuf>,
    #[serde(default)]
    rimz_build: Option<String>,
    #[serde(default)]
    host_pid_ns: Option<String>,
    #[serde(default, deserialize_with = "read_pins")]
    pins: Option<RoomLogins>,
    #[serde(default)]
    logins: Option<serde_json::Value>,
    #[serde(default)]
    remote_control_off: BTreeSet<AgentKind>,
    #[serde(default)]
    agent_shell: Option<AgentShell>,
    #[serde(default)]
    terminal_path: Option<String>,
    #[serde(default)]
    skipped: Vec<SkippedSetting>,
    updated_at: Timestamp,
}

impl TryFrom<WorkspaceRecordRead> for WorkspaceRecord {
    type Error = serde_json::Error;

    fn try_from(record: WorkspaceRecordRead) -> std::result::Result<Self, Self::Error> {
        let pins = match record.pins {
            Some(pins) => pins,
            None => record
                .logins
                .map(serde_json::from_value::<RoomLogins>)
                .transpose()?
                .unwrap_or_default()
                .into_iter()
                .filter(|(_, name)| !name.is_default())
                .collect(),
        };
        Ok(Self {
            layout: record.layout,
            workspace_id: record.workspace_id,
            project_root: record.project_root,
            worktree_root: record.worktree_root,
            session_name: record.session_name,
            root_class: record.root_class,
            rimz_bin: record.rimz_bin,
            rimz_build: record.rimz_build,
            host_pid_ns: record.host_pid_ns,
            pins,
            remote_control_off: record.remote_control_off,
            agent_shell: record.agent_shell,
            terminal_path: record.terminal_path,
            skipped: record.skipped,
            updated_at: record.updated_at,
        })
    }
}

fn read_pins<'de, D: serde::Deserializer<'de>>(
    reader: D,
) -> std::result::Result<Option<RoomLogins>, D::Error> {
    RoomLogins::deserialize(reader).map(Some)
}

fn default_root_class() -> RootClass {
    RootClass::Repo
}

impl WorkspaceRecord {
    pub(crate) fn from_resolved(workspace: &ResolvedWorkspace) -> Self {
        Self {
            layout: crate::disk::paths::WORKSPACE_LAYOUT,
            workspace_id: workspace.workspace_id.clone(),
            project_root: workspace.project_root.clone(),
            worktree_root: Some(workspace.worktree_root.clone()),
            session_name: workspace.session_name.clone(),
            root_class: workspace.root_class,
            rimz_bin: None,
            rimz_build: None,
            host_pid_ns: None,
            pins: RoomLogins::new(),
            remote_control_off: BTreeSet::new(),
            agent_shell: None,
            terminal_path: None,
            skipped: Vec::new(),
            updated_at: Timestamp::now(),
        }
    }
}

#[must_use = "durability barrier; check the result"]
pub fn write(paths: &StatePaths, record: &WorkspaceRecord) -> Result<()> {
    write_path(&paths.workspace_record, record)?;
    Ok(())
}

#[must_use = "durability barrier; check the result"]
pub(super) fn write_path(path: &Path, record: &WorkspaceRecord) -> Result<()> {
    let mut record = record.clone();
    record.layout = crate::disk::paths::WORKSPACE_LAYOUT;
    write_temp_then_rename(path, &record)?;
    sync_host_pid_ns_authority_from_record(&record);
    Ok(())
}

/// The record, or `None` where the room has never written one. A record that
/// exists but cannot be parsed is an error: the room's launch-account
/// selection lives here, and silently treating a corrupt file as absent would
/// reset it.
pub fn read_optional(path: &Path) -> Result<Option<WorkspaceRecord>> {
    match read(path) {
        Ok(record) => Ok(Some(record)),
        Err(WorkspaceRecordErr::Io { source, .. }) if source.kind() == io::ErrorKind::NotFound => {
            Ok(None)
        }
        Err(err) => Err(err),
    }
}

pub fn read(path: &Path) -> Result<WorkspaceRecord> {
    let bytes = crate::disk::paths::read_workspace_record_bytes(path).map_err(|source| {
        WorkspaceRecordErr::Io {
            path: path.to_path_buf(),
            source,
        }
    })?;
    let record: WorkspaceRecord =
        serde_json::from_slice(&bytes).map_err(|source| WorkspaceRecordErr::Json {
            path: path.to_path_buf(),
            source,
        })?;
    crate::disk::paths::require_layout(path, record.layout)?;
    sync_host_pid_ns_authority_from_record(&record);
    Ok(record)
}

/// Record process-wide host PID-namespace authority when `record` identifies
/// this process's Linux PID namespace as the room's host and this process is
/// not inside a RimZ mount view.
fn sync_host_pid_ns_authority_from_record(record: &WorkspaceRecord) {
    if !cfg!(target_os = "linux")
        || crate::proc::has_host_pid_ns_authority()
        || crate::config::Isolation::process_in_mount_view()
    {
        return;
    }
    if let Some(current_ns) = crate::proc::pid_namespace_id()
        && record.host_pid_ns.as_deref() == Some(current_ns)
    {
        crate::proc::mark_current_ns_is_host();
    }
}

/// Sync host PID-namespace authority from `record_path` if not already known.
pub(crate) fn sync_host_pid_ns_authority(record_path: &Path) {
    if !cfg!(target_os = "linux")
        || crate::proc::has_host_pid_ns_authority()
        || crate::config::Isolation::process_in_mount_view()
    {
        return;
    }
    let _ = read_optional(record_path);
}

/// Pure host-namespace maintenance check against an optional workspace record
/// and the observer's Linux PID namespace id.
fn record_allows_host_maintenance_in(
    record: Option<&WorkspaceRecord>,
    linux_pid_namespaces: bool,
    current_ns: Option<&str>,
) -> bool {
    if !linux_pid_namespaces {
        return true;
    }
    match record {
        None => true,
        Some(record) => match (record.host_pid_ns.as_deref(), current_ns) {
            (Some(host_ns), Some(current_ns)) => host_ns == current_ns,
            // A stamped room fails closed when `/proc/self/ns/pid` cannot be read.
            (Some(_), None) => false,
            // A record with `rimz_bin` stamped but no `host_pid_ns` belongs to a
            // pre-upgrade live room (or an older-binary rewrite); shield its
            // bare-token rows until `Store::record_room_bin` refreshes it.
            (None, _) => record.rimz_bin.is_none(),
        },
    }
}

/// Pure foreign-namespace check against an optional workspace record. Returns
/// `true` only on Linux when `host_pid_ns` is stamped and does not match
/// `current_ns` (including when `/proc/self/ns/pid` is unreadable). Unstamped
/// pre-upgrade rooms (`host_pid_ns: None`) and roomless stores return `false`.
fn record_is_foreign_pid_ns_in(
    record: Option<&WorkspaceRecord>,
    linux_pid_namespaces: bool,
    current_ns: Option<&str>,
) -> bool {
    if !linux_pid_namespaces {
        return false;
    }
    let Some(host_ns) = record.and_then(|record| record.host_pid_ns.as_deref()) else {
        return false;
    };
    current_ns != Some(host_ns)
}

/// Whether this process shares the room's host PID namespace and may run
/// store-maintenance work (reap, snapshot publish, rotation, carryover prune).
/// Fails safe (`false`) when `workspace.json` exists but cannot be read or
/// parsed.
pub(crate) fn store_maintenance_allowed(record_path: &Path) -> bool {
    if !cfg!(target_os = "linux") {
        return true;
    }
    let current_ns = crate::proc::pid_namespace_id();
    match read_optional(record_path) {
        Ok(record) => record_allows_host_maintenance_in(record.as_ref(), true, current_ns),
        Err(_) => false,
    }
}

fn path_is_foreign_pid_ns(record_path: &Path) -> bool {
    if !cfg!(target_os = "linux") {
        return false;
    }
    let current_ns = crate::proc::pid_namespace_id();
    match read_optional(record_path) {
        Ok(record) => record_is_foreign_pid_ns_in(record.as_ref(), true, current_ns),
        Err(_) => false,
    }
}

/// Whether a known workspace id under the active RimZ home is stamped with a
/// different host PID namespace than the caller's.
pub(crate) fn workspace_id_is_foreign_pid_ns(workspace_id: &WorkspaceId) -> bool {
    if !cfg!(target_os = "linux") {
        return false;
    }
    match StatePaths::for_workspace(workspace_id.clone()) {
        Ok(paths) => path_is_foreign_pid_ns(&paths.workspace_record),
        Err(_) => false,
    }
}

/// Whether a project root under the active RimZ home is stamped with a
/// different host PID namespace than the caller's.
pub(crate) fn project_root_is_foreign_pid_ns(project_root: &Path) -> bool {
    if !cfg!(target_os = "linux") {
        return false;
    }
    let canonical = std::fs::canonicalize(project_root)
        .unwrap_or_else(|_| crate::utils::path::normalize_path_lexical(project_root));
    match StatePaths::for_project_root_under(&canonical, &crate::disk::paths::rimz_home()) {
        Ok(paths) => path_is_foreign_pid_ns(&paths.workspace_record),
        Err(_) => false,
    }
}

/// Host-maintenance check for a project root under the active RimZ home.
pub(crate) fn project_root_allows_host_maintenance(project_root: &Path) -> bool {
    project_root_allows_host_maintenance_under(project_root, &crate::disk::paths::rimz_home())
}

/// Host-maintenance check for a project root under an explicit RimZ home.
fn project_root_allows_host_maintenance_under(project_root: &Path, home: &Path) -> bool {
    if !cfg!(target_os = "linux") {
        return true;
    }
    let canonical = std::fs::canonicalize(project_root)
        .unwrap_or_else(|_| crate::utils::path::normalize_path_lexical(project_root));
    match StatePaths::for_project_root_under(&canonical, home) {
        Ok(paths) => store_maintenance_allowed(&paths.workspace_record),
        Err(_) => false,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::workspace::WorkspaceResolver;
    use tempfile::tempdir;

    #[test]
    fn legacy_accounts_migrate_to_named_pins_and_never_write_logins() {
        let base = serde_json::json!({
            "workspace_id": "ws_0123456789abcdef01234567",
            "project_root": "/repo", "session_name": "rimz-repo",
            "updated_at": "2024-01-01T00:00:00Z",
            "logins": {"claude": "default", "codex": "work"}
        });
        let record: WorkspaceRecord = serde_json::from_value(base.clone()).unwrap();
        let written = serde_json::to_value(record).unwrap();
        assert_eq!(written["pins"], serde_json::json!({"codex": "work"}));
        assert!(written.get("logins").is_none());

        let mut explicit = base.clone();
        explicit["pins"] = serde_json::json!({"claude": "default"});
        let record: WorkspaceRecord = serde_json::from_value(explicit).unwrap();
        assert_eq!(
            serde_json::to_value(record).unwrap()["pins"],
            serde_json::json!({"claude": "default"})
        );

        for pins in [serde_json::json!({}), serde_json::Value::Null] {
            let mut empty = base.clone();
            empty["logins"] = pins;
            let record: WorkspaceRecord = serde_json::from_value(empty).unwrap();
            let written = serde_json::to_value(record).unwrap();
            assert!(written.get("pins").is_none());
            assert!(written.get("logins").is_none());
        }
        let mut explicit_empty = base;
        explicit_empty["pins"] = serde_json::json!({});
        let record: WorkspaceRecord = serde_json::from_value(explicit_empty).unwrap();
        assert!(serde_json::to_value(record).unwrap().get("pins").is_none());
    }

    #[test]
    fn record_round_trips() {
        let dir = tempdir().unwrap();
        let project = dir.path().join("project");
        std::fs::create_dir_all(&project).unwrap();
        let workspace = WorkspaceResolver::resolve(&project, None).unwrap();
        let paths = StatePaths::under(workspace.workspace_id.clone(), dir.path()).unwrap();
        let mut record = WorkspaceRecord::from_resolved(&workspace);
        record.layout = 1;
        record.rimz_bin = Some(dir.path().join("builds/build/rimz"));
        record.rimz_build = Some("build".to_owned());
        record.pins = RoomLogins::from([(
            crate::ids::AgentKind::new_unchecked("claude"),
            "work".parse().unwrap(),
        )]);

        write(&paths, &record).unwrap();
        let loaded = read(&paths.workspace_record).unwrap();

        assert_eq!(loaded.workspace_id, workspace.workspace_id);
        assert_eq!(loaded.layout, crate::disk::paths::WORKSPACE_LAYOUT);
        assert_eq!(loaded.project_root, workspace.project_root);
        assert_eq!(
            loaded.worktree_root.as_ref(),
            Some(&workspace.worktree_root)
        );
        assert_eq!(loaded.session_name, workspace.session_name);
        assert_eq!(loaded.rimz_bin, record.rimz_bin);
        assert_eq!(loaded.rimz_build, record.rimz_build);
        assert_eq!(loaded.pins, record.pins);
    }

    #[test]
    fn agent_shell_and_terminal_path_round_trip_and_default_absent() {
        let legacy = serde_json::json!({
            "workspace_id": "ws_0123456789abcdef01234567",
            "project_root": "/repo", "session_name": "rimz-repo",
            "updated_at": "2024-01-01T00:00:00Z"
        });
        let mut record: WorkspaceRecord = serde_json::from_value(legacy).unwrap();
        assert_eq!(record.agent_shell, None);
        assert_eq!(record.terminal_path, None);
        let written = serde_json::to_value(&record).unwrap();
        assert!(written.get("agent_shell").is_none());
        assert!(written.get("terminal_path").is_none());
        record.agent_shell = Some(AgentShell {
            name: "bash".into(),
            path: "/usr/bin/bash".into(),
        });
        record.terminal_path = Some("/home/u/.local/bin:/usr/bin".to_owned());
        let written = serde_json::to_value(&record).unwrap();
        assert_eq!(
            written["agent_shell"],
            serde_json::json!({
                "name": "bash", "path": "/usr/bin/bash"
            })
        );
        assert_eq!(written["terminal_path"], "/home/u/.local/bin:/usr/bin");
        assert_eq!(
            serde_json::from_value::<WorkspaceRecord>(written).unwrap(),
            record
        );
    }

    #[test]
    fn remote_control_off_round_trips_and_is_omitted_when_empty() {
        let dir = tempdir().unwrap();
        let project = dir.path().join("project");
        std::fs::create_dir_all(&project).unwrap();
        let workspace = WorkspaceResolver::resolve(&project, None).unwrap();
        let paths = StatePaths::under(workspace.workspace_id.clone(), dir.path()).unwrap();
        let mut record = WorkspaceRecord::from_resolved(&workspace);

        write(&paths, &record).unwrap();
        let written: serde_json::Value =
            serde_json::from_slice(&std::fs::read(&paths.workspace_record).unwrap()).unwrap();
        assert!(written.get("remote_control_off").is_none());
        assert!(
            read(&paths.workspace_record)
                .unwrap()
                .remote_control_off
                .is_empty()
        );

        record.remote_control_off = BTreeSet::from([AgentKind::new_unchecked("claude")]);
        write(&paths, &record).unwrap();
        let written: serde_json::Value =
            serde_json::from_slice(&std::fs::read(&paths.workspace_record).unwrap()).unwrap();
        assert_eq!(written["remote_control_off"], serde_json::json!(["claude"]));
        assert_eq!(
            read(&paths.workspace_record).unwrap().remote_control_off,
            record.remote_control_off
        );
    }

    #[test]
    fn skipped_settings_round_trip_and_default_to_empty() {
        let legacy = serde_json::json!({
            "workspace_id": "ws_0123456789abcdef01234567",
            "project_root": "/repo", "session_name": "rimz-repo",
            "updated_at": "2024-01-01T00:00:00Z"
        });
        let record: WorkspaceRecord = serde_json::from_value(legacy.clone()).unwrap();
        assert!(
            serde_json::to_value(record)
                .unwrap()
                .get("skipped")
                .is_none()
        );
        let skipped =
            serde_json::json!([{ "setting": "agents.shell", "message": "fix the shell" }]);
        let mut value = legacy;
        value["skipped"] = skipped.clone();
        let record: WorkspaceRecord = serde_json::from_value(value).unwrap();
        assert_eq!(serde_json::to_value(record).unwrap()["skipped"], skipped);
    }

    #[test]
    fn legacy_record_without_rimz_bin_parses() {
        let record: WorkspaceRecord = serde_json::from_str(
            r#"{
                "workspace_id": "ws_0123456789abcdef01234567",
                "project_root": "/repo",
                "session_name": "rimz-repo",
                "root_class": "repo",
                "updated_at": "2024-01-01T00:00:00Z"
            }"#,
        )
        .expect("legacy record parses");

        assert_eq!(record.rimz_bin, None);
        assert_eq!(record.layout, 1);
        assert_eq!(record.rimz_build, None);
        assert_eq!(record.worktree_root, None);
        assert!(record.pins.is_empty());
    }

    #[test]
    fn read_optional_separates_an_absent_record_from_a_corrupt_one() {
        let dir = tempdir().unwrap();
        let missing = dir.path().join("workspace.json");
        assert!(read_optional(&missing).unwrap().is_none());

        std::fs::write(&missing, b"{ not json").unwrap();
        assert!(matches!(
            read_optional(&missing),
            Err(WorkspaceRecordErr::Json { .. })
        ));
    }

    #[test]
    fn host_pid_ns_round_trips_and_omits_when_none() {
        let dir = tempdir().unwrap();
        let project = dir.path().join("project");
        std::fs::create_dir_all(&project).unwrap();
        let workspace = WorkspaceResolver::resolve(&project, None).unwrap();
        let paths = StatePaths::under(workspace.workspace_id.clone(), dir.path()).unwrap();

        let mut record = WorkspaceRecord::from_resolved(&workspace);
        write(&paths, &record).unwrap();
        let raw: serde_json::Value =
            serde_json::from_slice(&std::fs::read(&paths.workspace_record).unwrap()).unwrap();
        assert!(raw.get("host_pid_ns").is_none());
        assert_eq!(read(&paths.workspace_record).unwrap().host_pid_ns, None);

        record.host_pid_ns = Some("4026531836".to_owned());
        write(&paths, &record).unwrap();
        let raw: serde_json::Value =
            serde_json::from_slice(&std::fs::read(&paths.workspace_record).unwrap()).unwrap();
        assert_eq!(raw["host_pid_ns"], "4026531836");
        assert_eq!(
            read(&paths.workspace_record)
                .unwrap()
                .host_pid_ns
                .as_deref(),
            Some("4026531836")
        );
    }

    #[test]
    fn record_allows_host_maintenance_matrix() {
        let dir = tempdir().unwrap();
        let project = dir.path().join("project");
        std::fs::create_dir_all(&project).unwrap();
        let workspace = WorkspaceResolver::resolve(&project, None).unwrap();
        let paths = StatePaths::under(workspace.workspace_id.clone(), dir.path()).unwrap();

        let fixture = WorkspaceRecord::from_resolved(&workspace);
        let mut pre_upgrade = fixture.clone();
        pre_upgrade.rimz_bin = Some(PathBuf::from("/usr/bin/rimz"));
        let mut stamped = pre_upgrade.clone();
        stamped.host_pid_ns = Some("4026531836".to_owned());

        // Non-Linux observer always allows maintenance.
        assert!(record_allows_host_maintenance_in(
            Some(&stamped),
            false,
            None
        ));
        assert!(record_allows_host_maintenance_in(
            Some(&pre_upgrade),
            false,
            None
        ));
        // Linux with unreadable `/proc/self/ns/pid` fails closed on stamped and
        // pre-upgrade live rooms, while allowing unowned fixtures.
        assert!(!record_allows_host_maintenance_in(
            Some(&stamped),
            true,
            None
        ));
        assert!(!record_allows_host_maintenance_in(
            Some(&pre_upgrade),
            true,
            None
        ));
        assert!(record_allows_host_maintenance_in(
            Some(&fixture),
            true,
            None
        ));
        assert!(record_allows_host_maintenance_in(None, true, None));
        // Absent record (roomless / test fixture) allows maintenance.
        assert!(record_allows_host_maintenance_in(
            None,
            true,
            Some("4026531836")
        ));
        // Unowned fixture (`rimz_bin: None`, `host_pid_ns: None`) allows maintenance.
        assert!(record_allows_host_maintenance_in(
            Some(&fixture),
            true,
            Some("4026531836")
        ));
        // Matching host namespace allows maintenance.
        assert!(record_allows_host_maintenance_in(
            Some(&stamped),
            true,
            Some("4026531836")
        ));
        // Foreign namespace forbids maintenance.
        assert!(!record_allows_host_maintenance_in(
            Some(&stamped),
            true,
            Some("4026539999")
        ));
        // Pre-upgrade live room (`rimz_bin: Some`, `host_pid_ns: None`) forbids maintenance.
        assert!(!record_allows_host_maintenance_in(
            Some(&pre_upgrade),
            true,
            Some("4026531836")
        ));

        // Foreign-namespace gate refuses only positively foreign stamped rooms.
        assert!(!record_is_foreign_pid_ns_in(Some(&stamped), false, None));
        assert!(!record_is_foreign_pid_ns_in(None, true, Some("4026531836")));
        assert!(!record_is_foreign_pid_ns_in(
            Some(&fixture),
            true,
            Some("4026531836")
        ));
        assert!(!record_is_foreign_pid_ns_in(
            Some(&pre_upgrade),
            true,
            Some("4026531836")
        ));
        assert!(!record_is_foreign_pid_ns_in(Some(&pre_upgrade), true, None));
        assert!(!record_is_foreign_pid_ns_in(
            Some(&stamped),
            true,
            Some("4026531836")
        ));
        assert!(record_is_foreign_pid_ns_in(
            Some(&stamped),
            true,
            Some("4026539999")
        ));
        assert!(record_is_foreign_pid_ns_in(Some(&stamped), true, None));

        // Corrupt `workspace.json` fails safe on Linux.
        if crate::proc::pid_namespace_id().is_some() {
            std::fs::create_dir_all(paths.workspace_record.parent().unwrap()).unwrap();
            std::fs::write(&paths.workspace_record, b"{ corrupt").unwrap();
            assert!(!store_maintenance_allowed(&paths.workspace_record));
            assert!(!project_root_allows_host_maintenance_under(
                &project,
                dir.path()
            ));
        }
    }
}
