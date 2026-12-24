use std::fs;

use serde_json::json;
use tempfile::TempDir;

use super::*;
use crate::agents::AskKind;
use crate::agents::capabilities::*;
use crate::agents::lifecycle::LifecycleSignalKind;

fn adapter() -> &'static PluginAdapter {
    let root = TempDir::new().unwrap();
    let root = root.keep();
    let dir = root.join("testbot");
    fs::create_dir(&dir).unwrap();
    fs::write(dir.join("README.md"), "setup").unwrap();
    let manifest = PluginManifest::parse(
        &dir.join("agent.toml"),
        crate::agents::registry::TEST_FULL_PLUGIN_MANIFEST,
    )
    .unwrap();
    build_adapter(manifest, dir)
}

fn minimal_adapter() -> &'static PluginAdapter {
    let root = TempDir::new().unwrap();
    let root = root.keep();
    let dir = root.join("minimalbot");
    fs::create_dir(&dir).unwrap();
    fs::write(dir.join("README.md"), "setup").unwrap();
    let manifest = PluginManifest::parse(
        &dir.join("agent.toml"),
        crate::agents::registry::TEST_MINIMAL_PLUGIN_MANIFEST,
    )
    .unwrap();
    build_adapter(manifest, dir)
}

#[test]
fn soft_compact_participation_follows_the_plugin_manifest() {
    use crate::agents::registry::soft_compact_skip;
    use crate::agents::{AgentDefinition, SoftCompactSkip};

    let adapter = adapter();
    for (emits, command, expected) in [
        (
            vec!["context"],
            Some("/compact"),
            Some(SoftCompactSkip::NoCompactionSignal),
        ),
        (
            vec!["compaction_start", "compaction_end"],
            Some("/compact"),
            Some(SoftCompactSkip::NoLiveContextReading),
        ),
        (
            vec!["context", "compaction_start", "compaction_end"],
            None,
            Some(SoftCompactSkip::NoCompactCommand),
        ),
        (
            vec!["context", "compaction_start", "compaction_end"],
            Some("/compact"),
            Some(SoftCompactSkip::NoTurnStartHook),
        ),
        (
            vec![
                "turn_start",
                "context",
                "compaction_start",
                "compaction_end",
            ],
            Some("/compact"),
            None,
        ),
    ] {
        let mut manifest = adapter.manifest.clone();
        manifest.emits = emits.into_iter().map(str::to_owned).collect();
        manifest.launch.as_mut().unwrap().compact_command = command.map(str::to_owned);
        let plugin = build_adapter(manifest, adapter.plugin_dir.to_path_buf());
        let def = AgentDefinition::new(plugin);
        assert_eq!(soft_compact_skip(&def), expected);
        assert_eq!(
            crate::agents::auto_compact_enforcer(&def),
            None,
            "a plugin's message keys were never checked against its agent"
        );
        match command {
            Some(token) => {
                let recipe = match def.plan_compact(crate::agents::CompactRequest::Plain) {
                    crate::agents::ActionPlan::Available(recipe) => recipe,
                    other => panic!("expected plugin Plain Available, got {other:?}"),
                };
                assert_eq!(recipe.token, token);
                assert_eq!(recipe.guidance, crate::agents::CompactGuidance::Bare);
                assert_eq!(
                    recipe.continuation,
                    crate::agents::CompactContinuation::SeparatePrompt
                );
                assert_eq!(
                    recipe.mid_turn,
                    crate::agents::CompactMidTurn::InterruptThenCommand
                );
                assert_eq!(recipe.render("ignored guidance"), token);
                assert_eq!(
                    def.plan_compact(crate::agents::CompactRequest::Guided),
                    crate::agents::ActionPlan::Unsupported
                );
            }
            None => {
                assert_eq!(
                    def.plan_compact(crate::agents::CompactRequest::Plain),
                    crate::agents::ActionPlan::Unsupported
                );
                assert_eq!(
                    def.plan_compact(crate::agents::CompactRequest::Guided),
                    crate::agents::ActionPlan::Unsupported
                );
            }
        }
    }
}

#[test]
fn an_empty_plugin_emblem_leaves_the_shared_fallback() {
    use crate::agents::capabilities::CoreCapability as _;

    let adapter = minimal_adapter();
    for (emblem, expected) in [("", None), ("\n\n", None), (" x ", Some(" x "))] {
        let mut manifest = adapter.manifest.clone();
        manifest.brand.emblem = Some(emblem.to_owned());
        let plugin = build_adapter(manifest, adapter.plugin_dir.to_path_buf());
        assert_eq!(plugin.spec().brand.emblem, expected, "{emblem:?}");
    }
}

#[test]
fn a_tall_plugin_emblem_keeps_its_first_four_rows() {
    use crate::agents::capabilities::CoreCapability as _;

    let adapter = minimal_adapter();
    for emblem in ["a\n\n c\nd", "a\n\n c\nd\ne\nf", "\na\n\n c\nd\ne\n"] {
        let mut manifest = adapter.manifest.clone();
        manifest.brand.emblem = Some(emblem.to_owned());
        let plugin = build_adapter(manifest, adapter.plugin_dir.to_path_buf());
        assert_eq!(plugin.spec().brand.emblem, Some("a\n\n c\nd"), "{emblem:?}");
    }
}

fn account_adapter(marker: &Path) -> &'static PluginAdapter {
    let root = TempDir::new().unwrap();
    let root = root.keep();
    let dir = root.join("accountbot");
    fs::create_dir(&dir).unwrap();
    fs::write(dir.join("README.md"), "setup").unwrap();
    let manifest = PluginManifest::parse(
        &dir.join("agent.toml"),
        &format!(
            r#"protocol = 1
kind = "accountbot"
display-name = "Account Bot"
process-names = ["accountbot"]
emits = ["session_start"]
setup-doc = "README.md"
[probes]
account = ["sh", "-c", "touch {}; printf '{{}}'"]
"#,
            marker.display()
        ),
    )
    .unwrap();
    build_adapter(manifest, dir)
}

fn transcript_adapter(with_spend: bool) -> &'static PluginAdapter {
    let root = TempDir::new().unwrap();
    let root = root.keep();
    let dir = root.join(if with_spend {
        "spendbot"
    } else {
        "transcriptbot"
    });
    fs::create_dir(&dir).unwrap();
    fs::create_dir_all(dir.join("history/archive")).unwrap();
    fs::write(dir.join("README.md"), "setup").unwrap();
    fs::write(dir.join("history/archive/session.jsonl"), "{}\n").unwrap();
    let probe = if with_spend {
        "[probes]\nspend = [\"sh\", \"-c\", \"printf '{}'\"]\n"
    } else {
        ""
    };
    let manifest = PluginManifest::parse(
        &dir.join("agent.toml"),
        &format!(
            r#"protocol = 1
kind = "{}"
display-name = "Transcript Bot"
process-names = ["transcriptbot"]
emits = ["session_start"]
setup-doc = "README.md"
[transcripts]
globs = ["history/**/*.jsonl"]
{probe}"#,
            if with_spend {
                "spendbot"
            } else {
                "transcriptbot"
            },
        ),
    )
    .unwrap();
    build_adapter(manifest, dir)
}

fn payload(event: &str) -> Value {
    json!({
        "protocol": 1,
        "hook_event_name": event,
        "session_id": "root",
        "model": "model-1",
        "context_pct": 42
    })
}

#[test]
fn an_errored_turn_end_classes_its_marker_from_the_error_text() {
    use crate::agents::TurnErrorClass;

    let adapter = adapter();
    for (message, class) in [
        ("API Error: Overloaded", TurnErrorClass::PausedOverloaded),
        ("Rate limit exceeded", TurnErrorClass::PausedRateLimit),
        ("invalid tool schema", TurnErrorClass::Failed),
    ] {
        let mut value = payload("turn_end");
        value["errored"] = json!(true);
        value["error_message"] = json!(message);
        let decoded = adapter
            .decode_hook("turn_end", &value, &BTreeMap::new())
            .expect("test hook decodes");
        let marker = decoded.turn_error().expect("errored turn end marker");
        assert_eq!(
            (marker.class, marker.label.as_deref()),
            (class, Some(message)),
            "{message}"
        );
    }
}

#[test]
fn maps_every_canonical_lifecycle_event() {
    let adapter = adapter();
    let cases = [
        ("session_start", LifecycleSignalKind::Registered),
        ("turn_start", LifecycleSignalKind::TurnStarted),
        ("turn_end", LifecycleSignalKind::TurnEnded),
        ("tool_use", LifecycleSignalKind::ToolUsed),
        ("awaiting_input", LifecycleSignalKind::AwaitingInput),
        ("compaction_start", LifecycleSignalKind::Compacting),
        ("compaction_end", LifecycleSignalKind::CompactionEnded),
        ("session_end", LifecycleSignalKind::Ended),
    ];
    for (event, signal) in cases {
        let mut value = payload(event);
        if event == "awaiting_input" {
            value["ask"] = json!("question");
        }
        assert_eq!(
            adapter
                .decode_hook(event, &value, &BTreeMap::new())
                .expect("test hook decodes")
                .lifecycle()
                .unwrap()
                .signal
                .kind(),
            signal,
            "{event}"
        );
    }

    let mut child = payload("subagent_start");
    child["agent_id"] = json!("child");
    let observed = adapter
        .decode_hook("subagent_start", &child, &BTreeMap::new())
        .expect("test hook decodes")
        .lifecycle()
        .cloned()
        .unwrap();
    assert_eq!(observed.signal.kind(), LifecycleSignalKind::SubagentStarted);
    assert_eq!(observed.agent_id.as_deref(), Some("child"));
    assert_eq!(observed.parent_agent_id.as_deref(), Some("root"));

    let mut child_end = payload("subagent_end");
    child_end["agent_id"] = json!("child");
    assert_eq!(
        adapter
            .decode_hook("subagent_end", &child_end, &BTreeMap::new())
            .expect("test hook decodes")
            .lifecycle()
            .unwrap()
            .signal
            .kind(),
        LifecycleSignalKind::SubagentStopped
    );
}

