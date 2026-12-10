use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::time::Duration;

use serde::{Deserialize, Serialize};

use super::{AttentionConfig, WorktreeConfig};
use crate::agents::PermissionMode;
use crate::store::message::AutoCompact;

/// A prompt file or an in-memory definition, retaining its source for diagnostics.
#[derive(Clone, Debug, Deserialize, Serialize, PartialEq, Eq)]
#[serde(untagged)]
pub enum PromptSource {
    File(PathBuf),
    Text { origin: PathBuf, text: String },
}

impl PromptSource {
    pub fn origin(&self) -> &Path {
        match self {
            Self::File(path) | Self::Text { origin: path, .. } => path,
        }
    }

    pub fn file(&self) -> Option<&Path> {
        match self {
            Self::File(path) => Some(path),
            Self::Text { .. } => None,
        }
    }

    /// What a built-in harness base's text carries for its origin, having no path: wherever a
    /// base's file is named, it reads `built-in harness base <kind>`.
    pub(crate) fn built_in_origin(kind: &str) -> PathBuf {
        PathBuf::from(format!("{BUILT_IN_ORIGIN}{kind}"))
    }

    /// The kind whose built-in harness base this text is, read back from its origin.
    pub fn built_in_kind(&self) -> Option<&str> {
        match self {
            Self::Text { origin, .. } => origin.to_str()?.strip_prefix(BUILT_IN_ORIGIN),
            Self::File(_) => None,
        }
    }
}

const BUILT_IN_ORIGIN: &str = "built-in harness base ";

impl From<PathBuf> for PromptSource {
    fn from(path: PathBuf) -> Self {
        Self::File(path)
    }
}

impl From<&str> for PromptSource {
    fn from(path: &str) -> Self {
        Self::File(path.into())
    }
}

fn deserialize_prompt_file<'de, D: serde::Deserializer<'de>>(
    deserializer: D,
) -> Result<Option<PromptSource>, D::Error> {
    Option::<PathBuf>::deserialize(deserializer).map(|path| path.map(PromptSource::File))
}

fn deserialize_prompt_files<'de, D: serde::Deserializer<'de>>(
    deserializer: D,
) -> Result<Vec<PromptSource>, D::Error> {
    Vec::<PathBuf>::deserialize(deserializer)
        .map(|paths| paths.into_iter().map(PromptSource::File).collect())
}

/// Agent-launch preferences. Machine-team entries bind role names to profiles
/// or registered agent kinds; inline launch specs resolve through the same
/// profile/command rules in [`crate::harness::spec`].
#[derive(Clone, Debug, Deserialize, Serialize, PartialEq, Eq)]
#[serde(default)]
pub struct AgentsConfig {
    /// Where a launch lands: the current pane, a new pane, or a new backend
    /// tab/window.
    /// Declared before the table fields so the section serializes as valid
    /// TOML (a scalar after a sub-table would bind to the wrong table).
    pub placement: LaunchPlacement,
    pub isolation: Isolation,
    /// Maximum successive agent-to-agent launches from a human-started root.
    #[serde(default = "default_max_chain_length", rename = "max-chain-length")]
    pub max_chain_length: u8,
    /// Maximum workflow runs on one launch path, counting from a run a person, a loop task, or
    /// an agent outside any workflow started; `rimz workflow run` refuses a start past it.
    #[serde(
        default = "default_max_workflow_depth",
        rename = "max-workflow-depth",
        deserialize_with = "workflow_depth"
    )]
    pub max_workflow_depth: u8,
    /// How many times a fresh launch whose provider dies before its session
    /// opens is relaunched; `0` disables the relaunch.
    /// Pickers, resumes, and forks are never retried.
    #[serde(rename = "startup-relaunches")]
    pub startup_relaunches: u8,
    /// The wait before each startup relaunch, in the CLI duration syntax
    /// (`3s`), at most `24h`. [`Self::startup_relaunch_wait`] validates it at
    /// every fresh-launch entry point: a lenient load would turn a
    /// deserialize-time refusal into a silent fallback to the defaults.
    #[serde(rename = "startup-relaunch-wait")]
    pub startup_relaunch_wait: String,
    /// Carry the launch cwd and shell in the launch reminder.
    #[serde(rename = "env-reminder")]
    pub env_reminder: bool,
    /// Deliver a team's memory-file listing and git state at prompt submit,
    /// where the adapter can carry them, rather than a listing at launch.
    #[serde(rename = "runtime-env")]
    pub runtime_env: bool,
    /// Allow routine RimZ coordination through Claude, Antigravity, and Grok launch settings and
    /// Codex installed rules.
    #[serde(rename = "allow-routine-rimz")]
    pub allow_routine_rimz: bool,
    /// Hand RimZ's own MCP server to Claude, Codex, Antigravity, OpenCode, Pi, and Grok launches.
    #[serde(rename = "rimz-mcp-server")]
    pub rimz_mcp_server: bool,
    /// The shell every agent launch runs under in place of the user's own;
    /// validated at use, since a lenient load would turn a bad path into a
    /// silent fallback.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub shell: Option<PathBuf>,
    pub worktree: WorktreeConfig,
    pub attention: AttentionConfig,
    pub hibernate: HibernateConfig,
    #[serde(default)]
    pub subagents: SubagentsConfig,
    /// Materialized agent profiles populated from Markdown definitions by
    /// [`super::definitions::load`]. `#[serde(skip_deserializing)]` makes
    /// [`super::MachineConfig`] TOML deserialization silently drop `[agents.profiles.*]` tables,
    /// so in-memory unit tests should deserialize [`ProfilesConfig`] directly instead.
    #[serde(default, skip_deserializing)]
    pub profiles: ProfilesConfig,
    #[serde(default)]
    pub commands: CommandsConfig,
    /// Materialized machine teams, seeded with the built-in teams and extended from Markdown
    /// definitions by [`super::definitions::load`]. `#[serde(skip_deserializing)]` makes
    /// [`super::MachineConfig`] TOML deserialization silently drop `[agents.teams.*]` tables, so
    /// in-memory unit tests should construct or deserialize [`TeamsConfig`] directly instead.
    #[serde(default = "default_machine_teams", skip_deserializing)]
    pub teams: TeamsConfig,
}

impl Default for AgentsConfig {
    fn default() -> Self {
        Self {
            placement: LaunchPlacement::default(),
            isolation: Isolation::default(),
            max_chain_length: default_max_chain_length(),
            max_workflow_depth: default_max_workflow_depth(),
            startup_relaunches: 3,
            startup_relaunch_wait: "3s".to_owned(),
            env_reminder: true,
            runtime_env: true,
            allow_routine_rimz: true,
            rimz_mcp_server: true,
            shell: None,
            worktree: WorktreeConfig::default(),
            attention: AttentionConfig::default(),
            hibernate: HibernateConfig::default(),
            subagents: SubagentsConfig::default(),
            profiles: ProfilesConfig::default(),
            commands: CommandsConfig::default(),
            teams: default_machine_teams(),
        }
    }
}

impl AgentsConfig {
    /// The wait before each startup relaunch; zero when relaunches are off.
    pub fn startup_relaunch_wait(&self) -> Result<Duration, StartupRelaunchWaitErr> {
        use crate::utils::time::{DurationUnit, parse_duration_units};

        const CEILING: Duration = Duration::from_secs(24 * 60 * 60);
        if self.startup_relaunches == 0 {
            return Ok(Duration::ZERO);
        }
        let refuse = |reason: String| StartupRelaunchWaitErr {
            value: self.startup_relaunch_wait.clone(),
            reason,
        };
        let wait = parse_duration_units(
            &self.startup_relaunch_wait,
            &[
                DurationUnit::Second,
                DurationUnit::Minute,
                DurationUnit::Hour,
                DurationUnit::Day,
            ],
        )
        .map_err(|err| refuse(err.to_string()))?;
        if wait > CEILING {
            return Err(refuse("longer than 24h".to_owned()));
        }
        Ok(wait)
    }
}

