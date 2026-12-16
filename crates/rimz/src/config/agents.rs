use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::time::Duration;

use serde::{Deserialize, Serialize};

use super::{AttentionConfig, WorktreeConfig};
use crate::agents::PermissionMode;
use crate::store::message::AutoCompact;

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

    pub(super) fn built_in_origin(kind: &str) -> PathBuf {
        PathBuf::from(format!("{BUILT_IN_ORIGIN}{kind}"))
    }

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

#[derive(Clone, Debug, Deserialize, Serialize, PartialEq, Eq)]
#[serde(default)]
pub struct AgentsConfig {
    pub placement: LaunchPlacement,
    pub isolation: Isolation,
    #[serde(default = "default_max_chain_length", rename = "max-chain-length")]
    pub max_chain_length: u8,
    #[serde(
        default = "default_max_workflow_depth",
        rename = "max-workflow-depth",
        deserialize_with = "workflow_depth"
    )]
    pub max_workflow_depth: u8,
    #[serde(rename = "startup-relaunches")]
    pub startup_relaunches: u8,
    #[serde(rename = "startup-relaunch-wait")]
    pub startup_relaunch_wait: String,
    #[serde(rename = "auto-approve-delay")]
    pub auto_approve_delay: String,
    #[serde(rename = "env-reminder")]
    pub env_reminder: bool,
    #[serde(rename = "runtime-env")]
    pub runtime_env: bool,
    #[serde(rename = "allow-routine-rimz")]
    pub allow_routine_rimz: bool,
    #[serde(rename = "rimz-mcp-server")]
    pub rimz_mcp_server: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub shell: Option<PathBuf>,
    pub worktree: WorktreeConfig,
    pub attention: AttentionConfig,
    pub hibernate: HibernateConfig,
    #[serde(default)]
    pub subagents: SubagentsConfig,
    #[serde(default, skip_deserializing)]
    pub profiles: ProfilesConfig,
    #[serde(default)]
    pub commands: CommandsConfig,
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
            auto_approve_delay: "5m".to_owned(),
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
    pub(super) fn parse_startup_relaunch_wait(
        value: &str,
    ) -> Result<Duration, StartupRelaunchWaitErr> {
        const CEILING: Duration = Duration::from_secs(24 * 60 * 60);
        parse_duration_under(value, CEILING, "24h").map_err(|reason| StartupRelaunchWaitErr {
            value: value.to_owned(),
            reason,
        })
    }

    pub fn startup_relaunch_wait(&self) -> Result<Duration, StartupRelaunchWaitErr> {
        if self.startup_relaunches == 0 {
            return Ok(Duration::ZERO);
        }
        Self::parse_startup_relaunch_wait(&self.startup_relaunch_wait)
    }

    pub(super) fn parse_auto_approve_delay(value: &str) -> Result<Duration, AutoApproveDelayErr> {
        const FLOOR: Duration = Duration::from_secs(3 * 60);
        let refuse = |reason: String| AutoApproveDelayErr {
            value: value.to_owned(),
            reason,
        };
        let duration = crate::utils::time::parse_compact_duration(value)
            .map_err(|err| refuse(err.to_string()))?;
        if duration < FLOOR {
            return Err(refuse("must be at least 3m".to_owned()));
        }
        Ok(duration)
    }

    pub fn auto_approve_delay(&self) -> Result<Duration, AutoApproveDelayErr> {
        Self::parse_auto_approve_delay(&self.auto_approve_delay)
    }
}

fn parse_duration_under(
    value: &str,
    ceiling: Duration,
    ceiling_label: &str,
) -> Result<Duration, String> {
    use crate::utils::time::{DurationUnit, parse_duration_units};

    let duration = parse_duration_units(
        value,
        &[
            DurationUnit::Second,
            DurationUnit::Minute,
            DurationUnit::Hour,
            DurationUnit::Day,
        ],
    )
    .map_err(|err| err.to_string())?;
    if duration > ceiling {
        return Err(format!("longer than {ceiling_label}"));
    }
    Ok(duration)
}

#[derive(Debug, thiserror::Error)]
#[error(
    "invalid agents.startup-relaunch-wait `{value}`: {reason}; use a whole number with s, m, h or d from 0s through 24h, e.g. `rimz config set agents.startup-relaunch-wait 3s`"
)]
pub struct StartupRelaunchWaitErr {
    value: String,
    reason: String,
}

