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

type Result<T> = std::result::Result<T, WorkspaceErr>;

pub const ENV_WORKSPACE_ID: &str = "RIMZ_WORKSPACE_ID";
pub const ENV_PROJECT_ROOT: &str = "RIMZ_PROJECT_ROOT";

pub const ENV_CHANNEL: &str = "RIMZ_CHANNEL";
pub const ENV_WORKTREE_PATH: &str = "RIMZ_WORKTREE_PATH";

pub fn pin_env(workspace_id: &WorkspaceId, project_root: &Path) -> BTreeMap<String, String> {
    BTreeMap::from([
        (ENV_WORKSPACE_ID.to_owned(), workspace_id.to_string()),
        (
            ENV_PROJECT_ROOT.to_owned(),
            project_root.display().to_string(),
        ),
    ])
}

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

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum RootClass {
    Repo,
    Marker,
    Directory,
}

impl RootClass {
    pub fn label(self) -> &'static str {
        match self {
            Self::Repo => "repo",
            Self::Marker => "marker",
            Self::Directory => "directory",
        }
    }
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct ResolvedWorkspace {
    pub workspace_id: WorkspaceId,
    pub project_root: PathBuf,
    pub cwd_project_root: Option<PathBuf>,
    pub root_class: RootClass,
    pub worktree_root: PathBuf,
    pub worktree_branch: Option<String>,
    pub session_name: String,
    pub mux_hint: Option<MuxName>,
}

impl ResolvedWorkspace {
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

    pub fn launch_repo_root(&self) -> &Path {
        self.cwd_project_root
            .as_deref()
            .unwrap_or(&self.project_root)
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct KnownWorkspace {
    pub workspace_id: WorkspaceId,
    pub dir_name: crate::ids::WorkspaceDirName,
    pub project_root: PathBuf,
    pub session_name: String,
    pub rimz_bin: Option<PathBuf>,
    pub updated_at: jiff::Timestamp,
}

pub fn known_workspaces() -> io::Result<Vec<KnownWorkspace>> {
    known_workspaces_under(&crate::disk::paths::workspaces_dir())
}

pub fn known_workspaces_under(workspaces_root: &Path) -> io::Result<Vec<KnownWorkspace>> {
    known_workspaces_in(workspaces_root, true)
}

pub fn known_workspaces_read_only() -> io::Result<Vec<KnownWorkspace>> {
    known_workspaces_read_only_under(&crate::disk::paths::workspaces_dir())
}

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
    let mut by_session: BTreeMap<String, KnownWorkspace> = BTreeMap::new();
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
                let Some(workspace) =
                    normalize_known_workspace_record(dir_name, &paths, record, repair)
                else {
                    continue;
                };
                match by_session.entry(workspace.session_name.clone()) {
                    std::collections::btree_map::Entry::Vacant(entry) => {
                        entry.insert(workspace);
                    }
                    std::collections::btree_map::Entry::Occupied(mut entry) => {
                        let incumbent = entry.get();
                        if (
                            workspace.updated_at,
                            workspace.workspace_id.as_str(),
                            workspace.dir_name.as_str(),
                        ) > (
                            incumbent.updated_at,
                            incumbent.workspace_id.as_str(),
                            incumbent.dir_name.as_str(),
                        ) {
                            entry.insert(workspace);
                        }
                    }
                }
            }
            Err(WorkspaceRecordErr::Io { source, .. })
                if source.kind() == io::ErrorKind::NotFound => {}
            Err(err) => {
                tracing::warn!(workspace = %dir_name, error = %err, "skipping workspace with unreadable record");
            }
        }
    }
    Ok(by_session.into_values().collect())
}

fn normalize_known_workspace_record(
    dir_name: crate::ids::WorkspaceDirName,
    paths: &crate::disk::paths::StatePaths,
    mut record: WorkspaceRecord,
    repair: bool,
) -> Option<KnownWorkspace> {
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
            match crate::disk::lock::WorkspaceLock::try_acquire(&paths.workspace_lock) {
                Ok(Some(_guard)) => match record::read(record_path) {
                    Ok(mut fresh) => {
                        if fresh.workspace_id != workspace_id {
                            tracing::warn!(workspace = %fresh.workspace_id, directory = %dir_name, "skipping workspace record whose id does not match its directory");
                            return None;
                        }
                        if let Ok(fresh_canonical) = fresh.project_root.canonicalize() {
                            let fresh_id = WorkspaceId::from_project_root(&fresh_canonical);
                            if fresh_id != workspace_id {
                                tracing::debug!(
                                    workspace = %workspace_id,
                                    canonical_workspace = %fresh_id,
                                    path = %record_path.display(),
                                    "skipping stale workspace record whose canonical root belongs to another workspace",
                                );
                                return None;
                            }
                            if fresh.project_root != fresh_canonical {
                                fresh.project_root = fresh_canonical;
                                if let Err(err) = record::write(paths, &fresh) {
                                    tracing::warn!(path = %record_path.display(), error = %err, "repairing workspace record failed; using repaired value in memory");
                                }
                            }
                        }
                        record = fresh;
                    }
                    Err(record::WorkspaceRecordErr::Io { source, .. })
                        if source.kind() == std::io::ErrorKind::NotFound =>
                    {
                        return None;
                    }
                    Err(err) => {
                        tracing::debug!(path = %record_path.display(), error = %err, "re-reading workspace record under lock failed; using pre-lock record");
                        record.project_root = project_root;
                    }
                },
                Ok(None) => {
                    record.project_root = project_root;
                }
                Err(err) => {
                    tracing::warn!(error = %err, "skipping workspace record repair");
                    record.project_root = project_root;
                }
            }
        } else {
            record.project_root = project_root;
        }
    }

    Some(KnownWorkspace {
        workspace_id,
        dir_name,
        project_root: record.project_root,
        session_name: record.session_name,
        rimz_bin: record.rimz_bin,
        updated_at: record.updated_at,
    })
}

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

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum ResolveMode {
    Create,
    Participate,
    ParticipateDaemon,
}