#[test]
fn a_dropped_child_event_carries_nothing_that_reaches_its_parent() {
    let adapter = adapter();
    for (event, agent_id, field) in [
        ("tool_use", "child", ("tool_name", "write")),
        ("awaiting_input", "child", ("ask", "question")),
        ("turn_end", "child", ("final_message", "done")),
        ("session_end", "child", ("reason", "exit")),
        ("context", "child", ("model", "model-1")),
        ("subagent_start", "root", ("model", "model-1")),
    ] {
        let mut value = payload(event);
        value["agent_id"] = json!(agent_id);
        value[field.0] = json!(field.1);
        let decoded = adapter
            .decode_hook(event, &value, &BTreeMap::new())
            .expect("test hook decodes");
        assert_eq!(decoded.lifecycle(), None, "{event}");
        assert_eq!(decoded.event_agent_id(), None, "{event}");
        assert_eq!(decoded.context_agent_id(), None, "{event}");
        assert_eq!(decoded.observed_context(), None, "{event}");
        assert_eq!(decoded.final_message(), None, "{event}");
        assert!(decoded.questions().is_empty(), "{event}");
        assert!(!decoded.records_progress(), "{event}");
        assert!(!decoded.ends_session(), "{event}");
    }
}

#[test]
fn historical_discovery_requires_transcripts_and_spend_probe() {
    let transcript_only = transcript_adapter(false);
    assert_eq!(
        transcript_only
            .transcript_files(&std::collections::BTreeMap::new())
            .len(),
        1
    );
    assert!(
        transcript_only
            .spending_sources(&std::collections::BTreeMap::new())
            .is_empty()
    );
    assert_eq!(
        transcript_adapter(true)
            .spending_sources(&std::collections::BTreeMap::new())
            .len(),
        1
    );
}

#[test]
fn classifies_asks_and_rejects_malformed_or_unknown_events() {
    let adapter = adapter();
    let mut ask = payload("awaiting_input");
    ask["ask"] = json!("permission");
    let decoded = adapter
        .decode_hook("awaiting_input", &ask, &BTreeMap::new())
        .expect("test hook decodes");
    assert_eq!(decoded.class(), AgentHookClass::AwaitingUser);
    assert_eq!(decoded.ask_kind(), Some(AskKind::Permission));
    assert_eq!(decoded.event_name(), "awaiting_input");
    assert_eq!(
        adapter
            .decode_hook("future", &payload("future"), &BTreeMap::new())
            .expect("test hook decodes")
            .class(),
        AgentHookClass::Unknown
    );
    assert_eq!(
        adapter
            .decode_hook(
                "turn_end",
                &json!({ "protocol": 2, "hook_event_name": "turn_end" }),
                &BTreeMap::new(),
            )
            .expect("test hook decodes")
            .class(),
        AgentHookClass::Unknown
    );
    assert!(
        adapter
            .decode_hook("turn_end", &json!({}), &BTreeMap::new())
            .expect("test hook decodes")
            .lifecycle()
            .is_none()
    );
    assert_eq!(
        adapter
            .decode_hook("awaiting_input", &Value::Null, &BTreeMap::new())
            .expect("test hook decodes")
            .json_reply(),
        None
    );
}

#[test]
fn undeclared_canonical_events_still_ingest() {
    let adapter = minimal_adapter();
    let turn = payload("turn_start");
    assert_eq!(
        adapter
            .decode_hook("turn_start", &turn, &BTreeMap::new())
            .expect("test hook decodes")
            .class(),
        AgentHookClass::Lifecycle
    );
    assert_eq!(
        adapter
            .decode_hook("turn_start", &turn, &BTreeMap::new())
            .expect("test hook decodes")
            .lifecycle()
            .unwrap()
            .signal
            .kind(),
        LifecycleSignalKind::TurnStarted
    );
    assert!(
        adapter
            .observe_context("minimalbot", &payload("context"))
            .is_some()
    );
    assert!(!adapter.spec().capabilities.native_signals.turn_started);
    assert!(!adapter.spec().capabilities.reads_live_context);
    assert_eq!(
        adapter.spec().capabilities.realtime_cost_reconciliation,
        RealtimeCostReconciliation::None
    );
}

#[test]
fn account_usage_support_discovery_does_not_execute_probe() {
    let root = TempDir::new().unwrap();
    let marker = root.path().join("probe-ran");
    let adapter = account_adapter(&marker);
    assert!(adapter.spec().capabilities.direct_account_usage);
    assert!(!marker.exists());
}

#[test]
fn renders_launch_resume_and_presets() {
    let adapter = adapter();
    assert_eq!(
        adapter.skills_home(&std::collections::BTreeMap::from([(
            "HOME".into(),
            "/fixture/home".into()
        )])),
        None
    );
    assert_eq!(adapter.manual_skill(), ManualSkill::Unsupported);
    assert_eq!(
        adapter.config_home(&std::collections::BTreeMap::from([(
            "HOME".into(),
            "/fixture/home".into()
        )])),
        None
    );
    assert_eq!(
        adapter.launch_command(&["--extra".into()], Some("hello")),
        Some(vec![
            "testbot".into(),
            "--interactive".into(),
            "--extra".into(),
            "--".into(),
            "hello".into()
        ])
    );
    assert_eq!(
        adapter.resume_command("sess-1", Path::new(".")),
        Some(vec!["testbot".into(), "--resume".into(), "sess-1".into()])
    );
    assert_eq!(
        adapter
            .spec()
            .render_preset(&LaunchPreset {
                model: Some("m".into()),
                effort: Some("high".into()),
                ..LaunchPreset::default()
            })
            .unwrap(),
        vec!["--model", "m", "--effort", "high"]
    );
    assert_eq!(
        adapter.spec().launch.preset_arg_matcher(PresetField::Model),
        Some(PresetArgMatcher::Flag(vec!["--model".into()]))
    );
    assert_eq!(
        adapter
            .spec()
            .launch
            .preset_arg_matcher(PresetField::Effort),
        Some(PresetArgMatcher::Flag(vec!["--effort".into()]))
    );
}

#[test]
fn derives_typed_capabilities_from_manifest() {
    let spec = adapter().spec();
    let caps = &spec.capabilities;
    assert_eq!(caps.turn_lifecycle, TurnLifecycleReadiness::Ready);
    assert_eq!(
        caps.native_signals,
        NativeLifecycleSignals {
            turn_started: true,
            turn_ended: true,
            tool_used: true,
            awaiting_input: true,
            compaction_ended: true,
        }
    );
    assert!(caps.observes_compaction);
    assert!(caps.reads_live_context);
    assert_eq!(
        caps.realtime_cost_reconciliation,
        RealtimeCostReconciliation::Supplement
    );
    assert!(caps.allows_scenario_set_model);
    assert!(caps.observations.question_ask);
    assert!(caps.observations.native_child_lifecycle);
    assert!(!spec.has_wired_hook_install());

    let minimal = minimal_adapter();
    let expected_minimal = format!(
        "missing turn_start, turn_end in emits: declare and emit them in {}",
        minimal.plugin_dir.join("agent.toml").display()
    );
    match minimal.spec().capabilities.turn_lifecycle {
        TurnLifecycleReadiness::Unavailable { reason } => assert_eq!(reason, expected_minimal),
        other => panic!("expected unavailable turn_lifecycle, got {other:?}"),
    }

    let mut start_only_manifest = minimal.manifest.clone();
    start_only_manifest.emits = vec!["session_start".into(), "turn_start".into()];
    let start_only = build_adapter(start_only_manifest, minimal.plugin_dir.to_path_buf());
    let expected_start_only = format!(
        "missing turn_end in emits: declare and emit it in {}",
        start_only.plugin_dir.join("agent.toml").display()
    );
    match start_only.spec().capabilities.turn_lifecycle {
        TurnLifecycleReadiness::Unavailable { reason } => assert_eq!(reason, expected_start_only),
        other => panic!("expected unavailable turn_lifecycle, got {other:?}"),
    }
}

#[test]
fn context_event_stamps_source_and_observation_time() {
    let adapter = adapter();
    let mut value = payload("context");
    value["total_cost_usd"] = json!(1.25);
    let observation = adapter.observe_context("testbot", &value).unwrap();
    assert_eq!(observation.agent_id.as_str(), "root");
    let context = observation.context;
    assert_eq!(context.source, "testbot");
    assert_eq!(context.model_id.as_deref(), Some("model-1"));
    assert_eq!(
        context.cost.and_then(|cost| cost.total_cost_usd),
        Some(1.25)
    );
}

#[test]
fn hook_install_and_uninstall_report_self_managed_setup_doc() {
    let adapter = adapter();
    let expected = format!(
        "hook wiring is self-managed; see {}",
        adapter.plugin_dir.join("README.md").display()
    );
    let env = BTreeMap::new();

    for result in [
        adapter
            .install_hooks(&env, Default::default())
            .expect_err("install_hooks should refuse"),
        adapter
            .preview_hook_install(&env, Default::default())
            .expect_err("preview_hook_install should refuse"),
        adapter
            .uninstall_hooks(&env)
            .expect_err("uninstall_hooks should refuse"),
    ] {
        match result {
            crate::agents::AgentErr::Install { agent, reason } => {
                assert_eq!(agent, "testbot");
                assert_eq!(reason, expected);
            }
            other => panic!("expected AgentErr::Install, got {other:?}"),
        }
    }
}

#[test]
fn hook_install_capabilities_pin_every_builtin_and_plugins() {
    let builtins: Vec<_> = crate::agents::all_definitions().collect();
    assert_eq!(builtins.len(), 18);

    let mut actual: Vec<_> = builtins
        .iter()
        .map(|definition| {
            let spec = definition.spec();
            (
                spec.kind,
                definition.managed_integration().is_some(),
                spec.has_wired_hook_install(),
                spec.hook_install_failure_detail(),
            )
        })
        .collect();
    actual.sort_unstable_by_key(|(kind, _, _, _)| *kind);
    let expected = [
        "amp",
        "antigravity",
        "claude",
        "codex",
        "copilot",
        "deepseek",
        "droid",
        "grok",
        "hermes",
        "kimi",
        "kiro",
        "minimax",
        "muse",
        "omp",
        "opencode",
        "pi",
        "qoder",
        "qwen",
    ]
    .map(|kind| (kind, true, true, None));
    assert_eq!(actual, expected);

    let env = BTreeMap::new();
    let guard = crate::agents::registry::overlay_standard_test_plugins();
    for kind in ["testbot", "minimalbot"] {
        let plugin = crate::agents::definition_by_kind(kind).unwrap();
        let expected = format!(
            "hook wiring is self-managed; see {}",
            guard.root().join(kind).join("README.md").display()
        );
        assert!(plugin.managed_integration().is_none(), "{kind}");
        for err in [
            plugin
                .install_hooks(&env, Default::default())
                .expect_err("install_hooks must refuse"),
            plugin
                .preview_hook_install(&env, Default::default())
                .expect_err("preview_hook_install must refuse"),
            plugin
                .uninstall_hooks(&env)
                .expect_err("uninstall_hooks must refuse"),
        ] {
            match err {
                crate::agents::AgentErr::Install { agent, reason } => {
                    assert_eq!(agent, kind);
                    assert_eq!(reason, expected);
                }
                other => panic!("expected AgentErr::Install for {kind}, got {other:?}"),
            }
        }
    }
}

