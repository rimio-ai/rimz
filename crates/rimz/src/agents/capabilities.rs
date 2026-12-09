//! Private caller-aligned provider capability contracts.
//!
//! Ten traits, bundled into one `AgentIntegration` blanket. Every method
//! carries a default, and that default is the single home for "this agent does
//! not do that": an adapter writes an empty `impl` for a capability it has no
//! behavior for, and no dispatch layer restates the gap. What each trait owns
//! and what its defaults mean is
//! [docs/internals/agents/adapter.md](../../../../docs/internals/agents/adapter.md).

use super::session::PaneSessionDemand;
use super::*;
use crate::ids::AgentSessionId;
use std::collections::BTreeMap;

/// A provider launch precondition that would leave its managed pane unusable.
#[derive(Debug, thiserror::Error)]
#[error("{0}")]
pub struct LaunchBlocker(pub(crate) String);

/// A pre-exec configuration refusal, not a provider crash.
pub const SESSION_STEP_REFUSED: i32 = 78;

/// Inputs visible inside the provider's final launch environment and filesystem view.
pub struct SessionStepRequest<'a> {
    pub session: Option<&'a AgentSessionId>,
    pub model: &'a str,
    pub effort: Option<&'a str>,
    pub provider_argv: &'a [String],
    pub cwd: &'a Path,
    pub env: &'a BTreeMap<String, String>,
}

/// Prepared provider command and notices for the CLI to print and record.
#[derive(Debug)]
pub struct SessionStepOutput {
    pub argv: Vec<String>,
    pub notices: Vec<String>,
}

/// Frontend placement and extension-owned permission handling after argument edits.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct LaunchFrontend {
    /// Removed from extra arguments and placed immediately after the program.
    pub subcommand: Option<&'static str>,
    /// A removed native auto-approve flag is replaced by once-only extension replies.
    pub extension_auto_approve: bool,
}

/// A load mark a launch cannot apply, and why. No launch warns of one: `rimz agents explain
/// --mcps` shows it beside the load it concerns.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct UnappliedMark {
    mark: Mark,
    reason: String,
}

#[derive(Clone, Debug, PartialEq, Eq)]
enum Mark {
    /// A list entry, from the profile key `key`: `capabilities` or `mcps`.
    Entry {
        entry: crate::config::McpName,
        key: &'static str,
    },
    /// The `always` load RimZ gives a forced capability no list marks (`McpLaunch::always`).
    UpFront(crate::mcp::catalog::Capability),
}

impl UnappliedMark {
    /// The capability whose tools the mark loads.
    pub fn capability(&self) -> Option<crate::mcp::catalog::Capability> {
        match &self.mark {
            Mark::Entry { entry, .. } => entry.capability(),
            Mark::UpFront(capability) => Some(*capability),
        }
    }

    /// The user's own server the mark is on.
    pub fn user_server(&self) -> Option<&str> {
        match &self.mark {
            Mark::Entry { entry, .. } => entry.user_server(),
            Mark::UpFront(_) => None,
        }
    }

    /// The mode of a mark on `rimz`, which loads each tool whose capability has no mark of its
    /// own.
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

/// RimZ's MCP server as a launch hands it to the provider, and the launch's
/// `mcps` list over the user's own servers.
pub struct McpLaunch<'a> {
    pub server: Option<McpServer>,
    /// `None` leaves the user's servers as the provider loads them.
    pub mcps: Option<&'a [crate::config::McpName]>,
    /// The list's RimZ capabilities come from a `capabilities:` grant, so an unapplied mark on
    /// one names that key rather than `mcps`.
    pub granted: bool,
    /// The provider login environment, where the account's config is read.
    pub login_env: &'a BTreeMap<String, String>,
    /// The bases of the profile's tools list, which the launch argv's first `--tools` renders; a
    /// later `--tools`, or any without this, is the user's own.
    pub rendered_tools: Option<&'a [String]>,
    /// The launch's code mode: on, off, or auto (`None`).
    pub code_mode: Option<bool>,
    /// Each capability RimZ's server serves the launch, with its load mark; empty when it
    /// serves none.
    pub served: &'a [crate::mcp::launch_env::Served],
    /// Each served capability the launch loads up front though no list marks it
    /// (`LaunchReminders::up_front`); a provider that cannot load one capability up front leaves
    /// it as the server loads.
    pub always: &'a [crate::mcp::catalog::Capability],
}

impl McpLaunch<'_> {
    /// `--always <capability>` or `--deferred <capability>` for each capability the list
    /// marks, and `--always` for [`Self::always`], the `rimz mcp serve` flags that set its
    /// tools' load mode.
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

    /// The profile key `entry` came from: `capabilities` for a granted capability or `rimz`
    /// (refused in `mcps` beside a grant), else `mcps`.
    fn key(&self, entry: &crate::config::McpName) -> &'static str {
        let from_grant =
            entry.capability().is_some() || entry.name() == crate::mcp::catalog::SERVER_NAME;
        if self.granted && from_grant {
            "capabilities"
        } else {
            "mcps"
        }
    }

    /// `entry`'s mark, not applied for `reason`.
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

    /// Each mark the launch cannot apply: a mark on one of the user's servers, for
    /// `user_server_reason`, any other mark while RimZ's server is off, and with
    /// `served_reason` every other mark too, and [`Self::always`] after them.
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

/// One `rimz mcp serve` entry.
pub struct McpServer {
    pub command: PathBuf,
    pub args: Vec<String>,
    /// Its tools run unasked (`allow-routine-rimz`).
    pub grant: bool,
    /// Every variable the provider is spawned with, for a provider that clears
    /// a server's environment to the names it is given.
    pub env_names: std::collections::BTreeSet<String>,
}

/// Pre-view launch-argument policy passed to [`LaunchCapability::configure_launch_args`].
pub struct LaunchArgsRequest<'a> {
    pub disable_native_lsp: bool,
    pub disable_native_subagents: bool,
    pub disable_native_ask: bool,
    pub disable_native_sandbox: bool,
    pub login_env: &'a BTreeMap<String, String>,
    pub cwd: &'a Path,
    pub main_root: Option<&'a Path>,
    /// Room roots (state, runtime, shared) on a real launch; `None` on preflight.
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

/// Post-view launch-settings policy passed to [`LaunchCapability::configure_launch_settings`].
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

/// What a launch decided that a provider's final environment edit reads
/// ([`LaunchCapability::finalize_launch_env`]).
pub struct LaunchEnvEdit<'a> {
    pub disable_native_subagents: bool,
    pub system_prompt_file: Option<&'a Path>,
    /// The launch's code mode: on, off, or auto (`None`).
    pub code_mode: Option<bool>,
    /// Set on an auto launch whose inherited `RIMZ_CODE_MODE_CONFIG` holds this kind's config
    /// marker, so the member an outer launch wrote can be taken back out.
    pub release_code_mode: bool,
    /// RimZ's MCP server and the `mcps` list, for a kind that takes MCP servers.
    pub mcp: Option<&'a McpLaunch<'a>>,
}

/// A single-line reason the provider's session preparation refused the launch.
#[derive(Debug, thiserror::Error)]
#[error("{0}")]
pub struct SessionStepRefusal(pub(crate) String);

/// How a provider takes the directories a launch adds (`--add-dir`).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum AddedDirs {
    /// No channel: the launch warns and ignores them.
    Unsupported,
    /// File access without folder trust. `unloaded` names the files the provider does not
    /// load from them, for the empty-directory reminder.
    FileAccess { unloaded: &'static str },
    /// Each opens as a workspace, which loads its configuration and runs its hooks.
    Workspace,
}

