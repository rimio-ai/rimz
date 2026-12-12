//! The agent registry — the single registration point.
//!
//! Built-ins live in `BUILTINS`; validated machine-tier process plugins join
//! them through [`all_definitions`]. Every behavioral dispatch site resolves
//! through this module, so no consumer grows a per-agent match arm.

use std::collections::BTreeMap;

use super::adapters::amp::AmpAdapter;
use super::adapters::antigravity::AntigravityAdapter;
use super::adapters::claude::ClaudeAdapter;
use super::adapters::codex::CodexAdapter;
use super::adapters::copilot::CopilotAdapter;
use super::adapters::deepseek::DeepSeekAdapter;
use super::adapters::droid::DroidAdapter;
use super::adapters::grok::GrokAdapter;
use super::adapters::hermes::HermesAdapter;
use super::adapters::kimi::KimiAdapter;
use super::adapters::kiro::KiroAdapter;
use super::adapters::minimax::MiniMaxAdapter;
use super::adapters::muse::MuseAdapter;
use super::adapters::omp::OmpAdapter;
use super::adapters::opencode::OpencodeAdapter;
use super::adapters::pi::PiAdapter;
use super::adapters::qoder::QoderAdapter;
use super::adapters::qwen::QwenAdapter;
use super::definition::{AgentDefinition, AgentSpec};
use super::{AgentErr, AgentState, Result};
use crate::config::HarnessConfig;
use crate::ids::AgentSessionId;

const PROCESS_DESCENT_DEPTH: usize = 8;

static CLAUDE: AgentDefinition = AgentDefinition::new(&ClaudeAdapter);
static CODEX: AgentDefinition = AgentDefinition::new(&CodexAdapter);
static AMP: AgentDefinition = AgentDefinition::new(&AmpAdapter);
static COPILOT: AgentDefinition = AgentDefinition::new(&CopilotAdapter);
static KIMI: AgentDefinition = AgentDefinition::new(&KimiAdapter);
static PI: AgentDefinition = AgentDefinition::new(&PiAdapter);
static OPENCODE: AgentDefinition = AgentDefinition::new(&OpencodeAdapter);
static ANTIGRAVITY: AgentDefinition = AgentDefinition::new(&AntigravityAdapter);
static DROID: AgentDefinition = AgentDefinition::new(&DroidAdapter);
static KIRO: AgentDefinition = AgentDefinition::new(&KiroAdapter);
static QWEN: AgentDefinition = AgentDefinition::new(&QwenAdapter);
static GROK: AgentDefinition = AgentDefinition::new(&GrokAdapter);
static HERMES: AgentDefinition = AgentDefinition::new(&HermesAdapter);
static QODER: AgentDefinition = AgentDefinition::new(&QoderAdapter);
static OMP: AgentDefinition = AgentDefinition::new(&OmpAdapter);
static MUSE: AgentDefinition = AgentDefinition::new(&MuseAdapter);
static MINIMAX: AgentDefinition = AgentDefinition::new(&MiniMaxAdapter);
static DEEPSEEK: AgentDefinition = AgentDefinition::new(&DeepSeekAdapter);

/// Every built-in definition, in stable display order.
pub(super) static BUILTINS: &[&AgentDefinition] = &[
    &CLAUDE,
    &CODEX,
    &AMP,
    &COPILOT,
    &KIMI,
    &PI,
    &OPENCODE,
    &ANTIGRAVITY,
    &DROID,
    &KIRO,
    &QWEN,
    &GROK,
    &HERMES,
    &QODER,
    &OMP,
    &MUSE,
    &MINIMAX,
    &DEEPSEEK,
];

/// Every built-in and valid machine-tier plugin definition, in display order.
pub fn all_definitions() -> impl Iterator<Item = &'static AgentDefinition> {
    let builtins = BUILTINS.iter().copied();
    let loaded = super::adapters::plugin::loaded()
        .definitions
        .iter()
        .copied();
    #[cfg(any(test, feature = "testkit"))]
    {
        builtins.chain(test_overlay_definitions()).chain(loaded)
    }
    #[cfg(not(any(test, feature = "testkit")))]
    {
        builtins.chain(loaded)
    }
}

