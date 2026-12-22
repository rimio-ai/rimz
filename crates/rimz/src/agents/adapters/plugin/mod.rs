//! Process-backed third-party agent adapters.
//!
//! A machine-tier manifest supplies static spec and launch data. The
//! agent's own shim translates native events to [`protocol`] JSON, while
//! optional bounded executables provide pull-only enrichment.

mod check;
mod load;
mod manifest;
mod probes;
mod protocol;

use std::collections::BTreeMap;
use std::collections::HashSet;
use std::path::{Path, PathBuf};
use std::sync::{Mutex, OnceLock};

use jiff::Timestamp;
use serde_json::{Value, json};
use tracing::{debug, warn};

use self::manifest::{PluginManifest, TranscriptThreadKey};
use self::protocol::Envelope;
#[cfg(test)]
use super::AskKind;
#[cfg(test)]
use super::LaunchPreset;
use super::account::AccountProbe;
use super::context::reading::{
    CallSplit, ChannelReadingShape, ContextReading, ContextReadingShape, Occupancy,
    OccupancyMeasure, positive_window,
};
use super::context::{AgentCurrentUsage, AgentSessionUsage, AgentTokenUsage};
use super::definition::{
    AgentSpec, Brand, Capabilities, CapabilityLevel, CodeModeSwitch, ConcernCoverage,
    CoverageAnnotations, DecoderObservations, FastSwitch, HookCoverage, HookInstallSupport,
    LaunchPermissionArgs, LaunchSpec, LifecycleAnnotations, LocalSessionDiscovery,
    NativeLifecycleSignals, PlanLabel, PresetMatchers, PromptStyle, RealtimeCostReconciliation,
    RemoteControlCapability, RequestStartRecord, StaticPresetMatcher, ThreadKey,
    ToolClassification, TurnLifecycleReadiness, UserCoverage,
};
use super::observation::{AgentUsageSummary, payload_context_pct, payload_total_tokens};
use super::spending::{SpendCursor, SpendParse};
use super::{
    AgentContext, AgentHookClass, AgentLifecycleObservation, ClassifiedHook, ContextObservation,
    HookOutput, HookRouting, PriceBook, Result, RootIdentity, SanitizedPrompt, SubagentIdentity,
    resolve_root_identity, resolve_subagent_identity, sanitize_user_prompt,
};
#[cfg(test)]
use super::{PresetArgMatcher, PresetField};
use crate::agents::ToolEffect;
use crate::agents::emblems::{EMBLEM_ROWS, emblem_from};

pub use check::{
    PluginCheckReport, ProbeCheckReport, ProbeCheckStatus, ReplayCheckReport, ReplayFinalState,
    ReplayRow, check_from_root,
};
pub use load::{
    LoadedPlugins, PluginDiagnostic, PluginLoadError, ProbeDiagnostic, load_from_root, loaded,
    plugins_root,
};
pub use manifest::valid_kind;

struct PluginAdapter {
    manifest: &'static PluginManifest,
    plugin_dir: &'static Path,
    spec: &'static AgentSpec,
}

fn build_adapter(manifest: PluginManifest, plugin_dir: PathBuf) -> &'static PluginAdapter {
    // ponytail: process-lifetime plugin config is leaked once; move registry
    // APIs to owned Arcs if live manifest reload becomes a product feature.
    let manifest = Box::leak(Box::new(manifest));
    let plugin_dir = Box::leak(plugin_dir.into_boxed_path());
    let spec = Box::leak(Box::new(build_descriptor(manifest, plugin_dir)));
    Box::leak(Box::new(PluginAdapter {
        manifest,
        plugin_dir,
        spec,
    }))
}

fn warn_undeclared_once(kind: &str, event: &str) {
    static WARNED: OnceLock<Mutex<HashSet<(String, String)>>> = OnceLock::new();
    let warned = WARNED.get_or_init(|| Mutex::new(HashSet::new()));
    let Ok(mut warned) = warned.lock() else {
        return;
    };
    if warned.insert((kind.to_owned(), event.to_owned())) {
        warn!(
            kind,
            event, "agent plugin emitted an undeclared canonical event"
        );
    }
}

