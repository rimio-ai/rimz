//! Posture replay: the profile-declared settings a resumed session comes back
//! with, and how a broken profile degrades instead of stranding the session.

use super::*;

#[test]
fn mini_relaunch_replays_each_name_source_and_current_definition() {
    let profiles = project_profiles(&[
        (
            "worker",
            "description: Mini worker\nharness: opencode-mini\n",
        ),
        ("plain", "description: Plain opencode\nharness: opencode\n"),
    ]);
    let actual = [
        (Some("worker"), None, true),
        (Some("opencode-mini"), None, true),
        (Some("plain"), Some("opencode-mini"), true),
        (Some("worker"), Some("opencode"), false),
    ]
    .map(|(name, base, mini)| {
        let record = crate::agents::LaunchRecord {
            agent: base.map(str::to_owned),
            ..Default::default()
        };
        let posture = resolve_posture(
            PostureRequest {
                record: Some(&record),
                profile: name,
                kind: &AgentKind::new_unchecked("opencode"),
                stamped_mode: None,
                stamped_tier: None,
                stamped_middleware: None,
                stamped_labels: None,
            },
            &profiles,
            None,
        );
        (
            posture.degraded.is_none(),
            posture.launch.args.first().map(String::as_str) == Some("mini"),
            mini,
        )
    });
    assert_eq!(
        actual,
        [
            (true, true, true),
            (true, true, true),
            (true, true, true),
            (true, false, false)
        ]
    );
    let mut profiles =
        project_profiles(&[("worker", "description: Plain worker\nharness: opencode\n")]);
    let posture = posture_for("opencode", Some("worker"), None, &profiles);
    assert!(posture.degraded.is_none());
    assert!(!posture.launch.args.iter().any(|arg| arg == "mini"));
    profiles.0.remove("worker");
    let posture = posture_for("opencode", Some("worker"), None, &profiles);
    assert!(posture.degraded.is_some());
    assert!(!posture.launch.args.iter().any(|arg| arg == "mini"));
}

#[test]
fn null_mode_resumes_default_with_or_without_records_profiles_and_degradation() {
    for (kind, expected) in [
        ("claude", PermissionMode::Auto),
        ("codex", PermissionMode::Auto),
        ("opencode", PermissionMode::Auto),
        ("pi", PermissionMode::Yolo),
    ] {
        for recorded in [false, true] {
            for (name, configured_kind, degraded) in [
                (None, kind, false),
                (Some("worker"), kind, false),
                (Some("gone"), kind, true),
                (Some("worker"), "qwen", true),
            ] {
                let record = crate::agents::LaunchRecord::default();
                let posture = resolve_posture(
                    PostureRequest {
                        record: recorded.then_some(&record),
                        profile: name,
                        kind: &AgentKind::new_unchecked(kind),
                        stamped_mode: None,
                        stamped_tier: None,
                        stamped_middleware: None,
                        stamped_labels: None,
                    },
                    &profiles("worker", profile(configured_kind)),
                    None,
                );
                assert_eq!(
                    posture.degraded.is_some(),
                    degraded,
                    "{kind} {name:?} {recorded}"
                );
                assert_eq!(
                    posture.launch.mode,
                    Some(expected),
                    "{kind} {name:?} {recorded}"
                );
                assert_eq!(
                    posture.launch.args,
                    crate::agents::spec_by_kind(kind)
                        .unwrap()
                        .launch
                        .permission_args(expected)
                );
            }
        }
    }
}

#[test]
fn replayed_modes_map_to_supported_permission_modes() {
    for (kind, expected) in [
        ("opencode", PermissionMode::Auto),
        ("pi", PermissionMode::Yolo),
    ] {
        let posture = posture_for(kind, None, Some(PermissionMode::Ask), &no_profiles());
        assert_eq!(posture.launch.mode, Some(expected));
        assert!(posture.launch.args.is_empty());
    }
}

#[test]
fn recorded_agent_override_resolves_defaults_for_its_kind() {
    let mut worker = profile("claude");
    worker.kind_defaults = true;
    let profiles = profiles("worker", worker);
    let mut actual = Vec::new();
    for (kind, base) in [("claude", None), ("qwen", Some("qwen"))] {
        let record = crate::agents::LaunchRecord {
            agent: base.map(str::to_owned),
            ..Default::default()
        };
        let posture = resolve_posture(
            PostureRequest {
                record: base.map(|_| &record),
                profile: Some("worker"),
                kind: &AgentKind::new_unchecked(kind),
                stamped_mode: None,
                stamped_tier: None,
                stamped_middleware: None,
                stamped_labels: None,
            },
            &profiles,
            None,
        );
        actual.push((posture.degraded, posture.launch.mode, posture.launch.effort));
    }
    assert_eq!(
        actual,
        [
            (None, Some(PermissionMode::Auto), Some("xhigh".into())),
            (None, None, None),
        ]
    );
}

#[test]
fn resumed_tools_policy_reaches_the_exec_request() {
    let mut actual = Vec::new();
    for tools in [vec!["Bash"], vec!["Skill", "Read"]] {
        let mut worker = profile("claude");
        worker.tools = Some(
            crate::agents::ToolSet::parse(
                &tools.into_iter().map(str::to_owned).collect::<Vec<_>>(),
            )
            .unwrap(),
        );
        let profiles = profiles("worker", worker);
        let posture = posture_for("claude", Some("worker"), None, &profiles);
        assert!(posture.degraded.is_none(), "{:?}", posture.degraded);
        let request = posture.launch.exec_request(
            AgentKind::new_unchecked("claude"),
            crate::harness::launch::ExecAction::Resume {
                session_id: "session".into(),
                extra_args: Vec::new(),
            },
        );
        let cell = posture
            .launch
            .into_cell(AgentKind::new_unchecked("claude"), Some("worker".into()));
        actual.push((cell.no_skill_tool, request.no_skill_tool));
    }
    assert_eq!(actual, [(true, true), (false, false)]);
    assert!(!bare_posture(None, &AgentKind::new_unchecked("claude")).no_skill_tool);
}

#[test]
fn recorded_posture_replays_verbatim_model_without_observed_switch() {
    let profiles = profiles("planner", routed_profile());
    let record = crate::agents::LaunchRecord {
        model: Some("opus[1m]".into()),
        effort: Some("high".into()),
        fast: None,
        agent: None,
        auto_compact: None,
        ..Default::default()
    };
    let stamp = tier_stamp("opus");
    for profile in [Some("planner"), None] {
        let posture = resolve_posture(
            PostureRequest {
                record: Some(&record),
                profile,
                kind: &AgentKind::new_unchecked("claude"),
                stamped_mode: None,
                stamped_tier: Some(&stamp),
                stamped_middleware: None,
                stamped_labels: None,
            },
            &profiles,
            None,
        );
        assert!(posture.degraded.is_none(), "{:?}", posture.degraded);
        assert_eq!(posture.launch.model, record.model);
        assert_eq!(posture.launch.effort, record.effort);
        assert!(posture.launch.tier.is_none());
    }
    let matching = crate::agents::LaunchRecord {
        model: Some(stamp.model.clone()),
        ..record
    };
    let posture = resolve_posture(
        PostureRequest {
            record: Some(&matching),
            profile: Some("planner"),
            kind: &AgentKind::new_unchecked("claude"),
            stamped_mode: None,
            stamped_tier: Some(&stamp),
            stamped_middleware: None,
            stamped_labels: None,
        },
        &profiles,
        None,
    );
    assert!(posture.degraded.is_none(), "{:?}", posture.degraded);
    assert_eq!(posture.launch.tier, Some(stamp));
}

#[test]
fn recorded_code_mode_replays_over_the_current_profile() {
    use crate::harness::spec::TuningSource;

    let resolve = |text: &str,
                   tools: Option<&[&str]>,
                   kind: &str,
                   record: Option<&crate::agents::LaunchRecord>| {
        let mut profile: Profile = toml::from_str(text).unwrap();
        profile.tools = tools.map(|entries| {
            let owned: Vec<String> = entries.iter().map(|entry| (*entry).to_owned()).collect();
            crate::agents::ToolSet::parse(&owned).unwrap()
        });
        resolve_posture(
            PostureRequest {
                record,
                profile: Some("coder"),
                kind: &AgentKind::new_unchecked(kind),
                stamped_mode: None,
                stamped_tier: None,
                stamped_middleware: None,
                stamped_labels: None,
            },
            &profiles("coder", profile),
            None,
        )
    };
    let count = |args: &[String], needle: &[&str]| {
        args.windows(needle.len())
            .filter(|part| part.iter().zip(needle).all(|(arg, want)| arg == want))
            .count()
    };
    let tools_arg = |args: &[String]| {
        args.windows(2)
            .find_map(|pair| (pair[0] == "--tools").then(|| pair[1].clone()))
    };
    let rec = |code_mode| crate::agents::LaunchRecord {
        code_mode,
        ..Default::default()
    };

    // Codex: recorded on/off wins over any profile value and re-renders exact -c switches;
    // a record without code_mode follows the current profile without pinning it onto the record.
    let codex_on = ["-c", "features.code_mode_only=true"];
    let codex_off = [
        "-c",
        "features.code_mode=false",
        "-c",
        "features.code_mode_only=false",
    ];
    let mut codex_cases = Vec::new();
    for (profile_text, recorded, want, want_source) in [
        (
            "agent = \"codex\"\ncode-mode = false",
            Some(Some(true)),
            Some(true),
            Some(TuningSource::Recorded),
        ),
        (
            "agent = \"codex\"",
            Some(Some(true)),
            Some(true),
            Some(TuningSource::Recorded),
        ),
        (
            "agent = \"codex\"\ncode-mode = true",
            Some(Some(false)),
            Some(false),
            Some(TuningSource::Recorded),
        ),
        (
            "agent = \"codex\"",
            Some(Some(false)),
            Some(false),
            Some(TuningSource::Recorded),
        ),
        (
            "agent = \"codex\"\ncode-mode = true",
            Some(None),
            Some(true),
            Some(TuningSource::Profile("coder".into())),
        ),
        (
            "agent = \"codex\"\ncode-mode = false",
            Some(None),
            Some(false),
            Some(TuningSource::Profile("coder".into())),
        ),
        (
            "agent = \"codex\"\ncode-mode = \"auto\"",
            Some(None),
            None,
            Some(TuningSource::Profile("coder".into())),
        ),
        (
            "agent = \"codex\"\ncode-mode = true",
            None,
            Some(true),
            Some(TuningSource::Profile("coder".into())),
        ),
    ] {
        let storage = recorded.map(rec);
        let posture = resolve(profile_text, None, "codex", storage.as_ref());
        assert!(posture.degraded.is_none(), "{:?}", posture.degraded);
        let replayed_record = crate::agents::LaunchRecord::replay_or_new(
            posture.launch.record.as_deref(),
            posture.launch.model.as_deref(),
            posture.launch.effort.as_deref(),
            posture.launch.fast,
        );
        codex_cases.push((
            (profile_text, recorded),
            (
                posture.launch.code_mode,
                posture.launch.record.as_deref().map(|r| r.code_mode),
                replayed_record.code_mode,
                posture.launch.tuning.code_mode,
                count(&posture.launch.args, &codex_on),
                count(&posture.launch.args, &codex_off),
            ),
            (
                want,
                recorded,
                recorded.flatten(),
                want_source,
                usize::from(want == Some(true)),
                usize::from(want == Some(false)),
            ),
        ));
    }
    assert_eq!(
        codex_cases
            .iter()
            .map(|(k, got, _)| (*k, got.clone()))
            .collect::<Vec<_>>(),
        codex_cases
            .iter()
            .map(|(k, _, want)| (*k, want.clone()))
            .collect::<Vec<_>>(),
    );

    // Pi: recorded value drives --tools +codemode (no list) and codemode (with tools list).
    let pi_switch = ["--tools", "+codemode"];
    let read_tools: &[&str] = &["Read"];
    let mut pi_cases = Vec::new();
    for (profile_text, tools, recorded, want, want_source, want_tools) in [
        (
            "agent = \"pi\"\ncode-mode = false",
            None,
            Some(Some(true)),
            Some(true),
            Some(TuningSource::Recorded),
            Some("+codemode"),
        ),
        (
            "agent = \"pi\"\ncode-mode = true",
            None,
            Some(Some(false)),
            Some(false),
            Some(TuningSource::Recorded),
            None,
        ),
        (
            "agent = \"pi\"\ncode-mode = false",
            Some(read_tools),
            Some(Some(true)),
            Some(true),
            Some(TuningSource::Recorded),
            Some("read,codemode"),
        ),
        (
            "agent = \"pi\"\ncode-mode = true",
            Some(read_tools),
            Some(Some(false)),
            Some(false),
            Some(TuningSource::Recorded),
            Some("read"),
        ),
        (
            "agent = \"pi\"\ncode-mode = true",
            None,
            Some(None),
            Some(true),
            Some(TuningSource::Profile("coder".into())),
            Some("+codemode"),
        ),
        (
            "agent = \"pi\"\ncode-mode = false",
            None,
            Some(None),
            Some(false),
            Some(TuningSource::Profile("coder".into())),
            None,
        ),
        (
            "agent = \"pi\"\ncode-mode = \"auto\"",
            None,
            Some(None),
            None,
            Some(TuningSource::Profile("coder".into())),
            None,
        ),
        (
            "agent = \"pi\"\ncode-mode = true",
            None,
            None,
            Some(true),
            Some(TuningSource::Profile("coder".into())),
            Some("+codemode"),
        ),
    ] {
        let storage = recorded.map(rec);
        let posture = resolve(profile_text, tools, "pi", storage.as_ref());
        assert!(posture.degraded.is_none(), "{:?}", posture.degraded);
        pi_cases.push((
            (profile_text, tools.is_some(), recorded),
            (
                posture.launch.code_mode,
                posture.launch.record.as_deref().map(|r| r.code_mode),
                posture.launch.tuning.code_mode,
                tools_arg(&posture.launch.args),
            ),
            (want, recorded, want_source, want_tools.map(str::to_owned)),
        ));
    }
    assert_eq!(
        pi_cases
            .iter()
            .map(|(k, got, _)| (*k, got.clone()))
            .collect::<Vec<_>>(),
        pi_cases
            .iter()
            .map(|(k, _, want)| (*k, want.clone()))
            .collect::<Vec<_>>(),
    );
    let fresh_pi = crate::harness::spec::profile_cell(
        "coder",
        &profiles(
            "coder",
            toml::from_str("agent = \"pi\"\ncode-mode = true").unwrap(),
        ),
    )
    .unwrap();
    let empty_record = rec(None);
    let pi_unrecorded = resolve(
        "agent = \"pi\"\ncode-mode = true",
        None,
        "pi",
        Some(&empty_record),
    );
    assert_eq!(pi_unrecorded.launch.args, fresh_pi.args);
    assert!(
        pi_unrecorded
            .launch
            .args
            .windows(2)
            .any(|part| part == pi_switch)
    );

    // Claude: recorded value drives LaunchParams::code_mode and REPL/Poll in rendered --tools.
    let mut claude_cases = Vec::new();
    for (profile_text, tools, recorded, want, want_source, want_tools) in [
        (
            "agent = \"claude\"\ncode-mode = false",
            Some(read_tools),
            Some(Some(true)),
            Some(true),
            Some(TuningSource::Recorded),
            Some("Read,REPL,Poll"),
        ),
        (
            "agent = \"claude\"\ncode-mode = true",
            Some(read_tools),
            Some(Some(false)),
            Some(false),
            Some(TuningSource::Recorded),
            Some("Read"),
        ),
        (
            "agent = \"claude\"\ncode-mode = true",
            None,
            Some(None),
            Some(true),
            Some(TuningSource::Profile("coder".into())),
            None,
        ),
        (
            "agent = \"claude\"\ncode-mode = false",
            None,
            Some(None),
            Some(false),
            Some(TuningSource::Profile("coder".into())),
            None,
        ),
        (
            "agent = \"claude\"\ncode-mode = \"off\"",
            None,
            None,
            Some(false),
            Some(TuningSource::Profile("coder".into())),
            None,
        ),
    ] {
        let storage = recorded.map(rec);
        let posture = resolve(profile_text, tools, "claude", storage.as_ref());
        assert!(posture.degraded.is_none(), "{:?}", posture.degraded);
        claude_cases.push((
            (profile_text, tools.is_some(), recorded),
            (
                posture.launch.code_mode,
                posture.launch.record.as_deref().map(|r| r.code_mode),
                posture.launch.tuning.code_mode,
                tools_arg(&posture.launch.args),
            ),
            (want, recorded, want_source, want_tools.map(str::to_owned)),
        ));
    }
    assert_eq!(
        claude_cases
            .iter()
            .map(|(k, got, _)| (*k, got.clone()))
            .collect::<Vec<_>>(),
        claude_cases
            .iter()
            .map(|(k, _, want)| (*k, want.clone()))
            .collect::<Vec<_>>(),
    );

    // Unsupported kind drops code_mode from both the posture and its record.
    for recorded in [Some(true), Some(false), None] {
        let record = rec(recorded);
        let copilot = resolve(
            "agent = \"copilot\"\ncode-mode = true",
            None,
            "copilot",
            Some(&record),
        );
        assert!(copilot.degraded.is_none(), "{:?}", copilot.degraded);
        assert_eq!(copilot.launch.code_mode, None, "{recorded:?}");
        assert_eq!(
            copilot.launch.record.as_deref().and_then(|r| r.code_mode),
            None,
            "{recorded:?}"
        );
    }

    // A posture with no record and no profile stays bare with no code mode.
    let bare = resolve_posture(
        PostureRequest {
            record: None,
            profile: None,
            kind: &AgentKind::new_unchecked("claude"),
            stamped_mode: None,
            stamped_tier: None,
            stamped_middleware: None,
            stamped_labels: None,
        },
        &ProfilesConfig::default(),
        None,
    );
    assert!(bare.degraded.is_none(), "{:?}", bare.degraded);
    assert_eq!(bare.launch.code_mode, None);
    assert!(bare.launch.record.is_none());
}

