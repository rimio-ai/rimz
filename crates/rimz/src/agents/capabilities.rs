use super::session::PaneSessionDemand;
use super::*;
use crate::ids::AgentSessionId;
use std::collections::BTreeMap;

#[derive(Debug, thiserror::Error)]
#[error("{0}")]
pub struct LaunchBlocker(pub(crate) String);

pub const SESSION_STEP_REFUSED: i32 = 78;

pub struct SessionStepRequest<'a> {
    pub session: Option<&'a AgentSessionId>,
    pub model: &'a str,
    pub effort: Option<&'a str>,
    pub provider_argv: &'a [String],
    pub cwd: &'a Path,
    pub env: &'a BTreeMap<String, String>,
}

#[derive(Debug)]
pub struct SessionStepOutput {
    pub argv: Vec<String>,
    pub notices: Vec<String>,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct LaunchFrontend {
    pub subcommand: Option<&'static str>,
    pub extension_auto_approve: bool,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct UnappliedMark {
    mark: Mark,
    reason: String,
}

#[derive(Clone, Debug, PartialEq, Eq)]
enum Mark {
    Entry {
        entry: crate::config::McpName,
        key: &'static str,
    },
    UpFront(crate::mcp::catalog::Capability),
}

impl UnappliedMark {
    pub fn capability(&self) -> Option<crate::mcp::catalog::Capability> {
        match &self.mark {
            Mark::Entry { entry, .. } => entry.capability(),
            Mark::UpFront(capability) => Some(*capability),
        }
    }

    pub fn user_server(&self) -> Option<&str> {
        match &self.mark {
            Mark::Entry { entry, .. } => entry.user_server(),
            Mark::UpFront(_) => None,
        }
    }

    pub fn server_mode(&self) -> Option<crate::mcp::catalog::LoadMode> {
        match &self.mark {
            Mark::Entry { entry, .. } if entry.name() == crate::mcp::catalog::SERVER_NAME => {
                entry.mode()
            }
            _ => None,
        }
    }
}

impl std::fmt::Display for UnappliedMark {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match &self.mark {
            Mark::Entry { entry, key } => write!(f, "the {key} entry `{entry}`")?,
            Mark::UpFront(capability) => match capability {
                crate::mcp::catalog::Capability::Blackboard => write!(
                    f,
                    "the `always` load a staged team's role seat gives `{}`",
                    capability.name()
                )?,
                crate::mcp::catalog::Capability::Submit => write!(
                    f,
                    "the `always` load a launch with an answer schema gives `{}`",
                    capability.name()
                )?,
                _ => write!(f, "the `always` load RimZ gives `{}`", capability.name())?,
            },
        }
        write!(f, " is not applied: {}", self.reason)
    }
}

pub struct McpLaunch<'a> {
    pub server: Option<McpServer>,
    pub mcps: Option<&'a [crate::config::McpName]>,
    pub granted: bool,
    pub login_env: &'a BTreeMap<String, String>,
    pub rendered_tools: Option<&'a [String]>,
    pub code_mode: Option<bool>,
    pub served: &'a [crate::mcp::launch_env::Served],
    pub always: &'a [crate::mcp::catalog::Capability],
}

impl McpLaunch<'_> {
    pub(super) fn capability_mark_args(&self) -> Vec<String> {
        self.mcps
            .unwrap_or_default()
            .iter()
            .filter_map(|entry| Some((entry.capability()?, entry.mode()?)))
            .chain(
                self.always
                    .iter()
                    .copied()
                    .map(|capability| (capability, crate::mcp::catalog::LoadMode::Always)),
            )
            .flat_map(|(capability, mode)| {
                [format!("--{}", mode.name()), capability.name().to_owned()]
            })
            .collect()
    }

    fn key(&self, entry: &crate::config::McpName) -> &'static str {
        let from_grant =
            entry.capability().is_some() || entry.name() == crate::mcp::catalog::SERVER_NAME;
        if self.granted && from_grant {
            "capabilities"
        } else {
            "mcps"
        }
    }

    pub(super) fn unapplied(
        &self,
        entry: &crate::config::McpName,
        reason: impl Into<String>,
    ) -> UnappliedMark {
        UnappliedMark {
            mark: Mark::Entry {
                entry: entry.clone(),
                key: self.key(entry),
            },
            reason: reason.into(),
        }
    }

    pub(super) fn unapplied_marks(
        &self,
        user_server_reason: &str,
        served_reason: Option<&str>,
    ) -> Vec<UnappliedMark> {
        self.mcps
            .unwrap_or_default()
            .iter()
            .filter(|entry| entry.mode().is_some())
            .filter_map(|entry| {
                let reason = if entry.user_server().is_some() {
                    user_server_reason
                } else if self.server.is_none() {
                    "RimZ's MCP server is off for this launch"
                } else {
                    served_reason?
                };
                Some(self.unapplied(entry, reason))
            })
            .chain(served_reason.into_iter().flat_map(|reason| {
                self.always
                    .iter()
                    .copied()
                    .map(move |capability| UnappliedMark {
                        mark: Mark::UpFront(capability),
                        reason: reason.to_owned(),
                    })
            }))
            .collect()
    }
}

