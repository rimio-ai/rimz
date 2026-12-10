//! Machine-tier Markdown definitions, resolved into the existing profile schema.
//! Errors without a `failed` owner refuse every launch; pack-scoped diagnostics use
//! `DefinitionCause::PackProblem` to retain reporting without failing the definition set.
//!
//! A Markdown profile merges in `frontmatter.rs` (`AgentFrontmatter::inherit` and
//! `inherit_base`), then resolves and lowers in `agent.rs` (`finish_profile`).

mod agent;
mod builtin;
mod catalog;
mod contest;
pub mod customization;
pub(crate) mod frontmatter;
pub mod inventory;
mod project;
pub mod review;
mod team;
mod traits;

pub use agent::DefinitionSource;
pub use contest::NativeWin;
pub(crate) use contest::launch_warning;
pub(in crate::config) use project::{
    ProjectProfileMeta, ProjectProfilesInput, RepoWorkflowsInput, resolve_project_profiles,
    resolve_repo_workflows,
};
pub use traits::ConsensusPieces;

#[cfg(test)]
mod tests;

#[cfg(test)]
use std::cell::RefCell;
use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};

use super::agents::is_safe_name;
use super::{
    AgentSpecSources, CommandsConfig, DefinitionOrigin, Profile, ProfileSource, ProfilesConfig,
    TeamsConfig,
};
use crate::config::effective::ProfileScope;
use crate::packs::{ClaimResolution, ItemFate, PackItem, PackName, Problem, ResolvedPacks};
use frontmatter::AgentFrontmatter;

/// A user-shell launch that can reach a provider account's hook-trust prompt.
///
/// Team seats always use the bare `kind` with `--account <account>` when set: a team launch or
/// seat resume takes the unattended `Team` launch class and refuses untrusted hooks again, and a
/// bare profile or role name run in a live team's lane is lane-qualified back to the team spec or
/// refused as ambiguous, while a built-in kind cannot be a role handle. A launch is a team seat
/// when `team` is set (the caller launches, molts, or resumes it as a team seat), or when
/// `relaunch` is `Some((agent, "resume", _))` with team and role on `agent` or a dotted
/// `profile`. Fresh non-team launches (`relaunch` is `None`) keep a non-dotted `profile` only
/// when it resolves in `profiles` to a non-failed, non-base, non-tiered agent row matching `kind`;
/// otherwise they fall back to `kind`, with `--account <account>` when set. Other relaunches keep
/// `rimz agents <action> @<handle>`, adding `--account` only when `relaunch` carries an explicit
/// override.
pub fn hook_trust_fix(
    kind: &crate::ids::AgentKind,
    profile: Option<&str>,
    profiles: Option<&ProfilesConfig>,
    account: Option<&crate::ids::LoginName>,
    team: bool,
    relaunch: Option<(
        &crate::agents::AgentState,
        &str,
        Option<&crate::ids::LoginName>,
    )>,
) -> String {
    let team_seat = team
        || matches!(
            relaunch,
            Some((agent, "resume", _))
                if (agent.team.is_some() && agent.role.is_some())
                    || profile.is_some_and(|profile| profile.contains('.'))
        );
    let (mut command, pin) = if team_seat {
        (format!("rimz agents {}", kind.as_str()), account)
    } else if let Some((agent, action, flag_account)) = relaunch {
        (
            format!(
                "rimz agents {action} @{}",
                agent.name.as_deref().unwrap_or(agent.agent_id.as_str())
            ),
            flag_account,
        )
    } else {
        let standalone = profile
            .zip(profiles)
            .and_then(|(profile, profiles)| standalone_profile(kind, profile, profiles));
        (
            format!("rimz agents {}", standalone.unwrap_or(kind.as_str())),
            account,
        )
    };
    if let Some(account) = pin {
        command.push_str(" --account ");
        command.push_str(account.as_str());
    }
    command
}

fn standalone_profile<'a>(
    kind: &crate::ids::AgentKind,
    profile: &'a str,
    profiles: &'a ProfilesConfig,
) -> Option<&'a str> {
    if profile.contains('.')
        || super::split_embedded_profile(profile).is_some()
        || profiles.failed(profile).is_some()
    {
        return None;
    }
    let row = profiles.0.get(profiles.key(profile))?;
    // Tiered profiles walk across providers when launched without `--harness`, so their bare
    // command is not guaranteed to reach `kind`.
    let tiered = row.model_tier.is_some()
        || row
            .definition
            .as_ref()
            .is_some_and(|def| def.written_tier().is_some());
    (row.agent == kind.as_str() && !row.kind_base && !tiered)
        .then_some(super::display_profile_name(profile))
}

/// Whether enforced skill lists resolve against the provider root under `env`, then the
/// project skills of `cwd`'s checkout, then the RimZ skill chain derived from the loader's
/// home. With no `cwd` a listed name none of those roots holds passes, since the launch's own
/// checkout decides it. Enforcement uses inherited isolation, then `machine_isolation`; off
/// Linux every definition runs on the host. The check reads host roots; callers inside a
/// scoped view must skip it.
#[derive(Clone, Copy, Debug)]
pub enum SkillCheck<'a> {
    Skip,
    Check {
        env: &'a BTreeMap<String, String>,
        machine_isolation: super::Isolation,
        cwd: Option<&'a Path>,
    },
}

#[derive(Clone, Debug, PartialEq, Eq)]
enum OwnedSkillCheck {
    Skip,
    Check {
        env: BTreeMap<String, String>,
        machine_isolation: super::Isolation,
        cwd: Option<PathBuf>,
    },
}

impl From<SkillCheck<'_>> for OwnedSkillCheck {
    fn from(check: SkillCheck<'_>) -> Self {
        match check {
            SkillCheck::Skip => Self::Skip,
            SkillCheck::Check {
                env,
                machine_isolation,
                cwd,
            } => Self::Check {
                env: env.clone(),
                machine_isolation,
                cwd: cwd.map(Path::to_owned),
            },
        }
    }
}

impl OwnedSkillCheck {
    fn as_ref(&self) -> SkillCheck<'_> {
        match self {
            Self::Skip => SkillCheck::Skip,
            Self::Check {
                env,
                machine_isolation,
                cwd,
            } => SkillCheck::Check {
                env,
                machine_isolation: *machine_isolation,
                cwd: cwd.as_deref(),
            },
        }
    }
}

type SkillInventory = Arc<crate::agents::skills::SkillInventory>;
type TextRead = Result<Arc<str>, Arc<std::io::Error>>;

#[cfg(test)]
thread_local! {
    static TEXT_READS: RefCell<BTreeMap<PathBuf, usize>> = const { RefCell::new(BTreeMap::new()) };
}

#[cfg(test)]
fn count_text_read(path: &Path) {
    TEXT_READS.with(|reads| *reads.borrow_mut().entry(path.to_path_buf()).or_default() += 1);
}

#[derive(Debug)]
struct SkillCatalog {
    check: OwnedSkillCheck,
    chain: crate::agents::skills::SkillChain,
    inventories: Mutex<BTreeMap<(String, bool), Result<SkillInventory, String>>>,
    texts: Mutex<BTreeMap<PathBuf, TextRead>>,
}

impl PartialEq for SkillCatalog {
    fn eq(&self, other: &Self) -> bool {
        self.check == other.check && self.chain.roots() == other.chain.roots()
    }
}

impl Eq for SkillCatalog {}

impl SkillCatalog {
    fn new(check: SkillCheck<'_>, home: &Path, packs: &ResolvedPacks) -> Self {
        Self {
            check: check.into(),
            chain: crate::agents::skills::SkillChain::from_resolved(home, packs),
            inventories: Mutex::default(),
            texts: Mutex::default(),
        }
    }

    fn read_text(&self, path: &Path) -> TextRead {
        let mut texts = self
            .texts
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        texts
            .entry(path.to_path_buf())
            .or_insert_with(|| {
                #[cfg(test)]
                count_text_read(path);
                std::fs::read_to_string(path)
                    .map(Arc::from)
                    .map_err(Arc::new)
            })
            .clone()
    }

    /// The project skills a launch of `kind` from the check's `cwd` reaches; `None` without a
    /// `cwd`, when the launch's own checkout decides them.
    fn project(&self, kind: &str) -> Result<Option<crate::agents::skills::ProjectTier>, String> {
        let OwnedSkillCheck::Check { cwd: Some(cwd), .. } = &self.check else {
            return Ok(None);
        };
        let Some(adapter) = crate::agents::find_definition(kind) else {
            return Ok(None);
        };
        crate::agents::skills::ProjectTier::discover(
            cwd,
            &crate::disk::paths::empty_dir_root(),
            adapter,
        )
        .map(Some)
        .map_err(|error| error.to_string())
    }

    /// The skills a launch of `kind` resolves, for a scoped view when `scoped`.
    fn enumerate(&self, kind: &str, scoped: bool) -> Result<Option<SkillInventory>, String> {
        let OwnedSkillCheck::Check { env, .. } = &self.check else {
            return Ok(None);
        };
        let mut inventories = self
            .inventories
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        inventories
            .entry((kind.to_owned(), scoped))
            .or_insert_with(|| {
                let project = self.project(kind)?;
                crate::agents::skills::launch_inventory(
                    crate::agents::find_definition(kind)
                        .and_then(|definition| definition.skills_home(env))
                        .as_deref(),
                    project.as_ref(),
                    Some(&self.chain),
                    scoped,
                    |_| true,
                )
                .map(Arc::new)
                .map_err(|error| error.to_string())
            })
            .clone()
            .map(Some)
    }
}

