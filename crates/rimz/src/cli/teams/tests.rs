use std::collections::BTreeMap;

use super::*;
use clap::Parser;

#[derive(Debug, Parser)]
struct TeamsHarness {
    #[command(flatten)]
    args: TeamsArgs,
}

#[derive(Debug, Parser)]
struct AgentsHarness {
    #[command(flatten)]
    args: agents_cmd::AgentsArgs,
}

fn parse_teams(argv: &[&str]) -> TeamsArgs {
    TeamsHarness::try_parse_from(argv)
        .expect("parse teams command")
        .args
}

#[test]
fn nearby_launch_words_suggest_teams_and_verbs() {
    let teams = rimz::config::TeamsConfig(BTreeMap::from([(
        "peer".into(),
        rimz::config::Team {
            layout: Some("claude,codex".into()),
            ..Default::default()
        },
    )]));
    let error = guard_launch("pee", None, &teams, &Default::default()).unwrap_err();
    assert!(error.downcast_ref::<UsageError>().is_some());
    assert_eq!(
        error.to_string(),
        "`pee` is neither a teams command nor a configured team\ndid you mean: rimz teams peer"
    );
    let error = guard_launch("lsit", None, &teams, &Default::default()).unwrap_err();
    assert_eq!(
        error.to_string(),
        "`lsit` is neither a teams command nor a configured team\ndid you mean: rimz teams list"
    );
    let error = validate_team_name("pee", &teams, &Default::default()).unwrap_err();
    assert!(error.downcast_ref::<UsageError>().is_none());
    assert_eq!(
        error.to_string(),
        "unknown team `pee`\ndid you mean: rimz teams peer"
    );
}

#[test]
fn positional_launch_guards_commands_and_unknown_teams() {
    let teams = rimz::config::TeamsConfig(BTreeMap::from([(
        "peer".to_owned(),
        rimz::config::Team::default(),
    )]));
    let error = guard_launch("status", None, &teams, &Default::default()).unwrap_err();
    assert!(error.downcast_ref::<UsageError>().is_some());
    let text = error.to_string();
    assert!(
        text.contains("neither a teams command nor a configured team"),
        "{text}"
    );
    assert!(
        text.contains("commands:") && text.contains("configured teams:"),
        "{text}"
    );
    for name in ["peer.x", "peer.x#topic"] {
        let text = guard_launch(name, None, &teams, &Default::default())
            .unwrap_err()
            .to_string();
        assert!(
            text.contains("launch it with `rimz agents peer.x`"),
            "{text}"
        );
    }
    for verb in ["stop", "inspect", "ls"] {
        let error = guard_launch("peer", Some(verb), &teams, &Default::default()).unwrap_err();
        assert!(error.downcast_ref::<UsageError>().is_some());
        let text = error.to_string();
        assert!(text.contains(&format!("rimz teams {verb} peer")), "{text}");
        assert!(
            text.contains(&format!("rimz teams launch peer {verb}")),
            "{text}"
        );
    }
    let Some(TeamsSubcmd::Launch(args)) = parse_teams(&["rimz", "launch", "peer", "stop"]).command
    else {
        panic!("launch")
    };
    assert_eq!(args.prompt.as_deref(), Some("stop"));
}

#[test]
fn unknown_launch_names_point_to_packs_only_when_no_teams_are_configured() {
    let mut actual = Vec::new();
    for teams in [
        rimz::config::TeamsConfig::default(),
        rimz::config::TeamsConfig(BTreeMap::from([(
            "forge".to_owned(),
            rimz::config::Team::default(),
        )])),
    ] {
        let error = guard_launch("install", None, &teams, &Default::default()).unwrap_err();
        assert!(error.downcast_ref::<UsageError>().is_some(), "{error}");
        actual.push(error.to_string());
    }
    let commands = super::super::usage::scene_verbs("teams").join(", ");
    let prefix = format!(
        "`install` is neither a teams command nor a configured team\ncommands: {commands}\n"
    );
    assert_eq!(
        actual,
        [
            format!("{prefix}no teams are configured (install one with `rimz packs install crew`)"),
            format!("{prefix}configured teams: forge"),
        ]
    );
}