pub struct McpServer {
    pub command: PathBuf,
    pub args: Vec<String>,
    pub grant: bool,
    pub env_names: std::collections::BTreeSet<String>,
}

pub struct LaunchArgsRequest<'a> {
    pub disable_native_lsp: bool,
    pub disable_native_subagents: bool,
    pub disable_native_ask: bool,
    pub disable_native_sandbox: bool,
    pub login_env: &'a BTreeMap<String, String>,
    pub cwd: &'a Path,
    pub main_root: Option<&'a Path>,
    pub permission_roots: Option<&'a [PathBuf]>,
    pub added_dirs: &'a [String],
    pub isolation: crate::config::Isolation,
}

#[cfg(test)]
impl<'a> LaunchArgsRequest<'a> {
    pub(crate) fn empty(cwd: &'a Path, login_env: &'a BTreeMap<String, String>) -> Self {
        Self {
            disable_native_lsp: false,
            disable_native_subagents: false,
            disable_native_ask: false,
            disable_native_sandbox: false,
            login_env,
            cwd,
            main_root: None,
            permission_roots: None,
            added_dirs: &[],
            isolation: crate::config::Isolation::Host,
        }
    }
}

pub struct LaunchSettingsRequest<'a> {
    pub login_env: &'a BTreeMap<String, String>,
    pub allowed_skills: &'a [crate::config::SkillName],
    pub allowed_tools: &'a [crate::config::ToolRule],
    pub routine_rimz_dirs: Option<&'a [PathBuf; 2]>,
    pub skill_home: Option<&'a Path>,
    pub skill_chain: Option<&'a super::skills::SkillChain>,
    pub notes_dirs: &'a [&'a Path],
    pub added_dirs: &'a [String],
    pub permission_roots: Option<&'a [PathBuf; 3]>,
    pub isolation: crate::config::Isolation,
    pub disable_native_idle_compaction: bool,
    pub enable_native_auto_continue: bool,
    pub fast: Option<bool>,
}

#[cfg(test)]
impl<'a> LaunchSettingsRequest<'a> {
    pub(crate) fn empty(login_env: &'a BTreeMap<String, String>) -> Self {
        Self {
            login_env,
            allowed_skills: &[],
            allowed_tools: &[],
            routine_rimz_dirs: None,
            skill_home: None,
            skill_chain: None,
            notes_dirs: &[],
            added_dirs: &[],
            permission_roots: None,
            isolation: crate::config::Isolation::Host,
            disable_native_idle_compaction: false,
            enable_native_auto_continue: false,
            fast: None,
        }
    }
}

pub struct LaunchEnvEdit<'a> {
    pub disable_native_subagents: bool,
    pub system_prompt_file: Option<&'a Path>,
    pub code_mode: Option<bool>,
    pub release_code_mode: bool,
    pub mcp: Option<&'a McpLaunch<'a>>,
}