/// Resolve a definition for the `--source <agent>` CLI tag.
pub fn definition_by_kind(kind: &str) -> Result<&'static AgentDefinition> {
    find_definition(kind).ok_or_else(|| AgentErr::Unknown(kind.to_owned()))
}

/// [`definition_by_kind`] for callers that treat an unknown kind as absence.
/// Matches kinds and aliases only, never a named launch variant or a profile
/// name; a caller that can receive a runtime name resolves it with
/// [`find_runtime`].
pub fn find_definition(kind: &str) -> Option<&'static AgentDefinition> {
    let matches = |definition: &&AgentDefinition| {
        definition.spec().kind == kind || definition.spec().aliases.contains(&kind)
    };
    BUILTINS.iter().copied().find(matches).or_else(|| {
        #[cfg(any(test, feature = "testkit"))]
        if let Some(definition) = test_overlay_find(matches) {
            return Some(definition);
        }
        super::adapters::plugin::loaded()
            .definitions
            .iter()
            .copied()
            .find(matches)
    })
}

/// An executable runtime, retaining its canonical kind and optional launch form.
#[derive(Clone, Copy)]
pub struct Runtime {
    pub definition: &'static AgentDefinition,
    pub variant: Option<&'static super::Variant>,
}

impl Runtime {
    pub fn kind(self) -> &'static str {
        self.definition.spec().kind
    }

    pub fn name(self) -> &'static str {
        self.variant
            .map_or_else(|| self.kind(), |variant| variant.name)
    }

    /// Whether this harness can run an explicit `model` (D7: `--model`, profile/role `model:`, or
    /// `model: inherit`): `model` names no provider, names this harness's kind, or this harness's
    /// kind keeps foreign-prefix / multi-provider models. Tier entries under a `--harness` pin use
    /// [`Runtime::runs_tier_model`] instead so single-provider harnesses skip unowned names.
    pub(crate) fn runs_model(self, model: &str) -> bool {
        let kind = self.kind();
        super::definition_model_kind(model)
            .is_none_or(|implied| implied == kind || super::keeps_model(kind, model))
    }

    /// Whether a tier entry `model` qualifies under a `--harness` pin (D1): `model` belongs to
    /// this harness's kind or this harness keeps it via [`super::keeps_model`] (multi-provider
    /// harnesses keep unowned entries; single-provider harnesses skip them). Explicit `--model`
    /// validation uses [`Runtime::runs_model`] instead.
    pub(crate) fn runs_tier_model(self, model: &str) -> bool {
        let kind = self.kind();
        super::definition_model_kind(model) == Some(kind) || super::keeps_model(kind, model)
    }

    /// Replace any leading variant argv prefix for this kind with this runtime's own variant
    /// args (clearing an inherited variant when `self.variant` is `None`).
    pub(crate) fn apply_variant_args(self, args: &mut Vec<String>) {
        if let Some(prefix_len) = self
            .definition
            .spec()
            .launch
            .definitions
            .variants
            .iter()
            .filter(|variant| {
                !variant.args.is_empty()
                    && args.len() >= variant.args.len()
                    && args
                        .iter()
                        .zip(variant.args)
                        .all(|(arg, expected)| arg == expected)
            })
            .map(|variant| variant.args.len())
            .max()
        {
            args.drain(..prefix_len);
        }
        if let Some(variant) = self.variant {
            args.splice(0..0, variant.args.iter().map(|arg| (*arg).to_owned()));
        }
    }
}

/// Unknown `--harness` value: names the bad value and every registered runtime.
#[derive(Clone, Debug, PartialEq, Eq, thiserror::Error)]
#[error("unknown harness `{value}`; valid harnesses: {}", valid.join(", "))]
pub struct UnknownHarnessErr {
    value: String,
    valid: Vec<&'static str>,
}

