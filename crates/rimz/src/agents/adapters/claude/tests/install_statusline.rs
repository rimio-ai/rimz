use super::*;
use crate::agents::StatusLineChange;
use crate::agents::managed_statusline::{classify, upsert, wrapped_command};
use crate::agents::settings_json::read_json_object;
use serde_json::Map;

#[test]
fn install_migrates_and_uninstall_strips_retired_subagent_status_line() {
    let dir = tempfile::tempdir().unwrap();

    let bare = dir.path().join("bare-leftover.json");
    MANAGED_SOURCE.install_into(&bare).unwrap();
    let mut root = read_json_object("claude", &bare).unwrap();
    upsert(&mut root, &SUBAGENT_STATUS_LINE);
    std::fs::write(&bare, serde_json::to_string(&root).unwrap()).unwrap();

    assert!(MANAGED_SOURCE.managed_artifacts_at(&bare));
    assert_eq!(
        MANAGED_SOURCE.outdated_files_at(&bare),
        std::slice::from_ref(&bare),
        "a leftover RimZ-managed subagentStatusLine reads as outdated"
    );
    let preview = MANAGED_SOURCE.preview_at(&bare).unwrap();
    let preview_candidate: Value = serde_json::from_str(&preview.files[0].candidate).unwrap();
    assert!(preview_candidate.get("subagentStatusLine").is_none());

    MANAGED_SOURCE.install_into(&bare).unwrap();
    let migrated: Value = serde_json::from_slice(&std::fs::read(&bare).unwrap()).unwrap();
    assert!(migrated.get("subagentStatusLine").is_none());
    assert_eq!(migrated["statusLine"]["command"], STATUS_LINE_COMMAND);
    assert!(MANAGED_SOURCE.outdated_files_at(&bare).is_empty());
    let first = std::fs::read_to_string(&bare).unwrap();
    MANAGED_SOURCE.install_into(&bare).unwrap();
    assert_eq!(std::fs::read_to_string(&bare).unwrap(), first);

    let solo = dir.path().join("solo-leftover.json");
    let mut solo_root = Map::new();
    upsert(&mut solo_root, &SUBAGENT_STATUS_LINE);
    std::fs::write(&solo, serde_json::to_string(&solo_root).unwrap()).unwrap();
    assert!(MANAGED_SOURCE.managed_artifacts_at(&solo));
    assert_eq!(
        MANAGED_SOURCE.outdated_files_at(&solo),
        std::slice::from_ref(&solo)
    );
    MANAGED_SOURCE.uninstall_from(&solo).unwrap();
    let solo_after: Value = serde_json::from_slice(&std::fs::read(&solo).unwrap()).unwrap();
    assert!(solo_after.get("subagentStatusLine").is_none());
    assert!(!MANAGED_SOURCE.managed_artifacts_at(&solo));

    let wrapped = dir.path().join("wrapped-leftover.json");
    let user_line = json!({
        "type": "command",
        "command": "my-subagent-line",
        "padding": 1
    });
    let mut wrapped_root = Map::new();
    wrapped_root.insert("subagentStatusLine".to_owned(), user_line.clone());
    upsert(&mut wrapped_root, &SUBAGENT_STATUS_LINE);
    std::fs::write(&wrapped, serde_json::to_string(&wrapped_root).unwrap()).unwrap();

    assert!(MANAGED_SOURCE.managed_artifacts_at(&wrapped));
    assert_eq!(
        MANAGED_SOURCE.outdated_files_at(&wrapped),
        std::slice::from_ref(&wrapped)
    );
    let preview = MANAGED_SOURCE.preview_at(&wrapped).unwrap();
    let preview_candidate: Value = serde_json::from_str(&preview.files[0].candidate).unwrap();
    assert_eq!(preview_candidate["subagentStatusLine"], user_line);

    MANAGED_SOURCE.install_into(&wrapped).unwrap();
    let restored: Value = serde_json::from_slice(&std::fs::read(&wrapped).unwrap()).unwrap();
    assert_eq!(restored["subagentStatusLine"], user_line);
    assert_eq!(restored["statusLine"]["command"], STATUS_LINE_COMMAND);
    assert!(MANAGED_SOURCE.outdated_files_at(&wrapped).is_empty());
    let first = std::fs::read_to_string(&wrapped).unwrap();
    MANAGED_SOURCE.install_into(&wrapped).unwrap();
    assert_eq!(std::fs::read_to_string(&wrapped).unwrap(), first);

    std::fs::write(&wrapped, serde_json::to_string(&wrapped_root).unwrap()).unwrap();
    MANAGED_SOURCE.uninstall_from(&wrapped).unwrap();
    let uninstalled: Value = serde_json::from_slice(&std::fs::read(&wrapped).unwrap()).unwrap();
    assert_eq!(uninstalled["subagentStatusLine"], user_line);

    let recursive = dir.path().join("recursive-leftover.json");
    std::fs::write(
        &recursive,
        serde_json::to_string(&json!({
            "subagentStatusLine": {
                "type": "command",
                "command": SUBAGENT_STATUS_LINE.command,
                "_rimz_managed": true,
                "_rimz_wrapped": {
                    "type": "command",
                    "command": SUBAGENT_STATUS_LINE.command
                }
            }
        }))
        .unwrap(),
    )
    .unwrap();
    MANAGED_SOURCE.install_into(&recursive).unwrap();
    let repaired: Value = serde_json::from_slice(&std::fs::read(&recursive).unwrap()).unwrap();
    assert!(repaired.get("subagentStatusLine").is_none());
}