#[derive(Debug, thiserror::Error)]
#[error("{0}")]
pub struct SessionStepRefusal(pub(crate) String);

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum AddedDirs {
    Unsupported,
    FileAccess { unloaded: &'static str },
    Workspace,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum SystemTextChannel {
    TextFlag { flags: Vec<String> },
    ConfigKey { flags: Vec<String>, key: String },
    ExtensionEnv,
    AgentFile,
}

#[doc(hidden)]
pub trait CoreCapability: Send + Sync {
    fn spec(&self) -> &'static AgentSpec;

    #[cfg(test)]
    fn conformance(&self) -> AdapterConformance {
        AdapterConformance::default()
    }
}

#[doc(hidden)]
pub trait HookCapability: CoreCapability {
    fn hook_inherits_env(&self) -> bool {
        true
    }

    fn recognizes_hook_payload(&self, _payload: &Value) -> bool {
        false
    }

    fn hook_env_keys(&self) -> &'static [&'static str] {
        &[]
    }

    fn reads_hook_reply(&self, _payload: &Value) -> bool {
        true
    }

    fn waits_for_hook_reply(&self, _event_name: &str) -> bool {
        false
    }

    fn payload_hook_reply(&self, _event_name: &str, _payload: &Value) -> HookReply {
        HookReply::Silent
    }

    fn queued_hook_payload(&self, _event_name: &str, _payload: &Value) -> Option<Value> {
        None
    }

    fn sampled_hook_class(&self, _event_name: &str, _payload: &Value) -> Option<String> {
        None
    }

    fn attach_prompt_context(&self, _decoded: &mut HookOutput, _text: &str) -> bool {
        false
    }

    fn may_start_side_conversation(&self, _event_name: &str, _payload: &Value) -> bool {
        false
    }

    fn hook_ingress(&self, pid: Option<u32>) -> HookIngressDecision {
        HookIngressDecision::Accept(HookIngressAcceptance::agent(pid))
    }

    fn decode_hook(
        &self,
        event_name: &str,
        _payload: &Value,
        _login_env: &BTreeMap<String, String>,
    ) -> Result<HookOutput> {
        Ok(HookOutput::new(ClassifiedHook {
            class: AgentHookClass::Unknown,
            ask_kind: None,
            event_name: event_name.to_owned(),
        }))
    }

    fn derive_subagent_observations(
        &self,
        _input: SubagentSpawnInput<'_>,
    ) -> Vec<AgentLifecycleObservation> {
        Vec::new()
    }

    fn correlate_subagent(
        &self,
        _input: SubagentCorrelationInput<'_>,
    ) -> Option<SubagentCorrelation> {
        None
    }

    fn spawned_subagents(&self, _input: SubagentSpawnInput<'_>) -> Vec<SpawnedSubagent> {
        Vec::new()
    }

    fn tool_call_resolved(
        &self,
        _payload: &Value,
        _native_key: &str,
        _login_env: &BTreeMap<String, String>,
    ) -> bool {
        false
    }

    fn answer_actions(&self) -> AnswerActions {
        AnswerActions::UNSUPPORTED
    }
}

#[doc(hidden)]
pub trait InstallationCapability: CoreCapability {
    fn untracked_mode_fix(&self, _command_line: &str) -> Option<String> {
        None
    }

    fn hook_trust_choice(&self) -> Option<&'static str> {
        None
    }

    fn hook_trust_fix(&self) -> String {
        format!(
            "run /hooks inside {} and trust the RimZ hooks",
            self.spec().kind
        )
    }

    fn hooks_disabled(
        &self,
        _cwd: &Path,
        _login_env: &BTreeMap<String, String>,
    ) -> Option<super::SettingsConflict> {
        None
    }

    fn adopt_shared_file(
        &self,
        _name: &str,
        _existing: &Path,
        _target: &Path,
    ) -> Result<Option<String>> {
        Ok(None)
    }

    fn folder_trust(
        &self,
        _cwd: &Path,
        _repo_root: Option<&Path>,
        _login_env: &BTreeMap<String, String>,
    ) -> Option<super::FolderTrust> {
        None
    }

    fn folder_trust_covers_children(&self) -> bool {
        true
    }

    fn wiring_input_paths(&self, login_env: &BTreeMap<String, String>) -> Vec<PathBuf> {
        self.managed_integration()
            .map_or_else(Vec::new, |integration| {
                integration.wiring_input_paths(self.spec(), login_env)
            })
    }

    fn managed_integration(&self) -> Option<&'static dyn ManagedIntegration> {
        None
    }

    fn install_hooks(
        &self,
        login_env: &BTreeMap<String, String>,
        options: super::HookInstallOptions,
    ) -> Result<HookInstallReport> {
        if let Some(integration) = self.managed_integration() {
            return integration.install(login_env, options);
        }
        Err(AgentErr::Install {
            agent: self.spec().kind,
            reason: self
                .spec()
                .hook_install_failure_detail()
                .unwrap_or("install not implemented for this adapter")
                .to_owned(),
        })
    }

    fn preview_hook_install(
        &self,
        login_env: &BTreeMap<String, String>,
        options: super::HookInstallOptions,
    ) -> Result<HookInstallPreview> {
        if let Some(integration) = self.managed_integration() {
            return integration.preview(login_env, options);
        }
        Err(AgentErr::Install {
            agent: self.spec().kind,
            reason: self
                .spec()
                .hook_install_failure_detail()
                .unwrap_or("install preview not implemented for this adapter")
                .to_owned(),
        })
    }

    fn uninstall_hooks(&self, login_env: &BTreeMap<String, String>) -> Result<HookUninstallReport> {
        if let Some(integration) = self.managed_integration() {
            return integration.uninstall(login_env);
        }
        Err(AgentErr::Install {
            agent: self.spec().kind,
            reason: self
                .spec()
                .hook_install_failure_detail()
                .unwrap_or("uninstall not implemented for this adapter")
                .to_owned(),
        })
    }

    fn managed_hook_artifacts_present(&self, login_env: &BTreeMap<String, String>) -> bool {
        self.managed_integration().map_or_else(
            || self.hooks_installed(login_env),
            |integration| integration.managed_artifacts_present(login_env),
        )
    }

    fn wrapped_status_line_command(&self, login_env: &BTreeMap<String, String>) -> Option<String> {
        self.managed_integration()
            .and_then(|integration| integration.wrapped_status_line_command(login_env))
    }

    fn hooks_installed(&self, login_env: &BTreeMap<String, String>) -> bool {
        self.managed_integration()
            .is_some_and(|integration| integration.installed(login_env))
    }

    fn untrusted_installed_hooks(&self, login_env: &BTreeMap<String, String>) -> Vec<String> {
        self.managed_integration()
            .map_or_else(Vec::new, |integration| {
                integration.untrusted_installed_hooks(login_env)
            })
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ManualSkill {
    Unsupported,
    Frontmatter,
    OpenAiPolicy,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ProjectSkills {
    Native,
    Own {
        folder: &'static str,
        main_checkout: bool,
        user_first: bool,
    },
    Unread,
}

#[derive(Clone, Copy, Debug)]
pub enum SharedHomeKind {
    File,
    Dir,
}

#[derive(Clone, Copy, Debug)]
pub struct SharedHomeEntry {
    pub name: &'static str,
    pub kind: SharedHomeKind,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct MountedLoginFile {
    pub name: &'static str,
    pub required: bool,
}

#[derive(Debug)]
pub struct RejectedLaunchArg {
    pub flag: &'static str,
    pub reason: &'static str,
}

#[doc(hidden)]
pub trait LaunchCapability: CoreCapability {
    fn take_frontend(&self, _extra_args: &mut Vec<String>) -> LaunchFrontend {
        LaunchFrontend::default()
    }

    fn session_step(
        &self,
        _request: &SessionStepRequest<'_>,
    ) -> Option<std::result::Result<SessionStepOutput, SessionStepRefusal>> {
        None
    }

    fn ask_unenforced(
        &self,
        _cwd: &Path,
        _login_env: &BTreeMap<String, String>,
    ) -> Option<super::SettingsConflict> {
        None
    }

    fn shared_home_entries(&self) -> &'static [SharedHomeEntry] {
        &[]
    }

    fn private_home_entries(&self) -> &'static [&'static str] {
        &[]
    }

    fn history_home_entries(&self) -> &'static [&'static str] {
        &[]
    }

    fn supports_shared_history(&self) -> bool {
        !self.history_home_entries().is_empty() || !self.mounted_login_files().is_empty()
    }

    fn named_login_unset_env_keys(&self) -> &'static [&'static str] {
        &[]
    }

    fn shared_database_home_env_key(&self) -> Option<&'static str> {
        None
    }

    fn shared_login_home_env_key(&self) -> Option<&'static str> {
        None
    }

    fn mounted_login_files(&self) -> &'static [MountedLoginFile] {
        &[]
    }

    fn mounts_login_files(&self, shared_history: bool) -> bool {
        shared_history && !self.mounted_login_files().is_empty()
    }

    fn mounted_login_binds(&self, account: &Path, target: &Path) -> Vec<(PathBuf, PathBuf)> {
        let regular =
            |path: &Path| std::fs::symlink_metadata(path).is_ok_and(|metadata| metadata.is_file());
        self.mounted_login_files()
            .iter()
            .filter_map(|file| {
                let source = account.join(file.name);
                let dest = target.join(file.name);
                (file.required || (regular(&source) && regular(&dest))).then_some((source, dest))
            })
            .collect()
    }

    fn rejected_extra_arg(&self, _extra_args: &[String]) -> Option<RejectedLaunchArg> {
        None
    }

    fn min_version(&self) -> Option<version::CliVersion> {
        None
    }

    fn version_upgrade_fix(&self) -> Option<&'static str> {
        None
    }

    fn launch_blocker(
        &self,
        _cwd: &Path,
        _env: &BTreeMap<String, String>,
        _argv: &[String],
    ) -> Option<LaunchBlocker> {
        None
    }

    fn is_model_alias(&self, name: &str) -> bool {
        self.spec()
            .launch
            .definitions
            .models
            .iter()
            .any(|entry| entry.name == name && entry.name != entry.id)
    }

    fn resolve_model_alias(
        &self,
        _request: ModelAliasRequest<'_>,
        _source: Option<&mut dyn ModelCatalogSource>,
    ) -> Option<ModelAliasResolution> {
        None
    }

    fn known_catalog_model(
        &self,
        paths: &crate::RuntimePaths,
        login: &crate::ids::LoginKey,
        id: &str,
    ) -> Option<bool> {
        self.cached_model_catalog(paths, login)
            .map(|cached| cached.entries.iter().any(|entry| entry.id == id))
    }

    fn cached_model_catalog(
        &self,
        _paths: &crate::RuntimePaths,
        _login: &crate::ids::LoginKey,
    ) -> Option<CachedModelCatalog> {
        None
    }

    fn config_home(&self, _env: &BTreeMap<String, String>) -> Option<PathBuf> {
        None
    }

    fn invalid_config_home(&self, _env: &BTreeMap<String, String>) -> Option<(String, String)> {
        None
    }

    fn model_config_path(&self, _env: &BTreeMap<String, String>) -> Option<PathBuf> {
        None
    }

    fn skills_home(&self, env: &BTreeMap<String, String>) -> Option<PathBuf> {
        env.get("HOME")
            .filter(|home| !home.is_empty())
            .map(|home| Path::new(home).join(".agents/skills"))
    }

    fn manual_skill(&self) -> ManualSkill {
        ManualSkill::Unsupported
    }

    fn project_skills(&self) -> ProjectSkills {
        ProjectSkills::Unread
    }

    fn config_home_env_keys(&self) -> &'static [&'static str] {
        &[]
    }

    fn supports_named_logins(&self) -> bool {
        true
    }

    fn mounted_home_target(&self, _env: &BTreeMap<String, String>) -> Option<PathBuf> {
        None
    }

    fn temp_dir_env_keys(&self) -> &'static [&'static str] {
        &[]
    }

    fn is_interactive_process(&self, _command: &str) -> bool {
        true
    }

    fn default_launch_model(&self, _login_env: &BTreeMap<String, String>) -> Option<String> {
        self.spec().default_model.map(ToOwned::to_owned)
    }

    fn inherit_model(&self, parent: &AgentState) -> std::result::Result<Option<String>, String> {
        if parent.current_model().is_none() {
            return Ok(None);
        }
        Err(format!(
            "`model: inherit` is not supported for {} parents; pass `model` at launch",
            self.spec().kind
        ))
    }

    fn configured_identity(
        &self,
        _login_env: &BTreeMap<String, String>,
    ) -> (Option<String>, Option<String>) {
        (None, None)
    }

    fn parse_version(&self, stdout: &str, stderr: &str) -> Option<String> {
        version::conventional_cli_version(stdout, stderr)
    }

    fn probe_version(&self) -> Option<String> {
        probe_descriptor_version(self.spec(), &|stdout, stderr| {
            self.parse_version(stdout, stderr)
        })
    }

    fn supports_resume(&self) -> bool {
        self.spec().launch.resume.is_some()
    }

    fn resumes_session(&self, _session_id: &str) -> bool {
        self.supports_resume()
    }

    fn resume_command(&self, _session_id: &str, _cwd: &Path) -> Option<Vec<String>> {
        self.spec().launch.resume_command(_session_id)
    }

    fn launch_command(&self, extra_args: &[String], prompt: Option<&str>) -> Option<Vec<String>> {
        self.spec().launch.launch_command(extra_args, prompt)
    }

    fn launch_env(&self) -> Vec<(&'static str, &'static str)> {
        Vec::new()
    }

    fn configure_launch_args(
        &self,
        _request: &LaunchArgsRequest<'_>,
        _extra_args: &mut Vec<String>,
    ) {
    }

    fn configure_launch_settings(
        &self,
        _request: &LaunchSettingsRequest<'_>,
        _paths: (&Path, &Path),
        _extra_args: &mut Vec<String>,
        _artifact: &mut Option<super::skills::LaunchSettingsArtifact>,
    ) -> std::result::Result<(), super::skills::LaunchSettingsErr> {
        Ok(())
    }

    fn takes_mcp_servers(&self) -> bool {
        false
    }

    fn rimz_server_switched_off<'a>(
        &self,
        _extra_args: &'a [String],
    ) -> Option<(&'a str, &'a str)> {
        None
    }

    fn serves_mcp_from_launch_env(&self) -> bool {
        false
    }

    fn mcp_server_name(&self) -> &'static str {
        crate::mcp::catalog::SERVER_NAME
    }

    fn launch_env_server_stale(&self, _login_env: &BTreeMap<String, String>) -> Option<String> {
        None
    }

    fn mcp_launch_env(
        &self,
        _served: Option<&[crate::mcp::launch_env::Served]>,
        _server_mark: Option<crate::mcp::catalog::LoadMode>,
        _code_mode: Option<bool>,
    ) -> Vec<(&'static str, Option<String>)> {
        Vec::new()
    }

    fn mcp_tool_load(&self, _env: &BTreeMap<String, String>, _tool: &str) -> Option<&'static str> {
        None
    }

    fn mcp_server_args(
        &self,
        _launch: &McpLaunch<'_>,
        _paths: (&Path, &Path),
        _extra_args: &mut Vec<String>,
        _artifact: &mut Option<super::skills::LaunchSettingsArtifact>,
    ) -> std::result::Result<(Vec<String>, Vec<UnappliedMark>), super::skills::LaunchSettingsErr>
    {
        Ok((Vec::new(), Vec::new()))
    }

    fn added_dirs(&self) -> AddedDirs {
        AddedDirs::Unsupported
    }

    fn native_auto_continue_grace(&self) -> Option<std::time::Duration> {
        None
    }

    fn has_native_sandbox(&self) -> bool {
        false
    }

    fn native_sandbox_overridden(&self, _argv: &[String]) -> bool {
        false
    }

    fn append_system_text_channel(&self) -> Option<SystemTextChannel> {
        None
    }

    fn system_prompt_arg_matchers(&self) -> Vec<PresetArgMatcher> {
        Vec::new()
    }

    fn changed_system_prompt_args(&self, _program: &Path) -> Vec<String> {
        Vec::new()
    }

    fn agent_file(
        &self,
        _input: &super::AgentFileInput<'_>,
    ) -> Option<std::result::Result<super::AgentFile, super::AgentFileRefusal>> {
        None
    }

    fn agent_file_maintenance(
        &self,
        _env: &BTreeMap<String, String>,
    ) -> Option<super::AgentFileMaintenance> {
        None
    }

    fn finalize_launch_env(
        &self,
        _login_env: &BTreeMap<String, String>,
        _env: &mut BTreeMap<String, String>,
        _unset: &mut std::collections::BTreeSet<String>,
        _edit: &LaunchEnvEdit<'_>,
    ) -> Vec<String> {
        Vec::new()
    }

    fn room_env(&self, _runtime: &crate::disk::paths::RuntimePaths) -> BTreeMap<String, String> {
        BTreeMap::new()
    }
}