/// Resolve a `--harness` value to its registered provider runtime (kind, alias, or launch
/// variant). Never looks up a profile name.
pub fn resolve_harness(raw: &str) -> std::result::Result<Runtime, UnknownHarnessErr> {
    let trimmed = raw.trim();
    find_runtime(trimmed).ok_or_else(|| UnknownHarnessErr {
        value: trimmed.to_owned(),
        valid: runtime_names().collect(),
    })
}

/// Resolve an optional harness string (JSON or config input), treating absent or blank values as
/// `None`.
pub fn resolve_optional_harness(
    raw: Option<&str>,
) -> std::result::Result<Option<Runtime>, UnknownHarnessErr> {
    match raw.map(str::trim).filter(|value| !value.is_empty()) {
        Some(value) => resolve_harness(value).map(Some),
        None => Ok(None),
    }
}

impl std::fmt::Debug for Runtime {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Runtime")
            .field("kind", &self.kind())
            .field("variant", &self.variant.map(|variant| variant.name))
            .finish()
    }
}

impl PartialEq for Runtime {
    fn eq(&self, other: &Self) -> bool {
        self.kind() == other.kind() && self.variant == other.variant
    }
}

impl Eq for Runtime {}

/// Resolve a kind, alias, or named launch variant without widening kind lookups.
pub fn find_runtime(name: &str) -> Option<Runtime> {
    all_definitions().find_map(|definition| {
        let spec = definition.spec();
        if spec.kind == name || spec.aliases.contains(&name) {
            return Some(Runtime {
                definition,
                variant: None,
            });
        }
        spec.launch
            .definitions
            .variants
            .iter()
            .find(|variant| variant.name == name)
            .map(|variant| Runtime {
                definition,
                variant: Some(variant),
            })
    })
}

/// Canonical kinds and their named launch variants, in display order.
pub fn runtime_names() -> impl Iterator<Item = &'static str> {
    all_definitions().flat_map(|definition| {
        let spec = definition.spec();
        std::iter::once(spec.kind).chain(
            spec.launch
                .definitions
                .variants
                .iter()
                .map(|variant| variant.name),
        )
    })
}

/// The static definition for `kind`, for sites that need only const data
/// (branding, capabilities, tool tables) without the behavioral trait.
/// Plugin kinds are included, so the lookup goes through
/// `adapters::plugin::loaded`, which reads `$RIMZ_HOME/agents.d` once per process.
/// A lookup only built-ins can answer, such as a field every plugin spec leaves
/// empty, scans `BUILTINS` instead.
pub fn spec_by_kind(kind: &str) -> Option<&'static AgentSpec> {
    find_definition(kind).map(AgentDefinition::spec)
}

/// Whether a recorded `(kind, session_id)` session can resume: the id is a real session id
/// rather than a provisional launch placeholder, and the kind's adapter resumes that id.
pub fn session_resumable(kind: &str, session_id: &crate::ids::AgentSessionId) -> bool {
    !session_id.is_provisional()
        && find_definition(kind).is_some_and(|definition| definition.resumes_session(session_id))
}

/// Whether `(kind, session_id)` launches fresh only because the provider has not reported its
/// session yet: the id is a provisional launch placeholder and the kind resumes. A kind that
/// never resumes is reported as such, since a later restart would not resume it either.
pub(crate) fn session_not_recorded(kind: &str, session_id: &crate::ids::AgentSessionId) -> bool {
    session_id.is_provisional()
        && find_definition(kind).is_some_and(|definition| definition.supports_resume())
}

/// Plan a key-driven delivery request for `kind`; an unknown kind takes the unverified fallback
/// recipes.
pub fn plan_deliver(
    kind: &crate::ids::AgentKind,
    request: super::DeliverRequest,
) -> super::ActionPlan<&'static [crate::pane::keys::KeyStep]> {
    find_definition(kind.as_str()).map_or_else(
        || super::ActionRecipes::EMPTY.plan_deliver(request),
        |definition| definition.plan_deliver(request),
    )
}