/// `agents.startup-relaunch-wait` holds no wait a launch can use.
#[derive(Debug, thiserror::Error)]
#[error(
    "invalid agents.startup-relaunch-wait `{value}`: {reason}; use a whole number with s, m, h or d from 0s through 24h, e.g. `rimz config set agents.startup-relaunch-wait 3s`"
)]
pub struct StartupRelaunchWaitErr {
    value: String,
    reason: String,
}

const fn default_max_chain_length() -> u8 {
    3
}

const fn default_max_workflow_depth() -> u8 {
    3
}

/// A depth of 1 to 255; anything else refuses the file, which the lenient load warns about and
/// reads as absent.
fn workflow_depth<'de, D: serde::Deserializer<'de>>(deserializer: D) -> Result<u8, D::Error> {
    i64::deserialize(deserializer)
        .ok()
        .and_then(|depth| u8::try_from(depth).ok())
        .filter(|depth| *depth > 0)
        .ok_or_else(|| {
            serde::de::Error::custom(
                "agents.max-workflow-depth must be a whole number from 1 to 255",
            )
        })
}

/// Machine-local agent hibernation policy, validated at use.
#[derive(Clone, Debug, Deserialize, Serialize, PartialEq, Eq)]
#[serde(default)]
pub struct HibernateConfig {
    pub enabled: Option<bool>,
    pub after: String,
    pub deep_after: String,
    pub unload_after: String,
}

impl Default for HibernateConfig {
    fn default() -> Self {
        Self {
            enabled: None,
            after: "30m".into(),
            deep_after: "120m".into(),
            unload_after: "6h".into(),
        }
    }
}

impl HibernateConfig {
    pub fn enabled(&self) -> bool {
        self.enabled.unwrap_or(true)
    }

    pub fn explicit(&self) -> bool {
        self.enabled == Some(true)
    }

    pub(crate) fn parse_unload_after(
        value: &str,
    ) -> Result<Option<Duration>, HibernateScheduleErr> {
        use crate::utils::time::{DurationUnit, parse_duration_units};
        if value.trim() == "off" {
            return Ok(None);
        }
        let refuse = |reason: String| HibernateScheduleErr {
            key: "unload_after",
            value: value.into(),
            reason,
        };
        let duration = parse_duration_units(
            value,
            &[
                DurationUnit::Second,
                DurationUnit::Minute,
                DurationUnit::Hour,
                DurationUnit::Day,
            ],
        )
        .map_err(|error| refuse(error.to_string()))?;
        if duration > UNLOAD_CEILING {
            return Err(refuse("longer than 30d".into()));
        }
        Ok(Some(duration))
    }

    pub(crate) fn unload_after(&self) -> Result<Option<Duration>, HibernateScheduleErr> {
        Self::parse_unload_after(&self.unload_after)
    }

    pub fn swap_schedule(&self) -> Result<Schedule, HibernateScheduleErr> {
        use crate::utils::time::{DurationUnit, parse_duration_units};
        let parse = |key, value: &str| {
            let refuse = |reason: String| HibernateScheduleErr {
                key,
                value: value.into(),
                reason,
            };
            let duration = parse_duration_units(
                value,
                &[
                    DurationUnit::Second,
                    DurationUnit::Minute,
                    DurationUnit::Hour,
                    DurationUnit::Day,
                ],
            )
            .map_err(|error| refuse(error.to_string()))?;
            if duration > SWAP_CEILING {
                return Err(refuse("longer than 24h".into()));
            }
            Ok(duration)
        };
        let after = parse("after", &self.after)?;
        let deep_after = parse("deep_after", &self.deep_after)?;
        if deep_after < after {
            return Err(HibernateScheduleErr {
                key: "deep_after",
                value: self.deep_after.clone(),
                reason: "must be at least agents.hibernate.after".into(),
            });
        }
        Ok(Schedule {
            after,
            deep_after,
            unload_after: None,
        })
    }

    pub fn schedule(&self) -> Result<Schedule, HibernateScheduleErr> {
        let mut schedule = self.swap_schedule()?;
        schedule.unload_after = self.unload_after()?;
        Ok(schedule)
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Schedule {
    pub(crate) after: Duration,
    deep_after: Duration,
    pub(crate) unload_after: Option<Duration>,
}

impl Schedule {
    pub fn final_step(self) -> u32 {
        (self.deep_after - self.after)
            .as_secs()
            .div_ceil(STEP.as_secs()) as u32
    }

    pub(crate) fn target(self, anon: u64, step: u32) -> u64 {
        let span = (self.deep_after - self.after).as_secs();
        if span == 0 {
            return 0;
        }
        (u128::from(anon) * u128::from(span - self.due(step).as_secs()) * FLOOR_FRACTION.0
            / (u128::from(span) * FLOOR_FRACTION.1)) as u64
    }

    pub(crate) fn due(self, step: u32) -> Duration {
        (STEP * step).min(self.deep_after - self.after)
    }
}

const STEP: Duration = Duration::from_secs(30 * 60);
const SWAP_CEILING: Duration = Duration::from_secs(24 * 60 * 60);
const UNLOAD_CEILING: Duration = Duration::from_secs(30 * 24 * 60 * 60);
const FLOOR_FRACTION: (u128, u128) = (1, 2);

#[derive(Debug, thiserror::Error)]
#[error("invalid agents.hibernate.{key} `{value}`: {reason}; {}", self.usage())]
pub struct HibernateScheduleErr {
    key: &'static str,
    value: String,
    reason: String,
}

impl HibernateScheduleErr {
    fn usage(&self) -> &'static str {
        if self.key == "unload_after" {
            "use \"off\" or a duration from 0s through 30d"
        } else {
            "use a duration from 0s through 24h"
        }
    }
}

impl From<HibernateScheduleErr> for crate::blocker::Blocker {
    fn from(error: HibernateScheduleErr) -> Self {
        use crate::blocker::Surface;
        let defaults = HibernateConfig::default();
        let guidance = if error.key == "unload_after" {
            "Use \"off\" or a duration from 0s through 30d"
        } else {
            "Use durations from 0s through 24h, with deep_after at least after"
        };
        let mut blocker = Self::new(format!(
            "invalid agents.hibernate.{} `{}`: {}",
            error.key, error.value, error.reason
        ))
        .with_fix(guidance, None, Surface::Plain);
        for (key, value) in [
            ("after", defaults.after),
            ("deep_after", defaults.deep_after),
            ("unload_after", defaults.unload_after),
        ] {
            blocker = blocker.with_fix(
                format!("Restore the default agents.hibernate.{key}"),
                Some(format!("rimz config set agents.hibernate.{key} {value}")),
                Surface::Plain,
            );
        }
        blocker
    }
}

/// Defaults applied by the agent-only `rimz subagents` launch doorway.
#[derive(Clone, Debug, Deserialize, Serialize, PartialEq, Eq)]
#[serde(default)]
pub struct SubagentsConfig {
    /// Supervised-run deadline in the CLI duration syntax (`30m`, `2h`).
    pub timeout: String,
    /// Warning offsets before the deadline; empty disables warnings.
    pub warn: Vec<String>,
    /// Reporting time after the deadline before the kill; `0s` kills at it.
    pub grace: String,
    /// Idle grace after a finished subagent's report is queued before its pane closes; at least
    /// `1m`.
    pub linger: String,
}

impl Default for SubagentsConfig {
    fn default() -> Self {
        Self {
            timeout: "30m".to_owned(),
            warn: vec!["10m".to_owned(), "5m".to_owned()],
            grace: "5m".to_owned(),
            linger: "10m".to_owned(),
        }
    }
}

impl SubagentsConfig {
    /// Default idle grace before a finished subagent's pane closes.
    pub const DEFAULT_LINGER: Duration = Duration::from_secs(10 * 60);

    /// Idle grace before a finished subagent's pane closes; at least `1m`.
    pub fn linger(&self) -> Result<Duration, SubagentLingerErr> {
        Self::parse_linger(&self.linger)
    }

