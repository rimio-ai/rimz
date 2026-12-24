use super::*;

use crate::agents::PermissionMode;
use crate::agents::TurnErrorClass;
use crate::agents::capabilities::{LaunchArgsRequest, LaunchCapability, LaunchSettingsRequest};
use crate::agents::testkit::EMPTY_ENV;
use crate::agents::{HookIngressDecision, HookIngressIgnoreReason, HookIngressOwner};
use serde_json::json;
use std::path::Path;

mod context;
mod install;
mod install_mod;
mod install_statusline;
mod lifecycle;
mod local_context;
mod subagents;

fn claude_settings<'a>(
    root: &Path,
    args: &mut Vec<String>,
    artifact: &mut Option<crate::agents::skills::LaunchSettingsArtifact>,
    set: impl FnOnce(&mut LaunchSettingsRequest<'a>),
) -> std::result::Result<(), crate::agents::skills::LaunchSettingsErr> {
    let mut request = LaunchSettingsRequest::empty(&EMPTY_ENV);
    set(&mut request);
    ClaudeAdapter.configure_launch_settings(&request, (root, root), args, artifact)
}

fn claude_args<'a>(args: &mut Vec<String>, set: impl FnOnce(&mut LaunchArgsRequest<'a>)) {
    let mut request = LaunchArgsRequest::empty(Path::new("."), &EMPTY_ENV);
    set(&mut request);
    ClaudeAdapter.configure_launch_args(&request, args);
}

#[test]
fn provider_native_sandbox_capability_is_declared() {
    for (kind, expected) in [
        ("claude", true),
        ("codex", true),
        ("antigravity", true),
        ("muse", false),
    ] {
        assert_eq!(
            crate::agents::find_definition(kind)
                .unwrap()
                .has_native_sandbox(),
            expected,
            "{kind}"
        );
    }
}

#[test]
fn system_prompt_snapshot_requires_a_known_supported_version() {
    use crate::agents::version::CliVersion;
    for version in [None, Some(CliVersion::new(2, 1, 256))] {
        assert!(system_prompt_snapshot_args(version).is_empty());
    }
    for version in [
        CliVersion::new(2, 1, 257),
        CliVersion::new(2, 1, 296),
        CliVersion::new(3, 0, 0),
    ] {
        assert_eq!(
            system_prompt_snapshot_args(Some(version)),
            ["--system-prompt-snapshot", "off"]
        );
    }
}

