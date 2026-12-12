//! Per-machine settings, loaded from `~/.rimz/config.toml`, `theme.toml`, and `loop.toml`.
//! [`MachineConfigFiles`] is the ordered file registry, and [`ConfigEditor`] provides strict
//! effective reads plus comment-preserving writes and template merges. This module also owns
//! selectable theme-scheme lookup and validation.
//!
//! Full machine-config loads populate profiles and teams from Markdown definitions under the agents
//! home; config.toml owns machine launch preferences. Core-only attention, account,
//! dispatch-default and Sentry reads skip definitions, theme.toml, and loop.toml.
//!
//! This is the personal, never-committed tier. The project-committed tier is
//! `<root>/.rimz/config.toml`, `<root>/.rimz/{agents,subagents,teams,traits}/`,
//! and `<root>/.rimz/workflows/`, hashed for the executable surface in
//! [`crate::trust`]. Settings here are machine-wide preferences that tune how
//! RimZ drives *your* box or link *your* accounts, so they live outside the
//! repo and outside the trust hash — a clone never inherits them.
//!
//! A missing file is the default config, and unknown keys are ignored with a
//! visible warning so an older binary tolerates a newer file, except inside
//! `[middleware]`, where an unknown key is a core parse error. Runtime entry
//! points use [`MachineConfig::load_lenient`], which degrades a broken machine
//! file to built-in defaults for read-only views and room entry. A broken
//! Markdown definition drops only that definition from read-only views and
//! blocks launches with its source error. Strict [`MachineConfig::load`] backs
//! config inspection and reports precise errors. Room judgment checks
//! [`broken_machine_files`] and records warnings; launches and worktree
//! creation refuse an unreadable core config before creating a store event or
//! worktree.

use std::collections::{BTreeMap, BTreeSet, HashMap, hash_map::DefaultHasher};
use std::ffi::OsString;
use std::hash::{Hash, Hasher};
use std::path::{Path, PathBuf};
use std::sync::{Arc, LazyLock, Mutex};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use serde::{Deserialize, Serialize};

use crate::disk::parse_cache::StampedPath;
use crate::disk::paths::{self, rimz_home};
pub(crate) use crate::store::message::AutoCompact;

mod accounts;
mod agents;
mod animation;
mod attention;
mod auto_redeem;
mod capabilities;
mod color;
pub mod definitions;
mod diagnosis;
mod display;
mod edit;
pub mod effective;
pub(crate) mod engine;
use engine::is_inherit_model;
pub use engine::{
    HarnessRefusal, HarnessRefusalSurface, HarnessTarget, HarnessTargetKind, HarnessTargetModel,
    INHERIT_MODEL, Selection, TierExclusion,
};
mod gc;
mod glyphs;
mod harness;
pub mod keys;
mod logo;
mod loop_;
mod lsp;
mod mcps;
mod middleware;
mod mux;
mod notifications;
mod palette;
mod pets;
mod project_file;
mod remote;
mod remote_control;
mod resume;
mod scheme;
mod sentry;
mod sidebar;
mod skills;
mod theme;
mod throttle;
pub mod tiers;
mod tool_rules;
mod web;
mod worktree;

#[cfg(test)]
pub(crate) use accounts::UsageLimitUsd;
pub use accounts::{
    AccountBudgetConfigError, AccountCap, AccountCapParseError, AccountCapacityOverrides,
    AccountHistory, AccountLabelError, AccountsConfig, NamedAccount,
};
use agents::{AgentsConfig, SubagentProfilesConfig, split_repo_profile};
pub use agents::{
    CommandsConfig, DONE_STAGE, FlipCompact, HibernateConfig, HibernateScheduleErr, Isolation,
    LaunchPlacement, Profile, ProfilesConfig, PromptSource, RoleBinding, Schedule, SubagentsConfig,
    Team, TeamSignalBinding, TeamsConfig, display_profile_name, public_profile_name,
    split_embedded_profile, workflow_claims_profile,
};
pub(crate) use agents::{
    ProfileKey, ProfileReferrer, profile_key_claimed, qualify_profile_spec, repo_profile_key,
    resolve_profile_name, split_profile_key,
};
pub use animation::AnimationRole;
use animation::validate_glyph_cells;
pub(crate) use animation::{
    AnimationColor, AnimationEffect, AnimationSpec, AnimationSpeed, ThemeAnimationsConfig,
    UnreadEffect,
};
pub use attention::AttentionConfig;
use auto_redeem::parse_min_gain;
pub use auto_redeem::{AutoRedeemConfig, RedeemLevel, RedeemPolicy, SpendOrder};
pub use capabilities::RimzEntry;
pub use color::{ColorDepth, ThemeColor, ThemeMode};
pub(crate) use color::{PaletteRole, Semantic, nearest_xterm_index, parse_hex, xterm_rgb};
pub use diagnosis::ConfigFileDiagnosis;
pub use display::{
    BudgetBarConfig, ContextMeterConfig, ContextMeterScale, PixelMode, ProviderTabsMode,
};
pub(crate) use display::{
    BudgetBurnRateConfig, CardDensityMode, ContextBand, DisplayConfig, HighlightStepsConfig,
    PopupConfig, ScrollbarMode,
};
pub use edit::{ConfigEditErr, ConfigEditor, MergeAction, MergeReport};
pub(crate) use edit::{remove_keeping_comments, set_item_keeping_comments};
pub(crate) use gc::GcConfig;
pub use gc::{HistoryRetention, parse_older_than};
pub use glyphs::{GlyphRole, ThemeGlyphsConfig};
use glyphs::{is_named_glyph_set, validate_glyph_source};
use harness::IdleCompactParseError;
pub use harness::{
    AutoCompactDefault, AutoCompactWindow, CompactSeat, DayCap, HarnessConfig, IdleCompact,
    KeepWarm, KeepWarmFields, KeepWarmPolicy, LifetimeSource,
};
pub(crate) use logo::{parse_logo_svg, read_logo_file};
pub(crate) use loop_::WaitMeta;
pub use loop_::{
    CapacityWait, CapacityWaitErr, CheckOn, LaunchKind, LoopConfig, OverlapPolicy, RefusedRow,
    TaskEntry, TaskTarget, Tasks, ThrottleSwitch, WatchSpec, has_absolute_task_root,
};
pub use lsp::{LspConfig, LspPolicy, LspServerConfig, LspServerKind};
pub(crate) use mcps::unlisted_refusal;
pub use mcps::{McpListErr, McpName, mcp_capabilities, mcps_limit, served_marks, server_mark};
pub use middleware::MiddlewareConfig;
pub use mux::{MultiplexerConfig, MuxStatusBar, RoomStyle};
pub(crate) use mux::{MuxConfig, RoomConfig};
pub(crate) use mux::{TmuxConfig, TmuxExtendedKeysFormat, TmuxPaneBorderStatus, ZellijConfig};
#[cfg(test)]
pub(crate) use mux::{TmuxPaneBorderLines, ZellijClipboard, ZellijForceClose};
use notifications::NotificationsConfigErr;
pub(crate) use notifications::{
    DesktopNotificationMode, NotificationSoundMode, NotifyConditionAgent, RenderMode, TemplateVars,
    render_template,
};
pub use notifications::{NotificationKind, NotificationsPrefs};
#[cfg(test)]
pub(crate) use notifications::{NotificationTrigger, NotifyCondition, NotifyHandler};
pub use palette::{CombinationFields, CombinationKey, CombinationKeyErr, PaletteConfig, PinNotice};
pub(crate) use pets::PetsGlyphMode;
pub use pets::{CellAspect, PetsConfig};
pub use project_file::{ProjectKeyNotice, project_key_notices};
pub use remote::RemoteConfig;
pub(crate) use remote_control::RemoteControlConfig;
pub use resume::ResumeConfig;
#[cfg(test)]
pub(crate) use scheme::parse_scheme_text;
pub(crate) use scheme::{
    DEFAULT_SCHEME, ParsedScheme, explicit_scheme, parse_colors, resolve_inline_palette,
};
pub use scheme::{SchemeSwatch, scheme_swatches};
pub(crate) use sentry::SentryConfig;
pub use sidebar::SidebarConfig;
pub use skills::{
    PromptReference, PromptReferenceKind, SkillName, prompt_references, skill_is_callable,
};
pub(crate) use skills::{SkillListErr, deserialize_optional_skill_list, validate_skill_list};
pub(crate) use theme::InlinePalette;
#[cfg(test)]
pub(crate) use theme::{InlineAnsiColors, InlinePrimaryColors};
pub use theme::{ThemeConfig, ThemeProviderStyle, ThemeStyle};
pub use throttle::ThrottleConfig;
pub use tool_rules::ToolRule;
use web::WebPrefs;
pub use worktree::{WorktreeBase, WorktreeConfig, WorktreeHooks, WorktreeHooksConfigErr};

/// Default render base grid: 100ms, or 10Hz.
const DEFAULT_REFRESH_MS: u16 = 100;

/// Minimum accepted render base grid. Prevents accidental busy-spins from
/// config typos while leaving room for faster test or local tuning.
const MIN_REFRESH_MS: u16 = 16;

/// Maximum accepted render base grid. Higher values make input and overlay
/// event latency visibly worse, so keep slow data polling on `--tick-seconds`.
const MAX_REFRESH_MS: u16 = 1_000;