#[derive(Debug, Default)]
pub struct LoadedDefinitions {
    pub agent_profiles: ProfilesConfig,
    pub subagent_profiles: ProfilesConfig,
    pub teams: TeamsConfig,
    pub sources: AgentSpecSources,
    pub errors: Vec<DefinitionErr>,
    pub failed: BTreeMap<String, BTreeSet<PathBuf>>,
    /// The scope whose tree alone declares each failed name it holds; a name both trees declare,
    /// a harness base, a team, or a team seat fails in both tables.
    pub failed_trees: BTreeMap<String, ProfileScope>,
    /// The failed names that name a team file, each of which shadows a built-in team.
    pub failed_teams: BTreeSet<String>,
    pub rows: Vec<DefinitionRow>,
    pub pack_items: Vec<PackItem>,
    pub warnings: Vec<crate::packs::Problem>,
    pack_problems: BTreeMap<PackName, Vec<Problem>>,
    pub(in crate::config) consensus_pieces: ConsensusPieces,
    pub(in crate::config) contexts: Option<LoadContexts>,
}

#[derive(Clone, Debug, PartialEq, Eq, thiserror::Error)]
#[error("{}: {}", crate::packs::one_line(&.path.display().to_string()), crate::packs::one_line(.message))]
pub struct DefinitionErr {
    pub path: PathBuf,
    pub message: String,
    pub cause: DefinitionCause,
}

/// Why a definition could not load, for surfaces that group failures.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum DefinitionCause {
    /// A listed skill is absent from every root the check searched.
    MissingSkill {
        skill: super::SkillName,
        roots: Vec<PathBuf>,
    },
    /// A parent, harness base, allowed subagent, or team role's agent failed to load.
    DependsOnFailed { name: String, subagent: bool },
    /// A pack-scoped diagnostic that does not refuse unrelated launches.
    PackProblem,
    /// A workflow-tree diagnostic that does not refuse unrelated launches.
    WorkflowProblem,
    /// The message describes a failure that has no more specific grouping.
    Invalid,
}

/// Why a definition cannot run on `kind` for want of a harness base, the tail of a `model ...
/// cannot run this definition` refusal: only a kind that takes no system prompt goes without
/// one, since it refuses a harness base file and every other kind falls back to its built-in base.
pub(super) fn no_kind_base(kind: &str) -> String {
    format!("{kind} takes no system prompt, so it has no harness base for a definition to run on")
}

/// The refusal of a launch that runs on the harness base of `kind` as the tables hold it, when that
/// base `failed` (a conflict over the kind whole, else the file to fix caused by its load
/// failure, both typed as depending on that failed base) or the kind has none.
pub(crate) fn missing_base(kind: &str, failed: Option<&DefinitionErr>) -> DefinitionErr {
    if let Some(error) = failed {
        return DefinitionErr {
            path: error.path.clone(),
            message: if error.is_conflict_over(kind) {
                error.message.clone()
            } else {
                format!(
                    "{}\ncaused by: {}: {}",
                    failed_kind_base(&error.path),
                    error.path.display(),
                    error.message
                )
            },
            cause: DefinitionCause::DependsOnFailed {
                name: kind.to_owned(),
                subagent: false,
            },
        };
    }
    let home = crate::disk::paths::rimz_home();
    DefinitionErr::new(
        &home.join("agents").join(format!("{kind}.md")),
        no_kind_base(kind),
    )
}

/// The refusal for a harness base whose prompt body is empty, raw or rendered.
fn empty_kind_base(stem: &str) -> String {
    format!(
        "harness base has no prompt body — write the system prompt every {stem} definition starts \
         from below the frontmatter"
    )
}

/// The refusal for a definition on `kind`, which has no home or loaded pack base, while a
/// recorded pack is broken: it may ship that base, so the built-in one does not stand in.
fn broken_pack_base(kind: &str, problem: &Problem, home: &Path) -> DefinitionErr {
    DefinitionErr::new(
        &problem.path,
        format!(
            "{kind} has no home harness base while a recorded pack is broken ({}: {}), so no {kind} \
             definition falls back to the built-in base; repair or remove that pack, or write {} \
             as the {kind} harness base",
            problem.path.display(),
            problem.message,
            home.join("agents").join(format!("{kind}.md")).display()
        ),
    )
    .with_cause(DefinitionCause::DependsOnFailed {
        name: kind.to_owned(),
        subagent: false,
    })
}

/// The tail of every refusal for a definition whose harness base exists but failed to load,
/// so the user fixes that file rather than creating it again.
fn failed_kind_base(path: &Path) -> String {
    format!(
        "whose harness base {} failed to load; fix that file",
        path.display()
    )
}

impl DefinitionErr {
    /// Folds every whitespace run (newlines included) to one space, so a refusal is always one
    /// line; render a multi-line source (such as a serde-saphyr snippet) as single-line text
    /// before passing it.
    pub(in crate::config) fn new(path: &Path, message: impl AsRef<str>) -> Self {
        Self {
            path: path.to_owned(),
            cause: DefinitionCause::Invalid,
            message: message
                .as_ref()
                .split_whitespace()
                .collect::<Vec<_>>()
                .join(" "),
        }
    }

    pub(in crate::config) fn with_cause(mut self, cause: DefinitionCause) -> Self {
        self.cause = cause;
        self
    }

    /// Whether this harness base failure is packs claiming `kind` at once, or a broken recorded
    /// pack holding the built-in base back from `kind`, which a dependent repeats whole: no one
    /// file is the one to fix.
    fn is_conflict_over(&self, kind: &str) -> bool {
        matches!(
            &self.cause,
            DefinitionCause::DependsOnFailed {
                name,
                subagent: false
            } if name == kind
        )
    }
}

#[derive(Clone, Debug, serde::Serialize)]
pub struct DefinitionRow {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub keep_warm: Option<super::KeepWarmFields>,
    pub name: String,
    pub namespace: String,
    #[serde(skip_serializing_if = "String::is_empty")]
    pub kind: String,
    pub model: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub tier: Option<super::tiers::ModelTier>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub tier_fallback: Option<bool>,
    pub effort: Option<String>,
    /// Whether the definition launches in the provider's fast mode.
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    pub fast: bool,
    pub source: PathBuf,
    #[serde(flatten)]
    pub origin: DefinitionOrigin,
    pub team: Option<String>,
    pub role: Option<String>,
    pub owns: Vec<String>,
    pub signals: Vec<super::TeamSignalBinding>,
}

/// Profile values carried only by project TOML rows, lowered beside frontmatter by the builder.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub(super) struct TomlExtras {
    pub system_prompt_file: Option<super::PromptSource>,
    pub append_system_prompt_files: Vec<super::PromptSource>,
    pub args: Option<String>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