#[test]
fn bare_fallback_keeps_recorded_code_mode_and_switch_argv() {
    use crate::harness::spec::TuningSource;

    let codex_on = vec!["-c", "features.code_mode_only=true"];
    let codex_off = vec![
        "-c",
        "features.code_mode=false",
        "-c",
        "features.code_mode_only=false",
    ];
    let pi_on = vec!["--tools", "+codemode"];

    let mut cases = Vec::new();
    for (cause, kind, recorded, loop_section, want_cm, want_args) in [
        // Missing profile with code_mode as the record's only content.
        ("missing", "claude", Some(true), None, Some(true), vec![]),
        ("missing", "claude", Some(false), None, Some(false), vec![]),
        ("missing", "claude", None, None, None, vec![]),
        (
            "missing",
            "codex",
            Some(true),
            None,
            Some(true),
            codex_on.clone(),
        ),
        (
            "missing",
            "codex",
            Some(false),
            None,
            Some(false),
            codex_off.clone(),
        ),
        ("missing", "pi", Some(true), None, Some(true), pi_on.clone()),
        ("missing", "pi", Some(false), None, Some(false), vec![]),
        ("missing", "opencode", Some(true), None, Some(true), vec![]),
        (
            "missing",
            "opencode",
            Some(false),
            None,
            Some(false),
            vec![],
        ),
        ("missing", "copilot", Some(true), None, None, vec![]),
        // Kind-changed profile keeps code_mode + switch argv and loop_section beside it.
        (
            "kind_changed",
            "claude",
            Some(true),
            Some("Keep the loop brief."),
            Some(true),
            vec![],
        ),
        ("kind_changed", "claude", None, None, None, vec![]),
        (
            "kind_changed",
            "codex",
            Some(true),
            None,
            Some(true),
            codex_on.clone(),
        ),
        (
            "kind_changed",
            "pi",
            Some(true),
            None,
            Some(true),
            pi_on.clone(),
        ),
    ] {
        let profiles_cfg = if cause == "missing" {
            ProfilesConfig::default()
        } else {
            let other = if kind == "claude" { "pi" } else { "claude" };
            let other_profile: Profile =
                toml::from_str(&format!("agent = \"{other}\"\ncode-mode = true")).unwrap();
            profiles("coder", other_profile)
        };
        let record = crate::agents::LaunchRecord {
            code_mode: recorded,
            loop_section: loop_section.map(str::to_owned),
            ..Default::default()
        };
        let posture = resolve_posture(
            PostureRequest {
                record: Some(&record),
                profile: Some("coder"),
                kind: &AgentKind::new_unchecked(kind),
                stamped_mode: None,
                stamped_tier: None,
                stamped_middleware: None,
                stamped_labels: None,
            },
            &profiles_cfg,
            None,
        );
        assert!(posture.degraded.is_some(), "{cause} {kind} {recorded:?}");
        let expected_record =
            (want_cm.is_some() || loop_section.is_some()).then(|| crate::agents::LaunchRecord {
                code_mode: want_cm,
                loop_section: loop_section.map(str::to_owned),
                ..Default::default()
            });
        let mut expected_args = bare_posture(None, &AgentKind::new_unchecked(kind)).args;
        expected_args.extend(want_args.into_iter().map(str::to_owned));
        cases.push((
            (cause, kind, recorded, loop_section),
            (
                posture.launch.code_mode,
                posture.launch.tuning.code_mode,
                posture.launch.record.as_deref().cloned(),
                posture.launch.args,
            ),
            (
                want_cm,
                want_cm.map(|_| TuningSource::Recorded),
                expected_record,
                expected_args,
            ),
        ));
    }
    assert_eq!(
        cases
            .iter()
            .map(|(k, got, _)| (*k, got.clone()))
            .collect::<Vec<_>>(),
        cases
            .iter()
            .map(|(k, _, want)| (*k, want.clone()))
            .collect::<Vec<_>>(),
    );
}

#[test]
fn recorded_fast_replays_over_the_current_profile() {
    let switch = ["-c", "service_tier=fast", "-c", "features.fast_mode=true"];
    let resolve = |profile: Profile, record: Option<&crate::agents::LaunchRecord>| {
        let posture = resolve_posture(
            PostureRequest {
                record,
                profile: Some("coder"),
                kind: &AgentKind::new_unchecked("codex"),
                stamped_mode: None,
                stamped_tier: None,
                stamped_middleware: None,
                stamped_labels: None,
            },
            &profiles("coder", profile),
            None,
        );
        assert!(posture.degraded.is_none(), "{:?}", posture.degraded);
        posture.launch
    };
    let record = |fast| crate::agents::LaunchRecord {
        fast,
        ..Default::default()
    };
    let fast_profile: Profile = toml::from_str("agent = \"codex\"\nfast = true").unwrap();
    let off_profile: Profile = toml::from_str("agent = \"codex\"\nfast = false").unwrap();
    let off = ["-c", "service_tier=default"];
    let count = |args: &[String], switch: &[&str]| {
        args.windows(switch.len())
            .filter(|part| part.iter().zip(switch).all(|(arg, want)| arg == want))
            .count()
    };

    // The record wins over the profile, like model, and leaves at most one switch: a
    // `--fast` launch stays on, a `--no-fast` launch stays forced off, and a record
    // without `fast` (auto, or written before off was forced) renders nothing.
    for (profile, recorded, want) in [
        (profile("codex"), Some(true), Some(true)),
        (off_profile.clone(), Some(true), Some(true)),
        (fast_profile.clone(), Some(false), Some(false)),
        (profile("codex"), Some(false), Some(false)),
        (fast_profile.clone(), None, None),
        (off_profile.clone(), None, None),
    ] {
        let posture = resolve(profile.clone(), Some(&record(recorded)));
        let case = format!("{:?} over {:?}: {:?}", recorded, profile.fast, posture.args);
        assert_eq!(posture.fast, want, "{case}");
        assert_eq!(posture.record.as_deref().unwrap().fast, want, "{case}");
        assert_eq!(
            count(&posture.args, &switch),
            usize::from(want == Some(true)),
            "{case}"
        );
        assert_eq!(
            count(&posture.args, &off),
            usize::from(want == Some(false)),
            "{case}"
        );
    }

    // A legacy row without a record follows the profile.
    let posture = resolve(fast_profile, None);
    assert_eq!(posture.fast, Some(true));
    assert_eq!(count(&posture.args, &switch), 1);
    let posture = resolve(off_profile, None);
    assert_eq!(posture.fast, Some(false));
    assert_eq!(count(&posture.args, &off), 1);
}

#[test]
fn pi_recorded_fast_replays_without_argv_or_warnings() {
    let record = crate::agents::LaunchRecord {
        fast: Some(true),
        ..Default::default()
    };
    let posture = resolve_posture(
        PostureRequest {
            record: Some(&record),
            profile: Some("worker"),
            kind: &AgentKind::new_unchecked("pi"),
            stamped_mode: None,
            stamped_tier: None,
            stamped_middleware: None,
            stamped_labels: None,
        },
        &profiles("worker", profile("pi")),
        None,
    );
    let replayed = crate::agents::LaunchRecord::replay_or_new(
        posture.launch.record.as_deref(),
        posture.launch.model.as_deref(),
        posture.launch.effort.as_deref(),
        posture.launch.fast,
    );
    assert_eq!(
        (posture.launch.fast, replayed.fast),
        (Some(true), Some(true))
    );
    assert!(posture.degraded.is_none(), "{:?}", posture.degraded);
    assert!(
        posture.launch.notices.is_empty(),
        "{:?}",
        posture.launch.notices
    );
    assert!(posture.launch.args.is_empty(), "{:?}", posture.launch.args);
}

#[test]
fn resume_posture_reresolves_the_native_auto_compact_count() {
    let record: crate::agents::LaunchRecord = serde_json::from_value(serde_json::json!({
        "model": null, "effort": null, "agent": null, "auto_compact": 372_000
    }))
    .unwrap();
    for kind in ["claude", "antigravity"] {
        let actual = [Some("200k"), None].map(|configured| {
            let profiles = profiles(
                "worker",
                Profile {
                    auto_compact: configured.map(str::to_owned),
                    ..profile(kind)
                },
            );
            let posture = resolve_posture(
                PostureRequest {
                    record: Some(&record),
                    profile: Some("worker"),
                    kind: &AgentKind::new_unchecked(kind),
                    stamped_mode: None,
                    stamped_tier: None,
                    stamped_middleware: None,
                    stamped_labels: None,
                },
                &profiles,
                None,
            );
            assert!(posture.degraded.is_none(), "{kind}: {:?}", posture.degraded);
            let cell = posture
                .launch
                .into_cell(AgentKind::new_unchecked(kind), Some("worker".into()));
            (
                cell.auto_compact,
                serde_json::to_value(cell.launch.record.unwrap()).unwrap()["auto_compact"].as_u64(),
            )
        });
        assert_eq!(
            actual,
            [(Some("200000".into()), Some(200_000)), (None, None)],
            "{kind}"
        );
    }
}

#[test]
fn resume_posture_records_auto_compact_without_refinalizing_argv() {
    let record = crate::agents::LaunchRecord {
        auto_compact: Some(200_000),
        ..Default::default()
    };
    for configured in [Some("372k"), None] {
        let profiles = profiles(
            "worker",
            Profile {
                auto_compact: configured.map(str::to_owned),
                ..profile("claude")
            },
        );
        for record in [None, Some(&record)] {
            let posture = resolve_posture(
                PostureRequest {
                    record,
                    profile: Some("worker"),
                    kind: &AgentKind::new_unchecked("claude"),
                    stamped_mode: None,
                    stamped_tier: None,
                    stamped_middleware: None,
                    stamped_labels: None,
                },
                &profiles,
                None,
            );
            assert!(posture.degraded.is_none(), "{:?}", posture.degraded);
            let mut expected_args = Vec::new();
            if configured.is_some() {
                expected_args.extend(["--autocompact", "372000"]);
            }
            expected_args.extend(["--permission-mode", "auto"]);
            assert_eq!(posture.launch.args, expected_args);
            assert_eq!(posture.launch.model, None);
            assert_eq!(
                posture.launch.record.as_deref(),
                (record.is_some() || configured.is_some())
                    .then_some(crate::agents::LaunchRecord {
                        auto_compact: configured.map(|_| 372_000),
                        ..Default::default()
                    })
                    .as_ref(),
            );
        }
    }
}

#[test]
fn resume_posture_normalizes_unmapped_flags_before_recording() {
    // Resume requires a registered adapter; Copilot lacks both preset switches.
    let profiles = profiles(
        "worker",
        toml::from_str("agent = 'copilot'\nfast = true\nauto-compact = '272000'").unwrap(),
    );
    let record = crate::agents::LaunchRecord {
        fast: Some(true),
        auto_compact: Some(372_000),
        ..Default::default()
    };
    for record in [None, Some(&record)] {
        let posture = resolve_posture(
            PostureRequest {
                record,
                profile: Some("worker"),
                kind: &AgentKind::new_unchecked("copilot"),
                stamped_mode: None,
                stamped_tier: None,
                stamped_middleware: None,
                stamped_labels: None,
            },
            &profiles,
            None,
        );
        assert!(posture.degraded.is_none(), "{:?}", posture.degraded);
        assert_eq!(
            posture.launch.fast, None,
            "{record:?}: {:?}",
            posture.launch
        );
        assert!(posture.launch.args.is_empty(), "{:?}", posture.launch.args);
        let replayed = crate::agents::LaunchRecord::replay_or_new(
            posture.launch.record.as_deref(),
            posture.launch.model.as_deref(),
            posture.launch.effort.as_deref(),
            posture.launch.fast,
        );
        assert_eq!(replayed.fast, None, "{replayed:?}");
        assert_eq!(replayed.auto_compact, None);
    }
}

#[test]
fn off_and_auto_records_drop_profile_fast_field() {
    let resolve = |profile: Profile, fast| {
        let record = crate::agents::LaunchRecord {
            fast,
            ..Default::default()
        };
        let posture = resolve_posture(
            PostureRequest {
                record: Some(&record),
                profile: Some("coder"),
                kind: &AgentKind::new_unchecked("amp"),
                stamped_mode: None,
                stamped_tier: None,
                stamped_middleware: None,
                stamped_labels: None,
            },
            &profiles("coder", profile),
            None,
        );
        assert!(posture.degraded.is_none(), "{:?}", posture.degraded);
        posture.launch
    };
    let count = |args: &[String]| args.iter().filter(|arg| *arg == "--fast").count();

    // The profile's `fast = true` field is RimZ's switch, so an off record (a
    // `--no-fast` launch) and an auto one (no `fast` in the record) still drop it.
    let field: Profile = toml::from_str("agent = \"amp\"\nfast = true").unwrap();
    for recorded in [Some(false), None] {
        let posture = resolve(field.clone(), recorded);
        assert_eq!(posture.fast, recorded);
        assert_eq!(count(&posture.args), 0, "{:?}", posture.args);
    }
}

#[test]
fn recorded_model_override_keeps_the_stamped_family_render() {
    let (_root, profiles) = tiered_claude("planner", None);
    let record = crate::agents::LaunchRecord {
        model: Some("gpt-6-sol".into()),
        effort: Some("high".into()),
        fast: None,
        agent: None,
        auto_compact: None,
        ..Default::default()
    };
    let stamp = tier_stamp("astra");
    let posture = resolve_posture(
        PostureRequest {
            record: Some(&record),
            profile: Some("planner"),
            kind: &AgentKind::new_unchecked("codex"),
            stamped_mode: None,
            stamped_tier: Some(&stamp),
            stamped_middleware: None,
            stamped_labels: None,
        },
        &profiles,
        None,
    );
    assert!(posture.degraded.is_none(), "{:?}", posture.degraded);
    assert!(
        codex_render(&posture.launch.args),
        "{:?}",
        posture.launch.args
    );
    assert_eq!(posture.launch.model, record.model);
    assert!(posture.launch.tier.is_none());
}

#[test]
fn recorded_provider_survives_a_cleared_tier() {
    let (_root, profiles) = tiered_claude("planner", None);
    let record = crate::agents::LaunchRecord {
        model: Some("gpt-6-sol".into()),
        ..Default::default()
    };
    let posture = resolve_posture(
        PostureRequest {
            record: Some(&record),
            profile: Some("planner"),
            kind: &AgentKind::new_unchecked("codex"),
            stamped_mode: None,
            stamped_tier: None,
            stamped_middleware: None,
            stamped_labels: None,
        },
        &profiles,
        None,
    );
    assert!(posture.degraded.is_none(), "{:?}", posture.degraded);
    assert!(
        codex_render(&posture.launch.args),
        "{:?}",
        posture.launch.args
    );
    assert_eq!(posture.launch.model, record.model);
}

/// A record without a model, resolved over `profile` as `writer`.
fn modelless_posture(profile: Profile, effort: Option<&str>) -> ResumeLaunchPosture {
    modelless_posture_in(&profiles("writer", profile), effort)
}

/// A record without a model, resolved as `writer` over the whole table.
fn modelless_posture_in(profiles: &ProfilesConfig, effort: Option<&str>) -> ResumeLaunchPosture {
    let record = crate::agents::LaunchRecord {
        effort: effort.map(str::to_owned),
        ..Default::default()
    };
    let posture = resolve_posture(
        PostureRequest {
            record: Some(&record),
            profile: Some("writer"),
            kind: &AgentKind::new_unchecked("claude"),
            stamped_mode: None,
            stamped_tier: None,
            stamped_middleware: None,
            stamped_labels: None,
        },
        profiles,
        None,
    );
    assert!(posture.degraded.is_none(), "{:?}", posture.degraded);
    posture.launch
}

#[test]
fn record_without_model_relaunches_without_the_render_model() {
    let launch = modelless_posture(definition_profile(None), Some("high"));
    assert_eq!(
        preset_values(&launch.args, crate::agents::PresetField::Model),
        [] as [String; 0]
    );
    assert!(launch.model.is_none());
}

#[test]
fn record_without_model_ignores_a_model_the_profile_gained() {
    let launch = modelless_posture(definition_profile(Some("sonnet")), None);
    assert_eq!(
        preset_values(&launch.args, crate::agents::PresetField::Model),
        [] as [String; 0]
    );
    assert!(launch.model.is_none());
}