impl crate::agents::capabilities::CoreCapability for PluginAdapter {
    fn spec(&self) -> &'static AgentSpec {
        self.spec
    }

    #[cfg(test)]
    fn conformance(&self) -> super::AdapterConformance {
        use super::ClassificationSample;

        let manifest: &'static PluginManifest = self.manifest;
        let mut samples = Vec::new();
        for event in &manifest.emits {
            let event = event.as_str();
            let mut payload = json!({
                "protocol": 1,
                "hook_event_name": event,
                "session_id": "root"
            });
            if matches!(event, "subagent_start" | "subagent_end") {
                payload["agent_id"] = json!("child");
            }
            if event == "tool_use" {
                payload["tool_name"] = json!(
                    manifest
                        .tools
                        .mutating
                        .first()
                        .map(String::as_str)
                        .unwrap_or("read")
                );
            }
            if event == "awaiting_input" {
                for (ask, kind) in [
                    ("permission", AskKind::Permission),
                    ("diff_review", AskKind::DiffReview),
                    ("plan_approval", AskKind::PlanApproval),
                    ("question", AskKind::Question),
                ] {
                    let mut ask_payload = payload.clone();
                    ask_payload["ask"] = json!(ask);
                    samples.push(ClassificationSample::new(
                        event,
                        ask_payload,
                        AgentHookClass::AwaitingUser,
                        Some(kind),
                    ));
                }
            } else {
                samples.push(ClassificationSample::new(
                    event,
                    payload,
                    AgentHookClass::Lifecycle,
                    None,
                ));
            }
        }
        super::AdapterConformance {
            classification: samples,
            ..super::AdapterConformance::default()
        }
    }
}

impl crate::agents::capabilities::HookCapability for PluginAdapter {
    fn decode_hook(
        &self,
        event_name: &str,
        payload: &Value,
        _login_env: &BTreeMap<String, String>,
    ) -> Result<HookOutput> {
        let Some(envelope) = Envelope::parse(event_name, payload) else {
            return Ok(HookOutput::new(unknown(event_name)));
        };
        if !self.emits(event_name) {
            warn_undeclared_once(self.spec.kind, event_name);
        }
        let effect = match envelope.event.tool() {
            Some((name, false)) => self.spec.tools.effect(name),
            _ => ToolEffect::Observed,
        };
        let event = envelope.event.normalize(effect);
        let mut decoded = HookOutput::new(super::ClassifiedHook {
            class: event.class,
            ask_kind: event.ask_kind,
            event_name: event_name.to_owned(),
        });
        let (agent_id, parent_agent_id) = if event.is_subagent {
            match resolve_subagent_identity(
                self.spec.kind,
                event_name,
                envelope.agent_id.as_deref(),
                envelope.session_id.as_deref(),
                payload,
            ) {
                SubagentIdentity::Resolved {
                    agent_id,
                    parent_agent_id,
                } => (Some(agent_id), Some(parent_agent_id)),
                SubagentIdentity::Quarantined => return Ok(decoded),
            }
        } else {
            match resolve_root_identity(
                self.spec.kind,
                event_name,
                envelope.agent_id.as_deref(),
                envelope.session_id.as_deref(),
            ) {
                RootIdentity::Root { agent_id } => (agent_id, None),
                RootIdentity::ForeignChild => return Ok(decoded),
            }
        };
        decoded.set_policy(event.progress, event.session_ended);
        decoded.set_routing(
            HookRouting::split(
                envelope
                    .agent_id
                    .clone()
                    .or_else(|| envelope.session_id.clone())
                    .map(Into::into),
                envelope.session_id.clone().map(Into::into),
            )
            .with_worktree(envelope.cwd.clone()),
        );
        decoded.set_ask(event.questions, event.ask_detail);
        decoded.set_turn_error(
            event.turn_error.map(|label| {
                super::AgentTurnError::classified(Timestamp::now(), Some(label), None)
            }),
        );
        decoded.set_final_message(event.final_message);
        if event.context {
            decoded.set_observed_context(normalize_context_observation(
                self.spec.kind,
                payload,
                &envelope,
            ));
        }
        let Some(signal) = event.signal else {
            return Ok(decoded);
        };
        let mut observation =
            AgentLifecycleObservation::new(agent_id, signal).with_worktree_from_payload(payload);
        observation.parent_agent_id = parent_agent_id;
        observation.subagent_outcome = event.subagent_outcome;
        if let Some(wire) = envelope_token_wire(payload, &envelope) {
            observation.usage = wire.into_usage_summary();
        }
        observation.launch.model = envelope.model;
        observation.launch.effort = envelope.effort;
        observation.transcript_path = envelope.transcript_path;
        if observation.worktree_path.is_none() {
            observation.worktree_path = envelope.cwd;
        }
        if event.prompt.is_some() {
            observation.task = sanitize_user_prompt(event.prompt.as_deref());
            observation.prompt = SanitizedPrompt::new(event.prompt.as_deref());
        }
        decoded.attach_lifecycle(observation);
        Ok(decoded)
    }
}

impl crate::agents::capabilities::LaunchCapability for PluginAdapter {
    fn skills_home(&self, _env: &BTreeMap<String, String>) -> Option<PathBuf> {
        None
    }

