use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};

use crate::agents::ManualSkill;
use crate::config::{Isolation, SkillName};
use crate::disk::paths::StatePaths;
use crate::ids::AgentKind;

mod bind_guard;
#[cfg(target_os = "linux")]
mod linux;
pub mod relay;
mod rewrite;
mod skills;
mod view;

#[cfg(target_os = "linux")]
pub use bind_guard::run_bind_helper;
pub use bind_guard::{BindGuard, BindGuardErr, BindRestore};
pub use rewrite::PlannedCopy;
pub use view::{
    CallerView, HOST_RELAY_ENV, VerifyOutcomeWire, VerifyReplyWire, VerifyRequestWire,
    install_forwarded_session, is_forwarded, map_caller_path, request_forwarded_verify,
};

const SANDBOX_TMP: &str = "/tmp";
const TMP_MOUNTS: [&str; 2] = [SANDBOX_TMP, "/var/tmp"];
const BWRAP_PREFIX: [&str; 7] = [
    "--bind",
    "/",
    "/",
    "--dev-bind",
    "/dev",
    "/dev",
    "--die-with-parent",
];

pub struct TmpView {
    unit_dir: PathBuf,
    sandboxed: bool,
}

impl TmpView {
    pub fn current(isolation: Isolation, owner: Option<&str>, paths: &StatePaths) -> Self {
        Self {
            unit_dir: paths.temp_unit_dir(owner),
            sandboxed: isolation.is_scoped(),
        }
    }

    fn for_unit_dir(unit_dir: PathBuf) -> Self {
        Self {
            unit_dir,
            sandboxed: true,
        }
    }

    fn host_path(&self, agent: &Path) -> PathBuf {
        let agent = crate::utils::path::normalize_path_lexical(agent);
        if !self.sandboxed {
            return agent;
        }
        TMP_MOUNTS
            .iter()
            .find_map(|mount| agent.strip_prefix(mount).ok())
            .map_or_else(
                || agent.clone(),
                |rest| self.unit_dir.join(rest).components().collect(),
            )
    }

    pub fn agent_path(&self, host: &Path) -> PathBuf {
        match host.strip_prefix(&self.unit_dir) {
            Ok(rest) if self.sandboxed => Path::new(SANDBOX_TMP).join(rest).components().collect(),
            _ => host.to_path_buf(),
        }
    }
}

#[derive(Debug, thiserror::Error)]
pub enum SandboxErr {
    #[error("scoped isolation requires Linux; set agents.isolation = \"host\"")]
    UnsupportedOs,
    #[error(
        "scoped isolation needs bwrap on PATH; install bubblewrap or set agents.isolation = \"host\""
    )]
    MissingBwrap,
    #[error(
        "bubblewrap probe failed ({status}): {stderr}; check kernel.unprivileged_userns_clone, user.max_user_namespaces and AppArmor/LSM policy, or set agents.isolation = \"host\""
    )]
    ProbeFailed { status: String, stderr: String },
    #[error("scoped view cannot access {path}: {source}; fix the path before launching")]
    Io {
        path: PathBuf,
        #[source]
        source: std::io::Error,
    },
    #[error(transparent)]
    Path(#[from] crate::disk::paths::PathErr),
    #[error("scoped view requires an absolute UTF-8 path, got {0:?}; use an absolute UTF-8 path")]
    InvalidPath(PathBuf),
    #[error(
        "scoped tmp would hide required path {}; move the working directory or configured root below {}, or set agents.isolation = \"host\"",
        .path.display(),
        .path.display()
    )]
    TmpCollision { path: PathBuf },
    #[error(
        "unknown skill {name:?}; searched {roots:?}; install the skill or remove it from the profile"
    )]
    UnknownSkill { name: String, roots: Vec<PathBuf> },
    #[error(transparent)]
    SkillDiscovery(#[from] crate::agents::skills::SkillErr),
    #[error(
        "skills {listed:?} and {unlisted:?} resolve to {path} but have conflicting invocation policies; list both names or neither in the profile skills list"
    )]
    ConflictingSkillAliases {
        listed: String,
        unlisted: String,
        path: PathBuf,
    },
    #[error("provider {kind} declares no skill root; remove the profile skills list")]
    SkillsNeedRoot { kind: String },
    #[error(
        "provider {kind} has no skill view to withhold the RimZ skills the profile's \
         `capabilities:` list leaves out; launch it at host isolation, or write its `tools:` instead"
    )]
    GrantNeedsView { kind: String },
    #[error("provider {kind} cannot mark skills user-only; remove the profile skills list")]
    ManualSkillsUnsupported { kind: String },
    #[error("invalid profile skills: {0}")]
    Skills(#[from] crate::config::SkillListErr),
    #[error("{0}")]
    InMountView(String),
}