#[test]
fn attached_short_worktree_parses_as_flag_and_double_dash_escapes_it_as_prompt() {
    for prefix in [vec!["rimz", "forge"], vec!["rimz", "launch", "forge"]] {
        let mut argv = prefix.clone();
        argv.push("-wfeat");
        let args = parse_teams(&argv);
        let (launch, prompt) = match args.command {
            Some(TeamsSubcmd::Launch(args)) => (args.launch, args.prompt),
            None => (args.launch, args.prompt),
            _ => panic!("launch"),
        };
        assert_eq!(launch.worktree.as_deref(), Some("feat"));
        assert!(prompt.is_none());

        let mut escaped = prefix;
        escaped.extend(["--", "-wfeat"]);
        let args = parse_teams(&escaped);
        let (launch, prompt) = match args.command {
            Some(TeamsSubcmd::Launch(args)) => (args.launch, args.prompt),
            None => (args.launch, args.prompt),
            _ => panic!("launch"),
        };
        assert!(launch.worktree.is_none());
        assert_eq!(prompt.as_deref(), Some("-wfeat"));
    }
}

#[test]
fn bare_launch_refuses_unescaped_hyphen_prompt_and_accepts_double_dash_escape() {
    for prompt in ["--dry-run first", "-x"] {
        for argv in [
            ["rimz", "forge", "--isolation", "host", prompt],
            ["rimz", "forge", prompt, "--isolation", "host"],
        ] {
            let err = TeamsHarness::try_parse_from(argv).expect_err("hyphen prompt needs --");
            assert_eq!(
                err.kind(),
                clap::error::ErrorKind::UnknownArgument,
                "{argv:?}"
            );
        }
    }
    for argv in [
        ["rimz", "forge", "--isolation", "host", "plain prompt"],
        ["rimz", "forge", "plain prompt", "--isolation", "host"],
    ] {
        let args = parse_teams(&argv);
        assert!(args.command.is_none());
        assert_eq!(args.name.as_deref(), Some("forge"));
        assert_eq!(args.prompt.as_deref(), Some("plain prompt"));
        assert_eq!(args.isolation, Some(rimz::config::Isolation::Host));
    }
    for prompt in ["--dry-run first", "-x", "--isolation", "-h", "--help"] {
        let args = parse_teams(&["rimz", "forge", "--isolation", "host", "--", prompt]);
        assert_eq!(args.prompt.as_deref(), Some(prompt));
        assert_eq!(args.isolation, Some(rimz::config::Isolation::Host));
    }
}

#[test]
fn launch_verb_refuses_unescaped_hyphen_prompt_and_accepts_double_dash_escape() {
    for prompt in ["--dry-run first", "-x"] {
        for argv in [
            ["rimz", "launch", "forge", "--isolation", "host", prompt],
            ["rimz", "launch", "forge", prompt, "--isolation", "host"],
        ] {
            let err = TeamsHarness::try_parse_from(argv).expect_err("hyphen prompt needs --");
            assert_eq!(
                err.kind(),
                clap::error::ErrorKind::UnknownArgument,
                "{argv:?}"
            );
        }
    }
    for argv in [
        [
            "rimz",
            "launch",
            "forge",
            "--isolation",
            "host",
            "plain prompt",
        ],
        [
            "rimz",
            "launch",
            "forge",
            "plain prompt",
            "--isolation",
            "host",
        ],
    ] {
        let Some(TeamsSubcmd::Launch(args)) = parse_teams(&argv).command else {
            panic!("launch verb");
        };
        assert_eq!(args.name, "forge");
        assert_eq!(args.prompt.as_deref(), Some("plain prompt"));
        assert_eq!(args.isolation, Some(rimz::config::Isolation::Host));
    }
    for prompt in ["--dry-run first", "-x", "--isolation", "-h", "--help"] {
        let Some(TeamsSubcmd::Launch(args)) = parse_teams(&[
            "rimz",
            "launch",
            "forge",
            "--isolation",
            "host",
            "--",
            prompt,
        ])
        .command
        else {
            panic!("launch verb");
        };
        assert_eq!(args.prompt.as_deref(), Some(prompt));
        assert_eq!(args.isolation, Some(rimz::config::Isolation::Host));
    }
}

