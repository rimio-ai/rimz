//! Project-root and worktree-root resolution.
//!
//! Workspace identity is keyed on the canonical root directory. The resolver
//! ladder picks the richest root the starting path offers: the *repo* root for
//! a git checkout (the parent of `git rev-parse --git-common-dir`, so every
//! worktree of the same repo shares one workspace; submodules get their own),
//! a marker directory (`PROJECT_MARKERS`) for a non-git project, and the
//! directory itself as the last tier — a first-class directory workspace.
//!
//! The pane-scope worktree/channel pin extends the session pin.
//!
//! Identity is then *pinned per session*: session birth stamps
//! [`ENV_WORKSPACE_ID`]/[`ENV_PROJECT_ROOT`] into the mux environment, and
//! participating commands (hooks, statusline and mod feed helpers) resolve by
//! ownership. Pane-owned participants use `--root`, the verified env pin, a
//! recovered sibling pin, then the static ladder, so an agent in a nested repo
//! inside a directory workspace still writes to the room it lives in.
//! Daemon-owned hooks use `--root`, a recovered sibling pin, then the static
//! ladder. Their shared daemon's environment belongs to whichever context
//! launched it and may carry a valid pin for an unrelated room, so that
//! ambient pin is excluded.
//! Room-choosing commands (`rimz start`/`attach`) resolve statically via
//! [`WorkspaceResolver::resolve`], keeping a deliberate per-repo room one
//! `rimz start` away from inside a parent room. See `docs/internals` and
//! `DESIGN.md` for the rules this implements.
//!
//! Resolution selects identity, not room existence, and creates no state. Participant store opens require a readable workspace record; room-choosing commands create and record it.

pub mod record;

use std::collections::BTreeMap;
use std::ffi::OsStr;
use std::io;
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};

use self::record::{WorkspaceRecord, WorkspaceRecordErr};
use crate::ids::{MuxName, WorkspaceId};

#[derive(Debug, thiserror::Error)]
pub enum WorkspaceErr {
    #[error("no room {location}: run `rimz start` there, or pass --root <room>")]
    NoRoom { location: String },
    #[error("could not resolve workspace from {path}: {reason}")]
    Resolve { path: PathBuf, reason: String },
    #[error("git probe failed: {0}")]
    GitProbe(#[from] io::Error),
    #[error(transparent)]
    Paths(#[from] crate::disk::paths::PathErr),
}

pub type Result<T> = std::result::Result<T, WorkspaceErr>;

/// Environment key carrying the session's pinned workspace id.
pub const ENV_WORKSPACE_ID: &str = "RIMZ_WORKSPACE_ID";
/// Environment key carrying the session's pinned project root.
pub const ENV_PROJECT_ROOT: &str = "RIMZ_PROJECT_ROOT";

/// Named cooperation lane an agent launched under. Set by the launch wrapper;
/// read by lifecycle hooks and peer-message commands as the routing channel.
pub const ENV_CHANNEL: &str = "RIMZ_CHANNEL";
/// The cwd backing a launched pane. Set with the room pin so split panes can
/// still report the worktree path they were opened for.
pub const ENV_WORKTREE_PATH: &str = "RIMZ_WORKTREE_PATH";

/// The identity pin a RimZ session stamps into the mux environment at birth,
/// inherited by every pane and so by every agent and its hook children.
pub fn pin_env(workspace_id: &WorkspaceId, project_root: &Path) -> BTreeMap<String, String> {
    BTreeMap::from([
        (ENV_WORKSPACE_ID.to_owned(), workspace_id.to_string()),
        (
            ENV_PROJECT_ROOT.to_owned(),
            project_root.display().to_string(),
        ),
    ])
}

/// The pane-scope identity pin: the session pin plus `RIMZ=1`, the pane's
/// worktree path, and its channel, stated empty when it has none so a pane never
/// inherits another's.
pub fn pane_pin_env(
    workspace_id: &WorkspaceId,
    project_root: &Path,
    worktree_path: &Path,
    channel: Option<&str>,
) -> BTreeMap<String, String> {
    let mut env = pin_env(workspace_id, project_root);
    env.insert("RIMZ".to_owned(), "1".to_owned());
    env.insert(
        ENV_WORKTREE_PATH.to_owned(),
        worktree_path.display().to_string(),
    );
    env.insert(
        ENV_CHANNEL.to_owned(),
        channel.unwrap_or_default().to_owned(),
    );
    env
}

/// Which ladder tier produced a workspace root. The class describes the root
/// itself, not how it was selected — an explicit `--root` into a git checkout
/// still classifies as [`RootClass::Repo`].
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum RootClass {
    /// A git repository; worktrees of the repo collapse to one workspace.
    Repo,
    /// A directory carrying a project marker (`PROJECT_MARKERS`).
    Marker,
    /// Any other directory — a directory workspace.
    Directory,
}

impl RootClass {
    /// The user-facing class label `rimz start` notices and `rimz doctor`
    /// speak — matching the serialized form.
    pub fn label(self) -> &'static str {
        match self {
            Self::Repo => "repo",
            Self::Marker => "marker",
            Self::Directory => "directory",
        }
    }
}

/// What resolution produces: the IDs the rest of the system uses.
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct ResolvedWorkspace {
    pub workspace_id: WorkspaceId,
    pub project_root: PathBuf,
    /// The main-repo root of the starting path's own checkout, freshly
    /// resolved, or an explicit repository root override. `None` when neither
    /// path is a Git repository.
    pub cwd_project_root: Option<PathBuf>,
    pub root_class: RootClass,
    pub worktree_root: PathBuf,
    pub worktree_branch: Option<String>,
    pub session_name: String,
    pub mux_hint: Option<MuxName>,
}

impl ResolvedWorkspace {
    /// Keep this room's identity while launching at an already canonical `dir`.
    /// Resolve the directory's own main-repository root and branch, or neither
    /// outside Git, without changing the room pin or session.
    pub fn at_launch_dir(&self, dir: &Path) -> Result<ResolvedWorkspace> {
        let (cwd_project_root, worktree_branch) = match resolve_git(dir)? {
            Some((root, _, branch)) => (Some(root), branch),
            None => (None, None),
        };
        Ok(Self {
            cwd_project_root,
            worktree_root: dir.to_path_buf(),
            worktree_branch,
            ..self.clone()
        })
    }