struct Definition {
    path: PathBuf,
    pack: Option<PackName>,
    workflow: Option<String>,
    body: String,
    frontmatter: AgentFrontmatter,
    extras: TomlExtras,
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub(in crate::config) struct Namespace {
    definitions: BTreeMap<String, Definition>,
    failed: BTreeSet<String>,
    problems: BTreeMap<String, DefinitionErr>,
    packs: BTreeSet<String>,
}

impl Namespace {
    fn lookup(&self, name: &str, source: &Path) -> Result<Option<&Definition>, DefinitionErr> {
        if let Some(error) = self.problems.get(name) {
            return Err(DefinitionErr::new(source, &error.message).with_cause(error.cause.clone()));
        }
        if let Some(definition) = self.definitions.get(name) {
            return Ok(Some(definition));
        }
        if let Some((pack, item)) = name.split_once(':') {
            let message = if self.packs.contains(pack) {
                format!(
                    "pack '{pack}' does not ship '{item}' in this namespace; run `rimz packs show {pack}`"
                )
            } else {
                format!(
                    "unknown pack '{pack}'; installed packs: {}; run `rimz packs list`",
                    self.packs.iter().cloned().collect::<Vec<_>>().join(", ")
                )
            };
            return Err(DefinitionErr::new(source, message));
        }
        Ok(None)
    }
}

/// Markdown files under `home` that are not definitions: contributor notes in
/// definition trees, and the inspection copy of the built-in consensus RimZ
/// publishes into `teams/`. Home traits alone admit contributor-note names.
fn reserved(home: &Path, path: &Path) -> bool {
    matches!(
        path.file_name().and_then(|name| name.to_str()),
        Some("AGENTS.md" | "CLAUDE.md" | "README.md")
    ) || path == crate::harness::team_prompt::consensus_copy_path(home)
}

fn files(home: &Path, namespace: &str) -> Result<Vec<PathBuf>, DefinitionErr> {
    let directory = home.join(namespace);
    let directory = directory.as_path();
    let entries = match std::fs::read_dir(directory) {
        Ok(entries) => entries,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(Vec::new()),
        Err(error) => return Err(DefinitionErr::new(directory, error.to_string())),
    };
    let mut paths = Vec::new();
    for entry in entries {
        let entry = entry.map_err(|error| DefinitionErr::new(directory, error.to_string()))?;
        let path = entry.path();
        if !path.extension().is_some_and(|extension| extension == "md")
            || (namespace != "traits" && reserved(home, &path))
        {
            continue;
        }
        let file_type = entry
            .file_type()
            .map_err(|error| DefinitionErr::new(&path, error.to_string()))?;
        if file_type.is_file() || file_type.is_symlink() {
            paths.push(path);
        }
    }
    paths.sort();
    Ok(paths)
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum RepoDefinitionEntry {
    File {
        kind: crate::packs::ItemType,
        path: PathBuf,
        resolved: PathBuf,
        relative: String,
        symlink_target: Option<PathBuf>,
    },
    Refused(RefusedRepoDefinition),
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct RefusedRepoDefinition {
    pub kind: Option<crate::packs::ItemType>,
    pub is_file: bool,
    pub path: PathBuf,
    pub relative: String,
    pub reason: String,
    pub symlink_target: PathBuf,
}

pub(crate) fn repo_definition_files(
    project_root: &Path,
    config_root: &Path,
) -> std::result::Result<Vec<RepoDefinitionEntry>, (PathBuf, std::io::Error)> {
    if crate::disk::paths::holds_rimz_home(project_root, config_root)
        || crate::disk::paths::holds_rimz_home(project_root, &crate::disk::paths::agents_home())
    {
        return Ok(Vec::new());
    }
    let dot_rimz = project_root.join(".rimz");
    let dot_meta = match std::fs::symlink_metadata(&dot_rimz) {
        Ok(meta) => meta,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(Vec::new()),
        Err(error) => return Err((dot_rimz, error)),
    };
    let canon_rimz = if dot_meta.file_type().is_symlink() {
        let link_target = std::fs::read_link(&dot_rimz).map_err(|err| (dot_rimz.clone(), err))?;
        let canon_project = project_root
            .canonicalize()
            .map_err(|err| (project_root.to_path_buf(), err))?;
        match dot_rimz.canonicalize() {
            Ok(target) if target.starts_with(&canon_project) => match std::fs::metadata(&target) {
                Ok(meta) if meta.is_dir() => target,
                Ok(_) => {
                    return Ok(vec![RepoDefinitionEntry::Refused(RefusedRepoDefinition {
                        kind: None,
                        is_file: false,
                        path: dot_rimz,
                        relative: ".rimz".to_owned(),
                        reason: "links to a non-directory; keep repository definitions in a \
                                 directory inside .rimz/"
                            .to_owned(),
                        symlink_target: link_target,
                    })]);
                }
                Err(error) => {
                    return Ok(vec![RepoDefinitionEntry::Refused(RefusedRepoDefinition {
                        kind: None,
                        is_file: false,
                        path: dot_rimz,
                        relative: ".rimz".to_owned(),
                        reason: format!("symlink does not resolve inside the repository: {error}"),
                        symlink_target: link_target,
                    })]);
                }
            },
            Ok(_) => {
                return Ok(vec![RepoDefinitionEntry::Refused(RefusedRepoDefinition {
                    kind: None,
                    is_file: false,
                    path: dot_rimz,
                    relative: ".rimz".to_owned(),
                    reason: "links outside the repository; keep .rimz/ inside the repository"
                        .to_owned(),
                    symlink_target: link_target,
                })]);
            }
            Err(error) => {
                return Ok(vec![RepoDefinitionEntry::Refused(RefusedRepoDefinition {
                    kind: None,
                    is_file: false,
                    path: dot_rimz,
                    relative: ".rimz".to_owned(),
                    reason: format!("symlink does not resolve inside the repository: {error}"),
                    symlink_target: link_target,
                })]);
            }
        }
    } else if dot_meta.file_type().is_dir() {
        dot_rimz
            .canonicalize()
            .map_err(|err| (dot_rimz.clone(), err))?
    } else {
        return Ok(Vec::new());
    };

    let mut listed = Vec::new();
    for kind in [
        crate::packs::ItemType::Agents,
        crate::packs::ItemType::Subagents,
        crate::packs::ItemType::Teams,
        crate::packs::ItemType::Traits,
    ] {
        let namespace = kind.as_str();
        let dir = dot_rimz.join(namespace);
        let dir_meta = match std::fs::symlink_metadata(&dir) {
            Ok(meta) => meta,
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => continue,
            Err(error) => return Err((dir, error)),
        };
        let target_dir = if dir_meta.file_type().is_symlink() {
            let link_target = std::fs::read_link(&dir).map_err(|err| (dir.clone(), err))?;
            match dir.canonicalize() {
                Ok(target) if target.starts_with(&canon_rimz) => match std::fs::metadata(&target) {
                    Ok(meta) if meta.is_dir() => target,
                    Ok(_) => {
                        listed.push(RepoDefinitionEntry::Refused(RefusedRepoDefinition {
                            kind: Some(kind),
                            is_file: false,
                            path: dir,
                            relative: namespace.to_owned(),
                            reason: "links to a non-directory; keep repository definitions in \
                                         a directory inside .rimz/"
                                .to_owned(),
                            symlink_target: link_target,
                        }));
                        continue;
                    }
                    Err(error) => {
                        listed.push(RepoDefinitionEntry::Refused(RefusedRepoDefinition {
                            kind: Some(kind),
                            is_file: false,
                            path: dir,
                            relative: namespace.to_owned(),
                            reason: format!("symlink does not resolve inside .rimz/: {error}"),
                            symlink_target: link_target,
                        }));
                        continue;
                    }
                },
                Ok(_) => {
                    listed.push(RepoDefinitionEntry::Refused(RefusedRepoDefinition {
                        kind: Some(kind),
                        is_file: false,
                        path: dir,
                        relative: namespace.to_owned(),
                        reason: "links outside .rimz/; keep repository definitions inside .rimz/"
                            .to_owned(),
                        symlink_target: link_target,
                    }));
                    continue;
                }
                Err(error) => {
                    listed.push(RepoDefinitionEntry::Refused(RefusedRepoDefinition {
                        kind: Some(kind),
                        is_file: false,
                        path: dir,
                        relative: namespace.to_owned(),
                        reason: format!("symlink does not resolve inside .rimz/: {error}"),
                        symlink_target: link_target,
                    }));
                    continue;
                }
            }
        } else if dir_meta.file_type().is_dir() {
            dir.canonicalize().map_err(|err| (dir.clone(), err))?
        } else {
            continue;
        };

        let entries = std::fs::read_dir(&target_dir).map_err(|err| (dir.clone(), err))?;
        for entry in entries {
            let entry = entry.map_err(|err| (dir.clone(), err))?;
            let file_name = entry.file_name();
            let path = dir.join(&file_name);
            if !path.extension().is_some_and(|extension| extension == "md")
                || (namespace != "traits" && reserved(&dot_rimz, &path))
            {
                continue;
            }
            let file_type = entry.file_type().map_err(|err| (path.clone(), err))?;
            let relative = format!("{namespace}/{}", encode_repo_component(&file_name));
            if file_type.is_file() {
                listed.push(RepoDefinitionEntry::File {
                    kind,
                    path,
                    resolved: target_dir.join(&file_name),
                    relative,
                    symlink_target: None,
                });
            } else if file_type.is_symlink() {
                let link_target = std::fs::read_link(&path).map_err(|err| (path.clone(), err))?;
                match path.canonicalize() {
                    Ok(target) if target.starts_with(&canon_rimz) => {
                        match std::fs::metadata(&target) {
                            Ok(meta) if meta.is_file() => {
                                listed.push(RepoDefinitionEntry::File {
                                    kind,
                                    path,
                                    resolved: target,
                                    relative,
                                    symlink_target: Some(link_target),
                                });
                            }
                            Ok(_) => {
                                listed.push(RepoDefinitionEntry::Refused(RefusedRepoDefinition {
                                    kind: Some(kind),
                                    is_file: true,
                                    path,
                                    relative,
                                    reason: "links to a non-regular file; repository definitions \
                                             must be regular files inside .rimz/"
                                        .to_owned(),
                                    symlink_target: link_target,
                                }));
                            }
                            Err(error) => {
                                listed.push(RepoDefinitionEntry::Refused(RefusedRepoDefinition {
                                    kind: Some(kind),
                                    is_file: true,
                                    path,
                                    relative,
                                    reason: format!(
                                        "symlink does not resolve inside .rimz/: {error}"
                                    ),
                                    symlink_target: link_target,
                                }));
                            }
                        }
                    }
                    Ok(_) => {
                        listed.push(RepoDefinitionEntry::Refused(RefusedRepoDefinition {
                            kind: Some(kind),
                            is_file: true,
                            path,
                            relative,
                            reason: "links outside .rimz/; keep repository definitions inside \
                                     .rimz/"
                                .to_owned(),
                            symlink_target: link_target,
                        }));
                    }
                    Err(error) => {
                        listed.push(RepoDefinitionEntry::Refused(RefusedRepoDefinition {
                            kind: Some(kind),
                            is_file: true,
                            path,
                            relative,
                            reason: format!("symlink does not resolve inside .rimz/: {error}"),
                            symlink_target: link_target,
                        }));
                    }
                }
            }
        }
    }
    fn sort_key(entry: &RepoDefinitionEntry) -> (&str, &Path) {
        match entry {
            RepoDefinitionEntry::File { relative, path, .. } => (relative.as_str(), path.as_path()),
            RepoDefinitionEntry::Refused(refused) => {
                (refused.relative.as_str(), refused.path.as_path())
            }
        }
    }
    listed.sort_by(|left, right| sort_key(left).cmp(&sort_key(right)));
    Ok(listed)
}

fn encode_repo_component(name: &std::ffi::OsStr) -> String {
    match name.to_str() {
        Some(valid) => valid.to_owned(),
        None => format!("/raw:{}", hex::encode(name.as_encoded_bytes())),
    }
}

pub(super) fn source_paths(agents_home: &Path) -> Vec<PathBuf> {
    let mut paths = Vec::new();
    for name in ["agents", "subagents", "teams", "traits"] {
        paths.extend(files(agents_home, name).unwrap_or_default());
        paths.push(agents_home.join(name));
    }
    let workflows_dir = crate::disk::paths::workflows_dir_under(agents_home);
    if let Ok(entries) = std::fs::read_dir(&workflows_dir) {
        for entry in entries.flatten() {
            let dir = entry.path();
            if !dir.is_dir() {
                continue;
            }
            for sub in ["agents", "subagents"] {
                paths.extend(files(&dir, sub).unwrap_or_default());
                paths.push(dir.join(sub));
            }
            paths.push(dir);
        }
    }
    paths.push(workflows_dir);
    paths.sort();
    paths
}

/// Immutable state from one definitions load, retained by stored definitions so on-demand
/// builds reuse harness bases, tiers, and the skill catalog without rereading disk.
#[derive(Debug, PartialEq, Eq)]
struct SharedLoadState {
    home: PathBuf,
    /// Every harness base's frontmatter, a built-in one included.
    bases: BTreeMap<String, AgentFrontmatter>,
    /// The file of each home or pack harness base; a built-in one has none.
    base_paths: BTreeMap<String, PathBuf>,
    /// The rows of each built-in harness base in the agents and the subagents namespace, which a
    /// definition's launch takes as its parent and no profile table lists.
    built_in: BTreeMap<String, (Profile, Profile)>,
    failed_bases: BTreeMap<String, DefinitionErr>,
    skills: Arc<SkillCatalog>,
    tiers: super::tiers::TierConfig,
    auto_compact_default: Option<super::AutoCompactDefault>,
}

/// The subagent-namespace names and diagnostics needed to validate a direct definition's
/// `subagents:` list after the load returns.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
struct SubagentCheck {
    defined: BTreeSet<String>,
    failed: BTreeSet<String>,
    problems: BTreeMap<String, DefinitionErr>,
    packs: BTreeSet<String>,
    allowed: BTreeSet<String>,
    /// The machine `subagents/` directory, where a listed name can be defined.
    machine_dir: PathBuf,
    /// The project config whose `[subagents.profiles]` rows a project load's listings also name.
    project_config: Option<PathBuf>,
}

impl SubagentCheck {
    fn from_namespace(
        subagents: &Namespace,
        allowed: &BTreeSet<String>,
        agents_home: &Path,
    ) -> Self {
        Self {
            defined: subagents.definitions.keys().cloned().collect(),
            failed: subagents.failed.clone(),
            problems: subagents.problems.clone(),
            packs: subagents.packs.clone(),
            allowed: allowed.clone(),
            machine_dir: agents_home.join("subagents"),
            project_config: None,
        }
    }

    /// Refuses the `unknown` names a `subagents` list in `source` gives, with where each can be
    /// defined.
    fn unknown_err(&self, source: &Path, unknown: &[&String]) -> DefinitionErr {
        if let [one] = unknown
            && let Some((workflow, bare)) = super::split_embedded_profile(one)
        {
            return DefinitionErr::new(
                source,
                format!(
                    "allows `{one}`, which is not a subagent profile (workflow `{workflow}` \
                     declares `{bare}` under `agents/`, not `subagents/`); define it under \
                     `subagents/{bare}.md` or remove `{bare}` from the `subagents` list that \
                     names it"
                ),
            );
        }
        let (pronoun, name) = match unknown {
            [one] => ("it", one.as_str()),
            _ => ("each", "<name>"),
        };
        let file = self.machine_dir.join(format!("{name}.md"));
        let place = match &self.project_config {
            Some(config) => format!(
                "a `[subagents.profiles.{name}]` row in {} or as {}",
                config.display(),
                file.display()
            ),
            None => file.display().to_string(),
        };
        let listed: Vec<String> = unknown.iter().map(|name| format!("`{name}`")).collect();
        DefinitionErr::new(
            source,
            format!(
                "allows unknown subagent profile(s) {}; add {pronoun} as {place}, or remove \
                 {pronoun} from the `subagents` list that names it",
                listed.join(", ")
            ),
        )
    }

    fn check_lookup(&self, name: &str, source: &Path) -> Result<(), DefinitionErr> {
        if let Some(error) = self.problems.get(name) {
            return Err(DefinitionErr::new(source, &error.message).with_cause(error.cause.clone()));
        }
        if self.defined.contains(name) {
            return Ok(());
        }
        if let Some((pack, item)) = name.split_once(':') {
            let message = if self.packs.contains(pack) {
                format!(
                    "pack '{pack}' does not ship '{item}' in this namespace; run `rimz packs show {pack}`"
                )
            } else {
                format!(
                    "unknown pack '{pack}'; installed packs: {}; run `rimz packs list`",
                    self.packs.iter().cloned().collect::<Vec<_>>().join(", ")
                )
            };
            return Err(DefinitionErr::new(source, message));
        }
        Ok(())
    }
}

/// Per-namespace load context shared across all retained definitions of one load.
#[derive(Debug, PartialEq, Eq)]
struct LoadContext {
    shared: Arc<SharedLoadState>,
    subagents: Option<Arc<SubagentCheck>>,
}

/// Both namespace load contexts and the set of machine (home and pack) profile names retained on
/// [`super::MachineConfig`] after a machine load, so project rows, repository workflow embedded
/// definitions, and later bare-name sources build without rereading machine disk.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct LoadContexts {
    agents: Arc<LoadContext>,
    subagents: Arc<LoadContext>,
    /// Every non-embedded, non-runtime profile name claimed in the machine agents or subagents
    /// namespaces (loaded, failed, or with a pack problem), so repository workflow definitions
    /// recognize and refuse `extends:` targeting machine profiles.
    machine_profiles: Arc<BTreeSet<String>>,
    traits: Arc<BTreeMap<String, ClaimResolution>>,
}

/// The inputs every resolver and seat loader in one [`load`] shares.
#[derive(Clone, Copy)]
struct LoadScope<'a> {
    context: &'a Arc<LoadContext>,
    traits: &'a BTreeMap<String, ClaimResolution>,
}

/// The parts of a load every harness base's rows build against.
struct BaseLoad<'a> {
    home: &'a Path,
    skills: &'a Arc<SkillCatalog>,
    tiers: &'a super::tiers::TierConfig,
    auto_compact_default: Option<super::AutoCompactDefault>,
    traits: &'a BTreeMap<String, ClaimResolution>,
}

