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
use serde::Deserialize;
use serde_json::Value;
#[cfg(test)]
use serde_json::json;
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
use super::context::{
    AgentAccount, AgentCost, AgentCurrentUsage, AgentPullRequest, AgentSessionUsage,
    AgentTokenUsage, CacheWriteRetention,
};
use super::definition::{
    AgentSpec, Brand, Capabilities, DecoderObservations, HookInstallSupport, LaunchPermissionArgs,
    LaunchSpec, LocalSessionDiscovery, NativeLifecycleSignals, PlanLabel, PresetMatchers,
    PromptStyle, RealtimeCostReconciliation, RemoteControlCapability, RequestStartRecord,
    StaticPresetMatcher, ThreadKey, ToolClassification, TurnLifecycleReadiness,
};
use super::observation::{AgentUsageSummary, payload_total_tokens};
use super::spending::{SpendCursor, SpendParse};
use super::{
    AgentContext, AgentHookClass, AgentLifecycleObservation, ClassifiedHook, ContextObservation,
    HookOutput, HookRouting, PriceBook, Result, RootIdentity, SanitizedPrompt, SubagentIdentity,
    resolve_root_identity, resolve_subagent_identity,
};
#[cfg(test)]
use super::{PresetArgMatcher, PresetField};
use crate::agents::emblems::{EMBLEM_ROWS, emblem_from};

pub use check::{PluginCheckReport, ProbeCheckStatus, ReplayCheckReport, check_from_root};
pub use load::{load_from_root, loaded, plugins_root};
pub use manifest::valid_kind;

struct PluginAdapter {
    manifest: &'static PluginManifest,
    plugin_dir: &'static Path,
    spec: &'static AgentSpec,
}

fn build_adapter(manifest: PluginManifest, plugin_dir: PathBuf) -> &'static PluginAdapter {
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
            debug!(
                event = event_name,
                "unknown or invalid canonical plugin event dropped"
            );
            return Ok(HookOutput::new(ClassifiedHook {
                class: AgentHookClass::Unknown,
                ask_kind: None,
                event_name: event_name.to_owned(),
            }));
        };
        if !self.manifest.emits(event_name) {
            warn_undeclared_once(self.spec.kind, event_name);
        }
        let event = envelope.event.normalize(&self.spec.tools);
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
        let trimmed_agent_id = envelope
            .agent_id
            .as_deref()
            .and_then(super::non_empty_trimmed);
        let trimmed_session_id = envelope
            .session_id
            .as_deref()
            .and_then(super::non_empty_trimmed);
        let worktree_path = payload
            .get("worktree_path")
            .and_then(Value::as_str)
            .and_then(super::non_empty_trimmed)
            .or_else(|| envelope.cwd.as_deref().and_then(super::non_empty_trimmed));
        decoded.set_policy(event.progress, event.session_ended);
        decoded.set_routing(
            HookRouting::split(
                trimmed_agent_id
                    .or_else(|| trimmed_session_id.clone())
                    .map(Into::into),
                trimmed_session_id.map(Into::into),
            )
            .with_worktree(worktree_path.clone()),
        );
        let ask_detail = event
            .questions
            .first()
            .map(|question| question.question.clone());
        decoded.set_ask(event.questions, ask_detail);
        decoded.set_turn_error(
            event.turn_error.map(|label| {
                super::AgentTurnError::classified(Timestamp::now(), Some(label), None)
            }),
        );
        decoded.set_final_message(event.final_message);
        if event.context {
            decoded.set_observed_context(agent_id.and_then(|agent_id| {
                ContextObservation::new(
                    agent_id,
                    normalize_context(self.spec.kind, payload, &envelope)?,
                )
            }));
            return Ok(decoded);
        }
        let Some(signal) = event.signal else {
            return Ok(decoded);
        };
        let mut observation = AgentLifecycleObservation::new(agent_id, signal);
        observation.parent_agent_id = parent_agent_id;
        observation.subagent_outcome = event.subagent_outcome;
        if let Some(wire) = envelope_token_wire(payload, &envelope) {
            observation.usage = wire.into_usage_summary();
        }
        observation.launch.model = envelope.model.as_deref().and_then(super::non_empty_trimmed);
        observation.launch.effort = envelope
            .effort
            .as_deref()
            .and_then(super::non_empty_trimmed);
        observation.transcript_path = envelope
            .transcript_path
            .as_deref()
            .and_then(super::non_empty_trimmed);
        observation.worktree_path = worktree_path;
        observation.worktree_branch = payload
            .get("worktree_branch")
            .and_then(Value::as_str)
            .and_then(super::non_empty_trimmed);
        if let Some(prompt) = SanitizedPrompt::new(event.prompt.as_deref()) {
            observation.task = Some((*prompt).to_owned());
            observation.prompt = Some(prompt);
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
        self.probe(argv).version()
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
        let RootIdentity::Root {
            agent_id: Some(agent_id),
        } = resolve_root_identity(
            source,
            "context",
            envelope.agent_id.as_deref(),
            envelope.session_id.as_deref(),
        )
        else {
            return None;
        };
        ContextObservation::new(agent_id, normalize_context(source, payload, &envelope)?)
    }
}