#[test]
fn record_without_model_or_effort_takes_the_kind_default_effort() {
    let launch = modelless_posture(definition_profile(None), None);
    assert_eq!(
        preset_values(&launch.args, crate::agents::PresetField::Effort),
        ["xhigh"]
    );
    assert_eq!(launch.effort.as_deref(), Some("xhigh"));
    assert_eq!(launch.record.unwrap().effort.as_deref(), Some("xhigh"));
}

#[test]
fn record_without_model_ignores_a_model_a_base_layer_gained() {
    let table = project_profiles(&[
        (
            "base",
            "description: Base\nharness: claude\nmodel: sonnet\n",
        ),
        ("writer", "description: Writer\nextends: base\n"),
    ]);
    let launch = modelless_posture_in(&table, None);
    assert_eq!(
        preset_values(&launch.args, crate::agents::PresetField::Model),
        Vec::<String>::new()
    );
    assert!(launch.model.is_none());
    let mut table = profiles("writer", definition_profile(None));
    let mut kind_base = profile("claude");
    kind_base.kind_base = true;
    kind_base.model = Some("sonnet".into());
    table.0.insert("claude".into(), kind_base);
    let launch = modelless_posture_in(&table, None);
    assert_eq!(
        preset_values(&launch.args, crate::agents::PresetField::Model),
        Vec::<String>::new()
    );
    assert!(launch.model.is_none());
}

#[test]
fn stamp_without_record_ignores_a_model_the_role_gained() {
    let stamp = tier_stamp("sonnet");
    let table = profiles("writer", definition_profile(None));
    let role: crate::config::RoleBinding =
        toml::from_str("role = 'coder'\nprofile = 'writer'\nmodel = 'opus'").unwrap();
    let launch = resolve_posture_with_role(
        PostureRequest {
            record: None,
            profile: Some("writer"),
            kind: &AgentKind::new_unchecked("claude"),
            stamped_mode: None,
            stamped_tier: Some(&stamp),
            stamped_middleware: None,
            stamped_labels: None,
        },
        &table,
        None,
        Some(&role),
        None,
        &crate::config::Selection::default(),
    )
    .unwrap();
    assert_eq!(launch.model.as_deref(), Some("sonnet"));
    assert_eq!(
        preset_values(&launch.args, crate::agents::PresetField::Model),
        ["sonnet"]
    );
    assert_eq!(
        launch.tier.as_deref().map(|stamp| stamp.model.as_str()),
        Some("sonnet")
    );
}

#[test]
fn record_without_model_ignores_a_model_the_role_gained() {
    let record = crate::agents::LaunchRecord::default();
    let table = profiles("writer", definition_profile(None));
    let role: crate::config::RoleBinding =
        toml::from_str("role = 'coder'\nprofile = 'writer'\nmodel = 'opus'").unwrap();
    let launch = resolve_posture_with_role(
        PostureRequest {
            record: Some(&record),
            profile: Some("writer"),
            kind: &AgentKind::new_unchecked("claude"),
            stamped_mode: None,
            stamped_tier: None,
            stamped_middleware: None,
            stamped_labels: None,
        },
        &table,
        None,
        Some(&role),
        None,
        &crate::config::Selection::default(),
    )
    .unwrap();
    assert!(
        preset_values(&launch.args, crate::agents::PresetField::Model).is_empty(),
        "role {role:?}"
    );
    assert!(launch.model.is_none());
}

#[test]
fn recorded_mode_beats_the_profile_default() {
    let mut planner = profile("claude");
    planner.mode = Some(PermissionMode::Yolo);
    let profiles = profiles("planner", planner);
    let record = crate::agents::LaunchRecord::default();
    let posture = resolve_posture(
        PostureRequest {
            record: Some(&record),
            profile: Some("planner"),
            kind: &AgentKind::new_unchecked("claude"),
            stamped_mode: Some(PermissionMode::Ask),
            stamped_tier: None,
            stamped_middleware: None,
            stamped_labels: None,
        },
        &profiles,
        None,
    );
    assert_eq!(posture.launch.mode, Some(PermissionMode::Ask));
    assert!(
        !posture
            .launch
            .args
            .contains(&"--dangerously-skip-permissions".into())
    );
}

#[test]
fn absent_record_effort_adopts_kind_default_and_replays_it() {
    let profiles = project_profiles(&[("worker", "description: Worker\nharness: claude\n")]);
    let matcher = find_definition("claude")
        .unwrap()
        .spec()
        .launch
        .preset_arg_matcher(crate::agents::PresetField::Effort)
        .unwrap();
    for base in [None, Some("worker")] {
        let mut record = crate::agents::LaunchRecord {
            model: Some("opus".into()),
            agent: base.map(str::to_owned),
            ..Default::default()
        };
        // Legacy profile name in `record.agent` is cleared on replay under D6.
        let expected = crate::agents::LaunchRecord {
            effort: Some("xhigh".into()),
            agent: None,
            ..record.clone()
        };
        for pass in 0..2 {
            let posture = resolve_posture(
                PostureRequest {
                    record: Some(&record),
                    profile: Some("worker"),
                    kind: &AgentKind::new_unchecked("claude"),
                    stamped_mode: None,
                    stamped_tier: None,
                    stamped_middleware: None,
                    stamped_labels: None,
                },
                &profiles,
                None,
            );
            assert!(posture.degraded.is_none(), "{:?}", posture.degraded);
            assert_eq!(posture.launch.effort.as_deref(), Some("xhigh"));
            assert_eq!(posture.launch.model.as_deref(), Some("opus"));
            assert_eq!(posture.launch.record.as_deref(), Some(&expected));
            assert_eq!(
                posture.launch.discarded_legacy_agent.as_deref(),
                if pass == 0 { base } else { None }
            );
            assert_eq!(
                matcher
                    .occurrences(&posture.launch.args)
                    .into_iter()
                    .map(|arg| arg.value)
                    .collect::<Vec<_>>(),
                ["xhigh"]
            );
            record = *posture.launch.record.unwrap();
        }
    }
}

#[test]
fn recorded_base_replays_and_missing_base_degrades() {
    let mut profiles = project_profiles(&[
        ("planner", "description: Planner\nharness: claude\n"),
        (
            "reviewer",
            "description: Reviewer\nharness: claude\nmodel: sonnet\neffort: high\n",
        ),
    ]);
    let record = crate::agents::LaunchRecord {
        model: Some("opus[1m]".into()),
        effort: Some("medium".into()),
        fast: None,
        code_mode: None,
        harness: None,
        agent: Some("reviewer".into()),
        auto_compact: None,
        loop_section: Some("Keep the loop brief across relaunches.".into()),
    };
    let resolve = |profiles: &ProfilesConfig| {
        resolve_posture(
            PostureRequest {
                record: Some(&record),
                profile: Some("planner"),
                kind: &AgentKind::new_unchecked("claude"),
                stamped_mode: None,
                stamped_tier: None,
                stamped_middleware: None,
                stamped_labels: None,
            },
            profiles,
            None,
        )
    };
    let posture = resolve(&profiles);
    assert!(posture.degraded.is_none());
    assert_eq!(posture.launch.model, record.model);
    assert_eq!(posture.launch.effort, record.effort);
    assert_eq!(
        posture.launch.discarded_legacy_agent.as_deref(),
        Some("reviewer")
    );
    assert_eq!(posture.launch.record.as_ref().unwrap().agent, None);
    profiles.0.remove("reviewer");
    let without_reviewer = resolve(&profiles);
    assert!(without_reviewer.degraded.is_none());
    assert_eq!(without_reviewer.launch.model, record.model);
    assert_eq!(without_reviewer.launch.effort, record.effort);

    // Deleting the launched profile itself still degrades to bare while preserving `loop_section`,
    // the discard notice, and the converted record (without legacy `agent`) so a later degraded
    // resume does not repeat the diagnostic.
    profiles.0.remove("planner");
    let bare = resolve(&profiles);
    let expected = crate::agents::LaunchRecord {
        agent: None,
        ..record.clone()
    };
    assert_eq!(bare.launch.record.as_deref(), Some(&expected));
    assert_eq!(
        bare.launch.discarded_legacy_agent.as_deref(),
        Some("reviewer")
    );
    let request = bare.launch.exec_request(
        AgentKind::new_unchecked("claude"),
        crate::harness::launch::ExecAction::Resume {
            session_id: "loop-session".into(),
            extra_args: Vec::new(),
        },
    );
    assert!(matches!(request.reminder_section,
        Some(crate::harness::launch::ReminderSection::Loop(body))
        if Some(body.as_str()) == record.loop_section.as_deref()));
    assert_eq!(bare.launch.model, record.model);
    assert_eq!(bare.launch.effort, record.effort);
    assert!(
        bare.launch
            .args
            .windows(2)
            .any(|args| args == ["--model", "opus[1m]"]),
        "degraded legacy posture must render saved model: {:?}",
        bare.launch.args
    );
    assert!(
        bare.launch
            .args
            .windows(2)
            .any(|args| args == ["--effort", "medium"]),
        "degraded legacy posture must render saved effort: {:?}",
        bare.launch.args
    );
    assert_eq!(bare.launch.fast, None);
    assert!(bare.degraded.unwrap().to_string().contains("planner"));
}

#[test]
fn degraded_resume_converts_legacy_agent_record_without_repeating_diagnostic() {
    let claude = AgentKind::new_unchecked("claude");
    let legacy = crate::agents::LaunchRecord {
        model: Some("opus".into()),
        effort: Some("high".into()),
        agent: Some("reviewer".into()),
        ..Default::default()
    };
    let empty = ProfilesConfig::default();

    // First degraded resume discards legacy `agent` and writes the converted record so the
    // store replaces the old row (keeping saved model/effort for a later non-degraded replay).
    let first = resolve_posture(
        PostureRequest {
            record: Some(&legacy),
            profile: Some("planner"),
            kind: &claude,
            stamped_mode: None,
            stamped_tier: None,
            stamped_middleware: None,
            stamped_labels: None,
        },
        &empty,
        None,
    );
    assert!(first.degraded.is_some(), "{first:?}");
    assert_eq!(
        first.launch.discarded_legacy_agent.as_deref(),
        Some("reviewer")
    );
    let converted = first
        .launch
        .record
        .as_deref()
        .expect("degraded legacy resume must write a converted record");
    assert_eq!(converted.agent, None, "{converted:?}");
    assert_eq!(converted.model.as_deref(), Some("opus"), "{converted:?}");
    assert_eq!(converted.effort.as_deref(), Some("high"), "{converted:?}");
    assert_eq!(
        (
            first.launch.model.as_deref(),
            first.launch.effort.as_deref(),
            first.launch.tuning.effort,
            first
                .launch
                .args
                .windows(2)
                .any(|args| args == ["--model", "opus"]),
            first
                .launch
                .args
                .windows(2)
                .any(|args| args == ["--effort", "high"]),
        ),
        (
            Some("opus"),
            Some("high"),
            Some(TuningSource::Recorded),
            true,
            true,
        ),
        "degraded legacy resume must replay saved model and effort: {:?}",
        first.launch.args
    );

    // Resume pane argv while still degraded carries the saved model and effort to the provider.
    let plan = plan_profiled(
        AgentState {
            profile: Some("planner".into()),
            record: Some(Box::new(legacy.clone())),
            ..agent("claude", "a1", "/code/qe", 1)
        },
        &empty,
    );
    assert_eq!(plan.warnings.len(), 1, "{:?}", plan.warnings);
    let request = decode_exec_request(&single_pane_argv(&plan));
    let extra_args = request.action.extra_args();
    assert_eq!(
        (
            request.discarded_legacy_agent.as_deref(),
            request.identity.params.model.as_deref(),
            request.identity.params.effort.as_deref(),
            extra_args
                .windows(2)
                .any(|args| args == ["--model", "opus"]),
            extra_args
                .windows(2)
                .any(|args| args == ["--effort", "high"]),
        ),
        (Some("reviewer"), Some("opus"), Some("high"), true, true),
        "degraded legacy resume pane argv must carry saved model and effort: {extra_args:?}"
    );

    // Second degraded resume against the converted record emits no discard diagnostic and stays
    // bare.
    let second = resolve_posture(
        PostureRequest {
            record: Some(converted),
            profile: Some("planner"),
            kind: &claude,
            stamped_mode: None,
            stamped_tier: None,
            stamped_middleware: None,
            stamped_labels: None,
        },
        &empty,
        None,
    );
    assert!(second.degraded.is_some(), "{second:?}");
    assert_eq!(second.launch.discarded_legacy_agent, None);
    assert_eq!(second.launch.model, None);
    assert_eq!(second.launch.effort, None);

    // Restoring the profile later replays the saved model and effort from the converted record.
    let restored_profiles =
        project_profiles(&[("planner", "description: Planner\nharness: claude\n")]);
    let restored = resolve_posture(
        PostureRequest {
            record: Some(converted),
            profile: Some("planner"),
            kind: &claude,
            stamped_mode: None,
            stamped_tier: None,
            stamped_middleware: None,
            stamped_labels: None,
        },
        &restored_profiles,
        None,
    );
    assert!(restored.degraded.is_none(), "{:?}", restored.degraded);
    assert_eq!(restored.launch.discarded_legacy_agent, None);
    assert_eq!(restored.launch.model.as_deref(), Some("opus"));
    assert_eq!(restored.launch.effort.as_deref(), Some("high"));
}

#[test]
fn degraded_legacy_record_tuning_follows_kind_preset_rules() {
    let empty = ProfilesConfig::default();

    // Invalid saved effort on a legacy record leaves the posture bare while still converting the
    // row.
    let invalid_effort = crate::agents::LaunchRecord {
        model: Some("hermes-3".into()),
        effort: Some("bogus".into()),
        agent: Some("runner".into()),
        ..Default::default()
    };
    let hermes_posture = resolve_posture(
        PostureRequest {
            record: Some(&invalid_effort),
            profile: Some("planner"),
            kind: &AgentKind::new_unchecked("hermes"),
            stamped_mode: Some(PermissionMode::Yolo),
            stamped_tier: None,
            stamped_middleware: None,
            stamped_labels: None,
        },
        &empty,
        None,
    );
    assert!(hermes_posture.degraded.is_some(), "{hermes_posture:?}");
    assert_eq!(
        hermes_posture.launch.discarded_legacy_agent.as_deref(),
        Some("runner")
    );
    assert_eq!(hermes_posture.launch.model, None);
    assert_eq!(hermes_posture.launch.effort, None);
    assert_eq!(hermes_posture.launch.tuning.effort, None);
    assert_eq!(hermes_posture.launch.args, yolo_argv("hermes"));
    let hermes_rec = hermes_posture
        .launch
        .record
        .as_deref()
        .expect("converted record");
    assert_eq!(hermes_rec.agent, None);
    assert_eq!(hermes_rec.model.as_deref(), Some("hermes-3"));
    assert_eq!(hermes_rec.effort.as_deref(), Some("bogus"));

    // Kind without an effort flag keeps saved model and drops live effort while leaving the
    // converted record intact.
    let qwen_legacy = crate::agents::LaunchRecord {
        model: Some("qwen3-coder".into()),
        effort: Some("high".into()),
        agent: Some("runner".into()),
        ..Default::default()
    };
    let qwen_posture = resolve_posture(
        PostureRequest {
            record: Some(&qwen_legacy),
            profile: Some("planner"),
            kind: &AgentKind::new_unchecked("qwen"),
            stamped_mode: None,
            stamped_tier: None,
            stamped_middleware: None,
            stamped_labels: None,
        },
        &empty,
        None,
    );
    assert!(qwen_posture.degraded.is_some(), "{qwen_posture:?}");

    // Session-step adapter (OpenCode) keeps effort with a model, drops effort without one, and
    // emits no preset flags.
    let opencode_with_model = crate::agents::LaunchRecord {
        model: Some("anthropic/claude-opus-4-6".into()),
        effort: Some("high".into()),
        agent: Some("runner".into()),
        ..Default::default()
    };
    let oc_with_model = resolve_posture(
        PostureRequest {
            record: Some(&opencode_with_model),
            profile: Some("planner"),
            kind: &AgentKind::new_unchecked("opencode"),
            stamped_mode: None,
            stamped_tier: None,
            stamped_middleware: None,
            stamped_labels: None,
        },
        &empty,
        None,
    );
    let opencode_no_model = crate::agents::LaunchRecord {
        model: None,
        effort: Some("high".into()),
        agent: Some("runner".into()),
        ..Default::default()
    };
    let oc_no_model = resolve_posture(
        PostureRequest {
            record: Some(&opencode_no_model),
            profile: Some("planner"),
            kind: &AgentKind::new_unchecked("opencode"),
            stamped_mode: None,
            stamped_tier: None,
            stamped_middleware: None,
            stamped_labels: None,
        },
        &empty,
        None,
    );

    assert_eq!(
        (
            (
                qwen_posture.launch.model.as_deref(),
                qwen_posture.launch.effort.as_deref(),
                qwen_posture.launch.tuning.effort,
                qwen_posture
                    .launch
                    .args
                    .windows(2)
                    .any(|w| w == ["--model", "qwen3-coder"]),
                qwen_posture
                    .launch
                    .record
                    .as_deref()
                    .and_then(|r| r.effort.as_deref()),
            ),
            (
                oc_with_model.launch.model.as_deref(),
                oc_with_model.launch.effort.as_deref(),
                oc_with_model.launch.tuning.effort,
                oc_with_model.launch.args.is_empty(),
            ),
            (
                oc_no_model.launch.model.as_deref(),
                oc_no_model.launch.effort.as_deref(),
                oc_no_model.launch.tuning.effort,
                oc_no_model
                    .launch
                    .record
                    .as_deref()
                    .and_then(|r| r.effort.as_deref()),
            ),
        ),
        (
            (Some("qwen3-coder"), None, None, true, Some("high")),
            (
                Some("anthropic/claude-opus-4-6"),
                Some("high"),
                Some(TuningSource::Recorded),
                true,
            ),
            (None, None, None, Some("high")),
        ),
        "qwen={:?} oc_with_model={:?} oc_no_model={:?}",
        qwen_posture.launch.args,
        oc_with_model.launch.args,
        oc_no_model.launch.args
    );
}