    fn probe_version(&self) -> Option<String> {
        let argv = self.manifest.probes.version.as_deref()?;
        probes::version(self.spec.kind, self.plugin_dir, argv)
    }

    fn launch_command(&self, extra_args: &[String], prompt: Option<&str>) -> Option<Vec<String>> {
        let mut argv = self.spec.launch.launch_command(extra_args, prompt)?;
        argv[0] = probes::resolve_executable(self.plugin_dir, &argv[0])
            .to_string_lossy()
            .into_owned();
        Some(argv)
    }

    fn supports_resume(&self) -> bool {
        self.manifest
            .launch
            .as_ref()
            .is_some_and(|launch| launch.resume.is_some())
    }

    fn resume_command(&self, session_id: &str, _cwd: &Path) -> Option<Vec<String>> {
        let resume = self.manifest.launch.as_ref()?.resume.as_ref()?;
        let mut argv = resume
            .iter()
            .map(|arg| arg.replace("{session_id}", session_id))
            .collect::<Vec<_>>();
        argv[0] = probes::resolve_executable(self.plugin_dir, &argv[0])
            .to_string_lossy()
            .into_owned();
        Some(argv)
    }
}

impl crate::agents::capabilities::ContextCapability for PluginAdapter {
    fn observe_context(&self, source: &str, payload: &Value) -> Option<ContextObservation> {
        let envelope = Envelope::parse("context", payload)?;
        normalize_context_observation(source, payload, &envelope)
    }
}

impl crate::agents::capabilities::AccountCapability for PluginAdapter {
    fn probe_account(&self, _login_env: &BTreeMap<String, String>) -> AccountProbe {
        let Some(argv) = self.manifest.probes.account.as_deref() else {
            return AccountProbe::LoggedOut;
        };
        probes::account(self.spec.kind, self.plugin_dir, argv)
    }

    fn probe_account_usage(
        &self,
        _login_env: &BTreeMap<String, String>,
    ) -> super::AccountUsageProbe {
        let Some(argv) = self.manifest.probes.account.as_deref() else {
            return super::AccountUsageProbe::Unsupported;
        };
        probes::account_usage(self.spec.kind, self.plugin_dir, argv)
    }
}

impl crate::agents::capabilities::SpendingCapability for PluginAdapter {
    fn transcript_files(&self, _login_env: &BTreeMap<String, String>) -> Vec<PathBuf> {
        let mut files = self
            .transcript_sources()
            .into_iter()
            .flat_map(|source| source.complete_files())
            .collect::<Vec<_>>();
        files.sort();
        files.dedup();
        files
    }

    fn spending_sources(
        &self,
        _login_env: &BTreeMap<String, String>,
    ) -> Vec<super::spending::SpendingSource> {
        if self.manifest.transcripts.is_none() || self.manifest.probes.spend.is_none() {
            return Vec::new();
        }
        self.transcript_sources()
    }

    fn parse_spend(
        &self,
        path: &Path,
        resume: Option<&SpendCursor>,
        _prices: &PriceBook,
    ) -> SpendParse {
        let Some(argv) = self.manifest.probes.spend.as_deref() else {
            return SpendParse::default();
        };
        probes::spend(self.spec.kind, self.plugin_dir, argv, path, resume)
    }
}

impl PluginAdapter {
    fn transcript_sources(&self) -> Vec<super::spending::SpendingSource> {
        self.manifest
            .transcripts
            .as_ref()
            .into_iter()
            .flat_map(|transcripts| &transcripts.globs)
            .filter_map(|pattern| spending_source_for_pattern(self.plugin_dir, pattern))
            .collect()
    }
}

impl PluginAdapter {
    fn emits(&self, event: &str) -> bool {
        self.manifest.emits.iter().any(|declared| declared == event)
    }
}