pub struct ModelAliasRequest<'a> {
    pub alias: &'a str,
    pub effort: Option<&'a str>,
    pub login: &'a ProviderLogin,
    pub login_env: &'a BTreeMap<String, String>,
    pub paths: &'a crate::RuntimePaths,
}

#[derive(Clone, Debug, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct ModelCatalogEntry {
    pub id: String,
    pub hidden: bool,
    pub upgrade: Option<String>,
    #[serde(rename = "supportedReasoningEfforts")]
    pub efforts: Vec<String>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct CachedModelCatalog {
    pub entries: Vec<ModelCatalogEntry>,
    pub targets: BTreeMap<String, String>,
}

#[derive(Debug, thiserror::Error)]
pub enum ModelCatalogErr {
    #[error("{0}")]
    Unavailable(String),
}

pub trait ModelCatalogSource {
    fn fetch(
        &mut self,
        paths: &crate::RuntimePaths,
        login_env: &BTreeMap<String, String>,
    ) -> std::result::Result<Vec<ModelCatalogEntry>, ModelCatalogErr>;
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ModelAliasRung {
    FreshCatalog,
    CachedCatalog,
    Baked,
}

#[derive(Debug, PartialEq, Eq)]
pub struct ModelAliasMove {
    pub alias: String,
    pub from: String,
    pub to: String,
}

#[derive(Debug)]
pub struct ModelAliasResolution {
    pub id: String,
    pub rung: ModelAliasRung,
    pub warnings: Vec<String>,
    pub movement: Option<ModelAliasMove>,
    pub refresh_failure: Option<String>,
}

#[doc(hidden)]
pub trait SessionCapability: CoreCapability {
    fn locate_session(
        &self,
        _session_id: &crate::ids::AgentSessionId,
        _login_env: &BTreeMap<String, String>,
    ) -> session::LocalSessionLookup {
        session::LocalSessionLookup::Unsupported
    }