#[test]
fn tier_stamped_model_clients_restart_without_degrading() {
    let root = tempfile::tempdir().unwrap();
    std::fs::create_dir(root.path().join("agents")).unwrap();
    for kind in ["claude", "codex", "pi", "opencode"] {
        std::fs::write(
            root.path().join(format!("agents/{kind}.md")),
            "---\ndescription: Base.\n---\nBase.",
        )
        .unwrap();
    }
    for kind in ["pi", "opencode"] {
        std::fs::write(
            root.path().join(format!("agents/{kind}-worker.md")),
            format!(
                "---\ndescription: Worker.\nharness: {kind}\ntier: junior\ntools: [Bash]\n---\nCraft."
            ),
        )
        .unwrap();
    }
    let loaded = crate::config::definitions::load(
        root.path(),
        crate::config::definitions::SkillCheck::Skip,
        &crate::config::CommandsConfig::default(),
        &root.path().join("config.toml"),
        &crate::config::tiers::TierConfig::default(),
        None,
    );
    assert!(loaded.errors.is_empty(), "{:?}", loaded.errors);
    let stamp = tier_stamp("sol");
    let actual: Vec<_> = ["pi", "opencode"]
        .map(|kind| {
            let posture = resolve_posture(
                PostureRequest {
                    record: None,
                    profile: Some(&format!("{kind}-worker")),
                    kind: &AgentKind::new_unchecked(kind),
                    stamped_mode: None,
                    stamped_tier: Some(&stamp),
                    stamped_middleware: None,
                    stamped_labels: None,
                },
                &loaded.agent_profiles,
                None,
            );
            (posture.degraded, posture.launch.model)
        })
        .into();
    assert_eq!(
        actual,
        [(None, Some("sol".into())), (None, Some("sol".into()))]
    );
}

#[test]
fn resume_preserves_a_stamped_model_after_a_tier_rebind() {
    let root = tempfile::tempdir().unwrap();
    let home = root.path().join("definitions");
    std::fs::create_dir_all(home.join("agents")).unwrap();
    std::fs::write(
        home.join("agents/claude.md"),
        "---\ndescription: Base.\n---\nBase.",
    )
    .unwrap();
    std::fs::write(
        home.join("agents/planner.md"),
        "---\ndescription: Planner.\nharness: claude\ntier: senior\neffort: medium\ntools: [Bash]\n---\nPlan.",
    )
    .unwrap();
    let path = root.path().join("config.toml");
    let load = |tiers: &crate::config::tiers::TierConfig| {
        crate::config::definitions::load(
            &home,
            crate::config::definitions::SkillCheck::Skip,
            &crate::config::CommandsConfig::default(),
            &path,
            tiers,
            Some(272_000),
        )
    };
    let initial = load(&crate::config::tiers::TierConfig::default());
    assert!(initial.errors.is_empty(), "{:?}", initial.errors);
    assert_eq!(
        initial.agent_profiles.0["planner"].model.as_deref(),
        Some("opus")
    );
    std::fs::write(&path, "[tiers]\nsenior = ['fable']\nprincipal = []").unwrap();
    let config: crate::config::MachineConfig =
        toml::from_str(&std::fs::read_to_string(&path).unwrap()).unwrap();
    let rebound = load(&config.tiers);
    let model = "opus";
    let stamp = tier_stamp(model);
    let posture = resolve_posture(
        PostureRequest {
            record: None,
            profile: Some("planner"),
            kind: &AgentKind::new_unchecked("claude"),
            stamped_mode: None,
            stamped_tier: Some(&stamp),
            stamped_middleware: None,
            stamped_labels: None,
        },
        &rebound.agent_profiles,
        None,
    );
    assert!(posture.degraded.is_none(), "{:?}", posture.degraded);
    assert_eq!(posture.launch.model.as_deref(), Some(model));
    assert_eq!(posture.launch.effort.as_deref(), Some("medium"));
}

#[test]
fn fallen_back_resume_uses_stamped_family_render_and_model_defaults() {
    for effort in [None, Some("medium")] {
        let (_root, profiles) = tiered_claude("planner", effort);
        let stamp = tier_stamp("astra");
        let plan = plan_profiled(
            AgentState {
                profile: Some("planner".to_owned()),
                model: Some("hook-observed-model".to_owned()),
                tier: Some(stamp.clone()),
                ..agent("codex", "a1", "/code/qe", 1)
            },
            &profiles,
        );
        assert!(plan.warnings.is_empty(), "{:?}", plan.warnings);
        let request = decode_exec_request(&single_pane_argv(&plan));
        assert_eq!(request.kind.as_str(), "codex");
        assert_eq!(
            request.identity.params.model.as_deref(),
            Some(stamp.model.as_str())
        );
        assert_eq!(request.identity.params.tier, Some(stamp));
        let expected = effort.or_else(|| {
            crate::config::models::ModelsConfig::default().effort_default("codex", Some("astra"))
        });
        assert_eq!(request.identity.params.effort.as_deref(), expected);
        assert!(
            matches!(request.action, crate::harness::launch::ExecAction::Resume { extra_args, .. } if codex_render(&extra_args))
        );
    }
}

#[test]
fn stamped_alias_resume_replays_the_recorded_session_model() {
    let (_root, profiles) = tiered_claude("planner", None);
    let stamp = tier_stamp("astra");
    let posture = resolve_posture(
        PostureRequest {
            record: None,
            profile: Some("planner"),
            kind: &AgentKind::new_unchecked("codex"),
            stamped_mode: None,
            stamped_tier: Some(&stamp),
            stamped_middleware: None,
            stamped_labels: None,
        },
        &profiles,
        None,
    );
    assert!(posture.degraded.is_none());
    assert_eq!(posture.launch.model.as_deref(), Some("astra"));
    let plan = plan_profiled(
        AgentState {
            profile: Some("planner".into()),
            model: Some("gpt-6.1-astra".into()),
            tier: Some(stamp.clone()),
            ..agent("codex", "a1", "/code/qe", 1)
        },
        &profiles,
    );
    let mut request = decode_exec_request(&single_pane_argv(&plan));
    let root = tempfile::tempdir().unwrap();
    let runtime =
        RuntimePaths::under(WorkspaceId::from_project_root(root.path()), root.path()).unwrap();
    let machine = toml::from_str("[models.codex]\nastra = { id = 'gpt-6.2-astra' }").unwrap();
    let (warnings, movement, _) = crate::harness::launch_plan::resolve_model(
        &mut request,
        &machine,
        &runtime,
        &crate::agents::ProviderLogin::default_for(AgentKind::new_unchecked("codex")),
        Some(&AgentState {
            model: Some("gpt-6.1-astra".into()),
            ..agent("codex", "a1", "/repo", 1)
        }),
        &Default::default(),
    )
    .unwrap();
    assert!(warnings.is_empty());
    assert!(movement.is_none());
    assert_eq!(
        request.identity.params.model.as_deref(),
        Some("gpt-6.1-astra")
    );
    assert!(request.identity.params.tier.is_none());
    assert!(
        request
            .action
            .extra_args()
            .windows(2)
            .any(|args| args == ["--model", "gpt-6.1-astra"])
    );
    request.identity.params.model = Some("sol".into());
    request.identity.params.tier = Some(stamp);
    let machine = toml::from_str("[models.codex]\nsol = { id = 'gpt-6-sol' }").unwrap();
    crate::harness::launch_plan::resolve_model(
        &mut request,
        &machine,
        &runtime,
        &crate::agents::ProviderLogin::default_for(AgentKind::new_unchecked("codex")),
        Some(&AgentState {
            model: Some("gpt-6.1-astra".into()),
            ..agent("codex", "a1", "/repo", 1)
        }),
        &Default::default(),
    )
    .unwrap();
    assert_eq!(request.identity.params.model.as_deref(), Some("gpt-6-sol"));
}

#[test]
fn resume_replays_the_profile_declared_posture() {
    // A session that launched as `@planner` comes back as a planner: the
    // profile's model, effort, and system prompt ride the resume request,
    // not just the `@planner` handle.
    let prompt = tempfile::NamedTempFile::new().expect("temp prompt file");
    let profiles = profiles(
        "planner",
        Profile {
            model: Some("opus".to_owned()),
            effort: Some("high".to_owned()),
            system_prompt_file: Some(prompt.path().to_path_buf().into()),
            auto_compact: Some("200k".to_owned()),
            ..profile("claude")
        },
    );
    let agent = AgentState {
        profile: Some("planner".to_owned()),
        ..agent("claude", "a1", "/code/qe", 1)
    };

    let plan = plan_profiled(agent, &profiles);

    assert!(plan.warnings.is_empty());
    let request = decode_exec_request(&single_pane_argv(&plan));
    let mut expected = crate::harness::spec::profile_cell("planner", &profiles)
        .expect("planner profile resolves")
        .args;
    expected.extend(["--permission-mode".to_owned(), "auto".to_owned()]);
    assert!(
        expected.iter().any(|arg| arg == "opus"),
        "profile argv should carry the model: {expected:?}"
    );
    assert_eq!(
        request.action,
        crate::harness::launch::ExecAction::Resume {
            session_id: "a1".to_owned(),
            extra_args: expected,
        }
    );
    assert!(
        matches!(&request.action, crate::harness::launch::ExecAction::Resume { extra_args, .. }
        if extra_args.windows(2).any(|args| args == ["--autocompact", "200000"]))
    );
    assert_eq!(request.identity.params.model.as_deref(), Some("opus"));
    assert_eq!(request.identity.params.effort.as_deref(), Some("high"));
    assert_eq!(
        request
            .system_prompt_file
            .as_ref()
            .and_then(crate::config::PromptSource::file),
        Some(prompt.path())
    );
}

#[test]
fn relaunch_rereads_profile_isolation_without_replaying_the_effective_stamp() {
    use crate::config::Isolation::{Host, Scoped};
    let agent = AgentState {
        profile: Some("planner".to_owned()),
        effective_isolation: Some(Host),
        ..agent("claude", "a1", "/code/qe", 1)
    };
    for isolation in [Host, Scoped] {
        let profiles = profiles(
            "planner",
            Profile {
                isolation: Some(isolation),
                ..profile("claude")
            },
        );
        let plan = plan_profiled(agent.clone(), &profiles);
        let request = decode_exec_request(&single_pane_argv(&plan));
        assert_eq!(request.isolation_default, Some(isolation));
        assert_eq!(request.identity.params.isolation, None);
    }
}

#[test]
fn resume_leaves_one_off_launch_values_out_of_the_posture() {
    // `model` on the rollup is observed, not declared — the user may have
    // switched it mid-session with `/model`. Only the profile speaks here.
    let agent = AgentState {
        profile: Some("planner".to_owned()),
        model: Some("some-one-off-model".to_owned()),
        ..agent("claude", "a1", "/code/qe", 1)
    };

    let plan = plan_profiled(agent, &profiles("planner", profile("claude")));

    let argv = single_pane_argv(&plan);
    assert!(
        !argv.iter().any(|arg| arg == "some-one-off-model"),
        "one-off model leaked into the resume argv: {argv:?}"
    );
    assert_eq!(decode_exec_request(&argv).identity.params.model, None);
}

#[test]
fn resume_replays_the_stamped_mode_when_the_profile_declares_none() {
    // The launch event records the permission posture the user granted, so a
    // profile-less agent still comes back with it.
    let agent = AgentState {
        mode: Some(PermissionMode::Yolo),
        ..agent("claude", "a1", "/code/qe", 1)
    };

    let plan = plan_profiled(agent, &no_profiles());

    let request = decode_exec_request(&single_pane_argv(&plan));
    assert_eq!(request.action.extra_args(), yolo_argv("claude"));
    assert_eq!(request.identity.params.mode, Some(PermissionMode::Yolo));

    // A legacy row (no record) under a profile that declares no mode replays the stamp too.
    let posture = posture_for(
        "claude",
        Some("planner"),
        Some(PermissionMode::Yolo),
        &profiles("planner", profile("claude")),
    );
    assert_eq!(posture.degraded, None);
    assert_eq!(posture.launch.mode, Some(PermissionMode::Yolo));
    assert_eq!(posture.launch.args, yolo_argv("claude"));
}

#[test]
fn resume_degrades_to_bare_when_the_profile_is_gone() {
    // Rebirth runs unattended, so a profile dropped from config warns and
    // recovers rather than refusing to bring the session back.
    let agent = AgentState {
        profile: Some("retired".to_owned()),
        ..agent("claude", "a1", "/code/qe", 1)
    };

    let plan = plan_profiled(agent, &no_profiles());

    assert_eq!(plan.tabs.len(), 1, "the session still comes back");
    assert_eq!(plan.warnings.len(), 1);
    assert!(
        plan.warnings[0].contains("retired"),
        "warning should name the profile: {}",
        plan.warnings[0]
    );
    assert_eq!(
        decode_exec_request(&single_pane_argv(&plan))
            .action
            .extra_args(),
        &["--permission-mode", "auto"]
    );
}

#[test]
fn profile_mode_wins_over_the_stamped_mode() {
    // The profile is the standing decision; the stamp only fills a gap.
    let profiles = profiles(
        "planner",
        Profile {
            mode: Some(PermissionMode::Auto),
            ..profile("claude")
        },
    );

    let posture = posture_for(
        "claude",
        Some("planner"),
        Some(PermissionMode::Yolo),
        &profiles,
    );

    assert_eq!(posture.launch.mode, Some(PermissionMode::Auto));
    assert!(
        !yolo_argv("claude")
            .iter()
            .any(|arg| posture.launch.args.contains(arg)),
        "stamped yolo argv leaked past the profile's mode: {:?}",
        posture.launch.args
    );
}

#[test]
fn a_profile_prompt_file_that_vanished_degrades_instead_of_refusing() {
    // Rebirth is unattended: a deleted prompt file must not strand the session.
    let dir = tempfile::tempdir().expect("temp dir");
    let profiles = profiles(
        "planner",
        Profile {
            system_prompt_file: Some(dir.path().join("missing.md").into()),
            ..profile("codex")
        },
    );

    let posture = posture_for("codex", Some("planner"), None, &profiles);

    assert_eq!(
        posture.launch.args,
        crate::agents::spec_by_kind("codex")
            .unwrap()
            .launch
            .permission_args(PermissionMode::Auto)
    );
    assert!(matches!(
        posture.degraded,
        Some(PostureDegrade::PromptFileMissing { .. })
    ));
}

#[test]
fn a_profile_prompt_fragment_that_vanished_degrades_instead_of_refusing() {
    let base = tempfile::NamedTempFile::new().expect("base prompt");
    let dir = tempfile::tempdir().expect("temp dir");
    let profiles = profiles(
        "planner",
        Profile {
            system_prompt_file: Some(base.path().to_path_buf().into()),
            append_system_prompt_files: vec![dir.path().join("missing.md").into()],
            ..profile("codex")
        },
    );

    let posture = posture_for("codex", Some("planner"), None, &profiles);

    assert!(matches!(
        posture.degraded,
        Some(PostureDegrade::PromptFileMissing { .. })
    ));
}

#[test]
fn opencode_resume_replays_the_profile_system_prompt_without_degrading() {
    let prompt = tempfile::NamedTempFile::new().unwrap();
    let profiles = profiles(
        "planner",
        Profile {
            system_prompt_file: Some(prompt.path().to_path_buf().into()),
            ..profile("opencode")
        },
    );
    let agent = AgentState {
        profile: Some("planner".into()),
        ..agent("opencode", "ses_123", "/code/qe", 1)
    };
    let plan = plan_profiled(agent, &profiles);
    assert!(plan.skipped.is_empty(), "{:?}", plan.skipped);
    assert!(plan.warnings.is_empty(), "{:?}", plan.warnings);
    let request = decode_exec_request(&single_pane_argv(&plan));
    assert_eq!(
        request
            .system_prompt_file
            .as_ref()
            .and_then(crate::config::PromptSource::file),
        Some(prompt.path())
    );
    assert_eq!(
        request.action,
        crate::harness::launch::ExecAction::Resume {
            session_id: "ses_123".into(),
            extra_args: Vec::new(),
        }
    );
}