const CONFIG_FILE: &str = "config.toml";
const THEME_FILE: &str = "theme.toml";
const LOOP_FILE: &str = "loop.toml";
const MACHINE_CONFIG_TEMPLATE: &str = include_str!("config/templates/config.template.toml");
const MACHINE_THEME_TEMPLATE: &str = include_str!("config/templates/theme.template.toml");
const MACHINE_LOOP_TEMPLATE: &str = include_str!("config/templates/loop.template.toml");

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum MachineConfigFileKind {
    Core,
    Theme,
    Loop,
}

impl MachineConfigFileKind {
    const ALL: [Self; 3] = [Self::Core, Self::Theme, Self::Loop];

    fn file_name(self) -> &'static str {
        match self {
            Self::Core => CONFIG_FILE,
            Self::Theme => THEME_FILE,
            Self::Loop => LOOP_FILE,
        }
    }

    fn template(self) -> &'static str {
        match self {
            Self::Core => MACHINE_CONFIG_TEMPLATE,
            Self::Theme => MACHINE_THEME_TEMPLATE,
            Self::Loop => MACHINE_LOOP_TEMPLATE,
        }
    }
}

/// One file in the ordered per-machine config set.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct MachineConfigFile {
    path: PathBuf,
    template: &'static str,
}

impl MachineConfigFile {
    pub fn path(&self) -> &Path {
        &self.path
    }

    pub fn template(&self) -> &'static str {
        self.template
    }
}

/// Canonical paths and templates for the three per-machine config files.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct MachineConfigFiles {
    core_path: PathBuf,
    agents_home: PathBuf,
}

impl MachineConfigFiles {
    /// Resolve the current machine's config roots.
    fn machine() -> Self {
        Self::from_paths(rimz_home().join(CONFIG_FILE), paths::agents_home())
    }

    /// Build an explicit config set for tests and tooling.
    fn from_paths(core_path: impl Into<PathBuf>, agents_home: impl Into<PathBuf>) -> Self {
        Self {
            core_path: core_path.into(),
            agents_home: agents_home.into(),
        }
    }

    pub fn core_path(&self) -> &Path {
        &self.core_path
    }

    fn agents_home(&self) -> &Path {
        &self.agents_home
    }

    /// Files in persistence and display order: core, theme, loop.
    pub fn ordered(&self) -> [MachineConfigFile; 3] {
        MachineConfigFileKind::ALL.map(|kind| MachineConfigFile {
            path: self.path(kind),
            template: kind.template(),
        })
    }

    fn path(&self, kind: MachineConfigFileKind) -> PathBuf {
        if kind == MachineConfigFileKind::Core {
            return self.core_path.clone();
        }
        self.core_path
            .parent()
            .unwrap_or_else(|| Path::new("."))
            .join(kind.file_name())
    }

    fn file(&self, kind: MachineConfigFileKind) -> MachineConfigFile {
        MachineConfigFile {
            path: self.path(kind),
            template: kind.template(),
        }
    }
}

const CONFIG_STAMP_TTL: Duration = Duration::from_secs(2);
/// Attempts to obtain a quiet input stamp unchanged across a config read.
const STABLE_READ_ATTEMPTS: u8 = 3;
// ponytail: mtime quiescence; require atomic writes if config gains a RimZ writer.
const STABLE_READ_QUIET: Duration = Duration::from_millis(50);

type FileMemoCache<K, T> = Mutex<HashMap<K, FileMemo<T>>>;

static LOAD_MEMO: LazyLock<Mutex<HashMap<LoadMemoKey, LoadMemo>>> =
    LazyLock::new(|| Mutex::new(HashMap::new()));
static CORE_MEMO: LazyLock<FileMemoCache<(PathBuf, PathBuf), CoreConfig>> =
    LazyLock::new(|| Mutex::new(HashMap::new()));
static LOOP_MEMO: LazyLock<FileMemoCache<(PathBuf, Option<OsString>), LoopConfig>> =
    LazyLock::new(|| Mutex::new(HashMap::new()));

/// Drop the memos that hold `config.toml`, the core memo and the full machine load, so a read
/// after this process's own write of it sees the write within their TTL too.
fn forget_core_memos() {
    if let Ok(mut memo) = CORE_MEMO.lock() {
        memo.clear();
    }
    if let Ok(mut memo) = LOAD_MEMO.lock() {
        memo.clear();
    }
}

/// Drop the memos that hold `loop.toml`, the loop memo and the full machine load, so a read
/// after this process's own write of it sees the write within their TTL too.
pub(crate) fn forget_loop_memos() {
    if let Ok(mut memo) = LOOP_MEMO.lock() {
        memo.clear();
    }
    if let Ok(mut memo) = LOAD_MEMO.lock() {
        memo.clear();
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Hash)]
struct LoadMemoKey {
    config_path: PathBuf,
    agents_home: PathBuf,
    in_mount_view: bool,
    scope: LoadMemoScope,
}

#[derive(Clone, Debug, PartialEq, Eq, Hash)]
enum LoadMemoScope {
    Frameless { cwd: Option<PathBuf> },
    Framed(FramedLoadMemoKey),
}

#[derive(Clone, Debug, PartialEq, Eq, Hash)]
struct FramedLoadMemoKey {
    rimz_home: PathBuf,
    home: Option<OsString>,
    tmpdir: Option<OsString>,
    xdg_roots: [Option<OsString>; 4],
    provider_skill_homes: Vec<(&'static str, Option<PathBuf>)>,
}

impl LoadMemoKey {
    fn current(config_path: &Path, agents_home: &Path, in_mount_view: bool) -> Self {
        let scope = match crate::utils::env::current_frame() {
            Some(frame) => {
                let env = frame.env();
                let provider_skill_homes = if in_mount_view {
                    Vec::new()
                } else {
                    crate::agents::all_definitions()
                        .map(|definition| {
                            let path = definition.skills_home(env).map(|home| {
                                crate::utils::env::absolute_path(&home).unwrap_or(home)
                            });
                            (definition.spec().kind, path)
                        })
                        .collect()
                };
                LoadMemoScope::Framed(FramedLoadMemoKey {
                    rimz_home: paths::rimz_home(),
                    home: crate::utils::env::var_os("HOME"),
                    tmpdir: crate::utils::env::var_os("TMPDIR"),
                    xdg_roots: [
                        crate::utils::env::var_os("XDG_CONFIG_HOME"),
                        crate::utils::env::var_os("XDG_STATE_HOME"),
                        crate::utils::env::var_os("XDG_DATA_HOME"),
                        crate::utils::env::var_os("XDG_CACHE_HOME"),
                    ],
                    provider_skill_homes,
                })
            }
            None => LoadMemoScope::Frameless {
                cwd: crate::utils::env::current_dir().ok(),
            },
        };
        Self {
            config_path: config_path.to_path_buf(),
            agents_home: agents_home.to_path_buf(),
            in_mount_view,
            scope,
        }
    }
}

#[derive(Debug)]
struct LoadMemo {
    stamp: ConfigStamp,
    config: Arc<MachineConfig>,
    last_verified: Instant,
}

struct FileMemo<T> {
    stamp: StampedPath,
    value: Arc<T>,
    last_verified: Instant,
}

#[derive(Debug, thiserror::Error)]
pub enum ConfigErr {
    #[error(
        "cannot {action}: {message}; correct {path}, then retry{}",
        if *.show_strict_hint {
            "; `rimz config get` shows the strict error"
        } else {
            ""
        }
    )]
    UnreadableCore {
        path: PathBuf,
        action: &'static str,
        message: String,
        show_strict_hint: bool,
    },
    #[error("invalid per-machine worktree config at {path}: {source}")]
    Worktree {
        path: PathBuf,
        #[source]
        source: WorktreeHooksConfigErr,
    },
    #[error("{0}")]
    Definition(definitions::DefinitionErr),
    /// Displays without the file, which both reporters prefix themselves from
    /// [`Self::path`]: `rimz doctor` renders `{path} is invalid: {error}` and
    /// the start notice `{path}: {detail}`.
    #[error("{message}")]
    Theme { path: PathBuf, message: String },
    #[error("cannot access {path}: {source}")]
    Io {
        path: PathBuf,
        #[source]
        source: std::io::Error,
    },
    #[error("cannot load {path} — the file has a TOML error")]
    Parse {
        path: PathBuf,
        #[source]
        diagnosis: Box<ConfigFileDiagnosis>,
    },
    #[error("invalid per-machine agents config at {path}: {source}")]
    Agents {
        path: PathBuf,
        #[source]
        source: crate::harness::spec::LayoutErr,
    },
    #[error("invalid per-machine notifications config at {path}: {source}")]
    Notifications {
        path: PathBuf,
        #[source]
        source: NotificationsConfigErr,
    },
    #[error("invalid per-machine account budget at {path}: {source}")]
    AccountBudget {
        path: PathBuf,
        #[source]
        source: AccountBudgetConfigError,
    },
    #[error("invalid per-machine account at {path}: {source}")]
    Account {
        path: PathBuf,
        #[source]
        source: Box<crate::agents::LoginConfigErr>,
    },
    #[error(
        "removed config table in {path}: {detail} (run `rimz config init --print` for the current shape)"
    )]
    RemovedTable { path: PathBuf, detail: String },
    #[error("removed config key in {path}: {detail}")]
    RemovedKey { path: PathBuf, detail: String },
}

