use super::*;
use crate::agents::AgentStatus;

mod coverage;

fn parse(source: &str) -> Scenario {
    let result = Scenario::parse("test", source);
    assert!(
        result.is_ok(),
        "valid scenario refused: {}",
        result.err().unwrap()
    );
    result.unwrap()
}

#[test]
fn not_tracked_preset_keeps_all_reasons_as_process_rows() {
    let scenario = parse("preset not-tracked");
    let snapshot = scenario.at(Duration::ZERO);
    let reasons = snapshot
        .rows()
        .filter_map(|row| {
            row.as_process()?
                .not_tracked
                .as_ref()
                .map(|note| note.reason)
        })
        .collect::<Vec<_>>();
    assert_eq!(
        reasons,
        [
            crate::agents::NotTrackedReason::HooksMissing,
            crate::agents::NotTrackedReason::HooksBlocked,
            crate::agents::NotTrackedReason::ModeNotFollowed,
        ]
    );
    assert!(
        snapshot
            .worktree_groups
            .iter()
            .all(|group| group.status_counts.is_empty())
    );
}

#[test]
fn refusals_name_clause_position_and_fix() {
    for (source, expected) in [
        (
            "scenario test length 1s\nagent @a claude\n1s @a done",
            "line 1, column 1: length must be positive and include every beat within the timestamp range",
        ),
        (
            "agent @a claude\n0s @a spawns @child codex\n1s ui select @child",
            "line 3, column 14: @child is a child of @a; use ui select @a instead",
        ),
        (
            "agent @a claude\n0s @a spwans @b codex",
            "line 2, column 7: unknown verb \"spwans\", did you mean \"spawns\"?",
        ),
        (
            "agent @a claude\n2s @a idle\n1s @a idle",
            "line 3, column 1: beat times must not decrease",
        ),
        (
            "0s @ghost idle",
            "line 1, column 4: unknown handle @ghost; declare it with agent or spawns first",
        ),
        (
            "agent @a clade",
            "line 1, column 10: unknown kind \"clade\", did you mean \"claude\"?",
        ),
        (
            "preset fleat",
            "line 1, column 8: unknown preset \"fleat\", did you mean \"fleet\"?",
        ),
        (
            "scenario test widht 54",
            "line 1, column 15: unknown setting \"widht\", did you mean \"width\"?",
        ),
        (
            "agent @a claude\n0s @a set cot $2",
            "line 2, column 11: unknown field \"cot\", did you mean \"cost\"?",
        ),
        (
            "agent @a claude\npreset fleet",
            "line 2, column 1: preset must precede agents and beats",
        ),
        (
            "agent @a claude\nagent @a codex",
            "line 2, column 7: handle @a is already declared",
        ),
        (
            "agent @a claude\n0s @a runs unquoted",
            "line 2, column 12: expected quoted task",
        ),
        (
            "agent @a claude\n0s @a set context 101%",
            "line 2, column 19: context must be 0%..100%",
        ),
        (
            "agent @a claude\n0s @a set cost $NaN",
            "line 2, column 16: cost must be a finite non-negative dollar amount",
        ),
        (
            "agent @a claude\n0s @a set call 0/0/0/100",
            "line 2, column 16: call must be fresh/cache_write/cache_read/output with nonzero input",
        ),
        (
            "agent @a claude\n0s @a set call 10/20/30",
            "line 2, column 16: call must be fresh/cache_write/cache_read/output with nonzero input",
        ),
        (
            "agent @a claude\n0s @a set call 10/20/30/40/50",
            "line 2, column 16: call must be fresh/cache_write/cache_read/output with nonzero input",
        ),
        (
            "agent @a claude\n0s @a idle extra",
            "line 2, column 12: unexpected argument",
        ),
    ] {
        let result = Scenario::parse("test", source);
        assert!(result.is_err(), "accepted invalid scenario: {source}");
        assert_eq!(result.err().unwrap().to_string(), expected, "{source}");
    }
}

#[test]
fn declarations_do_not_reuse_preset_process_or_child_panes() {
    let scenario = parse(
        "preset fleet\nagent @new claude\n0s @new spawns @child codex\n1s @new spawns @other claude",
    );
    let snapshot = scenario.at(Duration::from_secs(1));
    let panes: Vec<_> = snapshot.rows().flat_map(|row| row.pane_ids()).collect();
    let unique: std::collections::HashSet<_> = panes.iter().copied().collect();
    assert_eq!(
        unique.len(),
        panes.len(),
        "every process, root agent and child needs its own pane"
    );
}