#[test]
fn unsupported_prompt_replacement_is_reported_as_a_resume_skip() {
    let prompt = tempfile::NamedTempFile::new().expect("temp prompt file");
    let profiles = profiles(
        "planner",
        Profile {
            system_prompt_file: Some(prompt.path().to_path_buf().into()),
            ..profile("droid")
        },
    );
    let agent = AgentState {
        profile: Some("planner".to_owned()),
        ..agent("droid", "a1", "/code/qe", 1)
    };

    let plan = plan_profiled(agent, &profiles);

    assert!(plan.tabs.is_empty());
    assert_eq!(plan.warnings.len(), 1);
    assert_eq!(
        plan.skipped,
        [ResumeSkip {
            label: "droid:qe".to_owned(),
            reason: ResumeSkipReason::PromptUnsupported,
        }]
    );
}

#[test]
fn posture_reports_a_provider_switch_rather_than_refusing() {
    // Restart and fork escalate this; unattended resume degrades on it. Either
    // way the resolver reports rather than fails.
    let profiles = profiles("planner", profile("codex"));

    let posture = posture_for(
        "claude",
        Some("planner"),
        Some(PermissionMode::Yolo),
        &profiles,
    );

    // The bare fallback carries the stamped mode and its argv, nothing else.
    assert_eq!(
        posture,
        ResumePosture {
            launch: ResumeLaunchPosture {
                args: yolo_argv("claude"),
                mode: Some(PermissionMode::Yolo),
                degraded_to_bare: true,
                ..Default::default()
            },
            degraded: Some(PostureDegrade::KindChanged {
                profile: "planner".into(),
                was: AgentKind::new_unchecked("claude"),
                now: AgentKind::new_unchecked("codex"),
            }),
        }
    );
}

#[test]
fn unsupported_record_effort_replays_without_degrading() {
    let worker = profile("kimi");
    let profiles = profiles("worker", worker);
    let record = crate::agents::LaunchRecord {
        effort: Some("high".into()),
        ..Default::default()
    };
    let posture = resolve_posture(
        PostureRequest {
            record: Some(&record),
            profile: Some("worker"),
            kind: &AgentKind::new_unchecked("kimi"),
            stamped_mode: Some(PermissionMode::Yolo),
            stamped_tier: None,
            stamped_middleware: None,
            stamped_labels: None,
        },
        &profiles,
        None,
    );
    assert_eq!(posture.degraded, None);
    assert_eq!(posture.launch.effort, None);
    assert_eq!(posture.launch.record.as_deref().unwrap().effort, None);
    assert_eq!(posture.launch.args, yolo_argv("kimi"));
}

#[test]
fn unsupported_profile_effort_replays_without_degrading() {
    let mut worker = profile("kimi");
    worker.effort = Some("high".into());
    let profiles = profiles("worker", worker);
    let record = crate::agents::LaunchRecord::default();
    for record in [None, Some(&record)] {
        let posture = resolve_posture(
            PostureRequest {
                record,
                profile: Some("worker"),
                kind: &AgentKind::new_unchecked("kimi"),
                stamped_mode: None,
                stamped_tier: None,
                stamped_middleware: None,
                stamped_labels: None,
            },
            &profiles,
            None,
        );
        assert_eq!(posture.degraded, None);
        assert_eq!(posture.launch.effort, None);
        assert!(
            posture
                .launch
                .record
                .as_deref()
                .is_none_or(|record| record.effort.is_none())
        );
        assert!(posture.launch.args.is_empty());
    }
}

/// A profile renders its effort beside an Orchestrator id for a `--model` override to keep, so
/// a relaunch that keeps the id drops it from argv as well as from the record.
#[test]
fn orchestrator_profile_effort_relaunches_without_effort() {
    let id = "gemini-pro-orchestrator-neon";
    let mut worker = profile("antigravity");
    worker.model = Some(id.into());
    worker.effort = Some("high".into());
    let profiles = profiles("worker", worker);
    let record = crate::agents::LaunchRecord {
        model: Some(id.into()),
        ..Default::default()
    };
    for record in [None, Some(&record)] {
        let posture = resolve_posture(
            PostureRequest {
                record,
                profile: Some("worker"),
                kind: &AgentKind::new_unchecked("antigravity"),
                stamped_mode: None,
                stamped_tier: None,
                stamped_middleware: None,
                stamped_labels: None,
            },
            &profiles,
            None,
        );
        assert_eq!(posture.degraded, None);
        assert_eq!(posture.launch.effort, None);
        assert!(
            posture
                .launch
                .record
                .as_deref()
                .is_none_or(|record| record.effort.is_none())
        );
        assert_eq!(posture.launch.args, ["--model", id], "{record:?}");
    }
}

#[test]
fn settle_cell_preset_strips_raw_effort_arg_for_orchestrator_without_declared_effort() {
    let id = "gemini-pro-orchestrator-neon";
    let adapter = find_definition("antigravity").unwrap();
    let models = crate::config::models::ModelsConfig::default();

    let mut cell =
        ResumeLaunchPosture::default().into_cell(AgentKind::new_unchecked("antigravity"), None);
    cell.launch.model = Some(id.to_owned());
    cell.args = vec![
        "--model".into(),
        id.into(),
        "--effort".into(),
        "high".into(),
    ];
    settle_cell_preset(&mut cell, adapter, &models).unwrap();
    assert_eq!(cell.args, ["--model", id]);

    let mut capable =
        ResumeLaunchPosture::default().into_cell(AgentKind::new_unchecked("antigravity"), None);
    capable.launch.model = Some("gemini-4-neon".to_owned());
    capable.args = vec![
        "--model".into(),
        "gemini-4-neon".into(),
        "--effort".into(),
        "high".into(),
    ];
    settle_cell_preset(&mut capable, adapter, &models).unwrap();
    assert_eq!(
        capable.args,
        ["--model", "gemini-4-neon", "--effort", "high"]
    );
}

#[test]
fn invalid_record_effort_degrades_to_the_bare_posture() {
    let profiles = profiles("worker", profile("hermes"));
    let record = crate::agents::LaunchRecord {
        effort: Some("bogus".into()),
        ..Default::default()
    };
    let posture = resolve_posture(
        PostureRequest {
            record: Some(&record),
            profile: Some("worker"),
            kind: &AgentKind::new_unchecked("hermes"),
            stamped_mode: Some(PermissionMode::Yolo),
            stamped_tier: None,
            stamped_middleware: None,
            stamped_labels: None,
        },
        &profiles,
        None,
    );
    assert_eq!(
        posture,
        ResumePosture {
            launch: ResumeLaunchPosture {
                args: yolo_argv("hermes"),
                mode: Some(PermissionMode::Yolo),
                degraded_to_bare: true,
                ..Default::default()
            },
            degraded: Some(PostureDegrade::Unresolved {
                profile: "worker".into(),
                reason: crate::agents::PresetErr::UnsupportedValue {
                    agent: "hermes",
                    field: "effort",
                    value: "bogus".into(),
                    values: &[
                        "none", "minimal", "low", "medium", "high", "xhigh", "max", "ultra"
                    ],
                }
                .to_string(),
            }),
        }
    );
}

#[test]
fn stamped_resume_replays_the_stamp_on_a_profile_that_lost_its_tier() {
    // The profile still runs on the session's kind, so the stamp's model builds there.
    let profiles = profiles("planner", profile("codex"));
    let plan = plan_profiled(
        AgentState {
            profile: Some("planner".to_owned()),
            tier: Some(tier_stamp("astra")),
            ..agent("codex", "a1", "/code/qe", 1)
        },
        &profiles,
    );
    assert!(plan.warnings.is_empty(), "{:?}", plan.warnings);
    let request = decode_exec_request(&single_pane_argv(&plan));
    assert_eq!(request.identity.params.model.as_deref(), Some("astra"));
    let stamp = tier_stamp("astra");
    let posture = resolve_posture(
        PostureRequest {
            record: None,
            profile: Some("planner"),
            kind: &AgentKind::new_unchecked("codex"),
            stamped_mode: None,
            stamped_tier: Some(&stamp),
            stamped_middleware: None,
            stamped_labels: None,
        },
        &profiles,
        None,
    );
    assert_eq!(posture.degraded, None);
    assert_eq!(posture.launch.model.as_deref(), Some("astra"));
    assert_eq!(
        posture
            .launch
            .tier
            .as_deref()
            .map(|stamp| stamp.model.as_str()),
        Some("astra")
    );
}

#[test]
fn a_pre_upgrade_alias_stamp_replays_the_recorded_model_over_its_kinds_base() {
    let mut base = profile("minimax");
    base.kind_base = true;
    base.model = Some("minimax-new".into());
    let profiles = profiles("minimax", base);
    let record = crate::agents::LaunchRecord {
        model: Some("minimax-old".into()),
        ..Default::default()
    };
    for name in ["minimax", "mcode"] {
        let posture = resolve_posture(
            PostureRequest {
                record: Some(&record),
                profile: Some(name),
                kind: &AgentKind::new_unchecked("minimax"),
                stamped_mode: None,
                stamped_tier: None,
                stamped_middleware: None,
                stamped_labels: None,
            },
            &profiles,
            None,
        );
        assert!(posture.degraded.is_none(), "{name}: {:?}", posture.degraded);
        assert_eq!(posture.launch.model, record.model, "{name}");
    }
}

#[test]
fn replay_rebuilds_tier_fallback_unversioned_model_and_team_seats_under_one_chain() {
    let root = tempfile::tempdir().unwrap();
    std::fs::create_dir(root.path().join("agents")).unwrap();
    std::fs::create_dir(root.path().join("teams")).unwrap();
    std::fs::write(
        root.path().join("agents/claude.md"),
        "---\ndescription: Claude base\n---\nClaude house.\n",
    )
    .unwrap();
    std::fs::write(
        root.path().join("agents/codex.md"),
        "---\ndescription: Codex base\n---\nCodex house.\n",
    )
    .unwrap();
    std::fs::write(
        root.path().join("agents/antigravity.md"),
        "---\ndescription: Antigravity base\n---\nAntigravity house.\n",
    )
    .unwrap();
    std::fs::write(
        root.path().join("agents/astra.md"),
        "---\ndescription: Astra\nharness: codex\nmodel: astra\neffort: low\ntools: [Bash, Read]\n---\nAstra craft.\n",
    )
    .unwrap();
    std::fs::write(
        root.path().join("agents/tiered.md"),
        "---\ndescription: Tiered worker\ntier: senior\neffort: high\ntools: [Read]\n---\nTiered craft.\n",
    )
    .unwrap();
    std::fs::write(
        root.path().join("agents/finder.md"),
        "---\ndescription: Finder\nharness: codex\nmodel: sol\neffort: medium\ntools: [Read]\n---\nFind code.\n",
    )
    .unwrap();
    std::fs::write(
        root.path().join("teams/squad.md"),
        "---\nleader: lead\nstages: [Build]\nroles:\n  - role: lead\n    profile: finder\n    model: sol\n    effort: high\n    owns: [Build]\n---\nTeam body.\n",
    )
    .unwrap();
    let machine =
        crate::config::MachineConfig::parse_text(&root.path().join("config.toml"), "", root.path())
            .unwrap();

    // 1. Tier fallback under X (`astra` on codex) that landed on claude (`opus`) replays on claude
    //    without `KindChanged` degrade and keeps X's craft and claude's base prompt.
    let fallback_record = crate::agents::LaunchRecord {
        model: Some("opus".into()),
        effort: Some("high".into()),
        agent: Some("astra".into()),
        ..Default::default()
    };
    let fallback_stamp = crate::agents::TierStamp {
        tier: crate::config::tiers::ModelTier::Senior,
        model: "opus".into(),
        used_tier: None,
        unbuildable: Vec::new(),
        skipped: Vec::new(),
    };
    let fallback_posture = resolve_posture(
        PostureRequest {
            record: Some(&fallback_record),
            profile: Some("tiered"),
            kind: &AgentKind::new_unchecked("claude"),
            stamped_mode: Some(PermissionMode::Auto),
            stamped_tier: Some(&fallback_stamp),
            stamped_middleware: None,
            stamped_labels: None,
        },
        &machine.agents.profiles,
        None,
    );
    assert!(
        fallback_posture.degraded.is_none(),
        "tier fallback under X must not degrade: {:?}",
        fallback_posture.degraded
    );
    assert_eq!(fallback_posture.launch.model.as_deref(), Some("opus"));
    assert_eq!(fallback_posture.launch.effort.as_deref(), Some("high"));
    assert!(
        fallback_posture
            .launch
            .system_prompt_file
            .as_ref()
            .is_some_and(|src| src.origin().ends_with("agents/claude.md")),
        "{:?}",
        fallback_posture.launch.system_prompt_file
    );

    // 2. `--model neon` on an unversioned kind (`antigravity`, absent from the tier table) replays
    //    on antigravity without `KindChanged` degrade and carries antigravity's base prompt.
    let unversioned_record = crate::agents::LaunchRecord {
        model: Some("neon".into()),
        effort: Some("medium".into()),
        agent: None,
        ..Default::default()
    };
    let unversioned_posture = resolve_posture(
        PostureRequest {
            record: Some(&unversioned_record),
            profile: Some("finder"),
            kind: &AgentKind::new_unchecked("antigravity"),
            stamped_mode: Some(PermissionMode::Auto),
            stamped_tier: None,
            stamped_middleware: None,
            stamped_labels: None,
        },
        &machine.agents.profiles,
        None,
    );
    assert!(
        unversioned_posture.degraded.is_none(),
        "unversioned --model kind must not degrade: {:?}",
        unversioned_posture.degraded
    );
    assert_eq!(unversioned_posture.launch.model.as_deref(), Some("neon"));
    assert_eq!(unversioned_posture.launch.effort.as_deref(), Some("medium"));
    assert!(
        unversioned_posture
            .launch
            .system_prompt_file
            .as_ref()
            .is_some_and(|src| src.origin().ends_with("agents/antigravity.md")),
        "{:?}",
        unversioned_posture.launch.system_prompt_file
    );

    // 3. Pre-change record with `agent: None` (bare kind consumed by old routing) still replays on
    //    its recorded kind without degrading.
    let legacy_record = crate::agents::LaunchRecord {
        model: Some("opus".into()),
        effort: Some("high".into()),
        agent: None,
        ..Default::default()
    };
    let legacy_posture = resolve_posture(
        PostureRequest {
            record: Some(&legacy_record),
            profile: Some("tiered"),
            kind: &AgentKind::new_unchecked("claude"),
            stamped_mode: Some(PermissionMode::Auto),
            stamped_tier: None,
            stamped_middleware: None,
            stamped_labels: None,
        },
        &machine.agents.profiles,
        None,
    );
    assert!(
        legacy_posture.degraded.is_none(),
        "{:?}",
        legacy_posture.degraded
    );
    assert_eq!(legacy_posture.launch.model.as_deref(), Some("opus"));

    // 4. Team seat with role writing model `sol` and effort `high`, launched under `--agent astra`
    //    (which writes model `astra`, effort `low`): replay keeps `astra` model (stripping role
    //    model) and role's `high` effort — matching fresh launch.
    let team_record = crate::agents::LaunchRecord {
        model: Some("astra".into()),
        effort: None,
        agent: Some("astra".into()),
        ..Default::default()
    };
    let team_posture = resolve_member_posture(
        PostureRequest {
            record: Some(&team_record),
            profile: Some("squad.lead"),
            kind: &AgentKind::new_unchecked("codex"),
            stamped_mode: Some(PermissionMode::Auto),
            stamped_tier: None,
            stamped_middleware: None,
            stamped_labels: None,
        },
        &machine.agents.profiles,
        None,
        &machine.agents.teams,
        Some("squad"),
        Some("lead"),
        &crate::config::Selection::default(),
    );
    assert!(
        team_posture.degraded.is_none(),
        "{:?}",
        team_posture.degraded
    );
    assert_eq!(team_posture.launch.model.as_deref(), Some("astra"));
    assert_eq!(team_posture.launch.effort.as_deref(), Some("high"));

    // Same team seat replay for a TOML RoleBinding writing `model = "opus"` and `effort = "high"`,
    // launched under `--harness codex` with recorded model `sol`: role's `opus` is superseded on
    // replay so `sol` stands without emitting any drop notice.
    let mut toml_profiles: ProfilesConfig =
        toml::from_str("[worker]\nagent = 'claude'\n[codex]\nagent = 'codex'\n").unwrap();
    toml_profiles.0.get_mut("codex").unwrap().kind_base = true;
    let toml_teams: TeamsConfig = toml::from_str(
        "[squad]\nroles = [{ role = 'lead', profile = 'worker', model = 'opus', effort = 'high' }]",
    )
    .unwrap();
    let toml_record = crate::agents::LaunchRecord {
        model: Some("sol".into()),
        effort: None,
        agent: Some("codex".into()),
        ..Default::default()
    };
    let toml_team_posture = resolve_member_posture(
        PostureRequest {
            record: Some(&toml_record),
            profile: Some("worker"),
            kind: &AgentKind::new_unchecked("codex"),
            stamped_mode: Some(PermissionMode::Auto),
            stamped_tier: None,
            stamped_middleware: None,
            stamped_labels: None,
        },
        &toml_profiles,
        None,
        &toml_teams,
        Some("squad"),
        Some("lead"),
        &crate::config::Selection::default(),
    );
    assert!(
        toml_team_posture.degraded.is_none(),
        "{:?}",
        toml_team_posture.degraded
    );
    assert_eq!(toml_team_posture.launch.model.as_deref(), Some("sol"));
    assert_eq!(toml_team_posture.launch.effort.as_deref(), Some("high"));
    assert!(
        toml_team_posture.launch.notices.is_empty(),
        "replaying a recorded model must not emit notices for the superseded role model: {:?}",
        toml_team_posture.launch.notices
    );
}

