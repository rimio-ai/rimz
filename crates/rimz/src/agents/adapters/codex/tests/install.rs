use super::super::install::{
    has_rimz_hook_command, hooks_installed_at, install_into, snake_event_token, uninstall_from,
    untrusted_hook_events_at, untrusted_preflight_hook_events_at,
};
use super::*;

#[test]
fn hook_hash_matches_codex_0163_fixtures() {
    for (event, timeout, expected) in [
        (
            "PermissionRequest",
            10,
            "d507ff765254da261ec9f404d15c72eb5cb477404f52152e49eb5f3df9734288",
        ),
        (
            "SessionStart",
            10,
            "4e1e409642f1059f95fdfab6cd722db26fd5074b87655d4ac3ffb3984e6b010a",
        ),
        (
            "Interrupt",
            1,
            "547a0abe91c51a6ee8d60c18ae3ffc656dfca4eeed2ac0da0ab034842ea6c935",
        ),
        (
            "Stop",
            10,
            "c845eca30c0bc24033e916df310b0e57a9d6bea2807d9c5541ee78ad737d847b",
        ),
        (
            "PermissionRequest",
            2,
            "2f12042fe7fdd440853775fc23674ce0685e8a5c9ea74403d321231ce0d12750",
        ),
        (
            "SessionStart",
            2,
            "72a9e9fff078b1638c9cfa10a70600390ed7f1f74e0d4de53931197b90a3b5ea",
        ),
        (
            "Stop",
            2,
            "c12cf5f657a43d32e9d074c0bd2e8d060ac134a0192cbccd25d2ea6bbe0e535d",
        ),
    ] {
        let matcher = if event == "SessionStart" {
            "startup|resume|clear|compact"
        } else {
            ".*"
        };
        let group: toml::Value = toml::from_str(&format!("matcher = '{matcher}'")).unwrap();
        let mut handler: toml::Value = toml::from_str(&format!(
            "type = 'command'\ncommand = '{RIMZ_HOOK_COMMAND}'\ntimeout = {timeout}\nstatusMessage = 'Routing {event} through RimZ'"
        )).unwrap();
        let expected = Some(format!("sha256:{expected}"));
        assert_eq!(
            super::super::install::hook_hash(event, &group, &handler),
            expected,
            "{event} timeout {timeout}"
        );
        handler
            .as_table_mut()
            .unwrap()
            .insert("bogusKey".into(), "ignored".into());
        assert_eq!(
            super::super::install::hook_hash(event, &group, &handler),
            expected,
            "unknown keys do not affect Codex trust"
        );
    }
}

#[test]
fn hook_hash_matches_codex_0180_fixtures() {
    let group: toml::Value = toml::from_str("matcher = '.*'").unwrap();
    for (event, extra, expected) in [
        (
            "PreToolUse",
            "",
            "sha256:8cbcc396ac99089eb6eae1600892809dbc4eaf8291a6029750606d8b9502d9cd",
        ),
        (
            "PreToolUse",
            "additionalContextLimit = 2500\n",
            "sha256:8cbcc396ac99089eb6eae1600892809dbc4eaf8291a6029750606d8b9502d9cd",
        ),
        (
            "PreToolUse",
            "onFailure = 'block'\n",
            "sha256:fc2c709d1f0c86bf9adbd32e4da6026cbf6e1566681cb1b1a15535e6d98090de",
        ),
        (
            "PreToolUse",
            "onFailure = 'continue'\n",
            "sha256:3ccf2ac431edc56885bcd70c8609859b03d9f7b4fa3ec2a05ac770d2d9545e46",
        ),
        (
            "PreToolUse",
            "additionalContextLimit = 100\n",
            "sha256:416fcb5307c8e05b0e5c5bb328867dda9577a9633028910a21b182ca63de52fd",
        ),
        (
            "PreToolUse",
            "additionalContextLimit = 0\n",
            "sha256:d31953e0c16ab71767828b3522244d04ce2fb2a8bfab72d388923636a1ae4a79",
        ),
        (
            "Interrupt",
            "onFailure = 'block'\n",
            "sha256:b5b0bd1284b6729ce8ec2983779e271562645852e075e01c3056351803c28bd1",
        ),
        (
            "Stop",
            "additionalContextLimit = 100\n",
            FROZEN_HOOK_HASHES[4],
        ),
    ] {
        let handler: toml::Value = toml::from_str(&format!(
            "type = 'command'\ncommand = '{RIMZ_HOOK_COMMAND}'\ntimeout = 2\n{extra}"
        ))
        .unwrap();
        assert_eq!(
            super::super::install::hook_hash(event, &group, &handler).as_deref(),
            Some(expected),
            "{event} {extra:?}"
        );
    }
    for (event, extra) in [
        ("PreToolUse", "onFailure = 'bogus'\n"),
        ("PreToolUse", "onFailure = 1\n"),
        ("PreToolUse", "additionalContextLimit = -1\n"),
        ("PreToolUse", "additionalContextLimit = '100'\n"),
        ("Stop", "additionalContextLimit = -1\n"),
    ] {
        let handler: toml::Value = toml::from_str(&format!(
            "type = 'command'\ncommand = '{RIMZ_HOOK_COMMAND}'\ntimeout = 2\n{extra}"
        ))
        .unwrap();
        assert_eq!(
            super::super::install::hook_hash(event, &group, &handler),
            None,
            "{event} {extra:?}"
        );
    }
}

#[test]
fn hook_hash_normalizes_defaults_and_rejects_unsupported_fields() {
    let group: toml::Value = toml::from_str("matcher = '.*'").unwrap();
    let handler: toml::Value = toml::from_str("type = 'command'\ncommand = 'echo test'").unwrap();
    for (event, timeout) in [("Stop", 600), ("Interrupt", 1)] {
        let mut explicit = handler.clone();
        explicit.as_table_mut().unwrap().extend([
            ("timeout".into(), timeout.into()),
            ("async".into(), false.into()),
        ]);
        let hash = super::super::install::hook_hash(event, &group, &handler);
        assert!(hash.is_some());
        assert_eq!(
            hash,
            super::super::install::hook_hash(event, &group, &explicit)
        );
        for (raw, normalized) in [(0, 1), (10, if event == "Interrupt" { 3 } else { 10 })] {
            explicit["timeout"] = raw.into();
            let mut normalized_handler = explicit.clone();
            normalized_handler["timeout"] = normalized.into();
            assert_eq!(
                super::super::install::hook_hash(event, &group, &explicit),
                super::super::install::hook_hash(event, &group, &normalized_handler)
            );
        }
    }
    for (field, value) in [
        ("type", "prompt".into()),
        ("command", 1.into()),
        ("timeout", "2".into()),
        ("async", "false".into()),
        ("statusMessage", false.into()),
        ("onFailure", "bogus".into()),
        ("additionalContextLimit", (-1).into()),
        ("additionalContextLimit", "10".into()),
    ] {
        let mut invalid = handler.clone();
        invalid.as_table_mut().unwrap().insert(field.into(), value);
        assert_eq!(
            super::super::install::hook_hash("Stop", &group, &invalid),
            None,
            "{field}"
        );
    }
}