    /// Configured linger, or [`Self::DEFAULT_LINGER`] when invalid.
    pub fn linger_or_default(&self) -> Duration {
        self.linger().unwrap_or(Self::DEFAULT_LINGER)
    }

    /// Parse `[agents.subagents] linger`: compact duration, at least `1m`.
    pub fn parse_linger(raw: &str) -> Result<Duration, SubagentLingerErr> {
        const MIN: Duration = Duration::from_secs(60);
        let refuse = |reason: String| SubagentLingerErr {
            value: raw.to_owned(),
            reason,
        };
        let duration = crate::utils::time::parse_compact_duration(raw)
            .map_err(|err| refuse(err.to_string()))?;
        if duration < MIN {
            return Err(refuse("must be at least 1m".to_owned()));
        }
        Ok(duration)
    }
}

/// `agents.subagents.linger` holds no idle grace a subagent wrapper can use.
#[derive(Debug, thiserror::Error)]
#[error(
    "invalid agents.subagents.linger `{value}`: {reason}; use a duration of at least 1m, such as 10m"
)]
pub struct SubagentLingerErr {
    value: String,
    reason: String,
}

/// Materialized machine subagent profiles for child launch and reentry, populated from Markdown
/// definitions by [`super::definitions::load`] rather than `config.toml`.
#[derive(Clone, Debug, Default, Deserialize, Serialize, PartialEq, Eq)]
#[serde(default)]
pub struct SubagentProfilesConfig {
    /// Materialized subagent profiles populated from Markdown definitions by
    /// [`super::definitions::load`]. `#[serde(skip_deserializing)]` makes
    /// [`super::MachineConfig`] TOML deserialization silently drop `[subagents.profiles.*]`
    /// tables, so in-memory unit tests should deserialize [`ProfilesConfig`] directly instead.
    #[serde(default, skip_deserializing)]
    pub profiles: ProfilesConfig,
}

fn default_machine_teams() -> TeamsConfig {
    TeamsConfig(BTreeMap::from([(
        "peer".to_owned(),
        Team {
            keep_warm: None,
            roles: Vec::new(),
            leader: Some("claude".to_owned()),
            layout: Some("claude,codex".to_owned()),
            scratch_files: None,
            stages: Vec::new(),
            consensus_file: None,
            consensus: Vec::new(),
            append_system_prompt_files: Vec::new(),
        },
    )]))
}

/// Default launch placement for `rimz agents <spec>` launches; the per-launch
/// `--new-pane` / `--new-tab` flags override it.
#[derive(Clone, Copy, Debug, Default, Deserialize, Serialize, PartialEq, Eq)]
#[serde(rename_all = "lowercase")]
pub enum LaunchPlacement {
    /// A one-cell non-worktree launch runs in the current pane; a multi-cell,
    /// named-channel, or worktree launch opens a new tab.
    #[default]
    Auto,
    /// A one-cell non-worktree launch splits a new pane in the current tab; a
    /// multi-cell, named-channel, or worktree launch opens a new tab.
    Pane,
    /// Always open a new tab/window.
    Tab,
}

/// A row that failed in this project (a project row that failed to load, or a machine row whose
/// `subagents:` list allows a subagent that did) is absent from the rows and present in
/// `Self::failed`; a failed harness base keeps its row for the definitions that replace its list. A
/// reader that looks a launch name up in the rows asks `failed` first, or resolves through
/// `crates/rimz/src/harness/spec.rs`, so a failed name never resolves to a harness base, a
/// variant, a command, or a namesake in another table. A machine harness base that failed to load
/// is absent from the rows and present in `Self::failed_base`, so a launch moved onto its kind
/// names why; one that fails in this project keeps its row and is present there too.
/// The built-in harness base of a kind with no home or pack base adds no row; a launch moved onto
/// that kind runs on `Self::built_in_base`.
#[derive(Clone, Debug, Default, Deserialize, Serialize, PartialEq, Eq)]
#[serde(transparent)]
pub struct ProfilesConfig(
    pub BTreeMap<String, Profile>,
    #[serde(skip)] BTreeMap<String, String>,
    #[serde(skip)] BTreeMap<String, super::definitions::DefinitionErr>,
    #[serde(skip)] BTreeMap<String, Profile>,
);

impl From<BTreeMap<String, Profile>> for ProfilesConfig {
    fn from(profiles: BTreeMap<String, Profile>) -> Self {
        Self(profiles, BTreeMap::new(), BTreeMap::new(), BTreeMap::new())
    }
}

impl Profile {
    /// Each RimZ capability this row leaves to the provider's own tool, with the warning that
    /// says so: its definition's (`DefinitionSource::native_wins`), or a harness base's own. A win
    /// counts only where the blanket grant would reach the capability, served (`rimz_mcp_server`
    /// on, on a kind that takes MCP servers) or as a callable skill (its tools hold `Skill`, and
    /// its `skills` admit it); the launch keeps the native tool either way, so one that reaches
    /// neither warns nothing. The skill side does not look at the disk. The launch judges the same
    /// reach in `LaunchReminders::reached_past_native`.
    pub fn native_wins(&self, rimz_mcp_server: bool) -> Vec<super::definitions::NativeWin> {
        let wins = self.definition.as_ref().map_or_else(
            || self.base_native_wins.clone(),
            super::definitions::DefinitionSource::native_wins,
        );
        let served = rimz_mcp_server
            && crate::agents::find_definition(&self.agent)
                .is_some_and(|definition| definition.takes_mcp_servers());
        let skill = |name: &str| {
            !crate::agents::skills_lack_skill_tool(&self.agent, self.tools.as_ref())
                && super::skill_is_callable(self.skills.as_deref(), name)
        };
        wins.into_iter()
            .filter(|win| served || skill(win.capability.name()))
            .collect()
    }
}

impl ProfilesConfig {
    /// The rows a person can name in machine listings: shared machine rows only (excluding
    /// repository `~<name>` and workflow-embedded `<workflow>~<name>` keys).
    pub fn nameable(&self) -> impl Iterator<Item = (&String, &Profile)> {
        self.0
            .iter()
            .filter(|(name, _)| matches!(split_profile_key(name), ProfileKey::Machine(_)))
    }

    /// Doorway-reachable rows as `(display_name, stored_key, profile)`: repository `~<name>` rows
    /// overlay shared machine rows of the same bare name, failed repository rows hide shadowed
    /// machine rows, and workflow-embedded `<workflow>~<name>` rows stay hidden.
    pub fn doorway(&self) -> Vec<(&str, &str, &Profile)> {
        let mut rows = BTreeMap::new();
        for (key, profile) in self.nameable() {
            let repo_key = repo_profile_key(key);
            if self.0.contains_key(&repo_key) || self.1.contains_key(&repo_key) {
                continue;
            }
            rows.insert(key.as_str(), (key.as_str(), profile));
        }
        for (key, profile) in &self.0 {
            if let Some(bare) = split_repo_profile(key) {
                rows.insert(bare, (key.as_str(), profile));
            }
        }
        rows.into_iter()
            .map(|(bare, (key, profile))| (bare, key, profile))
            .collect()
    }