#[test]
fn child_card_ui_verbs_name_the_parent() {
    for verb in ["select", "expand", "collapse", "click"] {
        let source = format!("agent @a claude\n0s @a spawns @child codex\n1s ui {verb} @child");
        let error = Scenario::parse("test", &source)
            .err()
            .expect("child is not a root card");
        assert!(
            error
                .to_string()
                .contains(&format!("use ui {verb} @a instead"))
        );
    }
}

#[test]
fn declarations_durations_comments_and_ui_beats_are_typed() {
    let scenario = parse(
        "# comment\nscenario story width 60 height 40 length 1m30s pets off glyphs unicode\nagent @a claude in #main\n500ms @a runs \"a # task\" # opening\n1.5s ui expand @a\n2s ui scroll down 3\n2s ui key enter",
    );
    assert_eq!(
        (scenario.name.as_str(), scenario.width, scenario.height),
        ("story", 60, 40)
    );
    assert_eq!(scenario.length, Duration::from_secs(90));
    assert_eq!(scenario.beats[0].at, Duration::from_millis(500));
    assert_eq!(scenario.beats[0].label, "opening");
    assert!(
        matches!(&scenario.beats[1].action, Action::Ui(UiAction::Expand(handle)) if handle == "a")
    );
    assert!(matches!(
        &scenario.beats[2].action,
        Action::Ui(UiAction::Scroll {
            up: false,
            count: 3
        })
    ));
    assert_eq!(
        scenario
            .at(Duration::from_secs(2))
            .rows()
            .next()
            .unwrap()
            .channel
            .as_deref(),
        Some("main")
    );
}

#[test]
fn scenario_presets_and_default_group_draw_the_root_pod() {
    const PROJECT_ROOT: &str = "/srv/code/query-engine";
    for (name, preset) in Preset::NAMED {
        let snapshot = parse(&format!("preset {name}")).at(Duration::ZERO);
        let project_root = snapshot
            .project_root
            .as_ref()
            .map(|path| path.to_string_lossy());
        let root_groups: Vec<_> = snapshot
            .worktree_groups
            .iter()
            .filter(|group| {
                group.root_lane
                    || group.key == PROJECT_ROOT
                    || project_root.as_deref() == Some(group.key.as_str())
            })
            .collect();
        let expected_branch = match preset {
            Preset::NotTracked
            | Preset::Fleet
            | Preset::Provider
            | Preset::Cockpit
            | Preset::Reach => Some("main"),
            Preset::Clocks | Preset::ClocksDone => Some("sidebar-clocks"),
            Preset::Economy => Some("provider-store"),
            Preset::Empty
            | Preset::Dashboard
            | Preset::Focus
            | Preset::Workflow
            | Preset::Redeem => None,
        };
        match expected_branch {
            Some(branch) => {
                let [root] = root_groups.as_slice() else {
                    panic!(
                        "preset {name} expected one root_lane group, got {}",
                        root_groups.len()
                    );
                };
                assert!(root.root_lane, "{name}");
                assert_eq!(root.label, crate::ids::LaneName::TRUNK, "{name}");
                assert_eq!(root.branch.as_deref(), Some(branch), "{name}");
            }
            None => {
                assert!(
                    root_groups.is_empty(),
                    "preset {name} unexpectedly carries a root-lane or project-root group"
                );
            }
        }
    }

    let snapshot = parse("agent @a claude\n0s @a idle").at(Duration::ZERO);
    let [group] = snapshot.worktree_groups.as_slice() else {
        panic!("expected one default root group");
    };
    assert!(group.root_lane, "default scenario group is root_lane");
    assert_eq!(group.label, crate::ids::LaneName::TRUNK);
    assert_eq!(group.branch.as_deref(), Some("main"));
}