    /// The repository launch-created worktrees belong to. A participant may
    /// keep coordinating through a pinned room while its cwd names another
    /// repository; outside Git, creation falls back to the room root.
    pub fn launch_repo_root(&self) -> &Path {
        self.cwd_project_root
            .as_deref()
            .unwrap_or(&self.project_root)
    }
}

/// A workspace discovered by scanning the state dir, paired with the mux session
/// it was last started under. Read straight from `workspace.json`, so it needs
/// neither a cwd nor a running session — the cwd-independent basis shared by
/// `rimz list` and the user-wide `rimz reload`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct KnownWorkspace {
    pub workspace_id: WorkspaceId,
    pub dir_name: crate::ids::WorkspaceDirName,
    pub project_root: PathBuf,
    pub session_name: String,
    pub root_class: RootClass,
    pub rimz_bin: Option<PathBuf>,
    pub updated_at: jiff::Timestamp,
}

/// Every workspace with a readable, current `workspace.json` under the state dir,
/// deduplicated by session name with the newest record winning. A directory
/// missing its record is skipped quietly (half-removed or never finished); a
/// record that exists but won't parse is logged and skipped. A stale record whose
/// canonical project root now maps to another workspace id is skipped so
/// maintenance commands operate on the current workspace record only. Errors only
/// when the state root itself cannot be read.
pub fn known_workspaces() -> io::Result<Vec<KnownWorkspace>> {
    known_workspaces_under(&crate::disk::paths::workspaces_dir())
}

/// [`known_workspaces`] over an explicit state root, for tests against a tempdir.
pub fn known_workspaces_under(workspaces_root: &Path) -> io::Result<Vec<KnownWorkspace>> {
    known_workspaces_in(workspaces_root, true)
}

/// The same census without record repairs or workspace locks.
pub fn known_workspaces_read_only() -> io::Result<Vec<KnownWorkspace>> {
    known_workspaces_read_only_under(&crate::disk::paths::workspaces_dir())
}

/// [`known_workspaces_read_only`] over an explicit state root.
pub(crate) fn known_workspaces_read_only_under(
    workspaces_root: &Path,
) -> io::Result<Vec<KnownWorkspace>> {
    known_workspaces_in(workspaces_root, false)
}