/// Launch-scoped provider channel for additive system or developer text.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum SystemTextChannel {
    /// A named flag whose value is the text: `--append-system-prompt <text>`.
    TextFlag { flags: Vec<String> },
    /// A repeatable config override: `<flag> <key>=<TOML-quoted text>`.
    ConfigKey { flags: Vec<String>, key: String },
    /// RimZ's installed in-process extension reads the text from the
    /// `RIMZ_LAUNCH_REMINDERS` launch env and injects it; nothing rides argv.
    ExtensionEnv,
    /// The text rides the agent file a fresh launch plans
    /// ([`LaunchCapability::agent_file`]); the process compile merges nothing.
    AgentFile,
}

#[doc(hidden)]
pub trait CoreCapability: Send + Sync {
    /// The adapter's static identity, branding, capabilities, and
    /// classification tables. Everything `const` about an agent lives here;
    /// the trait methods own everything behavioral.
    fn spec(&self) -> &'static AgentSpec;

    /// Test-only fixtures for registry-wide adapter conformance. Keeping one
    /// record on the adapter avoids a parallel per-agent registry. Its corpus
    /// covers the complete native event surface and may retain several payload
    /// variants for broad hooks such as `PreToolUse`.
    #[cfg(test)]
    fn conformance(&self) -> AdapterConformance {
        AdapterConformance::default()
    }
}

#[doc(hidden)]
pub trait HookCapability: CoreCapability {
    /// Whether hook children inherit the agent's launch environment.
    fn hook_inherits_env(&self) -> bool {
        true
    }

    /// Recognize an unambiguous native envelope without decoding it or reading provider state.
    fn recognizes_hook_payload(&self, _payload: &Value) -> bool {
        false
    }

    /// Provider path overrides needed to apply a captured hook, beyond the account home.
    fn hook_env_keys(&self) -> &'static [&'static str] {
        &[]
    }

    /// Whether the carrier that sent `payload` reads the feed's stdout reply. The feed claims a
    /// smart-compaction reminder only from one that does, since the claim spends the reminder.
    fn reads_hook_reply(&self, _payload: &Value) -> bool {
        true
    }

    /// Whether `rimz hooks feed` waits for the drainer's reply receipt on `event_name` instead of
    /// nudging and printing the payload-only reply immediately.
    fn waits_for_hook_reply(&self, _event_name: &str) -> bool {
        false
    }

    /// The payload-only decision reply, without lifecycle decode or provider reads.
    fn payload_hook_reply(&self, _event_name: &str, _payload: &Value) -> HookReply {
        HookReply::Silent
    }

    /// The payload `rimz hooks feed` queues in place of the one it received, or
    /// `None` to queue the received bytes as they arrived. The feed computes its
    /// stdout reply from the received payload, never from this one.
    fn queued_hook_payload(&self, _event_name: &str, _payload: &Value) -> Option<Value> {
        None
    }

    /// Sampling class for high-rate tool edges that carry only per-call facts.
    ///
    /// `Some(class)` promises that applying this frame after another frame of
    /// the same class in the same provider session, with no classless frame
    /// between them, changes nothing but per-call facts. Must return the same
    /// value for the received payload and the payload [`Self::queued_hook_payload`]
    /// rewrites, since the feed asks with the first and apply with the second.
    fn sampled_hook_class(&self, _event_name: &str, _payload: &Value) -> Option<String> {
        None
    }

    /// Attach additive model context when this native event is the provider's
    /// prompt submit and its reply accepts it.
    fn attach_prompt_context(&self, _decoded: &mut HookOutput, _text: &str) -> bool {
        false
    }

    /// Whether this hook payload alone can start a side conversation, without
    /// provider I/O. The frontend pre-filters `SessionStart` with this before
    /// decoding a candidate start.
    fn may_start_side_conversation(&self, _event_name: &str, _payload: &Value) -> bool {
        false
    }

    /// Normalize hook-emitter process ownership before workspace or store I/O.
    fn hook_ingress(&self, pid: Option<u32>) -> HookIngressDecision {
        HookIngressDecision::Accept(HookIngressAcceptance::agent(pid))
    }

    /// Decode one native hook payload into every normalized hook output, reading any
    /// provider home from `login_env`. An agent with no native hook decoder classifies
    /// every event as unknown, which the shared hook path reads as "nothing to record".
    ///
    /// Decoding may read provider state (credentials, transcripts), so the hook
    /// feed calls it only once the frame is appended, or applied inline when a
    /// scoped view has no host drainer. A question the feed must answer before
    /// that gets a pure predicate such as [`Self::may_start_side_conversation`].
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

    /// Derive provider-store-backed subagent lifecycle observations after a root observation.
    /// Hook ingestion owns rollup deduplication and durable appends; adapters only map local truth.
    fn derive_subagent_observations(
        &self,
        _input: SubagentSpawnInput<'_>,
    ) -> Vec<AgentLifecycleObservation> {
        Vec::new()
    }

    /// Correlate one identity-bearing hook with one pane-local candidate
    /// parent through provider-owned durable records. The shared hook path
    /// bounds and disambiguates candidates; adapters with no such relation
    /// source abstain.
    fn correlate_subagent(
        &self,
        _input: SubagentCorrelationInput<'_>,
    ) -> Option<SubagentCorrelation> {
        None
    }

    /// Enumerate children evidenced by provider-owned durable records.
    /// When [`SpawnedSubagent::finished`] is `true`, the shared hook path
    /// adopts a missing stopped child or closes an existing child bracket and
    /// reconciles exact model/token metadata. When `false` (a spawn
    /// acknowledgement), it adopts an unseen or unjoined root child without
    /// deciding completion and leaves already-adopted children open until the
    /// child ends or the parent's unparked turn ends while its transcript
    /// still names the child.
    fn spawned_subagents(&self, _input: SubagentSpawnInput<'_>) -> Vec<SpawnedSubagent> {
        Vec::new()
    }

    /// Prove from this hook payload that the call behind `native_key` already
    /// resolved. A keyed ask holds through sibling tools until its own
    /// completion edge, and a user who answers a native prompt with typed
    /// feedback rejects the call instead: the provider returns the feedback as
    /// the call's result and fires no completion hook. An agent that can read
    /// that result reports it here and the hook path closes the ask; one that
    /// cannot abstains, and the ask keeps waiting.
    fn tool_call_resolved(&self, _payload: &Value, _native_key: &str) -> bool {
        false
    }

    /// Per-kind shell answer capability, pairing each offered permission or
    /// plan decision with its presented option, constant key recipe, and
    /// pane-only actions, plus the pure question planner. Defaults to every
    /// kind unsupported.
    fn answer_actions(&self) -> AnswerActions {
        AnswerActions::UNSUPPORTED
    }
}

#[doc(hidden)]
pub trait InstallationCapability: CoreCapability {
    /// A fix when this command line runs a mode RimZ cannot follow. Pure: no I/O.
    /// Return non-empty text: action first (command and arguments), about 40 cells,
    /// with "then restart" when a running agent will not pick up the fix.
    fn untracked_mode_fix(&self, _command_line: &str) -> Option<String> {
        None
    }