impl ConfigErr {
    /// The per-machine file that failed to load.
    pub fn path(&self) -> &Path {
        match self {
            Self::Definition(error) => &error.path,
            Self::Io { path, .. }
            | Self::UnreadableCore { path, .. }
            | Self::Parse { path, .. }
            | Self::Theme { path, .. }
            | Self::Agents { path, .. }
            | Self::Notifications { path, .. }
            | Self::Worktree { path, .. }
            | Self::AccountBudget { path, .. }
            | Self::Account { path, .. }
            | Self::RemovedTable { path, .. }
            | Self::RemovedKey { path, .. } => path,
        }
    }

    /// The validation failure without file/location context, for callers
    /// reporting a value error rather than a broken file.
    fn validation_message(&self) -> String {
        match self {
            Self::Parse { diagnosis, .. } => diagnosis.raw_message().to_owned(),
            Self::Definition(error) => error.message.clone(),
            Self::Theme { message, .. } => message.clone(),
            Self::Agents { source, .. } => source.to_string(),
            Self::Notifications { source, .. } => source.to_string(),
            Self::Worktree { source, .. } => source.to_string(),
            Self::AccountBudget { source, .. } => source.to_string(),
            Self::Account { source, .. } => source.to_string(),
            Self::Io { .. }
            | Self::UnreadableCore { .. }
            | Self::RemovedTable { .. }
            | Self::RemovedKey { .. } => self.to_string(),
        }
    }

    /// The classified TOML failure, when this error came from parsing a file.
    pub fn diagnosis(&self) -> Option<&ConfigFileDiagnosis> {
        match self {
            Self::Parse { diagnosis, .. } => Some(diagnosis),
            _ => None,
        }
    }
}

pub type Result<T> = std::result::Result<T, ConfigErr>;

/// Non-fatal configuration findings retained for user-facing entry points.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct ConfigNotices {
    /// Load errors, including TOML diagnoses, retained when a file falls back to defaults.
    pub unreadable_files: BTreeMap<PathBuf, String>,
    legacy_core_roots: bool,
    pub unknown_keys: Vec<UnknownConfigKey>,
    pub key_bindings: BTreeMap<String, String>,
    pub definition_errors: Vec<definitions::DefinitionErr>,
    pub definition_warnings: Vec<crate::packs::Problem>,
    pub failed_definitions: BTreeMap<String, BTreeSet<PathBuf>>,
    /// [`definitions::LoadedDefinitions::failed_trees`].
    pub failed_trees: BTreeMap<String, effective::ProfileScope>,
    /// [`definitions::LoadedDefinitions::failed_teams`].
    pub failed_teams: BTreeSet<String>,
    /// Scoped setting labels silently running on the host off Linux, for doctor only.
    pub scoped_fallbacks: Vec<String>,
    pub skipped_loop_tasks: BTreeMap<String, String>,
}

/// A key ignored while loading a per-machine config file.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct UnknownConfigKey {
    pub path: PathBuf,
    pub key: String,
}

impl std::fmt::Display for UnknownConfigKey {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        if self.key == "lsp.kill-floor-percent" {
            return write!(
                formatter,
                "config key `{}` in {} is retired and has no effect; the watchdog now stops servers at the reserve (`reserve-percent`, `reserve-min`); run `rimz setup` to remove it",
                self.key,
                self.path.display()
            );
        }
        if let Some(fix) = retired_key_fix(&self.key) {
            return write!(
                formatter,
                "config key `{}` in {} is retired and has no effect; {fix}; run `rimz setup` to remove it",
                self.key,
                self.path.display()
            );
        }
        write!(
            formatter,
            "unknown config key `{}` in {} — ignored; run `rimz setup` to remove it",
            self.key,
            self.path.display()
        )
    }
}

/// Where a retired config key moved or how to replace it, for the load warning and the
/// `rimz config` refusal.
fn retired_key_fix(key: &str) -> Option<String> {
    if key == "sidebar.trunk" {
        return Some(
            "trunk resolves per repository from `origin/HEAD`, then `main`, then `master`; \
             set a repository's default branch with `git remote set-head origin <branch>`"
                .to_owned(),
        );
    }
    if matches!(key, "throttle.check" | "throttle.check-timeout") {
        return Some(
            "delete it from ~/.rimz/config.toml; `[middleware] launch` replaces it".to_owned(),
        );
    }
    let new = match key {
        "resume.auto_redeem" => "level",
        "resume.auto_redeem_min_gain" => "min_gain",
        "resume.spend_order" => "spend_order",
        _ => return None,
    };
    Some(format!(
        "set `{new}` under `[harness.auto_redeem]`, or under a provider's subtable such as `[harness.auto_redeem.codex]`"
    ))
}

/// The defining layer and its own qualified pack parent, independent of the source path.
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
#[serde(tag = "origin", rename_all = "lowercase")]
pub enum DefinitionOrigin {
    Mine {
        #[serde(skip_serializing_if = "Option::is_none")]
        inherits: Option<String>,
    },
    Pack {
        pack: crate::packs::PackName,
        #[serde(skip_serializing_if = "Option::is_none")]
        inherits: Option<String>,
    },
    Workflow {
        workflow: String,
        #[serde(skip_serializing_if = "Option::is_none")]
        inherits: Option<String>,
    },
    Project,
}

impl Default for DefinitionOrigin {
    fn default() -> Self {
        Self::Mine { inherits: None }
    }
}

impl DefinitionOrigin {
    fn new(pack: Option<&crate::packs::PackName>, parent: Option<&str>) -> Self {
        let inherits = parent
            .filter(|parent| parent.contains(':'))
            .map(str::to_owned);
        match pack {
            Some(pack) => Self::Pack {
                pack: pack.clone(),
                inherits,
            },
            None => Self::Mine { inherits },
        }
    }