    fn daemon_session_evidence(
        &self,
        _login_env: &BTreeMap<String, String>,
    ) -> session::DaemonSessionEvidence {
        session::DaemonSessionEvidence::default()
    }

    fn turn_death_needs_pane_confirmation(&self, _error: &AgentTurnError) -> bool {
        false
    }

    fn refine_turn_death_from_frame(&self, _error: &mut AgentTurnError, _frame: &str) {}

    fn infer_turn_death_from_spent_window(
        &self,
        _error: &mut AgentTurnError,
        _capacity: Option<&ProviderCapacity>,
        _now: Timestamp,
    ) {
    }

    fn discover_local_sessions(
        &self,
        _workspaces: &[&Path],
        _login_env: &BTreeMap<String, String>,
    ) -> Vec<LocalSessionObservation> {
        Vec::new()
    }

    fn discover_pane_sessions(
        &self,
        _demand: &[PaneSessionDemand],
        _login_env: &BTreeMap<String, String>,
        _now: Timestamp,
    ) -> Option<Vec<LocalSessionObservation>> {
        None
    }

    fn local_conversation_present(
        &self,
        _session_id: &crate::ids::AgentSessionId,
        _cwd: &Path,
        _login_env: &BTreeMap<String, String>,
    ) -> Option<bool> {
        None
    }