fn build_descriptor(manifest: &'static PluginManifest, plugin_dir: &'static Path) -> AgentSpec {
    let setup_doc = manifest::resolve_path(plugin_dir, &manifest.setup_doc);
    let hook_reason = leak_string(format!(
        "hook wiring is self-managed; see {}",
        setup_doc.display()
    ));
    let has = |name: &str| manifest.emits.iter().any(|event| event == name);
    let turn_lifecycle = derive_turn_lifecycle(manifest, plugin_dir);
    let native_signals = NativeLifecycleSignals {
        turn_started: has("turn_start"),
        turn_ended: has("turn_end"),
        tool_used: has("tool_use"),
        awaiting_input: has("awaiting_input"),
        compaction_ended: has("compaction_end"),
    };
    let observes_compaction = has("compaction_start") && has("compaction_end");
    let reads_live_context = manifest.capabilities.context_usage || has("context");
    let hook_install = HookInstallSupport::SelfManaged {
        reason: hook_reason,
    };
    let authoritative_account_spend = manifest.probes.spend.is_some();
    let realtime_cost_reconciliation = if has("context") {
        RealtimeCostReconciliation::Supplement
    } else {
        RealtimeCostReconciliation::None
    };
    let account_login_surface = manifest.probes.account.is_some();
    let coverage = derive_coverage(
        manifest,
        hook_reason,
        turn_lifecycle,
        observes_compaction,
        reads_live_context,
        authoritative_account_spend,
        realtime_cost_reconciliation,
    );
    let user_coverage = derive_user_coverage(manifest, turn_lifecycle, account_login_surface);
    let lifecycle_hooks = derive_lifecycle_hooks(manifest);
    let launch = manifest
        .launch
        .as_ref()
        .map_or(LaunchSpec::EMPTY, |launch| {
            let flag = |value: &Option<String>| {
                value.as_ref().map(|flag| {
                    StaticPresetMatcher::Flag(leak_slice(vec![leak_string(flag.clone())]))
                })
            };
            LaunchSpec {
                definitions: crate::agents::definition::DefinitionSpec::EMPTY,
                program: Some(leak_string(launch.bin.clone())),
                fixed_args: leak_strings(&launch.args),
                prompt: PromptStyle::PositionalAfterDoubleDash,
                resume: None,
                fork: None,
                permission: LaunchPermissionArgs {
                    ask: leak_strings(&launch.permission_args.ask),
                    auto: leak_strings(&launch.permission_args.auto),
                    yolo: leak_strings(&launch.permission_args.yolo),
                    plan: leak_strings(&launch.permission_args.plan),
                    auto_approve: if launch.permission_args.yolo.is_empty() {
                        super::AutoApproveSupport::Unsupported
                    } else {
                        super::AutoApproveSupport::RunsAsYolo
                    },
                    ..LaunchPermissionArgs::EMPTY
                },
                max_turn_flag: None,
                presets: PresetMatchers {
                    code_mode: CodeModeSwitch::Unsupported,
                    auto_compact: None,
                    model: flag(&launch.model_flag),
                    effort: flag(&launch.effort_flag),
                    system_prompt_file: flag(&launch.system_prompt_file_flag),
                    fast: FastSwitch::NONE,
                    ..PresetMatchers::EMPTY
                },
                ..LaunchSpec::EMPTY
            }
        });
    let mut emblem = emblem_from(manifest.brand.emblem.as_deref().unwrap_or_default());
    emblem.truncate(EMBLEM_ROWS);
    AgentSpec {
        tool_rules: crate::agents::skills::ToolRules::Unsupported,
        host_skills: crate::agents::skills::HostSkills::Unsupported,
        kind: leak_string(manifest.kind.clone()),
        aliases: &[],
        display_name: leak_string(manifest.display_name.clone()),
        brand: Brand {
            emblem: (!emblem.is_empty()).then(|| leak_string(emblem.join("\n"))),
            color: manifest.brand.color,
            color_rgb: manifest.brand.color_rgb.into(),
        },
        plan_label: PlanLabel::TitleCaseOnly,
        plan_capacities: None,
        expected_windows: &[],
        tools: ToolClassification {
            input_key: None,
            mutating: leak_strings(&manifest.tools.mutating),
            editing: leak_strings(&manifest.tools.editing),
            blocking: &[],
        },
        capabilities: Capabilities {
            turn_lifecycle,
            native_signals,
            observes_compaction,
            reads_live_context,
            context_reading: ContextReadingShape::Uniform(ChannelReadingShape::PluginWire),
            hook_install,
            authoritative_account_spend,
            realtime_cost_reconciliation,
            account_login_surface,
            hook_context: None,
            prompt_context: false,
            native_ask_ui: manifest.capabilities.native_ask_ui,
            permission_before_auto_review: false,
            transcript_tail_context: false,
            context_lags_compaction: false,
            lifecycle_reports_fill: false,
            registers_lazily: manifest.capabilities.registers_lazily,
            reports_start_on_resume: manifest.capabilities.reports_start_on_resume,
            local_session_discovery: LocalSessionDiscovery::Unsupported,
            daemon_hooked_sessions: false,
            transcript_origin_override: false,
            direct_account_usage: manifest.probes.account.is_some(),
            same_pane_session: super::SamePaneSessionPolicy::KeepPrimary,
            remote_control: RemoteControlCapability {
                pane_sessions: false,
                background_sessions: false,
            },
            request_start_record: RequestStartRecord::Unrecorded,
            observations: DecoderObservations {
                pre_tool_activity: true,
                current_tool: true,
                permission_tool: true,
                plan_body: true,
                plan_approval_ask: true,
                question_ask: true,
                queued_questions: true,
                live_permission_mode: false,
                session_end_reason: false,
                request_retry: false,
                native_child_lifecycle: true,
                native_child_outcome: true,
                native_child_cost: true,
                background_shells: true,
                background_scripts: true,
            },
        },
        coverage,
        user_coverage,
        lifecycle_hooks,
        default_context_window: None,
        default_model: None,
        process_names: leak_strings(&manifest.process_names),
        bin_names: leak_strings(std::slice::from_ref(&manifest.kind)),
        bin_identity: None,
        extra_bin_dirs: &[],
        thread_key: match manifest.transcripts.as_ref().map(|value| value.thread_key) {
            Some(TranscriptThreadKey::SessionDir) => ThreadKey::SessionDir,
            Some(TranscriptThreadKey::PerFile) | None => ThreadKey::PerFile,
        },
        launch,
        actions: super::ActionRecipes {
            deliver: None,
            compact: manifest
                .launch
                .as_ref()
                .and_then(|launch| launch.compact_command.as_ref())
                .map(|command| super::CompactRecipe {
                    token: leak_string(command.clone()),
                    guidance: super::CompactGuidance::Bare,
                    continuation: super::CompactContinuation::SeparatePrompt,
                    mid_turn: super::CompactMidTurn::InterruptThenCommand,
                }),
        },
    }
}