#[test]
fn unmanaged_user_subagent_status_line_survives_install_and_uninstall() {
    let dir = tempfile::tempdir().unwrap();
    for (name, user_line) in [
        (
            "object.json",
            json!({ "type": "command", "command": "my-subagent-line", "padding": 1 }),
        ),
        ("string.json", json!("my-subagent-line")),
    ] {
        let path = dir.path().join(name);
        std::fs::write(
            &path,
            serde_json::to_string(&json!({ "subagentStatusLine": user_line })).unwrap(),
        )
        .unwrap();
        assert!(!MANAGED_SOURCE.managed_artifacts_at(&path));
        assert!(MANAGED_SOURCE.outdated_files_at(&path).is_empty());

        MANAGED_SOURCE.install_into(&path).unwrap();
        let after_install: Value = serde_json::from_slice(&std::fs::read(&path).unwrap()).unwrap();
        assert_eq!(after_install["subagentStatusLine"], user_line, "{name}");
        assert_eq!(after_install["statusLine"]["command"], STATUS_LINE_COMMAND);
        assert!(MANAGED_SOURCE.outdated_files_at(&path).is_empty());
        let first = std::fs::read_to_string(&path).unwrap();
        MANAGED_SOURCE.install_into(&path).unwrap();
        assert_eq!(std::fs::read_to_string(&path).unwrap(), first);

        MANAGED_SOURCE.uninstall_from(&path).unwrap();
        let after_uninstall: Value =
            serde_json::from_slice(&std::fs::read(&path).unwrap()).unwrap();
        assert_eq!(after_uninstall["subagentStatusLine"], user_line, "{name}");
        assert!(after_uninstall.get("statusLine").is_none());
        assert!(!MANAGED_SOURCE.managed_artifacts_at(&path));
    }
}

#[test]
fn install_wraps_and_restores_user_status_line() {
    // A command-object statusline (a real ccstatusline config) carries rendering
    // options alongside the command. The siblings ride the managed object so the
    // wrap stays visually faithful while installed, and the whole original — read
    // back as the pass-through target — restores verbatim on uninstall.
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("settings.json");
    std::fs::write(
            &path,
            r#"{ "statusLine": { "type": "command", "command": "npx -y ccstatusline@latest", "padding": 0, "refreshInterval": 10 } }"#,
        )
        .unwrap();
    MANAGED_SOURCE.install_into(&path).unwrap();
    let parsed: Value = serde_json::from_slice(&std::fs::read(&path).unwrap()).unwrap();
    assert_eq!(parsed["statusLine"]["command"], STATUS_LINE_COMMAND);
    assert_eq!(parsed["statusLine"]["padding"], 0);
    assert_eq!(parsed["statusLine"]["refreshInterval"], 10);
    assert_eq!(parsed["statusLine"]["_rimz_wrapped"]["refreshInterval"], 10);
    let root = read_json_object("claude", &path).unwrap();
    assert_eq!(
        wrapped_command(&root, &STATUS_LINE).as_deref(),
        Some("npx -y ccstatusline@latest")
    );
    MANAGED_SOURCE.uninstall_from(&path).unwrap();
    let restored: Value = serde_json::from_slice(&std::fs::read(&path).unwrap()).unwrap();
    assert_eq!(
        restored["statusLine"]["command"],
        "npx -y ccstatusline@latest"
    );
    assert_eq!(restored["statusLine"]["refreshInterval"], 10);
    assert!(restored["statusLine"].get("_rimz_managed").is_none());

    // A bare-string statusline is captured whole the same way and restored.
    std::fs::write(&path, r#"{ "statusLine": "echo hi" }"#).unwrap();
    MANAGED_SOURCE.install_into(&path).unwrap();
    let parsed: Value = serde_json::from_slice(&std::fs::read(&path).unwrap()).unwrap();
    assert_eq!(parsed["statusLine"]["_rimz_wrapped"], "echo hi");
    let root = read_json_object("claude", &path).unwrap();
    assert_eq!(
        wrapped_command(&root, &STATUS_LINE).as_deref(),
        Some("echo hi")
    );
    MANAGED_SOURCE.uninstall_from(&path).unwrap();
    let restored: Value = serde_json::from_slice(&std::fs::read(&path).unwrap()).unwrap();
    assert_eq!(restored["statusLine"], "echo hi");
}

#[test]
fn reinstall_does_not_double_wrap() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("settings.json");
    std::fs::write(
        &path,
        r#"{ "statusLine": { "type": "command", "command": "user-line" } }"#,
    )
    .unwrap();
    MANAGED_SOURCE.install_into(&path).unwrap();
    let first = std::fs::read_to_string(&path).unwrap();
    MANAGED_SOURCE.install_into(&path).unwrap();
    let second = std::fs::read_to_string(&path).unwrap();
    assert_eq!(first, second, "re-install must be byte-identical");
    let parsed: Value = serde_json::from_str(&second).unwrap();
    // Still the user's command, not a nested RimZ wrapper.
    assert_eq!(
        parsed["statusLine"]["_rimz_wrapped"]["command"],
        "user-line"
    );
    assert!(
        parsed["statusLine"]["_rimz_wrapped"]
            .get("_rimz_wrapped")
            .is_none()
    );
}