const EXPECTED_EVENTS: &[&str] = &[
    "SessionStart",
    "UserPromptSubmit",
    "SubagentStart",
    "SubagentStop",
    "Stop",
    "Interrupt",
    "PermissionRequest",
    "PreToolUse",
    "PostToolUse",
    "PreCompact",
    "PostCompact",
];

const FROZEN_HOOK_HASHES: &[&str] = &[
    "sha256:136902fdc7264293007ba1d82c03e76d4aeafda72250472ee4b1a0ddd59d2ab8",
    "sha256:5506e35cb842950b869180523bb7beb3710969701d0431aaa6ab24f8757fdd14",
    "sha256:d0dc93c2c64a6bda6be6486b1739a6d4c56211c53e3e29ed1cbd0e4efdd52b60",
    "sha256:e67579f2ed175a0230b40cdcb397c175145e564fde991f875166037951b08a39",
    "sha256:46ad95d6057c0f5c3f37a0b376043f9a5e320471eb67d1389e17820136e7553f",
    "sha256:3428ea05c68b651e3f34ec3b12ac87c530977953c8a5da154adae216cb340fa1",
    "sha256:5f93720ac0cbd07d42103901781552585da00c9ced9c98bd4b53a6202927324a",
    "sha256:8cbcc396ac99089eb6eae1600892809dbc4eaf8291a6029750606d8b9502d9cd",
    "sha256:162b42f5b07acdda94457b41a84a13e51a74df7b950ee83273019f44e660a75a",
    "sha256:7c992cccab58806f8da76a52065815b044b8f0a79598c04c4415a053986785e7",
    "sha256:b069cce46d1ee5b09dceea884af478cb1871cf677425ad2cd7af632ba925387c",
];

#[test]
fn installed_hook_hashes_are_frozen() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("config.toml");
    install_into(&path).unwrap();
    let text = std::fs::read_to_string(&path).unwrap();
    let root: toml::Table = text.parse().unwrap();
    assert_eq!(EXPECTED_EVENTS.len(), FROZEN_HOOK_HASHES.len());
    for (event, expected) in EXPECTED_EVENTS.iter().zip(FROZEN_HOOK_HASHES) {
        let group = &root["hooks"][*event][0];
        assert_eq!(
            super::super::install::hook_hash(event, group, &group["hooks"][0]).as_deref(),
            Some(*expected),
            "{event}: changing this entry re-prompts every Codex user for hook trust and stalls unattended launches until they re-trust"
        );
    }
    install_into(&path).unwrap();
    assert_eq!(std::fs::read_to_string(&path).unwrap(), text);
}

#[test]
fn untrusted_hook_hashes_match_the_on_disk_definition() {
    let old_hash = "sha256:c845eca30c0bc24033e916df310b0e57a9d6bea2807d9c5541ee78ad737d847b";
    let frozen_hash = FROZEN_HOOK_HASHES[4];
    for (label, old_definition, stored_hash, additional_context, on_failure, untrusted) in [
        (
            "matching frozen entry",
            false,
            frozen_hash.into(),
            false,
            None,
            false,
        ),
        (
            "frozen trust over old entry",
            true,
            frozen_hash.into(),
            false,
            None,
            true,
        ),
        (
            "old trust over frozen entry",
            false,
            old_hash.into(),
            false,
            None,
            true,
        ),
        (
            "matching old entry",
            true,
            old_hash.into(),
            false,
            None,
            false,
        ),
        (
            "dropped context limit on Stop",
            false,
            frozen_hash.into(),
            true,
            None,
            false,
        ),
        (
            "untrusted onFailure override",
            false,
            frozen_hash.into(),
            false,
            Some("block"),
            true,
        ),
        (
            "non-string trust",
            false,
            toml::Value::Boolean(true),
            false,
            None,
            true,
        ),
    ] {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("config.toml");
        install_into(&path).unwrap();
        trust_event(&path, "stop");
        let mut root: toml::Table = std::fs::read_to_string(&path).unwrap().parse().unwrap();
        let mut handler = toml::Table::from_iter([
            ("type".into(), "command".into()),
            ("command".into(), RIMZ_HOOK_COMMAND.into()),
            ("timeout".into(), if old_definition { 10 } else { 2 }.into()),
        ]);
        if old_definition {
            handler.insert("statusMessage".into(), "Routing Stop through RimZ".into());
        }
        if additional_context {
            handler.insert("additionalContextLimit".into(), 100.into());
        }
        if let Some(mode) = on_failure {
            handler.insert("onFailure".into(), mode.into());
        }
        root["hooks"]["Stop"][0]["hooks"][0] = toml::Value::Table(handler);
        let key = format!("{}:stop:0:0", path.display());
        root["hooks"]["state"][key.as_str()]["trusted_hash"] = stored_hash;
        std::fs::write(&path, toml::to_string(&root).unwrap()).unwrap();
        assert_eq!(
            untrusted_hook_events_at(&path)
                .iter()
                .any(|event| event == "Stop"),
            untrusted,
            "{label}"
        );
    }
}

#[test]
fn hook_definition_drift_lists_the_outdated_config() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("config.toml");
    let env = BTreeMap::from([("CODEX_HOME".into(), dir.path().display().to_string())]);
    let integration = CodexAdapter.managed_integration().unwrap();
    let options = crate::agents::HookInstallOptions {
        allow_routine_rimz: false,
    };
    install_into(&path).unwrap();
    assert!(integration.outdated_files(&env, options).is_empty());
    for (event, field, value) in [
        ("Stop", "timeout", 10.into()),
        ("Stop", "statusMessage", "Routing Stop through RimZ".into()),
        ("Stop", "onFailure", "block".into()),
        ("PreToolUse", "additionalContextLimit", 100.into()),
        ("Stop", "async", "invalid".into()),
    ] {
        let mut root: toml::Table = std::fs::read_to_string(&path).unwrap().parse().unwrap();
        root["hooks"][event][0]["hooks"][0]
            .as_table_mut()
            .unwrap()
            .insert(field.into(), value);
        std::fs::write(&path, toml::to_string(&root).unwrap()).unwrap();
        assert!(
            !integration.outdated_files(&env, options).is_empty(),
            "{event}.{field} drift must be offered as an upgrade"
        );
        install_into(&path).unwrap();
        assert!(integration.outdated_files(&env, options).is_empty());
    }
    let mut root: toml::Table = std::fs::read_to_string(&path).unwrap().parse().unwrap();
    let user: toml::Value =
        toml::from_str("hooks = [{type = 'command', command = 'echo user', timeout = 10}]")
            .unwrap();
    root["hooks"]["Stop"].as_array_mut().unwrap().push(user);
    std::fs::write(&path, toml::to_string(&root).unwrap()).unwrap();
    assert!(integration.outdated_files(&env, options).is_empty());
}