#[test]
fn model_folds_verbs_children_countdown_and_real_attention_scoring() {
    let scenario = parse(
        "agent @planner claude\nagent @coder codex\n0s @coder runs \"implement\"\n1s @coder spawns @fox claude \"review\"\n2s @coder waits 5s \"review\"\n3s @fox done \"looks good\"\n8s @coder asks \"ship it?\"\n9s @coder answered\n10s @coder fails \"network\"\n11s @coder done \"shipped\"\n12s @coder idle\n13s @coder leaves",
    );
    let waiting = scenario.at(Duration::from_secs(4));
    let coder = waiting
        .rows()
        .find(|row| row.as_agent().unwrap().handle.as_deref() == Some("coder"))
        .unwrap();
    assert_eq!(coder.status(), Some(AgentStatus::Sleeping));
    assert_eq!(
        coder.as_agent().unwrap().sub_agents[0].status,
        AgentStatus::Success
    );
    let crate::agents::PendingWaitTrigger::Timer { due, .. } =
        coder.as_agent().unwrap().pending_waits[0].trigger
    else {
        panic!("expected timer")
    };
    assert_eq!(due.duration_since(waiting.now).as_secs(), 3);
    let ask = scenario.at(Duration::from_secs(8));
    let first = ask.rows().next().unwrap();
    assert_eq!(first.as_agent().unwrap().handle.as_deref(), Some("coder"));
    assert_eq!(
        first.as_agent().unwrap().ask_detail.as_deref(),
        Some("ship it?")
    );
    assert!(first.attention_score > 0);
    for (secs, status) in [
        (9, AgentStatus::Running),
        (10, AgentStatus::Failed),
        (11, AgentStatus::Success),
    ] {
        let snapshot = scenario.at(Duration::from_secs(secs));
        let coder = snapshot
            .rows()
            .find(|row| row.as_agent().unwrap().handle.as_deref() == Some("coder"))
            .unwrap();
        assert_eq!(coder.status(), Some(status), "at {secs}s");
    }
    assert_eq!(scenario.at(Duration::from_secs(13)).rows().count(), 1);
    assert_eq!(scenario.at(Duration::from_secs(4)), waiting, "seek is pure");
    assert_eq!(
        waiting.now.as_millisecond() - waiting.generated_at.as_millisecond(),
        0
    );
}

#[test]
fn presets_supply_handles_for_later_beats_and_settings_fold() {
    for preset in [
        "empty",
        "dashboard",
        "fleet",
        "provider",
        "cockpit",
        "focus",
        "economy",
        "reach",
        "clocks",
        "clocks-done",
    ] {
        let scenario = parse(&format!("preset {preset}"));
        let snapshot = scenario.at(Duration::ZERO);
        assert_eq!(snapshot.now.to_string(), "2026-06-09T12:00:00Z");
        if !matches!(preset, "empty" | "dashboard") {
            assert!(snapshot.rows().count() > 0, "{preset}");
        }
    }
    let scenario = parse(
        "scenario settings pets cat glyphs nerd-font\npreset empty\nagent @a claude\n0s @a runs \"work\"\n1s @a set context 50%\n1s @a set cost $1.25\n1s @a set tokens 12345\n1s @a set model test-model",
    );
    let snapshot = scenario.at(Duration::from_secs(1));
    let card = snapshot.rows().next().unwrap().as_agent().unwrap();
    assert_eq!(
        card.context_fill()
            .and_then(crate::agents::context::reading::ContextFill::display_percent),
        Some(50)
    );
    assert_eq!(card.usage.reading_tokens(), Some(12345));
    assert_eq!(card.model.as_deref(), Some("test-model"));
    assert_eq!(
        card.context
            .as_ref()
            .unwrap()
            .cost
            .as_ref()
            .unwrap()
            .total_cost_usd,
        Some(1.25)
    );
    assert!(snapshot.theme.pets.enabled);
    let changed_preset = parse("preset clocks\n0s @scout asks \"Ready?\"").at(Duration::ZERO);
    assert_eq!(
        changed_preset
            .rows()
            .find(|row| row.display_name() == "scout")
            .unwrap()
            .as_agent()
            .unwrap()
            .ask_detail
            .as_deref(),
        Some("Ready?")
    );
}