fn known_workspaces_in(workspaces_root: &Path, repair: bool) -> io::Result<Vec<KnownWorkspace>> {
    let entries = match std::fs::read_dir(workspaces_root) {
        Ok(entries) => entries,
        Err(err) if err.kind() == io::ErrorKind::NotFound => return Ok(Vec::new()),
        Err(err) => return Err(err),
    };
    let mut by_session: BTreeMap<String, KnownWorkspaceCandidate> = BTreeMap::new();
    for entry in entries {
        let path = entry?.path();
        if !path.is_dir() {
            continue;
        }
        let Some(name) = path.file_name().and_then(OsStr::to_str) else {
            continue;
        };
        let Some(dir_name) = crate::ids::WorkspaceDirName::parse(name) else {
            continue;
        };
        let record_path = path.join("workspace.json");
        match record::read(&record_path) {
            Ok(record) => {
                let paths = crate::disk::paths::StatePaths::under_named(
                    record.workspace_id.clone(),
                    dir_name.clone(),
                    workspaces_root.parent().ok_or_else(|| {
                        io::Error::new(
                            io::ErrorKind::InvalidInput,
                            "workspace directory has no home",
                        )
                    })?,
                );
                let Some(candidate) =
                    normalize_known_workspace_record(dir_name, &paths, record, repair)
                else {
                    continue;
                };
                by_session
                    .entry(candidate.workspace.session_name.clone())
                    .and_modify(|current| {
                        if candidate.updated_at > current.updated_at {
                            *current = candidate.clone();
                        }
                    })
                    .or_insert(candidate);
            }
            // A dir without a record isn't a usable workspace: an unroomed
            // project's loop dir stays unrecorded on purpose, and `rimz gc`
            // reaps one only while it holds no history. A record that won't
            // parse is a real anomaly — surface it.
            Err(WorkspaceRecordErr::Io { source, .. })
                if source.kind() == io::ErrorKind::NotFound => {}
            Err(err) => {
                tracing::warn!(workspace = %dir_name, error = %err, "skipping workspace with unreadable record");
            }
        }
    }
    Ok(by_session
        .into_values()
        .map(|candidate| candidate.workspace)
        .collect())
}

#[derive(Clone)]
struct KnownWorkspaceCandidate {
    workspace: KnownWorkspace,
    updated_at: jiff::Timestamp,
}

fn normalize_known_workspace_record(
    dir_name: crate::ids::WorkspaceDirName,
    paths: &crate::disk::paths::StatePaths,
    mut record: WorkspaceRecord,
    repair: bool,
) -> Option<KnownWorkspaceCandidate> {
    let record_path = &paths.workspace_record;
    let workspace_id = record.workspace_id.clone();
    if !dir_name.may_name(&workspace_id) {
        tracing::warn!(workspace = %workspace_id, directory = %dir_name, "skipping workspace record whose id does not match its directory");
        return None;
    }
    if let Ok(project_root) = record.project_root.canonicalize() {
        let canonical_id = WorkspaceId::from_project_root(&project_root);
        if canonical_id != workspace_id {
            tracing::debug!(
                workspace = %workspace_id,
                canonical_workspace = %canonical_id,
                path = %record_path.display(),
                "skipping stale workspace record whose canonical root belongs to another workspace",
            );
            return None;
        }

        if repair && record.project_root != project_root {
            // Enumeration never waits on a writer (which may itself be enumerating).
            // Re-read under the lock so repairs preserve concurrent account switches.
            match crate::disk::lock::WorkspaceLock::try_acquire(&paths.workspace_lock) {
                Ok(Some(_guard)) => {
                    record = record::read(record_path).ok()?;
                    record.project_root = project_root.clone();
                    if let Err(err) = record::write(paths, &record) {
                        tracing::warn!(path = %record_path.display(), error = %err, "repairing workspace record failed; using repaired value in memory");
                    }
                }
                Ok(None) => {}
                Err(err) => tracing::warn!(error = %err, "skipping workspace record repair"),
            }
        }
        record.project_root = project_root;
    }

    Some(KnownWorkspaceCandidate {
        workspace: KnownWorkspace {
            workspace_id,
            dir_name,
            project_root: record.project_root,
            session_name: record.session_name,
            root_class: record.root_class,
            rimz_bin: record.rimz_bin,
            updated_at: record.updated_at,
        },
        updated_at: record.updated_at,
    })
}