fn derive_turn_lifecycle(manifest: &PluginManifest, plugin_dir: &Path) -> TurnLifecycleReadiness {
    let has = |name: &str| manifest.emits.iter().any(|event| event == name);
    let missing_turn = ["session_start", "turn_start", "turn_end"]
        .into_iter()
        .filter(|event| !has(event))
        .collect::<Vec<_>>();
    if missing_turn.is_empty() {
        TurnLifecycleReadiness::Ready
    } else {
        let missing = missing_turn.join(", ");
        let pronoun = if missing_turn.len() == 1 {
            "it"
        } else {
            "them"
        };
        let manifest_path = plugin_dir.join("agent.toml");
        TurnLifecycleReadiness::Unavailable {
            reason: leak_string(format!(
                "missing {missing} in emits: declare and emit {pronoun} in {}",
                manifest_path.display()
            )),
        }
    }
}

fn derive_coverage(
    manifest: &PluginManifest,
    hook_reason: &'static str,
    turn_lifecycle: TurnLifecycleReadiness,
    observes_compaction: bool,
    reads_live_context: bool,
    authoritative_account_spend: bool,
    realtime_cost_reconciliation: RealtimeCostReconciliation,
) -> CoverageAnnotations {
    let has = |name: &str| manifest.emits.iter().any(|event| event == name);
    let turn_lifecycle = match turn_lifecycle {
        TurnLifecycleReadiness::Ready => ConcernCoverage::Wired {
            via: "canonical session_start/turn_start/turn_end",
        },
        TurnLifecycleReadiness::Unavailable { reason } => ConcernCoverage::Unsupported { reason },
    };
    let asks = has("awaiting_input") && manifest.capabilities.native_ask_ui;
    let subagents = manifest.capabilities.subagents && has("subagent_start") && has("subagent_end");
    CoverageAnnotations {
        turn_lifecycle,
        permission: coverage(
            asks,
            "canonical awaiting_input",
            "canonical awaiting_input with native-ask-ui not declared",
        ),
        plan_approval: coverage(
            asks,
            "canonical awaiting_input",
            "canonical awaiting_input with native-ask-ui not declared",
        ),
        user_question: coverage(
            asks,
            "canonical awaiting_input",
            "canonical awaiting_input with native-ask-ui not declared",
        ),
        answer: ConcernCoverage::Unsupported {
            reason: "plugin prompts are answered in the agent's own UI",
        },
        compaction: coverage(
            observes_compaction,
            "canonical compaction_start/compaction_end",
            "canonical compaction pair not declared",
        ),
        subagents: coverage(
            subagents,
            "canonical subagent_start/subagent_end",
            "canonical subagent pair and capability not declared",
        ),
        launch_reminders: ConcernCoverage::Unsupported {
            reason: "canonical wire declares no system-text channel",
        },
        background_parking: ConcernCoverage::Unsupported {
            reason: "canonical protocol has no background-parking signal",
        },
        background_shells: ConcernCoverage::Unsupported {
            reason: "canonical protocol has no background-shell report",
        },
        session_end: coverage(
            has("session_end"),
            "canonical session_end",
            "canonical session_end not declared",
        ),
        idle_notification: ConcernCoverage::Partial {
            via: "turn_end + stall window",
            gap: "canonical protocol has no idle notification",
        },
        context_usage: coverage(
            reads_live_context,
            "canonical context/gauge fields",
            "context usage not declared",
        ),
        realtime_cost: coverage(
            realtime_cost_reconciliation != RealtimeCostReconciliation::None,
            "canonical context total_cost_usd",
            "context event not declared",
        ),
        rich_context: coverage(
            has("context"),
            "canonical context event",
            "context event not declared",
        ),
        hook_install: ConcernCoverage::Unsupported {
            reason: hook_reason,
        },
        account_spend: coverage(
            authoritative_account_spend,
            "plugin spend probe",
            "spend probe not declared",
        ),
        tool_stats: ConcernCoverage::Unsupported {
            reason: "plugin manifest has no tool-statistics contract",
        },
        remote_control: ConcernCoverage::Unsupported {
            reason: "plugin remote control is not supported",
        },
    }
}