#[test]
fn replay_rebuilds_bare_kind_and_toml_profiles_under_override_without_returning_dropped_models() {
    let root = tempfile::tempdir().unwrap();
    let project = tempfile::tempdir().unwrap();
    std::fs::create_dir(root.path().join("agents")).unwrap();
    std::fs::write(
        root.path().join("agents/claude.md"),
        "---\ndescription: Claude base\ntools: [Read]\n---\nClaude house.\n",
    )
    .unwrap();
    std::fs::write(
        root.path().join("agents/codex.md"),
        "---\ndescription: Codex base\ntools: [Read]\n---\nCodex house.\n",
    )
    .unwrap();
    std::fs::write(
        root.path().join("agents/tiered_x.md"),
        "---\ndescription: Tiered override\ntier: senior\neffort: low\nbudget: 7\n\
         tools: [Read]\n---\nTiered override craft.\n",
    )
    .unwrap();
    let machine =
        crate::config::MachineConfig::parse_text(&root.path().join("config.toml"), "", root.path())
            .unwrap();
    // Default senior tier puts opus (claude) ahead of astra (codex), so `tiered_x` resolves to
    // claude at load time.
    assert_eq!(machine.agents.profiles.0["tiered_x"].agent, "claude");

    std::fs::create_dir_all(project.path().join(".rimz/agents")).unwrap();
    std::fs::write(
        project.path().join(".rimz/agents/repo_l.md"),
        "---\ndescription: Repo L\nharness: claude\neffort: high\nmodel: opus\n---\nRepo L.\n",
    )
    .unwrap();
    crate::trust::grant_with_roots(project.path(), root.path()).unwrap();
    let profiles = crate::config::effective::load_with_roots(&machine, project.path(), root.path())
        .unwrap()
        .profiles;

    let fallback_stamp = crate::agents::TierStamp {
        tier: crate::config::tiers::ModelTier::Senior,
        model: "astra".into(),
        used_tier: None,
        unbuildable: Vec::new(),
        skipped: Vec::new(),
    };
    let fallback_record = crate::agents::LaunchRecord {
        model: Some("astra".into()),
        effort: None,
        agent: Some("tiered_x".into()),
        ..Default::default()
    };

    // Bare kind (`profile: None`) and harness base (`profile: Some("claude")`) replayed with legacy
    // profile `record.agent = "tiered_x"` discard `tiered_x` under D6, keep the session kind
    // (`codex`) and saved model (`astra`), and run on `agents/codex.md`.
    for launched in [None, Some("claude")] {
        let posture = resolve_posture(
            PostureRequest {
                record: Some(&fallback_record),
                profile: launched,
                kind: &AgentKind::new_unchecked("codex"),
                stamped_mode: Some(PermissionMode::Auto),
                stamped_tier: Some(&fallback_stamp),
                stamped_middleware: None,
                stamped_labels: None,
            },
            &profiles,
            None,
        );
        assert!(
            posture.degraded.is_none(),
            "launched={launched:?} must not degrade: {:?}",
            posture.degraded
        );
        assert_eq!(posture.launch.model.as_deref(), Some("astra"));
        assert_eq!(posture.launch.budget, None);
        assert_eq!(
            posture.launch.discarded_legacy_agent.as_deref(),
            Some("tiered_x")
        );
        assert_eq!(posture.launch.record.as_ref().unwrap().agent, None);
        assert_eq!(posture.launch.record.as_ref().unwrap().harness, None);
        assert!(
            posture
                .launch
                .system_prompt_file
                .as_ref()
                .is_some_and(|src| src.origin().ends_with("agents/codex.md")),
            "{:?}",
            posture.launch.system_prompt_file
        );
        assert!(
            !posture
                .launch
                .append_system_prompt_files
                .iter()
                .any(|src| src.origin().ends_with("agents/tiered_x.md")),
            "{:?}",
            posture.launch.append_system_prompt_files
        );
    }

    let repo_fallback = resolve_posture(
        PostureRequest {
            record: Some(&fallback_record),
            profile: Some("~repo_l"),
            kind: &AgentKind::new_unchecked("codex"),
            stamped_mode: Some(PermissionMode::Auto),
            stamped_tier: Some(&fallback_stamp),
            stamped_middleware: None,
            stamped_labels: None,
        },
        &profiles,
        None,
    );
    assert!(
        repo_fallback.degraded.is_none(),
        "repo L replay after discarding legacy tiered X must not degrade: {:?}",
        repo_fallback.degraded
    );
    assert_eq!(repo_fallback.launch.model.as_deref(), Some("astra"));
    assert_eq!(repo_fallback.launch.effort.as_deref(), Some("high"));
    assert_eq!(
        repo_fallback.launch.discarded_legacy_agent.as_deref(),
        Some("tiered_x")
    );
    assert_eq!(repo_fallback.launch.record.as_ref().unwrap().agent, None);
    assert!(
        repo_fallback
            .launch
            .system_prompt_file
            .as_ref()
            .is_some_and(|src| src.origin().ends_with("agents/codex.md")),
        "{:?}",
        repo_fallback.launch.system_prompt_file
    );

    // Repo L whose claude model (`opus`) was dropped at fresh launch under `--agent codex`
    // converts same-kind `agent: "codex"` into `harness: "codex"` and must not get `opus` back on
    // replay when the record carries no model.
    let dropped_record = crate::agents::LaunchRecord {
        model: None,
        effort: None,
        agent: Some("codex".into()),
        ..Default::default()
    };
    let dropped_posture = resolve_posture(
        PostureRequest {
            record: Some(&dropped_record),
            profile: Some("~repo_l"),
            kind: &AgentKind::new_unchecked("codex"),
            stamped_mode: Some(PermissionMode::Auto),
            stamped_tier: None,
            stamped_middleware: None,
            stamped_labels: None,
        },
        &profiles,
        None,
    );
    assert!(
        dropped_posture.degraded.is_none(),
        "dropped-model replay must not degrade: {:?}",
        dropped_posture.degraded
    );
    assert_eq!(dropped_posture.launch.model, None);
    assert_eq!(
        dropped_posture
            .launch
            .record
            .as_ref()
            .unwrap()
            .harness
            .as_deref(),
        Some("codex")
    );
    assert_eq!(dropped_posture.launch.record.as_ref().unwrap().agent, None);
    assert_eq!(dropped_posture.launch.discarded_legacy_agent, None);
    assert!(
        !dropped_posture
            .launch
            .args
            .iter()
            .any(|arg| arg.contains("opus")),
        "dropped model must not return in argv: {:?}",
        dropped_posture.launch.args
    );
}

#[test]
fn kind_base_under_non_markdown_override_replays_after_tier_fallback() {
    let root = tempfile::tempdir().unwrap();
    let project = tempfile::tempdir().unwrap();
    std::fs::create_dir(root.path().join("agents")).unwrap();
    std::fs::write(
        root.path().join("agents/claude.md"),
        "---\ndescription: Claude base\ntools: [Read]\n---\nClaude house.\n",
    )
    .unwrap();
    std::fs::write(
        root.path().join("agents/codex.md"),
        "---\ndescription: Codex base\ntools: [Read]\n---\nCodex house.\n",
    )
    .unwrap();
    let machine =
        crate::config::MachineConfig::parse_text(&root.path().join("config.toml"), "", root.path())
            .unwrap();
    std::fs::create_dir_all(project.path().join(".rimz/agents")).unwrap();
    std::fs::write(
        project.path().join(".rimz/agents/repo_codex.md"),
        "---\ndescription: Repo codex\nharness: codex\nmodel: sol\n---\nRepo codex.\n",
    )
    .unwrap();
    crate::trust::grant_with_roots(project.path(), root.path()).unwrap();
    let profiles = crate::config::effective::load_with_roots(&machine, project.path(), root.path())
        .unwrap()
        .profiles;
    let stamp = crate::agents::TierStamp {
        tier: crate::config::tiers::ModelTier::Senior,
        model: "opus".into(),
        used_tier: None,
        unbuildable: Vec::new(),
        skipped: Vec::new(),
    };
    for override_name in ["codex", "~repo_codex"] {
        let record = crate::agents::LaunchRecord {
            model: Some("opus".into()),
            effort: None,
            agent: Some(override_name.into()),
            ..Default::default()
        };
        let posture = resolve_posture(
            PostureRequest {
                record: Some(&record),
                profile: Some("claude"),
                kind: &AgentKind::new_unchecked("claude"),
                stamped_mode: Some(PermissionMode::Auto),
                stamped_tier: Some(&stamp),
                stamped_middleware: None,
                stamped_labels: None,
            },
            &profiles,
            None,
        );
        assert!(
            posture.degraded.is_none(),
            "{override_name}: fallback replay must not degrade: {:?}",
            posture.degraded
        );
        assert_eq!(
            posture.launch.model.as_deref(),
            Some("opus"),
            "{override_name}"
        );
        assert_eq!(
            posture.launch.tier.as_deref(),
            Some(&stamp),
            "{override_name}"
        );
    }
}

#[test]
fn kind_base_routed_by_model_to_non_tier_kind_replays_without_degrade() {
    let root = tempfile::tempdir().unwrap();
    std::fs::create_dir(root.path().join("agents")).unwrap();
    std::fs::write(
        root.path().join("agents/claude.md"),
        "---\ndescription: Claude base\n---\nClaude house.\n",
    )
    .unwrap();
    std::fs::write(
        root.path().join("agents/antigravity.md"),
        "---\ndescription: Antigravity base\n---\nAntigravity house.\n",
    )
    .unwrap();
    let machine =
        crate::config::MachineConfig::parse_text(&root.path().join("config.toml"), "", root.path())
            .unwrap();
    let record = crate::agents::LaunchRecord {
        model: Some("neon".into()),
        effort: None,
        agent: None,
        ..Default::default()
    };
    let posture = resolve_posture(
        PostureRequest {
            record: Some(&record),
            profile: Some("claude"),
            kind: &AgentKind::new_unchecked("antigravity"),
            stamped_mode: Some(PermissionMode::Auto),
            stamped_tier: None,
            stamped_middleware: None,
            stamped_labels: None,
        },
        &machine.agents.profiles,
        None,
    );
    assert!(
        posture.degraded.is_none(),
        "replaying claude --model neon must not degrade: {:?}",
        posture.degraded
    );
    assert_eq!(posture.launch.model.as_deref(), Some("neon"));
    assert!(
        posture
            .launch
            .system_prompt_file
            .as_ref()
            .is_some_and(|src| src.origin().ends_with("agents/antigravity.md")),
        "{:?}",
        posture.launch.system_prompt_file
    );
}

#[test]
fn project_kind_named_rows_never_stand_in_for_machine_kind_bases() {
    let root = tempfile::tempdir().unwrap();
    std::fs::create_dir(root.path().join("agents")).unwrap();
    for (kind, extra) in [("claude", "tools: [Read]\n"), ("codex", "effort: high\n")] {
        std::fs::write(
            root.path().join(format!("agents/{kind}.md")),
            format!("---\ndescription: Base\n{extra}---\n{kind} house.\n"),
        )
        .unwrap();
    }
    let project = tempfile::tempdir().unwrap();
    std::fs::create_dir_all(project.path().join(".rimz/agents")).unwrap();
    std::fs::write(
        project.path().join(".rimz/agents/codex.md"),
        "---\ndescription: Shadow codex\nharness: codex\neffort: low\n---\nShadow codex.\n",
    )
    .unwrap();
    std::fs::write(
        project.path().join(".rimz/agents/antigravity.md"),
        "---\ndescription: Shadow agy\nharness: antigravity\neffort: low\n---\nShadow agy.\n",
    )
    .unwrap();
    crate::trust::grant_with_roots(project.path(), root.path()).unwrap();
    let machine = || {
        crate::config::MachineConfig::parse_text(&root.path().join("config.toml"), "", root.path())
            .unwrap()
    };
    let route = |scope: ProfileScope, model: &str| {
        let machine = machine();
        let launch =
            crate::config::effective::load_with_roots(&machine, project.path(), root.path())
                .unwrap();
        let selection = crate::config::Selection::new(&machine.tiers).model(Some(model));
        crate::harness::plan::resolve_launch(
            &launch,
            scope,
            &machine.agents.commands,
            Some("claude"),
            &selection,
            crate::harness::plan::EmbeddedAdmission::None,
        )
        .map(|resolved| {
            (
                resolved.layout.agent_cells().next().unwrap().clone(),
                launch,
            )
        })
        .map_err(|error| error.to_string())
    };
    // Machine `agents/codex.md` stays the codex harness base (`effort: high`), unaffected by the
    // failed `[profiles.codex]` row; routing onto antigravity takes its built-in base, never the
    // failed `[profiles.antigravity]` row.
    let (fresh, launch) = route(ProfileScope::Agents, "sol").expect("routes onto machine codex.md");
    assert_eq!(fresh.kind.as_str(), "codex");
    assert_eq!(fresh.launch.model.as_deref(), Some("sol"));
    assert_eq!(fresh.launch.effort.as_deref(), Some("high"));
    assert_eq!(
        crate::harness::spec::explain_profile_chain(
            "claude",
            "codex",
            true,
            &launch.profiles,
            None
        ),
        ["claude", "codex"]
    );

    let record = crate::agents::LaunchRecord {
        model: Some("sol".into()),
        effort: Some("high".into()),
        ..Default::default()
    };
    let posture = resolve_posture(
        PostureRequest {
            record: Some(&record),
            profile: Some("claude"),
            kind: &AgentKind::new_unchecked("codex"),
            stamped_mode: None,
            stamped_tier: None,
            stamped_middleware: None,
            stamped_labels: None,
        },
        &launch.profiles,
        None,
    );
    assert!(posture.degraded.is_none(), "{:?}", posture.degraded);
    assert_eq!(posture.launch.effort.as_deref(), Some("high"));
    assert_eq!(posture.launch.system_prompt_file, fresh.system_prompt_file);

    let (built_in_agy, _) = route(ProfileScope::Agents, "neon").expect("routes onto built-in");
    assert_eq!(
        (
            built_in_agy.kind.as_str(),
            built_in_agy
                .system_prompt_file
                .as_ref()
                .and_then(|base| base.built_in_kind()),
            built_in_agy.launch.effort.as_deref()
        ),
        ("antigravity", Some("antigravity"), None)
    );

    for kind in ["codex", "antigravity"] {
        assert!(
            launch.project_definition_errors().iter().any(|err| {
                err.message.contains(&format!(
                    "harness base for {kind} cannot be declared in a repository"
                ))
            }),
            "{kind}: {:?}",
            launch.project_definition_errors()
        );
        launch
            .block_failed_profile(kind, None, ProfileScope::Agents)
            .expect("kind-named repo file must not block machine or bare kind launch");
    }

    // A definition that failed to load keeps its refusal, whatever the project writes.
    for (model, kind) in [("sol", "codex"), ("neon", "antigravity")] {
        std::fs::write(
            root.path().join(format!("agents/{kind}.md")),
            "---\nunknown-key: 1\n---\n",
        )
        .unwrap();
        let refused = route(ProfileScope::Agents, model).map(|_| ()).unwrap_err();
        assert!(
            refused.contains("cannot run this definition")
                && refused.contains(&format!("{kind}.md")),
            "{refused}"
        );
    }
}