/// Plan an interactive compaction command request for `kind`; an unknown kind plans
/// [`super::ActionPlan::Unsupported`].
pub fn plan_compact(
    kind: &crate::ids::AgentKind,
    request: super::CompactRequest,
) -> super::ActionPlan<super::CompactRecipe> {
    find_definition(kind.as_str()).map_or_else(
        || super::ActionRecipes::EMPTY.plan_compact(request),
        |definition| definition.plan_compact(request),
    )
}

/// The native trigger and model capacity, with any configured count the provider lowered.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct NativeCompaction {
    pub point: u64,
    pub capacity: u64,
    pub raw_window: u64,
    pub lowered: Option<u64>,
}

/// Resolve display limits from a reported usable window and model-matched catalog facts.
pub fn native_compaction(
    kind: &str,
    configured: Option<u64>,
    window: u64,
    capacity: Option<u64>,
    limits: Option<&super::context::ModelContextLimits>,
) -> Option<NativeCompaction> {
    if window == 0 {
        return None;
    }
    let definition = find_definition(kind)?;
    if let Some(native) = definition.native_compaction(configured, window, capacity, limits) {
        return Some(native);
    }
    if auto_compact_enforcer(definition) == Some(AutoCompactEnforcer::Rimz) {
        return configured
            .filter(|point| *point > 0 && *point < window)
            .map(|point| NativeCompaction {
                point,
                capacity: window,
                raw_window: window,
                lowered: None,
            });
    }
    None
}

/// The compaction command for `agent`, carrying the harness brief for its
/// seat; `None` when its adapter has no native compaction command.
pub fn compact_command(agent: &AgentState, harness: &HarnessConfig) -> Option<String> {
    plan_compact(&agent.kind, super::CompactRequest::Plain)
        .recipe()
        .map(|recipe| recipe.render(harness.compact_instruction(agent.compact_seat())))
}

/// How long RimZ's fallback for a usage-limit park waits past the reset: the adapter's grace for
/// a provider that resumes itself there, zero for any other.
pub(crate) fn usage_limit_fallback_grace(agent: &AgentState) -> std::time::Duration {
    find_definition(agent.kind.as_str())
        .and_then(|definition| definition.native_auto_continue_grace())
        .unwrap_or_default()
}

/// Why an adapter cannot take the mid-turn smart-compaction reminder.
#[derive(Clone, Copy, Debug, PartialEq, Eq, serde::Serialize)]
#[serde(rename_all = "snake_case")]
pub enum SoftCompactSkip {
    NoCompactCommand,
    NoLiveContextReading,
    NoCompactionSignal,
    NoTurnStartHook,
    NoHookContext,
}

impl std::fmt::Display for SoftCompactSkip {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(match self {
            Self::NoCompactCommand => "no compact command",
            Self::NoLiveContextReading => "no live context reading",
            Self::NoCompactionSignal => "no compaction signal",
            Self::NoTurnStartHook => "no turn-start hook",
            Self::NoHookContext => "no hook context",
        })
    }
}

/// Who enforces an `auto-compact` context ceiling on an agent kind.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum AutoCompactEnforcer {
    /// The provider CLI enforces the ceiling through its native window switch.
    Native,
    /// RimZ watches occupied context and hard-compacts a busy agent at the ceiling, on a kind
    /// whose interrupt delivery recipe is verified ([`ActionPlan::Available`]).
    ///
    /// [`ActionPlan::Available`]: super::ActionPlan::Available
    Rimz,
}

/// Derive who enforces an `auto-compact` ceiling on `definition`, or `None` when
/// neither the provider nor RimZ can enforce one. RimZ enforces it where the provider has no
/// native window switch, does not run its own unconfigurable built-in auto-compaction
/// (`LaunchSpec::native_auto_compact`), takes part in compaction ([`soft_compact_skip`] is
/// `None`), and its interrupt delivery recipe is verified ([`AgentDefinition::plan_deliver`]
/// returns [`ActionPlan::Available`] for [`DeliverRequest::Interrupt`]), since enforcing
/// interrupts a busy agent with a key that must stop it and a stop its decoder must report.
///
/// [`ActionPlan::Available`]: super::ActionPlan::Available
/// [`DeliverRequest::Interrupt`]: super::DeliverRequest::Interrupt
pub fn auto_compact_enforcer(definition: &AgentDefinition) -> Option<AutoCompactEnforcer> {
    let launch = &definition.spec().launch;
    if launch.presets.auto_compact.is_some() {
        return Some(AutoCompactEnforcer::Native);
    }
    if launch.native_auto_compact {
        return None;
    }
    (definition
        .plan_deliver(super::DeliverRequest::Interrupt)
        .is_available()
        && soft_compact_skip(definition).is_none())
    .then_some(AutoCompactEnforcer::Rimz)
}