#[test]
fn fast_mode_merges_into_the_one_settings_flag() {
    let root = tempfile::tempdir().unwrap();
    let launch = ClaudeAdapter.spec().launch;
    let fast = || vec!["--settings".to_owned(), r#"{"fastMode":true}"#.to_owned()];

    for (kind, raw) in [
        (
            "codex",
            &["-c", "service_tier=fast", "-c", "features.fast_mode=true"][..],
        ),
        ("amp", &["--fast"][..]),
        ("pi", &["--settings", r#"{"fastMode":true}"#][..]),
    ] {
        let mut args: Vec<String> = raw.iter().map(|arg| (*arg).to_owned()).collect();
        let before = args.clone();
        let def = crate::agents::find_definition(kind).unwrap();
        assert_eq!(
            def.spec().launch.take_fast_settings(&mut args),
            None,
            "{kind}"
        );
        assert_eq!(args, before, "{kind}");
    }

    let mut unset = vec!["--settings".to_owned(), r#"{"theme":"dark"}"#.to_owned()];
    assert_eq!(launch.take_fast_settings(&mut unset), None);
    assert_eq!(unset, vec!["--settings", r#"{"theme":"dark"}"#]);

    let mut off = [
        vec!["--settings".to_owned(), r#"{"theme":"dark"}"#.to_owned()],
        vec!["--settings".to_owned(), r#"{"fastMode":false}"#.to_owned()],
    ]
    .concat();
    assert_eq!(launch.take_fast_settings(&mut off), Some(false));
    let mut artifact = None;
    claude_settings(root.path(), &mut off, &mut artifact, |r| {
        r.fast = Some(false)
    })
    .unwrap();
    assert_eq!(off.iter().filter(|arg| *arg == "--settings").count(), 1);
    let settings: serde_json::Value = serde_json::from_str(off.last().unwrap()).unwrap();
    assert_eq!(settings, json!({"theme": "dark", "fastMode": false}));

    let mut alone = [vec!["--model".to_owned(), "opus".to_owned()], fast()].concat();
    assert_eq!(launch.take_fast_settings(&mut alone), Some(true));
    assert_eq!(alone, vec!["--model", "opus"]);
    let mut artifact = None;
    claude_settings(root.path(), &mut alone, &mut artifact, |r| {
        r.fast = Some(true)
    })
    .unwrap();
    assert_eq!(
        alone,
        vec!["--model", "opus", "--settings", r#"{"fastMode":true}"#]
    );
    assert!(artifact.is_none());

    let mut inline = [
        vec!["--settings".to_owned(), r#"{"theme":"dark"}"#.to_owned()],
        fast(),
    ]
    .concat();
    assert_eq!(launch.take_fast_settings(&mut inline), Some(true));
    let mut artifact = None;
    let merge_skills = ["merge".parse().unwrap()];
    claude_settings(root.path(), &mut inline, &mut artifact, |r| {
        r.allowed_skills = &merge_skills;
        r.fast = Some(true);
    })
    .unwrap();
    assert_eq!(inline.iter().filter(|arg| *arg == "--settings").count(), 1);
    let settings: serde_json::Value = serde_json::from_str(inline.last().unwrap()).unwrap();
    assert_eq!(settings["theme"], "dark");
    assert_eq!(settings["fastMode"], true);
    assert_eq!(settings["permissions"]["allow"], json!(["Skill(merge)"]));

    std::fs::write(root.path().join("profile.json"), r#"{"theme":"light"}"#).unwrap();
    let mut file = [
        fast(),
        vec!["--settings".to_owned(), "profile.json".to_owned()],
    ]
    .concat();
    assert_eq!(launch.take_fast_settings(&mut file), Some(true));
    let mut artifact = None;
    claude_settings(root.path(), &mut file, &mut artifact, |r| {
        r.fast = Some(true)
    })
    .unwrap();
    assert_eq!(file.iter().filter(|arg| *arg == "--settings").count(), 1);
    let (path, settings, _) = artifact.unwrap();
    assert_eq!(file.last().unwrap(), &path.display().to_string());
    assert_eq!(settings, json!({"theme": "light", "fastMode": true}));
}

#[test]
fn deadline_context_reply_matches_native_post_tool_contract() {
    let (post, other) = crate::agents::testkit::deadline_context_replies("claude", "PostToolUse");
    insta::assert_json_snapshot!(post, @r#"
    {
      "hookSpecificOutput": {
        "additionalContext": "deadline context",
        "hookEventName": "PostToolUse"
      }
    }
    "#);
    insta::assert_json_snapshot!(other, @"null");
}

#[test]
fn prompt_context_reply_matches_native_prompt_submit_contract() {
    insta::assert_snapshot!(
        crate::agents::testkit::prompt_context_stdout("claude", "UserPromptSubmit"),
        @r#"{"hookSpecificOutput":{"additionalContext":"prompt context","hookEventName":"UserPromptSubmit"}}"#
    );
}

#[test]
fn routine_rimz_settings_union_and_idempotence() {
    let root = tempfile::tempdir().unwrap();
    let provider = root.path().join("provider");
    let chain = crate::agents::skills::SkillChain::from_home(root.path());
    let library = chain.roots()[0].clone();
    for (base, name) in [
        (&provider, "rimz-a"),
        (&provider, "rimz-b"),
        (&provider, "other"),
        (&library, "rimz-d"),
        (&provider, "rimz-*"),
    ] {
        std::fs::create_dir_all(base.join(name)).unwrap();
        std::fs::write(
            base.join(name).join("SKILL.md"),
            "---\nname: different\n---\n",
        )
        .unwrap();
    }
    std::fs::create_dir(provider.join("rimz-c")).unwrap();
    let dirs = [root.path().join("tmp"), root.path().join("shared")];
    let run = |args: &mut _, artifact: &mut _| {
        claude_settings(root.path(), args, artifact, |r| {
            r.routine_rimz_dirs = Some(&dirs);
            r.skill_home = Some(&provider);
            r.skill_chain = Some(&chain);
        })
    };
    for profile in [
        None,
        Some(
            json!({"permissions":{"allow":["Bash(custom *)"],"additionalDirectories":["/custom"]},"autoMode":{"environment":["custom","custom"],"allow":["unchanged"]}}),
        ),
    ] {
        let mut args = profile
            .as_ref()
            .map(|value| vec!["--settings".into(), value.to_string()])
            .unwrap_or_default();
        let mut artifact = None;
        run(&mut args, &mut artifact).unwrap();
        assert_eq!(args.len(), 2);
        assert!(artifact.is_none());
        let value: serde_json::Value = serde_json::from_str(&args[1]).unwrap();
        let prefixes = [
            "message",
            "agents",
            "subagents",
            "teams",
            "asks",
            "answer",
            "submit",
            "shell",
            "watch",
            "pane list",
            "pane capture",
            "loop show",
            "loop logs",
            "workflow run",
            "workflow list",
            "workflow catalog",
            "workflow show",
            "workflow wait",
            "workflow cancel",
            "workflow resume",
            "workflow validate",
            "workflow types",
            "workflow try",
            "packs list",
            "packs show",
            "packs diff",
            "lsp def",
            "lsp refs",
            "lsp hover",
            "lsp impl",
            "lsp callers",
            "lsp callees",
            "lsp symbols",
            "lsp find",
            "lsp show",
            "lsp check",
            "lsp list",
            "lsp status",
            "notes add",
            "notes list",
        ];
        let mut expected: Vec<_> = prefixes
            .iter()
            .map(|prefix| json!(format!("Bash(rimz {prefix} *)")))
            .collect();
        if profile.is_some() {
            expected.insert(0, json!("Bash(custom *)"));
        }
        expected.extend([
            json!("Skill(rimz-a)"),
            json!("Skill(rimz-b)"),
            json!("Skill(rimz-d)"),
        ]);
        assert_eq!(value["permissions"]["allow"], json!(expected));
        assert!(
            value["sandbox"]["excludedCommands"]
                .as_array()
                .unwrap()
                .contains(&json!("rimz shell *"))
        );
        let env = value["autoMode"]["environment"].as_array().unwrap();
        assert_eq!(env.iter().filter(|entry| **entry == "$defaults").count(), 1);
        let text = env.last().unwrap().as_str().unwrap();
        assert!(text.contains("rimz shell, rimz watch,"), "{text}");
        assert!(!text.contains("rimz wait"), "{text}");
        for name in [
            format!("$TMPDIR ({})", dirs[0].display()),
            format!("$RIMZ_SHARED ({})", dirs[1].display()),
        ] {
            assert!(text.contains(&name), "{text}");
        }
        let mut expected_dirs = vec![json!(dirs[0]), json!(dirs[1])];
        if profile.is_some() {
            expected_dirs.insert(0, json!("/custom"));
            assert_eq!(value["autoMode"]["allow"], json!(["unchanged"]));
            assert_eq!(env.iter().filter(|entry| **entry == "custom").count(), 1);
        } else {
            assert!(value["autoMode"].get("allow").is_none());
        }
        assert_eq!(
            value["permissions"]["additionalDirectories"],
            json!(expected_dirs)
        );
        let before = args.clone();
        run(&mut args, &mut artifact).unwrap();
        assert_eq!(args, before);
    }
}

#[test]
fn routine_rimz_file_and_pending_skills_artifact() {
    let root = tempfile::tempdir().unwrap();
    let provider = root.path().join("provider");
    let chain = crate::agents::skills::SkillChain::from_home(root.path());
    std::fs::write(
        root.path().join("profile.json"),
        "{ // jsonc\n\"env\":{\"TOKEN\":\"private-secret\"},}",
    )
    .unwrap();
    let dirs = [root.path().join("tmp"), root.path().join("shared")];
    let run = |args: &mut _, artifact: &mut _| {
        claude_settings(root.path(), args, artifact, |r| {
            r.routine_rimz_dirs = Some(&dirs);
            r.skill_home = Some(&provider);
            r.skill_chain = Some(&chain);
        })
    };
    for skills in [false, true] {
        let mut args = vec![
            "--settings={}".into(),
            "--settings".into(),
            "profile.json".into(),
        ];
        let mut artifact = if skills {
            render_host_skills(&[], root.path(), root.path(), &mut args).unwrap()
        } else {
            None
        };
        run(&mut args, &mut artifact).unwrap();
        let (path, value, _) = artifact.as_ref().unwrap();
        assert_eq!(args, ["--settings", path.to_str().unwrap()]);
        assert!(!path.exists());
        assert!(!args.join(" ").contains("private-secret"));
        assert_eq!(value["env"]["TOKEN"], "private-secret");
        assert_eq!(value["skillOverrides"].is_object(), skills);
        assert!(value["permissions"]["allow"].is_array());
        let before = (args.clone(), artifact.clone());
        run(&mut args, &mut artifact).unwrap();
        assert_eq!((&args, &artifact), (&before.0, &before.1));
        let (path, value, _) = artifact.as_ref().unwrap();
        std::fs::write(path, value.to_string()).unwrap();
        artifact = None;
        run(&mut args, &mut artifact).unwrap();
        assert_eq!(args, before.0);
        assert_eq!(
            artifact.map(|(path, value, _)| (path, value)),
            before.1.map(|(path, value, _)| (path, value))
        );
    }
}

#[test]
fn routine_rimz_invalid_settings_refuse_with_fix() {
    let root = tempfile::tempdir().unwrap();
    let dirs = [root.path().join("scratch"), root.path().join("shared")];
    let skills = ["commit".parse().unwrap()];
    let tools = ["Read".parse().unwrap()];
    for (contents, key) in [("{broken", "JSON"), ("[]", "object")] {
        std::fs::write(root.path().join("profile.json"), contents).unwrap();
        let mut args = vec!["--settings".into(), "profile.json".into()];
        let error = claude_settings(root.path(), &mut args, &mut None, |r| {
            r.allowed_skills = &skills;
            r.allowed_tools = &tools;
            r.routine_rimz_dirs = Some(&dirs);
        })
        .unwrap_err()
        .to_string();
        assert!(error.contains("profile.json"), "{error}");
        assert!(error.contains(key), "{error}");
        assert!(!error.contains("correct that key"), "{error}");
    }
    for (contents, key) in [
        (r#"{"permissions":{"allow":null}}"#, "permissions.allow"),
        (
            r#"{"permissions":{"additionalDirectories":{}}}"#,
            "permissions.additionalDirectories",
        ),
        (
            r#"{"autoMode":{"environment":false}}"#,
            "autoMode.environment",
        ),
        (r#"{"permissions":false}"#, "permissions"),
        (r#"{"autoMode":[]}"#, "autoMode"),
    ] {
        std::fs::write(root.path().join("profile.json"), contents).unwrap();
        let mut args = vec!["--settings".into(), "profile.json".into()];
        let error = claude_settings(root.path(), &mut args, &mut None, |r| {
            r.routine_rimz_dirs = Some(&dirs);
        })
        .unwrap_err()
        .to_string();
        assert!(error.contains("profile.json"), "{error}");
        assert!(error.contains(key), "{error}");
        assert!(
            error.ends_with("correct that key, or set allow-routine-rimz = false"),
            "{error}"
        );
    }
}

#[test]
fn listed_skills_union_private_artifact_and_empty_rules() {
    let root = tempfile::tempdir().unwrap();
    let listed = ["commit", "rimz-lsp", "bad*"].map(|name| name.parse().unwrap());
    let profile = json!({"env":{"TOKEN":"private-secret"}, "permissions":{"allow":["Bash(custom *)", "Skill(rimz-lsp)"]}});
    std::fs::write(root.path().join("profile.json"), profile.to_string()).unwrap();
    for file in [false, true] {
        let mut args = vec![
            "--settings".into(),
            if file {
                "profile.json".into()
            } else {
                profile.to_string()
            },
        ];
        let mut artifact = None;
        claude_settings(root.path(), &mut args, &mut artifact, |r| {
            r.allowed_skills = &listed;
        })
        .unwrap();
        let value = if file {
            let (path, value, _) = artifact.as_ref().unwrap();
            assert_eq!(args, ["--settings", path.to_str().unwrap()]);
            assert!(
                path.file_name()
                    .unwrap()
                    .to_str()
                    .unwrap()
                    .starts_with("settings.")
            );
            assert!(!args.join(" ").contains("private-secret"));
            value.clone()
        } else {
            serde_json::from_str(&args[1]).unwrap()
        };
        assert_eq!(
            value["permissions"]["allow"],
            json!(["Bash(custom *)", "Skill(rimz-lsp)", "Skill(commit)"])
        );
        assert_eq!(value["env"], profile["env"]);
        let before = (args.clone(), artifact.clone());
        claude_settings(root.path(), &mut args, &mut artifact, |r| {
            r.allowed_skills = &listed;
        })
        .unwrap();
        assert_eq!((args, artifact), before);
    }
    for listed in [vec![], vec!["bad*".parse().unwrap()]] {
        let mut args = vec!["--model".into(), "sonnet".into()];
        let before = args.clone();
        claude_settings(root.path(), &mut args, &mut None, |r| {
            r.allowed_skills = &listed;
        })
        .unwrap();
        assert_eq!(args, before);
    }
}

#[test]
fn allowed_tools_union_profile_skill_and_routine_rules_in_private_artifacts() {
    let root = tempfile::tempdir().unwrap();
    let profile = json!({"env":{"TOKEN":"private-secret"}, "permissions":{"allow":["Read", "Skill(commit)", "Bash(rimz agents *)"]}});
    std::fs::write(root.path().join("profile.json"), profile.to_string()).unwrap();
    let commit = ["commit".parse().unwrap()];
    let rules =
        ["Bash(git *)", "Skill(commit)", "Bash(rimz agents *)"].map(|rule| rule.parse().unwrap());
    let dirs = [root.path().join("scratch"), root.path().join("shared")];
    for file in [false, true] {
        let mut args = vec![
            "--settings".into(),
            if file {
                "profile.json".into()
            } else {
                profile.to_string()
            },
        ];
        let mut artifact = None;
        claude_settings(root.path(), &mut args, &mut artifact, |r| {
            r.allowed_skills = &commit;
            r.allowed_tools = &rules;
        })
        .unwrap();
        let value = if file {
            let (path, value, _) = artifact.as_ref().unwrap();
            assert_eq!(args, ["--settings", path.to_str().unwrap()]);
            assert!(!args.join(" ").contains("private-secret"));
            value.clone()
        } else {
            serde_json::from_str(&args[1]).unwrap()
        };
        assert_eq!(
            value["permissions"]["allow"],
            json!([
                "Read",
                "Skill(commit)",
                "Bash(rimz agents *)",
                "Bash(git *)"
            ])
        );
        assert_eq!(value["env"], profile["env"]);
        let before = (args.clone(), artifact.clone());
        claude_settings(root.path(), &mut args, &mut artifact, |r| {
            r.allowed_tools = &rules;
        })
        .unwrap();
        assert_eq!((args.clone(), artifact.clone()), before);
        claude_settings(root.path(), &mut args, &mut artifact, |r| {
            r.routine_rimz_dirs = Some(&dirs);
        })
        .unwrap();
        let merged = artifact
            .as_ref()
            .map(|(_, value, _)| value.clone())
            .unwrap_or_else(|| serde_json::from_str(&args[1]).unwrap());
        let allow = merged["permissions"]["allow"].as_array().unwrap();
        for rule in [
            "Read",
            "Skill(commit)",
            "Bash(rimz agents *)",
            "Bash(git *)",
        ] {
            assert_eq!(
                allow.iter().filter(|value| **value == json!(rule)).count(),
                1
            );
        }
    }
}

#[test]
fn allowed_tools_invalid_settings_refuse_with_own_fix_and_empty_is_inert() {
    let root = tempfile::tempdir().unwrap();
    let read = ["Read".parse().unwrap()];
    for profile in [
        r#"{"permissions":false}"#,
        r#"{"permissions":{"allow":false}}"#,
    ] {
        std::fs::write(root.path().join("profile.json"), profile).unwrap();
        let mut args = vec!["--settings".into(), "profile.json".into()];
        let before = args.clone();
        claude_settings(root.path(), &mut args, &mut None, |_| {}).unwrap();
        assert_eq!(args, before);
        let error = claude_settings(root.path(), &mut args, &mut None, |r| {
            r.allowed_tools = &read;
        })
        .unwrap_err()
        .to_string();
        assert!(
            error.contains("profile.json") && error.contains("permissions"),
            "{error}"
        );
        assert!(
            error.ends_with("correct that key, or remove the definition's allowed-tools list"),
            "{error}"
        );
    }
}

#[test]
fn listed_skills_invalid_settings_refuse_with_own_fix() {
    let root = tempfile::tempdir().unwrap();
    let commit = ["commit".parse().unwrap()];
    std::fs::write(root.path().join("profile.json"), r#"{"permissions":false}"#).unwrap();
    for host in [false, true] {
        let mut args = vec!["--settings".into(), "profile.json".into()];
        let mut artifact = if host {
            render_host_skills(&[], root.path(), root.path(), &mut args).unwrap()
        } else {
            None
        };
        let error = claude_settings(root.path(), &mut args, &mut artifact, |r| {
            r.allowed_skills = &commit;
        })
        .unwrap_err()
        .to_string();
        assert!(error.contains("profile.json"), "{error}");
        assert!(error.contains("permissions"), "{error}");
        assert!(
            error.ends_with("correct that key, or remove the profile's skills list"),
            "{error}"
        );
        assert!(!error.contains("allow-routine-rimz"), "{error}");
    }
}

#[test]
fn routine_skills_unreadable_root_refuses_with_fix() {
    let root = tempfile::tempdir().unwrap();
    let bad = root.path().join("not-directory");
    std::fs::write(&bad, "file").unwrap();
    let dirs = [root.path().join("scratch"), root.path().join("shared")];
    let error = claude_settings(root.path(), &mut vec![], &mut None, |r| {
        r.routine_rimz_dirs = Some(&dirs);
        r.skill_home = Some(&bad);
    })
    .unwrap_err()
    .to_string();
    assert!(error.contains(bad.to_str().unwrap()), "{error}");
    assert!(
        error.ends_with("or set allow-routine-rimz = false"),
        "{error}"
    );
}

#[cfg(unix)]
#[test]
fn routine_skills_ignore_unreadable_non_rimz_dirs() {
    let root = tempfile::tempdir().unwrap();
    let provider = root.path().join("provider");
    std::fs::create_dir_all(provider.join("rimz-x")).unwrap();
    std::fs::write(provider.join("rimz-x/SKILL.md"), "---\n---\n").unwrap();
    let other = provider.join("other");
    std::fs::create_dir_all(&other).unwrap();
    std::os::unix::fs::symlink("SKILL.md", other.join("SKILL.md")).unwrap();
    assert!(other.join("SKILL.md").metadata().is_err());
    let mut args = Vec::new();
    let dirs = [root.path().join("scratch"), root.path().join("shared")];
    claude_settings(root.path(), &mut args, &mut None, |r| {
        r.routine_rimz_dirs = Some(&dirs);
        r.skill_home = Some(&provider);
    })
    .unwrap();
    let value: serde_json::Value = serde_json::from_str(&args[1]).unwrap();
    let allow = value["permissions"]["allow"].as_array().unwrap();
    assert!(allow.contains(&json!("Skill(rimz-x)")));
    assert!(!allow.contains(&json!("Skill(other)")));
}

#[test]
fn host_skills_merge_settings_once_and_use_directory_names() {
    use crate::agents::skills::{HostSkills, SkillDir};
    let root = tempfile::tempdir().unwrap();
    let settings = root.path().join("settings.json");
    std::fs::write(
        &settings,
        r#"{ // retain other settings
      "env":{"ANTHROPIC_API_KEY":"sk-secret-123"}, "theme":"dark", "skillOverrides":{"listed":"enabled","unlisted":"enabled"},
    }"#,
    )
    .unwrap();
    let HostSkills::Switch { key, render, .. } = CLAUDE_DESCRIPTOR.host_skills else {
        panic!("missing switch")
    };
    let skill = SkillDir {
        name: "unlisted".into(),
        path: root.path().to_owned(),
        source: root.path().to_owned(),
    };
    std::fs::write(root.path().join("SKILL.md"), "---\nname: different\n---\n").unwrap();
    let key = key(&skill).unwrap();
    assert_eq!(key.as_str(), "unlisted");
    let mut args = vec![
        "--settings={\"ignored\":true}".to_owned(),
        "--settings".to_owned(),
        "settings.json".into(),
    ];
    let artifact = render(&[key], root.path(), root.path(), &mut args)
        .unwrap()
        .unwrap();
    let (artifact_path, merged, _) = &artifact;
    assert!(!args.join(" ").contains("sk-secret-123"));
    assert_eq!(args, ["--settings", artifact_path.to_str().unwrap()]);
    assert!(!artifact_path.exists());
    assert_eq!(
        merged,
        &json!({
            "env": {"ANTHROPIC_API_KEY": "sk-secret-123"},
            "theme": "dark",
            "skillOverrides": {"listed": "enabled", "unlisted": "user-invocable-only"}
        })
    );
    let mut inline = vec!["--settings".into(), merged.to_string()];
    let inline_artifact = render(&[], root.path(), root.path(), &mut inline).unwrap();
    assert_eq!(
        inline_artifact.map(|(path, value, _)| (path, value)),
        Some((artifact.0, artifact.1))
    );
    assert_eq!(inline, args);
    let mut bare = Vec::new();
    assert!(
        render(&[], root.path(), root.path(), &mut bare)
            .unwrap()
            .is_none()
    );
    assert_eq!(bare, ["--settings", r#"{"skillOverrides":{}}"#]);
    let odd = root.path().join("odd name");
    std::fs::create_dir(&odd).unwrap();
    std::fs::write(odd.join("SKILL.md"), "skill").unwrap();
    let (plan, _) = crate::agents::skills::HostSkills::apply(
        crate::agents::find_definition("claude").unwrap(),
        (Some(&[]), &[], None),
        Some(root.path()),
        None,
        None,
        (root.path(), root.path()),
        &mut Vec::new(),
    )
    .unwrap();
    let Some(crate::agents::skills::HostSkillPlan::Applied { unlisted, .. }) = plan else {
        panic!("missing host skill plan")
    };
    assert_eq!(
        unlisted.iter().map(|key| key.as_str()).collect::<Vec<_>>(),
        ["odd name"]
    );
    let mut invalid = vec![
        "--settings".into(),
        root.path().join("missing.json").display().to_string(),
    ];
    assert!(
        render(&[], root.path(), root.path(), &mut invalid)
            .unwrap_err()
            .to_string()
            .contains("missing.json")
    );
}

#[test]
fn hook_ingress_ignores_remote_control_and_preserves_ordinary_owner() {
    assert_eq!(
        hook_ingress_decision(Some(42), true),
        HookIngressDecision::Ignore(HookIngressIgnoreReason::ClaudeRemoteControl)
    );
    assert_eq!(
        hook_ingress_decision(Some(42), false),
        HookIngressDecision::Accept(HookIngressOwner::agent(Some(42)))
    );
}

#[test]
fn named_login_scopes_spending_and_session_transcripts() {
    let tmp = tempfile::tempdir().unwrap();
    let home = tmp.path().join("home");
    let named = tmp.path().join("work");
    let native_file = home
        .join(".claude")
        .join("projects/project/shared-session.jsonl");
    let named_file = named.join("projects/project/shared-session.jsonl");
    for path in [&native_file, &named_file] {
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(path, "{}\n").unwrap();
    }
    let home_env = std::collections::BTreeMap::from([(
        "HOME".to_owned(),
        home.to_string_lossy().into_owned(),
    )]);
    let named_env = crate::agents::ProviderLogin::named(
        crate::ids::AgentKind::new_unchecked("claude"),
        "work".parse().unwrap(),
        named,
    )
    .unwrap()
    .env(&home_env);
    let files = ClaudeAdapter
        .spending_sources(&named_env)
        .into_iter()
        .flat_map(|source| source.complete_files())
        .collect::<Vec<_>>();
    assert_eq!(files, vec![named_file.clone()]);
    assert_eq!(
        ClaudeAdapter.session_transcript("shared-session", None, &named_env),
        Some(named_file),
    );
}

#[test]
fn claude_commands_and_permission_args_match_run_posture() {
    assert_eq!(
        ClaudeAdapter.spec().launch.picker,
        Some(["claude", "--resume"].as_slice())
    );
    let preset = crate::agents::LaunchPreset {
        auto_compact: Some("200000".to_owned()),
        ..Default::default()
    };
    assert!(!preset.is_empty());
    assert_eq!(
        ClaudeAdapter.spec().render_preset(&preset).unwrap(),
        vec!["--autocompact", "200000"]
    );
    assert_eq!(
        ClaudeAdapter
            .spec()
            .launch
            .preset_arg_matcher(crate::agents::PresetField::AutoCompact),
        Some(crate::agents::PresetArgMatcher::Flag(vec![
            "--autocompact".to_owned()
        ]))
    );

    let argv = ClaudeAdapter
        .resume_command("sess-123", Path::new("/code/query-engine"))
        .expect("claude resumes");
    assert_eq!(argv, vec!["claude", "--resume", "sess-123"]);

    assert_eq!(
        ClaudeAdapter.spec().launch.fork_command("sess-123"),
        Some(
            ["claude", "--resume", "sess-123", "--fork-session"]
                .map(ToOwned::to_owned)
                .to_vec()
        )
    );

    assert_eq!(
        ClaudeAdapter.launch_command(&[], None),
        Some(vec!["claude".to_owned()])
    );
    assert_eq!(
        ClaudeAdapter.launch_command(&[], Some("review this")),
        Some(vec![
            "claude".to_owned(),
            "--".to_owned(),
            "review this".to_owned()
        ])
    );
    assert_eq!(
        ClaudeAdapter.launch_command(&[], Some("")),
        Some(vec!["claude".to_owned()])
    );
    assert_eq!(
        ClaudeAdapter.launch_command(
            &["--permission-mode".to_owned(), "plan".to_owned()],
            Some("review this")
        ),
        Some(vec![
            "claude".to_owned(),
            "--permission-mode".to_owned(),
            "plan".to_owned(),
            "--".to_owned(),
            "review this".to_owned()
        ])
    );

    assert_eq!(
        ClaudeAdapter
            .spec()
            .launch
            .permission_args(PermissionMode::Auto),
        vec!["--permission-mode", "auto"]
    );
    assert_eq!(
        ClaudeAdapter
            .spec()
            .launch
            .permission_args(PermissionMode::Ask),
        vec!["--permission-mode", "default"]
    );
    assert_eq!(
        ClaudeAdapter
            .spec()
            .launch
            .permission_args(PermissionMode::Yolo),
        vec!["--dangerously-skip-permissions"]
    );
    assert_eq!(
        crate::agents::AgentDefinition::new(&ClaudeAdapter)
            .plan_compact(crate::agents::CompactRequest::Plain)
            .recipe()
            .map(|recipe| recipe.render("")),
        Some("/compact".to_owned())
    );
    assert_eq!(
        crate::agents::AgentDefinition::new(&ClaudeAdapter)
            .plan_compact(crate::agents::CompactRequest::Guided)
            .recipe()
            .map(|recipe| recipe.render("preserve the implementation plan")),
        Some("/compact preserve the implementation plan".to_owned())
    );
    assert_eq!(
        ClaudeAdapter.spec().launch.max_turns_args(3),
        Some(vec!["--max-turns".to_owned(), "3".to_owned()])
    );
}

#[test]
fn native_subagent_denial_merges_claude_disallowed_tools_once() {
    let mut args = [
        "--disallowedTools",
        "Agent(fork)",
        "Bash",
        "--tools",
        "Agent,Bash",
        "--disallowed-tools=Agent(statusline-setup)",
        "--disallowed-tools",
        "Write",
        "Bash",
        "--model",
        "opus",
    ]
    .map(ToOwned::to_owned)
    .to_vec();

    claude_args(&mut args, |r| r.disable_native_subagents = true);

    assert_eq!(
        args,
        [
            "--tools",
            "Agent,Bash",
            "--model",
            "opus",
            "--disallowedTools",
            "Bash",
            "Write",
            "Agent",
        ]
        .map(ToOwned::to_owned)
    );
}

#[test]
fn native_subagent_denial_handles_claude_equals_and_empty_forms() {
    let mut equals = vec!["--disallowedTools=Read".to_owned()];
    claude_args(&mut equals, |r| r.disable_native_subagents = true);
    assert_eq!(equals, vec!["--disallowedTools", "Read", "Agent"]);

    let mut empty = vec!["--model".to_owned(), "opus".to_owned()];
    claude_args(&mut empty, |r| r.disable_native_subagents = true);
    assert_eq!(empty, vec!["--model", "opus", "--disallowedTools", "Agent"]);
}

#[test]
fn shared_lsp_denial_composes_with_native_subagent_denial_in_either_order() {
    for child_first in [false, true] {
        let mut args = [
            "--disallowedTools=Read",
            "--disallowed-tools",
            "Write",
            "--tools",
            "Bash,LSP",
        ]
        .map(str::to_owned)
        .to_vec();
        if child_first {
            claude_args(&mut args, |r| r.disable_native_subagents = true);
        }
        claude_args(&mut args, |r| r.disable_native_lsp = true);
        if !child_first {
            assert!(!args.iter().any(|arg| arg == "Agent"));
            claude_args(&mut args, |r| r.disable_native_subagents = true);
        }
        assert_eq!(
            args.iter()
                .filter(|arg| *arg == "--disallowedTools")
                .count(),
            1
        );
        assert_eq!(args.iter().filter(|arg| *arg == "LSP").count(), 1);
        assert!(args.iter().any(|arg| arg == "Agent"));
        assert!(args.iter().any(|arg| arg == "Read"));
        assert!(args.iter().any(|arg| arg == "Write"));
    }
}

#[test]
fn configure_launch_settings_leaves_empty_requests_and_profile_files_untouched_and_orders_dirs() {
    let root = tempfile::tempdir().unwrap();
    std::fs::write(root.path().join("profile.json"), r#"{"env":{"TOKEN":"k"}}"#).unwrap();
    for init in [["--model", "opus"], ["--settings", "profile.json"]] {
        let initial: Vec<String> = init.into_iter().map(str::to_owned).collect();
        let (mut args, mut artifact) = (initial.clone(), None);
        claude_settings(root.path(), &mut args, &mut artifact, |_| {}).unwrap();
        assert_eq!((args, artifact), (initial, None));
    }

    let routine = [root.path().join("r1"), root.path().join("r2")];
    let notes_path = root.path().join("n1");
    let notes = [notes_path.as_path()];
    let added = [root.path().join("a1").display().to_string()];
    let (mut args, mut artifact) = (Vec::new(), None);
    claude_settings(root.path(), &mut args, &mut artifact, |r| {
        (r.routine_rimz_dirs, r.notes_dirs, r.added_dirs) = (Some(&routine), &notes, &added);
    })
    .unwrap();
    let settings: serde_json::Value = serde_json::from_str(&args[1]).unwrap();
    assert_eq!(
        settings["permissions"]["additionalDirectories"],
        json!([routine[0], routine[1], notes_path, added[0]])
    );
}

#[test]
fn session_transcript_matches_exact_session_identity_and_ignores_folder_substrings() {
    let tmp = tempfile::tempdir().unwrap();
    let config = tmp.path().join("claude");
    let session_id = "11111111-1111-1111-1111-111111111111";
    let folder_match = config
        .join("projects")
        .join(format!("-tmp-claude-{session_id}-scratch"))
        .join("22222222-2222-2222-2222-222222222222.jsonl");
    let stem_superstring = config
        .join("projects/-work")
        .join(format!("{session_id}-extra.jsonl"));
    let non_chat_in_dir = config
        .join("projects/-work")
        .join(session_id)
        .join("other.jsonl");
    for path in [&folder_match, &stem_superstring, &non_chat_in_dir] {
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(path, "{}\n").unwrap();
    }
    let env = std::collections::BTreeMap::from([(
        "CLAUDE_CONFIG_DIR".to_owned(),
        config.to_string_lossy().into_owned(),
    )]);
    assert_eq!(
        ClaudeAdapter.session_transcript(session_id, None, &env),
        None
    );

    let flat = config
        .join("projects/-work")
        .join(format!("{session_id}.jsonl"));
    std::fs::write(&flat, "{}\n").unwrap();
    assert_eq!(
        ClaudeAdapter.session_transcript(session_id, None, &env),
        Some(flat)
    );

    let chat = config
        .join("projects/-work")
        .join(session_id)
        .join("chat.jsonl");
    std::fs::write(&chat, "{}\n").unwrap();
    assert_eq!(
        ClaudeAdapter.session_transcript(session_id, None, &env),
        Some(chat)
    );
}

#[test]
fn deny_native_tool_inserts_before_double_dash_and_leaves_operands_intact() {
    let mut args = vec![
        "--model".to_owned(),
        "opus".to_owned(),
        "--".to_owned(),
        "hello".to_owned(),
    ];
    deny_native_tool(&mut args, "Agent");
    deny_native_tool(&mut args, "AskUserQuestion");
    assert_eq!(
        args,
        [
            "--model",
            "opus",
            "--disallowedTools",
            "Agent",
            "AskUserQuestion",
            "--",
            "hello",
        ]
    );

    let mut with_operand_flag = vec![
        "--disallowedTools".to_owned(),
        "Read".to_owned(),
        "--".to_owned(),
        "--disallowedTools".to_owned(),
        "Write".to_owned(),
        "hello".to_owned(),
    ];
    deny_native_tool(&mut with_operand_flag, "Agent");
    assert_eq!(
        with_operand_flag,
        [
            "--disallowedTools",
            "Read",
            "Agent",
            "--",
            "--disallowedTools",
            "Write",
            "hello",
        ]
    );
}