#[derive(Debug, thiserror::Error)]
#[error(
    "invalid agents.auto-approve-delay `{value}`: {reason}; use a whole number with s, m, h or d of at least 3m, e.g. `rimz config set agents.auto-approve-delay 5m`"
)]
pub struct AutoApproveDelayErr {
    value: String,
    reason: String,
}

#[derive(Debug, thiserror::Error)]
pub enum AutoApproveDelayLoadErr {
    #[error(transparent)]
    UnreadableCore(#[from] Box<super::ConfigErr>),
    #[error(transparent)]
    Invalid(#[from] AutoApproveDelayErr),
}

const fn default_max_chain_length() -> u8 {
    3
}

const fn default_max_workflow_depth() -> u8 {
    3
}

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

    pub(super) fn parse_unload_after(
        value: &str,
    ) -> Result<Option<Duration>, HibernateScheduleErr> {
        if value.trim() == "off" {
            return Ok(None);
        }
        parse_duration_under(value, UNLOAD_CEILING, "30d")
            .map(Some)
            .map_err(|reason| HibernateScheduleErr {
                key: "unload_after",
                value: value.into(),
                reason,
            })
    }

    pub(crate) fn unload_after(&self) -> Result<Option<Duration>, HibernateScheduleErr> {
        Self::parse_unload_after(&self.unload_after)
    }

    pub(super) fn parse_swap_duration(
        key: &'static str,
        value: &str,
    ) -> Result<Duration, HibernateScheduleErr> {
        parse_duration_under(value, SWAP_CEILING, "24h").map_err(|reason| HibernateScheduleErr {
            key,
            value: value.into(),
            reason,
        })
    }

    pub fn swap_schedule(&self) -> Result<Schedule, HibernateScheduleErr> {
        let after = Self::parse_swap_duration("after", &self.after)?;
        let deep_after = Self::parse_swap_duration("deep_after", &self.deep_after)?;
        if deep_after < after {
            return Err(HibernateScheduleErr {
                key: "deep_after",
                value: self.deep_after.clone(),
                reason: "must be at least agents.hibernate.after".into(),
            });
        }
        Ok(Schedule { after, deep_after })
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Schedule {
    pub(crate) after: Duration,
    deep_after: Duration,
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

#[derive(Clone, Debug, Deserialize, Serialize, PartialEq, Eq)]
#[serde(default)]
pub struct SubagentsConfig {
    pub timeout: String,
    pub warn: Vec<String>,
    pub grace: String,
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
    pub(super) const DEFAULT_LINGER: Duration = Duration::from_secs(10 * 60);

    pub fn linger(&self) -> Result<Duration, SubagentLingerErr> {
        Self::parse_linger(&self.linger)
    }

    pub fn linger_or_default(&self) -> Duration {
        self.linger().unwrap_or(Self::DEFAULT_LINGER)
    }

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

#[derive(Debug, thiserror::Error)]
#[error(
    "invalid agents.subagents.linger `{value}`: {reason}; use a duration of at least 1m, such as 10m"
)]
pub struct SubagentLingerErr {
    value: String,
    reason: String,
}

#[derive(Clone, Debug, Default, Deserialize, Serialize, PartialEq, Eq)]
#[serde(default)]
pub struct SubagentProfilesConfig {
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
            stages: Vec::new(),
            consensus: Vec::new(),
            append_system_prompt_files: Vec::new(),
        },
    )]))
}