    /// The row a launch word or a `harness` value names: the word itself, or for an alias with
    /// no row of its own (`agy`, `mcode`), its kind, which keys the kind's base.
    pub(crate) fn key<'a>(&self, word: &'a str) -> &'a str {
        if self.0.contains_key(word) || self.1.contains_key(word) {
            return word;
        }
        crate::agents::find_runtime(word)
            .filter(|runtime| runtime.variant.is_none())
            .map_or(word, |runtime| runtime.kind())
    }

    /// Failure detail when `word` (or its unshadowed alias target, matching [`Self::key`], or
    /// the kind an unshadowed runtime variant such as `opencode-mini` runs on) names a failed row
    /// in this table.
    pub(crate) fn failed(&self, word: &str) -> Option<&str> {
        let key = self.key(word);
        self.1
            .get(key)
            .or_else(|| {
                crate::agents::find_runtime(key)
                    .filter(|_| !self.0.contains_key(key))
                    .and_then(|runtime| self.1.get(runtime.kind()))
            })
            .map(String::as_str)
    }

    pub(in crate::config) fn set_failed_rows(&mut self, failed: BTreeMap<String, String>) {
        self.1 = failed;
    }

    pub(in crate::config) fn failed_rows(&self) -> &BTreeMap<String, String> {
        &self.1
    }

    /// The load failure of the machine harness base of `kind`, when it failed.
    pub(crate) fn failed_base(&self, kind: &str) -> Option<&super::definitions::DefinitionErr> {
        self.2.get(kind)
    }

    pub(in crate::config) fn set_failed_bases(
        &mut self,
        failed: BTreeMap<String, super::definitions::DefinitionErr>,
    ) {
        self.2 = failed;
    }

    /// The built-in harness base of `kind` as a row of this table, where no home or pack base
    /// stands for that kind.
    pub(crate) fn built_in_base(&self, kind: &str) -> Option<&Profile> {
        self.3.get(kind)
    }

    pub(in crate::config) fn set_built_in_bases(&mut self, bases: BTreeMap<String, Profile>) {
        self.3 = bases;
    }

    /// The nearest profile maximum, else `fallback`; explicit `off` stops inheritance.
    pub fn keep_warm(&self, name: Option<&str>, fallback: super::KeepWarm) -> super::KeepWarm {
        name.and_then(|name| {
            self.setting(name, |profile| {
                profile
                    .keep_warm
                    .as_ref()
                    .and_then(|policy| policy.fields().max)
            })
        })
        .unwrap_or(fallback)
    }

    /// The nearest declared value; explicit off values stop the walk. Loaded definition chains
    /// arrive resolved; rows whose `agent` kind names a base row still follow it within this table.
    pub(crate) fn setting<T>(&self, name: &str, pick: impl Fn(&Profile) -> Option<T>) -> Option<T> {
        let mut profile = self.0.get(name)?;
        for _ in 0..self.0.len() {
            if let Some(setting) = pick(profile) {
                return Some(setting);
            }
            profile = self.0.get(&profile.agent)?;
        }
        None
    }
}

/// Non-empty, and only ASCII alphanumerics, `_`, and `-`.
pub(in crate::config) fn is_safe_name(name: &str) -> bool {
    !name.is_empty()
        && name
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'_' | b'-'))
}

/// The tier and bare name of a stored profile key.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum ProfileKey<'a> {
    /// A repository Markdown definition (`~<name>`) or repository team seat (`~<team>.<role>`).
    Repo(&'a str),
    /// A workflow-embedded definition (`<workflow>~<name>`).
    Workflow { workflow: &'a str, name: &'a str },
    /// A shared machine definition (home, pack, or built-in).
    Machine(&'a str),
}

/// Who is resolving a bare profile or subagent name, which fixes the tier search order.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum ProfileReferrer<'a> {
    /// A doorway user (CLI launch, task argv, subagent launch with no caller) or a repository
    /// item (profile, subagent profile, team seat or layout cell, repo task target): repository
    /// tier (`~<name>`), then shared machine tier (`<name>`).
    Repo,
    /// A repository workflow `W`'s private definition or script call: `W~<name>`, then repository
    /// tier (`~<name>`), then shared machine tier (`<name>`).
    RepoWorkflow(&'a str),
    /// A home or pack workflow `W`'s private definition or script call: `W~<name>`, then shared
    /// machine tier (`<name>`).
    MachineWorkflow(&'a str),
    /// A home or pack definition: shared machine tier (`<name>`) only.
    Machine,
}

impl<'a> ProfileReferrer<'a> {
    /// The referrer for an agent running under `(caller_profile, caller_kind)` (or a doorway user
    /// when both are `None`), given whether a workflow name belongs to the repository.
    pub(crate) fn for_caller(
        caller_profile: Option<&'a str>,
        caller_kind: Option<&str>,
        is_repo_workflow: impl Fn(&str) -> bool,
    ) -> Self {
        if caller_profile.is_none() && caller_kind.is_none() {
            return Self::Repo;
        }
        match caller_profile.map(split_profile_key) {
            Some(ProfileKey::Repo(_)) => Self::Repo,
            Some(ProfileKey::Workflow { workflow, .. }) => {
                Self::for_workflow(workflow, is_repo_workflow)
            }
            Some(ProfileKey::Machine(_)) | None => Self::Machine,
        }
    }

    /// The referrer for workflow `workflow`'s script calls or private definitions.
    pub(crate) fn for_workflow(workflow: &'a str, is_repo_workflow: impl Fn(&str) -> bool) -> Self {
        if is_repo_workflow(workflow) {
            Self::RepoWorkflow(workflow)
        } else {
            Self::MachineWorkflow(workflow)
        }
    }

    /// The referrer and bare name of a definition stored under `key`.
    pub(crate) fn for_definition(
        key: &'a str,
        is_repo_workflow: impl Fn(&str) -> bool,
    ) -> (Self, &'a str) {
        match split_profile_key(key) {
            ProfileKey::Repo(bare) => (Self::Repo, bare),
            ProfileKey::Workflow { workflow, name } => {
                (Self::for_workflow(workflow, is_repo_workflow), name)
            }
            ProfileKey::Machine(bare) => (Self::Machine, bare),
        }
    }
}

/// The repo-qualified stored key for bare name `bare` (`~<name>` or `~<team>.<role>`).
pub(crate) fn repo_profile_key(bare: &str) -> String {
    format!("~{bare}")
}

/// Splits a repository stored profile key `~<name>` or repository team seat key `~<team>.<role>`
/// into its bare form.
pub(crate) fn split_repo_profile(name: &str) -> Option<&str> {
    let bare = name.strip_prefix('~')?;
    if is_safe_name(bare) {
        return Some(bare);
    }
    let (team, role) = bare.split_once('.')?;
    (is_safe_name(team) && is_safe_name(role)).then_some(bare)
}

/// Classifies a stored profile key into repository, workflow-embedded, or shared machine tier.
pub(crate) fn split_profile_key(name: &str) -> ProfileKey<'_> {
    if let Some(bare) = split_repo_profile(name) {
        ProfileKey::Repo(bare)
    } else if let Some((workflow, bare)) = split_embedded_profile(name) {
        ProfileKey::Workflow {
            workflow,
            name: bare,
        }
    } else {
        ProfileKey::Machine(name)
    }
}

/// Splits a workflow-embedded stored profile name `<workflow>~<name>` into its workflow and bare
/// profile name when both halves pass the definition name rule.
pub fn split_embedded_profile(name: &str) -> Option<(&str, &str)> {
    let (workflow, bare) = name.split_once('~')?;
    (is_safe_name(workflow) && is_safe_name(bare)).then_some((workflow, bare))
}

/// The bare display form of any profile name: strips `~` from a repository key and `<workflow>~`
/// from a workflow-embedded key, leaving every other name unchanged.
pub fn display_profile_name(name: &str) -> &str {
    match split_profile_key(name) {
        ProfileKey::Repo(bare) | ProfileKey::Workflow { name: bare, .. } => bare,
        ProfileKey::Machine(name) => name,
    }
}

/// The public form of a profile key: strips the internal leading `~` from a repository key while
/// keeping workflow-embedded `<workflow>~<name>` and shared machine names as written.
pub fn public_profile_name(name: &str) -> &str {
    split_repo_profile(name).unwrap_or(name)
}

fn is_safe_seat_name(name: &str) -> bool {
    name.split_once('.')
        .is_some_and(|(team, role)| is_safe_name(team) && is_safe_name(role))
}

/// The single owner of the referrer lookup rule: resolves a bare profile, subagent, or
/// `<team>.<role>` seat name to the first claimed tier key permitted for `referrer`, or leaves
/// `bare` unchanged (bare machine name, `pack:name`, or already-qualified key).
pub(crate) fn resolve_profile_name<'a>(
    referrer: ProfileReferrer<'_>,
    bare: &'a str,
    skip_own_tier: bool,
    mut claimed: impl FnMut(&str) -> bool,
) -> std::borrow::Cow<'a, str> {
    let safe_bare = is_safe_name(bare);
    let safe_seat = !safe_bare && is_safe_seat_name(bare);
    if !safe_bare && !safe_seat {
        return std::borrow::Cow::Borrowed(bare);
    }
    match referrer {
        ProfileReferrer::RepoWorkflow(workflow) => {
            if safe_bare && !skip_own_tier && is_safe_name(workflow) {
                let own = format!("{workflow}~{bare}");
                if claimed(&own) {
                    return std::borrow::Cow::Owned(own);
                }
            }
            let repo = repo_profile_key(bare);
            if claimed(&repo) {
                return std::borrow::Cow::Owned(repo);
            }
        }
        ProfileReferrer::MachineWorkflow(workflow) => {
            if safe_bare && !skip_own_tier && is_safe_name(workflow) {
                let own = format!("{workflow}~{bare}");
                if claimed(&own) {
                    return std::borrow::Cow::Owned(own);
                }
            }
        }
        ProfileReferrer::Repo => {
            if !skip_own_tier {
                let repo = repo_profile_key(bare);
                if claimed(&repo) {
                    return std::borrow::Cow::Owned(repo);
                }
            }
        }
        ProfileReferrer::Machine => {}
    }
    std::borrow::Cow::Borrowed(bare)
}