#[test]
fn install_includes_shared_routine_rules_golden() {
    let dir = tempfile::tempdir().unwrap();
    let env = BTreeMap::from([("CODEX_HOME".into(), dir.path().display().to_string())]);
    let report = CodexAdapter
        .install_hooks(&env, Default::default())
        .unwrap();
    let path = dir.path().join("rules/rimz.rules");
    assert!(path.exists(), "install must publish routine command rules");
    assert_eq!(report.files.len(), 2);
    assert_eq!(report.files[1].path, path);
    insta::assert_snapshot!(std::fs::read_to_string(&path).unwrap(), @r###"
        # _rimz_managed
        # RimZ rewrites this file; controlled by [agents] allow-routine-rimz.
        prefix_rule(pattern=["rimz", "message"], decision="allow")
        prefix_rule(pattern=["rimz", "agents"], decision="allow")
        prefix_rule(pattern=["rimz", "subagents"], decision="allow")
        prefix_rule(pattern=["rimz", "teams"], decision="allow")
        prefix_rule(pattern=["rimz", "asks"], decision="allow")
        prefix_rule(pattern=["rimz", "answer"], decision="allow")
        prefix_rule(pattern=["rimz", "submit"], decision="allow")
        prefix_rule(pattern=["rimz", "shell"], decision="allow")
        prefix_rule(pattern=["rimz", "watch"], decision="allow")
        prefix_rule(pattern=["rimz", "pane", "list"], decision="allow")
        prefix_rule(pattern=["rimz", "pane", "capture"], decision="allow")
        prefix_rule(pattern=["rimz", "loop", "show"], decision="allow")
        prefix_rule(pattern=["rimz", "loop", "logs"], decision="allow")
        prefix_rule(pattern=["rimz", "workflow", "run"], decision="allow")
        prefix_rule(pattern=["rimz", "workflow", "list"], decision="allow")
        prefix_rule(pattern=["rimz", "workflow", "catalog"], decision="allow")
        prefix_rule(pattern=["rimz", "workflow", "show"], decision="allow")
        prefix_rule(pattern=["rimz", "workflow", "wait"], decision="allow")
        prefix_rule(pattern=["rimz", "workflow", "cancel"], decision="allow")
        prefix_rule(pattern=["rimz", "workflow", "resume"], decision="allow")
        prefix_rule(pattern=["rimz", "workflow", "validate"], decision="allow")
        prefix_rule(pattern=["rimz", "workflow", "types"], decision="allow")
        prefix_rule(pattern=["rimz", "workflow", "try"], decision="allow")
        prefix_rule(pattern=["rimz", "packs", "list"], decision="allow")
        prefix_rule(pattern=["rimz", "packs", "show"], decision="allow")
        prefix_rule(pattern=["rimz", "packs", "diff"], decision="allow")
        prefix_rule(pattern=["rimz", "lsp", "def"], decision="allow")
        prefix_rule(pattern=["rimz", "lsp", "refs"], decision="allow")
        prefix_rule(pattern=["rimz", "lsp", "hover"], decision="allow")
        prefix_rule(pattern=["rimz", "lsp", "impl"], decision="allow")
        prefix_rule(pattern=["rimz", "lsp", "callers"], decision="allow")
        prefix_rule(pattern=["rimz", "lsp", "callees"], decision="allow")
        prefix_rule(pattern=["rimz", "lsp", "symbols"], decision="allow")
        prefix_rule(pattern=["rimz", "lsp", "find"], decision="allow")
        prefix_rule(pattern=["rimz", "lsp", "show"], decision="allow")
        prefix_rule(pattern=["rimz", "lsp", "check"], decision="allow")
        prefix_rule(pattern=["rimz", "lsp", "list"], decision="allow")
        prefix_rule(pattern=["rimz", "lsp", "status"], decision="allow")
        prefix_rule(pattern=["rimz", "notes", "add"], decision="allow")
        prefix_rule(pattern=["rimz", "notes", "list"], decision="allow")
        "###);
}

#[test]
fn rules_are_shared_even_for_standalone_accounts() {
    assert!(
        CodexAdapter
            .shared_home_entries()
            .iter()
            .any(|entry| entry.name == "rules"
                && matches!(entry.kind, crate::agents::capabilities::SharedHomeKind::Dir))
    );
}

#[test]
fn rules_preview_tracks_new_updated_and_removed_files() {
    let dir = tempfile::tempdir().unwrap();
    let env = BTreeMap::from([("CODEX_HOME".into(), dir.path().display().to_string())]);
    let integration = CodexAdapter.managed_integration().unwrap();
    let on = crate::agents::HookInstallOptions {
        allow_routine_rimz: true,
    };
    let off = crate::agents::HookInstallOptions {
        allow_routine_rimz: false,
    };
    let new = integration.preview(&env, on).unwrap();
    assert_eq!(new.files.len(), 2);
    assert!(!new.files[1].existed);
    let rules = dir.path().join("rules/rimz.rules");
    assert!(!rules.exists(), "preview must not publish rules");
    std::fs::create_dir_all(rules.parent().unwrap()).unwrap();
    let stale = "# _rimz_managed\n# old rules\n";
    std::fs::write(&rules, stale).unwrap();
    let updated = integration.preview(&env, on).unwrap();
    assert_eq!(updated.files[1].original.as_deref(), Some(stale));
    assert_eq!(updated.files[1].candidate, new.files[1].candidate);
    let removed = integration.preview(&env, off).unwrap();
    assert_eq!(removed.files.len(), 2);
    assert!(removed.files[1].existed);
    assert_eq!(removed.files[1].original.as_deref(), Some(stale));
    assert_eq!(removed.files[1].candidate, "");
    assert_eq!(std::fs::read_to_string(&rules).unwrap(), stale);
    std::fs::remove_file(&rules).unwrap();
    assert_eq!(integration.preview(&env, off).unwrap().files.len(), 1);
}

#[test]
fn outdated_rules_include_missing_stale_and_opted_out_artifacts() {
    let dir = tempfile::tempdir().unwrap();
    let env = BTreeMap::from([("CODEX_HOME".into(), dir.path().display().to_string())]);
    let integration = CodexAdapter.managed_integration().unwrap();
    let on = crate::agents::HookInstallOptions {
        allow_routine_rimz: true,
    };
    let off = crate::agents::HookInstallOptions {
        allow_routine_rimz: false,
    };
    let rules = dir.path().join("rules/rimz.rules");
    assert!(!integration.outdated_files(&env, on).is_empty());
    assert!(integration.outdated_files(&env, off).is_empty());
    integration.install(&env, on).unwrap();
    assert!(integration.outdated_files(&env, on).is_empty());
    assert!(!integration.outdated_files(&env, off).is_empty());
    std::fs::write(&rules, "# _rimz_managed\n# stale\n").unwrap();
    assert!(!integration.outdated_files(&env, on).is_empty());
    assert!(!integration.outdated_files(&env, off).is_empty());
    std::fs::write(&rules, "# user rules\n").unwrap();
    assert!(integration.outdated_files(&env, on).is_empty());
    assert!(integration.outdated_files(&env, off).is_empty());
    assert_eq!(integration.install(&env, on).unwrap().files.len(), 1);
    assert_eq!(integration.preview(&env, on).unwrap().files.len(), 1);
}

#[test]
fn user_rules_do_not_block_hook_preview_or_install() {
    let dir = tempfile::tempdir().unwrap();
    let env = BTreeMap::from([("CODEX_HOME".into(), dir.path().display().to_string())]);
    let integration = CodexAdapter.managed_integration().unwrap();
    let rules = dir.path().join("rules/rimz.rules");
    std::fs::create_dir_all(rules.parent().unwrap()).unwrap();
    let original = b"# user rules\nprefix_rule(pattern=[\"custom\"], decision=\"prompt\")\n";
    std::fs::write(&rules, original).unwrap();
    assert!(!integration.installed(&env));

    let preview = integration.preview(&env, Default::default());
    let report = integration.install(&env, Default::default());
    assert_eq!(
        (
            preview.as_ref().map(|preview| preview.files.len()).ok(),
            report.as_ref().map(|report| report.files.len()).ok(),
        ),
        (Some(1), Some(1)),
        "preview: {preview:?}; install: {report:?}"
    );
    assert_eq!(
        preview.unwrap().files[0].path,
        dir.path().join("config.toml")
    );
    assert_eq!(
        report.unwrap().files[0].path,
        dir.path().join("config.toml")
    );
    assert!(integration.installed(&env));
    assert_eq!(std::fs::read(&rules).unwrap(), original);
}

#[test]
fn opting_out_removes_only_marked_rules() {
    let dir = tempfile::tempdir().unwrap();
    let env = BTreeMap::from([("CODEX_HOME".into(), dir.path().display().to_string())]);
    let integration = CodexAdapter.managed_integration().unwrap();
    let off = crate::agents::HookInstallOptions {
        allow_routine_rimz: false,
    };
    let rules = dir.path().join("rules/rimz.rules");
    std::fs::create_dir_all(rules.parent().unwrap()).unwrap();
    std::fs::write(&rules, "# _rimz_managed\n").unwrap();
    let report = integration.install(&env, off).unwrap();
    assert!(!rules.exists());
    assert_eq!(report.files[1].path, rules);
    std::fs::write(&rules, "# user rules\n").unwrap();
    assert_eq!(integration.install(&env, off).unwrap().files.len(), 1);
    assert_eq!(integration.preview(&env, off).unwrap().files.len(), 1);
    assert_eq!(std::fs::read_to_string(&rules).unwrap(), "# user rules\n");
}

#[test]
fn uninstall_finds_leftover_rules_without_hooks_and_keeps_foreign_files() {
    let dir = tempfile::tempdir().unwrap();
    let env = BTreeMap::from([("CODEX_HOME".into(), dir.path().display().to_string())]);
    let integration = CodexAdapter.managed_integration().unwrap();
    let rules = dir.path().join("rules/rimz.rules");
    std::fs::create_dir_all(rules.parent().unwrap()).unwrap();
    std::fs::write(&rules, "# _rimz_managed\n").unwrap();
    assert!(!integration.installed(&env));
    assert!(integration.managed_artifacts_present(&env));
    let removed = integration.uninstall(&env).unwrap();
    assert!(!rules.exists());
    assert_eq!(removed.files[1].path, rules);
    assert!(!integration.managed_artifacts_present(&env));
    std::fs::write(&rules, "# user rules\n").unwrap();
    integration.uninstall(&env).unwrap();
    assert_eq!(std::fs::read_to_string(&rules).unwrap(), "# user rules\n");
}

#[test]
fn install_into_empty_dir_creates_documented_inline_hooks() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("config.toml");
    let report = install_into(&path).unwrap();
    assert!(!report.files[0].existed);
    assert_eq!(report.agent, "codex");
    assert_eq!(report.installed_events, EXPECTED_EVENTS);
    assert!(hooks_installed_at(&path));

    let text = std::fs::read_to_string(&path).unwrap();
    insta::assert_snapshot!(text, @r###"
        [[hooks.Interrupt]]

        [[hooks.Interrupt.hooks]]
        command = "RIMZ_AGENT_PID=$PPID exec rimz hooks feed --source codex"
        timeout = 2
        type = "command"

        [[hooks.PermissionRequest]]
        matcher = ".*"

        [[hooks.PermissionRequest.hooks]]
        command = "RIMZ_AGENT_PID=$PPID exec rimz hooks feed --source codex"
        timeout = 2
        type = "command"

        [[hooks.PostCompact]]
        matcher = ".*"

        [[hooks.PostCompact.hooks]]
        command = "RIMZ_AGENT_PID=$PPID exec rimz hooks feed --source codex"
        timeout = 2
        type = "command"

        [[hooks.PostToolUse]]
        matcher = ".*"

        [[hooks.PostToolUse.hooks]]
        command = "RIMZ_AGENT_PID=$PPID exec rimz hooks feed --source codex"
        timeout = 2
        type = "command"

        [[hooks.PreCompact]]
        matcher = ".*"

        [[hooks.PreCompact.hooks]]
        command = "RIMZ_AGENT_PID=$PPID exec rimz hooks feed --source codex"
        timeout = 2
        type = "command"

        [[hooks.PreToolUse]]
        matcher = ".*"

        [[hooks.PreToolUse.hooks]]
        command = "RIMZ_AGENT_PID=$PPID exec rimz hooks feed --source codex"
        timeout = 2
        type = "command"

        [[hooks.SessionStart]]
        matcher = "startup|resume|clear|compact"

        [[hooks.SessionStart.hooks]]
        command = "RIMZ_AGENT_PID=$PPID exec rimz hooks feed --source codex"
        timeout = 2
        type = "command"

        [[hooks.Stop]]

        [[hooks.Stop.hooks]]
        command = "RIMZ_AGENT_PID=$PPID exec rimz hooks feed --source codex"
        timeout = 2
        type = "command"

        [[hooks.SubagentStart]]
        matcher = ".*"

        [[hooks.SubagentStart.hooks]]
        command = "RIMZ_AGENT_PID=$PPID exec rimz hooks feed --source codex"
        timeout = 2
        type = "command"

        [[hooks.SubagentStop]]
        matcher = ".*"

        [[hooks.SubagentStop.hooks]]
        command = "RIMZ_AGENT_PID=$PPID exec rimz hooks feed --source codex"
        timeout = 2
        type = "command"

        [[hooks.UserPromptSubmit]]

        [[hooks.UserPromptSubmit.hooks]]
        command = "RIMZ_AGENT_PID=$PPID exec rimz hooks feed --source codex"
        timeout = 2
        type = "command"
        "###);
}

#[test]
fn install_preserves_user_hooks_and_wires_per_tool() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("config.toml");
    std::fs::write(
        &path,
        r#"model = "gpt-5.5"

[[hooks.PreToolUse]]
matcher = "^Bash$"

[[hooks.PreToolUse.hooks]]
type = "command"
command = "echo user"
"#,
    )
    .unwrap();

    let report = install_into(&path).unwrap();
    assert!(report.files[0].existed);
    for per_tool_event in ["PreToolUse", "PostToolUse"] {
        assert!(report.installed_events.iter().any(|e| e == per_tool_event));
    }

    let parsed: toml::Table = toml::from_str(&std::fs::read_to_string(&path).unwrap()).unwrap();
    assert_eq!(
        parsed.get("model").and_then(toml::Value::as_str),
        Some("gpt-5.5")
    );
    let pre_tool = parsed
        .get("hooks")
        .and_then(toml::Value::as_table)
        .and_then(|hooks| hooks.get("PreToolUse"))
        .and_then(toml::Value::as_array)
        .unwrap();
    assert!(
        pre_tool.iter().any(|group| {
            group
                .as_table()
                .and_then(|table| table.get("hooks"))
                .and_then(toml::Value::as_array)
                .is_some_and(|handlers| {
                    handlers.iter().any(|handler| {
                        handler
                            .as_table()
                            .and_then(|table| table.get("command"))
                            .and_then(toml::Value::as_str)
                            == Some("echo user")
                    })
                })
        }),
        "user hook must survive install"
    );
    assert!(
        has_rimz_hook_command(&parsed, "PreToolUse"),
        "install wires the broad PreToolUse hook"
    );
}