impl BaseLoad<'_> {
    /// The harness base `name` from its split text, checked as every harness base is, with its
    /// row in each namespace. A built-in base (`builtin`) may leave its body empty.
    fn rows(
        &self,
        path: &Path,
        pack: Option<&PackName>,
        (name, definition): (&str, &crate::agents::AgentDefinition),
        (yaml, body): (&str, &str),
        built_in: bool,
    ) -> Result<(AgentFrontmatter, (Profile, Profile)), DefinitionErr> {
        let kind = definition.spec().kind;
        if pack.is_some() {
            refuse_non_home_env(path, yaml, "pack")?;
        }
        let fm: AgentFrontmatter = frontmatter::parse(path, yaml)?;
        fm.check_plus()
            .map_err(|message| DefinitionErr::new(path, message))?;
        refuse_embedded_frontmatter(path, &fm)?;
        if fm.tier.is_some() {
            return Err(DefinitionErr::new(
                path,
                "sets `tier:`, but a harness base runs on its own kind; name a model in \
                 `model:`, or set the tier on a profile",
            ));
        }
        if fm.extends.is_some() || frontmatter::has_key(yaml, "extends") {
            return Err(DefinitionErr::new(
                path,
                "sets `extends:`, but a harness base cannot extend another profile",
            ));
        }
        if let Some(harness) = fm.harness.as_deref()
            && crate::agents::find_definition(harness).is_none_or(|named| named.spec().kind != kind)
        {
            let own = std::iter::once(kind)
                .chain(definition.spec().aliases.iter().copied())
                .collect::<Vec<_>>()
                .join(" or ");
            return Err(DefinitionErr::new(
                path,
                format!(
                    "names `harness: {harness}`, but a harness base runs on its own kind; \
                     `harness:` may name only {own}"
                ),
            ));
        }
        if let Some(tier) = fm
            .model
            .as_deref()
            .and_then(super::tiers::ModelTier::from_model)
        {
            return Err(DefinitionErr::new(
                path,
                format!("model is a tier; name a model, or set `tier: {tier}` on a profile"),
            ));
        }
        if let Some(effort) = fm
            .effort
            .as_deref()
            .filter(|effort| super::tiers::relative_effort(effort))
        {
            return Err(DefinitionErr::new(
                path,
                format!(
                    "effort {effort} is relative; set an absolute effort or omit it \
                     for the chosen model's default"
                ),
            ));
        }
        if !built_in && body.trim().is_empty() {
            return Err(DefinitionErr::new(path, empty_kind_base(name)));
        }
        let tree = Namespace {
            definitions: BTreeMap::from([(
                name.to_owned(),
                Definition {
                    path: path.to_owned(),
                    pack: pack.cloned(),
                    workflow: None,
                    body: body.trim().to_owned(),
                    frontmatter: fm.clone(),
                    extras: TomlExtras::default(),
                },
            )]),
            ..Namespace::default()
        };
        let context = Arc::new(LoadContext {
            shared: Arc::new(SharedLoadState {
                home: self.home.to_owned(),
                bases: BTreeMap::from([(name.to_owned(), fm.clone())]),
                base_paths: BTreeMap::from([(name.to_owned(), path.to_owned())]),
                built_in: BTreeMap::new(),
                failed_bases: BTreeMap::new(),
                skills: Arc::clone(self.skills),
                tiers: self.tiers.clone(),
                auto_compact_default: self.auto_compact_default,
            }),
            subagents: None,
        });
        let scope = LoadScope {
            context: &context,
            traits: self.traits,
        };
        let row = |namespace: &'static str| {
            agent::Resolver::new(scope, namespace, [&tree, &tree]).kind_base(name, built_in)
        };
        let rows = (row("agents")?, row("subagents")?);
        Ok((fm, rows))
    }

    /// The built-in base of every kind that takes a system prompt and has no home or pack base,
    /// its frontmatter added to `bases`. One that fails to load joins `failed_bases`, and so
    /// does every such kind while a recorded pack is broken (`broken_pack`), since that pack
    /// may ship the base the built-in one would stand in for.
    fn built_ins(
        &self,
        bases: &mut BTreeMap<String, AgentFrontmatter>,
        failed_bases: &mut BTreeMap<String, DefinitionErr>,
        broken_pack: Option<&Problem>,
    ) -> BTreeMap<String, (Profile, Profile)> {
        let mut built_in = BTreeMap::new();
        for definition in crate::agents::known_kinds().filter_map(crate::agents::find_definition) {
            let kind = definition.spec().kind;
            let has_base = bases.keys().chain(failed_bases.keys()).any(|name| {
                crate::agents::find_definition(name)
                    .is_some_and(|definition| definition.spec().kind == kind)
            });
            let Some(text) = builtin::text(kind).filter(|_| !has_base) else {
                continue;
            };
            if let Some(problem) = broken_pack {
                failed_bases.insert(kind.to_owned(), broken_pack_base(kind, problem, self.home));
                continue;
            }
            let path = super::PromptSource::built_in_origin(kind);
            let loaded = frontmatter::split(&path, &text)
                .and_then(|split| self.rows(&path, None, (kind, definition), split, true));
            match loaded {
                Ok((fm, rows)) => {
                    bases.insert(kind.to_owned(), fm);
                    built_in.insert(kind.to_owned(), rows);
                }
                Err(error) => {
                    failed_bases.insert(kind.to_owned(), error);
                }
            }
        }
        built_in
    }
}