/// Qualifies bare profile tokens in launch spec `raw` (single word, `-fast`, inline `:role`, or
/// multi-cell layout) through [`resolve_profile_name`] for `referrer` against `scope`'s table (and
/// `agents` for `<team>.<role>` seats), preserving cell separators and leaving configured commands,
/// `pack:name` entries, and already-qualified words intact.
pub(crate) fn qualify_profile_spec<'a>(
    referrer: ProfileReferrer<'_>,
    scope: super::effective::ProfileScope,
    raw: &'a str,
    launch: &super::effective::LaunchAgents,
    commands: &CommandsConfig,
) -> std::borrow::Cow<'a, str> {
    if matches!(referrer, ProfileReferrer::Machine) || raw.trim().is_empty() {
        return std::borrow::Cow::Borrowed(raw);
    }
    let primary = launch.profiles_for(scope);
    let claims = |key: &str| {
        if split_embedded_profile(key).is_some() {
            return launch.profiles.0.contains_key(key)
                || launch.subagent_profiles.0.contains_key(key)
                || launch.has_profile_failure(key);
        }
        let table = if key.contains('.') {
            &launch.profiles
        } else {
            primary
        };
        table.0.contains_key(key) || table.failed(key).is_some()
    };
    let qualify_cell = |cell: &str| -> Option<String> {
        if cell.is_empty() || cell.contains('~') {
            return None;
        }
        if let std::borrow::Cow::Owned(qualified) =
            resolve_profile_name(referrer, cell, false, claims)
        {
            return Some(qualified);
        }
        let base = cell.strip_suffix("-fast").filter(|base| !base.is_empty())?;
        if let std::borrow::Cow::Owned(qualified) =
            resolve_profile_name(referrer, base, false, claims)
        {
            return Some(format!("{qualified}-fast"));
        }
        None
    };
    let known_cell = |token: &str| {
        commands.0.contains_key(token)
            || claims(token)
            || token
                .strip_suffix("-fast")
                .is_some_and(|base| !base.is_empty() && claims(base))
    };
    let qualify_segment = |segment: &str| -> Option<String> {
        let trimmed = segment.trim();
        if trimmed.is_empty() || trimmed.contains('~') || commands.0.contains_key(trimmed) {
            return None;
        }
        if let Some(qualified) = qualify_cell(trimmed) {
            return Some(qualified);
        }
        if !known_cell(trimmed)
            && let Some((cell, role)) = trimmed.split_once(':')
            && let Some(qualified) = qualify_cell(cell)
        {
            return Some(format!("{qualified}:{role}"));
        }
        None
    };

    if !raw.contains([',', '+', '/']) {
        return match qualify_segment(raw) {
            Some(qualified) => std::borrow::Cow::Owned(qualified),
            None => std::borrow::Cow::Borrowed(raw),
        };
    }

    let mut out = String::with_capacity(raw.len());
    let mut changed = false;
    let mut start = 0;
    for (idx, ch) in raw.char_indices() {
        if matches!(ch, ',' | '+' | '/') {
            let segment = &raw[start..idx];
            if let Some(qualified) = qualify_segment(segment) {
                let leading = segment.len() - segment.trim_start().len();
                let trailing = segment.len() - segment.trim_end().len();
                out.push_str(&segment[..leading]);
                out.push_str(&qualified);
                out.push_str(&segment[segment.len() - trailing..]);
                changed = true;
            } else {
                out.push_str(segment);
            }
            out.push(ch);
            start = idx + ch.len_utf8();
        }
    }
    let tail = &raw[start..];
    if let Some(qualified) = qualify_segment(tail) {
        let leading = tail.len() - tail.trim_start().len();
        let trailing = tail.len() - tail.trim_end().len();
        out.push_str(&tail[..leading]);
        out.push_str(&qualified);
        out.push_str(&tail[tail.len() - trailing..]);
        changed = true;
    } else {
        out.push_str(tail);
    }
    if changed {
        std::borrow::Cow::Owned(out)
    } else {
        std::borrow::Cow::Borrowed(raw)
    }
}

/// Whether `workflow` claims bare name `bare`: a healthy row in `profiles` or
/// `subagent_profiles`, or a failed-definition record for `<workflow>~<bare>`.
pub fn workflow_claims_profile(
    workflow: &str,
    bare: &str,
    profiles: &ProfilesConfig,
    subagent_profiles: &ProfilesConfig,
    has_failed: impl Fn(&str) -> bool,
) -> bool {
    if !is_safe_name(workflow) || !is_safe_name(bare) {
        return false;
    }
    let key = format!("{workflow}~{bare}");
    profiles.0.contains_key(&key) || subagent_profiles.0.contains_key(&key) || has_failed(&key)
}

#[derive(Clone, Copy, Debug, Default, Deserialize, Serialize, PartialEq, Eq, PartialOrd, Ord)]
#[serde(rename_all = "lowercase")]
pub enum Isolation {
    #[default]
    Host,
    Scoped,
    Sandbox,
}

impl Isolation {
    pub fn is_scoped(self) -> bool {
        matches!(self, Self::Scoped)
    }

    pub fn resolve(override_: Option<Self>, profile_default: Option<Self>, machine: Self) -> Self {
        override_.or(profile_default).unwrap_or(machine)
    }

    /// The provider's isolation, stamped on every launch so a parent's value never leaks into a
    /// child.
    pub const ENV: &str = "RIMZ_ISOLATION";

    /// The plan's host-bound paths, set by `sandbox::plan` so the host drainer
    /// can map hook frames from a scoped view and a legacy view without
    /// `RIMZ_HOST_MNT_NS` still reads as a mount view.
    pub const SCOPED_HOST_PATHS_ENV: &str = "RIMZ_SANDBOX_HOST_PATHS";

    /// The wrapper's host mount namespace id (`<dev>:<ino>` of `/proc/self/ns/mnt`),
    /// pinned inside every view the wrapper enters and stamped on the host hook-apply worker
    /// and frame-scoped helpers.
    pub const HOST_MNT_NS_ENV: &str = "RIMZ_HOST_MNT_NS";

    /// The mount pin wins over the launch stamp: it marks a bubblewrap view, and its meaning has
    /// not changed across isolation renames.
    pub fn ambient(env: &BTreeMap<String, String>) -> Option<Isolation> {
        if env.contains_key(Self::SCOPED_HOST_PATHS_ENV) {
            return Some(Self::Scoped);
        }
        env.get(Self::ENV)?.parse().ok()
    }