#[test]
fn uninstall_removes_legacy_block_and_rimz_commands_but_preserves_user_config() {
    let dir = tempfile::tempdir().unwrap();

    let missing = dir.path().join("missing-config.toml");
    let missing_report = uninstall_from(&missing).unwrap();
    assert!(!missing_report.files[0].existed);
    assert!(missing_report.removed_events.is_empty());

    let legacy = dir.path().join("legacy.toml");
    std::fs::write(
            &legacy,
            "model = \"o4-mini\"\n[hooks.user_custom]\ncommand = [\"echo\", \"hi\"]\n[hooks.rimz]\nevents = [\"SessionStart\", \"PermissionRequest\"]\nmanaged_by = \"rimz\"\n",
        )
        .unwrap();
    let report = uninstall_from(&legacy).unwrap();
    assert!(report.files[0].existed);
    assert_eq!(
        report.removed_events,
        vec!["PermissionRequest".to_owned(), "SessionStart".to_owned()]
    );
    let parsed: toml::Table = toml::from_str(&std::fs::read_to_string(&legacy).unwrap()).unwrap();
    assert_eq!(
        parsed.get("model").and_then(toml::Value::as_str),
        Some("o4-mini")
    );
    let hooks = parsed.get("hooks").and_then(toml::Value::as_table).unwrap();
    assert!(hooks.contains_key("user_custom"));
    assert!(!hooks.contains_key(RIMZ_BLOCK));

    let path = dir.path().join("config.toml");
    install_into(&path).unwrap();
    std::fs::write(
            &path,
            format!(
                "{}\n[[hooks.Stop]]\n[[hooks.Stop.hooks]]\ntype = \"command\"\ncommand = \"echo user stop\"\n",
                std::fs::read_to_string(&path).unwrap()
            ),
        )
        .unwrap();
    let report = uninstall_from(&path).unwrap();
    assert!(report.files[0].existed);
    assert!(report.removed_events.contains(&"SessionStart".to_owned()));
    assert!(
        report
            .removed_events
            .contains(&"PermissionRequest".to_owned())
    );
    assert!(!hooks_installed_at(&path));
    let text = std::fs::read_to_string(&path).unwrap();
    assert!(text.contains("echo user stop"));
    assert!(!text.contains("rimz hooks feed --source codex"));
}