/// Resolve the room-owning RimZ binary used by session-local helpers.
///
/// Prefer the stable workspace link because Zellij's immutable new-tab
/// template and long-lived presence plugin outlast swept build generations.
/// Legacy rooms without that link use their recorded build while it exists,
/// then fall back to the current executable.
pub(crate) fn resolve_recorded_rimz_bin(
    workspace_id: &WorkspaceId,
    recorded: Option<&Path>,
) -> PathBuf {
    if let Ok(paths) = crate::disk::paths::StatePaths::for_workspace(workspace_id.clone())
        && paths.room_bin.is_file()
    {
        return paths.room_bin;
    }
    match recorded {
        Some(path) if path.is_file() => path.to_path_buf(),
        Some(path) => {
            tracing::debug!(
                rimz_bin = %path.display(),
                "recorded RimZ binary is unavailable; falling back to current executable",
            );
            crate::proc::rimz_exe()
        }
        None => crate::proc::rimz_exe(),
    }
}

/// Return the room's stable `room_bin` path when this process is running a
/// staged build under `<rimz_home>/builds/` and `RIMZ_BIN` is unset.
///
/// Both the `RIMZ_BIN` check and the staged-path test run before workspace
/// state paths are derived, so non-staged binaries (installed, `target/`, or
/// an explicit branch binary) and processes with `RIMZ_BIN` set read no
/// workspace directory. The returned path is not required to exist yet:
/// `agents exec` registers it once at entry for `proc::rimz_exe` to check on
/// each fallback call, while `park` checks `is_file()` before freezing it into
/// stored handoff helper paths.
pub fn staged_room_bin(workspace_id: &WorkspaceId) -> Option<PathBuf> {
    let rimz_bin_env = crate::disk::paths::env_path("RIMZ_BIN");
    let home = crate::disk::paths::rimz_home();
    let builds_dir = crate::disk::paths::builds_dir_under(&home);
    let current_exe = std::env::current_exe().ok();
    staged_room_bin_with(
        rimz_bin_env.as_deref(),
        current_exe.as_deref(),
        &builds_dir,
        || {
            crate::disk::paths::StatePaths::under(workspace_id.clone(), &home)
                .ok()
                .map(|paths| paths.room_bin)
        },
    )
}

fn staged_room_bin_with(
    rimz_bin_env: Option<&Path>,
    current_exe: Option<&Path>,
    builds_dir: &Path,
    derive_room_bin: impl FnOnce() -> Option<PathBuf>,
) -> Option<PathBuf> {
    if rimz_bin_env.is_some() {
        return None;
    }
    let exe = current_exe?;
    if !is_under_builds_dir(exe, builds_dir) {
        return None;
    }
    derive_room_bin()
}

fn is_under_builds_dir(exe: &Path, builds_dir: &Path) -> bool {
    let builds = canonicalize_existing_prefix(builds_dir);
    let exe = canonicalize_existing_prefix(exe);
    exe != builds && exe.starts_with(&builds)
}

fn canonicalize_existing_prefix(path: &Path) -> PathBuf {
    let mut missing = Vec::new();
    let mut current = path;
    loop {
        if let Ok(mut canonical) = current.canonicalize() {
            for component in missing.into_iter().rev() {
                canonical.push(component);
            }
            return canonical;
        }
        let Some(name) = current.file_name() else {
            return path.to_path_buf();
        };
        missing.push(name);
        let Some(parent) = current.parent() else {
            return path.to_path_buf();
        };
        current = parent;
    }
}

/// Markers that signal "this directory is a project root" for non-git projects.
const PROJECT_MARKERS: &[&str] = &[
    "Cargo.toml",
    "package.json",
    "pyproject.toml",
    "go.mod",
    "flake.nix",
    "deno.json",
    "bun.lock",
    "pnpm-workspace.yaml",
    ".rimz/config.toml",
    ".hg",
    ".svn",
];

pub struct WorkspaceResolver;

/// Who is resolving: a command choosing a room, or one participating in the
/// room it already lives in.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum ResolveMode {
    /// Room choice (`rimz start`/`attach`, maintenance): the static ladder
    /// only, so a deliberate per-repo room can be created from inside a
    /// parent room. The directory tier accepts any directory.
    Create,
    /// Room participation (hooks, statusline, the mod feed): the
    /// session's env pin wins over the static ladder, so a pane's writes land
    /// in the room it lives in. Identity never refuses for lack of a room: it falls back to the static ladder. The participant store door, not the resolver, checks room existence.
    Participate,
    /// Daemon-owned hook participation: the shared daemon's environment may
    /// belong to an unrelated room, so only a recovered sibling pin precedes
    /// the static ladder. An explicit root still wins. Identity never refuses for lack of a room, like [`Self::Participate`].
    ParticipateDaemon,
}

