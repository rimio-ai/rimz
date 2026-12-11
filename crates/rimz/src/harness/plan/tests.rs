use std::path::{Path, PathBuf};

use jiff::Timestamp;

use super::*;
use crate::agents::PermissionMode;
use crate::agents::{AgentStatus, LaunchParams};
use crate::config::{MachineConfig, Profile, RoleBinding, Team};
use crate::harness::ancestry::LaunchAncestry;
use crate::harness::spec::Column;
use crate::ids::{AgentKind, AgentSessionId};

fn with_auto_args(kind: &str, args: &[&str]) -> Vec<String> {
    let mut args: Vec<String> = args.iter().map(|arg| (*arg).to_owned()).collect();
    args.extend(
        crate::agents::spec_by_kind(kind)
            .unwrap()
            .launch
            .permission_args(PermissionMode::Auto),
    );
    args
}

#[test]
fn finalized_launch_warns_once_per_moved_cell_with_full_passes() {
    let stamp: crate::agents::TierStamp = serde_json::from_value(serde_json::json!({
        "tier": "senior", "model": "astra",
        "unbuildable": [{"model": "opus", "error": "user-only skill; enable model invocation"}],
        "skipped": [{"model": "fable", "reason": "logged_out"}]
    }))
    .unwrap();
    let mut moved = preset_cell("codex", &[], Some("astra"), None);
    let Cell::Agent(cell) = &mut moved else {
        unreachable!()
    };
    cell.launch.role = Some("coder".into());
    cell.launch.tier = Some(Box::new(stamp.clone()));
    let mut layout = LayoutSpec::single(moved.clone());
    layout.columns[0].rows.push(moved);
    let warnings = finalize(&mut layout, &Default::default(), &[]).unwrap();
    assert_eq!(warnings.len(), 2, "one warning per moved cell");
    for warning in warnings {
        assert_eq!(
            warning.to_string(),
            "warning: `coder` tier senior chose astra; passed opus: not buildable: user-only skill; enable model invocation; fable: logged out"
        );
    }
    for tier in [
        None,
        Some(Box::new(crate::agents::TierStamp {
            skipped: Vec::new(),
            unbuildable: Vec::new(),
            ..stamp.clone()
        })),
    ] {
        let mut layout = LayoutSpec::single(preset_cell("codex", &[], Some("astra"), None));
        layout.agent_cells_mut().next().unwrap().launch.tier = tier;
        assert!(
            finalize(&mut layout, &Default::default(), &[])
                .unwrap()
                .is_empty()
        );
    }
}

#[test]
fn antigravity_effort_max_launches_at_the_models_highest_level_with_a_notice() {
    let notice = |level: &str| {
        format!(
            "warning: `antigravity-coder` effort max is unsupported on antigravity; launching at \
             {level}"
        )
    };
    let mut actual = Vec::new();
    let mut expected = Vec::new();
    for (model, level) in [
        ("hydrogen", "xhigh"),
        ("carbon", "high"),
        ("gemini-4-carbon", "high"),
        ("flash", "high"),
        ("gemini-x", "xhigh"),
        ("claude-sonnet-5-5", "high"),
    ] {
        let mut layout = LayoutSpec::single(preset_cell(
            "antigravity",
            &["--model", model],
            Some(model),
            Some("max"),
        ));
        let warnings = finalize(&mut layout, &Default::default(), &[]).unwrap();
        let cell = layout.agent_cells().next().unwrap();
        actual.push((
            cell.launch.effort.clone(),
            warnings.iter().map(ToString::to_string).collect::<Vec<_>>(),
        ));
        expected.push((Some(level.to_owned()), vec![notice(level)]));
    }
    let mut layout = LayoutSpec::single(preset_cell(
        "antigravity",
        &["--model", "carbon", "--effort", "high"],
        Some("carbon"),
        Some("high"),
    ));
    let warnings = finalize(
        &mut layout,
        &crate::agents::LaunchPreset {
            effort: Some("max".into()),
            ..Default::default()
        },
        &[],
    )
    .unwrap();
    let cell = layout.agent_cells().next().unwrap();
    actual.push((
        cell.launch.effort.clone(),
        warnings.iter().map(ToString::to_string).collect(),
    ));
    expected.push((Some("high".to_owned()), vec![notice("high")]));
    assert_eq!(actual, expected);
    assert_eq!(cell.args, ["--model", "carbon", "--effort", "high"]);
}

/// Effort settles for the model the launch finally runs: a `--model` override and a machine pin
/// move `max` and the built-in default, and argv, the record, and the notice follow.
#[test]
fn antigravity_effort_settles_for_the_final_model() {
    let notice = |level: &str| {
        format!(
            "warning: `antigravity-coder` effort max is unsupported on antigravity; launching at \
             {level}"
        )
    };
    let pins = crate::config::MachineConfig {
        models: std::collections::BTreeMap::from([(
            AgentKind::new_unchecked("antigravity"),
            std::collections::BTreeMap::from([(
                "hydrogen".to_owned(),
                "gemini-4-carbon".to_owned(),
            )]),
        )]),
        ..Default::default()
    };
    let cases = [
        // A profile's max over hydrogen, launched with `--model carbon`.
        ("hydrogen", "max", false, Some("carbon"), None, Some("high")),
        // The built-in high over hydrogen, launched with a suffixed id.
        (
            "gemini-4-hydrogen",
            "high",
            true,
            Some("gemini-4-hydrogen-low"),
            None,
            None,
        ),
        // A profile's max over hydrogen, which the machine pins to carbon.
        ("hydrogen", "max", false, None, Some(&pins), Some("high")),
    ];
    for (model, effort, built_in, launched, machine_config, settled) in cases {
        let rendered = if effort == "max" { "xhigh" } else { effort };
        let mut layout = LayoutSpec::single(preset_cell(
            "antigravity",
            &["--model", model, "--effort", rendered],
            Some(model),
            Some(effort),
        ));
        if built_in {
            for cell in layout.agent_cells_mut() {
                cell.tuning.effort = Some(crate::harness::spec::TuningSource::BuiltIn);
            }
        }
        let preset = crate::agents::LaunchPreset {
            model: launched.map(str::to_owned),
            ..Default::default()
        };
        let warnings = finalize_launch_layout(
            &mut layout,
            LaunchFinalizeOptions {
                smart_compact: None,
                harness: None,
                permission_mode: None,
                isolation: None,
                preset: &preset,
                passthrough: &[],
                budget: None,
                max_turns: None,
                machine_config,
            },
        )
        .unwrap();
        let cell = layout.agent_cells().next().unwrap();
        let final_model = launched.unwrap_or(model);
        let args: Vec<String> = ["--model", final_model]
            .into_iter()
            .chain(settled.into_iter().flat_map(|level| ["--effort", level]))
            .map(str::to_owned)
            .collect();
        let warnings: Vec<_> = warnings.iter().map(ToString::to_string).collect();
        assert_eq!(
            (
                cell.launch.effort.as_deref(),
                cell.launch
                    .record
                    .as_deref()
                    .and_then(|record| record.effort.as_deref()),
                warnings,
                cell.args.clone(),
            ),
            (
                settled,
                settled,
                if effort == "max" {
                    vec![notice(settled.unwrap())]
                } else {
                    Vec::new()
                },
                args,
            ),
            "{model} -> {launched:?} {}",
            machine_config.is_some()
        );
    }
}

/// An Orchestrator id takes no `--effort`: agy runs another model when given one, so a profile's
/// effort, the max fallback, and a built-in default all launch without it.
#[test]
fn antigravity_orchestrator_launches_without_effort() {
    for (id, effort, built_in) in [
        ("gemini-pro-orchestrator-neon", "high", false),
        ("gemini-pro-orchestrator", "max", false),
        ("gemini-pro-orchestrator-argon", "high", true),
    ] {
        let rendered = if effort == "max" { "xhigh" } else { effort };
        let mut layout = LayoutSpec::single(preset_cell(
            "antigravity",
            &["--model", "hydrogen", "--effort", rendered],
            Some("hydrogen"),
            Some(effort),
        ));
        if built_in {
            for cell in layout.agent_cells_mut() {
                cell.tuning.effort = Some(crate::harness::spec::TuningSource::BuiltIn);
            }
        }
        let preset = crate::agents::LaunchPreset {
            model: Some(id.to_owned()),
            ..Default::default()
        };
        let warnings = finalize_launch_layout(
            &mut layout,
            LaunchFinalizeOptions {
                smart_compact: None,
                harness: None,
                permission_mode: None,
                isolation: None,
                preset: &preset,
                passthrough: &[],
                budget: None,
                max_turns: None,
                machine_config: None,
            },
        )
        .unwrap();
        let cell = layout.agent_cells().next().unwrap();
        let warnings: Vec<_> = warnings.iter().map(ToString::to_string).collect();
        assert_eq!(
            (
                cell.launch.effort.as_deref(),
                cell.launch
                    .record
                    .as_deref()
                    .and_then(|record| record.effort.as_deref()),
                cell.args.clone(),
            ),
            (None, None, vec!["--model".to_owned(), id.to_owned()]),
            "{id} {effort}"
        );
        let expected = if built_in {
            Vec::new()
        } else {
            vec![format!(
                "warning: `antigravity-coder` effort {effort} is unsupported on antigravity; launching without it"
            )]
        };
        assert_eq!(warnings, expected, "{id} {effort}");
    }
}

/// A profile's effort beside an Orchestrator id launches when `--model` moves the launch to a
/// model that takes effort, and argv and the record agree on it.
#[test]
fn antigravity_orchestrator_profile_effort_follows_a_model_override() {
    let dir = tempfile::tempdir().expect("temp dir");
    let mut machine = MachineConfig::default();
    machine.agents.profiles.0.insert(
        "planner".to_owned(),
        configured_profile(
            "antigravity",
            None,
            Some("gemini-pro-orchestrator-neon"),
            Some("low"),
            None,
        ),
    );
    let launch = effective_launch(&machine, dir.path());
    for (launched, args, effort) in [
        (
            Some("gemini-4-hydrogen"),
            &["--effort", "low", "--model", "gemini-4-hydrogen"][..],
            Some("low"),
        ),
        (None, &["--model", "gemini-pro-orchestrator-neon"][..], None),
    ] {
        let preset = crate::agents::LaunchPreset {
            model: launched.map(str::to_owned),
            ..Default::default()
        };
        let mut resolved = resolve_launch(&launch, &machine.agents.commands, Some("planner"), None)
            .expect("resolve launch");
        finalize_launch_layout(
            &mut resolved.layout,
            LaunchFinalizeOptions {
                smart_compact: None,
                harness: None,
                permission_mode: None,
                isolation: None,
                preset: &preset,
                passthrough: &[],
                budget: None,
                max_turns: None,
                machine_config: None,
            },
        )
        .expect("finalize launch");
        let cell = resolved.layout.agent_cells().next().unwrap();
        assert_eq!(
            (
                cell.args.iter().map(String::as_str).collect::<Vec<_>>(),
                cell.launch
                    .record
                    .as_deref()
                    .and_then(|record| record.effort.as_deref()),
            ),
            (args.to_vec(), effort),
            "{launched:?}"
        );
    }
}

#[test]
fn a_pin_keeps_a_cataloged_names_built_in_effort_unless_its_id_is_listed() {
    let config = crate::config::MachineConfig {
        models: std::collections::BTreeMap::from([(
            AgentKind::new_unchecked("claude"),
            std::collections::BTreeMap::from([
                ("fable".to_owned(), "claude-fable-5-2".to_owned()),
                ("opus".to_owned(), "fable".to_owned()),
            ]),
        )]),
        ..Default::default()
    };
    // fable's built-in high survives a pin to an unlisted id; opus pinned to the listed fable
    // takes fable's high over the kind-wide xhigh.
    for (model, built_in, pinned, settled) in [
        ("fable", "high", None, "high"),
        ("fable", "high", Some(&config), "high"),
        ("opus", "xhigh", Some(&config), "high"),
    ] {
        let mut layout = LayoutSpec::single(preset_cell(
            "claude",
            &["--model", model, "--effort", built_in],
            Some(model),
            Some(built_in),
        ));
        for cell in layout.agent_cells_mut() {
            cell.tuning.effort = Some(crate::harness::spec::TuningSource::BuiltIn);
        }
        finalize_launch_layout(
            &mut layout,
            LaunchFinalizeOptions {
                smart_compact: None,
                harness: None,
                permission_mode: None,
                isolation: None,
                preset: &crate::agents::LaunchPreset::default(),
                passthrough: &[],
                budget: None,
                max_turns: None,
                machine_config: pinned,
            },
        )
        .unwrap();
        let cell = layout.agent_cells().next().unwrap();
        assert_eq!(
            (
                cell.launch.effort.as_deref(),
                cell.launch
                    .record
                    .as_deref()
                    .and_then(|record| record.effort.as_deref()),
                cell.args
                    .windows(2)
                    .filter(|pair| pair[0] == "--effort")
                    .map(|pair| pair[1].as_str())
                    .collect::<Vec<_>>(),
            ),
            (Some(settled), Some(settled), vec![settled]),
            "{model} pinned: {}",
            pinned.is_some()
        );
    }
}

#[test]
fn finalized_launch_stamps_verbatim_record() {
    let mut layout = LayoutSpec::single(preset_cell("claude", &[], Some("opus[1m]"), Some("high")));
    finalize(&mut layout, &Default::default(), &[]).unwrap();
    let cell = layout.agent_cells().next().unwrap();
    assert_eq!(
        cell.launch.record.as_deref(),
        Some(&crate::agents::LaunchRecord {
            model: Some("opus[1m]".into()),
            effort: Some("high".into()),
            fast: None,
            agent: None,
            auto_compact: None,
            ..Default::default()
        })
    );
}

#[test]
fn pi_fast_keeps_the_launch_and_record_on_without_argv_or_warnings() {
    let mut layout = LayoutSpec::single(preset_cell("pi", &[], None, None));
    let warnings = finalize(
        &mut layout,
        &crate::agents::LaunchPreset {
            fast: Some(true),
            ..Default::default()
        },
        &[],
    )
    .unwrap();
    let cell = layout.agent_cells().next().unwrap();
    assert_eq!(
        (
            cell.launch.fast,
            cell.launch.record.as_deref().unwrap().fast
        ),
        (Some(true), Some(true))
    );
    assert!(warnings.is_empty(), "{warnings:?}");
    assert!(cell.args.is_empty(), "{:?}", cell.args);
}

#[test]
fn fast_override_renders_strips_stamps_and_skips_where_unsupported() {
    let on = crate::agents::LaunchPreset {
        fast: Some(true),
        ..Default::default()
    };
    let off = crate::agents::LaunchPreset {
        fast: Some(false),
        ..Default::default()
    };
    let codex_on = ["-c", "service_tier=fast", "-c", "features.fast_mode=true"];
    let codex_off = ["-c", "service_tier=default"];
    let mut layout = LayoutSpec::single(preset_cell("codex", &["--search"], None, None));
    finalize(&mut layout, &on, &[]).unwrap();
    let cell = layout.agent_cells().next().unwrap();
    assert_eq!(cell.launch.fast, Some(true));
    assert_eq!(cell.launch.record.as_deref().unwrap().fast, Some(true));
    assert_eq!(
        cell.args,
        with_auto_args("codex", &[&["--search"][..], &codex_on[..]].concat())
    );

    // A flip either way leaves exactly one of the two switches.
    for (rendered, flag, want, gone) in [
        (&codex_on[..], &off, &codex_off[..], &codex_on[..]),
        (&codex_off[..], &on, &codex_on[..], &codex_off[..]),
    ] {
        let mut layout = LayoutSpec::single(preset_cell("codex", rendered, None, None));
        finalize(&mut layout, flag, &[]).unwrap();
        let cell = layout.agent_cells().next().unwrap();
        let count = |switch: &[&str]| {
            cell.args
                .windows(switch.len())
                .filter(|part| part.iter().zip(switch).all(|(arg, want)| arg == want))
                .count()
        };
        assert_eq!((count(want), count(gone)), (1, 0), "{:?}", cell.args);
        assert_eq!(cell.launch.record.as_deref().unwrap().fast, flag.fast);
    }

    // `--no-fast` over a profile that rendered fast removes the switch; Amp has no off.
    let mut layout = LayoutSpec::single(preset_cell(
        "amp",
        &["--fast", "--dangerously-allow-all"],
        None,
        None,
    ));
    if let Some(cell) = layout.agent_cells_mut().next() {
        cell.launch.fast = Some(true);
    }
    let warnings = finalize(&mut layout, &off, &[]).unwrap();
    let cell = layout.agent_cells().next().unwrap();
    assert_eq!(cell.launch.fast, Some(false));
    assert_eq!(cell.launch.record.as_deref().unwrap().fast, Some(false));
    assert_eq!(cell.args, ["--dangerously-allow-all"]);
    assert!(warnings.is_empty(), "{warnings:?}");

    // Off stays quiet where no saved fast mode exists; on skips with the alternative.
    let mut layout = LayoutSpec::single(preset_cell("kimi", &[], None, None));
    let warnings = finalize(&mut layout, &off, &[]).unwrap();
    assert!(warnings.is_empty(), "{warnings:?}");
    let mut layout = LayoutSpec::single(preset_cell("kimi", &[], None, None));
    let warnings = finalize(&mut layout, &on, &[]).expect("unsupported fast still launches");
    let cell = layout.agent_cells().next().unwrap();
    assert_eq!(cell.launch.fast, None);
    assert_eq!(cell.launch.record.as_deref().unwrap().fast, None);
    assert!(cell.args.is_empty());
    assert_eq!(warnings.len(), 1);
    let warning = warnings[0].to_string();
    assert!(
        warning.contains("kimi") && warning.contains("fast"),
        "{warning}"
    );
    assert!(
        warning.contains("launching without") && warning.contains("kimi-for-coding-highspeed"),
        "{warning}"
    );

    // Droid can hold a saved `/fast` that no launch switch forces out, so off warns.
    let mut layout = LayoutSpec::single(preset_cell("droid", &[], None, None));
    let warnings = finalize(&mut layout, &off, &[]).expect("unforced off still launches");
    let cell = layout.agent_cells().next().unwrap();
    assert_eq!(cell.launch.record.as_deref().unwrap().fast, None);
    assert_eq!(
        warnings.iter().map(ToString::to_string).collect::<Vec<_>>(),
        [
            "warning: `droid-coder` fast off cannot be forced on droid; toggle /fast off inside the session"
        ]
    );

    // Finalization requires a registered adapter; Copilot has no fast alternative.
    let mut layout = LayoutSpec::single(preset_cell("copilot", &[], None, None));
    let warnings = finalize(&mut layout, &on, &[]).expect("unsupported fast still launches");
    assert_eq!(
        warnings.iter().map(ToString::to_string).collect::<Vec<_>>(),
        ["warning: `copilot-coder` fast is unsupported on copilot; launching without it"]
    );
}

#[test]
fn code_mode_warns_once_and_launches_without_it_where_unsupported() {
    let code_mode_cell = |kind: &str| {
        let mut cell = preset_cell(kind, &["--raw"], None, None);
        if let Cell::Agent(cell) = &mut cell {
            cell.launch.code_mode = Some(true);
        }
        LayoutSpec::single(cell)
    };
    let mut layout = code_mode_cell("copilot");
    let warnings = finalize(&mut layout, &Default::default(), &[]).unwrap();
    assert_eq!(
        warnings.iter().map(ToString::to_string).collect::<Vec<_>>(),
        ["warning: `copilot-coder` code-mode is unsupported on copilot; launching without it"]
    );
    let cell = layout.agent_cells().next().unwrap();
    assert_eq!(cell.launch.code_mode, None);
    let mut off = LayoutSpec::single(preset_cell("copilot", &["--raw"], None, None));
    finalize(&mut off, &Default::default(), &[]).unwrap();
    assert_eq!(cell.args, off.agent_cells().next().unwrap().args);

    for kind in ["claude", "codex", "opencode", "pi"] {
        let mut layout = code_mode_cell(kind);
        let warnings = finalize(&mut layout, &Default::default(), &[]).unwrap();
        assert!(warnings.is_empty(), "{kind}: {warnings:?}");
        assert_eq!(
            layout.agent_cells().next().unwrap().launch.code_mode,
            Some(true),
            "{kind}"
        );
    }
}

#[test]
fn unsupported_effort_override_warns_and_leaves_no_launch_stamp() {
    let preset = crate::agents::LaunchPreset {
        effort: Some("high".into()),
        ..Default::default()
    };
    for kind in ["amp", "kimi", "droid", "qwen", "minimax"] {
        let mut layout = LayoutSpec::single(preset_cell(kind, &[], None, None));
        let warnings = finalize(&mut layout, &preset, &[]).expect("unsupported effort launches");
        assert_eq!(
            warnings.iter().map(ToString::to_string).collect::<Vec<_>>(),
            [format!(
                "warning: `{kind}-coder` effort high is unsupported on {kind}; launching without it"
            )]
        );
        let cell = layout.agent_cells().next().unwrap();
        assert_eq!(cell.launch.effort, None);
        assert_eq!(cell.launch.record.as_deref().unwrap().effort, None);
        assert!(
            cell.args
                .iter()
                .all(|arg| !arg.contains("effort") && arg != "high")
        );
    }
}

#[test]
fn deepseek_model_refusal_and_effort_skip_name_global_tui_files() {
    let mut model_layout = LayoutSpec::single(preset_cell("deepseek", &[], None, None));
    let model_err = finalize(
        &mut model_layout,
        &crate::agents::LaunchPreset {
            model: Some("deepseek-v4-pro".into()),
            ..Default::default()
        },
        &[],
    )
    .expect_err("deepseek refuses --model")
    .to_string();
    assert!(
        model_err.contains("model.json") && !model_err.contains("in `args`"),
        "{model_err}"
    );

    let mut effort_layout = LayoutSpec::single(preset_cell("deepseek", &[], None, None));
    let effort_warnings = finalize(
        &mut effort_layout,
        &crate::agents::LaunchPreset {
            effort: Some("high".into()),
            ..Default::default()
        },
        &[],
    )
    .expect("deepseek skips --effort with a warning");
    assert_eq!(effort_warnings.len(), 1, "{effort_warnings:?}");
    let warning = effort_warnings[0].to_string();
    assert!(
        warning.contains("effort high is unsupported on deepseek")
            && warning.contains("effort.json"),
        "{warning}"
    );
    let cell = effort_layout.agent_cells().next().unwrap();
    assert_eq!(cell.launch.effort, None);
    assert_eq!(cell.launch.record.as_deref().unwrap().effort, None);

    let mut compact_layout = LayoutSpec::single(preset_cell("deepseek", &[], None, None));
    compact_layout
        .agent_cells_mut()
        .next()
        .unwrap()
        .auto_compact = Some("200000".into());
    let compact_warnings = finalize(
        &mut compact_layout,
        &crate::agents::LaunchPreset::default(),
        &[],
    )
    .expect("deepseek skips auto-compact with a warning");
    assert_eq!(
        compact_warnings
            .iter()
            .map(ToString::to_string)
            .collect::<Vec<_>>(),
        [
            "warning: `deepseek-coder` auto-compact 200000 is unsupported on deepseek; launching without it"
        ]
    );
    assert_eq!(
        compact_layout
            .agent_cells()
            .next()
            .unwrap()
            .launch
            .record
            .as_deref()
            .unwrap()
            .auto_compact,
        None
    );
}

#[test]
fn permission_mode_remap_warns_and_deepseek_child_cap_avoids_false_clamp() {
    use PermissionMode::{Ask, Auto, Plan, Yolo};

    let empty_preset = crate::agents::LaunchPreset::default();
    let finalize_mode = |kind: &str, choice: Option<PermissionModeChoice>| {
        let mut layout = LayoutSpec::single(preset_cell(kind, &[], None, None));
        let warnings = finalize_launch_layout(
            &mut layout,
            LaunchFinalizeOptions {
                smart_compact: None,
                harness: None,
                permission_mode: choice,
                isolation: None,
                preset: &empty_preset,
                passthrough: &[],
                budget: None,
                max_turns: None,
                machine_config: None,
            },
        )
        .expect("finalize");
        let mode = layout.agent_cells().next().unwrap().launch.mode;
        (
            mode,
            warnings
                .into_iter()
                .map(|w| w.to_string())
                .collect::<Vec<_>>(),
        )
    };

    for choice in [
        Some(PermissionModeChoice::Explicit(Auto)),
        Some(PermissionModeChoice::Default(Auto)),
    ] {
        let (mode, warnings) = finalize_mode("deepseek", choice);
        assert_eq!(mode, Some(Ask), "{choice:?}");
        assert_eq!(
            warnings,
            [
                "warning: `deepseek-coder`: deepseek has no automatic-approval mode under RimZ; launching in ask mode"
            ],
            "{choice:?}"
        );
    }
    for (choice, expected) in [
        (None, None),
        (Some(PermissionModeChoice::Explicit(Plan)), Some(Plan)),
        (Some(PermissionModeChoice::Explicit(Ask)), Some(Ask)),
        (Some(PermissionModeChoice::Explicit(Yolo)), Some(Yolo)),
    ] {
        let (mode, warnings) = finalize_mode("deepseek", choice);
        assert_eq!(mode, expected, "{choice:?}");
        assert!(warnings.is_empty(), "{choice:?}: {warnings:?}");
    }

    // Bare kind defaults do not warn on OpenCode or Pi; requested remaps do.
    assert_eq!(finalize_mode("opencode", None), (Some(Auto), vec![]));
    assert_eq!(
        finalize_mode("opencode", Some(PermissionModeChoice::Explicit(Ask))),
        (
            Some(Auto),
            vec!["warning: `opencode-coder`: opencode has no ask permission mode under RimZ; launching in auto mode".to_owned()],
        )
    );
    assert_eq!(finalize_mode("pi", None), (Some(Yolo), vec![]));
    assert_eq!(
        finalize_mode("pi", Some(PermissionModeChoice::Default(Auto))),
        (
            Some(Yolo),
            vec!["warning: `pi-coder`: pi has no automatic-approval mode under RimZ; launching in yolo mode".to_owned()],
        )
    );

    // An Auto parent launching a bare DeepSeek child sees Auto->Ask remap, not a parent clamp.
    let kind = AgentKind::new_unchecked("deepseek");
    let mut auto_parent = crate::agents::AgentState::stub("claude", "parent", AgentStatus::Running);
    auto_parent.mode = Some(Auto);
    assert_eq!(
        cap_child_permission(
            &kind,
            Some(&auto_parent),
            None,
            None,
            PermissionClampSource::AutoDefault,
        )
        .unwrap(),
        (PermissionModeChoice::Default(Auto), None)
    );
    assert!(check_child_permission_mode(&kind, Some(Auto), None).is_ok());

    let mut plan_parent = auto_parent.clone();
    plan_parent.mode = Some(Plan);
    assert_eq!(
        cap_child_permission(
            &kind,
            Some(&plan_parent),
            None,
            None,
            PermissionClampSource::AutoDefault,
        )
        .unwrap(),
        (
            PermissionModeChoice::Explicit(Plan),
            Some(PermissionClamp {
                mode: Plan,
                requested: Ask,
                source: PermissionClampSource::AutoDefault,
            }),
        )
    );
    assert!(
        cap_child_permission(
            &kind,
            Some(&auto_parent),
            Some(Yolo),
            None,
            PermissionClampSource::AutoDefault,
        )
        .is_err()
    );
}

#[test]
fn opencode_effort_needs_a_final_model_and_is_recorded_only_when_applicable() {
    for (profile_model, cli_model) in [
        (None, None),
        (Some("opus"), None),
        (None, Some("provider/model")),
    ] {
        let mut layout =
            LayoutSpec::single(preset_cell("opencode", &[], profile_model, Some("high")));
        let warnings = finalize(
            &mut layout,
            &crate::agents::LaunchPreset {
                model: cli_model.map(str::to_owned),
                ..Default::default()
            },
            &[],
        )
        .unwrap();
        let has_model = profile_model.or(cli_model).is_some();
        let expected = if has_model {
            Vec::new()
        } else {
            vec!["warning: `opencode-coder` effort high needs a model on opencode; launching without it; set `model:` or pass --model".to_owned()]
        };
        assert_eq!(
            warnings.iter().map(ToString::to_string).collect::<Vec<_>>(),
            expected
        );
        let cell = layout.agent_cells().next().unwrap();
        assert_eq!(cell.launch.effort.as_deref(), has_model.then_some("high"));
        assert_eq!(
            cell.launch.record.as_ref().unwrap().effort,
            cell.launch.effort
        );
    }
}

#[test]
fn unsupported_profile_effort_warns_and_leaves_no_launch_stamp() {
    let dir = tempfile::tempdir().unwrap();
    let mut machine = MachineConfig::default();
    machine.agents.profiles.0.insert(
        "worker".into(),
        configured_profile("kimi", None, None, Some("high"), None),
    );
    let launch = effective_launch(&machine, dir.path());
    let mut resolved = resolve_launch(&launch, &machine.agents.commands, Some("worker"), None)
        .expect("unsupported profile effort resolves");
    let warnings = finalize(&mut resolved.layout, &Default::default(), &[]).unwrap();
    assert_eq!(
        warnings.iter().map(ToString::to_string).collect::<Vec<_>>(),
        ["warning: `worker` effort high is unsupported on kimi; launching without it"]
    );
    let cell = resolved.layout.agent_cells().next().unwrap();
    assert_eq!(cell.launch.effort, None);
    assert_eq!(cell.launch.record.as_deref().unwrap().effort, None);
    assert!(cell.args.is_empty(), "{:?}", cell.args);
}

#[test]
fn role_tools_render_once_for_every_profile_cell_path() {
    let root = tempfile::tempdir().unwrap();
    std::fs::create_dir(root.path().join("agents")).unwrap();
    let tools =
        "[AskUserQuestion, Bash, Edit, Glob, Grep, Read, Skill, WebFetch, WebSearch, Write]";
    for (name, body) in [
        (
            "claude",
            format!("---\ndescription: Claude base\ntools: {tools}\n---\nClaude."),
        ),
        (
            "pi",
            format!("---\ndescription: Pi base\ntools: {tools}\n---\nPi."),
        ),
        (
            "worker",
            format!("---\ndescription: Worker\nharness: claude\ntools: {tools}\n---\n"),
        ),
    ] {
        std::fs::write(root.path().join(format!("agents/{name}.md")), body).unwrap();
    }
    let loaded = crate::config::definitions::load(
        root.path(),
        crate::config::definitions::SkillCheck::Skip,
        &Default::default(),
        &root.path().join("config.toml"),
        &Default::default(),
        None,
    );
    assert!(loaded.errors.is_empty(), "{:?}", loaded.errors);
    let profiles = loaded.agent_profiles;
    let teams: crate::config::TeamsConfig =
        toml::from_str("[crew]\nleader = 'lead'\nroles = [{role = 'lead', profile = 'worker'}]")
            .unwrap();
    for spec in [
        "worker",
        "claude",
        "claude-plan",
        "worker-fast",
        "claude-plan-fast",
        "crew",
        "crew.lead",
    ] {
        let mut layout = crate::harness::spec::resolve_spec_with_selection(
            Some(spec),
            &profiles,
            &profiles,
            &crate::config::CommandsConfig::default(),
            &teams,
            crate::config::Selection::default()
                .harness(Some(crate::agents::resolve_harness("pi").unwrap()))
                .model(Some("sonnet")),
        )
        .unwrap();
        let warnings = finalize(&mut layout, &Default::default(), &[]).unwrap();
        let cell = layout.agent_cells().next().unwrap();
        assert_eq!(
            cell.args.iter().filter(|arg| *arg == "--tools").count(),
            1,
            "{spec}: {:?}",
            cell.args
        );
        assert!(cell.args.windows(2).any(|args| args
            == [
                "--tools",
                "ask_user_question,bash,edit,find,grep,read,write"
            ]));
        let notices = warnings
            .iter()
            .filter_map(|warning| match warning {
                LaunchFinalizeWarning::CellNotice { notice, .. } => Some(notice),
                _ => None,
            })
            .collect::<Vec<_>>();
        assert_eq!(
            notices,
            [&crate::harness::spec::CellNotice::DroppedTools {
                tools: ["WebFetch", "WebSearch"].map(str::to_owned).to_vec(),
            }],
            "{spec}: {warnings:?}"
        );
        assert!(cell.notices.is_empty());
        assert!(
            finalize(&mut layout, &Default::default(), &[])
                .unwrap()
                .is_empty()
        );
    }
}

#[test]
fn carried_tools_warn_for_loss_and_skip_only_where_unsupported() {
    for (entries, target, expected_args, expected_notices) in [
        (
            vec!["Bash(git *)", "Read", "Read(path)", "WebSearch"],
            "pi",
            vec![
                "--model",
                "custom-model",
                "--thinking",
                "xhigh",
                "--tools",
                "bash,read",
                "--no-skills",
            ],
            vec![
                crate::harness::spec::CellNotice::DroppedTools {
                    tools: vec!["WebSearch".into()],
                },
                crate::harness::spec::CellNotice::ToolRestrictions {
                    tools: vec!["Bash".into(), "Read".into()],
                },
            ],
        ),
        (
            vec!["WebSearch"],
            "pi",
            vec![
                "--model",
                "custom-model",
                "--thinking",
                "xhigh",
                "--no-tools",
                "--no-skills",
            ],
            vec![crate::harness::spec::CellNotice::DroppedTools {
                tools: vec!["WebSearch".into()],
            }],
        ),
        (
            vec!["Read"],
            "opencode",
            vec![],
            vec![crate::harness::spec::CellNotice::ToolsNotApplied],
        ),
        (vec!["Read"], "omp", vec!["--model", "custom-model"], vec![]),
    ] {
        let root = tempfile::tempdir().unwrap();
        std::fs::create_dir(root.path().join("agents")).unwrap();
        for kind in ["claude", "pi", "opencode", "omp"] {
            std::fs::write(
                root.path().join(format!("agents/{kind}.md")),
                format!("---\ndescription: {kind} base\n---\n{kind}."),
            )
            .unwrap();
        }
        let tools_yaml = entries
            .iter()
            .map(|e| format!("'{e}'"))
            .collect::<Vec<_>>()
            .join(", ");
        std::fs::write(
            root.path().join("agents/worker.md"),
            format!("---\ndescription: Worker\nharness: claude\ntools: [{tools_yaml}]\n---\n"),
        )
        .unwrap();
        let loaded = crate::config::definitions::load(
            root.path(),
            crate::config::definitions::SkillCheck::Skip,
            &Default::default(),
            &root.path().join("config.toml"),
            &Default::default(),
            None,
        );
        assert!(loaded.errors.is_empty(), "{:?}", loaded.errors);
        let profiles = loaded.agent_profiles;
        let mut layout = crate::harness::spec::resolve_spec_with_selection(
            Some("worker"),
            &profiles,
            &profiles,
            &crate::config::CommandsConfig::default(),
            &crate::config::TeamsConfig::default(),
            crate::config::Selection::default()
                .harness(Some(crate::agents::resolve_harness(target).unwrap()))
                .model(Some("custom-model")),
        )
        .unwrap();
        let warnings = finalize(&mut layout, &Default::default(), &[]).unwrap();
        assert_eq!(
            layout.agent_cells().next().unwrap().args,
            expected_args,
            "{target}"
        );
        assert_eq!(
            warnings
                .into_iter()
                .map(|warning| match warning {
                    LaunchFinalizeWarning::CellNotice {
                        profile,
                        kind,
                        notice,
                    } => {
                        assert_eq!(profile, "worker");
                        assert_eq!(kind.as_str(), target);
                        notice
                    }
                    other => panic!("unexpected {other:?}"),
                })
                .collect::<Vec<_>>(),
            expected_notices
        );
    }
    let codex_root = tempfile::tempdir().unwrap();
    std::fs::create_dir(codex_root.path().join("agents")).unwrap();
    for (name, body) in [
        (
            "claude",
            "---\ndescription: Claude base\ntools: [Read]\n---\nClaude.",
        ),
        (
            "codex",
            "---\ndescription: Codex base\ntools: [Read]\n---\nCodex.",
        ),
        (
            "worker",
            "---\ndescription: Worker\nharness: claude\ntools: [Bash]\n---\n",
        ),
    ] {
        std::fs::write(codex_root.path().join(format!("agents/{name}.md")), body).unwrap();
    }
    let loaded = crate::config::definitions::load(
        codex_root.path(),
        crate::config::definitions::SkillCheck::Skip,
        &Default::default(),
        &codex_root.path().join("config.toml"),
        &Default::default(),
        None,
    );
    assert!(loaded.errors.is_empty(), "{:?}", loaded.errors);
    let profiles = loaded.agent_profiles;
    let mut layout = crate::harness::spec::resolve_spec_with_selection(
        Some("worker"),
        &profiles,
        &profiles,
        &crate::config::CommandsConfig::default(),
        &crate::config::TeamsConfig::default(),
        crate::config::Selection::default()
            .harness(Some(crate::agents::resolve_harness("codex").unwrap()))
            .model(Some("gpt-5.4")),
    )
    .unwrap();
    assert!(
        finalize(&mut layout, &Default::default(), &[])
            .unwrap()
            .is_empty()
    );
    let args = &layout.agent_cells().next().unwrap().args;
    for value in [
        "--strict-config",
        "features.shell_tool=true",
        "agents.enabled=false",
        "skills.include_instructions=false",
    ] {
        assert!(args.iter().any(|arg| arg == value), "{args:?}");
    }
}

#[test]
fn unsupported_auto_compact_launches_without_the_field_and_warns_once() {
    let profiles = crate::config::ProfilesConfig::from(std::collections::BTreeMap::from([(
        "compact".into(),
        Profile {
            auto_compact: Some("272k".into()),
            ..configured_profile("amp", None, None, None, None)
        },
    )]));
    let mut layout = LayoutSpec::single(Cell::Agent(
        crate::harness::spec::profile_cell("compact", &profiles).expect("profile renders"),
    ));
    let warnings = finalize(&mut layout, &Default::default(), &[]).expect("launch proceeds");
    let cell = layout.agent_cells().next().unwrap();
    assert!(cell.auto_compact.is_none());
    assert!(cell.args.is_empty());
    assert_eq!(warnings.len(), 1);
    let warning = warnings[0].to_string();
    for text in [
        "compact",
        "auto-compact",
        "272000",
        "amp",
        "launching without",
    ] {
        assert!(warning.contains(text), "{warning}");
    }
}

#[test]
fn cross_kind_harness_refuses_incompatible_model_unless_launch_replaces_it() {
    for (source, model, target, replacement, tier) in [
        ("claude", "sonnet", "codex", None, false),
        ("codex", "astra", "claude", None, false),
        ("claude", "sonnet", "codex", Some("sol"), false),
        ("claude", "sonnet", "codex", None, true),
    ] {
        let root = tempfile::tempdir().unwrap();
        std::fs::create_dir(root.path().join("agents")).unwrap();
        for kind in ["claude", "codex"] {
            std::fs::write(
                root.path().join(format!("agents/{kind}.md")),
                format!("---\ndescription: {kind} base\ntools: [Read]\n---\n{kind}."),
            )
            .unwrap();
        }
        std::fs::write(
            root.path().join("agents/worker.md"),
            format!("---\ndescription: Worker\nharness: {source}\nmodel: {model}\n---\n"),
        )
        .unwrap();
        let loaded = crate::config::definitions::load(
            root.path(),
            crate::config::definitions::SkillCheck::Skip,
            &Default::default(),
            &root.path().join("config.toml"),
            &Default::default(),
            None,
        );
        assert!(loaded.errors.is_empty(), "{:?}", loaded.errors);
        let profiles = loaded.agent_profiles;
        let harness = crate::agents::resolve_harness(target).unwrap();
        let selection = crate::config::Selection::default()
            .harness(Some(harness))
            .model(replacement)
            .tier(tier.then_some(crate::config::tiers::ModelTier::Senior));
        let resolved = crate::harness::spec::resolve_spec_with_selection(
            Some("worker"),
            &profiles,
            &profiles,
            &crate::config::CommandsConfig::default(),
            &crate::config::TeamsConfig::default(),
            selection,
        );
        if replacement.is_none() && !tier {
            let err = resolved.expect_err("harness alone must refuse").to_string();
            assert!(
                err.contains(model) && err.contains("`harness` alone does not change the model"),
                "{source} to {target}: {err}"
            );
            continue;
        }
        let mut layout = resolved.expect("replacement model or tier should launch");
        let warnings = finalize(&mut layout, &Default::default(), &[]).unwrap();
        assert!(warnings.is_empty(), "{warnings:?}");
        let cell = layout.agent_cells().next().unwrap();
        assert_eq!(cell.kind.as_str(), target);
        assert_ne!(cell.launch.model.as_deref(), Some(model));
        if let Some(replacement) = replacement {
            assert_eq!(cell.launch.model.as_deref(), Some(replacement));
        } else {
            assert!(cell.launch.tier.is_some());
        }
        assert!(cell.notices.is_empty());
    }
}

#[test]
fn compaction_default_follows_the_engine_but_declared_values_warn() {
    let root = tempfile::tempdir().unwrap();
    for namespace in ["agents", "subagents", "teams"] {
        std::fs::create_dir(root.path().join(namespace)).unwrap();
    }
    for kind in ["claude", "codex", "opencode", "pi"] {
        std::fs::write(
            root.path().join(format!("agents/{kind}.md")),
            "---\ndescription: Foundation.\n---\nBase.",
        )
        .unwrap();
    }
    for (name, extra) in [("inherited", ""), ("declared", "\nauto-compact: 272k")] {
        std::fs::write(
            root.path().join(format!("agents/{name}.md")),
            format!("---\ndescription: Probe.\nharness: claude\ntools: []{extra}\n---\n"),
        )
        .unwrap();
    }
    let loaded = crate::config::definitions::load(
        root.path(),
        crate::config::definitions::SkillCheck::Skip,
        &Default::default(),
        &root.path().join("config.toml"),
        &Default::default(),
        Some(crate::config::AutoCompactDefault::BuiltIn),
    );
    assert!(loaded.errors.is_empty(), "{:?}", loaded.errors);
    for (name, kind, warnings, value) in [
        // Amp also notes the empty tools list it cannot apply.
        ("inherited", "amp", 1, None),
        ("declared", "amp", 2, None),
        ("inherited", "pi", 0, Some("272000")),
        ("declared", "pi", 0, Some("272000")),
        ("inherited", "codex", 0, Some("272000")),
        ("declared", "codex", 0, Some("272000")),
    ] {
        let mut layout = crate::harness::spec::resolve_spec_with_selection(
            Some(name),
            &loaded.agent_profiles,
            &loaded.agent_profiles,
            &Default::default(),
            &Default::default(),
            crate::config::Selection::default()
                .harness(Some(crate::agents::resolve_harness(kind).unwrap()))
                .model(Some("custom-model")),
        )
        .expect("switched profile renders");
        let notices = finalize(&mut layout, &Default::default(), &[]).unwrap();
        assert_eq!(notices.len(), warnings, "{name} on {kind}: {notices:?}");
        let cell = layout.agent_cells().next().unwrap();
        assert_eq!(cell.auto_compact.as_deref(), value);
        if kind != "codex" {
            assert!(!cell.args.iter().any(|arg| arg.contains("compact")));
        } else {
            assert!(
                cell.args
                    .windows(2)
                    .any(|pair| pair == ["-c", "model_auto_compact_token_limit=272000"])
            );
        }
    }
}

#[test]
fn launch_preset_validation_matches_provider_support() {
    let on = crate::agents::LaunchPreset {
        fast: Some(true),
        ..Default::default()
    };
    let off = crate::agents::LaunchPreset {
        fast: Some(false),
        ..Default::default()
    };
    let effort = crate::agents::LaunchPreset {
        effort: Some("high".into()),
        ..Default::default()
    };
    assert!(validate_launch_preset("claude", &on).is_ok());
    assert!(validate_launch_preset("kimi", &off).is_ok());
    assert!(validate_launch_preset("kimi", &on).is_ok());
    let warnings = validate_launch_preset("kimi", &effort)
        .expect("unsupported effort is skipped with a warning");
    assert_eq!(
        warnings.iter().map(ToString::to_string).collect::<Vec<_>>(),
        ["warning: `kimi` effort high is unsupported on kimi; launching without it"]
    );
    assert!(matches!(
        &warnings[..],
        [LaunchFinalizeWarning::SkippedField { .. }]
    ));
    assert_eq!(validate_launch_preset("claude", &effort), Ok(vec![]));
    assert_eq!(
        validate_launch_preset(
            "hermes",
            &crate::agents::LaunchPreset {
                effort: Some("bogus".into()),
                ..Default::default()
            }
        ),
        Err(LaunchFinalizeError::PresetValue(
            crate::agents::PresetErr::UnsupportedValue {
                agent: "hermes",
                field: "effort",
                value: "bogus".into(),
                values: &[
                    "none", "minimal", "low", "medium", "high", "xhigh", "max", "ultra"
                ],
            }
        ))
    );
    let antigravity = |effort: &str| crate::agents::LaunchPreset {
        model: Some("carbon".into()),
        effort: Some(effort.into()),
        ..Default::default()
    };
    assert_eq!(
        validate_launch_preset("antigravity", &antigravity("bogus")),
        Err(LaunchFinalizeError::PresetValue(
            crate::agents::PresetErr::UnsupportedValue {
                agent: "antigravity",
                field: "effort",
                value: "bogus".into(),
                values: &["low", "medium", "high", "xhigh"],
            }
        ))
    );
    // A listed level the model lacks is agy's to refuse.
    assert_eq!(
        validate_launch_preset("antigravity", &antigravity("xhigh")),
        Ok(vec![])
    );
}

#[test]
fn off_launch_record_keeps_its_wire_bytes() {
    let record = crate::agents::LaunchRecord {
        model: Some("opus".into()),
        effort: None,
        agent: None,
        fast: None,
        auto_compact: None,
        ..Default::default()
    };
    assert_eq!(
        serde_json::to_string(&record).unwrap(),
        r#"{"model":"opus","effort":null}"#
    );
    let forced_off = crate::agents::LaunchRecord {
        fast: Some(false),
        ..record.clone()
    };
    let wire = serde_json::to_string(&forced_off).unwrap();
    assert_eq!(wire, r#"{"model":"opus","effort":null,"fast":false}"#);
    assert_eq!(
        serde_json::from_str::<crate::agents::LaunchRecord>(&wire).unwrap(),
        forced_off
    );
    let fast = crate::agents::LaunchRecord {
        fast: Some(true),
        ..record
    };
    let wire = serde_json::to_string(&fast).unwrap();
    assert_eq!(wire, r#"{"model":"opus","effort":null,"fast":true}"#);
    assert_eq!(
        serde_json::from_str::<crate::agents::LaunchRecord>(&wire).unwrap(),
        fast
    );
    assert_eq!(
        serde_json::to_string(&LaunchParams::default()).unwrap(),
        "{}"
    );
}

#[test]
fn code_mode_launch_record_keeps_wire_bytes_and_round_trips() {
    let record = crate::agents::LaunchRecord {
        model: Some("opus".into()),
        effort: None,
        agent: None,
        fast: None,
        code_mode: None,
        auto_compact: None,
        ..Default::default()
    };
    let legacy = r#"{"model":"opus","effort":null,"agent":null}"#;
    let on_record = crate::agents::LaunchRecord {
        code_mode: Some(true),
        ..record.clone()
    };
    let off_record = crate::agents::LaunchRecord {
        code_mode: Some(false),
        ..record.clone()
    };
    let wire_unset = serde_json::to_string(&record).unwrap();
    let decoded_legacy: Result<crate::agents::LaunchRecord, _> = serde_json::from_str(legacy);
    let wire_on = serde_json::to_string(&on_record).unwrap();
    let decoded_on: Result<crate::agents::LaunchRecord, _> = serde_json::from_str(&wire_on);
    let wire_off = serde_json::to_string(&off_record).unwrap();
    let decoded_off: Result<crate::agents::LaunchRecord, _> = serde_json::from_str(&wire_off);
    assert_eq!(
        (
            wire_unset.as_str(),
            decoded_legacy.ok(),
            wire_on.as_str(),
            decoded_on.ok(),
            wire_off.as_str(),
            decoded_off.ok(),
        ),
        (
            r#"{"model":"opus","effort":null}"#,
            Some(record),
            r#"{"model":"opus","effort":null,"code_mode":true}"#,
            Some(on_record),
            r#"{"model":"opus","effort":null,"code_mode":false}"#,
            Some(off_record),
        )
    );
}

#[test]
fn harness_launch_record_omits_agent_and_decodes_with_legacy_struct() {
    #[derive(Debug, PartialEq, Eq, serde::Deserialize)]
    struct LegacyLaunchRecord {
        model: Option<String>,
        effort: Option<String>,
        agent: Option<String>,
        #[serde(default)]
        fast: Option<bool>,
        #[serde(default)]
        code_mode: Option<bool>,
        #[serde(default)]
        auto_compact: Option<u64>,
        #[serde(default)]
        loop_section: Option<String>,
    }

    let plain = crate::agents::LaunchRecord {
        model: Some("opus".into()),
        effort: Some("high".into()),
        ..Default::default()
    };
    let plain_wire = serde_json::to_string(&plain).unwrap();
    assert_eq!(plain_wire, r#"{"model":"opus","effort":"high"}"#);

    let with_harness = crate::agents::LaunchRecord {
        model: Some("gpt-5".into()),
        effort: Some("medium".into()),
        harness: Some("opencode-mini".into()),
        ..Default::default()
    };
    let harness_wire = serde_json::to_string(&with_harness).unwrap();
    assert_eq!(
        harness_wire,
        r#"{"model":"gpt-5","effort":"medium","harness":"opencode-mini"}"#
    );
    assert_eq!(
        serde_json::from_str::<crate::agents::LaunchRecord>(&harness_wire).unwrap(),
        with_harness
    );

    // An older binary without `harness` ignores the new key and reads absent `agent` as `None`.
    assert_eq!(
        serde_json::from_str::<LegacyLaunchRecord>(&plain_wire).unwrap(),
        LegacyLaunchRecord {
            model: Some("opus".into()),
            effort: Some("high".into()),
            agent: None,
            fast: None,
            code_mode: None,
            auto_compact: None,
            loop_section: None,
        }
    );
    assert_eq!(
        serde_json::from_str::<LegacyLaunchRecord>(&harness_wire).unwrap(),
        LegacyLaunchRecord {
            model: Some("gpt-5".into()),
            effort: Some("medium".into()),
            agent: None,
            fast: None,
            code_mode: None,
            auto_compact: None,
            loop_section: None,
        }
    );

    // Legacy records written by older binaries keep `agent` intact through decode/re-encode.
    let legacy_wire = r#"{"model":"opus","effort":"high","agent":"reviewer"}"#;
    let decoded_legacy: crate::agents::LaunchRecord = serde_json::from_str(legacy_wire).unwrap();
    assert_eq!(decoded_legacy.agent.as_deref(), Some("reviewer"));
    assert_eq!(decoded_legacy.harness, None);
    assert_eq!(serde_json::to_string(&decoded_legacy).unwrap(), legacy_wire);
}

#[test]
fn finalize_stamps_effective_code_mode_on_launch_record() {
    let mut results = Vec::new();
    for (kind, input, expected) in [
        ("claude", Some(true), Some(true)),
        ("claude", Some(false), Some(false)),
        ("claude", None, None),
        ("codex", Some(true), Some(true)),
        ("codex", Some(false), Some(false)),
        ("opencode", Some(true), Some(true)),
        ("pi", Some(false), Some(false)),
        ("copilot", Some(true), None),
        ("copilot", Some(false), None),
    ] {
        let mut cell = preset_cell(kind, &[], None, None);
        if let Cell::Agent(cell) = &mut cell {
            cell.launch.code_mode = input;
        }
        let mut layout = LayoutSpec::single(cell);
        finalize(&mut layout, &Default::default(), &[]).unwrap();
        let cell = layout.agent_cells().next().unwrap();
        results.push((
            kind,
            input,
            cell.launch.code_mode,
            cell.launch.record.as_deref().and_then(|r| r.code_mode),
            expected,
        ));
    }
    assert_eq!(
        results
            .iter()
            .map(|(k, i, c, r, _)| (*k, *i, *c, *r))
            .collect::<Vec<_>>(),
        results
            .iter()
            .map(|(k, i, _, _, e)| (*k, *i, *e, *e))
            .collect::<Vec<_>>(),
    );
}

#[test]
fn launch_availability_matches_aliases_to_model_sub_caps() {
    let root = tempfile::tempdir().unwrap();
    let id = crate::WorkspaceId::from_project_root(root.path());
    let runtime = RuntimePaths::under(id.clone(), root.path()).unwrap();
    let state = StatePaths::under(id, root.path()).unwrap();
    let now = Timestamp::from_second(2_000_000_000).unwrap();
    let reset = now + jiff::SignedDuration::from_hours(1);
    for (kind, alias, scope, pin) in [
        ("claude", "opus", "opus", None),
        ("codex", "astra", "gpt 6 astra", None),
        ("codex", "astra", "gpt 6.1 astra", Some("gpt-6.1-astra")),
    ] {
        let mut config = MachineConfig::default();
        if let Some(pin) = pin {
            config.models.insert(
                AgentKind::new_unchecked(kind),
                [(alias.to_owned(), pin.to_owned())].into(),
            );
        }
        crate::disk::atomic::write_temp_then_rename_cache(
            &crate::agents::account::RateLimitsCache::shared_path(&runtime),
            &crate::agents::account::RateLimitsCache {
                entries: [(
                    crate::ids::LoginKey::default_for(AgentKind::new_unchecked(kind)).into(),
                    crate::agents::account::RateLimitCacheEntry {
                        limits: crate::agents::AgentRateLimits {
                            windows: vec![crate::agents::RateLimitWindow {
                                scope: Some(crate::agents::RateLimitWindowScope {
                                    id: format!("model:{scope}"),
                                    label: scope.to_owned(),
                                }),
                                used_percentage: Some(100),
                                duration_mins: Some(300),
                                resets_at: Some(reset),
                                ..Default::default()
                            }],
                        },
                        ..Default::default()
                    },
                )]
                .into(),
                ..Default::default()
            },
        )
        .unwrap();
        let availability = LaunchAvailability::read(&runtime, &state, &config, now);
        assert_eq!(
            availability.unavailable(kind, alias),
            Some(TierSkipReason::Exhausted { until: Some(reset) }),
            "{kind} {alias} with pin {pin:?} must match {scope}",
        );
        let other = if kind == "claude" {
            ("codex", "astra")
        } else {
            ("claude", "opus")
        };
        assert!(availability.unavailable(other.0, other.1).is_none());
        if pin.is_some() {
            assert!(availability.unavailable(kind, "gpt-6-astra").is_none());
        }
    }
}

#[test]
fn launch_availability_skips_a_refused_model_with_no_reset() {
    let root = tempfile::tempdir().unwrap();
    let id = crate::WorkspaceId::from_project_root(root.path());
    let runtime = RuntimePaths::under(id.clone(), root.path()).unwrap();
    let state = StatePaths::under(id, root.path()).unwrap();
    runtime.ensure_dirs().unwrap();
    let now = Timestamp::from_second(2_000_000_000).unwrap();
    crate::disk::atomic::write_temp_then_rename_cache(
        &crate::agents::account::RateLimitsCache::shared_path(&runtime),
        &crate::agents::account::RateLimitsCache {
            entries: [(
                crate::ids::LoginKey::default_for(AgentKind::new_unchecked("claude")).into(),
                crate::agents::account::RateLimitCacheEntry {
                    limits: crate::agents::AgentRateLimits {
                        windows: vec![crate::agents::RateLimitWindow {
                            used_percentage: Some(20),
                            duration_mins: Some(300),
                            resets_at: Some(now + jiff::SignedDuration::from_hours(1)),
                            ..Default::default()
                        }],
                    },
                    ..Default::default()
                },
            )]
            .into(),
            ..Default::default()
        },
    )
    .unwrap();
    std::fs::write(
        runtime.shared_model_refusals_path(),
        r#"{"logins":{"claude@default":{"fable 5.2":{"refused_at":"2033-05-18T03:00:00Z"}}}}"#,
    )
    .unwrap();
    let availability = LaunchAvailability::read(&runtime, &state, &MachineConfig::default(), now);
    for model in ["fable", "claude-fable-5-2"] {
        assert_eq!(
            availability.unavailable("claude", model),
            Some(TierSkipReason::Exhausted { until: None }),
            "{model}"
        );
    }
    for model in ["claude-fable-5-5", "opus"] {
        assert!(
            availability.unavailable("claude", model).is_none(),
            "{model}"
        );
    }
    assert!(availability.unavailable("codex", "fable").is_none());
}

#[test]
fn launch_availability_follows_the_spend_ladder() {
    use crate::agents::{ExtraCredits, RateLimitWindow, RateLimitWindowScope, ResetCredits};
    use crate::config::SpendOrder;

    let root = tempfile::tempdir().unwrap();
    let id = crate::WorkspaceId::from_project_root(root.path());
    let runtime = RuntimePaths::under(id.clone(), root.path()).unwrap();
    let state = StatePaths::under(id, root.path()).unwrap();
    let now = Timestamp::from_second(2_000_000_000).unwrap();
    let reset = now + jiff::SignedDuration::from_hours(72);
    let week = |used: u8| RateLimitWindow {
        used_percentage: Some(used),
        duration_mins: Some(10_080),
        resets_at: Some(reset),
        ..Default::default()
    };
    let opus_cap = RateLimitWindow {
        scope: Some(RateLimitWindowScope {
            id: "model:opus".into(),
            label: "opus".into(),
        }),
        ..week(100)
    };
    let banked = ResetCredits {
        count: 1,
        soonest_expiry: None,
        expiries: Vec::new(),
        effect: crate::agents::RedeemEffect::RestartsWindow,
        grants: Vec::new(),
    };
    let usable = ExtraCredits::known(None, Some(2_413.92), None);
    let seed = |kind: &str,
                windows: Vec<RateLimitWindow>,
                extra: ExtraCredits,
                resets: Option<ResetCredits>| {
        let key = crate::ids::LoginKey::default_for(AgentKind::new_unchecked(kind));
        crate::disk::atomic::write_temp_then_rename_cache(
            &crate::agents::account::RateLimitsCache::shared_path(&runtime),
            &crate::agents::account::RateLimitsCache {
                entries: [(
                    key.clone().into(),
                    crate::agents::account::RateLimitCacheEntry {
                        limits: crate::agents::AgentRateLimits { windows },
                        ..Default::default()
                    },
                )]
                .into(),
                ..Default::default()
            },
        )
        .unwrap();
        crate::disk::atomic::write_temp_then_rename_cache(
            &runtime.shared_credits_path(),
            &crate::agents::credits::CreditsCache {
                logins: [(
                    key,
                    crate::agents::credits::ProviderCreditsEntry {
                        ok: true,
                        observed_at_ms: now.as_millisecond() as u64,
                        extra_credits: Some(extra),
                        reset_credits: resets,
                        ..Default::default()
                    },
                )]
                .into(),
                ..Default::default()
            },
        )
        .unwrap();
    };
    let config = |spend_order: SpendOrder, min_gain: &str| {
        // The codex subtable alone sets the policy, so routing must resolve it per kind.
        let order = match spend_order {
            SpendOrder::CreditsFirst => "credits_first",
            SpendOrder::ResetsFirst => "resets_first",
        };
        let mut config = MachineConfig::default();
        config.harness.auto_redeem = toml::from_str(&format!(
            "[codex]\nlevel = \"paced\"\nspend_order = \"{order}\"\nmin_gain = \"{min_gain}\""
        ))
        .unwrap();
        config
    };
    let exhausted = Some(TierSkipReason::Exhausted { until: Some(reset) });

    seed("codex", vec![week(100)], usable.clone(), None);
    for order in [SpendOrder::CreditsFirst, SpendOrder::ResetsFirst] {
        let availability = LaunchAvailability::read(&runtime, &state, &config(order, "12h"), now);
        assert_eq!(availability.unavailable("codex", "sol"), None, "{order:?}");
    }

    seed(
        "codex",
        vec![week(100)],
        ExtraCredits::Disabled,
        Some(banked),
    );
    for (min_gain, expected) in [("12h", None), ("4d", exhausted.clone())] {
        let availability = LaunchAvailability::read(
            &runtime,
            &state,
            &config(SpendOrder::CreditsFirst, min_gain),
            now,
        );
        assert_eq!(
            availability.unavailable("codex", "sol"),
            expected,
            "{min_gain}"
        );
    }

    let credits_first = config(SpendOrder::CreditsFirst, "12h");
    seed("claude", vec![week(100)], usable.clone(), None);
    let availability = LaunchAvailability::read(&runtime, &state, &credits_first, now);
    assert_eq!(availability.unavailable("claude", "sonnet"), None);

    seed("claude", vec![week(40), opus_cap], usable, None);
    let availability = LaunchAvailability::read(&runtime, &state, &credits_first, now);
    assert_eq!(availability.unavailable("claude", "opus"), exhausted);
    assert_eq!(availability.unavailable("claude", "sonnet"), None);
}

#[test]
fn launch_availability_reads_model_client_account_facts() {
    use crate::agents::account::{AccountsCache, ProviderRecord};
    let root = tempfile::tempdir().unwrap();
    let id = crate::WorkspaceId::from_project_root(root.path());
    let runtime = RuntimePaths::under(id.clone(), root.path()).unwrap();
    let state = StatePaths::under(id, root.path()).unwrap();
    crate::disk::atomic::write_temp_then_rename_cache(
        &runtime.shared_accounts_path(),
        &AccountsCache {
            logins: ["pi", "opencode"]
                .map(|kind| {
                    (
                        crate::ids::LoginKey::default_for(AgentKind::new_unchecked(kind)),
                        ProviderRecord {
                            consecutive_failures: 0,
                            version_probed_at_ms: None,
                            inputs_stamp: None,
                            profile: None,
                            probe_error: None,
                            login: None,
                            probed_at_ms: 1,
                            ok: true,
                            account: None,
                            login_at_ms: None,
                            stamps: Default::default(),
                            live_credentials: Default::default(),
                        },
                    )
                })
                .into(),
        },
    )
    .unwrap();
    let availability = LaunchAvailability::read(
        &runtime,
        &state,
        &MachineConfig::default(),
        Timestamp::UNIX_EPOCH,
    );
    assert_eq!(
        ["pi", "opencode"].map(|kind| availability.unavailable(kind, "opus")),
        [
            Some(TierSkipReason::LoggedOut),
            Some(TierSkipReason::LoggedOut)
        ],
    );
}

#[test]
fn launch_availability_judges_the_pinned_account_not_the_rooms() {
    use crate::agents::account::{
        AccountsCache, ProviderRecord, RateLimitCacheEntry, RateLimitsCache,
    };
    use crate::store::writer::LaunchLogin;

    let root = tempfile::tempdir().unwrap();
    let id = crate::WorkspaceId::from_project_root(root.path());
    let runtime = RuntimePaths::under(id.clone(), root.path()).unwrap();
    let state = StatePaths::under(id, root.path()).unwrap();
    let now = Timestamp::from_second(2_000_000_000).unwrap();
    let reset = now + jiff::SignedDuration::from_hours(1);
    let config = MachineConfig {
        accounts: toml::from_str("[codex.work]\nhome = \"/srv/work\"\n").unwrap(),
        ..Default::default()
    };
    let codex = AgentKind::new_unchecked("codex");
    let room = crate::ids::LoginKey::default_for(codex.clone());
    let work = crate::ids::LoginKey::new(codex, "work".parse().unwrap());
    let pinned = |_: &AgentKind| LaunchLogin::Pinned("work".parse().unwrap());
    let publish = |spent: &crate::ids::LoginKey, logged_out: &crate::ids::LoginKey| {
        crate::disk::atomic::write_temp_then_rename_cache(
            &crate::agents::account::RateLimitsCache::shared_path(&runtime),
            &RateLimitsCache {
                entries: [(
                    spent.clone().into(),
                    RateLimitCacheEntry {
                        limits: crate::agents::AgentRateLimits {
                            windows: vec![crate::agents::RateLimitWindow {
                                used_percentage: Some(100),
                                duration_mins: Some(300),
                                resets_at: Some(reset),
                                ..Default::default()
                            }],
                        },
                        ..Default::default()
                    },
                )]
                .into(),
                ..Default::default()
            },
        )
        .unwrap();
        let record = ProviderRecord {
            consecutive_failures: 0,
            version_probed_at_ms: None,
            inputs_stamp: None,
            profile: None,
            probe_error: None,
            login: None,
            probed_at_ms: 1,
            ok: true,
            account: None,
            login_at_ms: None,
            stamps: Default::default(),
            live_credentials: Default::default(),
        };
        crate::disk::atomic::write_temp_then_rename_cache(
            &runtime.shared_accounts_path(),
            &AccountsCache {
                logins: [(logged_out.clone(), record)].into(),
            },
        )
        .unwrap();
    };

    publish(&room, &room);
    assert_eq!(
        LaunchAvailability::read(&runtime, &state, &config, now).unavailable("codex", "astra"),
        Some(TierSkipReason::LoggedOut)
    );
    assert_eq!(
        LaunchAvailability::read_as(&runtime, &state, &config, now, pinned)
            .unavailable("codex", "astra"),
        None,
        "the room account's state does not reach a pinned launch"
    );

    publish(&work, &room);
    assert_eq!(
        LaunchAvailability::read_as(&runtime, &state, &config, now, pinned)
            .unavailable("codex", "astra"),
        Some(TierSkipReason::Exhausted { until: Some(reset) })
    );
    publish(&room, &work);
    assert_eq!(
        LaunchAvailability::read_as(&runtime, &state, &config, now, pinned)
            .unavailable("codex", "astra"),
        Some(TierSkipReason::LoggedOut)
    );

    // `read_for` reads the room default and each requested login independently.
    publish(&work, &room);
    let multi = LaunchAvailability::read_for(&runtime, &state, &config, now, [work.clone()]);
    assert_eq!(
        multi.unavailable_for("codex", None, "astra"),
        Some(TierSkipReason::LoggedOut),
        "room default stays logged out"
    );
    assert_eq!(
        multi.unavailable_for("codex", Some(&work.name), "astra"),
        Some(TierSkipReason::Exhausted { until: Some(reset) }),
        "requested named login carries its own spent facts"
    );
    publish(&room, &work);
    let flipped = LaunchAvailability::read_for(&runtime, &state, &config, now, [work.clone()]);
    assert_eq!(
        flipped.unavailable_for("codex", None, "astra"),
        Some(TierSkipReason::Exhausted { until: Some(reset) }),
        "room default carries its own spent facts"
    );
    assert_eq!(
        flipped.unavailable_for("codex", Some(&work.name), "astra"),
        Some(TierSkipReason::LoggedOut),
        "named login carries its own logged-out facts"
    );
    assert_eq!(
        flipped.unavailable_for("codex", Some(&"undeclared".parse().unwrap()), "astra"),
        None,
        "an undeclared login contributes no facts"
    );

    // A logout probed while the kind had a live agent keeps the CLI version;
    // the recorded outcome, not the account's presence, is what skips it.
    let version_only = |login| ProviderRecord {
        consecutive_failures: 0,
        version_probed_at_ms: None,
        inputs_stamp: None,
        profile: None,
        probe_error: None,
        login,
        probed_at_ms: 1,
        ok: true,
        account: Some(crate::agents::AgentAccount {
            version: Some("1.0.0".to_owned()),
            ..Default::default()
        }),
        login_at_ms: None,
        stamps: Default::default(),
        live_credentials: Default::default(),
    };
    let skip = |record: ProviderRecord| {
        crate::disk::atomic::write_temp_then_rename_cache(
            &runtime.shared_accounts_path(),
            &AccountsCache {
                logins: [(room.clone(), record)].into(),
            },
        )
        .unwrap();
        LaunchAvailability::read(&runtime, &state, &config, now).unavailable("codex", "astra")
    };
    use crate::agents::account::RecordedLogin;
    assert_eq!(
        skip(version_only(Some(RecordedLogin::LoggedOut))),
        Some(TierSkipReason::LoggedOut)
    );
    for login in [Some(RecordedLogin::LoggedIn), None] {
        assert_ne!(
            skip(version_only(login)),
            Some(TierSkipReason::LoggedOut),
            "{login:?}"
        );
    }

    // A failed check keeps the last answer: routing trusts it for the
    // account TTL, read against the launch's `now`, and not past it.
    let now_ms = now.as_millisecond() as u64;
    let ttl_ms = crate::agents::account::ACCOUNTS_TTL.as_millis() as u64;
    let kept = |login, login_at_ms| ProviderRecord {
        ok: false,
        consecutive_failures: 1,
        probe_error: Some(crate::agents::account::AccountProbeError::SpawnFailed),
        probed_at_ms: now_ms,
        login: Some(login),
        login_at_ms: Some(login_at_ms),
        ..version_only(None)
    };
    assert_eq!(
        skip(kept(RecordedLogin::LoggedOut, now_ms - ttl_ms)),
        Some(TierSkipReason::LoggedOut)
    );
    assert_ne!(
        skip(kept(RecordedLogin::LoggedIn, now_ms - ttl_ms)),
        Some(TierSkipReason::LoggedOut)
    );
    assert_ne!(
        skip(kept(RecordedLogin::LoggedOut, now_ms - ttl_ms - 1)),
        Some(TierSkipReason::LoggedOut),
        "a kept answer older than the TTL is unknown"
    );
}

#[test]
fn posture_exec_request_replaces_args_and_preserves_launch_defaults() {
    use crate::harness::launch::{ExecAction, ExecRequest};

    let posture = ResumeLaunchPosture {
        args: vec!["--model".to_owned(), "opus".to_owned()],
        system_prompt_file: Some("/prompts/system.md".into()),
        append_system_prompt_files: vec!["/prompts/append.md".into()],
        team_prompt: Some(crate::harness::team_prompt::TeamPrompt {
            consensus: crate::harness::team_prompt::Consensus::BuiltIn,
            files: vec!["/prompts/team.md".into()],
        }),
        skills: Some(vec!["merge".parse().unwrap()]),
        allowed_tools: Some(vec!["Bash(git *)".parse().unwrap()]),
        isolation_default: Some(crate::config::Isolation::Scoped),
        mode: Some(PermissionMode::Auto),
        model: Some("opus".to_owned()),
        record: Some(Box::new(crate::agents::LaunchRecord {
            loop_section: Some("The original loop fire".into()),
            ..Default::default()
        })),
        ..Default::default()
    };
    let kind = AgentKind::new_unchecked("claude");
    let request = posture.exec_request(
        kind.clone(),
        ExecAction::Fork {
            session_id: "session".to_owned(),
            extra_args: vec!["discarded".to_owned()],
        },
    );
    assert_eq!(
        request,
        ExecRequest {
            action: ExecAction::Fork {
                session_id: "session".to_owned(),
                extra_args: posture.args.clone(),
            },
            system_prompt_file: posture.system_prompt_file.clone(),
            append_system_prompt_files: posture.append_system_prompt_files.clone(),
            team_prompt: posture.team_prompt.clone(),
            skills: posture.skills.clone(),
            allowed_tools: posture.allowed_tools.clone(),
            isolation_default: posture.isolation_default,
            ..ExecRequest::bare_launch(kind, Vec::new())
        }
    );
}

#[test]
fn child_isolation_cap_respects_parent_and_request_source() {
    use crate::config::Isolation::{Host, Sandbox, Scoped};
    let levels = [Host, Scoped, Sandbox];
    let choices = [None, Some(Host), Some(Scoped), Some(Sandbox)];
    for parent in choices {
        for child_override in choices {
            for child_default in choices {
                for machine in levels {
                    let result =
                        cap_child_isolation(parent, child_override, child_default, machine);
                    let resolved = child_override.or(child_default).unwrap_or(machine);
                    let capped_by_parent = parent == Some(Sandbox) && resolved != Sandbox;
                    if capped_by_parent && child_override.is_some() {
                        let error = result.unwrap_err().to_string();
                        assert!(error.contains("sandbox parent"), "{error}");
                        assert!(
                            error.contains(&format!("--isolation {resolved}")),
                            "{error}"
                        );
                        assert!(
                            !error.contains("a subagent never runs looser than its parent"),
                            "{error}"
                        );
                        continue;
                    }
                    let capped = result.unwrap();
                    assert_eq!(
                        capped.isolation,
                        if capped_by_parent {
                            Some(Sandbox)
                        } else {
                            child_override
                        },
                        "parent={parent:?}, override={child_override:?}, default={child_default:?}, machine={machine:?}"
                    );
                    assert_eq!(
                        capped.clamped.is_some(),
                        capped_by_parent,
                        "parent={parent:?}, override={child_override:?}, default={child_default:?}, machine={machine:?}"
                    );
                    if let Some(source) = capped.clamped {
                        let notice = source.to_string();
                        assert!(notice.contains("sandbox"), "{notice}");
                        assert!(notice.contains(&resolved.to_string()), "{notice}");
                        assert!(
                            notice.contains(if child_default.is_some() {
                                "definition"
                            } else {
                                "machine policy"
                            }),
                            "{notice}"
                        );
                    }
                }
            }
        }
    }
}

#[test]
fn child_permission_ranking_orders_grants_not_declaration_order() {
    use PermissionMode::{Ask, Auto, Plan, Yolo};
    for pair in [Plan, Ask, Auto, Yolo].windows(2) {
        assert!(pair[0].rank() < pair[1].rank(), "{pair:?}");
    }
}

#[test]
fn child_permission_cap_refuses_explicit_grants_above_the_parent() {
    use PermissionMode::{Ask, Auto, Plan, Yolo};
    let kind = AgentKind::new_unchecked("claude");
    for mode in [Some(Auto), Some(Ask), Some(Plan), None, Some(Yolo)] {
        let mut caller = crate::agents::AgentState::stub("claude", "parent", AgentStatus::Running);
        caller.mode = mode;
        let result = cap_child_permission(
            &kind,
            Some(&caller),
            Some(Yolo),
            None,
            PermissionClampSource::AutoDefault,
        );
        if mode == Some(Yolo) {
            assert_eq!(
                result.unwrap(),
                (PermissionModeChoice::Explicit(Yolo), None)
            );
            continue;
        }
        assert!(result.is_err(), "yolo must be refused under {mode:?}");
        let error = result.unwrap_err().to_string();
        for text in [
            "yolo",
            "a subagent never runs looser than its parent",
            "--yolo",
            "mode: yolo",
        ] {
            assert!(error.contains(text), "{error}");
        }
        let parent = mode.map_or_else(|| "unrecorded".to_owned(), |mode| mode.to_string());
        assert!(error.contains(&parent), "{error}");
        if mode.is_none() {
            assert!(error.contains("treated as auto"), "{error}");
        }
    }
}

#[test]
fn child_permission_defaults_lower_with_their_source_and_preserve_stricter_modes() {
    use PermissionMode::{Ask, Auto, Plan, Yolo};
    let kind = AgentKind::new_unchecked("claude");
    for (parent, default, source, expected) in [
        (Some(Ask), None, PermissionClampSource::AutoDefault, Ask),
        (Some(Plan), None, PermissionClampSource::AutoDefault, Plan),
        (
            None,
            Some(Yolo),
            PermissionClampSource::ProfileDefault,
            Auto,
        ),
        (
            Some(Auto),
            Some(Yolo),
            PermissionClampSource::ModeCell,
            Auto,
        ),
    ] {
        let mut caller = crate::agents::AgentState::stub("claude", "parent", AgentStatus::Running);
        caller.mode = parent;
        assert_eq!(
            cap_child_permission(&kind, Some(&caller), None, default, source).unwrap(),
            (
                PermissionModeChoice::Explicit(expected),
                Some(PermissionClamp {
                    mode: expected,
                    requested: default.unwrap_or(Auto),
                    source
                }),
            )
        );
    }
    for parent in [None, Some(Plan), Some(Ask), Some(Auto), Some(Yolo)] {
        let mut caller = crate::agents::AgentState::stub("claude", "parent", AgentStatus::Running);
        caller.mode = parent;
        for default in [None, Some(Plan), Some(Ask), Some(Auto), Some(Yolo)] {
            if default.unwrap_or(Auto).rank() > parent.unwrap_or(Auto).rank() {
                continue;
            }
            assert_eq!(
                cap_child_permission(
                    &kind,
                    Some(&caller),
                    None,
                    default,
                    PermissionClampSource::ProfileDefault
                )
                .unwrap(),
                (PermissionModeChoice::Default(Auto), None,)
            );
        }
    }
    for explicit in [None, Some(Yolo)] {
        assert_eq!(
            cap_child_permission(
                &kind,
                None,
                explicit,
                Some(Yolo),
                PermissionClampSource::ProfileDefault
            )
            .unwrap(),
            (
                explicit.map_or(
                    PermissionModeChoice::Default(Auto),
                    PermissionModeChoice::Explicit
                ),
                None,
            )
        );
    }
}

#[test]
fn child_permission_resume_refuses_replayed_modes_above_the_current_parent() {
    use PermissionMode::{Ask, Auto, Plan, Yolo};
    let kind = AgentKind::new_unchecked("claude");
    for (parent, child) in [
        (Some(Ask), Some(Yolo)),
        (None, Some(Yolo)),
        (Some(Plan), None),
    ] {
        let result = check_child_permission_mode(&kind, parent, child);
        assert!(result.is_err(), "resume {child:?} under {parent:?}");
        let error = result.unwrap_err().to_string();
        assert!(
            error.contains(&child.unwrap_or(Auto).to_string()),
            "{error}"
        );
        assert!(error.contains("launch a new child"), "{error}");
        let parent = parent.map_or_else(|| "unrecorded".to_owned(), |mode| mode.to_string());
        assert!(error.contains(&parent), "{error}");
    }
    for mode in [Plan, Ask, Auto, Yolo] {
        assert!(check_child_permission_mode(&kind, Some(mode), Some(mode)).is_ok());
        assert!(check_child_permission_mode(&kind, Some(Yolo), Some(mode)).is_ok());
    }
}

#[test]
fn child_permission_resume_maps_defaults_and_ceiling_by_kind() {
    use PermissionMode::{Ask, Auto, Plan, Yolo};
    for kind in ["pi", "opencode"] {
        let kind = AgentKind::new_unchecked(kind);
        for parent in [Some(Plan), Some(Ask), Some(Auto), None] {
            for child in [None, Some(Plan), Some(Ask), Some(Auto)] {
                assert!(
                    check_child_permission_mode(&kind, parent, child).is_ok(),
                    "{kind} child {child:?} under {parent:?}"
                );
            }
        }
    }
    assert!(
        check_child_permission_mode(&AgentKind::new_unchecked("pi"), Some(Ask), Some(Yolo)).is_ok()
    );
    assert!(
        check_child_permission_mode(
            &AgentKind::new_unchecked("opencode"),
            Some(Auto),
            Some(Yolo)
        )
        .is_err()
    );
}

#[test]
fn cell_posture_projection_covers_every_agent_cell_field() {
    let mut cell = AgentCell {
        notices: Vec::new(),
        empty_dir: None,
        timeout: None,
        resume_model_override: false,
        isolation_default: None,
        kind: AgentKind::new_unchecked("codex"),
        args: vec!["--model".to_owned(), "o3".to_owned()],
        auto_compact: None,
        tuning: Default::default(),
        system_prompt_file: Some(PathBuf::from("system.md").into()),
        append_system_prompt_files: vec![PathBuf::from("append.md").into()],
        team_prompt: None,
        leads_team: false,
        skills: Some(vec!["merge".parse().unwrap()]),
        seat_consensus_skill: true,
        mcps: Some(vec!["rimz-lsp".parse().unwrap()]),
        no_skill_tool: true,
        rimz_capabilities: Some(vec!["rimz-lsp:deferred".parse().unwrap()]),
        allowed_tools: Some(vec!["Read".parse().unwrap()]),
        tools: Some(vec!["Read".to_owned()]),
        discarded_legacy_agent: Some("reviewer".to_owned()),
        degraded_to_bare: true,
        launch: LaunchParams {
            mode: Some(PermissionMode::Yolo),
            model: Some("o3".to_owned()),
            effort: Some("high".to_owned()),
            budget: Some("$10".to_owned()),
            code_mode: Some(true),
            ..Default::default()
        },
    };
    let AgentCell {
        notices,
        empty_dir: _,
        timeout: _,
        resume_model_override,
        isolation_default,
        kind: _,
        auto_compact,
        tuning,
        args,
        system_prompt_file,
        append_system_prompt_files,
        team_prompt,
        leads_team: _,
        skills,
        seat_consensus_skill,
        mcps,
        no_skill_tool,
        rimz_capabilities,
        allowed_tools,
        tools,
        discarded_legacy_agent,
        degraded_to_bare,
        launch,
    } = cell.clone();

    assert_eq!(
        ResumeLaunchPosture::from(&cell),
        ResumeLaunchPosture {
            resume_model_override,
            notices,
            record: None,
            tier: None,
            isolation_default,
            isolation: launch.isolation,
            args,
            auto_compact,
            tuning,
            system_prompt_file,
            append_system_prompt_files,
            team_prompt,
            skills,
            seat_consensus_skill,
            mcps,
            no_skill_tool,
            rimz_capabilities,
            allowed_tools,
            tools,
            mode: launch.mode,
            model: launch.model,
            effort: launch.effort,
            fast: launch.fast,
            code_mode: launch.code_mode,
            budget: launch.budget,
            discarded_legacy_agent,
            degraded_to_bare,
        }
    );
    for skills in [None, Some(Vec::new())] {
        cell.skills.clone_from(&skills);
        assert_eq!(ResumeLaunchPosture::from(&cell).skills, skills);
    }
    for mcps in [None, Some(Vec::new())] {
        cell.mcps.clone_from(&mcps);
        let posture = ResumeLaunchPosture::from(&cell);
        assert_eq!(posture.mcps, mcps);
        assert_eq!(
            posture
                .exec_request(
                    cell.kind.clone(),
                    crate::harness::launch::ExecAction::Launch {
                        prompt: None,
                        extra_args: Vec::new()
                    }
                )
                .mcps,
            mcps
        );
    }
    cell.isolation_default = Some(crate::config::Isolation::Host);
    assert_eq!(
        ResumeLaunchPosture::from(&cell).isolation_default,
        cell.isolation_default
    );
}

fn role_binding(role: &str) -> RoleBinding {
    RoleBinding {
        signals: Vec::new(),
        owns: Vec::new(),
        flip_compact: None,
        idle_compact: None,
        smart_compact: None,
        keep_warm: None,
        role: role.to_owned(),
        profile: format!("{role}-profile"),
        mode: None,
        model: None,
        effort: None,
        fast: None,
        budget: None,
        auto_compact: None,
    }
}

fn agent_cell_with_role(role: Option<&str>) -> Cell {
    Cell::Agent(AgentCell {
        notices: Vec::new(),
        empty_dir: None,
        timeout: None,
        resume_model_override: false,
        isolation_default: None,
        kind: AgentKind::new_unchecked("claude"),
        auto_compact: None,
        tuning: Default::default(),
        args: Vec::new(),
        system_prompt_file: None,
        append_system_prompt_files: Vec::new(),
        team_prompt: None,
        leads_team: false,
        skills: None,
        seat_consensus_skill: false,
        mcps: None,
        no_skill_tool: false,
        rimz_capabilities: None,
        allowed_tools: None,
        tools: None,
        discarded_legacy_agent: None,
        degraded_to_bare: false,
        launch: LaunchParams {
            profile: role.map(|role| format!("{role}-profile")),
            role: role.map(ToOwned::to_owned),
            ..Default::default()
        },
    })
}

#[derive(Clone, Copy, Debug)]
enum RequestField {
    Resume,
    Prompt,
    Name,
    LaunchId,
    Profile,
    Role,
    Team,
    LaunchGroup,
    LaunchOrdinal,
    Channel,
    Model,
    Effort,
}

fn assert_request_field(argv: &[String], field: RequestField, value: &str) {
    let request = exec_request(argv);
    let channel = request
        .identity
        .params
        .lane
        .as_ref()
        .map(|lane| lane.routing_name().to_string());
    let actual = match field {
        RequestField::Resume => match &request.action {
            crate::harness::launch::ExecAction::Resume { session_id, .. } => {
                Some(session_id.as_str())
            }
            _ => None,
        },
        RequestField::Prompt => match &request.action {
            crate::harness::launch::ExecAction::Launch { prompt, .. } => prompt.as_deref(),
            _ => None,
        },
        RequestField::Name => request.identity.name.as_deref(),
        RequestField::LaunchId => request.identity.launch_id.as_deref(),
        RequestField::Profile => request.identity.params.profile.as_deref(),
        RequestField::Role => request.identity.params.role.as_deref(),
        RequestField::Team => request.identity.params.team.as_deref(),
        RequestField::LaunchGroup => request.identity.params.launch_group.as_deref(),
        RequestField::Channel => channel.as_deref(),
        RequestField::Model => request.identity.params.model.as_deref(),
        RequestField::Effort => request.identity.params.effort.as_deref(),
        RequestField::LaunchOrdinal => {
            assert_eq!(request.identity.params.launch_ordinal, value.parse().ok());
            return;
        }
    };
    assert!(
        actual == Some(value),
        "missing `{field:?}={value}` in {argv:?}"
    );
}

fn named_lane(checkout: &str, name: &str) -> crate::ids::Lane {
    crate::ids::Lane::own(crate::ids::LaneHome::Trunk, checkout)
        .named(name.parse().expect("lane name"))
}

fn exec_request(argv: &[String]) -> crate::harness::launch::ExecRequest {
    let payload = argv
        .windows(2)
        .find_map(|pair| (pair[0] == "--request-file").then_some(pair[1].as_str()))
        .expect("exec request path");
    let payload = std::fs::read_to_string(payload).expect("exec request contents");
    let worktree = argv
        .windows(2)
        .find_map(|pair| (pair[0] == "--worktree-path").then(|| Path::new(pair[1].as_str())));
    crate::harness::launch::decode_exec_request(&argv[3], worktree, &payload)
        .expect("decode exec request")
}

fn preset_cell(kind: &str, args: &[&str], model: Option<&str>, effort: Option<&str>) -> Cell {
    Cell::Agent(AgentCell {
        notices: Vec::new(),
        empty_dir: None,
        timeout: None,
        resume_model_override: false,
        isolation_default: None,
        kind: AgentKind::new_unchecked(kind),
        auto_compact: None,
        tuning: Default::default(),
        args: args.iter().map(|value| (*value).to_owned()).collect(),
        system_prompt_file: None,
        append_system_prompt_files: Vec::new(),
        team_prompt: None,
        leads_team: false,
        skills: None,
        seat_consensus_skill: false,
        mcps: None,
        no_skill_tool: false,
        rimz_capabilities: None,
        allowed_tools: None,
        tools: None,
        discarded_legacy_agent: None,
        degraded_to_bare: false,
        launch: LaunchParams {
            profile: Some(format!("{kind}-coder")),
            model: model.map(str::to_owned),
            effort: effort.map(str::to_owned),
            ..Default::default()
        },
    })
}

fn finalize<'a>(
    layout: &mut LayoutSpec,
    preset: &'a crate::agents::LaunchPreset,
    passthrough: &'a [String],
) -> std::result::Result<Vec<LaunchFinalizeWarning>, LaunchFinalizeError> {
    finalize_launch_layout(
        layout,
        LaunchFinalizeOptions {
            smart_compact: None,
            harness: None,
            permission_mode: None,
            isolation: None,
            preset,
            passthrough,
            budget: None,
            max_turns: None,
            machine_config: None,
        },
    )
}

fn configured_profile(
    agent: &str,
    mode: Option<PermissionMode>,
    model: Option<&str>,
    effort: Option<&str>,
    system_prompt_file: Option<PathBuf>,
) -> Profile {
    Profile {
        empty_dir: None,
        variant: None,
        definition: None,
        kind_defaults: false,
        kind_base: false,
        built_in_base: false,
        base_native_wins: Vec::new(),
        tools: None,
        auto_compact_default: None,
        model_tier: None,
        tier_stamp: None,
        agent: agent.to_owned(),
        isolation: None,
        description: None,
        subagents: None,
        model_reminder: None,
        keep_warm: None,
        headroom: None,
        idle_compact: None,
        smart_compact: None,
        mode,
        model: model.map(str::to_owned),
        inherit_model: false,
        effort: effort.map(str::to_owned),
        fast: None,
        code_mode: None,
        budget: None,
        timeout: None,
        auto_compact: None,
        system_prompt_file: system_prompt_file.map(Into::into),
        append_system_prompt_files: Vec::new(),
        skills: None,
        seat_consensus_skill: false,
        mcps: None,
        allowed_tools: None,
        env: Default::default(),
    }
}

fn effective_launch(
    machine: &MachineConfig,
    project_root: &Path,
) -> crate::config::effective::LaunchAgents {
    crate::config::effective::load_with_roots(
        machine,
        project_root,
        &project_root.join("config-home"),
    )
    .expect("effective launch config")
}

fn finalized_smart_compact_warnings(
    config: &str,
    spec: &str,
    scope: crate::config::effective::ProfileScope,
    native_window: Option<&str>,
) -> Vec<String> {
    let mut machine: MachineConfig = toml::from_str(config).unwrap();
    let tables: toml::Table = toml::from_str(config).unwrap();
    machine.agents.profiles = tables["agents"]["profiles"].clone().try_into().unwrap();
    if let Some(teams) = tables["agents"].get("teams") {
        machine.agents.teams = teams.clone().try_into().unwrap();
    }
    if let Some(profiles) = tables
        .get("subagents")
        .and_then(|table| table.get("profiles"))
    {
        machine.subagents.profiles = profiles.clone().try_into().unwrap();
    }
    let dir = tempfile::tempdir().unwrap();
    let effective = effective_launch(&machine, dir.path());
    let mut resolved = super::resolve_launch(
        &effective,
        scope,
        &machine.agents.commands,
        Some(spec),
        &crate::config::Selection::default(),
        EmbeddedAdmission::None,
    )
    .unwrap();
    if let Some(window) = native_window {
        for cell in resolved.layout.agent_cells_mut() {
            cell.auto_compact = Some(window.into());
        }
    }
    finalize_launch_layout(
        &mut resolved.layout,
        LaunchFinalizeOptions {
            smart_compact: Some(LaunchCompactPolicy::new(
                &effective,
                &machine.harness,
                scope,
                resolved.team_name.as_deref(),
            )),
            harness: None,
            permission_mode: None,
            isolation: None,
            preset: &Default::default(),
            passthrough: &[],
            budget: None,
            max_turns: None,
            machine_config: None,
        },
    )
    .unwrap()
    .into_iter()
    .map(|warning| warning.to_string())
    .collect()
}

#[test]
fn finalized_smart_compact_warns_only_for_explicit_skipping_seats() {
    use crate::config::effective::ProfileScope::{Agents, Subagents};

    let root = tempfile::tempdir().unwrap();
    let sub_root = tempfile::tempdir().unwrap();
    std::fs::create_dir(root.path().join("agents")).unwrap();
    std::fs::create_dir(sub_root.path().join("subagents")).unwrap();
    for (dir, rel, body) in [
        (
            root.path(),
            "agents/codex.md",
            "---\ndescription: Codex base\ntools: [Read]\n---\nCodex.",
        ),
        (
            root.path(),
            "agents/base.md",
            "---\ndescription: Base\nharness: amp\nsmart-compact: 200k\n---\n",
        ),
        (
            root.path(),
            "agents/coder.md",
            "---\ndescription: Coder\nextends: base\n---\n",
        ),
        (
            root.path(),
            "agents/muted.md",
            "---\ndescription: Muted\nextends: base\nsmart-compact: off\n---\n",
        ),
        (
            root.path(),
            "agents/enabled.md",
            "---\ndescription: Enabled\nharness: codex\nsmart-compact: 200k\n---\n",
        ),
        (
            sub_root.path(),
            "subagents/coder.md",
            "---\ndescription: Sub coder\nharness: kiro\nsmart-compact: 60%\n---\n",
        ),
    ] {
        std::fs::write(dir.join(rel), body).unwrap();
    }
    let mut machine =
        MachineConfig::parse_text(&root.path().join("config.toml"), "", root.path()).unwrap();
    let sub_machine =
        MachineConfig::parse_text(&sub_root.path().join("config.toml"), "", sub_root.path())
            .unwrap();
    machine.subagents.profiles = sub_machine.subagents.profiles;
    machine.agents.teams = toml::from_str(
        "[forge]\nleader = 'reviewer'\nroles = [{role = 'reviewer', profile = 'coder', smart-compact = '70%', flip-compact = 'off'}]",
    )
    .unwrap();
    let dir = tempfile::tempdir().unwrap();
    let effective = effective_launch(&machine, dir.path());
    for (spec, scope, expected) in [
        (
            "coder",
            Agents,
            vec![
                "warning: `coder` smart-compact 200000 tokens: amp skips the mid-turn smart-compaction reminder (no compact command)",
            ],
        ),
        (
            "forge.reviewer",
            Agents,
            vec![
                "warning: `coder` smart-compact 70%: amp skips the mid-turn smart-compaction reminder (no compact command)",
            ],
        ),
        (
            "coder",
            Subagents,
            vec![
                "warning: `coder` smart-compact 60%: kiro skips the mid-turn smart-compaction reminder (no compaction signal)",
            ],
        ),
        ("muted", Agents, vec![]),
        ("enabled", Agents, vec![]),
        ("amp", Agents, vec![]),
        ("codex", Agents, vec![]),
    ] {
        let mut resolved = super::resolve_launch(
            &effective,
            scope,
            &machine.agents.commands,
            Some(spec),
            &crate::config::Selection::default(),
            EmbeddedAdmission::None,
        )
        .unwrap();
        let actual: Vec<String> = finalize_launch_layout(
            &mut resolved.layout,
            LaunchFinalizeOptions {
                smart_compact: Some(LaunchCompactPolicy::new(
                    &effective,
                    &machine.harness,
                    scope,
                    resolved.team_name.as_deref(),
                )),
                harness: None,
                permission_mode: None,
                isolation: None,
                preset: &Default::default(),
                passthrough: &[],
                budget: None,
                max_turns: None,
                machine_config: None,
            },
        )
        .unwrap()
        .into_iter()
        .map(|warning| warning.to_string())
        .collect();
        assert_eq!(actual, expected, "{spec} {scope:?}");
    }
}

#[test]
fn finalized_smart_compact_compares_only_effective_token_windows() {
    use crate::config::effective::ProfileScope::Agents;

    for (line, native, expected) in [
        (
            Some("200k"),
            Some("200k"),
            vec![
                "warning: `coder` smart-compact 200000 tokens is at or above its auto-compact 200000 tokens; the provider compacts first",
            ],
        ),
        (
            Some("250k"),
            Some("200k"),
            vec![
                "warning: `coder` smart-compact 250000 tokens is at or above its auto-compact 200000 tokens; the provider compacts first",
            ],
        ),
        (
            None,
            Some("200k"),
            vec![
                "warning: `coder` smart-compact 258000 tokens is at or above its auto-compact 200000 tokens; the provider compacts first",
            ],
        ),
        (
            Some("190k"),
            Some("200k"),
            vec![
                "warning: `coder` smart-compact's second reminder at 209000 tokens is at or above its auto-compact 200000 tokens; only the first fires",
            ],
        ),
        // The fallback line's second reminder past a native window warns nothing.
        (None, Some("280k"), vec![]),
        (Some("150k"), Some("200k"), vec![]),
        (Some("70%"), Some("200k"), vec![]),
        (Some("200k"), Some("70%"), vec![]),
        (Some("off"), Some("200k"), vec![]),
        (Some("200k"), None, vec![]),
    ] {
        let mut config =
            "[harness]\nauto_compact = 'off'\n[agents.profiles.coder]\nagent = 'codex'\n"
                .to_owned();
        if let Some(line) = line {
            config.push_str(&format!("smart-compact = '{line}'\n"));
        }
        if let Some(native) = native.filter(|value| *value != "70%") {
            config.push_str(&format!("auto-compact = '{native}'\n"));
        }
        assert_eq!(
            finalized_smart_compact_warnings(
                &config,
                "coder",
                Agents,
                native.filter(|value| *value == "70%"),
            ),
            expected,
            "line {line:?}, native {native:?}"
        );
    }
    // A kind that skips the reminder warns of that alone, never of a second reminder.
    let config = "[harness]\nauto_compact = 'off'\n[agents.profiles.coder]\nagent = 'kimi'\nsmart-compact = '240k'\nauto-compact = '250k'\n";
    assert_eq!(
        finalized_smart_compact_warnings(config, "coder", Agents, None),
        vec![
            "warning: `coder` auto-compact 250000 is unsupported on kimi; launching without it",
            "warning: `coder` smart-compact 240000 tokens: kimi skips the mid-turn smart-compaction reminder (no hook context)",
        ]
    );
}

#[test]
fn finalized_smart_compact_names_rimz_when_ceiling_is_rimz_enforced() {
    use crate::config::effective::ProfileScope::Agents;

    let config = "[harness]\nauto_compact = 'off'\n[agents.profiles.coder]\nagent = 'antigravity'\nsmart-compact = '300k'\nauto-compact = '250k'\n";
    assert_eq!(
        finalized_smart_compact_warnings(config, "coder", Agents, None),
        vec![
            "warning: `coder` smart-compact 300000 tokens is at or above its auto-compact 250000 tokens; RimZ compacts first",
        ]
    );
}

#[test]
fn failed_definitions_refuse_only_the_requested_launch() {
    use crate::config::effective::ProfileScope;

    let root = tempfile::tempdir().unwrap();
    for namespace in ["agents", "subagents", "teams"] {
        std::fs::create_dir(root.path().join(namespace)).unwrap();
    }
    std::fs::write(
        root.path().join("agents/codex.md"),
        "---\ndescription: Codex base\ntools: [Read]\n---\nCodex base.",
    )
    .unwrap();
    for (namespace, name) in [
        ("agents", "broken"),
        ("subagents", "child"),
        ("teams", "crew"),
    ] {
        std::fs::write(
            root.path().join(namespace).join(format!("{name}.md")),
            "invalid frontmatter",
        )
        .unwrap();
    }
    std::fs::write(
        root.path().join("agents/good.md"),
        "---\ndescription: Good\nharness: codex\ntools: []\n---\n",
    )
    .unwrap();
    let machine =
        MachineConfig::parse_text(&root.path().join("config.toml"), "", root.path()).unwrap();
    let launch = effective_launch(&machine, root.path());
    for (name, scope, failed_name) in [
        ("broken", ProfileScope::Agents, "broken"),
        ("child", ProfileScope::Subagents, "child"),
        ("crew", ProfileScope::Agents, "crew"),
        ("crew.worker", ProfileScope::Agents, "crew"),
        ("good,broken", ProfileScope::Agents, "broken"),
    ] {
        let error = super::resolve_launch(
            &launch,
            scope,
            &machine.agents.commands,
            Some(name),
            &crate::config::Selection::default(),
            EmbeddedAdmission::None,
        )
        .unwrap_err();
        assert_eq!(
            error.to_string(),
            machine.definition_failure_for(failed_name).unwrap()
        );
    }
    resolve_launch(&launch, &machine.agents.commands, Some("good"), None).unwrap();
    assert!(matches!(
        resolve_launch(
            &launch,
            &machine.agents.commands,
            Some("never-defined"),
            None
        ),
        Err(ResolveLaunchError::Layout(
            crate::harness::spec::LayoutErr::UnknownSpec(_)
        ))
    ));
    assert!(matches!(
        resolve_launch(
            &launch,
            &machine.agents.commands,
            Some("codex,never-defined"),
            None
        ),
        Err(ResolveLaunchError::Layout(
            crate::harness::spec::LayoutErr::UnknownCell(_)
        ))
    ));

    std::fs::create_dir_all(root.path().join(".rimz/agents")).unwrap();
    std::fs::write(
        root.path().join(".rimz/agents/broken.md"),
        "---\ndescription: Project broken override\nharness: codex\n---\n",
    )
    .unwrap();
    let launch = effective_launch(&machine, root.path());
    assert!(matches!(
        resolve_launch(&launch, &machine.agents.commands, Some("broken"), None),
        Err(ResolveLaunchError::Effective(
            crate::config::effective::EffectiveConfigErr::Blocked { .. }
        ))
    ));
    crate::trust::grant_with_roots(root.path(), &root.path().join("config-home")).unwrap();
    let launch = effective_launch(&machine, root.path());
    assert!(resolve_launch(&launch, &machine.agents.commands, Some("broken"), None).is_ok());
    assert_eq!(
        resolve_launch(&launch, &machine.agents.commands, Some("crew"), None)
            .unwrap_err()
            .to_string(),
        machine.definition_failure_for("crew").unwrap()
    );
}

#[test]
fn failed_kind_base_refuses_bare_mini_runtime() {
    let root = tempfile::tempdir().unwrap();
    std::fs::create_dir(root.path().join("agents")).unwrap();
    std::fs::write(
        root.path().join("agents/opencode.md"),
        "---\ndescription: Base\n---\n",
    )
    .unwrap();
    let machine =
        MachineConfig::parse_text(&root.path().join("config.toml"), "", root.path()).unwrap();
    let launch = effective_launch(&machine, root.path());
    let actual = [
        crate::config::effective::ProfileScope::Agents,
        crate::config::effective::ProfileScope::Subagents,
    ]
    .map(|scope| {
        super::resolve_launch(
            &launch,
            scope,
            &machine.agents.commands,
            Some("opencode-mini"),
            &crate::config::Selection::default(),
            EmbeddedAdmission::None,
        )
        .err()
        .map(|error| error.to_string())
    });
    let detail = machine.definition_failure_for("opencode").unwrap();
    assert_eq!(actual, [(); 2].map(|_| Some(detail.clone())));
}

#[test]
fn failed_kind_bases_refuse_bare_cells_and_overrides() {
    use crate::config::effective::ProfileScope;

    let root = tempfile::tempdir().unwrap();
    std::fs::create_dir(root.path().join("agents")).unwrap();
    std::fs::write(root.path().join("agents/amp.md"), "invalid frontmatter").unwrap();
    let mut machine =
        MachineConfig::parse_text(&root.path().join("config.toml"), "", root.path()).unwrap();
    for (name, kind) in [("good", "codex"), ("legacy", "amp")] {
        machine.agents.profiles.0.insert(
            name.to_owned(),
            configured_profile(kind, None, None, None, None),
        );
    }
    let launch = effective_launch(&machine, root.path());
    let mut actual = Vec::new();
    for scope in [ProfileScope::Agents, ProfileScope::Subagents] {
        for (spec, harness_override) in [
            (Some("amp"), None),
            (Some("amp,term"), None),
            (Some("amp-ask"), None),
            (None, Some("amp")),
            (Some("codex"), Some("amp")),
        ] {
            actual.push(
                super::resolve_launch(
                    &launch,
                    scope,
                    &machine.agents.commands,
                    spec,
                    &crate::config::Selection::default()
                        .harness(
                            harness_override.map(|n| crate::agents::resolve_harness(n).unwrap()),
                        )
                        .model(harness_override.map(|_| "custom-model")),
                    EmbeddedAdmission::None,
                )
                .err()
                .map(|error| error.to_string()),
            );
        }
    }
    actual.push(
        super::resolve_launch(
            &launch,
            ProfileScope::Agents,
            &machine.agents.commands,
            Some("good"),
            &crate::config::Selection::default()
                .harness(Some(crate::agents::resolve_harness("amp").unwrap()))
                .model(Some("custom-model")),
            EmbeddedAdmission::None,
        )
        .err()
        .map(|error| error.to_string()),
    );
    assert_eq!(actual, vec![machine.definition_failure_for("amp"); 11],);
    assert_eq!(
        super::resolve_launch(
            &launch,
            ProfileScope::Agents,
            &machine.agents.commands,
            Some("legacy"),
            &crate::config::Selection::default(),
            EmbeddedAdmission::None,
        )
        .unwrap_err()
        .to_string(),
        machine.definition_failure_for("amp").unwrap()
    );
}

#[test]
fn failed_kind_bases_refuse_project_profile_chains_in_each_launch_shape() {
    use crate::config::effective::ProfileScope;

    let root = tempfile::tempdir().unwrap();
    for directory in [
        "agents",
        "subagents",
        "teams",
        ".rimz/agents",
        ".rimz/subagents",
        ".rimz/teams",
    ] {
        std::fs::create_dir_all(root.path().join(directory)).unwrap();
    }
    std::fs::write(
        root.path().join("agents/codex.md"),
        "---\ndescription: Codex base\ntools: [Read]\n---\nCodex base.\n",
    )
    .unwrap();
    for path in ["agents/claude.md", "subagents/amp.md", "teams/good-crew.md"] {
        std::fs::write(root.path().join(path), "invalid frontmatter").unwrap();
    }
    let machine =
        MachineConfig::parse_text(&root.path().join("config.toml"), "", root.path()).unwrap();
    for (rel, body) in [
        (
            ".rimz/agents/myprof.md",
            "---\ndescription: My prof\nharness: claude\n---\n",
        ),
        (
            ".rimz/agents/inherited.md",
            "---\ndescription: Inherited\nextends: myprof\n---\n",
        ),
        (
            ".rimz/agents/good-codex.md",
            "---\ndescription: Good codex\nharness: codex\n---\n",
        ),
        (
            ".rimz/agents/other-failure.md",
            "---\ndescription: Other failure\nharness: amp\n---\n",
        ),
        (
            ".rimz/subagents/sub-codex.md",
            "---\ndescription: Sub codex\nharness: codex\n---\n",
        ),
        (
            ".rimz/subagents/child.md",
            "---\ndescription: Child\nharness: claude\n---\n",
        ),
        (
            ".rimz/teams/crew.md",
            "---\nleader: worker\nstages: [Plan]\nroles:\n  - role: worker\n    profile: myprof\n    owns: [Plan]\n---\nBody.\n",
        ),
        (
            ".rimz/teams/good-crew.md",
            "---\nleader: worker\nstages: [Plan]\nroles:\n  - role: worker\n    profile: good-codex\n    owns: [Plan]\n---\nBody.\n",
        ),
    ] {
        std::fs::write(root.path().join(rel), body).unwrap();
    }
    crate::trust::grant_with_roots(root.path(), &root.path().join("config-home")).unwrap();
    let launch = effective_launch(&machine, root.path());
    let cases = [
        (ProfileScope::Agents, Some("myprof"), None),
        (ProfileScope::Agents, Some("inherited"), None),
        (ProfileScope::Agents, Some("myprof"), Some("codex")),
        (ProfileScope::Agents, Some("good-codex"), Some("claude")),
        (ProfileScope::Agents, Some("myprof,term"), None),
        (ProfileScope::Agents, Some("codex,term"), Some("claude")),
        (ProfileScope::Agents, None, Some("claude")),
        (ProfileScope::Subagents, Some("child"), None),
        (ProfileScope::Subagents, Some("child-fast"), None),
        (ProfileScope::Subagents, Some("child"), Some("codex")),
        (ProfileScope::Subagents, Some("codex"), Some("claude")),
        (ProfileScope::Subagents, Some("sub-codex"), Some("claude")),
        (ProfileScope::Agents, Some("crew"), None),
        (ProfileScope::Agents, Some("crew.worker"), None),
        (ProfileScope::Agents, Some("crew"), Some("codex")),
        (ProfileScope::Subagents, Some("crew"), None),
        (ProfileScope::Subagents, Some("crew.worker"), None),
        (ProfileScope::Subagents, Some("crew.worker"), Some("codex")),
    ];
    let claude_failure = machine.definition_failure_for("claude").unwrap();
    for (scope, spec, harness_override) in cases {
        let model = harness_override.map(|name| match name {
            "claude" => "sonnet",
            _ => "gpt-5.4",
        });
        let err = super::resolve_launch(
            &launch,
            scope,
            &machine.agents.commands,
            spec,
            &crate::config::Selection::default()
                .harness(harness_override.map(|n| crate::agents::resolve_harness(n).unwrap()))
                .model(model),
            EmbeddedAdmission::None,
        )
        .unwrap_err()
        .to_string();
        assert!(
            err.contains(&claude_failure),
            "({scope:?}, {spec:?}, {harness_override:?}): expected `{claude_failure}` in `{err}`"
        );
    }
    for (scope, spec) in [
        (ProfileScope::Agents, "good-codex"),
        (ProfileScope::Subagents, "sub-codex"),
        (ProfileScope::Agents, "good-crew"),
        (ProfileScope::Subagents, "good-crew.worker"),
    ] {
        super::resolve_launch(
            &launch,
            scope,
            &machine.agents.commands,
            Some(spec),
            &crate::config::Selection::default(),
            EmbeddedAdmission::None,
        )
        .unwrap();
    }
    let other_failure = resolve_launch(
        &launch,
        &machine.agents.commands,
        Some("other-failure"),
        None,
    )
    .unwrap_err()
    .to_string();
    assert!(
        other_failure.contains(&machine.definition_failure_for("amp").unwrap()),
        "{other_failure}"
    );

    for rel in [".rimz/agents/claude.md", ".rimz/subagents/claude.md"] {
        std::fs::write(
            root.path().join(rel),
            "---\ndescription: Shadow\nharness: claude\n---\n",
        )
        .unwrap();
    }
    crate::trust::grant_with_roots(root.path(), &root.path().join("config-home")).unwrap();
    let shadowed = effective_launch(&machine, root.path());
    assert!(
        shadowed.project_definition_errors().iter().any(|e| e
            .message
            .contains("harness base for claude cannot be declared")),
        "{:?}",
        shadowed.project_definition_errors()
    );
    for (scope, spec) in [
        (ProfileScope::Agents, "claude"),
        (ProfileScope::Subagents, "claude"),
        (ProfileScope::Agents, "myprof"),
        (ProfileScope::Agents, "inherited"),
        (ProfileScope::Agents, "crew.worker"),
        (ProfileScope::Subagents, "child"),
    ] {
        let err = super::resolve_launch(
            &shadowed,
            scope,
            &machine.agents.commands,
            Some(spec),
            &crate::config::Selection::default(),
            EmbeddedAdmission::None,
        )
        .unwrap_err()
        .to_string();
        assert!(err.contains(&claude_failure), "{scope:?} {spec}: {err}");
    }
}

#[test]
fn declared_team_layers_report_failed_kind_bases_at_each_launch_doorway() {
    use crate::config::effective::ProfileScope;

    let root = tempfile::tempdir().unwrap();
    for dir in ["agents", ".rimz/agents", ".rimz/subagents", ".rimz/teams"] {
        std::fs::create_dir_all(root.path().join(dir)).unwrap();
    }
    std::fs::write(root.path().join("agents/claude.md"), "invalid frontmatter").unwrap();
    std::fs::write(
        root.path().join("agents/codex.md"),
        "---\ndescription: Codex base\ntools: [Read]\n---\nCodex.",
    )
    .unwrap();
    for (rel, body) in [
        (
            ".rimz/agents/worker.md",
            "---\ndescription: Worker\nharness: claude\n---\n",
        ),
        (
            ".rimz/agents/inherited.md",
            "---\ndescription: Inherited\nextends: worker\n---\n",
        ),
        (
            ".rimz/agents/bare.md",
            "---\ndescription: Bare\nharness: codex\n---\n",
        ),
        (
            ".rimz/subagents/child-override.md",
            "---\ndescription: Child\nharness: claude\n---\n",
        ),
        (
            ".rimz/teams/crew.md",
            "---\nleader: lead\nstages: [Plan]\nroles:\n  - role: lead\n    profile: inherited\n    owns: [Plan]\n---\nBody.\n",
        ),
        (
            ".rimz/teams/other.md",
            "---\nleader: lead\nstages: [Plan]\nroles:\n  - role: lead\n    profile: bare\n    owns: [Plan]\n---\nBody.\n",
        ),
    ] {
        std::fs::write(root.path().join(rel), body).unwrap();
    }
    crate::trust::grant_with_roots(root.path(), root.path()).unwrap();
    let machine =
        MachineConfig::parse_text(&root.path().join("config.toml"), "", root.path()).unwrap();
    let detail = machine.definition_failure_for("claude").unwrap();
    let launch =
        crate::config::effective::load_with_roots(&machine, root.path(), root.path()).unwrap();
    let mut actual = Vec::new();
    for scope in [ProfileScope::Agents, ProfileScope::Subagents] {
        for (spec, harness_override) in [
            ("crew", None),
            ("crew.lead", None),
            ("crew", Some("codex")),
            ("other", Some("claude")),
            ("other.lead", Some("claude")),
        ] {
            let model = harness_override.map(|name| match name {
                "claude" => "sonnet",
                _ => "gpt-5.4",
            });
            actual.push(
                super::resolve_launch(
                    &launch,
                    scope,
                    &Default::default(),
                    Some(spec),
                    &crate::config::Selection::default()
                        .harness(
                            harness_override.map(|n| crate::agents::resolve_harness(n).unwrap()),
                        )
                        .model(model),
                    EmbeddedAdmission::None,
                )
                .err()
                .map(|err| err.to_string()),
            );
        }
    }
    assert_eq!(actual.len(), 10);
    for err in &actual {
        let text = err
            .as_deref()
            .expect("must refuse with claude base failure");
        assert!(text.contains(&detail), "expected `{detail}` in `{text}`");
    }
}

#[test]
fn agent_launch_precondition_surfaces_definition_error() {
    let root = tempfile::tempdir().unwrap();
    let mut config = MachineConfig::default();
    let path = PathBuf::from("/tmp/.agents/agents/broken.md");
    config
        .notices
        .failed_definitions
        .insert("broken".to_owned(), [path.clone()].into());
    config
        .notices
        .definition_errors
        .push(crate::config::definitions::DefinitionErr {
            path,
            message: "invalid frontmatter".to_owned(),
            cause: crate::config::definitions::DefinitionCause::Invalid,
        });
    let launch = effective_launch(&config, root.path());
    for spec in [Some(" broken "), Some("broken.worker")] {
        let error = launch
            .block_failed_reference(crate::config::effective::ProfileScope::Agents, spec)
            .unwrap_err();
        assert_eq!(
            error.to_string(),
            "/tmp/.agents/agents/broken.md: invalid frontmatter"
        );
    }
    assert!(
        launch
            .block_failed_reference(
                crate::config::effective::ProfileScope::Agents,
                Some("never-defined"),
            )
            .is_ok()
    );
}

fn resolve_launch(
    launch: &crate::config::effective::LaunchAgents,
    commands: &crate::config::CommandsConfig,
    spec: Option<&str>,
    harness: Option<&str>,
) -> std::result::Result<ResolvedLaunch, ResolveLaunchError> {
    super::resolve_launch(
        launch,
        crate::config::effective::ProfileScope::Agents,
        commands,
        spec,
        &crate::config::Selection::default()
            .harness(harness.map(|n| crate::agents::resolve_harness(n).unwrap())),
        EmbeddedAdmission::None,
    )
}

#[test]
fn profile_scope_selects_the_doorway_namespace_and_kind_shadowing() {
    let dir = tempfile::tempdir().expect("temp dir");
    let mut machine = MachineConfig::default();
    machine.agents.profiles.0.insert(
        "shared".to_owned(),
        configured_profile("claude", None, None, None, None),
    );
    machine.subagents.profiles.0.insert(
        "shared".to_owned(),
        configured_profile("codex", None, None, None, None),
    );
    machine.subagents.profiles.0.insert(
        "claude".to_owned(),
        configured_profile("codex", None, None, None, None),
    );
    let launch = effective_launch(&machine, dir.path());

    let agent = super::resolve_launch(
        &launch,
        crate::config::effective::ProfileScope::Agents,
        &machine.agents.commands,
        Some("shared"),
        &crate::config::Selection::default(),
        EmbeddedAdmission::None,
    )
    .expect("agent profile");
    assert_eq!(
        cohort_cells(&agent.layout)[0].profile.as_deref(),
        Some("shared")
    );
    assert_eq!(
        agent
            .layout
            .agent_cells()
            .next()
            .expect("agent cell")
            .kind
            .as_str(),
        "claude"
    );

    let subagent = super::resolve_launch(
        &launch,
        crate::config::effective::ProfileScope::Subagents,
        &machine.agents.commands,
        Some("shared"),
        &crate::config::Selection::default(),
        EmbeddedAdmission::None,
    )
    .expect("subagent profile");
    assert_eq!(
        subagent
            .layout
            .agent_cells()
            .next()
            .expect("subagent cell")
            .kind
            .as_str(),
        "codex"
    );

    let shadowed_kind = super::resolve_launch(
        &launch,
        crate::config::effective::ProfileScope::Subagents,
        &machine.agents.commands,
        Some("claude"),
        &crate::config::Selection::default(),
        EmbeddedAdmission::None,
    )
    .expect("subagent kind shadow");
    assert_eq!(
        shadowed_kind
            .layout
            .agent_cells()
            .next()
            .expect("shadowed cell")
            .kind
            .as_str(),
        "codex"
    );
}

#[test]
fn profile_scope_reports_profiles_configured_for_the_other_doorway() {
    let dir = tempfile::tempdir().expect("temp dir");
    let mut machine = MachineConfig::default();
    machine.agents.profiles.0.insert(
        "main-only".to_owned(),
        configured_profile("claude", None, None, None, None),
    );
    machine.subagents.profiles.0.insert(
        "child-only".to_owned(),
        configured_profile("codex", None, None, None, None),
    );
    let launch = effective_launch(&machine, dir.path());

    let err = super::resolve_launch(
        &launch,
        crate::config::effective::ProfileScope::Subagents,
        &machine.agents.commands,
        Some("main-only"),
        &crate::config::Selection::default(),
        EmbeddedAdmission::None,
    )
    .expect_err("agent profile must not launch as subagent");
    assert!(matches!(
        err,
        ResolveLaunchError::Layout(crate::harness::spec::LayoutErr::ProfileWrongDoorway {
            ref name,
            defined_in: "agents",
            expected_in: "subagents",
            ..
        }) if name == "main-only"
    ));
    assert_eq!(
        err.to_string(),
        "profile `main-only` is defined in `agents/`, but `rimz subagents` resolves `subagents/`; move or copy the definition to `subagents/`"
    );

    let err = super::resolve_launch(
        &launch,
        crate::config::effective::ProfileScope::Agents,
        &machine.agents.commands,
        Some("child-only"),
        &crate::config::Selection::default(),
        EmbeddedAdmission::None,
    )
    .expect_err("subagent profile must not launch as agent");
    assert!(matches!(
        err,
        ResolveLaunchError::Layout(crate::harness::spec::LayoutErr::ProfileWrongDoorway {
            ref name,
            defined_in: "subagents",
            expected_in: "agents",
            ..
        }) if name == "child-only"
    ));
    assert_eq!(
        err.to_string(),
        "profile `child-only` is defined in `subagents/`, but `rimz agents` resolves `agents/`; launch it with `rimz agents child-only --subagent-profile`, or move or copy the definition to `agents/`"
    );
    // An embedded row never launches by hand, so its refusal names no hand launch.
    let embedded = crate::harness::spec::LayoutErr::ProfileWrongDoorway {
        name: "land~helper".to_owned(),
        defined_in: "subagents",
        command: "`rimz agents`",
        expected_in: "agents",
        names_flag: true,
    };
    assert!(
        !embedded.to_string().contains("launch it with"),
        "{embedded}"
    );
}

#[test]
fn subagent_profile_flag_takes_exactly_one_subagent_profile() {
    let dir = tempfile::tempdir().expect("temp dir");
    let mut machine = MachineConfig::default();
    for name in ["main-only", "both"] {
        machine.agents.profiles.0.insert(
            name.to_owned(),
            configured_profile("claude", None, None, None, None),
        );
    }
    for name in ["scout", "both"] {
        machine.subagents.profiles.0.insert(
            name.to_owned(),
            configured_profile("codex", None, None, None, None),
        );
    }
    let mut kind_base = configured_profile("codex", None, None, None, None);
    kind_base.kind_base = true;
    machine
        .subagents
        .profiles
        .0
        .insert("codex".to_owned(), kind_base);
    machine.agents.teams = toml::from_str(
        "[forge]\nleader = 'reviewer'\nroles = [{ role = 'reviewer', profile = 'main-only' }]\n",
    )
    .expect("team table");
    machine
        .agents
        .commands
        .0
        .insert("lint".to_owned(), "cargo clippy".to_owned());
    let launch = effective_launch(&machine, dir.path());
    let check = |spec| {
        check_subagent_profile_spec(
            &launch,
            &machine.agents.commands,
            spec,
            EmbeddedAdmission::None,
        )
        .map_err(|err| err.to_string())
    };

    for spec in ["scout", " both ", "never-defined"] {
        assert_eq!(check(Some(spec)), Ok(()), "{spec}");
    }
    let takes = "--subagent-profile takes one profile name defined in subagents/";
    for (spec, refusal) in [
        (
            None,
            format!("{takes}; name one (`rimz subagents profiles` lists them)"),
        ),
        (
            Some("main-only"),
            format!(
                "{takes}, and `main-only` is defined only in agents/; drop --subagent-profile to launch it"
            ),
        ),
        (Some("forge"), format!("{takes}, and `forge` is a team")),
        (
            Some("forge.reviewer"),
            format!("{takes}, and `forge.reviewer` is a team role"),
        ),
        (
            Some("codex"),
            format!("{takes}, and `codex` is an agent kind"),
        ),
        (
            Some("lint"),
            format!("{takes}, and `lint` is an [agents.commands] entry"),
        ),
        (
            Some("codex-fast"),
            format!(
                "{takes}, and `codex-fast` is a built-in cell or a kind or profile variant, not a profile name"
            ),
        ),
        (
            Some("scout-fast"),
            format!(
                "{takes}, and `scout-fast` is a built-in cell or a kind or profile variant, not a profile name"
            ),
        ),
        (
            Some("term"),
            format!(
                "{takes}, and `term` is a built-in cell or a kind or profile variant, not a profile name"
            ),
        ),
        (
            Some("scout,scout"),
            format!("{takes}, and `scout,scout` is not a single profile name"),
        ),
    ] {
        assert_eq!(check(spec), Err(refusal), "{spec:?}");
    }
}

#[test]
fn subagent_doorway_keeps_team_roles_on_agent_profiles() {
    let dir = tempfile::tempdir().expect("temp dir");
    let mut machine = MachineConfig::default();
    machine.agents.profiles.0.insert(
        "claude-agent".to_owned(),
        configured_profile("claude", None, Some("opus"), None, None),
    );
    machine.agents.teams.0.insert(
        "forge".to_owned(),
        Team {
            keep_warm: None,
            roles: vec![RoleBinding {
                signals: Vec::new(),
                owns: Vec::new(),
                flip_compact: None,
                idle_compact: None,
                smart_compact: None,
                keep_warm: None,
                role: "reviewer".to_owned(),
                profile: "claude-agent".to_owned(),
                mode: None,
                model: None,
                effort: None,
                fast: None,
                budget: None,
                auto_compact: None,
            }],
            leader: Some("reviewer".to_owned()),
            layout: None,
            consensus: Vec::new(),
            append_system_prompt_files: Vec::new(),
            stages: Vec::new(),
        },
    );
    let launch = effective_launch(&machine, dir.path());

    let qualified = crate::harness::spec::qualify_spec_in_channel(
        "reviewer",
        "forge",
        "forge",
        &launch.teams,
        &launch.subagent_profiles,
        &machine.agents.commands,
    )
    .expect("bare lane role qualifies");
    assert_eq!(qualified, "forge.reviewer");

    for spec in ["forge", "forge.reviewer", qualified.as_ref()] {
        let resolved = super::resolve_launch(
            &launch,
            crate::config::effective::ProfileScope::Subagents,
            &machine.agents.commands,
            Some(spec),
            &crate::config::Selection::default(),
            EmbeddedAdmission::None,
        )
        .expect("team role resolves through the subagents doorway");
        let cell = resolved.layout.agent_cells().next().expect("agent cell");
        assert_eq!(cell.kind.as_str(), "claude");
        assert_eq!(cell.launch.profile.as_deref(), Some("claude-agent"));
        assert_eq!(cell.launch.role.as_deref(), Some("reviewer"));
    }

    machine.subagents.profiles.0.insert(
        "reviewer".to_owned(),
        configured_profile("codex", None, None, None, None),
    );
    let launch = effective_launch(&machine, dir.path());
    assert!(matches!(
        crate::harness::spec::qualify_spec_in_channel(
            "reviewer",
            "forge",
            "forge",
            &launch.teams,
            &launch.subagent_profiles,
            &machine.agents.commands,
        ),
        Err(crate::harness::spec::LayoutErr::AmbiguousInChannel { .. })
    ));
}

#[test]
fn profile_prompt_validation_requires_declared_files() {
    let dir = tempfile::tempdir().expect("temp dir");
    let present = dir.path().join("planner.md");
    std::fs::write(&present, "be terse").expect("write prompt");
    let mut machine = MachineConfig::default();
    machine.agents.profiles.0.insert(
        "planner".to_owned(),
        configured_profile("claude", None, None, None, Some(present)),
    );
    let launch = effective_launch(&machine, dir.path());
    let resolved = resolve_launch(&launch, &machine.agents.commands, Some("planner"), None)
        .expect("resolve profile");
    let validate = |layout: &LayoutSpec| {
        layout
            .agent_cells()
            .try_for_each(validate_agent_prompt_files)
    };
    validate(&resolved.layout).expect("present prompt files pass");

    machine.agents.profiles.0.insert(
        "planner".to_owned(),
        configured_profile(
            "claude",
            None,
            None,
            None,
            Some(dir.path().join("absent.md")),
        ),
    );
    let launch = effective_launch(&machine, dir.path());
    let resolved = resolve_launch(&launch, &machine.agents.commands, Some("planner"), None)
        .expect("resolve missing prompt profile");
    let err = validate(&resolved.layout).expect_err("missing prompt fails");
    assert!(err.to_string().contains("system-prompt-file"), "{err}");

    let invalid = dir.path().join("invalid.md");
    std::fs::write(&invalid, [0xff]).expect("write invalid prompt");
    machine.agents.profiles.0.insert(
        "planner".to_owned(),
        configured_profile("claude", None, None, None, Some(invalid)),
    );
    let launch = effective_launch(&machine, dir.path());
    let resolved = resolve_launch(&launch, &machine.agents.commands, Some("planner"), None)
        .expect("resolve invalid prompt profile");
    validate(&resolved.layout).expect("RimZ passes prompt paths without reading their contents");
}

#[test]
fn pane_compilation_checks_support_across_layout_before_prompt_files() {
    let dir = tempfile::tempdir().expect("temp dir");
    let runtime = RuntimePaths::under(
        crate::WorkspaceId::from_project_root(dir.path()),
        dir.path(),
    )
    .expect("runtime");
    let missing = PathBuf::from("missing-prompt.md");
    let mut missing_file = preset_cell("codex", &[], None, None);
    let Cell::Agent(cell) = &mut missing_file else {
        unreachable!()
    };
    cell.system_prompt_file = Some(missing.into());
    let mut unsupported = preset_cell("amp", &[], None, None);
    let Cell::Agent(cell) = &mut unsupported else {
        unreachable!()
    };
    cell.system_prompt_file = Some(PathBuf::from("unsupported.md").into());
    let layout = LayoutSpec {
        columns: vec![Column {
            rows: vec![missing_file, unsupported],
            stacked: false,
        }],
    };

    let err = compile_layout_panes(
        &layout,
        LayoutPaneParams {
            pick_session: false,
            runtime: &runtime,
            cwd: Path::new("/repo"),
            cleanup_worktree: false,
            in_place: false,
            resume_seeds: None,
            launch_identities: &[],
            agents: &[],
            reminder_section: None,
            leader_run: None,
        },
    )
    .expect_err("later unsupported prompt wins before file checks");

    assert!(matches!(
        err.downcast_ref::<LaunchFinalizeError>(),
        Some(LaunchFinalizeError::UnsupportedSystemPrompt { agent: "amp" })
    ));
}

#[test]
fn fresh_antigravity_tools_without_a_prompt_refuse_at_layout() {
    let root = tempfile::tempdir().unwrap();
    std::fs::create_dir(root.path().join("agents")).unwrap();
    std::fs::write(
        root.path().join("agents/readseat.md"),
        "---\ndescription: Reader.\nharness: amp\ntools: [Read]\n---\n",
    )
    .unwrap();
    for (name, mcps) in [
        ("limited", "mcps: []\n"),
        ("everything", "mcps: ['*']\n"),
        ("both", "tools: [Read]\nmcps: [rimz-lsp]\n"),
        ("granted", "capabilities: [read]\n"),
    ] {
        std::fs::write(
            root.path().join(format!("agents/{name}.md")),
            format!("---\ndescription: Seat.\nharness: amp\n{mcps}---\n"),
        )
        .unwrap();
    }
    let runtime = RuntimePaths::under(
        crate::WorkspaceId::from_project_root(root.path()),
        root.path(),
    )
    .unwrap();
    let switched = |profile: &str, strip_prompt: bool| {
        let base_dir = tempfile::tempdir().unwrap();
        std::fs::create_dir(base_dir.path().join("agents")).unwrap();
        std::fs::write(
            base_dir.path().join("agents/antigravity.md"),
            "---\ndescription: Antigravity base\ntools: [Read]\n---\nAgy.",
        )
        .unwrap();
        for entry in std::fs::read_dir(root.path().join("agents")).unwrap() {
            let entry = entry.unwrap();
            std::fs::copy(
                entry.path(),
                base_dir.path().join("agents").join(entry.file_name()),
            )
            .unwrap();
        }
        let loaded = crate::config::definitions::load(
            base_dir.path(),
            crate::config::definitions::SkillCheck::Skip,
            &Default::default(),
            &base_dir.path().join("config.toml"),
            &Default::default(),
            None,
        );
        assert!(loaded.errors.is_empty(), "{:?}", loaded.errors);
        let mut layout = crate::harness::spec::resolve_spec_with_selection(
            Some(profile),
            &loaded.agent_profiles,
            &loaded.agent_profiles,
            &Default::default(),
            &Default::default(),
            crate::config::Selection::default()
                .harness(Some(crate::agents::resolve_harness("antigravity").unwrap()))
                .model(Some("neon")),
        )
        .expect("cell renders with harness base");
        if strip_prompt {
            // Strip the prompt (and inherited base tools on mcps-only cases) to exercise
            // `compile_layout_panes`'s no-prompt agent-file guard directly.
            for cell in layout.agent_cells_mut() {
                cell.system_prompt_file = None;
                if matches!(profile, "limited" | "everything") {
                    cell.tools = None;
                }
            }
        }
        layout
    };
    let loaded_without_base = crate::config::definitions::load(
        root.path(),
        crate::config::definitions::SkillCheck::Skip,
        &Default::default(),
        &root.path().join("config.toml"),
        &Default::default(),
        None,
    );
    // Without a base the bodyless seat runs on the built-in one, whose body rides Antigravity's
    // agent file.
    let built_in_layout = crate::harness::spec::resolve_spec_with_selection(
        Some("readseat"),
        &loaded_without_base.agent_profiles,
        &loaded_without_base.agent_profiles,
        &Default::default(),
        &Default::default(),
        crate::config::Selection::default()
            .harness(Some(crate::agents::resolve_harness("antigravity").unwrap()))
            .model(Some("neon")),
    )
    .expect("a seat on the built-in antigravity base resolves");
    let built_in_cell = built_in_layout.agent_cells().next().unwrap();
    assert_eq!(
        built_in_cell
            .system_prompt_file
            .as_ref()
            .map(|source| source.origin()),
        Some(Path::new("built-in harness base antigravity"))
    );
    assert!(built_in_cell.tools.is_some());
    let identity = [AgentLaunchIdentity {
        launch_id: None,
        kind: AgentKind::new_unchecked("antigravity"),
        agent_id: AgentSessionId::from("launch_reader"),
        name: "reader".to_owned(),
        name_explicit: false,
        launch: crate::agents::LaunchParams::default(),
        run_id: None,
        prompt: None,
    }];
    let resumed = [CohortSeed::Resume(Box::new(crate::testkit::agent_state(
        "antigravity",
        "conversation",
        Timestamp::now(),
    )))];
    let compile = |layout: &LayoutSpec, seeds: Option<&[CohortSeed]>| {
        compile_layout_panes(
            layout,
            LayoutPaneParams {
                pick_session: false,
                runtime: &runtime,
                cwd: root.path(),
                cleanup_worktree: false,
                in_place: false,
                resume_seeds: seeds,
                launch_identities: if seeds.is_some() { &[] } else { &identity },
                agents: &[],
                reminder_section: None,
                leader_run: None,
            },
        )
        .map(|_| ())
        .map_err(|error| error.to_string())
    };

    let bodyless = switched("readseat", true);
    let cell = bodyless.agent_cells().next().unwrap();
    assert_eq!(cell.tools.as_deref(), Some(&["Read".to_owned()][..]));
    assert_eq!(
        compile(&bodyless, None),
        Err("antigravity applies a `tools` list only through the agent file its system prompt rides, and this launch has no system prompt; write the home harness base `agents/antigravity.md` or another prompt source, or remove `tools`".to_owned())
    );
    assert_eq!(compile(&bodyless, Some(&resumed)), Ok(()));

    let bare = LayoutSpec::single(Cell::agent(AgentKind::new_unchecked("antigravity")));
    assert_eq!(compile(&bare, None), Ok(()));

    let limited = switched("limited", true);
    assert_eq!(
        compile(&limited, None),
        Err("antigravity applies a `mcps` list only through the agent file its system prompt rides, and this launch has no system prompt; write the home harness base `agents/antigravity.md` or another prompt source, or remove `mcps`".to_owned())
    );
    assert_eq!(compile(&limited, Some(&resumed)), Ok(()));
    assert_eq!(compile(&switched("everything", true), None), Ok(()));
    assert!(
        compile(&switched("both", true), None)
            .unwrap_err()
            .ends_with("or remove `tools`")
    );
    assert!(
        compile(&switched("granted", true), None)
            .unwrap_err()
            .ends_with("or remove `capabilities`")
    );

    let based = switched("readseat", false);
    assert!(
        based
            .agent_cells()
            .next()
            .unwrap()
            .system_prompt_file
            .is_some()
    );
    assert_eq!(compile(&based, None), Ok(()));
    assert_eq!(compile(&switched("limited", false), None), Ok(()));
}

#[test]
fn definition_prompt_refusal_names_first_origin_in_compose_order() {
    use crate::config::PromptSource;
    use crate::harness::team_prompt::{Consensus, TeamPrompt};

    let text = |path: &str| PromptSource::Text {
        origin: PathBuf::from(path),
        text: "Prompt.".to_owned(),
    };
    let base = text("agents/claude.md");
    let craft = text("agents/reviewer.md");
    let team = text("teams/review.md");
    let file = PromptSource::File(PathBuf::from("prompt.md"));
    let mut actual = Vec::new();
    let mut expected = Vec::new();
    for kind in ["amp", "droid"] {
        for (source, append, files, origin) in [
            (
                Some(base.clone()),
                vec![craft.clone()],
                vec![team.clone()],
                "agents/claude.md",
            ),
            (
                Some(file.clone()),
                vec![file.clone(), craft.clone(), base.clone()],
                vec![team.clone()],
                "agents/reviewer.md",
            ),
            (
                Some(file.clone()),
                vec![file.clone()],
                vec![file.clone(), team.clone(), base.clone()],
                "teams/review.md",
            ),
            (None, vec![craft.clone()], vec![], "agents/reviewer.md"),
            (None, vec![], vec![team.clone()], "teams/review.md"),
        ] {
            let Cell::Agent(mut cell) = preset_cell(kind, &[], None, None) else {
                unreachable!()
            };
            cell.system_prompt_file = source;
            cell.append_system_prompt_files = append;
            cell.team_prompt = (!files.is_empty()).then_some(TeamPrompt {
                consensus: Consensus::BuiltIn,
                files,
            });
            actual.push(
                validate_finalized_cell(&cell, crate::agents::find_definition(kind))
                    .err()
                    .map(|error| error.to_string()),
            );
            expected.push(Some(format!("{kind} takes no system prompt, so the prompt from {origin} cannot be delivered; launch on a kind that takes a system prompt")));
        }
    }
    assert_eq!(actual, expected);
}

#[test]
fn cli_prompt_replaces_profile_path_and_requires_replacement_support() {
    let dir = tempfile::tempdir().expect("temp dir");
    let profile_prompt = dir.path().join("profile.md");
    let cli_prompt = dir.path().join("cli.md");
    for path in [&profile_prompt, &cli_prompt] {
        std::fs::write(path, path.display().to_string()).expect("write prompt");
    }
    let mut machine = MachineConfig::default();
    machine.agents.profiles.0.insert(
        "planner".to_owned(),
        configured_profile("claude", None, None, None, Some(profile_prompt)),
    );
    let launch = effective_launch(&machine, dir.path());
    let mut resolved =
        resolve_launch(&launch, &machine.agents.commands, Some("planner"), None).expect("resolve");
    finalize_launch_layout(
        &mut resolved.layout,
        LaunchFinalizeOptions {
            smart_compact: None,
            harness: None,
            permission_mode: None,
            isolation: None,
            preset: &crate::agents::LaunchPreset {
                system_prompt_file: Some(cli_prompt.clone()),
                ..Default::default()
            },
            passthrough: &[],
            budget: None,
            max_turns: None,
            machine_config: None,
        },
    )
    .expect("finalize");
    assert_eq!(
        resolved
            .layout
            .agent_cells()
            .next()
            .unwrap()
            .system_prompt_file,
        Some(cli_prompt.into())
    );

    machine
        .agents
        .profiles
        .0
        .get_mut("planner")
        .expect("profile")
        .agent = "droid".to_owned();
    let launch = effective_launch(&machine, dir.path());
    let mut resolved =
        resolve_launch(&launch, &machine.agents.commands, Some("planner"), None).expect("resolve");
    let err = finalize_launch_layout(
        &mut resolved.layout,
        LaunchFinalizeOptions {
            smart_compact: None,
            harness: None,
            permission_mode: None,
            isolation: None,
            preset: &crate::agents::LaunchPreset::default(),
            passthrough: &[],
            budget: None,
            max_turns: None,
            machine_config: None,
        },
    )
    .expect_err("droid cannot replace prompts");
    assert_eq!(
        err.to_string(),
        "droid does not support `--system-prompt-file`; remove it or pass provider-specific flags after `--`"
    );
}

#[test]
fn cli_fragments_replace_profile_list_and_require_a_base() {
    let dir = tempfile::tempdir().expect("temp dir");
    let base = dir.path().join("base.md");
    let profile_fragment = dir.path().join("profile.md");
    let cli_fragment = dir.path().join("cli.md");
    for path in [&base, &profile_fragment, &cli_fragment] {
        std::fs::write(path, path.display().to_string()).expect("write prompt");
    }
    let mut machine = MachineConfig::default();
    let mut profile = configured_profile("claude", None, None, None, Some(base));
    profile.append_system_prompt_files = vec![profile_fragment.into()];
    machine
        .agents
        .profiles
        .0
        .insert("planner".to_owned(), profile);
    let launch = effective_launch(&machine, dir.path());
    let mut resolved =
        resolve_launch(&launch, &machine.agents.commands, Some("planner"), None).expect("resolve");
    finalize(
        &mut resolved.layout,
        &crate::agents::LaunchPreset {
            append_system_prompt_files: vec![cli_fragment.clone()],
            ..Default::default()
        },
        &[],
    )
    .expect("finalize");
    assert_eq!(
        resolved
            .layout
            .agent_cells()
            .next()
            .expect("cell")
            .append_system_prompt_files,
        [cli_fragment.into()]
    );

    let mut layered = resolved.layout.clone();
    let Some(Cell::Agent(layered_cell)) = layered.columns[0].rows.first_mut() else {
        unreachable!("a single profile resolves to one agent cell")
    };
    let team_file = dir.path().join("pipeline.md");
    layered_cell.team_prompt = Some(crate::harness::team_prompt::TeamPrompt {
        consensus: crate::harness::team_prompt::Consensus::BuiltIn,
        files: vec![team_file.clone().into()],
    });
    let err =
        finalize(&mut layered.clone(), &Default::default(), &[]).expect_err("missing team file");
    assert!(
        err.to_string()
            .contains("team append-system-prompt-files entry"),
        "{err}"
    );
    std::fs::write(&team_file, "pipeline").expect("write team file");
    finalize(
        &mut layered,
        &crate::agents::LaunchPreset {
            append_system_prompt_files: vec![dir.path().join("profile.md")],
            ..Default::default()
        },
        &[],
    )
    .expect("finalize layered");
    assert!(
        layered
            .agent_cells()
            .next()
            .expect("cell")
            .team_prompt
            .is_some(),
        "CLI fragments replace the role's fragments and keep the team layer"
    );

    let mut cell = preset_cell("claude", &[], None, None);
    let Cell::Agent(cell) = &mut cell else {
        unreachable!()
    };
    cell.append_system_prompt_files = vec![dir.path().join("cli.md").into()];
    let err = finalize(
        &mut LayoutSpec::single(Cell::Agent(cell.clone())),
        &Default::default(),
        &[],
    )
    .expect_err("fragment without base");
    assert!(matches!(
        err,
        LaunchFinalizeError::MissingSystemPromptBase { .. }
    ));
}

#[test]
fn prompt_validation_reports_capability_before_base_and_files_before_pi_size() {
    let dir = tempfile::tempdir().expect("temp dir");
    let fragment = dir.path().join("fragment.md");
    std::fs::write(&fragment, "fragment").expect("write fragment");

    let mut unsupported = preset_cell("amp", &[], None, None);
    let Cell::Agent(cell) = &mut unsupported else {
        unreachable!()
    };
    cell.append_system_prompt_files = vec![fragment.into()];
    let err = finalize(
        &mut LayoutSpec::single(unsupported),
        &Default::default(),
        &[],
    )
    .expect_err("amp does not support prompt replacement");
    assert!(matches!(
        err,
        LaunchFinalizeError::UnsupportedSystemPrompt { agent: "amp" }
    ));

    let missing = dir.path().join("missing.md");
    let mut pi = preset_cell("pi", &[], None, None);
    let Cell::Agent(cell) = &mut pi else {
        unreachable!()
    };
    cell.system_prompt_file = Some(missing.clone().into());
    let err = finalize(&mut LayoutSpec::single(pi), &Default::default(), &[])
        .expect_err("missing pi prompt is a file error");
    assert!(matches!(&err, LaunchFinalizeError::PromptFile(_)));
    assert_eq!(
        err.to_string(),
        format!(
            "profile `pi-coder` system-prompt-file `{}` not found; create it or fix the launch config",
            missing.display()
        )
    );

    let mut pi = preset_cell("pi", &[], None, None);
    let Cell::Agent(cell) = &mut pi else {
        unreachable!()
    };
    let text = crate::config::PromptSource::Text {
        origin: missing,
        text: "voice".to_owned(),
    };
    cell.system_prompt_file = Some(text.clone());
    cell.append_system_prompt_files = vec![text.clone()];
    cell.team_prompt = Some(crate::harness::team_prompt::TeamPrompt {
        consensus: crate::harness::team_prompt::Consensus::BuiltIn,
        files: vec![text],
    });
    finalize(&mut LayoutSpec::single(pi), &Default::default(), &[])
        .expect("text origins are not required to exist");
}

#[test]
fn provider_override_replaces_provider_fields_and_carries_portable_fields() {
    let dir = tempfile::tempdir().expect("temp dir");
    let home = tempfile::tempdir().expect("home dir");
    std::fs::create_dir(home.path().join("agents")).unwrap();
    for kind in ["claude", "codex"] {
        std::fs::write(
            home.path().join(format!("agents/{kind}.md")),
            format!("---\ndescription: {kind} base\ntools: [Read]\n---\n{kind}."),
        )
        .unwrap();
    }
    std::fs::create_dir_all(dir.path().join(".rimz/agents")).unwrap();
    std::fs::write(
        dir.path().join(".rimz/agents/coder.md"),
        "---\ndescription: Coder\nharness: codex\nmode: auto\n\
         model: profile-model\neffort: high\n---\n",
    )
    .unwrap();
    crate::trust::grant_with_roots(dir.path(), home.path()).unwrap();
    let machine =
        MachineConfig::parse_text(&home.path().join("config.toml"), "", home.path()).unwrap();
    let launch =
        crate::config::effective::load_with_roots(&machine, dir.path(), home.path()).unwrap();
    let resolved = super::resolve_launch(
        &launch,
        crate::config::effective::ProfileScope::Agents,
        &machine.agents.commands,
        Some("coder"),
        &crate::config::Selection::default()
            .harness(Some(crate::agents::resolve_harness("claude").unwrap()))
            .model(Some("profile-model")),
        EmbeddedAdmission::None,
    )
    .expect("override");
    let cell = resolved.layout.agent_cells().next().expect("cell");
    assert_eq!(cell.kind, "claude");
    assert_eq!(cell.launch.profile.as_deref(), Some("~coder"));
    assert_eq!(cell.launch.model.as_deref(), Some("profile-model"));
    assert_eq!(cell.launch.effort.as_deref(), Some("high"));
    assert!(
        cell.args.windows(2).any(|w| w == ["--effort", "high"])
            && cell
                .args
                .windows(2)
                .any(|w| w == ["--permission-mode", "auto"]),
        "{:?}",
        cell.args
    );

    let mut resolved = super::resolve_launch(
        &launch,
        crate::config::effective::ProfileScope::Agents,
        &machine.agents.commands,
        Some("coder"),
        &crate::config::Selection::default()
            .harness(Some(crate::agents::resolve_harness("kimi").unwrap()))
            .model(Some("profile-model")),
        EmbeddedAdmission::None,
    )
    .expect("kimi skips effort at finalize");
    let warnings = finalize(&mut resolved.layout, &Default::default(), &[]).unwrap();
    assert_eq!(
        warnings
            .iter()
            .filter(|warning| matches!(warning, LaunchFinalizeWarning::SkippedField { .. }))
            .map(ToString::to_string)
            .collect::<Vec<_>>(),
        ["warning: `coder` effort high is unsupported on kimi; launching without it"]
    );
    let cell = resolved.layout.agent_cells().next().unwrap();
    assert_eq!(cell.launch.effort, None);
    assert_eq!(cell.launch.record.as_deref().unwrap().effort, None);
}

#[test]
fn resolved_launch_finalizes_profile_cli_and_passthrough_precedence() {
    let dir = tempfile::tempdir().expect("temp dir");
    let mut machine = MachineConfig::default();
    machine.agents.profiles.0.insert(
        "planner".to_owned(),
        configured_profile("codex", None, Some("profile"), Some("high"), None),
    );
    let launch = effective_launch(&machine, dir.path());
    let preset = crate::agents::LaunchPreset {
        model: Some("override".to_owned()),
        effort: Some("xhigh".to_owned()),
        ..Default::default()
    };
    let passthrough = vec![
        "--model".to_owned(),
        "raw-cli".to_owned(),
        "-c".to_owned(),
        "model_reasoning_effort=medium".to_owned(),
    ];

    let mut resolved = resolve_launch(&launch, &machine.agents.commands, Some("planner"), None)
        .expect("resolve launch");
    finalize_launch_layout(
        &mut resolved.layout,
        LaunchFinalizeOptions {
            smart_compact: None,
            harness: None,
            permission_mode: Some(PermissionModeChoice::Explicit(PermissionMode::Yolo)),
            isolation: None,
            preset: &preset,
            passthrough: &passthrough,
            budget: Some("2/day".parse().expect("budget")),
            max_turns: None,
            machine_config: None,
        },
    )
    .expect("finalize launch");
    let [
        Cell::Agent(AgentCell {
            args,
            launch:
                LaunchParams {
                    mode,
                    model,
                    effort,
                    budget,
                    ..
                },
            ..
        }),
    ] = resolved.layout.columns[0].rows.as_slice()
    else {
        panic!("one agent")
    };
    assert_eq!(*mode, Some(PermissionMode::Yolo));
    assert_eq!(model.as_deref(), Some("override"));
    assert_eq!(effort.as_deref(), Some("xhigh"));
    assert_eq!(budget.as_deref(), Some("$2.00/day"));
    assert_eq!(
        args,
        &[
            "--dangerously-bypass-approvals-and-sandbox",
            "--model",
            "override",
            "-c",
            "model_reasoning_effort=xhigh",
        ]
    );
}

#[test]
fn fresh_permission_modes_default_and_map_at_finalization() {
    use PermissionMode::{Ask, Auto, Yolo};
    for (spec, choice, expected) in [
        ("claude", None, Some(Auto)),
        ("codex", None, Some(Auto)),
        ("opencode", None, Some(Auto)),
        ("pi", None, Some(Yolo)),
        ("qwen", None, None),
        (
            "opencode",
            Some(PermissionModeChoice::Explicit(Ask)),
            Some(Auto),
        ),
        ("pi", Some(PermissionModeChoice::Explicit(Ask)), Some(Yolo)),
        ("claude-plan", None, Some(PermissionMode::Plan)),
    ] {
        let mut layout = crate::harness::spec::parse_layout_spec(
            spec,
            &crate::config::ProfilesConfig::default(),
            &crate::config::CommandsConfig::default(),
        )
        .unwrap();
        finalize_launch_layout(
            &mut layout,
            LaunchFinalizeOptions {
                smart_compact: None,
                harness: None,
                permission_mode: choice,
                isolation: None,
                preset: &crate::agents::LaunchPreset::default(),
                passthrough: &[],
                budget: None,
                max_turns: None,
                machine_config: None,
            },
        )
        .unwrap();
        let cell = layout.agent_cells().next().unwrap();
        assert_eq!(cell.launch.mode, expected, "{spec} {choice:?}");
        let launch = crate::agents::spec_by_kind(&cell.kind).unwrap().launch;
        assert_eq!(
            cell.args,
            expected
                .map(|mode| launch.permission_args(mode))
                .unwrap_or_default()
        );
    }
}

#[test]
fn raw_permission_flags_in_passthrough_keep_the_mode_unknown() {
    for (kind, raw) in [
        ("codex", "-c approvals_reviewer=user"),
        ("claude", "--permission-mode plan"),
        ("opencode", "--auto"),
    ] {
        for mode in [None, Some(PermissionMode::Auto)] {
            let mut machine = MachineConfig::default();
            machine.agents.profiles.0.insert(
                "worker".into(),
                configured_profile(kind, mode, None, None, None),
            );
            let dir = tempfile::tempdir().unwrap();
            let launch = effective_launch(&machine, dir.path());
            let mut resolved =
                resolve_launch(&launch, &machine.agents.commands, Some("worker"), None).unwrap();
            let raw = shlex::split(raw).unwrap();
            finalize_launch_layout(
                &mut resolved.layout,
                LaunchFinalizeOptions {
                    smart_compact: None,
                    harness: None,
                    permission_mode: Some(PermissionModeChoice::Default(PermissionMode::Auto)),
                    isolation: None,
                    preset: &crate::agents::LaunchPreset::default(),
                    passthrough: &raw,
                    budget: None,
                    max_turns: None,
                    machine_config: None,
                },
            )
            .unwrap();
            let cell = resolved.layout.agent_cells().next().unwrap();
            assert_eq!(cell.launch.mode, None, "{kind} {mode:?}");
            let mut expected = mode
                .map(|mode| {
                    crate::agents::spec_by_kind(kind)
                        .unwrap()
                        .launch
                        .permission_args(mode)
                })
                .unwrap_or_default();
            expected.extend(raw);
            assert_eq!(cell.args, expected, "{kind} {mode:?}");
        }
    }
}

#[test]
fn resolved_launch_retains_profile_mode_and_wires_turn_limits() {
    let dir = tempfile::tempdir().expect("temp dir");
    let mut machine = MachineConfig::default();
    machine.agents.profiles.0.insert(
        "asked".to_owned(),
        configured_profile("codex", Some(PermissionMode::Ask), None, None, None),
    );
    let launch = effective_launch(&machine, dir.path());
    let preset = crate::agents::LaunchPreset::default();
    let mut resolved = resolve_launch(&launch, &machine.agents.commands, Some("asked,codex"), None)
        .expect("resolve launch");
    finalize_launch_layout(
        &mut resolved.layout,
        LaunchFinalizeOptions {
            smart_compact: None,
            harness: None,
            permission_mode: Some(PermissionModeChoice::Default(PermissionMode::Yolo)),
            isolation: Some(crate::config::Isolation::Scoped),
            preset: &preset,
            passthrough: &[],
            budget: None,
            max_turns: None,
            machine_config: None,
        },
    )
    .expect("finalize launch");
    let launches = resolved
        .layout
        .agent_cells()
        .map(|cell| (cell.launch.mode, cell.launch.isolation))
        .collect::<Vec<_>>();
    let sandbox = Some(crate::config::Isolation::Scoped);
    assert_eq!(
        launches,
        [
            (Some(PermissionMode::Ask), sandbox),
            (Some(PermissionMode::Yolo), sandbox)
        ]
    );

    let mut resolved = resolve_launch(&launch, &machine.agents.commands, Some("claude"), None)
        .expect("resolve supervised launch");
    finalize_launch_layout(
        &mut resolved.layout,
        LaunchFinalizeOptions {
            smart_compact: None,
            harness: None,
            permission_mode: Some(PermissionModeChoice::Default(PermissionMode::Auto)),
            isolation: None,
            preset: &preset,
            passthrough: &[],
            budget: None,
            max_turns: Some(3),
            machine_config: None,
        },
    )
    .expect("finalize supervised launch");
    let [
        Cell::Agent(AgentCell {
            args,
            launch: LaunchParams { model, .. },
            ..
        }),
    ] = resolved.layout.columns[0].rows.as_slice()
    else {
        panic!("one agent")
    };
    assert_eq!(args, &["--permission-mode", "auto", "--max-turns", "3"]);
    assert_eq!(model, &None);

    for kind in ["codex", "grok"] {
        let mut resolved = resolve_launch(&launch, &machine.agents.commands, Some(kind), None)
            .unwrap_or_else(|err| panic!("resolve {kind} launch: {err}"));
        let err = finalize_launch_layout(
            &mut resolved.layout,
            LaunchFinalizeOptions {
                smart_compact: None,
                harness: None,
                permission_mode: Some(PermissionModeChoice::Default(PermissionMode::Auto)),
                isolation: None,
                preset: &preset,
                passthrough: &[],
                budget: None,
                max_turns: Some(3),
                machine_config: None,
            },
        )
        .expect_err(&format!("{kind} should reject max turns"));
        assert_eq!(
            err.to_string(),
            format!("{kind} does not support --max-turns")
        );
    }
}

#[test]
fn explicit_permission_mode_replaces_profile_and_virtual_modes() {
    for kind in ["claude", "grok", "qwen"] {
        for (declared, chosen) in [
            (PermissionMode::Ask, PermissionMode::Ask),
            (PermissionMode::Yolo, PermissionMode::Yolo),
            (PermissionMode::Ask, PermissionMode::Yolo),
            (PermissionMode::Yolo, PermissionMode::Ask),
        ] {
            let dir = tempfile::tempdir().expect("temp dir");
            let mut machine = MachineConfig::default();
            machine.agents.profiles.0.insert(
                "profile".to_owned(),
                configured_profile(kind, Some(declared), None, None, None),
            );
            let launch = effective_launch(&machine, dir.path());
            let mut resolved =
                resolve_launch(&launch, &machine.agents.commands, Some("profile"), None)
                    .expect("resolve profile");
            let before = resolved
                .layout
                .agent_cells()
                .next()
                .expect("cell")
                .args
                .clone();
            finalize_launch_layout(
                &mut resolved.layout,
                LaunchFinalizeOptions {
                    smart_compact: None,
                    harness: None,
                    permission_mode: Some(PermissionModeChoice::Explicit(chosen)),
                    isolation: None,
                    preset: &crate::agents::LaunchPreset::default(),
                    passthrough: &[],
                    budget: None,
                    max_turns: None,
                    machine_config: None,
                },
            )
            .expect("finalize profile");
            let cell = resolved.layout.agent_cells().next().expect("cell");
            assert_eq!(cell.launch.mode, Some(chosen));
            assert_eq!(
                cell.args,
                crate::agents::find_definition(kind)
                    .expect("adapter")
                    .spec()
                    .launch
                    .permission_args(chosen)
            );
            if declared == chosen {
                assert_eq!(cell.args, before);
            }
        }
    }

    let dir = tempfile::tempdir().expect("temp dir");
    let machine = MachineConfig::default();
    let launch = effective_launch(&machine, dir.path());
    let mut resolved = resolve_launch(&launch, &machine.agents.commands, Some("claude-yolo"), None)
        .expect("resolve virtual cell");
    let cell = resolved.layout.agent_cells_mut().next().expect("cell");
    // Repeated and mixed rendered vectors must all be removed, not just the stamped mode.
    cell.args.extend(
        [
            "--dangerously-skip-permissions",
            "--permission-mode",
            "plan",
            "--verbose",
        ]
        .map(str::to_owned),
    );
    finalize_launch_layout(
        &mut resolved.layout,
        LaunchFinalizeOptions {
            smart_compact: None,
            harness: None,
            permission_mode: Some(PermissionModeChoice::Explicit(PermissionMode::Ask)),
            isolation: None,
            preset: &crate::agents::LaunchPreset::default(),
            passthrough: &[],
            budget: None,
            max_turns: None,
            machine_config: None,
        },
    )
    .expect("finalize virtual cell");
    let cell = resolved.layout.agent_cells().next().expect("cell");
    assert_eq!(cell.launch.mode, Some(PermissionMode::Ask));
    assert_eq!(cell.args, ["--verbose", "--permission-mode", "default"]);
}

#[test]
fn launch_options_apply_without_overwriting_spec_identity() {
    let auto_args = crate::agents::find_definition("codex")
        .expect("codex")
        .spec()
        .launch
        .permission_args(PermissionMode::Auto);
    let cell = |args, mode| {
        Cell::Agent(AgentCell {
            notices: Vec::new(),
            empty_dir: None,
            timeout: None,
            resume_model_override: false,
            isolation_default: None,
            kind: AgentKind::new_unchecked("codex"),
            auto_compact: None,
            tuning: Default::default(),
            args,
            system_prompt_file: None,
            append_system_prompt_files: Vec::new(),
            team_prompt: None,
            leads_team: false,
            skills: None,
            seat_consensus_skill: false,
            mcps: None,
            no_skill_tool: false,
            rimz_capabilities: None,
            allowed_tools: None,
            tools: None,
            discarded_legacy_agent: None,
            degraded_to_bare: false,
            launch: LaunchParams {
                profile: Some("codex-coder".to_owned()),
                mode,
                role: Some("coder".to_owned()),
                model: Some("profile-model".to_owned()),
                effort: Some("medium".to_owned()),
                ..Default::default()
            },
        })
    };
    let mut layout = LayoutSpec::single(cell(vec!["--model".into(), "profile-model".into()], None));
    layout.columns[0]
        .rows
        .push(cell(auto_args.clone(), Some(PermissionMode::Auto)));
    finalize_launch_layout(
        &mut layout,
        LaunchFinalizeOptions {
            smart_compact: None,
            harness: None,
            permission_mode: Some(PermissionModeChoice::Default(PermissionMode::Yolo)),
            isolation: None,
            preset: &crate::agents::LaunchPreset {
                model: Some("override-model".to_owned()),
                effort: Some("xhigh".to_owned()),
                ..Default::default()
            },
            passthrough: &["--debug".to_owned()],
            budget: None,
            max_turns: None,
            machine_config: None,
        },
    )
    .expect("finalize launch");
    let [
        Cell::Agent(AgentCell {
            args: unset_args,
            launch:
                LaunchParams {
                    mode: unset_mode,
                    model: unset_model,
                    effort: unset_effort,
                    ..
                },
            ..
        }),
        Cell::Agent(AgentCell {
            args: preset_args,
            launch:
                LaunchParams {
                    mode: preset_mode,
                    model: preset_model,
                    effort: preset_effort,
                    ..
                },
            ..
        }),
    ] = layout.columns[0].rows.as_slice()
    else {
        panic!("two agents")
    };
    assert_eq!(
        (*unset_mode, *preset_mode),
        (Some(PermissionMode::Yolo), Some(PermissionMode::Auto))
    );
    assert!(unset_args.contains(&"--dangerously-bypass-approvals-and-sandbox".to_owned()));
    assert!(preset_args.starts_with(&auto_args));
    for args in [unset_args, preset_args] {
        assert!(
            args.windows(2)
                .any(|pair| pair == ["--model", "override-model"])
        );
        assert!(
            args.iter().any(|arg| arg.contains("xhigh")) && args.contains(&"--debug".to_owned())
        );
    }
    assert_eq!(
        (unset_model.as_deref(), unset_effort.as_deref()),
        (Some("override-model"), Some("xhigh"))
    );
    assert_eq!(
        (preset_model.as_deref(), preset_effort.as_deref()),
        (Some("override-model"), Some("xhigh"))
    );
}

#[test]
fn codex_launch_leaves_native_default_unset_and_preserves_explicit_model() {
    let explicit = Cell::Agent(AgentCell {
        notices: Vec::new(),
        empty_dir: None,
        timeout: None,
        resume_model_override: false,
        isolation_default: None,
        kind: AgentKind::new_unchecked("codex"),
        auto_compact: None,
        tuning: Default::default(),
        args: vec!["--model".to_owned(), "gpt-6-astra".to_owned()],
        system_prompt_file: None,
        append_system_prompt_files: Vec::new(),
        team_prompt: None,
        leads_team: false,
        skills: None,
        seat_consensus_skill: false,
        mcps: None,
        no_skill_tool: false,
        rimz_capabilities: None,
        allowed_tools: None,
        tools: None,
        discarded_legacy_agent: None,
        degraded_to_bare: false,
        launch: LaunchParams {
            model: Some("gpt-6-astra".to_owned()),
            ..Default::default()
        },
    });
    let mut layout = LayoutSpec::single(Cell::agent(AgentKind::new_unchecked("codex")));
    layout.columns[0]
        .rows
        .extend([explicit, Cell::agent(AgentKind::new_unchecked("claude"))]);
    finalize(&mut layout, &Default::default(), &[]).expect("finalize launch");
    let recorded_bare = |kind| {
        let mut cell = Cell::agent(AgentKind::new_unchecked(kind));
        if let Cell::Agent(cell) = &mut cell {
            cell.launch.record = Some(Box::default());
            cell.launch.mode = Some(PermissionMode::Auto);
            cell.args = with_auto_args(kind, &[]);
        }
        cell
    };
    assert_eq!(layout.columns[0].rows[0], recorded_bare("codex"));
    assert!(matches!(&layout.columns[0].rows[1],
        Cell::Agent(AgentCell { args, launch: LaunchParams { model: Some(model), .. }, .. })
            if model == "gpt-6-astra"
                && args == &with_auto_args("codex", &["--model", "gpt-6-astra"])));
    assert_eq!(layout.columns[0].rows[2], recorded_bare("claude"));
}

#[test]
fn args_only_model_becomes_identity_and_suppresses_default() {
    let mut layout = LayoutSpec::single(preset_cell(
        "codex",
        &["--debug", "--model", "gpt-5.6-sol"],
        None,
        None,
    ));
    assert!(
        finalize(&mut layout, &Default::default(), &[])
            .expect("finalize launch")
            .is_empty()
    );
    assert!(matches!(&layout.columns[0].rows[0],
        Cell::Agent(AgentCell { args, launch: LaunchParams { model: Some(model), .. }, .. })
            if model == "gpt-5.6-sol"
                && args == &with_auto_args("codex", &["--debug", "--model", "gpt-5.6-sol"])));
}

#[test]
fn declared_model_replaces_different_args_and_dedupes_equal_args_silently() {
    let mut different = LayoutSpec::single(preset_cell(
        "codex",
        &[
            "--model",
            "gpt-5.6-max",
            "--model=gpt-5.6-sol",
            "-m",
            "gpt-5.6-mini",
        ],
        Some("gpt-5.6-max"),
        None,
    ));
    assert_eq!(
        finalize(&mut different, &Default::default(), &[])
            .expect("finalize launch")
            .into_iter()
            .map(|warning| warning.to_string())
            .collect::<Vec<_>>(),
        [
            "warning: profile `codex-coder` args set --model=gpt-5.6-sol; declared model gpt-5.6-max wins",
            "warning: profile `codex-coder` args set -m gpt-5.6-mini; declared model gpt-5.6-max wins",
        ]
    );
    assert!(matches!(&different.columns[0].rows[0],
        Cell::Agent(AgentCell { args, .. })
            if args == &with_auto_args("codex", &["--model", "gpt-5.6-max"])));

    let mut equal = LayoutSpec::single(preset_cell(
        "codex",
        &["--model", "gpt-5.6-max", "-m", "gpt-5.6-max"],
        Some("gpt-5.6-max"),
        None,
    ));
    assert!(
        finalize(&mut equal, &Default::default(), &[])
            .expect("finalize launch")
            .is_empty()
    );
    assert!(matches!(&equal.columns[0].rows[0],
        Cell::Agent(AgentCell { args, .. })
            if args == &with_auto_args("codex", &["--model", "gpt-5.6-max"])));
}

#[test]
fn declared_prompt_removes_raw_replacement_args_before_process_compilation() {
    let dir = tempfile::tempdir().expect("temp dir");
    let typed = dir.path().join("typed.md");
    std::fs::write(&typed, "typed").expect("typed prompt");
    let mut cell = preset_cell(
        "claude",
        &["--system-prompt-file", "/raw.md", "--debug"],
        None,
        None,
    );
    let Cell::Agent(agent_cell) = &mut cell else {
        unreachable!("preset_cell always returns an agent");
    };
    agent_cell.system_prompt_file = Some(typed.into());
    let mut layout = LayoutSpec::single(cell);

    assert_eq!(
        finalize(&mut layout, &Default::default(), &[])
            .expect("finalize launch")
            .into_iter()
            .map(|warning| warning.to_string())
            .collect::<Vec<_>>(),
        [
            "warning: profile `claude-coder` args set --system-prompt-file /raw.md; declared system prompt wins"
        ]
    );
    assert!(matches!(&layout.columns[0].rows[0],
        Cell::Agent(AgentCell { args, .. }) if args == &with_auto_args("claude", &["--debug"])));

    let mut cell = preset_cell(
        "minimax",
        &["--append-system-prompt-file", "raw.md"],
        None,
        None,
    );
    let Cell::Agent(agent_cell) = &mut cell else {
        unreachable!("preset_cell always returns an agent");
    };
    agent_cell.system_prompt_file = Some(dir.path().join("typed.md").into());
    let mut layout = LayoutSpec::single(cell);
    assert_eq!(
        finalize(&mut layout, &Default::default(), &[])
            .expect("finalize launch")
            .into_iter()
            .map(|warning| warning.to_string())
            .collect::<Vec<_>>(),
        [
            "warning: profile `minimax-coder` args set --append-system-prompt-file raw.md; declared system prompt wins"
        ]
    );
}

#[test]
fn args_only_model_uses_last_short_or_joined_occurrence() {
    let mut layout = LayoutSpec::single(preset_cell(
        "codex",
        &["--model=first", "--debug", "-m", "second"],
        None,
        None,
    ));
    assert_eq!(
        finalize(&mut layout, &Default::default(), &[])
            .expect("finalize launch")
            .len(),
        1
    );
    assert!(matches!(&layout.columns[0].rows[0],
        Cell::Agent(AgentCell { args, launch: LaunchParams { model: Some(model), .. }, .. })
            if model == "second"
                && args == &with_auto_args("codex", &["--debug", "-m", "second"])));
}

#[test]
fn launch_model_override_wins_over_profile_and_args_models_silently() {
    let mut layout = LayoutSpec::single(preset_cell(
        "codex",
        &["--model", "profile", "--model", "raw"],
        Some("profile"),
        None,
    ));
    let warnings = finalize(
        &mut layout,
        &crate::agents::LaunchPreset {
            model: Some("override".into()),
            ..Default::default()
        },
        &[],
    )
    .expect("finalize launch");
    assert!(warnings.is_empty());
    assert!(matches!(&layout.columns[0].rows[0],
        Cell::Agent(AgentCell { args, launch: LaunchParams { model: Some(model), .. }, .. })
            if model == "override"
                && args == &with_auto_args("codex", &["--model", "override"])));

    let mut args_only = LayoutSpec::single(preset_cell(
        "codex",
        &["--model", "profile-args"],
        None,
        None,
    ));
    let warnings = finalize(
        &mut args_only,
        &crate::agents::LaunchPreset {
            model: Some("override".into()),
            ..Default::default()
        },
        &[],
    )
    .expect("finalize launch");
    assert!(warnings.is_empty());
    assert!(matches!(&args_only.columns[0].rows[0],
        Cell::Agent(AgentCell { args, launch: LaunchParams { model: Some(model), .. }, .. })
            if model == "override"
                && args == &with_auto_args("codex", &["--model", "override"])));
}

#[test]
fn config_key_effort_reconciles_without_touching_unrelated_or_undeclared_flags() {
    let mut codex = LayoutSpec::single(preset_cell(
        "codex",
        &[
            "-c",
            "model_reasoning_effort=high",
            "-c",
            "web_search=cached",
            "--config=model_reasoning_effort=low",
        ],
        None,
        Some("high"),
    ));
    assert_eq!(
        finalize(&mut codex, &Default::default(), &[])
            .expect("finalize launch")
            .len(),
        1
    );
    assert!(matches!(&codex.columns[0].rows[0],
    Cell::Agent(AgentCell { args, launch: LaunchParams { model: None, .. }, .. })
        if args == &with_auto_args("codex", &[
            "-c",
            "web_search=cached",
            "-c",
            "model_reasoning_effort=high",
        ])));

    let mut claude = LayoutSpec::single(preset_cell("claude", &["--effort", "high"], None, None));
    assert!(
        finalize(&mut claude, &Default::default(), &[])
            .expect("finalize launch")
            .is_empty()
    );
    assert!(matches!(&claude.columns[0].rows[0],
        Cell::Agent(AgentCell { args, launch: LaunchParams { effort: None, .. }, .. })
            if args == &with_auto_args("claude", &["--effort", "high"])));
}

#[test]
fn auto_compact_reconciles_declared_fields_without_touching_other_args() {
    for (kind, raw, written, expected) in [
        (
            "claude",
            "--autocompact=100000 --debug",
            "--autocompact=100000",
            vec!["--debug", "--autocompact", "200000"],
        ),
        (
            "codex",
            "--config=model_auto_compact_token_limit=100000 -c web_search=cached",
            "--config=model_auto_compact_token_limit=100000",
            vec![
                "-c",
                "web_search=cached",
                "-c",
                "model_auto_compact_token_limit=200000",
            ],
        ),
    ] {
        let mut machine = crate::config::MachineConfig::default();
        machine.agents.profiles.0.insert(
            "compact".to_owned(),
            crate::config::Profile {
                agent: kind.to_owned(),
                auto_compact: Some("200k".parse().expect("auto compact window")),
                ..configured_profile(kind, None, None, None, None)
            },
        );
        let mut cell = crate::harness::spec::profile_cell("compact", &machine.agents.profiles)
            .expect("profile cell");
        cell.args.extend(shlex::split(raw).unwrap());
        let mut layout = LayoutSpec::single(Cell::Agent(cell));
        let warnings = finalize(&mut layout, &Default::default(), &[]).expect("finalize");
        assert_eq!(
            warnings.iter().map(ToString::to_string).collect::<Vec<_>>(),
            [format!(
                "warning: profile `compact` args set {written}; declared auto-compact 200000 wins"
            )]
        );
        let finalized = with_auto_args(kind, &expected);
        assert!(
            matches!(&layout.columns[0].rows[0], Cell::Agent(AgentCell { args, .. })
                if args == &finalized)
        );

        let mut undeclared = LayoutSpec::single(preset_cell(kind, &expected, None, None));
        assert!(
            finalize(&mut undeclared, &Default::default(), &[])
                .expect("undeclared args")
                .is_empty()
        );
        assert!(
            matches!(&undeclared.columns[0].rows[0], Cell::Agent(AgentCell { args, .. })
                if args == &finalized)
        );
    }
}

#[test]
fn finalized_launch_records_only_the_configured_enforced_auto_compact_count() {
    let cases = [
        ("claude", Some("372k"), "", "", Some(372_000), 0),
        ("codex", Some("1M"), "", "", Some(1_000_000), 0),
        ("antigravity", Some("372k"), "", "", Some(372_000), 0),
        ("copilot", Some("200k"), "", "", None, 1),
        ("pi", Some("200k"), "", "", Some(200_000), 0),
        ("amp", Some("200k"), "", "", None, 1),
        ("hermes", Some("200k"), "", "", None, 1),
        ("claude", Some("off"), "", "", None, 0),
        ("claude", None, "--autocompact 100000", "", None, 0),
        (
            "claude",
            Some("200k"),
            "--autocompact 100000",
            "--autocompact 300000",
            Some(200_000),
            2,
        ),
        (
            "codex",
            Some("200k"),
            "-c model_auto_compact_token_limit=100000",
            "-c model_auto_compact_token_limit=300000",
            Some(200_000),
            2,
        ),
    ];
    let actual = cases.map(|(kind, configured, raw, passthrough, _, _)| {
        let configured = if configured == Some("off") {
            let harness: crate::config::HarnessConfig =
                toml::from_str("auto_compact = 'off'").unwrap();
            harness
                .auto_compact_default()
                .and_then(|default| default.resolve_for_kind(kind))
                .map(|tokens| tokens.to_string())
        } else {
            configured.map(str::to_owned)
        };
        let profiles = crate::config::ProfilesConfig::from(std::collections::BTreeMap::from([(
            "compact".into(),
            Profile {
                auto_compact: configured,
                ..configured_profile(kind, None, None, None, None)
            },
        )]));
        let mut cell = crate::harness::spec::profile_cell("compact", &profiles).unwrap();
        if !raw.is_empty() {
            cell.args.extend(shlex::split(raw).unwrap());
        }
        let mut layout = LayoutSpec::single(Cell::Agent(cell));
        let warnings = finalize(
            &mut layout,
            &Default::default(),
            &shlex::split(passthrough).unwrap(),
        )
        .unwrap();
        let cell = layout.agent_cells().next().unwrap();
        if matches!(kind, "antigravity" | "pi") {
            assert!(
                cell.args.is_empty(),
                "a RimZ-enforced kind renders no argv for auto-compact: {:?}",
                cell.args
            );
        }
        (
            serde_json::to_value(cell.launch.record.as_ref().unwrap()).unwrap()["auto_compact"]
                .as_u64(),
            warnings.len(),
        )
    });
    assert_eq!(
        actual,
        cases.map(|(_, _, _, _, expected, warnings)| (expected, warnings))
    );
}

#[test]
fn supervised_turn_limit_renders_supported_adapter_and_fails_fast() {
    let preset = crate::agents::LaunchPreset::default();
    let mut layout = LayoutSpec::single(Cell::agent(AgentKind::new_unchecked("claude")));
    finalize_launch_layout(
        &mut layout,
        LaunchFinalizeOptions {
            smart_compact: None,
            harness: None,
            permission_mode: None,
            isolation: None,
            preset: &preset,
            passthrough: &[],
            budget: None,
            max_turns: Some(3),
            machine_config: None,
        },
    )
    .expect("claude supports max turns");
    assert!(matches!(&layout.columns[0].rows[0],
        Cell::Agent(AgentCell { args, .. })
            if args == &["--permission-mode", "auto", "--max-turns", "3"]));

    let mut layout = LayoutSpec::single(preset_cell(
        "codex",
        &["--model", "first", "--model", "second"],
        None,
        None,
    ));
    layout.columns[0].rows.push(preset_cell(
        "codex",
        &["--model", "third", "--model", "fourth"],
        None,
        None,
    ));
    let err = finalize_launch_layout(
        &mut layout,
        LaunchFinalizeOptions {
            smart_compact: None,
            harness: None,
            permission_mode: None,
            isolation: None,
            preset: &preset,
            passthrough: &[],
            budget: None,
            max_turns: Some(3),
            machine_config: None,
        },
    )
    .expect_err("codex rejects max turns");
    assert_eq!(err.to_string(), "codex does not support --max-turns");
    assert_eq!(
        err.warnings()
            .iter()
            .map(ToString::to_string)
            .collect::<Vec<_>>(),
        [
            "warning: profile `codex-coder` args set --model first; later model second wins",
            "warning: profile `codex-coder` args set --model third; later model fourth wins",
        ]
    );
}

#[test]
fn finalization_handles_mixed_cells_without_leaking_state() {
    let command = Cell::Command {
        argv: vec!["printf".to_owned(), "untouched".to_owned()],
    };
    let mut layout = LayoutSpec {
        columns: vec![Column {
            rows: vec![
                preset_cell(
                    "codex",
                    &["--model", "profile", "--model", "raw"],
                    Some("profile"),
                    None,
                ),
                Cell::agent(AgentKind::new_unchecked("codex")),
                Cell::agent(AgentKind::new_unchecked("claude")),
                command.clone(),
            ],
            stacked: false,
        }],
    };
    finalize_launch_layout(
        &mut layout,
        LaunchFinalizeOptions {
            smart_compact: None,
            harness: None,
            permission_mode: Some(PermissionModeChoice::Explicit(PermissionMode::Yolo)),
            isolation: None,
            preset: &Default::default(),
            passthrough: &["--debug".to_owned()],
            budget: Some("2/day".parse().expect("budget")),
            max_turns: None,
            machine_config: None,
        },
    )
    .expect("finalize mixed layout");

    let [profile, bare, no_default, actual_command] = layout.columns[0].rows.as_slice() else {
        panic!("mixed cells")
    };
    assert!(matches!(profile,
        Cell::Agent(AgentCell { launch: LaunchParams { model: Some(model), budget: Some(budget), .. }, .. })
            if model == "profile" && budget == "$2.00/day"));
    assert!(matches!(bare,
        Cell::Agent(AgentCell { launch: LaunchParams { model: None, budget: Some(budget), .. }, .. })
            if budget == "$2.00/day"));
    assert!(matches!(no_default,
        Cell::Agent(AgentCell { launch: LaunchParams { model: None, budget: Some(budget), .. }, .. })
            if budget == "$2.00/day"));
    assert_eq!(actual_command, &command);
}

#[test]
fn launch_request_names_and_metadata() {
    let layout = LayoutSpec::single(Cell::Agent(AgentCell {
        notices: Vec::new(),
        empty_dir: None,
        timeout: None,
        resume_model_override: false,
        isolation_default: None,
        kind: AgentKind::new_unchecked("codex"),
        auto_compact: None,
        tuning: Default::default(),
        args: Vec::new(),
        system_prompt_file: None,
        append_system_prompt_files: Vec::new(),
        team_prompt: None,
        leads_team: false,
        skills: None,
        seat_consensus_skill: false,
        mcps: None,
        no_skill_tool: false,
        rimz_capabilities: None,
        allowed_tools: None,
        tools: None,
        discarded_legacy_agent: None,
        degraded_to_bare: false,
        launch: LaunchParams {
            profile: Some("codex-coder".to_owned()),
            mode: Some(PermissionMode::Yolo),
            role: Some("coder".to_owned()),
            model: Some("gpt-5-codex".to_owned()),
            effort: Some("high".to_owned()),
            ..Default::default()
        },
    }));

    let ancestry = LaunchAncestry::Subagent {
        parent_agent_id: AgentSessionId::from("root-session"),
        parent_agent_kind: AgentKind::new_unchecked("claude"),
        launch_generation: 2,
    };
    let design = crate::ids::Lane::own(crate::ids::LaneHome::Trunk, "/repo")
        .named("design".parse().expect("lane name"));
    let requests = launch_identity_requests(
        &layout,
        Some("docs"),
        None,
        Some("forge"),
        Some(&design),
        Some(("draft it", 0)),
        None,
        Some(&ancestry),
    )
    .unwrap();
    assert_eq!(requests.len(), 1);
    assert_eq!(
        requests[0].login,
        crate::store::writer::LaunchLogin::RoomDefault
    );
    assert_eq!(
        requests[0].name,
        AgentLaunchName::Explicit("docs".to_owned())
    );
    assert_eq!(requests[0].kind.as_str(), "codex");
    assert_eq!(requests[0].launch.profile.as_deref(), Some("codex-coder"));
    assert_eq!(requests[0].launch.mode, Some(PermissionMode::Yolo));
    assert_eq!(requests[0].launch.role.as_deref(), Some("coder"));
    assert_eq!(requests[0].launch.model.as_deref(), Some("gpt-5-codex"));
    assert_eq!(requests[0].launch.effort.as_deref(), Some("high"));
    assert_eq!(requests[0].launch.team.as_deref(), Some("forge"));
    assert_eq!(requests[0].launch.lane.as_ref(), Some(&design));
    assert_eq!(requests[0].launch.channel, None);
    assert_eq!(
        requests[0].launch.parent_agent_id.as_deref(),
        Some("root-session")
    );
    assert_eq!(
        requests[0].launch.parent_agent_kind.as_ref(),
        Some(&AgentKind::new_unchecked("claude"))
    );
    assert_eq!(requests[0].launch.launch_depth, Some(2));
    assert_eq!(requests[0].prompt.as_deref(), Some("draft it"));

    let peer_requests = launch_identity_requests(
        &layout,
        None,
        None,
        None,
        None,
        None,
        None,
        Some(&LaunchAncestry::Peer {
            launch_generation: 2,
            launched_by: Some(crate::agents::LaunchedBy {
                kind: AgentKind::new_unchecked("claude"),
                agent_id: AgentSessionId::from("root-launch"),
            }),
        }),
    )
    .unwrap();
    assert_eq!(peer_requests[0].launch.parent_agent_id, None);
    assert_eq!(
        peer_requests[0].login,
        crate::store::writer::LaunchLogin::RoomDefault
    );
    assert_eq!(peer_requests[0].launch.parent_agent_kind, None);
    assert_eq!(peer_requests[0].launch.launch_depth, Some(2));
    assert_eq!(
        peer_requests[0]
            .launch
            .launched_by
            .as_ref()
            .map(|launcher| launcher.agent_id.as_str()),
        Some("root-launch")
    );

    let requests = launch_identity_requests(
        &layout,
        None,
        Some("my_feature"),
        None,
        None,
        None,
        None,
        None,
    )
    .unwrap();
    assert_eq!(
        requests[0].name,
        AgentLaunchName::Soft("my_feature".to_owned())
    );
    assert_eq!(
        launch_identity_requests(&layout, None, None, None, None, None, None, None).unwrap()[0]
            .name,
        AgentLaunchName::Mint
    );
    assert!(
        launch_identity_requests(
            &layout,
            Some("my_feature"),
            None,
            None,
            None,
            None,
            None,
            None,
        )
        .unwrap_err()
        .to_string()
        .contains("invalid agent name")
    );
}

#[test]
fn launch_identity_requests_reject_envelope_handles() {
    for name in crate::agents::petname::HEADER_PSEUDO_HANDLES {
        assert!(validate_agent_name(name).is_err());
    }
    assert!(validate_agent_name("leader").is_err());
    assert!(crate::agents::petname::valid_agent_name("leader"));
}

#[test]
fn launch_identity_requests_stamp_team_and_inline_cohort_order() {
    let team_layout = LayoutSpec {
        columns: vec![Column {
            rows: vec![
                agent_cell_with_role(Some("coder")),
                agent_cell_with_role(Some("planner")),
                agent_cell_with_role(None),
            ],
            stacked: false,
        }],
    };

    let requests = launch_identity_requests(
        &team_layout,
        None,
        None,
        Some("forge"),
        None,
        Some(("implement", 1)),
        None,
        None,
    )
    .unwrap();
    assert_eq!(
        requests
            .iter()
            .map(|request| request.launch.launch_ordinal)
            .collect::<Vec<_>>(),
        [Some(0), Some(1), Some(2)]
    );
    assert_eq!(requests[0].prompt, None);
    assert_eq!(requests[1].prompt.as_deref(), Some("implement"));
    assert!(
        requests
            .iter()
            .all(|request| request.launch.launch_group.is_none())
    );

    let inline = crate::harness::spec::parse_layout_spec(
        "claude:planner,codex:coder",
        &crate::config::ProfilesConfig::default(),
        &crate::config::CommandsConfig::default(),
    )
    .unwrap();
    let requests =
        launch_identity_requests(&inline, None, None, None, None, None, None, None).unwrap();
    let group = requests[0].launch.launch_group.as_deref().unwrap();
    assert!(group.starts_with("launch_"));
    assert_eq!(requests[1].launch.launch_group.as_deref(), Some(group));
    assert_eq!(requests[0].launch.launch_ordinal, Some(0));
    assert_eq!(requests[1].launch.launch_ordinal, Some(1));

    let single = LayoutSpec::single(agent_cell_with_role(None));
    let requests =
        launch_identity_requests(&single, None, None, None, None, None, None, None).unwrap();
    assert_eq!(requests[0].launch.launch_group, None);
    assert_eq!(requests[0].launch.launch_ordinal, None);
}

#[test]
fn run_bound_command_cells_wrap_raw_argv_and_the_users_shell() {
    let dir = tempfile::tempdir().unwrap();
    let runtime = RuntimePaths::under(
        crate::WorkspaceId::from_project_root(dir.path()),
        dir.path(),
    )
    .unwrap();
    let run_id = crate::ids::RunId::new();
    let argv = vec!["nvim".to_owned(), "file with spaces;$(no-shell)".to_owned()];
    let layout = LayoutSpec {
        columns: vec![Column {
            rows: vec![Cell::Command { argv: argv.clone() }, Cell::shell()],
            stacked: false,
        }],
    };
    let mut results = Vec::new();
    for bound in [false, true] {
        let panes = compile_layout_panes(
            &layout,
            LayoutPaneParams {
                runtime: &runtime,
                cwd: dir.path(),
                cleanup_worktree: false,
                in_place: false,
                pick_session: false,
                resume_seeds: None,
                launch_identities: &[],
                agents: &[],
                reminder_section: None,
                leader_run: bound.then_some(LayoutRunParams {
                    result_file: None,
                    run_id: &run_id,
                    resume: None,
                    leader_index: 0,
                    managed_launch: None,
                    cleanup: false,
                    subagent: false,
                }),
            },
        )
        .unwrap();
        let expected = [argv.clone(), vec![crate::proc::user_shell_program()]].map(|raw| {
            if !bound {
                return raw;
            }
            [
                vec![
                    crate::proc::rimz_exe().display().to_string(),
                    "agents".into(),
                    "run-command".into(),
                    "--workspace".into(),
                    runtime.workspace_id.to_string(),
                    "--run".into(),
                    run_id.to_string(),
                    "--".into(),
                ],
                raw,
            ]
            .concat()
        });
        results.push(
            panes.columns[0]
                .panes
                .iter()
                .map(|pane| pane.argv.clone())
                .collect::<Vec<_>>()
                == expected,
        );
    }
    assert_eq!(
        results,
        [true, true],
        "only run-bound command cells are wrapped"
    );
}

#[test]
fn layout_panes_put_the_prompt_only_on_the_leader_agent() {
    let dir = tempfile::tempdir().expect("temp dir");
    let runtime = RuntimePaths::under(
        crate::WorkspaceId::from_project_root(dir.path()),
        dir.path(),
    )
    .expect("runtime");
    let layout = LayoutSpec {
        columns: vec![
            Column {
                rows: vec![Cell::agent(AgentKind::new_unchecked("claude"))],
                stacked: false,
            },
            Column {
                rows: vec![
                    Cell::shell(),
                    Cell::agent(AgentKind::new_unchecked("codex")),
                ],
                stacked: false,
            },
        ],
    };
    let identity = |kind: &str, name: &str| AgentLaunchIdentity {
        launch_id: None,
        kind: AgentKind::new_unchecked(kind),
        agent_id: AgentSessionId::from(format!("launch_{name}")),
        name: name.to_owned(),
        name_explicit: false,
        launch: crate::agents::LaunchParams::default(),
        run_id: None,
        prompt: None,
    };
    let mut identities = [identity("claude", "first"), identity("codex", "lead")];
    identities[1].prompt = Some("lead this".to_owned());
    let panes = compile_layout_panes(
        &layout,
        LayoutPaneParams {
            pick_session: false,
            runtime: &runtime,
            cwd: Path::new("/tmp/project"),
            cleanup_worktree: false,
            in_place: false,
            resume_seeds: None,
            launch_identities: &identities,
            agents: &[],
            reminder_section: Some(&crate::harness::launch::ReminderSection::Loop(
                "fired".into(),
            )),
            leader_run: None,
        },
    )
    .unwrap();

    let first = exec_request(&panes.columns[0].panes[0].argv);
    assert!(matches!(
        &first.action,
        crate::harness::launch::ExecAction::Launch { prompt: None, .. }
    ));
    // Only the cell that receives the rule's prompt is told the rule launched it.
    assert_eq!(first.reminder_section, None);
    assert_eq!(
        exec_request(&panes.columns[1].panes[1].argv).reminder_section,
        Some(crate::harness::launch::ReminderSection::Loop(
            "fired".into()
        ))
    );
    assert_eq!(
        panes.columns[0].panes[0].name.as_deref(),
        Some("claude (@first)")
    );
    assert_request_field(
        &panes.columns[1].panes[1].argv,
        RequestField::Prompt,
        "lead this",
    );
    assert_eq!(
        panes.columns[1].panes[0].argv,
        [crate::proc::user_shell_program()]
    );
    assert_eq!(
        panes.columns[1].panes[0].name.as_deref(),
        Some(crate::proc::shell_pane_name().as_str()),
    );
}

#[test]
fn matched_resume_isolation_overrides_without_stamping_one_shot_values() {
    use crate::config::Isolation::{Host, Scoped};

    let dir = tempfile::tempdir().unwrap();
    let runtime = RuntimePaths::under(
        crate::WorkspaceId::from_project_root(dir.path()),
        dir.path(),
    )
    .unwrap();
    let mut machine = MachineConfig::default();
    machine.agents.isolation = Scoped;
    for (stored, flag, expected) in [
        (Some(Host), None, Some(Host)),
        (Some(Host), Some(Scoped), Some(Scoped)),
        (None, None, None),
    ] {
        let mut agent = crate::testkit::agent_state("codex", "resumed", Timestamp::now());
        agent.isolation = stored;
        agent.mode = Some(PermissionMode::Ask);
        let mut layout = LayoutSpec::single(Cell::agent(agent.kind.clone()));
        layout.agent_cells_mut().next().unwrap().isolation_default = Some(Host);
        let preset = crate::agents::LaunchPreset {
            model: Some("x".to_owned()),
            ..Default::default()
        };
        finalize_launch_layout(
            &mut layout,
            LaunchFinalizeOptions {
                smart_compact: None,
                harness: None,
                permission_mode: Some(PermissionModeChoice::Explicit(PermissionMode::Yolo)),
                isolation: flag,
                preset: &preset,
                passthrough: &[],
                budget: None,
                max_turns: None,
                machine_config: None,
            },
        )
        .unwrap();
        let plan = CohortResumePlan {
            spec: "claude".to_owned(),
            lane_label: "#root".to_owned(),
            matching_lanes: 1,
            seeds: vec![CohortSeed::Resume(Box::new(agent))],
            cwd: Some(dir.path().to_owned()),
            channel: None,
            fresh: Vec::new(),
            refilled: Default::default(),
            launch_group: None,
        };
        let identities =
            launch_identity_requests(&layout, None, None, None, None, None, Some(&plan), None)
                .unwrap();
        assert!(identities.is_empty());
        let panes = compile_layout_panes(
            &layout,
            LayoutPaneParams {
                pick_session: false,
                runtime: &runtime,
                cwd: dir.path(),
                cleanup_worktree: false,
                in_place: false,
                resume_seeds: Some(&plan.seeds),
                launch_identities: &[],
                agents: &[],
                reminder_section: None,
                leader_run: None,
            },
        )
        .unwrap();
        let request = exec_request(&panes.columns[0].panes[0].argv);
        assert_eq!(request.identity.params.isolation, expected);
        assert_eq!(request.isolation_default, Some(Host));
        assert_eq!(
            crate::config::Isolation::resolve(
                request.identity.params.isolation,
                request.isolation_default,
                machine.agents.isolation
            ),
            expected.unwrap_or(Host)
        );
        assert_eq!(request.identity.params.mode, Some(PermissionMode::Yolo));
        assert_eq!(request.identity.params.model.as_deref(), Some("x"));
        let CohortSeed::Resume(agent) = &plan.seeds[0] else {
            panic!("resume seed")
        };
        assert_eq!(agent.mode, Some(PermissionMode::Ask));
        assert_eq!(agent.isolation, stored);
    }
}

#[test]
fn resume_command_can_return_to_the_existing_shell() {
    let dir = tempfile::tempdir().unwrap();
    let root = Path::new("/code/project");
    let runtime =
        RuntimePaths::under(crate::WorkspaceId::from_project_root(root), dir.path()).unwrap();
    let agent = crate::testkit::agent_state("codex", "saved", Timestamp::UNIX_EPOCH);
    let posture = ResumeLaunchPosture {
        record: Some(Box::new(
            serde_json::from_value(serde_json::json!({
                "model": null, "effort": null, "agent": null,
                "loop_section": "The original loop fire"
            }))
            .unwrap(),
        )),
        ..Default::default()
    };
    let argv = resume_command(
        Path::new("/bin/rimz"),
        &runtime,
        &ResumeLaunchIdentity::from(&agent),
        &posture,
        false,
        None,
    )
    .unwrap();
    assert!(!exec_request(&argv).close_pane_on_exit);
    assert_eq!(
        exec_request(&argv).reminder_section,
        Some(crate::harness::launch::ReminderSection::Loop(
            "The original loop fire".into()
        ))
    );
}

#[test]
fn resume_command_preserves_agent_report_to() {
    use crate::agents::{LaunchedBy, ReportTo};

    let dir = tempfile::tempdir().unwrap();
    let root = Path::new("/code/project");
    let runtime =
        RuntimePaths::under(crate::WorkspaceId::from_project_root(root), dir.path()).unwrap();
    let mut agent = crate::testkit::agent_state("codex", "saved", Timestamp::UNIX_EPOCH);
    agent.launched_by = Some(LaunchedBy {
        kind: crate::ids::AgentKind::new_unchecked("claude"),
        agent_id: "boss".into(),
    });
    agent.report_to = ReportTo::Nobody;
    let identity = ResumeLaunchIdentity::from(&agent);
    assert_eq!(identity.report_to, ReportTo::Nobody);
    let argv = resume_command(
        Path::new("/bin/rimz"),
        &runtime,
        &identity,
        &ResumeLaunchPosture::default(),
        false,
        None,
    )
    .unwrap();
    assert_eq!(
        exec_request(&argv).identity.params.report_to,
        ReportTo::Nobody
    );
}

#[test]
fn launch_identity_requests_resume_fresh_cell_report_to() {
    use crate::agents::{LaunchedBy, ReportTo};
    use crate::harness::ancestry::LaunchAncestry;

    let caller = LaunchedBy {
        kind: crate::ids::AgentKind::new_unchecked("claude"),
        agent_id: "caller-b".into(),
    };
    let other = LaunchedBy {
        kind: crate::ids::AgentKind::new_unchecked("claude"),
        agent_id: "caller-a".into(),
    };
    let seed = |id: &str, launched_by: Option<LaunchedBy>, report_to: ReportTo| {
        let mut agent = crate::testkit::agent_state("claude", id, Timestamp::UNIX_EPOCH);
        agent.launched_by = launched_by;
        agent.report_to = report_to;
        CohortSeed::Resume(Box::new(agent))
    };
    let layout = LayoutSpec {
        columns: vec![
            Column {
                stacked: false,
                rows: vec![Cell::agent(AgentKind::new_unchecked("claude"))],
            },
            Column {
                stacked: false,
                rows: vec![Cell::agent(AgentKind::new_unchecked("claude"))],
            },
            Column {
                stacked: false,
                rows: vec![Cell::agent(AgentKind::new_unchecked("codex"))],
            },
        ],
    };
    let ancestry = LaunchAncestry::Peer {
        launch_generation: 1,
        launched_by: Some(caller.clone()),
    };

    let cases: [(&str, Vec<CohortSeed>, Option<&LaunchAncestry>, ReportTo); 7] = [
        (
            "no resumed seeds",
            vec![CohortSeed::Fresh, CohortSeed::Fresh, CohortSeed::Fresh],
            Some(&ancestry),
            ReportTo::Nobody,
        ),
        (
            "same-launcher seeds disagree",
            vec![
                seed("s1", Some(caller.clone()), ReportTo::Launcher),
                seed("s2", Some(caller.clone()), ReportTo::Nobody),
                CohortSeed::Fresh,
            ],
            Some(&ancestry),
            ReportTo::Nobody,
        ),
        (
            "human-launched resumed seed",
            vec![
                seed("s1", None, ReportTo::Launcher),
                seed("s2", None, ReportTo::Launcher),
                CohortSeed::Fresh,
            ],
            Some(&ancestry),
            ReportTo::Nobody,
        ),
        (
            "other-agent-launched resumed seed",
            vec![
                seed("s1", Some(other.clone()), ReportTo::Launcher),
                seed("s2", Some(other.clone()), ReportTo::Launcher),
                CohortSeed::Fresh,
            ],
            Some(&ancestry),
            ReportTo::Nobody,
        ),
        (
            "same-launcher seeds all carry Launcher",
            vec![
                seed("s1", Some(caller.clone()), ReportTo::Launcher),
                seed("s2", Some(caller.clone()), ReportTo::Launcher),
                CohortSeed::Fresh,
            ],
            Some(&ancestry),
            ReportTo::Launcher,
        ),
        (
            "same-launcher seed carries Launcher beside unrelated seed",
            vec![
                seed("s1", Some(caller.clone()), ReportTo::Launcher),
                seed("s2", Some(other), ReportTo::Nobody),
                CohortSeed::Fresh,
            ],
            Some(&ancestry),
            ReportTo::Launcher,
        ),
        (
            "no caller (human or fire) keeps default",
            vec![
                seed("s1", Some(caller), ReportTo::Nobody),
                CohortSeed::Fresh,
                CohortSeed::Fresh,
            ],
            None,
            ReportTo::Launcher,
        ),
    ];

    let observed: Vec<(&str, ReportTo)> = cases
        .iter()
        .map(|(label, seeds, caller_ancestry, _)| {
            let plan = CohortResumePlan {
                spec: "claude,claude,codex".to_owned(),
                lane_label: "#root".to_owned(),
                cwd: Some(PathBuf::from("/code/project")),
                channel: None,
                launch_group: Some("grp".to_owned()),
                matching_lanes: 1,
                seeds: seeds.clone(),
                fresh: vec!["codex".to_owned()],
                refilled: BTreeSet::new(),
            };
            let requests = launch_identity_requests(
                &layout,
                None,
                None,
                None,
                None,
                None,
                Some(&plan),
                *caller_ancestry,
            )
            .unwrap();
            (
                *label,
                requests.last().expect("fresh cell").launch.report_to,
            )
        })
        .collect();
    let expected: Vec<(&str, ReportTo)> = cases
        .iter()
        .map(|(label, _, _, expected)| (*label, *expected))
        .collect();
    assert_eq!(observed, expected);
}

#[test]
fn in_place_resume_layout_returns_to_the_existing_shell() {
    let dir = tempfile::tempdir().unwrap();
    let root = Path::new("/code/project");
    let runtime =
        RuntimePaths::under(crate::WorkspaceId::from_project_root(root), dir.path()).unwrap();
    let agent = crate::testkit::agent_state("codex", "saved", Timestamp::UNIX_EPOCH);
    let layout = LayoutSpec::single(Cell::agent(agent.kind.clone()));
    let seeds = [CohortSeed::Resume(Box::new(agent))];
    let panes = compile_layout_panes(
        &layout,
        LayoutPaneParams {
            pick_session: false,
            runtime: &runtime,
            cwd: root,
            cleanup_worktree: false,
            in_place: true,
            resume_seeds: Some(&seeds),
            launch_identities: &[],
            agents: &[],
            reminder_section: None,
            leader_run: None,
        },
    )
    .unwrap();
    assert!(!exec_request(&panes.columns[0].panes[0].argv).close_pane_on_exit);
}

#[test]
fn mixed_resume_and_fresh_panes_stay_aligned_in_layout_order() {
    let dir = tempfile::tempdir().expect("temp dir");
    let runtime = RuntimePaths::under(
        crate::WorkspaceId::from_project_root(dir.path()),
        dir.path(),
    )
    .expect("runtime");
    let mut layout = LayoutSpec {
        columns: vec![Column {
            rows: vec![
                Cell::agent(AgentKind::new_unchecked("claude")),
                Cell::Command {
                    argv: vec!["/usr/bin/watch".to_owned()],
                },
                Cell::agent(AgentKind::new_unchecked("codex")),
            ],
            stacked: false,
        }],
    };
    for (cell, profile) in layout.agent_cells_mut().zip(["opus", "coder"]) {
        cell.launch.profile = Some(profile.to_owned());
    }
    layout.agent_cells_mut().nth(1).unwrap().launch.isolation =
        Some(crate::config::Isolation::Scoped);
    let mut resumed = crate::testkit::agent_state("claude", "sess-resume", Timestamp::now());
    resumed.name = Some("steady-beacon".to_owned());
    resumed.channel = None;
    let seeds = vec![CohortSeed::Resume(Box::new(resumed)), CohortSeed::Fresh];
    let fresh = AgentLaunchIdentity {
        launch_id: None,
        kind: AgentKind::new_unchecked("codex"),
        agent_id: AgentSessionId::from("launch_fresh"),
        name: "bright-river".to_owned(),
        name_explicit: false,
        launch: crate::agents::LaunchParams {
            lane: Some(named_lane("/repo", "fallback")),
            isolation: Some(crate::config::Isolation::Scoped),
            ..Default::default()
        },
        run_id: None,
        prompt: Some("fresh prompt".to_owned()),
    };

    let fresh = [fresh];
    let panes = compile_layout_panes(
        &layout,
        LayoutPaneParams {
            pick_session: false,
            runtime: &runtime,
            cwd: Path::new("/repo"),
            cleanup_worktree: false,
            in_place: false,
            resume_seeds: Some(&seeds),
            launch_identities: &fresh,
            agents: &[],
            reminder_section: None,
            leader_run: None,
        },
    )
    .expect("mixed panes");

    let panes = &panes.columns[0].panes;
    assert_request_field(&panes[0].argv, RequestField::Resume, "sess-resume");
    assert_eq!(panes[0].name.as_deref(), Some("claude (@steady-beacon)"));
    assert_eq!(
        exec_request(&panes[0].argv).identity.params.lane,
        None,
        "a relaunch copies the row's lane and decides none"
    );
    assert_eq!(panes[1].argv, vec!["/usr/bin/watch"]);
    assert_eq!(panes[1].name.as_deref(), Some("watch"));
    assert_request_field(&panes[2].argv, RequestField::Name, "bright-river");
    assert_request_field(&panes[2].argv, RequestField::Prompt, "fresh prompt");
    assert_eq!(panes[2].name.as_deref(), Some("codex (@bright-river)"));
    assert_eq!(exec_request(&panes[0].argv).identity.params.isolation, None);
    assert_eq!(
        exec_request(&panes[2].argv).identity.params.isolation,
        Some(crate::config::Isolation::Scoped)
    );

    let err = compile_layout_panes(
        &layout,
        LayoutPaneParams {
            pick_session: false,
            runtime: &runtime,
            cwd: Path::new("/repo"),
            cleanup_worktree: false,
            in_place: false,
            resume_seeds: Some(&[CohortSeed::Fresh, CohortSeed::Fresh]),
            launch_identities: &[],
            agents: &[],
            reminder_section: None,
            leader_run: None,
        },
    )
    .expect_err("identity count mismatch");
    assert_eq!(
        err.to_string(),
        "launch plan missing identity for agent cell 0"
    );

    let err = compile_layout_panes(
        &layout,
        LayoutPaneParams {
            pick_session: false,
            runtime: &runtime,
            cwd: Path::new("/repo"),
            cleanup_worktree: false,
            in_place: false,
            resume_seeds: Some(&[CohortSeed::Fresh]),
            launch_identities: &fresh,
            agents: &[],
            reminder_section: None,
            leader_run: None,
        },
    )
    .expect_err("resume seed count mismatch");
    assert_eq!(err.to_string(), "resume plan has 1 seeds for 2 agent cells");

    let surplus = [fresh[0].clone(), fresh[0].clone()];
    let err = compile_layout_panes(
        &layout,
        LayoutPaneParams {
            pick_session: false,
            runtime: &runtime,
            cwd: Path::new("/repo"),
            cleanup_worktree: false,
            in_place: false,
            resume_seeds: Some(&seeds),
            launch_identities: &surplus,
            agents: &[],
            reminder_section: None,
            leader_run: None,
        },
    )
    .expect_err("surplus launch identity");
    assert_eq!(
        err.to_string(),
        "launch plan has more identities than fresh agent cells"
    );
}

#[test]
fn pane_command_stamps_cli_identity_and_close_policy() {
    let dir = tempfile::tempdir().expect("temp dir");
    let runtime = RuntimePaths::under(
        crate::WorkspaceId::from_project_root(dir.path()),
        dir.path(),
    )
    .expect("runtime");
    let cell = Cell::Agent(AgentCell {
        notices: Vec::new(),
        empty_dir: None,
        timeout: None,
        resume_model_override: false,
        isolation_default: None,
        kind: AgentKind::new_unchecked("claude"),
        auto_compact: None,
        tuning: Default::default(),
        args: Vec::new(),
        system_prompt_file: None,
        append_system_prompt_files: Vec::new(),
        team_prompt: None,
        leads_team: false,
        skills: Some(vec!["merge".parse().unwrap()]),
        seat_consensus_skill: false,
        mcps: None,
        no_skill_tool: false,
        rimz_capabilities: None,
        allowed_tools: None,
        tools: None,
        discarded_legacy_agent: None,
        degraded_to_bare: false,
        launch: LaunchParams::default(),
    });
    let launch = AgentLaunchIdentity {
        launch_id: None,
        kind: AgentKind::new_unchecked("claude"),
        agent_id: AgentSessionId::from("launch_0123456789abcdef0123456789abcdef"),
        name: "swift-otter".to_owned(),
        name_explicit: false,
        launch: crate::agents::LaunchParams {
            profile: Some("claude-planner".to_owned()),
            role: Some("planner".to_owned()),
            team: Some("forge".to_owned()),
            launch_group: Some("launch_group_1".to_owned()),
            launch_ordinal: Some(2),
            lane: Some(named_lane("/tmp/project", "design")),
            model: Some("claude-sonnet".to_owned()),
            effort: Some("high".to_owned()),
            ..Default::default()
        },
        run_id: None,
        prompt: None,
    };
    let layout = LayoutSpec::single(cell);
    let launches = [launch];
    let panes = compile_layout_panes(
        &layout,
        LayoutPaneParams {
            pick_session: false,
            runtime: &runtime,
            cwd: Path::new("/tmp/project"),
            cleanup_worktree: false,
            in_place: false,
            resume_seeds: None,
            launch_identities: &launches,
            agents: &[],
            reminder_section: None,
            leader_run: None,
        },
    )
    .unwrap();
    let pane = &panes.columns[0].panes[0];
    assert_eq!(
        exec_request(&pane.argv).skills,
        Some(vec!["merge".parse().unwrap()])
    );

    for (field, value) in [
        (RequestField::Name, "swift-otter"),
        (
            RequestField::LaunchId,
            "launch_0123456789abcdef0123456789abcdef",
        ),
        (RequestField::Profile, "claude-planner"),
        (RequestField::Role, "planner"),
        (RequestField::Team, "forge"),
        (RequestField::LaunchGroup, "launch_group_1"),
        (RequestField::LaunchOrdinal, "2"),
        (RequestField::Channel, "design"),
        (RequestField::Model, "claude-sonnet"),
        (RequestField::Effort, "high"),
    ] {
        assert_request_field(&pane.argv, field, value);
    }
    assert!(exec_request(&pane.argv).close_pane_on_exit);

    for (cleanup_worktree, in_place) in [(false, true), (true, false)] {
        let panes = compile_layout_panes(
            &layout,
            LayoutPaneParams {
                pick_session: false,
                runtime: &runtime,
                cwd: Path::new("/tmp/project"),
                cleanup_worktree,
                in_place,
                resume_seeds: None,
                launch_identities: &launches,
                agents: &[],
                reminder_section: None,
                leader_run: None,
            },
        )
        .unwrap();
        let pane = &panes.columns[0].panes[0];
        assert!(!exec_request(&pane.argv).close_pane_on_exit);
        assert_eq!(
            exec_request(&pane.argv).worktree_path.as_deref(),
            cleanup_worktree.then_some(Path::new("/tmp/project"))
        );
    }
}

/// A resumed pane takes its *identity* from the durable record — it is the same
/// agent coming back — and its *posture* from the resolved cell, so a team
/// member returns with the model, effort, and argv its role binding declares.
#[test]
fn pane_command_resume_keeps_prior_identity_and_replays_cell_posture() {
    let dir = tempfile::tempdir().expect("temp dir");
    let runtime = RuntimePaths::under(
        crate::WorkspaceId::from_project_root(dir.path()),
        dir.path(),
    )
    .expect("runtime");
    let cell = Cell::Agent(AgentCell {
        notices: Vec::new(),
        empty_dir: None,
        timeout: None,
        resume_model_override: false,
        isolation_default: None,
        kind: AgentKind::new_unchecked("claude"),
        auto_compact: None,
        tuning: Default::default(),
        args: vec!["--profile-declared".to_owned()],
        system_prompt_file: None,
        append_system_prompt_files: Vec::new(),
        team_prompt: None,
        leads_team: false,
        skills: Some(Vec::new()),
        seat_consensus_skill: false,
        mcps: None,
        no_skill_tool: false,
        rimz_capabilities: None,
        allowed_tools: None,
        tools: None,
        discarded_legacy_agent: None,
        degraded_to_bare: false,
        launch: LaunchParams {
            profile: Some("new-profile".to_owned()),
            role: Some("new-role".to_owned()),
            model: Some("new-model".to_owned()),
            effort: Some("new-effort".to_owned()),
            ..Default::default()
        },
    });
    let mut agent = crate::testkit::agent_state("claude", "sess-1", Timestamp::now());
    agent.status = AgentStatus::Idle;
    agent.name = Some("swift-otter".to_owned());
    agent.profile = Some("prior-profile".to_owned());
    agent.role = Some("prior-role".to_owned());
    agent.team = Some("forge".to_owned());
    agent.launch_group = Some("launch_group_1".to_owned());
    agent.launch_ordinal = Some(1);
    agent.channel = Some("design".to_owned());
    agent.lane = Some(named_lane("/tmp/project", "design"));
    agent.model = Some("old-model".to_owned());
    agent.effort = Some("old-effort".to_owned());
    let seeds = [CohortSeed::Resume(Box::new(agent))];
    let layout = LayoutSpec::single(cell);
    let panes = compile_layout_panes(
        &layout,
        LayoutPaneParams {
            pick_session: false,
            runtime: &runtime,
            cwd: Path::new("/tmp/project"),
            cleanup_worktree: false,
            in_place: false,
            resume_seeds: Some(&seeds),
            launch_identities: &[],
            agents: &[],
            reminder_section: None,
            leader_run: None,
        },
    )
    .unwrap();
    let pane = &panes.columns[0].panes[0];
    assert_eq!(exec_request(&pane.argv).skills, Some(Vec::new()));

    for (field, value) in [
        (RequestField::Resume, "sess-1"),
        (RequestField::Name, "swift-otter"),
        (RequestField::Profile, "prior-profile"),
        (RequestField::Role, "prior-role"),
        (RequestField::Team, "forge"),
        (RequestField::LaunchGroup, "launch_group_1"),
        (RequestField::LaunchOrdinal, "1"),
        (RequestField::Channel, "design"),
    ] {
        assert_request_field(&pane.argv, field, value);
    }
    let request = exec_request(&pane.argv);
    assert!(request.close_pane_on_exit);
    // Posture is the cell's, not the session's observed values: `old-model` was
    // whatever the user last switched to mid-session and stays out.
    assert_eq!(request.identity.params.model.as_deref(), Some("new-model"));
    assert_eq!(
        request.identity.params.effort.as_deref(),
        Some("new-effort")
    );
    assert!(matches!(
        request.action,
        crate::harness::launch::ExecAction::Resume { ref extra_args, .. }
            if extra_args == &vec!["--profile-declared".to_owned()]
    ));
}

#[test]
fn preset_values_trim_and_drop_blanks() {
    assert_eq!(
        normalized_preset_value(Some(" gpt-5 ")),
        Some("gpt-5".to_owned())
    );
    assert_eq!(normalized_preset_value(Some("  ")), None);
    assert_eq!(normalized_preset_value(None), None);
}

#[test]
fn prompt_that_looks_like_spec_reports_the_fan_out_fix() {
    let err = reject_prompt_that_looks_like_spec(
        Some("claude"),
        Some("codex"),
        &crate::config::ProfilesConfig::default(),
        &crate::config::CommandsConfig::default(),
        &crate::config::TeamsConfig::default(),
    )
    .expect_err("reject fan-out typo");

    assert!(
        err.to_string().contains("rimz agents claude,codex"),
        "{err:#}"
    );
}

fn supervised_request(spec: &str, prompt: &str) -> crate::harness::run::SupervisedRunRequest {
    crate::harness::run::SupervisedRunRequest::new(
        spec.to_owned(),
        prompt.to_owned(),
        None,
        crate::agents::ManagedLaunchState::PendingResolution,
    )
}

struct SupervisedPlan<'a> {
    request: &'a crate::harness::run::SupervisedRunRequest,
    caller: Option<&'a crate::agents::AgentState>,
    lane: Option<(crate::ids::LaneName, &'a str)>,
    parent_isolation: Option<crate::config::Isolation>,
    machine: &'a MachineConfig,
}

impl SupervisedPlan<'_> {
    fn run(&self, root: &Path) -> (Result<SupervisedLaunch>, Vec<LaunchFinalizeWarning>) {
        let workspace =
            crate::workspace::WorkspaceResolver::resolve(root, None).expect("resolve workspace");
        let mut warnings = Vec::new();
        let planned = plan_supervised_launch(
            self.request,
            self.caller,
            self.lane
                .as_ref()
                .map(|(channel, team)| (channel, *team, [].as_slice())),
            self.parent_isolation,
            &workspace,
            self.machine,
            effective_launch(self.machine, &workspace.project_root),
            |_| crate::store::writer::LaunchLogin::RoomDefault,
            &mut warnings,
            EmbeddedAdmission::None,
        );
        (planned, warnings)
    }
}

fn plan_one(
    request: &crate::harness::run::SupervisedRunRequest,
    machine: &MachineConfig,
    root: &Path,
) -> SupervisedLaunch {
    let (planned, _warnings) = SupervisedPlan {
        request,
        caller: None,
        lane: None,
        parent_isolation: None,
        machine,
    }
    .run(root);
    planned.expect("supervised launch plan")
}

fn planned_cell(launch: &SupervisedLaunch) -> &AgentCell {
    let cells = launch
        .layout
        .columns
        .iter()
        .flat_map(|column| &column.rows)
        .collect::<Vec<_>>();
    let [Cell::Agent(cell)] = cells.as_slice() else {
        panic!(
            "a supervised launch holds exactly one agent cell: {:?}",
            launch.layout
        );
    };
    cell
}

#[test]
fn subagent_profile_print_plan_resolves_the_subagent_table_as_a_top_level_agent() {
    let root = tempfile::tempdir().unwrap();
    let mut machine = MachineConfig::default();
    machine.agents.profiles.0.insert(
        "both".to_owned(),
        configured_profile("claude", None, Some("opus"), None, None),
    );
    machine.subagents.profiles.0.insert(
        "both".to_owned(),
        configured_profile(
            "codex",
            Some(PermissionMode::Yolo),
            Some("gpt-5"),
            None,
            None,
        ),
    );
    let mut request = supervised_request("both", "check");
    let plain = plan_one(&request, &machine, root.path());
    let plain = planned_cell(&plain);
    assert_eq!(plain.kind.as_str(), "claude");
    assert_eq!(plain.launch.profile_scope, None);

    request.subagent_profile = true;
    let parent = crate::testkit::agent_state("claude", "parent", Timestamp::UNIX_EPOCH);
    let (planned, _) = SupervisedPlan {
        request: &request,
        caller: Some(&parent),
        lane: None,
        parent_isolation: Some(crate::config::Isolation::Host),
        machine: &machine,
    }
    .run(root.path());
    let planned = planned.expect("flagged plan");
    let cell = planned_cell(&planned);
    assert_eq!(cell.kind.as_str(), "codex");
    assert_eq!(cell.launch.model.as_deref(), Some("gpt-5"));
    assert_eq!(
        cell.launch.profile_scope,
        Some(crate::config::effective::ProfileScope::Subagents)
    );
    // A top-level launch: the caller's mode and isolation clamp nothing.
    assert_eq!(cell.launch.mode, Some(PermissionMode::Yolo));
    assert!(planned.permission_clamp.is_none());
    assert!(planned.clamped.is_none());
    assert!(!planned.yolo_sandbox);

    request.spec = "codex".to_owned();
    let (refused, _) = SupervisedPlan {
        request: &request,
        caller: None,
        lane: None,
        parent_isolation: None,
        machine: &machine,
    }
    .run(root.path());
    assert_eq!(
        refused.map(|_| ()).map_err(|err| err.to_string()),
        Err("--subagent-profile takes one profile name defined in subagents/, and `codex` is an agent kind".to_owned())
    );
}

#[test]
fn mini_overrides_keep_the_tier_model_and_record_the_runtime() {
    let root = tempfile::tempdir().unwrap();
    std::fs::create_dir(root.path().join("agents")).unwrap();
    std::fs::write(
        root.path().join("agents/opencode.md"),
        "---\ndescription: Base\n---\nBase.",
    )
    .unwrap();
    std::fs::write(
        root.path().join("agents/worker.md"),
        "---\ndescription: Worker\nharness: opencode\nmodel: deepseek-v4.1-flash\n---\nCraft.",
    )
    .unwrap();
    let mut machine = MachineConfig::default();
    let definitions = crate::config::definitions::load(
        root.path(),
        crate::config::definitions::SkillCheck::Skip,
        &machine.agents.commands,
        &root.path().join("config.toml"),
        &machine.tiers,
        None,
    );
    assert!(definitions.errors.is_empty(), "{:?}", definitions.errors);
    machine.agents.profiles = definitions.agent_profiles;
    let actual = [false, true].map(|tier| {
        let mut request = supervised_request("worker", "Read the brief.");
        request.harness = Some(crate::agents::resolve_harness("opencode-mini").unwrap());
        if tier {
            request.tier = Some(crate::config::tiers::ModelTier::Junior);
        } else {
            request.model = Some("deepseek-v4.1-flash".into());
        }
        let (launch, _) = SupervisedPlan {
            request: &request,
            caller: None,
            lane: None,
            parent_isolation: None,
            machine: &machine,
        }
        .run(root.path());
        launch
            .map(|launch| {
                let cell = planned_cell(&launch);
                let record = cell.launch.record.as_ref().unwrap();
                (
                    cell.kind.to_string(),
                    cell.args.first().map(String::as_str) == Some("mini"),
                    cell.launch.model.clone(),
                    record.harness.clone(),
                    record.agent.clone(),
                    cell.launch.tier.is_some(),
                )
            })
            .map_err(|error| error.to_string())
    });
    assert_eq!(
        actual,
        [
            Ok((
                "opencode".into(),
                true,
                Some("deepseek-v4.1-flash".into()),
                Some("opencode-mini".into()),
                None,
                false
            )),
            Ok((
                "opencode".into(),
                true,
                Some("sol".into()),
                Some("opencode-mini".into()),
                None,
                true
            )),
        ]
    );
}

#[test]
fn tier_override_changes_the_supervised_launch_runtime_unless_pinned() {
    let root = tempfile::tempdir().unwrap();
    std::fs::create_dir(root.path().join("agents")).unwrap();
    for kind in ["claude", "codex"] {
        std::fs::write(
            root.path().join(format!("agents/{kind}.md")),
            "---\ndescription: Base\n---\nBase.",
        )
        .unwrap();
    }
    std::fs::write(
        root.path().join("agents/worker.md"),
        "---\ndescription: Worker\nharness: codex\ntier: senior\ntools: [Bash]\n---\nCraft.",
    )
    .unwrap();
    let mut machine = MachineConfig::default();
    let definitions = crate::config::definitions::load(
        root.path(),
        crate::config::definitions::SkillCheck::Skip,
        &machine.agents.commands,
        &root.path().join("config.toml"),
        &machine.tiers,
        machine.harness.auto_compact_default(),
    );
    assert!(definitions.errors.is_empty(), "{:?}", definitions.errors);
    machine.agents.profiles = definitions.agent_profiles;
    // Without a harness pin, `--tier principal` moves to Claude (`fable`).
    let mut request = supervised_request("worker", "Read the brief.");
    request.tier = Some(crate::config::tiers::ModelTier::Principal);
    let launch = plan_one(&request, &machine, root.path());
    let cell = planned_cell(&launch);
    assert_eq!(cell.kind.as_str(), "claude");
    assert_eq!(cell.launch.model.as_deref(), Some("fable"));
    assert!(cell.args.iter().any(|arg| arg == "--tools"));

    // Pinning `--harness codex` refuses `--tier principal` when no principal entry runs on codex.
    request.harness = Some(crate::agents::resolve_harness("codex").unwrap());
    let (refused, _) = SupervisedPlan {
        request: &request,
        caller: None,
        lane: None,
        parent_isolation: None,
        machine: &machine,
    }
    .run(root.path());
    let err = refused
        .expect_err("pinned codex must not fall back to claude on principal")
        .to_string();
    assert!(err.contains("codex"), "{err}");
}

#[test]
fn definition_timeout_survives_harness_tier_and_model_overrides() {
    let root = tempfile::tempdir().unwrap();
    for dir in ["agents", "subagents"] {
        std::fs::create_dir(root.path().join(dir)).unwrap();
    }
    for kind in ["claude", "codex"] {
        std::fs::write(
            root.path().join(format!("agents/{kind}.md")),
            "---\ndescription: Base\n---\nBase.",
        )
        .unwrap();
    }
    std::fs::write(
        root.path().join("subagents/worker.md"),
        "---\ndescription: Worker\nharness: codex\ntier: senior\ntools: [Bash]\ntimeout: 90m\n---\nCraft.",
    )
    .unwrap();
    let mut machine = MachineConfig::default();
    let definitions = crate::config::definitions::load(
        root.path(),
        crate::config::definitions::SkillCheck::Skip,
        &machine.agents.commands,
        &root.path().join("config.toml"),
        &machine.tiers,
        machine.harness.auto_compact_default(),
    );
    assert!(definitions.errors.is_empty(), "{:?}", definitions.errors);
    machine.subagents.profiles = definitions.subagent_profiles;
    let overrides: [fn(&mut crate::harness::run::SupervisedRunRequest); 4] = [
        |_| {},
        |request| {
            request.harness = Some(crate::agents::resolve_harness("claude").unwrap());
            request.model = Some("sonnet".into());
        },
        |request| request.tier = Some(crate::config::tiers::ModelTier::Principal),
        |request| request.model = Some("sol".into()),
    ];
    let timeouts = overrides.map(|apply| {
        let mut request = supervised_request("worker", "Read the brief.");
        request.subagent = true;
        apply(&mut request);
        planned_cell(&plan_one(&request, &machine, root.path())).timeout
    });
    assert_eq!(timeouts, [Some(std::time::Duration::from_secs(90 * 60)); 4]);
}

#[test]
fn supervised_account_pin_keeps_the_provider_while_unpinned_falls_back() {
    use crate::store::writer::LaunchLogin;

    let root = tempfile::tempdir().unwrap();
    let workspace = crate::workspace::WorkspaceResolver::resolve(root.path(), None).unwrap();
    let runtime = RuntimePaths::for_project_root(root.path()).unwrap();
    let mut machine = MachineConfig {
        accounts: toml::from_str(&format!(
            "[claude.rimio]\nhome = {:?}\n[codex.rimio]\nhome = {:?}\n",
            root.path().join("claude-rimio"),
            root.path().join("codex-rimio"),
        ))
        .unwrap(),
        ..Default::default()
    };
    std::fs::create_dir(root.path().join("agents")).unwrap();
    for (name, fields) in [
        ("claude", ""),
        ("codex", ""),
        ("sonnet", "harness: claude\ntier: junior\ntools: [Read]\n"),
    ] {
        std::fs::write(
            root.path().join(format!("agents/{name}.md")),
            format!("---\ndescription: Probe\n{fields}---\nCraft."),
        )
        .unwrap();
    }
    let definitions = crate::config::definitions::load(
        root.path(),
        crate::config::definitions::SkillCheck::Skip,
        &machine.agents.commands,
        &root.path().join("config.toml"),
        &machine.tiers,
        None,
    );
    assert!(definitions.errors.is_empty(), "{:?}", definitions.errors);
    machine.agents.profiles = definitions.agent_profiles;
    crate::disk::atomic::write_temp_then_rename_cache(
        &runtime.shared_accounts_path(),
        &crate::agents::account::AccountsCache {
            logins: [(
                "claude@rimio".parse().unwrap(),
                crate::agents::account::ProviderRecord {
                    consecutive_failures: 0,
                    version_probed_at_ms: None,
                    inputs_stamp: None,
                    profile: None,
                    probe_error: None,
                    login: Some(crate::agents::account::RecordedLogin::LoggedOut),
                    probed_at_ms: 1,
                    ok: true,
                    account: None,
                    login_at_ms: None,
                    stamps: Default::default(),
                    live_credentials: Default::default(),
                },
            )]
            .into(),
        },
    )
    .unwrap();

    for loop_task in [None, Some("ping")] {
        for (login, expected_kind, expected_model) in [
            (LaunchLogin::RoomDefault, "codex", "sol"),
            (
                LaunchLogin::Pinned("rimio".parse().unwrap()),
                "claude",
                "sonnet",
            ),
        ] {
            let mut request = supervised_request("sonnet", "ping");
            request.loop_task = loop_task.map(str::to_owned);
            request.login = login;
            let launch = plan_supervised_launch(
                &request,
                None,
                None,
                None,
                &workspace,
                &machine,
                effective_launch(&machine, root.path()),
                |_| LaunchLogin::Pinned("rimio".parse().unwrap()),
                &mut Vec::new(),
                EmbeddedAdmission::None,
            )
            .unwrap();
            let cell = planned_cell(&launch);
            assert_eq!(
                cell.kind.as_str(),
                expected_kind,
                "{:?}, loop {loop_task:?}",
                request.login
            );
            assert_eq!(cell.launch.model.as_deref(), Some(expected_model));
            assert_eq!(
                cell.launch
                    .tier
                    .as_ref()
                    .map(|stamp| (stamp.tier, stamp.model.as_str())),
                Some((crate::config::tiers::ModelTier::Junior, expected_model)),
                "{:?}, loop {loop_task:?}",
                request.login
            );
        }
    }
}

#[test]
fn supervised_launch_normalizes_model_and_effort_overrides() {
    let mut request = supervised_request("codex", "fix-it");
    request.model = Some(" gpt-5 ".to_owned());
    request.effort = Some(" low ".to_owned());
    let dir = tempfile::tempdir().expect("temp dir");
    let launch = plan_one(&request, &MachineConfig::default(), dir.path());
    let cell = planned_cell(&launch);
    assert_eq!(cell.launch.model.as_deref(), Some("gpt-5"));
    assert_eq!(cell.launch.effort.as_deref(), Some("low"));
}

#[test]
fn supervised_launch_refuses_a_prompt_that_looks_like_a_spec() {
    let mut request = supervised_request("claude", "amp");
    request.subagent = true;
    let dir = tempfile::tempdir().expect("temp dir");
    let (planned, _warnings) = SupervisedPlan {
        request: &request,
        caller: None,
        lane: None,
        parent_isolation: None,
        machine: &MachineConfig::default(),
    }
    .run(dir.path());
    let err = planned.expect_err("spec-like prompt");
    assert!(
        err.to_string()
            .contains("prompt `amp` looks like another spec cell"),
        "{err:#}"
    );
}

#[test]
fn supervised_launch_qualifies_a_bare_role_in_its_team_lane() {
    let dir = tempfile::tempdir().expect("temp dir");
    let mut machine = MachineConfig::default();
    machine.agents.profiles.0.insert(
        "claude-agent".to_owned(),
        configured_profile("claude", None, Some("opus"), None, None),
    );
    machine.agents.teams.0.insert(
        "forge".to_owned(),
        Team {
            keep_warm: None,
            roles: vec![RoleBinding {
                profile: "claude-agent".to_owned(),
                ..role_binding("reviewer")
            }],
            leader: Some("reviewer".to_owned()),
            layout: None,
            consensus: Vec::new(),
            append_system_prompt_files: Vec::new(),
            stages: Vec::new(),
        },
    );
    let request = supervised_request("reviewer", "Review the diff.");
    let (planned, _warnings) = SupervisedPlan {
        request: &request,
        caller: None,
        lane: Some(("forge".parse().unwrap(), "forge")),
        parent_isolation: None,
        machine: &machine,
    }
    .run(dir.path());
    let launch = planned.expect("lane role launch");
    assert_eq!(
        launch.inferred_lane.as_ref().map(|lane| lane.as_str()),
        Some("forge")
    );
    assert_eq!(launch.team_name.as_deref(), Some("forge"));
    assert_eq!(
        planned_cell(&launch).launch.role.as_deref(),
        Some("reviewer")
    );

    let request = supervised_request("claude", "Review the diff.");
    let (planned, _warnings) = SupervisedPlan {
        request: &request,
        caller: None,
        lane: Some(("forge".parse().unwrap(), "forge")),
        parent_isolation: None,
        machine: &machine,
    }
    .run(dir.path());
    assert_eq!(planned.expect("kind launch").inferred_lane, None);

    // --subagent-profile names one subagent profile, so the lane's team role of that name
    // neither shadows it nor makes it ambiguous; a child launch keeps the qualification.
    machine.subagents.profiles.0.insert(
        "reviewer".to_owned(),
        configured_profile("codex", None, Some("gpt-5"), None, None),
    );
    let plan = |machine: &MachineConfig, subagent_profile: bool| {
        let mut request = supervised_request("reviewer", "Review the diff.");
        request.subagent_profile = subagent_profile;
        request.subagent = !subagent_profile;
        SupervisedPlan {
            request: &request,
            caller: None,
            lane: Some(("forge".parse().unwrap(), "forge")),
            parent_isolation: None,
            machine,
        }
        .run(dir.path())
        .0
    };
    assert!(matches!(
        plan(&machine, false)
            .expect_err("a child's bare name is ambiguous in the lane")
            .downcast_ref::<crate::harness::spec::LayoutErr>(),
        Some(crate::harness::spec::LayoutErr::AmbiguousInChannel { .. })
    ));
    let mut same_name = machine.clone();
    same_name.agents.profiles.0.insert(
        "reviewer".to_owned(),
        configured_profile("claude", None, Some("opus"), None, None),
    );
    same_name.agents.teams.0.get_mut("forge").unwrap().roles[0].profile = "reviewer".to_owned();
    for machine in [&machine, &same_name] {
        let launch = plan(machine, true).expect("flagged launch in the lane");
        assert_eq!(launch.inferred_lane, None);
        assert_eq!(launch.team_name, None);
        let cell = planned_cell(&launch);
        assert_eq!(cell.kind.as_str(), "codex");
        assert_eq!(cell.launch.role, None);
        assert_eq!(
            cell.launch.profile_scope,
            Some(crate::config::effective::ProfileScope::Subagents)
        );
    }
}

#[test]
fn supervised_launch_refuses_layouts_beyond_one_agent_cell() {
    let dir = tempfile::tempdir().expect("temp dir");
    let mut machine = MachineConfig::default();
    machine
        .agents
        .commands
        .0
        .insert("logs".to_owned(), "tail -f run.log".to_owned());
    for (spec, refusal) in [
        (
            "claude,codex",
            "--print requires a layout with exactly one agent cell",
        ),
        ("claude,logs", "--print requires a single-cell agent layout"),
    ] {
        let request = supervised_request(spec, "work");
        let (planned, _warnings) = SupervisedPlan {
            request: &request,
            caller: None,
            lane: None,
            parent_isolation: None,
            machine: &machine,
        }
        .run(dir.path());
        let err = planned.expect_err(spec);
        assert_eq!(err.to_string(), refusal);
    }
}

#[test]
fn a_fire_stamped_print_run_of_more_than_one_agent_meets_the_ordinary_refusal() {
    let dir = tempfile::tempdir().expect("temp dir");
    let mut machine = MachineConfig::default();
    machine.agents.profiles.0.insert(
        "claude-agent".to_owned(),
        configured_profile("claude", None, Some("opus"), None, None),
    );
    let team = |roles: &[&str]| Team {
        keep_warm: None,
        roles: roles
            .iter()
            .map(|role| RoleBinding {
                profile: "claude-agent".to_owned(),
                ..role_binding(role)
            })
            .collect(),
        leader: roles.first().map(|role| (*role).to_owned()),
        layout: None,
        consensus: Vec::new(),
        append_system_prompt_files: Vec::new(),
        stages: Vec::new(),
    };
    machine
        .agents
        .teams
        .0
        .insert("pair".to_owned(), team(&["coder", "reviewer"]));
    machine
        .agents
        .teams
        .0
        .insert("solo".to_owned(), team(&["coder"]));
    let plan = |spec: &str| {
        let mut request = supervised_request(spec, "work");
        request.loop_task = Some("nightly".to_owned());
        request.loop_fire = Some(crate::ids::FireId::new(&crate::ids::TaskId::new()));
        SupervisedPlan {
            request: &request,
            caller: None,
            lane: None,
            parent_isolation: None,
            machine: &machine,
        }
        .run(dir.path())
        .0
    };
    for spec in ["pair", "claude,codex"] {
        let err = plan(spec).expect_err(spec);
        assert_eq!(
            err.to_string(),
            "--print requires a layout with exactly one agent cell"
        );
    }
    let solo = plan("solo").expect("a one-role team runs as a -p run under a fire");
    assert_eq!(solo.team_name.as_deref(), Some("solo"));
}

#[test]
fn an_agent_calls_run_refuses_a_command_or_a_team_seat_in_the_tools_terms() {
    let dir = tempfile::tempdir().expect("temp dir");
    let mut machine = MachineConfig::default();
    machine
        .agents
        .commands
        .0
        .insert("logs".to_owned(), "tail -f run.log".to_owned());
    machine.agents.profiles.0.insert(
        "claude-agent".to_owned(),
        configured_profile("claude", None, Some("opus"), None, None),
    );
    machine.agents.teams.0.insert(
        "pair".to_owned(),
        Team {
            keep_warm: None,
            roles: ["coder", "reviewer"]
                .iter()
                .map(|role| RoleBinding {
                    profile: "claude-agent".to_owned(),
                    ..role_binding(role)
                })
                .collect(),
            leader: Some("coder".to_owned()),
            layout: None,
            consensus: Vec::new(),
            append_system_prompt_files: Vec::new(),
            stages: Vec::new(),
        },
    );
    for (spec, refusal) in [
        ("logs", "`logs` runs no agent; `agent` launches one"),
        ("pair", "`pair` is a team; launch it with `team`"),
        (
            "pair.reviewer",
            "`pair.reviewer` is a seat of team `pair`; with `stay: false` `agent` runs one agent \
             outside any team, so launch it with `stay: true` or launch the team with `team`",
        ),
    ] {
        let mut request = supervised_request(spec, "work");
        request.background = true;
        request.call = Some(crate::harness::call::CallSpec {
            stay: crate::harness::block::Stay::TurnEnd,
            schema: None,
            timeout: None,
        });
        let (planned, _warnings) = SupervisedPlan {
            request: &request,
            caller: None,
            lane: None,
            parent_isolation: None,
            machine: &machine,
        }
        .run(dir.path());
        assert_eq!(planned.expect_err(spec).to_string(), refusal);
    }
    // `rimz agents <team.role> --stay false` runs the seat alone, as `-p --bg` did.
    let mut request = supervised_request("pair.reviewer", "work");
    request.background = true;
    request.team_seat_alone = true;
    request.call = Some(crate::harness::call::CallSpec {
        stay: crate::harness::block::Stay::TurnEnd,
        schema: None,
        timeout: Some(std::time::Duration::from_secs(60)),
    });
    let (planned, _warnings) = SupervisedPlan {
        request: &request,
        caller: None,
        lane: None,
        parent_isolation: None,
        machine: &machine,
    }
    .run(dir.path());
    let planned = planned.expect("the CLI runs a team seat alone");
    assert_eq!(planned.team_name.as_deref(), Some("pair"));
}

#[test]
fn supervised_subagent_is_capped_at_its_sandboxed_parent() {
    use crate::config::Isolation::{Host, Sandbox, Scoped};
    let dir = tempfile::tempdir().expect("temp dir");
    let mut machine = MachineConfig::default();
    machine.subagents.profiles.0.insert(
        "worker".to_owned(),
        Profile {
            isolation: Some(Host),
            ..configured_profile("claude", None, None, None, None)
        },
    );
    let mut request = supervised_request("worker", "work");
    request.subagent = true;
    let caller = crate::agents::AgentState::stub("claude", "parent", AgentStatus::Running);

    let (planned, _warnings) = SupervisedPlan {
        request: &request,
        caller: Some(&caller),
        lane: None,
        parent_isolation: Some(Sandbox),
        machine: &machine,
    }
    .run(dir.path());
    let launch = planned.expect("sandbox-capped subagent");
    assert_eq!(
        launch.clamped,
        Some(ClampSource::ProfileDefault {
            requested: Host,
            parent: Sandbox
        })
    );
    assert_eq!(planned_cell(&launch).launch.isolation, Some(Sandbox));

    let mut explicit = request.clone();
    explicit.isolation = Some(Host);
    let (refused, _) = SupervisedPlan {
        request: &explicit,
        caller: Some(&caller),
        lane: None,
        parent_isolation: Some(Sandbox),
        machine: &machine,
    }
    .run(dir.path());
    let err = refused
        .expect_err("sandbox parent refuses explicit host child")
        .to_string();
    assert!(
        err.contains("sandbox parent") && err.contains("--isolation host"),
        "{err}"
    );

    // A scoped parent neither clamps nor refuses a host child, and leaves no override recorded.
    let (planned, _) = SupervisedPlan {
        request: &request,
        caller: Some(&caller),
        lane: None,
        parent_isolation: Some(Scoped),
        machine: &machine,
    }
    .run(dir.path());
    let launch = planned.expect("scoped parent allows host-default subagent");
    assert_eq!(launch.clamped, None);
    assert_eq!(planned_cell(&launch).launch.isolation, None);

    let (planned, _) = SupervisedPlan {
        request: &explicit,
        caller: Some(&caller),
        lane: None,
        parent_isolation: Some(Scoped),
        machine: &machine,
    }
    .run(dir.path());
    let launch = planned.expect("scoped parent allows explicit host subagent");
    assert_eq!(launch.clamped, None);
    assert_eq!(planned_cell(&launch).launch.isolation, Some(Host));

    // Recorded-override inheritance from a scoped parent still applies when the child passes none.
    let mut recorded_scoped_caller = caller;
    recorded_scoped_caller.isolation = Some(Scoped);
    let (planned, _) = SupervisedPlan {
        request: &request,
        caller: Some(&recorded_scoped_caller),
        lane: None,
        parent_isolation: Some(Scoped),
        machine: &machine,
    }
    .run(dir.path());
    let launch = planned.expect("recorded override still inherits");
    assert_eq!(launch.clamped, None);
    assert_eq!(planned_cell(&launch).launch.isolation, Some(Scoped));
}

#[test]
fn sandbox_parent_caps_a_no_switch_child_without_refusal() {
    let dir = tempfile::tempdir().unwrap();
    let machine = MachineConfig::default();
    let mut request = supervised_request("pi", "work");
    request.subagent = true;
    let caller = crate::agents::AgentState::stub("claude", "parent", AgentStatus::Running);
    let (planned, _) = SupervisedPlan {
        request: &request,
        caller: Some(&caller),
        lane: None,
        parent_isolation: Some(crate::config::Isolation::Sandbox),
        machine: &machine,
    }
    .run(dir.path());
    let launch = planned.expect("sandbox child plan");
    assert_eq!(
        launch.clamped,
        Some(ClampSource::MachinePolicy {
            requested: crate::config::Isolation::Host,
            parent: crate::config::Isolation::Sandbox,
        })
    );
    let cell = planned_cell(&launch);
    assert_eq!(cell.kind.as_str(), "pi");
    assert_eq!(
        cell.launch.isolation,
        Some(crate::config::Isolation::Sandbox)
    );
}

#[test]
fn supervised_permission_cap_renders_and_records_only_the_parent_grant() {
    let dir = tempfile::tempdir().unwrap();
    let mut request = supervised_request("codex", "work");
    request.subagent = true;
    let mut caller = crate::agents::AgentState::stub("claude", "parent", AgentStatus::Running);
    caller.mode = Some(PermissionMode::Ask);
    let machine = MachineConfig::default();
    let (planned, _) = SupervisedPlan {
        request: &request,
        caller: Some(&caller),
        lane: None,
        parent_isolation: None,
        machine: &machine,
    }
    .run(dir.path());
    let launch = planned.unwrap();
    assert_eq!(planned_cell(&launch).launch.mode, Some(PermissionMode::Ask));
    assert_eq!(
        planned_cell(&launch).args,
        crate::agents::find_definition("codex")
            .unwrap()
            .spec()
            .launch
            .permission_args(PermissionMode::Ask)
    );
    assert_eq!(
        launch.permission_clamp,
        Some(PermissionClamp {
            mode: PermissionMode::Ask,
            requested: PermissionMode::Auto,
            source: PermissionClampSource::AutoDefault,
        })
    );
    // Peer and caller-less launches keep the existing auto default.
    for (subagent, caller) in [(false, Some(&caller)), (true, None)] {
        request.subagent = subagent;
        let (planned, _) = SupervisedPlan {
            request: &request,
            caller,
            lane: None,
            parent_isolation: None,
            machine: &machine,
        }
        .run(dir.path());
        let launch = planned.unwrap();
        assert_eq!(
            planned_cell(&launch).launch.mode,
            Some(PermissionMode::Auto)
        );
        assert!(launch.permission_clamp.is_none());
    }
}

#[test]
fn supervised_permission_cap_maps_modes_by_child_kind() {
    use PermissionMode::{Ask, Auto, Plan, Yolo};
    let dir = tempfile::tempdir().unwrap();
    let machine = MachineConfig::default();
    for (parent_kind, parent, child_kind, explicit, expected) in [
        ("claude", Ask, "pi", None, Yolo),
        ("claude", Ask, "pi", Some(Yolo), Yolo),
        ("claude", Plan, "opencode", None, Auto),
        ("claude", Ask, "opencode", Some(Ask), Auto),
        ("opencode", Auto, "claude", None, Auto),
    ] {
        let mut caller =
            crate::agents::AgentState::stub(parent_kind, "parent", AgentStatus::Running);
        caller.mode = Some(parent);
        let mut request = supervised_request(child_kind, "work");
        request.subagent = true;
        request.permission_mode = explicit;
        let (planned, _) = SupervisedPlan {
            request: &request,
            caller: Some(&caller),
            lane: None,
            parent_isolation: None,
            machine: &machine,
        }
        .run(dir.path());
        let launch = planned.unwrap();
        assert_eq!(planned_cell(&launch).launch.mode, Some(expected));
        assert_eq!(
            planned_cell(&launch).args,
            crate::agents::find_definition(child_kind)
                .unwrap()
                .spec()
                .launch
                .permission_args(expected)
        );
        assert_eq!(launch.permission_clamp, None, "{child_kind} under {parent}");
    }
    let mut caller = crate::agents::AgentState::stub("claude", "parent", AgentStatus::Running);
    caller.mode = Some(Auto);
    let mut request = supervised_request("opencode", "work");
    request.subagent = true;
    request.permission_mode = Some(Yolo);
    let (planned, _) = SupervisedPlan {
        request: &request,
        caller: Some(&caller),
        lane: None,
        parent_isolation: None,
        machine: &machine,
    }
    .run(dir.path());
    assert!(
        planned
            .unwrap_err()
            .to_string()
            .contains("requested yolo mode exceeds parent mode auto")
    );
}

#[test]
fn supervised_permission_cap_identifies_profile_and_mode_cell_defaults() {
    let dir = tempfile::tempdir().unwrap();
    let mut machine = MachineConfig::default();
    machine.subagents.profiles.0.insert(
        "worker".into(),
        configured_profile("codex", Some(PermissionMode::Yolo), None, None, None),
    );
    // A virtual mode cell may itself resolve a configured harness base.
    machine.subagents.profiles.0.insert(
        "codex".into(),
        configured_profile("codex", None, None, None, None),
    );
    machine.subagents.profiles.0.insert(
        "claude-yolo".into(),
        configured_profile("codex", Some(PermissionMode::Yolo), None, None, None),
    );
    let caller = crate::agents::AgentState::stub("claude", "parent", AgentStatus::Running);
    for (spec, source) in [
        ("worker", PermissionClampSource::ProfileDefault),
        ("codex-yolo", PermissionClampSource::ModeCell),
        ("claude-yolo", PermissionClampSource::ProfileDefault),
    ] {
        let mut request = supervised_request(spec, "work");
        request.subagent = true;
        let (planned, _) = SupervisedPlan {
            request: &request,
            caller: Some(&caller),
            lane: None,
            parent_isolation: None,
            machine: &machine,
        }
        .run(dir.path());
        let launch = planned.unwrap();
        assert_eq!(
            planned_cell(&launch).launch.mode,
            Some(PermissionMode::Auto)
        );
        assert_eq!(
            launch.permission_clamp,
            Some(PermissionClamp {
                mode: PermissionMode::Auto,
                requested: PermissionMode::Yolo,
                source,
            })
        );
        assert_eq!(
            planned_cell(&launch).args,
            crate::agents::find_definition("codex")
                .unwrap()
                .spec()
                .launch
                .permission_args(PermissionMode::Auto)
        );
    }
}

#[test]
fn supervised_permission_cap_keeps_passthrough_vectors_but_records_unknown() {
    let dir = tempfile::tempdir().unwrap();
    let mut request = supervised_request("codex-yolo", "work");
    request.subagent = true;
    request.passthrough = vec!["--dangerously-bypass-approvals-and-sandbox".into()];
    let mut caller = crate::agents::AgentState::stub("claude", "parent", AgentStatus::Running);
    caller.mode = Some(PermissionMode::Ask);
    let (planned, _) = SupervisedPlan {
        request: &request,
        caller: Some(&caller),
        lane: None,
        parent_isolation: None,
        machine: &MachineConfig::default(),
    }
    .run(dir.path());
    let launch = planned.unwrap();
    assert_eq!(planned_cell(&launch).launch.mode, None);
    let mut expected = crate::agents::find_definition("codex")
        .unwrap()
        .spec()
        .launch
        .permission_args(PermissionMode::Ask);
    expected.extend(request.passthrough.clone());
    assert_eq!(planned_cell(&launch).args, expected);
}

#[test]
fn supervised_yolo_sandbox_note_only_offers_a_possible_host_override() {
    use crate::config::Isolation::{Host, Sandbox, Scoped};
    let dir = tempfile::tempdir().unwrap();
    let mut machine = MachineConfig::default();
    machine.agents.isolation = Scoped;
    let mut request = supervised_request("codex", "work");
    request.subagent = true;
    request.permission_mode = Some(PermissionMode::Yolo);
    let mut caller = crate::agents::AgentState::stub("claude", "parent", AgentStatus::Running);
    caller.mode = Some(PermissionMode::Yolo);
    let cases = [
        (Some(Host), None, true),
        (None, None, true),
        (Some(Scoped), None, true),
        (Some(Host), Some(Host), false),
        (Some(Scoped), Some(Host), false),
        (Some(Sandbox), None, false),
    ];
    let actual: Vec<_> = cases
        .into_iter()
        .map(|(parent_isolation, child_isolation, _)| {
            request.isolation = child_isolation;
            let (planned, _) = SupervisedPlan {
                request: &request,
                caller: Some(&caller),
                lane: None,
                parent_isolation,
                machine: &machine,
            }
            .run(dir.path());
            let launch = planned.unwrap();
            assert_eq!(
                planned_cell(&launch).launch.mode,
                Some(PermissionMode::Yolo)
            );
            assert_eq!(
                planned_cell(&launch).args,
                ["--dangerously-bypass-approvals-and-sandbox"]
            );
            (parent_isolation, child_isolation, launch.yolo_sandbox)
        })
        .collect();
    assert_eq!(actual, cases);
}

#[test]
fn supervised_finalize_refusal_keeps_its_warnings() {
    let dir = tempfile::tempdir().expect("temp dir");
    let mut machine = MachineConfig::default();
    machine.agents.profiles.0.insert(
        "coder".to_owned(),
        Profile {
            code_mode: Some(crate::agents::Toggle::On),
            ..configured_profile("grok", None, None, None, None)
        },
    );
    let mut request = supervised_request("coder", "work");
    request.max_turns = Some(3);
    let (planned, warnings) = SupervisedPlan {
        request: &request,
        caller: None,
        lane: None,
        parent_isolation: None,
        machine: &machine,
    }
    .run(dir.path());
    let err = planned.expect_err("grok rejects max turns");
    assert_eq!(err.to_string(), "grok does not support --max-turns");
    assert_eq!(
        warnings.iter().map(ToString::to_string).collect::<Vec<_>>(),
        ["warning: `coder` code-mode is unsupported on grok; launching without it"]
    );
}

#[test]
fn kind_base_code_mode_on_a_kind_without_it_warns_and_launches_without_it() {
    let base = |agent: &str| Profile {
        kind_base: true,
        code_mode: Some(crate::agents::Toggle::On),
        ..configured_profile(agent, None, None, None, None)
    };
    let profiles = crate::config::ProfilesConfig::from(std::collections::BTreeMap::from([
        ("copilot".into(), base("copilot")),
        ("claude".into(), base("claude")),
        ("codex".into(), base("codex")),
        (
            "worker".into(),
            configured_profile("copilot", None, None, None, None),
        ),
    ]));
    let mut actual = Vec::new();
    for (spec, harness, model) in [
        ("copilot", None, None),
        ("worker", None, None),
        ("worker", Some("claude"), Some("sonnet")),
        ("worker", Some("codex"), Some("gpt-5.4")),
    ] {
        let mut layout = crate::harness::spec::resolve_spec_with_selection(
            Some(spec),
            &profiles,
            &profiles,
            &crate::config::CommandsConfig::default(),
            &crate::config::TeamsConfig::default(),
            crate::config::Selection::default()
                .harness(harness.map(|n| crate::agents::resolve_harness(n).unwrap()))
                .model(model),
        )
        .unwrap();
        let warnings = finalize(&mut layout, &Default::default(), &[]).unwrap();
        let cell = layout.agent_cells().next().unwrap();
        actual.push((
            warnings.iter().map(ToString::to_string).collect::<Vec<_>>(),
            cell.launch.code_mode,
        ));
    }
    assert_eq!(
        actual,
        [
            (
                vec![
                    "warning: `copilot` code-mode is unsupported on copilot; launching without it"
                        .to_owned()
                ],
                None
            ),
            (
                vec![
                    "warning: `worker` code-mode is unsupported on copilot; launching without it"
                        .to_owned()
                ],
                None
            ),
            (Vec::new(), Some(true)),
            (Vec::new(), Some(true)),
        ]
    );
}

#[test]
fn harness_pin_and_model_routing_through_supervised_entry() {
    let root = tempfile::tempdir().unwrap();
    std::fs::create_dir(root.path().join("agents")).unwrap();
    std::fs::create_dir(root.path().join("subagents")).unwrap();
    for (rel, content) in [
        (
            "agents/claude.md",
            "---\ndescription: Claude base\n---\nClaude house.",
        ),
        (
            "agents/codex.md",
            "---\ndescription: Codex base\n---\nCodex house.",
        ),
        (
            "agents/antigravity.md",
            "---\ndescription: Antigravity base\n---\nAntigravity house.",
        ),
        (
            "agents/opencode.md",
            "---\ndescription: OpenCode base\n---\nOpenCode house.",
        ),
        (
            "agents/tiered_worker.md",
            "---\ndescription: Tiered worker\nharness: claude\ntier: senior\neffort: medium\n\
             tools: [Bash]\n---\nWorker craft.",
        ),
        (
            "subagents/advisor.md",
            "---\ndescription: Advisor\nharness: antigravity\nmodel: neon\neffort: high\n\
             fast: on\nisolation: sandbox\ntools: [Read, Grep]\n---\nAdvisor craft.",
        ),
        (
            "subagents/explorer.md",
            "---\ndescription: Explorer\nharness: claude\nmodel: sonnet\neffort: medium\n\
             tools: [Read, Grep]\n---\nExplorer craft.",
        ),
        (
            "subagents/finder.md",
            "---\ndescription: Finder\nharness: codex\nmodel: astra\neffort: low\n\
             tools: [Read, Grep]\n---\nFinder craft.",
        ),
    ] {
        std::fs::write(root.path().join(rel), content).unwrap();
    }
    let mut machine = MachineConfig::default();
    let definitions = crate::config::definitions::load(
        root.path(),
        crate::config::definitions::SkillCheck::Skip,
        &machine.agents.commands,
        &root.path().join("config.toml"),
        &machine.tiers,
        None,
    );
    assert!(definitions.errors.is_empty(), "{:?}", definitions.errors);
    machine.agents.profiles = definitions.agent_profiles;
    machine.subagents.profiles = definitions.subagent_profiles;

    let plan_sub = |spec: &str, harness: Option<&str>, model: Option<&str>| {
        let mut request = supervised_request(spec, "Advise.");
        request.subagent = true;
        request.harness = harness.map(|n| crate::agents::resolve_harness(n).unwrap());
        request.model = model.map(str::to_owned);
        SupervisedPlan {
            request: &request,
            caller: None,
            lane: None,
            parent_isolation: None,
            machine: &machine,
        }
        .run(root.path())
    };

    // advisor (model: neon) + --harness codex alone refuses with profile facts (no --tier/--model
    // flag spelling in tool terms).
    let (codex_refused, _) = plan_sub("advisor", Some("codex"), None);
    let err = codex_refused
        .expect_err("advisor --harness codex without model must refuse")
        .to_string();
    assert!(
        err.contains("Subagent profile `advisor` runs `neon`, an Antigravity model")
            && err.contains("`harness` alone does not change the model"),
        "expected advisor needs-model refusal, got: {err}"
    );

    // advisor + --harness codex --model astra succeeds and records codex.
    let (codex_ok, codex_warnings) = plan_sub("advisor", Some("codex"), Some("astra"));
    let codex_ok = codex_ok.expect("advisor --harness codex --model astra");
    let codex_cell = planned_cell(&codex_ok);
    assert_eq!(codex_cell.kind.as_str(), "codex");
    assert_eq!(codex_cell.launch.model.as_deref(), Some("astra"));
    assert_eq!(codex_cell.launch.fast, Some(true));
    assert_eq!(codex_cell.launch.effort.as_deref(), Some("high"));
    let codex_record = codex_cell.launch.record.as_ref().unwrap();
    assert_eq!(codex_record.harness.as_deref(), Some("codex"));
    assert_eq!(codex_record.agent, None);
    assert!(codex_warnings.is_empty(), "{codex_warnings:?}");

    // explorer (model: sonnet) + --harness opencode alone refuses; pairing with --model sonnet
    // succeeds and records opencode.
    let (oc_alone, _) = plan_sub("explorer", Some("opencode"), None);
    assert!(
        oc_alone
            .expect_err("explorer --harness opencode alone must refuse")
            .to_string()
            .contains("Subagent profile `explorer` runs `sonnet`, a Claude model")
    );
    let (oc, oc_warnings) = plan_sub("explorer", Some("opencode"), Some("sonnet"));
    let oc = oc.expect("explorer --harness opencode --model sonnet");
    let oc_cell = planned_cell(&oc);
    assert_eq!(oc_cell.kind.as_str(), "opencode");
    assert_eq!(oc_cell.launch.model.as_deref(), Some("sonnet"));
    let oc_record = oc_cell.launch.record.as_ref().unwrap();
    assert_eq!(oc_record.harness.as_deref(), Some("opencode"));
    assert_eq!(oc_record.agent, None);
    assert!(
        oc_warnings.iter().all(|warning| matches!(
            warning,
            LaunchFinalizeWarning::CellNotice {
                notice: crate::harness::spec::CellNotice::ToolsNotApplied,
                ..
            }
        )),
        "{oc_warnings:?}"
    );

    // finder --model neon builds antigravity even outside the tier table.
    let (finder_neon, _) = plan_sub("finder", None, Some("neon"));
    let finder_neon = finder_neon.expect("finder --model neon");
    let finder_cell = planned_cell(&finder_neon);
    assert_eq!(finder_cell.kind.as_str(), "antigravity");
    assert_eq!(finder_cell.launch.model.as_deref(), Some("neon"));
    assert_eq!(finder_cell.launch.effort.as_deref(), Some("low"));
    assert!(
        finder_cell
            .system_prompt_file
            .as_ref()
            .unwrap()
            .origin()
            .ends_with("agents/antigravity.md")
    );

    // Tiered profile + --harness codex alone refuses; passing --tier senior alongside --harness
    // codex keeps tier, pins codex, and records harness: codex.
    let mut tier_req = supervised_request("tiered_worker", "Work.");
    tier_req.harness = Some(crate::agents::resolve_harness("codex").unwrap());
    let (tier_alone, _) = SupervisedPlan {
        request: &tier_req,
        caller: None,
        lane: None,
        parent_isolation: None,
        machine: &machine,
    }
    .run(root.path());
    assert!(
        tier_alone
            .expect_err("tiered_worker --harness codex alone must refuse")
            .to_string()
            .contains("Agent profile `tiered_worker` runs the senior tier")
    );
    tier_req.tier = Some(crate::config::tiers::ModelTier::Senior);
    let (tiered_codex, _) = SupervisedPlan {
        request: &tier_req,
        caller: None,
        lane: None,
        parent_isolation: None,
        machine: &machine,
    }
    .run(root.path());
    let tiered_codex = tiered_codex.unwrap();
    let tc_cell = planned_cell(&tiered_codex);
    assert_eq!(tc_cell.kind.as_str(), "codex");
    assert!(tc_cell.launch.tier.is_some());
    let tc_record = tc_cell.launch.record.as_ref().unwrap();
    assert_eq!(tc_record.harness.as_deref(), Some("codex"));
    assert_eq!(tc_record.agent, None);

    // Cross-provider --harness + --model refuses.
    let (mismatch, _) = plan_sub("advisor", Some("codex"), Some("neon"));
    let mismatch_err = mismatch
        .expect_err("cross-provider --harness + --model must refuse")
        .to_string();
    assert!(
        mismatch_err.contains("codex") && mismatch_err.contains("neon"),
        "{mismatch_err}"
    );

    // Without an antigravity base, --model M outside the tier table takes the built-in one.
    std::fs::remove_file(root.path().join("agents/antigravity.md")).unwrap();
    let defs_no_agy = crate::config::definitions::load(
        root.path(),
        crate::config::definitions::SkillCheck::Skip,
        &machine.agents.commands,
        &root.path().join("config.toml"),
        &machine.tiers,
        None,
    );
    let mut machine_no_agy = MachineConfig::default();
    machine_no_agy.agents.profiles = defs_no_agy.agent_profiles;
    machine_no_agy.subagents.profiles = defs_no_agy.subagent_profiles;
    let mut no_agy_req = supervised_request("finder", "Find.");
    no_agy_req.subagent = true;
    no_agy_req.model = Some("neon".into());
    let (no_agy, _) = SupervisedPlan {
        request: &no_agy_req,
        caller: None,
        lane: None,
        parent_isolation: None,
        machine: &machine_no_agy,
    }
    .run(root.path());
    let no_agy = no_agy.expect("--model onto the built-in antigravity base launches");
    assert_eq!(
        planned_cell(&no_agy)
            .system_prompt_file
            .as_ref()
            .map(|source| source.origin()),
        Some(Path::new("built-in harness base antigravity"))
    );
}

/// The finalized launch of `spec` over definitions under `root`, which ships no harness base of
/// its own, and the system prompt that launch composes.
fn built_in_base_launch(
    root: &Path,
    spec: &str,
    preset: &crate::agents::LaunchPreset,
) -> std::result::Result<(AgentCell, Option<String>), LaunchFinalizeError> {
    let loaded = crate::config::definitions::load(
        root,
        crate::config::definitions::SkillCheck::Skip,
        &Default::default(),
        &root.join("config.toml"),
        &Default::default(),
        None,
    );
    assert!(loaded.errors.is_empty(), "{:?}", loaded.errors);
    let mut layout = crate::harness::spec::resolve_spec_with_selection(
        Some(spec),
        &loaded.agent_profiles,
        &loaded.agent_profiles,
        &Default::default(),
        &loaded.teams,
        crate::config::Selection::default(),
    )
    .unwrap();
    finalize(&mut layout, preset, &[])?;
    let cell = layout.agent_cells().next().unwrap().clone();
    // Shell, as a launch that serves no blackboard tools composes it.
    let composed = crate::harness::prompt_compose::read_system_prompt(
        &cell.kind,
        &SystemPromptSources::from_cell(&cell),
        crate::harness::team_prompt::BoardWrites::Shell,
    )
    .unwrap();
    Ok((cell, composed))
}

#[test]
fn a_minimax_definition_and_seat_on_the_built_in_base_send_only_their_own_prompt_text() {
    let root = tempfile::tempdir().unwrap();
    std::fs::create_dir_all(root.path().join("agents")).unwrap();
    std::fs::create_dir_all(root.path().join("teams")).unwrap();
    std::fs::write(
        root.path().join("agents/mm.md"),
        "---\ndescription: Probe.\nharness: minimax\n---\nCraft.",
    )
    .unwrap();
    std::fs::write(
        root.path().join("teams/probe.md"),
        "---\ndescription: Probe.\nleader: lead\nstages: [Plan, Review]\nroles:\n  - profile: mm\n    \
         role: lead\n    owns: [Plan]\n  - profile: mm\n    role: judge\n    owns: [Review]\n---\n\
         Pipeline.",
    )
    .unwrap();
    let (cell, composed) = built_in_base_launch(root.path(), "mm", &Default::default())
        .expect("a crafted minimax definition on the built-in base launches");
    assert!(cell.tools.is_none(), "the provider's own tools apply");
    assert_eq!(composed.as_deref(), Some("Craft.\n"));
    let (seat, composed) = built_in_base_launch(root.path(), "probe", &Default::default())
        .expect("a minimax seat on the built-in base launches");
    assert!(seat.team_prompt.is_some(), "the seat takes its team layer");
    let composed = composed.unwrap();
    assert!(
        composed.starts_with("Craft.\n\n") && composed.ends_with("\nPipeline.\n"),
        "{composed}"
    );
}

#[test]
fn a_launch_prompt_file_composes_onto_the_built_in_body_of_a_bodyless_definition() {
    let root = tempfile::tempdir().unwrap();
    std::fs::create_dir_all(root.path().join("agents")).unwrap();
    std::fs::write(
        root.path().join("agents/worker.md"),
        "---\ndescription: Probe.\nharness: claude\n---\n",
    )
    .unwrap();
    let extra = root.path().join("extra.md");
    std::fs::write(&extra, "Extra.").unwrap();
    let embedded = std::fs::read_to_string(
        Path::new(env!("CARGO_MANIFEST_DIR")).join("src/config/definitions/builtin/claude.md"),
    )
    .unwrap();
    let body = embedded.split_once("\n---\n").unwrap().1.trim();
    let preset = crate::agents::LaunchPreset {
        append_system_prompt_files: vec![extra],
        ..Default::default()
    };
    let (_, composed) = built_in_base_launch(root.path(), "worker", &preset)
        .expect("a prompt flag on a bodyless built-in definition launches");
    assert_eq!(composed, Some(format!("{body}\n\nExtra.\n")));
    let (cell, composed) = built_in_base_launch(root.path(), "worker", &Default::default())
        .expect("the bodyless definition launches without the flag");
    assert_eq!((cell.system_prompt_file, composed), (None, None));
}

#[test]
fn model_inherit_supervised_launch_rules() {
    let root = tempfile::tempdir().unwrap();
    std::fs::create_dir_all(root.path().join("agents")).unwrap();
    std::fs::create_dir_all(root.path().join("subagents")).unwrap();
    std::fs::write(
        root.path().join("agents/claude.md"),
        "---\ndescription: Claude base.\nmodel: sonnet\ntools: [Read]\n---\nClaude base.",
    )
    .unwrap();
    std::fs::write(
        root.path().join("agents/codex.md"),
        "---\ndescription: Codex base.\n---\nCodex base.",
    )
    .unwrap();
    std::fs::write(
        root.path().join("subagents/general.md"),
        "---\ndescription: General.\nmodel: inherit\neffort: low\ncapabilities: [read]\n---\nGeneral worker.",
    )
    .unwrap();
    std::fs::write(
        root.path().join("subagents/default_effort.md"),
        "---\ndescription: Default effort.\nmodel: inherit\ncapabilities: [read]\n---\nDefault effort worker.",
    )
    .unwrap();
    std::fs::write(
        root.path().join("subagents/pinned_claude.md"),
        "---\ndescription: Pinned claude.\nharness: claude\nmodel: inherit\n---\nPinned worker.",
    )
    .unwrap();
    std::fs::write(
        root.path().join("subagents/pinned_codex.md"),
        "---\ndescription: Pinned codex.\nharness: codex\nmodel: inherit\ncapabilities: [read]\n---\nPinned codex.",
    )
    .unwrap();
    let machine =
        MachineConfig::parse_text(&root.path().join("config.toml"), "", root.path()).unwrap();

    let run = |request: &crate::harness::run::SupervisedRunRequest,
               caller: Option<&crate::agents::AgentState>| {
        SupervisedPlan {
            request,
            caller,
            lane: None,
            parent_isolation: Some(crate::config::Isolation::Host),
            machine: &machine,
        }
        .run(root.path())
        .0
    };

    // Rule 1 + Rule 7: sidecar `/model` switch carries to child, effort stays profile's own,
    // record holds resolved model and no agent override.
    let mut claude_parent = crate::testkit::agent_state("claude", "p1", Timestamp::UNIX_EPOCH);
    claude_parent.model = Some("claude-opus-4-8".to_owned());
    claude_parent.attach_context(Some(crate::agents::AgentContext {
        model_id: Some("claude-sonnet-4-6".to_owned()),
        effort: Some("xhigh".to_owned()),
        ..crate::agents::AgentContext::new("claude", Timestamp::UNIX_EPOCH)
    }));
    let subagent_req = |spec: &str| {
        crate::harness::run::SupervisedRunRequest::subagent(spec.to_owned(), "check".to_owned())
    };
    let req = subagent_req("general");
    let planned = run(&req, Some(&claude_parent)).expect("rule 1");
    let cell = planned_cell(&planned);
    assert_eq!(cell.kind.as_str(), "claude");
    assert_eq!(cell.launch.model.as_deref(), Some("claude-sonnet-4-6"));
    assert_eq!(cell.launch.effort.as_deref(), Some("low"));
    assert!(
        !cell.args.iter().any(|arg| arg == "inherit"),
        "{:?}",
        cell.args
    );
    let record = cell.launch.record.as_ref().expect("record");
    assert_eq!(record.model.as_deref(), Some("claude-sonnet-4-6"));
    assert_eq!(record.effort.as_deref(), Some("low"));
    assert_eq!(record.agent, None);

    // Rule 7: absent effort takes the final kind's default (claude default is xhigh).
    let req_def = subagent_req("default_effort");
    let planned_def = run(&req_def, Some(&claude_parent)).expect("rule 7 default effort");
    assert_eq!(
        planned_cell(&planned_def).launch.effort.as_deref(),
        Some("xhigh")
    );

    // Plan bullet 4 + Rule 1: Pi parent on an Anthropic model stays on Pi with provider/model.
    let mut pi_parent = crate::testkit::agent_state("pi", "p-pi", Timestamp::UNIX_EPOCH);
    pi_parent.attach_context(Some(crate::agents::AgentContext {
        model_id: Some("claude-opus-4-6".to_owned()),
        model_provider: Some("anthropic".to_owned()),
        sub_provider: Some("anthropic".to_owned()),
        ..crate::agents::AgentContext::new("pi", Timestamp::UNIX_EPOCH)
    }));
    let planned_pi = run(&req, Some(&pi_parent)).expect("pi parent inherits");
    let cell_pi = planned_cell(&planned_pi);
    assert_eq!(cell_pi.kind.as_str(), "pi");
    assert_eq!(
        cell_pi.launch.model.as_deref(),
        Some("anthropic/claude-opus-4-6")
    );

    // Rule 2: pinned same-kind inherits parent's current model.
    let req_pinned = subagent_req("pinned_claude");
    let planned_pinned = run(&req_pinned, Some(&claude_parent)).expect("rule 2");
    assert_eq!(planned_cell(&planned_pinned).kind.as_str(), "claude");
    assert_eq!(
        planned_cell(&planned_pinned).launch.model.as_deref(),
        Some("claude-sonnet-4-6")
    );

    // Rule 3: parent with no model held uses Model::FromBase (claude base sets sonnet; codex has
    // none).
    let claude_empty = crate::testkit::agent_state("claude", "p-empty", Timestamp::UNIX_EPOCH);
    let planned_empty = run(&req, Some(&claude_empty)).expect("rule 3 claude base");
    assert_eq!(planned_cell(&planned_empty).kind.as_str(), "claude");
    assert_eq!(
        planned_cell(&planned_empty).launch.model.as_deref(),
        Some("sonnet")
    );
    let codex_empty = crate::testkit::agent_state("codex", "p-codex", Timestamp::UNIX_EPOCH);
    let planned_codex_empty = run(&req, Some(&codex_empty)).expect("rule 3 codex no base");
    assert_eq!(planned_cell(&planned_codex_empty).kind.as_str(), "codex");

    // Rule 4: pinned mismatched kind refuses; launch-time --harness mismatched kind refuses.
    let req_mismatch = subagent_req("pinned_codex");
    let err_pinned = run(&req_mismatch, Some(&claude_parent))
        .expect_err("rule 4 pinned mismatch")
        .to_string();
    assert!(
        err_pinned.contains("codex") && err_pinned.contains("claude"),
        "{err_pinned}"
    );

    // Rule 4: launch-time --harness alone refuses on `model: inherit` (even for model-client `pi`
    // or same-kind `pi`), naming that `general` inherits your model; pairing harness + explicit
    // model launches or refuses on compatibility.
    for (parent, harness) in [
        (&claude_parent, "codex"),
        (&claude_parent, "pi"),
        (&pi_parent, "codex"),
        (&pi_parent, "pi"),
    ] {
        let mut req_harness = subagent_req("general");
        req_harness.harness = Some(crate::agents::resolve_harness(harness).unwrap());
        let err_harness = run(&req_harness, Some(parent))
            .expect_err("harness alone on model: inherit must refuse")
            .to_string();
        assert!(
            err_harness.contains("Subagent profile `general` inherits your model"),
            "{harness}: {err_harness}"
        );
    }

    let mut req_claude_to_pi = subagent_req("general");
    req_claude_to_pi.harness = Some(crate::agents::resolve_harness("pi").unwrap());
    req_claude_to_pi.model = Some("claude-sonnet-4-6".to_owned());
    let planned_claude_to_pi = run(&req_claude_to_pi, Some(&claude_parent))
        .expect("Claude parent + --harness pi --model claude-sonnet-4-6 launches");
    assert_eq!(planned_cell(&planned_claude_to_pi).kind.as_str(), "pi");
    assert_eq!(
        planned_cell(&planned_claude_to_pi).launch.model.as_deref(),
        Some("claude-sonnet-4-6")
    );

    let mut req_incompat = subagent_req("general");
    req_incompat.harness = Some(crate::agents::resolve_harness("codex").unwrap());
    req_incompat.model = Some("claude-opus-4-6".to_owned());
    let err_incompat = run(&req_incompat, Some(&pi_parent))
        .expect_err("--harness codex --model claude-opus-4-6 must refuse")
        .to_string();
    assert!(
        err_incompat.contains("`claude-opus-4-6` is a Claude model")
            && err_incompat.contains("harness `codex` cannot run it"),
        "{err_incompat}"
    );

    // Rule 5: explicit launch-time model wins over inherit.
    let mut req_override = subagent_req("general");
    req_override.model = Some("gpt-5.5".to_owned());
    let planned_override = run(&req_override, Some(&claude_parent)).expect("rule 5");
    assert_eq!(planned_cell(&planned_override).kind.as_str(), "codex");
    assert_eq!(
        planned_cell(&planned_override).launch.model.as_deref(),
        Some("gpt-5.5")
    );

    // Rule 6: top-level `--subagent-profile` (even with a peer caller!) has no parent.
    let mut top_pinned = supervised_request("pinned_claude", "check");
    top_pinned.subagent_profile = true;
    let planned_top = run(&top_pinned, Some(&claude_parent)).expect("rule 6 pinned no parent");
    assert_eq!(planned_cell(&planned_top).kind.as_str(), "claude");
    // Takes harness base model (sonnet), NOT the peer caller's claude-sonnet-4-6!
    assert_eq!(
        planned_cell(&planned_top).launch.model.as_deref(),
        Some("sonnet")
    );
    assert!(
        !planned_cell(&planned_top)
            .args
            .iter()
            .any(|arg| arg == "inherit")
    );

    let mut top_kindless = supervised_request("general", "check");
    top_kindless.subagent_profile = true;
    let err_top = run(&top_kindless, Some(&claude_parent))
        .expect_err("rule 6 kindless no parent refuses")
        .to_string();
    assert!(
        err_top.contains("pass `--model`") && !err_top.contains("--tier"),
        "{err_top}"
    );

    top_kindless.harness = Some(crate::agents::resolve_harness("claude").unwrap());
    let err_top_harness_alone = run(&top_kindless, None)
        .expect_err("rule 6 kindless with --harness alone refuses")
        .to_string();
    assert!(
        err_top_harness_alone.contains("Subagent profile `general` inherits your model"),
        "{err_top_harness_alone}"
    );
    top_kindless.model = Some("sonnet".to_owned());
    let planned_top_harness =
        run(&top_kindless, None).expect("rule 6 kindless with --harness + --model");
    assert_eq!(planned_cell(&planned_top_harness).kind.as_str(), "claude");
    assert_eq!(
        planned_cell(&planned_top_harness).launch.model.as_deref(),
        Some("sonnet")
    );

    // Rule 10 (B4): unopted parent holding no model runs on its harness base; holding a model
    // refuses.
    let mut agy_parent = crate::testkit::agent_state("antigravity", "p-agy", Timestamp::UNIX_EPOCH);
    let planned_agy_empty = run(&req, Some(&agy_parent)).expect("unopted parent with no model");
    assert_eq!(
        planned_cell(&planned_agy_empty).kind.as_str(),
        "antigravity"
    );
    agy_parent.model = Some("Gemini 4 Neon".to_owned());
    let err_agy = run(&req, Some(&agy_parent))
        .expect_err("rule 10 unsupported parent holding a model refuses")
        .to_string();
    assert!(
        err_agy.contains("antigravity") && err_agy.contains("model"),
        "{err_agy}"
    );

    // Rule 11: launch-time --model inherit refuses.
    let mut req_flag_inherit = subagent_req("pinned_claude");
    req_flag_inherit.model = Some("inherit".to_owned());
    let err_flag = run(&req_flag_inherit, Some(&claude_parent))
        .expect_err("rule 11 --model inherit refuses")
        .to_string();
    assert!(err_flag.contains("not a launch model"), "{err_flag}");
}

#[test]
fn resolve_launch_embedded_admission_controls_spec() {
    let root = tempfile::tempdir().unwrap();
    for (rel, body) in [
        (
            "agents/claude.md",
            "---\ndescription: Claude base\n---\nBase.",
        ),
        ("workflows/land/workflow.js", ""),
        (
            "workflows/land/agents/x.md",
            "---\ndescription: Land X\nharness: claude\ntools: [Read]\n---\nLand.",
        ),
        (
            "workflows/land/subagents/helper.md",
            "---\ndescription: Land helper\nharness: claude\ntools: [Read]\n---\nHelp.",
        ),
        ("workflows/other/workflow.js", ""),
        (
            "workflows/other/agents/x.md",
            "---\ndescription: Other X\nharness: claude\ntools: [Read]\n---\nOther.",
        ),
        (
            "workflows/other/subagents/helper.md",
            "---\ndescription: Other helper\nharness: claude\ntools: [Read]\n---\nHelp.",
        ),
    ] {
        let path = root.path().join(rel);
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(path, body).unwrap();
    }
    let machine =
        crate::config::MachineConfig::parse_text(&root.path().join("config.toml"), "", root.path())
            .unwrap();
    let launch =
        crate::config::effective::load_with_roots(&machine, root.path(), root.path()).unwrap();
    let commands = &machine.agents.commands;
    let selection = crate::config::Selection::default();

    // `None` refuses `land~x` as spec and in multi-cell spec.
    for spec in [Some("land~x"), Some("claude, land~x")] {
        let err = super::resolve_launch(
            &launch,
            crate::config::effective::ProfileScope::Agents,
            commands,
            spec,
            &selection,
            EmbeddedAdmission::None,
        )
        .unwrap_err()
        .to_string();
        assert!(
            err.contains("land~x") && err.contains("land") && err.contains("only"),
            "spec={spec:?}: {err}"
        );
    }

    // `Workflow("land")` admits `land~x` and `land~x-fast`, and refuses `other~x`.
    assert!(
        super::resolve_launch(
            &launch,
            crate::config::effective::ProfileScope::Agents,
            commands,
            Some("land~x"),
            &selection,
            EmbeddedAdmission::Workflow("land"),
        )
        .is_ok()
    );
    assert!(
        super::resolve_launch(
            &launch,
            crate::config::effective::ProfileScope::Agents,
            commands,
            Some("land~x-fast"),
            &selection,
            EmbeddedAdmission::Workflow("land"),
        )
        .is_ok()
    );
    let err = super::resolve_launch(
        &launch,
        crate::config::effective::ProfileScope::Agents,
        commands,
        Some("other~x"),
        &selection,
        EmbeddedAdmission::Workflow("land"),
    )
    .unwrap_err()
    .to_string();
    assert!(
        err.contains("other~x") && err.contains("other") && err.contains("only"),
        "{err}"
    );

    // `Any` admits both `land~x` and `other~x`.
    for spec in ["land~x", "other~x"] {
        assert!(
            super::resolve_launch(
                &launch,
                crate::config::effective::ProfileScope::Agents,
                commands,
                Some(spec),
                &selection,
                EmbeddedAdmission::Any,
            )
            .is_ok(),
            "{spec}"
        );
    }

    // `check_subagent_profile_spec` enforces the same admission values.
    let err = check_subagent_profile_spec(
        &launch,
        commands,
        Some("land~helper"),
        EmbeddedAdmission::None,
    )
    .unwrap_err()
    .to_string();
    assert!(err.contains("land~helper") && err.contains("land"), "{err}");
    assert!(
        check_subagent_profile_spec(
            &launch,
            commands,
            Some("land~helper"),
            EmbeddedAdmission::Workflow("land"),
        )
        .is_ok()
    );
    assert!(
        check_subagent_profile_spec(
            &launch,
            commands,
            Some("other~helper"),
            EmbeddedAdmission::Workflow("land"),
        )
        .is_err()
    );
    assert!(
        check_subagent_profile_spec(
            &launch,
            commands,
            Some("other~helper"),
            EmbeddedAdmission::Any,
        )
        .is_ok()
    );
}

#[test]
fn repo_key_admission_and_doorway_qualification() {
    let root = tempfile::tempdir().unwrap();
    let mut machine = crate::config::MachineConfig::default();
    let claude_profile = crate::config::Profile {
        agent: "claude".to_owned(),
        ..Default::default()
    };
    let codex_profile = crate::config::Profile {
        agent: "codex".to_owned(),
        ..Default::default()
    };
    machine
        .agents
        .profiles
        .0
        .insert("shared".to_owned(), claude_profile.clone());
    machine
        .subagents
        .profiles
        .0
        .insert("finder".to_owned(), claude_profile);
    let mut launch =
        crate::config::effective::load_with_roots(&machine, root.path(), root.path()).unwrap();
    launch
        .profiles
        .0
        .insert("~shared".to_owned(), codex_profile.clone());
    launch
        .subagent_profiles
        .0
        .insert("~finder".to_owned(), codex_profile);
    let commands = &machine.agents.commands;
    let selection = crate::config::Selection::default();

    for admission in [EmbeddedAdmission::None, EmbeddedAdmission::Machine] {
        for spec in ["~shared", "claude, ~shared"] {
            let err = super::resolve_launch(
                &launch,
                crate::config::effective::ProfileScope::Agents,
                commands,
                Some(spec),
                &selection,
                admission,
            )
            .unwrap_err()
            .to_string();
            assert!(err.contains("~shared"), "{admission:?} {spec}: {err}");
        }
    }

    let doorway = super::resolve_launch(
        &launch,
        crate::config::effective::ProfileScope::Agents,
        commands,
        Some("shared"),
        &selection,
        EmbeddedAdmission::None,
    )
    .unwrap();
    let doorway_cell = doorway.layout.agent_cells().next().unwrap();
    assert_eq!(doorway_cell.launch.profile.as_deref(), Some("~shared"));
    assert_eq!(doorway_cell.kind.as_str(), "codex");

    for admission in [EmbeddedAdmission::Machine, EmbeddedAdmission::Any] {
        let resolved = super::resolve_launch(
            &launch,
            crate::config::effective::ProfileScope::Agents,
            commands,
            Some("shared"),
            &selection,
            admission,
        )
        .unwrap();
        let cell = resolved.layout.agent_cells().next().unwrap();
        assert_eq!(
            cell.launch.profile.as_deref(),
            Some("shared"),
            "{admission:?}"
        );
        assert_eq!(cell.kind.as_str(), "claude", "{admission:?}");
    }

    let replayed = super::resolve_launch(
        &launch,
        crate::config::effective::ProfileScope::Agents,
        commands,
        Some("~shared"),
        &selection,
        EmbeddedAdmission::Any,
    )
    .unwrap();
    let replayed_cell = replayed.layout.agent_cells().next().unwrap();
    assert_eq!(replayed_cell.launch.profile.as_deref(), Some("~shared"));
    assert_eq!(replayed_cell.kind.as_str(), "codex");

    assert!(
        check_subagent_profile_spec(&launch, commands, Some("finder"), EmbeddedAdmission::None,)
            .is_ok()
    );
    assert!(
        check_subagent_profile_spec(&launch, commands, Some("~finder"), EmbeddedAdmission::None,)
            .is_err()
    );
}

#[test]
fn stray_file_or_unreadable_workflow_tree_never_blocks_shared_launches() {
    let home = tempfile::tempdir().unwrap();
    let project = tempfile::tempdir().unwrap();
    std::fs::create_dir_all(home.path().join("agents")).unwrap();
    std::fs::write(
        home.path().join("agents/planner.md"),
        "---\ndescription: Shared planner\nharness: claude\n---\nPlan.\n",
    )
    .unwrap();
    std::fs::create_dir_all(home.path().join("workflows/foo")).unwrap();
    std::fs::write(home.path().join("workflows/foo/workflow.js"), "").unwrap();
    // A regular file named `agents` inside a workflow folder reads as no tree.
    std::fs::write(home.path().join("workflows/foo/agents"), "notes").unwrap();

    let machine =
        MachineConfig::parse_text(&home.path().join("config.toml"), "", home.path()).unwrap();
    assert!(
        machine.notices.definition_errors.is_empty(),
        "stray regular file should read as no tree: {:?}",
        machine.notices.definition_errors
    );
    let launch = effective_launch(&machine, project.path());
    resolve_launch(&launch, &machine.agents.commands, Some("planner"), None)
        .expect("stray workflows/foo/agents file must not block shared launch");

    #[cfg(unix)]
    {
        let bar = home.path().join("workflows/bar");
        std::fs::create_dir_all(&bar).unwrap();
        std::fs::write(bar.join("workflow.js"), "").unwrap();
        // A symlink loop makes `metadata(&tree_dir)` fail with ELOOP even as root.
        let blocked = bar.join("agents");
        std::os::unix::fs::symlink("agents", &blocked).unwrap();
        let machine =
            MachineConfig::parse_text(&home.path().join("config.toml"), "", home.path()).unwrap();

        let err = machine
            .notices
            .definition_errors
            .iter()
            .find(|error| error.path == blocked)
            .unwrap_or_else(|| {
                panic!(
                    "expected read error for {}; errors: {:?}",
                    blocked.display(),
                    machine.notices.definition_errors
                )
            });
        assert_ne!(
            err.cause,
            crate::config::definitions::DefinitionCause::PackProblem,
            "home workflow error must not be tagged PackProblem"
        );
        let launch = effective_launch(&machine, project.path());
        resolve_launch(&launch, &machine.agents.commands, Some("planner"), None)
            .expect("unreadable workflow agents/ dir must not block shared launch");
    }

    // A regular file at `workflows/` makes `read_dir` fail with ENOTDIR even as root.
    let workflows_dir = home.path().join("workflows");
    std::fs::remove_dir_all(&workflows_dir).unwrap();
    std::fs::write(&workflows_dir, "not a directory").unwrap();
    let machine =
        MachineConfig::parse_text(&home.path().join("config.toml"), "", home.path()).unwrap();

    let err = machine
        .notices
        .definition_errors
        .iter()
        .find(|error| error.path == workflows_dir)
        .unwrap_or_else(|| {
            panic!(
                "expected read error for {}; errors: {:?}",
                workflows_dir.display(),
                machine.notices.definition_errors
            )
        });
    assert_ne!(
        err.cause,
        crate::config::definitions::DefinitionCause::PackProblem,
        "home workflows/ dir error must not be tagged PackProblem"
    );
    let launch = effective_launch(&machine, project.path());
    resolve_launch(&launch, &machine.agents.commands, Some("planner"), None)
        .expect("unreadable home workflows/ dir must not block shared launch");
}

#[test]
fn harness_pin_refuses_incompatible_model_on_solo_team_role_and_raw_passthrough() {
    let dir = tempfile::tempdir().unwrap();
    std::fs::create_dir(dir.path().join("agents")).unwrap();
    std::fs::create_dir(dir.path().join("teams")).unwrap();
    std::fs::write(
        dir.path().join("agents/claude_worker.md"),
        "---\ndescription: Claude worker\nmodel: opus\ntools: [Read]\n---\nWork.\n",
    )
    .unwrap();
    std::fs::write(
        dir.path().join("agents/codex_worker.md"),
        "---\ndescription: Codex worker\nmodel: gpt-5\ntools: [Read]\n---\nWork.\n",
    )
    .unwrap();
    std::fs::write(
        dir.path().join("teams/mix.md"),
        "---\ndescription: Mix\nleader: lead\nstages: [Work]\nroles:\n  - role: lead\n    profile: claude_worker\n    owns: [Work]\n  - role: coder\n    profile: codex_worker\n---\nMix.\n",
    )
    .unwrap();
    let machine =
        MachineConfig::parse_text(&dir.path().join("config.toml"), "", dir.path()).unwrap();
    let launch = effective_launch(&machine, dir.path());
    let codex = crate::agents::find_runtime("codex").unwrap();

    // Solo profile with `model: opus` refuses `--harness codex` alone with profile facts.
    let solo_err = crate::harness::plan::resolve_launch(
        &launch,
        crate::config::effective::ProfileScope::Agents,
        &machine.agents.commands,
        Some("claude_worker"),
        &crate::config::Selection::default().harness(Some(codex)),
        EmbeddedAdmission::None,
    )
    .unwrap_err()
    .to_string();
    assert!(
        solo_err.contains("Agent profile `claude_worker` runs `opus`, a Claude model")
            && solo_err.contains("`harness` alone does not change the model"),
        "{solo_err}"
    );

    // Team launch refuses `--harness codex` alone with team-role facts, even for a role whose
    // configured model is a Codex model (`mix.coder` with `model: gpt-5`).
    let team_err = crate::harness::plan::resolve_launch(
        &launch,
        crate::config::effective::ProfileScope::Agents,
        &machine.agents.commands,
        Some("mix"),
        &crate::config::Selection::default().harness(Some(codex)),
        EmbeddedAdmission::None,
    )
    .unwrap_err()
    .to_string();
    assert!(
        team_err.contains("Team role `mix.lead` runs `opus`, a Claude model")
            && team_err.contains("`harness` alone does not change the model"),
        "{team_err}"
    );

    let sibling_alone = crate::harness::plan::resolve_launch(
        &launch,
        crate::config::effective::ProfileScope::Agents,
        &machine.agents.commands,
        Some("mix.coder"),
        &crate::config::Selection::default().harness(Some(codex)),
        EmbeddedAdmission::None,
    )
    .expect_err("team role with --harness alone must refuse even when model matches harness")
    .to_string();
    assert!(
        sibling_alone.contains("Team role `mix.coder` runs `gpt-5`, a Codex model"),
        "{sibling_alone}"
    );

    // Pairing `--harness codex --model gpt-5` on `mix.coder` launches cleanly.
    let sibling = crate::harness::plan::resolve_launch(
        &launch,
        crate::config::effective::ProfileScope::Agents,
        &machine.agents.commands,
        Some("mix.coder"),
        &crate::config::Selection::default()
            .harness(Some(codex))
            .model(Some("gpt-5")),
        EmbeddedAdmission::None,
    )
    .expect("compatible sibling role with explicit model should launch under --harness codex");
    let cell = sibling.layout.agent_cells().next().unwrap();
    assert_eq!(cell.kind.as_str(), "codex");
    assert_eq!(cell.launch.model.as_deref(), Some("gpt-5"));

    // Raw passthrough `-- --model opus` under `--harness codex` (e.g. cohort refill where the
    // layout resolves unpinned and finalize carries the same-kind harness) refuses at finalization.
    let mut passthrough_layout = crate::harness::plan::resolve_launch(
        &launch,
        crate::config::effective::ProfileScope::Agents,
        &machine.agents.commands,
        Some("codex"),
        &crate::config::Selection::default(),
        EmbeddedAdmission::None,
    )
    .expect("bare codex layout")
    .layout;
    let passthrough = vec!["--model".to_owned(), "opus".to_owned()];
    let raw_err = crate::harness::plan::finalize_launch_layout(
        &mut passthrough_layout,
        crate::harness::plan::LaunchFinalizeOptions {
            smart_compact: None,
            harness: Some(codex),
            permission_mode: None,
            isolation: None,
            preset: &Default::default(),
            passthrough: &passthrough,
            budget: None,
            max_turns: None,
            machine_config: Some(&machine),
        },
    )
    .expect_err("raw passthrough `--model opus` under `--harness codex` must refuse")
    .to_string();
    assert!(
        raw_err.contains("`opus` is a Claude model")
            && raw_err.contains("harness `codex` cannot run it"),
        "{raw_err}"
    );
}

#[test]
fn harness_pin_refuses_incompatible_adapter_default_model() {
    let homes = crate::agents::testkit::AccountHomes::new("CODEX_HOME");
    homes.write_pair("config.toml", "model = \"opus\"\n", "");
    let dir = tempfile::tempdir().unwrap();
    let machine =
        MachineConfig::parse_text(&dir.path().join("config.toml"), "", dir.path()).unwrap();
    let launch = effective_launch(&machine, dir.path());
    let codex = crate::agents::find_runtime("codex").unwrap();

    // Cohort refill resolves the seat layout unpinned and carries the same-kind harness into
    // finalization; if CODEX_HOME configures `model = "opus"`, finalize still refuses it.
    let mut layout = crate::harness::plan::resolve_launch(
        &launch,
        crate::config::effective::ProfileScope::Agents,
        &machine.agents.commands,
        Some("codex"),
        &crate::config::Selection::default(),
        EmbeddedAdmission::None,
    )
    .expect("bare codex layout")
    .layout;

    let err = crate::harness::plan::finalize_launch_layout(
        &mut layout,
        crate::harness::plan::LaunchFinalizeOptions {
            smart_compact: None,
            harness: Some(codex),
            permission_mode: None,
            isolation: None,
            preset: &Default::default(),
            passthrough: &[],
            budget: None,
            max_turns: None,
            machine_config: Some(&machine),
        },
    )
    .expect_err("pinned finalize must refuse incompatible CODEX_HOME default model `opus`")
    .to_string();
    assert!(
        err.contains("`opus` is a Claude model") && err.contains("harness `codex` cannot run it"),
        "expected harness/model refusal, got: {err}"
    );

    // Unpinned launch does not enforce runs(H, M) on the adapter default model.
    let mut unpinned = crate::harness::plan::resolve_launch(
        &launch,
        crate::config::effective::ProfileScope::Agents,
        &machine.agents.commands,
        Some("codex"),
        &crate::config::Selection::default(),
        EmbeddedAdmission::None,
    )
    .expect("bare codex layout")
    .layout;
    crate::harness::plan::finalize_launch_layout(
        &mut unpinned,
        crate::harness::plan::LaunchFinalizeOptions {
            smart_compact: None,
            harness: None,
            permission_mode: None,
            isolation: None,
            preset: &Default::default(),
            passthrough: &[],
            budget: None,
            max_turns: None,
            machine_config: Some(&machine),
        },
    )
    .expect("unpinned codex launch should keep adapter default model");
    assert_eq!(
        unpinned
            .agent_cells()
            .next()
            .unwrap()
            .launch
            .model
            .as_deref(),
        Some("opus")
    );
}

#[test]
fn auto_approve_child_ceiling_enforces_rank_between_auto_and_yolo() {
    use PermissionMode::{Auto, AutoApprove, Yolo};

    let dir = tempfile::tempdir().unwrap();
    let mut machine = MachineConfig::default();
    machine.subagents.profiles.0.insert(
        "aa_worker".into(),
        configured_profile("claude", Some(AutoApprove), None, None, None),
    );
    machine.subagents.profiles.0.insert(
        "yolo_worker".into(),
        configured_profile("claude", Some(Yolo), None, None, None),
    );

    // Auto parent refuses explicit --auto-approve on Claude and names --auto-approve in the fix.
    let mut auto_parent = crate::agents::AgentState::stub("claude", "parent", AgentStatus::Running);
    auto_parent.mode = Some(Auto);
    let mut explicit_aa = supervised_request("claude", "work");
    explicit_aa.subagent = true;
    explicit_aa.permission_mode = Some(AutoApprove);
    let (planned, _) = SupervisedPlan {
        request: &explicit_aa,
        caller: Some(&auto_parent),
        lane: None,
        parent_isolation: None,
        machine: &machine,
    }
    .run(dir.path());
    let err = planned.unwrap_err().to_string();
    assert!(
        err.contains("requested auto-approve mode exceeds parent mode auto")
            && err.contains("--auto-approve or a mode: auto-approve definition"),
        "{err}"
    );

    // Auto parent clamps default mode: auto-approve and claude-auto-approve cell to Auto.
    for (spec, source) in [
        ("aa_worker", PermissionClampSource::ProfileDefault),
        ("claude-auto-approve", PermissionClampSource::ModeCell),
    ] {
        let mut req = supervised_request(spec, "work");
        req.subagent = true;
        let (planned, _) = SupervisedPlan {
            request: &req,
            caller: Some(&auto_parent),
            lane: None,
            parent_isolation: None,
            machine: &machine,
        }
        .run(dir.path());
        let launch = planned.unwrap();
        assert_eq!(planned_cell(&launch).launch.mode, Some(Auto), "{spec}");
        assert_eq!(
            launch.permission_clamp,
            Some(PermissionClamp {
                mode: Auto,
                requested: AutoApprove,
                source,
            }),
            "{spec}"
        );
    }

    // AutoApprove parent allows Claude --auto-approve, refuses explicit --yolo, and clamps
    // default yolo.
    let mut aa_parent =
        crate::agents::AgentState::stub("claude", "parent-aa", AgentStatus::Running);
    aa_parent.mode = Some(AutoApprove);
    let (planned, _) = SupervisedPlan {
        request: &explicit_aa,
        caller: Some(&aa_parent),
        lane: None,
        parent_isolation: None,
        machine: &machine,
    }
    .run(dir.path());
    let launch = planned.unwrap();
    assert_eq!(planned_cell(&launch).launch.mode, Some(AutoApprove));
    assert_eq!(launch.permission_clamp, None);

    let mut explicit_yolo = supervised_request("claude", "work");
    explicit_yolo.subagent = true;
    explicit_yolo.permission_mode = Some(Yolo);
    let (planned, _) = SupervisedPlan {
        request: &explicit_yolo,
        caller: Some(&aa_parent),
        lane: None,
        parent_isolation: None,
        machine: &machine,
    }
    .run(dir.path());
    let err = planned.unwrap_err().to_string();
    assert!(
        err.contains("requested yolo mode exceeds parent mode auto-approve")
            && err.contains("--yolo or a mode: yolo definition"),
        "{err}"
    );

    let mut default_yolo = supervised_request("yolo_worker", "work");
    default_yolo.subagent = true;
    let (planned, _) = SupervisedPlan {
        request: &default_yolo,
        caller: Some(&aa_parent),
        lane: None,
        parent_isolation: None,
        machine: &machine,
    }
    .run(dir.path());
    let launch = planned.unwrap();
    assert_eq!(planned_cell(&launch).launch.mode, Some(AutoApprove));
    assert_eq!(
        launch.permission_clamp,
        Some(PermissionClamp {
            mode: AutoApprove,
            requested: Yolo,
            source: PermissionClampSource::ProfileDefault,
        })
    );

    // Yolo parent allows Claude --auto-approve.
    let mut yolo_parent =
        crate::agents::AgentState::stub("claude", "parent-y", AgentStatus::Running);
    yolo_parent.mode = Some(Yolo);
    let (planned, _) = SupervisedPlan {
        request: &explicit_aa,
        caller: Some(&yolo_parent),
        lane: None,
        parent_isolation: None,
        machine: &machine,
    }
    .run(dir.path());
    assert_eq!(
        planned_cell(&planned.unwrap()).launch.mode,
        Some(AutoApprove)
    );

    // Child resume check enforces the same rank order.
    let claude = crate::ids::AgentKind::new_unchecked("claude");
    assert!(check_child_permission_mode(&claude, Some(Auto), Some(AutoApprove)).is_err());
    assert!(check_child_permission_mode(&claude, Some(AutoApprove), Some(AutoApprove)).is_ok());
    assert!(check_child_permission_mode(&claude, Some(AutoApprove), Some(Yolo)).is_err());
    assert!(check_child_permission_mode(&claude, Some(Yolo), Some(AutoApprove)).is_ok());
}

#[test]
fn auto_approve_launch_keeps_eligible_kinds_and_warns_ineligible_kinds() {
    use PermissionMode::{Auto, AutoApprove, Yolo};

    let dir = tempfile::tempdir().unwrap();
    let mut machine = MachineConfig::default();
    machine.agents.isolation = crate::config::Isolation::Sandbox;

    // Claude stamps AutoApprove, emits no remap warning, uses Auto argv, and is not yolo_sandbox.
    let mut req = supervised_request("claude", "work");
    req.permission_mode = Some(AutoApprove);
    let (planned, warnings) = SupervisedPlan {
        request: &req,
        caller: None,
        lane: None,
        parent_isolation: None,
        machine: &machine,
    }
    .run(dir.path());
    let launch = planned.unwrap();
    assert_eq!(planned_cell(&launch).launch.mode, Some(AutoApprove));
    assert_eq!(
        planned_cell(&launch).args,
        crate::agents::find_definition("claude")
            .unwrap()
            .spec()
            .launch
            .permission_args(Auto)
    );
    assert!(!launch.yolo_sandbox);
    assert!(
        !warnings
            .iter()
            .any(|w| matches!(w, LaunchFinalizeWarning::PermissionModeRemapped { .. })),
        "Claude should not emit remap warning: {warnings:?}"
    );

    // Antigravity, the other delayed-press kind, stamps AutoApprove with Auto argv and no remap
    // warning.
    let mut req = supervised_request("antigravity", "work");
    req.permission_mode = Some(AutoApprove);
    let (planned, warnings) = SupervisedPlan {
        request: &req,
        caller: None,
        lane: None,
        parent_isolation: None,
        machine: &machine,
    }
    .run(dir.path());
    let launch = planned.unwrap();
    assert_eq!(planned_cell(&launch).launch.mode, Some(AutoApprove));
    assert_eq!(
        planned_cell(&launch).args,
        crate::agents::find_definition("antigravity")
            .unwrap()
            .spec()
            .launch
            .permission_args(Auto)
    );
    assert!(!launch.yolo_sandbox);
    assert!(
        !warnings
            .iter()
            .any(|w| matches!(w, LaunchFinalizeWarning::PermissionModeRemapped { .. })),
        "Antigravity should not emit remap warning: {warnings:?}"
    );

    // Yolo-group kinds record AutoApprove, render Yolo argv, and emit the runs-as-yolo notice.
    let group_actual: Vec<_> = [
        "pi", "omp", "opencode", "deepseek", "copilot", "qwen", "qoder", "kimi", "hermes", "muse",
        "kiro",
    ]
    .into_iter()
    .map(|kind| {
        let mut req = supervised_request(kind, "work");
        req.permission_mode = Some(AutoApprove);
        let (planned, warnings) = SupervisedPlan {
            request: &req,
            caller: None,
            lane: None,
            parent_isolation: None,
            machine: &MachineConfig::default(),
        }
        .run(dir.path());
        let launch = planned.unwrap();
        let expected_args = crate::agents::find_definition(kind)
            .unwrap()
            .spec()
            .launch
            .permission_args(Yolo);
        let rendered: Vec<String> = warnings.iter().map(ToString::to_string).collect();
        (
            kind,
            planned_cell(&launch).launch.mode,
            planned_cell(&launch).args == expected_args,
            rendered.iter().any(|line| {
                line == &format!("warning: `{kind}`: auto-approve runs as yolo on {kind}")
            }),
            rendered.iter().any(|line| {
                line.contains("stays manual")
                    || line.contains("has no permission prompts")
                    || line.contains("launching in yolo mode")
            }),
        )
    })
    .collect();
    let group_expected: Vec<_> = [
        "pi", "omp", "opencode", "deepseek", "copilot", "qwen", "qoder", "kimi", "hermes", "muse",
        "kiro",
    ]
    .into_iter()
    .map(|kind| (kind, Some(AutoApprove), true, true, false))
    .collect();
    assert_eq!(group_actual, group_expected);

    // Unsupported kinds remap to Auto and emit the manual warning with reason.
    for kind in ["codex", "grok", "droid", "amp", "minimax"] {
        let mut req = supervised_request(kind, "work");
        req.permission_mode = Some(AutoApprove);
        let (planned, warnings) = SupervisedPlan {
            request: &req,
            caller: None,
            lane: None,
            parent_isolation: None,
            machine: &MachineConfig::default(),
        }
        .run(dir.path());
        let launch = planned.unwrap();
        assert_eq!(planned_cell(&launch).launch.mode, Some(Auto), "{kind}");
        let rendered: Vec<String> = warnings.iter().map(ToString::to_string).collect();
        assert!(
            rendered.iter().any(|line| {
                line.contains(kind)
                    && line.contains("no delayed press and no yolo transport")
                    && line.contains("stays manual")
                    && line.contains("launching in auto mode")
            }),
            "{kind}: expected manual remap warning, got {rendered:?}"
        );
    }
}

#[test]
fn auto_approve_cross_kind_child_ceiling_and_scoped_yolo_notice() {
    use crate::config::Isolation::Scoped;
    use PermissionMode::{Auto, AutoApprove, Yolo};

    let dir = tempfile::tempdir().unwrap();
    let mut machine = MachineConfig::default();
    machine.agents.isolation = Scoped;
    machine.subagents.profiles.0.insert(
        "claude_yolo".to_owned(),
        configured_profile("claude", Some(Yolo), None, None, None),
    );
    machine.subagents.profiles.0.insert(
        "kiro_yolo".to_owned(),
        configured_profile("kiro", Some(Yolo), None, None, None),
    );

    let run_case = |parent_kind: &str,
                    parent_mode: PermissionMode,
                    child_spec: &str,
                    explicit: Option<PermissionMode>| {
        let mut caller =
            crate::agents::AgentState::stub(parent_kind, "parent", AgentStatus::Running);
        caller.mode = Some(parent_mode);
        let mut req = supervised_request(child_spec, "work");
        req.subagent = true;
        req.permission_mode = explicit;
        let (planned, warnings) = SupervisedPlan {
            request: &req,
            caller: Some(&caller),
            lane: None,
            parent_isolation: Some(Scoped),
            machine: &machine,
        }
        .run(dir.path());
        match planned {
            Ok(launch) => {
                let cell = planned_cell(&launch);
                Ok((
                    cell.launch.mode,
                    cell.args.clone(),
                    launch.permission_clamp.as_ref().map(|c| c.mode),
                    launch.yolo_sandbox,
                    warnings.iter().any(|w| {
                        w.to_string()
                            .contains(&format!("auto-approve runs as yolo on {}", cell.kind))
                    }),
                ))
            }
            Err(err) => Err(err.to_string().contains("exceeds parent mode")),
        }
    };

    let claude_auto_args = crate::agents::find_definition("claude")
        .unwrap()
        .spec()
        .launch
        .permission_args(Auto);
    let kiro_yolo_args = crate::agents::find_definition("kiro")
        .unwrap()
        .spec()
        .launch
        .permission_args(Yolo);

    let actual = vec![
        (
            "pi(aa)->claude(aa)",
            run_case("pi", AutoApprove, "claude", Some(AutoApprove)),
        ),
        (
            "pi(aa)->claude_yolo(default)",
            run_case("pi", AutoApprove, "claude_yolo", None),
        ),
        (
            "pi(aa)->claude(yolo)",
            run_case("pi", AutoApprove, "claude", Some(Yolo)),
        ),
        (
            "claude(aa)->pi(default)",
            run_case("claude", AutoApprove, "pi", None),
        ),
        (
            "claude(aa)->pi(aa)",
            run_case("claude", AutoApprove, "pi", Some(AutoApprove)),
        ),
        (
            "claude(aa)->pi(yolo)",
            run_case("claude", AutoApprove, "pi", Some(Yolo)),
        ),
        (
            "claude(aa)->kiro(aa)",
            run_case("claude", AutoApprove, "kiro", Some(AutoApprove)),
        ),
        (
            "claude(aa)->kiro_yolo(default)",
            run_case("claude", AutoApprove, "kiro_yolo", None),
        ),
        (
            "claude(aa)->kiro(yolo)",
            run_case("claude", AutoApprove, "kiro", Some(Yolo)),
        ),
        (
            "claude(auto)->kiro(aa)",
            run_case("claude", Auto, "kiro", Some(AutoApprove)),
        ),
    ];
    let expected = vec![
        (
            "pi(aa)->claude(aa)",
            Ok((
                Some(AutoApprove),
                claude_auto_args.clone(),
                None,
                false,
                false,
            )),
        ),
        (
            "pi(aa)->claude_yolo(default)",
            Ok((
                Some(AutoApprove),
                claude_auto_args,
                Some(AutoApprove),
                false,
                false,
            )),
        ),
        ("pi(aa)->claude(yolo)", Err(true)),
        (
            "claude(aa)->pi(default)",
            Ok((Some(AutoApprove), Vec::new(), Some(AutoApprove), true, true)),
        ),
        (
            "claude(aa)->pi(aa)",
            Ok((Some(AutoApprove), Vec::new(), None, true, true)),
        ),
        ("claude(aa)->pi(yolo)", Err(true)),
        (
            "claude(aa)->kiro(aa)",
            Ok((Some(AutoApprove), kiro_yolo_args.clone(), None, true, true)),
        ),
        (
            "claude(aa)->kiro_yolo(default)",
            Ok((
                Some(AutoApprove),
                kiro_yolo_args,
                Some(AutoApprove),
                true,
                true,
            )),
        ),
        ("claude(aa)->kiro(yolo)", Err(true)),
        ("claude(auto)->kiro(aa)", Err(true)),
    ];
    assert_eq!(actual, expected);

    // Resume-path check_child_permission_mode enforces the same cross-kind ceiling.
    let resume_actual = [
        ("claude", Some(AutoApprove), Some(AutoApprove)),
        ("claude", Some(AutoApprove), Some(Yolo)),
        ("pi", Some(AutoApprove), Some(AutoApprove)),
        ("pi", Some(AutoApprove), Some(Yolo)),
        ("pi", Some(AutoApprove), None),
        ("kiro", Some(AutoApprove), Some(AutoApprove)),
        ("kiro", Some(AutoApprove), Some(Yolo)),
        ("kiro", Some(Auto), Some(AutoApprove)),
    ]
    .map(|(kind, parent, child)| {
        (
            kind,
            parent,
            child,
            check_child_permission_mode(&AgentKind::new_unchecked(kind), parent, child).is_ok(),
        )
    });
    assert_eq!(
        resume_actual,
        [
            ("claude", Some(AutoApprove), Some(AutoApprove), true),
            ("claude", Some(AutoApprove), Some(Yolo), false),
            ("pi", Some(AutoApprove), Some(AutoApprove), true),
            ("pi", Some(AutoApprove), Some(Yolo), false),
            ("pi", Some(AutoApprove), None, false),
            ("kiro", Some(AutoApprove), Some(AutoApprove), true),
            ("kiro", Some(AutoApprove), Some(Yolo), false),
            ("kiro", Some(Auto), Some(AutoApprove), false),
        ]
    );
}

#[test]
fn harness_alone_falls_back_to_plain_refusal_on_failed_unknown_or_command_specs_and_labels_scopes()
{
    use crate::config::effective::ProfileScope;
    use crate::config::{HarnessRefusal, HarnessTargetKind, HarnessTargetModel};
    use crate::harness::spec::LayoutErr;

    let dir = tempfile::tempdir().unwrap();
    for subdir in ["agents", "subagents", "teams"] {
        std::fs::create_dir(dir.path().join(subdir)).unwrap();
    }
    std::fs::write(
        dir.path().join("agents/broken.md"),
        "not valid frontmatter at all",
    )
    .unwrap();
    std::fs::write(
        dir.path().join("agents/reviewer.md"),
        "---\ndescription: Reviewer\nharness: claude\nmodel: opus\n---\nReview.\n",
    )
    .unwrap();
    std::fs::write(
        dir.path().join("subagents/advisor.md"),
        "---\ndescription: Advisor\nharness: antigravity\nmodel: neon\n---\nAdvise.\n",
    )
    .unwrap();
    std::fs::write(
        dir.path().join("teams/crew.md"),
        "---\ndescription: Crew\nleader: lead\nstages: [Work]\nroles:\n  - role: lead\n    profile: reviewer\n    owns: [Work]\n---\nCrew.\n",
    )
    .unwrap();
    let machine =
        MachineConfig::parse_text(&dir.path().join("config.toml"), "", dir.path()).unwrap();
    let launch = effective_launch(&machine, dir.path());
    let codex = crate::agents::find_runtime("codex").unwrap();
    let commands = crate::config::CommandsConfig(BTreeMap::from([(
        "logs".to_owned(),
        "tail -f app.log".to_owned(),
    )]));

    // Failed profile, unknown spec, and command-only (no agent cell) layouts all fall back to
    // NeedsModelPlain instead of masking behind load failure, unknown cell, or spec diagnosis.
    for spec in ["broken", "no-such-profile", "logs"] {
        let err = super::resolve_launch(
            &launch,
            ProfileScope::Agents,
            &commands,
            Some(spec),
            &crate::config::Selection::default().harness(Some(codex)),
            EmbeddedAdmission::None,
        )
        .expect_err("harness alone must refuse");
        assert!(
            matches!(
                err,
                ResolveLaunchError::Layout(LayoutErr::Harness(ref refusal))
                    if matches!(
                        refusal.as_ref(),
                        HarnessRefusal::NeedsModelPlain { harness } if *harness == codex
                    )
            ),
            "{spec}: expected NeedsModelPlain, got: {err:?}"
        );
    }

    // Scope and target kind label each target cleanly (`AgentProfile`, `SubagentProfile`,
    // `TeamRole`).
    for (scope, spec, expected_kind, expected_name, expected_model) in [
        (
            ProfileScope::Agents,
            "reviewer",
            HarnessTargetKind::AgentProfile,
            "reviewer",
            HarnessTargetModel::Named {
                model: "opus".into(),
                provider_kind: Some("claude"),
            },
        ),
        (
            ProfileScope::Subagents,
            "advisor",
            HarnessTargetKind::SubagentProfile,
            "advisor",
            HarnessTargetModel::Named {
                model: "neon".into(),
                provider_kind: Some("antigravity"),
            },
        ),
        (
            ProfileScope::Agents,
            "crew",
            HarnessTargetKind::TeamRole,
            "crew.lead",
            HarnessTargetModel::Named {
                model: "opus".into(),
                provider_kind: Some("claude"),
            },
        ),
    ] {
        let err = super::resolve_launch(
            &launch,
            scope,
            &commands,
            Some(spec),
            &crate::config::Selection::default().harness(Some(codex)),
            EmbeddedAdmission::None,
        )
        .expect_err("harness alone must refuse");
        assert!(
            matches!(
                err,
                ResolveLaunchError::Layout(LayoutErr::Harness(ref refusal))
                    if matches!(
                        refusal.as_ref(),
                        HarnessRefusal::NeedsModel {
                            target_kind,
                            target_name,
                            model,
                            ..
                        } if *target_kind == expected_kind
                            && target_name == expected_name
                            && *model == expected_model
                    )
            ),
            "{spec}: got {err:?}"
        );
    }

    // Bare harness resolved under `ProfileScope::Subagents` keeps `BareHarness` (not relabeled to
    // `SubagentProfile`).
    let bare_err = super::resolve_launch(
        &launch,
        ProfileScope::Subagents,
        &commands,
        Some("claude"),
        &crate::config::Selection::default().harness(Some(codex)),
        EmbeddedAdmission::None,
    )
    .expect_err("bare harness with harness alone must refuse");
    assert!(
        matches!(
            bare_err,
            ResolveLaunchError::Layout(LayoutErr::Harness(ref refusal))
                if matches!(
                    refusal.as_ref(),
                    HarnessRefusal::NeedsModel {
                        target_kind: HarnessTargetKind::BareHarness,
                        target_name,
                        ..
                    } if target_name == "claude"
                )
        ),
        "got {bare_err:?}"
    );

    // Harnesses whose adapters take no per-launch model refuse the pin on every fresh spec,
    // alone or paired with `--model` or `--tier`, never falling back to `NeedsModel` or
    // `NeedsModelPlain`.
    let droid = crate::agents::find_runtime("droid").unwrap();
    for spec in ["reviewer", "broken", "no-such-profile", "logs"] {
        for selection in [
            crate::config::Selection::default().harness(Some(droid)),
            crate::config::Selection::default()
                .harness(Some(droid))
                .model(Some("opus")),
            crate::config::Selection::default()
                .harness(Some(droid))
                .model(Some("custom")),
            crate::config::Selection::default()
                .harness(Some(droid))
                .tier(Some(crate::config::tiers::ModelTier::Senior)),
        ] {
            let err = super::resolve_launch(
                &launch,
                ProfileScope::Agents,
                &commands,
                Some(spec),
                &selection,
                EmbeddedAdmission::None,
            )
            .expect_err("no-model harness pin must refuse");
            assert!(
                matches!(
                    err,
                    ResolveLaunchError::Layout(LayoutErr::Harness(ref refusal))
                        if matches!(
                            refusal.as_ref(),
                            HarnessRefusal::NoModelSupport { harness } if *harness == droid
                        )
                ),
                "{spec} ({selection:?}): expected NoModelSupport, got: {err:?}"
            );
        }
    }

    // Launching `droid` by name (without a `--harness` pin) still resolves cleanly.
    let by_name = super::resolve_launch(
        &launch,
        ProfileScope::Agents,
        &commands,
        Some("droid"),
        &crate::config::Selection::default(),
        EmbeddedAdmission::None,
    )
    .expect("launching droid by name succeeds");
    assert_eq!(
        by_name
            .layout
            .agent_cells()
            .next()
            .expect("droid cell")
            .kind
            .as_str(),
        "droid"
    );
}

#[test]
fn doorway_repo_profile_shadowing_home_team_carries_no_team_name() {
    use crate::config::effective::ProfileScope;

    let home = tempfile::tempdir().unwrap();
    let project = tempfile::tempdir().unwrap();
    std::fs::create_dir_all(home.path().join("agents")).unwrap();
    std::fs::write(
        home.path().join("agents/reviewer.md"),
        "---\ndescription: Reviewer\nharness: claude\n---\nReview.\n",
    )
    .unwrap();
    std::fs::create_dir_all(home.path().join("teams")).unwrap();
    std::fs::write(
        home.path().join("teams/crew.md"),
        "---\ndescription: Home crew\nleader: lead\nstages: [Work]\nroles:\n  - role: lead\n    profile: reviewer\n    owns: [Work]\n---\nHome crew.\n",
    )
    .unwrap();
    std::fs::create_dir_all(project.path().join(".rimz/agents")).unwrap();
    std::fs::write(
        project.path().join(".rimz/agents/crew.md"),
        "---\ndescription: Repo crew profile\nharness: claude\n---\nRepo crew.\n",
    )
    .unwrap();
    crate::trust::grant_with_roots(project.path(), home.path()).unwrap();
    let machine =
        MachineConfig::parse_text(&home.path().join("config.toml"), "", home.path()).unwrap();
    assert!(
        machine.notices.definition_errors.is_empty(),
        "{:?}",
        machine.notices.definition_errors
    );
    let launch =
        crate::config::effective::load_with_roots(&machine, project.path(), home.path()).unwrap();
    assert!(
        launch.project_definition_errors().is_empty(),
        "{:?}",
        launch.project_definition_errors()
    );
    assert!(launch.teams.0.contains_key("crew"));
    let resolved = super::resolve_launch(
        &launch,
        ProfileScope::Agents,
        &machine.agents.commands,
        Some("crew"),
        &crate::config::Selection::default(),
        EmbeddedAdmission::None,
    )
    .expect("repo profile shadowing home team resolves");
    assert_eq!(resolved.team_name, None);
    let cells: Vec<_> = resolved.layout.agent_cells().collect();
    assert_eq!(cells.len(), 1);
    assert_eq!(cells[0].launch.profile.as_deref(), Some("~crew"));
}

#[test]
fn repo_workflow_admission_refuses_raw_repo_key_prefix() {
    use crate::config::effective::ProfileScope;

    let home = tempfile::tempdir().unwrap();
    let project = tempfile::tempdir().unwrap();
    std::fs::create_dir_all(project.path().join(".rimz/agents")).unwrap();
    std::fs::create_dir_all(project.path().join(".rimz/workflows/ship")).unwrap();
    std::fs::write(
        project.path().join(".rimz/agents/shared.md"),
        "---\ndescription: Shared repo profile\nharness: claude\n---\nShared.\n",
    )
    .unwrap();
    std::fs::write(
        project.path().join(".rimz/workflows/ship/workflow.js"),
        "export default () => 1;\n",
    )
    .unwrap();
    crate::trust::grant_with_roots(project.path(), home.path()).unwrap();
    let machine =
        MachineConfig::parse_text(&home.path().join("config.toml"), "", home.path()).unwrap();
    let launch =
        crate::config::effective::load_with_roots(&machine, project.path(), home.path()).unwrap();
    let err = super::resolve_launch(
        &launch,
        ProfileScope::Agents,
        &machine.agents.commands,
        Some("~shared"),
        &crate::config::Selection::default(),
        EmbeddedAdmission::Workflow("ship"),
    )
    .expect_err("raw ~shared must be refused even inside a trusted repo workflow");
    assert!(
        matches!(err, ResolveLaunchError::Embedded(ref msg) if msg.contains("reserved for internal and workflow-embedded profile keys")),
        "expected embedded key refusal, got: {err:?}"
    );
}

#[test]
fn inspect_admission_admits_embedded_layout_and_refuses_raw_repo_key() {
    use crate::config::effective::ProfileScope;

    let home = tempfile::tempdir().unwrap();
    let project = tempfile::tempdir().unwrap();
    std::fs::create_dir_all(home.path().join("workflows/ship/agents")).unwrap();
    std::fs::create_dir_all(project.path().join(".rimz/agents")).unwrap();
    std::fs::write(
        home.path().join("workflows/ship/workflow.js"),
        "export default () => 1;\n",
    )
    .unwrap();
    std::fs::write(
        home.path().join("workflows/ship/agents/advisor.md"),
        "---\ndescription: Ship advisor\nharness: claude\n---\nAdvisor.\n",
    )
    .unwrap();
    std::fs::write(
        project.path().join(".rimz/agents/shared.md"),
        "---\ndescription: Shared repo profile\nharness: codex\n---\nShared.\n",
    )
    .unwrap();
    crate::trust::grant_with_roots(project.path(), home.path()).unwrap();
    let machine =
        MachineConfig::parse_text(&home.path().join("config.toml"), "", home.path()).unwrap();
    let launch =
        crate::config::effective::load_with_roots(&machine, project.path(), home.path()).unwrap();

    let resolved = super::resolve_launch(
        &launch,
        ProfileScope::Agents,
        &machine.agents.commands,
        Some("shared,ship~advisor:lead"),
        &crate::config::Selection::default(),
        EmbeddedAdmission::Inspect,
    )
    .expect("Inspect admits embedded cells in layouts and qualifies bare repo cells");
    let profiles: Vec<_> = resolved
        .layout
        .agent_cells()
        .map(|cell| cell.launch.profile.as_deref())
        .collect();
    assert_eq!(profiles, vec![Some("~shared"), Some("ship~advisor")]);

    let err = super::resolve_launch(
        &launch,
        ProfileScope::Agents,
        &machine.agents.commands,
        Some("~shared,ship~advisor"),
        &crate::config::Selection::default(),
        EmbeddedAdmission::Inspect,
    )
    .expect_err("Inspect still refuses raw repo keys");
    assert!(
        matches!(err, ResolveLaunchError::Embedded(ref msg) if msg.contains("reserved for internal and workflow-embedded profile keys")),
        "expected embedded key refusal, got: {err:?}"
    );
}

#[test]
fn profile_inherited_effort_clamps_on_model_and_tier_switch() {
    use crate::agents::definition::SkippedPresetField;
    use crate::config::effective::ProfileScope;
    use crate::config::tiers::{ModelTier, TierConfig};
    use crate::harness::spec::TuningSource;

    let dir = tempfile::tempdir().unwrap();
    let agents_dir = dir.path().join("agents");
    std::fs::create_dir_all(&agents_dir).unwrap();
    std::fs::write(
        agents_dir.join("hermes-ultra.md"),
        "---\ndescription: Hermes ultra\nharness: hermes\neffort: ultra\n---\n",
    )
    .unwrap();
    std::fs::write(
        agents_dir.join("hermes-minimal.md"),
        "---\ndescription: Hermes minimal\nharness: hermes\neffort: minimal\n---\n",
    )
    .unwrap();
    let machine =
        MachineConfig::parse_text(&dir.path().join("config.toml"), "", dir.path()).unwrap();
    let mut launch = effective_launch(&machine, dir.path());
    launch.profiles.0.insert(
        "hydro".to_owned(),
        crate::config::Profile {
            agent: "antigravity".to_owned(),
            model: Some("hydrogen".to_owned()),
            effort: Some("xhigh".to_owned()),
            ..Default::default()
        },
    );
    launch.profiles.0.insert(
        "carbon-xhigh".to_owned(),
        crate::config::Profile {
            agent: "antigravity".to_owned(),
            model: Some("carbon".to_owned()),
            effort: Some("xhigh".to_owned()),
            ..Default::default()
        },
    );
    let commands = crate::config::CommandsConfig::default();
    let tiers: TierConfig = toml::from_str("senior = [\"carbon\"]\n").unwrap();

    let run = |spec: &str,
               model_flag: Option<&str>,
               tier_flag: Option<ModelTier>,
               effort_flag: Option<&str>| {
        let selection = crate::config::Selection::new(&tiers)
            .model(model_flag)
            .tier(tier_flag);
        let mut resolved = super::resolve_launch(
            &launch,
            ProfileScope::Agents,
            &commands,
            Some(spec),
            &selection,
            EmbeddedAdmission::None,
        )
        .unwrap();
        let preset = crate::agents::LaunchPreset {
            model: model_flag.map(str::to_owned),
            effort: effort_flag.map(str::to_owned),
            ..Default::default()
        };
        let warnings = finalize_launch_layout(
            &mut resolved.layout,
            LaunchFinalizeOptions {
                smart_compact: None,
                harness: None,
                permission_mode: None,
                isolation: None,
                preset: &preset,
                passthrough: &[],
                budget: None,
                max_turns: None,
                machine_config: None,
            },
        )
        .unwrap();
        let cell = resolved.layout.agent_cells().next().unwrap().clone();
        (cell, warnings)
    };

    let (cell, warnings) = run("hydro", Some("carbon"), None, None);
    assert_eq!(cell.launch.model.as_deref(), Some("carbon"));
    assert_eq!(cell.launch.effort.as_deref(), Some("high"));
    assert_eq!(cell.tuning.model, Some(TuningSource::Flag("--model")));
    assert_eq!(
        cell.tuning.effort,
        Some(TuningSource::Profile("hydro".to_owned()))
    );
    assert!(cell.args.windows(2).any(|w| w == ["--effort", "high"]));
    assert_eq!(
        warnings,
        vec![LaunchFinalizeWarning::SkippedField {
            profile: "hydro".to_owned(),
            agent: "antigravity",
            field: SkippedPresetField::EffortLowered {
                value: "xhigh".to_owned(),
                level: "high",
            },
        }]
    );

    let (cell, warnings) = run("hydro", None, Some(ModelTier::Senior), None);
    assert_eq!(cell.launch.model.as_deref(), Some("carbon"));
    assert_eq!(cell.launch.effort.as_deref(), Some("high"));
    assert_eq!(cell.tuning.model, Some(TuningSource::Flag("--tier")));
    assert_eq!(
        cell.tuning.effort,
        Some(TuningSource::Profile("hydro".to_owned()))
    );
    assert!(warnings.iter().any(|w| matches!(
        w,
        LaunchFinalizeWarning::SkippedField {
            field: SkippedPresetField::EffortLowered { value, level: "high" },
            ..
        } if value == "xhigh"
    )));

    let (cell, warnings) = run("hermes-ultra", Some("neon"), None, None);
    assert_eq!(cell.kind.as_str(), "antigravity");
    assert_eq!(cell.launch.effort.as_deref(), Some("xhigh"));
    assert!(warnings.iter().any(|w| matches!(
        w,
        LaunchFinalizeWarning::SkippedField {
            field: SkippedPresetField::EffortLowered { value, level: "xhigh" },
            ..
        } if value == "ultra"
    )));

    let (cell, warnings) = run("hermes-minimal", Some("neon"), None, None);
    assert_eq!(cell.kind.as_str(), "antigravity");
    assert_eq!(cell.launch.effort.as_deref(), Some("low"));
    assert!(warnings.iter().any(|w| matches!(
        w,
        LaunchFinalizeWarning::SkippedField {
            field: SkippedPresetField::EffortLowered { value, level: "low" },
            ..
        } if value == "minimal"
    )));

    let (cell, warnings) = run("hydro", Some("carbon"), None, Some("xhigh"));
    assert_eq!(cell.launch.effort.as_deref(), Some("xhigh"));
    assert_eq!(cell.tuning.effort, Some(TuningSource::Flag("--effort")));
    assert!(warnings.is_empty());

    let (cell, warnings) = run("carbon-xhigh", None, None, None);
    assert_eq!(cell.launch.effort.as_deref(), Some("xhigh"));
    assert_eq!(
        cell.tuning.model,
        Some(TuningSource::Profile("carbon-xhigh".to_owned()))
    );
    assert!(warnings.is_empty());
}

#[test]
fn restated_own_model_or_tier_does_not_clamp_profile_effort() {
    use crate::config::effective::ProfileScope;
    use crate::config::tiers::{ModelTier, TierConfig};

    let dir = tempfile::tempdir().unwrap();
    let machine =
        MachineConfig::parse_text(&dir.path().join("config.toml"), "", dir.path()).unwrap();
    let mut launch = effective_launch(&machine, dir.path());
    launch.profiles.0.insert(
        "carbon-xhigh".to_owned(),
        crate::config::Profile {
            agent: "antigravity".to_owned(),
            model: Some("carbon".to_owned()),
            effort: Some("xhigh".to_owned()),
            ..Default::default()
        },
    );
    let commands = crate::config::CommandsConfig::default();
    let tiers: TierConfig = toml::from_str("senior = [\"carbon\"]\n").unwrap();

    let run = |model_flag: Option<&str>, tier_flag: Option<ModelTier>| {
        let selection = crate::config::Selection::new(&tiers)
            .model(model_flag)
            .tier(tier_flag);
        let mut resolved = super::resolve_launch(
            &launch,
            ProfileScope::Agents,
            &commands,
            Some("carbon-xhigh"),
            &selection,
            EmbeddedAdmission::None,
        )
        .unwrap();
        let preset = crate::agents::LaunchPreset {
            model: model_flag.map(str::to_owned),
            ..Default::default()
        };
        let warnings = finalize_launch_layout(
            &mut resolved.layout,
            LaunchFinalizeOptions {
                smart_compact: None,
                harness: None,
                permission_mode: None,
                isolation: None,
                preset: &preset,
                passthrough: &[],
                budget: None,
                max_turns: None,
                machine_config: None,
            },
        )
        .unwrap();
        let cell = resolved.layout.agent_cells().next().unwrap().clone();
        (cell, warnings)
    };

    let (plain, plain_warnings) = run(None, None);
    let (same_model, same_model_warnings) = run(Some("carbon"), None);
    let (same_tier, same_tier_warnings) = run(None, Some(ModelTier::Senior));

    let actual = vec![
        (
            "plain",
            plain.launch.model.clone(),
            plain.launch.effort.clone(),
            plain.args.windows(2).any(|w| w == ["--effort", "xhigh"]),
            plain_warnings.len(),
        ),
        (
            "--model carbon",
            same_model.launch.model.clone(),
            same_model.launch.effort.clone(),
            same_model
                .args
                .windows(2)
                .any(|w| w == ["--effort", "xhigh"]),
            same_model_warnings.len(),
        ),
        (
            "--tier senior",
            same_tier.launch.model.clone(),
            same_tier.launch.effort.clone(),
            same_tier
                .args
                .windows(2)
                .any(|w| w == ["--effort", "xhigh"]),
            same_tier_warnings.len(),
        ),
    ];
    let expected = vec![
        (
            "plain",
            Some("carbon".to_owned()),
            Some("xhigh".to_owned()),
            true,
            0,
        ),
        (
            "--model carbon",
            Some("carbon".to_owned()),
            Some("xhigh".to_owned()),
            true,
            0,
        ),
        (
            "--tier senior",
            Some("carbon".to_owned()),
            Some("xhigh".to_owned()),
            true,
            0,
        ),
    ];
    assert_eq!(actual, expected);
}

#[test]
fn tuning_sources_track_model_and_mode_layers() {
    use crate::config::effective::ProfileScope;
    use crate::harness::spec::TuningSource;

    let dir = tempfile::tempdir().unwrap();
    let agents_dir = dir.path().join("agents");
    std::fs::create_dir_all(&agents_dir).unwrap();
    std::fs::write(
        agents_dir.join("claude.md"),
        "---\ndescription: Claude base\nmodel: sonnet\nmode: ask\ntools: [Read]\n---\nBase prompt.\n",
    )
    .unwrap();
    std::fs::write(
        agents_dir.join("from-base.md"),
        "---\ndescription: From base\nharness: claude\n---\nInherits base.\n",
    )
    .unwrap();
    let machine =
        MachineConfig::parse_text(&dir.path().join("config.toml"), "", dir.path()).unwrap();
    let mut launch = effective_launch(&machine, dir.path());
    launch.profiles.0.insert(
        "coder".to_owned(),
        crate::config::Profile {
            agent: "claude".to_owned(),
            model: Some("opus".to_owned()),
            mode: Some(PermissionMode::AutoApprove),
            ..Default::default()
        },
    );
    let commands = crate::config::CommandsConfig::default();
    let empty_preset = crate::agents::LaunchPreset::default();
    let plain_opts = |permission_mode, preset| LaunchFinalizeOptions {
        smart_compact: None,
        harness: None,
        permission_mode,
        isolation: None,
        preset,
        passthrough: &[],
        budget: None,
        max_turns: None,
        machine_config: None,
    };

    let mut resolved = super::resolve_launch(
        &launch,
        ProfileScope::Agents,
        &commands,
        Some("coder"),
        &crate::config::Selection::default(),
        EmbeddedAdmission::None,
    )
    .unwrap();
    finalize_launch_layout(&mut resolved.layout, plain_opts(None, &empty_preset)).unwrap();
    let cell = resolved.layout.agent_cells().next().unwrap();
    assert_eq!(
        cell.tuning.model,
        Some(TuningSource::Profile("coder".to_owned()))
    );
    assert_eq!(
        cell.tuning.mode,
        Some(TuningSource::Profile("coder".to_owned()))
    );

    let mut from_base = super::resolve_launch(
        &launch,
        ProfileScope::Agents,
        &commands,
        Some("from-base"),
        &crate::config::Selection::default(),
        EmbeddedAdmission::None,
    )
    .unwrap();
    finalize_launch_layout(&mut from_base.layout, plain_opts(None, &empty_preset)).unwrap();
    let cell = from_base.layout.agent_cells().next().unwrap();
    assert_eq!(
        cell.tuning.model,
        Some(TuningSource::KindBase(AgentKind::new_unchecked("claude")))
    );
    assert_eq!(
        cell.tuning.mode,
        Some(TuningSource::KindBase(AgentKind::new_unchecked("claude")))
    );

    let mut overridden = super::resolve_launch(
        &launch,
        ProfileScope::Agents,
        &commands,
        Some("coder"),
        &crate::config::Selection::default().model(Some("sonnet")),
        EmbeddedAdmission::None,
    )
    .unwrap();
    let preset = crate::agents::LaunchPreset {
        model: Some("sonnet".to_owned()),
        ..Default::default()
    };
    finalize_launch_layout(
        &mut overridden.layout,
        plain_opts(
            Some(PermissionModeChoice::Explicit(PermissionMode::Yolo)),
            &preset,
        ),
    )
    .unwrap();
    let cell = overridden.layout.agent_cells().next().unwrap();
    assert_eq!(cell.tuning.model, Some(TuningSource::Flag("--model")));
    assert_eq!(cell.tuning.mode, Some(TuningSource::Flag("--yolo")));

    let mut bare = super::resolve_launch(
        &launch,
        ProfileScope::Agents,
        &commands,
        Some("codex"),
        &crate::config::Selection::default(),
        EmbeddedAdmission::None,
    )
    .unwrap();
    finalize_launch_layout(&mut bare.layout, plain_opts(None, &empty_preset)).unwrap();
    let cell = bare.layout.agent_cells().next().unwrap();
    assert_eq!(cell.tuning.model, None);
    assert_eq!(cell.tuning.mode, None);

    let mut virt = super::resolve_launch(
        &launch,
        ProfileScope::Agents,
        &commands,
        Some("codex-yolo"),
        &crate::config::Selection::default(),
        EmbeddedAdmission::None,
    )
    .unwrap();
    finalize_launch_layout(&mut virt.layout, plain_opts(None, &empty_preset)).unwrap();
    let cell = virt.layout.agent_cells().next().unwrap();
    assert_eq!(
        cell.tuning.mode,
        Some(TuningSource::Target("codex-yolo".to_owned()))
    );
}

#[test]
fn repo_profile_tuning_sources_use_public_name_across_model_mode_and_effort() {
    use crate::config::effective::ProfileScope;
    use crate::harness::spec::TuningSource;

    let home = tempfile::tempdir().unwrap();
    let project = tempfile::tempdir().unwrap();
    std::fs::create_dir_all(home.path().join("agents")).unwrap();
    std::fs::write(
        home.path().join("agents/claude.md"),
        "---\ndescription: Claude base\ntools: [Read]\n---\nClaude.\n",
    )
    .unwrap();
    std::fs::create_dir_all(project.path().join(".rimz/agents")).unwrap();
    std::fs::write(
        project.path().join(".rimz/agents/reviewer.md"),
        "---\ndescription: Reviewer\nharness: claude\nmodel: opus\nmode: ask\neffort: high\ntools: [Read]\n---\nReview.\n",
    )
    .unwrap();
    std::fs::write(
        project.path().join(".rimz/agents/tiered-reviewer.md"),
        "---\ndescription: Tiered reviewer\nharness: claude\ntier: senior\nmode: ask\neffort: high\ntools: [Read]\n---\nReview.\n",
    )
    .unwrap();
    crate::trust::grant_with_roots(project.path(), home.path()).unwrap();
    let config_toml = "[tiers]\nsenior = [\"opus\"]\n";
    let machine =
        MachineConfig::parse_text(&home.path().join("config.toml"), config_toml, home.path())
            .unwrap();
    let launch =
        crate::config::effective::load_with_roots(&machine, project.path(), home.path()).unwrap();
    let selection = crate::config::Selection::new(&machine.tiers);
    let empty_preset = crate::agents::LaunchPreset::default();

    let mut actual = Vec::new();
    for name in ["reviewer", "tiered-reviewer"] {
        let mut resolved = super::resolve_launch(
            &launch,
            ProfileScope::Agents,
            &machine.agents.commands,
            Some(name),
            &selection,
            EmbeddedAdmission::None,
        )
        .unwrap();
        finalize_launch_layout(
            &mut resolved.layout,
            LaunchFinalizeOptions {
                smart_compact: None,
                harness: None,
                permission_mode: None,
                isolation: None,
                preset: &empty_preset,
                passthrough: &[],
                budget: None,
                max_turns: None,
                machine_config: Some(&machine),
            },
        )
        .unwrap();
        let cell = resolved.layout.agent_cells().next().unwrap();
        actual.push((
            name,
            cell.tuning.model.clone(),
            cell.tuning.mode.clone(),
            cell.tuning.effort.clone(),
        ));
    }

    let expected = vec![
        (
            "reviewer",
            Some(TuningSource::Profile("reviewer".to_owned())),
            Some(TuningSource::Profile("reviewer".to_owned())),
            Some(TuningSource::Profile("reviewer".to_owned())),
        ),
        (
            "tiered-reviewer",
            Some(TuningSource::Profile("tiered-reviewer".to_owned())),
            Some(TuningSource::Profile("tiered-reviewer".to_owned())),
            Some(TuningSource::Profile("tiered-reviewer".to_owned())),
        ),
    ];
    assert_eq!(actual, expected);
}

#[test]
fn finalize_warning_short_matches_palette_wording_and_keeps_display() {
    use crate::agents::definition::SkippedPresetField;
    use crate::agents::{BudgetWindow, TierSkip, TierStamp, TierUnbuildable};
    use crate::config::tiers::ModelTier;

    let now = Timestamp::from_second(2_000_000_000).unwrap();
    let until = now + jiff::SignedDuration::from_hours(2);
    let clock = crate::theme::fmt::local_clock(until, now, &jiff::tz::TimeZone::system());

    let lowered = LaunchFinalizeWarning::SkippedField {
        profile: "coder".to_owned(),
        agent: "antigravity",
        field: SkippedPresetField::EffortLowered {
            value: "max".to_owned(),
            level: "xhigh",
        },
    };
    assert_eq!(
        lowered.short(now).as_deref(),
        Some("effort max is not on antigravity; runs at xhigh")
    );
    assert_eq!(
        lowered.to_string(),
        "warning: `coder` effort max is unsupported on antigravity; launching at xhigh"
    );

    let dropped = LaunchFinalizeWarning::SkippedField {
        profile: "coder".to_owned(),
        agent: "droid",
        field: SkippedPresetField::Effort {
            value: "high".to_owned(),
            reason: None,
        },
    };
    assert_eq!(
        dropped.short(now).as_deref(),
        Some("effort high is not on droid; runs at its default")
    );
    assert_eq!(
        dropped.to_string(),
        "warning: `coder` effort high is unsupported on droid; launching without it"
    );

    let needs_model = LaunchFinalizeWarning::SkippedField {
        profile: "coder".to_owned(),
        agent: "opencode",
        field: SkippedPresetField::EffortNeedsModel("high".to_owned()),
    };
    assert_eq!(
        needs_model.short(now).as_deref(),
        Some("effort high needs a model on opencode; runs at its default")
    );

    let needs_switch = LaunchFinalizeWarning::SkippedField {
        profile: "coder".to_owned(),
        agent: "opencode",
        field: SkippedPresetField::EffortNeedsModelSwitch("high".to_owned()),
    };
    assert_eq!(
        needs_switch.short(now).as_deref(),
        Some("effort high needs --model on opencode; keeps saved level")
    );

    let fast_unsupported = LaunchFinalizeWarning::SkippedField {
        profile: "coder".to_owned(),
        agent: "antigravity",
        field: SkippedPresetField::Fast { alternative: None },
    };
    assert_eq!(fast_unsupported.short(now), None);

    let fast_off = LaunchFinalizeWarning::SkippedField {
        profile: "coder".to_owned(),
        agent: "amp",
        field: SkippedPresetField::FastOff { fix: "run /fast" },
    };
    assert_eq!(fast_off.short(now), None);

    let tier_unmoved = LaunchFinalizeWarning::TierMoved {
        profile: "coder".to_owned(),
        stamp: TierStamp {
            tier: ModelTier::Senior,
            model: "sonnet".to_owned(),
            used_tier: None,
            skipped: Vec::new(),
            unbuildable: Vec::new(),
        },
    };
    assert_eq!(tier_unmoved.short(now), None);

    let tier_logged_out = LaunchFinalizeWarning::TierMoved {
        profile: "coder".to_owned(),
        stamp: TierStamp {
            tier: ModelTier::Senior,
            model: "astra".to_owned(),
            used_tier: None,
            skipped: vec![TierSkip {
                model: "opus".to_owned(),
                reason: TierSkipReason::LoggedOut,
            }],
            unbuildable: Vec::new(),
        },
    };
    assert_eq!(
        tier_logged_out.short(now).as_deref(),
        Some("tier senior skipped opus: logged out")
    );

    let tier_exhausted = LaunchFinalizeWarning::TierMoved {
        profile: "coder".to_owned(),
        stamp: TierStamp {
            tier: ModelTier::Senior,
            model: "astra".to_owned(),
            used_tier: None,
            skipped: vec![TierSkip {
                model: "opus".to_owned(),
                reason: TierSkipReason::Exhausted { until: Some(until) },
            }],
            unbuildable: Vec::new(),
        },
    };
    assert_eq!(
        tier_exhausted.short(now),
        Some(format!("tier senior skipped opus: out until {clock}"))
    );

    let tier_exhausted_no_until = LaunchFinalizeWarning::TierMoved {
        profile: "coder".to_owned(),
        stamp: TierStamp {
            tier: ModelTier::Senior,
            model: "astra".to_owned(),
            used_tier: None,
            skipped: vec![TierSkip {
                model: "opus".to_owned(),
                reason: TierSkipReason::Exhausted { until: None },
            }],
            unbuildable: Vec::new(),
        },
    };
    assert_eq!(
        tier_exhausted_no_until.short(now).as_deref(),
        Some("tier senior skipped opus: exhausted")
    );

    let tier_daily_cap = LaunchFinalizeWarning::TierMoved {
        profile: "coder".to_owned(),
        stamp: TierStamp {
            tier: ModelTier::Senior,
            model: "astra".to_owned(),
            used_tier: None,
            skipped: vec![TierSkip {
                model: "opus".to_owned(),
                reason: TierSkipReason::DailyCap {
                    spend_usd: serde_json::Number::from(12),
                    cap_usd: serde_json::Number::from(10),
                    window: None,
                },
            }],
            unbuildable: Vec::new(),
        },
    };
    assert_eq!(
        tier_daily_cap.short(now).as_deref(),
        Some("tier senior skipped opus: daily cap $12 of $10")
    );

    let tier_monthly_and_unbuildable = LaunchFinalizeWarning::TierMoved {
        profile: "coder".to_owned(),
        stamp: TierStamp {
            tier: ModelTier::Principal,
            model: "neon".to_owned(),
            used_tier: None,
            skipped: vec![TierSkip {
                model: "astra".to_owned(),
                reason: TierSkipReason::DailyCap {
                    spend_usd: serde_json::Number::from(55),
                    cap_usd: serde_json::Number::from(50),
                    window: Some(BudgetWindow::Month),
                },
            }],
            unbuildable: vec![TierUnbuildable {
                model: "opus".to_owned(),
                error: "cannot run".to_owned(),
            }],
        },
    };
    assert_eq!(
        tier_monthly_and_unbuildable.short(now).as_deref(),
        Some("tier principal skipped opus: not buildable; astra: monthly cap $55 of $50")
    );

    let remapped = LaunchFinalizeWarning::PermissionModeRemapped {
        profile: "brain".to_owned(),
        agent: "antigravity",
        requested: PermissionMode::AutoApprove,
        effective: PermissionMode::Auto,
    };
    assert_eq!(
        remapped.short(now).as_deref(),
        Some("auto-approve is not on antigravity; runs in auto mode")
    );
    assert!(
        remapped
            .to_string()
            .contains("antigravity does not support auto-approve")
    );

    let as_yolo = LaunchFinalizeWarning::AutoApproveRunsAsYolo {
        profile: "coder".to_owned(),
        agent: "codex",
    };
    assert_eq!(
        as_yolo.short(now).as_deref(),
        Some("auto-approve runs as yolo on codex")
    );

    let non_row = [
        LaunchFinalizeWarning::SkippedField {
            profile: "coder".to_owned(),
            agent: "codex",
            field: SkippedPresetField::CodeMode,
        },
        LaunchFinalizeWarning::SkippedField {
            profile: "coder".to_owned(),
            agent: "codex",
            field: SkippedPresetField::AutoCompact("200k".to_owned()),
        },
        LaunchFinalizeWarning::CellNotice {
            profile: "coder".to_owned(),
            kind: AgentKind::new_unchecked("codex"),
            notice: crate::harness::spec::CellNotice::ToolsNotApplied,
        },
        LaunchFinalizeWarning::LaterModelWins {
            profile: "coder".to_owned(),
            setting: "--model a".to_owned(),
            model: "b".to_owned(),
        },
        LaunchFinalizeWarning::DeclaredFieldWins {
            profile: "coder".to_owned(),
            setting: "--effort low".to_owned(),
            field: "effort",
            value: "high".to_owned(),
        },
        LaunchFinalizeWarning::DeclaredPromptWins {
            profile: "coder".to_owned(),
            setting: "--system-prompt-file a".to_owned(),
        },
    ];
    for warning in non_row {
        assert_eq!(warning.short(now), None, "{warning:?}");
    }
}

#[test]
fn launch_availability_check_account_reports_cached_status_and_strict_cache_errors() {
    use crate::agents::account::{
        AccountProbeError, AccountsCache, ProviderRecord, RateLimitCacheEntry, RateLimitsCache,
        RecordedLogin,
    };
    use crate::agents::{AgentRateLimits, RateLimitWindow, RateLimitWindowScope};

    let root = tempfile::tempdir().unwrap();
    let id = crate::WorkspaceId::from_project_root(root.path());
    let runtime = RuntimePaths::under(id.clone(), root.path()).unwrap();
    let state = StatePaths::under(id, root.path()).unwrap();
    runtime.ensure_dirs().unwrap();
    state.ensure_dirs().unwrap();

    let now = Timestamp::from_second(2_000_000_000).unwrap();
    let now_ms = now.as_millisecond() as u64;
    let checked_at = Timestamp::from_millisecond((now_ms - 60_000) as i64).unwrap();
    let checked_ms = checked_at.as_millisecond() as u64;
    let ttl_ms = crate::agents::account::ACCOUNTS_TTL.as_millis() as u64;

    let claude_default = crate::ids::LoginKey::default_for(AgentKind::new_unchecked("claude"));
    let claude_work =
        crate::ids::LoginKey::new(AgentKind::new_unchecked("claude"), "work".parse().unwrap());
    let hermes_default = crate::ids::LoginKey::default_for(AgentKind::new_unchecked("hermes"));

    let config = MachineConfig::default();
    let cold =
        LaunchAvailability::read_account(&runtime, &state, &config, claude_default.clone(), now)
            .expect("missing accounts.json reads cleanly");
    assert_eq!(
        cold.check_account(&claude_default.kind, &claude_default.name, Some("opus")),
        AccountCheck {
            status: CachedAccountStatus::Unknown,
            checked_at: None,
        }
    );

    let accounts_path = runtime.shared_accounts_path();
    std::fs::write(&accounts_path, "{corrupt json").unwrap();
    let corrupt_err =
        LaunchAvailability::read_account(&runtime, &state, &config, claude_default.clone(), now)
            .err()
            .expect("corrupt accounts.json must fail read_account");
    assert_eq!(corrupt_err.to_string(), "account cache unreadable");
    let corrupt_sources: Vec<String> = corrupt_err
        .chain()
        .skip(1)
        .map(ToString::to_string)
        .collect();
    assert!(
        corrupt_sources.len() >= 2
            && corrupt_sources[0].contains(&accounts_path.display().to_string()),
        "corrupt accounts.json source chain must retain path and parse cause: {corrupt_sources:?}"
    );
    std::fs::remove_file(&accounts_path).unwrap();
    std::fs::create_dir(&accounts_path).unwrap();
    let read_err =
        LaunchAvailability::read_account(&runtime, &state, &config, claude_default.clone(), now)
            .err()
            .expect("unreadable accounts.json must fail read_account");
    assert_eq!(read_err.to_string(), "account cache unreadable");
    let read_sources: Vec<String> = read_err.chain().skip(1).map(ToString::to_string).collect();
    assert!(
        read_sources.len() >= 2 && read_sources[0].contains(&accounts_path.display().to_string()),
        "unreadable accounts.json source chain must retain path and io cause: {read_sources:?}"
    );
    std::fs::remove_dir(&accounts_path).unwrap();

    let record = |ok: bool, login: RecordedLogin, at_ms: u64| ProviderRecord {
        probed_at_ms: now_ms,
        ok,
        consecutive_failures: u32::from(!ok),
        probe_error: (!ok).then_some(AccountProbeError::SpawnFailed),
        login: Some(login),
        login_at_ms: Some(at_ms),
        ..Default::default()
    };

    crate::disk::atomic::write_temp_then_rename_cache(
        &runtime.shared_accounts_path(),
        &AccountsCache {
            logins: [
                (
                    claude_default.clone(),
                    record(true, RecordedLogin::LoggedIn, checked_ms),
                ),
                (
                    claude_work.clone(),
                    record(true, RecordedLogin::LoggedOut, checked_ms),
                ),
                (
                    hermes_default.clone(),
                    record(false, RecordedLogin::LoggedOut, now_ms - ttl_ms),
                ),
            ]
            .into(),
        },
    )
    .unwrap();

    let ready =
        LaunchAvailability::read_account(&runtime, &state, &config, claude_default.clone(), now)
            .unwrap();
    assert_eq!(
        ready.check_account(&claude_default.kind, &claude_default.name, Some("opus")),
        AccountCheck {
            status: CachedAccountStatus::Ready,
            checked_at: Some(checked_at),
        }
    );

    let logged_out =
        LaunchAvailability::read_account(&runtime, &state, &config, claude_work.clone(), now)
            .unwrap();
    assert_eq!(
        logged_out.check_account(&claude_work.kind, &claude_work.name, Some("opus")),
        AccountCheck {
            status: CachedAccountStatus::Unavailable(TierSkipReason::LoggedOut),
            checked_at: Some(checked_at),
        }
    );

    let non_family =
        LaunchAvailability::read_account(&runtime, &state, &config, hermes_default.clone(), now)
            .unwrap();
    assert_eq!(
        non_family.check_account(&hermes_default.kind, &hermes_default.name, None),
        AccountCheck {
            status: CachedAccountStatus::Unavailable(TierSkipReason::LoggedOut),
            checked_at: Some(Timestamp::from_millisecond((now_ms - ttl_ms) as i64).unwrap()),
        }
    );

    let reset = now + jiff::SignedDuration::from_hours(3);
    crate::disk::atomic::write_temp_then_rename_cache(
        &RateLimitsCache::shared_path(&runtime),
        &RateLimitsCache {
            entries: [(
                claude_default.clone().into(),
                RateLimitCacheEntry {
                    limits: AgentRateLimits {
                        windows: vec![RateLimitWindow {
                            scope: Some(RateLimitWindowScope {
                                id: "model:opus".into(),
                                label: "opus".into(),
                            }),
                            used_percentage: Some(100),
                            duration_mins: Some(300),
                            resets_at: Some(reset),
                            ..Default::default()
                        }],
                    },
                    ..Default::default()
                },
            )]
            .into(),
            ..Default::default()
        },
    )
    .unwrap();
    let exhausted =
        LaunchAvailability::read_account(&runtime, &state, &config, claude_default.clone(), now)
            .unwrap();
    assert_eq!(
        exhausted.check_account(&claude_default.kind, &claude_default.name, Some("opus")),
        AccountCheck {
            status: CachedAccountStatus::Unavailable(TierSkipReason::Exhausted {
                until: Some(reset),
            }),
            checked_at: Some(checked_at),
        }
    );
    assert_eq!(
        exhausted.check_account(&claude_default.kind, &claude_default.name, Some("sonnet")),
        AccountCheck {
            status: CachedAccountStatus::Ready,
            checked_at: Some(checked_at),
        }
    );

    let stale_at = Timestamp::from_millisecond((now_ms - ttl_ms - 1) as i64).unwrap();
    crate::disk::atomic::write_temp_then_rename_cache(
        &runtime.shared_accounts_path(),
        &AccountsCache {
            logins: [(
                claude_work.clone(),
                record(
                    false,
                    RecordedLogin::LoggedOut,
                    stale_at.as_millisecond() as u64,
                ),
            )]
            .into(),
        },
    )
    .unwrap();
    let stale =
        LaunchAvailability::read_account(&runtime, &state, &config, claude_work.clone(), now)
            .unwrap();
    assert_eq!(
        stale.check_account(&claude_work.kind, &claude_work.name, Some("opus")),
        AccountCheck {
            status: CachedAccountStatus::Unknown,
            checked_at: Some(stale_at),
        }
    );
}