#[test]
fn hooks_installed_rejects_legacy_unwrapped_commands() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("config.toml");
    std::fs::write(
        &path,
        r#"[[hooks.SessionStart]]
[[hooks.SessionStart.hooks]]
type = "command"
command = "rimz hooks feed --source codex --event SessionStart"

[[hooks.Stop]]
[[hooks.Stop.hooks]]
type = "command"
command = "rimz hooks feed --source codex --event Stop"

[[hooks.PermissionRequest]]
[[hooks.PermissionRequest.hooks]]
type = "command"
command = "rimz hooks feed --source codex --event PermissionRequest"
"#,
    )
    .unwrap();
    assert!(
        !hooks_installed_at(&path),
        "legacy commands lack the PID wrapper and must be reinstalled"
    );
    install_into(&path).unwrap();
    assert!(hooks_installed_at(&path));
}

#[test]
fn install_reclaims_legacy_event_tables() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("config.toml");
    std::fs::write(
        &path,
        r#"[[hooks.SessionStart]]
matcher = "startup|resume|clear|compact"
[[hooks.SessionStart.hooks]]
type = "command"
command = "RIMZ_AGENT_PID=$PPID exec rimz hooks feed --source codex --event SessionStart"

[[hooks.SessionStart]]
matcher = "startup|resume|clear|compact"
[[hooks.SessionStart.hooks]]
type = "command"
command = "RIMZ_AGENT_PID=$PPID exec rimz hooks feed --source codex --event SessionStart"

[[hooks.PreToolUse]]
matcher = "^Bash$"
[[hooks.PreToolUse.hooks]]
type = "command"
command = "echo user"
"#,
    )
    .unwrap();
    install_into(&path).unwrap();

    let text = std::fs::read_to_string(&path).unwrap();
    assert!(
        !text.contains("--event"),
        "every legacy `--event` table must be reclaimed: {text}"
    );
    assert!(text.contains("echo user"), "user hook must survive install");

    let parsed: toml::Table = toml::from_str(&text).unwrap();
    let group_count = |event: &str| {
        parsed
            .get("hooks")
            .and_then(toml::Value::as_table)
            .and_then(|hooks| hooks.get(event))
            .and_then(toml::Value::as_array)
            .map_or(0, Vec::len)
    };
    assert_eq!(group_count("SessionStart"), 1);
    assert_eq!(group_count("PreToolUse"), 2);
    assert!(hooks_installed_at(&path));
}

#[test]
fn test_trust_seam_refuses_missing_slots_and_unknown_events() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("config.toml");
    assert!(crate::agents::trust_hook_config_for_test(&path, &[]).is_err());
    install_into(&path).unwrap();
    assert!(crate::agents::trust_hook_config_for_test(&path, &["Interupt"]).is_err());
    crate::agents::trust_hook_config_for_test(&path, &["Interrupt"]).unwrap();
    assert_eq!(untrusted_hook_events_at(&path), ["Interrupt"]);
}

fn trust_event(path: &std::path::Path, token: &str) {
    let excluded = EXPECTED_EVENTS
        .iter()
        .copied()
        .filter(|event| snake_event_token(event) != token)
        .collect::<Vec<_>>();
    crate::agents::trust_hook_config_for_test(path, &excluded).unwrap();
}

