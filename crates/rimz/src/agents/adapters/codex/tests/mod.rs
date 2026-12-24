use serde_json::json;

use super::transcript::with_codex_config_path;
use super::*;

use crate::agents::PermissionMode;
use crate::agents::capabilities::LaunchArgsRequest;
use crate::agents::testkit::{EMPTY_ENV, hook_output};
use crate::agents::{HookIngressDecision, HookIngressIgnoreReason, HookIngressOwner};
use std::io::Write;
use std::path::Path;

mod ask;
mod install;
mod lifecycle;
mod project_trust;
mod transcript;

fn codex_args<'a>(
    cwd: &'a Path,
    env: &'a BTreeMap<String, String>,
    args: &mut Vec<String>,
    set: impl FnOnce(&mut LaunchArgsRequest<'a>),
) {
    let mut request = LaunchArgsRequest::empty(cwd, env);
    set(&mut request);
    CodexAdapter.configure_launch_args(&request, args);
}

#[test]
fn deadline_context_reply_matches_native_post_tool_contract() {
    let (post, other) = crate::agents::testkit::deadline_context_replies("codex", "PostToolUse");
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
        crate::agents::testkit::prompt_context_stdout("codex", "UserPromptSubmit"),
        @r#"{"hookSpecificOutput":{"additionalContext":"prompt context","hookEventName":"UserPromptSubmit"}}"#
    );
}