/// A harness base that loaded, held back until its `subagents:` names check.
struct PendingBase<'a> {
    item: &'a catalog::Item,
    /// Its names, the canonical kind first.
    keys: Vec<String>,
    /// Its rows in the agents table and in the subagents table.
    rows: (Profile, Profile),
}

/// Where an item that failed to load is recorded.
struct Failed<'a> {
    tree: &'a mut Namespace,
    failed_bases: &'a mut BTreeMap<String, DefinitionErr>,
    loaded: &'a mut LoadedDefinitions,
}

impl Failed<'_> {
    fn record(
        self,
        item: &catalog::Item,
        keys: Vec<String>,
        kind_base: bool,
        error: DefinitionErr,
    ) {
        let (path, name) = (&item.path, &item.name);
        let error = if item.pack.is_some() && error.cause != DefinitionCause::PackProblem {
            let owned = item.error(error.message);
            // A launch refusal follows a typed cause to the file to fix.
            match error.cause {
                DefinitionCause::Invalid => owned,
                cause => owned.with_cause(cause),
            }
        } else {
            error
        };
        if kind_base {
            self.failed_bases.insert(name.clone(), error.clone());
        }
        for key in keys {
            self.tree.failed.insert(key.clone());
            if key.contains(':') {
                self.tree.problems.insert(
                    key.clone(),
                    DefinitionErr::new(
                        path,
                        format!("follows `{key}`, which failed to load: {error}"),
                    )
                    .with_cause(DefinitionCause::DependsOnFailed {
                        name: key,
                        subagent: false,
                    }),
                );
            }
        }
        if item.selected() {
            self.loaded
                .failed
                .entry(name.clone())
                .or_default()
                .insert(path.clone());
            self.loaded.errors.push(error);
        }
    }
}

/// Refuses a written reference carrying `~` (the separator reserved for workflow-embedded
/// definitions), before internal qualification runs.
pub(super) fn refuse_embedded_reference(path: &Path, name: &str) -> Result<(), DefinitionErr> {
    let name = name.trim();
    if name.contains('~') {
        return Err(DefinitionErr::new(
            path,
            format!(
                "references `{name}`, an embedded workflow definition; embedded definitions \
                 cannot be referenced"
            ),
        ));
    }
    Ok(())
}

fn refuse_embedded_frontmatter(path: &Path, fm: &AgentFrontmatter) -> Result<(), DefinitionErr> {
    if let Some(extends) = fm.extends.as_deref() {
        refuse_embedded_reference(path, extends)?;
    }
    if let Some(subagents) = fm.subagents.as_deref() {
        for entry in subagents {
            refuse_embedded_reference(path, frontmatter::added(entry))?;
        }
    }
    Ok(())
}

fn refuse_non_home_env(path: &Path, yaml: &str, tier: &str) -> Result<(), DefinitionErr> {
    if frontmatter::has_key(yaml, "env") {
        return Err(DefinitionErr::new(
            path,
            format!(
                "sets `env:`, which only home definitions may set; remove `env:` from this \
                 {tier} definition and set it in a home definition instead"
            ),
        ));
    }
    Ok(())
}

/// Shared name check for ordinary definitions (Markdown and project TOML): safe identifier,
/// not a provider runtime name, and valid in the launch namespace against `validate_teams`.
fn check_definition_name(
    path: &Path,
    name: &str,
    validate_teams: &TeamsConfig,
) -> Result<(), DefinitionErr> {
    if !is_safe_name(name) {
        return Err(DefinitionErr::new(
            path,
            format!("has unsafe definition name {name:?}"),
        ));
    }
    if crate::agents::find_runtime(name).is_some() {
        return Err(DefinitionErr::new(
            path,
            "takes the name of an agent runtime; rename it",
        ));
    }
    crate::harness::spec::validate_config(
        &ProfilesConfig::from(BTreeMap::from([(
            name.to_owned(),
            agent::empty_profile(""),
        )])),
        &CommandsConfig::default(),
        validate_teams,
    )
    .map_err(|error| DefinitionErr::new(path, error.to_string()))?;
    Ok(())
}

/// Whether an embedded workflow folder belongs to the machine (home or pack) or a repository.
#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) enum EmbeddedScope {
    Machine,
    Repo,
}

/// Target namespaces and claim table for loading one workflow folder's embedded definitions.
struct EmbeddedFolderTarget<'a> {
    validate_teams: &'a TeamsConfig,
    agents: &'a mut Namespace,
    subagents: &'a mut Namespace,
    names: &'a mut BTreeMap<String, PathBuf>,
}

/// Failure reported by [`load_embedded_workflow_folder`].
enum EmbeddedLoadError {
    Tree(DefinitionErr),
    File {
        namespace: &'static str,
        key: String,
        path: PathBuf,
        previous: Option<PathBuf>,
        error: DefinitionErr,
    },
}

/// Check a candidate file under a repository workflow's `agents/` or `subagents/` before reading
/// any bytes: a symlink is admitted only when its canonical target stays inside `root` and is a
/// regular file, matching `trust::hash_workflow_tree` and `store::workflow_run::copy_tree`.
fn check_repo_embedded_file(path: &Path, root: &Path) -> Result<(), DefinitionErr> {
    let meta = std::fs::symlink_metadata(path)
        .map_err(|error| DefinitionErr::new(path, error.to_string()))?;
    if !meta.file_type().is_symlink() {
        return Ok(());
    }
    let target = path
        .canonicalize()
        .map_err(|error| DefinitionErr::new(path, error.to_string()))?;
    if !target.starts_with(root) {
        return Err(DefinitionErr::new(
            path,
            "links outside the workflow's directory; keep embedded definitions inside the \
             workflow folder",
        ));
    }
    let target_meta =
        std::fs::metadata(&target).map_err(|error| DefinitionErr::new(path, error.to_string()))?;
    if !target_meta.is_file() {
        return Err(DefinitionErr::new(
            path,
            "links to a non-regular file; repository workflow definitions must be regular files \
             inside the workflow folder",
        ));
    }
    Ok(())
}