#[test]
fn untrusted_hooks_report_by_trust_state() {
    #[derive(Clone, Copy)]
    enum Case {
        StateAbsent,
        EveryEventTrusted,
        OtherHomeTrusted,
        CanonicalHomeTrusted,
        MissingStopAndPermission,
        RimzHooksNotInstalled,
        OtherSlotTrusted,
        RealSlotTrusted,
        Disabled,
        MissingHash,
    }

    for (case, label) in [
        (
            Case::StateAbsent,
            "state absent reports every installed event",
        ),
        (Case::EveryEventTrusted, "every event trusted reports none"),
        (
            Case::OtherHomeTrusted,
            "another home's trust does not count",
        ),
        (Case::CanonicalHomeTrusted, "canonical home trust counts"),
        (
            Case::MissingStopAndPermission,
            "partial trust reports the exact missing subset",
        ),
        (Case::RimzHooksNotInstalled, "user-only config reports none"),
        (
            Case::OtherSlotTrusted,
            "trust for a user group does not count",
        ),
        (Case::RealSlotTrusted, "trust for RimZ's actual slot counts"),
        (Case::Disabled, "disabled handler is untrusted"),
        (Case::MissingHash, "state without a hash is untrusted"),
    ] {
        let dir = tempfile::tempdir().unwrap();
        let mut path = dir.path().join("config.toml");
        let expected = match case {
            Case::OtherSlotTrusted | Case::RealSlotTrusted | Case::Disabled | Case::MissingHash => {
                install_into(&path).unwrap();
                for event in EXPECTED_EVENTS {
                    trust_event(&path, &snake_event_token(event));
                }
                let mut root: toml::Table =
                    std::fs::read_to_string(&path).unwrap().parse().unwrap();
                let hooks = root.get_mut("hooks").unwrap().as_table_mut().unwrap();
                if matches!(case, Case::OtherSlotTrusted | Case::RealSlotTrusted) {
                    let groups = hooks.get_mut("Stop").unwrap().as_array_mut().unwrap();
                    let user: toml::Table =
                        toml::from_str("hooks = [{type = 'command', command = 'echo user'}]")
                            .unwrap();
                    groups.insert(0, toml::Value::Table(user));
                }
                let state = hooks.get_mut("state").unwrap().as_table_mut().unwrap();
                let key = format!("{}:stop:0:0", path.display());
                match case {
                    Case::RealSlotTrusted => {
                        let entry = state.remove(&key).unwrap();
                        state.insert(format!("{}:stop:1:0", path.display()), entry);
                    }
                    Case::Disabled => {
                        state
                            .get_mut(&key)
                            .unwrap()
                            .as_table_mut()
                            .unwrap()
                            .insert("enabled".into(), false.into());
                    }
                    Case::MissingHash => {
                        state
                            .get_mut(&key)
                            .unwrap()
                            .as_table_mut()
                            .unwrap()
                            .remove("trusted_hash");
                    }
                    _ => {}
                }
                std::fs::write(&path, toml::to_string(&root).unwrap()).unwrap();
                if matches!(case, Case::RealSlotTrusted) {
                    Vec::new()
                } else {
                    vec!["Stop".to_owned()]
                }
            }
            Case::StateAbsent => {
                install_into(&path).unwrap();
                EXPECTED_EVENTS
                    .iter()
                    .map(|event| (*event).to_owned())
                    .collect::<Vec<_>>()
            }
            Case::EveryEventTrusted => {
                install_into(&path).unwrap();
                for event in EXPECTED_EVENTS {
                    trust_event(&path, &snake_event_token(event));
                }
                Vec::new()
            }
            Case::OtherHomeTrusted => {
                let other = dir.path().join("other.toml");
                install_into(&other).unwrap();
                for event in EXPECTED_EVENTS {
                    trust_event(&other, &snake_event_token(event));
                }
                std::fs::copy(other, &path).unwrap();
                EXPECTED_EVENTS
                    .iter()
                    .map(|event| (*event).to_owned())
                    .collect()
            }
            Case::CanonicalHomeTrusted => {
                install_into(&path).unwrap();
                for event in EXPECTED_EVENTS {
                    trust_event(&path, &snake_event_token(event));
                }
                let alias = dir.path().join("alias");
                std::os::unix::fs::symlink(dir.path(), &alias).unwrap();
                path = alias.join("config.toml");
                Vec::new()
            }
            Case::MissingStopAndPermission => {
                install_into(&path).unwrap();
                for event in EXPECTED_EVENTS {
                    if *event != "Stop" && *event != "PermissionRequest" {
                        trust_event(&path, &snake_event_token(event));
                    }
                }
                vec!["Stop".to_owned(), "PermissionRequest".to_owned()]
            }
            Case::RimzHooksNotInstalled => {
                std::fs::write(&path, "model = \"gpt-5.5\"\n").unwrap();
                Vec::new()
            }
        };

        assert_eq!(untrusted_hook_events_at(&path), expected, "{label}");
    }
}

#[test]
fn adopting_config_carries_only_trust_and_preserves_target_keys_and_links() {
    let temp = tempfile::tempdir().unwrap();
    let named = temp.path().join("named");
    let native = temp.path().join("native");
    std::fs::create_dir(&named).unwrap();
    std::fs::create_dir(&native).unwrap();
    let existing = named.join("config.toml");
    let target = native.join("config.toml");
    let shared = temp.path().join("shared.toml");
    let original = "model = 'private'\n[hooks.state.named]\ntrusted_hash = 'named'\n[hooks.state.duplicate]\ntrusted_hash = 'old'\n";
    std::fs::write(&existing, original).unwrap();
    std::fs::write(&shared, "model = 'shared'\n[hooks.state.native]\ntrusted_hash = 'native'\n[hooks.state.duplicate]\ntrusted_hash = 'current'\n").unwrap();
    std::os::unix::fs::symlink(&shared, &target).unwrap();
    let login = crate::agents::ProviderLogin::named(
        crate::ids::AgentKind::new_unchecked("codex"),
        "work".parse().unwrap(),
        named.clone(),
    )
    .unwrap();
    let ambient = BTreeMap::from([("CODEX_HOME".to_owned(), native.display().to_string())]);
    let report = crate::agents::account_links::reconcile(&login, &ambient, &|| Some(0))
        .unwrap()
        .unwrap();
    assert!(
        report.to_string().contains(&format!(
            "carried 1 hook trust entry from {} into {}",
            existing.display(),
            target.display()
        )),
        "{report}"
    );
    let table: toml::Value = toml::from_str(&std::fs::read_to_string(&shared).unwrap()).unwrap();
    assert_eq!(table["model"].as_str(), Some("shared"));
    assert_eq!(
        table["hooks"]["state"]["named"]["trusted_hash"].as_str(),
        Some("named")
    );
    assert_eq!(
        table["hooks"]["state"]["native"]["trusted_hash"].as_str(),
        Some("native")
    );
    assert_eq!(
        table["hooks"]["state"]["duplicate"]["trusted_hash"].as_str(),
        Some("current")
    );
    let aside = std::fs::read_dir(named.join(".rimz-aside"))
        .unwrap()
        .next()
        .unwrap()
        .unwrap()
        .path();
    assert_eq!(
        std::fs::read_to_string(aside.join("config.toml")).unwrap(),
        original
    );
    assert_eq!(std::fs::read_link(&existing).unwrap(), target);
    assert_eq!(std::fs::read_link(&target).unwrap(), shared);
    install_into(&existing).unwrap();
    assert!(hooks_installed_at(&target));
    uninstall_from(&existing).unwrap();
    assert!(!hooks_installed_at(&target));
    assert_eq!(std::fs::read_link(&existing).unwrap(), target);
    assert_eq!(std::fs::read_link(&target).unwrap(), shared);
}