pub struct SkillInputs<'a> {
    pub kind: &'a str,
    pub home: Option<PathBuf>,
    pub manual: ManualSkill,
    pub callable: Option<&'a [SkillName]>,
    pub withheld: &'a [&'a str],
    pub grant: Option<&'a [crate::config::RimzEntry]>,
}

pub struct SandboxInputs<'a> {
    pub env: &'a BTreeMap<String, String>,
    pub cwd: &'a Path,
    pub project_root: &'a Path,
    pub worktree: Option<&'a Path>,
    pub checkout: Option<&'a Path>,
    pub add_dirs: &'a [String],
    pub tmp_dir: &'a Path,
    pub skills_dir: &'a Path,
    pub ssh_config_file: &'a Path,
    pub ssh_config_copies_dir: &'a Path,
    pub provider_home: Option<ProviderHome>,
    pub provider_home_env_keys: &'a [&'a str],
    pub default_home: Option<PathBuf>,
    pub skills: SkillInputs<'a>,
    pub host_mnt_ns: Option<&'a str>,
    pub host_relay: Option<&'a Path>,
}

#[derive(Clone, Debug, PartialEq, Eq, serde::Serialize)]
pub enum EnvPin {
    Set(String),
    Unset,
}

pub struct AccountViewInputs<'a> {
    pub account_dir: &'a Path,
    pub target: &'a Path,
    pub file_binds: &'a [(PathBuf, PathBuf)],
    pub ssh_config_file: &'a Path,
    pub ssh_config_copies_dir: &'a Path,
}

pub struct AccountView {
    pub plan: MountPlan,
    pub ssh_config_copy: Option<PlannedCopy>,
}

pub struct SandboxPlan {
    pub plan: MountPlan,
    pub pins: BTreeMap<String, EnvPin>,
    pub skipped: Vec<SkippedSkill>,
    pub copies: Vec<PlannedCopy>,
    pub ungoverned: Option<(PathBuf, Vec<String>)>,
    tmp_dir: PathBuf,
    file_bind_targets: Vec<PathBuf>,
    guarded_entries: Vec<PathBuf>,
}

impl SandboxPlan {
    pub fn guarded_entries(&self) -> &[PathBuf] {
        &self.guarded_entries
    }
}

#[derive(Debug, serde::Serialize)]
pub struct SkippedSkill {
    pub name: String,
    pub path: PathBuf,
    pub reason: SkipReason,
}

#[derive(Debug, serde::Serialize)]
pub enum SkipReason {
    Unreadable(#[serde(serialize_with = "serialize_io_error")] std::io::Error),
    Metadata(&'static str),
}

fn serialize_io_error<S: serde::Serializer>(
    error: &std::io::Error,
    serializer: S,
) -> Result<S::Ok, S::Error> {
    serializer.collect_str(error)
}

impl std::fmt::Display for SkippedSkill {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "starting without skill {:?}: RimZ cannot ", self.name)?;
        match &self.reason {
            SkipReason::Unreadable(error) => {
                write!(f, "read it ({}: {error})", self.path.display())?;
            }
            SkipReason::Metadata(reason) => {
                write!(
                    f,
                    "yet rewrite its metadata ({}: {reason})",
                    self.path.display()
                )?;
            }
        }
        write!(
            f,
            "; the installed skill is untouched and unaffected skills stay available"
        )
    }
}