#[test]
fn dashboard_preset_supplies_default_config_provider_panels_without_agents() {
    let scenario = parse("preset dashboard");
    let snapshot = scenario.at(Duration::ZERO);
    assert_eq!(snapshot.rows().count(), 0);
    assert!(snapshot.worktree_groups.is_empty());
    assert_eq!(
        snapshot.theme.display.provider_tabs,
        crate::config::ProviderTabsMode::Auto
    );
    let kinds: Vec<&str> = snapshot
        .providers
        .iter()
        .map(|panel| panel.kind.as_str())
        .collect();
    assert_eq!(kinds, ["claude", "codex"]);
    for panel in &snapshot.providers {
        assert!(panel.metered, "{} must be metered", panel.kind);
        assert_eq!(
            panel.remote_control,
            crate::store::snapshot::RemoteControlBadge::Hidden,
            "{} remote control is off by default",
            panel.kind
        );
        assert!(
            panel.windows.len() >= 2,
            "{} must have subscription windows: {:?}",
            panel.kind,
            panel.windows
        );
        assert!(
            panel
                .windows
                .iter()
                .all(|w| w.used_percentage.is_some() && w.resets_at.is_some()),
            "{} windows must carry usage and reset timestamps: {:?}",
            panel.kind,
            panel.windows
        );
        assert!(panel.spending.is_some(), "{} must have spend", panel.kind);
    }
    assert!(snapshot.value_tally.is_some());
    assert!(snapshot.workspace_value_tally.is_some());
    assert!(snapshot.today_spend_live_usd.is_some());

    let with_agent = parse("preset dashboard\nagent @a claude\n0s @a done \"ready\"");
    let composed = with_agent.at(Duration::ZERO);
    assert_eq!(composed.rows().count(), 1);
    assert_eq!(composed.providers.len(), 2);
}

#[test]
fn kind_unreachable_fields_and_asks_are_refused() {
    for (script, clause) in [
        (
            "agent @a amp\n0s @a set cost $2",
            "cost is not reachable for kind amp",
        ),
        (
            "agent @a amp\n0s @a asks \"go?\"",
            "asks is not reachable for kind amp",
        ),
    ] {
        let result = Scenario::parse("test", script);
        assert!(result.is_err(), "kind-unreachable state accepted");
        assert!(result.err().unwrap().to_string().contains(clause));
    }
}

#[test]
fn defaults_and_malformed_boundaries() {
    let empty = parse("");
    assert_eq!(
        (empty.name.as_str(), empty.width, empty.height, empty.length),
        ("test", 60, 60, Duration::from_secs(3))
    );
    assert_eq!(
        parse("agent @a claude\n1m30s @a idle").length,
        Duration::from_secs(93)
    );
    for source in [
        "scenario a width 0",
        "scenario a height 65536",
        "scenario a length 0s",
        "scenario a length 1s\nagent @a claude\n2s @a idle",
        "scenario a\nscenario b",
        "preset fleet\npreset empty",
        "agent @a claude\n0s @a idle\nagent @b codex",
        "agent @a claude in #",
        "agent @a claude in ../escape",
        "agent @a claude\n0s @a runs \"unterminated",
        "agent @a claude\n0s @a runs \"quoted\"suffix",
        "agent @a claude\n0s @a waits -1s",
        "agent @a claude\n1e6s @a idle",
        "agent @a claude\n999999999999999999999999m @a idle",
        "agent @a claude\n0s @a set tokens -1",
        "agent @a claude\n0s @a set call -1/0/10/0",
        "agent @a claude\n0s @a set cost $-1",
        "agent @a claude\n0s @a spawns @a codex",
        "agent @a claude\n0s ui select @missing",
        "0s ui scroll left",
    ] {
        assert!(
            Scenario::parse("test", source).is_err(),
            "accepted {source}"
        );
    }
}