/// Derive reminder participation from the adapter's declared compact recipe and capabilities.
pub fn soft_compact_skip(definition: &AgentDefinition) -> Option<SoftCompactSkip> {
    if !definition
        .plan_compact(super::CompactRequest::Plain)
        .is_available()
    {
        return Some(SoftCompactSkip::NoCompactCommand);
    }
    let caps = &definition.spec().capabilities;
    if !caps.observes_compaction {
        return Some(SoftCompactSkip::NoCompactionSignal);
    }
    if !caps.reads_live_context {
        return Some(SoftCompactSkip::NoLiveContextReading);
    }
    if !caps.native_signals.turn_started {
        return Some(SoftCompactSkip::NoTurnStartHook);
    }
    None
}

/// Why `definition` takes no mid-turn smart-compaction reminder: a [`soft_compact_skip`] reason,
/// or no hook-context reply to carry it. Only the reminder needs the reply, so the auto-compact
/// ceiling still reads [`soft_compact_skip`] alone.
pub fn reminder_skip(definition: &AgentDefinition) -> Option<SoftCompactSkip> {
    soft_compact_skip(definition).or_else(|| {
        definition
            .spec()
            .capabilities
            .hook_context
            .is_none()
            .then_some(SoftCompactSkip::NoHookContext)
    })
}

/// Compose the smart-compaction reminder body: an agent whose work ends in this turn finishes
/// and rests, and one with work left writes it down and compacts itself, through
/// `mcp(self_compact)` when its launch serves that tool and `rimz agents compact @me` otherwise.
pub fn compact_reminder(self_compact_tool: bool) -> String {
    let compact = if self_compact_tool {
        "`mcp(self_compact)`"
    } else {
        "`rimz agents compact @me`"
    };
    format!(
        "Your context is getting high. If this turn finishes your work, just finish and rest. \
         Otherwise, take a pause and write down what is left to do, then compact yourself: run \
         {compact} and end your turn."
    )
}

/// Display-order kinds — the walk doctor and the wiring probes iterate.
pub fn known_kinds() -> impl Iterator<Item = &'static str> {
    all_definitions().map(|definition| definition.spec().kind)
}

/// Agent kind for an interactive command, after shell syntax and process
/// wrappers are normalized by `crate::proc::command`.
pub(crate) fn command_agent_kind(command: &str) -> Option<&'static str> {
    command_agent_kind_with_comm(command, None)
}

pub(crate) fn command_agent_kind_with_comm(
    command: &str,
    comm: Option<&str>,
) -> Option<&'static str> {
    let program = crate::proc::command::effective_program_info(command);
    if let Some(adapter) = adapter_for_program(program) {
        return adapter
            .is_interactive_process(command)
            .then(|| adapter.spec().kind);
    }
    let adapter = comm.and_then(adapter_for_comm)?;
    let policy_command = (!command.trim().is_empty())
        .then_some(command)
        .or(comm)
        .unwrap_or_default();
    adapter
        .is_interactive_process(policy_command)
        .then(|| adapter.spec().kind)
}

/// Whether `command` can be the requested agent kind after caller-owned durable
/// identity already established that kind. This admits an ambiguous executable
/// basename for liveness and provider-local enrichment; generic process
/// classification continues through [`command_agent_kind`] and abstains.
pub(crate) fn command_may_be_agent_kind(command: &str, kind: &str) -> bool {
    let Some(adapter) = find_definition(kind) else {
        return false;
    };
    let program = crate::proc::command::effective_program_info(command);
    adapter_matches_program(adapter, program) && adapter.is_interactive_process(command)
}

