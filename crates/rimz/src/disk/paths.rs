//! Disk, runtime, and shared-cache path resolution.
//!
//! Everything that outlives a boot lives under one home, [`rimz_home`]
//! (`$RIMZ_HOME`, else `~/.rimz`): config files at the top, the agent library
//! (`agents/ subagents/ teams/ traits/ skills/`, relocated by
//! `$RIMZ_AGENTS_HOME`), trust grants under `trust/`, workspace state under
//! `ws/<name>/`, provider homes and shared spending history under `accounts/`,
//! and the machine-wide `logs/`, `loops/`, `launch-history/`, `web/`, `builds/`,
//! and `cache/` dirs (provider caches under `cache/providers/`). Runtime paths stay on
//! tmpfs under `$XDG_RUNTIME_DIR/rimz/ws/<name>/`, falling back to
//! `/tmp/rimz-<uid>/rimz/ws/<name>/` at mode `0700` per
//! `docs/internals/store.md`; shared election locks live under
//! `$XDG_RUNTIME_DIR/rimz/shared/`.
//!
//! Library unit tests instead read roots from `RIMZ_UNIT_TEST_*` keys, falling
//! back to per-process temp roots; their agent library uses the test home.
//!
//! A workspace dir name is a [`WorkspaceDirName`], `<basename>-<hex>`, never
//! the [`WorkspaceId`] itself. Resolving an id scans `ws/` for names whose hex
//! prefixes the id and lets each candidate's `workspace.json` decide; a site
//! holding a project root mints a new name when none exists, and a site holding
//! only an id falls back to `ws-<24hex>`. No constructor creates anything.

use std::collections::BTreeMap;
use std::env;
use std::fs;
use std::io;
use std::path::{Path, PathBuf};

use sha2::{Digest, Sha256};

use crate::ids::{
    MuxName, PaneId, SidebarInstanceId, WORKSPACE_DIR_HEX_MIN, WorkspaceDirName, WorkspaceId,
};
use crate::sock::SockBudget;

const EVENTS_LOG_FILE: &str = "events.log.jsonl";
pub(crate) const PRICING_CACHE_VERSION: i64 = 1;
/// The per-agent directory of a launch or reader without a handle; `_` never
/// occurs in a handle, so it cannot collide.
const UNNAMED_DIR: &str = "_unnamed";
const ACCOUNT_BUDGET_LEDGER_PREFIX: &str = "budget.account.";

#[derive(Debug, thiserror::Error)]
pub enum PathErr {
    #[error(
        "workspace {path} uses layout {layout}; this binary requires layout 2; run `rimz start` or `rimz reset` in its project to replace it with a fresh room"
    )]
    Layout { path: PathBuf, layout: u32 },
    #[error("io error preparing {path}: {source}")]
    Io {
        path: PathBuf,
        #[source]
        source: io::Error,
    },
    #[error(transparent)]
    SocketBudgetExceeded(#[from] crate::sock::SocketPathTooLong),
    #[error("workspace {id} matches several dirs under {dir}: {candidates:?}")]
    AmbiguousWorkspaceDir {
        id: WorkspaceId,
        dir: PathBuf,
        candidates: Vec<String>,
    },
    #[error("runtime path {path} is not a directory")]
    RuntimePathNotDirectory { path: PathBuf },
    #[cfg(unix)]
    #[error(
        "runtime directory {path} is a symbolic link; set XDG_RUNTIME_DIR to a real private directory"
    )]
    RuntimeDirSymlink { path: PathBuf },
    #[cfg(unix)]
    #[error(
        "runtime directory {path} is owned by uid {owner}, not uid {current}; set XDG_RUNTIME_DIR to a private directory you own"
    )]
    RuntimeDirWrongOwner {
        path: PathBuf,
        owner: u32,
        current: u32,
    },
    #[cfg(unix)]
    #[error("runtime directory {path} is mode {mode:o}; expected no group or other permissions")]
    RuntimeDirInsecure { path: PathBuf, mode: u32 },
}

impl PathErr {
    fn io(path: &Path) -> impl FnOnce(io::Error) -> Self + '_ {
        move |source| Self::Io {
            path: path.to_path_buf(),
            source,
        }
    }
}

type Result<T> = std::result::Result<T, PathErr>;

pub(crate) const WORKSPACE_LAYOUT: u32 = 2;

pub(crate) const fn legacy_layout() -> u32 {
    1
}

pub(crate) fn require_layout(path: &Path, layout: u32) -> Result<()> {
    if layout != WORKSPACE_LAYOUT {
        return Err(PathErr::Layout {
            path: path.to_path_buf(),
            layout,
        });
    }
    Ok(())
}