    fn for_workflow(workflow: &str, parent: Option<&str>) -> Self {
        let inherits = parent
            .filter(|parent| parent.contains(':'))
            .map(str::to_owned);
        Self::Workflow {
            workflow: workflow.to_owned(),
            inherits,
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
struct ProfileSource {
    path: PathBuf,
    origin: DefinitionOrigin,
}

/// Definition files and origins for the effective configured agent-spec catalog.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct AgentSpecSources {
    agent_profiles: BTreeMap<String, ProfileSource>,
    subagent_profiles: BTreeMap<String, ProfileSource>,
    teams: BTreeMap<String, PathBuf>,
    commands: BTreeMap<String, PathBuf>,
}

impl AgentSpecSources {
    pub fn profile_origin(
        &self,
        scope: effective::ProfileScope,
        name: &str,
    ) -> Option<&DefinitionOrigin> {
        self.profile_source(scope, name)
            .map(|source| &source.origin)
    }

    pub fn team(&self, name: &str) -> Option<&Path> {
        self.teams.get(name).map(PathBuf::as_path)
    }

    pub fn profile(&self, scope: effective::ProfileScope, name: &str) -> Option<&Path> {
        self.profile_source(scope, name)
            .map(|source| source.path.as_path())
    }

    fn profile_source(&self, scope: effective::ProfileScope, name: &str) -> Option<&ProfileSource> {
        match scope {
            effective::ProfileScope::Agents => self.agent_profiles.get(name),
            effective::ProfileScope::Subagents => self.subagent_profiles.get(name),
        }
    }

    pub fn command(&self, name: &str) -> Option<&Path> {
        self.commands.get(name).map(PathBuf::as_path)
    }
}

impl ConfigNotices {
    fn add_unknown_keys(&mut self, path: &Path, keys: Vec<String>) {
        self.unknown_keys
            .extend(keys.into_iter().map(|key| UnknownConfigKey {
                path: path.to_path_buf(),
                key,
            }));
    }

    fn add_loop_warnings(&mut self, path: &Path, config: &LoopConfig) {
        self.skipped_loop_tasks
            .extend(config.skipped_tasks.0.iter().filter_map(|(name, entry)| {
                entry
                    .root_warning(name, path)
                    .map(|warning| (name.clone(), warning))
            }));
    }

    fn add_key_bindings(&mut self, config: &MachineConfig) {
        if config.room.style == mux::RoomStyle::Native {
            self.unknown_keys
                .retain(|notice| notice.key != "keys" && !notice.key.starts_with("keys."));
        }
        config.resolve_room_keymap(&mut self.key_bindings);
        keys::sidebar::SidebarKeymap::resolve(&config.keys.sidebar, &mut self.key_bindings);
    }
}

/// Per-machine configuration. Unknown keys normally warn rather than refusing
/// the file. [`NamedAccount`] is strict: a mistyped `home` must not launch into
/// another home, so newer account fields can make an older binary refuse it.
/// Every field defaults so the smallest useful file is a single section.
#[derive(Clone, Debug, Default, Deserialize, Serialize, PartialEq, Eq)]
#[serde(default)]
pub struct MachineConfig {
    #[serde(skip_serializing_if = "ThrottleConfig::is_empty")]
    pub throttle: ThrottleConfig,
    pub middleware: MiddlewareConfig,
    pub tiers: tiers::TierConfig,
    #[serde(deserialize_with = "deserialize_model_aliases")]
    pub models: BTreeMap<crate::ids::AgentKind, BTreeMap<String, String>>,
    pub lsp: LspConfig,
    /// IANA time zone for displayed times and scheduling. Unset or unknown
    /// falls back to the system zone.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub timezone: Option<String>,
    pub room: RoomConfig,
    pub keys: keys::KeysConfig,
    pub mux: MuxConfig,
    pub accounts: AccountsConfig,
    pub remote_control: RemoteControlConfig,
    pub remote: RemoteConfig,
    pub notifications: NotificationsPrefs,
    pub palette: PaletteConfig,
    pub sidebar: SidebarConfig,
    pub zellij: ZellijConfig,
    pub tmux: TmuxConfig,
    pub resume: ResumeConfig,
    #[serde(deserialize_with = "harness::deserialize_checked")]
    pub harness: HarnessConfig,
    pub gc: GcConfig,
    pub sentry: SentryConfig,
    pub web: WebPrefs,
    #[serde(skip_serializing_if = "ThemeConfig::is_unset")]
    pub theme: ThemeConfig,
    pub agents: AgentsConfig,
    pub subagents: SubagentProfilesConfig,
    #[serde(default, skip_serializing_if = "LoopConfig::is_empty")]
    pub r#loop: LoopConfig,
    #[serde(skip)]
    pub notices: ConfigNotices,
    #[serde(skip)]
    pub definition_contexts: definitions::LoadContexts,
}

impl MachineConfig {
    /// Refuse a config-dependent action when lenient loading lost the core file.
    pub fn require_readable_core(&self, action: &'static str) -> Result<()> {
        let path = Self::config_path();
        if let Some(message) = self.notices.unreadable_files.get(&path) {
            return Err(ConfigErr::UnreadableCore {
                path,
                action,
                message: message.clone(),
                show_strict_hint: !self.notices.legacy_core_roots,
            });
        }
        Ok(())
    }

    pub fn require_readable_core_for_launch(&self) -> Result<()> {
        self.require_readable_core("launch")
    }

    /// The generated loop per-machine config reference.
    pub fn template_loop() -> &'static str {
        MachineConfigFileKind::Loop.template()
    }

    /// The core per-machine config path: `$RIMZ_HOME/config.toml`.
    pub fn config_path() -> PathBuf {
        MachineConfigFiles::machine().path(MachineConfigFileKind::Core)
    }

    /// The loop per-machine config path: `$RIMZ_HOME/loop.toml`.
    pub fn loop_path() -> PathBuf {
        MachineConfigFiles::machine().path(MachineConfigFileKind::Loop)
    }

    /// The theme per-machine config path: `$RIMZ_HOME/theme.toml`.
    pub fn theme_path() -> PathBuf {
        MachineConfigFiles::machine().path(MachineConfigFileKind::Theme)
    }

    /// Load uncached per-machine settings with strict core and loop validation.
    /// Missing files use defaults; a theme that cannot be read or parsed warns and
    /// falls back to the built-in theme. Broken Markdown definitions remain in
    /// notices alongside the good definitions.
    pub fn load() -> Result<Self> {
        Self::load_with_agent_spec_sources().map(|(config, _)| config)
    }

    /// Load per-machine config with [`Self::load`]'s per-file rules, together with
    /// the declaring file for every configured agent profile and command.
    pub fn load_with_agent_spec_sources() -> Result<(Self, AgentSpecSources)> {
        let files = MachineConfigFiles::machine();
        Self::load_from_with_agent_spec_sources_in_view(
            files.core_path(),
            files.agents_home(),
            &crate::agents::ambient_env(),
            Isolation::process_in_mount_view(),
        )
    }

    /// Strictly load only the per-machine loop task file. Missing file is the
    /// default loop config.
    pub fn load_loop() -> Result<LoopConfig> {
        let files = MachineConfigFiles::machine();
        load_optional(&files.path(MachineConfigFileKind::Loop), parse_loop_text)
            .map(|loop_| loop_.unwrap_or_default())
    }

    pub(crate) fn load_palette_from(path: &Path) -> PaletteConfig {
        recover_parsed(
            path,
            parse_core_text_collecting,
            &mut ConfigNotices::default(),
        )
        .value
        .palette
    }

    /// Load memoized per-machine config for a runtime entry point. Unlike [`Self::load`],
    /// broken core and loop TOML also degrade to built-in defaults with a warning. Both
    /// loaders recover an unreadable or malformed theme the same way and retain Markdown
    /// definition failures in notices alongside the good definitions.
    pub fn load_lenient() -> Arc<Self> {
        let files = MachineConfigFiles::machine();
        Self::load_lenient_with_memo(files.core_path(), files.agents_home())
    }

    /// Load per-machine `config.toml` and `theme.toml` leniently without scanning Markdown
    /// definitions, packs, workflows, or `loop.toml`.
    pub fn load_settings_lenient() -> Arc<Self> {
        let files = MachineConfigFiles::machine();
        Self::load_settings_lenient_from(
            files.core_path(),
            &files.path(MachineConfigFileKind::Theme),
        )
    }

    fn sanitize_notifications_lenient(&mut self, core_path: &Path) {
        if let Err(err) = validate_notifications_config(&self.notifications, core_path) {
            tracing::warn!(
                error = %err,
                "per-machine notifications config invalid; using built-in defaults",
            );
            self.notifications = NotificationsPrefs::default();
        }
    }

    fn load_settings_lenient_from(core_path: &Path, theme_path: &Path) -> Arc<Self> {
        let core = (*read_core_lenient(core_path)).clone();
        let theme = ThemeConfig::load_lenient_from(theme_path);
        let mut config = Self::assemble(core, theme, LoopConfig::default());
        config.sanitize_notifications_lenient(core_path);
        Arc::new(config)
    }

    /// Load machine files and Markdown definitions from explicit roots for tests and tooling.
    fn load_from(config_path: &Path, agents_home: &Path) -> Result<Self> {
        Self::load_from_with_agent_spec_sources_in_view(
            config_path,
            agents_home,
            &crate::agents::ambient_env(),
            Isolation::process_in_mount_view(),
        )
        .map(|(config, _)| config)
    }

    /// `env` resolves provider skill roots for the scoped skill check.
    #[cfg(test)]
    fn load_from_with_agent_spec_sources(
        config_path: &Path,
        agents_home: &Path,
        env: &BTreeMap<String, String>,
    ) -> Result<(Self, AgentSpecSources)> {
        Self::load_from_with_agent_spec_sources_in_view(
            config_path,
            agents_home,
            env,
            Isolation::in_mount_view(env),
        )
    }

    fn load_from_with_agent_spec_sources_in_view(
        config_path: &Path,
        agents_home: &Path,
        env: &BTreeMap<String, String>,
        in_mount_view: bool,
    ) -> Result<(Self, AgentSpecSources)> {
        #[cfg(feature = "testkit")]
        record_machine_config_load("strict");
        let files = MachineConfigFiles::from_paths(config_path, agents_home);
        let theme_path = files.path(MachineConfigFileKind::Theme);
        let loop_path = files.path(MachineConfigFileKind::Loop);

        let core = load_parsed_optional(files.core_path(), parse_core_text_collecting)?;
        validate_account_budgets(&core.value.accounts, files.core_path())?;
        let mut notices = ConfigNotices::default();
        let theme = recover_parsed(&theme_path, parse_theme_text_collecting, &mut notices);
        let loop_ = load_parsed_optional(&loop_path, parse_loop_text_collecting)?;

        notices.add_unknown_keys(files.core_path(), core.unknown_keys);
        notices.add_unknown_keys(&theme_path, theme.unknown_keys);
        notices.add_unknown_keys(&loop_path, loop_.unknown_keys);
        notices.add_loop_warnings(&loop_path, &loop_.value);
        let mut config = Self::assemble(core.value, theme.value, loop_.value);
        validate_notifications_config(&config.notifications, files.core_path())?;
        validate_worktree_config(&config.agents.worktree, files.core_path())?;
        let sources =
            config.load_definitions(agents_home, config_path, env, in_mount_view, &mut notices);
        notices.add_key_bindings(&config);
        config.notices = notices;
        Ok((config, sources))
    }

    #[cfg(test)]
    fn load_lenient_from(
        config_path: &Path,
        agents_home: &Path,
        env: &BTreeMap<String, String>,
    ) -> Self {
        Self::load_lenient_from_in_view(
            config_path,
            agents_home,
            env,
            Isolation::in_mount_view(env),
        )
    }

    fn load_lenient_from_in_view(
        config_path: &Path,
        agents_home: &Path,
        env: &BTreeMap<String, String>,
        in_mount_view: bool,
    ) -> Self {
        #[cfg(feature = "testkit")]
        record_machine_config_load("lenient");
        let files = MachineConfigFiles::from_paths(config_path, agents_home);
        let theme_path = files.path(MachineConfigFileKind::Theme);
        let loop_path = files.path(MachineConfigFileKind::Loop);

        let mut notices = ConfigNotices::default();
        let core = recover_parsed(files.core_path(), parse_core_text_collecting, &mut notices);
        let legacy = legacy_roots_without_core(config_path);
        if !legacy.is_empty() {
            let home = paths::rimz_home();
            notices.legacy_core_roots = true;
            notices.unreadable_files.insert(
                config_path.to_path_buf(),
                format!(
                    "{} has no config.toml but legacy RimZ roots exist. {}",
                    home.display(),
                    paths::legacy_roots_fix(&legacy, &home),
                ),
            );
        }
        let theme = recover_parsed(&theme_path, parse_theme_text_collecting, &mut notices);
        let loop_ = recover_parsed(&loop_path, parse_loop_text_collecting, &mut notices);

        notices.add_unknown_keys(files.core_path(), core.unknown_keys);
        notices.add_unknown_keys(&theme_path, theme.unknown_keys);
        notices.add_unknown_keys(&loop_path, loop_.unknown_keys);
        notices.add_loop_warnings(&loop_path, &loop_.value);
        let mut config = Self::assemble(core.value, theme.value, loop_.value);
        config.sanitize_notifications_lenient(files.core_path());
        config.load_definitions(agents_home, config_path, env, in_mount_view, &mut notices);
        notices.add_key_bindings(&config);
        config.notices = notices;
        config
    }

    pub fn parse_text(path: &Path, text: &str, agents_home: &Path) -> Result<Self> {
        Self::parse_text_with_agents_home_in_view(
            path,
            text,
            agents_home,
            false,
            &crate::agents::ambient_env(),
            Isolation::process_in_mount_view(),
        )
    }

    fn parse_text_for_edit(path: &Path, text: &str, agents_home: &Path) -> Result<Self> {
        Self::parse_text_with_agents_home_in_view(
            path,
            text,
            agents_home,
            true,
            &crate::agents::ambient_env(),
            Isolation::process_in_mount_view(),
        )
    }

    #[cfg(test)]
    fn parse_text_with_agents_home(
        path: &Path,
        text: &str,
        agents_home: &Path,
        ignore_broken_definitions: bool,
        env: &BTreeMap<String, String>,
    ) -> Result<Self> {
        Self::parse_text_with_agents_home_in_view(
            path,
            text,
            agents_home,
            ignore_broken_definitions,
            env,
            Isolation::in_mount_view(env),
        )
    }

    fn parse_text_with_agents_home_in_view(
        path: &Path,
        text: &str,
        agents_home: &Path,
        ignore_broken_definitions: bool,
        env: &BTreeMap<String, String>,
        in_mount_view: bool,
    ) -> Result<Self> {
        match path.file_name().and_then(|name| name.to_str()) {
            Some(THEME_FILE) => Ok(Self::assemble(
                CoreConfig::default(),
                parse_theme_text(path, text)?,
                LoopConfig::default(),
            )),
            Some(LOOP_FILE) => Ok(Self::assemble(
                CoreConfig::default(),
                ThemeConfig::default(),
                parse_loop_text(path, text)?,
            )),
            _ => {
                let core = parse_core_text(path, text)?;
                validate_notifications_config(&core.notifications, path)?;
                validate_worktree_config(&core.agents.worktree, path)?;
                validate_account_budgets(&core.accounts, path)?;
                let mut config =
                    Self::assemble(core, ThemeConfig::default(), LoopConfig::default());
                let mut notices = ConfigNotices::default();
                config.load_definitions(agents_home, path, env, in_mount_view, &mut notices);
                if ignore_broken_definitions {
                    // An edit judges config.toml's own keys; the definition set's
                    // failures surface at launch and must not lock the editor out.
                    let own_keys = AgentsConfig {
                        profiles: ProfilesConfig::default(),
                        teams: TeamsConfig::default(),
                        ..config.agents.clone()
                    };
                    validate_agents_file(&own_keys, &SubagentProfilesConfig::default(), path)?;
                }
                notices.add_key_bindings(&config);
                config.notices = notices;
                Ok(config)
            }
        }
    }

    /// Parse one per-machine config file's text and return the key paths serde
    /// ignored, dotted, in the file's own table coordinates.
    fn parse_text_unknown_keys(path: &Path, text: &str) -> Result<Vec<String>> {
        match path.file_name().and_then(|name| name.to_str()) {
            Some(THEME_FILE) => parse_unknown_keys::<ThemeFile>(path, text),
            Some(LOOP_FILE) => parse_unknown_keys::<LoopConfig>(path, text),
            _ => parse_unknown_keys::<CoreConfig>(path, text),
        }
    }

    fn assemble(core: CoreConfig, theme: ThemeConfig, loop_: LoopConfig) -> Self {
        Self {
            throttle: core.throttle,
            middleware: core.middleware,
            tiers: core.tiers,
            models: core.models,
            lsp: core.lsp,
            timezone: core.timezone,
            room: core.room,
            keys: core.keys,
            mux: core.mux,
            accounts: core.accounts,
            remote_control: core.remote_control,
            remote: core.remote,
            notifications: core.notifications,
            palette: core.palette,
            sidebar: core.sidebar,
            zellij: core.zellij,
            tmux: core.tmux,
            resume: core.resume,
            harness: core.harness,
            gc: core.gc,
            sentry: core.sentry,
            web: core.web,
            theme,
            agents: core.agents,
            subagents: core.subagents,
            r#loop: loop_,
            notices: ConfigNotices::default(),
            definition_contexts: definitions::LoadContexts::default(),
        }
    }

    /// A machine-configured pin, without resolving adapter aliases.
    pub fn model_alias(&self, kind: &crate::ids::AgentKind, name: &str) -> Option<&str> {
        self.models.get(kind)?.get(name).map(String::as_str)
    }

    fn load_definitions(
        &mut self,
        agents_home: &Path,
        config_path: &Path,
        env: &BTreeMap<String, String>,
        in_mount_view: bool,
        notices: &mut ConfigNotices,
    ) -> AgentSpecSources {
        let host_only = !cfg!(target_os = "linux");
        if host_only {
            self.fall_back_to_host_isolation(notices);
        }
        let check = if !in_mount_view {
            definitions::SkillCheck::Check {
                env,
                machine_isolation: self.agents.isolation,
                cwd: None,
            }
        } else {
            definitions::SkillCheck::Skip
        };
        let loaded = definitions::load(
            agents_home,
            check,
            &self.agents.commands,
            config_path,
            &self.tiers,
            self.harness.auto_compact_default(),
        );
        self.agents.profiles = loaded.agent_profiles;
        self.subagents.profiles = loaded.subagent_profiles;
        self.agents.teams.0.extend(loaded.teams.0);
        // A team file that failed shadows the built-in team of its name, as a healthy one does.
        self.agents
            .teams
            .0
            .retain(|name, _| !loaded.failed_teams.contains(name));
        self.definition_contexts = loaded.contexts;
        notices.failed_definitions = loaded.failed;
        notices.failed_trees = loaded.failed_trees;
        notices.failed_teams = loaded.failed_teams;
        notices.definition_errors.extend(loaded.errors);
        notices.definition_warnings.extend(loaded.warnings);
        if let Err(error) = validate_agents_file(&self.agents, &self.subagents, agents_home) {
            notices.definition_errors.push(definitions::DefinitionErr {
                path: agents_home.to_path_buf(),
                message: error.validation_message(),
                cause: definitions::DefinitionCause::Invalid,
            });
        }
        let mut sources = loaded.sources;
        sources.commands.extend(
            self.agents
                .commands
                .0
                .keys()
                .map(|name| (name.clone(), config_path.to_path_buf())),
        );
        if host_only {
            self.fall_back_to_host_isolation(notices);
        }
        sources
    }

    /// Off Linux, silently replace configured scoped isolation with host and retain labels only
    /// for doctor. Idempotent: runs before definitions load for machine policy and again after for
    /// profiles. The definition skill check resolves host off Linux on its own.
    fn fall_back_to_host_isolation(&mut self, notices: &mut ConfigNotices) {
        if self.agents.isolation.is_scoped() {
            self.agents.isolation = Isolation::Host;
            notices.scoped_fallbacks.push("agents.isolation".into());
        }
        let profiles = self
            .agents
            .profiles
            .0
            .iter_mut()
            .chain(self.subagents.profiles.0.iter_mut());
        for (name, profile) in profiles {
            if profile.isolation.is_some_and(Isolation::is_scoped) {
                profile.isolation = Some(Isolation::Host);
                notices.scoped_fallbacks.push(format!("profile {name}"));
            }
        }
    }

    pub fn time_zone(&self) -> jiff::tz::TimeZone {
        resolve_time_zone(self.timezone.as_deref())
    }

    /// Read the time zone through the memoized core-only lenient reader.
    pub(crate) fn load_time_zone_lenient() -> jiff::tz::TimeZone {
        resolve_time_zone(read_core_lenient(&Self::config_path()).timezone.as_deref())
    }

    /// Failures for one unloaded definition name, including each source path, then the
    /// failures they rest on down to the files to fix.
    /// A loader drops a definition that fails to load, so its name is absent
    /// from the loaded tables yet not undefined: a path that reports a missing
    /// team or profile asks this first and calls the name undefined only on
    /// `None`.
    pub fn definition_failure_for(&self, name: &str) -> Option<String> {
        let failed = &self.notices.failed_definitions;
        let errors_at = |paths: &BTreeSet<PathBuf>| {
            self.notices
                .definition_errors
                .iter()
                .filter(|notice| paths.contains(&notice.path))
                .collect::<Vec<_>>()
        };
        let line = |notice: &definitions::DefinitionErr| {
            format!("{}: {}", notice.path.display(), notice.message)
        };
        let mut seen = failed.get(name)?.clone();
        let mut chain = errors_at(&seen);
        let mut detail = chain
            .iter()
            .map(|notice| line(notice))
            .collect::<Vec<_>>()
            .join("\n\n");
        let mut next = 0;
        while let Some(notice) = chain.get(next).copied() {
            next += 1;
            let definitions::DefinitionCause::DependsOnFailed { name, .. } = &notice.cause else {
                continue;
            };
            let Some(paths) = failed.get(name) else {
                continue;
            };
            let unseen = paths.difference(&seen).cloned().collect();
            for cause in errors_at(&unseen) {
                // A name conflict's dependents already carry its message.
                if !notice.message.contains(&cause.message) {
                    detail.push_str("\ncaused by: ");
                    detail.push_str(&line(cause));
                }
                chain.push(cause);
            }
            seen.extend(unseen);
        }
        Some(detail)
    }

    /// Formatted failure details for every unloaded machine definition name.
    pub(crate) fn failed_definition_details(&self) -> BTreeMap<String, String> {
        self.notices
            .failed_definitions
            .keys()
            .filter_map(|name| {
                self.definition_failure_for(name)
                    .map(|detail| (name.clone(), detail))
            })
            .collect()
    }

    /// Unowned definition-set failures (a namespace collision, an unreadable home tree)
    /// refuse every launch. Pack- and workflow-scoped diagnostics do not fail the set.
    fn unattributed_definition_failure(&self) -> Option<String> {
        let owned: std::collections::BTreeSet<&PathBuf> =
            self.notices.failed_definitions.values().flatten().collect();
        let lines: Vec<String> = self
            .notices
            .definition_errors
            .iter()
            .filter(|notice| {
                !matches!(
                    notice.cause,
                    definitions::DefinitionCause::PackProblem
                        | definitions::DefinitionCause::WorkflowProblem
                ) && !owned.contains(&notice.path)
            })
            .map(|notice| format!("{}: {}", notice.path.display(), notice.message))
            .collect();
        (!lines.is_empty()).then(|| lines.join("\n\n"))
    }

    pub fn headline_spec(&self) -> crate::agents::spending::HeadlineSpec {
        crate::agents::spending::HeadlineSpec {
            mode: self.sidebar.spend_window,
            timezone: self.timezone.clone(),
        }
    }

    #[cfg(test)]
    fn load_with_memo(config_path: &Path, agents_home: &Path) -> Self {
        let env = crate::agents::ambient_env();
        Self::load_lenient_with_memo_in_view(
            config_path,
            agents_home,
            Isolation::in_mount_view(&env),
        )
        .as_ref()
        .clone()
    }

    fn load_lenient_with_memo(config_path: &Path, agents_home: &Path) -> Arc<Self> {
        Self::load_lenient_with_memo_in_view(
            config_path,
            agents_home,
            Isolation::process_in_mount_view(),
        )
    }

    fn load_lenient_with_memo_in_view(
        config_path: &Path,
        agents_home: &Path,
        in_mount_view: bool,
    ) -> Arc<Self> {
        let key = LoadMemoKey::current(config_path, agents_home, in_mount_view);
        let now = Instant::now();
        if let Ok(memo) = LOAD_MEMO.lock()
            && let Some(cached) = memo.get(&key)
            && now.duration_since(cached.last_verified) <= CONFIG_STAMP_TTL
        {
            return cached.config.clone();
        }

        let stamp = ConfigStamp::from_inputs(config_path, agents_home);

        if let Ok(mut memo) = LOAD_MEMO.lock()
            && let Some(cached) = memo.get_mut(&key)
            && cached.stamp == stamp
        {
            cached.last_verified = now;
            return cached.config.clone();
        }

        let env = crate::agents::ambient_env();
        let read = || {
            Arc::new(Self::load_lenient_from_in_view(
                config_path,
                agents_home,
                &env,
                in_mount_view,
            ))
        };
        // A hand-edited theme.toml can be rewritten in place. A read that races
        // the editor may parse a valid prefix whose missing fields serde fills
        // with built-ins, e.g. `[theme.pets] enabled = true` without `pet`
        // becomes "rocky". Cache only after the input stamp is quiet and
        // unchanged across the read.
        if let Some((stamp, config)) = read_stable(
            stamp,
            || ConfigStamp::from_inputs(config_path, agents_home),
            ConfigStamp::modified_within,
            read,
        ) {
            if let Ok(mut memo) = LOAD_MEMO.lock() {
                memo.insert(
                    key,
                    LoadMemo {
                        stamp,
                        config: config.clone(),
                        last_verified: now,
                    },
                );
            }
            return config;
        }

        if let Ok(memo) = LOAD_MEMO.lock()
            && let Some(cached) = memo.get(&key)
        {
            return cached.config.clone();
        }
        read()
    }

    pub(crate) fn load_stamp_generation() -> u64 {
        let config_path = Self::config_path();
        let agents_home = paths::agents_home();
        let _ = Self::load_lenient_with_memo(&config_path, &agents_home);
        let in_mount_view = Isolation::process_in_mount_view();
        let key = LoadMemoKey::current(&config_path, &agents_home, in_mount_view);
        if let Ok(memo) = LOAD_MEMO.lock()
            && let Some(cached) = memo.get(&key)
        {
            return hash_config_stamp(&cached.stamp);
        }
        hash_config_stamp(&ConfigStamp::from_inputs(&config_path, &agents_home))
    }
}

/// Diagnose parse, I/O, and semantic failures across the per-machine config files and Markdown
/// definitions. The core check covers TOML, removed keys, accounts, account budgets, and a
/// switched-on `[notifications]` table; the theme check validates every configured palette source.
/// Runtime loading remains lenient; this feeds room judgment and `rimz doctor`.
pub fn broken_machine_files() -> Vec<ConfigErr> {
    broken_machine_files_in(&MachineConfigFiles::machine())
}

fn broken_machine_files_in(files: &MachineConfigFiles) -> Vec<ConfigErr> {
    let mut errors = Vec::new();
    match load_optional(files.core_path(), parse_core_text) {
        Ok(Some(core)) => {
            for (_, source) in core.accounts.budget_errors() {
                errors.push(ConfigErr::AccountBudget {
                    path: files.core_path().to_path_buf(),
                    source,
                });
            }
            errors.extend(
                crate::agents::LoginCatalog::room_view(&core.accounts)
                    .1
                    .into_values()
                    .map(|source| ConfigErr::Account {
                        path: files.core_path().to_path_buf(),
                        source: Box::new(source),
                    }),
            );
            if core.notifications.enabled {
                errors.extend(
                    validate_notifications_config(&core.notifications, files.core_path()).err(),
                );
            }
        }
        Ok(None) => {}
        Err(error) => errors.push(error),
    }
    let theme_path = files.path(MachineConfigFileKind::Theme);
    match load_optional(&theme_path, parse_theme_text) {
        Ok(Some(theme)) => {
            let messages = scheme::validate_theme(&theme)
                .into_iter()
                .chain(logo::validate_logos(&theme));
            errors.extend(messages.map(|message| ConfigErr::Theme {
                path: theme_path.clone(),
                message,
            }))
        }
        Ok(None) => {}
        Err(error) => errors.push(error),
    }
    errors.extend(load_optional(&files.path(MachineConfigFileKind::Loop), parse_loop_text).err());
    let config = MachineConfig::load_lenient_from_in_view(
        files.core_path(),
        files.agents_home(),
        &crate::agents::ambient_env(),
        Isolation::process_in_mount_view(),
    );
    errors.extend(
        config
            .notices
            .definition_errors
            .into_iter()
            .map(ConfigErr::Definition),
    );
    errors
}

fn hash_config_stamp(stamp: &ConfigStamp) -> u64 {
    let mut hasher = DefaultHasher::new();
    stamp.hash(&mut hasher);
    hasher.finish()
}

fn read_stable<S: PartialEq, T>(
    mut stamp: S,
    mut restamp: impl FnMut() -> S,
    modified_within: impl Fn(&S, Duration) -> bool,
    mut read: impl FnMut() -> T,
) -> Option<(S, T)> {
    for _ in 0..STABLE_READ_ATTEMPTS {
        if modified_within(&stamp, STABLE_READ_QUIET) {
            std::thread::sleep(STABLE_READ_QUIET);
            stamp = restamp();
            continue;
        }

        let value = read();
        let after = restamp();
        if after == stamp {
            return Some((stamp, value));
        }
        stamp = after;
    }
    None
}

#[derive(Clone, Debug, Hash, PartialEq, Eq)]
struct ConfigStamp {
    core: StampedPath,
    theme: StampedPath,
    loop_: StampedPath,
    definitions: Vec<StampedPath>,
    legacy_roots: Vec<PathBuf>,
}

impl ConfigStamp {
    fn from_inputs(config_path: &Path, agents_home: &Path) -> Self {
        let files = MachineConfigFiles::from_paths(config_path, agents_home);
        let packs = crate::packs::resolve(agents_home);
        let packs_dir = paths::packs_dir(agents_home);
        let definitions = definitions::source_paths(agents_home)
            .into_iter()
            .chain(std::iter::once(packs_dir.join("installed.json")))
            .chain(packs.record.sources.iter().flat_map(|source| {
                let entry = packs_dir.join(&source.entry);
                [entry.join("rimz-packs.toml"), entry]
            }))
            .chain(
                packs
                    .packs
                    .iter()
                    .flat_map(|pack| definitions::source_paths(&pack.root)),
            )
            .chain(packs.problems.iter().map(|problem| problem.path.clone()))
            .chain(
                crate::agents::skills::SkillChain::from_resolved(agents_home, &packs)
                    .roots()
                    .iter()
                    .flat_map(|root| skill_library_paths(root)),
            )
            .map(|path| StampedPath::of(&path))
            .collect();
        Self {
            core: StampedPath::of(files.core_path()),
            theme: StampedPath::of(&files.path(MachineConfigFileKind::Theme)),
            loop_: StampedPath::of(&files.path(MachineConfigFileKind::Loop)),
            definitions,
            legacy_roots: legacy_roots_without_core(config_path),
        }
    }