/// Candidate kind for best-effort enrichment that cannot create agent truth.
/// Provider-local discovery uses this to find inputs for a hook-bound session;
/// pane presence and routing stay on [`command_agent_kind`].
pub(crate) fn command_agent_kind_candidate(command: &str) -> Option<&'static str> {
    let program = crate::proc::command::effective_program_info(command);
    let adapter = all_definitions().find(|adapter| adapter_matches_program(adapter, program))?;
    adapter
        .is_interactive_process(command)
        .then(|| adapter.spec().kind)
}

fn adapter_for_program(
    program: crate::proc::command::EffectiveProgram<'_>,
) -> Option<&'static AgentDefinition> {
    let label = crate::proc::command::basename(program.program);
    let from_launcher = program.program != program.root_program
        && crate::proc::command::is_launcher(program.root_program);
    all_definitions()
        .find(|adapter| {
            adapter.spec().ambiguous_bin_identity(label).is_none()
                && adapter_matches_program(adapter, program)
        })
        .or_else(|| {
            (!from_launcher)
                .then(|| adapter_for_comm(program.program))
                .flatten()
        })
}

fn adapter_matches_program(
    adapter: &AgentDefinition,
    program: crate::proc::command::EffectiveProgram<'_>,
) -> bool {
    let definition = adapter.spec();
    if program.from_exec_wrapper {
        return program.program == definition.kind;
    }
    let label = crate::proc::command::basename(program.program);
    let from_launcher = program.program != program.root_program
        && crate::proc::command::is_launcher(program.root_program);
    definition.launches_as(label)
        || (!from_launcher
            && (definition.runs_as(label) || definition.runs_from_path(program.program)))
        || (from_launcher
            && crate::proc::command::agent_script_path_names_kind(program.program, definition.kind))
}

fn adapter_for_comm(comm: &str) -> Option<&'static AgentDefinition> {
    let comm = crate::proc::command::basename(comm.trim());
    if crate::proc::command::is_launcher(comm) {
        return None;
    }
    let mut matches = all_definitions().filter(|adapter| {
        let definition = adapter.spec();
        definition.ambiguous_bin_identity(comm).is_none() && definition.runs_as(comm)
    });
    let adapter = matches.next()?;
    matches.next().is_none().then_some(adapter)
}

/// Adapter-owned enrichment environment for a new room. Backends receive one
/// opaque map and remain independent of provider protocols.
pub(crate) fn room_env(runtime: &crate::disk::paths::RuntimePaths) -> BTreeMap<String, String> {
    let mut env = BTreeMap::new();
    for adapter in all_definitions() {
        env.extend(adapter.room_env(runtime));
    }
    env
}

/// Dispatch a command line to the one adapter that recognizes its native
/// resume syntax. Multiple matches abstain rather than guessing identity.
pub(crate) fn resumed_session_id_from_cmdline(cmdline: &str) -> Option<AgentSessionId> {
    let mut matches =
        all_definitions().filter_map(|adapter| adapter.resumed_session_id_from_cmdline(cmdline));
    let session = matches.next()?;
    matches.next().is_none().then_some(session)
}

/// Find a resumed session in the pane root's shallow process chain, following
/// [`crate::proc::command::sole_agent_child`] at each step so sibling agents cannot donate
/// an unrelated session identity. Pass exec wrappers and wrapper prefixes, but
/// stop at the provider's own process without listing its children. A no-id
/// answer settles only when no other agent-classified wrapper was passed.
pub(crate) fn resumed_session_id_for_root(root_pid: u32) -> ResumeProbe {
    resume_probe_for_root_with(root_pid, &crate::proc::cmdline, &crate::proc::children)
}