    /// The startup choice that trusts hooks before the first hook-dependent event, when offered in
    /// the pane.
    fn hook_trust_choice(&self) -> Option<&'static str> {
        None
    }

    /// Provider-native instructions for consenting to RimZ's installed hooks.
    fn hook_trust_fix(&self) -> String {
        format!(
            "run /hooks inside {} and trust the RimZ hooks",
            self.spec().kind
        )
    }

    /// A provider setting that disables installed hooks for this launch directory.
    fn hooks_disabled(
        &self,
        _cwd: &Path,
        _login_env: &BTreeMap<String, String>,
    ) -> Option<super::SettingsConflict> {
        None
    }

    /// Carry provider-owned state before moving a private settings file aside.
    fn adopt_shared_file(
        &self,
        _name: &str,
        _existing: &Path,
        _target: &Path,
    ) -> Result<Option<String>> {
        Ok(None)
    }

    /// A modeled folder-trust decision, or no model for this provider.
    fn folder_trust(
        &self,
        _cwd: &Path,
        _repo_root: Option<&Path>,
        _login_env: &BTreeMap<String, String>,
    ) -> Option<super::FolderTrust> {
        None
    }

    /// Whether a folder-trust grant on a non-Git parent directory covers its
    /// subdirectories. Providers that trust each non-Git directory separately
    /// return `false`, so `empty-dir` cannot cover per-agent folders by
    /// granting the empty root.
    fn folder_trust_covers_children(&self) -> bool {
        true
    }

    /// Provider-owned files whose contents determine sidebar wiring admission,
    /// reporting blockers, or the default launch model. Covers every file read by
    /// [`Self::hooks_installed`], managed [`ManagedIntegration::hooks_disabled`]
    /// and [`ManagedIntegration::untrusted_preflight_hooks`], and
    /// [`Self::default_launch_model`]. Resolving paths performs no provider-file I/O.
    fn wiring_input_paths(&self, login_env: &BTreeMap<String, String>) -> Vec<PathBuf> {
        self.managed_integration()
            .map_or_else(Vec::new, |integration| {
                integration.wiring_input_paths(self.spec(), login_env)
            })
    }

    /// Provider-owned hook and statusline file transaction, when applicable.
    fn managed_integration(&self) -> Option<&'static dyn ManagedIntegration> {
        None
    }

    /// Write or merge the adapter's hook config under the home `login_env` resolves. Defaults to
    /// the adapter's `Capabilities::hook_install` unavailability reason
    /// ([`super::AgentSpec::hook_install_failure_detail`]), or an explicit "not implemented" error
    /// when none is declared.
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

    /// Preview the exact config write under the home `login_env` resolves, without touching disk.
    /// Used by the first-run consent gate.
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

    /// Remove the adapter's hook entries from the config under the home `login_env` resolves.
    /// Defaults to the adapter's `Capabilities::hook_install` unavailability reason
    /// ([`super::AgentSpec::hook_install_failure_detail`]), or an explicit "not implemented" error
    /// when none is declared.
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

    /// Whether the config under the home `login_env` resolves carries any RimZ-managed hook
    /// artifact, including partial or legacy installs that are not complete enough to be considered
    /// usable by [`Self::hooks_installed`]. No-arg uninstall uses this so "ensure absent" cleans
    /// damaged configs without rewriting untouched ones.
    fn managed_hook_artifacts_present(&self, login_env: &BTreeMap<String, String>) -> bool {
        self.managed_integration().map_or_else(
            || self.hooks_installed(login_env),
            |integration| integration.managed_artifacts_present(login_env),
        )
    }

    /// The user's original statusline command this agent currently wraps, if
    /// any. `None` when the agent manages no statusline (Codex), or when no
    /// wrap is configured. The `rimz statusline feed` CLI calls this to find
    /// its pass-through target. Best-effort: a read/parse failure reads as
    /// `None`.
    fn wrapped_status_line_command(&self, login_env: &BTreeMap<String, String>) -> Option<String> {
        self.managed_integration()
            .and_then(|integration| integration.wrapped_status_line_command(login_env))
    }

    /// The user's original `subagentStatusLine` command this agent currently
    /// wraps, if any — the pass-through target for `rimz statusline feed
    /// --subagent`. `None` when the agent manages no subagent statusline (Codex)
    /// or no wrap is configured. Best-effort: a read/parse failure reads as
    /// `None`.
    fn wrapped_subagent_status_line_command(
        &self,
        login_env: &BTreeMap<String, String>,
    ) -> Option<String> {
        self.managed_integration()
            .and_then(|integration| integration.wrapped_subagent_status_line_command(login_env))
    }

    /// Whether the config under the home `login_env` resolves currently carries RimZ-managed hooks
    /// — i.e. the user ran `rimz hooks install`. Best-effort: a missing file or any read/parse
    /// failure reads as "not installed". An agent only ever fires `rimz hooks feed` when this
    /// holds, so `rimz doctor` surfaces it — an un-wired agent is invisible, never silently broken.
    fn hooks_installed(&self, login_env: &BTreeMap<String, String>) -> bool {
        self.managed_integration()
            .is_some_and(|integration| integration.installed(login_env))
    }

    /// RimZ-installed hook events this agent will silently skip until the
    /// user trusts them in the agent's own UI. Empty for agents without a
    /// trust gate; Codex overrides it from `[hooks.state]` in its config.
    /// RimZ cannot trust on the user's behalf, so `rimz start` and
    /// `rimz doctor` surface the fix ([`hook_trust_fix`]) instead.
    fn untrusted_installed_hooks(&self, login_env: &BTreeMap<String, String>) -> Vec<String> {
        self.managed_integration()
            .map_or_else(Vec::new, |integration| {
                integration.untrusted_installed_hooks(login_env)
            })
    }
}

/// How the provider marks a skill as user-invoked only.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ManualSkill {
    Unsupported,
    Frontmatter,
    OpenAiPolicy,
}

/// The folder under a checkout the provider reads project skills from by itself.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ProjectSkills {
    /// `<checkout>/.agents/skills`, the project tier RimZ reads.
    Native,
    /// Only the provider's own folder under the checkout. With `main_checkout`, a linked
    /// worktree that has no such folder reads the main checkout's instead. With `user_first`,
    /// a name in the provider's user root outranks the folder's copy.
    Own {
        folder: &'static str,
        main_checkout: bool,
        user_first: bool,
    },
    /// No project folder RimZ can name.
    Unread,
}

/// Directory targets are created before linking; file targets may remain absent.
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

/// One login file a shared account mounts over the provider's own home instead
/// of symlinking entries into it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct MountedLoginFile {
    pub name: &'static str,
    /// Always bound (kept as an empty placeholder until signed in); when
    /// `false`, bound only when both the account and default homes hold one.
    pub required: bool,
}

#[derive(Debug)]
pub struct RejectedLaunchArg {
    pub flag: &'static str,
    pub reason: &'static str,
}

#[doc(hidden)]
pub trait LaunchCapability: CoreCapability {
    /// Remove a frontend subcommand and flags from the final extra arguments.
    fn take_frontend(&self, _extra_args: &mut Vec<String>) -> LaunchFrontend {
        LaunchFrontend::default()
    }

    /// Prepare the session before exec, or return `None` when unsupported.
    fn session_step(
        &self,
        _request: &SessionStepRequest<'_>,
    ) -> Option<std::result::Result<SessionStepOutput, SessionStepRefusal>> {
        None
    }