#[test]
fn action_report_follows_plugin_manifest_capabilities() {
    use crate::agents::AgentDefinition;
    use crate::agents::action_report::{
        ActionFamily, ActionSupport, ActionVariant, UnsupportedReason, action_report,
    };

    let expected_report = |available: &[ActionVariant]| -> Vec<(ActionVariant, ActionSupport)> {
        ActionVariant::ALL
            .into_iter()
            .map(|variant| {
                let support = if available.contains(&variant) {
                    ActionSupport::Available
                } else {
                    match variant.family() {
                        ActionFamily::Deliver => {
                            ActionSupport::Unsupported(UnsupportedReason::UnverifiedFallback)
                        }
                        ActionFamily::NativeChild | ActionFamily::BackgroundTask => {
                            ActionSupport::Unsupported(UnsupportedReason::NoRequestPath)
                        }
                        ActionFamily::Compact
                        | ActionFamily::InjectContext
                        | ActionFamily::Answer
                        | ActionFamily::LaunchSettings
                        | ActionFamily::IntegrationSetup
                        | ActionFamily::CreditRedemption => {
                            ActionSupport::Unsupported(UnsupportedReason::AdapterUnsupported)
                        }
                    }
                };
                (variant, support)
            })
            .collect()
    };

    let launchable = adapter();
    let launchable_def = AgentDefinition::new(launchable);

    let mut no_compact_manifest = launchable.manifest.clone();
    no_compact_manifest
        .launch
        .as_mut()
        .expect("launchable manifest has [launch]")
        .compact_command = None;
    let no_compact = build_adapter(no_compact_manifest, launchable.plugin_dir.to_path_buf());
    let no_compact_def = AgentDefinition::new(no_compact);

    let minimal_def = AgentDefinition::new(minimal_adapter());

    let cases: [(&str, &AgentDefinition, &[ActionVariant]); 3] = [
        (
            "launchable manifest",
            &launchable_def,
            &[
                ActionVariant::CompactPlain,
                ActionVariant::LaunchModel,
                ActionVariant::LaunchEffort,
                ActionVariant::LaunchResume,
            ],
        ),
        (
            "launchable manifest without compact-command",
            &no_compact_def,
            &[
                ActionVariant::LaunchModel,
                ActionVariant::LaunchEffort,
                ActionVariant::LaunchResume,
            ],
        ),
        ("minimal manifest without [launch]", &minimal_def, &[]),
    ];

    let actual: Vec<_> = cases
        .iter()
        .map(|(label, def, _)| (*label, action_report(def)))
        .collect();
    let expected: Vec<_> = cases
        .iter()
        .map(|(label, _, available)| (*label, expected_report(available)))
        .collect();
    assert_eq!(actual, expected);
}

#[test]
fn preflight_hooks_turn_lifecycle_pins_plugin_fixtures() {
    use crate::agents::{AgentDefinition, HookPreflightErr, TurnLifecycleNeed, preflight_hooks};

    let full = AgentDefinition::new(adapter());
    let minimal_plugin = minimal_adapter();
    let minimal = AgentDefinition::new(minimal_plugin);
    let mut start_only_manifest = minimal_plugin.manifest.clone();
    start_only_manifest.emits = vec!["session_start".into(), "turn_start".into()];
    let start_only_plugin =
        build_adapter(start_only_manifest, minimal_plugin.plugin_dir.to_path_buf());
    let start_only = AgentDefinition::new(start_only_plugin);
    let mut end_only_manifest = minimal_plugin.manifest.clone();
    end_only_manifest.emits = vec!["session_start".into(), "turn_end".into()];
    let end_only_plugin = build_adapter(end_only_manifest, minimal_plugin.plugin_dir.to_path_buf());
    let end_only = AgentDefinition::new(end_only_plugin);

    let env = BTreeMap::new();
    let minimal_reason = format!(
        "missing turn_start, turn_end in emits: declare and emit them in {}",
        minimal_plugin.plugin_dir.join("agent.toml").display()
    );
    let start_only_reason = format!(
        "missing turn_end in emits: declare and emit it in {}",
        start_only_plugin.plugin_dir.join("agent.toml").display()
    );
    let end_only_reason = format!(
        "missing turn_start in emits: declare and emit it in {}",
        end_only_plugin.plugin_dir.join("agent.toml").display()
    );

    let check =
        |def: &AgentDefinition, need: TurnLifecycleNeed| match preflight_hooks(def, &env, need) {
            Ok(()) => Ok(()),
            Err(HookPreflightErr::TurnLifecycleUnsupported { reason }) => Err(reason),
            Err(other) => panic!("unexpected preflight error for {need:?}: {other:?}"),
        };
    let needs = [TurnLifecycleNeed::None, TurnLifecycleNeed::Required];
    for need in needs {
        assert_eq!(check(&full, need), Ok(()), "full {need:?}");
    }
    assert_eq!(check(&minimal, TurnLifecycleNeed::None), Ok(()));
    assert_eq!(
        check(&minimal, TurnLifecycleNeed::Required),
        Err(minimal_reason)
    );
    assert_eq!(check(&end_only, TurnLifecycleNeed::None), Ok(()));
    assert_eq!(
        check(&end_only, TurnLifecycleNeed::Required),
        Err(end_only_reason)
    );
    assert_eq!(check(&start_only, TurnLifecycleNeed::None), Ok(()));
    assert_eq!(
        check(&start_only, TurnLifecycleNeed::Required),
        Err(start_only_reason)
    );
}

#[test]
fn peer_can_report_pins_plugin_fixtures() {
    use crate::agents::AgentDefinition;
    use crate::harness::run::peer_can_report;

    let full = adapter();
    let minimal = minimal_adapter();
    let mut start_only_manifest = minimal.manifest.clone();
    start_only_manifest.emits = vec!["session_start".into(), "turn_start".into()];
    let start_only = build_adapter(start_only_manifest, minimal.plugin_dir.to_path_buf());
    let mut end_only_manifest = minimal.manifest.clone();
    end_only_manifest.emits = vec!["session_start".into(), "turn_end".into()];
    let end_only = build_adapter(end_only_manifest, minimal.plugin_dir.to_path_buf());

    let actual = [
        ("full", peer_can_report(&AgentDefinition::new(full))),
        ("minimal", peer_can_report(&AgentDefinition::new(minimal))),
        (
            "start_only",
            peer_can_report(&AgentDefinition::new(start_only)),
        ),
        ("end_only", peer_can_report(&AgentDefinition::new(end_only))),
    ];
    assert_eq!(
        actual,
        [
            ("full", true),
            ("minimal", false),
            ("start_only", false),
            ("end_only", false),
        ]
    );
}

#[test]
fn soft_compact_skip_pins_full_minimal_end_only_and_context_capability_fixtures() {
    use crate::agents::registry::soft_compact_skip;
    use crate::agents::{AgentDefinition, SoftCompactSkip};

    let full = adapter();
    let minimal = minimal_adapter();

    let mut end_only_manifest = full.manifest.clone();
    end_only_manifest.emits = vec![
        "turn_start".into(),
        "context".into(),
        "compaction_end".into(),
    ];
    let end_only = build_adapter(end_only_manifest, full.plugin_dir.to_path_buf());
    assert!(end_only.spec().capabilities.native_signals.compaction_ended);
    assert!(!end_only.spec().capabilities.observes_compaction);

    let mut context_cap_manifest = full.manifest.clone();
    context_cap_manifest.emits = vec![
        "turn_start".into(),
        "compaction_start".into(),
        "compaction_end".into(),
    ];
    context_cap_manifest.capabilities.context_usage = true;
    let context_cap = build_adapter(context_cap_manifest, full.plugin_dir.to_path_buf());

    let actual = [
        ("full", soft_compact_skip(&AgentDefinition::new(full))),
        ("minimal", soft_compact_skip(&AgentDefinition::new(minimal))),
        (
            "compaction_end_only",
            soft_compact_skip(&AgentDefinition::new(end_only)),
        ),
        (
            "context_usage_capability",
            soft_compact_skip(&AgentDefinition::new(context_cap)),
        ),
    ];
    assert_eq!(
        actual,
        [
            ("full", None),
            ("minimal", Some(SoftCompactSkip::NoCompactCommand)),
            (
                "compaction_end_only",
                Some(SoftCompactSkip::NoCompactionSignal),
            ),
            ("context_usage_capability", None),
        ]
    );
}