pub struct ProviderHome {
    pub source: PathBuf,
    pub target: PathBuf,
    pub file_binds: Vec<(PathBuf, PathBuf)>,
}

struct DirView {
    root: PathBuf,
    entries: BTreeMap<String, DirEntry>,
    shadows: BTreeMap<PathBuf, PathBuf>,
}

struct DirEntry {
    source: PathBuf,
    kind: DirEntryKind,
}

enum DirEntryKind {
    Bind,
    Symlink { target: PathBuf },
}

#[derive(Clone, Debug, PartialEq, Eq, serde::Serialize)]
#[serde(tag = "type", rename_all = "kebab-case")]
pub enum Mount {
    Bind {
        source: PathBuf,
        target: PathBuf,
    },
    RoBind {
        source: PathBuf,
        target: PathBuf,
    },
    #[serde(rename = "ro-bind")]
    RoBindTry {
        source: PathBuf,
        target: PathBuf,
    },
    Tmpfs {
        target: PathBuf,
    },
    Symlink {
        target: PathBuf,
        path: PathBuf,
    },
    RemountRo {
        target: PathBuf,
    },
}

pub struct MountPlan {
    pub mounts: Vec<Mount>,
}

impl MountPlan {
    pub fn host_bound_paths(&self) -> Vec<PathBuf> {
        self.mounts
            .iter()
            .filter_map(|mount| match mount {
                Mount::Bind { source, target }
                | Mount::RoBind { source, target }
                | Mount::RoBindTry { source, target }
                    if source == target =>
                {
                    Some(target.clone())
                }
                _ => None,
            })
            .collect()
    }
}

#[derive(Debug, serde::Serialize)]
pub struct SandboxDiagnostic {
    pub path: Option<PathBuf>,
    pub version: Option<String>,
    pub error: Option<String>,
}

impl SandboxDiagnostic {
    pub fn off_linux() -> Self {
        Self {
            path: None,
            version: None,
            error: Some("scoped isolation needs Linux".into()),
        }
    }
}

pub fn preflight_launch(
    isolation: Isolation,
    kind: &AgentKind,
    skills_configured: bool,
) -> Result<Option<PathBuf>, SandboxErr> {
    if Isolation::process_in_mount_view() {
        return Err(SandboxErr::InMountView(backstop_refusal()));
    }
    if !isolation.is_scoped() {
        return Ok(None);
    }
    if skills_configured
        && crate::agents::find_definition(kind.as_str())
            .is_none_or(|adapter| adapter.manual_skill() == ManualSkill::Unsupported)
    {
        return Err(SandboxErr::ManualSkillsUnsupported {
            kind: kind.to_string(),
        });
    }
    preflight().map(Some)
}

pub fn preflight() -> Result<PathBuf, SandboxErr> {
    #[cfg(target_os = "linux")]
    return linux::probe();
    #[cfg(not(target_os = "linux"))]
    Err(SandboxErr::UnsupportedOs)
}

pub fn backstop_refusal() -> String {
    let command = crate::utils::env::process::args()
        .take(3)
        .collect::<Vec<_>>()
        .join(" ");
    let command = if command.is_empty() {
        "rimz"
    } else {
        command.as_str()
    };
    format!(
        "`{command}` reached launch preflight inside a scoped view; this is a RimZ bug \
         (the command was not forwarded to the host); run it from a room terminal"
    )
}