    /// A provider default that prevents an ask launch from enforcing prompts.
    fn ask_unenforced(
        &self,
        _cwd: &Path,
        _login_env: &BTreeMap<String, String>,
    ) -> Option<super::SettingsConflict> {
        None
    }

    /// Settings and user content shared with the provider's own home, never account data.
    fn shared_home_entries(&self) -> &'static [SharedHomeEntry] {
        &[]
    }

    /// Top-level home names a shared account keeps to itself: its credentials,
    /// and state that belongs to one running daemon or one install. A name is
    /// private when it equals one of these or starts with one followed by `.`.
    /// Lock and temp names (a dotted `.lock` or `.tmp` component) stay out of
    /// the link set for every provider and are not restated here.
    fn private_home_entries(&self) -> &'static [&'static str] {
        &[]
    }

    /// Top-level directories that hold the provider's sessions and
    /// transcripts. A shared account links each one, created in the provider's
    /// own home when neither home holds it yet.
    fn history_home_entries(&self) -> &'static [&'static str] {
        &[]
    }

    /// Whether named accounts of this kind can share session history with the
    /// provider's own home. Kinds with neither shared history links nor
    /// mounted login files keep every named account standalone.
    fn supports_shared_history(&self) -> bool {
        !self.history_home_entries().is_empty() || !self.mounted_login_files().is_empty()
    }

    /// Ambient environment variables a named login drops before applying its
    /// own overrides (and unsets on launch) so a shell-exported credential
    /// path never overrides the named account's home. Default logins keep
    /// honoring these variables.
    fn named_login_unset_env_keys(&self) -> &'static [&'static str] {
        &[]
    }

    /// The variable that points a shared account's databases at the
    /// provider's own home, where a link would leave their sidecar files local.
    fn shared_database_home_env_key(&self) -> Option<&'static str> {
        None
    }

    /// The variable that carries a shared account's own directory when its
    /// provider runs on the default home with only login files mounted over it.
    fn shared_login_home_env_key(&self) -> Option<&'static str> {
        None
    }

    /// Login files a shared account of a mounted-home kind binds over the
    /// provider's own home; empty for providers that share via symlinks.
    fn mounted_login_files(&self) -> &'static [MountedLoginFile] {
        &[]
    }

    /// Whether a named login with `shared_history` overlays per-account login
    /// files onto the provider's own home instead of linking or binding the
    /// whole directory.
    fn mounts_login_files(&self, shared_history: bool) -> bool {
        shared_history && !self.mounted_login_files().is_empty()
    }

    /// `(source, target)` binds for a shared mounted-login account: every
    /// required login file unconditionally, and every optional file when both
    /// directories hold a regular (non-symlink) file.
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

    /// Refuse settings, argv, or environment that disable required integration.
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

    /// Resolve a provider alias under the selected account; pins and unknown names abstain.
    /// With no injected source, use the adapter's native catalog client.
    fn resolve_model_alias(
        &self,
        _request: ModelAliasRequest<'_>,
        _source: Option<&mut dyn ModelCatalogSource>,
    ) -> Option<ModelAliasResolution> {
        None
    }

    /// Cache-only membership check. An absent catalog is not evidence of absence.
    fn known_catalog_model(
        &self,
        paths: &crate::RuntimePaths,
        login: &crate::ids::LoginKey,
        id: &str,
    ) -> Option<bool> {
        self.cached_model_catalog(paths, login)
            .map(|cached| cached.entries.iter().any(|entry| entry.id == id))
    }

    /// Cache-only read of the account's persisted model catalog and alias targets.
    /// Performs no network call, process spawn, or lock.
    fn cached_model_catalog(
        &self,
        _paths: &crate::RuntimePaths,
        _login: &crate::ids::LoginKey,
    ) -> Option<CachedModelCatalog> {
        None
    }

    /// The directory the provider reads its user-level config and credentials from, as the launch
    /// env will resolve it. Never reads the ambient env.
    ///
    /// Providers with separate config and credential stores declare their config root; this is not
    /// an inventory of every provider-owned path.
    fn config_home(&self, _env: &BTreeMap<String, String>) -> Option<PathBuf> {
        None
    }

    /// When an explicitly configured home variable is invalid (for example
    /// relative, `/`, or equal to / an ancestor of `$HOME`), returns
    /// `(reason, fix)` so login health fails fast rather than inspecting a
    /// fallback directory. Never reads the ambient env.
    fn invalid_config_home(&self, _env: &BTreeMap<String, String>) -> Option<(String, String)> {
        None
    }

    /// User-level model settings file. Resolving a path performs no provider-file I/O.
    fn model_config_path(&self, _env: &BTreeMap<String, String>) -> Option<PathBuf> {
        None
    }

    /// Where the provider discovers user-level skills. The scoped view overlays this root; `None`
    /// means RimZ knows no skill discovery for the provider.
    fn skills_home(&self, env: &BTreeMap<String, String>) -> Option<PathBuf> {
        env.get("HOME")
            .filter(|home| !home.is_empty())
            .map(|home| Path::new(home).join(".agents/skills"))
    }

    /// How the provider marks a skill as user-invoked only.
    fn manual_skill(&self) -> ManualSkill {
        ManualSkill::Unsupported
    }

    /// Where the provider reads project skills from under the launch checkout by itself.
    fn project_skills(&self) -> ProjectSkills {
        ProjectSkills::Unread
    }

    /// Provider-specific environment overrides consulted by `config_home`; HOME and XDG roots are
    /// owned and pinned by the scoped view.
    fn config_home_env_keys(&self) -> &'static [&'static str] {
        &[]
    }

    /// Whether a separate provider home also isolates its credentials.
    fn supports_named_logins(&self) -> bool {
        true
    }

    /// The fixed path a named account's home is mounted over, for a provider that cannot be
    /// pointed at another home. `None` for a provider that reads its home override itself.
    fn mounted_home_target(&self, _env: &BTreeMap<String, String>) -> Option<PathBuf> {
        None
    }

    /// The provider's own temp-root override keys, which a launch sets to the
    /// same value as `TMPDIR` so the provider's temp files land in the agent's unit.
    fn temp_dir_env_keys(&self) -> &'static [&'static str] {
        &[]
    }

    /// Whether a command already matched by this adapter's launch descriptors
    /// is an interactive agent process. Providers with service subcommands
    /// override this while ordinary CLIs accept the descriptor match.
    fn is_interactive_process(&self, _command: &str) -> bool {
        true
    }

    /// Model slug to use when `rimz agents` launches without a configured
    /// model, and before a lazy-registering agent reports a real session
    /// model. Defaults to the descriptor's provider fallback; adapters with
    /// user-configured launch defaults read them from `login_env`.
    fn default_launch_model(&self, _login_env: &BTreeMap<String, String>) -> Option<String> {
        self.spec().default_model.map(ToOwned::to_owned)
    }

    /// Launch-ready model input for a child inheriting from `parent`, or `Ok(None)` when RimZ
    /// holds no model for `parent`. Kinds that do not opt in refuse when a model is held, naming
    /// the fix.
    fn inherit_model(&self, parent: &AgentState) -> std::result::Result<Option<String>, String> {
        if parent.current_model().is_none() {
            return Ok(None);
        }
        Err(format!(
            "`model: inherit` is not supported for {} parents; pass `model` at launch",
            self.spec().kind
        ))
    }

    /// The agent's configured launch model and reasoning effort from `login_env`,
    /// used only as the lowest-priority card-identity fallback after native payloads
    /// and the launcher-selected preset env.
    fn configured_identity(
        &self,
        _login_env: &BTreeMap<String, String>,
    ) -> (Option<String>, Option<String>) {
        (None, None)
    }

    /// Probe the agent binary's version out-of-band. Producer-only and
    /// display-only: a failure leaves the provider header without a version,
    /// never affecting account truth, cache freshness, or store correctness.
    fn parse_version(&self, stdout: &str, stderr: &str) -> Option<String> {
        version::conventional_cli_version(stdout, stderr)
    }

    fn probe_version(&self) -> Option<String> {
        probe_descriptor_version(self.spec(), &|stdout, stderr| {
            self.parse_version(stdout, stderr)
        })
    }

    /// Whether this provider kind answers a resume command without performing
    /// any binary or filesystem probe.
    fn supports_resume(&self) -> bool {
        self.spec().launch.resume.is_some()
    }

    /// Whether [`Self::resume_command`] returns a command for `session_id`, answered
    /// without building it and without any binary or filesystem probe, so the snapshot
    /// fold can ask it of every row.
    fn resumes_session(&self, _session_id: &str) -> bool {
        self.supports_resume()
    }

    /// The argv that resumes a prior session of this agent by `session_id`,
    /// launched fresh in `cwd` (the agent's worktree). The launcher seeds a
    /// reborn pane with it so a rebirth restores the conversation idle rather
    /// than coming up empty; the agent's own hooks re-fire on its
    /// `SessionStart` with `source: "resume"`, coalescing back onto the same
    /// `(kind, agent_id)` rollup row and re-stamping the new pane. `None` when
    /// the agent has no resume CLI, so [`crate::harness::resume::plan_resume`] skips it.
    /// Default `None` keeps the contract "implement nothing else" for an agent
    /// that cannot resume yet.
    fn resume_command(&self, _session_id: &str, _cwd: &Path) -> Option<Vec<String>> {
        self.spec().launch.resume_command(_session_id)
    }

    /// The argv that launches a fresh interactive session of this agent in the
    /// pane's cwd. `extra_args` are direct agent CLI arguments from the chosen
    /// tab layout; `prompt`, when present, follows the definition's prompt
    /// style (a flag, a bare positional, or a positional after `--`). An agent
    /// with no launch CLI returns `None`.
    fn launch_command(&self, extra_args: &[String], prompt: Option<&str>) -> Option<Vec<String>> {
        self.spec().launch.launch_command(extra_args, prompt)
    }

    /// Env vars pinned onto every spawn of this agent — the launch contract
    /// the integration depends on. Applied over trusted project `[[agents]]`
    /// env, ahead of per-launch `extra_env` and RimZ identity env.
    fn launch_env(&self) -> Vec<(&'static str, &'static str)> {
        Vec::new()
    }

    /// Apply launch-scoped argv switches before the host-skill view runs: native tool denials
    /// (LSP, subagents, ask), nested-sandbox disablement, room-root argv grants, and
    /// provider-native sandbox or workspace-directory flags. The default leaves argv unchanged.
    fn configure_launch_args(
        &self,
        _request: &LaunchArgsRequest<'_>,
        _extra_args: &mut Vec<String>,
    ) {
    }

    /// Merge post-view launch-scoped settings into the launch's one settings document (mode pins,
    /// listed skills, tool rules, routine RimZ permissions, saved-settings bridge, notes folders,
    /// added directories, sandbox settings, idle compaction, auto-continue, and peeled fast mode).
    /// The default leaves argv and the artifact untouched.
    fn configure_launch_settings(
        &self,
        _request: &LaunchSettingsRequest<'_>,
        _paths: (&Path, &Path),
        _extra_args: &mut Vec<String>,
        _artifact: &mut Option<super::skills::LaunchSettingsArtifact>,
    ) -> std::result::Result<(), super::skills::LaunchSettingsErr> {
        Ok(())
    }

    /// Whether a launch hands this agent RimZ's MCP server and applies a
    /// profile's `mcps` list. A kind whose system prompt rides an agent file
    /// takes a limiting list only in that file, so only on a launch that writes
    /// one, and the server there too unless it serves from the launch env.
    fn takes_mcp_servers(&self) -> bool {
        false
    }

    /// The launch argument that switches RimZ's MCP server off, as
    /// `(flag, value)`, when the last argument that sets the server's
    /// `enabled` sets it false. The launch then serves none of RimZ's tools.
    fn rimz_server_switched_off<'a>(
        &self,
        _extra_args: &'a [String],
    ) -> Option<(&'a str, &'a str)> {
        None
    }

    /// Whether this agent starts RimZ's MCP server from a fixed entry of its own, which
    /// takes each launch's selection from the launch env (`crates/rimz/src/mcp/launch_env.rs`),
    /// instead of an entry the launch passes it.
    fn serves_mcp_from_launch_env(&self) -> bool {
        false
    }

    /// The name this agent knows RimZ's MCP server by, in its tool names and permission rules.
    fn mcp_server_name(&self) -> &'static str {
        crate::mcp::catalog::SERVER_NAME
    }

    /// Why this agent's own entry for RimZ's server cannot take a launch's selection from the
    /// launch env (an installed entry that differs from the one this binary ships): the launch
    /// warning, with its fix, for a launch that then serves nothing.
    fn launch_env_server_stale(&self, _login_env: &BTreeMap<String, String>) -> Option<String> {
        None
    }

    /// The variables of this agent's own beside `RIMZ_MCP_SERVE` that its server entry reads,
    /// each with its value for the launch's `served` selection, the `server_mark` on its `rimz`
    /// entry, and `code_mode`, or `None` to clear it. `served` is `None` on a launch that
    /// serves nothing from the launch env.
    fn mcp_launch_env(
        &self,
        _served: Option<&[crate::mcp::launch_env::Served]>,
        _server_mark: Option<crate::mcp::catalog::LoadMode>,
        _code_mode: Option<bool>,
    ) -> Vec<(&'static str, Option<String>)> {
        Vec::new()
    }

    /// The load this agent gives RimZ's tool `tool`, in its own words, read from the launch's
    /// compiled `env`; `None` where the load marks RimZ passes say it.
    fn mcp_tool_load(&self, _env: &BTreeMap<String, String>, _tool: &str) -> Option<&'static str> {
        None
    }

    /// Register RimZ's MCP server and keep only the user's servers a `mcps`
    /// list names, within what the provider can switch off per launch.
    /// Returns warnings for a list it could not apply in full, and each load mark it cannot
    /// apply, which no launch warns of.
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

    /// How this provider takes the directories a launch adds.
    fn added_dirs(&self) -> AddedDirs {
        AddedDirs::Unsupported
    }

    /// How long after a usage-limit reset the provider's own resume can take to open its turn,
    /// for a provider that resumes itself there. RimZ's rate-limit fallback waits this long past
    /// the reset; `None` fires it at the reset.
    fn native_auto_continue_grace(&self) -> Option<std::time::Duration> {
        None
    }

    /// Whether sandbox isolation maps to a provider-native sandbox switch.
    fn has_native_sandbox(&self) -> bool {
        false
    }

    /// Whether this compiled provider argv carries a flag that overrides the native sandbox,
    /// so sandbox isolation is not in effect for the launch.
    fn native_sandbox_overridden(&self, _argv: &[String]) -> bool {
        false
    }

    /// Provider channel for additive launch-scoped system or developer text.
    /// The default leaves callers to deliver the text through the user prompt.
    fn append_system_text_channel(&self) -> Option<SystemTextChannel> {
        None
    }

    /// Native prompt inputs: `Flag` values name files, `TextFlag` values carry text.
    fn system_prompt_arg_matchers(&self) -> Vec<PresetArgMatcher> {
        Vec::new()
    }

    /// Make a resumed session use changed configured system-prompt text,
    /// probing the executable resolved for this launch rather than ambient PATH.
    fn changed_system_prompt_args(&self, _program: &Path) -> Vec<String> {
        Vec::new()
    }

    /// Plan the provider agent file that carries a fresh launch's composed
    /// prompt, reminder, tools, and MCP servers, for an adapter whose system-prompt matcher is
    /// [`PresetArgMatcher::AgentFile`]. `None` means the adapter has no agent file;
    /// a refusal names what keeps the provider from reading one.
    fn agent_file(
        &self,
        _input: &super::AgentFileInput<'_>,
    ) -> Option<std::result::Result<super::AgentFile, super::AgentFileRefusal>> {
        None
    }

    /// Plan directory-only upkeep of the provider's agent-file directory for a launch that
    /// hands RimZ's MCP server over without publishing a new [`AgentFile`](super::AgentFile).
    fn agent_file_maintenance(
        &self,
        _env: &BTreeMap<String, String>,
    ) -> Option<super::AgentFileMaintenance> {
        None
    }

    /// Apply final environment overrides on every managed launch, reading the
    /// effective login environment after composition. The delegation decision,
    /// the optional env-config prompt artifact, a
    /// [`CodeModeSwitch::Config`](super::definition::CodeModeSwitch::Config) code mode, and
    /// an env-config MCP server share one edit of provider config. A variable the edit drops
    /// joins `unset`.
    /// Returns warnings in order; the default leaves the environment unchanged.
    fn finalize_launch_env(
        &self,
        _login_env: &BTreeMap<String, String>,
        _env: &mut BTreeMap<String, String>,
        _unset: &mut std::collections::BTreeSet<String>,
        _edit: &LaunchEnvEdit<'_>,
    ) -> Vec<String> {
        Vec::new()
    }

    /// Environment a newly-born room exports for direct agent launches. The
    /// mux layer carries this opaque map; provider policy stays in adapters.
    fn room_env(&self, _runtime: &crate::disk::paths::RuntimePaths) -> BTreeMap<String, String> {
        BTreeMap::new()
    }
}