#[test]
fn plugin_auto_approve_joins_yolo_group_only_when_yolo_argv_is_declared() {
    use crate::agents::PermissionMode::{Auto, AutoApprove};

    let full = adapter();
    let mut with_yolo_manifest = full.manifest.clone();
    with_yolo_manifest.launch = Some(manifest::LaunchManifest {
        bin: "mybot".into(),
        args: Vec::new(),
        permission_args: manifest::PermissionArgs {
            ask: vec!["--ask".into()],
            auto: vec!["--auto".into()],
            yolo: vec!["--yolo".into()],
            plan: Vec::new(),
        },
        model_flag: None,
        effort_flag: None,
        system_prompt_file_flag: None,
        resume: None,
        compact_command: None,
    });
    let with_yolo = build_adapter(with_yolo_manifest, full.plugin_dir.to_path_buf());

    let mut without_yolo_manifest = full.manifest.clone();
    without_yolo_manifest.launch = Some(manifest::LaunchManifest {
        bin: "mybot".into(),
        args: Vec::new(),
        permission_args: manifest::PermissionArgs {
            ask: vec!["--ask".into()],
            auto: vec!["--auto".into()],
            yolo: Vec::new(),
            plan: Vec::new(),
        },
        model_flag: None,
        effort_flag: None,
        system_prompt_file_flag: None,
        resume: None,
        compact_command: None,
    });
    let without_yolo = build_adapter(without_yolo_manifest, full.plugin_dir.to_path_buf());

    let actual = [
        (
            "with_yolo",
            with_yolo.spec().launch.permission.auto_approve_eligible(),
            with_yolo
                .spec()
                .launch
                .permission
                .resolve_mode(Some(AutoApprove)),
            with_yolo.spec().launch.permission_args(AutoApprove),
        ),
        (
            "without_yolo",
            without_yolo
                .spec()
                .launch
                .permission
                .auto_approve_eligible(),
            without_yolo
                .spec()
                .launch
                .permission
                .resolve_mode(Some(AutoApprove)),
            without_yolo.spec().launch.permission_args(AutoApprove),
        ),
    ];
    assert_eq!(
        actual,
        [
            ("with_yolo", false, Some(AutoApprove), vec!["--yolo".into()]),
            ("without_yolo", false, Some(Auto), vec!["--auto".into()]),
        ]
    );
}

#[test]
fn plugin_tokens_with_provider_percent_and_no_window_drive_gauge_and_thresholds() {
    use std::sync::Arc;

    use crate::agents::context::reading::ContextFill;
    use crate::agents::context::record::AgentContextRecord;
    use crate::agents::{AgentState, AgentStatus};
    use crate::config::ContextMeterScale;
    use crate::store::message::AutoCompact;
    use crate::store::snapshot::{AgentCard, RowCard, SidebarRow};

    let _guard = crate::agents::registry::overlay_standard_test_plugins();
    let plugin = crate::agents::definition_by_kind("testbot").unwrap();
    assert_eq!(plugin.spec().default_context_window, None);

    let durable_payload = json!({
        "protocol": 1,
        "hook_event_name": "turn_end",
        "session_id": "root",
        "total_tokens": 70_000,
        "context_pct": 70
    });
    let obs = plugin
        .decode_hook("turn_end", &durable_payload, &BTreeMap::new())
        .unwrap()
        .lifecycle()
        .cloned()
        .unwrap();
    let mut agent = AgentState::stub("testbot", "root", AgentStatus::Idle);
    agent.usage = obs.usage.merge(None, None);

    let fill = agent.context_fill().expect("plugin fill");
    assert_eq!(fill.tokens(), Some(70_000));
    assert_eq!(fill.window(), None);
    assert_eq!(fill.exact_percent(), Some(70.0));
    assert_eq!(fill.display_percent(), Some(70));
    assert!(AutoCompact::Percent(70).triggered(&agent));
    assert!(!AutoCompact::Percent(71).triggered(&agent));
    assert!(AutoCompact::Tokens(70_000).triggered(&agent));
    assert_eq!(
        fill.rebased(200_000).and_then(ContextFill::display_percent),
        Some(35)
    );

    let row = SidebarRow {
        id: "root".to_owned(),
        name: "testbot".to_owned(),
        pane: None,
        worktree_path: None,
        checkout: None,
        worktree_branch: None,
        channel: None,
        lane: None,
        unread: false,
        inactive: false,
        archived: false,
        attention_score: 0,
        attention_at_ms: None,
        last_activity: jiff::Timestamp::UNIX_EPOCH,
        card: RowCard::Agent(Arc::new(AgentCard::from_agent(
            &agent,
            jiff::Timestamp::UNIX_EPOCH,
        ))),
    };
    assert_eq!(
        row.context_meter(ContextMeterScale::Window).percent,
        Some(70)
    );
    assert_eq!(row.context_meter(ContextMeterScale::Window).window, None);

    let with_window_payload = json!({
        "protocol": 1,
        "hook_event_name": "turn_end",
        "session_id": "root",
        "total_tokens": 70_000,
        "context_pct": 70,
        "context_window": 200_000
    });
    let with_window_obs = plugin
        .decode_hook("turn_end", &with_window_payload, &BTreeMap::new())
        .unwrap()
        .lifecycle()
        .cloned()
        .unwrap();
    let mut windowed_agent = AgentState::stub("testbot", "root", AgentStatus::Idle);
    windowed_agent.usage = with_window_obs.usage.merge(None, None);
    let windowed_fill = windowed_agent.context_fill().expect("windowed plugin fill");
    assert_eq!(windowed_fill.tokens(), Some(70_000));
    assert_eq!(windowed_fill.window(), Some(200_000));
    assert_eq!(windowed_fill.display_percent(), Some(35));
    assert!(!AutoCompact::Percent(70).triggered(&windowed_agent));

    let sidecar_payload = json!({
        "protocol": 1,
        "hook_event_name": "context",
        "session_id": "root",
        "total_tokens": 70_000,
        "context_pct": 70
    });
    let ctx_obs = plugin
        .observe_context("testbot", &sidecar_payload)
        .expect("context event");
    let mut record = AgentContextRecord::new(
        "testbot",
        "root",
        AgentContext::new("testbot", jiff::Timestamp::UNIX_EPOCH),
    );
    record.apply_context_refresh("testbot", "root", ctx_obs.context, None, false);
    let mut sidecar_agent = AgentState::stub("testbot", "root", AgentStatus::Idle);
    sidecar_agent.attach_context(Some(record.context));
    let sidecar_fill = sidecar_agent.context_fill().expect("sidecar plugin fill");
    assert_eq!(sidecar_fill.tokens(), Some(70_000));
    assert_eq!(sidecar_fill.window(), None);
    assert_eq!(sidecar_fill.display_percent(), Some(70));
    assert!(AutoCompact::Percent(70).triggered(&sidecar_agent));
    assert!(AutoCompact::Tokens(70_000).triggered(&sidecar_agent));

    let sidecar_windowed_payload = json!({
        "protocol": 1,
        "hook_event_name": "context",
        "session_id": "root",
        "total_tokens": 70_000,
        "context_pct": 70,
        "context_window": 200_000
    });
    let windowed_ctx_obs = plugin
        .observe_context("testbot", &sidecar_windowed_payload)
        .expect("windowed context event");
    let mut windowed_record = AgentContextRecord::new(
        "testbot",
        "root",
        AgentContext::new("testbot", jiff::Timestamp::UNIX_EPOCH),
    );
    windowed_record.apply_context_refresh("testbot", "root", windowed_ctx_obs.context, None, false);
    let mut sidecar_windowed_agent = AgentState::stub("testbot", "root", AgentStatus::Idle);
    sidecar_windowed_agent.attach_context(Some(windowed_record.context));
    let sidecar_windowed_fill = sidecar_windowed_agent
        .context_fill()
        .expect("windowed sidecar fill");
    assert_eq!(sidecar_windowed_fill.tokens(), Some(70_000));
    assert_eq!(sidecar_windowed_fill.window(), Some(200_000));
    assert_eq!(sidecar_windowed_fill.display_percent(), Some(35));
    assert!(!AutoCompact::Percent(70).triggered(&sidecar_windowed_agent));
}

#[test]
fn minimal_plugin_without_context_claim_keeps_turn_end_gauge_and_thresholds() {
    use crate::agents::context::reading::ContextFill;
    use crate::agents::registry::overlay_standard_test_plugins;
    use crate::agents::{AgentState, AgentStatus};
    use crate::store::message::AutoCompact;
    use crate::store::snapshot::{AgentCard, RowCard, SidebarRow};

    let _plugins = overlay_standard_test_plugins();
    let plugin = minimal_adapter();
    assert!(!plugin.spec().capabilities.reads_live_context);

    let payload = json!({
        "protocol": 1,
        "hook_event_name": "turn_end",
        "session_id": "root",
        "total_tokens": 70_000,
        "context_window": 100_000
    });
    let obs = plugin
        .decode_hook("turn_end", &payload, &BTreeMap::new())
        .expect("minimalbot turn_end decodes")
        .lifecycle()
        .cloned()
        .expect("lifecycle observation");

    let mut state = AgentState::stub("minimalbot", "root", AgentStatus::Idle);
    state.usage = obs.usage;

    let cli_fill = state.context_fill().expect("CLI context fill");
    assert_eq!(cli_fill.tokens(), Some(70_000));
    assert_eq!(cli_fill.window(), Some(100_000));
    assert_eq!(cli_fill.display_percent(), Some(70));

    let now = jiff::Timestamp::UNIX_EPOCH;
    let card = AgentCard::from_agent(&state, now);
    assert_eq!(
        card.context_fill().and_then(ContextFill::display_percent),
        Some(70)
    );
    let row = SidebarRow {
        id: "root".to_owned(),
        name: "minimalbot".to_owned(),
        pane: None,
        worktree_path: None,
        checkout: None,
        worktree_branch: None,
        channel: None,
        lane: None,
        unread: false,
        inactive: false,
        archived: false,
        attention_score: 0,
        attention_at_ms: None,
        last_activity: now,
        card: RowCard::Agent(std::sync::Arc::new(card)),
    };
    assert_eq!(
        row.context_fill().and_then(ContextFill::display_percent),
        Some(70)
    );
    assert!(AutoCompact::Percent(70).triggered(&state));
    assert!(AutoCompact::Tokens(70_000).triggered(&state));
}