#[test]
fn scenario_context_and_tokens_reachability_pins_every_builtin() {
    let builtins: Vec<_> = crate::agents::all_definitions().collect();
    assert_eq!(builtins.len(), 18);

    let mut context_refused = Vec::new();
    let mut tokens_refused = Vec::new();
    let mut call_refused = Vec::new();
    for definition in builtins {
        let kind = definition.spec().kind;
        for (field, value, bucket) in [
            ("context", "50%", &mut context_refused),
            ("tokens", "1000", &mut tokens_refused),
            ("call", "100/200/700/50", &mut call_refused),
        ] {
            let script = format!("agent @a {kind}\n0s @a set {field} {value}");
            if let Err(err) = Scenario::parse("test", &script) {
                let text = err.to_string();
                assert!(
                    text.contains(&format!("{field} is not reachable for kind {kind}")),
                    "unexpected error for {kind} {field}: {text}"
                );
                bucket.push(kind);
            }
        }
    }
    context_refused.sort_unstable();
    tokens_refused.sort_unstable();
    call_refused.sort_unstable();
    assert_eq!(context_refused, ["amp", "minimax", "muse", "qoder"]);
    assert_eq!(tokens_refused, ["amp", "minimax", "muse", "qoder"]);
    assert_eq!(call_refused, ["amp", "minimax", "muse", "qoder"]);

    let _plugins = crate::agents::registry::overlay_standard_test_plugins();
    for (field, value) in [
        ("context", "50%"),
        ("tokens", "1000"),
        ("call", "100/200/700/50"),
    ] {
        let full_script = format!("agent @a testbot\n0s @a set {field} {value}");
        assert!(
            Scenario::parse("test", &full_script).is_ok(),
            "full plugin should accept {field}"
        );
        let minimal_script = format!("agent @a minimalbot\n0s @a set {field} {value}");
        let err = Scenario::parse("test", &minimal_script)
            .err()
            .expect("minimal plugin must refuse live context field");
        assert!(
            err.to_string()
                .contains(&format!("{field} is not reachable for kind minimalbot")),
            "unexpected error for minimalbot {field}: {err}"
        );
    }
}

#[test]
fn scenario_answered_reachability_pins_every_builtin_and_plugins() {
    let builtins: Vec<_> = crate::agents::all_definitions().collect();
    assert_eq!(builtins.len(), 18);

    let mut accepted = Vec::new();
    let mut refused = Vec::new();
    for definition in builtins {
        let kind = definition.spec().kind;
        let script = format!("agent @a {kind}\n0s @a answered");
        match Scenario::parse("test", &script) {
            Ok(_) => accepted.push(kind),
            Err(err) => {
                let text = err.to_string();
                assert!(
                    text.contains(&format!("answered is not reachable for kind {kind}")),
                    "unexpected error for {kind} answered: {text}"
                );
                refused.push(kind);
            }
        }
    }
    accepted.sort_unstable();
    refused.sort_unstable();
    assert_eq!(accepted, ["antigravity", "claude", "codex", "pi"]);
    assert_eq!(
        refused,
        [
            "amp", "copilot", "deepseek", "droid", "grok", "hermes", "kimi", "kiro", "minimax",
            "muse", "omp", "opencode", "qoder", "qwen",
        ]
    );

    let _plugins = crate::agents::registry::overlay_standard_test_plugins();
    for kind in ["testbot", "minimalbot"] {
        let script = format!("agent @a {kind}\n0s @a answered");
        let err = Scenario::parse("test", &script)
            .err()
            .expect("protocol-1 plugins must refuse answered");
        assert!(
            err.to_string()
                .contains(&format!("answered is not reachable for kind {kind}")),
            "unexpected error for {kind} answered: {err}"
        );
    }
}

#[test]
fn scenario_cost_reachability_pins_every_builtin_and_plugins() {
    let builtins: Vec<_> = crate::agents::all_definitions().collect();
    assert_eq!(builtins.len(), 18);

    let mut actual: Vec<_> = builtins
        .iter()
        .map(|definition| {
            let kind = definition.spec().kind;
            let script = format!("agent @a {kind}\n0s @a set cost $1.25");
            match Scenario::parse("test", &script) {
                Ok(_) => (kind, true),
                Err(err) => {
                    let text = err.to_string();
                    assert!(
                        text.contains(&format!("cost is not reachable for kind {kind}")),
                        "unexpected error for {kind} cost: {text}"
                    );
                    (kind, false)
                }
            }
        })
        .collect();
    actual.sort_unstable_by_key(|(kind, _)| *kind);
    assert_eq!(
        actual,
        [
            ("amp", false),
            ("antigravity", true),
            ("claude", true),
            ("codex", true),
            ("copilot", true),
            ("deepseek", true),
            ("droid", true),
            ("grok", true),
            ("hermes", false),
            ("kimi", true),
            ("kiro", false),
            ("minimax", false),
            ("muse", false),
            ("omp", true),
            ("opencode", true),
            ("pi", true),
            ("qoder", false),
            ("qwen", true),
        ]
    );

    let _plugins = crate::agents::registry::overlay_standard_test_plugins();
    assert!(
        Scenario::parse("test", "agent @a testbot\n0s @a set cost $1.25").is_ok(),
        "full plugin declaring context must accept cost"
    );
    let err = Scenario::parse("test", "agent @a minimalbot\n0s @a set cost $1.25")
        .err()
        .expect("minimal plugin without context must refuse cost");
    assert!(
        err.to_string()
            .contains("cost is not reachable for kind minimalbot"),
        "unexpected error for minimalbot cost: {err}"
    );
}