    fn modified_within(&self, quiet: Duration) -> bool {
        let Ok(now) = SystemTime::now().duration_since(UNIX_EPOCH) else {
            return true;
        };
        [&self.core, &self.theme, &self.loop_]
            .into_iter()
            .chain(self.definitions.iter())
            .any(|path| stamped_path_modified_within(path, now, quiet))
    }
}

fn legacy_roots_without_core(config_path: &Path) -> Vec<PathBuf> {
    if config_path != MachineConfig::config_path()
        || crate::disk::entry_exists(config_path).unwrap_or(true)
    {
        return Vec::new();
    }
    paths::legacy_config_roots()
}

/// The skill files a scoped load reads for `skills:` checks, plus the
/// directories whose listing changes when a skill is added or removed.
fn skill_library_paths(skills: &Path) -> Vec<PathBuf> {
    let mut paths = vec![skills.to_path_buf()];
    let Ok(entries) = std::fs::read_dir(skills) else {
        return paths;
    };
    let mut skills: Vec<_> = entries
        .filter_map(|entry| Some(entry.ok()?.path()))
        .collect();
    skills.sort();
    for skill in skills {
        paths.push(skill.join("SKILL.md"));
        paths.push(skill.join("agents/openai.yaml"));
        paths.push(skill);
    }
    paths
}

fn stamped_path_modified_within(path: &StampedPath, now: Duration, quiet: Duration) -> bool {
    let stamp = path.stamp;
    if stamp.modified_secs == 0 && stamp.modified_nanos == 0 {
        return false;
    }
    let modified = Duration::new(stamp.modified_secs, stamp.modified_nanos);
    match now.checked_sub(modified) {
        Some(age) => age < quiet,
        None => true,
    }
}

/// Resolve an optional IANA name to a zone, falling back to the system zone.
pub(crate) fn resolve_time_zone(name: Option<&str>) -> jiff::tz::TimeZone {
    name.map(str::trim)
        .filter(|name| !name.is_empty())
        .and_then(|name| jiff::tz::TimeZone::get(name).ok())
        .unwrap_or_else(jiff::tz::TimeZone::system)
}

#[derive(Clone, Default, Deserialize)]
#[serde(default)]
struct CoreConfig {
    throttle: ThrottleConfig,
    middleware: MiddlewareConfig,
    tiers: tiers::TierConfig,
    #[serde(deserialize_with = "deserialize_model_aliases")]
    models: BTreeMap<crate::ids::AgentKind, BTreeMap<String, String>>,
    lsp: LspConfig,
    agents: AgentsConfig,
    subagents: SubagentProfilesConfig,
    timezone: Option<String>,
    room: RoomConfig,
    keys: keys::KeysConfig,
    mux: MuxConfig,
    accounts: AccountsConfig,
    remote_control: RemoteControlConfig,
    remote: RemoteConfig,
    notifications: NotificationsPrefs,
    palette: PaletteConfig,
    sidebar: SidebarConfig,
    zellij: ZellijConfig,
    tmux: TmuxConfig,
    resume: ResumeConfig,
    #[serde(deserialize_with = "harness::deserialize_checked")]
    harness: HarnessConfig,
    gc: GcConfig,
    sentry: SentryConfig,
    web: WebPrefs,
}

fn deserialize_model_aliases<'de, D: serde::Deserializer<'de>>(
    deserializer: D,
) -> std::result::Result<BTreeMap<crate::ids::AgentKind, BTreeMap<String, String>>, D::Error> {
    let models =
        BTreeMap::<crate::ids::AgentKind, BTreeMap<String, String>>::deserialize(deserializer)?;
    for (kind, aliases) in &models {
        if !crate::agents::known_kinds().any(|known| known == kind.as_str()) {
            return Err(serde::de::Error::custom(format!(
                "models.{kind}: unknown agent kind; use one of {}",
                crate::agents::known_kinds().collect::<Vec<_>>().join(", ")
            )));
        }
        for (alias, id) in aliases {
            if id.trim().is_empty() {
                return Err(serde::de::Error::custom(format!(
                    "models.{kind}.{alias}: model ID must not be empty"
                )));
            }
            if aliases.contains_key(id)
                || crate::agents::find_definition(kind.as_str())
                    .is_some_and(|adapter| adapter.is_model_alias(id))
            {
                return Err(serde::de::Error::custom(format!(
                    "models.{kind}.{alias}: {id} is an alias; pin a full model id"
                )));
            }
        }
    }
    Ok(models)
}

#[derive(Default, Deserialize)]
#[serde(default)]
struct ThemeFile {
    theme: ThemeConfig,
    colors: Option<InlinePalette>,
}

#[derive(Debug)]
struct Parsed<T> {
    value: T,
    unknown_keys: Vec<String>,
}

impl<T: Default> Default for Parsed<T> {
    fn default() -> Self {
        Self {
            value: T::default(),
            unknown_keys: Vec::new(),
        }
    }
}

#[cfg(feature = "testkit")]
fn record_machine_config_load(kind: &str) {
    use std::io::Write;

    crate::testkit::WORK_COUNTERS
        .machine_config_loads
        .fetch_add(1, std::sync::atomic::Ordering::Relaxed);
    let Some(path) = crate::utils::env::var_os("RIMZ_TEST_MACHINE_CONFIG_LOAD_LOG") else {
        return;
    };
    if let Ok(mut file) = std::fs::OpenOptions::new()
        .create(true)
        .append(true)
        .open(path)
    {
        let _ = writeln!(file, "{kind}");
    }
}

fn load_optional<T>(path: &Path, parse: fn(&Path, &str) -> Result<T>) -> Result<Option<T>> {
    match std::fs::read_to_string(path) {
        Ok(text) => parse(path, &text).map(Some),
        Err(err)
            if err.kind() == std::io::ErrorKind::NotFound
                && !crate::disk::entry_exists(path).unwrap_or(true) =>
        {
            Ok(None)
        }
        Err(source) => Err(ConfigErr::Io {
            path: path.to_path_buf(),
            source,
        }),
    }
}

fn load_parsed_optional<T: Default>(
    path: &Path,
    parse: fn(&Path, &str) -> Result<Parsed<T>>,
) -> Result<Parsed<T>> {
    load_optional(path, parse).map(Option::unwrap_or_default)
}

fn recover<T>(result: Result<Option<T>>, notices: &mut ConfigNotices) -> Option<T> {
    match result {
        Ok(opt) => opt,
        Err(err) => {
            let (config, detail) = err
                .diagnosis()
                .map(|diagnosis| (diagnosis.path().display().to_string(), diagnosis.summary()))
                .unwrap_or_default();
            tracing::warn!(
                error = %err,
                config = %config,
                detail = %detail,
                "per-machine config unreadable; using built-in defaults for this file",
            );
            let message = if detail.is_empty() {
                err.to_string()
            } else {
                format!("{err}: {detail}")
            };
            notices
                .unreadable_files
                .insert(err.path().to_owned(), message);
            None
        }
    }
}

fn recover_parsed<T: Default>(
    path: &Path,
    parse: fn(&Path, &str) -> Result<Parsed<T>>,
    notices: &mut ConfigNotices,
) -> Parsed<T> {
    recover(load_optional(path, parse), notices).unwrap_or_default()
}

fn read_file_lenient<K: Eq + Hash, T: Default>(
    key: K,
    path: &Path,
    memo: &Mutex<HashMap<K, FileMemo<T>>>,
    parse: fn(&Path, &str) -> Result<Parsed<T>>,
) -> Arc<T> {
    let now = Instant::now();
    if let Ok(memo) = memo.lock()
        && let Some(cached) = memo.get(&key)
        && cached.stamp.path == path
        && now.duration_since(cached.last_verified) <= CONFIG_STAMP_TTL
    {
        return cached.value.clone();
    }

    let stamp = StampedPath::of(path);
    if let Ok(mut memo) = memo.lock()
        && let Some(cached) = memo.get_mut(&key)
        && cached.stamp == stamp
    {
        cached.last_verified = now;
        return cached.value.clone();
    }

    let read = || Arc::new(recover_parsed(path, parse, &mut ConfigNotices::default()).value);
    if let Some((stamp, value)) = read_stable(
        stamp,
        || StampedPath::of(path),
        |stamp, quiet| {
            let Ok(now) = SystemTime::now().duration_since(UNIX_EPOCH) else {
                return true;
            };
            stamped_path_modified_within(stamp, now, quiet)
        },
        read,
    ) {
        if let Ok(mut memo) = memo.lock() {
            memo.insert(
                key,
                FileMemo {
                    stamp,
                    value: value.clone(),
                    last_verified: now,
                },
            );
        }
        return value;
    }

    if let Ok(memo) = memo.lock()
        && let Some(cached) = memo.get(&key)
        && cached.stamp.path == path
    {
        return cached.value.clone();
    }
    read()
}

/// The core file alone, shared under the full lenient load's TTL and quiet-stamp guard.
fn read_core_lenient(path: &Path) -> Arc<CoreConfig> {
    read_file_lenient(
        (path.to_path_buf(), paths::rimz_home()),
        path,
        &CORE_MEMO,
        parse_core_text_collecting,
    )
}

fn parse_core_text(path: &Path, text: &str) -> Result<CoreConfig> {
    parse_core_text_collecting(path, text).map(|parsed| parsed.value)
}

fn parse_core_text_collecting(path: &Path, text: &str) -> Result<Parsed<CoreConfig>> {
    check_removed_core_keys(path, text)?;
    parse_toml_collecting(path, text)
}

#[cfg(test)]
fn parse_core_text_strict(path: &Path, text: &str) -> Result<CoreConfig> {
    let core = parse_core_text(path, text)?;
    validate_account_budgets(&core.accounts, path)?;
    if core.notifications.enabled {
        validate_notifications_config(&core.notifications, path)?;
    }
    Ok(core)
}

fn validate_account_budgets(accounts: &AccountsConfig, path: &Path) -> Result<()> {
    accounts
        .validate_budgets()
        .map_err(|source| ConfigErr::AccountBudget {
            path: path.to_path_buf(),
            source,
        })?;
    crate::agents::LoginCatalog::from_config(accounts)
        .map(|_| ())
        .map_err(|source| ConfigErr::Account {
            path: path.to_path_buf(),
            source: Box::new(source),
        })
}

fn parse_unknown_keys<'de, T>(path: &Path, text: &'de str) -> Result<Vec<String>>
where
    T: Deserialize<'de>,
{
    parse_toml_collecting::<T>(path, text).map(|parsed| parsed.unknown_keys)
}