#[test]
fn plugin_context_and_hook_paths_produce_identical_marked_readings() {
    use crate::agents::context::reading::{OccupancyMeasure, ReadingBody, ReadingShapeMarker};

    let adapter = adapter();
    let cases = [
        (
            "tokens_and_call",
            json!({
                "total_tokens": 70_000,
                "input_tokens": 40_000,
                "cache_read_input_tokens": 10_000,
                "output_tokens": 2_000,
            }),
            Some(ReadingShapeMarker::ProviderAndCall),
            Some(70_000),
            None,
            None,
            Some((40_000, 0, 10_000, 2_000)),
            None,
        ),
        (
            "tokens_and_zero_call_r8",
            json!({
                "total_tokens": 70_000,
                "input_tokens": 0,
                "cache_read_input_tokens": 0,
                "output_tokens": 0,
            }),
            Some(ReadingShapeMarker::OccupancyProviderFigure),
            Some(70_000),
            None,
            None,
            None,
            None,
        ),
        (
            "call_only",
            json!({
                "input_tokens": 40_000,
                "cache_write_input_tokens": 5_000,
                "cache_read_input_tokens": 10_000,
                "output_tokens": 2_000,
            }),
            Some(ReadingShapeMarker::Call),
            Some(55_000),
            None,
            None,
            Some((40_000, 5_000, 10_000, 2_000)),
            None,
        ),
        (
            "tokens_with_companion_percent_no_window",
            json!({
                "total_tokens": 70_000,
                "context_pct": 70,
            }),
            Some(ReadingShapeMarker::OccupancyCallInput),
            Some(70_000),
            None,
            Some(70.0),
            None,
            None,
        ),
        (
            "tokens_with_percent_and_window_drops_companion",
            json!({
                "total_tokens": 70_000,
                "context_pct": 70,
                "context_window": 200_000,
            }),
            Some(ReadingShapeMarker::OccupancyCallInput),
            Some(70_000),
            None,
            None,
            None,
            Some(200_000),
        ),
        (
            "percent_only_clamps_above_100",
            json!({
                "context_pct": 145,
            }),
            Some(ReadingShapeMarker::OccupancyProviderFigure),
            None,
            Some(100.0),
            None,
            None,
            None,
        ),
        (
            "window_only_has_no_reading",
            json!({
                "context_window": 200_000,
            }),
            None,
            None,
            None,
            None,
            None,
            Some(200_000),
        ),
    ];

    for (
        label,
        extra,
        expected_shape,
        expected_tokens,
        expected_pct,
        expected_companion,
        expected_call,
        expected_window,
    ) in cases
    {
        let mut ctx_payload = json!({
            "protocol": 1,
            "hook_event_name": "context",
            "session_id": "root",
        });
        let mut hook_payload = json!({
            "protocol": 1,
            "hook_event_name": "turn_end",
            "session_id": "root",
        });
        for (k, v) in extra.as_object().unwrap() {
            ctx_payload[k] = v.clone();
            hook_payload[k] = v.clone();
        }

        let ctx_tokens = adapter
            .observe_context("testbot", &ctx_payload)
            .expect(label)
            .context
            .tokens
            .expect(label);
        let hook_usage = adapter
            .decode_hook("turn_end", &hook_payload, &BTreeMap::new())
            .expect(label)
            .lifecycle()
            .expect(label)
            .usage
            .clone();

        assert_eq!(
            ctx_tokens.reading_shape(),
            expected_shape,
            "{label} sidecar"
        );
        assert_eq!(hook_usage.reading_shape(), expected_shape, "{label} hook");
        assert_eq!(ctx_tokens.context_window_size, expected_window, "{label}");
        assert_eq!(hook_usage.context_window, expected_window, "{label}");

        let ctx_reading = ctx_tokens.decode_reading(Timestamp::UNIX_EPOCH).reading;
        let hook_reading = hook_usage.reading();
        assert_eq!(ctx_reading.is_some(), expected_shape.is_some(), "{label}");
        assert_eq!(hook_reading.is_some(), expected_shape.is_some(), "{label}");
        if let (Some(c), Some(h)) = (ctx_reading, hook_reading) {
            assert_eq!(c.body(), h.body(), "{label} body parity");
            assert_eq!(
                c.companion_percent(),
                h.companion_percent(),
                "{label} companion parity"
            );
            assert_eq!(c.occupancy_tokens(), expected_tokens, "{label}");
            assert_eq!(c.occupancy_percent(), expected_pct, "{label}");
            assert_eq!(c.companion_percent(), expected_companion, "{label}");
            assert_eq!(
                c.call()
                    .map(crate::agents::context::reading::CallSplit::normalized_parts),
                expected_call,
                "{label}"
            );
            if expected_shape == Some(ReadingShapeMarker::OccupancyCallInput) {
                assert!(matches!(
                    c.body(),
                    ReadingBody::OccupancyOnly {
                        measure: OccupancyMeasure::CallInput,
                        ..
                    }
                ));
            }
        }
    }
}

#[test]
fn plugin_nested_tokens_strips_smuggled_internal_reading_keys() {
    use crate::agents::context::reading::ReadingShapeMarker;

    let adapter = adapter();
    let smuggled = json!({
        "protocol": 1,
        "hook_event_name": "context",
        "session_id": "root",
        "tokens": {
            "context_window_size": 200_000,
            "current_context_tokens": 70_000,
            "used_percentage": 70,
            "current_usage": {
                "input_tokens": 40_000,
                "output_tokens": 1_000,
            },
            "reading_shape": "call",
            "reading_observed_at": "2099-01-01T00:00:00Z",
            "used_percentage_exact": 99.5,
            "reading_is_estimate": true,
            "remaining_percentage": 5,
            "reading_cleared": true,
        }
    });
    let obs = adapter
        .observe_context("testbot", &smuggled)
        .expect("context event with nested tokens");
    let tokens = obs.context.tokens.as_ref().expect("normalized tokens");
    assert_eq!(
        tokens.reading_shape(),
        Some(ReadingShapeMarker::ProviderAndCall)
    );
    assert_eq!(tokens.context_window_size, Some(200_000));
    let reading = tokens
        .decode_reading(obs.context.observed_at)
        .reading
        .expect("normalized reading");
    assert!(!reading.is_estimate());
    assert_eq!(reading.observed_at(), obs.context.observed_at);
    assert_eq!(reading.occupancy_tokens(), Some(70_000));
    assert_eq!(reading.companion_percent(), None);
    assert_eq!(
        reading.call().unwrap().normalized_parts(),
        (40_000, 0, 0, 1_000)
    );

    let forged_only = json!({
        "protocol": 1,
        "hook_event_name": "context",
        "session_id": "root",
        "tokens": {
            "reading_shape": "occupancy_provider_figure",
            "reading_observed_at": "2099-01-01T00:00:00Z",
            "used_percentage_exact": 88.8,
            "reading_is_estimate": true,
        }
    });
    let forged_obs = adapter
        .observe_context("testbot", &forged_only)
        .expect("forged-only context event still parses envelope");
    assert_eq!(forged_obs.context.tokens, None);
}

#[test]
fn plugin_zero_input_call_falls_back_to_used_percentage() {
    let adapter = adapter();
    let payload = json!({
        "protocol": 1,
        "hook_event_name": "context",
        "session_id": "root",
        "tokens": {
            "used_percentage": 70.0,
            "current_usage": {
                "input_tokens": 0,
                "cache_creation_input_tokens": 0,
                "cache_read_input_tokens": 0,
                "output_tokens": 50,
            }
        }
    });
    let obs = adapter
        .observe_context("testbot", &payload)
        .expect("context event");
    let reading = obs
        .context
        .tokens
        .as_ref()
        .and_then(|tokens| tokens.reading())
        .expect("percentage fallback reading");
    assert_eq!(reading.occupancy_percent(), Some(70.0));
    assert_eq!(reading.call(), None);

    let zero_only = json!({
        "protocol": 1,
        "hook_event_name": "context",
        "session_id": "root",
        "tokens": {
            "current_usage": {
                "input_tokens": 0,
                "output_tokens": 50,
            }
        }
    });
    let zero_obs = adapter
        .observe_context("testbot", &zero_only)
        .expect("zero-only event");
    assert_eq!(
        zero_obs
            .context
            .tokens
            .as_ref()
            .and_then(|tokens| tokens.reading()),
        None
    );
}

#[test]
fn subagent_end_derives_errored_from_outcome_and_rejects_contradictions() {
    use crate::agents::{LifecycleSignal, SubagentOutcome};

    let adapter = adapter();
    for (outcome_raw, expected_errored, expected_outcome) in [
        ("failed", true, SubagentOutcome::Failed),
        ("succeeded", false, SubagentOutcome::Succeeded),
        ("cancelled", false, SubagentOutcome::Cancelled),
    ] {
        let mut child_end = payload("subagent_end");
        child_end["agent_id"] = json!("child");
        child_end["outcome"] = json!(outcome_raw);
        let obs = adapter
            .decode_hook("subagent_end", &child_end, &BTreeMap::new())
            .expect("valid subagent_end decodes")
            .lifecycle()
            .cloned()
            .expect("valid subagent_end produces lifecycle");
        assert_eq!(
            obs.signal,
            LifecycleSignal::SubagentStopped {
                errored: expected_errored
            },
            "omitted errored with outcome={outcome_raw}"
        );
        assert_eq!(
            obs.subagent_outcome,
            Some(expected_outcome),
            "outcome={outcome_raw}"
        );
    }

    for (errored, outcome_raw) in [(false, "failed"), (true, "succeeded"), (true, "cancelled")] {
        let mut conflicting = payload("subagent_end");
        conflicting["agent_id"] = json!("child");
        conflicting["errored"] = json!(errored);
        conflicting["outcome"] = json!(outcome_raw);
        let decoded = adapter
            .decode_hook("subagent_end", &conflicting, &BTreeMap::new())
            .expect("conflicting envelope drops cleanly");
        assert_eq!(
            decoded.lifecycle(),
            None,
            "conflicting errored={errored} outcome={outcome_raw} must drop"
        );
        assert!(
            protocol::Envelope::parse_diagnostic("subagent_end", &conflicting).is_err(),
            "parse_diagnostic must reject errored={errored} outcome={outcome_raw}"
        );
    }
}

#[test]
fn context_event_ignores_permission_mode_and_request_retry_keys() {
    let adapter = adapter();
    let invalid_mode = json!({
        "protocol": 1,
        "hook_event_name": "context",
        "session_id": "root",
        "model": "my-model",
        "total_tokens": 1200,
        "permission_mode": "default",
        "request_retry": { "attempt": 2, "wait_ms": 1500 }
    });
    let obs = adapter
        .observe_context("testbot", &invalid_mode)
        .expect("unrecognized permission_mode must not drop model and tokens");
    assert_eq!(obs.context.model_id.as_deref(), Some("my-model"));
    assert!(obs.context.tokens.is_some());
    assert_eq!(obs.context.permission_mode, None);
    assert_eq!(obs.context.request_retry, None);

    let valid_wire_keys = json!({
        "protocol": 1,
        "hook_event_name": "context",
        "session_id": "root",
        "model": "my-model",
        "permission_mode": "plan",
        "request_retry": { "attempt": 1 }
    });
    let obs = adapter
        .observe_context("testbot", &valid_wire_keys)
        .expect("valid-shape ignored keys still parse context");
    assert_eq!(obs.context.model_id.as_deref(), Some("my-model"));
    assert_eq!(obs.context.permission_mode, None);
    assert_eq!(obs.context.request_retry, None);
}