#[derive(Clone, Copy, Debug, Default, Deserialize, Serialize, PartialEq, Eq)]
#[serde(rename_all = "lowercase")]
pub enum LaunchPlacement {
    #[default]
    Auto,
    Pane,
    Tab,
}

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
    pub fn nameable(&self) -> impl Iterator<Item = (&String, &Profile)> {
        self.0
            .iter()
            .filter(|(name, _)| matches!(split_profile_key(name), ProfileKey::Machine(_)))
    }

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

    pub(crate) fn key<'a>(&self, word: &'a str) -> &'a str {
        if self.0.contains_key(word) || self.1.contains_key(word) {
            return word;
        }
        crate::agents::find_runtime(word)
            .filter(|runtime| runtime.variant.is_none())
            .map_or(word, |runtime| runtime.kind())
    }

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

    pub(crate) fn failed_base(&self, kind: &str) -> Option<&super::definitions::DefinitionErr> {
        self.2.get(kind)
    }

    pub(in crate::config) fn set_failed_bases(
        &mut self,
        failed: BTreeMap<String, super::definitions::DefinitionErr>,
    ) {
        self.2 = failed;
    }

    pub(crate) fn built_in_base(&self, kind: &str) -> Option<&Profile> {
        self.3.get(kind)
    }

    pub(in crate::config) fn set_built_in_bases(&mut self, bases: BTreeMap<String, Profile>) {
        self.3 = bases;
    }

    pub fn keep_warm(&self, name: Option<&str>, fallback: super::KeepWarm) -> super::KeepWarm {
        let Some(mut profile) = name.and_then(|name| self.0.get(name)) else {
            return fallback;
        };
        for _ in 0..self.0.len() {
            if let Some(max) = profile
                .keep_warm
                .as_ref()
                .and_then(|policy| policy.fields().max)
            {
                return max;
            }
            let Some(parent) = self.0.get(&profile.agent) else {
                break;
            };
            profile = parent;
        }
        fallback
    }
}