    fn resumed_session_id_from_cmdline(
        &self,
        _cmdline: &str,
    ) -> Option<crate::ids::AgentSessionId> {
        None
    }

    fn is_untracked_frontend(&self, _cmdline: &str) -> bool {
        false
    }
}

#[doc(hidden)]
pub trait TranscriptCapability: CoreCapability {
    fn parse_transcript_messages(&self, _lines: &str) -> Vec<transcript::TranscriptMessage> {
        Vec::new()
    }

    fn read_transcript_messages(
        &self,
        path: &Path,
        _session_id: Option<&crate::ids::AgentSessionId>,
    ) -> std::io::Result<Vec<transcript::TranscriptMessage>> {
        std::fs::read_to_string(path).map(|lines| self.parse_transcript_messages(&lines))
    }

    fn stream_assistant_messages(&self, new_lines: &str) -> Vec<String> {
        self.parse_transcript_messages(new_lines)
            .into_iter()
            .filter(|message| message.role == transcript::TranscriptRole::Assistant)
            .map(|message| message.text)
            .collect()
    }

    fn transcript_position(
        &self,
        path: &Path,
        _session_id: Option<&crate::ids::AgentSessionId>,
    ) -> Option<transcript::TranscriptPosition> {
        std::fs::metadata(path)
            .ok()
            .map(|meta| transcript::TranscriptPosition::new(meta.len()))
    }