/// Process-environment lookup, injected so the pin and `$HOME` reads unit-test
/// without mutating real env (which the workspace's `unsafe_code` deny rules out anyway).
type EnvReader<'a> = &'a dyn Fn(&str) -> Option<std::ffi::OsString>;

/// Verified pin roots harvested from sibling agent processes at a cwd,
/// injected like `EnvReader` so recovery unit-tests without `/proc`. The
/// caller owns process discovery and per-candidate verification
/// ([`verify_pin`]); the resolver owns the agreement rule.
type PinScan<'a> = &'a dyn Fn(&Path) -> Vec<PathBuf>;

/// The no-op scan every pin-recovery-free resolution passes.
const NO_SCAN: PinScan<'static> = &|_| Vec::new();

impl WorkspaceResolver {
    /// Resolve a room choice using an explicit RimZ home for fixture isolation.
    #[cfg(feature = "testkit")]
    pub fn resolve_under(
        start: impl AsRef<Path>,
        root_override: Option<PathBuf>,
        home: &Path,
    ) -> Result<ResolvedWorkspace> {
        Self::resolve_with_home(
            ResolveMode::Create,
            start.as_ref(),
            root_override,
            &|key: &str| std::env::var_os(key),
            NO_SCAN,
            home,
        )
    }

    /// Resolve a room choice from a starting path. `root_override` corresponds
    /// to the `--root` CLI flag and `[workspace] root` in `.rimz/config.toml`.
    ///
    /// Ignores the pane's room pin: it answers "which room would a start here
    /// create", not "which room am I in". To read the caller's current room,
    /// use [`Self::resolve_participant`].
    pub fn resolve(
        start: impl AsRef<Path>,
        root_override: Option<PathBuf>,
    ) -> Result<ResolvedWorkspace> {
        Self::resolve_with(
            ResolveMode::Create,
            start.as_ref(),
            root_override,
            &|key: &str| std::env::var_os(key),
            NO_SCAN,
        )
    }

    /// Resolve the project root recorded by durable state. Persisted roots can
    /// outlive their directory, so a vanished path is normalized lexically
    /// instead of being treated as a new room precondition.
    pub fn persisted_project_root(root: impl AsRef<Path>) -> Result<PathBuf> {
        let root = root.as_ref();
        if root.exists() {
            return Self::resolve(root, None).map(|workspace| workspace.project_root);
        }
        normalized_root(root.to_path_buf())
    }

    /// Resolve on behalf of a participant in a live room: the session's
    /// verified env pin ([`ENV_WORKSPACE_ID`]/[`ENV_PROJECT_ROOT`]) beats the
    /// static ladder; an explicit `root_override` beats both.
    ///
    /// Every room pane exports that pin, so a `rimz` child that acts on an object
    /// of another room passes `--root <that room's root>`, or removes both
    /// variables when it must keep a checkout of its own.
    pub fn resolve_participant(
        start: impl AsRef<Path>,
        root_override: Option<PathBuf>,
    ) -> Result<ResolvedWorkspace> {
        Self::resolve_with(
            ResolveMode::Participate,
            start.as_ref(),
            root_override,
            &|key: &str| std::env::var_os(key),
            NO_SCAN,
        )
    }

    /// [`Self::resolve_participant`] with sibling-pin recovery for a pane-owned
    /// hook. The verified env pin still wins; otherwise `scan` recovers the
    /// pin from sibling agent processes at the hook's cwd, adopted only when
    /// every verified candidate names one root. The static ladder remains the
    /// floor.
    pub fn resolve_participant_with_pin_recovery(
        start: impl AsRef<Path>,
        root_override: Option<PathBuf>,
        scan: PinScan,
    ) -> Result<ResolvedWorkspace> {
        Self::resolve_with(
            ResolveMode::Participate,
            start.as_ref(),
            root_override,
            &|key: &str| std::env::var_os(key),
            scan,
        )
    }

    /// Resolve a daemon-owned hook without consulting its ambient env pin.
    /// The shared daemon's environment belongs to its launcher and may carry
    /// a valid pin for an unrelated room. A unanimous recovered sibling pin
    /// wins over the static ladder; an explicit `root_override` wins over both.
    pub fn resolve_daemon_participant_with_pin_recovery(
        start: impl AsRef<Path>,
        root_override: Option<PathBuf>,
        scan: PinScan,
    ) -> Result<ResolvedWorkspace> {
        Self::resolve_with(
            ResolveMode::ParticipateDaemon,
            start.as_ref(),
            root_override,
            &|key: &str| std::env::var_os(key),
            scan,
        )
    }