#[cfg(test)]
fn resumed_session_id_for_root_with(
    root_pid: u32,
    cmdline: &dyn Fn(u32) -> Option<String>,
    children: &dyn Fn(u32) -> Vec<u32>,
) -> Option<AgentSessionId> {
    match resume_probe_for_root_with(root_pid, cmdline, children) {
        ResumeProbe::Resumed(session) => Some(session),
        ResumeProbe::Settled | ResumeProbe::Unsettled => None,
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum ResumeProbe {
    Resumed(AgentSessionId),
    Settled,
    Unsettled,
}

fn resume_probe_for_root_with(
    root_pid: u32,
    cmdline: &dyn Fn(u32) -> Option<String>,
    children: &dyn Fn(u32) -> Vec<u32>,
) -> ResumeProbe {
    let mut pid = root_pid;
    let mut command = cmdline(root_pid);
    let mut through_prefix = false;
    for _ in 0..=PROCESS_DESCENT_DEPTH {
        if let Some(command) = command.as_deref() {
            if let Some(session) = resumed_session_id_from_cmdline(command) {
                return ResumeProbe::Resumed(session);
            }
            match resume_hop(command) {
                Some(ResumeHop::Provider) => return provider_resume(command, through_prefix),
                Some(ResumeHop::Prefix) => through_prefix = true,
                Some(ResumeHop::ExecWrapper) | None => {}
            }
        }
        let Some((child, child_command)) =
            crate::proc::command::sole_agent_child(children(pid), cmdline)
        else {
            return ResumeProbe::Unsettled;
        };
        pid = child;
        command = Some(child_command);
    }
    ResumeProbe::Unsettled
}

/// The walk's answer at the provider's own process. A JS launcher hands its
/// script's argv to the agent, which may be a native child it spawns (Grok's npm
/// shim), so that argv is read as the agent's own.
fn provider_resume(command: &str, through_prefix: bool) -> ResumeProbe {
    if let Some(session) = crate::proc::command::launched_script_command(command)
        .and_then(resumed_session_id_from_cmdline)
    {
        return ResumeProbe::Resumed(session);
    }
    if through_prefix {
        ResumeProbe::Unsettled
    } else {
        ResumeProbe::Settled
    }
}

/// An agent-classified process on the resume walk: the provider's own process,
/// RimZ's exec wrapper, whose provider argv is fixed for its life, or another
/// prefix (`sudo`, `time`, a shell `-c` script) that may start a different
/// command after its current child.
enum ResumeHop {
    Provider,
    ExecWrapper,
    Prefix,
}

fn resume_hop(command: &str) -> Option<ResumeHop> {
    use crate::proc::command::{argv0_label, basename, effective_program_info, is_launcher};
    command_agent_kind(command)?;
    let program = effective_program_info(command);
    let own_program = argv0_label(command);
    if own_program == basename(program.program)
        || (is_launcher(own_program) && own_program == basename(program.root_program))
    {
        return Some(ResumeHop::Provider);
    }
    Some(if own_program == "rimz" {
        ResumeHop::ExecWrapper
    } else {
        ResumeHop::Prefix
    })
}

#[cfg(any(test, feature = "testkit"))]
thread_local! {
    static TEST_PLUGIN_OVERLAY: std::cell::RefCell<Vec<&'static AgentDefinition>> =
        const { std::cell::RefCell::new(Vec::new()) };
}

#[cfg(any(test, feature = "testkit"))]
fn test_overlay_find(
    matches: impl Fn(&&AgentDefinition) -> bool,
) -> Option<&'static AgentDefinition> {
    TEST_PLUGIN_OVERLAY.with(|slot| slot.borrow().iter().copied().find(matches))
}

#[cfg(any(test, feature = "testkit"))]
fn test_overlay_definitions() -> Vec<&'static AgentDefinition> {
    TEST_PLUGIN_OVERLAY.with(|slot| slot.borrow().clone())
}

/// Full protocol-1 plugin manifest shared across plugin unit tests and kind-keyed
/// reader pins.
#[cfg(any(test, feature = "testkit"))]
#[doc(hidden)]
pub const TEST_FULL_PLUGIN_MANIFEST: &str = r#"protocol = 1
kind = "testbot"
display-name = "Test Bot"
process-names = ["testbot"]
emits = ["session_start", "turn_start", "turn_end", "tool_use", "awaiting_input", "compaction_start", "compaction_end", "subagent_start", "subagent_end", "session_end", "context"]
setup-doc = "README.md"
[capabilities]
native-ask-ui = true
subagents = true
[tools]
mutating = ["write", "shell"]
editing = ["write"]
[launch]
bin = "testbot"
args = ["--interactive"]
model-flag = "--model"
effort-flag = "--effort"
resume = ["testbot", "--resume", "{session_id}"]
compact-command = "/compact"
"#;