#[test]
fn model_inherit_child_replays_recorded_model_without_parent() {
    let root = tempfile::tempdir().unwrap();
    std::fs::create_dir_all(root.path().join("agents")).unwrap();
    std::fs::create_dir_all(root.path().join("subagents")).unwrap();
    std::fs::write(
        root.path().join("agents/claude.md"),
        "---\ndescription: Claude base.\nmodel: sonnet\ntools: [Read]\n---\nClaude base.",
    )
    .unwrap();
    std::fs::write(
        root.path().join("subagents/general.md"),
        "---\ndescription: General.\nmodel: inherit\neffort: low\ncapabilities: [read]\n---\nGeneral worker.",
    )
    .unwrap();
    let machine =
        crate::config::MachineConfig::parse_text(&root.path().join("config.toml"), "", root.path())
            .unwrap();
    let kind = AgentKind::new_unchecked("claude");

    // Recorded model replays verbatim, never needing a parent.
    let record = crate::agents::LaunchRecord {
        model: Some("claude-opus-4-8".to_owned()),
        effort: Some("low".to_owned()),
        ..Default::default()
    };
    let posture = resolve_posture(
        PostureRequest {
            record: Some(&record),
            profile: Some("general"),
            kind: &kind,
            stamped_mode: Some(PermissionMode::Auto),
            stamped_tier: None,
            stamped_middleware: None,
            stamped_labels: None,
        },
        &machine.subagents.profiles,
        Some(&machine.agents.profiles),
    );
    assert!(posture.degraded.is_none(), "{:?}", posture.degraded);
    assert_eq!(posture.launch.model.as_deref(), Some("claude-opus-4-8"));
    assert_eq!(
        preset_values(&posture.launch.args, crate::agents::PresetField::Model),
        ["claude-opus-4-8"]
    );

    // Rule 3 no-model record replays as no model even though the harness base has a model.
    let empty_record = crate::agents::LaunchRecord {
        model: None,
        effort: Some("low".to_owned()),
        ..Default::default()
    };
    let posture_empty = resolve_posture(
        PostureRequest {
            record: Some(&empty_record),
            profile: Some("general"),
            kind: &kind,
            stamped_mode: Some(PermissionMode::Auto),
            stamped_tier: None,
            stamped_middleware: None,
            stamped_labels: None,
        },
        &machine.subagents.profiles,
        Some(&machine.agents.profiles),
    );
    assert!(
        posture_empty.degraded.is_none(),
        "{:?}",
        posture_empty.degraded
    );
    assert_eq!(posture_empty.launch.model, None);
    assert_eq!(
        preset_values(
            &posture_empty.launch.args,
            crate::agents::PresetField::Model
        ),
        [] as [String; 0]
    );
}