/// Parses `text` as `T` and collects every key `T` leaves unread, as a dotted path, for the
/// unknown-key notice. A hand-written `Deserialize` that meets a key it does not know consumes
/// the value as `serde::de::IgnoredAny`, so the key is reported here; returning an error instead
/// fails the whole file on a strict load and drops it to defaults on a lenient one.
fn parse_toml_collecting<'de, T>(path: &Path, text: &'de str) -> Result<Parsed<T>>
where
    T: Deserialize<'de>,
{
    let deserializer = toml::Deserializer::parse(text).map_err(|source| ConfigErr::Parse {
        path: path.to_path_buf(),
        diagnosis: Box::new(ConfigFileDiagnosis::from_toml_de(path, text, &source)),
    })?;
    let mut ignored = Vec::new();
    let value = serde_ignored::deserialize::<_, _, T>(deserializer, |path| {
        ignored.push(path.to_string());
    })
    .map_err(|source| ConfigErr::Parse {
        path: path.to_path_buf(),
        diagnosis: Box::new(ConfigFileDiagnosis::from_toml_de(path, text, &source)),
    })?;
    Ok(Parsed {
        value,
        unknown_keys: ignored,
    })
}

fn parse_theme_text(path: &Path, text: &str) -> Result<ThemeConfig> {
    parse_theme_text_collecting(path, text).map(|parsed| parsed.value)
}