#[track_caller]
fn check_scenario_reachability(kind: &str, clause: &str, expected_error: &str) -> bool {
    let script = format!("agent @a {kind}\n0s @a {clause}");
    match Scenario::parse("test", &script) {
        Ok(_) => true,
        Err(err) => {
            assert_eq!(err.to_string(), expected_error, "{kind}: {clause}");
            false
        }
    }
}

#[test]
fn scenario_spawns_reachability_pins_every_builtin_and_plugins() {
    let builtins: Vec<_> = crate::agents::all_definitions().collect();
    assert_eq!(builtins.len(), 18);

    let mut actual: Vec<_> = builtins
        .iter()
        .map(|definition| {
            let kind = definition.spec().kind;
            let expected = format!("line 2, column 7: spawns is not reachable for kind {kind}");
            (
                kind,
                check_scenario_reachability(kind, "spawns @child claude", &expected),
            )
        })
        .collect();
    actual.sort_unstable_by_key(|(kind, _)| *kind);
    assert_eq!(
        actual,
        [
            ("amp", false),
            ("antigravity", true),
            ("claude", true),
            ("codex", true),
            ("copilot", true),
            ("deepseek", true),
            ("droid", false),
            ("grok", true),
            ("hermes", true),
            ("kimi", true),
            ("kiro", false),
            ("minimax", false),
            ("muse", false),
            ("omp", false),
            ("opencode", true),
            ("pi", true),
            ("qoder", true),
            ("qwen", true),
        ]
    );

    let cap_only_manifest = r#"protocol = 1
kind = "subcaponly"
display-name = "Sub Cap Only"
process-names = ["subcaponly"]
emits = ["session_start"]
setup-doc = "README.md"
[capabilities]
subagents = true
"#;
    let events_only_manifest = r#"protocol = 1
kind = "subeventsonly"
display-name = "Sub Events Only"
process-names = ["subeventsonly"]
emits = ["session_start", "subagent_start", "subagent_end"]
setup-doc = "README.md"
"#;
    let start_only_manifest = r#"protocol = 1
kind = "substartonly"
display-name = "Sub Start Only"
process-names = ["substartonly"]
emits = ["session_start", "subagent_start"]
setup-doc = "README.md"
[capabilities]
subagents = true
"#;
    let end_only_manifest = r#"protocol = 1
kind = "subendonly"
display-name = "Sub End Only"
process-names = ["subendonly"]
emits = ["session_start", "subagent_end"]
setup-doc = "README.md"
[capabilities]
subagents = true
"#;
    let _plugins = crate::agents::registry::overlay_test_plugins(&[
        (
            "testbot",
            crate::agents::registry::TEST_FULL_PLUGIN_MANIFEST,
        ),
        (
            "minimalbot",
            crate::agents::registry::TEST_MINIMAL_PLUGIN_MANIFEST,
        ),
        ("subcaponly", cap_only_manifest),
        ("subeventsonly", events_only_manifest),
        ("substartonly", start_only_manifest),
        ("subendonly", end_only_manifest),
    ]);
    let plugin_actual: Vec<_> = [
        "minimalbot",
        "subcaponly",
        "subendonly",
        "subeventsonly",
        "substartonly",
        "testbot",
    ]
    .into_iter()
    .map(|kind| {
        let expected = format!("line 2, column 7: spawns is not reachable for kind {kind}");
        (
            kind,
            check_scenario_reachability(kind, "spawns @child claude", &expected),
        )
    })
    .collect();
    assert_eq!(
        plugin_actual,
        [
            ("minimalbot", false),
            ("subcaponly", false),
            ("subendonly", false),
            ("subeventsonly", false),
            ("substartonly", false),
            ("testbot", true),
        ]
    );
}