#[test]
fn a_team_launch_takes_a_timeout_in_both_spellings() {
    let hour = Some(std::time::Duration::from_secs(3600));
    assert_eq!(
        parse_teams(&["rimz", "forge", "ship it", "--timeout", "1h"]).timeout,
        hour
    );
    let Some(TeamsSubcmd::Launch(args)) =
        parse_teams(&["rimz", "launch", "forge", "--timeout", "1h"]).command
    else {
        panic!("launch verb");
    };
    assert_eq!(args.timeout, hour);
    for argv in [
        &["rimz", "forge", "--timeout", "soon"][..],
        &["rimz", "--timeout", "1h"],
    ] {
        assert!(TeamsHarness::try_parse_from(argv).is_err(), "{argv:?}");
    }
    for argv in [
        &["rimz", "forge", "--continue", "--timeout", "1h"][..],
        &["rimz", "launch", "forge", "--continue", "--timeout", "1h"],
    ] {
        let error =
            TeamsHarness::try_parse_from(argv).expect_err("a resumed cohort has no deadline");
        assert_eq!(
            error.kind(),
            clap::error::ErrorKind::ArgumentConflict,
            "{argv:?}: {error}"
        );
    }
}

#[test]
fn record_accepts_exactly_one_text_source_and_lists_sections() {
    for args in [
        vec!["rimz", "record", "Decisions", "text"],
        vec!["rimz", "record", "Goal", "--stdin"],
        vec!["rimz", "record", "Result", "--file", "entry.md"],
    ] {
        assert!(TeamsHarness::try_parse_from(args).is_ok());
    }
    for args in [
        vec!["rimz", "record"],
        vec!["rimz", "record", "Decisions"],
        vec!["rimz", "record", "Goal", "text", "--file", "entry.md"],
        vec!["rimz", "record", "Goal", "text", "--stdin"],
        vec!["rimz", "record", "Goal", "--stdin", "--file", "entry.md"],
        vec!["rimz", "record", "Goal", "text", "--team", "forge"],
    ] {
        assert!(
            TeamsHarness::try_parse_from(args)
                .ok()
                .and_then(|parsed| match parsed.args.command {
                    Some(TeamsSubcmd::Record(args)) => args.normalize().ok(),
                    _ => None,
                })
                .is_none()
        );
    }
    for text in ["--no-tests landed", "-x"] {
        let err = TeamsHarness::try_parse_from(["rimz", "record", "Decisions", text])
            .expect_err("hyphen record text needs --");
        assert_eq!(err.kind(), clap::error::ErrorKind::UnknownArgument);
        let Some(TeamsSubcmd::Record(args)) =
            parse_teams(&["rimz", "record", "Decisions", "--", text]).command
        else {
            panic!("record verb");
        };
        assert_eq!(args.text.as_deref(), Some(text));
    }
    let Some(TeamsSubcmd::Record(args)) =
        parse_teams(&["rimz", "record", "Result", "--file", "entry.md"]).command
    else {
        panic!("record verb");
    };
    assert_eq!(args.text, None);
    assert_eq!(args.file.as_deref(), Some(std::path::Path::new("entry.md")));
    let Some(TeamsSubcmd::Record(args)) =
        parse_teams(&["rimz", "record", "Goal", "--stdin"]).command
    else {
        panic!("record verb");
    };
    assert!(args.stdin && args.text.is_none());
    let Some(TeamsSubcmd::Record(args)) =
        parse_teams(&["rimz", "record", "Goal", "--", "--stdin"]).command
    else {
        panic!("record verb");
    };
    assert_eq!(args.text.as_deref(), Some("--stdin"));
    let help = TeamsHarness::try_parse_from(["rimz", "record", "--help"])
        .unwrap_err()
        .to_string();
    assert!(help.contains("rimz teams record [TEAM#LANE] <SECTION> <TEXT|--file <PATH>|--stdin>"));
    for section in ["Goal", "Decisions", "Result"] {
        assert!(help.contains(section), "{help}");
    }
}