/// Check an existing room before reading or mutating its class directories; return whether its
/// identity record exists.
pub(crate) fn check_workspace_layout(root: &Path) -> Result<bool> {
    #[derive(serde::Deserialize)]
    struct Layout {
        #[serde(default = "legacy_layout")]
        layout: u32,
    }
    let path = root.join("workspace.json");
    match fs::read(&path) {
        Ok(bytes) => {
            let record: Layout = serde_json::from_slice(&bytes).map_err(|source| {
                PathErr::io(&path)(io::Error::new(io::ErrorKind::InvalidData, source))
            })?;
            require_layout(&path, record.layout)?;
            Ok(true)
        }
        Err(err) if err.kind() == io::ErrorKind::NotFound => Ok(false),
        Err(source) => Err(PathErr::io(&path)(source)),
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Class {
    Log,
    Records,
    Audit,
    Cache,
    Owned,
    Tmp,
    Shared,
    TeamNotes,
    Out,
    Sock,
    Live,
    Lanes,
    Snapshots,
    Locks,
}

impl Class {
    pub(crate) const STATE: [Self; 10] = [
        Self::Log,
        Self::Records,
        Self::Audit,
        Self::Cache,
        Self::Owned,
        Self::Tmp,
        Self::Shared,
        Self::TeamNotes,
        Self::Out,
        Self::Locks,
    ];
    pub(crate) const RUNTIME: [Self; 4] = [Self::Sock, Self::Live, Self::Lanes, Self::Snapshots];

    pub const fn dir_name(self) -> &'static str {
        match self {
            Self::Log => "log",
            Self::Records => "records",
            Self::Audit => "audit",
            Self::Cache => "cache",
            Self::Owned => "owned",
            Self::Tmp => "tmp",
            Self::Shared => "shared",
            Self::TeamNotes => "team-notes",
            Self::Out => "out",
            Self::Sock => "sock",
            Self::Live => "live",
            Self::Lanes => "lanes",
            Self::Snapshots => "snapshots",
            Self::Locks => "locks",
        }
    }

    pub(crate) fn path_under(self, root: &Path) -> PathBuf {
        root.join(self.dir_name())
    }
}

#[derive(Clone, Debug)]
pub struct HistoryPaths {
    pub events_log: PathBuf,
    pub events_archive_dir: PathBuf,
    pub last_death_marker: PathBuf,
}

#[derive(Clone, Debug)]
pub struct StatePaths {
    home: PathBuf,
    empty_root: PathBuf,
    checkpoint_dir: Option<PathBuf>,
    pub workspace_id: WorkspaceId,
    pub dir_name: WorkspaceDirName,
    pub root: PathBuf,
    pub tmp_dir: PathBuf,
    pub agents_dir: PathBuf,
    /// The room tier every agent reads and writes: `<state>/shared`.
    pub room_shared_dir: PathBuf,
    pub team_notes_dir: PathBuf,
    /// RimZ-written results, one `<reader>/` directory per agent they report to.
    pub out_dir: PathBuf,
    pub skills_dir: PathBuf,
    pub ssh_config_copies_dir: PathBuf,
    pub events_log: PathBuf,
    pub hook_ingress_log: PathBuf,
    pub hook_ingress_lock: PathBuf,
    pub hook_drain_cursor: PathBuf,
    pub events_archive_dir: PathBuf,
    pub agents_carryover: PathBuf,
    pub(crate) log_generation: PathBuf,
    pub messages_dir: PathBuf,
    pub message_history_dir: PathBuf,
    pub fleet_budget_record: PathBuf,
    pub transcript_dir: PathBuf,
    pub runs_dir: PathBuf,
    /// The call records of `store::call`, one per launch.
    pub calls_dir: PathBuf,
    /// The terminal run-record files a listing has seen, each under its file stamp.
    pub(crate) terminal_runs_cache: PathBuf,
    pub cache_dir: PathBuf,
    /// Runtime lock reference for writers whose durable API takes only state paths.
    pub workspace_lock: PathBuf,
    pub(crate) publish_lock: PathBuf,
    pub workspace_record: PathBuf,
    pub room_bin: PathBuf,
    /// The room's `BROWSER` helper, beside `room_bin` so a reset that clears the
    /// runtime classes leaves every pane's `BROWSER` naming a file.
    pub browser_helper: PathBuf,
    pub(crate) boot_marker: PathBuf,
    pub live_roster: PathBuf,
    pub pending_recovery: PathBuf,
    pub idle_stop_requests: PathBuf,
    pub auto_approve_claims: PathBuf,
    pub raised: PathBuf,
    pub hibernation: PathBuf,
    pub last_death_marker: PathBuf,
    pub doctor_watermark: PathBuf,
    pub auto_gc_stamp: PathBuf,
    pub crashes_dir: PathBuf,
}

#[derive(Clone, Debug)]
pub struct WorkflowPaths {
    pub home: PathBuf,
    pub record: PathBuf,
}

impl WorkflowPaths {
    fn at(home: PathBuf) -> Self {
        Self {
            record: home.join("record.json"),
            home,
        }
    }
}

/// The home of one run of a workflow script, `owned/workflow-runs/<id>/`.
#[derive(Clone, Debug)]
pub struct WorkflowRunPaths {
    pub home: PathBuf,
    pub record: PathBuf,
    pub journal: PathBuf,
}

impl WorkflowRunPaths {
    /// The answer log of one generation.
    pub fn answers(&self, generation: u32) -> PathBuf {
        self.home.join(format!("answers.{generation}.jsonl"))
    }

    /// The display call log of one generation (closed `workflow` calls, never read by replay).
    pub fn calls(&self, generation: u32) -> PathBuf {
        self.home.join(format!("calls.{generation}.jsonl"))
    }

    /// The sealed copies of one generation, one directory per script.
    pub fn files(&self, generation: u32) -> PathBuf {
        self.home.join("files").join(generation.to_string())
    }

    /// The directory a command step runs with.
    pub fn step(&self, number: u64) -> PathBuf {
        self.home.join("steps").join(number.to_string())
    }

    /// The run-scoped directory step commands share across steps, nested calls, and resume.
    pub fn shared(&self) -> PathBuf {
        self.home.join("shared")
    }

    /// The results too large for a line of the answer log.
    pub fn results(&self) -> PathBuf {
        self.home.join("results")
    }
}

pub fn workflows_dir_under(home: &Path) -> PathBuf {
    home.join("workflows")
}

pub fn workflow_spec_file(dir: &Path) -> PathBuf {
    dir.join("workflow.toml")
}

/// Every room under `home` whose workspace record names its id.
pub fn recorded_rooms_under(home: &Path) -> Result<Vec<StatePaths>> {
    let ws = workspaces_dir_under(home);
    Ok(workspace_dir_names(&ws)?
        .filter_map(|name| {
            let root = ws.join(name.as_str());
            let id = recorded_workspace_id(&root).and_then(|id| WorkspaceId::parse(&id).ok())?;
            Some(StatePaths::under_named(id, name, home))
        })
        .collect())
}

impl StatePaths {
    /// This room's bound runtime checkpoint directory, when one is available.
    pub fn snapshots_dir(&self) -> Option<PathBuf> {
        self.checkpoint_dir.clone()
    }

    /// The published view in the bound runtime domain.
    pub fn latest_snapshot(&self) -> Option<PathBuf> {
        self.checkpoint_dir
            .as_ref()
            .map(|dir| dir.join("latest.json"))
    }

    /// The fold base in the bound runtime domain.
    pub fn rollup_cache(&self) -> Option<PathBuf> {
        self.checkpoint_dir
            .as_ref()
            .map(|dir| dir.join("rollup.json"))
    }

    pub(crate) fn legacy_snapshots_dir(&self) -> PathBuf {
        self.cache_dir.join("snapshots")
    }

    pub(crate) fn checkpoint_publish_stamp(&self) -> Option<PathBuf> {
        self.checkpoint_dir
            .as_ref()
            .map(|dir| dir.join("publish.stamp"))
    }

    pub(crate) fn bind_runtime_checkpoint(&mut self, runtime: &RuntimePaths) {
        self.checkpoint_dir = Some(Class::Snapshots.path_under(&runtime.root));
    }

    pub(crate) fn home(&self) -> &Path {
        &self.home
    }

    /// [`notes_dir`] under this home.
    pub(crate) fn notes_store(&self) -> PathBuf {
        notes_dir_under(&self.home)
    }

    pub fn notes_run(&self, class: Class, relative: &Path) -> PathBuf {
        class.path_under(&self.root).join(relative)
    }

    /// The machine-wide parent used for empty-dir folder trust.
    pub fn empty_dir_root(&self) -> PathBuf {
        self.empty_root.clone()
    }
    /// This room's persistent empty agent directories, outside its temp units.
    pub fn empty_room_dir(&self) -> PathBuf {
        self.empty_root.join(self.dir_name.as_str())
    }
    /// The directory named by a validated candidate handle, which may differ from the final handle.
    pub fn empty_agent_dir(&self, handle: &str) -> PathBuf {
        self.empty_room_dir().join(handle)
    }

    /// A run's home in the live directory, where every run is created and runs.
    pub fn workflow(&self, id: &crate::ids::WorkflowRunId) -> WorkflowPaths {
        WorkflowPaths::at(self.live_workflows_dir().join(id.as_str()))
    }

    /// A run's home in the finished directory, which a home enters once, by a move from the
    /// live directory, and never leaves but to GC.
    pub fn finished_workflow(&self, id: &crate::ids::WorkflowRunId) -> WorkflowPaths {
        WorkflowPaths::at(self.finished_workflows_dir().join(id.as_str()))
    }

    /// The home of a run of a workflow script, beside the legacy run roots and never under them.
    pub fn workflow_run(&self, id: &crate::ids::WorkflowRunId) -> WorkflowRunPaths {
        let home = self.workflow_runs_dir().join(id.as_str());
        WorkflowRunPaths {
            record: home.join("record.json"),
            journal: home.join("journal.jsonl"),
            home,
        }
    }

    /// The directory that holds every script run's home.
    pub fn workflow_runs_dir(&self) -> PathBuf {
        Class::Owned.path_under(&self.root).join("workflow-runs")
    }

    fn live_workflows_dir(&self) -> PathBuf {
        Class::Owned.path_under(&self.root).join("workflows")
    }

    fn finished_workflows_dir(&self) -> PathBuf {
        Class::Owned
            .path_under(&self.root)
            .join("finished-workflows")
    }

    /// Every run home in the live directory.
    pub fn workflow_runs(&self) -> Result<Vec<WorkflowPaths>> {
        self.workflow_homes(&self.live_workflows_dir(), Self::workflow)
    }

    /// Every run home in the finished directory.
    pub fn finished_workflow_runs(&self) -> Result<Vec<WorkflowPaths>> {
        self.workflow_homes(&self.finished_workflows_dir(), Self::finished_workflow)
    }

    fn workflow_homes(
        &self,
        dir: &Path,
        at: fn(&Self, &crate::ids::WorkflowRunId) -> WorkflowPaths,
    ) -> Result<Vec<WorkflowPaths>> {
        let entries = match fs::read_dir(dir) {
            Ok(entries) => entries,
            Err(err) if err.kind() == io::ErrorKind::NotFound => return Ok(Vec::new()),
            Err(err) => return Err(PathErr::io(dir)(err)),
        };
        let mut paths = Vec::new();
        for entry in entries {
            let entry = entry.map_err(PathErr::io(dir))?;
            if !entry
                .file_type()
                .map_err(PathErr::io(&entry.path()))?
                .is_dir()
            {
                continue;
            }
            if let Some(id) = entry
                .file_name()
                .to_str()
                .and_then(|name| crate::ids::WorkflowRunId::parse(name).ok())
            {
                paths.push(at(self, &id));
            }
        }
        paths.sort_by(|a, b| a.home.cmp(&b.home));
        Ok(paths)
    }

    /// Paths for the workspace born at `project_root`: its existing dir, else
    /// a freshly minted `<basename>-<hex>` name. Creates nothing.
    pub fn for_project_root(project_root: &Path) -> Result<Self> {
        let mut paths = Self::for_project_root_under(project_root, &rimz_home())?;
        let runtime = RuntimePaths::for_state_under(&paths, &runtime_home());
        paths.bind_runtime_checkpoint(&runtime);
        Ok(paths)
    }

    /// [`Self::for_project_root`] under an explicit home.
    pub fn for_project_root_under(project_root: &Path, home: &Path) -> Result<Self> {
        let workspace_id = WorkspaceId::from_project_root(project_root);
        let dir_name =
            workspace_dir_name_for_root(&workspaces_dir_under(home), &workspace_id, project_root)?;
        Ok(Self::under_named(workspace_id, dir_name, home))
    }

    /// Paths for a workspace known only by id: the dir its record names, else the
    /// `ws-<24hex>` fallback name. Creates nothing. Use only once the workspace
    /// record exists: before birth this names the fallback while
    /// [`Self::for_project_root`] names the room's own dir, and a write under
    /// each leaves two dirs for one workspace.
    pub fn for_workspace(workspace_id: WorkspaceId) -> Result<Self> {
        let mut paths = Self::under(workspace_id, &rimz_home())?;
        let runtime = RuntimePaths::for_state_under(&paths, &runtime_home());
        paths.bind_runtime_checkpoint(&runtime);
        Ok(paths)
    }

    /// [`Self::for_workspace`] under an explicit home, for tests that should not
    /// mutate process env.
    pub fn under(workspace_id: WorkspaceId, home: &Path) -> Result<Self> {
        let dir_name = workspace_dir_name(&workspaces_dir_under(home), &workspace_id)?;
        Ok(Self::under_named(workspace_id, dir_name, home))
    }

    /// Paths for `workspace_id` in the dir `dir_name` under `home`.
    pub fn under_named(workspace_id: WorkspaceId, dir_name: WorkspaceDirName, home: &Path) -> Self {
        let root = workspaces_dir_under(home).join(dir_name.as_str());
        let cache_dir = Class::Cache.path_under(&root);
        let records_dir = Class::Records.path_under(&root);
        let audit_dir = Class::Audit.path_under(&root);
        let history = Self::history_paths(&root);
        let owned_dir = Class::Owned.path_under(&root);
        let messages_dir = records_dir.join("messages");
        let transcript_dir = audit_dir.join("transcript");
        let runs_dir = owned_dir.join("runs");
        let tmp_dir = root.join(Class::Tmp.dir_name());
        Self {
            home: home.to_owned(),
            empty_root: empty_dir_root_under(home),
            checkpoint_dir: None,
            workspace_id,
            dir_name,
            agents_dir: owned_dir.join("agents"),
            room_shared_dir: Class::Shared.path_under(&root),
            team_notes_dir: Class::TeamNotes.path_under(&root),
            out_dir: Class::Out.path_under(&root),
            skills_dir: cache_dir.join("skills"),
            ssh_config_copies_dir: cache_dir.join("ssh-config"),
            tmp_dir,
            events_log: history.events_log,
            hook_ingress_log: Class::Log.path_under(&root).join("hook-ingress.log.jsonl"),
            hook_ingress_lock: Class::Locks.path_under(&root).join("hook-ingress.lock"),
            hook_drain_cursor: records_dir.join("hook-drain.json"),
            events_archive_dir: history.events_archive_dir,
            agents_carryover: records_dir.join("agents-carryover.json"),
            log_generation: records_dir.join("log-generation.json"),
            messages_dir,
            message_history_dir: audit_dir.join("messages"),
            fleet_budget_record: records_dir.join("budget.fleet.json"),
            transcript_dir,
            calls_dir: owned_dir.join("calls"),
            runs_dir,
            workspace_lock: Class::Locks.path_under(&root).join("workspace.lock"),
            publish_lock: Class::Locks.path_under(&root).join("publish.lock"),
            workspace_record: root.join("workspace.json"),
            room_bin: root.join("rimz"),
            browser_helper: root.join("rimz-browser"),
            boot_marker: records_dir.join("boot.json"),
            live_roster: records_dir.join("live-roster.json"),
            pending_recovery: records_dir.join("pending-recovery.json"),
            idle_stop_requests: records_dir.join("idle-stop.json"),
            auto_approve_claims: records_dir.join("auto-approve.json"),
            raised: records_dir.join("raised.json"),
            hibernation: records_dir.join("hibernation.json"),
            last_death_marker: history.last_death_marker,
            doctor_watermark: cache_dir.join("doctor-cleared.json"),
            auto_gc_stamp: cache_dir.join("auto-gc.json"),
            terminal_runs_cache: cache_dir.join("terminal-runs.json"),
            crashes_dir: audit_dir.join("crashes"),
            cache_dir,
            root,
        }
    }

    /// Read-only scanner paths, without adopting or creating a room.
    pub fn history_paths(root: &Path) -> HistoryPaths {
        HistoryPaths {
            events_log: Class::Log.path_under(root).join(EVENTS_LOG_FILE),
            events_archive_dir: Class::Log.path_under(root).join("archive"),
            last_death_marker: Class::Records.path_under(root).join("last-death.json"),
        }
    }

    pub(crate) fn lock_path(&self, name: &str) -> PathBuf {
        Class::Locks.path_under(&self.root).join(name)
    }

    pub(crate) fn lsp_usage_paths(&self) -> (PathBuf, PathBuf) {
        (
            Class::Records
                .path_under(&self.root)
                .join("lsp-usage.jsonl"),
            self.lock_path("lsp-usage.lock"),
        )
    }

    /// The named-channel record no code reads or writes any more; `rimz gc`
    /// removes one an older build left.
    pub(crate) fn retired_channels_record(&self) -> PathBuf {
        Class::Records.path_under(&self.root).join("channels.json")
    }

    /// Where a session's room host writes its stderr, startup failures
    /// included.
    pub(crate) fn sidebar_host_log(&self, mux: MuxName, session_name: &str) -> PathBuf {
        Class::Log.path_under(&self.root).join(format!(
            "sidebar-host.{}.log",
            sidebar_host_key(mux, session_name)
        ))
    }

    /// The workspace hook drainer's diagnostic log.
    pub fn hook_drainer_log(&self) -> PathBuf {
        Class::Log.path_under(&self.root).join("hook-drainer.log")
    }

    /// Where every watched wait's watcher process writes its own stderr, so
    /// none of it reaches the wait's output file.
    pub fn wait_watch_log(&self) -> PathBuf {
        Class::Log.path_under(&self.root).join("wait-watch.log")
    }

    /// The lock every trimmer of the capped daemon log `live` takes.
    pub(super) fn log_trim_lock(&self, live: &Path) -> PathBuf {
        let name = live
            .file_name()
            .and_then(|name| name.to_str())
            .unwrap_or("log");
        self.lock_path(&format!("{name}.trim.lock"))
    }

    pub fn ensure_dirs(&self) -> Result<()> {
        mkdir_p(&self.runs_dir)?;
        mkdir_p(&self.cache_dir)?;
        Ok(())
    }

    /// The queued-message file, for fold-free receipt change detection.
    pub fn message_queue_file(&self) -> PathBuf {
        self.messages_dir.join("messages.jsonl")
    }

    /// The temp unit an agent and every subagent it launches share:
    /// `tmp/<owner>/`, or `tmp/_unnamed/` for a launch without a handle.
    /// Handles are path-safe (`petname::valid_agent_name`) and never start with `_`.
    pub fn temp_unit_dir(&self, owner: Option<&str>) -> PathBuf {
        self.tmp_dir.join(owner.unwrap_or(UNNAMED_DIR))
    }

    /// The launch's private same-PID exec handoff file.
    pub fn park_state_file(
        &self,
        owner: Option<&str>,
        launch_id: Option<&crate::ids::AgentSessionId>,
        wrapper_pid: u32,
    ) -> PathBuf {
        let launch = launch_id.map_or_else(
            || "unnamed".to_owned(),
            |id| hex::encode(Sha256::digest(id.as_str().as_bytes())),
        );
        self.temp_unit_dir(owner)
            .join(format!("park.{launch}.{wrapper_pid}.json"))
    }

    /// Every temp unit directory the room has on disk, including the units an
    /// interrupted reset left under the detached sibling of `tmp/`.
    pub(crate) fn temp_unit_dirs(&self) -> Vec<PathBuf> {
        [self.tmp_dir.clone(), reset_detached(&self.tmp_dir)]
            .iter()
            .filter_map(|parent| fs::read_dir(parent).ok())
            .flat_map(|entries| entries.flatten())
            .filter(|entry| entry.file_type().is_ok_and(|kind| kind.is_dir()))
            .map(|entry| entry.path())
            .collect()
    }

    /// Where RimZ writes the results it reports to `reader`: `out/<reader>/`,
    /// or `out/_unnamed/` for a reader without a handle.
    pub fn out_reader_dir(&self, reader: Option<&str>) -> PathBuf {
        self.out_dir.join(reader.unwrap_or(UNNAMED_DIR))
    }

    /// Remove the temp unit and results an earlier holder of `handle` left,
    /// before the handle goes to a new agent.
    pub(crate) fn release_handle_dirs(&self, handle: &str) -> Result<()> {
        remove_tree(&self.temp_unit_dir(Some(handle)))?;
        remove_tree(&self.out_reader_dir(Some(handle)))
    }

    /// Resolve classed files for readers that scan room roots without opening a store.
    pub(crate) fn class_path(root: &Path, class: Class, name: impl AsRef<Path>) -> PathBuf {
        class.path_under(root).join(name)
    }

    pub fn audit_path(&self, name: impl AsRef<Path>) -> PathBuf {
        Self::class_path(&self.root, Class::Audit, name)
    }

    /// Create `owner`'s temp unit and the room's shared dir, both private to their user.
    pub fn ensure_temp_unit(&self, owner: Option<&str>) -> Result<PathBuf> {
        let unit = self.temp_unit_dir(owner);
        ensure_private_runtime_dir(&unit)?;
        ensure_private_runtime_dir(&self.room_shared_dir)?;
        Ok(unit)
    }

    /// Create the temp unit of one remote upload, `tmp/_upload-<id>/`, private
    /// to its user. `id` is path-safe; the `_` keeps it apart from handles, so
    /// GC lists it as an unowned unit.
    pub fn ensure_upload_unit(&self, id: &str) -> Result<PathBuf> {
        let unit = self.tmp_dir.join(format!("_upload-{id}"));
        ensure_private_runtime_dir(&unit)?;
        Ok(unit)
    }

    /// Remove the entire room state tree, including incompatible history.
    pub(crate) fn remove_root(&self) -> Result<()> {
        remove_tree(&self.root)
    }
}

/// The workspace dir name `workspace_id` resolves to in `ws_dir`, or the
/// `ws-<24hex>` fallback when it has none.
fn workspace_dir_name(ws_dir: &Path, workspace_id: &WorkspaceId) -> Result<WorkspaceDirName> {
    let names: Vec<WorkspaceDirName> = workspace_dir_names(ws_dir)?.collect();
    Ok(find_workspace_dir(ws_dir, &names, workspace_id, |_| false)?
        .unwrap_or_else(|| WorkspaceDirName::fallback(workspace_id)))
}

/// Bound new slugs for both RimZ's runtime socket dir and Zellij's socket path.
const WORKSPACE_DIR_SLUG_MAX: usize = 20;

/// The existing dir for `workspace_id` in `ws_dir`, else a minted
/// `<basename>-<hex>` whose hex no dir in `ws_dir` already carries.
fn workspace_dir_name_for_root(
    ws_dir: &Path,
    workspace_id: &WorkspaceId,
    project_root: &Path,
) -> Result<WorkspaceDirName> {
    let slug = WorkspaceDirName::basename_slug(project_root, WORKSPACE_DIR_SLUG_MAX);
    let fallback = WorkspaceDirName::fallback(workspace_id);
    // An unrecorded dir is this root's only when its name says so: another
    // project whose id shares the hex prefix must mint its own dir.
    let owns_unrecorded = |name: &WorkspaceDirName| {
        *name == fallback || name.as_str() == format!("{slug}-{}", name.hex())
    };
    // One listing serves lookup and mint, so a concurrent first mint of the
    // same root is either seen and adopted or unseen and minted identically.
    let taken: Vec<WorkspaceDirName> = workspace_dir_names(ws_dir)?.collect();
    if let Some(found) = find_workspace_dir(ws_dir, &taken, workspace_id, owns_unrecorded)? {
        return Ok(found);
    }
    let hex_len = (WORKSPACE_DIR_HEX_MIN..workspace_id.hex().len())
        .step_by(2)
        .find(|&len| {
            let hex = &workspace_id.hex()[..len];
            !taken.iter().any(|name| name.hex() == hex)
        })
        .unwrap_or(workspace_id.hex().len());
    Ok(WorkspaceDirName::mint(&slug, workspace_id, hex_len))
}

/// Every parseable workspace dir name in `ws_dir`; a missing dir has none.
fn workspace_dir_names(ws_dir: &Path) -> Result<impl Iterator<Item = WorkspaceDirName>> {
    let entries = match fs::read_dir(ws_dir) {
        Ok(entries) => Some(entries),
        Err(err) if err.kind() == io::ErrorKind::NotFound => None,
        Err(source) => return Err(PathErr::io(ws_dir)(source)),
    };
    Ok(entries
        .into_iter()
        .flatten()
        .filter_map(std::result::Result::ok)
        .filter_map(|entry| entry.file_name().to_str().and_then(WorkspaceDirName::parse)))
}

/// Locate `workspace_id`'s dir among `names` listed from `ws_dir` by hex prefix. A candidate whose
/// `workspace.json` names the id wins; one naming another id is skipped; a
/// candidate without a readable record (half-born or unroomed) is
/// accepted only when `may_own_unrecorded` admits it and it is the sole such
/// candidate.
fn find_workspace_dir(
    ws_dir: &Path,
    names: &[WorkspaceDirName],
    workspace_id: &WorkspaceId,
    may_own_unrecorded: impl Fn(&WorkspaceDirName) -> bool,
) -> Result<Option<WorkspaceDirName>> {
    let mut unrecorded = Vec::new();
    for name in names
        .iter()
        .filter(|name| name.may_name(workspace_id))
        .cloned()
    {
        match recorded_workspace_id(&ws_dir.join(name.as_str())) {
            Some(recorded) if recorded == workspace_id.as_str() => {
                return Ok(Some(name));
            }
            Some(_) => {}
            None if may_own_unrecorded(&name) => unrecorded.push(name),
            None => {}
        }
    }
    if unrecorded.len() > 1 {
        return Err(PathErr::AmbiguousWorkspaceDir {
            id: workspace_id.clone(),
            dir: ws_dir.to_path_buf(),
            candidates: unrecorded.iter().map(|name| name.to_string()).collect(),
        });
    }
    Ok(unrecorded.pop())
}

/// The id a workspace dir's `workspace.json` names. `disk` sits below
/// `workspace`, so this reads the one field it needs instead of the record type.
fn recorded_workspace_id(dir: &Path) -> Option<String> {
    #[derive(serde::Deserialize)]
    struct Recorded {
        workspace_id: String,
    }
    let bytes = read_workspace_record_bytes(&dir.join("workspace.json")).ok()?;
    serde_json::from_slice::<Recorded>(&bytes)
        .ok()
        .map(|recorded| recorded.workspace_id)
}

pub(crate) fn read_workspace_record_bytes(path: &Path) -> io::Result<std::sync::Arc<Vec<u8>>> {
    use super::parse_cache::{ParseCache, StampedPath};
    thread_local! {
        static BYTES: ParseCache<Vec<u8>> = const { ParseCache::new() };
    }
    // Records are replaced atomically; the full stamp distinguishes replacements.
    let stamped = StampedPath::of(path);
    BYTES.with(|cache| {
        if let Some(bytes) = cache.get_stamped(&stamped) {
            return Ok(bytes);
        }
        let bytes = std::sync::Arc::new(fs::read(path)?);
        cache.store_stamped(&stamped, bytes.clone());
        Ok(bytes)
    })
}

/// Workspace state dirs, `<home>/ws`.
pub fn workspaces_dir() -> PathBuf {
    workspaces_dir_under(&rimz_home())
}

pub fn workspaces_dir_under(home: &Path) -> PathBuf {
    home.join("ws")
}

/// Staged `rimz reload` builds, `<home>/builds`.
pub(crate) fn builds_dir_under(home: &Path) -> PathBuf {
    home.join("builds")
}

/// Account-shared durable spending and quota ledgers, independent of any home's cursors.
#[derive(Clone, Debug)]
pub struct SpendingHistoryPaths {
    pub(crate) history_root: PathBuf,
}

impl SpendingHistoryPaths {
    pub fn under(accounts: &Path) -> Self {
        Self {
            history_root: accounts.join(".history"),
        }
    }

    pub fn roles_dir(&self) -> PathBuf {
        self.history_root.join("session-roles")
    }

    pub fn effort_dir(&self) -> PathBuf {
        self.history_root.join("session-effort")
    }

    pub fn spend_dir(&self) -> PathBuf {
        self.history_root.join("spend")
    }

    pub fn quota_dir(&self) -> PathBuf {
        self.history_root.join("quota")
    }

    pub fn roles(&self, year: i16) -> PathBuf {
        self.roles_dir().join(format!("{year:04}.jsonl"))
    }

    pub fn effort(&self, date: jiff::civil::Date) -> PathBuf {
        self.effort_dir().join(format!("{date}.jsonl"))
    }

    pub fn spend(&self, year: i16) -> PathBuf {
        self.spend_dir().join(format!("{year:04}.jsonl"))
    }

    pub fn quota(&self, date: jiff::civil::Date) -> PathBuf {
        self.quota_dir().join(format!("{date}.jsonl"))
    }

    pub fn format(&self) -> PathBuf {
        self.history_root.join("format")
    }

    pub fn maintain_lock(&self) -> PathBuf {
        self.history_root.join("maintain.lock")
    }

    pub fn tagged_segment(path: &Path, tag: &str) -> PathBuf {
        path.with_file_name(format!(
            "{}.{tag}.jsonl",
            path.file_stem().unwrap_or_default().to_string_lossy()
        ))
    }
}

#[derive(Clone, Debug)]
pub struct RuntimePaths {
    pub workspace_id: WorkspaceId,
    pub dir_name: WorkspaceDirName,
    /// `$XDG_RUNTIME_DIR` or its fallback; hardened, never RimZ-owned.
    runtime_root: PathBuf,
    /// `<runtime_root>/rimz`.
    rimz_root: PathBuf,
    pub root: PathBuf,
    /// User-scoped election locks. Data caches use [`Self::persistent_shared_root`].
    pub shared_root: PathBuf,
    /// User-scoped provider caches. Production constructors root this under
    /// [`providers_cache_dir`], while [`Self::under`] roots it under the
    /// supplied runtime root for test isolation and byte-identical
    /// cross-workspace cache paths.
    pub persistent_shared_root: PathBuf,
    pub spending_history: SpendingHistoryPaths,
    pub(crate) spending_legacy_home: PathBuf,
    pub sock_dir: PathBuf,
    pub live_dir: PathBuf,
    pub lanes_dir: PathBuf,
    /// Room flocks share the state root, independent of the runtime domain.
    pub locks_dir: PathBuf,
    pub heartbeat_dir: PathBuf,
    /// Per-renderer read receipts for unread sidebar rows. Disposable runtime
    /// sidecars merged by every renderer so focusing a pane in one tab clears it
    /// everywhere in the workspace.
    pub read_marks_dir: PathBuf,
    /// Holds one latest-wins agent-context sidecar per session. Written by CLI
    /// producer paths (statusline, hook/local transcript refresh, detached
    /// helpers, snapshot producer backstops) and folded by snapshot reads.
    pub agent_context_dir: PathBuf,
    /// Holds one latest-wins subagent-context sidecar per child (Claude's
    /// `subagentStatusLine` enrichment: description, token count, start time).
    /// Written by CLI producers, read by the snapshot CLI — never the sidebar.
    /// Kept apart from `agent_context/` so each reader deserializes only its own
    /// record shape.
    pub(crate) subagent_context_dir: PathBuf,
    /// Holds one check-in per session from a provider mod RimZ installs (the
    /// Claude mod): its version and the provider's. Written by `rimz mod feed`,
    /// read by `rimz doctor`.
    pub(crate) mod_checkin_dir: PathBuf,
    /// Provider telemetry exported inside one room. This is disposable live
    /// cache data: provider processes append here while the room is alive and
    /// runtime GC reclaims stale files with the rest of the workspace root.
    pub(crate) agent_telemetry_dir: PathBuf,
    /// Per-agent activity heartbeats (see [`crate::agent_activity`]). Latency
    /// hints the snapshot folds into each agent's `last_activity`.
    pub agent_activity_dir: PathBuf,
    /// Per-root-session estimated active-time accumulators. Hook producers
    /// update them under per-record locks; snapshot enrichment reads them.
    pub(crate) active_time_dir: PathBuf,
}

pub(crate) fn is_workspace_spending_file(name: &str) -> bool {
    name.strip_prefix("workspace-spending.")
        .and_then(|rest| rest.strip_suffix(".json"))
        .is_some()
}

impl RuntimePaths {
    /// Remove the entire room runtime tree.
    pub(crate) fn remove_root(&self) -> Result<()> {
        remove_tree(&self.root)
    }

    /// Runtime paths for a workspace known only by id, named after its state
    /// dir (or the `ws-<24hex>` fallback).
    pub fn for_workspace(workspace_id: WorkspaceId) -> Result<Self> {
        Self::for_state(&StatePaths::for_workspace(workspace_id)?)
    }

    /// Runtime paths for the workspace born at `project_root`, under the same
    /// name [`StatePaths::for_project_root`] resolves.
    pub fn for_project_root(project_root: &Path) -> Result<Self> {
        Self::for_state(&StatePaths::for_project_root(project_root)?)
    }

    /// Runtime paths paired with state paths already in hand.
    pub fn for_state(state: &StatePaths) -> Result<Self> {
        let mut paths = Self::validated(
            state.workspace_id.clone(),
            state.dir_name.clone(),
            &runtime_home(),
        )?;
        paths.bind_state_locks(state);
        Ok(paths)
    }

    /// Explicit runtime domain paired with an existing state home, without the socket budget.
    pub fn for_state_under(state: &StatePaths, runtime_root: &Path) -> Self {
        let mut paths = Self::under_named(
            state.workspace_id.clone(),
            state.dir_name.clone(),
            runtime_root,
        );
        paths.bind_state_locks(state);
        paths
    }

    pub(crate) fn bind_state_locks(&mut self, state: &StatePaths) {
        self.locks_dir = Class::Locks.path_under(&state.root);
    }

    /// Account-global runtime paths with no bound room, for readers that run
    /// outside a workspace — chiefly the `rimz stats` panel. Only the `shared_*`
    /// accessors carry meaning here; the per-workspace fields resolve under a
    /// reserved all-zero sentinel id and are never created.
    pub fn shared() -> Self {
        let sentinel = WorkspaceId::parse("ws_000000000000000000000000")
            .expect("reserved all-zero workspace id is well-formed");
        let dir_name = WorkspaceDirName::fallback(&sentinel);
        let mut paths = Self::under_named(sentinel, dir_name, &runtime_home());
        paths.persistent_shared_root = providers_cache_dir();
        paths.spending_history = SpendingHistoryPaths::under(&accounts_dir());
        paths.spending_legacy_home = rimz_home();
        paths
    }

    /// Build runtime paths rooted at `runtime_root`, naming the dir through
    /// the state lookup under that same root (else `ws-<24hex>`). Tests
    /// prefer this to root their runtime tree in a directory they own. This raw
    /// constructor deliberately skips the socket budget; ambient production
    /// callers use [`Self::for_workspace`] so a long runtime root fails before
    /// any session side effect. Shared data and lock paths both root under
    /// `runtime_root` here so tests stay isolated (room locks use its `ws/` state tree);
    /// [`Self::for_workspace`] and
    /// [`Self::shared`] move shared data to its persistent home.
    pub fn under(workspace_id: WorkspaceId, runtime_root: &Path) -> Result<Self> {
        let state = StatePaths::under(workspace_id, runtime_root)?;
        Ok(Self::for_state_under(&state, runtime_root))
    }

    /// Runtime paths for `workspace_id` in the dir `dir_name` under
    /// `runtime_root`, without the socket budget. Locks root under that root's
    /// state tree until a caller binds the room's state.
    fn under_named(
        workspace_id: WorkspaceId,
        dir_name: WorkspaceDirName,
        runtime_root: &Path,
    ) -> Self {
        let rimz_root = runtime_rimz_root_under(runtime_root);
        let root = rimz_root.join("ws").join(dir_name.as_str());
        let shared_root = rimz_root.join("shared");
        let persistent_shared_root = shared_root.clone();
        let spending_history = SpendingHistoryPaths::under(&runtime_root.join("accounts"));
        let sock_dir = root.join(Class::Sock.dir_name());
        let live_dir = root.join(Class::Live.dir_name());
        let lanes_dir = root.join(Class::Lanes.dir_name());
        let locks_dir =
            Class::Locks.path_under(&workspaces_dir_under(runtime_root).join(dir_name.as_str()));
        let heartbeat_dir = live_dir.join("heartbeat");
        let read_marks_dir = live_dir.join("read-marks");
        let agent_context_dir = live_dir.join("agent_context");
        let subagent_context_dir = live_dir.join("subagent_context");
        let mod_checkin_dir = live_dir.join("mod_checkin");
        let agent_telemetry_dir = live_dir.join("agent-telemetry");
        let agent_activity_dir = live_dir.join("agent-activity");
        let active_time_dir = live_dir.join("active-time");
        Self {
            workspace_id,
            dir_name,
            runtime_root: runtime_root.to_path_buf(),
            rimz_root,
            root,
            shared_root,
            persistent_shared_root,
            spending_history,
            spending_legacy_home: runtime_root.to_path_buf(),
            sock_dir,
            live_dir,
            lanes_dir,
            locks_dir,
            heartbeat_dir,
            read_marks_dir,
            agent_context_dir,
            subagent_context_dir,
            mod_checkin_dir,
            agent_telemetry_dir,
            agent_activity_dir,
            active_time_dir,
        }
    }

    /// Production runtime paths: socket budget checked, shared data persistent.
    fn validated(
        workspace_id: WorkspaceId,
        dir_name: WorkspaceDirName,
        runtime_root: &Path,
    ) -> Result<Self> {
        let mut paths = Self::under_named(workspace_id, dir_name, runtime_root);
        SockBudget::for_sock_dir(&paths.sock_dir).validate()?;
        paths.persistent_shared_root = providers_cache_dir();
        paths.spending_history = SpendingHistoryPaths::under(&accounts_dir());
        paths.spending_legacy_home = rimz_home();
        Ok(paths)
    }

    /// Resolve another workspace while preserving this instance's runtime and
    /// persistent shared roots. The spending service uses this after validating
    /// a typed workspace id instead of accepting caller-supplied output paths.
    pub(crate) fn for_sibling_workspace(&self, workspace_id: WorkspaceId) -> Result<Self> {
        let state = StatePaths::for_workspace(workspace_id.clone())?;
        let mut paths = Self::validated(workspace_id, state.dir_name.clone(), &self.runtime_root)?;
        paths.bind_state_locks(&state);
        paths.shared_root = self.shared_root.clone();
        paths.persistent_shared_root = self.persistent_shared_root.clone();
        paths.spending_history = self.spending_history.clone();
        paths.spending_legacy_home = self.spending_legacy_home.clone();
        Ok(paths)
    }

    /// Content-addressed launch and system prompt artifacts.
    pub fn prompt_dir(&self) -> PathBuf {
        self.live_path("prompt")
    }

    pub(crate) fn live_path(&self, name: impl AsRef<Path>) -> PathBuf {
        self.live_dir.join(name)
    }

    pub fn lane_path(&self, name: impl AsRef<Path>) -> PathBuf {
        self.lanes_dir.join(name)
    }

    pub fn lock_path(&self, name: impl AsRef<Path>) -> PathBuf {
        self.locks_dir.join(name)
    }

    /// Detach disposable classes before removal so late writers cannot refill
    /// the tree being removed. Lock inodes remain in place across a reset.
    pub(crate) fn remove_disposable_dirs(&self) -> Result<bool> {
        let mut removed = false;
        for path in [&self.sock_dir, &self.live_dir, &self.lanes_dir] {
            removed |= remove_runtime_dir_with(path, |detached| {
                fs::remove_dir_all(detached).map_err(PathErr::io(detached))?;
                Ok(true)
            })?;
        }
        Ok(removed)
    }

    /// Room-scoped Copilot OpenTelemetry JSONL exporter cache.
    pub fn copilot_otel_path(&self) -> PathBuf {
        self.agent_telemetry_dir.join("copilot-otel.jsonl")
    }

    /// Path of a sidebar instance's heartbeat file. The freshness scan in
    /// [`crate::sidebar::fresh_sidebar_present`] keys on the `sidebar.*.json`
    /// shape this produces; the sidebar process removes this file on exit so a
    /// later launch sees an honest "no sidebar here".
    pub fn sidebar_heartbeat_path(&self, instance_id: &SidebarInstanceId) -> PathBuf {
        self.heartbeat_dir
            .join(format!("sidebar.{}.json", instance_id.as_str()))
    }

    /// Attach socket of the room host that paints one session's sidebar panes.
    pub(crate) fn sidebar_host_socket_path(&self, mux: MuxName, session_name: &str) -> PathBuf {
        // A digest keeps the bound path inside the platform AF_UNIX budget
        // whatever the session is called.
        self.sock_dir
            .join(format!("host.{}.sock", sidebar_host_key(mux, session_name)))
    }

    /// Room events for the host that paints one session's sidebar panes.
    pub(crate) fn sidebar_host_wake_socket_path(
        &self,
        mux: MuxName,
        session_name: &str,
    ) -> PathBuf {
        self.sock_dir.join(format!(
            "host.{}.wake.sock",
            sidebar_host_key(mux, session_name)
        ))
    }

    /// Host-relay socket owned by one `rimz agents exec` wrapper outside its
    /// scoped mount view.
    pub fn host_relay_socket_path(&self, id: &str) -> PathBuf {
        self.sock_dir.join(format!("relay.{id}.sock"))
    }

    /// Control datagram socket owned by one `rimz agents exec` wrapper for its pane.
    pub fn wrapper_control_socket_path(&self, pane: &crate::ids::PaneId) -> PathBuf {
        self.sock_dir
            .join(format!("wrap.{}.sock", pane_socket_key(pane)))
    }

    /// Held by a session's room host for its whole life: one host per session.
    pub(crate) fn sidebar_host_lock(&self, mux: MuxName, session_name: &str) -> PathBuf {
        self.lock_path(format!(
            "sidebar-host.{}.lock",
            sidebar_host_key(mux, session_name)
        ))
    }

    /// Held shared by each of a session's sidebar supervisors for its whole life, inside its
    /// [`Self::room_lock`] hold. Keyed by this runtime workspace root, backend, and session name
    /// so a supervisor in one runtime domain admits no caller in another.
    pub(crate) fn sidebar_supervisor_lock(&self, mux: MuxName, session_name: &str) -> PathBuf {
        self.lock_path(format!(
            "sidebar-supervisor.{}.lock",
            sidebar_supervisor_key(&self.root, mux, session_name)
        ))
    }

    /// Excludes sidebar reconciliation from liveness sampling through mutation.
    pub(crate) fn sidebar_reconcile_lock(&self, mux: MuxName, session_name: &str) -> PathBuf {
        self.lock_path(format!(
            "sidebar-reconcile.{}.lock",
            sidebar_host_key(mux, session_name)
        ))
    }

    /// Shared by room supervisors; claimed exclusively for birth and reset.
    pub fn room_lock(&self) -> PathBuf {
        self.lock_path("room.lock")
    }

    /// Held by the one supervisor starting a session's room host.
    pub(crate) fn sidebar_host_spawn_lock(&self, mux: MuxName, session_name: &str) -> PathBuf {
        self.lock_path(format!(
            "sidebar-host-spawn.{}.lock",
            sidebar_host_key(mux, session_name)
        ))
    }

    /// Request/reply socket of the workspace hook drainer.
    pub fn hook_drainer_socket_path(&self) -> PathBuf {
        self.sock_dir.join("hook-drainer.sock")
    }

    /// Held by the elected workspace hook drainer for its lifetime.
    pub fn hook_drainer_lock(&self) -> PathBuf {
        self.lock_path("hook-drainer.lock")
    }

    /// Serializes starters of the workspace hook drainer.
    pub fn hook_drainer_spawn_lock(&self) -> PathBuf {
        self.lock_path("hook-drainer-spawn.lock")
    }

    /// Runtime leases held by wrappers during hook-drainer outages.
    pub(crate) fn hook_drainer_outages_dir(&self) -> PathBuf {
        self.lane_path("hook-drainer-outages")
    }

    /// Room read marks, retained until their rows leave the produced frame.
    pub(crate) fn read_marks_path(&self) -> PathBuf {
        self.read_marks_dir.join("marks.json")
    }

    /// Serializes read-mark updates by panes, the fetch worker, and the CLI.
    pub(crate) fn read_marks_lock_path(&self) -> PathBuf {
        self.lock_path("read-marks.lock")
    }

    /// Serializes `unread.json` transactions by the fetch worker, renderers, and
    /// the CLI.
    pub(crate) fn unread_lock_path(&self) -> PathBuf {
        self.lock_path("unread.lock")
    }

    /// Room-runtime sidebar width selected by the renderer.
    pub(crate) fn sidebar_width_path(&self) -> PathBuf {
        self.lane_path("sidebar-width.json")
    }

    /// Next message sweep deadline for the room host.
    pub(crate) fn message_wake_path(&self) -> PathBuf {
        self.lane_path("message-wake.json")
    }

    /// Shared cockpit body filter adopted by every renderer in the room.
    pub(crate) fn sidebar_filter_path(&self) -> PathBuf {
        self.lane_path("sidebar-filter.json")
    }

    /// Runtime undo stack for agent cards closed through `rimz sidebar close`.
    pub fn sidebar_closed_cards_path(&self) -> PathBuf {
        self.lane_path("closed-cards.json")
    }

    /// Runtime record of the room's last palette launch, which `rimz palette --repeat` runs.
    pub fn palette_last_launch_path(&self) -> PathBuf {
        self.lane_path("last-launch.json")
    }

    /// The workspace-wide set of open unread episodes. Three writers replace it,
    /// each under `unread.lock`: the room host's fetch worker
    /// (status-derived opens and pruning, on every final fold), manual unread
    /// marks from renderers and `rimz agents mark TARGET unread`, and `rimz
    /// agents mark TARGET read`, which removes the episodes its receipt reaches.
    pub fn unread_path(&self) -> PathBuf {
        self.lane_path("unread.json")
    }

    /// Launch-keyed attention stamps, reconciled only by the host fetch worker.
    pub(crate) fn attention_path(&self) -> PathBuf {
        self.lane_path("attention.json")
    }

    pub fn pane_frame_path(&self) -> PathBuf {
        self.lane_path("snapshot.json")
    }

    /// Producer-published adapter wiring and provider-local sessions.
    pub fn agent_projection_path(&self) -> PathBuf {
        self.lane_path("agent-projection.json")
    }

    /// Serializes Zellij topology writer fencing and cache publication.
    pub(crate) fn topology_writer_lock(&self) -> PathBuf {
        self.lock_path("topology-writer.lock")
    }

    pub(crate) fn zellij_client_input_paths(
        &self,
        session: &str,
        client_id: u32,
    ) -> (PathBuf, PathBuf) {
        let key = sidebar_host_key(MuxName::Zellij, session);
        let name = format!("zellij-input-{key}-{client_id}");
        (
            self.lane_path(format!("{name}.json")),
            self.lock_path(format!("{name}.lock")),
        )
    }

    pub(crate) fn zellij_client_mode_paths(
        &self,
        session: &str,
        client_id: u32,
    ) -> (PathBuf, PathBuf) {
        let key = sidebar_host_key(MuxName::Zellij, session);
        let name = format!("zellij-mode-{key}-{client_id}");
        (
            self.lane_path(format!("{name}.json")),
            self.lock_path(format!("{name}.lock")),
        )
    }

    pub(crate) fn authoritative_pane_probe_path(&self) -> PathBuf {
        self.lane_path("authoritative-pane-probe.json")
    }

    pub(crate) fn authoritative_pane_probe_lock(&self) -> PathBuf {
        self.lock_path("authoritative-pane-probe.lock")
    }

    pub fn diff_stats_path(&self) -> PathBuf {
        self.lane_path("diff-stats.json")
    }

    pub(crate) fn group_roots_path(&self) -> PathBuf {
        self.lane_path("group-roots.json")
    }

    pub(crate) fn cohort_spend_path(&self) -> PathBuf {
        self.lane_path("cohort-spend.json")
    }

    pub(crate) fn pipeline_path(&self) -> PathBuf {
        self.lane_path("pipeline.json")
    }

    pub(crate) fn bookings_path(&self) -> PathBuf {
        self.lane_path("bookings.json")
    }

    pub(crate) fn launched_path(&self) -> PathBuf {
        self.lane_path("launched.json")
    }

    pub(crate) fn keep_warm_path(&self) -> PathBuf {
        self.lane_path("keep-warm.json")
    }

    pub(crate) fn pr_state_path(&self) -> PathBuf {
        self.lane_path("pr-state.json")
    }

    pub(crate) fn trunk_state_path(&self) -> PathBuf {
        self.lane_path("trunk-state.json")
    }

    /// The workspace's last jump scroll anchor: the pane a jump focused plus the
    /// optional card placement that keeps it where the user clicked. Renderers read
    /// it on the fold that adopts the focus, so a cross-tab jump lands the card at
    /// the same on-screen row. Display-only runtime state, TTL-gated.
    pub(crate) fn focus_anchor_path(&self) -> PathBuf {
        self.lane_path("focus-anchor.json")
    }

    /// Serializes nonce-gated focus action intent transitions.
    pub(crate) fn focus_anchor_lock(&self) -> PathBuf {
        self.lock_path("focus-anchor.lock")
    }

    /// Serializes cross-process mux `focus_pane` subprocess dispatches without
    /// blocking `focus-anchor.lock` readers or clearers.
    pub(crate) fn focus_dispatch_lock(&self) -> PathBuf {
        self.lock_path("focus-dispatch.lock")
    }

    /// Per-pane terminal-input observations and non-typing exclusions.
    pub(crate) fn typing_path(&self) -> PathBuf {
        self.lane_path("typing.json")
    }

    /// Serializes terminal-input observations with pane-write exclusions.
    pub(crate) fn typing_lock_path(&self) -> PathBuf {
        self.lock_path("typing.lock")
    }

    /// Serializes complete pane writes, including their submit key.
    pub fn pane_write_lock(&self, pane: &PaneId) -> PathBuf {
        self.shared_root
            .join("pane-write")
            .join(format!("{}.lock", hex::encode(pane.as_str())))
    }

    /// Serializes stage transitions for a canonical worktree across rooms.
    pub fn board_lock(&self, worktree: &Path) -> PathBuf {
        self.shared_root.join("board-write").join(format!(
            "{}.lock",
            hex::encode(Sha256::digest(worktree.as_os_str().as_encoded_bytes()))
        ))
    }

    /// The per-session Codex app-server broker socket. The broker
    /// (`crate::agents::adapters::codex::broker`) binds it; the enrichment client
    /// (`crate::agents::adapters::codex::app_server`) connects to it. Both derive it from
    /// the same `workspace_id`, so it needs no env var to agree.
    pub fn codex_app_server_socket_path(&self) -> PathBuf {
        self.sock_dir.join("codex-app-server.sock")
    }

    pub fn shared_accounts_path(&self) -> PathBuf {
        self.persistent_shared_root.join("accounts.json")
    }

    pub(crate) fn shared_accounts_lock(&self) -> PathBuf {
        self.shared_root.join("accounts.lock")
    }

    /// Serializes every read-modify-write of `accounts.json`; the probe
    /// election's lock above is held across a whole probe batch.
    pub(crate) fn shared_accounts_write_lock(&self) -> PathBuf {
        self.shared_root.join("accounts.write.lock")
    }

    /// An account budget ledger; `component` names the login whose pool it is.
    pub(crate) fn shared_account_budget_ledger(&self, component: &str) -> PathBuf {
        self.persistent_shared_root
            .join(format!("{ACCOUNT_BUDGET_LEDGER_PREFIX}{component}.json"))
    }

    pub(crate) fn shared_account_budget_lock(&self, component: &str) -> PathBuf {
        self.shared_root
            .join(format!("{ACCOUNT_BUDGET_LEDGER_PREFIX}{component}.lock"))
    }

    pub(crate) fn shared_session_roles(&self, year: i16) -> PathBuf {
        self.spending_history.roles(year)
    }

    pub(crate) fn shared_session_effort(&self, date: jiff::civil::Date) -> PathBuf {
        self.spending_history.effort(date)
    }

    pub(crate) fn legacy_session_effort(&self) -> PathBuf {
        self.persistent_shared_root.join("session-effort")
    }

    pub(crate) fn legacy_session_roles(&self) -> PathBuf {
        self.persistent_shared_root.join("session-roles")
    }

    /// The component of an account budget ledger's file name; `None` for any
    /// other file.
    pub(crate) fn account_budget_ledger_component(path: &Path) -> Option<&str> {
        path.file_name()?
            .to_str()?
            .strip_prefix(ACCOUNT_BUDGET_LEDGER_PREFIX)?
            .strip_suffix(".json")
    }

    pub(crate) fn shared_pixel_slot_lock(&self, slot: u8) -> PathBuf {
        self.shared_root.join(format!("pixel-slot-{slot}.lock"))
    }

    pub(crate) fn shared_auto_gc_lock(&self) -> PathBuf {
        self.shared_root.join("auto-gc.lock")
    }

    pub(crate) fn shared_tmp_floor_lock(&self) -> PathBuf {
        self.shared_root.join("tmp-floor.lock")
    }

    pub(crate) fn shared_rate_limits_path(&self, version: u32) -> PathBuf {
        self.persistent_shared_root
            .join(format!("rate_limits.v{version}.json"))
    }

    pub(crate) fn shared_rate_limits_lock(&self, version: u32) -> PathBuf {
        self.shared_root
            .join(format!("rate_limits.v{version}.lock"))
    }

    pub fn shared_credits_path(&self) -> PathBuf {
        self.persistent_shared_root.join("credits.json")
    }

    pub(crate) fn shared_credits_lock(&self) -> PathBuf {
        self.shared_root.join("credits.lock")
    }

    pub(crate) fn shared_model_refusals_path(&self) -> PathBuf {
        self.persistent_shared_root.join("model_refusals.v1.json")
    }

    pub(crate) fn shared_model_refusals_lock(&self) -> PathBuf {
        self.shared_root.join("model_refusals.v1.lock")
    }

    pub(crate) fn shared_auto_redeem_path(&self, key: &crate::ids::LoginKey) -> PathBuf {
        self.persistent_shared_root
            .join(format!("auto_redeem.{key}.json"))
    }

    pub(crate) fn shared_model_catalog_path(&self, key: &crate::ids::LoginKey) -> PathBuf {
        self.persistent_shared_root
            .join(format!("model_catalog.{key}.json"))
    }

    pub(crate) fn shared_model_catalog_lock(&self, key: &crate::ids::LoginKey) -> PathBuf {
        self.shared_root.join(format!("model_catalog.{key}.lock"))
    }

    pub(crate) fn shared_auto_redeem_rate_path(&self, key: &crate::ids::LoginKey) -> PathBuf {
        self.persistent_shared_root
            .join(format!("auto_redeem_rate.{key}.json"))
    }

    pub(crate) fn shared_auto_redeem_lock(
        &self,
        key: &crate::ids::LoginKey,
        account_key: Option<&str>,
    ) -> PathBuf {
        let identity = account_key.map_or_else(
            || key.to_string(),
            |account| {
                format!(
                    "{}.{}",
                    key.kind,
                    hex::encode(Sha256::digest(account.as_bytes()))
                )
            },
        );
        self.shared_root
            .join(format!("auto_redeem.{identity}.lock"))
    }

    pub fn shared_provider_spending_path(&self) -> PathBuf {
        self.persistent_shared_root.join("provider-spending.json")
    }

    pub(crate) fn shared_spending_lock(&self) -> PathBuf {
        self.shared_root.join("spending.lock")
    }

    /// Socket and lifetime-owner lock for the warm account-global spending
    /// walker. Both names discriminate every wire-visible cache version and the
    /// persistent/discovery namespace so incompatible clients elect independent
    /// owners.
    pub(crate) fn shared_spending_service_socket_path(
        &self,
        protocol_version: u32,
        cache_version: u32,
        provider_version: u32,
        workspace_version: u32,
        namespace: &str,
    ) -> PathBuf {
        self.shared_root.join(format!(
            "spending.v{protocol_version}.c{cache_version}.p{provider_version}.w{workspace_version}.n{namespace}.sock"
        ))
    }

    pub(crate) fn shared_spending_service_owner_lock(
        &self,
        protocol_version: u32,
        cache_version: u32,
        provider_version: u32,
        workspace_version: u32,
        namespace: &str,
    ) -> PathBuf {
        self.shared_spending_service_socket_path(
            protocol_version,
            cache_version,
            provider_version,
            workspace_version,
            namespace,
        )
        .with_extension("lock")
    }

    pub fn shared_spending_cursor_path(&self) -> PathBuf {
        self.persistent_shared_root.join("spending.json")
    }

    pub fn shared_pricing_table_path(&self) -> PathBuf {
        self.persistent_shared_root
            .join(format!("pricing.v{PRICING_CACHE_VERSION}.sqlite"))
    }

    pub fn shared_pricing_refresh_path(&self) -> PathBuf {
        self.persistent_shared_root
            .join(format!("pricing-refresh.v{PRICING_CACHE_VERSION}.json"))
    }

    pub fn workspace_spending_path(&self, scope_hash: &str) -> PathBuf {
        let prefix = scope_hash.get(..32).unwrap_or(scope_hash);
        self.lane_path(format!("workspace-spending.{prefix}.json"))
    }

    pub(crate) fn workspace_spending_files(&self) -> Vec<PathBuf> {
        fs::read_dir(&self.lanes_dir)
            .into_iter()
            .flatten()
            .filter_map(std::result::Result::ok)
            .map(|entry| entry.path())
            .filter(|path| {
                path.file_name()
                    .and_then(|name| name.to_str())
                    .is_some_and(is_workspace_spending_file)
            })
            .collect()
    }

    /// Prepare only user-shared runtime ownership and persistent cache roots.
    /// Account-global readers use this without materializing the reserved
    /// all-zero workspace tree returned by [`Self::shared`].
    pub fn ensure_shared_dirs(&self) -> Result<()> {
        ensure_private_runtime_dir(&self.runtime_root)?;
        ensure_private_runtime_dir(&self.rimz_root)?;
        ensure_private_runtime_dir(&self.shared_root)?;
        mkdir_p(&self.persistent_shared_root)
    }

    /// Prepare the workspace root needed by workspace-scoped disposable
    /// publications without creating every renderer subdirectory.
    pub(crate) fn ensure_workspace_root(&self) -> Result<()> {
        for dir in [
            self.runtime_root.as_path(),
            self.rimz_root.as_path(),
            self.rimz_root.join("ws").as_path(),
            self.root.as_path(),
            self.lanes_dir.as_path(),
        ] {
            ensure_private_runtime_dir(dir)?;
        }
        Ok(())
    }

    pub fn ensure_dirs(&self) -> Result<()> {
        self.ensure_runtime_dirs()?;
        mkdir_p(&self.locks_dir)?;
        Ok(())
    }

    /// Prepare runtime publications without creating a room's state tree.
    pub fn ensure_runtime_dirs(&self) -> Result<()> {
        self.ensure_workspace_root()?;
        mkdir_p(&Class::Snapshots.path_under(&self.root))?;
        ensure_private_runtime_dir(&self.shared_root)?;
        mkdir_p(&self.persistent_shared_root)?;
        mkdir_p(&self.sock_dir)?;
        mkdir_p(&self.heartbeat_dir)?;
        mkdir_p(&self.read_marks_dir)?;
        mkdir_p(&self.agent_context_dir)?;
        mkdir_p(&self.subagent_context_dir)?;
        mkdir_p(&self.mod_checkin_dir)?;
        mkdir_p(&self.agent_telemetry_dir)?;
        mkdir_p(&self.agent_activity_dir)?;
        mkdir_p(&self.active_time_dir)?;
        Ok(())
    }
}

fn remove_tree(path: &Path) -> Result<()> {
    match fs::remove_dir_all(path) {
        Ok(()) => Ok(()),
        Err(err) if err.kind() == io::ErrorKind::NotFound => Ok(()),
        Err(source) => Err(PathErr::io(path)(source)),
    }
}

fn remove_runtime_dir_with(
    path: &Path,
    remove: impl FnOnce(&Path) -> Result<bool>,
) -> Result<bool> {
    let detached = path.with_extension(format!("reset-{}", uuid::Uuid::now_v7().simple()));
    match fs::rename(path, &detached) {
        Ok(()) => {
            remove(&detached)?;
            Ok(true)
        }
        Err(source) if source.kind() == io::ErrorKind::NotFound => Ok(false),
        Err(source) => Err(PathErr::io(path)(source)),
    }
}

const RESET_DETACHED_SUFFIX: &str = ".reset";

/// The `<dir>.reset` sibling a reset detaches `path` to.
fn reset_detached(path: &Path) -> PathBuf {
    let mut detached = path.as_os_str().to_os_string();
    detached.push(RESET_DETACHED_SUFFIX);
    PathBuf::from(detached)
}

/// Remove a state directory for a reset: rename it to its `<dir>.reset`
/// sibling, run `inspect` on the detached tree, then remove that tree. A
/// writer addressing the canonical path lands in a fresh directory and cannot
/// refill the one being removed. `None` when there was nothing to detach.
///
/// The caller holds the workspace lock, so one reset at a time owns the fixed
/// name. A tree an interrupted reset left under it is removed uninspected,
/// both as `path`'s sibling and when a parent listing hands it in as `path`.
pub(crate) fn remove_state_dir_with<T, E: From<PathErr>>(
    path: &Path,
    inspect: impl FnOnce(&Path) -> std::result::Result<T, E>,
) -> std::result::Result<Option<T>, E> {
    let Some(name) = path.file_name() else {
        return Ok(None);
    };
    if name
        .as_encoded_bytes()
        .ends_with(RESET_DETACHED_SUFFIX.as_bytes())
    {
        remove_tree(path)?;
        return Ok(None);
    }
    let detached = reset_detached(path);
    remove_tree(&detached)?;
    match fs::rename(path, &detached) {
        Ok(()) => {}
        Err(source) if source.kind() == io::ErrorKind::NotFound => return Ok(None),
        Err(source) => return Err(PathErr::io(path)(source).into()),
    }
    let inspected = inspect(&detached)?;
    remove_tree(&detached)?;
    Ok(Some(inspected))
}

fn mkdir_p(path: &Path) -> Result<()> {
    fs::create_dir_all(path).map_err(PathErr::io(path))
}

#[cfg(unix)]
pub fn ensure_private_runtime_dir(path: &Path) -> Result<()> {
    use std::os::unix::fs::{DirBuilderExt, MetadataExt, PermissionsExt};

    fs::DirBuilder::new()
        .recursive(true)
        .mode(0o700)
        .create(path)
        .map_err(PathErr::io(path))?;
    let mut metadata = runtime_dir_metadata(path)?;
    let current = nix::unistd::Uid::current().as_raw();
    if metadata.uid() != current {
        return Err(PathErr::RuntimeDirWrongOwner {
            path: path.to_path_buf(),
            owner: metadata.uid(),
            current,
        });
    }
    if metadata.permissions().mode() & 0o077 != 0 {
        fs::set_permissions(path, fs::Permissions::from_mode(0o700)).map_err(PathErr::io(path))?;
        metadata = runtime_dir_metadata(path)?;
        if metadata.permissions().mode() & 0o077 != 0 {
            return Err(PathErr::RuntimeDirInsecure {
                path: path.to_path_buf(),
                mode: metadata.permissions().mode() & 0o777,
            });
        }
    }
    Ok(())
}

#[cfg(unix)]
fn runtime_dir_metadata(path: &Path) -> Result<fs::Metadata> {
    let metadata = fs::symlink_metadata(path).map_err(PathErr::io(path))?;
    if metadata.file_type().is_symlink() {
        return Err(PathErr::RuntimeDirSymlink {
            path: path.to_path_buf(),
        });
    }
    if !metadata.is_dir() {
        return Err(PathErr::RuntimePathNotDirectory {
            path: path.to_path_buf(),
        });
    }
    Ok(metadata)
}

#[cfg(not(unix))]
pub fn ensure_private_runtime_dir(path: &Path) -> Result<()> {
    mkdir_p(path)?;
    let metadata = fs::metadata(path).map_err(PathErr::io(path))?;
    if !metadata.is_dir() {
        return Err(PathErr::RuntimePathNotDirectory {
            path: path.to_path_buf(),
        });
    }
    Ok(())
}

/// Machine-wide parent of room-owned empty agent directories.
pub fn empty_dir_root() -> PathBuf {
    empty_dir_root_under(&rimz_home())
}

/// Machine-wide parent of room-owned empty agent directories under an explicit home.
pub fn empty_dir_root_under(home: &Path) -> PathBuf {
    home.join("empty")
}

/// The one RimZ home: `$RIMZ_HOME`, else `$HOME/.rimz`.
/// Library unit tests read only `$RIMZ_UNIT_TEST_RIMZ_HOME`, falling back to an
/// uncreated per-process temp path.
pub fn rimz_home() -> PathBuf {
    #[cfg(test)]
    {
        env_path("RIMZ_UNIT_TEST_RIMZ_HOME").unwrap_or_else(unit_test_rimz_home)
    }
    #[cfg(not(test))]
    {
        rimz_home_from(
            env_path("RIMZ_HOME").as_deref(),
            env_path("HOME").as_deref(),
            &env::temp_dir(),
        )
    }
}

/// Resolve the RimZ home from an explicit environment view.
pub(crate) fn rimz_home_from(
    rimz_home: Option<&Path>,
    home: Option<&Path>,
    tmpdir: &Path,
) -> PathBuf {
    rimz_home
        .map(Path::to_path_buf)
        .or_else(|| home.map(|home| home.join(".rimz")))
        .unwrap_or_else(|| tmpdir.join("rimz-home"))
}

/// Whether `dir`'s `.rimz` is the RimZ home `home` itself. The default home
/// `~/.rimz` shares its name with a project's `.rimz/`, so a directory holding
/// the home is no project marker, and its `config.toml` is the machine config,
/// never a project layer.
pub fn holds_rimz_home(dir: &Path, home: &Path) -> bool {
    let dot_rimz = dir.join(".rimz");
    dot_rimz == home
        || matches!(
            (dot_rimz.canonicalize(), home.canonicalize()),
            (Ok(a), Ok(b)) if a == b
        )
}

/// Whether `path` is under `root`, lexically or after resolving symlinks.
pub(crate) fn is_under_root(path: &Path, root: &Path) -> bool {
    path.starts_with(root)
        || matches!(
            (path.canonicalize(), root.canonicalize()),
            (Ok(path), Ok(root)) if path.starts_with(&root)
        )
}

/// Canonicalize `path` through its deepest existing ancestor, keeping any
/// non-existent tail lexically normalized. Returns `Ok(None)` only when no
/// ancestor exists, and `Err((failed_path, error))` on an I/O error other than
/// `NotFound`.
pub(crate) fn canonicalize_existing_prefix(
    path: &Path,
) -> std::result::Result<Option<PathBuf>, (PathBuf, io::Error)> {
    let absolute = std::path::absolute(path).map_err(|error| (path.to_path_buf(), error))?;
    for ancestor in absolute.ancestors() {
        match fs::canonicalize(ancestor) {
            Ok(existing) => {
                // `ancestor` comes from this exact path's ancestors iterator.
                let suffix = absolute
                    .strip_prefix(ancestor)
                    .expect("ancestor is a prefix");
                return Ok(Some(crate::utils::path::normalize_path_lexical(
                    &existing.join(suffix),
                )));
            }
            Err(error) if error.kind() == io::ErrorKind::NotFound => continue,
            Err(error) => return Err((ancestor.to_path_buf(), error)),
        }
    }
    Ok(None)
}

/// The library unit-test home and XDG fallback: a process-unique, uncreated
/// temp path. Read-only callers leave no residue; mutating tests normally own
/// a [`tempfile::TempDir`] and use [`StatePaths::under`]. Re-exec tests needing
/// a specific home set `RIMZ_UNIT_TEST_RIMZ_HOME` on the child.
#[cfg(test)]
fn unit_test_rimz_home() -> PathBuf {
    use std::sync::LazyLock;

    static ROOT: LazyLock<PathBuf> = LazyLock::new(|| {
        env::temp_dir().join(format!(
            "rimz-unit-test-home-{}-{}",
            std::process::id(),
            uuid::Uuid::now_v7().simple()
        ))
    });

    ROOT.clone()
}

/// A process-unique, uncreated runtime fallback within the socket path budget.
#[cfg(test)]
fn unit_test_runtime_home() -> PathBuf {
    use std::sync::LazyLock;

    static ROOT: LazyLock<PathBuf> = LazyLock::new(|| {
        PathBuf::from("/tmp").join(format!(
            "rimz-unit-{:016x}",
            uuid::Uuid::now_v7().as_u64_pair().1
        ))
    });

    ROOT.clone()
}

/// Provider homes RimZ placed for named accounts, `<home>/accounts/<kind>/<name>`.
/// Also holds shared role, effort, closed-day spend, and quota records under `.history/`.
/// A spend day whose transcripts are gone cannot be regenerated, so no RimZ
/// command removes this tree.
pub fn accounts_dir() -> PathBuf {
    rimz_home().join("accounts")
}

/// The machine-wide lock a named account's home is linked under: one per
/// provider kind, since every shared account of a kind moves entries into the
/// same default home. It sits outside every provider home, and nothing sweeps
/// this tree, so no holder loses it while idle.
pub fn account_lock(kind: &crate::ids::AgentKind) -> PathBuf {
    accounts_dir().join(".locks").join(format!("{kind}.lock"))
}

/// Account-global provider caches, `<home>/cache/providers`: probe memos,
/// rate limits, credits, the spend cursor and aggregate, and the pricing
/// book, which rebuild from the providers' own files. The account budget
/// and auto-redeem ledgers beside them hold choices nothing rebuilds.
/// Durable spending history lives separately under [`accounts_dir`].
pub fn providers_cache_dir() -> PathBuf {
    cache_dir().join("providers")
}

/// Account-global JSONL logs (assists, focus repairs, loop runs, user inputs).
pub fn logs_dir() -> PathBuf {
    rimz_home().join("logs")
}

/// Loop arming and strike overlays with their locks.
pub fn loops_dir() -> PathBuf {
    rimz_home().join("loops")
}

/// Machine-wide launch history directory under an explicit home.
pub fn launch_history_dir_under(home: &Path) -> PathBuf {
    home.join("launch-history")
}

/// Machine-wide launch combination record, `<home>/launch-history/combinations.json`.
pub fn launch_history_path() -> PathBuf {
    launch_history_path_under(&rimz_home())
}

/// Machine-wide launch combination record under an explicit home.
pub fn launch_history_path_under(home: &Path) -> PathBuf {
    launch_history_dir_under(home).join("combinations.json")
}

/// Lock guarding read-modify-write updates to [`launch_history_path_under`].
pub fn launch_history_lock_under(home: &Path) -> PathBuf {
    launch_history_dir_under(home).join("combinations.lock")
}

/// The output logs of loop fires' launch children, one `<fire id>.log` each.
pub fn loop_launch_logs_dir() -> PathBuf {
    loops_dir().join("launches")
}

/// The loop start throttle's queue: one ticket per admitted or launched start,
/// shared by every room of this home.
pub(crate) fn loop_throttle_queue_dir() -> PathBuf {
    loops_dir().join("throttle")
}

pub(crate) fn loop_throttle_queue_lock() -> PathBuf {
    loops_dir().join("throttle.lock")
}

pub(crate) fn loop_throttle_check_cache() -> PathBuf {
    loops_dir().join("throttle-checks.json")
}

pub(crate) fn loop_throttle_start_stamps() -> PathBuf {
    loops_dir().join("start-stamps.json")
}

/// A new ticket in `queue`; the name sorts by its enqueue time.
pub(crate) fn loop_throttle_ticket_in(queue: &Path, enqueued_ms: u64) -> PathBuf {
    queue.join(format!("{enqueued_ms:020}-{}", uuid::Uuid::now_v7()))
}

/// `rimz web` ttyd and share records, their locks, and the Zellij web config.
pub fn web_dir() -> PathBuf {
    rimz_home().join("web")
}

/// Staged `rimz reload` builds.
pub fn builds_dir() -> PathBuf {
    builds_dir_under(&rimz_home())
}

/// RimZ's own regenerable artifacts: pet assets, ttyd binaries and fonts, the
/// materialized Zellij presence plugin, and the provider caches under
/// [`providers_cache_dir`]. Deletion also loses account budget choices and park
/// state, and auto-redeem stamps and rate memos, but keeps recorded spend history.
pub fn cache_dir() -> PathBuf {
    rimz_home().join("cache")
}

pub(crate) fn machine_auto_gc_stamp() -> PathBuf {
    cache_dir().join("auto-gc.json")
}

/// Handoff notes; the name is reserved here and owned by the skills that write it.
pub fn handoffs_dir() -> PathBuf {
    rimz_home().join("handoffs")
}

/// The home-wide note store `rimz notes` writes, `notes/<kind>/<YYYYMMDD>/`.
pub fn notes_dir() -> PathBuf {
    notes_dir_under(&rimz_home())
}

fn notes_dir_under(home: &Path) -> PathBuf {
    home.join("notes")
}

/// The user's replacements for the wording of RimZ's MCP tools under the RimZ
/// home `home`, each at the path of the built-in file it replaces.
pub(crate) fn mcps_dir_under(home: &Path) -> PathBuf {
    home.join("mcps")
}

/// `$XDG_RUNTIME_DIR`, else `/tmp/rimz-<uid>`.
/// Library unit tests read only `$RIMZ_UNIT_TEST_XDG_RUNTIME_DIR`, falling
/// back to a short, uncreated per-process path under `/tmp`.
pub fn runtime_home() -> PathBuf {
    #[cfg(test)]
    {
        env_path("RIMZ_UNIT_TEST_XDG_RUNTIME_DIR").unwrap_or_else(unit_test_runtime_home)
    }
    #[cfg(not(test))]
    {
        // Containers and minimal hosts often lack XDG_RUNTIME_DIR. Use the short
        // /tmp/rimz-<uid> namespace per the docs; RuntimePaths::ensure_dirs verifies
        // and hardens the fallback root, rimz root, workspace root, and shared root.
        runtime_home_from(env_path("XDG_RUNTIME_DIR").as_deref(), current_uid())
    }
}

/// Resolve the runtime root from an explicit environment view.
pub(crate) fn runtime_home_from(xdg_runtime: Option<&Path>, uid: u32) -> PathBuf {
    xdg_runtime
        .map(Path::to_path_buf)
        .unwrap_or_else(|| PathBuf::from("/tmp").join(format!("rimz-{uid}")))
}

/// RimZ's runtime tree, `<runtime>/rimz`.
pub fn runtime_rimz_root() -> PathBuf {
    runtime_rimz_root_under(&runtime_home())
}

pub fn forward_records_dir() -> PathBuf {
    runtime_rimz_root().join("link/forwards")
}

pub(crate) fn lsp_runtime_dir() -> PathBuf {
    runtime_rimz_root().join("lsp")
}

pub(crate) fn lsp_history_path() -> PathBuf {
    rimz_home().join("lsp-history.jsonl")
}

/// [`runtime_rimz_root`] for an explicit runtime root.
pub(crate) fn runtime_rimz_root_under(runtime_root: &Path) -> PathBuf {
    runtime_root.join("rimz")
}

/// Workspace runtime dirs, `<runtime>/rimz/ws`.
pub(crate) fn runtime_workspaces_dir() -> PathBuf {
    runtime_rimz_root().join("ws")
}

/// The resolved runtime domain as concrete environment values.
///
/// A managed session stamps these at birth and on every ensure, so a pane
/// resolves the same store and the same mux endpoint as the client that
/// created it — rather than inheriting whatever ambient environment that
/// client happened to carry, or nothing at all under a re-parented daemon.
///
/// Every value is the resolved one, so a variable the user left unset is
/// pinned to the default RimZ already computes instead of drifting per pane.
/// Deriving these beside [`runtime_home`] is what keeps socket identity and
/// stamped environment two projections of one domain. The `XDG_*` values
/// locate provider homes, not RimZ's own.
pub(crate) fn runtime_domain_env() -> BTreeMap<String, String> {
    let mut env = BTreeMap::new();
    let mut put = |key: &str, path: PathBuf| {
        env.insert(key.to_owned(), path.display().to_string());
    };
    if let Some(home) = env_path("HOME") {
        put("HOME", home);
    }
    put("RIMZ_HOME", rimz_home());
    put("XDG_CONFIG_HOME", config_home());
    put("XDG_DATA_HOME", data_home());
    put("XDG_CACHE_HOME", cache_home());
    put("XDG_STATE_HOME", state_home());
    put("XDG_RUNTIME_DIR", runtime_home());
    env
}

#[cfg(test)]
fn runtime_fallback_home() -> PathBuf {
    runtime_home_from(None, current_uid())
}

/// Pre-`~/.rimz` RimZ roots still present on this host.
pub fn legacy_roots() -> Vec<PathBuf> {
    existing_legacy_roots([config_home(), state_home(), data_home(), cache_home()])
}

/// Pre-home roots that may hold configuration; a stale cache cannot block room entry.
pub fn legacy_config_roots() -> Vec<PathBuf> {
    existing_legacy_roots([config_home(), state_home(), data_home()])
}

fn existing_legacy_roots(roots: impl IntoIterator<Item = PathBuf>) -> Vec<PathBuf> {
    roots
        .into_iter()
        .map(|root| root.join("rimz"))
        .filter(|root| root.exists())
        .collect()
}

/// How to migrate `legacy` roots and delete obsolete caches; RimZ reads only the home.
pub fn legacy_roots_fix(legacy: &[PathBuf], home: &Path) -> String {
    let roots = legacy
        .iter()
        .map(|root| root.display().to_string())
        .collect::<Vec<_>>()
        .join(", ");
    let cache = cache_home().join("rimz");
    if legacy.contains(&cache) {
        let to_move = legacy
            .iter()
            .filter(|root| **root != cache)
            .map(|root| root.display().to_string())
            .collect::<Vec<_>>()
            .join(", ");
        if to_move.is_empty() {
            return format!(
                "RimZ now keeps everything under {home} and no longer reads {roots}; delete the obsolete cache at {cache} (see docs/guide/configuration.md#moving-from-the-xdg-roots)",
                home = home.display(),
                cache = cache.display()
            );
        }
        return format!(
            "RimZ now keeps everything under {home} and no longer reads {roots}; move the contents of {to_move} into {home}, and delete the obsolete cache at {cache} (see docs/guide/configuration.md#moving-from-the-xdg-roots), or set RIMZ_HOME",
            home = home.display(),
            cache = cache.display()
        );
    }
    format!(
        "RimZ now keeps everything under {home} and no longer reads {roots}; move their contents into {home} (see docs/guide/configuration.md#moving-from-the-xdg-roots), or set RIMZ_HOME",
        home = home.display()
    )
}

/// The XDG config root. RimZ's own config lives under [`rimz_home`]; this
/// locates user-level units RimZ installs for other programs (systemd).
pub fn config_home() -> PathBuf {
    xdg_home("XDG_CONFIG_HOME", ".config")
}

/// The XDG state root, stamped for providers and probed for legacy roots.
fn state_home() -> PathBuf {
    xdg_home("XDG_STATE_HOME", ".local/state")
}

/// The XDG data root, stamped for providers and probed for legacy roots.
fn data_home() -> PathBuf {
    xdg_home("XDG_DATA_HOME", ".local/share")
}

/// XDG cache home (`$XDG_CACHE_HOME`, else `$HOME/.cache`), used for RimZ's
/// cache roots and presence-artifact cache. Zellij's own cache root is
/// resolved per platform in `mux::zellij::session_index`.
pub(crate) fn cache_home() -> PathBuf {
    xdg_home("XDG_CACHE_HOME", ".cache")
}

/// `$<key>`, else `$HOME/<under_home>`, then `<tmp>/rimz-xdg/<under_home>`.
/// Library unit tests read only `$RIMZ_UNIT_TEST_<key>`, falling back to an
/// uncreated per-process temp path.
fn xdg_home(key: &str, under_home: &str) -> PathBuf {
    #[cfg(test)]
    {
        env_path(&format!("RIMZ_UNIT_TEST_{key}"))
            .unwrap_or_else(|| unit_test_rimz_home().join("xdg").join(under_home))
    }
    #[cfg(not(test))]
    {
        if let Some(value) = env_path(key) {
            return value;
        }
        env_path("HOME")
            .map(|home| home.join(under_home))
            .unwrap_or_else(|| env::temp_dir().join("rimz-xdg").join(under_home))
    }
}

/// Per-user agent library root: `$RIMZ_AGENTS_HOME`, else [`rimz_home`].
/// `RIMZ_AGENTS_HOME` relocates profiles, teams, skills, workflows, and packs together.
/// Library unit tests ignore that override and always use [`rimz_home`].
pub fn agents_home() -> PathBuf {
    #[cfg(test)]
    {
        rimz_home()
    }
    #[cfg(not(test))]
    {
        env_path("RIMZ_AGENTS_HOME").unwrap_or_else(rimz_home)
    }
}

/// Resolve the agent library root from a launch environment, ignoring empty values.
fn agents_home_in(env: &BTreeMap<String, String>) -> Option<PathBuf> {
    let path = |key: &str| {
        env.get(key)
            .filter(|value| !value.is_empty())
            .map(PathBuf::from)
    };
    path("RIMZ_AGENTS_HOME")
        .or_else(|| path("RIMZ_HOME"))
        .or_else(|| path("HOME").map(|home| home.join(".rimz")))
}

/// RimZ's Claude Code mod, `<home>/mods/claude`, resolved from a launch or login
/// environment (`RIMZ_HOME`, else `HOME/.rimz`, else the process home). One
/// folder serves every Claude account: hook install writes it and lists it in
/// each account's settings, and scoped sandbox views bind it read-only.
pub(crate) fn claude_mod_dir_in(env: &BTreeMap<String, String>) -> PathBuf {
    let path = |key: &str| {
        env.get(key)
            .filter(|value| !value.is_empty())
            .map(PathBuf::from)
    };
    path("RIMZ_HOME")
        .or_else(|| path("HOME").map(|home| home.join(".rimz")))
        .unwrap_or_else(rimz_home)
        .join("mods")
        .join("claude")
}

const SKILLS_SUBDIR: &str = "skills";

/// Resolve the shared skill library from a launch environment.
pub(crate) fn skills_library_in(env: &BTreeMap<String, String>) -> Option<PathBuf> {
    agents_home_in(env).map(|root| root.join(SKILLS_SUBDIR))
}

/// Skill directories under an explicit agent-library or pack root.
pub(crate) fn skills_library_under(home: &Path) -> PathBuf {
    home.join(SKILLS_SUBDIR)
}

/// Installed pack entries and their record under an explicit agent library root.
pub fn packs_dir(agents_home: &Path) -> PathBuf {
    agents_home.join("packs")
}

/// Read an environment variable as a path, treating an empty value as unset.
pub fn env_path(key: &str) -> Option<PathBuf> {
    env::var_os(key)
        .filter(|v| !v.is_empty())
        .map(PathBuf::from)
}

/// The one previous file a capped daemon log keeps beside it: `<stem>.1.log`.
pub(super) fn previous_log(live: &Path) -> PathBuf {
    let name = live
        .file_name()
        .and_then(|name| name.to_str())
        .unwrap_or("log");
    let stem = name.strip_suffix(".log").unwrap_or(name);
    live.with_file_name(format!("{stem}.1.log"))
}

/// One room host per mux session: the key every host path of a session shares.
fn sidebar_host_key(mux: MuxName, session_name: &str) -> String {
    let digest = Sha256::digest(format!("{mux}\0{session_name}"));
    hex::encode(&digest[..6])
}

/// One wrapper control socket per pane id.
fn pane_socket_key(pane: &crate::ids::PaneId) -> String {
    let digest = Sha256::digest(format!("pane\0{pane}"));
    hex::encode(&digest[..6])
}

/// One sidebar supervisor lock per runtime workspace root and mux session.
fn sidebar_supervisor_key(runtime_root: &Path, mux: MuxName, session_name: &str) -> String {
    let mut hasher = Sha256::new();
    hasher.update(runtime_root.as_os_str().as_encoded_bytes());
    hasher.update([0]);
    hasher.update(format!("{mux}\0{session_name}").as_bytes());
    let digest = hasher.finalize();
    hex::encode(&digest[..6])
}

#[cfg(unix)]
fn current_uid() -> u32 {
    nix::unistd::Uid::current().as_raw()
}

#[cfg(not(unix))]
fn current_uid() -> u32 {
    0
}

#[cfg(test)]
mod tests;