/// Load one workflow folder's embedded `agents/` and `subagents/` Markdown definitions into
/// `target`, reporting directory and per-file errors through `on_error`.
fn load_embedded_workflow_folder(
    workflow: &str,
    dir: &Path,
    scope: EmbeddedScope,
    tree_cause: &DefinitionCause,
    target: &mut EmbeddedFolderTarget<'_>,
    read_text: &impl Fn(&Path) -> TextRead,
    mut on_error: impl FnMut(EmbeddedLoadError),
) {
    let repo_root = if scope == EmbeddedScope::Repo {
        match dir.canonicalize() {
            Ok(root) => Some(root),
            Err(error) => {
                on_error(EmbeddedLoadError::Tree(
                    DefinitionErr::new(dir, error.to_string()).with_cause(tree_cause.clone()),
                ));
                return;
            }
        }
    } else {
        None
    };
    let bad_workflow = !is_safe_name(workflow);
    for (namespace, tree) in [
        ("agents", &mut *target.agents),
        ("subagents", &mut *target.subagents),
    ] {
        let tree_dir = dir.join(namespace);
        if let Some(root) = repo_root.as_deref()
            && std::fs::symlink_metadata(&tree_dir).is_ok_and(|meta| meta.file_type().is_symlink())
        {
            match tree_dir.canonicalize() {
                Ok(target) if target.starts_with(root) => {}
                Ok(_) => {
                    on_error(EmbeddedLoadError::Tree(
                        DefinitionErr::new(
                            &tree_dir,
                            "links outside the workflow's directory; keep embedded definitions \
                             inside the workflow folder",
                        )
                        .with_cause(tree_cause.clone()),
                    ));
                    continue;
                }
                Err(error) => {
                    on_error(EmbeddedLoadError::Tree(
                        DefinitionErr::new(&tree_dir, error.to_string())
                            .with_cause(tree_cause.clone()),
                    ));
                    continue;
                }
            }
        }
        match std::fs::metadata(&tree_dir) {
            Ok(meta) if meta.is_dir() => {}
            Ok(_) => continue,
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => continue,
            Err(error) => {
                on_error(EmbeddedLoadError::Tree(
                    DefinitionErr::new(&tree_dir, error.to_string()).with_cause(tree_cause.clone()),
                ));
                continue;
            }
        }
        let paths = match files(dir, namespace) {
            Ok(paths) => paths,
            Err(error) => {
                on_error(EmbeddedLoadError::Tree(
                    error.with_cause(tree_cause.clone()),
                ));
                continue;
            }
        };
        for path in paths {
            let stem = path
                .file_stem()
                .and_then(|stem| stem.to_str())
                .unwrap_or_default()
                .to_owned();
            // Check repository symlink confinement before reading any bytes so an escaping link
            // is never read and cannot spoof frontmatter `name:`.
            if let Some(root) = repo_root.as_deref()
                && let Err(error) = check_repo_embedded_file(&path, root)
            {
                let stored_key = format!("{workflow}~{stem}");
                tree.failed.insert(stored_key.clone());
                on_error(EmbeddedLoadError::File {
                    namespace,
                    key: stored_key,
                    path,
                    previous: None,
                    error,
                });
                continue;
            }
            #[derive(serde::Deserialize)]
            struct FrontmatterName {
                name: Option<String>,
            }
            let bare_name = read_text(&path)
                .ok()
                .and_then(|text| {
                    let (yaml, _) = frontmatter::split(&path, &text).ok()?;
                    frontmatter::from_yaml::<FrontmatterName>(yaml).ok()?.name
                })
                .unwrap_or(stem);
            let stored_key = format!("{workflow}~{bare_name}");
            let mut previous_path = None;
            let result = (|| {
                if bad_workflow {
                    return Err(DefinitionErr::new(
                        &path,
                        format!(
                            "workflow folder name {workflow:?} cannot hold embedded definitions; \
                             rename the workflow directory to use only ASCII letters, digits, \
                             `_`, and `-`"
                        ),
                    ));
                }
                check_definition_name(&path, &bare_name, target.validate_teams)?;
                if let Some(previous) = target.names.get(&stored_key) {
                    previous_path = Some(previous.clone());
                    return Err(DefinitionErr::new(
                        &path,
                        format!(
                            "definition '{bare_name}' in workflow '{workflow}' is declared by \
                             both {} and {}",
                            previous.display(),
                            path.display()
                        ),
                    ));
                }
                target.names.insert(stored_key.clone(), path.clone());
                let text = read_text(&path)
                    .map_err(|error| DefinitionErr::new(&path, error.to_string()))?;
                let (yaml, body) = frontmatter::split(&path, &text)?;
                refuse_non_home_env(&path, yaml, "workflow-embedded")?;
                let fm: AgentFrontmatter = frontmatter::parse(&path, yaml)?;
                fm.check_plus()
                    .map_err(|message| DefinitionErr::new(&path, message))?;
                frontmatter::description(
                    &path,
                    fm.description.as_deref(),
                    frontmatter::KeySyntax::Yaml,
                )?;
                refuse_embedded_frontmatter(&path, &fm)?;
                if scope == EmbeddedScope::Repo {
                    if fm.isolation.is_some() {
                        return Err(DefinitionErr::new(
                            &path,
                            format!(
                                "sets `isolation`, which repository workflow definitions may not \
                                 set; declare it in ~/.rimz/{namespace}/<name>.md or pass \
                                 --isolation"
                            ),
                        ));
                    }
                    if fm.mode == Some(crate::agents::PermissionMode::AutoApprove) {
                        return Err(DefinitionErr::new(
                            &path,
                            format!(
                                "sets mode `auto-approve`, which repository workflow definitions \
                                 may not set; declare it in ~/.rimz/{namespace}/<name>.md or pass \
                                 --auto-approve"
                            ),
                        ));
                    }
                }
                tree.definitions.insert(
                    stored_key.clone(),
                    Definition {
                        path: path.clone(),
                        pack: None,
                        workflow: Some(workflow.to_owned()),
                        body: body.trim().to_owned(),
                        frontmatter: fm,
                        extras: TomlExtras::default(),
                    },
                );
                Ok(())
            })();
            if let Err(error) = result {
                tree.failed.insert(stored_key.clone());
                on_error(EmbeddedLoadError::File {
                    namespace,
                    key: stored_key,
                    path,
                    previous: previous_path,
                    error,
                });
            }
        }
    }
}

fn load_embedded_workflows(
    agents_home: &Path,
    packs: &ResolvedPacks,
    catalog: &SkillCatalog,
    agents: &mut Namespace,
    subagents: &mut Namespace,
    names: &mut BTreeMap<String, PathBuf>,
    loaded: &mut LoadedDefinitions,
) {
    let workflows_dir = crate::disk::paths::workflows_dir_under(agents_home);
    let workflows = match crate::packs::InstalledWorkflows::from_packs(agents_home, packs) {
        Ok(workflows) => workflows,
        Err(error) => {
            loaded.errors.push(
                DefinitionErr::new(&workflows_dir, error.to_string())
                    .with_cause(DefinitionCause::WorkflowProblem),
            );
            return;
        }
    };
    let validate_teams = super::AgentsConfig::default().teams;
    let read_text = |path: &Path| catalog.read_text(path);
    let mut target = EmbeddedFolderTarget {
        validate_teams: &validate_teams,
        agents,
        subagents,
        names,
    };
    for (workflow, dir) in workflows.active() {
        let cause = if dir.starts_with(&workflows_dir) {
            DefinitionCause::WorkflowProblem
        } else {
            DefinitionCause::PackProblem
        };
        load_embedded_workflow_folder(
            workflow,
            dir,
            EmbeddedScope::Machine,
            &cause,
            &mut target,
            &read_text,
            |err| match err {
                EmbeddedLoadError::Tree(error) => loaded.errors.push(error),
                EmbeddedLoadError::File {
                    key,
                    path,
                    previous,
                    error,
                    ..
                } => {
                    let entry = loaded.failed.entry(key).or_default();
                    if let Some(previous) = previous {
                        entry.insert(previous);
                    }
                    entry.insert(path);
                    loaded.errors.push(error);
                }
            },
        );
    }
}

/// `commands` are the `[agents.commands]` names checked for collisions and team role references.
pub fn load(
    agents_home: &Path,
    skills: SkillCheck<'_>,
    commands: &CommandsConfig,
    config_path: &Path,
    tiers: &super::tiers::TierConfig,
    auto_compact_default: Option<super::AutoCompactDefault>,
) -> LoadedDefinitions {
    load_resolved(
        agents_home,
        skills,
        commands,
        config_path,
        tiers,
        auto_compact_default,
        &crate::packs::resolve(agents_home),
    )
}