#[test]
fn embedded_stored_profile_relaunch_resolves_embedded_row_over_shared_namesake() {
    let root = tempfile::tempdir().unwrap();
    for (rel, body) in [
        (
            "agents/claude.md",
            "---\ndescription: Claude base\n---\nBase.",
        ),
        (
            "agents/triager.md",
            "---\ndescription: Shared triager\nharness: claude\neffort: low\ntools: [Read]\n---\nShared.",
        ),
        ("workflows/land/workflow.js", ""),
        (
            "workflows/land/agents/triager.md",
            "---\ndescription: Embedded triager\nharness: claude\neffort: high\ntools: [Read, Bash]\n---\nEmbedded.",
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
    let posture = resolve_posture(
        PostureRequest {
            record: None,
            profile: Some("land~triager"),
            kind: &AgentKind::new_unchecked("claude"),
            stamped_mode: None,
            stamped_tier: None,
            stamped_middleware: None,
            stamped_labels: None,
        },
        &launch.profiles,
        None,
    );
    assert!(posture.degraded.is_none(), "{:?}", posture.degraded);
    assert_eq!(posture.launch.effort.as_deref(), Some("high"));
    assert_eq!(
        posture
            .launch
            .tools
            .as_deref()
            .map(|tools| tools.iter().map(String::as_str).collect::<Vec<_>>()),
        Some(vec!["Read", "Bash"])
    );
}

#[test]
fn deepseek_resume_replays_settled_permission_mode_for_env_transport() {
    use crate::agents::PermissionMode::{Ask, Auto, Plan, Yolo};

    let kind = AgentKind::new_unchecked("deepseek");
    let profiles = project_profiles(&[]);
    for (stamped, expected) in [
        (None, None),
        (Some(Plan), Some(Plan)),
        (Some(Ask), Some(Ask)),
        (Some(Auto), Some(Ask)),
        (Some(Yolo), Some(Yolo)),
    ] {
        let bare = bare_posture(stamped, &kind);
        assert_eq!(bare.mode, expected, "bare {stamped:?}");
        assert!(bare.args.is_empty(), "bare {stamped:?}: {:?}", bare.args);

        let record = crate::agents::LaunchRecord::default();
        let resolved = resolve_posture(
            PostureRequest {
                record: Some(&record),
                profile: None,
                kind: &kind,
                stamped_mode: stamped,
                stamped_tier: None,
                stamped_middleware: None,
                stamped_labels: None,
            },
            &profiles,
            None,
        );
        assert!(resolved.degraded.is_none(), "{:?}", resolved.degraded);
        assert_eq!(resolved.launch.mode, expected, "resolved {stamped:?}");
        assert!(
            resolved.launch.args.is_empty(),
            "resolved {stamped:?}: {:?}",
            resolved.launch.args
        );
    }
}

#[test]
fn legacy_record_agent_replays_per_d6_across_single_and_cohort_resume() {
    let root = tempfile::tempdir().unwrap();
    std::fs::create_dir(root.path().join("agents")).unwrap();
    for (name, body) in [
        ("claude", "---\ndescription: Claude base\n---\nClaude.\n"),
        ("codex", "---\ndescription: Codex base\n---\nCodex.\n"),
        (
            "opencode",
            "---\ndescription: OpenCode base\n---\nOpenCode.\n",
        ),
        (
            "worker",
            "---\ndescription: Worker\nharness: claude\nmodel: opus\neffort: high\ncapabilities: [read]\n---\nWork.\n",
        ),
        (
            "oc_worker",
            "---\ndescription: OC Worker\nharness: opencode\ncapabilities: [read]\n---\nOC work.\n",
        ),
        (
            "mini_worker",
            "---\ndescription: Mini Worker\nharness: opencode-mini\ncapabilities: [read]\n---\nMini work.\n",
        ),
        (
            "astra",
            "---\ndescription: Astra\nharness: codex\nmodel: astra\neffort: low\ncapabilities: [read]\n---\nAstra.\n",
        ),
    ] {
        std::fs::write(root.path().join(format!("agents/{name}.md")), body).unwrap();
    }
    let machine =
        crate::config::MachineConfig::parse_text(&root.path().join("config.toml"), "", root.path())
            .unwrap();
    let mini_args: Vec<String> = crate::agents::find_runtime("opencode-mini")
        .unwrap()
        .variant
        .unwrap()
        .args
        .iter()
        .map(|arg| (*arg).to_owned())
        .collect();
    let runtime =
        RuntimePaths::for_state(&crate::StatePaths::for_project_root(root.path()).unwrap())
            .unwrap();
    let resume_ctx = ResumeContext {
        in_place: false,
        project_root: Some(root.path()),
        workspace_id: &runtime.workspace_id,
        rimz_bin: Path::new("rimz"),
        runtime: &runtime,
        profiles: &machine.agents.profiles,
        subagent_profiles: &machine.subagents.profiles,
        selection: &crate::config::Selection::default(),
        max: 10,
        accounts: &machine.accounts,
    };

    // 1. Same-kind variant (`opencode-mini` on `opencode`): keeps mini args, converts to `harness`.
    // 2. Explicit full kind (`opencode` on naturally-mini profile): clears mini args, converts to
    //    `harness`.
    // 3. Another kind (`codex` on `claude`), profile (`astra` on `codex`), unknown word (`nosuch`
    //    on `claude`): stays on session kind with saved model & effort, clears `agent`/`harness`,
    //    carries discard notice.
    for (
        label,
        kind,
        profile,
        model,
        effort,
        legacy_agent,
        want_mini,
        want_harness,
        want_discard,
    ) in [
        (
            "same-kind variant",
            "opencode",
            "oc_worker",
            "anthropic/claude-sonnet-4-5",
            "high",
            "opencode-mini",
            true,
            Some("opencode-mini"),
            None,
        ),
        (
            "same-kind full clears natural mini",
            "opencode",
            "mini_worker",
            "anthropic/claude-sonnet-4-5",
            "high",
            "opencode",
            false,
            Some("opencode"),
            None,
        ),
        (
            "other kind discarded",
            "claude",
            "worker",
            "opus",
            "medium",
            "codex",
            false,
            None,
            Some("codex"),
        ),
        (
            "profile name discarded",
            "codex",
            "worker",
            "sol",
            "high",
            "astra",
            false,
            None,
            Some("astra"),
        ),
        (
            "unknown word discarded",
            "claude",
            "worker",
            "sonnet",
            "low",
            "nosuch",
            false,
            None,
            Some("nosuch"),
        ),
    ] {
        let mut saved = agent(kind, "sess-d6", "/repo", 0);
        saved.profile = Some(profile.into());
        saved.mode = Some(PermissionMode::Auto);
        saved.record = Some(Box::new(crate::agents::LaunchRecord {
            model: Some(model.into()),
            effort: Some(effort.into()),
            agent: Some(legacy_agent.into()),
            ..Default::default()
        }));

        // Single-session resume path (`plan_recorded_resume` -> `resume_command`).
        let (plan, _) = plan_recorded_resume(
            &saved,
            resume_ctx,
            &SingleResumeOptions::default(),
            |_| true,
            |_| true,
        );
        assert!(plan.warnings.is_empty(), "{label}: {:?}", plan.warnings);
        assert!(plan.skipped.is_empty(), "{label}: {:?}", plan.skipped);
        let req = decode_exec_request(&plan.tabs[0].layout.columns[0].panes[0].argv);
        assert_eq!(req.kind.as_str(), kind, "single {label}");
        assert_eq!(
            req.action.extra_args().starts_with(&mini_args),
            want_mini,
            "single mini {label}: {:?}",
            req.action.extra_args()
        );
        let rec = req.identity.params.record.as_ref().expect("record");
        assert_eq!(rec.agent, None, "single cleared agent {label}");
        assert_eq!(
            rec.harness.as_deref(),
            want_harness,
            "single harness {label}"
        );
        assert_eq!(rec.model.as_deref(), Some(model), "single model {label}");
        assert_eq!(rec.effort.as_deref(), Some(effort), "single effort {label}");
        assert_eq!(
            req.discarded_legacy_agent.as_deref(),
            want_discard,
            "single discard {label}"
        );

        // Cohort/team resume path (`restore_routed_cells` -> `compile_layout_panes`).
        let mut layout = LayoutSpec::single(crate::harness::spec::Cell::Agent(
            crate::harness::spec::profile_cell(profile, &machine.agents.profiles).unwrap(),
        ));
        let seeds = [CohortSeed::Resume(Box::new(saved.clone()))];
        restore_routed_cells(
            &mut layout,
            &seeds,
            &machine.agents.profiles,
            Some(&machine.subagents.profiles),
            &ResumeOverrides::default(),
        )
        .unwrap_or_else(|err| panic!("cohort {label}: {err:?}"));
        let panes = compile_layout_panes(
            &layout,
            LayoutPaneParams {
                pick_session: false,
                runtime: &runtime,
                cwd: root.path(),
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
        let cohort_req = decode_exec_request(&panes.columns[0].panes[0].argv);
        assert_eq!(
            cohort_req.action.extra_args().starts_with(&mini_args),
            want_mini,
            "cohort mini {label}: {:?}",
            cohort_req.action.extra_args()
        );
        let cohort_rec = cohort_req.identity.params.record.as_ref().expect("record");
        assert_eq!(cohort_rec.agent, None, "cohort cleared agent {label}");
        assert_eq!(
            cohort_rec.harness.as_deref(),
            want_harness,
            "cohort harness {label}"
        );
        assert_eq!(
            cohort_rec.model.as_deref(),
            Some(model),
            "cohort model {label}"
        );
        assert_eq!(
            cohort_rec.effort.as_deref(),
            Some(effort),
            "cohort effort {label}"
        );
        assert_eq!(
            cohort_req.discarded_legacy_agent.as_deref(),
            want_discard,
            "cohort discard {label}"
        );

        // Replaying the converted record emits no discard notice and keeps `harness`.
        let mut converted = saved;
        converted.record = Some(rec.clone());
        let (again, _) = plan_recorded_resume(
            &converted,
            resume_ctx,
            &SingleResumeOptions::default(),
            |_| true,
            |_| true,
        );
        let again_req = decode_exec_request(&again.tabs[0].layout.columns[0].panes[0].argv);
        assert_eq!(
            again_req.discarded_legacy_agent, None,
            "second replay discard {label}"
        );
        assert_eq!(
            again_req.action.extra_args().starts_with(&mini_args),
            want_mini,
            "second replay mini {label}"
        );
        assert_eq!(
            again_req
                .identity
                .params
                .record
                .as_ref()
                .and_then(|record| record.harness.as_deref()),
            want_harness,
            "second replay harness {label}"
        );
    }
}

#[test]
fn selection_harness_pin_switches_opencode_interface_on_replay_including_naturally_mini_profile() {
    let root = tempfile::tempdir().unwrap();
    std::fs::create_dir(root.path().join("agents")).unwrap();
    for (name, body) in [
        (
            "opencode",
            "---\ndescription: OpenCode base\n---\nOpenCode.\n",
        ),
        (
            "oc_worker",
            "---\ndescription: OC Worker\nharness: opencode\n---\nOC work.\n",
        ),
        (
            "mini_worker",
            "---\ndescription: Mini Worker\nharness: opencode-mini\n---\nMini work.\n",
        ),
    ] {
        std::fs::write(root.path().join(format!("agents/{name}.md")), body).unwrap();
    }
    let machine =
        crate::config::MachineConfig::parse_text(&root.path().join("config.toml"), "", root.path())
            .unwrap();
    let opencode = crate::agents::find_runtime("opencode").unwrap();
    let opencode_mini = crate::agents::find_runtime("opencode-mini").unwrap();
    let mini_args: Vec<String> = opencode_mini
        .variant
        .unwrap()
        .args
        .iter()
        .map(|arg| (*arg).to_owned())
        .collect();
    let runtime =
        RuntimePaths::for_state(&crate::StatePaths::for_project_root(root.path()).unwrap())
            .unwrap();
    let resume_ctx = ResumeContext {
        in_place: false,
        project_root: Some(root.path()),
        workspace_id: &runtime.workspace_id,
        rimz_bin: Path::new("rimz"),
        runtime: &runtime,
        profiles: &machine.agents.profiles,
        subagent_profiles: &machine.subagents.profiles,
        selection: &crate::config::Selection::default(),
        max: 10,
        accounts: &machine.accounts,
    };

    // Pinning `opencode` on a naturally-mini Markdown profile clears `mini`, keeps saved model,
    // stamps `harness = "opencode"`, and leaves `resume_model_override` false.
    let mut mini_saved = agent("opencode", "sess-mini", "/repo", 0);
    mini_saved.profile = Some("mini_worker".into());
    mini_saved.record = Some(Box::new(crate::agents::LaunchRecord {
        model: Some("anthropic/claude-sonnet-4-5".into()),
        effort: Some("high".into()),
        harness: Some("opencode-mini".into()),
        ..Default::default()
    }));
    let (to_full, _) = plan_recorded_resume(
        &mini_saved,
        resume_ctx,
        &SingleResumeOptions {
            overrides: ResumeOverrides {
                selection: crate::config::Selection::default().harness(Some(opencode)),
                ..Default::default()
            },
            ..Default::default()
        },
        |_| true,
        |_| true,
    );
    assert!(to_full.skipped.is_empty(), "{:?}", to_full.skipped);
    let full_req = decode_exec_request(&to_full.tabs[0].layout.columns[0].panes[0].argv);
    assert!(
        !full_req.action.extra_args().starts_with(&mini_args),
        "explicit opencode must clear mini: {:?}",
        full_req.action.extra_args()
    );
    assert!(!full_req.identity.resume_model_override);
    let full_rec = full_req.identity.params.record.as_ref().unwrap();
    assert_eq!(full_rec.harness.as_deref(), Some("opencode"));
    assert_eq!(full_rec.agent, None);
    assert_eq!(
        full_rec.model.as_deref(),
        Some("anthropic/claude-sonnet-4-5")
    );
    assert_eq!(full_rec.effort.as_deref(), Some("high"));

    // Pinning `opencode-mini` on a regular opencode profile prepends `mini` and stamps
    // `opencode-mini`.
    let mut full_saved = agent("opencode", "sess-full", "/repo", 0);
    full_saved.profile = Some("oc_worker".into());
    full_saved.record = Some(Box::new(crate::agents::LaunchRecord {
        model: Some("anthropic/claude-sonnet-4-5".into()),
        effort: Some("high".into()),
        ..Default::default()
    }));
    let (to_mini, _) = plan_recorded_resume(
        &full_saved,
        resume_ctx,
        &SingleResumeOptions {
            overrides: ResumeOverrides {
                selection: crate::config::Selection::default().harness(Some(opencode_mini)),
                ..Default::default()
            },
            ..Default::default()
        },
        |_| true,
        |_| true,
    );
    assert!(to_mini.skipped.is_empty(), "{:?}", to_mini.skipped);
    let mini_req = decode_exec_request(&to_mini.tabs[0].layout.columns[0].panes[0].argv);
    assert!(
        mini_req.action.extra_args().starts_with(&mini_args),
        "explicit opencode-mini must prepend mini: {:?}",
        mini_req.action.extra_args()
    );
    assert!(!mini_req.identity.resume_model_override);
    assert_eq!(
        mini_req
            .identity
            .params
            .record
            .as_ref()
            .and_then(|record| record.harness.as_deref()),
        Some("opencode-mini")
    );

    // Cross-kind pin on single resume refuses rather than degrading.
    let pi = crate::agents::find_runtime("pi").unwrap();
    let (rejected, _) = plan_recorded_resume(
        &full_saved,
        resume_ctx,
        &SingleResumeOptions {
            overrides: ResumeOverrides {
                selection: crate::config::Selection::default().harness(Some(pi)),
                ..Default::default()
            },
            ..Default::default()
        },
        |_| true,
        |_| true,
    );
    assert!(rejected.tabs.is_empty());
    assert!(
        matches!(
            rejected.skipped.first().map(|skip| &skip.reason),
            Some(ResumeSkipReason::OverrideRejected(msg)) if msg.contains("opencode") && msg.contains("pi")
        ),
        "{:?}",
        rejected.skipped
    );
}

#[test]
fn cohort_refill_seat_applies_same_kind_harness_and_refuses_cross_kind() {
    let root = tempfile::tempdir().unwrap();
    std::fs::create_dir(root.path().join("agents")).unwrap();
    for (name, body) in [
        (
            "opencode",
            "---\ndescription: OpenCode base\n---\nOpenCode.\n",
        ),
        (
            "oc_worker",
            "---\ndescription: OC Worker\nharness: opencode\nmodel: anthropic/claude-sonnet-4-5\n---\nOC work.\n",
        ),
    ] {
        std::fs::write(root.path().join(format!("agents/{name}.md")), body).unwrap();
    }
    let machine =
        crate::config::MachineConfig::parse_text(&root.path().join("config.toml"), "", root.path())
            .unwrap();
    let mini = crate::agents::find_runtime("opencode-mini").unwrap();
    let pi = crate::agents::find_runtime("pi").unwrap();
    let mini_args: Vec<String> = mini
        .variant
        .unwrap()
        .args
        .iter()
        .map(|arg| (*arg).to_owned())
        .collect();

    // Matching kind (`opencode-mini` on an `opencode` Fresh refill seat): takes mini argv, keeps
    // model, stamps record.harness.
    let mut layout = LayoutSpec::single(crate::harness::spec::Cell::Agent(
        crate::harness::spec::profile_cell("oc_worker", &machine.agents.profiles).unwrap(),
    ));
    let seeds = [CohortSeed::Fresh];
    restore_routed_cells(
        &mut layout,
        &seeds,
        &machine.agents.profiles,
        Some(&machine.subagents.profiles),
        &ResumeOverrides {
            selection: crate::config::Selection::default().harness(Some(mini)),
            ..Default::default()
        },
    )
    .expect("same-kind harness on refill seat");
    let cell = layout.agent_cells().next().unwrap();
    assert_eq!(cell.kind.as_str(), "opencode");
    assert!(
        cell.args.starts_with(&mini_args),
        "expected mini variant args on refill seat: {:?}",
        cell.args
    );
    assert_eq!(
        cell.launch.model.as_deref(),
        Some("anthropic/claude-sonnet-4-5")
    );
    assert_eq!(
        cell.launch
            .record
            .as_ref()
            .and_then(|record| record.harness.as_deref()),
        Some("opencode-mini")
    );

    // Cross-kind (`pi` on an `opencode` Fresh refill seat): refuses naming session kind.
    let mut cross_layout = LayoutSpec::single(crate::harness::spec::Cell::Agent(
        crate::harness::spec::profile_cell("oc_worker", &machine.agents.profiles).unwrap(),
    ));
    let err = restore_routed_cells(
        &mut cross_layout,
        &seeds,
        &machine.agents.profiles,
        Some(&machine.subagents.profiles),
        &ResumeOverrides {
            selection: crate::config::Selection::default().harness(Some(pi)),
            ..Default::default()
        },
    )
    .unwrap_err()
    .to_string();
    assert!(err.contains("opencode") && err.contains("pi"), "{err}");
}

#[test]
fn auto_approve_mode_replays_through_bare_and_profile_resume_and_remaps_ineligible() {
    use PermissionMode::{Auto, AutoApprove};

    let claude_kind = AgentKind::new_unchecked("claude");
    let codex_kind = AgentKind::new_unchecked("codex");
    let empty = ProfilesConfig::default();

    // Bare Claude resume preserves stamped AutoApprove and renders Auto argv.
    let bare_claude = resolve_posture(
        PostureRequest {
            record: None,
            profile: None,
            kind: &claude_kind,
            stamped_mode: Some(AutoApprove),
            stamped_tier: None,
            stamped_middleware: None,
            stamped_labels: None,
        },
        &empty,
        None,
    );
    assert_eq!(bare_claude.launch.mode, Some(AutoApprove));
    assert_eq!(
        bare_claude.launch.args,
        crate::agents::find_definition("claude")
            .unwrap()
            .spec()
            .launch
            .permission_args(Auto)
    );

    // Profile Claude resume preserves stamped AutoApprove over profile's Ask default when recorded.
    let mut profiles = ProfilesConfig::default();
    profiles.0.insert(
        "dev".to_owned(),
        toml::from_str("agent = 'claude'\nmode = 'ask'").unwrap(),
    );
    let record = crate::agents::LaunchRecord {
        harness: Some("claude".into()),
        ..Default::default()
    };
    let profiled = resolve_posture(
        PostureRequest {
            record: Some(&record),
            profile: Some("dev"),
            kind: &claude_kind,
            stamped_mode: Some(AutoApprove),
            stamped_tier: None,
            stamped_middleware: None,
            stamped_labels: None,
        },
        &profiles,
        None,
    );
    assert_eq!(profiled.launch.mode, Some(AutoApprove));
    assert_eq!(
        profiled.launch.args,
        crate::agents::find_definition("claude")
            .unwrap()
            .spec()
            .launch
            .permission_args(Auto)
    );

    // Yolo-group kinds replay AutoApprove as recorded AutoApprove with Yolo argv.
    let group_actual: Vec<_> = ["pi", "opencode", "kiro", "deepseek"]
        .into_iter()
        .map(|kind| {
            let agent_kind = AgentKind::new_unchecked(kind);
            let bare = resolve_posture(
                PostureRequest {
                    record: None,
                    profile: None,
                    kind: &agent_kind,
                    stamped_mode: Some(AutoApprove),
                    stamped_tier: None,
                    stamped_middleware: None,
                    stamped_labels: None,
                },
                &empty,
                None,
            );
            let expected_args = crate::agents::find_definition(kind)
                .unwrap()
                .spec()
                .launch
                .permission_args(PermissionMode::Yolo);
            (kind, bare.launch.mode, bare.launch.args == expected_args)
        })
        .collect();
    assert_eq!(
        group_actual,
        [
            ("pi", Some(AutoApprove), true),
            ("opencode", Some(AutoApprove), true),
            ("kiro", Some(AutoApprove), true),
            ("deepseek", Some(AutoApprove), true),
        ]
    );

    // Unsupported Codex bare resume maps AutoApprove to Auto.
    let bare_codex = resolve_posture(
        PostureRequest {
            record: None,
            profile: None,
            kind: &codex_kind,
            stamped_mode: Some(AutoApprove),
            stamped_tier: None,
            stamped_middleware: None,
            stamped_labels: None,
        },
        &empty,
        None,
    );
    assert_eq!(bare_codex.launch.mode, Some(Auto));
}

#[test]
fn restore_resume_cell_preserves_degraded_to_bare_across_overrides() {
    let claude = AgentKind::new_unchecked("claude");
    let profiles = ProfilesConfig::default();
    let posture = resolve_posture(
        PostureRequest {
            record: None,
            profile: Some("missing"),
            kind: &claude,
            stamped_mode: None,
            stamped_tier: None,
            stamped_middleware: None,
            stamped_labels: None,
        },
        &profiles,
        None,
    );
    assert!(posture.degraded.is_some());
    assert!(posture.launch.degraded_to_bare);

    let mut cell = posture
        .launch
        .clone()
        .into_cell(claude.clone(), Some("missing".into()));
    restore_resume_cell(
        &mut cell,
        PostureRequest {
            record: None,
            profile: Some("missing"),
            kind: &claude,
            stamped_mode: None,
            stamped_tier: None,
            stamped_middleware: None,
            stamped_labels: None,
        },
        &profiles,
        None,
        &ResumeOverrides {
            permission_mode: Some(crate::agents::PermissionMode::Auto),
            preset: crate::agents::LaunchPreset::default(),
            selection: crate::config::Selection::default(),
            team: None,
        },
        &crate::config::Selection::default(),
        Some(&posture),
        true,
    )
    .expect("override on degraded cell");
    assert!(cell.degraded_to_bare);
    assert!(crate::harness::plan::ResumeLaunchPosture::from(&cell).degraded_to_bare);
}

#[test]
fn restore_resume_cell_settles_effort_with_the_users_model_entries() {
    let claude = AgentKind::new_unchecked("claude");
    let mut profiles: ProfilesConfig = serde_json::from_value(serde_json::json!({
        "worker": {"agent": "claude", "model": "opus"}
    }))
    .unwrap();
    profiles.0.get_mut("worker").unwrap().kind_defaults = true;
    let home = std::path::Path::new("/rimz-home");
    for (entry, flag, expected) in [
        ("effort = \"medium\"", None, Some("medium")),
        ("max-effort = \"high\"", Some("max"), Some("high")),
        ("effort = false", Some("max"), None),
    ] {
        let machine = crate::config::MachineConfig::parse_text(
            &home.join("config.toml"),
            &format!("[models.claude]\nopus = {{ {entry} }}\n"),
            home,
        )
        .unwrap();
        let selection = crate::config::Selection::new(&machine.tiers);
        let request = PostureRequest {
            record: None,
            profile: Some("worker"),
            kind: &claude,
            stamped_mode: None,
            stamped_tier: None,
            stamped_middleware: None,
            stamped_labels: None,
        };
        let posture = resolve_posture_under(request, &profiles, None, &selection);
        let mut cell = posture
            .launch
            .clone()
            .into_cell(claude.clone(), Some("worker".into()));
        restore_resume_cell(
            &mut cell,
            request,
            &profiles,
            None,
            &ResumeOverrides {
                permission_mode: None,
                preset: crate::agents::LaunchPreset {
                    effort: flag.map(str::to_owned),
                    ..Default::default()
                },
                selection: selection.clone(),
                team: None,
            },
            &selection,
            Some(&posture),
            true,
        )
        .unwrap();
        assert_eq!(
            cell.launch.effort.as_deref(),
            expected,
            "{entry} --effort {flag:?}"
        );
    }
}

#[test]
fn restore_resume_cell_lowers_effort_when_a_flag_leaves_the_definitions_model() {
    let claude = AgentKind::new_unchecked("claude");
    let mut profiles: ProfilesConfig = serde_json::from_value(serde_json::json!({
        "worker": {"agent": "claude", "model": "opus", "effort": "xhigh"}
    }))
    .unwrap();
    profiles.0.get_mut("worker").unwrap().kind_defaults = true;
    let home = std::path::Path::new("/rimz-home");
    let machine = crate::config::MachineConfig::parse_text(
        &home.join("config.toml"),
        "[tiers]\njunior = [\"nova\"]\n[models.claude]\nopus = { max-effort = \"high\" }\nnova = { id = \"claude-nova-6\", max-effort = \"low\" }\n",
        home,
    )
    .unwrap();
    let base_selection = crate::config::Selection::new(&machine.tiers);
    let on_nova = crate::agents::LaunchRecord {
        model: Some("nova".into()),
        effort: Some("low".into()),
        ..Default::default()
    };
    let junior = Some(crate::config::tiers::ModelTier::Junior);
    for (record, model, tier, effort, expected, lowered) in [
        (None, Some("nova"), None, None, ("nova", "low"), true),
        (None, None, junior, None, ("nova", "low"), true),
        (
            None,
            Some("nova"),
            None,
            Some("xhigh"),
            ("nova", "xhigh"),
            false,
        ),
        (
            Some(&on_nova),
            Some("nova"),
            None,
            None,
            ("nova", "low"),
            true,
        ),
        (Some(&on_nova), None, junior, None, ("nova", "low"), true),
        (
            Some(&on_nova),
            Some("opus"),
            None,
            None,
            ("opus", "xhigh"),
            false,
        ),
    ] {
        let label = format!(
            "on nova {}: {model:?} {tier:?} {effort:?}",
            record.is_some()
        );
        let request = PostureRequest {
            record,
            profile: Some("worker"),
            kind: &claude,
            stamped_mode: None,
            stamped_tier: None,
            stamped_middleware: None,
            stamped_labels: None,
        };
        let posture = resolve_posture_under(request, &profiles, None, &base_selection);
        let mut cell = posture
            .launch
            .clone()
            .into_cell(claude.clone(), Some("worker".into()));
        let selection = base_selection.clone().model(model).tier(tier);
        let warnings = restore_resume_cell(
            &mut cell,
            request,
            &profiles,
            None,
            &ResumeOverrides {
                permission_mode: None,
                preset: crate::agents::LaunchPreset {
                    model: model.map(str::to_owned),
                    effort: effort.map(str::to_owned),
                    ..Default::default()
                },
                selection: selection.clone(),
                team: None,
            },
            &selection,
            Some(&posture),
            true,
        )
        .unwrap();
        assert_eq!(
            (cell.launch.model.as_deref(), cell.launch.effort.as_deref()),
            (Some(expected.0), Some(expected.1)),
            "{label}"
        );
        assert_eq!(
            warnings.iter().any(|warning| matches!(
                warning,
                crate::harness::plan::LaunchFinalizeWarning::SkippedField {
                    field: crate::agents::definition::SkippedPresetField::EffortLowered { .. },
                    ..
                }
            )),
            lowered,
            "{label}: warnings={warnings:?}"
        );
    }
}

#[test]
fn middleware_stamp_replays_unchanged_across_plain_degraded_and_overridden_resumes() {
    let claude = AgentKind::new_unchecked("claude");
    let profiles: ProfilesConfig = serde_json::from_value(serde_json::json!({
        "worker": {"agent": "claude", "model": "sonnet"}
    }))
    .unwrap();
    let stamp = crate::agents::MiddlewareStamp::new(
        vec![crate::agents::MiddlewareFieldChange {
            field: "model".into(),
            before: None,
            after: Some(crate::agents::MiddlewareValue::String("sonnet".into())),
        }],
        vec!["pinned".into()],
    );
    let record = crate::agents::LaunchRecord {
        model: Some("sonnet".into()),
        ..Default::default()
    };
    let labels: std::collections::BTreeSet<String> = ["acct:work", "heavy"]
        .into_iter()
        .map(str::to_owned)
        .collect();
    let plain = resolve_posture(
        PostureRequest {
            record: Some(&record),
            profile: Some("worker"),
            kind: &claude,
            stamped_mode: None,
            stamped_tier: None,
            stamped_middleware: Some(&stamp),
            stamped_labels: Some(&labels),
        },
        &profiles,
        None,
    );
    assert!(plain.degraded.is_none());
    let replayed = plain
        .launch
        .middleware
        .as_deref()
        .expect("plain replay preserves middleware stamp");
    assert_eq!(replayed, &stamp);
    assert!(!replayed.records_assist());
    assert_eq!(plain.launch.labels, labels);

    let bare_unrecorded = resolve_posture(
        PostureRequest {
            record: None,
            profile: None,
            kind: &claude,
            stamped_mode: None,
            stamped_tier: None,
            stamped_middleware: Some(&stamp),
            stamped_labels: Some(&labels),
        },
        &profiles,
        None,
    );
    assert!(bare_unrecorded.degraded.is_none());
    assert_eq!(bare_unrecorded.launch.middleware.as_deref(), Some(&stamp));
    assert_eq!(bare_unrecorded.launch.labels, labels);

    let degraded = resolve_posture(
        PostureRequest {
            record: Some(&record),
            profile: Some("missing"),
            kind: &claude,
            stamped_mode: None,
            stamped_tier: None,
            stamped_middleware: Some(&stamp),
            stamped_labels: Some(&labels),
        },
        &profiles,
        None,
    );
    assert!(degraded.degraded.is_some());
    let degraded_stamp = degraded
        .launch
        .middleware
        .as_deref()
        .expect("bare degrade preserves middleware stamp");
    assert_eq!(degraded_stamp, &stamp);
    assert!(!degraded_stamp.records_assist());
    assert_eq!(degraded.launch.labels, labels);

    let mut cell = plain
        .launch
        .clone()
        .into_cell(claude.clone(), Some("worker".into()));
    restore_resume_cell(
        &mut cell,
        PostureRequest {
            record: Some(&record),
            profile: Some("worker"),
            kind: &claude,
            stamped_mode: None,
            stamped_tier: None,
            stamped_middleware: Some(&stamp),
            stamped_labels: Some(&labels),
        },
        &profiles,
        None,
        &ResumeOverrides {
            permission_mode: Some(crate::agents::PermissionMode::Auto),
            preset: crate::agents::LaunchPreset::default(),
            selection: crate::config::Selection::default(),
            team: None,
        },
        &crate::config::Selection::default(),
        Some(&plain),
        true,
    )
    .expect("override on resume");
    let overridden_stamp = cell
        .launch
        .middleware
        .as_deref()
        .expect("override replay preserves middleware stamp");
    assert_eq!(overridden_stamp, &stamp);
    assert!(!overridden_stamp.records_assist());
    assert_eq!(cell.launch.labels, labels);
}