#[test]
fn host_skills_replace_cli_config_and_use_frontmatter_names() {
    use crate::agents::skills::{HostSkills, SkillDir};
    let root = tempfile::tempdir().unwrap();
    std::fs::write(
        root.path().join("SKILL.md"),
        "---\nname: 'provider-name'\n---\n",
    )
    .unwrap();
    let HostSkills::Switch { key, render, .. } = CODEX_DESCRIPTOR.host_skills else {
        panic!("missing switch")
    };
    let key = key(&SkillDir {
        name: "directory".into(),
        path: root.path().to_owned(),
        source: root.path().to_owned(),
    })
    .unwrap();
    assert_eq!(key.as_str(), "provider-name");
    let broken = root.path().join("broken");
    std::fs::create_dir(&broken).unwrap();
    std::fs::write(broken.join("SKILL.md"), "---\nname: [unclosed\n---\n").unwrap();
    let recovered = host_skill_key(&SkillDir {
        name: "broken".into(),
        path: broken.clone(),
        source: broken,
    })
    .unwrap();
    assert_eq!(recovered.as_str(), "[unclosed");
    let nameless = root.path().join("nameless");
    std::fs::create_dir(&nameless).unwrap();
    std::fs::write(
        nameless.join("SKILL.md"),
        "---\ndescription: [unclosed\n---\n",
    )
    .unwrap();
    let fallback = host_skill_key(&SkillDir {
        name: "nameless".into(),
        path: nameless.clone(),
        source: nameless,
    })
    .unwrap();
    assert_eq!(fallback.as_str(), "nameless");
    let mut args = vec![
        "--config=skills.config=[]".into(),
        "-c".into(),
        "skills.config=[]".into(),
        "-c".into(),
        "keep=true".into(),
    ];
    render(&[key], root.path(), root.path(), &mut args).unwrap();
    insta::assert_json_snapshot!(args, @r#"
    [
      "-c",
      "keep=true",
      "-c",
      "skills.config=[{name=\"provider-name\",enabled=false}]"
    ]
    "#);
}

#[test]
fn host_skill_key_recovers_name_from_malformed_frontmatter() {
    use crate::agents::skills::SkillDir;
    let root = tempfile::tempdir().unwrap();
    let cases = [
        (
            "d-colon-desc",
            "---\nname: colon-desc-name\ndescription: Use when: x\n---\n",
            "colon-desc-name",
        ),
        (
            "d-comment",
            "---\nname: cm-name # note\ndescription: [beta] does things\n---\n",
            "cm-name",
        ),
        (
            "d-quoted",
            "---\nname: \"dq-name\"\ndescription: @x\n---\n",
            "dq-name",
        ),
        (
            "d-folded",
            "---\nname: >-\n  folded-name\ndescription: Use when: x\n---\n",
            "folded-name",
        ),
        (
            "d-after",
            "---\ndescription: Use when: x\nname: after-bad\n---\n",
            "after-bad",
        ),
        (
            "d-colon-name",
            "---\nname: a: b # note\ndescription: ok\n---\n",
            "a: b",
        ),
        (
            "d-nested",
            "---\nmetadata:\n  name: nested\ndescription: Use when: x\n---\n",
            "d-nested",
        ),
        (
            "d-nameless",
            "---\ndescription: Use when: x\n---\n",
            "d-nameless",
        ),
    ];
    for (dir_name, body, expected) in cases {
        let dir = root.path().join(dir_name);
        std::fs::create_dir(&dir).unwrap();
        std::fs::write(dir.join("SKILL.md"), body).unwrap();
        let key = host_skill_key(&SkillDir {
            name: dir_name.into(),
            path: dir.clone(),
            source: dir,
        })
        .unwrap();
        assert_eq!(key.as_str(), expected, "{dir_name}");
    }
}

#[test]
fn rimz_switched_off_takes_the_last_word_on_enabled() {
    type Argument = (&'static str, &'static str);
    let off = ["-c", "mcp_servers.rimz.enabled=false"];
    let cases: [(&[&str], Option<Argument>); 8] = [
        (&[], None),
        (&off, Some((off[0], off[1]))),
        (
            &[off[0], off[1], "-c", "mcp_servers.rimz.command=\"rimz\""],
            Some((off[0], off[1])),
        ),
        (
            &[off[0], off[1], "-c", "mcp_servers.rimz.enabled=true"],
            None,
        ),
        (
            &[off[0], off[1], "-c", "mcp_servers={notion={enabled=false}}"],
            None,
        ),
        (
            &["--config", "mcp_servers.rimz={enabled=false}"],
            Some(("--config", "mcp_servers.rimz={enabled=false}")),
        ),
        (
            &["--config=mcp_servers={rimz={enabled=false}}"],
            Some(("--config", "mcp_servers={rimz={enabled=false}}")),
        ),
        (&["-c", "mcp_servers.notion.enabled=false"], None),
    ];
    for (arguments, expected) in cases {
        let args: Vec<String> = arguments.iter().map(|arg| (*arg).to_owned()).collect();
        assert_eq!(rimz_switched_off(&args), expected, "{arguments:?}");
    }
}

#[test]
fn host_skills_refuse_conflicting_provider_keys() {
    let root = tempfile::tempdir().unwrap();
    for directory in ["listed", "unlisted"] {
        let path = root.path().join(directory);
        std::fs::create_dir(&path).unwrap();
        std::fs::write(path.join("SKILL.md"), "---\nname: shared-name\n---\n").unwrap();
    }
    let result = crate::agents::skills::HostSkills::apply(
        crate::agents::find_definition("codex").unwrap(),
        (Some(&["listed".parse().unwrap()]), &[], None),
        Some(root.path()),
        None,
        None,
        (root.path(), root.path()),
        &mut Vec::new(),
    );
    assert!(
        result.is_err(),
        "conflicting provider keys must refuse: {result:?}"
    );
}

#[test]
fn hook_ingress_ignores_internal_servers_and_normalizes_daemon_owners() {
    assert_eq!(
        hook_ingress_decision(Some(42), true, false),
        HookIngressDecision::Ignore(HookIngressIgnoreReason::CodexInternalAppServer)
    );
    assert_eq!(
        hook_ingress_decision(Some(42), true, true),
        HookIngressDecision::Ignore(HookIngressIgnoreReason::CodexInternalAppServer)
    );
    assert_eq!(
        hook_ingress_decision(Some(42), false, true),
        HookIngressDecision::Accept(HookIngressOwner {
            pid: Some(42),
            kind: crate::pane::RuntimeOwnerKind::Daemon,
        })
    );
    assert_eq!(
        hook_ingress_decision(Some(42), false, false),
        HookIngressDecision::Accept(HookIngressOwner::agent(Some(42)))
    );
}

#[test]
fn mcp_server_args_prepends_disabled_table_before_dotted_overrides() {
    let dir = tempfile::tempdir().unwrap();
    let config = dir.path().join("config.toml");
    std::fs::write(&config, "[mcp_servers.unlisted]\ncommand = 'u'\n").unwrap();
    let env = BTreeMap::from([("RIMZ_CODEX_CONFIG".to_owned(), config.display().to_string())]);
    let mcps: Vec<crate::config::McpName> = vec!["keep".parse().unwrap()];
    let launch = crate::agents::capabilities::McpLaunch {
        server: None,
        mcps: Some(&mcps),
        granted: false,
        login_env: &env,
        rendered_tools: None,
        code_mode: None,
        served: &[],
        always: &[],
    };
    let mut args = vec![
        "-c".to_owned(),
        "mcp_servers.custom.command=\"x\"".to_owned(),
    ];
    let mut artifact = None;
    CodexAdapter
        .mcp_server_args(&launch, (dir.path(), dir.path()), &mut args, &mut artifact)
        .unwrap();
    let table_idx = args
        .iter()
        .position(|arg| arg.starts_with("mcp_servers="))
        .expect("disabled table override");
    let dotted_idx = args
        .iter()
        .position(|arg| arg == "mcp_servers.custom.command=\"x\"")
        .expect("prior dotted override");
    assert!(
        table_idx < dotted_idx,
        "table override must precede dotted overrides: {args:?}"
    );
}

#[test]
fn config_home_prefers_codex_home_then_falls_back_to_home_dot_codex() {
    let env = |pairs: &[(&str, &str)]| -> BTreeMap<String, String> {
        pairs
            .iter()
            .map(|(key, value)| ((*key).to_owned(), (*value).to_owned()))
            .collect()
    };
    assert_eq!(
        CodexAdapter.config_home(&env(&[("CODEX_HOME", "/srv/codex"), ("HOME", "/home/u")])),
        Some(PathBuf::from("/srv/codex"))
    );
    assert_eq!(
        CodexAdapter.config_home(&env(&[("CODEX_HOME", ""), ("HOME", "/home/u")])),
        Some(PathBuf::from("/home/u/.codex"))
    );
    assert_eq!(CodexAdapter.config_home(&env(&[])), None);
}

#[test]
fn named_login_scopes_spending_and_session_transcripts() {
    let tmp = tempfile::tempdir().unwrap();
    let home = tmp.path().join("home");
    let named = tmp.path().join("work");
    let native_file = home
        .join(".codex")
        .join("sessions/2026/01/01/rollout-2026-01-01T00-00-00-shared-session.jsonl");
    let named_file =
        named.join("sessions/2026/01/01/rollout-2026-01-01T00-00-00-shared-session.jsonl");
    for path in [&native_file, &named_file] {
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(path, "{}\n").unwrap();
    }
    let home_env = std::collections::BTreeMap::from([(
        "HOME".to_owned(),
        home.to_string_lossy().into_owned(),
    )]);
    let named_env = crate::agents::ProviderLogin::named(
        crate::ids::AgentKind::new_unchecked("codex"),
        "work".parse().unwrap(),
        named,
    )
    .unwrap()
    .env(&home_env);
    let files = CodexAdapter
        .spending_sources(&named_env)
        .into_iter()
        .flat_map(|source| source.complete_files())
        .collect::<Vec<_>>();
    assert_eq!(files, vec![named_file.clone()]);
    assert_eq!(
        CodexAdapter.session_transcript("shared-session", None, &named_env),
        Some(named_file),
    );
}

#[test]
fn spending_sources_follow_single_path_config_home() {
    let tmp = tempfile::tempdir().unwrap();
    let comma_home = tmp.path().join("acct,one");
    let comma_file = comma_home.join("sessions/2026/01/01/rollout-2026-01-01T00-00-00-c.jsonl");
    let fallback_home = tmp.path().join("home");
    let fallback_file =
        fallback_home.join(".codex/sessions/2026/01/01/rollout-2026-01-01T00-00-00-f.jsonl");
    for path in [&comma_file, &fallback_file] {
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(path, "{}\n").unwrap();
    }
    let collect = |pairs: &[(&str, String)]| {
        let env: BTreeMap<String, String> = pairs
            .iter()
            .map(|(k, v)| ((*k).to_owned(), v.clone()))
            .collect();
        CodexAdapter
            .spending_sources(&env)
            .into_iter()
            .flat_map(|source| source.complete_files())
            .collect::<Vec<_>>()
    };
    assert_eq!(
        collect(&[("CODEX_HOME", comma_home.to_string_lossy().into_owned())]),
        vec![comma_file],
    );
    assert_eq!(
        collect(&[
            ("CODEX_HOME", String::new()),
            ("HOME", fallback_home.to_string_lossy().into_owned()),
        ]),
        vec![fallback_file],
    );
}

#[test]
fn spending_discovery_skips_copied_content_and_keeps_relocated_rollouts() {
    let tmp = tempfile::tempdir().unwrap();
    let home = tmp.path();
    let active = home.join("sessions/2026/01/01/rollout-2026-01-01T00-00-00-a.jsonl");
    let relocated = home.join("rollout.jsonl");
    let copied = [
        ".tmp/plugins/plugins/plugin-eval/fixtures/observed-usage/responses.jsonl",
        "plugins/cache/market/plugin/1.0.0/fixtures/usage.jsonl",
        "skills/cloned-skill/fixtures/usage.jsonl",
        "worktrees/repo/fixtures/usage.jsonl",
        "packages/standalone/current/usage.jsonl",
        "cache/codex_app_directory/usage.jsonl",
        "tmp/arg0/usage.jsonl",
        "log/session-2026-01-01T00-00-00Z.jsonl",
    ];
    for path in [active.clone(), relocated.clone()]
        .into_iter()
        .chain(copied.iter().map(|relative| home.join(relative)))
    {
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(path, "{}\n").unwrap();
    }
    let env = std::collections::BTreeMap::from([(
        "CODEX_HOME".to_owned(),
        home.to_string_lossy().into_owned(),
    )]);
    let files = CodexAdapter
        .spending_sources(&env)
        .into_iter()
        .flat_map(|source| source.complete_files())
        .collect::<Vec<_>>();
    assert_eq!(files, vec![active, relocated]);
}

#[test]
fn codex_commands_and_permission_args_match_run_posture() {
    assert_eq!(
        CodexAdapter.spec().launch.picker,
        Some(
            [
                "codex",
                "resume",
                "--no-daemon",
                "-c",
                "tui.question_esc_back=false"
            ]
            .as_slice()
        )
    );
    let preset = crate::agents::LaunchPreset {
        auto_compact: Some("200000".to_owned()),
        ..Default::default()
    };
    assert!(!preset.is_empty());
    assert_eq!(
        CodexAdapter.spec().render_preset(&preset).unwrap(),
        vec!["-c", "model_auto_compact_token_limit=200000"]
    );
    assert_eq!(
        CodexAdapter
            .spec()
            .launch
            .preset_arg_matcher(crate::agents::PresetField::AutoCompact),
        Some(crate::agents::PresetArgMatcher::ConfigKey {
            flags: vec!["-c".to_owned(), "--config".to_owned()],
            key: "model_auto_compact_token_limit".to_owned(),
        })
    );

    assert_eq!(
        CodexAdapter.spec().launch.resume_prompt_args("continue"),
        Some(vec!["--".to_owned(), "continue".to_owned()])
    );
    let argv = CodexAdapter
        .resume_command("sess-abc", Path::new("/code/query-engine"))
        .expect("codex resumes");
    assert_eq!(
        argv,
        vec![
            "codex",
            "resume",
            "sess-abc",
            "--no-daemon",
            "-c",
            "tui.question_esc_back=false"
        ]
    );

    assert_eq!(
        CodexAdapter.spec().launch.fork_command("sess-abc"),
        Some(
            [
                "codex",
                "fork",
                "sess-abc",
                "--no-daemon",
                "-c",
                "tui.question_esc_back=false"
            ]
            .map(ToOwned::to_owned)
            .to_vec()
        )
    );

    assert_eq!(
        CodexAdapter.launch_command(&[], None),
        Some(
            ["codex", "--no-daemon", "-c", "tui.question_esc_back=false"]
                .map(ToOwned::to_owned)
                .to_vec()
        )
    );
    assert_eq!(
        CodexAdapter.launch_command(&[], Some("review this")),
        Some(vec![
            "codex".to_owned(),
            "--no-daemon".to_owned(),
            "-c".to_owned(),
            "tui.question_esc_back=false".to_owned(),
            "--".to_owned(),
            "review this".to_owned()
        ])
    );
    assert_eq!(
        CodexAdapter.launch_command(&[], Some("")),
        Some(
            ["codex", "--no-daemon", "-c", "tui.question_esc_back=false"]
                .map(ToOwned::to_owned)
                .to_vec()
        )
    );
    assert_eq!(
        CodexAdapter.launch_command(&["-c".into(), "tui.question_esc_back=true".into()], None),
        Some(
            [
                "codex",
                "--no-daemon",
                "-c",
                "tui.question_esc_back=false",
                "-c",
                "tui.question_esc_back=true"
            ]
            .map(ToOwned::to_owned)
            .to_vec()
        )
    );
    assert_eq!(
        CodexAdapter.launch_command(
            &[
                "--model".to_owned(),
                "gpt-5-codex".to_owned(),
                "-c".to_owned(),
                "model_reasoning_effort=high".to_owned()
            ],
            Some("review this")
        ),
        Some(vec![
            "codex".to_owned(),
            "--no-daemon".to_owned(),
            "-c".to_owned(),
            "tui.question_esc_back=false".to_owned(),
            "--model".to_owned(),
            "gpt-5-codex".to_owned(),
            "-c".to_owned(),
            "model_reasoning_effort=high".to_owned(),
            "--".to_owned(),
            "review this".to_owned()
        ])
    );

    assert_eq!(
        CodexAdapter
            .spec()
            .launch
            .permission_args(PermissionMode::Auto),
        vec![
            "--ask-for-approval",
            "on-request",
            "-c",
            r#"approvals_reviewer="auto_review""#,
        ]
    );
    assert_eq!(
        CodexAdapter
            .spec()
            .launch
            .permission_args(PermissionMode::Ask),
        vec![
            "--ask-for-approval",
            "on-request",
            "-c",
            r#"approvals_reviewer="user""#,
        ]
    );
    assert_eq!(
        CodexAdapter
            .spec()
            .launch
            .permission_args(PermissionMode::Yolo),
        vec!["--dangerously-bypass-approvals-and-sandbox"]
    );
    assert_eq!(
        crate::agents::AgentDefinition::new(&CodexAdapter)
            .plan_compact(crate::agents::CompactRequest::Plain)
            .recipe()
            .map(|recipe| recipe.render("preserve the implementation plan")),
        Some("/compact".to_owned())
    );
}

#[test]
fn host_room_grants_follow_the_users_permission_selection() {
    let home = tempfile::tempdir().unwrap();
    let config = home.path().join("config.toml");
    let env = BTreeMap::from([("RIMZ_CODEX_CONFIG".into(), config.display().to_string())]);
    let roots = [
        PathBuf::from("/room/state space"),
        PathBuf::from("/run/room/quote\""),
        PathBuf::from("/run/shared\\root"),
        PathBuf::from("/added checkout"),
    ];
    let legacy_grant = |user_roots: &[&str]| {
        let mut values = toml_edit::Array::new();
        for root in user_roots {
            values.push(*root);
        }
        for root in &roots {
            values.push(root.to_str().unwrap());
        }
        vec![
            "-c".to_owned(),
            format!("sandbox_workspace_write.writable_roots={values}"),
        ]
    };
    let profile_grant = |name: &str| {
        let mut values = toml_edit::InlineTable::new();
        for root in &roots {
            values.insert(root.to_str().unwrap(), true.into());
        }
        vec![
            "-c".to_owned(),
            format!("permissions.{name}.workspace_roots={values}"),
        ]
    };
    let workspace_grant = roots
        .iter()
        .flat_map(|root| ["--add-dir".to_owned(), root.display().to_string()])
        .collect::<Vec<_>>();
    let dev = "default_permissions = 'dev'\n[permissions.dev]\nextends = ':workspace'\nnetwork = { enabled = true }";
    let mut failures = Vec::new();
    for (content, overrides, expected) in [
        ("", vec![], legacy_grant(&[])),
        (
            "[sandbox_workspace_write]\nwritable_roots = ['/u']\nnetwork_access = true",
            vec![],
            legacy_grant(&["/u"]),
        ),
        (
            "sandbox_mode = 'workspace-write'",
            vec![],
            legacy_grant(&[]),
        ),
        ("sandbox_mode = 'read-only'", vec![], vec![]),
        ("sandbox_mode = 'danger-full-access'", vec![], vec![]),
        (
            "default_permissions = ':workspace'",
            vec![],
            workspace_grant,
        ),
        ("default_permissions = ':read-only'", vec![], vec![]),
        (
            "default_permissions = ':danger-full-access'",
            vec![],
            vec![],
        ),
        ("default_permissions = ':other'", vec![], vec![]),
        (dev, vec![], profile_grant("dev")),
        ("default_permissions = 'dev team'", vec![], vec![]),
        (
            "default_permissions = 'Dev_2-x'",
            vec![],
            profile_grant("Dev_2-x"),
        ),
        (dev, vec!["--sandbox", "danger-full-access"], vec![]),
        (dev, vec!["-s", "read-only"], vec![]),
        (dev, vec!["--sandbox=workspace-write"], legacy_grant(&[])),
        (
            dev,
            vec![
                "--dangerously-bypass-approvals-and-sandbox",
                "--sandbox",
                "workspace-write",
            ],
            vec![],
        ),
        (
            dev,
            vec!["-c", "sandbox_mode=\"workspace-write\""],
            legacy_grant(&[]),
        ),
        (dev, vec!["--approve-for-me"], legacy_grant(&[])),
        (dev, vec!["--not-so-yolo"], legacy_grant(&[])),
        (
            "",
            vec!["--approve-for-me", "-c", "default_permissions=\"dev\""],
            profile_grant("dev"),
        ),
        ("", vec!["--profile", "x"], legacy_grant(&[])),
        ("", vec!["-p=x"], legacy_grant(&[])),
        (dev, vec!["--profile=x"], profile_grant("dev")),
        (
            "",
            vec!["--profile", "x", "-c", "sandbox_mode=workspace-write"],
            legacy_grant(&[]),
        ),
        ("default_permissions = 'a.b'", vec![], vec![]),
        ("", vec!["--config=default_permissions=a.b"], vec![]),
        (
            "sandbox_mode = 'read-only'\ndefault_permissions = 'dev'",
            vec![],
            profile_grant("dev"),
        ),
        (
            dev,
            vec!["-s", "read-only", "--sandbox=workspace-write"],
            legacy_grant(&[]),
        ),
        (
            dev,
            vec![
                "-c",
                "sandbox_mode=workspace-write",
                "--config=sandbox_mode=read-only",
            ],
            vec![],
        ),
        (
            "",
            vec![
                "-c",
                "default_permissions=':read-only'",
                "--config",
                "default_permissions=dev",
            ],
            profile_grant("dev"),
        ),
        (
            "",
            vec![
                "-c",
                "default_permissions=dev",
                "-c",
                "sandbox_mode=read-only",
            ],
            profile_grant("dev"),
        ),
        (
            "[sandbox_workspace_write]\nwritable_roots = ['/base']",
            vec![
                "-c",
                "sandbox_workspace_write.writable_roots=['/first']",
                "--config=sandbox_workspace_write.writable_roots=['/last']",
            ],
            legacy_grant(&["/last"]),
        ),
    ] {
        std::fs::write(&config, content).unwrap();
        let mut args = overrides
            .iter()
            .map(|arg| (*arg).to_owned())
            .collect::<Vec<_>>();
        codex_args(home.path(), &env, &mut args, |r| {
            r.permission_roots = Some(&roots);
        });
        if args[..overrides.len()] != overrides || args[overrides.len()..] != expected {
            failures.push(format!(
                "config={content:?}, args={overrides:?}: appended {:?}, expected {expected:?}",
                &args[overrides.len()..]
            ));
        }
    }
    assert!(failures.is_empty(), "{}", failures.join("\n"));
}

#[test]
fn provider_sandbox_defaults_only_without_a_selection_and_reads_profile_layers() {
    use crate::config::Isolation::{Host, Sandbox, Scoped};
    let home = tempfile::tempdir().unwrap();
    let config = home.path().join("config.toml");
    let env = BTreeMap::from([("CODEX_HOME".into(), home.path().display().to_string())]);
    let roots = [
        PathBuf::from("/room/state"),
        PathBuf::from("/run/room"),
        PathBuf::from("/run/shared"),
    ];
    let legacy = "sandbox_workspace_write.writable_roots=";
    let profile = "permissions.dev.workspace_roots=";
    for isolation in [Host, Scoped, Sandbox] {
        for (content, flags, expected, forced) in [
            ("", vec![], legacy, isolation == Sandbox),
            ("sandbox_mode = 'danger-full-access'", vec![], "", false),
            (
                "default_permissions = ':danger-full-access'",
                vec![],
                "",
                false,
            ),
            ("", vec!["--sandbox=danger-full-access"], "", false),
            ("", vec!["-s", "danger-full-access"], "", false),
            (
                "",
                vec!["-c", "sandbox_mode='danger-full-access'"],
                "",
                false,
            ),
            (
                "",
                vec!["--config=default_permissions=':danger-full-access'"],
                "",
                false,
            ),
            ("sandbox_mode = 'read-only'", vec![], "", false),
            ("default_permissions = ':read-only'", vec![], "", false),
            ("", vec!["-s", "read-only"], "", false),
            ("", vec!["--sandbox=workspace-write"], legacy, false),
            ("", vec!["--approve-for-me"], legacy, false),
            ("", vec!["--not-so-yolo"], legacy, false),
            (
                "default_permissions = ':workspace'",
                vec![],
                "--add-dir",
                false,
            ),
            ("default_permissions = 'dev'", vec![], profile, false),
            ("", vec!["--yolo"], "", false),
            (
                "",
                vec!["--dangerously-bypass-approvals-and-sandbox"],
                "",
                false,
            ),
            (
                "sandbox_mode = 'danger-full-access'",
                vec!["--dangerously-bypass-approvals-and-sandbox"],
                "",
                false,
            ),
            (
                "sandbox_mode = 'danger-full-access'",
                vec!["--profile", "safe"],
                "",
                false,
            ),
            (
                "sandbox_mode = 'read-only'",
                vec!["--profile=unsafe"],
                "",
                false,
            ),
            (
                "sandbox_mode = 'danger-full-access'",
                vec!["-p", "workspace"],
                "--add-dir",
                false,
            ),
            (
                "sandbox_mode = 'danger-full-access'",
                vec!["-p=custom"],
                profile,
                false,
            ),
        ] {
            std::fs::write(&config, content).unwrap();
            for (name, contents) in [
                ("safe", "sandbox_mode = 'read-only'"),
                ("unsafe", "default_permissions = ':danger-full-access'"),
                ("workspace", "default_permissions = ':workspace'"),
                ("custom", "default_permissions = 'dev'"),
            ] {
                std::fs::write(home.path().join(format!("{name}.config.toml")), contents).unwrap();
            }
            let mut args = flags
                .iter()
                .map(|arg| (*arg).to_owned())
                .collect::<Vec<_>>();
            codex_args(home.path(), &env, &mut args, |r| {
                r.permission_roots = Some(&roots);
                r.isolation = isolation;
            });
            assert_eq!(
                args.windows(2)
                    .filter(|pair| *pair == ["--sandbox", "workspace-write"])
                    .count(),
                usize::from(forced),
                "{isolation}, {content}, {flags:?}: {args:?}"
            );
            assert_eq!(
                &args[..flags.len()],
                flags,
                "user flags must survive: {args:?}"
            );
            assert_eq!(
                args.iter().any(|arg| arg.starts_with(legacy)
                    || arg.starts_with(profile)
                    || arg == "--add-dir"),
                !expected.is_empty(),
                "{isolation}, {content}, {flags:?}: {args:?}"
            );
            if !expected.is_empty() {
                assert!(args.iter().any(|arg| arg.starts_with(expected)), "{args:?}");
            } else {
                assert_eq!(args, flags, "no grant or selector: {args:?}");
            }
        }
    }
}

#[test]
fn native_subagent_denial_replaces_codex_multi_agent_overrides() {
    let tools = crate::agents::ToolSet::parse(&["Agent".into()]).unwrap();
    let rendered = render_definition_tools(&tools, &[]).unwrap();
    let mut args: Vec<String> = rendered
        .windows(2)
        .filter(|args| {
            args[0] == "-c"
                && (args[1].starts_with("agents.enabled=")
                    || args[1].starts_with("features.multi_agent"))
        })
        .flat_map(|args| args.iter().cloned())
        .collect();
    args.extend(
        [
            "-c=agents.enabled=true",
            "--config=features.multi_agent_v2={enabled=true}",
            "--config",
            "model_reasoning_effort=high",
            "--config",
            "agents.enabled=true",
            "--enable",
            "multi_agent_v2",
            "--enable=multi_agent_v2",
            "--enable",
            "other_feature",
            "-c",
            "features.multi_agent=true",
            "--model",
            "gpt-5",
        ]
        .map(ToOwned::to_owned),
    );

    codex_args(Path::new("."), &EMPTY_ENV, &mut args, |r| {
        r.disable_native_subagents = true;
    });

    assert_eq!(
        args,
        [
            "--config",
            "model_reasoning_effort=high",
            "--enable",
            "other_feature",
            "-c",
            "features.multi_agent=true",
            "--model",
            "gpt-5",
            "-c",
            "agents.enabled=false",
            "-c",
            "features.multi_agent_v2=false",
        ]
        .map(ToOwned::to_owned)
    );
}

#[test]
fn native_ask_denial_replaces_codex_request_user_input_overrides() {
    let mut args: Vec<String> = [
        "--enable",
        "default_mode_request_user_input",
        "--enable=default_mode_request_user_input",
        "--enable",
        "other_feature",
        "-c",
        "features.default_mode_request_user_input=true",
    ]
    .map(ToOwned::to_owned)
    .into();

    codex_args(Path::new("."), &EMPTY_ENV, &mut args, |r| {
        r.disable_native_ask = true;
    });

    assert_eq!(
        args,
        [
            "--enable",
            "other_feature",
            "-c",
            "features.default_mode_request_user_input=false",
            "-c",
            "tools.experimental_request_user_input.enabled=false",
        ]
        .map(ToOwned::to_owned)
    );
}

#[test]
fn provider_sandbox_respects_trusted_project_permission_layers() {
    use crate::config::Isolation;
    let home = tempfile::tempdir().unwrap();
    let project = home.path().join("project");
    let cwd = project.join("nested");
    for path in [
        project.join(".git"),
        project.join(".codex"),
        cwd.join(".codex"),
    ] {
        std::fs::create_dir_all(path).unwrap();
    }
    std::fs::write(project.join(".git/HEAD"), "ref: refs/heads/main\n").unwrap();
    let env = BTreeMap::from([("CODEX_HOME".into(), home.path().display().to_string())]);
    let roots = [
        PathBuf::from("/room/state"),
        PathBuf::from("/run/room"),
        PathBuf::from("/run/shared"),
    ];
    let root_key = project.display().to_string();
    for (base_mode, project_mode, nested_mode, trust, flags, forced) in [
        ("", "", "", "trusted", vec![], true),
        (
            "sandbox_mode = 'read-only'",
            "sandbox_mode = 'danger-full-access'",
            "",
            "untrusted",
            vec![],
            false,
        ),
        (
            "sandbox_mode = 'read-only'",
            "sandbox_mode = 'danger-full-access'",
            "",
            "trusted",
            vec![],
            false,
        ),
        (
            "sandbox_mode = 'read-only'",
            "default_permissions = ':danger-full-access'",
            "",
            "trusted",
            vec![],
            false,
        ),
        (
            "",
            "sandbox_mode = 'danger-full-access'",
            "sandbox_mode = 'read-only'",
            "trusted",
            vec![],
            false,
        ),
        (
            "",
            "sandbox_mode = 'read-only'",
            "sandbox_mode = 'danger-full-access'",
            "trusted",
            vec![],
            false,
        ),
        (
            "",
            "sandbox_mode = 'danger-full-access'",
            "",
            "untrusted",
            vec![],
            true,
        ),
        (
            "",
            "sandbox_mode = 'danger-full-access'",
            "",
            "trusted",
            vec!["--sandbox", "read-only"],
            false,
        ),
        (
            "",
            "sandbox_mode = 'danger-full-access'",
            "",
            "trusted",
            vec!["-c", "default_permissions=':read-only'"],
            false,
        ),
        (
            "",
            "sandbox_mode = 'danger-full-access'",
            "",
            "trusted",
            vec!["--profile", "safe"],
            false,
        ),
        (
            "sandbox_mode = 'danger-full-access'",
            "default_permissions = 'dev'",
            "",
            "trusted",
            vec![],
            false,
        ),
    ] {
        let key = toml::Value::String(root_key.clone());
        std::fs::write(
            home.path().join("config.toml"),
            format!("{base_mode}\n[projects.{key}]\ntrust_level = '{trust}'\n"),
        )
        .unwrap();
        std::fs::write(
            home.path().join("safe.config.toml"),
            "sandbox_mode = 'read-only'",
        )
        .unwrap();
        std::fs::write(project.join(".codex/config.toml"), project_mode).unwrap();
        std::fs::write(cwd.join(".codex/config.toml"), nested_mode).unwrap();
        let mut args = flags
            .iter()
            .map(|flag| (*flag).to_owned())
            .collect::<Vec<_>>();
        codex_args(&cwd, &env, &mut args, |r| {
            r.permission_roots = Some(&roots);
            r.isolation = Isolation::Sandbox;
        });
        assert_eq!(
            args.windows(2)
                .any(|pair| pair == ["--sandbox", "workspace-write"]),
            forced,
            "base={base_mode}, project={project_mode}, nested={nested_mode}, trust={trust}, flags={flags:?}: {args:?}"
        );
        assert_eq!(&args[..flags.len()], flags);
        if project_mode == "default_permissions = 'dev'" {
            assert!(
                args.iter()
                    .any(|arg| arg.starts_with("permissions.dev.workspace_roots=")),
                "{args:?}"
            );
        }
    }
}

#[test]
fn permission_layers_skip_a_git_folder_without_head_as_the_main_root() {
    let home = tempfile::tempdir().unwrap();
    let project = home.path().join("project");
    let cwd = project.join("nested");
    std::fs::create_dir_all(project.join(".git")).unwrap();
    std::fs::create_dir_all(cwd.join(".codex")).unwrap();
    std::fs::write(
        cwd.join(".codex/config.toml"),
        "sandbox_mode = 'danger-full-access'",
    )
    .unwrap();
    let key = toml::Value::String(project.display().to_string());
    let base: toml::Table = format!("[projects.{key}]\ntrust_level = 'trusted'\n")
        .parse()
        .unwrap();
    let profile = toml::Table::new();

    let nested_layer = |layers: &[toml::Table]| {
        layers
            .iter()
            .any(|layer| layer.contains_key("sandbox_mode"))
    };
    let layers = project_permission_layers(&cwd, None, None, &base, &profile, None);
    assert!(!nested_layer(&layers), "{layers:?}");

    std::fs::write(project.join(".git/HEAD"), "ref: refs/heads/main\n").unwrap();
    let layers = project_permission_layers(&cwd, None, None, &base, &profile, None);
    assert!(nested_layer(&layers), "{layers:?}");
}

#[test]
fn scoped_isolation_preserves_codex_sandbox_overrides() {
    let mut args = [
        "--sandbox",
        "workspace-write",
        "-s",
        "read-only",
        "--sandbox=workspace-write",
        "-c",
        "sandbox_mode=read-only",
        "--config=sandbox_mode=workspace-write",
        "-c",
        r#"default_permissions="rimz""#,
        "--config=default_permissions=other",
        "--config",
        "default_permissions=third",
        "-c",
        r#"approvals_reviewer="auto_review""#,
        "--ask-for-approval",
        "on-request",
    ]
    .map(ToOwned::to_owned)
    .to_vec();

    let disable_sandbox = |args: &mut Vec<String>| {
        codex_args(Path::new("."), &EMPTY_ENV, args, |r| {
            r.disable_native_sandbox = true;
        });
    };
    let original = args.clone();
    disable_sandbox(&mut args);
    assert_eq!(args, original);

    let mut ask = CodexAdapter
        .spec()
        .launch
        .permission_args(PermissionMode::Ask);
    disable_sandbox(&mut ask);
    assert_eq!(
        ask,
        [
            "--ask-for-approval",
            "on-request",
            "-c",
            r#"approvals_reviewer="user""#,
        ]
    );

    let mut approve_for_me = vec!["--not-so-yolo".to_owned(), "--approve-for-me".to_owned()];
    disable_sandbox(&mut approve_for_me);
    assert_eq!(approve_for_me, ["--not-so-yolo", "--approve-for-me"]);

    let mut yolo = vec!["--dangerously-bypass-approvals-and-sandbox".to_owned()];
    disable_sandbox(&mut yolo);
    assert_eq!(yolo, ["--dangerously-bypass-approvals-and-sandbox"]);
}

#[test]
fn codex_descriptor_declares_lazy_registration() {
    assert!(CodexAdapter.spec().capabilities.registers_lazily);
    assert!(
        !crate::agents::definition_by_kind("claude")
            .expect("Claude definition")
            .spec()
            .capabilities
            .registers_lazily
    );
    assert_eq!(CodexAdapter.spec().default_model, None);
    assert_eq!(CodexAdapter.spec().default_context_window, None);

    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("config.toml");
    std::fs::write(&path, "").unwrap();
    let launch_model = with_codex_config_path(&path, || {
        CodexAdapter.default_launch_model(&BTreeMap::new())
    });
    assert_eq!(launch_model, None);

    std::fs::write(&path, "model = \"gpt-6-astra\"\n").unwrap();
    let launch_model = with_codex_config_path(&path, || {
        CodexAdapter.default_launch_model(&BTreeMap::new())
    });
    assert_eq!(launch_model.as_deref(), Some("gpt-6-astra"));
}

#[test]
fn codex_question_summary_reads_request_user_input_questions() {
    let questions = hook_output(
        &CodexAdapter,
        "PreToolUse",
        &json!({
            "tool_name": "request_user_input",
            "tool_input": {
                "questions": [
                    { "question": "Pick a migration path?" },
                    { "question": "Notify users?" }
                ]
            }
        }),
    )
    .questions()
    .to_vec();

    assert_eq!(
        questions,
        vec![
            crate::transcript::AskQuestion {
                question: "Pick a migration path?".to_owned(),
                options: Vec::new(),
                multi_select: false,
                has_option_previews: false,
            },
            crate::transcript::AskQuestion {
                question: "Notify users?".to_owned(),
                options: Vec::new(),
                multi_select: false,
                has_option_previews: false,
            },
        ]
    );
    assert!(
        hook_output(
            &CodexAdapter,
            "PreToolUse",
            &json!({
                "tool_name": "shell",
                "tool_input": { "questions": [{ "question": "ignored" }] }
            })
        )
        .questions()
        .to_vec()
        .is_empty()
    );
}

#[test]
fn configured_identity_reads_codex_config() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("config.toml");
    std::fs::write(
        &path,
        r#"
model = "gpt-5.5-codex"
model_reasoning_effort = "xhigh"
plan_mode_reasoning_effort = "medium"
"#,
    )
    .unwrap();

    let (model, effort) =
        with_codex_config_path(&path, || CodexAdapter.configured_identity(&BTreeMap::new()));

    assert_eq!(model.as_deref(), Some("gpt-5.5-codex"));
    assert_eq!(effort.as_deref(), Some("xhigh"));
}