/// Minimal protocol-1 plugin manifest (`session_start` only) shared across plugin
/// unit tests and kind-keyed reader pins.
#[cfg(any(test, feature = "testkit"))]
#[doc(hidden)]
pub const TEST_MINIMAL_PLUGIN_MANIFEST: &str = r#"protocol = 1
kind = "minimalbot"
display-name = "Minimal Bot"
process-names = ["minimalbot"]
emits = ["session_start"]
setup-doc = "README.md"
"#;

/// Thread-local guard that removes overlaid test plugin definitions and deletes
/// their temporary manifest root on drop.
#[cfg(any(test, feature = "testkit"))]
#[doc(hidden)]
pub struct TestPluginOverlay {
    root: std::path::PathBuf,
    previous: Vec<&'static AgentDefinition>,
}

#[cfg(any(test, feature = "testkit"))]
impl TestPluginOverlay {
    /// Temporary manifest root holding the overlaid test plugins.
    #[doc(hidden)]
    pub fn root(&self) -> &std::path::Path {
        &self.root
    }
}

#[cfg(any(test, feature = "testkit"))]
impl Drop for TestPluginOverlay {
    fn drop(&mut self) {
        TEST_PLUGIN_OVERLAY.with(|slot| {
            *slot.borrow_mut() = std::mem::take(&mut self.previous);
        });
        let _ = std::fs::remove_dir_all(&self.root);
    }
}

/// Load protocol-1 plugin manifests through [`super::adapters::plugin::load_from_root`]
/// and expose them to [`all_definitions`], [`find_definition`], and [`spec_by_kind`]
/// on the current thread until the returned guard drops.
#[cfg(any(test, feature = "testkit"))]
#[doc(hidden)]
pub fn overlay_test_plugins(manifests: &[(&str, &str)]) -> TestPluginOverlay {
    static NEXT_OVERLAY_ID: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
    let seq = NEXT_OVERLAY_ID.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
    let nanos = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap_or_default()
        .as_nanos();
    let root = crate::utils::env::temp_dir().join(format!(
        "rimz-test-plugins-{}-{nanos}-{seq}",
        std::process::id()
    ));
    // Test-only fixture helper gated behind test/testkit; temp directory I/O must succeed.
    std::fs::create_dir_all(&root).expect("create test plugin root");
    for (dir_name, manifest) in manifests {
        let plugin_dir = root.join(dir_name);
        std::fs::create_dir(&plugin_dir).expect("create test plugin dir");
        std::fs::write(plugin_dir.join("README.md"), "setup\n").expect("write test setup doc");
        std::fs::write(plugin_dir.join("agent.toml"), manifest).expect("write test manifest");
    }
    let loaded = super::adapters::plugin::load_from_root(&root);
    assert!(
        loaded.errors.is_empty(),
        "invalid test plugin manifest(s): {:?}",
        loaded.errors
    );
    let previous = TEST_PLUGIN_OVERLAY
        .with(|slot| std::mem::replace(&mut *slot.borrow_mut(), loaded.definitions));
    TestPluginOverlay { root, previous }
}

/// Load the standard full (`testbot`) and minimal (`minimalbot`) protocol-1
/// plugin manifests through the production loader into the thread-local overlay.
#[cfg(any(test, feature = "testkit"))]
#[doc(hidden)]
pub fn overlay_standard_test_plugins() -> TestPluginOverlay {
    overlay_test_plugins(&[
        ("testbot", TEST_FULL_PLUGIN_MANIFEST),
        ("minimalbot", TEST_MINIMAL_PLUGIN_MANIFEST),
    ])
}

#[cfg(test)]
mod tests;