#[test]
fn launch_guard_accepts_only_defined_teams_and_lists_choices() {
    let teams = rimz::config::TeamsConfig(BTreeMap::from([(
        "forge".to_owned(),
        rimz::config::Team::default(),
    )]));

    validate_team_name("forge", &teams, &Default::default()).unwrap();
    let error = validate_team_name("missing", &teams, &Default::default()).unwrap_err();
    assert!(error.to_string().contains("configured teams: forge"));

    let error = validate_team_name("forge.reviewer", &teams, &Default::default()).unwrap_err();
    assert!(error.to_string().contains("rimz agents forge.reviewer"));
}

#[test]
fn profiles_parse_as_team_profile_listing() {
    let args = parse_teams(&["rimz", "profiles", "--json", "--path"]);
    assert!(matches!(
        args.command,
        Some(TeamsSubcmd::Profiles {
            json: true,
            path: true
        })
    ));
}

#[test]
fn flip_requires_progress_note_and_accepts_only_team_selection() {
    let args = parse_teams(&["rimz", "flip", "Implement", "note", "--team", "forge"]);
    let Some(TeamsSubcmd::Flip(args)) = args.command else {
        panic!("flip verb");
    };
    assert_eq!(args.stage, "Implement");
    assert_eq!(args.note, "note");
    assert_eq!(args.team.as_deref(), Some("forge"));
    assert!(TeamsHarness::try_parse_from(["rimz", "flip"]).is_err());
    for stage in ["Implement", "Done"] {
        assert!(TeamsHarness::try_parse_from(["rimz", "flip", stage]).is_err());
        assert!(TeamsHarness::try_parse_from(["rimz", "flip", stage, "note"]).is_ok());
    }
    for note in ["", " ", "\t\r\n", "\u{2003}"] {
        let error = TeamsHarness::try_parse_from(["rimz", "flip", "Plan", note]).unwrap_err();
        assert_eq!(error.kind(), clap::error::ErrorKind::ValueValidation);
        assert!(error.to_string().contains("nonblank progress note"));
    }
    let note = "  Ready.\r\nKeep the evidence.  ";
    let args = parse_teams(&["rimz", "flip", "Plan", note]);
    let Some(TeamsSubcmd::Flip(args)) = args.command else {
        panic!("flip verb");
    };
    assert_eq!(args.note, note);
    for argv in [
        ["rimz", "flip", "Plan", "--no-tests ran", "--team", "forge"],
        ["rimz", "flip", "--team", "forge", "Plan", "--no-tests ran"],
    ] {
        let err = TeamsHarness::try_parse_from(argv).expect_err("hyphen note needs --");
        assert_eq!(
            err.kind(),
            clap::error::ErrorKind::UnknownArgument,
            "{argv:?}"
        );
    }
    let Some(TeamsSubcmd::Flip(args)) = parse_teams(&[
        "rimz",
        "flip",
        "--team",
        "forge",
        "Plan",
        "--",
        "--no-tests ran",
    ])
    .command
    else {
        panic!("flip verb");
    };
    assert_eq!(args.note, "--no-tests ran");
    assert_eq!(args.team.as_deref(), Some("forge"));
    let Some(TeamsSubcmd::Flip(args)) =
        parse_teams(&["rimz", "flip", "Plan", "--", "--team"]).command
    else {
        panic!("flip verb");
    };
    assert_eq!(args.note, "--team");
    let help = TeamsHarness::try_parse_from(["rimz", "flip", "--help"]).unwrap_err();
    assert_eq!(help.kind(), clap::error::ErrorKind::DisplayHelp);
    assert!(
        help.to_string()
            .contains("Destination stage owned by the team, or Done")
    );
    let err = TeamsHarness::try_parse_from(["rimz", "flip", "Plan", "note", "--steer"])
        .expect_err("unknown flag fails at parse");
    assert_eq!(err.kind(), clap::error::ErrorKind::UnknownArgument);
    for flag in ["-m", "--note", "-w", "--worktree"] {
        assert!(
            TeamsHarness::try_parse_from(["rimz", "flip", "Plan", "note", flag, "value"]).is_err()
        );
    }
}