    /// Current Linux mount namespace identifier (`<dev>:<ino>` of `/proc/self/ns/mnt`).
    /// Returns `None` on non-Linux hosts or if `/proc/self/ns/mnt` cannot be stat'd.
    pub fn current_mount_namespace() -> Option<String> {
        #[cfg(target_os = "linux")]
        {
            use std::os::unix::fs::MetadataExt;
            let meta = std::fs::metadata("/proc/self/ns/mnt").ok()?;
            Some(format!("{}:{}", meta.dev(), meta.ino()))
        }
        #[cfg(not(target_os = "linux"))]
        {
            None
        }
    }

    /// Pure mount-view check against a caller-supplied environment map and current namespace id.
    ///
    /// True on Linux when `RIMZ_SANDBOX_HOST_PATHS` is present and `RIMZ_HOST_MNT_NS` is absent
    /// or differs from `current_ns` (or `current_ns` cannot be read). False off Linux.
    pub fn in_mount_view_with(env: &BTreeMap<String, String>, current_ns: Option<&str>) -> bool {
        #[cfg(not(target_os = "linux"))]
        {
            let _ = (env, current_ns);
            false
        }
        #[cfg(target_os = "linux")]
        {
            if !env.contains_key(Self::SCOPED_HOST_PATHS_ENV) {
                return false;
            }
            match env
                .get(Self::HOST_MNT_NS_ENV)
                .map(String::as_str)
                .filter(|value| !value.is_empty())
            {
                Some(host_ns) => current_ns.is_none_or(|ns| ns != host_ns),
                None => true,
            }
        }
    }

    /// Whether a process with `env` is currently running inside a RimZ mount view.
    pub fn in_mount_view(env: &BTreeMap<String, String>) -> bool {
        if !env.contains_key(Self::SCOPED_HOST_PATHS_ENV) {
            return false;
        }
        let current = Self::current_mount_namespace();
        Self::in_mount_view_with(env, current.as_deref())
    }

    /// Fast-path check for the current process without materializing all environment variables.
    ///
    /// True only in the scoped view whose environment `crate::sandbox::plan` pins. The
    /// account-only view that `crate::harness::launch_plan` builds carries no such pin, and
    /// neither does a provider's own sandbox outside the scoped view, so both read false. Code
    /// that asks "inside an agent's launch" reads `crate::harness::launch::ENV_AGENT_ID` instead.
    pub fn process_in_mount_view() -> bool {
        let mut env = BTreeMap::new();
        if crate::utils::env::process::var_os(Self::SCOPED_HOST_PATHS_ENV).is_some() {
            env.insert(Self::SCOPED_HOST_PATHS_ENV.to_owned(), String::new());
        }
        if let Ok(host_ns) = crate::utils::env::process::var(Self::HOST_MNT_NS_ENV) {
            env.insert(Self::HOST_MNT_NS_ENV.to_owned(), host_ns);
        }
        Self::in_mount_view(&env)
    }
}

impl std::fmt::Display for Isolation {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(match self {
            Self::Host => "host",
            Self::Scoped => "scoped",
            Self::Sandbox => "sandbox",
        })
    }
}

#[derive(Debug, thiserror::Error)]
#[error("isolation must be `host`, `scoped`, or `sandbox`")]
pub struct IsolationParseError;

impl std::str::FromStr for Isolation {
    type Err = IsolationParseError;

    fn from_str(raw: &str) -> Result<Self, Self::Err> {
        match raw {
            "host" => Ok(Self::Host),
            "scoped" => Ok(Self::Scoped),
            "sandbox" => Ok(Self::Sandbox),
            _ => Err(IsolationParseError),
        }
    }
}

/// A named agent profile. `agent` holds the resolved canonical provider kind (or empty for a
/// kindless `model: inherit` subagent); profile files write `harness` and `extends` instead.
#[derive(Clone, Debug, Default, Deserialize, Serialize, PartialEq, Eq)]
pub struct Profile {
    pub agent: String,
    #[serde(skip)]
    pub variant: Option<&'static crate::agents::Variant>,
    /// Retained definition-loader state for rebuilding this row under an override, kind, or model.
    #[serde(skip)]
    pub definition: Option<super::definitions::DefinitionSource>,
    /// Whether unwritten effort takes the definition default of the kind and model
    /// the launch finally runs on.
    #[serde(skip)]
    pub kind_defaults: bool,
    /// Whether this is a harness base (`agents/<kind>.md`), whose tuning keys fill the
    /// kind-defaults step below every written value rather than layering as written.
    #[serde(skip)]
    pub kind_base: bool,
    /// Whether this harness base is the one RimZ ships for its kind, standing where no home or
    /// pack base does.
    #[serde(skip)]
    pub built_in_base: bool,
    /// A harness base's own native wins (`Profile::native_wins`), which it keeps since it carries
    /// no `definition` to recompute them from; empty on every other row.
    #[serde(skip)]
    pub base_native_wins: Vec<super::definitions::NativeWin>,
    #[serde(skip)]
    pub model_tier: Option<super::tiers::TierProvenance>,
    #[serde(skip)]
    pub tier_stamp: Option<Box<crate::agents::TierStamp>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub isolation: Option<Isolation>,
    #[serde(default, rename = "empty-dir", skip_serializing_if = "Option::is_none")]
    pub empty_dir: Option<bool>,
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "super::skills::deserialize_optional_skill_list"
    )]
    pub skills: Option<Vec<super::SkillName>>,
    /// Whether `rimz-message` in `skills` was added by a Markdown team seat rather than written
    /// by the author, so launch settles it against the launch's kind, effective environment (login
    /// plus trusted project `[[agents]]` env and definition env, with named-login overrides
    /// winning), and skill inventory.
    #[serde(skip)]
    pub seat_consensus_skill: bool,
    /// The RimZ MCP capabilities and the user's own MCP servers a launch keeps;
    /// unset serves every capability a list may name (`Capability::LISTED`) and leaves the user's
    /// servers alone. A role seat of a staged team is also served `rimz-blackboard`
    /// (`LaunchReminders::board_seat`), and a launch whose call record carries an answer schema is
    /// also served `rimz-submit` (`LaunchReminders::schema_call`). A subagent child is never
    /// served `rimz-subagents`, `rimz-agents`, `rimz-teams`, or `rimz-loop`, and
    /// a launch whose profile sets `subagents = []` is never served `rimz-subagents`, nor a
    /// team seat other than its leader `rimz-ask`, whatever this holds. A blanket entry (`*`,
    /// `rimz`, or unset) does not serve `rimz-subagents` where the tools list names the
    /// provider's own `Agent` tool (`ExecRequest::yields_to_native`).
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "super::mcps::deserialize_optional_mcp_list"
    )]
    pub mcps: Option<Vec<super::McpName>>,
    #[serde(skip)]
    pub allowed_tools: Option<Vec<super::ToolRule>>,
    #[serde(skip)]
    pub tools: Option<crate::agents::ToolSet>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub description: Option<String>,
    /// Specs this profile's agents may launch through `rimz subagents`.
    /// `None` allows all specs.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub subagents: Option<Vec<String>>,
    /// Whether launches through this profile include their model in the RimZ reminder. Unset means
    /// on.
    #[serde(
        default,
        rename = "model-reminder",
        skip_serializing_if = "Option::is_none"
    )]
    pub model_reminder: Option<bool>,
    #[serde(default)]
    pub mode: Option<PermissionMode>,
    #[serde(default)]
    pub model: Option<String>,
    /// Whether this subagent profile wrote (or inherited along its definition chain)
    /// `model: inherit`. Stripped at load so no downstream layer or argv ever sees the literal
    /// `inherit` string.
    #[serde(skip)]
    pub inherit_model: bool,
    #[serde(default)]
    pub effort: Option<String>,
    /// Launch in the provider's fast mode (priority serving). On renders the
    /// fast switch and off the provider's off switch where it has one; absent
    /// takes the harness base's value, while `auto` stops inheritance and the harness
    /// base and leaves the provider's default. On on a provider without a fast
    /// switch warns and launches without it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub fast: Option<crate::agents::Toggle>,
    /// Launch in the provider's code mode. On and off render the provider's
    /// switch; absent takes the harness base's value, and `auto`, or absent with
    /// none, renders nothing. On on a provider without a code mode warns and
    /// launches without it.
    #[serde(default, rename = "code-mode", skip_serializing_if = "Option::is_none")]
    pub code_mode: Option<crate::agents::Toggle>,
    #[serde(default)]
    pub budget: Option<String>,
    /// A subagent definition's run timeout, inherited up the `extends` chain; a launch's
    /// `--timeout` wins over it and it wins over `[agents.subagents] timeout`. Markdown only.
    #[serde(skip)]
    pub timeout: Option<std::time::Duration>,
    /// A solo agent's keep-warm maximum (shorthand or max-only block); unset inherits through
    /// the `extends` chain, then falls back to the machine default.
    #[serde(default, rename = "keep-warm", skip_serializing_if = "Option::is_none")]
    pub keep_warm: Option<super::KeepWarmPolicy>,
    /// The window a workflow run's launch of this profile waits for, in the window grammar
    /// (`5h.left>=25`): a step that finds less is held. Gates RimZ's own start, no command.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub headroom: Option<String>,
    /// The context size at which this seat is compacted while idle; unset
    /// inherits up the `extends` chain, then `harness.idle_compact`.
    #[serde(
        default,
        rename = "idle-compact",
        skip_serializing_if = "Option::is_none"
    )]
    pub idle_compact: Option<super::IdleCompact>,
    /// RimZ's compaction threshold; unset inherits up the `extends` chain, then the harness.
    #[serde(
        default,
        rename = "smart-compact",
        skip_serializing_if = "Option::is_none"
    )]
    pub smart_compact: Option<FlipCompact>,
    /// The agent's native auto-compaction window as a token count; unsupported
    /// adapters warn and launch without it. Invalid counts still refuse.
    #[serde(
        default,
        rename = "auto-compact",
        skip_serializing_if = "Option::is_none"
    )]
    pub auto_compact: Option<String>,
    /// Load-injected machine ceiling default, mapped when the final adapter is known.
    #[serde(skip)]
    pub auto_compact_default: Option<super::AutoCompactDefault>,
    /// A file whose contents replace the agent's base system prompt, giving the
    /// profile its own voice. Resolved relative to the config file and
    /// existence-checked when the profile launches.
    #[serde(
        default,
        rename = "system-prompt-file",
        deserialize_with = "deserialize_prompt_file",
        skip_serializing_if = "Option::is_none"
    )]
    pub system_prompt_file: Option<PromptSource>,
    /// Prompt fragments composed in order after `system_prompt_file`.
    #[serde(
        default,
        rename = "append-system-prompt-files",
        deserialize_with = "deserialize_prompt_files",
        skip_serializing_if = "Vec::is_empty"
    )]
    pub append_system_prompt_files: Vec<PromptSource>,
    #[serde(default)]
    pub args: Option<String>,
    /// Chain-merged environment variables from home Markdown definitions (or a home harness
    /// base's own `env:`). Harness base `env:` is not folded into dependent profiles at load;
    /// launch layers the final kind's base `env:` below this map. Markdown-only; never
    /// deserialized from TOML.
    #[serde(skip)]
    pub env: BTreeMap<String, String>,
}