#[test]
fn interrupt_trust_is_advisory_for_preflight() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("config.toml");
    install_into(&path).unwrap();
    for event in EXPECTED_EVENTS {
        if *event != "Interrupt" {
            trust_event(&path, &snake_event_token(event));
        }
    }

    assert_eq!(untrusted_hook_events_at(&path), ["Interrupt"]);
    assert!(untrusted_preflight_hook_events_at(&path).is_empty());
}

#[test]
fn malformed_config_leaves_managed_rules_untouched() {
    use crate::agents::HookInstallOptions;

    let dir = tempfile::tempdir().unwrap();
    let config = dir.path().join("config.toml");
    let rules = dir.path().join("rules/rimz.rules");
    let env = BTreeMap::from([(
        "CODEX_HOME".to_owned(),
        dir.path().to_string_lossy().into_owned(),
    )]);
    let integration = CodexAdapter.managed_integration().unwrap();

    std::fs::write(&config, "[hooks\n").unwrap();
    assert!(
        integration
            .install(
                &env,
                HookInstallOptions {
                    allow_routine_rimz: true
                }
            )
            .is_err()
    );
    assert!(
        !rules.exists(),
        "malformed config must not create managed rules"
    );

    std::fs::remove_file(&config).unwrap();
    integration
        .install(
            &env,
            HookInstallOptions {
                allow_routine_rimz: true,
            },
        )
        .unwrap();
    assert!(rules.exists());
    let before = std::fs::read_to_string(&rules).unwrap();

    std::fs::write(&config, "[hooks\n").unwrap();
    assert!(
        integration
            .install(
                &env,
                HookInstallOptions {
                    allow_routine_rimz: false
                }
            )
            .is_err()
    );
    assert_eq!(
        std::fs::read_to_string(&rules).unwrap(),
        before,
        "malformed config must not remove managed rules"
    );
}

#[cfg(unix)]
#[test]
fn untrusted_hook_events_matches_custom_config_filename_behind_symlinked_dir() {
    use std::os::unix::fs::symlink;

    let temp = tempfile::tempdir().unwrap();
    let root = temp.path().canonicalize().unwrap();
    let real = root.join("real");
    std::fs::create_dir_all(&real).unwrap();
    let link = root.join("link");
    symlink(&real, &link).unwrap();

    let linked_config = link.join("custom.toml");
    let canonical_config = real.join("custom.toml");
    install_into(&linked_config).unwrap();

    let mut table: toml::Table = std::fs::read_to_string(&linked_config)
        .unwrap()
        .parse()
        .unwrap();
    let mut state = toml::Table::new();
    for (hook, hash) in CODEX_HOOKS.iter().zip(FROZEN_HOOK_HASHES) {
        let token = super::super::install::snake_event_token(hook.event);
        let key = format!("{}:{token}:0:0", canonical_config.display());
        state.insert(
            key,
            toml::Value::Table(toml::Table::from_iter([
                ("trusted_hash".into(), toml::Value::String((*hash).into())),
                ("enabled".into(), toml::Value::Boolean(true)),
            ])),
        );
    }
    table["hooks"]
        .as_table_mut()
        .unwrap()
        .insert("state".into(), toml::Value::Table(state));
    std::fs::write(&linked_config, toml::to_string(&table).unwrap()).unwrap();

    assert!(untrusted_hook_events_at(&linked_config).is_empty());
}

#[test]
fn codex_config_override_without_home_works_unless_rules_requested() {
    use super::super::install::MANAGED_INTEGRATION;
    use crate::agents::managed_source::ManagedIntegration;
    let temp = tempfile::tempdir().unwrap();
    let config = temp.path().join("override.toml");
    let env = BTreeMap::from([("RIMZ_CODEX_CONFIG".into(), config.display().to_string())]);
    let no_rules_opts = crate::agents::HookInstallOptions {
        allow_routine_rimz: false,
    };
    let rules_opts = crate::agents::HookInstallOptions {
        allow_routine_rimz: true,
    };

    assert!(MANAGED_INTEGRATION.preview(&env, rules_opts).is_err());
    assert!(MANAGED_INTEGRATION.install(&env, rules_opts).is_err());
    assert!(!config.exists());

    let preview = MANAGED_INTEGRATION.preview(&env, no_rules_opts).unwrap();
    assert_eq!(preview.files.len(), 1);
    assert_eq!(preview.files[0].path, config);

    let installed = MANAGED_INTEGRATION.install(&env, no_rules_opts).unwrap();
    assert_eq!(installed.files.len(), 1);
    assert!(MANAGED_INTEGRATION.installed(&env));

    let removed = MANAGED_INTEGRATION.uninstall(&env).unwrap();
    assert_eq!(removed.files.len(), 1);
    assert!(!MANAGED_INTEGRATION.installed(&env));
}

#[test]
fn install_preview_uninstall_and_adopt_preserve_comments_and_key_order() {
    use super::super::install::{MANAGED_INTEGRATION, adopt_config};
    use crate::agents::managed_source::ManagedIntegration;

    let temp = tempfile::tempdir().unwrap();
    let path = temp.path().join("config.toml");
    let original = "\
# top comment
z_model = \"gpt-6\" # inline comment
a_flag = true
inline = { second = 2, first = 1 }

# user hook comment
[[hooks.PreToolUse]]
matcher = \"^Bash$\"

[[hooks.PreToolUse.hooks]]
command = \"echo user\"
type = \"command\"

# trailing comment
";
    std::fs::write(&path, original).unwrap();

    let env = BTreeMap::from([("RIMZ_CODEX_CONFIG".into(), path.display().to_string())]);
    let no_rules = crate::agents::HookInstallOptions {
        allow_routine_rimz: false,
    };

    let noop_uninstall = uninstall_from(&path).unwrap();
    assert!(noop_uninstall.removed_events.is_empty());
    assert_eq!(std::fs::read_to_string(&path).unwrap(), original);

    let preview = MANAGED_INTEGRATION.preview(&env, no_rules).unwrap();
    let candidate = &preview.files[0].candidate;
    for snippet in [
        "# top comment",
        "z_model = \"gpt-6\" # inline comment",
        "a_flag = true",
        "inline = { second = 2, first = 1 }",
        "# user hook comment",
        "# trailing comment",
    ] {
        assert!(
            candidate.contains(snippet),
            "preview dropped {snippet:?}:\n{candidate}"
        );
    }
    assert!(
        candidate.find("z_model").unwrap() < candidate.find("a_flag").unwrap(),
        "preview reordered top-level keys:\n{candidate}"
    );

    install_into(&path).unwrap();
    let installed_once = std::fs::read_to_string(&path).unwrap();
    assert_eq!(installed_once, *candidate);
    install_into(&path).unwrap();
    assert_eq!(std::fs::read_to_string(&path).unwrap(), installed_once);

    uninstall_from(&path).unwrap();
    assert_eq!(std::fs::read_to_string(&path).unwrap(), original);

    let source = temp.path().join("source.toml");
    install_into(&source).unwrap();
    trust_event(&source, "stop");
    let target = temp.path().join("target.toml");
    let target_original = "\
# target header
z_key = \"keep\" # keep inline
a_key = 1
";
    std::fs::write(&target, target_original).unwrap();
    adopt_config(&source, &target).unwrap();
    let adopted = std::fs::read_to_string(&target).unwrap();
    for snippet in [
        "# target header",
        "z_key = \"keep\" # keep inline",
        "a_key = 1",
    ] {
        assert!(
            adopted.contains(snippet),
            "adopt dropped {snippet:?}:\n{adopted}"
        );
    }
    assert!(
        adopted.find("z_key").unwrap() < adopted.find("a_key").unwrap(),
        "adopt reordered target keys:\n{adopted}"
    );
}