#[test]
fn wait_parses_references_and_join_flags() {
    let args = parse_teams(&[
        "rimz",
        "wait",
        "forge#a",
        "forge#b",
        "--any",
        "--timeout",
        "5m",
        "--json",
    ]);
    let Some(TeamsSubcmd::Wait(args)) = args.command else {
        panic!("wait verb");
    };
    assert_eq!(args.references, ["forge#a", "forge#b"]);
    assert!(args.any && args.json);
    assert_eq!(args.timeout, Some(std::time::Duration::from_secs(300)));
    let args = parse_teams(&["rimz", "wait", "forge", "-w", "feat-x"]);
    let Some(TeamsSubcmd::Wait(args)) = args.command else {
        panic!("wait verb");
    };
    assert_eq!(args.worktree.as_deref(), Some("feat-x"));
    assert!(TeamsHarness::try_parse_from(["rimz", "wait"]).is_err());
}

#[test]
fn all_team_launch_doorways_parse_the_same_cohort_payload() {
    for argv in [
        &["rimz", "forge", "--resume"][..],
        &["rimz", "launch", "forge", "--resume"],
    ] {
        let error = TeamsHarness::try_parse_from(argv).expect_err("retired --resume");
        assert_eq!(
            error.kind(),
            clap::error::ErrorKind::UnknownArgument,
            "{argv:?}"
        );
        assert!(
            error
                .to_string()
                .contains("use --continue to reopen a cohort"),
            "{argv:?}: {error}"
        );
    }
    for argv in [
        &["rimz", "forge", "--from-pr", "1"][..],
        &["rimz", "forge", "--from-pr=1"],
        &["rimz", "launch", "forge", "--from-pr", "1"],
    ] {
        let error = TeamsHarness::try_parse_from(argv).expect_err("a team launch names a tree");
        assert_eq!(
            error.kind(),
            clap::error::ErrorKind::UnknownArgument,
            "{argv:?}"
        );
        assert!(
            error
                .to_string()
                .contains("rimz worktree new --from-pr <PR>"),
            "{argv:?}: {error}"
        );
    }
    let agents = AgentsHarness::try_parse_from([
        "rimz",
        "forge",
        "ship",
        "-w",
        "feat-x",
        "--budget",
        "20",
        "--bg",
        "--existing",
    ])
    .expect("parse agents launch")
    .args;
    let bare = parse_teams(&[
        "rimz",
        "forge",
        "ship",
        "-w",
        "feat-x",
        "--budget",
        "20",
        "--bg",
        "--existing",
    ]);
    let verb = parse_teams(&[
        "rimz",
        "launch",
        "forge",
        "ship",
        "-w",
        "feat-x",
        "--budget",
        "20",
        "--bg",
        "--existing",
    ]);
    for argv in [
        &["rimz", "forge", "--fresh"][..],
        &["rimz", "forge", "--fresh=1"],
        &["rimz", "forge", "ship", "--fresh"],
        &["rimz", "forge", "--fresh", "ship"],
        &["rimz", "launch", "forge", "--fresh"],
        &["rimz", "launch", "forge", "ship", "--fresh=x"],
    ] {
        let error = TeamsHarness::try_parse_from(argv).expect_err("--fresh must not parse");
        assert_eq!(
            error.kind(),
            clap::error::ErrorKind::UnknownArgument,
            "{argv:?}: {error}"
        );
        assert!(
            error.to_string().contains("--existing"),
            "{argv:?}: {error}"
        );
    }

    assert_eq!(agents.launch.spec.as_deref(), Some("forge"));
    assert_eq!(agents.launch.prompt(), Some("ship"));
    assert_eq!(bare.name.as_deref(), Some("forge"));
    assert_eq!(bare.prompt.as_deref(), Some("ship"));
    assert_eq!(bare.launch, agents.launch.cohort);
    let Some(TeamsSubcmd::Launch(verb)) = verb.command else {
        panic!("launch verb");
    };
    assert_eq!(verb.name, "forge");
    assert_eq!(verb.prompt.as_deref(), Some("ship"));
    assert_eq!(verb.launch, bare.launch);
    for argv in [
        &["rimz", "forge", "--continue", "--isolation", "host"][..],
        &[
            "rimz",
            "launch",
            "forge",
            "--continue",
            "--isolation",
            "host",
        ],
    ] {
        let args = parse_teams(argv);
        let (launch, isolation) = match args.command {
            Some(TeamsSubcmd::Launch(args)) => (args.launch, args.isolation),
            _ => (args.launch, args.isolation),
        };
        assert!(launch.continue_cohort);
        assert_eq!(isolation, Some(rimz::config::Isolation::Host));
    }
    let resume = parse_teams(&[
        "rimz",
        "resume",
        "forge",
        "ship",
        "--isolation",
        "host",
        "--harness",
        "opencode-mini",
        "--model",
        "opus[1m]",
        "--effort",
        "high",
        "--fast",
        "--ask",
    ]);
    let Some(TeamsSubcmd::Resume(args)) = resume.command else {
        panic!("resume verb");
    };
    let args = args.into_agents_args();
    assert_eq!(args.launch.spec.as_deref(), Some("forge"));
    assert!(args.launch.cohort.continue_cohort);
    assert_eq!(args.launch.prompt(), Some("ship"));
    assert_eq!(
        args.launch
            .overrides
            .harness
            .map(rimz::agents::Runtime::name),
        Some("opencode-mini")
    );
    assert_eq!(args.launch.overrides.model.as_deref(), Some("opus[1m]"));
    assert_eq!(args.launch.overrides.effort.as_deref(), Some("high"));
    assert!(args.launch.overrides.fast && !args.launch.overrides.no_fast);
    assert!(args.launch.overrides.ask);
    let resume = parse_teams(&["rimz", "resume", "forge", "--tier", "senior", "--yolo"]);
    let Some(TeamsSubcmd::Resume(tier_args)) = resume.command else {
        panic!("resume verb")
    };
    let tier_args = tier_args.into_agents_args();
    assert_eq!(
        tier_args.launch.overrides.tier,
        Some(rimz::config::tiers::ModelTier::Senior)
    );
    assert!(tier_args.launch.overrides.yolo);
    assert!(!tier_args.launch.overrides.fast && !tier_args.launch.overrides.no_fast);
    let resume = parse_teams(&["rimz", "resume", "forge", "--no-fast"]);
    let Some(TeamsSubcmd::Resume(off_args)) = resume.command else {
        panic!("resume verb")
    };
    let off = off_args.into_agents_args().launch.overrides;
    assert!(!off.fast && off.no_fast);
    assert_eq!(
        args.launch.overrides.isolation,
        Some(rimz::config::Isolation::Host)
    );
}