/// Account-scoped inputs to launch-time alias resolution.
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

/// Persisted account-scoped model catalog snapshot read without network, process spawn, or lock.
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

/// Injectable account-scoped catalog read; production uses the adapter's native client.
pub trait ModelCatalogSource {
    fn fetch(
        &mut self,
        paths: &crate::RuntimePaths,
        login_env: &BTreeMap<String, String>,
    ) -> std::result::Result<Vec<ModelCatalogEntry>, ModelCatalogErr>;
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ModelAliasRung {
    /// A catalog fetched within the freshness window, including a cache hit.
    FreshCatalog,
    /// An older catalog used after a refresh could not resolve the alias.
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
    /// The refresh this resolution attempted and lost: the source's error text,
    /// or why a fetched catalog was unusable. `None` when no fetch ran (fresh
    /// cache, cooldown) or the fetch yielded the fresh rung.
    pub refresh_failure: Option<String>,
}

#[doc(hidden)]
pub trait SessionCapability: CoreCapability {
    /// Locate one exact session id, reading only the passed account's config home.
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

    /// Discover validated sessions for absolute workspaces from the provider's
    /// machine-local store. The result is pulled display truth; callers bind it
    /// only to currently live panes and never append it to the RimZ event log.
    /// Adapters whose store is shared across workspaces enumerate it once for
    /// the whole batch.
    fn discover_local_sessions(
        &self,
        _workspaces: &[&Path],
        _login_env: &BTreeMap<String, String>,
    ) -> Vec<LocalSessionObservation> {
        Vec::new()
    }