impl crate::agents::capabilities::AccountCapability for PluginAdapter {
    fn probe_account(&self, _login_env: &BTreeMap<String, String>) -> AccountProbe {
        let Some(argv) = self.manifest.probes.account.as_deref() else {
            return AccountProbe::LoggedOut;
        };
        self.probe(argv).account()
    }

    fn probe_account_usage(
        &self,
        _login_env: &BTreeMap<String, String>,
    ) -> super::AccountUsageProbe {
        let Some(argv) = self.manifest.probes.account.as_deref() else {
            return super::AccountUsageProbe::Unsupported;
        };
        self.probe(argv).account_usage()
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
        self.probe(argv).spend(path, resume)
    }
}

impl PluginAdapter {
    fn probe<'a>(&self, argv: &'a [String]) -> probes::Probe<'a> {
        probes::Probe::new(self.spec.kind, self.plugin_dir, argv)
    }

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

fn build_descriptor(manifest: &'static PluginManifest, plugin_dir: &'static Path) -> AgentSpec {
    let setup_doc = plugin_dir.join(&manifest.setup_doc);
    let hook_reason = leak_string(format!(
        "hook wiring is self-managed; see {}",
        setup_doc.display()
    ));
    let capabilities = Capabilities {
        turn_lifecycle: derive_turn_lifecycle(manifest, plugin_dir),
        native_signals: NativeLifecycleSignals {
            turn_started: manifest.emits("turn_start"),
            turn_ended: manifest.emits("turn_end"),
            tool_used: manifest.emits("tool_use"),
            awaiting_input: manifest.emits("awaiting_input"),
            compaction_ended: manifest.emits("compaction_end"),
        },
        observes_compaction: manifest.emits("compaction_start") && manifest.emits("compaction_end"),
        reads_live_context: manifest.capabilities.context_usage || manifest.emits("context"),
        context_reading: ContextReadingShape::Uniform(ChannelReadingShape::PluginWire),
        hook_install: HookInstallSupport::SelfManaged {
            reason: hook_reason,
        },
        authoritative_account_spend: manifest.probes.spend.is_some(),
        realtime_cost_reconciliation: if manifest.emits("context") {
            RealtimeCostReconciliation::Supplement
        } else {
            RealtimeCostReconciliation::None
        },
        account_login_surface: manifest.probes.account.is_some(),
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
        allows_scenario_set_model: manifest.emits("context"),
        observations: DecoderObservations {
            pre_tool_activity: true,
            current_tool: true,
            permission_tool: true,
            plan_body: true,
            plan_approval_ask: true,
            question_ask: manifest.emits("awaiting_input") && manifest.capabilities.native_ask_ui,
            queued_questions: true,
            live_permission_mode: false,
            session_end_reason: false,
            request_retry: false,
            native_child_lifecycle: manifest.capabilities.subagents
                && manifest.emits("subagent_start")
                && manifest.emits("subagent_end"),
            native_child_outcome: true,
            native_child_cost: true,
            background_shells: true,
            background_scripts: true,
        },
    };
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
                program: Some(leak_string(launch.bin.clone())),
                fixed_args: leak_strings(&launch.args),
                prompt: PromptStyle::PositionalAfterDoubleDash,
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
                presets: PresetMatchers {
                    model: flag(&launch.model_flag),
                    effort: flag(&launch.effort_flag),
                    system_prompt_file: flag(&launch.system_prompt_file_flag),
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
        capabilities,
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
    let missing_turn = ["session_start", "turn_start", "turn_end"]
        .into_iter()
        .filter(|event| !manifest.emits(event))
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
    let used_percentage = envelope
        .context_pct
        .or_else(|| payload.get("context_window_pct").and_then(Value::as_u64))
        .map(|pct| f64::from(pct.min(100) as u8));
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

#[derive(Default, serde::Deserialize)]
#[serde(default)]
struct PluginContextWire {
    session_name: Option<String>,
    session_preview: Option<String>,
    model_id: Option<String>,
    model_display_name: Option<String>,
    model_provider: Option<String>,
    sub_provider: Option<String>,
    effort: Option<String>,
    fast: Option<bool>,
    thinking_enabled: Option<bool>,
    output_style: Option<String>,
    vim_mode: Option<String>,
    agent_version: Option<String>,
    exceeds_200k_tokens: Option<bool>,
    cost: Option<AgentCost>,
    last_cache_write: Option<CacheWriteRetention>,
    pr: Option<AgentPullRequest>,
    account: Option<AgentAccount>,
}

fn normalize_context(source: &str, payload: &Value, envelope: &Envelope) -> Option<AgentContext> {
    let observed_at = Timestamp::now();
    let object = payload.as_object()?;
    let wire = PluginContextWire::deserialize(payload).ok()?;
    let model_id = wire
        .model_id
        .as_deref()
        .and_then(super::non_empty_trimmed)
        .or_else(|| envelope.model.as_deref().and_then(super::non_empty_trimmed));
    let cost = wire.cost.or_else(|| {
        envelope.total_cost_usd.map(|total_cost_usd| AgentCost {
            total_cost_usd: Some(total_cost_usd),
            ..AgentCost::default()
        })
    });
    let token_wire = match object.get("tokens") {
        None | Some(Value::Null) => envelope_token_wire(payload, envelope),
        Some(tokens) => Some(PluginTokenWire::deserialize(tokens).ok()?),
    };
    let mut context = AgentContext::new(source, observed_at);
    context.session_name = wire.session_name;
    context.session_preview = wire.session_preview;
    context.model_id = model_id;
    context.model_display_name = wire.model_display_name;
    context.model_provider = wire.model_provider;
    context.sub_provider = wire.sub_provider;
    context.effort = wire.effort.as_deref().and_then(super::non_empty_trimmed);
    context.fast = wire.fast;
    context.thinking_enabled = wire.thinking_enabled;
    context.output_style = wire.output_style;
    context.vim_mode = wire.vim_mode;
    context.agent_version = wire.agent_version;
    context.exceeds_200k_tokens = wire.exceeds_200k_tokens;
    context.cost = cost;
    context.last_cache_write = wire.last_cache_write;
    context.tokens = token_wire.and_then(|wire| wire.into_token_usage(observed_at));
    context.rate_limits = envelope
        .rate_limits
        .as_ref()
        .map(|rate_limits| rate_limits.clone().stamped_at(observed_at));
    context.pr = wire.pr;
    context.account = wire.account;
    Some(context)
}

fn spending_source_for_pattern(
    plugin_dir: &Path,
    pattern: &str,
) -> Option<super::spending::SpendingSource> {
    let (base, pattern) = if let Some(rest) = pattern.strip_prefix("~/")
        && let Some(home) = crate::utils::env::var_os("HOME")
    {
        (PathBuf::from(home), rest)
    } else {
        (plugin_dir.to_path_buf(), pattern)
    };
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

fn leak_string(value: String) -> &'static str {
    Box::leak(value.into_boxed_str())
}

fn leak_strings(values: &[String]) -> &'static [&'static str] {
    leak_slice(values.iter().cloned().map(leak_string).collect())
}

fn leak_slice<T>(values: Vec<T>) -> &'static [T] {
    Box::leak(values.into_boxed_slice())
}

impl crate::agents::capabilities::InstallationCapability for PluginAdapter {}
impl crate::agents::capabilities::RuntimeControlCapability for PluginAdapter {}
impl crate::agents::capabilities::SessionCapability for PluginAdapter {}
impl crate::agents::capabilities::TranscriptCapability for PluginAdapter {}

#[cfg(test)]
mod tests;
