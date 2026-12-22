use std::fs;

use serde_json::json;
use tempfile::TempDir;

use super::*;
use crate::agents::AskKind;
use crate::agents::capabilities::*;
use crate::agents::definition::IntegrationConcern;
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
    assert!(matches!(
        adapter.spec().coverage.get(IntegrationConcern::RichContext),
        ConcernCoverage::Unsupported { .. }
    ));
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
fn derives_complete_coverage_tables() {
    let spec = adapter().spec();
    let coverage = spec.coverage.iter().fold([0; 3], |mut totals, (_, row)| {
        totals[match row {
            ConcernCoverage::Wired { .. } => 0,
            ConcernCoverage::Partial { .. } => 1,
            ConcernCoverage::Unsupported { .. } => 2,
        }] += 1;
        totals
    });
    assert_eq!(coverage, [10, 1, 8]);
    let lifecycle = spec
        .lifecycle_hooks
        .iter()
        .fold([0; 3], |mut totals, (_, row)| {
            totals[match row {
                HookCoverage::Native { .. } => 0,
                HookCoverage::Derived { .. } => 1,
                HookCoverage::Absent { .. } => 2,
            }] += 1;
            totals
        });
    assert_eq!(lifecycle, [10, 1, 0]);
    assert!(
        spec.coverage
            .get(IntegrationConcern::RichContext)
            .is_wired()
    );
    assert!(!spec.has_wired_hook_install());

    let minimal = minimal_adapter();
    let expected_minimal = format!(
        "missing turn_start, turn_end in emits: declare and emit them in {}",
        minimal.plugin_dir.join("agent.toml").display()
    );
    match minimal
        .spec()
        .coverage
        .get(IntegrationConcern::TurnLifecycle)
    {
        ConcernCoverage::Unsupported { reason } => assert_eq!(reason, expected_minimal),
        other => panic!("expected unsupported turn_lifecycle, got {other:?}"),
    }

    let mut start_only_manifest = minimal.manifest.clone();
    start_only_manifest.emits = vec!["session_start".into(), "turn_start".into()];
    let start_only = build_adapter(start_only_manifest, minimal.plugin_dir.to_path_buf());
    let expected_start_only = format!(
        "missing turn_end in emits: declare and emit it in {}",
        start_only.plugin_dir.join("agent.toml").display()
    );
    match start_only
        .spec()
        .coverage
        .get(IntegrationConcern::TurnLifecycle)
    {
        ConcernCoverage::Unsupported { reason } => assert_eq!(reason, expected_start_only),
        other => panic!("expected unsupported turn_lifecycle, got {other:?}"),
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
fn plugin_state_user_coverage_pins_full_minimal_and_partial_trio_fixtures() {
    use crate::agents::{AgentDefinition, CapabilityLevel, UserCapability};

    let full = AgentDefinition::new(adapter());
    let minimal_plugin = minimal_adapter();
    let minimal = AgentDefinition::new(minimal_plugin);
    let mut start_only_manifest = minimal_plugin.manifest.clone();
    start_only_manifest.emits = vec!["session_start".into(), "turn_start".into()];
    let start_only_plugin =
        build_adapter(start_only_manifest, minimal_plugin.plugin_dir.to_path_buf());
    let start_only = AgentDefinition::new(start_only_plugin);

    assert_eq!(
        full.capability_level(UserCapability::State),
        CapabilityLevel::Full {
            note: "the plugin reports session start and every turn boundary",
        }
    );
    let minimal_reason = format!(
        "missing turn_start, turn_end in emits: declare and emit them in {}",
        minimal_plugin.plugin_dir.join("agent.toml").display()
    );
    match minimal.capability_level(UserCapability::State) {
        CapabilityLevel::Unsupported { reason } => assert_eq!(reason, minimal_reason),
        other => panic!("expected minimal State Unsupported, got {other:?}"),
    }
    let start_only_reason = format!(
        "missing turn_end in emits: declare and emit it in {}",
        start_only_plugin.plugin_dir.join("agent.toml").display()
    );
    match start_only.capability_level(UserCapability::State) {
        CapabilityLevel::Unsupported { reason } => assert_eq!(reason, start_only_reason),
        other => panic!("expected start-only State Unsupported, got {other:?}"),
    }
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