#[derive(Clone, Debug, Default, Deserialize, Serialize, PartialEq, Eq)]
#[serde(transparent)]
pub struct TeamsConfig(pub BTreeMap<String, Team>);

impl TeamsConfig {
    /// Splits `<team>.<role>` when `<team>` is configured; the launch grammar
    /// resolves such a name as a team role before any profile of that name.
    pub fn role_spec<'a>(&self, name: &'a str) -> Option<(&'a str, &'a str)> {
        name.split_once('.')
            .filter(|(team, _)| self.0.contains_key(*team))
    }
}

#[derive(Clone, Debug, Default, Deserialize, Serialize, PartialEq, Eq)]
pub struct Team {
    /// Default keep-warm fields inherited separately by each role.
    #[serde(default, rename = "keep-warm", skip_serializing_if = "Option::is_none")]
    pub keep_warm: Option<super::KeepWarmPolicy>,
    #[serde(default)]
    pub roles: Vec<RoleBinding>,
    #[serde(
        default,
        deserialize_with = "deserialize_optional_nonempty",
        skip_serializing_if = "Option::is_none"
    )]
    pub leader: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub layout: Option<String>,
    /// Extra checkout-local Git excludes; unset and `[]` both mean none.
    #[serde(
        default,
        rename = "scratch-files",
        skip_serializing_if = "Option::is_none"
    )]
    pub scratch_files: Option<Vec<String>>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub stages: Vec<String>,
    /// Replaces the built-in team consensus a staged team's prompt layer opens with.
    #[serde(
        default,
        rename = "consensus-file",
        skip_serializing_if = "Option::is_none"
    )]
    pub consensus_file: Option<PathBuf>,
    /// Trait names whose text follows the consensus, in order, ahead of the
    /// team's other prompt files; resolved once where the team loads.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub consensus: Vec<String>,
    /// Ordered prompt files composed after the consensus for every role of a staged team.
    #[serde(
        default,
        rename = "append-system-prompt-files",
        deserialize_with = "deserialize_prompt_files",
        skip_serializing_if = "Vec::is_empty"
    )]
    pub append_system_prompt_files: Vec<PromptSource>,
}

/// Reads an optional string field treating blank/whitespace-only text as absent (`None`),
/// so omitted and blank values normalize once at deserialization.
pub(crate) fn deserialize_optional_nonempty<'de, D: serde::Deserializer<'de>>(
    deserializer: D,
) -> Result<Option<String>, D::Error> {
    Ok(Option::<String>::deserialize(deserializer)?.filter(|value| !value.trim().is_empty()))
}

pub const DONE_STAGE: &str = "Done";

impl Team {
    /// Whether this team was loaded from the repository tier (its seats carry repo-qualified
    /// `~<team>.<role>` keys).
    pub(crate) fn is_repo(&self) -> bool {
        self.roles
            .iter()
            .any(|binding| split_repo_profile(&binding.profile).is_some())
    }

    /// Resolve each keep-warm field from role over team; explicit `off` cancels it.
    pub fn keep_warm(&self, role: Option<&str>) -> Option<super::KeepWarmFields> {
        self.keep_warm_with_default(role, super::KeepWarm::Off)
    }

    /// Resolve role over team, then `fallback` for an unset maximum, before cancelling `off`.
    pub fn keep_warm_with_default(
        &self,
        role: Option<&str>,
        fallback: super::KeepWarm,
    ) -> Option<super::KeepWarmFields> {
        let role = self
            .roles
            .iter()
            .find(|binding| Some(binding.role.as_str()) == role)
            .and_then(|binding| binding.keep_warm.as_ref())
            .map(super::KeepWarmPolicy::fields)
            .unwrap_or_default();
        let team = self
            .keep_warm
            .as_ref()
            .map(super::KeepWarmPolicy::fields)
            .unwrap_or_default();
        let max = role
            .max
            .or(team.max)
            .or(Some(fallback))
            .filter(|max| *max != super::KeepWarm::Off);
        let while_clause = role
            .while_clause
            .or(team.while_clause)
            .filter(|clause| clause != "off");
        (max.is_some() || while_clause.is_some())
            .then_some(super::KeepWarmFields { max, while_clause })
    }

    pub fn flip_compact(&self, role: &str, default: Option<FlipCompact>) -> Option<AutoCompact> {
        let binding = self.roles.iter().find(|binding| binding.role == role)?;
        match binding.flip_compact.or(default) {
            Some(FlipCompact::Off) => None,
            Some(FlipCompact::Threshold(threshold)) => Some(threshold),
            None => Some(default_flip_compact(&binding.owns)),
        }
    }

    pub(crate) fn owner_of(&self, stage: &str) -> Option<&str> {
        self.roles
            .iter()
            .find(|role| role.owns.iter().any(|owned| owned == stage))
            .map(|role| role.role.as_str())
    }