#[test]
fn recursive_status_line_wrap_is_repaired_on_install_and_dropped_on_uninstall() {
    // A `_rimz_wrapped` that itself holds the RimZ command is a recursive wrap
    // (a prior bug's residue): never a user command. Install discards the inner
    // command but keeps the sibling rendering options; uninstall restores
    // nothing rather than re-installing RimZ's own command.
    let dir = tempfile::tempdir().unwrap();
    let recursive = |extra: serde_json::Value| {
        let mut wrapped = serde_json::Map::new();
        wrapped.insert("type".into(), json!("command"));
        wrapped.insert("command".into(), json!(STATUS_LINE_COMMAND));
        let mut managed = wrapped.clone();
        if let Some(obj) = extra.as_object() {
            for (k, v) in obj {
                wrapped.insert(k.clone(), v.clone());
                managed.insert(k.clone(), v.clone());
            }
        }
        managed.insert("_rimz_managed".into(), json!(true));
        managed.insert("_rimz_wrapped".into(), Value::Object(wrapped));
        json!({ "statusLine": managed })
    };

    let install_path = dir.path().join("install.json");
    std::fs::write(
        &install_path,
        serde_json::to_string(&recursive(json!({ "padding": 0, "refreshInterval": 10 }))).unwrap(),
    )
    .unwrap();
    MANAGED_SOURCE.install_into(&install_path).unwrap();
    let parsed: Value = serde_json::from_slice(&std::fs::read(&install_path).unwrap()).unwrap();
    assert_eq!(parsed["statusLine"]["command"], STATUS_LINE_COMMAND);
    assert!(
        parsed["statusLine"].get("_rimz_wrapped").is_none(),
        "a RimZ statusline command is not a user command to wrap"
    );
    assert_eq!(parsed["statusLine"]["padding"], 0);
    assert_eq!(parsed["statusLine"]["refreshInterval"], 10);

    let uninstall_path = dir.path().join("uninstall.json");
    std::fs::write(
        &uninstall_path,
        serde_json::to_string(&recursive(json!({}))).unwrap(),
    )
    .unwrap();
    MANAGED_SOURCE.uninstall_from(&uninstall_path).unwrap();
    let parsed: Value = serde_json::from_slice(&std::fs::read(&uninstall_path).unwrap()).unwrap();
    assert!(
        parsed.get("statusLine").is_none(),
        "uninstall must not restore RimZ's own statusline command"
    );
}

#[test]
fn uninstall_removes_status_line_when_none_existed() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("settings.json");
    MANAGED_SOURCE.install_into(&path).unwrap();
    MANAGED_SOURCE.uninstall_from(&path).unwrap();
    let parsed: Value = serde_json::from_slice(&std::fs::read(&path).unwrap()).unwrap();
    assert!(
        parsed.get("statusLine").is_none(),
        "a RimZ-added statusLine is removed on uninstall"
    );
}

#[test]
fn classify_status_line_change_reports_each_case() {
    let none = Map::new();
    assert_eq!(
        classify(&none, &STATUS_LINE).expect("Claude wraps every statusline shape"),
        StatusLineChange::Added
    );

    let user: Map<String, Value> = serde_json::from_str(
        r#"{ "statusLine": { "type": "command", "command": "npx ccstatusline" } }"#,
    )
    .unwrap();
    assert_eq!(
        classify(&user, &STATUS_LINE).expect("Claude wraps every statusline shape"),
        StatusLineChange::Wrapping {
            original: "npx ccstatusline".to_owned()
        }
    );

    let mut managed = Map::new();
    upsert(&mut managed, &STATUS_LINE);
    assert_eq!(
        classify(&managed, &STATUS_LINE).expect("Claude wraps every statusline shape"),
        StatusLineChange::Unchanged
    );
}