#[test]
fn context_event_ignores_internal_agent_context_fields_malformed_or_valid() {
    let adapter = adapter();
    let malformed = json!({
        "protocol": 1,
        "hook_event_name": "context",
        "session_id": "root",
        "model": "my-model",
        "total_tokens": 1200,
        "turn_error": "overloaded",
        "settle": "idle",
        "permission_settle": "bad",
        "post_compaction_estimate": "bad",
        "post_compaction_tokens": "bad",
        "model_context_limits": "bad",
        "recorded_request_at": "bad",
        "unstopped_rest_at": "bad",
        "turn_opened_by": "bad",
        "wait_observed_at": "bad",
        "wait_released_at": "bad",
    });
    for obs in [
        adapter
            .observe_context("testbot", &malformed)
            .expect("observe_context ignores malformed internal fields"),
        adapter
            .decode_hook("context", &malformed, &BTreeMap::new())
            .unwrap()
            .take_observed_context()
            .expect("decode_hook ignores malformed internal fields"),
    ] {
        assert_eq!(obs.context.model_id.as_deref(), Some("my-model"));
        assert!(obs.context.tokens.is_some());
        assert_eq!(obs.context.turn_error, None);
        assert_eq!(obs.context.settle, None);
    }

    let forged = json!({
        "protocol": 1,
        "hook_event_name": "context",
        "session_id": "root",
        "model_id": "my-model",
        "session_name": "Active task",
        "settle": {"at": "2099-01-01T00:00:00Z", "outcome": "complete"},
        "turn_error": {"at": "2099-01-01T00:00:00Z", "label": "boom", "class": "failed"},
        "permission_settle": {"ask_since": "2026-01-01T00:00:00Z", "at": "2026-01-01T00:00:05Z"},
        "post_compaction_tokens": 500,
        "recorded_request_at": "2026-01-01T00:00:00Z",
        "unstopped_rest_at": "2026-01-01T00:00:00Z",
        "model_context_limits": {"model": "my-model", "max_window": 1000},
        "turn_opened_by": ["m1"],
        "wait_observed_at": "2026-01-01T00:00:00Z",
        "wait_released_at": "2026-01-01T00:00:00Z",
    });
    for obs in [
        adapter
            .observe_context("testbot", &forged)
            .expect("observe_context ignores valid-shape internal fields"),
        adapter
            .decode_hook("context", &forged, &BTreeMap::new())
            .unwrap()
            .take_observed_context()
            .expect("decode_hook ignores valid-shape internal fields"),
    ] {
        assert_eq!(obs.context.model_id.as_deref(), Some("my-model"));
        assert_eq!(obs.context.session_name.as_deref(), Some("Active task"));
        assert_eq!(obs.context.settle, None);
        assert_eq!(obs.context.turn_error, None);
        assert_eq!(obs.context.permission_settle, None);
        assert_eq!(obs.context.post_compaction_estimate, None);
        assert_eq!(obs.context.recorded_request_at, None);
        assert_eq!(obs.context.unstopped_rest_at, None);
        assert_eq!(obs.context.model_context_limits, None);
        assert!(obs.context.turn_opened_by.is_empty());
        assert_eq!(obs.context.wait_observed_at, None);
        assert_eq!(obs.context.wait_released_at, None);
    }
}

#[test]
fn derives_emits_gated_capabilities_on_single_omission_and_flags_only() {
    #[derive(Debug, PartialEq, Eq)]
    struct EmitsCapabilities {
        native_signals: NativeLifecycleSignals,
        observes_compaction: bool,
        reads_live_context: bool,
        realtime_cost_reconciliation: RealtimeCostReconciliation,
        allows_scenario_set_model: bool,
        question_ask: bool,
        native_child_lifecycle: bool,
    }

    let extract = |caps: &Capabilities| EmitsCapabilities {
        native_signals: caps.native_signals,
        observes_compaction: caps.observes_compaction,
        reads_live_context: caps.reads_live_context,
        realtime_cost_reconciliation: caps.realtime_cost_reconciliation,
        allows_scenario_set_model: caps.allows_scenario_set_model,
        question_ask: caps.observations.question_ask,
        native_child_lifecycle: caps.observations.native_child_lifecycle,
    };
    let all_on = || EmitsCapabilities {
        native_signals: NativeLifecycleSignals {
            turn_started: true,
            turn_ended: true,
            tool_used: true,
            awaiting_input: true,
            compaction_ended: true,
        },
        observes_compaction: true,
        reads_live_context: true,
        realtime_cost_reconciliation: RealtimeCostReconciliation::Supplement,
        allows_scenario_set_model: true,
        question_ask: true,
        native_child_lifecycle: true,
    };

    const ALL_EVENTS: &[&str] = &[
        "session_start",
        "turn_start",
        "turn_end",
        "tool_use",
        "awaiting_input",
        "compaction_start",
        "compaction_end",
        "subagent_start",
        "subagent_end",
        "session_end",
        "context",
    ];
    type TurnOff = fn(&mut EmitsCapabilities);
    let cases: [(&str, TurnOff); 9] = [
        ("turn_start", |caps| {
            caps.native_signals.turn_started = false
        }),
        ("turn_end", |caps| caps.native_signals.turn_ended = false),
        ("tool_use", |caps| caps.native_signals.tool_used = false),
        ("awaiting_input", |caps| {
            caps.native_signals.awaiting_input = false;
            caps.question_ask = false;
        }),
        ("compaction_start", |caps| caps.observes_compaction = false),
        ("compaction_end", |caps| {
            caps.native_signals.compaction_ended = false;
            caps.observes_compaction = false;
        }),
        ("subagent_start", |caps| caps.native_child_lifecycle = false),
        ("subagent_end", |caps| caps.native_child_lifecycle = false),
        ("context", |caps| {
            caps.reads_live_context = false;
            caps.realtime_cost_reconciliation = RealtimeCostReconciliation::None;
            caps.allows_scenario_set_model = false;
        }),
    ];

    let root = TempDir::new().unwrap();
    let write_plugin = |kind: &str, emits: &[&str], context_usage: bool| {
        let dir = root.path().join(kind);
        fs::create_dir(&dir).unwrap();
        fs::write(dir.join("README.md"), "setup\n").unwrap();
        let emits_toml = emits
            .iter()
            .map(|event| format!("\"{event}\""))
            .collect::<Vec<_>>()
            .join(", ");
        let context_line = if context_usage {
            "context-usage = true\n"
        } else {
            ""
        };
        fs::write(
            dir.join("agent.toml"),
            format!(
                "protocol = 1\n\
                 kind = \"{kind}\"\n\
                 display-name = \"{kind}\"\n\
                 process-names = [\"{kind}\"]\n\
                 emits = [{emits_toml}]\n\
                 setup-doc = \"README.md\"\n\
                 [capabilities]\n\
                 native-ask-ui = true\n\
                 subagents = true\n\
                 {context_line}"
            ),
        )
        .unwrap();
    };

    for (omitted, _) in &cases {
        let kind = format!("omit-{}", omitted.replace('_', "-"));
        let emits: Vec<&str> = ALL_EVENTS
            .iter()
            .copied()
            .filter(|event| event != omitted)
            .collect();
        write_plugin(&kind, &emits, false);
    }
    write_plugin("flags-only-pin", &["session_start"], true);

    let loaded = load_from_root(root.path());
    assert!(loaded.errors.is_empty(), "{:?}", loaded.errors);
    let caps_for = |kind: &str| {
        let def = loaded
            .definitions
            .iter()
            .find(|def| def.spec().kind == kind)
            .unwrap_or_else(|| panic!("missing plugin {kind}"));
        extract(&def.spec().capabilities)
    };

    for (omitted, turn_off) in cases {
        let kind = format!("omit-{}", omitted.replace('_', "-"));
        let mut expected = all_on();
        turn_off(&mut expected);
        assert_eq!(caps_for(&kind), expected, "omitting `{omitted}`");
    }

    assert_eq!(
        caps_for("flags-only-pin"),
        EmitsCapabilities {
            native_signals: NativeLifecycleSignals {
                turn_started: false,
                turn_ended: false,
                tool_used: false,
                awaiting_input: false,
                compaction_ended: false,
            },
            observes_compaction: false,
            reads_live_context: true,
            realtime_cost_reconciliation: RealtimeCostReconciliation::None,
            allows_scenario_set_model: false,
            question_ask: false,
            native_child_lifecycle: false,
        }
    );
}