/// The six user-facing marks for a plugin, derived from the same manifest the
/// concern grid reads. A plugin owns its own payload detail, so the capabilities
/// whose completeness depends on what it chooses to send stay partial by
/// construction; the bundle's own docs are the authority on what it publishes.
fn derive_user_coverage(
    manifest: &PluginManifest,
    turn_lifecycle: TurnLifecycleReadiness,
    account_login_surface: bool,
) -> UserCoverage {
    let has = |name: &str| manifest.emits.iter().any(|event| event == name);
    UserCoverage {
        state: match turn_lifecycle {
            TurnLifecycleReadiness::Ready => CapabilityLevel::Full {
                note: "the plugin reports session start and every turn boundary",
            },
            TurnLifecycleReadiness::Unavailable { reason } => {
                CapabilityLevel::Unsupported { reason }
            }
        },
        live: if has("context") {
            CapabilityLevel::Partial {
                shows: "the context, token, and dollar figures the plugin publishes",
                limit: "how much detail lands depends on what the plugin sends",
            }
        } else {
            CapabilityLevel::Unsupported {
                reason: "the plugin declares no context event",
            }
        },
        history: if manifest.probes.spend.is_some() {
            CapabilityLevel::Partial {
                shows: "past sessions with the tokens and dollars its spend probe reports",
                limit: "history reaches back only as far as the plugin's own records",
            }
        } else {
            CapabilityLevel::Unsupported {
                reason: "the plugin declares no spend probe",
            }
        },
        account: if account_login_surface {
            CapabilityLevel::Partial {
                shows: "the identity and plan its account probe reports",
                limit: "usage windows depend on what the plugin sends",
            }
        } else {
            CapabilityLevel::Unsupported {
                reason: "the plugin declares no account probe",
            }
        },
        ask: if has("awaiting_input") && manifest.capabilities.native_ask_ui {
            CapabilityLevel::Partial {
                shows: "a blocked agent raises Waiting and routes you to its pane",
                limit: "the prompt stays in the agent's own UI, rimz asks stays empty",
            }
        } else {
            CapabilityLevel::Unsupported {
                reason: "the plugin declares no awaiting-input event",
            }
        },
        subagents: if manifest.capabilities.subagents
            && has("subagent_start")
            && has("subagent_end")
        {
            CapabilityLevel::Full {
                note: "children nest under the parent card as the plugin starts and stops them",
            }
        } else {
            CapabilityLevel::Unsupported {
                reason: "the plugin declares no subagent lifecycle",
            }
        },
    }
}

fn derive_lifecycle_hooks(manifest: &PluginManifest) -> LifecycleAnnotations {
    let has = |name: &str| manifest.emits.iter().any(|event| event == name);
    let native = |event: &'static str| {
        if has(event) {
            HookCoverage::Native { event }
        } else {
            HookCoverage::Absent {
                reason: "canonical event not declared",
            }
        }
    };
    LifecycleAnnotations {
        registered: native("session_start"),
        turn_started: native("turn_start"),
        turn_ended: native("turn_end"),
        tool_used: native("tool_use"),
        awaiting_input: native("awaiting_input"),
        subagent_started: native("subagent_start"),
        subagent_stopped: native("subagent_end"),
        compacting: native("compaction_start"),
        compaction_ended: native("compaction_end"),
        ended: native("session_end"),
        lost: HookCoverage::Derived {
            via: "rimz exec wrapper",
            gap: "canonical hooks do not report mux-session death",
        },
    }
}

fn coverage(wired: bool, via: &'static str, reason: &'static str) -> ConcernCoverage {
    if wired {
        ConcernCoverage::Wired { via }
    } else {
        ConcernCoverage::Unsupported { reason }
    }
}

#[derive(Default, serde::Deserialize)]
#[serde(default)]
struct PluginTokenWire {
    context_window_size: Option<u64>,
    used_percentage: Option<f64>,
    current_context_tokens: Option<u64>,
    current_usage: Option<AgentCurrentUsage>,
    session_usage: Option<AgentSessionUsage>,
}