    /// Resolve a persisted hook using its captured environment, not the drainer's.
    pub fn resolve_hook(
        start: &Path,
        daemon: bool,
        env: &std::collections::BTreeMap<String, String>,
        scan: PinScan,
    ) -> Result<ResolvedWorkspace> {
        Self::resolve_with(
            if daemon {
                ResolveMode::ParticipateDaemon
            } else {
                ResolveMode::Participate
            },
            start,
            None,
            &|key| env.get(key).map(std::ffi::OsString::from),
            scan,
        )
    }

    fn resolve_with(
        mode: ResolveMode,
        start_in: &Path,
        root_override: Option<PathBuf>,
        env: EnvReader,
        scan: PinScan,
    ) -> Result<ResolvedWorkspace> {
        Self::resolve_with_home(
            mode,
            start_in,
            root_override,
            env,
            scan,
            &crate::disk::paths::rimz_home(),
        )
    }

    fn resolve_with_home(
        mode: ResolveMode,
        start_in: &Path,
        root_override: Option<PathBuf>,
        env: EnvReader,
        scan: PinScan,
        home: &Path,
    ) -> Result<ResolvedWorkspace> {
        let start = start_in
            .canonicalize()
            .unwrap_or_else(|_| start_in.to_path_buf());

        let (project_root, cwd_project_root, worktree_root, root_class, worktree_branch) =
            if let Some(root) = root_override {
                let root = root.canonicalize().unwrap_or(root);
                let class = classify_root(&root, home)?;
                let cwd_project_root = (class == RootClass::Repo).then(|| root.clone());
                let branch = if class == RootClass::Repo {
                    current_branch(&root)?
                } else {
                    None
                };
                (root.clone(), cwd_project_root, root, class, branch)
            } else if mode == ResolveMode::Create && !start.exists() {
                return Err(WorkspaceErr::Resolve {
                    path: start_in.to_path_buf(),
                    reason: "the path does not exist; check the path or create the directory first"
                        .to_owned(),
                });
            } else if let Some(pinned) = match mode {
                ResolveMode::Create => None,
                ResolveMode::Participate => {
                    read_verified_pin(env).or_else(|| recover_pinned_root(&start, scan))
                }
                ResolveMode::ParticipateDaemon => recover_pinned_root(&start, scan),
            } {
                // The pane lives in a session that already chose a root; the cwd
                // still names the worktree the participant works in, for grouping.
                let (cwd_project_root, worktree_root, branch) = match resolve_git(&start)? {
                    Some((project, worktree, branch)) => (Some(project), worktree, branch),
                    None => {
                        let root = resolve_marker(&start, home).unwrap_or_else(|| start.clone());
                        // Marker discovery can cross a Git discovery ceiling.
                        let branch = if root != start {
                            current_branch(&root)?
                        } else {
                            None
                        };
                        (None, root, branch)
                    }
                };
                let class = if cwd_project_root.as_ref() == Some(&pinned) {
                    RootClass::Repo
                } else {
                    classify_root(&pinned, home)?
                };
                (pinned, cwd_project_root, worktree_root, class, branch)
            } else if let Some((project_root, worktree_root, branch)) = resolve_git(&start)? {
                (
                    project_root.clone(),
                    Some(project_root),
                    worktree_root,
                    RootClass::Repo,
                    branch,
                )
            } else if let Some(marker) = resolve_marker(&start, home) {
                let branch = if marker != start {
                    current_branch(&marker)?
                } else {
                    None
                };
                (marker.clone(), None, marker, RootClass::Marker, branch)
            } else {
                (
                    start.clone(),
                    None,
                    start.clone(),
                    RootClass::Directory,
                    None,
                )
            };
        let project_root = normalized_root(project_root)?;
        let cwd_project_root = cwd_project_root.map(normalized_root).transpose()?;
        let worktree_root = normalized_root(worktree_root)?;

        let workspace_id = WorkspaceId::from_project_root(&project_root);
        let paths = crate::StatePaths::for_project_root_under(&project_root, home)?;
        let session_name = recorded_session_name(&paths, mode);

        Ok(ResolvedWorkspace {
            workspace_id,
            project_root,
            cwd_project_root,
            root_class,
            worktree_root,
            worktree_branch,
            session_name,
            mux_hint: None,
        })
    }
}