fn parse_theme_text_collecting(path: &Path, text: &str) -> Result<Parsed<ThemeConfig>> {
    let Parsed {
        mut value,
        unknown_keys,
    } = parse_toml_collecting::<ThemeFile>(path, text)?;
    value.theme.colors = value.colors;
    Ok(Parsed {
        value: value.theme,
        unknown_keys,
    })
}

fn parse_loop_text(path: &Path, text: &str) -> Result<LoopConfig> {
    parse_loop_text_collecting(path, text).map(|parsed| parsed.value)
}

fn parse_loop_text_collecting(path: &Path, text: &str) -> Result<Parsed<LoopConfig>> {
    let mut parsed = parse_toml_collecting::<LoopConfig>(path, text)?;
    let (tasks, skipped) = std::mem::take(&mut parsed.value.tasks.0)
        .into_iter()
        .partition(|(_, entry)| has_absolute_task_root(&entry.root));
    parsed.value.tasks.0 = tasks;
    parsed.value.skipped_tasks.0 = skipped;
    Ok(parsed)
}

/// Tables the `[agents]` redesign removed. Unknown keys normally warn, but a
/// *renamed* table is not a forward-compatible unknown — dropping it would
/// launch a surface the user never declared. Fail fast naming the rename
/// instead. A genuine syntax error is left to the typed parse to report.
fn check_removed_core_keys(path: &Path, text: &str) -> Result<()> {
    let Ok(doc) = toml::from_str::<toml::Table>(text) else {
        return Ok(());
    };
    let removed = |detail: &str| ConfigErr::RemovedTable {
        path: path.to_path_buf(),
        detail: detail.to_owned(),
    };
    let value = toml::Value::Table(doc.clone());
    if let Some(harness) = doc.get("harness").and_then(toml::Value::as_table)
        && (harness.contains_key("idle_compact_after")
            || harness
                .get("idle_compact")
                .and_then(toml::Value::as_str)
                .is_some_and(|mode| mode.parse::<IdleCompact>().is_err()))
    {
        return Err(removed(
            "`harness.idle_compact` now takes `off` or a token floor such as `100k`; run `rimz setup`, or `rimz config set harness.idle_compact 100k` and delete `idle_compact_after`",
        ));
    }
    for (table, tree) in [
        ("agents.profiles", "agents"),
        ("agents.teams", "teams"),
        ("subagents.profiles", "subagents"),
        ("profiles", "agents"),
    ] {
        if table
            .split('.')
            .try_fold(&value, |value, key| value.get(key))
            .is_some()
        {
            return Err(removed(&format!(
                "`[{table}]` is no longer read; edit <agents_home>/{tree}/<name>.md"
            )));
        }
    }
    if doc.contains_key("tab") {
        return Err(removed(
            "`[tab]` (with `[tab.keywords]`/`[tab.layouts]`) was removed — set `placement` under `[agents]` and declare teams in <agents_home>/teams/<name>.md",
        ));
    }
    if let Some(agents) = doc.get("agents").and_then(toml::Value::as_table) {
        if agents.contains_key("aliases") {
            return Err(removed(
                "`[agents.aliases]` was removed — declare agents in <agents_home>/agents/<name>.md and raw command panes under `[agents.commands]`",
            ));
        }
        if agents.contains_key("layouts") {
            return Err(removed(
                "`[agents.layouts]` was removed — declare teams in <agents_home>/teams/<name>.md",
            ));
        }
        if agents.contains_key("loop") {
            return Err(removed(
                "`[agents.loop]` moved to its own `loop.toml` — move `[agents.loop.tasks.*]` entries to `[tasks.*]` there, or re-add with `rimz loop add`",
            ));
        }
    }
    if let Some(detail) =
        agents::retired_agents_key(&doc).or_else(|| throttle::retired_throttle_key(&doc))
    {
        return Err(ConfigErr::RemovedKey {
            path: path.to_path_buf(),
            detail,
        });
    }
    Ok(())
}