pub(in crate::config) fn is_safe_name(name: &str) -> bool {
    !name.is_empty()
        && name
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'_' | b'-'))
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum ProfileKey<'a> {
    Repo(&'a str),
    Workflow { workflow: &'a str, name: &'a str },
    Machine(&'a str),
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum ProfileReferrer<'a> {
    Repo,
    RepoWorkflow(&'a str),
    MachineWorkflow(&'a str),
    Machine,
}

impl<'a> ProfileReferrer<'a> {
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

    pub(crate) fn for_workflow(workflow: &'a str, is_repo_workflow: impl Fn(&str) -> bool) -> Self {
        if is_repo_workflow(workflow) {
            Self::RepoWorkflow(workflow)
        } else {
            Self::MachineWorkflow(workflow)
        }
    }

    pub(super) fn for_definition(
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

pub(crate) fn repo_profile_key(bare: &str) -> String {
    format!("~{bare}")
}

pub(super) fn split_repo_profile(name: &str) -> Option<&str> {
    let bare = name.strip_prefix('~')?;
    (is_safe_name(bare) || is_safe_seat_name(bare)).then_some(bare)
}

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

pub fn split_embedded_profile(name: &str) -> Option<(&str, &str)> {
    let (workflow, bare) = name.split_once('~')?;
    (is_safe_name(workflow) && is_safe_name(bare)).then_some((workflow, bare))
}

pub fn display_profile_name(name: &str) -> &str {
    match split_profile_key(name) {
        ProfileKey::Repo(bare) | ProfileKey::Workflow { name: bare, .. } => bare,
        ProfileKey::Machine(name) => name,
    }
}

pub fn public_profile_name(name: &str) -> &str {
    split_repo_profile(name).unwrap_or(name)
}

fn is_safe_seat_name(name: &str) -> bool {
    name.split_once('.')
        .is_some_and(|(team, role)| is_safe_name(team) && is_safe_name(role))
}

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

pub(crate) fn profile_key_claimed(
    key: &str,
    profiles: &ProfilesConfig,
    subagent_profiles: &ProfilesConfig,
    has_failed: impl Fn(&str) -> bool,
) -> bool {
    profiles.0.contains_key(key) || subagent_profiles.0.contains_key(key) || has_failed(key)
}

pub(crate) fn qualify_profile_spec<'a>(
    referrer: ProfileReferrer<'_>,
    scope: super::effective::ProfileScope,
    raw: &'a str,
    launch: &super::effective::LaunchAgents,
    commands: &CommandsConfig,
) -> std::borrow::Cow<'a, str> {
    let primary = launch.profiles_for(scope);
    let claims = |key: &str| {
        if let Some(bare) = split_repo_profile(key)
            && let Some((team, _)) = bare.split_once('.')
        {
            return launch.profiles.0.contains_key(key)
                || launch.profiles.failed(key).is_some()
                || launch.repo_claims_team(team);
        }
        profile_key_claimed(key, &launch.profiles, &launch.subagent_profiles, |name| {
            launch.has_profile_failure(name)
        })
    };
    qualify_profile_spec_with_tables(referrer, primary, commands, claims, raw)
}

pub(in crate::config) fn qualify_profile_spec_with_tables<'a>(
    referrer: ProfileReferrer<'_>,
    primary: &ProfilesConfig,
    commands: &CommandsConfig,
    claims: impl Fn(&str) -> bool,
    raw: &'a str,
) -> std::borrow::Cow<'a, str> {
    if matches!(referrer, ProfileReferrer::Machine) || raw.trim().is_empty() {
        return std::borrow::Cow::Borrowed(raw);
    }
    let Ok(structure) = crate::harness::spec::parse_layout_structure(raw) else {
        return std::borrow::Cow::Borrowed(raw);
    };
    let raw_start = raw.as_ptr() as usize;
    let mut out = String::new();
    let mut cursor = 0;
    for cell in structure.cells() {
        let std::borrow::Cow::Owned(qualified) =
            crate::harness::spec::qualify_cell(referrer, cell, primary, commands, &claims)
        else {
            continue;
        };
        let cell_start = cell.as_ptr() as usize - raw_start;
        if out.is_empty() {
            out.reserve(raw.len() + 8);
        }
        out.push_str(&raw[cursor..cell_start]);
        out.push_str(&qualified);
        cursor = cell_start + cell.len();
    }
    if out.is_empty() {
        std::borrow::Cow::Borrowed(raw)
    } else {
        out.push_str(&raw[cursor..]);
        std::borrow::Cow::Owned(out)
    }
}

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
    profile_key_claimed(&key, profiles, subagent_profiles, has_failed)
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

    pub const ENV: &str = "RIMZ_ISOLATION";

    pub const SCOPED_HOST_PATHS_ENV: &str = "RIMZ_SANDBOX_HOST_PATHS";

    pub const HOST_MNT_NS_ENV: &str = "RIMZ_HOST_MNT_NS";

    pub fn ambient(env: &BTreeMap<String, String>) -> Option<Isolation> {
        if env.contains_key(Self::SCOPED_HOST_PATHS_ENV) {
            return Some(Self::Scoped);
        }
        env.get(Self::ENV)?.parse().ok()
    }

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

    pub(super) fn in_mount_view_with(
        env: &BTreeMap<String, String>,
        current_ns: Option<&str>,
    ) -> bool {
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

    pub fn in_mount_view(env: &BTreeMap<String, String>) -> bool {
        if !env.contains_key(Self::SCOPED_HOST_PATHS_ENV) {
            return false;
        }
        let current = Self::current_mount_namespace();
        Self::in_mount_view_with(env, current.as_deref())
    }

    pub fn process_in_mount_view() -> bool {
        if crate::utils::env::process::var_os(Self::SCOPED_HOST_PATHS_ENV).is_none() {
            return false;
        }
        let mut env = BTreeMap::from([(Self::SCOPED_HOST_PATHS_ENV.to_owned(), String::new())]);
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

#[derive(Clone, Debug, Default, Deserialize, Serialize, PartialEq, Eq)]
pub struct Profile {
    pub agent: String,
    #[serde(skip)]
    pub variant: Option<&'static crate::agents::Variant>,
    #[serde(skip)]
    pub definition: Option<super::definitions::DefinitionSource>,
    #[serde(skip)]
    pub kind_defaults: bool,
    #[serde(skip)]
    pub kind_base: bool,
    #[serde(skip)]
    pub built_in_base: bool,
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
    #[serde(skip)]
    pub seat_consensus_skill: bool,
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
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub subagents: Option<Vec<String>>,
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
    #[serde(skip)]
    pub inherit_model: bool,
    #[serde(default)]
    pub effort: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub fast: Option<crate::agents::Toggle>,
    #[serde(default, rename = "code-mode", skip_serializing_if = "Option::is_none")]
    pub code_mode: Option<crate::agents::Toggle>,
    #[serde(default)]
    pub budget: Option<String>,
    #[serde(skip)]
    pub timeout: Option<std::time::Duration>,
    #[serde(default, rename = "keep-warm", skip_serializing_if = "Option::is_none")]
    pub keep_warm: Option<super::KeepWarmPolicy>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub headroom: Option<String>,
    #[serde(
        default,
        rename = "idle-compact",
        skip_serializing_if = "Option::is_none"
    )]
    pub idle_compact: Option<super::IdleCompact>,
    #[serde(
        default,
        rename = "smart-compact",
        skip_serializing_if = "Option::is_none"
    )]
    pub smart_compact: Option<FlipCompact>,
    #[serde(
        default,
        rename = "auto-compact",
        skip_serializing_if = "Option::is_none"
    )]
    pub auto_compact: Option<String>,
    #[serde(skip)]
    pub auto_compact_default: Option<u64>,
    #[serde(
        default,
        rename = "system-prompt-file",
        skip_serializing_if = "Option::is_none"
    )]
    pub system_prompt_file: Option<PromptSource>,
    #[serde(
        default,
        rename = "append-system-prompt-files",
        skip_serializing_if = "Vec::is_empty"
    )]
    pub append_system_prompt_files: Vec<PromptSource>,
    #[serde(skip)]
    pub env: BTreeMap<String, String>,
}