impl PluginTokenWire {
    fn reading(&self, observed_at: Timestamp) -> Option<ContextReading> {
        let percent = self.used_percentage.and_then(normalize_plugin_percent);
        let call = self
            .current_usage
            .as_ref()
            .and_then(CallSplit::from_current_usage);
        let reading = match (
            self.current_context_tokens,
            call,
            percent.and_then(Occupancy::percent),
        ) {
            (Some(tokens), Some(call), _) => Some(ContextReading::provider_and_call(
                Occupancy::tokens(tokens),
                call,
                observed_at,
            )),
            (None, Some(call), _) => Some(ContextReading::from_call(call, observed_at)),
            (Some(tokens), None, _) => {
                let had_zero_call = tokens > 0
                    && self.current_usage.as_ref().is_some_and(|usage| {
                        usage.input_tokens.is_some()
                            || usage.cache_creation_input_tokens.is_some()
                            || usage.cache_read_input_tokens.is_some()
                    });
                Some(ContextReading::occupancy_only(
                    Occupancy::tokens(tokens),
                    if had_zero_call {
                        OccupancyMeasure::ProviderFigure
                    } else {
                        OccupancyMeasure::CallInput
                    },
                    observed_at,
                ))
            }
            (None, None, Some(pct)) => Some(ContextReading::occupancy_only(
                pct,
                OccupancyMeasure::ProviderFigure,
                observed_at,
            )),
            (None, None, None) => None,
        };
        let companion_percent = positive_window(self.context_window_size)
            .is_none()
            .then_some(percent)
            .flatten();
        reading.map(|reading| reading.with_optional_companion_percent(companion_percent))
    }

    fn into_token_usage(self, observed_at: Timestamp) -> Option<AgentTokenUsage> {
        let base = match self.reading(observed_at) {
            Some(reading) => AgentTokenUsage::from_reading(reading),
            None if self.context_window_size.is_some() || self.session_usage.is_some() => {
                AgentTokenUsage::default()
            }
            None => return None,
        };
        Some(
            base.with_context_window(self.context_window_size)
                .with_session_usage(self.session_usage),
        )
    }

    fn into_usage_summary(self) -> AgentUsageSummary {
        let base = match self.reading(Timestamp::UNIX_EPOCH) {
            Some(reading) => AgentUsageSummary::from_reading(reading),
            None => AgentUsageSummary::default(),
        };
        base.with_context_window(self.context_window_size)
    }
}

fn normalize_plugin_percent(raw: f64) -> Option<f64> {
    (raw.is_finite() && raw >= 0.0).then(|| raw.min(100.0))
}

fn envelope_token_wire(payload: &Value, envelope: &Envelope) -> Option<PluginTokenWire> {
    let used_percentage =
        payload_context_pct(payload, envelope.context_pct.map(|pct| pct.min(100) as u8))
            .map(f64::from);
    let current_context_tokens = payload_total_tokens(payload, envelope.total_tokens);
    let current_usage = (envelope.input_tokens.is_some()
        || envelope.output_tokens.is_some()
        || envelope.cache_write_input_tokens.is_some()
        || envelope.cache_read_input_tokens.is_some())
    .then_some(AgentCurrentUsage {
        input_tokens: envelope.input_tokens,
        output_tokens: envelope.output_tokens,
        cache_creation_input_tokens: envelope.cache_write_input_tokens,
        cache_read_input_tokens: envelope.cache_read_input_tokens,
    });
    let carries_tokens = envelope.context_window.is_some()
        || used_percentage.is_some()
        || current_context_tokens.is_some()
        || current_usage.is_some();
    carries_tokens.then_some(PluginTokenWire {
        context_window_size: envelope.context_window,
        used_percentage,
        current_context_tokens,
        current_usage,
        session_usage: None,
    })
}

fn normalize_context(source: &str, payload: &Value, envelope: &Envelope) -> Option<AgentContext> {
    let observed_at = Timestamp::now();
    let mut value = payload.clone();
    let object = value.as_object_mut()?;
    object.insert("source".into(), Value::String(source.to_owned()));
    object.insert(
        "observed_at".into(),
        serde_json::to_value(observed_at).ok()?,
    );
    if !object.contains_key("model_id")
        && let Some(model) = object.get("model").cloned()
    {
        object.insert("model_id".into(), model);
    }
    if !object.contains_key("cost")
        && let Some(total) = envelope.total_cost_usd
    {
        object.insert("cost".into(), json!({ "total_cost_usd": total }));
    }
    if !object.contains_key("rate_limits")
        && let Some(rate_limits) = envelope.rate_limits.as_ref()
    {
        object.insert(
            "rate_limits".into(),
            serde_json::to_value(rate_limits).ok()?,
        );
    }
    let raw_tokens = object.remove("tokens");
    object.remove("permission_mode");
    object.remove("request_retry");
    let wire = match raw_tokens {
        Some(Value::Null) => None,
        Some(tokens) => Some(serde_json::from_value::<PluginTokenWire>(tokens).ok()?),
        None => envelope_token_wire(payload, envelope),
    };
    let mut context: AgentContext = serde_json::from_value(value).ok()?;
    context.tokens = wire.and_then(|wire| wire.into_token_usage(observed_at));
    if let Some(rate_limits) = context.rate_limits.take() {
        context.rate_limits = Some(rate_limits.stamped_at(context.observed_at));
    }
    Some(context)
}