    /// Discover only the named sessions and unsettled windows live panes can
    /// bind. `now` supplies the clock for date-bounded discovery windows so
    /// replay stays independent of the wall clock. `None` means this adapter
    /// has no per-pane discovery.
    fn discover_pane_sessions(
        &self,
        _demand: &[PaneSessionDemand],
        _login_env: &BTreeMap<String, String>,
        _now: Timestamp,
    ) -> Option<Vec<LocalSessionObservation>> {
        None
    }

    /// Report whether the provider's machine-local store still holds the
    /// conversation that `resume_command` would reopen for one exact session in
    /// `cwd`. Resume planning treats this as the authority on whether a stored
    /// session id is still redeemable, so an implementation answers only where
    /// it resolves the same location the provider's own resume resolves.
    /// `None` keeps planning on its recorded-transcript fallback, for adapters
    /// whose store is absent, shared, or too coarse to prove one id absent.
    /// Changing what this answers also runs `cargo xtask test -P journey` and
    /// `cargo xtask test -P live`, which `gate` skips.
    fn local_conversation_present(
        &self,
        _session_id: &crate::ids::AgentSessionId,
        _cwd: &Path,
        _login_env: &BTreeMap<String, String>,
    ) -> Option<bool> {
        None
    }

    /// Parse a provider-native resumed-session command line. Implementations
    /// accept only their actual interactive launcher/engine forms and return a
    /// typed, non-empty session identity.
    fn resumed_session_id_from_cmdline(
        &self,
        _cmdline: &str,
    ) -> Option<crate::ids::AgentSessionId> {
        None
    }

    /// Whether an unbound interactive frontend has no session integration.
    fn is_untracked_frontend(&self, _cmdline: &str) -> bool {
        false
    }
}

#[doc(hidden)]
pub trait TranscriptCapability: CoreCapability {
    /// Parse main-thread transcript JSONL text into normalized conversation
    /// messages, newest last. Adapters own native event shapes and keep
    /// sidechain/subagent replay out of this stream. Defaults to no transcript
    /// surface.
    fn parse_transcript_messages(&self, _lines: &str) -> Vec<transcript::TranscriptMessage> {
        Vec::new()
    }

    /// Read and normalize one complete provider-native transcript source.
    ///
    /// JSONL adapters inherit the text-file implementation. Adapters backed by
    /// a row store override this method, so history callers never need to know
    /// whether a recorded transcript path names text or a database. The typed
    /// session id selects one conversation when a source contains many.
    fn read_transcript_messages(
        &self,
        path: &Path,
        _session_id: Option<&crate::ids::AgentSessionId>,
    ) -> std::io::Result<Vec<transcript::TranscriptMessage>> {
        std::fs::read_to_string(path).map(|lines| self.parse_transcript_messages(&lines))
    }

    /// Extract newly appended main-thread assistant messages from transcript
    /// JSONL text. The CLI owns the cursor and output transport; adapters own
    /// their native transcript event shapes. Defaults to filtering the
    /// normalized transcript parser.
    fn stream_assistant_messages(&self, new_lines: &str) -> Vec<String> {
        self.parse_transcript_messages(new_lines)
            .into_iter()
            .filter(|message| message.role == transcript::TranscriptRole::Assistant)
            .map(|message| message.text)
            .collect()
    }

    /// Return the current monotonic end position for a transcript source.
    /// JSONL uses bytes; row-backed adapters can use their highest row id. The
    /// position belongs to the selected session within a shared row store.
    fn transcript_position(
        &self,
        path: &Path,
        _session_id: Option<&crate::ids::AgentSessionId>,
    ) -> Option<transcript::TranscriptPosition> {
        std::fs::metadata(path)
            .ok()
            .map(|meta| transcript::TranscriptPosition::new(meta.len()))
    }