#[derive(Clone, Debug, Default, Deserialize, Serialize, PartialEq, Eq)]
#[serde(transparent)]
pub struct TeamsConfig(pub BTreeMap<String, Team>);

impl TeamsConfig {
    pub fn role_spec<'a>(&self, name: &'a str) -> Option<(&'a str, &'a str)> {
        name.split_once('.')
            .filter(|(team, _)| self.0.contains_key(*team))
    }
}

#[derive(Clone, Debug, Default, Deserialize, Serialize, PartialEq, Eq)]
pub struct Team {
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
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub stages: Vec<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub consensus: Vec<String>,
    #[serde(
        default,
        rename = "append-system-prompt-files",
        skip_serializing_if = "Vec::is_empty"
    )]
    pub append_system_prompt_files: Vec<PromptSource>,
}

pub(super) fn deserialize_optional_nonempty<'de, D: serde::Deserializer<'de>>(
    deserializer: D,
) -> Result<Option<String>, D::Error> {
    Ok(Option::<String>::deserialize(deserializer)?.filter(|value| !value.trim().is_empty()))
}

pub const DONE_STAGE: &str = "Done";

impl Team {
    pub(crate) fn is_repo(&self) -> bool {
        self.roles
            .iter()
            .any(|binding| split_repo_profile(&binding.profile).is_some())
    }

    pub fn keep_warm(&self, role: Option<&str>) -> Option<super::KeepWarmFields> {
        self.keep_warm_with_default(role, super::KeepWarm::Off)
    }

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

    pub fn pipeline_stages(&self) -> Vec<String> {
        if self.stages.is_empty() {
            self.owned_stages().map(str::to_owned).collect()
        } else {
            self.stages.clone()
        }
    }

    pub fn staged(&self) -> bool {
        !self.stages.is_empty() || self.owned_stages().next().is_some()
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
        if raw.trim().eq_ignore_ascii_case("off") {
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
    pub profile: String,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub signals: Vec<TeamSignalBinding>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub owns: Vec<String>,
    #[serde(default)]
    pub mode: Option<PermissionMode>,
    #[serde(default)]
    pub model: Option<String>,
    #[serde(default)]
    pub effort: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub fast: Option<crate::agents::Toggle>,
    #[serde(default)]
    pub budget: Option<String>,
    #[serde(
        default,
        rename = "auto-compact",
        skip_serializing_if = "Option::is_none"
    )]
    pub auto_compact: Option<String>,
    #[serde(
        default,
        rename = "flip-compact",
        skip_serializing_if = "Option::is_none"
    )]
    pub flip_compact: Option<FlipCompact>,
    #[serde(
        default,
        rename = "idle-compact",
        skip_serializing_if = "Option::is_none"
    )]
    pub idle_compact: Option<super::IdleCompact>,
    #[serde(
        default,
        rename = "smart-compact",
        skip_serializing_if = "Option::is_none"
    )]
    pub smart_compact: Option<FlipCompact>,
    #[serde(default, rename = "keep-warm", skip_serializing_if = "Option::is_none")]
    pub keep_warm: Option<super::KeepWarmPolicy>,
}

pub(super) fn retired_agents_key(doc: &toml::Table) -> Option<String> {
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

#[derive(Clone, Debug, Default, Deserialize, Serialize, PartialEq, Eq)]
#[serde(transparent)]
pub struct CommandsConfig(pub BTreeMap<String, String>);