#[test]
fn resume_help_names_the_newest_closed_cohort_not_the_live_one() {
    let help = |verb| {
        TeamsHarness::try_parse_from(["rimz", verb, "--help"])
            .unwrap_err()
            .to_string()
    };
    let resume = help("resume");
    assert!(resume.contains("newest closed cohort"), "{resume}");
    assert!(resume.contains("linked worktree"), "{resume}");
    assert!(!resume.contains("only live cohort"), "{resume}");
    let stop = help("stop");
    assert!(stop.contains("only live cohort"), "{stop}");
}

#[test]
fn fused_team_lane_feeds_the_canonical_worktree_argument() {
    let show = parse_teams(&["rimz", "show", "forge#feat-x"]);
    let stop = parse_teams(&["rimz", "stop", "forge#feat-x"]);
    let resume = parse_teams(&["rimz", "resume", "forge#feat-x"]);
    let bare = parse_teams(&["rimz", "forge#feat-x", "ship", "--existing"]);
    assert!(bare.launch.existing);

    let Some(TeamsSubcmd::Show { name, worktree, .. }) = show.command else {
        panic!("show verb");
    };
    assert_eq!(
        show_target(name, worktree).unwrap(),
        (Some("forge".to_owned()), Some("feat-x".to_owned()))
    );
    let Some(TeamsSubcmd::Stop(args)) = stop.command else {
        panic!("stop verb");
    };
    assert_eq!(
        team_lane(args.name, args.worktree).unwrap().1.as_deref(),
        Some("feat-x")
    );
    let Some(TeamsSubcmd::Resume(args)) = resume.command else {
        panic!("resume verb");
    };
    assert_eq!(
        team_lane(args.name, args.worktree).unwrap().1.as_deref(),
        Some("feat-x")
    );
    assert_eq!(
        team_lane(bare.name.unwrap(), bare.launch.worktree)
            .unwrap()
            .1
            .as_deref(),
        Some("feat-x")
    );
}