impl SandboxErr {
    pub fn required_mount_reason(&self) -> String {
        match self {
            Self::UnsupportedOs => "this host is not Linux".into(),
            Self::MissingBwrap => "bwrap is not on PATH; install bubblewrap".into(),
            Self::ProbeFailed { status, stderr } => format!(
                "bubblewrap probe failed ({status}): {stderr}; check kernel.unprivileged_userns_clone, user.max_user_namespaces and AppArmor/LSM policy"
            ),
            other => other.to_string(),
        }
    }
}

impl From<SandboxErr> for crate::blocker::Blocker {
    fn from(error: SandboxErr) -> Self {
        use crate::blocker::Surface;
        let blocker = match error {
            SandboxErr::UnsupportedOs => Self::new("scoped isolation requires Linux"),
            SandboxErr::MissingBwrap => Self::new("scoped isolation needs bwrap on PATH")
                .with_fix("Install bubblewrap", None, Surface::Plain),
            SandboxErr::ProbeFailed { status, stderr } => {
                Self::new(format!("bubblewrap probe failed ({status}): {stderr}")).with_fix(
                    "Check kernel.unprivileged_userns_clone, user.max_user_namespaces and AppArmor/LSM policy",
                    None,
                    Surface::Plain,
                )
            }
            other => return Self::new(other.to_string()),
        };
        blocker.with_fix(
            "Use host isolation",
            Some("rimz config set agents.isolation host".into()),
            Surface::Security,
        )
    }
}

pub fn diagnose() -> SandboxDiagnostic {
    #[cfg(target_os = "linux")]
    return linux::diagnose();
    #[cfg(not(target_os = "linux"))]
    SandboxDiagnostic::off_linux()
}

pub fn apply(plan: &SandboxPlan) -> Result<(), SandboxErr> {
    for copy in &plan.copies {
        rewrite::apply(copy)?;
    }
    for target in &plan.file_bind_targets {
        crate::agents::create_empty_provider_file(target).map_err(|source| SandboxErr::Io {
            path: target.clone(),
            source,
        })?;
    }
    crate::disk::paths::ensure_private_runtime_dir(&plan.tmp_dir)?;
    Ok(())
}

pub fn apply_account_view(view: &AccountView) -> Result<(), SandboxErr> {
    if let Some(copy) = &view.ssh_config_copy {
        rewrite::apply(copy)?;
    }
    Ok(())
}

fn check_file_bind_target(target: &Path) -> Result<(), SandboxErr> {
    match std::fs::symlink_metadata(target) {
        Ok(meta) if meta.is_file() => Ok(()),
        Ok(meta) => Err(SandboxErr::Io {
            path: target.to_path_buf(),
            source: std::io::Error::new(
                std::io::ErrorKind::InvalidInput,
                if meta.is_symlink() {
                    "mounted login file destination is a symlink, not a regular file; replace or remove it"
                } else {
                    "mounted login file destination is not a regular file; replace or remove it"
                },
            ),
        }),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(()),
        Err(source) => Err(SandboxErr::Io {
            path: target.to_path_buf(),
            source,
        }),
    }
}

fn append_file_binds(
    mounts: &mut Vec<Mount>,
    file_binds: &[(PathBuf, PathBuf)],
) -> Result<(), SandboxErr> {
    for (source, target) in file_binds {
        validate_path(source)?;
        validate_path(target)?;
        check_file_bind_target(target)?;
        mounts.push(Mount::Bind {
            source: source.clone(),
            target: target.clone(),
        });
    }
    Ok(())
}

pub fn plan_account_view(inputs: &AccountViewInputs<'_>) -> Result<AccountView, SandboxErr> {
    let mut mounts = Vec::with_capacity(inputs.file_binds.len().max(1));
    if inputs.file_binds.is_empty() {
        validate_path(inputs.account_dir)?;
        validate_path(inputs.target)?;
        mounts.push(Mount::Bind {
            source: inputs.account_dir.to_path_buf(),
            target: inputs.target.to_path_buf(),
        });
    } else {
        append_file_binds(&mut mounts, inputs.file_binds)?;
    }
    let ssh_config_copy = append_ssh_config_mirror(
        &mut mounts,
        inputs.ssh_config_copies_dir,
        inputs.ssh_config_file,
    )?;
    Ok(AccountView {
        plan: MountPlan { mounts },
        ssh_config_copy,
    })
}