fn load_resolved(
    agents_home: &Path,
    skills: SkillCheck<'_>,
    commands: &CommandsConfig,
    config_path: &Path,
    tiers: &super::tiers::TierConfig,
    auto_compact_default: Option<super::AutoCompactDefault>,
    packs: &ResolvedPacks,
) -> LoadedDefinitions {
    let catalog = Arc::new(SkillCatalog::new(skills, agents_home, packs));
    let mut loaded = LoadedDefinitions::default();
    loaded.warnings.clone_from(&packs.warnings);
    loaded.errors.extend(packs.problems.iter().map(|problem| {
        DefinitionErr::new(&problem.path, &problem.message).with_cause(DefinitionCause::PackProblem)
    }));
    let sources = catalog::Catalog::new(
        agents_home,
        packs,
        commands,
        config_path,
        &catalog,
        &mut loaded,
    );
    loaded.consensus_pieces = ConsensusPieces::new(agents_home, &sources.claims["traits"]);
    if let Ok(inventory) = catalog.chain.inventory(|_| true) {
        for problem in inventory
            .conflicts
            .values()
            .chain(inventory.pack_problems.values().flatten())
        {
            loaded.errors.push(
                DefinitionErr::new(&problem.path, &problem.message)
                    .with_cause(DefinitionCause::PackProblem),
            );
        }
        for (pack, problems) in inventory.pack_problems {
            loaded
                .pack_problems
                .entry(pack)
                .or_default()
                .extend(problems);
        }
    }
    let installed: BTreeSet<_> = packs
        .record
        .sources
        .iter()
        .flat_map(|source| &source.packs)
        .map(|pack| pack.name.to_string())
        .collect();
    let mut agents = Namespace {
        packs: installed.clone(),
        ..Namespace::default()
    };
    let mut subagents = Namespace {
        packs: installed,
        ..Namespace::default()
    };
    for (name, claim) in &sources.claims["definitions"] {
        if let ClaimResolution::Conflict { claims, message } = claim {
            let error = DefinitionErr::new(&claims[0].path, message).with_cause(
                DefinitionCause::DependsOnFailed {
                    name: name.clone(),
                    subagent: false,
                },
            );
            for tree in [&mut agents, &mut subagents] {
                tree.failed.insert(name.clone());
                tree.problems.insert(name.clone(), error.clone());
            }
        }
    }
    let mut bases = BTreeMap::new();
    let mut pending: Vec<PendingBase<'_>> = Vec::new();
    let mut failed_bases = BTreeMap::new();
    for (name, claim) in &sources.claims["bases"] {
        if let ClaimResolution::Conflict { claims, message } = claim {
            failed_bases.insert(
                name.clone(),
                DefinitionErr::new(&claims[0].path, message).with_cause(
                    DefinitionCause::DependsOnFailed {
                        name: name.clone(),
                        subagent: false,
                    },
                ),
            );
        }
    }
    let mut names: BTreeMap<String, PathBuf> = BTreeMap::new();
    let mut base_paths: BTreeMap<String, PathBuf> = BTreeMap::new();
    for (namespace, tree) in [("agents", &mut agents), ("subagents", &mut subagents)] {
        for item in sources
            .items
            .iter()
            .filter(|item| item.kind.as_str() == namespace)
        {
            let path = &item.path;
            let name = &item.name;
            let kind_base = crate::agents::find_definition(name)
                .filter(|_| catalog::kind_base(item.kind, path, name));
            if kind_base.is_some() && !item.selected() {
                continue;
            }
            let qualified = item.pack.as_ref().map(|pack| format!("{pack}:{name}"));
            if item.excluded() {
                if let Some(key) = qualified {
                    let pack = item
                        .pack
                        .as_ref()
                        .map(ToString::to_string)
                        .unwrap_or_default();
                    let target = if matches!(item.fate, Some(ItemFate::ExcludedType)) {
                        format!("{pack} --type {namespace}")
                    } else {
                        format!("{pack}:{name} --type {namespace}")
                    };
                    tree.problems.insert(
                        key,
                        DefinitionErr::new(
                            path,
                            format!("pack item is excluded; run `rimz packs include {target}`"),
                        ),
                    );
                }
                continue;
            }
            let keys: Vec<_> = item
                .selected()
                .then(|| name.clone())
                .into_iter()
                .chain(qualified)
                .collect();
            let result = (|| {
                if kind_base.is_some()
                    && let Some(previous) = base_paths.insert(name.clone(), path.clone())
                {
                    bases.remove(name);
                    pending.retain(|base| base.keys[0] != *name);
                    loaded
                        .failed
                        .entry(name.clone())
                        .or_default()
                        .insert(previous.clone());
                    return Err(DefinitionErr::new(
                        path,
                        format!(
                            "harness base for {name} is declared by both {} and {}; keep one",
                            previous.display(),
                            path.display()
                        ),
                    ));
                }
                if let Some(definition) = kind_base
                    && !definition.spec().launch.takes_system_prompt()
                {
                    return Err(DefinitionErr::new(
                        path,
                        format!(
                            "{name} takes no system prompt, so this harness base can never reach a \
                             launch; delete {}",
                            path.display()
                        ),
                    ));
                }
                let text = catalog
                    .read_text(path)
                    .map_err(|error| DefinitionErr::new(path, error.to_string()))?;
                let (yaml, body) = frontmatter::split(path, &text)?;
                if let Some(definition) = kind_base {
                    let base_load = BaseLoad {
                        home: agents_home,
                        skills: &catalog,
                        tiers,
                        auto_compact_default,
                        traits: &sources.claims["traits"],
                    };
                    let (fm, rows) = base_load.rows(
                        path,
                        item.pack.as_ref(),
                        (name, definition),
                        (yaml, body),
                        false,
                    )?;
                    bases.insert(name.clone(), fm);
                    pending.push(PendingBase {
                        item,
                        keys: keys.clone(),
                        rows,
                    });
                    return Ok(());
                }
                let validate_teams = super::AgentsConfig::default().teams;
                check_definition_name(path, name, &validate_teams)?;
                for key in &keys {
                    if let Some(previous) = names.get(key) {
                        tree.failed.insert(key.clone());
                        loaded
                            .failed
                            .entry(key.clone())
                            .or_default()
                            .insert(previous.clone());
                        return Err(DefinitionErr::new(
                            path,
                            format!(
                                "definition '{name}' is declared by both {} and {}",
                                previous.display(),
                                path.display()
                            ),
                        ));
                    }
                    names.insert(key.clone(), path.clone());
                }
                if item.pack.is_some() {
                    refuse_non_home_env(path, yaml, "pack")?;
                }
                let fm: AgentFrontmatter = frontmatter::parse(path, yaml)?;
                fm.check_plus()
                    .map_err(|message| DefinitionErr::new(path, message))?;
                frontmatter::description(
                    path,
                    fm.description.as_deref(),
                    frontmatter::KeySyntax::Yaml,
                )?;
                refuse_embedded_frontmatter(path, &fm)?;
                let definition = Definition {
                    path: path.clone(),
                    pack: item.pack.clone(),
                    workflow: None,
                    body: body.trim().to_owned(),
                    frontmatter: fm,
                    extras: TomlExtras::default(),
                };
                for key in &keys {
                    tree.definitions.insert(key.clone(), definition.clone());
                }
                Ok(())
            })();
            if let Err(error) = result {
                let failed = Failed {
                    tree: &mut *tree,
                    failed_bases: &mut failed_bases,
                    loaded: &mut loaded,
                };
                failed.record(item, keys, kind_base.is_some(), error);
            }
        }
    }
    load_embedded_workflows(
        agents_home,
        packs,
        &catalog,
        &mut agents,
        &mut subagents,
        &mut names,
        &mut loaded,
    );
    // A recorded pack that failed to resolve, or to list its `agents/`, may ship a harness base.
    let broken_pack = packs.problems.first().cloned().or_else(|| {
        loaded
            .pack_problems
            .values()
            .flatten()
            .find(|problem| problem.path.ends_with("agents"))
            .cloned()
    });
    // Every kind left without a base takes its built-in one before the probe below, since a
    // base's child can run on another kind's built-in base.
    let built_in = BaseLoad {
        home: agents_home,
        skills: &catalog,
        tiers,
        auto_compact_default,
        traits: &sources.claims["traits"],
    }
    .built_ins(&mut bases, &mut failed_bases, broken_pack.as_ref());
    // A base's `subagents:` names a subagent that loads. A base that names a failed one fails,
    // which fails its kind's subagents in turn, so this settles before either tree resolves.
    // A subagent's first error here predates any refusal its own failure causes.
    let mut first_errors: Vec<DefinitionErr> = Vec::new();
    let written = |bases: &BTreeMap<String, AgentFrontmatter>, base: &PendingBase<'_>| {
        bases.get(&base.keys[0]).and_then(|fm| fm.subagents.clone())
    };
    while pending.iter().any(|base| written(&bases, base).is_some()) {
        let probe_ctx = Arc::new(LoadContext {
            shared: Arc::new(SharedLoadState {
                home: agents_home.to_owned(),
                bases: bases.clone(),
                base_paths: base_paths.clone(),
                built_in: built_in.clone(),
                failed_bases: failed_bases.clone(),
                skills: Arc::clone(&catalog),
                tiers: tiers.clone(),
                auto_compact_default,
            }),
            subagents: None,
        });
        let scope = LoadScope {
            context: &probe_ctx,
            traits: &sources.claims["traits"],
        };
        let (loadable, errors) = agent::loadable(agent::Resolver::new(
            scope,
            "subagents",
            [&subagents, &agents],
        ));
        for error in errors {
            if first_errors.iter().all(|first| first.path != error.path) {
                first_errors.push(error);
            }
        }
        let children: BTreeSet<String> = loadable
            .into_iter()
            .chain(pending.iter().map(|base| base.keys[0].clone()))
            .collect();
        let subagent_check = SubagentCheck::from_namespace(&subagents, &children, agents_home);
        let mut refused = Vec::new();
        for (index, base) in pending.iter_mut().enumerate() {
            let Some(listed) = written(&bases, base) else {
                continue;
            };
            match agent::base_subagents(&base.item.path, &listed, &subagent_check) {
                Ok(names) => base.rows.0.subagents = names,
                Err(error) => refused.push((index, error)),
            }
        }
        if refused.is_empty() {
            break;
        }
        for (index, error) in refused.into_iter().rev() {
            let base = pending.remove(index);
            bases.remove(&base.keys[0]);
            let failed = Failed {
                tree: &mut agents,
                failed_bases: &mut failed_bases,
                loaded: &mut loaded,
            };
            failed.record(base.item, base.keys, true, error);
        }
    }
    for base in pending {
        let origin = DefinitionOrigin::new(base.item.pack.as_ref(), None);
        let name = &base.keys[0];
        loaded.insert("agents", name, &base.item.path, &origin, base.rows.0);
        loaded.insert("subagents", name, &base.item.path, &origin, base.rows.1);
    }
    for (profiles, subagent) in [
        (&mut loaded.agent_profiles, false),
        (&mut loaded.subagent_profiles, true),
    ] {
        profiles.set_failed_bases(failed_bases.clone());
        // Only the harness base rows inserted above move onto another kind's base; a table with
        // none keeps no built-in rows, so it compares equal to an empty table.
        if profiles.0.is_empty() {
            continue;
        }
        profiles.set_built_in_bases(
            built_in
                .iter()
                .map(|(kind, rows)| {
                    (
                        kind.clone(),
                        if subagent { &rows.1 } else { &rows.0 }.clone(),
                    )
                })
                .collect(),
        );
    }
    // A public name belongs to exactly one tree; neither copy is loadable.
    for name in agents.definitions.keys() {
        if subagents.failed.contains(name) || subagents.definitions.contains_key(name) {
            agents.failed.insert(name.clone());
            subagents.failed.insert(name.clone());
        }
    }
    let shared = Arc::new(SharedLoadState {
        home: agents_home.to_owned(),
        bases,
        base_paths,
        built_in,
        failed_bases,
        skills: Arc::clone(&catalog),
        tiers: tiers.clone(),
        auto_compact_default,
    });
    let subagents_ctx = Arc::new(LoadContext {
        shared: Arc::clone(&shared),
        subagents: None,
    });
    let subagents_scope = LoadScope {
        context: &subagents_ctx,
        traits: &sources.claims["traits"],
    };
    let resolved_from = loaded.errors.len();
    // Children resolve first so an agent's `subagents:` checks against what loaded.
    agent::resolve_namespace(
        agent::Resolver::new(subagents_scope, "subagents", [&subagents, &agents]),
        &mut loaded,
    );
    let children: BTreeSet<String> = loaded.subagent_profiles.0.keys().cloned().collect();
    let agents_ctx = Arc::new(LoadContext {
        shared,
        subagents: Some(Arc::new(SubagentCheck::from_namespace(
            &subagents,
            &children,
            agents_home,
        ))),
    });
    let machine_profiles: BTreeSet<String> = [&agents, &subagents]
        .into_iter()
        .flat_map(|ns| {
            ns.definitions
                .keys()
                .chain(ns.failed.iter())
                .chain(ns.problems.keys())
        })
        .filter(|name| !name.contains('~') && crate::agents::find_runtime(name).is_none())
        .cloned()
        .collect();
    loaded.contexts = Some(LoadContexts {
        agents: Arc::clone(&agents_ctx),
        subagents: Arc::clone(&subagents_ctx),
        machine_profiles: Arc::new(machine_profiles),
        traits: Arc::new(sources.claims["traits"].clone()),
    });
    let agents_scope = LoadScope {
        context: &agents_ctx,
        traits: &sources.claims["traits"],
    };
    agent::resolve_namespace(
        agent::Resolver::new(agents_scope, "agents", [&agents, &subagents]),
        &mut loaded,
    );
    // Restore any first error recorded during the harness-base probe across both trees,
    // including a `subagents/` child's failed `agents/` parent.
    for error in &mut loaded.errors[resolved_from..] {
        if let Some(first) = first_errors.iter().find(|first| first.path == error.path) {
            *error = first.clone();
        }
    }
    // The resolver knows paths, not pack items; team::load appends its own fixes.
    for error in &mut loaded.errors[resolved_from..] {
        if let Some(item) = sources
            .items
            .iter()
            .find(|item| item.pack.is_some() && item.path == error.path)
        {
            error.message.push_str(&item.exclusion_fix());
        }
    }
    team::load(
        agents_scope,
        [&agents, &subagents],
        &sources,
        commands,
        &mut loaded,
    );
    loaded.failed.retain(|name, paths| {
        if crate::agents::find_runtime(name).is_some()
            && paths.iter().all(|path| {
                sources.items.iter().any(|item| {
                    item.pack.is_some() && item.path == *path && item.namespace() != "bases"
                })
            })
        {
            for error in loaded
                .errors
                .iter_mut()
                .filter(|error| paths.contains(&error.path))
            {
                error.cause = DefinitionCause::PackProblem;
            }
            return false;
        }
        !loaded.agent_profiles.0.contains_key(name)
            && !loaded.subagent_profiles.0.contains_key(name)
            && !loaded.teams.0.contains_key(name)
    });
    loaded
        .failed_teams
        .retain(|name| loaded.failed.contains_key(name));
    let declares = |tree: &Namespace, name: &str| {
        tree.definitions.contains_key(name) || tree.failed.contains(name)
    };
    loaded.failed_trees = loaded
        .failed
        .keys()
        .filter(|name| crate::agents::find_definition(name).is_none())
        .filter_map(
            |name| match (declares(&agents, name), declares(&subagents, name)) {
                (true, false) => Some((name.clone(), ProfileScope::Agents)),
                (false, true) => Some((name.clone(), ProfileScope::Subagents)),
                _ => None,
            },
        )
        .collect();
    let owned: BTreeSet<_> = loaded.failed.values().flatten().collect();
    for error in &mut loaded.errors {
        if !owned.contains(&error.path)
            && sources
                .items
                .iter()
                .any(|item| item.pack.is_some() && item.path == error.path)
        {
            error.cause = DefinitionCause::PackProblem;
        }
    }
    loaded.list_tuning();
    loaded.pack_items = sources.pack_items(&loaded, &catalog);
    loaded
}