/// Absolute, `.`/`..`-free root: canonicalize when the path exists, else
/// absolutize against the cwd and fold components lexically, so the identity
/// hash and the persisted record never see a relative or dotted path.
///
/// Resolving a relative root needs the process cwd. When that cwd has been
/// unlinked — a deleted worktree, a swept tempdir — `canonicalize` and
/// `current_dir` fail together, so this refuses instead of folding the
/// surviving `.` into an empty path. An empty root hashes to one shared
/// identity, which would collapse unrelated projects into a single store.
fn normalized_root(root: PathBuf) -> Result<PathBuf> {
    if let Ok(root) = root.canonicalize() {
        return Ok(root);
    }
    let abs = if root.is_absolute() {
        root
    } else {
        let cwd = std::env::current_dir().map_err(|err| WorkspaceErr::Resolve {
            path: root.clone(),
            reason: format!(
                "the current directory is unreadable ({err}); \
                 re-run from an existing directory or pass --root <path>"
            ),
        })?;
        cwd.join(&root)
    };
    let normalized = crate::utils::path::normalize_path_lexical(&abs);
    if normalized.as_os_str().is_empty() || !normalized.is_absolute() {
        return Err(WorkspaceErr::Resolve {
            path: abs,
            reason: "it did not normalize to an absolute path".to_owned(),
        });
    }
    Ok(normalized)
}

/// Read and verify the session's identity pin from the participant's own
/// environment. `None` silently falls through to recovery or the ladder.
fn read_verified_pin(env: EnvReader) -> Option<PathBuf> {
    let id = env(ENV_WORKSPACE_ID)?.to_string_lossy().into_owned();
    let root = PathBuf::from(env(ENV_PROJECT_ROOT)?);
    verify_pin(&id, &root)
}

/// Verify one identity pin: `None` unless the id parses, the root exists, and
/// the id is the hash of that root, so a stale or corrupt pin never misroutes
/// a write into the wrong store. The single validation path for the env pin
/// and every sibling-process candidate a `PinScan` yields.
pub fn verify_pin(id: &str, root: &Path) -> Option<PathBuf> {
    let Ok(id) = WorkspaceId::parse(id) else {
        tracing::warn!(pin = %id, "ignoring unparseable workspace pin");
        return None;
    };
    let Ok(root) = root.canonicalize() else {
        tracing::warn!(pin = %id, root = %root.display(), "ignoring workspace pin with a vanished root");
        return None;
    };
    if WorkspaceId::from_project_root(&root) != id {
        tracing::warn!(pin = %id, root = %root.display(), "ignoring workspace pin whose id does not hash from its root");
        return None;
    }
    Some(root)
}

/// Recover the pin from sibling agent processes when the participant cannot
/// use its own environment. Adopts the root iff every verified candidate names
/// the same one; an empty or split scan falls through to the static ladder.
fn recover_pinned_root(start: &Path, scan: PinScan) -> Option<PathBuf> {
    let mut roots = scan(start);
    roots.sort();
    roots.dedup();
    match roots.as_slice() {
        [] => None,
        [root] => Some(root.clone()),
        _ => {
            tracing::warn!(
                cwd = %start.display(),
                candidates = roots.len(),
                "ignoring sibling pins that disagree on the room"
            );
            None
        }
    }
}

/// Classify a root that resolution did not derive itself (an explicit
/// `--root`, the env pin): the richest tier the directory satisfies.
fn classify_root(root: &Path, home: &Path) -> Result<RootClass> {
    if git_output(root, ["rev-parse", "--show-toplevel"])?.is_some() {
        return Ok(RootClass::Repo);
    }
    if has_project_marker(root, home) {
        return Ok(RootClass::Marker);
    }
    Ok(RootClass::Directory)
}

/// Resolve the main-repository root shared by a directory's linked worktrees.
pub(crate) fn main_repo_root(start: &Path) -> Result<Option<PathBuf>> {
    Ok(resolve_git(start)?.map(|(root, _, _)| root))
}