    /// Read assistant output after `position`, returning the next source-owned
    /// cursor. The default implements torn-write-safe JSONL byte reads.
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

    /// Group one session's normalized transcript and spend rows by user turn.
    /// The default pairs entries to prompts by timestamp window; adapters whose
    /// transcript timestamps carry coarser resolution than their spend rows
    /// override this to join turns directly from their session spend record.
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
    /// Provider default for this sign-in, below observations and harness settings. `None`
    /// declares no default, so the harness fallback applies.
    fn prompt_cache_ttl(
        &self,
        _sign_in: Option<super::context::SignIn>,
    ) -> Option<super::context::PromptCacheLifetime> {
        None
    }

    /// Resolve a model's exact context capacity from the shared price book.
    /// Lifecycle ingestion calls this only when the provider payload did not
    /// already report a window, so native signals retain precedence.
    fn context_window_for_model(&self, _model: &str, _prices: &PriceBook) -> Option<u64> {
        None
    }

    /// The provider's native compaction trigger and model capacity for a nonzero
    /// usable `window`; `None` when the provider has no native compaction point
    /// RimZ can predict. The registry answers a zero window itself, so an
    /// adapter may assume `window > 0`.
    fn native_compaction(
        &self,
        _configured: Option<u64>,
        _window: u64,
        _capacity: Option<u64>,
        _limits: Option<&super::context::ModelContextLimits>,
    ) -> Option<crate::agents::registry::NativeCompaction> {
        None
    }

    /// Translate a raw out-of-band context payload into the normalized
    /// [`AgentContext`]. The transport is the adapter's business: Claude parses
    /// the statusline JSON it is handed on stdin. Returns `None` when the
    /// adapter has no payload-driven rich-context source (Codex — it ingests
    /// out-of-band via the app-server, see [`codex::refresh_app_server_enrichment`], not from
    /// a payload) or the payload is unusable. `source` is the ingest `--source`
    /// tag, stamped onto the record so downstream knows the provenance.
    /// Display-only enrichment — it never reaches the event log or a decision.
    fn observe_context(&self, _source: &str, _payload: &Value) -> Option<ContextObservation> {
        None
    }

    /// Price current provider-reported context usage. The statusline supplies a lazy
    /// local price book and owns persistence; adapters request prices only after
    /// their native payload qualifies for token pricing. Changing an adapter's
    /// implementation also runs `cargo xtask test 'cli::statusline'`.
    fn context_cost(
        &self,
        _payload: &Value,
        _prices: &dyn Fn() -> std::sync::Arc<PriceBook>,
    ) -> Option<AgentCost> {
        None
    }

    /// Harvest per-subagent enrichment from an out-of-band render payload —
    /// Claude's `subagentStatusLine` tasks today. One payload renders many child
    /// rows, so this returns one [`SubagentObservation`] per attributable task
    /// (every task carrying an `agent_id`). Empty when the adapter has no such
    /// transport (Codex) or the payload is unusable. Display-only enrichment,
    /// like [`observe_context`](Self::observe_context) — it never reaches the
    /// event log or a decision.
    fn observe_subagent_context(&self, _payload: &Value) -> Vec<SubagentObservation> {
        Vec::new()
    }

    /// Read one report of the mod RimZ installs for this provider (`rimz mod
    /// feed`). `None` when the adapter ships no mod, or the report is not one
    /// to act on: unparseable, missing its session or version, or an event the
    /// adapter does not know. Display-only enrichment, like
    /// [`observe_subagent_context`](Self::observe_subagent_context).
    fn observe_mod_report(&self, _payload: &Value) -> Option<ModReport> {
        None
    }

    /// Incrementally price one child's dedicated transcript from provider-native
    /// statusline context. The cursor is display-only enrichment: callers may
    /// persist and resume it, but it never feeds lifecycle or routing decisions.
    /// The price-book fingerprint gates a poisoned cursor's full replay.
    /// `None` means the adapter has no exact per-child source, or that source
    /// could not be read on this tick.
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

    /// A detached `rimz` helper to spawn after a lifecycle event or producer
    /// tick — the out-of-band enrichment lane. The caller spawns it with fresh,
    /// fully-nulled stdio and never waits, so it adds no latency to the
    /// agent's turn. Display-only enrichment, never correctness. Defaults to
    /// `None` for an agent with no out-of-band refresh.
    fn context_refresh_spawn(
        &self,
        _trigger: RefreshTrigger<'_>,
        _ctx: &LifecycleRefreshCtx<'_>,
    ) -> Option<RefreshSpawn> {
        None
    }

    /// Read this provider's out-of-band context source and return the write
    /// intent for one session's sidecar — the body of the detached helper
    /// [`context_refresh_spawn`](Self::context_refresh_spawn) launches.
    /// Read-only: the adapter performs no store I/O, and the caller owns every
    /// write and the sidebar wakeup. Defaults to no intent for an agent whose
    /// enrichment arrives entirely through hooks.
    fn refresh_session_context(
        &self,
        _input: &SessionContextInput<'_>,
    ) -> Option<SessionContextRefresh> {
        None
    }

    /// Fold one rich out-of-band reading onto the stored record, returning
    /// whether anything changed. Field ownership between the provider's rich
    /// channel and its transcript is provider policy, so it lives here; the
    /// caller owns the record lock and the durable write. Only an adapter that
    /// returns [`SessionContextRefresh::observed`] implements this.
    fn merge_session_context(
        &self,
        _record: &mut crate::agents::context::record::AgentContextRecord,
        _observed: &AgentContext,
    ) -> bool {
        false
    }

    /// A cheap, synchronous local enrichment read to run inline after a
    /// progress-proving hook event. This is for bounded file reads that are
    /// lighter than the store write already performed by the hook or cheap
    /// enough for a producer tick; network, subprocess, broker, or app-server
    /// work belongs in [`context_refresh_spawn`](Self::context_refresh_spawn).
    /// The adapter returns mapped fields only and never writes the sidecar
    /// itself.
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
    /// Read a live plan bound to the freshly probed account. The caller owns
    /// cadence, offline policy and publication; failure changes no account facts.
    fn probe_account_profile(
        &self,
        _login_env: &BTreeMap<String, String>,
        _account: &AgentAccount,
    ) -> AccountProfileProbe {
        AccountProfileProbe::NotAttempted
    }

    /// Why a launch on this named login would run on some other account's credentials.
    fn foreign_login(&self, _login_env: &BTreeMap<String, String>) -> Option<String> {
        None
    }

    /// Provider-owned reset-credit preparation function, or `None` when this
    /// adapter does not support reset-credit redemption. Asking for the
    /// function performs no I/O or credential read.
    fn reset_credit_redeemer(&self) -> Option<account::ResetCreditRedeemer> {
        None
    }

    /// Probe this provider's account/plan login out-of-band — a `claude auth
    /// status` fork, an auth-file read. Producer-only and best-effort: the
    /// elected sidebar producer single-flights it behind a TTL'd cache, so it
    /// never runs on the per-tick hot path (see [`account`]). Defaults to
    /// [`account::AccountProbe::LoggedOut`] for an agent with no out-of-band
    /// login surface.
    fn probe_account(&self, _login_env: &BTreeMap<String, String>) -> account::AccountProbe {
        account::AccountProbe::LoggedOut
    }