fn normalize_context_observation(
    source: &str,
    payload: &Value,
    envelope: &Envelope,
) -> Option<ContextObservation> {
    let agent_id = match resolve_root_identity(
        source,
        "context",
        envelope.agent_id.as_deref(),
        envelope.session_id.as_deref(),
    ) {
        RootIdentity::Root {
            agent_id: Some(agent_id),
        } => agent_id,
        RootIdentity::Root { agent_id: None } | RootIdentity::ForeignChild => return None,
    };
    ContextObservation::new(agent_id, normalize_context(source, payload, envelope)?)
}

fn spending_source_for_pattern(
    plugin_dir: &Path,
    pattern: &str,
) -> Option<super::spending::SpendingSource> {
    if let Some(rest) = pattern.strip_prefix("~/")
        && let Some(home) = crate::utils::env::var_os("HOME")
    {
        return spending_source_for_relative_pattern(PathBuf::from(home), rest);
    }
    let path = Path::new(pattern);
    if path.is_absolute() {
        spending_source_for_expanded_pattern(path)
    } else {
        spending_source_for_relative_pattern(plugin_dir.to_path_buf(), pattern)
    }
}

fn spending_source_for_expanded_pattern(path: &Path) -> Option<super::spending::SpendingSource> {
    let components = path.components().collect::<Vec<_>>();
    let split = components
        .iter()
        .position(|component| glob_component_has_magic(&component.as_os_str().to_string_lossy()));
    let Some(split) = split else {
        return Some(super::spending::SpendingSource::exact(path));
    };
    let root = components[..split].iter().collect::<PathBuf>();
    let relative = components[split..].iter().collect::<PathBuf>();
    let root = if root.as_os_str().is_empty() {
        PathBuf::from(".")
    } else {
        root
    };
    let relative = relative.to_str()?.to_owned();
    super::spending::SpendingSource::tree(root, relative)
        .into_iter()
        .next()
}

fn spending_source_for_relative_pattern(
    base: PathBuf,
    pattern: &str,
) -> Option<super::spending::SpendingSource> {
    let path = Path::new(pattern);
    let components = path.components().collect::<Vec<_>>();
    let split = components
        .iter()
        .position(|component| glob_component_has_magic(&component.as_os_str().to_string_lossy()));
    let Some(split) = split else {
        return Some(super::spending::SpendingSource::exact(base.join(path)));
    };
    let root = base.join(components[..split].iter().collect::<PathBuf>());
    let relative = components[split..].iter().collect::<PathBuf>();
    super::spending::SpendingSource::tree(root, relative.to_str()?.to_owned())
        .into_iter()
        .next()
}

fn glob_component_has_magic(component: &str) -> bool {
    let mut escaped = false;
    for ch in component.chars() {
        if escaped {
            escaped = false;
            continue;
        }
        if ch == '\\' {
            escaped = true;
        } else if matches!(ch, '*' | '?' | '[') {
            return true;
        }
    }
    false
}

fn unknown(event_name: &str) -> ClassifiedHook {
    debug!(
        event = event_name,
        "unknown or invalid canonical plugin event dropped"
    );
    ClassifiedHook {
        class: AgentHookClass::Unknown,
        ask_kind: None,
        event_name: event_name.to_owned(),
    }
}

fn leak_string(value: String) -> &'static str {
    Box::leak(value.into_boxed_str())
}

fn leak_strings(values: &[String]) -> &'static [&'static str] {
    leak_slice(values.iter().cloned().map(leak_string).collect())
}

fn leak_slice<T>(values: Vec<T>) -> &'static [T] {
    Box::leak(values.into_boxed_slice())
}

// Capabilities this agent has no behavior for; every method keeps its
// default from `agents::capabilities`.
impl crate::agents::capabilities::InstallationCapability for PluginAdapter {}
impl crate::agents::capabilities::RuntimeControlCapability for PluginAdapter {}
impl crate::agents::capabilities::SessionCapability for PluginAdapter {}
impl crate::agents::capabilities::TranscriptCapability for PluginAdapter {}

#[cfg(test)]
mod tests;