    fn read_assistant_transcript_page(
        &self,
        path: &Path,
        _session_id: Option<&crate::ids::AgentSessionId>,
        position: transcript::TranscriptPosition,
    ) -> Option<transcript::TranscriptPage> {
        let (bytes, next) = read_transcript_lines(path, position.get())?;
        let lines = String::from_utf8_lossy(&bytes);
        Some(transcript::TranscriptPage {
            next: transcript::TranscriptPosition::new(next),
            messages: self.stream_assistant_messages(&lines),
        })
    }

    fn session_turns(
        &self,
        path: &Path,
        messages: &[transcript::TranscriptMessage],
        entries: &[spending::CachedEntry],
        session_id: &str,
        session_open: bool,
        prices: &PriceBook,
    ) -> Vec<crate::agents::turns::TurnRecord> {
        let _ = (path, prices);
        crate::agents::turns::session_turns(messages, entries, session_id, session_open)
    }
}

#[doc(hidden)]
pub trait ContextCapability: CoreCapability {
    fn prompt_cache_ttl(
        &self,
        _sign_in: Option<super::context::SignIn>,
    ) -> Option<super::context::PromptCacheLifetime> {
        None
    }

    fn context_window_for_model(&self, _model: &str, _prices: &PriceBook) -> Option<u64> {
        None
    }

    fn native_compaction(
        &self,
        _configured: Option<u64>,
        _window: u64,
        _capacity: Option<u64>,
        _limits: Option<&super::context::ModelContextLimits>,
    ) -> Option<crate::agents::registry::NativeCompaction> {
        None
    }

    fn observe_context(&self, _source: &str, _payload: &Value) -> Option<ContextObservation> {
        None
    }

    fn context_cost(
        &self,
        _payload: &Value,
        _prices: &dyn Fn() -> std::sync::Arc<PriceBook>,
    ) -> Option<AgentCost> {
        None
    }

    fn observe_mod_report(&self, _payload: &Value) -> Option<ModReport> {
        None
    }

    fn subagent_cost_cursor(
        &self,
        _payload: &Value,
        _child_id: &str,
        _prior: Option<&SubagentUsageCursor>,
        _prices: &PriceBook,
        _book_fingerprint: Option<&str>,
    ) -> Option<SubagentUsageCursor> {
        None
    }

    fn context_refresh_spawn(
        &self,
        _trigger: RefreshTrigger<'_>,
        _ctx: &LifecycleRefreshCtx<'_>,
    ) -> Option<RefreshSpawn> {
        None
    }

    fn refresh_session_context(
        &self,
        _input: &SessionContextInput<'_>,
    ) -> Option<SessionContextRefresh> {
        None
    }

    fn merge_session_context(
        &self,
        _record: &mut crate::agents::context::record::AgentContextRecord,
        _observed: &AgentContext,
    ) -> bool {
        false
    }

    fn local_context_refresh(
        &self,
        _trigger: RefreshTrigger<'_>,
        _ctx: &LocalContextRefreshCtx<'_>,
    ) -> Option<LocalContextRefresh> {
        None
    }
}

#[doc(hidden)]
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum AccountProfileProbe {
    NotAttempted,
    Answered {
        plan: Option<String>,
        display_name: Option<String>,
    },
    Failed,
}

#[doc(hidden)]
pub trait AccountCapability: CoreCapability {
    fn probe_account_profile(
        &self,
        _login_env: &BTreeMap<String, String>,
        _account: &AgentAccount,
    ) -> AccountProfileProbe {
        AccountProfileProbe::NotAttempted
    }

    fn foreign_login(&self, _login_env: &BTreeMap<String, String>) -> Option<String> {
        None
    }

    fn reset_credit_redeemer(&self) -> Option<account::ResetCreditRedeemer> {
        None
    }

    fn probe_account(&self, _login_env: &BTreeMap<String, String>) -> account::AccountProbe {
        account::AccountProbe::LoggedOut
    }

    #[cfg(test)]
    fn probe_used_provider(
        &self,
        _login_env: &BTreeMap<String, String>,
    ) -> Option<(&'static str, Option<String>)> {
        None
    }

    fn account_inputs_stamp(&self, _login_env: &BTreeMap<String, String>) -> Option<u64> {
        None
    }

    fn probe_account_usage(&self, _login_env: &BTreeMap<String, String>) -> AccountUsageProbe {
        AccountUsageProbe::Unsupported
    }

    fn probe_account_usage_for(
        &self,
        login_env: &BTreeMap<String, String>,
        _sub_provider: Option<&str>,
    ) -> AccountUsageProbe {
        self.probe_account_usage(login_env)
    }

    fn has_quota_surface(&self, _sub_provider: &str) -> bool {
        false
    }

    fn reads_unmetered_usage(&self) -> bool {
        false
    }

    fn account_label(&self, _scope: &ProviderAccountScope) -> Option<String> {
        None
    }

