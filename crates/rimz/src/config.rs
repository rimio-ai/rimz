use std::collections::{BTreeMap, BTreeSet, HashMap, hash_map::DefaultHasher};
use std::ffi::OsString;
use std::hash::{Hash, Hasher};
use std::path::{Path, PathBuf};
use std::sync::{Arc, LazyLock, Mutex};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use serde::{Deserialize, Serialize};

use crate::disk::parse_cache::{FileStamp, StampedPath};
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
pub mod models;
mod mux;
mod notifications;
mod palette;
mod pets;
mod project_file;
pub mod quick;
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
pub(crate) mod trust_review;
mod web;
mod worktree;

#[cfg(test)]
pub(crate) use accounts::UsageLimitUsd;
pub use accounts::{
    AccountBudgetConfigError, AccountCap, AccountCapacityOverrides, AccountHistory, AccountsConfig,
    NamedAccount,
};
use agents::{AgentsConfig, AutoApproveDelayLoadErr, SubagentProfilesConfig, split_repo_profile};
pub use agents::{
    CommandsConfig, DONE_STAGE, FlipCompact, HibernateConfig, HibernateScheduleErr, Isolation,
    LaunchPlacement, Profile, ProfilesConfig, PromptSource, RoleBinding, SubagentsConfig, Team,
    TeamSignalBinding, TeamsConfig, display_profile_name, public_profile_name,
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
pub use auto_redeem::{AutoRedeemConfig, RedeemLevel, SpendOrder};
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
pub use edit::{ConfigEditErr, ConfigEditor, ConfigValue, MergeAction, MergeReport};
pub(crate) use edit::{remove_keeping_comments, set_item_keeping_comments};
pub(crate) use gc::GcConfig;
pub use gc::{HistoryRetention, parse_older_than};
pub use glyphs::{GlyphRole, ThemeGlyphsConfig};
use glyphs::{is_named_glyph_set, validate_glyph_source};
use harness::IdleCompactParseError;
pub use harness::{
    AutoCompactWindow, CompactSeat, DayCap, HarnessConfig, IdleCompact, KeepWarm, KeepWarmFields,
    KeepWarmPolicy, LifetimeSource,
};
pub(crate) use logo::{parse_logo_svg, read_logo_file};
pub(crate) use loop_::WaitMeta;
pub use loop_::{
    CheckOn, LaunchKind, LoopConfig, OverlapPolicy, RefusedRow, TaskEntry, TaskTarget, Tasks,
    WatchSpec, has_absolute_task_root,
};
pub use lsp::{LspConfig, LspPolicy, LspServerConfig, LspServerKind};
pub(crate) use mcps::unlisted_refusal;
pub use mcps::{McpListErr, McpName, mcp_capabilities, mcps_limit, served_marks, server_mark};
pub use middleware::{MiddlewareConfig, MiddlewareDataSource};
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
pub use palette::{CombinationFields, CombinationKey, PaletteConfig, PinNotice};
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

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct MachineConfigFiles {
    core_path: PathBuf,
    agents_home: PathBuf,
}

impl MachineConfigFiles {
    fn machine() -> Self {
        Self::from_paths(rimz_home().join(CONFIG_FILE), paths::agents_home())
    }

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
const STABLE_READ_ATTEMPTS: u8 = 3;
const STABLE_READ_QUIET: Duration = Duration::from_millis(50);

type FileMemoCache<K, T> = Mutex<HashMap<K, FileMemo<T>>>;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
enum ConfigWarningKind {
    Unreadable,
    InvalidNotifications,
}

static LOAD_MEMO: LazyLock<Mutex<HashMap<LoadMemoKey, MemoEntry<ConfigStamp, MachineConfig>>>> =
    LazyLock::new(|| Mutex::new(HashMap::new()));
static CORE_MEMO: LazyLock<FileMemoCache<(PathBuf, PathBuf), CoreConfig>> =
    LazyLock::new(|| Mutex::new(HashMap::new()));
static LOOP_MEMO: LazyLock<FileMemoCache<(PathBuf, Option<OsString>), LoopConfig>> =
    LazyLock::new(|| Mutex::new(HashMap::new()));
static WARNED_CONFIG_VERSIONS: LazyLock<Mutex<HashMap<(ConfigWarningKind, PathBuf), FileStamp>>> =
    LazyLock::new(|| Mutex::new(HashMap::new()));

fn config_file_kind(path: &Path) -> MachineConfigFileKind {
    match path.file_name().and_then(|name| name.to_str()) {
        Some(THEME_FILE) => MachineConfigFileKind::Theme,
        Some(LOOP_FILE) => MachineConfigFileKind::Loop,
        _ => MachineConfigFileKind::Core,
    }
}

fn forget_warnings_for(kind: MachineConfigFileKind) {
    if let Ok(mut warned) = WARNED_CONFIG_VERSIONS.lock() {
        warned.retain(|(_, path), _| config_file_kind(path) != kind);
    }
}

fn should_warn_config_file(kind: ConfigWarningKind, path: &Path, stamp: FileStamp) -> bool {
    if !tracing::enabled!(tracing::Level::WARN) {
        return false;
    }
    let Ok(mut warned) = WARNED_CONFIG_VERSIONS.lock() else {
        return true;
    };
    let key = (kind, path.to_path_buf());
    if warned.get(&key) == Some(&stamp) {
        return false;
    }
    warned.insert(key, stamp);
    true
}

fn clear_config_warning(kind: ConfigWarningKind, path: &Path) {
    if let Ok(mut warned) = WARNED_CONFIG_VERSIONS.lock() {
        warned.remove(&(kind, path.to_path_buf()));
    }
}

fn forget_core_memos() {
    if let Ok(mut memo) = CORE_MEMO.lock() {
        memo.clear();
    }
    if let Ok(mut memo) = LOAD_MEMO.lock() {
        memo.clear();
    }
    forget_warnings_for(MachineConfigFileKind::Core);
}

pub(crate) fn forget_loop_memos() {
    if let Ok(mut memo) = LOOP_MEMO.lock() {
        memo.clear();
    }
    if let Ok(mut memo) = LOAD_MEMO.lock() {
        memo.clear();
    }
    forget_warnings_for(MachineConfigFileKind::Loop);
}

fn forget_theme_memos() {
    if let Ok(mut memo) = LOAD_MEMO.lock() {
        memo.clear();
    }
    forget_warnings_for(MachineConfigFileKind::Theme);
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
struct MemoEntry<S, T> {
    stamp: S,
    value: Arc<T>,
    last_verified: Instant,
}

type FileMemo<T> = MemoEntry<StampedPath, T>;

pub const LAUNCH_REFUSAL_EXIT_CODE: u8 = 122;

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
    pub(crate) const LAUNCH_ACTION: &str = "launch";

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

    pub fn diagnosis(&self) -> Option<&ConfigFileDiagnosis> {
        match self {
            Self::Parse { diagnosis, .. } => Some(diagnosis),
            _ => None,
        }
    }
}

type Result<T> = std::result::Result<T, ConfigErr>;

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct ConfigNotices {
    pub unreadable_files: BTreeMap<PathBuf, String>,
    unreadable_core_path: Option<PathBuf>,
    legacy_core_roots: bool,
    pub unknown_keys: Vec<UnknownConfigKey>,
    pub key_bindings: BTreeMap<String, String>,
    pub definition_errors: Vec<definitions::DefinitionErr>,
    pub definition_warnings: Vec<crate::packs::Problem>,
    pub failed_definitions: BTreeMap<String, BTreeSet<PathBuf>>,
    failed_trees: BTreeMap<String, effective::ProfileScope>,
    pub(crate) failed_teams: BTreeSet<String>,
    pub scoped_fallbacks: Vec<String>,
    pub skipped_loop_tasks: BTreeMap<String, String>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct UnknownConfigKey {
    pub path: PathBuf,
    pub key: String,
}

impl std::fmt::Display for UnknownConfigKey {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        if let Some(fix) = retired_key_fix(&self.key, true) {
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

fn retired_key_fix(key: &str, in_named_file: bool) -> Option<String> {
    if key == "lsp.kill-floor-percent" {
        return Some(
            "the watchdog now stops servers at the reserve (`reserve-percent`, `reserve-min`)"
                .to_owned(),
        );
    }
    if key == "sidebar.trunk" {
        return Some(
            "trunk resolves per repository from `origin/HEAD`, then `main`, then `master`; \
             set a repository's default branch with `git remote set-head origin <branch>`"
                .to_owned(),
        );
    }
    if matches!(
        key,
        "agents.hibernate.deep_after" | "agents.hibernate.unload_after"
    ) {
        return Some(
            "hibernation uses the single `agents.hibernate.after` timer; set `after` under `[agents.hibernate]`, \
             where `after = \"off\"` keeps idle agents from being stopped"
                .to_owned(),
        );
    }
    if let Some(set) = match key {
        "theme.glyphs.unicode.card.unloaded" => Some("unicode"),
        "theme.glyphs.nerd_font.card.unloaded" => Some("nerd_font"),
        _ => None,
    } {
        return Some(format!("use `theme.glyphs.{set}.card.hibernating` instead"));
    }
    if matches!(key, "throttle.check" | "throttle.check-timeout") {
        let target = if in_named_file {
            "this file"
        } else {
            "~/.rimz/config.toml"
        };
        return Some(format!(
            "delete it from {target}; `[middleware] launch` replaces it"
        ));
    }
    if key == "tiers.display" {
        return Some(
            "set `tier` under `[models.<kind>]` instead (for example `rimz config set models.antigravity.argon.tier principal`)"
                .to_owned(),
        );
    }
    if let Some(model) = key.strip_prefix("tiers.display.") {
        let (kind, canonical) = models::canonical_display_target(model);
        let kind = kind.unwrap_or("<kind>");
        return Some(if canonical.contains('.') {
            format!(
                "write `\"{canonical}\" = {{ tier = \"<tier>\" }}` under `[models.{kind}]` in ~/.rimz/config.toml instead"
            )
        } else {
            format!(
                "set `models.{kind}.{canonical}.tier` instead (for example `rimz config set models.{kind}.{canonical}.tier <tier>`)"
            )
        });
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
        let (_, _, notices) = config.keymaps_with_notices();
        self.key_bindings.extend(
            notices
                .into_iter()
                .map(|(setting, notice)| (setting, notice.message)),
        );
    }
}

#[derive(Clone, Debug, Default, Deserialize, Serialize, PartialEq, Eq)]
#[serde(default)]
pub struct MachineConfig {
    #[serde(skip_serializing_if = "ThrottleConfig::is_empty")]
    pub throttle: ThrottleConfig,
    pub middleware: MiddlewareConfig,
    #[serde(flatten, with = "tiers_and_models")]
    pub tiers: tiers::TierConfig,
    pub lsp: LspConfig,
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

mod tiers_and_models {
    use serde::{Deserialize, Deserializer, Serialize, Serializer};

    use super::{models::ModelsConfig, tiers::TierConfig};

    #[derive(Serialize)]
    struct Out<'a> {
        tiers: &'a TierConfig,
        models: &'a ModelsConfig,
    }

    #[derive(Default, Deserialize)]
    #[serde(default)]
    struct In {
        tiers: TierConfig,
        models: ModelsConfig,
    }

    pub(super) fn serialize<S: Serializer>(
        tiers: &TierConfig,
        serializer: S,
    ) -> std::result::Result<S::Ok, S::Error> {
        Out {
            tiers,
            models: tiers.models(),
        }
        .serialize(serializer)
    }

    pub(super) fn deserialize<'de, D: Deserializer<'de>>(
        deserializer: D,
    ) -> std::result::Result<TierConfig, D::Error> {
        let mut input = In::deserialize(deserializer)?;
        input
            .tiers
            .attach_models(input.models)
            .map_err(serde::de::Error::custom)?;
        Ok(input.tiers)
    }
}

impl MachineConfig {
    pub fn require_readable_core(&self, action: &'static str) -> Result<()> {
        let path = self
            .notices
            .unreadable_core_path
            .clone()
            .unwrap_or_else(Self::config_path);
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
        self.require_readable_core(ConfigErr::LAUNCH_ACTION)
    }

    pub fn template_loop() -> &'static str {
        MachineConfigFileKind::Loop.template()
    }

    pub fn config_path() -> PathBuf {
        MachineConfigFiles::machine().path(MachineConfigFileKind::Core)
    }

    pub fn loop_path() -> PathBuf {
        MachineConfigFiles::machine().path(MachineConfigFileKind::Loop)
    }

    pub fn theme_path() -> PathBuf {
        MachineConfigFiles::machine().path(MachineConfigFileKind::Theme)
    }

    pub fn load() -> Result<Self> {
        Self::load_with_agent_spec_sources().map(|(config, _)| config)
    }

    pub fn load_with_agent_spec_sources() -> Result<(Self, AgentSpecSources)> {
        let files = MachineConfigFiles::machine();
        Self::load_from_with_agent_spec_sources_in_view(
            files.core_path(),
            files.agents_home(),
            &crate::agents::ambient_env(),
            Isolation::process_in_mount_view(),
        )
    }

    pub fn load_loop() -> Result<LoopConfig> {
        let files = MachineConfigFiles::machine();
        load_optional(&files.path(MachineConfigFileKind::Loop), parse_loop_text)
            .map(|loop_| loop_.unwrap_or_default())
    }

    pub(crate) fn load_palette_from(path: &Path) -> Result<PaletteConfig> {
        load_optional(path, parse_core_text)
            .map(|core| core.map(|core| core.palette).unwrap_or_default())
    }

    pub fn load_lenient() -> Arc<Self> {
        let files = MachineConfigFiles::machine();
        Self::load_lenient_with_memo(files.core_path(), files.agents_home())
    }

    pub(in crate::config) fn load_lenient_from_root(config_root: &Path) -> Arc<Self> {
        if config_root == paths::rimz_home() {
            Self::load_lenient()
        } else {
            Self::load_lenient_with_memo(&config_root.join(CONFIG_FILE), config_root)
        }
    }

    pub fn load_settings_lenient() -> Arc<Self> {
        let files = MachineConfigFiles::machine();
        Self::load_settings_lenient_from(
            files.core_path(),
            &files.path(MachineConfigFileKind::Theme),
        )
    }

    pub fn reload_settings_lenient() -> Arc<Self> {
        let files = MachineConfigFiles::machine();
        Self::reload_settings_lenient_from(
            files.core_path(),
            &files.path(MachineConfigFileKind::Theme),
        )
    }

    fn reload_settings_lenient_from(core_path: &Path, theme_path: &Path) -> Arc<Self> {
        forget_core_memos();
        let core_stamp = StampedPath::of(core_path).stamp;
        let mut core = recover_parsed(
            core_path,
            parse_core_text_collecting,
            &mut ConfigNotices::default(),
        )
        .value;
        sanitize_core_notifications_lenient(&mut core, core_path, core_stamp);
        Self::assemble_settings_lenient(core, theme_path)
    }

    fn load_settings_lenient_from(core_path: &Path, theme_path: &Path) -> Arc<Self> {
        let core = (*read_core_lenient(core_path)).clone();
        Self::assemble_settings_lenient(core, theme_path)
    }

    fn assemble_settings_lenient(core: CoreConfig, theme_path: &Path) -> Arc<Self> {
        let theme = ThemeConfig::load_lenient_from(theme_path);
        Arc::new(Self::assemble(core, theme, LoopConfig::default()))
    }

    fn load_from(config_path: &Path, agents_home: &Path) -> Result<Self> {
        Self::load_from_with_agent_spec_sources_in_view(
            config_path,
            agents_home,
            &crate::agents::ambient_env(),
            Isolation::process_in_mount_view(),
        )
        .map(|(config, _)| config)
    }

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

    pub(in crate::config) fn load_lenient_with_sources_from(
        config_path: &Path,
        agents_home: &Path,
    ) -> (Self, AgentSpecSources) {
        let env = crate::agents::ambient_env();
        Self::load_lenient_with_sources_in_view(
            config_path,
            agents_home,
            &env,
            Isolation::process_in_mount_view(),
        )
    }

    fn load_lenient_from_in_view(
        config_path: &Path,
        agents_home: &Path,
        env: &BTreeMap<String, String>,
        in_mount_view: bool,
    ) -> Self {
        Self::load_lenient_with_sources_in_view(config_path, agents_home, env, in_mount_view).0
    }

    fn load_lenient_with_sources_in_view(
        config_path: &Path,
        agents_home: &Path,
        env: &BTreeMap<String, String>,
        in_mount_view: bool,
    ) -> (Self, AgentSpecSources) {
        #[cfg(feature = "testkit")]
        record_machine_config_load("lenient");
        let files = MachineConfigFiles::from_paths(config_path, agents_home);
        let theme_path = files.path(MachineConfigFileKind::Theme);
        let loop_path = files.path(MachineConfigFileKind::Loop);

        let mut notices = ConfigNotices::default();
        let core_stamp = StampedPath::of(files.core_path()).stamp;
        let mut core = recover_parsed(files.core_path(), parse_core_text_collecting, &mut notices);
        sanitize_core_notifications_lenient(&mut core.value, files.core_path(), core_stamp);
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
        if notices.unreadable_files.contains_key(files.core_path()) {
            notices.unreadable_core_path = Some(files.core_path().to_path_buf());
        }
        let theme = recover_parsed(&theme_path, parse_theme_text_collecting, &mut notices);
        let loop_ = recover_parsed(&loop_path, parse_loop_text_collecting, &mut notices);

        notices.add_unknown_keys(files.core_path(), core.unknown_keys);
        notices.add_unknown_keys(&theme_path, theme.unknown_keys);
        notices.add_unknown_keys(&loop_path, loop_.unknown_keys);
        notices.add_loop_warnings(&loop_path, &loop_.value);
        let mut config = Self::assemble(core.value, theme.value, loop_.value);
        let sources =
            config.load_definitions(agents_home, config_path, env, in_mount_view, &mut notices);
        notices.add_key_bindings(&config);
        config.notices = notices;
        (config, sources)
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

    fn parse_text_unknown_keys(path: &Path, text: &str) -> Result<Vec<String>> {
        match path.file_name().and_then(|name| name.to_str()) {
            Some(THEME_FILE) => parse_unknown_keys::<ThemeFile>(path, text),
            Some(LOOP_FILE) => parse_unknown_keys::<LoopConfig>(path, text),
            _ => parse_unknown_keys::<CoreConfig>(path, text),
        }
    }

    fn is_known_document_key(path: &Path, doc_key: &[String]) -> bool {
        if doc_key.is_empty() {
            return true;
        }
        match path.file_name().and_then(|name| name.to_str()) {
            Some(THEME_FILE) => probe_known_key::<ThemeFile>(doc_key),
            Some(LOOP_FILE) => probe_known_key::<LoopConfig>(doc_key),
            _ => probe_known_key::<CoreConfig>(doc_key),
        }
    }

    fn assemble(core: CoreConfig, theme: ThemeConfig, loop_: LoopConfig) -> Self {
        Self {
            throttle: core.throttle,
            middleware: core.middleware,
            tiers: core.tiers,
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

    pub fn models(&self) -> &models::ModelsConfig {
        self.tiers.models()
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

    pub(crate) fn load_time_zone_lenient() -> jiff::tz::TimeZone {
        resolve_time_zone(read_core_lenient(&Self::config_path()).timezone.as_deref())
    }

    pub fn load_auto_approve_delay() -> std::result::Result<Duration, AutoApproveDelayLoadErr> {
        let config = Self::load_lenient();
        config
            .require_readable_core("auto-approve")
            .map_err(Box::new)?;
        Ok(config.agents.auto_approve_delay()?)
    }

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
        let mut env = None;
        read_memoized(
            &LOAD_MEMO,
            LoadMemoKey::current(config_path, agents_home, in_mount_view),
            || ConfigStamp::from_inputs(config_path, agents_home),
            ConfigStamp::modified_within,
            || {
                let env = env.get_or_insert_with(crate::agents::ambient_env);
                Arc::new(Self::load_lenient_from_in_view(
                    config_path,
                    agents_home,
                    env,
                    in_mount_view,
                ))
            },
        )
    }

    pub(crate) fn load_lenient_fresh_core() -> Arc<Self> {
        let config_path = Self::config_path();
        let agents_home = paths::agents_home();
        Self::load_lenient_fresh_core_from(&config_path, &agents_home)
    }

    fn load_lenient_fresh_core_from(config_path: &Path, agents_home: &Path) -> Arc<Self> {
        let in_mount_view = Isolation::process_in_mount_view();
        let key = LoadMemoKey::current(config_path, agents_home, in_mount_view);
        let current_core = StampedPath::of(config_path);
        if let Ok(mut memo) = LOAD_MEMO.lock()
            && memo
                .get(&key)
                .is_some_and(|cached| cached.stamp.core != current_core)
        {
            memo.remove(&key);
        }
        if let Ok(mut memo) = CORE_MEMO.lock() {
            let core_key = (config_path.to_path_buf(), paths::rimz_home());
            if memo
                .get(&core_key)
                .is_some_and(|cached| cached.stamp != current_core)
            {
                memo.remove(&core_key);
            }
        }
        Self::load_lenient_with_memo_in_view(config_path, agents_home, in_mount_view)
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

pub fn broken_machine_files() -> Vec<ConfigErr> {
    broken_machine_files_in(&MachineConfigFiles::machine())
}

fn broken_machine_files_in(files: &MachineConfigFiles) -> Vec<ConfigErr> {
    let mut errors = Vec::new();
    let core = match load_optional(files.core_path(), parse_core_text) {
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
            errors.extend(
                validate_notifications_config(&core.notifications, files.core_path()).err(),
            );
            errors.extend(validate_worktree_config(&core.agents.worktree, files.core_path()).err());
            Some(core)
        }
        Ok(None) => None,
        Err(error) => {
            errors.push(error);
            None
        }
    };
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
    let mut config = MachineConfig::assemble(
        core.unwrap_or_default(),
        ThemeConfig::default(),
        LoopConfig::default(),
    );
    let mut notices = ConfigNotices::default();
    config.load_definitions(
        files.agents_home(),
        files.core_path(),
        &crate::agents::ambient_env(),
        Isolation::process_in_mount_view(),
        &mut notices,
    );
    errors.extend(
        notices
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
    models: models::ModelsConfig,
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

fn recover<T>(
    path: &Path,
    stamp: FileStamp,
    result: Result<Option<T>>,
    notices: &mut ConfigNotices,
) -> Option<T> {
    match result {
        Ok(opt) => {
            clear_config_warning(ConfigWarningKind::Unreadable, path);
            opt
        }
        Err(err) => {
            let (config, detail) = err
                .diagnosis()
                .map(|diagnosis| (diagnosis.path().display().to_string(), diagnosis.summary()))
                .unwrap_or_default();
            if should_warn_config_file(ConfigWarningKind::Unreadable, err.path(), stamp) {
                tracing::warn!(
                    error = %err,
                    config = %config,
                    detail = %detail,
                    "per-machine config unreadable; using built-in defaults for this file",
                );
            }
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
    let stamp = StampedPath::of(path).stamp;
    recover(path, stamp, load_optional(path, parse), notices).unwrap_or_default()
}

fn read_memoized<K, S, T>(
    memo: &Mutex<HashMap<K, MemoEntry<S, T>>>,
    key: K,
    mut restamp: impl FnMut() -> S,
    modified_within: impl Fn(&S, Duration) -> bool,
    mut read: impl FnMut() -> Arc<T>,
) -> Arc<T>
where
    K: Eq + Hash,
    S: PartialEq,
{
    let now = Instant::now();
    if let Ok(memo) = memo.lock()
        && let Some(cached) = memo.get(&key)
        && now.duration_since(cached.last_verified) <= CONFIG_STAMP_TTL
    {
        return cached.value.clone();
    }

    let stamp = restamp();
    if let Ok(mut memo) = memo.lock()
        && let Some(cached) = memo.get_mut(&key)
        && cached.stamp == stamp
    {
        cached.last_verified = now;
        return cached.value.clone();
    }

    if let Some((stamp, value)) = read_stable(stamp, restamp, modified_within, &mut read) {
        if let Ok(mut memo) = memo.lock() {
            memo.insert(
                key,
                MemoEntry {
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
    {
        return cached.value.clone();
    }
    read()
}

fn read_file_lenient<K: Eq + Hash, T: Default>(
    key: K,
    path: &Path,
    memo: &Mutex<HashMap<K, FileMemo<T>>>,
    parse: fn(&Path, &str) -> Result<Parsed<T>>,
) -> Arc<T> {
    read_memoized(
        memo,
        key,
        || StampedPath::of(path),
        |stamp, quiet| {
            let Ok(now) = SystemTime::now().duration_since(UNIX_EPOCH) else {
                return true;
            };
            stamped_path_modified_within(stamp, now, quiet)
        },
        || Arc::new(recover_parsed(path, parse, &mut ConfigNotices::default()).value),
    )
}

fn sanitize_core_notifications_lenient(core: &mut CoreConfig, core_path: &Path, stamp: FileStamp) {
    match validate_notifications_config(&core.notifications, core_path) {
        Ok(()) => clear_config_warning(ConfigWarningKind::InvalidNotifications, core_path),
        Err(err) => {
            if should_warn_config_file(ConfigWarningKind::InvalidNotifications, core_path, stamp) {
                tracing::warn!(
                    error = %err,
                    "per-machine notifications config invalid; using built-in defaults",
                );
            }
            let enabled = core.notifications.enabled;
            core.notifications = NotificationsPrefs {
                enabled,
                ..NotificationsPrefs::default()
            };
        }
    }
}

fn read_core_lenient(path: &Path) -> Arc<CoreConfig> {
    read_memoized(
        &CORE_MEMO,
        (path.to_path_buf(), paths::rimz_home()),
        || StampedPath::of(path),
        |stamp, quiet| {
            let Ok(now) = SystemTime::now().duration_since(UNIX_EPOCH) else {
                return true;
            };
            stamped_path_modified_within(stamp, now, quiet)
        },
        || {
            let stamp = StampedPath::of(path).stamp;
            let mut core = recover_parsed(
                path,
                parse_core_text_collecting,
                &mut ConfigNotices::default(),
            )
            .value;
            sanitize_core_notifications_lenient(&mut core, path, stamp);
            Arc::new(core)
        },
    )
}

fn parse_core_text(path: &Path, text: &str) -> Result<CoreConfig> {
    parse_core_text_collecting(path, text).map(|parsed| parsed.value)
}

fn parse_core_text_collecting(path: &Path, text: &str) -> Result<Parsed<CoreConfig>> {
    check_removed_core_keys(path, text)?;
    let mut parsed = parse_toml_collecting::<CoreConfig>(path, text)?;
    let models = std::mem::take(&mut parsed.value.models);
    parsed
        .value
        .tiers
        .attach_models(models)
        .map_err(|detail| ConfigErr::Parse {
            path: path.to_path_buf(),
            diagnosis: Box::new(ConfigFileDiagnosis::spanless(path, &detail)),
        })?;
    Ok(parsed)
}

#[cfg(test)]
fn parse_core_text_strict(path: &Path, text: &str) -> Result<CoreConfig> {
    let core = parse_core_text(path, text)?;
    validate_account_budgets(&core.accounts, path)?;
    validate_notifications_config(&core.notifications, path)?;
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

fn ignored_path_matches(ignored: &[String], document_key: &str) -> bool {
    ignored
        .iter()
        .any(|ignored| document_key == ignored || document_key.starts_with(&format!("{ignored}.")))
}

fn probe_known_key<T>(doc_key: &[String]) -> bool
where
    T: serde::de::DeserializeOwned,
{
    let reached_leaf = std::cell::Cell::new(false);
    let mut ignored = Vec::new();
    let _ = serde_ignored::deserialize::<_, _, T>(
        KeyProbeDeserializer {
            path: doc_key,
            reached_leaf: &reached_leaf,
        },
        |path| ignored.push(path.to_string()),
    );
    reached_leaf.get() && !ignored_path_matches(&ignored, &doc_key.join("."))
}

#[derive(Debug)]
struct ProbeStop;

impl std::fmt::Display for ProbeStop {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("probe stop")
    }
}

impl std::error::Error for ProbeStop {}

impl serde::de::Error for ProbeStop {
    fn custom<T: std::fmt::Display>(_msg: T) -> Self {
        Self
    }
}

struct KeyProbeDeserializer<'a> {
    path: &'a [String],
    reached_leaf: &'a std::cell::Cell<bool>,
}

impl<'de> serde::Deserializer<'de> for KeyProbeDeserializer<'_> {
    type Error = ProbeStop;

    fn deserialize_any<V: serde::de::Visitor<'de>>(
        self,
        visitor: V,
    ) -> std::result::Result<V::Value, Self::Error> {
        let Some((head, rest)) = self.path.split_first() else {
            self.reached_leaf.set(true);
            return Err(ProbeStop);
        };
        visitor.visit_map(KeyProbeMapAccess {
            key: Some(head.as_str()),
            rest,
            reached_leaf: self.reached_leaf,
        })
    }

    fn deserialize_option<V: serde::de::Visitor<'de>>(
        self,
        visitor: V,
    ) -> std::result::Result<V::Value, Self::Error> {
        visitor.visit_some(self)
    }

    fn deserialize_newtype_struct<V: serde::de::Visitor<'de>>(
        self,
        _name: &'static str,
        visitor: V,
    ) -> std::result::Result<V::Value, Self::Error> {
        visitor.visit_newtype_struct(self)
    }

    fn deserialize_map<V: serde::de::Visitor<'de>>(
        self,
        visitor: V,
    ) -> std::result::Result<V::Value, Self::Error> {
        self.deserialize_any(visitor)
    }

    fn deserialize_struct<V: serde::de::Visitor<'de>>(
        self,
        _name: &'static str,
        _fields: &'static [&'static str],
        visitor: V,
    ) -> std::result::Result<V::Value, Self::Error> {
        self.deserialize_any(visitor)
    }

    fn deserialize_ignored_any<V: serde::de::Visitor<'de>>(
        self,
        visitor: V,
    ) -> std::result::Result<V::Value, Self::Error> {
        visitor.visit_unit()
    }

    serde::forward_to_deserialize_any! {
        bool i8 i16 i32 i64 u8 u16 u32 u64 f32 f64 char str string
        bytes byte_buf unit unit_struct seq tuple tuple_struct enum identifier
    }
}

struct KeyProbeMapAccess<'a> {
    key: Option<&'a str>,
    rest: &'a [String],
    reached_leaf: &'a std::cell::Cell<bool>,
}

impl<'de> serde::de::MapAccess<'de> for KeyProbeMapAccess<'_> {
    type Error = ProbeStop;

    fn next_key_seed<K: serde::de::DeserializeSeed<'de>>(
        &mut self,
        seed: K,
    ) -> std::result::Result<Option<K::Value>, Self::Error> {
        self.key
            .take()
            .map(|key| seed.deserialize(KeyStrDeserializer(key)))
            .transpose()
    }

    fn next_value_seed<V: serde::de::DeserializeSeed<'de>>(
        &mut self,
        seed: V,
    ) -> std::result::Result<V::Value, Self::Error> {
        seed.deserialize(KeyProbeDeserializer {
            path: self.rest,
            reached_leaf: self.reached_leaf,
        })
    }
}

struct KeyStrDeserializer<'a>(&'a str);

impl<'de> serde::Deserializer<'de> for KeyStrDeserializer<'_> {
    type Error = ProbeStop;

    fn deserialize_any<V: serde::de::Visitor<'de>>(
        self,
        visitor: V,
    ) -> std::result::Result<V::Value, Self::Error> {
        visitor.visit_str(self.0)
    }

    fn deserialize_newtype_struct<V: serde::de::Visitor<'de>>(
        self,
        _name: &'static str,
        visitor: V,
    ) -> std::result::Result<V::Value, Self::Error> {
        visitor.visit_newtype_struct(self)
    }

    fn deserialize_enum<V: serde::de::Visitor<'de>>(
        self,
        _name: &'static str,
        _variants: &'static [&'static str],
        visitor: V,
    ) -> std::result::Result<V::Value, Self::Error> {
        visitor.visit_enum(serde::de::value::StrDeserializer::<ProbeStop>::new(self.0))
    }

    serde::forward_to_deserialize_any! {
        bool i8 i16 i32 i64 u8 u16 u32 u64 f32 f64 char str string
        bytes byte_buf option unit unit_struct seq tuple tuple_struct map struct
        identifier ignored_any
    }
}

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
                .is_some_and(harness::is_retired_idle_compact_value))
    {
        return Err(ConfigErr::RemovedKey {
            path: path.to_path_buf(),
            detail: "`harness.idle_compact` now takes `off` or a token floor such as `100k`; run `rimz setup`, or `rimz config set harness.idle_compact 100k` and delete `idle_compact_after`".to_owned(),
        });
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
    if !notifications.enabled {
        return Ok(());
    }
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