/// The namespace checks no single definition owns. Each team's own check runs as the team
/// loads, so a team that fails it fails on its own name.
fn validate_agents_config(agents: &AgentsConfig, path: &Path) -> Result<()> {
    crate::harness::spec::validate_profile_namespace(
        &agents.profiles,
        &agents.commands,
        &agents.teams,
    )
    .map_err(|source| ConfigErr::Agents {
        path: path.to_path_buf(),
        source,
    })
}

/// Validate materialized definitions using the machine configuration's launch rules.
fn validate_agents_file(
    agents: &AgentsConfig,
    subagents: &SubagentProfilesConfig,
    path: &Path,
) -> Result<()> {
    validate_agents_config(agents, path)?;
    validate_subagent_profiles_config(subagents, agents, path)?;
    validate_subagent_allowlists_config(agents, subagents, path)
}

fn validate_subagent_allowlists_config(
    agents: &AgentsConfig,
    subagents: &SubagentProfilesConfig,
    path: &Path,
) -> Result<()> {
    crate::harness::spec::validate_subagent_allowlists(&agents.profiles, &subagents.profiles)
        .map_err(|source| ConfigErr::Agents {
            path: path.to_path_buf(),
            source,
        })
}

fn validate_subagent_profiles_config(
    subagents: &SubagentProfilesConfig,
    agents: &AgentsConfig,
    path: &Path,
) -> Result<()> {
    crate::harness::spec::validate_subagent_profile_namespace(
        &subagents.profiles,
        &agents.commands,
        &agents.teams,
    )
    .and_then(|()| crate::harness::spec::validate_profile_chains(&subagents.profiles))
    .map_err(|source| ConfigErr::Agents {
        path: path.to_path_buf(),
        source,
    })
}

fn validate_notifications_config(notifications: &NotificationsPrefs, path: &Path) -> Result<()> {
    notifications
        .validate()
        .map_err(|source| ConfigErr::Notifications {
            path: path.to_path_buf(),
            source,
        })
}

fn validate_worktree_config(config: &WorktreeConfig, path: &Path) -> Result<()> {
    config
        .hooks
        .validate()
        .map_err(|source| ConfigErr::Worktree {
            path: path.to_path_buf(),
            source,
        })
}

#[cfg(test)]
#[path = "config/template_tests.rs"]
mod template_tests;

#[cfg(test)]
#[path = "config/tests.rs"]
mod tests;