#[test]
fn strip_and_reinstall_preserve_comments_attached_to_rimz_blocks_and_handlers() {
    let cases: &[(&str, &str, &[&str])] = &[
        (
            "comment above rimz group at end of file",
            "\
[tui]
b=2

# before rimz
[[hooks.Stop]]

[[hooks.Stop.hooks]]
command='RIMZ_AGENT_PID=$PPID exec rimz hooks feed --source codex'
type='command'
timeout=2
",
            &["# before rimz"],
        ),
        (
            "comment above rimz group between two user sections",
            "\
[tui]
b = 2

# before rimz
[[hooks.Stop]]

[[hooks.Stop.hooks]]
command = 'RIMZ_AGENT_PID=$PPID exec rimz hooks feed --source codex'
type = 'command'
timeout = 2

# before later
[later]
c = 3
",
            &["# before rimz", "# before later"],
        ),
        (
            "comment above rimz group with user hook before and section after",
            "\
[tui]
b = 2

[[hooks.PreToolUse]]
matcher = \"^Bash$\"

[[hooks.PreToolUse.hooks]]
command = \"echo user\"
type = \"command\"

# before rimz stop
[[hooks.Stop]]

[[hooks.Stop.hooks]]
command = 'RIMZ_AGENT_PID=$PPID exec rimz hooks feed --source codex'
type = 'command'
timeout = 2

# before later
[later]
c = 3
",
            &["# before rimz stop", "# before later"],
        ),
        (
            "comment above rimz handler in mixed group",
            "\
[[hooks.Stop]]
# above rimz handler
[[hooks.Stop.hooks]]
command = 'RIMZ_AGENT_PID=$PPID exec rimz hooks feed --source codex'
type = 'command'
timeout = 2

# above user handler
[[hooks.Stop.hooks]]
command = 'echo user'
type = 'command'

# trailing rimz handler
[[hooks.Stop.hooks]]
command = 'RIMZ_AGENT_PID=$PPID exec rimz hooks feed --source codex'
type = 'command'
timeout = 2

[later]
c = 3
",
            &[
                "# above rimz handler",
                "# above user handler",
                "# trailing rimz handler",
            ],
        ),
        (
            "comment above legacy rimz block",
            "\
[tui]
b = 2

# before legacy
[hooks.rimz]
events = [\"Stop\"]

# before later
[later]
c = 3
",
            &["# before legacy", "# before later"],
        ),
        (
            "comment above inline rimz handler and event array",
            "\
[hooks]
# before inline stop
Stop = [
    # before inline rimz group
    { hooks = [
        # before inline rimz handler
        { type = \"command\", command = \"RIMZ_AGENT_PID=$PPID exec rimz hooks feed --source codex\", timeout = 2 },
    ] },
]
# before user key
other = 1
",
            &[
                "# before inline stop",
                "# before inline rimz group",
                "# before inline rimz handler",
                "# before user key",
            ],
        ),
        (
            "comment above dotted hooks key",
            "\
a = 1
# before dotted rimz
hooks.rimz.events = [\"Stop\"]
# before b
b = 2
",
            &["# before dotted rimz", "# before b"],
        ),
        (
            "comment above only rimz block in file",
            "\
# lone comment before rimz
[[hooks.Stop]]

[[hooks.Stop.hooks]]
command = 'RIMZ_AGENT_PID=$PPID exec rimz hooks feed --source codex'
type = 'command'
timeout = 2
",
            &["# lone comment before rimz"],
        ),
    ];

    for (label, input, snippets) in cases {
        let dir = tempfile::tempdir().unwrap();
        let install_path = dir.path().join("install.toml");
        std::fs::write(&install_path, input).unwrap();
        install_into(&install_path).unwrap();
        let first = std::fs::read_to_string(&install_path).unwrap();
        assert!(
            toml::from_str::<toml::Table>(&first).is_ok(),
            "{label}: first install produced invalid TOML:\n{first}"
        );
        for snippet in *snippets {
            assert!(
                first.contains(snippet),
                "{label}: first install dropped {snippet:?}:\n{first}"
            );
        }
        install_into(&install_path).unwrap();
        let second = std::fs::read_to_string(&install_path).unwrap();
        assert_eq!(second, first, "{label}: second install differed from first");
        uninstall_from(&install_path).unwrap();
        let after_install_uninstall = std::fs::read_to_string(&install_path).unwrap();
        assert!(
            toml::from_str::<toml::Table>(&after_install_uninstall).is_ok(),
            "{label}: uninstall after install produced invalid TOML:\n{after_install_uninstall}"
        );
        for snippet in *snippets {
            assert!(
                after_install_uninstall.contains(snippet),
                "{label}: uninstall after install dropped {snippet:?}:\n{after_install_uninstall}"
            );
        }

        let uninstall_path = dir.path().join("uninstall.toml");
        std::fs::write(&uninstall_path, input).unwrap();
        uninstall_from(&uninstall_path).unwrap();
        let uninstalled = std::fs::read_to_string(&uninstall_path).unwrap();
        assert!(
            toml::from_str::<toml::Table>(&uninstalled).is_ok(),
            "{label}: direct uninstall produced invalid TOML:\n{uninstalled}"
        );
        for snippet in *snippets {
            assert!(
                uninstalled.contains(snippet),
                "{label}: direct uninstall dropped {snippet:?}:\n{uninstalled}"
            );
        }
        for pair in snippets.windows(2) {
            assert!(
                uninstalled.find(pair[0]).unwrap() < uninstalled.find(pair[1]).unwrap(),
                "{label}: direct uninstall reordered {pair:?}:\n{uninstalled}"
            );
        }
    }
}