    fn resolve_managed_launch(
        &self,
        _cwd: &Path,
        _env: &BTreeMap<String, String>,
        _model: Option<&str>,
        _argv: &[String],
    ) -> ManagedLaunchState {
        ManagedLaunchState::Unsupported
    }

    fn probe_realtime_account_usage(
        &self,
        _runtime: &crate::RuntimePaths,
        _login_env: &BTreeMap<String, String>,
    ) -> Option<(AccountUsageIdentity, AccountUsageSnapshot)> {
        None
    }

    fn remote_control_status(
        &self,
        _account: Option<&AgentAccount>,
        _login_env: &BTreeMap<String, String>,
    ) -> RemoteControlStatus {
        RemoteControlStatus::default()
    }
}

#[doc(hidden)]
pub type SpendPricingCheck = Box<dyn Fn(&spending::SpendCursor) -> bool>;

#[doc(hidden)]
pub trait SpendingCapability: CoreCapability {
    fn spending_session_id<'p>(&self, _path: &'p Path) -> Option<&'p str> {
        None
    }

    fn transcript_files(&self, login_env: &BTreeMap<String, String>) -> Vec<PathBuf> {
        let mut files = self
            .spending_sources(login_env)
            .into_iter()
            .flat_map(|source| source.complete_files())
            .collect::<Vec<_>>();
        files.sort();
        files.dedup();
        files
    }

    fn transcript_stat(&self, path: &Path) -> Option<TranscriptStat> {
        TranscriptStat::from_path(path)
    }

    fn spending_sources(
        &self,
        _login_env: &BTreeMap<String, String>,
    ) -> Vec<spending::SpendingSource> {
        Vec::new()
    }

    fn session_transcript(
        &self,
        session_id: &str,
        prior_path: Option<&Path>,
        login_env: &BTreeMap<String, String>,
    ) -> Option<PathBuf> {
        if let Some(path) = prior_path.filter(|path| path.is_file()) {
            return Some(path.to_path_buf());
        }
        let session_id = session_id.trim();
        if session_id.is_empty() {
            return None;
        }
        self.transcript_files(login_env).into_iter().find(|path| {
            path.file_name()
                .and_then(|name| name.to_str())
                .is_some_and(|name| name.contains(session_id))
        })
    }

    fn session_spend_transcripts(
        &self,
        session_id: &str,
        prior_path: Option<&Path>,
        login_env: &BTreeMap<String, String>,
    ) -> Vec<PathBuf> {
        self.session_transcript(session_id, prior_path, login_env)
            .into_iter()
            .collect()
    }

    fn spend_pricing_check(&self) -> Option<SpendPricingCheck> {
        None
    }

    fn parse_spend(
        &self,
        _path: &Path,
        _resume: Option<&spending::SpendCursor>,
        _prices: &PriceBook,
    ) -> spending::SpendParse {
        spending::SpendParse::default()
    }
}

#[doc(hidden)]
pub trait RuntimeControlCapability: CoreCapability {
    fn runtime_control_readiness(
        &self,
        _enabled: bool,
        _login_env: &BTreeMap<String, String>,
        _project_root: Option<&Path>,
    ) -> runtime_control::RuntimeControlReadiness {
        runtime_control::RuntimeControlReadiness::Disabled
    }

    fn ensure_runtime_control(&self, _enabled: bool, _login_env: &BTreeMap<String, String>) {}

    fn prepare_runtime_control(&self, _enabled: bool, _login_env: &BTreeMap<String, String>) {}

    fn runtime_control_liveness(
        &self,
        _project_root: &std::path::Path,
        _login_env: &BTreeMap<String, String>,
    ) -> runtime_control::RuntimeControlLiveness {
        runtime_control::RuntimeControlLiveness::Unknown
    }

    fn reconcile_runtime_control(
        &self,
        _enabled: bool,
        _login_env: &BTreeMap<String, String>,
    ) -> std::result::Result<(), runtime_control::RuntimeControlError> {
        Ok(())
    }

    fn runtime_control_advisory(&self, _login_env: &BTreeMap<String, String>) -> Option<String> {
        None
    }

    fn runtime_control_wiring_input_path(
        &self,
        _login_env: &BTreeMap<String, String>,
    ) -> Option<PathBuf> {
        None
    }

    fn runtime_control_writes_history(
        &self,
        _login_env: &BTreeMap<String, String>,
    ) -> runtime_control::DaemonSessions {
        runtime_control::DaemonSessions::Clear
    }
}

#[doc(hidden)]
pub trait AgentIntegration:
    CoreCapability
    + HookCapability
    + InstallationCapability
    + LaunchCapability
    + SessionCapability
    + TranscriptCapability
    + ContextCapability
    + AccountCapability
    + SpendingCapability
    + RuntimeControlCapability
{
}

impl<T> AgentIntegration for T where
    T: CoreCapability
        + HookCapability
        + InstallationCapability
        + LaunchCapability
        + SessionCapability
        + TranscriptCapability
        + ContextCapability
        + AccountCapability
        + SpendingCapability
        + RuntimeControlCapability
{
}