fn append_ssh_config_mirror(
    mounts: &mut Vec<Mount>,
    copies_dir: &Path,
    ssh_config_file: &Path,
) -> Result<Option<PlannedCopy>, SandboxErr> {
    let Some((copy, name, target)) = rewrite::plan_ssh_config(copies_dir, ssh_config_file) else {
        return Ok(None);
    };
    validate_path(&copy.target)?;
    validate_path(&target)?;
    mounts.push(Mount::RoBind {
        source: copy.target.join(name),
        target,
    });
    Ok(Some(copy))
}

pub fn plan(inputs: &SandboxInputs<'_>) -> Result<SandboxPlan, SandboxErr> {
    let views = skills::plan(
        inputs.env,
        inputs.skills_dir,
        inputs.checkout.unwrap_or(inputs.cwd),
        &inputs.skills,
    )?;
    let mut mounts = Vec::new();
    let mut required = crate::mux::domain::ProcessDomain::required_paths(inputs.env);
    let mut pins = BTreeMap::new();
    let root_keys = [
        "HOME",
        "RIMZ_HOME",
        "XDG_CONFIG_HOME",
        "XDG_DATA_HOME",
        "XDG_CACHE_HOME",
        "XDG_STATE_HOME",
        "XDG_RUNTIME_DIR",
        "RIMZ_AGENTS_HOME",
    ];
    let pin_keys = root_keys.into_iter().chain(["TMUX", "ZELLIJ_SOCKET_DIR"]);
    for key in pin_keys.chain(inputs.provider_home_env_keys.iter().copied()) {
        pins.insert(
            key.to_owned(),
            inputs
                .env
                .get(key)
                .cloned()
                .map_or(EnvPin::Unset, EnvPin::Set),
        );
    }
    pins.insert("TMPDIR".to_owned(), EnvPin::Set(SANDBOX_TMP.to_owned()));
    for key in [
        crate::child_process::USER_TMPDIR_ENV,
        crate::child_process::TEMP_ROOT_KEYS_ENV,
    ] {
        pins.insert(key.to_owned(), EnvPin::Unset);
    }
    pins.insert(
        "SCCACHE_CLIENT_SIDE".to_owned(),
        EnvPin::Set("1".to_owned()),
    );
    for key in root_keys {
        if let Some(value) = inputs.env.get(key).filter(|value| !value.is_empty()) {
            required.push(PathBuf::from(value));
        }
    }
    required.extend([inputs.cwd.to_path_buf(), inputs.project_root.to_path_buf()]);
    required.extend(inputs.worktree.map(Path::to_path_buf));
    required.extend(inputs.add_dirs.iter().map(PathBuf::from));
    required.extend(inputs.default_home.clone());
    if let Some(relay) = inputs.host_relay {
        validate_path(relay)?;
        if let Some(parent) = relay.parent() {
            required.push(parent.to_path_buf());
        }
    }
    if let Some(home) = &inputs.provider_home
        && home.source.exists()
    {
        validate_path(&home.source)?;
        validate_path(&home.target)?;
        mounts.push(Mount::Bind {
            source: home.source.clone(),
            target: home.target.clone(),
        });
        required.push(home.source.clone());
    }
    required.extend(
        inputs
            .provider_home
            .iter()
            .flat_map(|home| &home.file_binds)
            .filter_map(|(source, _)| source.parent().map(Path::to_path_buf)),
    );
    validate_path(inputs.tmp_dir)?;
    for mount in TMP_MOUNTS {
        mounts.push(Mount::Bind {
            source: inputs.tmp_dir.to_path_buf(),
            target: PathBuf::from(mount),
        });
    }
    let mut reach = BTreeSet::new();
    for path in required {
        validate_path(&path)?;
        let path = crate::utils::path::normalize_path_lexical(&path);
        if TMP_MOUNTS.iter().any(|mount| path == Path::new(mount)) {
            return Err(SandboxErr::TmpCollision { path });
        }
        if TMP_MOUNTS.iter().any(|mount| path.starts_with(mount)) && path.exists() {
            reach.insert(path);
        }
    }
    let mut bound: Vec<PathBuf> = Vec::new();
    for path in reach {
        if bound.iter().any(|parent| path.starts_with(parent)) {
            continue;
        }
        mounts.push(Mount::Bind {
            source: path.clone(),
            target: path.clone(),
        });
        bound.push(path);
    }
    let mut read_only_overlays = BTreeSet::new();
    let provider_homes: Vec<_> = inputs
        .provider_home
        .iter()
        .flat_map(|home| {
            [&home.source, &home.target].into_iter().chain(
                home.file_binds
                    .iter()
                    .flat_map(|(source, target)| [source, target]),
            )
        })
        .chain(inputs.default_home.iter())
        .map(|home| {
            home.canonicalize()
                .unwrap_or_else(|_| crate::utils::path::normalize_path_lexical(home))
        })
        .collect();
    let mut guarded_entries = Vec::new();
    let mut guarded = BTreeSet::new();
    for path in protected_paths(inputs)
        .into_iter()
        .filter(|path| path.exists())
    {
        validate_path(&path)?;
        let resolved = path.canonicalize().unwrap_or_else(|_| path.clone());
        if provider_homes
            .iter()
            .any(|home| resolved.starts_with(home) || home.starts_with(&resolved))
        {
            continue;
        }
        if let Some(view) = views
            .dir
            .as_ref()
            .filter(|view| view.root.starts_with(&resolved))
        {
            mounts.push(Mount::Bind {
                source: path.clone(),
                target: path.clone(),
            });
            read_only_overlays.extend([path, view.root.clone()]);
        } else {
            mounts.push(Mount::RoBindTry {
                source: path.clone(),
                target: path,
            });
            if guarded.insert(resolved.clone()) {
                guarded_entries.push(resolved);
            }
        }
    }
    if let Some(view) = views.dir {
        mounts.push(Mount::Tmpfs {
            target: view.root.clone(),
        });
        for (name, entry) in view.entries {
            let path = view.root.join(name);
            mounts.push(match entry.kind {
                DirEntryKind::Bind => Mount::RoBind {
                    source: entry.source,
                    target: path,
                },
                DirEntryKind::Symlink { target } => Mount::Symlink { target, path },
            });
        }
        for (target, source) in view.shadows {
            mounts.push(Mount::RoBind { source, target });
        }
    }
    mounts.extend(
        read_only_overlays
            .into_iter()
            .map(|target| Mount::RemountRo { target }),
    );
    let mut file_bind_targets = Vec::new();
    if let Some(home) = &inputs.provider_home {
        append_file_binds(&mut mounts, &home.file_binds)?;
        file_bind_targets.extend(home.file_binds.iter().map(|(_, target)| target.clone()));
    }
    let mut copies = views.copies;
    if let Some(copy) = append_ssh_config_mirror(
        &mut mounts,
        inputs.ssh_config_copies_dir,
        inputs.ssh_config_file,
    )? {
        copies.push(copy);
    }
    let plan = MountPlan { mounts };
    pins.insert(
        Isolation::SCOPED_HOST_PATHS_ENV.into(),
        EnvPin::Set(
            // Every identity-bind target is UTF-8 via validate_path or UTF-8 skill names.
            serde_json::to_string(&plan.host_bound_paths())
                .expect("identity bind targets were validated as absolute UTF-8 paths"),
        ),
    );
    pins.insert(
        Isolation::HOST_MNT_NS_ENV.into(),
        inputs
            .host_mnt_ns
            .map_or(EnvPin::Unset, |ns| EnvPin::Set(ns.to_owned())),
    );
    pins.insert(
        view::HOST_RELAY_ENV.into(),
        inputs.host_relay.map_or(EnvPin::Unset, |path| {
            EnvPin::Set(path.display().to_string())
        }),
    );
    Ok(SandboxPlan {
        plan,
        pins,
        skipped: views.skipped,
        ungoverned: views.ungoverned,
        copies,
        tmp_dir: inputs.tmp_dir.to_path_buf(),
        file_bind_targets,
        guarded_entries,
    })
}