fn resolve_git(start: &Path) -> Result<Option<(PathBuf, PathBuf, Option<String>)>> {
    let with_branch = git_output(
        start,
        [
            "rev-parse",
            "--show-toplevel",
            "--git-common-dir",
            "--abbrev-ref",
            "HEAD",
        ],
    )?;
    let output = match with_branch.as_ref() {
        Some(output) => Some(output.clone()),
        None => git_output(start, ["rev-parse", "--show-toplevel", "--git-common-dir"])?,
    };
    let Some(output) = output else {
        return Ok(None);
    };
    let lines: Vec<_> = output.lines().collect();
    let (worktree, common_dir, branch) = match lines.as_slice() {
        [worktree, common_dir, branch] if with_branch.is_some() => (
            worktree.trim().to_owned(),
            common_dir.trim().to_owned(),
            (*branch != "HEAD")
                .then(|| branch.trim().to_owned())
                .filter(|branch| !branch.is_empty()),
        ),
        [worktree, common_dir] if with_branch.is_none() => (
            worktree.trim().to_owned(),
            common_dir.trim().to_owned(),
            None,
        ),
        _ => {
            // Newlines in a root make the combined output ambiguous; retain the old probes.
            let Some(worktree) = git_output(start, ["rev-parse", "--show-toplevel"])? else {
                return Ok(None);
            };
            let common_dir =
                git_output(start, ["rev-parse", "--git-common-dir"])?.ok_or_else(|| {
                    WorkspaceErr::Resolve {
                        path: start.to_path_buf(),
                        reason: "git common dir not found".to_owned(),
                    }
                })?;
            let branch = current_branch(Path::new(&worktree))?;
            (worktree, common_dir, branch)
        }
    };
    let worktree_root = PathBuf::from(worktree);
    let common_dir_path = PathBuf::from(common_dir);
    let common_dir_abs = if common_dir_path.is_absolute() {
        common_dir_path
    } else {
        start.join(common_dir_path)
    };
    let common_dir_abs = common_dir_abs.canonicalize().unwrap_or(common_dir_abs);

    let project_root = if common_dir_abs.file_name() == Some(OsStr::new(".git")) {
        common_dir_abs
            .parent()
            .map(Path::to_path_buf)
            .ok_or_else(|| WorkspaceErr::Resolve {
                path: start.to_path_buf(),
                reason: "git common dir has no parent".to_owned(),
            })?
    } else {
        // Worktree common-dir lives at `<repo>/.git/worktrees/<name>` or similar;
        // walk up until we find the repo root (parent of `.git`).
        common_dir_abs
            .ancestors()
            .find_map(|p| {
                let candidate = p.file_name();
                if candidate == Some(OsStr::new(".git")) {
                    p.parent().map(Path::to_path_buf)
                } else {
                    None
                }
            })
            .unwrap_or_else(|| worktree_root.clone())
    };

    Ok(Some((project_root, worktree_root, branch)))
}

fn git_output<const N: usize>(cwd: &Path, args: [&str; N]) -> Result<Option<String>> {
    let output = match crate::proc::git_command(cwd).args(args).output() {
        Ok(output) => output,
        Err(err) if err.kind() == io::ErrorKind::NotFound => return Ok(None),
        Err(err) => return Err(err.into()),
    };
    if !output.status.success() {
        return Ok(None);
    }
    let text = String::from_utf8_lossy(&output.stdout).trim().to_owned();
    if text.is_empty() {
        Ok(None)
    } else {
        Ok(Some(text))
    }
}

fn current_branch(worktree_root: &Path) -> Result<Option<String>> {
    let Some(branch) = git_output(worktree_root, ["rev-parse", "--abbrev-ref", "HEAD"])? else {
        return Ok(None);
    };
    if branch == "HEAD" || branch.is_empty() {
        Ok(None)
    } else {
        Ok(Some(branch))
    }
}

fn resolve_marker(start: &Path, home: &Path) -> Option<PathBuf> {
    start
        .ancestors()
        .find(|dir| has_project_marker(dir, home))
        .map(Path::to_path_buf)
}

fn has_project_marker(dir: &Path, home: &Path) -> bool {
    PROJECT_MARKERS.iter().any(|marker| {
        dir.join(marker).exists()
            && !(marker.starts_with(".rimz/") && crate::disk::paths::holds_rimz_home(dir, home))
    })
}

fn recorded_session_name(paths: &crate::StatePaths, mode: ResolveMode) -> String {
    match record::read_optional(&paths.workspace_record) {
        Ok(Some(record)) => return record.session_name,
        Ok(None) => {}
        Err(err) if mode == ResolveMode::Create => {
            tracing::warn!(path = %paths.workspace_record.display(), error = %err, "could not read room session name; using state directory name")
        }
        Err(err) => {
            tracing::debug!(path = %paths.workspace_record.display(), error = %err, "could not read room session name; using state directory name")
        }
    }
    paths.dir_name.as_str().to_owned()
}

#[cfg(test)]
mod tests;