    pub(crate) fn owned_stages(&self) -> impl Iterator<Item = &str> {
        self.roles
            .iter()
            .flat_map(|role| role.owns.iter().map(String::as_str))
    }

    /// The declared pipeline: `stages` when the team lists them, else what the roles own,
    /// in role order. `Done` is implicit and never part of it.
    pub fn pipeline_stages(&self) -> Vec<String> {
        if self.stages.is_empty() {
            self.owned_stages().map(str::to_owned).collect()
        } else {
            self.stages.clone()
        }
    }

    /// A team with a pipeline; only a staged team gets the default memory files
    /// and the team prompt layer.
    pub fn staged(&self) -> bool {
        !self.stages.is_empty() || self.owned_stages().next().is_some()
    }

    /// Extra git excludes, independent of a staged team's archive-memory listing.
    pub fn scratch_patterns(&self) -> Vec<String> {
        self.scratch_files.clone().unwrap_or_default()
    }
}

fn default_flip_compact(owns: &[String]) -> AutoCompact {
    AutoCompact::Tokens(if owns.iter().any(|stage| stage == "Plan") {
        120_000
    } else {
        180_000
    })
}

#[derive(Clone, Debug, Deserialize, Serialize, PartialEq, Eq)]
pub struct TeamSignalBinding {
    pub signal: String,
    #[serde(default, rename = "match")]
    pub matches: BTreeMap<String, String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub prompt: Option<String>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum FlipCompact {
    Off,
    Threshold(AutoCompact),
}

impl<'de> Deserialize<'de> for FlipCompact {
    fn deserialize<D: serde::Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        let raw = String::deserialize(deserializer)?;
        if raw == "off" {
            return Ok(Self::Off);
        }
        AutoCompact::parse(&raw)
            .map(Self::Threshold)
            .map_err(serde::de::Error::custom)
    }
}

impl Serialize for FlipCompact {
    fn serialize<S: serde::Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        match self {
            Self::Off => serializer.serialize_str("off"),
            Self::Threshold(AutoCompact::Percent(pct)) => {
                serializer.serialize_str(&format!("{pct}%"))
            }
            Self::Threshold(AutoCompact::Tokens(tokens)) => {
                serializer.serialize_str(&tokens.to_string())
            }
        }
    }
}

#[derive(Clone, Debug, Deserialize, Serialize, PartialEq, Eq)]
pub struct RoleBinding {
    pub role: String,
    /// A named profile or registered agent kind. A same-named machine profile
    /// overrides the kind's implicit base.
    pub profile: String,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub signals: Vec<TeamSignalBinding>,
    /// Stages whose work this role owns.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub owns: Vec<String>,
    #[serde(default)]
    pub mode: Option<PermissionMode>,
    #[serde(default)]
    pub model: Option<String>,
    #[serde(default)]
    pub effort: Option<String>,
    /// This member's fast mode (on, off, or `auto`); overrides the profile.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub fast: Option<crate::agents::Toggle>,
    #[serde(default)]
    pub budget: Option<String>,
    /// The agent's native auto-compaction window as a token count; unsupported
    /// adapters warn and launch without it. Invalid counts still refuse.
    #[serde(
        default,
        rename = "auto-compact",
        skip_serializing_if = "Option::is_none"
    )]
    pub auto_compact: Option<String>,
    /// Override the harness threshold for compaction after handing off a stage.
    #[serde(
        default,
        rename = "flip-compact",
        skip_serializing_if = "Option::is_none"
    )]
    pub flip_compact: Option<FlipCompact>,
    /// Override the idle-compaction floor this team member's profile chain
    /// or the machine sets.
    #[serde(
        default,
        rename = "idle-compact",
        skip_serializing_if = "Option::is_none"
    )]
    pub idle_compact: Option<super::IdleCompact>,
    /// Override the smart-compaction threshold from this member's profile or the harness.
    #[serde(
        default,
        rename = "smart-compact",
        skip_serializing_if = "Option::is_none"
    )]
    pub smart_compact: Option<FlipCompact>,
    /// Keep-warm maximum and stage condition; each unset field inherits the team's, never the
    /// profile's.
    #[serde(default, rename = "keep-warm", skip_serializing_if = "Option::is_none")]
    pub keep_warm: Option<super::KeepWarmPolicy>,
    /// A replacement system prompt. Relative paths use the declaring file's
    /// directory, so a role in `~/.agents/teams/<name>/team.toml` can name a
    /// prompt shipped beside that fragment.
    #[serde(
        default,
        rename = "system-prompt-file",
        deserialize_with = "deserialize_prompt_file",
        skip_serializing_if = "Option::is_none"
    )]
    pub system_prompt_file: Option<PromptSource>,
    /// Ordered prompt fragments appended after the resolved profile chain.
    #[serde(
        default,
        rename = "append-system-prompt-files",
        deserialize_with = "deserialize_prompt_files",
        skip_serializing_if = "Vec::is_empty"
    )]
    pub append_system_prompt_files: Vec<PromptSource>,
    #[serde(default)]
    pub args: Option<String>,
}

/// Locate retired `[agents]` keys that still refuse a project config at trust load. Old TOML
/// profile and team rows are refused per name as retired definitions rather than crashing trust
/// status on retired inner keys.
pub(crate) fn retired_project_agents_key(doc: &toml::Table) -> Option<String> {
    let agents = doc.get("agents").and_then(toml::Value::as_table)?;
    if agents.contains_key("git-reminder") {
        return Some(
            "`git-reminder` was renamed to `env-reminder`; it now also names the launch cwd and the pane shell"
                .to_owned(),
        );
    }
    if agents.contains_key("max-launch-depth") {
        return Some(
            "`max-launch-depth` was renamed to `max-chain-length`; the default also changed from 1 to 3"
                .to_owned(),
        );
    }
    None
}

/// Locate retired agent keys in machine config.
pub(crate) fn retired_agents_key(doc: &toml::Table) -> Option<String> {
    if let Some(detail) = retired_project_agents_key(doc) {
        return Some(detail);
    }
    let agents = doc.get("agents").and_then(toml::Value::as_table);
    for profiles in [
        agents
            .and_then(|agents| agents.get("profiles"))
            .and_then(toml::Value::as_table),
        doc.get("subagents")
            .and_then(toml::Value::as_table)
            .and_then(|subagents| subagents.get("profiles"))
            .and_then(toml::Value::as_table),
        doc.get("profiles").and_then(toml::Value::as_table),
    ]
    .into_iter()
    .flatten()
    {
        if let Some((name, _)) = profiles.iter().find(|(_, profile)| {
            profile
                .as_table()
                .is_some_and(|profile| profile.contains_key("append-system-prompt-file"))
        }) {
            return Some(format!(
                "profile `{name}` key `append-system-prompt-file` was renamed to `append-system-prompt-files`; use an array of paths"
            ));
        }
    }

    let teams = agents
        .and_then(|agents| agents.get("teams"))
        .and_then(toml::Value::as_table)?;
    for (team_name, team) in teams {
        if team
            .as_table()
            .is_some_and(|team| team.contains_key("signals"))
        {
            return Some(format!(
                "team `{team_name}` key `signals` moved to each receiving role; use signals = [{{ signal = \"ci.failed\" }}] in its role block and remove the binding's `role` field"
            ));
        }
        let roles = team
            .as_table()
            .and_then(|team| team.get("roles"))
            .and_then(toml::Value::as_array)
            .into_iter()
            .flatten();
        for role in roles {
            let Some(role) = role.as_table() else {
                continue;
            };
            if role.contains_key("append-system-prompt-file") {
                let role_name = role
                    .get("role")
                    .and_then(toml::Value::as_str)
                    .unwrap_or("<unnamed>");
                return Some(format!(
                    "team `{team_name}` role `{role_name}` key `append-system-prompt-file` was renamed to `append-system-prompt-files`; use an array of paths"
                ));
            }
        }
    }
    None
}

#[derive(Clone, Debug, Default, Deserialize, Serialize, PartialEq, Eq)]
#[serde(transparent)]
pub struct CommandsConfig(pub BTreeMap<String, String>);