fn protected_paths(inputs: &SandboxInputs<'_>) -> BTreeSet<PathBuf> {
    let mut paths = BTreeSet::new();
    if let Some(home) = inputs.env.get("HOME").filter(|home| !home.is_empty()) {
        paths.extend(
            [
                ".profile",
                ".bashrc",
                ".bash_profile",
                ".bash_login",
                ".bash_logout",
                ".zshenv",
                ".zprofile",
                ".zshrc",
                ".zlogin",
                ".zlogout",
                ".config/fish",
                ".gitconfig",
                ".ssh",
                ".config/systemd/user",
            ]
            .map(|entry| Path::new(home).join(entry)),
        );
    }
    if let Some(checkout) = inputs.checkout {
        let git = crate::worktree::git_admin_dir_from_checkout_metadata(checkout)
            .ok()
            .flatten()
            .unwrap_or_else(|| checkout.join(".git"));
        let git = std::fs::read_to_string(git.join("commondir")).map_or_else(
            |_| git.clone(),
            |common| crate::utils::path::normalize_path_lexical(&git.join(common.trim())),
        );
        paths.extend([git.join("hooks"), git.join("config")]);
    }
    for root in [inputs.checkout.unwrap_or(inputs.cwd), inputs.project_root] {
        paths.extend([".claude", ".codex", ".agents", ".mcp.json"].map(|entry| root.join(entry)));
    }
    paths.insert(crate::disk::paths::claude_mod_dir_in(inputs.env));
    paths
}