impl LoadedDefinitions {
    /// Each kind at least one definition runs on through its built-in harness base.
    pub fn built_in_base_kinds(&self) -> BTreeSet<&str> {
        self.agent_profiles
            .0
            .values()
            .chain(self.subagent_profiles.0.values())
            .filter(|profile| {
                profile
                    .definition
                    .as_ref()
                    .is_some_and(|def| def.built_in_base(&profile.agent).is_some())
            })
            .map(|profile| profile.agent.as_str())
            .collect()
    }

    fn list_tuning(&mut self) {
        for row in &mut self.rows {
            let profiles = if row.namespace == "subagents" {
                &self.subagent_profiles
            } else {
                &self.agent_profiles
            };
            (row.effort, row.fast) = crate::harness::spec::listed_tuning(&row.name, profiles);
        }
    }

    fn insert(
        &mut self,
        namespace: &str,
        name: &str,
        source: &Path,
        origin: &DefinitionOrigin,
        profile: Profile,
    ) {
        self.rows.push(DefinitionRow {
            keep_warm: profile
                .keep_warm
                .as_ref()
                .and_then(|policy| policy.fields().max)
                .filter(|max| *max != super::KeepWarm::Off)
                .map(|max| super::KeepWarmFields {
                    max: Some(max),
                    while_clause: None,
                }),
            name: name.to_owned(),
            namespace: namespace.to_owned(),
            kind: profile.agent.clone(),
            model: profile.model.clone().or_else(|| {
                profile
                    .inherit_model
                    .then(|| super::INHERIT_MODEL.to_owned())
            }),
            tier: profile.model_tier.as_ref().map(|tier| tier.tier),
            tier_fallback: profile.model_tier.as_ref().map(|tier| tier.fell_back),
            // Set by `list_tuning` once every definition, its harness base included, has loaded.
            effort: None,
            fast: false,
            source: source.to_owned(),
            origin: origin.clone(),
            team: None,
            role: None,
            owns: Vec::new(),
            signals: Vec::new(),
        });
        let (profiles, sources) = if namespace == "agents" {
            (&mut self.agent_profiles, &mut self.sources.agent_profiles)
        } else {
            (
                &mut self.subagent_profiles,
                &mut self.sources.subagent_profiles,
            )
        };
        profiles.0.insert(name.to_owned(), profile);
        sources.insert(
            name.to_owned(),
            ProfileSource {
                path: source.to_owned(),
                origin: origin.clone(),
            },
        );
    }
}