#[cfg(unix)]
#[test]
fn check_from_root_pins_probe_status_texts() {
    use std::os::unix::fs::PermissionsExt;

    let status_text = |status: &ProbeCheckStatus| match status {
        ProbeCheckStatus::Passed(detail) => format!("passed: {detail}"),
        ProbeCheckStatus::Skipped(detail) => format!("skipped: {detail}"),
        ProbeCheckStatus::Failed(detail) => format!("failed: {detail}"),
    };
    let root = TempDir::new().unwrap();
    let dir = root.path().join("probebot");
    let probes_dir = dir.join("probes");
    fs::create_dir_all(&probes_dir).unwrap();
    fs::write(dir.join("README.md"), "setup\n").unwrap();
    let spend_script = probes_dir.join("spend");
    let account_script = probes_dir.join("account");
    let version_script = probes_dir.join("version");
    let write_probe = |path: &Path, body: &str, mode: u32| {
        fs::write(path, format!("#!/bin/sh\n{body}\n")).unwrap();
        fs::set_permissions(path, fs::Permissions::from_mode(mode)).unwrap();
    };
    let write_manifest = |spend_cmd: &str, account_cmd: &str, version_cmd: &str| {
        fs::write(
            dir.join("agent.toml"),
            format!(
                r#"protocol = 1
kind = "probebot"
display-name = "Probe Bot"
process-names = ["probebot"]
emits = ["session_start"]
setup-doc = "README.md"
[probes]
spend = ["{spend_cmd}"]
account = ["{account_cmd}"]
version = ["{version_cmd}"]
"#
            ),
        )
        .unwrap();
    };
    let run = |spend_file: Option<&Path>| -> Vec<(&'static str, String)> {
        let report =
            check_from_root(root.path(), "probebot", spend_file, None).expect("probe check report");
        report
            .probes
            .iter()
            .map(|probe| (probe.name, status_text(&probe.status)))
            .collect()
    };

    let spend_file = root.path().join("session.jsonl");
    fs::write(&spend_file, "{}\n").unwrap();
    let missing_spend = root.path().join("missing.jsonl");

    write_manifest("./probes/spend", "./probes/account", "./probes/version");
    write_probe(
        &spend_script,
        "cat >/dev/null\nprintf '%s' '{\"entries\":[{\"timestamp\":\"2026-01-01T00:00:00Z\"}]}'",
        0o755,
    );
    write_probe(&account_script, "printf '%s' '{\"plan\":\"pro\"}'", 0o755);
    write_probe(&version_script, "printf '\\n  1.2.3  \\nignored\\n'", 0o755);

    assert_eq!(
        run(Some(&spend_file)),
        vec![
            ("spend", "passed: 1 entries".to_owned()),
            ("account", "passed: canonical account response".to_owned()),
            ("version", "passed: 1.2.3".to_owned()),
        ]
    );
    assert_eq!(
        run(None),
        vec![
            (
                "spend",
                "skipped: pass --spend-file <path> to dry-run".to_owned()
            ),
            ("account", "passed: canonical account response".to_owned()),
            ("version", "passed: 1.2.3".to_owned()),
        ]
    );
    assert_eq!(
        run(Some(&missing_spend)),
        vec![
            (
                "spend",
                format!(
                    "failed: spend file does not exist: {}",
                    missing_spend.display()
                )
            ),
            ("account", "passed: canonical account response".to_owned()),
            ("version", "passed: 1.2.3".to_owned()),
        ]
    );

    write_probe(
        &spend_script,
        "cat >/dev/null\nprintf 'spend boom\\n' >&2\nexit 7",
        0o755,
    );
    write_probe(
        &account_script,
        "printf 'account boom\\n' >&2\nexit 7",
        0o755,
    );
    write_probe(
        &version_script,
        "printf 'version boom\\n' >&2\nexit 7",
        0o755,
    );
    assert_eq!(
        run(Some(&spend_file)),
        vec![
            (
                "spend",
                "failed: exited with exit status: 7: spend boom".to_owned()
            ),
            (
                "account",
                "failed: exited with exit status: 7: account boom".to_owned()
            ),
            (
                "version",
                "failed: exited with exit status: 7: version boom".to_owned()
            ),
        ]
    );

    write_probe(&spend_script, "cat >/dev/null\nprintf '{'", 0o755);
    write_probe(&account_script, "printf '{'", 0o755);
    write_probe(&version_script, "printf '   \\n\\t\\n'", 0o755);
    assert_eq!(
        run(Some(&spend_file)),
        vec![
            (
                "spend",
                "failed: invalid JSON response: EOF while parsing an object at line 1 column 1"
                    .to_owned()
            ),
            (
                "account",
                "failed: invalid JSON response: EOF while parsing an object at line 1 column 1"
                    .to_owned()
            ),
            (
                "version",
                "failed: response has no non-empty UTF-8 line".to_owned()
            ),
        ]
    );

    write_probe(
        &spend_script,
        "cat >/dev/null\nprintf '%s' '{\"entries\":[{\"timestamp\":\"not-a-date\"}]}'",
        0o755,
    );
    assert_eq!(
        run(Some(&spend_file))[0],
        (
            "spend",
            "failed: entry timestamp is not RFC 3339: not-a-date".to_owned()
        )
    );

    write_probe(&account_script, "printf '{}'", 0o644);
    write_manifest("./probes/missing", "./probes/account", "./probes/version");
    assert_eq!(
        run(None),
        vec![
            ("spend", "failed: executable is missing".to_owned()),
            ("account", "failed: file is not executable".to_owned()),
            (
                "version",
                "failed: response has no non-empty UTF-8 line".to_owned()
            ),
        ]
    );

    write_probe(&version_script, "printf '1.2.3'", 0o755);
    let absolute_version = version_script.display().to_string();
    write_manifest("./probes/missing", "./probes/account", &absolute_version);
    assert_eq!(run(None)[2], ("version", "passed: 1.2.3".to_owned()));
}

#[test]
fn spending_sources_resolve_absolute_relative_and_home_patterns() {
    use crate::agents::spending::SpendingSource;

    let temp = TempDir::new().unwrap();
    let root = temp.path().join("root[1]");
    let plugin_dir = root.join("sourcebot");
    let abs_dir = temp.path().join("abs");
    let abs_exact = temp.path().join("exact/only.jsonl");
    let home_dir = temp.path().join("home[2]");

    let abs_glob_file = abs_dir.join("sub/a.jsonl");
    let rel_glob_file = plugin_dir.join("logs/b.jsonl");
    let home_glob_file = home_dir.join("sessions/sub/c.jsonl");
    let unset_home_file = plugin_dir.join("~/sessions/sub/d.jsonl");
    for file in [
        &abs_glob_file,
        &abs_exact,
        &rel_glob_file,
        &home_glob_file,
        &unset_home_file,
    ] {
        fs::create_dir_all(file.parent().unwrap()).unwrap();
        fs::write(file, "{}\n").unwrap();
    }
    fs::write(plugin_dir.join("README.md"), "setup\n").unwrap();

    let abs_glob = serde_json::to_string(&format!("{}/**/*.jsonl", abs_dir.display())).unwrap();
    let abs_exact_str = serde_json::to_string(&abs_exact.display().to_string()).unwrap();
    fs::write(
        plugin_dir.join("agent.toml"),
        format!(
            r#"protocol = 1
kind = "sourcebot"
display-name = "Source Bot"
process-names = ["sourcebot"]
emits = ["session_start"]
setup-doc = "README.md"
[transcripts]
globs = [
    {abs_glob},
    {abs_exact_str},
    "logs/*.jsonl",
    "~/sessions/**/*.jsonl",
]
[probes]
spend = ["sh", "-c", "printf '{{}}'"]
"#
        ),
    )
    .unwrap();

    let loaded = load_from_root(&root);
    assert!(loaded.errors.is_empty(), "{:?}", loaded.errors);
    let adapter = loaded
        .plugin_adapters
        .iter()
        .copied()
        .find(|adapter| adapter.spec().kind == "sourcebot")
        .expect("sourcebot adapter");

    let with_home = crate::utils::env::with_frame(
        BTreeMap::from([("HOME".to_owned(), home_dir.to_string_lossy().into_owned())]),
        temp.path().to_path_buf(),
        || adapter.spending_sources(&BTreeMap::new()),
    );
    let expected_with_home = [
        SpendingSource::tree(&abs_dir, "**/*.jsonl").pop().unwrap(),
        SpendingSource::exact(&abs_exact),
        SpendingSource::tree(plugin_dir.join("logs"), "*.jsonl")
            .pop()
            .unwrap(),
        SpendingSource::tree(home_dir.join("sessions"), "**/*.jsonl")
            .pop()
            .unwrap(),
    ];
    assert_eq!(
        with_home
            .iter()
            .map(SpendingSource::fingerprint)
            .collect::<Vec<_>>(),
        expected_with_home
            .iter()
            .map(SpendingSource::fingerprint)
            .collect::<Vec<_>>(),
        "with HOME set: {with_home:?}"
    );
    assert_eq!(
        with_home
            .iter()
            .map(SpendingSource::complete_files)
            .collect::<Vec<_>>(),
        vec![
            vec![abs_glob_file],
            vec![abs_exact],
            vec![rel_glob_file],
            vec![home_glob_file],
        ]
    );

    let without_home =
        crate::utils::env::with_frame(BTreeMap::new(), temp.path().to_path_buf(), || {
            adapter.spending_sources(&BTreeMap::new())
        });
    let expected_unset_home = SpendingSource::tree(plugin_dir.join("~/sessions"), "**/*.jsonl")
        .pop()
        .unwrap();
    assert_eq!(
        without_home[3].fingerprint(),
        expected_unset_home.fingerprint(),
        "with HOME unset: {:?}",
        without_home[3]
    );
    assert_eq!(without_home[3].complete_files(), vec![unset_home_file]);
}