    /// An opaque stamp over the inputs [`Self::probe_account`] derives its
    /// answer from, compared only for equality: a successful cached probe
    /// whose stamp moved is due again behind the retry floor. Reads metadata
    /// only (no subprocess, file contents, or network), so it is cheap enough
    /// for every refresh pass, and encodes the same inputs the same way in
    /// every process and build. Defaults to `None`: no stamp, so a settled account
    /// waits out its TTL.
    fn account_inputs_stamp(&self, _login_env: &BTreeMap<String, String>) -> Option<u64> {
        None
    }

    /// Query this provider's account usage (included rate-limit windows + paid
    /// extra credits) from its selected local credentials. The identity and
    /// normalized [`AccountUsageSnapshot`] return together in one
    /// [`AccountUsageProbe`]. Producer-only and best-effort — the shared
    /// refresh driver single-flights it behind the credits cache and keys the
    /// cache TTL on the returned arm. Defaults to
    /// [`AccountUsageProbe::Unsupported`] for an agent with no account-usage surface.
    fn probe_account_usage(&self, _login_env: &BTreeMap<String, String>) -> AccountUsageProbe {
        AccountUsageProbe::Unsupported
    }

    /// Read one named backing credential, or resolve the login's current one.
    /// Providers with a single credential keep their ordinary usage probe.
    fn probe_account_usage_for(
        &self,
        login_env: &BTreeMap<String, String>,
        _sub_provider: Option<&str>,
    ) -> AccountUsageProbe {
        self.probe_account_usage(login_env)
    }

    /// Whether this adapter can read quotas for a backing sub-provider.
    /// Defaults to no sub-provider quota surface.
    fn has_quota_surface(&self, _sub_provider: &str) -> bool {
        false
    }

    /// Whether an unmetered, decided account still schedules direct
    /// account-usage reads and earns a provider panel (for example, a prepaid
    /// wallet balance). Defaults to `false` so API-key panels do not start
    /// direct reads.
    fn reads_unmetered_usage(&self) -> bool {
        false
    }

    /// How a launch or loop refusal names the provider account behind an exact
    /// binding of `scope`; `None` names it by kind and the scope's raw parts.
    fn account_label(&self, _scope: &ProviderAccountScope) -> Option<String> {
        None
    }

    /// Resolve exact provider-account applicability and identity for a managed launch.
    fn resolve_managed_launch(
        &self,
        _cwd: &Path,
        _env: &BTreeMap<String, String>,
        _model: Option<&str>,
        _argv: &[String],
    ) -> ManagedLaunchState {
        ManagedLaunchState::Unsupported
    }

    /// Probe the provider's own realtime account channel while idle.
    /// Producer-only, best-effort, and read-only: no store writes happen in the
    /// adapter, and the caller owns every cache merge. `RuntimePaths` lets the
    /// adapter locate its local sockets. The reading carries the identity of the
    /// credentials it was read under, so the cache never files it under another
    /// account.
    fn probe_realtime_account_usage(
        &self,
        _runtime: &crate::RuntimePaths,
        _login_env: &BTreeMap<String, String>,
    ) -> Option<(AccountUsageIdentity, AccountUsageSnapshot)> {
        None
    }

    /// Dynamic remote-control state from this provider's own settings and
    /// account facts.
    /// Best-effort and read-only: failures return the default "off/unknown"
    /// state. The sidebar uses this only to light a capability-gated flag.
    fn remote_control_status(
        &self,
        _account: Option<&AgentAccount>,
        _login_env: &BTreeMap<String, String>,
    ) -> RemoteControlStatus {
        RemoteControlStatus::default()
    }
}

#[doc(hidden)]
pub trait SpendingCapability: CoreCapability {
    /// The native session a spend file's rows belong to, read from its path
    /// when the rows carry no `thread_id`. Companion files, such as Claude
    /// subagent transcripts, name their parent's session.
    fn spending_session_id<'p>(&self, _path: &'p Path) -> Option<&'p str> {
        None
    }

    /// Conversation/store candidates used to resolve a live session for
    /// transcript UI and session-cost lookup. Historical fleet spending uses
    /// [`spending_sources`](Self::spending_sources) instead.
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

    /// Read the stat gate of one logical transcript or provider store.
    /// Adapters attach every provider-owned companion whose bytes participate
    /// in parsing the primary path; callers use this single boundary for cache
    /// invalidation without discovering companions as duplicate sources.
    fn transcript_stat(&self, path: &Path) -> Option<TranscriptStat> {
        TranscriptStat::from_path(path)
    }

    /// Declarative historical-spend stores consumed by the persistent
    /// [`spending::SpendingWalker`]. An adapter with no historical spend keeps
    /// the empty default even when it exposes transcripts for session lookup.
    fn spending_sources(
        &self,
        _login_env: &BTreeMap<String, String>,
    ) -> Vec<spending::SpendingSource> {
        Vec::new()
    }

    /// Resolve the local conversation/store that carries a live session's spend.
    /// `prior_path` is the path already published in the context sidecar, so a
    /// steady session pays one stat before falling back to provider discovery.
    /// Providers with one-file-per-session stores usually need no override; stores
    /// whose file name does not contain the session id provide their own mapping.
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

    /// Resolve every file whose bytes carry one session's spend. Providers
    /// that split a session across companion files override this method.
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

    /// Whether the provider-local pricing inputs captured by a cached parse
    /// still match the current inputs. A false result forces one cold reparse
    /// even when the transcript bytes are unchanged.
    fn spend_pricing_is_current(&self, _cursor: &spending::SpendCursor) -> bool {
        true
    }

    /// Parse one transcript file into cost entries for the spending pass,
    /// resuming from `resume` when given: read only past its offset, restore
    /// any cross-line state it carries, and return entries the cache appends
    /// to the file's set. `None` parses the whole file cold. An adapter whose
    /// transcripts log dollars reads them verbatim and ignores `prices`; a
    /// token-only adapter (Codex) multiplies its counts through the book.
    /// Read-only and sidebar-safe — spend parsing never writes the store or
    /// blocks on a socket (CI grep on the adapter `spend.rs` files).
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

    /// Fill the preconditions this host needs before it can be launched at all —
    /// a recorded first-run answer, a required file — without starting anything.
    /// Readiness gates read the result, so this runs before they judge the host.
    /// Starting a daemon belongs to [`Self::ensure_runtime_control`].
    fn prepare_runtime_control(&self, _enabled: bool, _login_env: &BTreeMap<String, String>) {}

    /// Report whether this host still serves `project_root` from the host's own
    /// durable record. A provider that keeps no such record leaves the default,
    /// so callers see "no evidence" instead of a fabricated verdict.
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

    /// The live sessions a provider daemon holds under this login's home,
    /// each a writer of that home's session history. A daemon that holds none
    /// is clear, and one that runs without reporting them is unknown.
    /// Read-only: it starts nothing and signals nothing.
    fn runtime_control_writes_history(
        &self,
        _login_env: &BTreeMap<String, String>,
    ) -> runtime_control::DaemonSessions {
        runtime_control::DaemonSessions::Clear
    }
}

/// Every capability an agent integration can implement, in one object.
///
/// Each capability trait carries a default for every method, so an adapter
/// implements the traits it has behavior for and leaves the rest empty. The
/// default *is* the "unsupported" answer — it has one home, here, and no
/// dispatch layer restates it.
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