#[test]
fn scenario_asks_reachability_pins_every_builtin_and_plugins() {
    let builtins: Vec<_> = crate::agents::all_definitions().collect();
    assert_eq!(builtins.len(), 18);

    let mut actual: Vec<_> = builtins
        .iter()
        .map(|definition| {
            let kind = definition.spec().kind;
            let expected = format!("line 2, column 7: asks is not reachable for kind {kind}");
            (
                kind,
                check_scenario_reachability(kind, "asks \"ship it?\"", &expected),
            )
        })
        .collect();
    actual.sort_unstable_by_key(|(kind, _)| *kind);
    assert_eq!(
        actual,
        [
            ("amp", false),
            ("antigravity", true),
            ("claude", true),
            ("codex", true),
            ("copilot", true),
            ("deepseek", true),
            ("droid", true),
            ("grok", true),
            ("hermes", true),
            ("kimi", true),
            ("kiro", true),
            ("minimax", false),
            ("muse", false),
            ("omp", true),
            ("opencode", true),
            ("pi", true),
            ("qoder", true),
            ("qwen", true),
        ]
    );

    let cap_only_manifest = r#"protocol = 1
kind = "askcaponly"
display-name = "Ask Cap Only"
process-names = ["askcaponly"]
emits = ["session_start"]
setup-doc = "README.md"
[capabilities]
native-ask-ui = true
"#;
    let event_only_manifest = r#"protocol = 1
kind = "askeventonly"
display-name = "Ask Event Only"
process-names = ["askeventonly"]
emits = ["session_start", "awaiting_input"]
setup-doc = "README.md"
"#;
    let _plugins = crate::agents::registry::overlay_test_plugins(&[
        (
            "testbot",
            crate::agents::registry::TEST_FULL_PLUGIN_MANIFEST,
        ),
        (
            "minimalbot",
            crate::agents::registry::TEST_MINIMAL_PLUGIN_MANIFEST,
        ),
        ("askcaponly", cap_only_manifest),
        ("askeventonly", event_only_manifest),
    ]);
    let plugin_actual: Vec<_> = ["askcaponly", "askeventonly", "minimalbot", "testbot"]
        .into_iter()
        .map(|kind| {
            let expected = format!("line 2, column 7: asks is not reachable for kind {kind}");
            (
                kind,
                check_scenario_reachability(kind, "asks \"ship it?\"", &expected),
            )
        })
        .collect();
    assert_eq!(
        plugin_actual,
        [
            ("askcaponly", false),
            ("askeventonly", false),
            ("minimalbot", false),
            ("testbot", true),
        ]
    );
}

#[test]
fn scenario_model_reachability_pins_every_builtin_and_plugins() {
    let builtins: Vec<_> = crate::agents::all_definitions().collect();
    assert_eq!(builtins.len(), 18);

    let mut actual: Vec<_> = builtins
        .iter()
        .map(|definition| {
            let kind = definition.spec().kind;
            let expected = format!("line 2, column 11: model is not reachable for kind {kind}");
            (
                kind,
                check_scenario_reachability(kind, "set model test-model", &expected),
            )
        })
        .collect();
    actual.sort_unstable_by_key(|(kind, _)| *kind);
    assert_eq!(
        actual,
        [
            ("amp", false),
            ("antigravity", true),
            ("claude", true),
            ("codex", true),
            ("copilot", true),
            ("deepseek", true),
            ("droid", true),
            ("grok", true),
            ("hermes", true),
            ("kimi", false),
            ("kiro", true),
            ("minimax", true),
            ("muse", false),
            ("omp", true),
            ("opencode", true),
            ("pi", true),
            ("qoder", false),
            ("qwen", true),
        ]
    );

    let context_cap_manifest = r#"protocol = 1
kind = "contextcaponly"
display-name = "Context Cap Only"
process-names = ["contextcaponly"]
emits = ["session_start"]
setup-doc = "README.md"
[capabilities]
context-usage = true
"#;
    let _plugins = crate::agents::registry::overlay_test_plugins(&[
        (
            "testbot",
            crate::agents::registry::TEST_FULL_PLUGIN_MANIFEST,
        ),
        (
            "minimalbot",
            crate::agents::registry::TEST_MINIMAL_PLUGIN_MANIFEST,
        ),
        ("contextcaponly", context_cap_manifest),
    ]);
    let plugin_actual: Vec<_> = ["contextcaponly", "minimalbot", "testbot"]
        .into_iter()
        .map(|kind| {
            let expected = format!("line 2, column 11: model is not reachable for kind {kind}");
            (
                kind,
                check_scenario_reachability(kind, "set model test-model", &expected),
            )
        })
        .collect();
    assert_eq!(
        plugin_actual,
        [
            ("contextcaponly", false),
            ("minimalbot", false),
            ("testbot", true),
        ]
    );
}