#[test]
fn context_observation_pins_pct_precedence_cap_and_rate_limits_stamping() {
    let adapter = adapter();
    let pct_of = |extra: Value| -> (Option<f64>, Option<f64>) {
        let mut payload = json!({
            "protocol": 1,
            "hook_event_name": "context",
            "session_id": "root",
        });
        for (k, v) in extra.as_object().unwrap() {
            payload[k] = v.clone();
        }
        let via_observe = adapter
            .observe_context("testbot", &payload)
            .expect("observe_context")
            .context
            .tokens
            .and_then(|tokens| tokens.reading())
            .and_then(|reading| reading.occupancy_percent());
        let via_hook = adapter
            .decode_hook("context", &payload, &BTreeMap::new())
            .expect("decode_hook")
            .observed_context()
            .expect("hook observed_context")
            .context
            .tokens
            .as_ref()
            .and_then(|tokens| tokens.reading())
            .and_then(|reading| reading.occupancy_percent());
        (via_observe, via_hook)
    };

    assert_eq!(
        pct_of(json!({ "context_pct": 42, "context_window_pct": 80 })),
        (Some(42.0), Some(42.0))
    );
    assert_eq!(
        pct_of(json!({ "context_window_pct": 55 })),
        (Some(55.0), Some(55.0))
    );
    assert_eq!(
        pct_of(json!({ "context_pct": Value::Null, "context_window_pct": 55 })),
        (Some(55.0), Some(55.0))
    );
    assert_eq!(pct_of(json!({ "context_pct": Value::Null })), (None, None));
    assert_eq!(
        pct_of(json!({ "context_pct": 150 })),
        (Some(100.0), Some(100.0))
    );
    assert_eq!(
        pct_of(json!({ "context_window_pct": 150 })),
        (Some(100.0), Some(100.0))
    );

    let contexts_of = |extra: Value| {
        let mut payload = json!({
            "protocol": 1,
            "hook_event_name": "context",
            "session_id": "root",
        });
        for (k, v) in extra.as_object().unwrap() {
            payload[k] = v.clone();
        }
        [
            adapter
                .observe_context("testbot", &payload)
                .expect("observe_context")
                .context,
            adapter
                .decode_hook("context", &payload, &BTreeMap::new())
                .expect("decode_hook")
                .observed_context()
                .expect("hook observed_context")
                .context
                .clone(),
        ]
    };

    for context in contexts_of(json!({
        "model_id": Value::Null,
        "model": "env-model",
        "cost": Value::Null,
        "total_cost_usd": 1.25,
        "tokens": Value::Null,
        "total_tokens": 4200,
        "context_window": 10000,
    })) {
        assert_eq!(context.model_id.as_deref(), Some("env-model"));
        assert_eq!(
            context.cost.as_ref().and_then(|cost| cost.total_cost_usd),
            Some(1.25)
        );
        assert_eq!(
            context
                .tokens
                .as_ref()
                .and_then(|tokens| tokens.reading())
                .and_then(|reading| reading.occupancy_tokens()),
            Some(4200)
        );
        assert_eq!(
            context
                .tokens
                .as_ref()
                .and_then(|tokens| tokens.context_window_size),
            Some(10000)
        );
    }

    for context in contexts_of(json!({
        "model_id": "explicit-model",
        "model": "env-model",
        "cost": { "total_cost_usd": 2.5 },
        "total_cost_usd": 1.25,
        "tokens": { "current_context_tokens": 1000, "context_window_size": 10000 },
        "total_tokens": 4200,
        "context_window": 10000,
    })) {
        assert_eq!(context.model_id.as_deref(), Some("explicit-model"));
        assert_eq!(
            context.cost.as_ref().and_then(|cost| cost.total_cost_usd),
            Some(2.5)
        );
        assert_eq!(
            context
                .tokens
                .as_ref()
                .and_then(|tokens| tokens.reading())
                .and_then(|reading| reading.occupancy_tokens()),
            Some(1000)
        );
    }

    let stamped_payload = json!({
        "protocol": 1,
        "hook_event_name": "context",
        "session_id": "root",
        "rate_limits": {
            "windows": [
                { "used_percentage": 30, "duration_mins": 300 },
                {
                    "used_percentage": 60,
                    "duration_mins": 10080,
                    "observed_at": "2026-01-01T00:00:00Z"
                }
            ]
        }
    });
    for context in [
        adapter
            .observe_context("testbot", &stamped_payload)
            .expect("observe_context rate_limits")
            .context,
        adapter
            .decode_hook("context", &stamped_payload, &BTreeMap::new())
            .expect("decode_hook rate_limits")
            .observed_context()
            .expect("hook rate_limits")
            .context
            .clone(),
    ] {
        let windows = context.rate_limits.expect("stamped rate_limits").windows;
        assert_eq!(windows.len(), 2);
        assert_eq!(windows[0].used_percentage, Some(30));
        assert_eq!(windows[0].observed_at, Some(context.observed_at));
        assert_eq!(windows[1].used_percentage, Some(60));
        assert_eq!(
            windows[1].observed_at,
            Some("2026-01-01T00:00:00Z".parse().unwrap())
        );
    }

    let null_limits_payload = json!({
        "protocol": 1,
        "hook_event_name": "context",
        "session_id": "root",
        "model": "model-1",
        "rate_limits": Value::Null,
    });
    assert!(
        adapter
            .observe_context("testbot", &null_limits_payload)
            .expect("observe_context null rate_limits")
            .context
            .rate_limits
            .is_none()
    );
    assert!(
        adapter
            .decode_hook("context", &null_limits_payload, &BTreeMap::new())
            .expect("decode_hook null rate_limits")
            .observed_context()
            .expect("hook null rate_limits")
            .context
            .rate_limits
            .is_none()
    );
}

#[test]
fn blank_and_padded_envelope_fields_normalize_consistently_in_decode_and_replay() {
    let adapter = adapter();

    let blank_agent_context = adapter
        .decode_hook(
            "context",
            &json!({
                "protocol": 1,
                "hook_event_name": "context",
                "session_id": "root",
                "agent_id": "",
                "model": "m"
            }),
            &BTreeMap::new(),
        )
        .unwrap();
    assert_eq!(
        blank_agent_context.event_agent_id().map(|id| id.as_str()),
        Some("root")
    );
    assert_eq!(
        blank_agent_context.context_agent_id().map(|id| id.as_str()),
        Some("root")
    );
    assert_eq!(
        blank_agent_context
            .observed_context()
            .map(|obs| obs.agent_id.as_str()),
        Some("root")
    );

    let blank_cwd = adapter
        .decode_hook(
            "turn_start",
            &json!({
                "protocol": 1,
                "hook_event_name": "turn_start",
                "session_id": "root",
                "cwd": "   "
            }),
            &BTreeMap::new(),
        )
        .unwrap();
    assert_eq!(blank_cwd.worktree_path(), None);
    assert_eq!(blank_cwd.lifecycle().unwrap().worktree_path, None);

    let blank_session = adapter
        .decode_hook(
            "turn_start",
            &json!({
                "protocol": 1,
                "hook_event_name": "turn_start",
                "session_id": "   "
            }),
            &BTreeMap::new(),
        )
        .unwrap();
    assert_eq!(blank_session.event_agent_id(), None);
    assert_eq!(blank_session.context_agent_id(), None);
    assert_eq!(blank_session.lifecycle().unwrap().agent_id, None);

    let blank_meta = adapter
        .decode_hook(
            "turn_start",
            &json!({
                "protocol": 1,
                "hook_event_name": "turn_start",
                "session_id": "root",
                "model": "   ",
                "effort": "",
                "transcript_path": " ",
                "worktree_branch": "   "
            }),
            &BTreeMap::new(),
        )
        .unwrap();
    let meta_obs = blank_meta.lifecycle().unwrap();
    assert_eq!(meta_obs.launch.model, None);
    assert_eq!(meta_obs.launch.effort, None);
    assert_eq!(meta_obs.transcript_path, None);
    assert_eq!(meta_obs.worktree_branch, None);

    let padded_branch = adapter
        .decode_hook(
            "session_start",
            &json!({
                "protocol": 1,
                "hook_event_name": "session_start",
                "session_id": "root",
                "cwd": "/repo",
                "worktree_branch": " feat/x "
            }),
            &BTreeMap::new(),
        )
        .unwrap();
    assert_eq!(
        padded_branch
            .lifecycle()
            .unwrap()
            .worktree_branch
            .as_deref(),
        Some("feat/x")
    );

    let blank_context_payload = json!({
        "protocol": 1,
        "hook_event_name": "context",
        "session_id": "root",
        "model": "",
        "effort": "   "
    });
    for context in [
        adapter
            .observe_context("testbot", &blank_context_payload)
            .expect("observe_context blank model/effort")
            .context,
        adapter
            .decode_hook("context", &blank_context_payload, &BTreeMap::new())
            .unwrap()
            .observed_context()
            .expect("decode_hook blank model/effort")
            .context
            .clone(),
    ] {
        assert_eq!(context.model_id, None);
        assert_eq!(context.effort, None);
        let t0 = jiff::Timestamp::from_second(1_700_000_000).unwrap();
        let t1 = jiff::Timestamp::from_second(1_700_000_010).unwrap();
        let mut record = crate::agents::context::record::AgentContextRecord::new(
            "testbot",
            "root",
            AgentContext {
                model_id: Some("stored-model".into()),
                model_provider: Some("anthropic".into()),
                effort: Some("high".into()),
                ..AgentContext::new("testbot", t0)
            },
        );
        record.merge_observed("testbot", context, t1);
        assert_eq!(record.context.model_id.as_deref(), Some("stored-model"));
        assert_eq!(record.context.model_provider.as_deref(), Some("anthropic"));
        assert_eq!(record.context.effort.as_deref(), Some("high"));
    }

    let fallback_context_payload = json!({
        "protocol": 1,
        "hook_event_name": "context",
        "session_id": "root",
        "model_id": " ",
        "model": " real ",
        "effort": " high "
    });
    for context in [
        adapter
            .observe_context("testbot", &fallback_context_payload)
            .expect("observe_context fallback model")
            .context,
        adapter
            .decode_hook("context", &fallback_context_payload, &BTreeMap::new())
            .unwrap()
            .observed_context()
            .expect("decode_hook fallback model")
            .context
            .clone(),
    ] {
        assert_eq!(context.model_id.as_deref(), Some("real"));
        assert_eq!(context.effort.as_deref(), Some("high"));
    }

    let padded_context = adapter
        .decode_hook(
            "context",
            &json!({
                "protocol": 1,
                "hook_event_name": "context",
                "session_id": " root ",
                "model": "m"
            }),
            &BTreeMap::new(),
        )
        .unwrap();
    assert_eq!(
        padded_context
            .observed_context()
            .map(|obs| obs.agent_id.as_str()),
        Some("root")
    );

    let root = TempDir::new().unwrap();
    let dir = root.path().join("testbot");
    fs::create_dir_all(&dir).unwrap();
    fs::write(dir.join("README.md"), "setup").unwrap();
    fs::write(
        dir.join("agent.toml"),
        crate::agents::registry::TEST_FULL_PLUGIN_MANIFEST,
    )
    .unwrap();
    let replay_path = dir.join("padded-context.jsonl");
    fs::write(
        &replay_path,
        concat!(
            r#"{"protocol":1,"hook_event_name":"context","session_id":" root ","model":"m"}"#,
            "\n",
            r#"{"protocol":1,"hook_event_name":"context","session_id":"   ","model":"m"}"#,
            "\n",
        ),
    )
    .unwrap();
    let report = check_from_root(root.path(), "testbot", None, Some(&replay_path)).unwrap();
    let replay = report.replay.unwrap();
    assert_eq!(replay.rows.len(), 2);
    assert_eq!(replay.rows[0].signal, "context");
    assert_eq!(replay.rows[0].error, None);
    assert_eq!(replay.rows[1].signal, "rejected");
    assert_eq!(replay.rejected, 1);
}