fn validate_path(path: &Path) -> Result<(), SandboxErr> {
    if !path.is_absolute() || path.to_str().is_none() {
        return Err(SandboxErr::InvalidPath(path.to_path_buf()));
    }
    Ok(())
}

pub fn bwrap_argv(bwrap: &Path, plan: &MountPlan, cwd: &Path, inner: &[String]) -> Vec<String> {
    let mut argv = vec![bwrap.display().to_string()];
    argv.extend(BWRAP_PREFIX.into_iter().map(str::to_owned));
    for mount in &plan.mounts {
        match mount {
            Mount::Bind { source, target }
            | Mount::RoBind { source, target }
            | Mount::RoBindTry { source, target } => {
                argv.push(
                    match mount {
                        Mount::Bind { .. } => "--bind",
                        Mount::RoBindTry { .. } => "--ro-bind-try",
                        _ => "--ro-bind",
                    }
                    .to_owned(),
                );
                argv.push(source.display().to_string());
                argv.push(target.display().to_string());
            }
            Mount::Tmpfs { target } => {
                argv.push("--tmpfs".to_owned());
                argv.push(target.display().to_string());
            }
            Mount::Symlink { target, path } => {
                argv.push("--symlink".to_owned());
                argv.push(target.display().to_string());
                argv.push(path.display().to_string());
            }
            Mount::RemountRo { target } => {
                argv.push("--remount-ro".to_owned());
                argv.push(target.display().to_string());
            }
        }
    }
    argv.extend([
        "--chdir".to_owned(),
        cwd.display().to_string(),
        "--".to_owned(),
    ]);
    argv.extend_from_slice(inner);
    argv
}

#[cfg(test)]
mod tests;