type EnvReader<'a> = &'a dyn Fn(&str) -> Option<std::ffi::OsString>;

type PinScan<'a> = &'a dyn Fn(&Path) -> Vec<PathBuf>;

const NO_SCAN: PinScan<'static> = &|_| Vec::new();

impl WorkspaceResolver {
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
            &|key: &str| crate::utils::env::var_os(key),
            NO_SCAN,
            home,
        )
    }

    pub fn resolve(
        start: impl AsRef<Path>,
        root_override: Option<PathBuf>,
    ) -> Result<ResolvedWorkspace> {
        Self::resolve_with(
            ResolveMode::Create,
            start.as_ref(),
            root_override,
            &|key: &str| crate::utils::env::var_os(key),
            NO_SCAN,
        )
    }

    pub fn persisted_project_root(root: impl AsRef<Path>) -> Result<PathBuf> {
        let root = root.as_ref();
        if root.exists() {
            return Self::resolve(root, None).map(|workspace| workspace.project_root);
        }
        normalized_root(root.to_path_buf())
    }

    pub fn resolve_participant(
        start: impl AsRef<Path>,
        root_override: Option<PathBuf>,
    ) -> Result<ResolvedWorkspace> {
        Self::resolve_with(
            ResolveMode::Participate,
            start.as_ref(),
            root_override,
            &|key: &str| crate::utils::env::var_os(key),
            NO_SCAN,
        )
    }

    pub fn resolve_participant_with_pin_recovery(
        start: impl AsRef<Path>,
        root_override: Option<PathBuf>,
        scan: PinScan,
    ) -> Result<ResolvedWorkspace> {
        Self::resolve_with(
            ResolveMode::Participate,
            start.as_ref(),
            root_override,
            &|key: &str| crate::utils::env::var_os(key),
            scan,
        )
    }

    pub fn resolve_daemon_participant_with_pin_recovery(
        start: impl AsRef<Path>,
        root_override: Option<PathBuf>,
        scan: PinScan,
    ) -> Result<ResolvedWorkspace> {
        Self::resolve_with(
            ResolveMode::ParticipateDaemon,
            start.as_ref(),
            root_override,
            &|key: &str| crate::utils::env::var_os(key),
            scan,
        )
    }

    pub fn resolve_hook(
        start: &Path,
        env: &std::collections::BTreeMap<String, String>,
        scan: PinScan,
    ) -> Result<ResolvedWorkspace> {
        Self::resolve_with(
            ResolveMode::Participate,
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
                    verified_env_pin(env).or_else(|| recover_pinned_root(&start, scan))
                }
                ResolveMode::ParticipateDaemon => recover_pinned_root(&start, scan),
            } {
                let (cwd_project_root, worktree_root, branch) = match resolve_git(&start)? {
                    Some((project, worktree, branch)) => (Some(project), worktree, branch),
                    None => {
                        let root = resolve_marker(&start, home).unwrap_or_else(|| start.clone());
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

fn normalized_root(root: PathBuf) -> Result<PathBuf> {
    if let Ok(root) = root.canonicalize() {
        return Ok(root);
    }
    let abs = if root.is_absolute() {
        root
    } else {
        let cwd = crate::utils::env::current_dir().map_err(|err| WorkspaceErr::Resolve {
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

pub fn verified_env_pin<V: AsRef<OsStr>>(env: impl Fn(&str) -> Option<V>) -> Option<PathBuf> {
    let id = env(ENV_WORKSPACE_ID)?;
    let id = id.as_ref().to_string_lossy();
    let root = env(ENV_PROJECT_ROOT)?;
    verify_pin(&id, Path::new(root.as_ref()))
}

pub(crate) fn verify_pin(id: &str, root: &Path) -> Option<PathBuf> {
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

fn classify_root(root: &Path, home: &Path) -> Result<RootClass> {
    if git_output(root, ["rev-parse", "--show-toplevel"])?.is_some() {
        return Ok(RootClass::Repo);
    }
    if has_project_marker(root, home) {
        return Ok(RootClass::Marker);
    }
    Ok(RootClass::Directory)
}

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
    let (project_root, worktree_root) = resolve_git_roots(start, &worktree, &common_dir)?;

    Ok(Some((project_root, worktree_root, branch)))
}

fn resolve_git_roots(start: &Path, worktree: &str, common_dir: &str) -> Result<(PathBuf, PathBuf)> {
    let worktree_root = PathBuf::from(worktree);
    let worktree_root = worktree_root.canonicalize().unwrap_or(worktree_root);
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

    Ok((project_root, worktree_root))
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