#[test]
fn fused_team_lane_rejects_missing_and_duplicate_lanes() {
    let missing = team_lane("forge#".to_owned(), None).unwrap_err();
    assert!(missing.to_string().contains("after `#`"));

    let duplicate = team_lane("forge#feat-x".to_owned(), Some("other".to_owned())).unwrap_err();
    assert!(duplicate.to_string().contains("given twice"));
}

#[test]
fn show_accepts_lane_only_targets() {
    for argv in [
        vec!["rimz", "show", "#feat-x"],
        vec!["rimz", "show", "-w", "feat-x"],
    ] {
        let Some(TeamsSubcmd::Show { name, worktree, .. }) = parse_teams(&argv).command else {
            panic!("show verb");
        };
        assert_eq!(
            show_target(name, worktree).unwrap(),
            (None, Some("feat-x".to_owned()))
        );
    }
    let missing = show_target(None, None).unwrap_err();
    assert!(missing.to_string().contains("'#lane'"));
    assert!(show_target(Some("#".into()), None).is_err());
    assert!(show_target(Some("#feat-x".into()), Some("other".into())).is_err());
}

#[test]
fn teams_resume_and_restart_lack_account_flag() {
    for argv in [
        &["rimz", "resume", "forge", "--account", "work"][..],
        &["rimz", "restart", "forge", "--account", "work"],
        &["rimz", "forge", "--continue", "--account", "work"],
    ] {
        let error = TeamsHarness::try_parse_from(argv)
            .expect_err("teams resume/restart must lack --account");
        assert_eq!(
            error.kind(),
            clap::error::ErrorKind::UnknownArgument,
            "{argv:?}: {error}"
        );
    }
}

#[test]
fn teams_launch_populates_agent_launch_args() {
    use rimz::config::Isolation;
    use rimz::harness::budget::BudgetSpec;

    let Some(TeamsSubcmd::Launch(args)) = parse_teams(&[
        "rimz",
        "launch",
        "peer#feat",
        "ship it",
        "--isolation",
        "sandbox",
        "--budget",
        "5",
        "--timeout",
        "15m",
    ])
    .command
    else {
        panic!("expected teams launch");
    };
    let (name, worktree) = launch_place(args.name, &args.launch).unwrap();
    let mut launch = args.launch;
    launch.worktree = worktree;
    let agent_launch = team_launch_args(name, args.prompt, launch, args.isolation, args.timeout);
    assert_eq!(agent_launch.spec.as_deref(), Some("peer"));
    assert_eq!(agent_launch.prompt(), Some("ship it"));
    assert!(agent_launch.teams_scene);
    assert!(!agent_launch.cohort.continue_cohort);
    assert!(agent_launch.resume.is_none());
    assert_eq!(agent_launch.overrides.isolation, Some(Isolation::Sandbox));
    assert_eq!(
        agent_launch.cohort.budget,
        Some("5".parse::<BudgetSpec>().unwrap())
    );
    assert_eq!(agent_launch.cohort.worktree.as_deref(), Some("feat"));
    assert_eq!(
        agent_launch.timeout,
        Some(std::time::Duration::from_secs(15 * 60))
    );
}