#[test]
fn set_call_keeps_derived_window_and_provider_divergence_coherent() {
    use crate::agents::context::reading::{CallSplit, ContextFill, ContextReading, ReadingBody};

    let expected_call = CallSplit::new(Some(21_000), Some(12_000), Some(82_000), Some(2_000))
        .expect("nonzero call split");

    for (label, script) in [
        (
            "tokens then call then context",
            "agent @agy antigravity\n0s @agy set tokens 160000\n0s @agy set call 21000/12000/82000/2000\n0s @agy set context 16%",
        ),
        (
            "call then tokens then context",
            "agent @agy antigravity\n0s @agy set call 21000/12000/82000/2000\n0s @agy set tokens 160000\n0s @agy set context 16%",
        ),
        (
            "context then tokens then call",
            "agent @agy antigravity\n0s @agy set context 16%\n0s @agy set tokens 160000\n0s @agy set call 21000/12000/82000/2000",
        ),
    ] {
        let snapshot = parse(script).at(Duration::ZERO);
        let card = snapshot.rows().next().unwrap().as_agent().unwrap();
        let reading = card.usage.reading().expect(label);
        assert!(
            matches!(reading.body(), ReadingBody::ProviderAndCall { .. }),
            "{label}: {reading:?}"
        );
        assert_eq!(reading.occupancy_tokens(), Some(160_000), "{label}");
        assert_eq!(reading.call(), Some(expected_call), "{label}");
        assert_eq!(card.usage.context_window, Some(1_000_000), "{label}");
        assert_eq!(
            card.context_fill().and_then(ContextFill::display_percent),
            Some(16),
            "{label}"
        );
    }

    let call_only = parse(
        "agent @a claude\n0s @a set context 20%\n0s @a set call 20000/10000/70000/500\n1s @a set call 40000/20000/140000/1000",
    );
    let at_zero = call_only.at(Duration::ZERO);
    let card_zero = at_zero.rows().next().unwrap().as_agent().unwrap();
    assert!(matches!(
        card_zero.usage.reading().map(ContextReading::body),
        Some(ReadingBody::Call(_))
    ));
    assert_eq!(card_zero.usage.context_window, Some(500_000));
    assert_eq!(
        card_zero
            .context_fill()
            .and_then(ContextFill::display_percent),
        Some(20)
    );
    let at_one = call_only.at(Duration::from_secs(1));
    let card_one = at_one.rows().next().unwrap().as_agent().unwrap();
    assert!(matches!(
        card_one.usage.reading().map(ContextReading::body),
        Some(ReadingBody::Call(_))
    ));
    assert_eq!(card_one.usage.reading_tokens(), Some(200_000));
    assert_eq!(card_one.usage.context_window, Some(500_000));
    assert_eq!(
        card_one
            .context_fill()
            .and_then(ContextFill::display_percent),
        Some(40)
    );
}

#[test]
fn set_context_preserves_exact_percent_and_zero_clears_stale_severity() {
    use crate::agents::ContextSeverity;
    use crate::agents::context::reading::ContextFill;

    let pct_snapshot =
        parse("agent @a claude\n0s @a set tokens 1000\n0s @a set context 60%").at(Duration::ZERO);
    let pct_card = pct_snapshot.rows().next().unwrap().as_agent().unwrap();
    assert_eq!(
        pct_card
            .context_fill()
            .and_then(ContextFill::display_percent),
        Some(60)
    );

    let zero_snapshot =
        parse("agent @a claude\n0s @a set tokens 180000\n0s @a set context 0%").at(Duration::ZERO);
    let zero_card = zero_snapshot.rows().next().unwrap().as_agent().unwrap();
    assert_eq!(
        zero_card
            .context_fill()
            .and_then(ContextFill::display_percent),
        Some(0)
    );
    assert_eq!(zero_card.context_severity, Some(ContextSeverity::Calm));
}
