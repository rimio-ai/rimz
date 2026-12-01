//! Out-of-process integration tests for `rimz hooks feed`. Each test spawns a
//! real `rimz` binary; XDG roots are scoped under a tempdir so state and
//! runtime files don't escape.

use std::io::Write as _;
use std::process::{Command, Output, Stdio};
use std::time::{Duration, Instant};

use jiff::Timestamp;
use md5::{Digest as _, Md5};
use prost::Message;
use rusqlite::Connection;
use serde_json::{Value, json};
use sha2::Sha256;

use crate::common::{
    Env, claude_pre_tool_use_payload, codex_appserver_stub, codex_permission_payload,
    codex_pre_tool_use_payload, permission_payload, pi_tool_call_payload, tmux_pane,
};

mod drain;
mod minimax;
mod opencode;
mod raised;

#[cfg(target_os = "linux")]
#[test]
fn hermes_hook_attributes_only_a_hermes_parent() {
    use std::io::{BufRead as _, BufReader};

    for comm in ["hermes", "python3"] {
        let env = Env::new();
        env.record(&env.project_root);
        let payload = env.home_root.join("hook.json");
        std::fs::write(&payload, json!({"hook_event_name":"on_session_start","session_id":"parent","cwd":env.project_root,"extra":{}}).to_string()).unwrap();
        let base = env.rimz();
        let mut command = Command::new("sh");
        for (key, value) in base.get_envs() {
            match value {
                Some(value) => {
                    command.env(key, value);
                }
                None => {
                    command.env_remove(key);
                }
            }
        }
        let mut parent = command
            .current_dir(&env.project_root)
            .env_remove("RIMZ_AGENT_PID")
            .args(["-c", "printf '%s' \"$1\" > /proc/$$/comm; \"$2\" hooks feed --source hermes < \"$3\" || exit; echo ready; read release", "hermes-parent", comm])
            .arg(env.rimz_bin())
            .arg(payload)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn().unwrap();
        let mut line = String::new();
        BufReader::new(parent.stdout.take().unwrap())
            .read_line(&mut line)
            .unwrap();
        assert_eq!(line.trim(), "ready");
        let drain = env
            .rimz()
            .args(["hooks", "drain", "--project-root"])
            .arg(&env.project_root)
            .arg("--once")
            .output()
            .unwrap();
        assert!(drain.status.success(), "{drain:?}");
        let snapshot = env.store().snapshot().unwrap();
        let agent = snapshot
            .agents
            .iter()
            .find(|agent| agent.agent_id.as_str() == "parent")
            .unwrap();
        let owner_pid = agent.runtime_owner.as_ref().map(|owner| owner.pid);
        let parent_pid = parent.id();
        parent
            .stdin
            .take()
            .unwrap()
            .write_all(b"release\n")
            .unwrap();
        let output = parent.wait_with_output().unwrap();
        assert!(output.status.success(), "{output:?}");
        assert_eq!(owner_pid, (comm == "hermes").then_some(parent_pid));
    }
}

#[cfg(target_os = "linux")]
#[test]
fn claude_hook_without_agent_pid_ignores_foreign_domain_agent_ancestor() {
    use std::io::{BufRead as _, BufReader};

    let env = Env::new();
    env.record(&env.project_root);
    let foreign = tempfile::tempdir().unwrap();
    let payload = env.home_root.join("hook.json");
    std::fs::write(
        &payload,
        json!({
            "hook_event_name": "SessionStart",
            "session_id": "sess-foreign",
            "cwd": env.project_root,
            "source": "startup"
        })
        .to_string(),
    )
    .unwrap();

    let base = env.rimz();
    let mut command = Command::new("sh");
    for (key, value) in base.get_envs() {
        match value {
            Some(value) => {
                command.env(key, value);
            }
            None => {
                command.env_remove(key);
            }
        }
    }
    let child_home = env.home_root.display().to_string();
    let child_rimz_home = env.rimz_home().display().to_string();
    let child_runtime = env.runtime_root.display().to_string();
    let mut parent = command
        .current_dir(&env.project_root)
        .env_remove("RIMZ_AGENT_PID")
        .env("HOME", foreign.path())
        .env("RIMZ_HOME", foreign.path().join(".rimz"))
        .env("XDG_RUNTIME_DIR", foreign.path().join("runtime"))
        .env("RIMZ_AGENT_NAME", "grand-trace")
        .env("RIMZ_AGENT_ROLE", "triager")
        .env("RIMZ_AGENT_MODEL", "Opus")
        .env("RIMZ_AGENT_EFFORT", "high")
        .args([
            "-c",
            "printf '%s' \"$1\" > /proc/$$/comm; \
             env -u RIMZ_AGENT_NAME -u RIMZ_AGENT_ROLE -u RIMZ_AGENT_MODEL -u RIMZ_AGENT_EFFORT \
               HOME=\"$2\" RIMZ_HOME=\"$3\" XDG_RUNTIME_DIR=\"$4\" \
               \"$5\" hooks feed --source claude < \"$6\" || exit; \
             echo ready; read release",
            "claude-parent",
            "claude",
            &child_home,
            &child_rimz_home,
            &child_runtime,
        ])
        .arg(env.rimz_bin())
        .arg(payload)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    let mut line = String::new();
    BufReader::new(parent.stdout.take().unwrap())
        .read_line(&mut line)
        .unwrap();
    assert_eq!(line.trim(), "ready");
    let drain = env
        .rimz()
        .args(["hooks", "drain", "--project-root"])
        .arg(&env.project_root)
        .arg("--once")
        .output()
        .unwrap();
    assert!(drain.status.success(), "{drain:?}");
    let snapshot = env.store().snapshot().unwrap();
    let agent = snapshot
        .agents
        .iter()
        .find(|agent| agent.agent_id.as_str() == "sess-foreign")
        .unwrap();
    parent
        .stdin
        .take()
        .unwrap()
        .write_all(b"release\n")
        .unwrap();
    let output = parent.wait_with_output().unwrap();
    assert!(output.status.success(), "{output:?}");
    assert_eq!(agent.runtime_owner, None);
    assert_ne!(agent.name.as_deref(), Some("grand-trace"));
    assert_eq!(agent.role, None);
    assert_eq!(agent.model, None);
    assert_eq!(agent.effort, None);
}

#[cfg(target_os = "linux")]
#[test]
fn claude_hook_without_agent_pid_ignores_same_domain_other_room_agent_ancestor() {
    use std::io::{BufRead as _, BufReader};

    let env = Env::new();
    env.record(&env.project_root);
    let room_b = env.home_root.join("room-b");
    env.write_config(&room_b, "");
    env.record(&room_b);
    let payload = env.home_root.join("hook.json");
    std::fs::write(
        &payload,
        json!({
            "hook_event_name": "SessionStart",
            "session_id": "sess-room-b",
            "cwd": room_b,
            "source": "startup"
        })
        .to_string(),
    )
    .unwrap();

    let base = env.rimz();
    let mut command = Command::new("sh");
    for (key, value) in base.get_envs() {
        match value {
            Some(value) => {
                command.env(key, value);
            }
            None => {
                command.env_remove(key);
            }
        }
    }
    let mut parent = command
        .current_dir(&env.project_root)
        .env_remove("RIMZ_AGENT_PID")
        .envs(rimz::workspace::pin_env(&env.workspace_id, &env.project_root))
        .env("RIMZ_AGENT_NAME", "grand-trace")
        .env("RIMZ_AGENT_ROLE", "triager")
        .env("RIMZ_AGENT_MODEL", "Opus")
        .env("RIMZ_AGENT_EFFORT", "high")
        .args([
            "-c",
            "printf '%s' \"$1\" > /proc/$$/comm; \
             sh -c 'cd \"$1\" && exec env -u RIMZ_WORKSPACE_ID -u RIMZ_PROJECT_ROOT -u RIMZ_AGENT_NAME -u RIMZ_AGENT_ROLE -u RIMZ_AGENT_MODEL -u RIMZ_AGENT_EFFORT \"$2\" hooks feed --source claude < \"$3\"' _ \"$2\" \"$3\" \"$4\" || exit; \
             echo ready; read release",
            "claude-parent",
            "claude",
        ])
        .arg(&room_b)
        .arg(env.rimz_bin())
        .arg(payload)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    let mut line = String::new();
    BufReader::new(parent.stdout.take().unwrap())
        .read_line(&mut line)
        .unwrap();
    assert_eq!(line.trim(), "ready");
    let drain = env
        .rimz()
        .args(["hooks", "drain", "--project-root"])
        .arg(&room_b)
        .arg("--once")
        .output()
        .unwrap();
    assert!(drain.status.success(), "{drain:?}");
    let snapshot = env.store_for(&room_b).snapshot().unwrap();
    let agent = snapshot
        .agents
        .iter()
        .find(|agent| agent.agent_id.as_str() == "sess-room-b")
        .unwrap();
    parent
        .stdin
        .take()
        .unwrap()
        .write_all(b"release\n")
        .unwrap();
    let output = parent.wait_with_output().unwrap();
    assert!(output.status.success(), "{output:?}");
    assert_eq!(agent.runtime_owner, None);
    assert_ne!(agent.name.as_deref(), Some("grand-trace"));
    assert_eq!(agent.role, None);
    assert_eq!(agent.model, None);
    assert_eq!(agent.effort, None);
}

#[test]
fn hermes_child_stop_for_an_unknown_session_does_not_create_a_row() {
    let env = Env::new();
    env.record(&env.project_root);
    for (event, extra) in [
        ("on_session_start", json!({})),
        (
            "subagent_stop",
            json!({"child_session_id":"unknown","child_status":"completed"}),
        ),
        (
            "subagent_start",
            json!({"child_session_id":"child","child_goal":"task"}),
        ),
        (
            "subagent_stop",
            json!({"child_session_id":"child","child_status":"completed"}),
        ),
    ] {
        let output = env.run_hook("hermes", &json!({"hook_event_name":event,"session_id":"parent","cwd":env.project_root,"extra":extra}).to_string());
        assert_hook_succeeded_neutral("hermes", output);
    }
    let snapshot = env.snapshot_json_with_panes(&[tmux_pane("%1", "hermes", &env.project_root)]);
    let rows = snapshot["agents"].as_array().unwrap();
    assert_eq!(rows.len(), 2, "{snapshot}");
    assert!(
        rows.iter()
            .any(|row| row["agent_id"] == "child" && row["status"] == "success"),
        "{snapshot}"
    );
    assert!(
        !rows.iter().any(|row| row["agent_id"] == "unknown"),
        "{snapshot}"
    );
}

#[test]
fn hermes_install_is_xdg_independent_and_blocked_detection_keeps_other_agents() {
    use std::os::unix::fs::PermissionsExt;

    let env = Env::new();
    let home = env.home_root.join("hermes-home");
    let bin = env.home_root.join("hermes-bin");
    std::fs::create_dir_all(&bin).unwrap();
    let stub = bin.join("hermes");
    std::fs::write(&stub, "#!/bin/sh\necho 'Hermes Agent v0.21.9'\n").unwrap();
    std::fs::set_permissions(&stub, std::fs::Permissions::from_mode(0o755)).unwrap();
    let other = bin.join("claude");
    std::fs::write(&other, "#!/bin/sh\necho '2.1.0 (Claude Code)'\n").unwrap();
    std::fs::set_permissions(&other, std::fs::Permissions::from_mode(0o755)).unwrap();
    // Only the stubs: a host agent CLI on PATH would hide a detection that finds nothing.
    let path = bin.display().to_string();
    let old = env
        .rimz()
        .env("PATH", &path)
        .env("HERMES_HOME", &home)
        .args(["hooks", "install", "hermes"])
        .output()
        .unwrap();
    assert!(!old.status.success());
    assert!(
        String::from_utf8_lossy(&old.stderr).contains("older than 0.22.2"),
        "{old:?}"
    );
    let detected = env
        .rimz()
        .env("PATH", &path)
        .env("HERMES_HOME", &home)
        .args(["hooks", "install", "--dry-run"])
        .output()
        .unwrap();
    assert!(detected.status.success(), "{detected:?}");
    assert!(
        String::from_utf8_lossy(&detected.stdout).contains("claude"),
        "{detected:?}"
    );
    assert!(!home.join("config.yaml").exists());
    std::fs::write(&stub, "#!/bin/sh\necho 'Hermes Agent v0.22.2'\n").unwrap();
    let install = env
        .rimz()
        .env("PATH", &path)
        .env("HERMES_HOME", &home)
        .env_remove("XDG_CONFIG_HOME")
        .args(["hooks", "install", "hermes"])
        .output()
        .unwrap();
    assert!(install.status.success(), "{install:?}");
    assert!(home.join("config.yaml").exists());
    let after = env
        .rimz()
        .env("PATH", &path)
        .env("HERMES_HOME", &home)
        .env("XDG_CONFIG_HOME", env.home_root.join(".config"))
        .args(["hooks", "install", "hermes"])
        .output()
        .unwrap();
    assert!(after.status.success(), "{after:?}");
    assert!(
        String::from_utf8_lossy(&after.stdout).contains("hooks up to date"),
        "{after:?}"
    );
    assert!(
        String::from_utf8_lossy(&after.stdout).contains("launch hermes in a terminal"),
        "{after:?}"
    );
}

#[test]
fn failed_hook_feed_records_one_machine_diagnostic_without_changing_exit() {
    let env = Env::new();
    env.record(&env.project_root);
    let output = env.run_hook("copilot", "{malformed");
    assert_eq!(output.status.code(), Some(1), "{output:?}");
    assert!(output.stdout.is_empty());
    let path = env.rimz_home().join("logs/hook-feed.log.jsonl");
    assert!(
        path.exists(),
        "failed hook feed must retain diagnostic evidence"
    );
    let contents = std::fs::read_to_string(path).unwrap();
    let records: Vec<Value> = contents
        .lines()
        .map(|line| serde_json::from_str(line).unwrap())
        .collect();
    assert_eq!(records.len(), 1, "{contents}");
    assert_eq!(records[0]["source"], "copilot");
    assert!(records[0].get("event").is_some_and(Value::is_null));
    assert!(
        records[0]["at"]
            .as_str()
            .unwrap()
            .parse::<Timestamp>()
            .is_ok()
    );
    let error = records[0]["error"].as_str().unwrap();
    assert!(error.contains("parsing hook payload"), "{error}");
    assert!(error.contains("key must be a string"), "{error}");
}

#[test]
fn claude_owned_hook_drift_is_reported_as_refreshed() {
    let env = Env::new();
    env.install_agent_hooks("claude");
    let path = env.home_root.join(".claude/settings.json");
    let mut settings: Value = serde_json::from_slice(&std::fs::read(&path).unwrap()).unwrap();
    settings["hooks"]["Stop"][0]["hooks"][0]["timeout"] = json!(999);
    std::fs::write(&path, settings.to_string()).unwrap();
    let output = env
        .rimz()
        .args(["hooks", "install", "claude"])
        .output()
        .unwrap();
    assert!(output.status.success(), "{output:?}");
    let stdout = String::from_utf8_lossy(&output.stdout);
    assert!(stdout.contains("refreshed"), "{stdout}");
    let output = env
        .rimz()
        .args(["hooks", "install", "claude"])
        .output()
        .unwrap();
    assert!(output.status.success(), "{output:?}");
    assert!(String::from_utf8_lossy(&output.stdout).contains("hooks up to date"));
}

#[test]
fn copilot_stale_managed_hooks_are_reported_as_refreshed() {
    let env = Env::new();
    env.install_agent_hooks("copilot");
    let hooks = env.home_root.join(".copilot/hooks/rimz.json");
    let current = std::fs::read_to_string(&hooks).unwrap();
    std::fs::write(&hooks, format!("{current}\n")).unwrap();
    let output = env
        .rimz()
        .args(["hooks", "install", "copilot"])
        .output()
        .unwrap();
    assert!(output.status.success(), "{output:?}");
    let stdout = String::from_utf8_lossy(&output.stdout);
    assert!(stdout.contains("refreshed"), "{stdout}");
    assert_eq!(std::fs::read_to_string(&hooks).unwrap(), current);
    let output = env
        .rimz()
        .args(["hooks", "install", "copilot"])
        .output()
        .unwrap();
    assert!(output.status.success(), "{output:?}");
    assert!(String::from_utf8_lossy(&output.stdout).contains("hooks up to date"));
}

#[test]
fn hook_outside_a_room_ignores_the_event() {
    for (source, event, reply) in [("claude", "Stop", ""), ("cursor", "sessionStart", "{}\n")] {
        let env = Env::new();
        let payload = json!({
            "hook_event_name": event,
            "session_id": "outside-room",
            "conversation_id": "outside-room"
        });
        let output = env.run_hook(source, &payload.to_string());
        assert!(output.status.success(), "{source}: {output:?}");
        assert_eq!(String::from_utf8_lossy(&output.stdout), reply);
        let stderr = String::from_utf8_lossy(&output.stderr);
        assert!(
            stderr.contains(&format!(
                "rimz hooks feed: no room at {}; ignoring {event} (run `rimz start` there)",
                crate::common::canonical(&env.project_root).display()
            )),
            "{source}: {stderr}"
        );
        assert_eq!(stderr.lines().count(), 1, "{source}: {stderr}");
        let ws = env.rimz_home().join("ws");
        assert!(!ws.exists() || std::fs::read_dir(ws).unwrap().next().is_none());
    }
}

#[test]
fn hook_with_an_unreadable_room_record_ignores_the_event() {
    let env = Env::new();
    let state = env.state_path_for(&env.project_root);
    std::fs::create_dir_all(&state.root).unwrap();
    std::fs::write(&state.workspace_record, "not JSON").unwrap();
    let payload = json!({"hook_event_name": "Stop", "session_id": "outside-room"});
    let output = env.run_hook("claude", &payload.to_string());
    assert!(output.status.success(), "{output:?}");
    assert!(output.stdout.is_empty());
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(stderr.contains("rimz hooks feed: no room at"), "{stderr}");
    assert_eq!(stderr.lines().count(), 1, "{stderr}");
    assert_eq!(std::fs::read(&state.workspace_record).unwrap(), b"not JSON");
    assert!(!state.events_log.exists());
}

#[test]
fn statusline_outside_a_room_creates_no_locks() {
    let env = Env::new();
    let payload = json!({
        "session_id": "outside-room",
        "model": {"id": "claude-sonnet-4-5"},
        "context_window": {"context_window_size": 200_000}
    });
    let output = env.run_statusline_feed("claude", &payload.to_string());
    assert!(output.status.success(), "{output:?}");
    let ws = env.rimz_home().join("ws");
    assert!(!ws.exists() || std::fs::read_dir(ws).unwrap().next().is_none());
}

#[test]
fn detected_dry_run_probes_each_cli_version_once() {
    let env = Env::new();
    let bin = env.home_root.join("qoder-bin");
    std::fs::create_dir_all(&bin).unwrap();
    let stub = bin.join("qodercli");
    let log = env.home_root.join("qoder-probes");
    std::fs::write(
        &stub,
        format!(
            "#!/bin/sh\necho probe >> '{}'\necho 'qodercli 1.1.72'\n",
            log.display()
        ),
    )
    .unwrap();
    std::fs::set_permissions(
        &stub,
        <std::fs::Permissions as std::os::unix::fs::PermissionsExt>::from_mode(0o755),
    )
    .unwrap();
    let search_path = std::env::join_paths(std::iter::once(bin).chain(std::env::split_paths(
        &std::env::var_os("PATH").unwrap_or_default(),
    )))
    .unwrap();
    let output = env
        .rimz()
        .args(["hooks", "install", "--dry-run"])
        .env("PATH", search_path)
        .output()
        .unwrap();
    assert!(output.status.success(), "{output:?}");
    assert!(
        String::from_utf8_lossy(&output.stdout).contains("qoder"),
        "{output:?}"
    );
    assert_eq!(std::fs::read_to_string(&log).unwrap().lines().count(), 1);
}

#[test]
fn qoder_version_gate_and_config_root_work_under_both_pane_envs() {
    let env = Env::new();
    let bin = env.home_root.join("qoder-bin");
    std::fs::create_dir_all(&bin).unwrap();
    let stub = bin.join("qodercli");
    let search_path = format!(
        "{}:{}",
        bin.display(),
        std::env::var("PATH").unwrap_or_default()
    );
    let version = |value: &str| {
        std::fs::write(&stub, format!("#!/bin/sh\necho 'qodercli {value}'\n")).unwrap();
        std::fs::set_permissions(
            &stub,
            <std::fs::Permissions as std::os::unix::fs::PermissionsExt>::from_mode(0o755),
        )
        .unwrap();
    };
    let config = env.home_root.join("selected-qoder");
    let install = || {
        env.rimz()
            .args(["hooks", "install", "qoder"])
            .env("PATH", &search_path)
            .env("QODER_CONFIG_DIR", &config)
            .env_remove("XDG_CONFIG_HOME")
            .output()
            .unwrap()
    };
    version("1.1.71");
    let old = install();
    assert!(!old.status.success());
    assert!(
        String::from_utf8_lossy(&old.stderr).contains("1.1.72"),
        "{old:?}"
    );
    assert!(!config.exists());
    version("1.1.72");
    let installed = install();
    assert!(installed.status.success(), "{installed:?}");
    assert!(config.join("settings.json").exists());
    let definition = rimz::agents::definition_by_kind("qoder").unwrap();
    for pinned in [false, true] {
        let mut login_env = std::collections::BTreeMap::from([
            ("HOME".into(), env.home_root.display().to_string()),
            ("QODER_CONFIG_DIR".into(), config.display().to_string()),
        ]);
        if pinned {
            login_env.insert(
                "XDG_CONFIG_HOME".into(),
                env.home_root.join(".config").display().to_string(),
            );
        }
        assert!(definition.hooks_installed(&login_env), "pinned={pinned}");
    }
    for (event, payload) in [
        ("PermissionRequest", json!({"tool_name":"Bash"})),
        ("PermissionRequest", Value::Null),
        ("unknown", json!({})),
    ] {
        let mut command = env.hook_command("qoder");
        command.args(["--event", event]);
        let output = env
            .spawn_payload(command, &payload.to_string())
            .wait_with_output()
            .unwrap();
        assert!(output.status.success(), "{output:?}");
        insta::allow_duplicates! {
            insta::assert_snapshot!(String::from_utf8(output.stdout).unwrap(), @"");
        }
    }
}

fn permission_cases() -> [(&'static str, String); 2] {
    [
        ("claude", permission_payload("Bash")),
        ("codex", codex_permission_payload()),
    ]
}

fn assert_hook_succeeded_neutral(source: &str, output: Output) {
    assert!(
        output.status.success(),
        "{source} hook stderr: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    assert!(
        output.stdout.is_empty(),
        "{source} neutral stdout must stay empty, got: {:?}",
        String::from_utf8_lossy(&output.stdout)
    );
}

fn lifecycle_event_count(env: &Env) -> usize {
    env.read_events()
        .iter()
        .filter(|event| event.method == "agent.lifecycle")
        .count()
}

fn run_claude_lifecycle(env: &Env, payload: Value) {
    let payload = serde_json::to_string(&payload).expect("payload");
    let mut command = env.hook_command("claude");
    command
        .env("RIMZ_WORKSPACE_ID", env.workspace_id.as_str())
        .env("RIMZ_PROJECT_ROOT", &env.project_root);
    let output = env
        .spawn_payload(command, &payload)
        .wait_with_output()
        .expect("wait Claude hook");
    env.drain_hooks();
    assert!(
        output.status.success(),
        "stderr: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    assert!(output.stdout.is_empty(), "lifecycle hook is silent");
}

#[test]
fn kiro_global_hook_install_gates_version_reclaims_legacy_and_routes_neutrally() {
    let env = Env::new();
    env.record(&env.project_root);
    let path = env.agent_config_path("kiro");
    let bin = env.home_root.join("kiro-bin");
    std::fs::create_dir_all(&bin).expect("mkdir Kiro stub dir");
    let search_path = format!(
        "{}:{}",
        bin.display(),
        std::env::var("PATH").unwrap_or_default()
    );
    let stub_version = |version: &str| {
        let stub = bin.join("kiro-cli");
        std::fs::write(&stub, format!("#!/bin/sh\necho 'kiro-cli {version}'\n"))
            .expect("write Kiro stub");
        std::fs::set_permissions(
            &stub,
            <std::fs::Permissions as std::os::unix::fs::PermissionsExt>::from_mode(0o755),
        )
        .expect("chmod Kiro stub");
    };
    let install = || {
        env.rimz()
            .args(["hooks", "install", "kiro"])
            .env("PATH", &search_path)
            .output()
            .expect("spawn Kiro install")
    };

    stub_version("2.30.0");
    let out = install();
    assert!(!out.status.success(), "pre-2.31 install must refuse");
    assert!(
        String::from_utf8_lossy(&out.stderr).contains("upgrade to 2.31.0 or later"),
        "stderr names the minimum release: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    assert!(!path.exists(), "refused install must not write config");

    let claude = bin.join("claude");
    std::fs::write(&claude, "#!/bin/sh\nexit 0\n").expect("write Claude stub");
    std::fs::set_permissions(
        &claude,
        <std::fs::Permissions as std::os::unix::fs::PermissionsExt>::from_mode(0o755),
    )
    .expect("chmod Claude stub");
    let detected = env
        .rimz()
        .args(["hooks", "install", "--dry-run"])
        .env("PATH", &search_path)
        .output()
        .expect("spawn detected dry run");
    assert!(
        detected.status.success(),
        "an old Kiro CLI must not block detected installs: {detected:?}"
    );
    let preview = String::from_utf8_lossy(&detected.stdout);
    assert!(
        preview.contains("claude") && !preview.contains("kiro"),
        "{preview}"
    );
    std::fs::remove_file(&claude).expect("remove Claude stub");

    std::fs::create_dir_all(path.parent().expect("hook parent")).expect("mkdir hook parent");
    std::fs::write(
        &path,
        r#"{"version":"v1","hooks":[{"action":{"command":"/old/rimz hooks feed --source kiro --event Stop"}}]}"#,
    )
    .expect("write legacy hook");
    stub_version("2.31.0");
    let out = install();
    assert!(
        out.status.success(),
        "Kiro install stderr: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    assert!(env.agent_hooks_installed("kiro"));
    let installed: Value =
        serde_json::from_slice(&std::fs::read(&path).expect("read Kiro hooks")).expect("JSON");
    let hooks = installed["hooks"].as_array().expect("hook list");
    assert_eq!(hooks.len(), 5);
    assert!(
        hooks
            .iter()
            .all(|hook| hook["action"]["command"] == "rimz hooks feed --source kiro || true")
    );

    let run = |payload: Value| {
        let output = env.run_installed_hook("kiro", &payload.to_string());
        assert_hook_succeeded_neutral("kiro", output);
    };
    let session = "sess_33333333-3333-4333-8333-333333333333";
    run(json!({
        "hook_event_name": "SessionStart",
        "session_id": session,
        "cwd": env.project_root
    }));
    run(json!({
        "hook_event_name": "UserPromptSubmit",
        "session_id": session,
        "cwd": env.project_root,
        "prompt": "inspect the durable branch"
    }));
    assert_eq!(env.snapshot_json()["agents"][0]["status"], "running");
    run(json!({
        "hook_event_name": "PostToolUse",
        "session_id": session,
        "cwd": env.project_root,
        "tool_name": "fs_write",
        "tool_response": "ok"
    }));
    run(json!({
        "hook_event_name": "Stop",
        "session_id": session,
        "cwd": env.project_root
    }));
    let settled = env.snapshot_json();
    assert_eq!(settled["agents"][0]["kind"], "kiro");
    assert_eq!(settled["agents"][0]["status"], "success");

    let out = env
        .rimz()
        .args(["hooks", "uninstall", "kiro"])
        .output()
        .expect("spawn Kiro uninstall");
    assert!(
        out.status.success(),
        "Kiro uninstall stderr: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    assert!(!path.exists(), "managed hook file should be removed");
}

#[test]
fn grok_global_hooks_preserve_user_config_and_route_camelcase_events_neutrally() {
    let env = Env::new();
    env.record(&env.project_root);
    let path = env.agent_config_path("grok");
    std::fs::create_dir_all(path.parent().expect("Grok hooks parent"))
        .expect("mkdir Grok hooks parent");
    std::fs::write(
        &path,
        r#"{"theme":"user-theme","hooks":{"Custom":[{"command":"user-hook"}],"SessionStart":[{"_rimz_managed":true,"hooks":[{"type":"command","command":"RIMZ_AGENT_PID=$PPID exec rimz hooks feed --source grok","timeout":4}]}]}}"#,
    )
    .expect("write user Grok hooks");

    env.install_agent_hooks("grok");
    assert!(env.agent_hooks_installed("grok"));
    let installed_bytes = std::fs::read(&path).expect("read Grok hooks");
    let installed: Value = serde_json::from_slice(&installed_bytes).expect("JSON");
    assert_eq!(installed["theme"], "user-theme");
    assert_eq!(installed["hooks"]["Custom"][0]["command"], "user-hook");
    assert!(installed["hooks"].get("PreToolUse").is_none());
    assert_eq!(
        installed["hooks"]["SessionStart"][0]["hooks"][0]["timeout"],
        4
    );
    let managed_commands = installed["hooks"]
        .as_object()
        .unwrap()
        .values()
        .filter_map(Value::as_array)
        .flatten()
        .filter(|entry| entry["_rimz_managed"] == true)
        .map(|entry| entry["hooks"][0]["command"].as_str().unwrap())
        .collect::<Vec<_>>();
    assert_eq!(managed_commands.len(), 13);
    assert!(
        managed_commands
            .iter()
            .all(|command| *command == "rimz hooks feed --source grok" && !command.contains('$'))
    );
    env.install_agent_hooks("grok");
    assert_eq!(std::fs::read(&path).unwrap(), installed_bytes);

    let run = |payload: Value| {
        let output = env.run_installed_hook("grok", &payload.to_string());
        assert_hook_succeeded_neutral("grok", output);
    };
    run(json!({
        "hookEventName": "session_start",
        "sessionId": "session-grok-1",
        "cwd": env.project_root,
        "source": "new"
    }));
    run(json!({
        "hookEventName": "user_prompt_submit",
        "sessionId": "session-grok-1",
        "prompt": "inspect the durable branch"
    }));
    run(json!({
        "hookEventName": "notification",
        "sessionId": "session-grok-1",
        "notificationType": "permission_prompt",
        "message": "Plan approval requested"
    }));
    let waiting = env.snapshot_json();
    assert_eq!(waiting["agents"][0]["kind"], "grok");
    assert_eq!(waiting["agents"][0]["status"], "waiting");
    assert_eq!(waiting["agents"][0]["open_ask"]["kind"], "plan_approval");

    run(json!({
        "hookEventName": "post_tool_use",
        "sessionId": "session-grok-1",
        "toolName": "apply_patch",
        "toolUseId": "tool-1"
    }));
    run(json!({
        "hookEventName": "stop",
        "sessionId": "session-grok-1",
        "reason": "end_turn"
    }));
    assert_eq!(env.snapshot_json()["agents"][0]["status"], "success");
    run(json!({
        "hookEventName": "session_end",
        "sessionId": "session-grok-1"
    }));
    assert_eq!(env.snapshot_json()["agents"].as_array().unwrap().len(), 0);

    let out = env
        .rimz()
        .args(["hooks", "uninstall", "grok"])
        .output()
        .expect("uninstall Grok hooks");
    assert!(
        out.status.success(),
        "Grok uninstall stderr: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    let restored: Value =
        serde_json::from_slice(&std::fs::read(path).expect("read restored hooks")).expect("JSON");
    assert_eq!(restored["theme"], "user-theme");
    assert_eq!(restored["hooks"]["Custom"][0]["command"], "user-hook");
    assert!(restored["hooks"].get("SessionStart").is_none());
}

#[test]
fn muse_managed_hooks_gate_versions_preserve_settings_and_route_root_turns_neutrally() {
    let env = Env::new();
    env.record(&env.project_root);
    let home = env.config_root().join("muse");
    let settings = home.join("settings.json");
    let hooks = home.join("rimz-hooks.json");
    let bin = env.home_root.join("muse-bin");
    std::fs::create_dir_all(&bin).unwrap();
    let search_path = format!(
        "{}:{}",
        bin.display(),
        std::env::var("PATH").unwrap_or_default()
    );
    let stub_version = |version: &str| {
        let path = bin.join("muse");
        std::fs::write(
            &path,
            format!("#!/bin/sh\necho 'Muse Code {version} ({version}-R6297.1)'\n"),
        )
        .unwrap();
        std::fs::set_permissions(
            &path,
            <std::fs::Permissions as std::os::unix::fs::PermissionsExt>::from_mode(0o755),
        )
        .unwrap();
    };
    let install = || {
        env.rimz()
            .args(["hooks", "install", "muse"])
            .env("PATH", &search_path)
            .output()
            .unwrap()
    };
    for version in ["1.4.8", "unparseable"] {
        stub_version(version);
        let output = install();
        assert!(!output.status.success(), "unsupported version must refuse");
        let stderr = String::from_utf8_lossy(&output.stderr);
        assert!(
            stderr.contains("1.4.9") && stderr.contains("update Muse"),
            "{stderr}"
        );
        assert!(!settings.exists() && !hooks.exists());
    }
    stub_version("1.4.9");
    std::fs::create_dir_all(&home).unwrap();
    std::fs::write(&settings, "{}").unwrap();
    let output = install();
    assert!(!output.status.success());
    assert!(String::from_utf8_lossy(&output.stderr).contains("schema_version"));
    // Detection must find another agent for a skipped Muse to leave a successful run.
    let claude = bin.join("claude");
    std::fs::write(&claude, "#!/bin/sh\nexit 0\n").unwrap();
    std::fs::set_permissions(
        &claude,
        <std::fs::Permissions as std::os::unix::fs::PermissionsExt>::from_mode(0o755),
    )
    .unwrap();
    let detected = env
        .rimz()
        .args(["hooks", "install", "--dry-run"])
        .env("PATH", &search_path)
        .output()
        .unwrap();
    assert!(detected.status.success(), "{detected:?}");
    assert!(!hooks.exists());
    let original = json!({"schema_version": 1, "theme":"mine", "hooks":{"Stop":[{"hooks":[{"type":"command","command":"user-hook"}]}]}});
    std::fs::write(&settings, original.to_string()).unwrap();
    let output = install();
    assert!(output.status.success(), "{output:?}");
    assert!(env.agent_hooks_installed("muse"));
    let installed = std::fs::read(&settings).unwrap();
    let catalog: Value = serde_json::from_slice(&std::fs::read(&hooks).unwrap()).unwrap();
    assert_eq!(catalog["hooks"].as_object().unwrap().len(), 10);
    assert!(install().status.success());
    assert_eq!(std::fs::read(&settings).unwrap(), installed);
    let run = |event: &str| {
        assert_hook_succeeded_neutral("muse", env.run_installed_hook("muse", &json!({
            "hook_event_name": event, "session_id":"muse-root", "turn_id":"turn", "cwd":env.project_root,
        }).to_string()));
    };
    for (session_id, native_env) in [
        (
            "reminder-child",
            vec![
                ("MUSE_SESSION_ID", "muse-root"),
                ("MUSE_THREAD_ID", "reminder-child"),
            ],
        ),
        (
            "equal-root",
            vec![
                ("MUSE_SESSION_ID", "muse-root"),
                ("MUSE_THREAD_ID", "muse-root"),
            ],
        ),
        ("absent-root", vec![]),
    ] {
        let output = env.run_installed_hook_in_pane("muse", &json!({"hook_event_name":"UserPromptSubmit", "session_id":session_id, "cwd":env.project_root}).to_string(), &native_env);
        assert_hook_succeeded_neutral("muse", output);
        let snapshot = env.snapshot_json();
        if native_env.len() == 2 && native_env[1].1 == "reminder-child" {
            assert!(
                snapshot["agents"].as_array().unwrap().is_empty(),
                "child ingress must not register"
            );
        } else {
            assert_eq!(
                snapshot["agents"].as_array().unwrap().len(),
                1,
                "root ingress must register: {native_env:?}"
            );
            assert_hook_succeeded_neutral(
                "muse",
                env.run_installed_hook(
                    "muse",
                    &json!({"hook_event_name":"SessionEnd", "session_id":session_id}).to_string(),
                ),
            );
        }
    }
    run("SessionStart");
    for sample in [
        include_str!("../../src/agents/adapters/muse/fixtures/PreToolUse.json"),
        include_str!("../../src/agents/adapters/muse/fixtures/PostToolUse.json"),
        include_str!("../../src/agents/adapters/muse/fixtures/PostToolUseFailure.json"),
    ] {
        let mut payload: Value = serde_json::from_str(sample).unwrap();
        payload["session_id"] = json!("muse-root");
        payload["cwd"] = json!(env.project_root);
        assert_hook_succeeded_neutral("muse", env.run_installed_hook("muse", &payload.to_string()));
        assert_eq!(
            env.snapshot_json()["agents"][0]["status"],
            "idle",
            "explicit user shell input must leave a resting card idle"
        );
    }
    run("UserPromptSubmit");
    assert_eq!(env.snapshot_json()["agents"][0]["status"], "running");
    run("PermissionRequest");
    assert_eq!(env.snapshot_json()["agents"][0]["status"], "waiting");
    run("PostToolUse");
    assert_eq!(env.snapshot_json()["agents"][0]["status"], "running");
    run("Interrupt");
    assert_eq!(env.snapshot_json()["agents"][0]["status"], "idle");
    for event in ["PostToolUse", "PostToolUseFailure"] {
        run(event);
        assert_eq!(
            env.snapshot_json()["agents"][0]["status"],
            "idle",
            "late {event} must not reopen the interrupted turn"
        );
    }
    run("Stop");
    assert_eq!(env.snapshot_json()["agents"][0]["status"], "success");
    run("SessionEnd");
    assert!(env.snapshot_json()["agents"].as_array().unwrap().is_empty());
    let output = env
        .rimz()
        .args(["hooks", "uninstall", "muse"])
        .output()
        .unwrap();
    assert!(output.status.success(), "{output:?}");
    assert!(!hooks.exists());
    assert_eq!(
        serde_json::from_slice::<Value>(&std::fs::read(settings).unwrap()).unwrap(),
        original
    );
}

#[test]
fn session_start_hooks_write_lifecycle_rows() {
    for (source, payload, expected_id, expected_fields) in [
        (
            "codex",
            json!({
                "hook_event_name": "SessionStart",
                "session_id": "sess-codex-01",
                "approval_policy": "ask",
                "worktree_branch": "feature-x",
            }),
            "sess-codex-01",
            vec![("worktree_branch", json!("feature-x"))],
        ),
        (
            "pi",
            json!({
                "hook_event_name": "session_start",
                "session_id": "019e9161-a5d0-791d-879e-39679acd4ded",
                "reason": "startup",
                "model": "gpt-5.5",
                "context_pct": 3,
                "context_window": 272000,
                "total_tokens": 8160,
            }),
            "019e9161-a5d0-791d-879e-39679acd4ded",
            vec![
                ("model", json!("gpt-5.5")),
                ("context_window", json!(272000)),
            ],
        ),
        (
            "claude",
            json!({
                "hook_event_name": "SessionStart",
                "session_id": "sess-claude-01",
                "permission_mode": "default",
                "worktree_branch": "feature-x",
            }),
            "sess-claude-01",
            vec![("worktree_branch", json!("feature-x"))],
        ),
    ] {
        let env = Env::new();
        env.record(&env.project_root);
        let payload = serde_json::to_string(&payload).expect("payload");
        let output = env.run_hook(source, &payload);
        assert!(
            output.status.success(),
            "{source} stderr: {}",
            String::from_utf8_lossy(&output.stderr)
        );
        assert!(
            output.stdout.is_empty(),
            "{source} lifecycle hook is silent"
        );

        let parsed = env.snapshot_json();
        let agents = parsed["agents"].as_array().expect("agents array");
        assert_eq!(agents.len(), 1, "{source} rolled up one agent: {agents:?}");
        assert_eq!(agents[0]["kind"], source);
        assert_eq!(agents[0]["agent_id"], expected_id);
        assert_eq!(agents[0]["status"], "idle");
        for (field, value) in expected_fields {
            assert_eq!(agents[0][field], value, "{source} {field}");
        }
    }
}

#[test]
fn first_subagent_hook_records_the_reserved_parent_team_seat() {
    use rimz::agents::spending::session_roles::{SessionRole, SessionRoleRecord, SubagentOwner};
    use rimz::agents::{LaunchParams, PermissionMode};
    use rimz::ids::{AgentKind, MuxName, PaneId};
    use rimz::store::writer::{
        AgentLaunchIdentity, AgentLaunchName, AgentLaunchRequest, AgentLaunchScope, LaunchLogin,
    };

    let env = Env::new();
    env.record(&env.project_root);
    let workspace = env.resolve_workspace(&env.project_root);
    let store = env.store();
    let parent = AgentLaunchIdentity {
        launch_id: None,
        kind: AgentKind::new_unchecked("codex"),
        agent_id: "launch_parent".into(),
        name: "parent".into(),
        name_explicit: true,
        launch: LaunchParams {
            profile: Some("planner".into()),
            team: Some("forge".into()),
            role: Some("coder".into()),
            ..Default::default()
        },
        run_id: None,
        prompt: None,
    };
    store
        .bind_agent_launch(
            &parent,
            &workspace.session_name,
            &env.project_root,
            &PaneId::from_parts(MuxName::Tmux, "%1"),
            None,
        )
        .unwrap();
    let kind = AgentKind::new_unchecked("claude");
    let mut run = rimz::store::run::RunRecord::new(
        workspace.workspace_id.clone(),
        kind.clone(),
        PermissionMode::Auto,
        "research".into(),
        env.project_root.clone(),
    );
    run.subagent = true;
    run.agent_id = Some("launch_child".into());
    rimz::harness::run::create(store.paths(), &run).unwrap();
    let batch = store
        .begin_agent_launch_batch(
            &[AgentLaunchRequest {
                kind: kind.clone(),
                login: LaunchLogin::Pinned(Default::default()),
                agent_id: run.agent_id.clone().unwrap(),
                name: AgentLaunchName::Explicit("lookup-child".into()),
                launch: LaunchParams {
                    profile: Some("researcher".into()),
                    parent_agent_id: Some(parent.agent_id.clone()),
                    parent_agent_kind: Some(parent.kind.clone()),
                    launch_depth: Some(1),
                    ..Default::default()
                },
                run_id: Some(run.run_id.clone()),
                prompt: None,
            }],
            AgentLaunchScope {
                session_name: workspace.session_name.clone(),
                cwd: env.project_root.clone(),
                branch: None,
                description: None,
            },
        )
        .unwrap();
    let child = batch.single_identity().unwrap();
    let reserved = store.snapshot().unwrap();
    let reserved = reserved
        .agents
        .iter()
        .find(|agent| agent.agent_id == child.agent_id)
        .unwrap();
    assert_eq!(reserved.launch_id.as_ref(), Some(&child.agent_id));
    assert_eq!(reserved.parent_agent_id.as_ref(), Some(&parent.agent_id));
    assert_eq!(reserved.parent_agent_kind.as_ref(), Some(&parent.kind));

    let mut command = env.hook_command(kind.as_str());
    command
        .env("RIMZ_AGENT_ID", child.agent_id.as_str())
        .env("RIMZ_AGENT_NAME", &child.name)
        .env("RIMZ_AGENT_PROFILE", "researcher")
        .env("RIMZ_RUN_ID", run.run_id.as_str())
        .env("TMUX_PANE", "%2");
    let output = env
        .spawn_payload(
            command,
            &json!({
                "hook_event_name": "SessionStart",
                "session_id": "child-provider-session",
                "cwd": env.project_root,
            })
            .to_string(),
        )
        .wait_with_output()
        .unwrap();
    env.drain_hooks();
    assert_hook_succeeded_neutral(kind.as_str(), output);

    let year = Timestamp::now()
        .to_zoned_datetime(jiff::tz::TimeZone::UTC)
        .year();
    let history = rimz::disk::paths::SpendingHistoryPaths::under(&env.rimz_home().join("accounts"));
    let record: SessionRoleRecord =
        serde_json::from_reader(std::fs::File::open(history.roles(year)).unwrap()).unwrap();
    assert_eq!(record.kind, kind);
    assert_eq!(record.session, "child-provider-session");
    let SessionRole::Subagent { profile, owner } = record.role else {
        panic!("the supervised child must be recorded as a subagent");
    };
    assert_eq!(profile, "researcher");
    assert_eq!(
        owner,
        Some(SubagentOwner::Team {
            team: "forge".into(),
            role: "coder".into(),
        }),
        "the first hook must resolve the reservation's parent seat"
    );
}

#[test]
fn runtime_env_context_reaches_the_root_prompt_and_never_a_side_conversation() {
    if crate::common::git::git_missing() {
        return;
    }
    let env = Env::new();
    crate::common::git::init_repo(&env.project_root);
    env.record(&env.project_root);
    let run = |payload: Value| {
        let output = env.run_installed_hook_in_pane(
            "codex",
            &payload.to_string(),
            &[
                ("TMUX_PANE", "%0"),
                (rimz::harness::launch::ENV_RUNTIME_ENV, "1"),
                ("RIMZ_TEST_HOOK_REPLY_WAIT_MS", "30000"),
            ],
        );
        assert!(
            output.status.success(),
            "{}",
            String::from_utf8_lossy(&output.stderr)
        );
        String::from_utf8(output.stdout).unwrap()
    };
    let prompt = |session: &str| {
        run(json!({
            "hook_event_name": "UserPromptSubmit",
            "session_id": session,
            "transcript_path": null,
            "prompt": "a question",
        }))
    };
    assert_eq!(
        run(json!({
            "hook_event_name": "SessionStart",
            "session_id": "codex-root",
            "source": "startup",
        })),
        ""
    );
    let reply: Value = serde_json::from_str(&prompt("codex-root")).unwrap();
    let context = reply["hookSpecificOutput"]["additionalContext"]
        .as_str()
        .unwrap();
    assert!(
        context.contains("```\n$ git status --short --branch\n## main\n$ git log -5 --oneline\n"),
        "{context}"
    );
    assert!(
        context.ends_with(" initial\n```\n</system_reminder>"),
        "{context}"
    );
    assert_eq!(
        run(json!({
            "hook_event_name": "SessionStart",
            "session_id": "codex-side",
            "source": "fork",
            "transcript_path": null,
        })),
        ""
    );
    assert_eq!(prompt("codex-side"), "", "a side conversation");
}

#[test]
fn codex_side_conversation_hooks_credit_the_host_without_becoming_an_agent() {
    for host_running in [false, true] {
        let env = Env::new();
        env.record(&env.project_root);
        let run = |payload: Value| {
            let output = env.run_installed_hook_in_pane(
                "codex",
                &payload.to_string(),
                &[("TMUX_PANE", "%0")],
            );
            assert_hook_succeeded_neutral("codex", output);
        };
        let host_clock = || {
            rimz::store::active_time::read_for_keys(&env.runtime_paths(), [("codex", "codex-root")])
                .pop()
        };
        run(json!({
            "hook_event_name": "SessionStart",
            "session_id": "codex-root",
            "source": "startup",
        }));
        if host_running {
            run(json!({
                "hook_event_name": "UserPromptSubmit",
                "session_id": "codex-root",
                "prompt": "the host turn",
            }));
        }
        let before = env.snapshot_json()["agents"].clone();
        assert_eq!(before.as_array().unwrap().len(), 1);
        assert_eq!(before[0]["agent_id"], "codex-root");
        let clock_before = host_clock();
        assert_eq!(clock_before.is_some(), host_running);
        let count = lifecycle_event_count(&env);
        for payload in [
            json!({
                "hook_event_name": "SessionStart",
                "session_id": "codex-side",
                "source": "fork",
                "transcript_path": null,
            }),
            json!({
                "hook_event_name": "UserPromptSubmit",
                "session_id": "codex-side",
                "transcript_path": null,
                "prompt": "a side question",
            }),
            json!({
                "hook_event_name": "Stop",
                "session_id": "codex-side",
                "transcript_path": null,
                "last_assistant_message": "a side answer",
            }),
        ] {
            std::thread::sleep(std::time::Duration::from_millis(20));
            run(payload);
            assert_eq!(
                lifecycle_event_count(&env),
                count + 1,
                "running={host_running}"
            );
            let agents = env.snapshot_json()["agents"].clone();
            assert_eq!(
                agents.as_array().unwrap().len(),
                1,
                "running={host_running}"
            );
            assert_eq!(agents[0]["agent_id"], "codex-root");
            assert_eq!(agents[0]["status"], before[0]["status"]);
            assert_eq!(agents[0]["task"], before[0]["task"]);
        }
        let clock = host_clock().expect("host active-time record");
        assert_eq!(clock.active, host_running);
        if host_running {
            assert!(clock.last_progress > clock_before.unwrap().last_progress);
        } else {
            assert!(clock.credited_ms > 0);
        }
        let last_activity = |agents: &Value| {
            agents[0]["last_activity"]
                .as_str()
                .expect("last_activity")
                .parse::<jiff::Timestamp>()
                .expect("timestamp")
        };
        assert!(
            last_activity(&env.snapshot_json()["agents"]) > last_activity(&before),
            "running={host_running}"
        );
    }
}

#[test]
fn claude_launch_seeds_do_not_replace_observed_identity() {
    for observe_first in [true, false] {
        let env = Env::new();
        env.record(&env.project_root);
        let transcript = env.project_root.join("identity.jsonl");
        std::fs::write(&transcript, "").unwrap();
        let hook = |event: &str,
                    model: Option<&str>,
                    effort: Option<&str>,
                    expected_model: &str,
                    expected_effort: &str| {
            let payload = json!({
                "hook_event_name": event,
                "session_id": "identity-session",
                "source": "startup",
                "model": model,
                "thinking_level": effort,
                "transcript_path": transcript,
                "tool_name": "Read",
                "tool_input": {"file_path": "src/lib.rs"},
                "tool_response": {},
                "prompt": "continue",
            });
            let mut command = env.hook_command("claude");
            command
                .env(rimz::harness::launch::ENV_AGENT_MODEL, "fable")
                .env(rimz::harness::launch::ENV_AGENT_EFFORT, "low");
            let output = env
                .spawn_payload(command, &payload.to_string())
                .wait_with_output()
                .unwrap();
            env.drain_hooks();
            assert!(
                output.status.success(),
                "{}",
                String::from_utf8_lossy(&output.stderr)
            );
            let snapshot = env.snapshot_json();
            assert_eq!(
                snapshot["agents"][0]["model"], expected_model,
                "{event}, observe_first={observe_first}"
            );
            assert_eq!(
                snapshot["agents"][0]["effort"], expected_effort,
                "{event}, observe_first={observe_first}"
            );
            if event == "UserPromptSubmit" {
                let events = env.read_events();
                let observation = events
                    .iter()
                    .rev()
                    .find_map(|event| match event.kind() {
                        rimz::store::event::EventKind::AgentLifecycle(payload) => {
                            Some(payload.observation)
                        }
                        _ => None,
                    })
                    .unwrap();
                assert_eq!(observation.launch.effort, None);
                if observe_first && std::fs::metadata(&transcript).unwrap().len() == 0 {
                    assert_eq!(observation.launch.model, None);
                }
            }
        };
        if observe_first {
            hook(
                "SessionStart",
                Some("claude-fable-5-1"),
                Some("high"),
                "claude-fable-5-1",
                "high",
            );
            hook("UserPromptSubmit", None, None, "claude-fable-5-1", "high");
        } else {
            hook("SessionStart", None, None, "fable", "low");
        }
        std::fs::write(&transcript, r#"{"type":"assistant","message":{"model":"claude-fable-5-1","usage":{"input_tokens":100,"output_tokens":50}}}"#).unwrap();
        hook(
            "PostToolUse",
            None,
            Some("high"),
            "claude-fable-5-1",
            "high",
        );
        hook("UserPromptSubmit", None, None, "claude-fable-5-1", "high");
        std::fs::write(&transcript, r#"{"type":"assistant","message":{"model":"claude-sonnet-native","usage":{"input_tokens":100,"output_tokens":50}}}"#).unwrap();
        hook(
            "PostToolUse",
            None,
            Some("medium"),
            "claude-sonnet-native",
            "medium",
        );
    }
}

#[test]
fn claude_price_book_capacity_does_not_replace_an_established_window() {
    let env = Env::new();
    env.record(&env.project_root);
    rimz::agents::pricing::testkit::seed_cache(
        &env.runtime_paths(),
        r#"{"claude-sonnet-native":{"input_cost_per_token":0.000003,"output_cost_per_token":0.000015,"cache_read_input_token_cost":0.0000003,"cache_creation_input_token_cost":0.00000375,"max_input_tokens":200000}}"#,
    );
    let transcript = env.project_root.join("claude-native-window.jsonl");
    std::fs::write(
        &transcript,
        r#"{"type":"assistant","message":{"model":"claude-sonnet-native","usage":{"input_tokens":100000,"output_tokens":500}}}"#,
    )
    .unwrap();
    let transcript_path = transcript.to_string_lossy().into_owned();

    for payload in [
        json!({
            "hook_event_name": "SessionStart",
            "session_id": "sess-native-window",
            "source": "startup",
            "model": "claude-sonnet-native[1m]",
            "transcript_path": transcript_path.clone(),
        }),
        json!({
            "hook_event_name": "PostToolUse",
            "session_id": "sess-native-window",
            "tool_name": "Read",
            "tool_input": {"file_path": "src/lib.rs"},
            "tool_response": {},
            "transcript_path": transcript_path,
        }),
    ] {
        let output = env.run_hook("claude", &payload.to_string());
        assert!(
            output.status.success(),
            "{}",
            String::from_utf8_lossy(&output.stderr)
        );
        assert_eq!(
            env.snapshot_json()["agents"][0]["context_window"],
            1_000_000,
            "a marker-less event must retain the provider-established capacity"
        );
    }
}

#[test]
fn kimi_durable_children_surface_and_child_stops_leave_parent_running() {
    use std::io::Write as _;
    let env = Env::new();
    env.record(&env.project_root);
    let session_id = "session-kimi-parent";
    let session = env
        .home_root
        .join(".kimi-code/sessions/wd_project")
        .join(session_id);
    std::fs::create_dir_all(session.join("agents/main")).unwrap();
    std::fs::write(
        session.join("state.json"),
        json!({"cwd":env.project_root}).to_string(),
    )
    .unwrap();
    let main_wire = session.join("agents/main/wire.jsonl");
    std::fs::write(&main_wire, "").unwrap();
    let append = |record: Value| {
        writeln!(
            std::fs::OpenOptions::new()
                .append(true)
                .open(&main_wire)
                .unwrap(),
            "{record}"
        )
        .unwrap();
    };
    let run = |event: &str| {
        let output = env.run_hook("kimi", &json!({"hook_event_name":event,"session_id":session_id,"cwd":env.project_root,"prompt":"delegate two checks"}).to_string());
        assert_hook_succeeded_neutral("kimi", output);
    };
    run("SessionStart");
    run("UserPromptSubmit");
    append(json!({"type":"turn.prompt","input":[],"origin":{"kind":"user"}}));
    append(
        json!({"type":"context.append_loop_event","event":{"type":"step.begin","uuid":"main-1"}}),
    );
    append(json!({"type":"llm.request","kind":"loop"}));
    for id in ["agent-0", "agent-1"] {
        append(
            json!({"type":"subagent.spawned","subagentId":id,"subagentName":"coder","description":"inspect code"}),
        );
    }
    let before_stale_hooks = lifecycle_event_count(&env);
    run("SubagentStart");
    run("SubagentStop");
    assert_eq!(
        lifecycle_event_count(&env),
        before_stale_hooks,
        "stale hooks record nothing"
    );
    run("PostToolUse");
    let snapshot = env.snapshot_json();
    let agents = snapshot["agents"].as_array().unwrap();
    assert_eq!(agents.len(), 3, "one parent plus two Kimi children");
    assert_eq!(
        agents
            .iter()
            .filter(|a| a["parent_agent_id"] == session_id && a["status"] == "running")
            .count(),
        2
    );
    let before_child_stop = lifecycle_event_count(&env);
    for event in ["Stop", "StopFailure", "Interrupt"] {
        run(event);
    }
    assert_eq!(
        lifecycle_event_count(&env),
        before_child_stop,
        "child Stop leaves parent running"
    );
    assert!(
        env.agent_contexts()
            .iter()
            .filter(|record| record.agent_id == session_id)
            .all(|record| record.context.turn_error.is_none()),
        "child failure must not mark the parent context"
    );
    for id in ["agent-0", "agent-1"] {
        append(json!({"type":"subagent.completed","subagentId":id}));
    }
    run("PostToolUse");
    let snapshot = env.snapshot_json();
    let agents = snapshot["agents"].as_array().unwrap();
    let children = agents
        .iter()
        .filter(|a| a["parent_agent_id"] == session_id)
        .collect::<Vec<_>>();
    assert_eq!(children.len(), 2);
    assert!(children.iter().all(|child| child["status"] == "success"));
    assert_eq!(
        agents.iter().find(|a| a["agent_id"] == session_id).unwrap()["status"],
        "running"
    );
    append(json!({"type":"context.append_loop_event","event":{"type":"step.end","uuid":"main-1"}}));
    run("Stop");
    let snapshot = env.snapshot_json();
    assert_eq!(
        snapshot["agents"]
            .as_array()
            .unwrap()
            .iter()
            .find(|a| a["agent_id"] == session_id)
            .unwrap()["status"],
        "success"
    );
}

#[test]
fn copilot_native_order_routes_camel_case_identity_context_and_cleanup() {
    let env = Env::new();
    env.record(&env.project_root);
    rimz::agents::pricing::testkit::seed_cache(
        &env.runtime_paths(),
        r#"{"gpt-5-mini":{"input_cost_per_token":0.000001,"output_cost_per_token":0.000005,"cache_read_input_token_cost":0.0,"cache_creation_input_token_cost":0.0}}"#,
    );
    env.install_agent_hooks("copilot");
    assert!(env.agent_hooks_installed("copilot"));

    let session_id = "copilot-session";
    let session_dir = env
        .home_root
        .join(".copilot/session-state")
        .join(session_id);
    std::fs::create_dir_all(&session_dir).unwrap();
    let transcript = session_dir.join("events.jsonl");
    std::fs::write(
        &transcript,
        concat!(
            "{\"type\":\"user.message\",\"timestamp\":\"2026-07-13T15:13:21Z\",\"data\":{\"content\":\"integration prompt\"}}\n",
            "{\"type\":\"assistant.message\",\"timestamp\":\"2026-07-13T15:13:23Z\",\"data\":{\"content\":\"integration answer\"}}\n",
        ),
    )
    .unwrap();
    let otel = env.home_root.join("copilot-otel.jsonl");
    std::fs::write(
        &otel,
        format!(
            "{{\"type\":\"span\",\"name\":\"chat auto\",\"endTime\":[1783955603,1],\"attributes\":{{\"gen_ai.operation.name\":\"chat\",\"gen_ai.conversation.id\":\"{session_id}\",\"gen_ai.response.model\":\"gpt-5-mini\",\"gen_ai.usage.input_tokens\":100,\"gen_ai.usage.cache_read.input_tokens\":25,\"gen_ai.usage.output_tokens\":10}}}}\n"
        ),
    )
    .unwrap();

    let prompt = json!({"sessionId":session_id,"prompt":"integration prompt"}).to_string();
    let mut prompt_cmd = env.copilot_hook_command("userPromptSubmitted");
    prompt_cmd.env("COPILOT_OTEL_FILE_EXPORTER_PATH", &otel);
    let out = env
        .spawn_payload(prompt_cmd, &prompt)
        .wait_with_output()
        .expect("wait Copilot prompt");
    env.drain_hooks();
    assert_hook_succeeded_neutral("copilot", out);
    assert_eq!(env.snapshot_json()["agents"][0]["status"], "running");
    assert!(
        env.agent_contexts().is_empty(),
        "the healthy statusline suppresses sparse asynchronous OTel refresh"
    );
    let statusline = json!({
        "session_id": session_id,
        "session_name": "Integration session",
        "version": "1.0.71",
        "model": {
            "id": "auto",
            "display_name": "Auto → gpt-5-mini (1x) (medium)"
        },
        "context_window": {
            "displayed_context_limit": 128000,
            "current_context_used_percentage": 37.5,
            "current_usage": {
                "input_tokens": 6000,
                "output_tokens": 900,
                "cache_creation_input_tokens": 2000,
                "cache_read_input_tokens": 40000
            },
            "total_input_tokens": 82000,
            "total_output_tokens": 6100,
            "total_cache_write_tokens": 7000,
            "total_cache_read_tokens": 69000,
            "total_reasoning_tokens": 1200
        },
        "cost": {
            "total_duration_ms": 312000,
            "total_api_duration_ms": 47000,
            "total_lines_added": 42,
            "total_lines_removed": 3,
            "total_premium_requests": 4
        },
        "ai_used": {"formatted":"1.42"}
    })
    .to_string();
    let statusline_out = env.run_statusline_feed("copilot", &statusline);
    assert!(
        statusline_out.status.success(),
        "Copilot statusline stderr: {}",
        String::from_utf8_lossy(&statusline_out.stderr)
    );
    assert!(statusline_out.stdout.is_empty());
    let contexts = env.agent_contexts();
    assert_eq!(contexts.len(), 1);
    assert_eq!(contexts[0].agent_id.as_str(), session_id);
    assert_eq!(contexts[0].context.model_id.as_deref(), Some("gpt-5-mini"));
    assert_eq!(
        contexts[0].context.model_display_name.as_deref(),
        Some("gpt-5-mini")
    );
    assert_eq!(contexts[0].context.effort.as_deref(), Some("medium"));
    assert_eq!(
        contexts[0]
            .context
            .tokens
            .as_ref()
            .and_then(|tokens| tokens.current_usage.as_ref())
            .and_then(|usage| usage.input_tokens),
        Some(6000)
    );
    assert_eq!(
        contexts[0]
            .context
            .tokens
            .as_ref()
            .and_then(|tokens| tokens.context_window_size),
        Some(128_000)
    );
    assert_eq!(
        contexts[0]
            .context
            .tokens
            .as_ref()
            .and_then(|tokens| tokens.used_percentage),
        Some(38)
    );
    assert!(
        contexts[0]
            .context
            .cost
            .as_ref()
            .and_then(|cost| cost.total_cost_usd)
            .is_some_and(|cost| cost > 0.0)
    );

    assert_hook_succeeded_neutral(
        "copilot",
        env.run_copilot_hook(
            "sessionStart",
            &json!({"sessionId":session_id,"source":"startup","initialPrompt":"integration prompt"}).to_string(),
        ),
    );
    assert_eq!(
        env.snapshot_json()["agents"][0]["status"],
        "running",
        "prompt-seeded session start normalizes to the duplicate turn edge"
    );

    assert_hook_succeeded_neutral(
        "copilot",
        env.run_copilot_hook(
            "preToolUse",
            &json!({"sessionId":session_id,"toolName":"ask_user","toolArgs":{"question":"Proceed?"}}).to_string(),
        ),
    );
    assert_eq!(env.snapshot_json()["agents"][0]["status"], "waiting");
    assert_hook_succeeded_neutral(
        "copilot",
        env.run_copilot_hook(
            "preToolUse",
            &json!({"sessionId":session_id,"toolName":"bash"}).to_string(),
        ),
    );
    assert_eq!(env.snapshot_json()["agents"][0]["status"], "running");

    assert_hook_succeeded_neutral(
        "copilot",
        env.run_copilot_hook(
            "agentStop",
            &json!({"sessionId":session_id,"stopReason":"end_turn","transcriptPath":transcript})
                .to_string(),
        ),
    );
    let snapshot = env.snapshot_json();
    assert_eq!(snapshot["agents"][0]["status"], "success");
    assert_eq!(
        snapshot["agents"][0]["transcript_path"],
        transcript.to_string_lossy().as_ref()
    );
    let history = env
        .rimz()
        .args(["agents", "history", session_id, "--json"])
        .output()
        .expect("run Copilot history");
    assert!(
        history.status.success(),
        "{}",
        String::from_utf8_lossy(&history.stderr)
    );
    let history: Value = serde_json::from_slice(&history.stdout).unwrap();
    assert_eq!(history[0]["prompt"], "integration prompt");
    assert_eq!(history[0]["outcome"], "done");
    let transcript_output = env
        .rimz()
        .args(["transcript", session_id])
        .output()
        .expect("run durable Copilot transcript");
    assert!(transcript_output.status.success());
    assert!(String::from_utf8_lossy(&transcript_output.stdout).contains("integration answer"));

    assert_hook_succeeded_neutral(
        "copilot",
        env.run_copilot_hook(
            "sessionEnd",
            &json!({"sessionId":session_id,"reason":"user_exit"}).to_string(),
        ),
    );
    assert!(env.snapshot_json()["agents"].as_array().unwrap().is_empty());
    assert!(env.agent_contexts().is_empty());
}

#[test]
fn opencode_stamped_asks_still_record_edges() {
    let mut actual = Vec::new();
    let mut expected = Vec::new();
    for (event, transcript_ask) in [("permission_ask", false), ("question_ask", true)] {
        let env = Env::new();
        env.record(&env.project_root);
        env.install_agent_hooks("claude");
        crate::common::wait::register_calling_agent(&env);
        assert_hook_succeeded_neutral(
            "claude",
            env.run_hook(
                "claude",
                &json!({"hook_event_name": "UserPromptSubmit", "session_id": "provider-session",
                    "prompt": "work", "cwd": env.project_root})
                .to_string(),
            ),
        );
        crate::common::wait::seed_signal_wait(&env, "waiting", "agent.waiting", false);
        crate::common::wait::rewrite_loop_instances(&env, |tasks: &mut rimz::config::Tasks| {
            tasks.0.get_mut("waiting").unwrap().matches =
                Some([("session".to_owned(), "ses-screen-ask".to_owned())].into());
        });
        let session = "ses-screen-ask";
        assert_hook_succeeded_neutral(
            "opencode",
            env.run_hook(
                "opencode",
                &json!({
                    "hook_event_name": event, "session_id": session, "on_screen": true,
                    "title": "Allow bash?", "cwd": env.project_root,
                    "questions": [{"question": "Allow bash?", "options": [{"label": "Yes"}]}]
                })
                .to_string(),
            ),
        );
        let store = env.store();
        let deadline = Instant::now() + Duration::from_secs(30);
        let waiting = loop {
            if store
                .list_pending_messages()
                .unwrap()
                .iter()
                .any(|message| message.text.contains("agent.waiting"))
            {
                break true;
            }
            if Instant::now() >= deadline {
                break false;
            }
            std::thread::sleep(Duration::from_millis(25));
        };
        let events = store.read_events().unwrap();
        let at = events
            .iter()
            .find(|event| {
                event.method == "agent.lifecycle" && event.params_value()["agent_id"] == session
            })
            .unwrap()
            .timestamp;
        let audit = store.runtime_projection(rimz::RuntimeScope::Audit).unwrap();
        let row = audit
            .agents
            .iter()
            .find(|row| row.agent_id == session)
            .unwrap();
        let ask = rimz::transcript::read_all(store.paths())
            .unwrap()
            .iter()
            .any(|entry| {
                entry.agent_id == session && entry.entry == rimz::transcript::TranscriptKind::Ask
            });
        assert!(
            waiting,
            "waiting subscriber did not deliver: {:?}; messages: {:?}",
            env.rimz()
                .args(["loop", "show", "waiting"])
                .output()
                .unwrap(),
            store.list_messages().unwrap(),
        );
        actual.push((event, row.on_screen_at, ask, waiting));
        expected.push((event, Some(at), transcript_ask, true));
    }
    assert_eq!(actual, expected);
}

#[test]
fn opencode_native_envelopes_record_the_database_for_history() {
    let env = Env::new();
    env.record(&env.project_root);
    env.install_agent_hooks("opencode");
    let directory = env.data_root().join("opencode");
    std::fs::create_dir_all(&directory).unwrap();
    let path = directory.join("opencode.db");
    let older_directory = env.data_root().join("a-opencode");
    std::fs::create_dir_all(&older_directory).unwrap();
    let older_path = older_directory.join("opencode.db");
    rimz::testkit::opencode::OpenCodeDb::new(&older_path, false, false);
    std::fs::File::options()
        .write(true)
        .open(&older_path)
        .unwrap()
        .set_modified(std::time::UNIX_EPOCH + std::time::Duration::from_secs(1))
        .unwrap();
    let data_dirs = format!("{},{}", older_directory.display(), directory.display());
    let db = rimz::testkit::opencode::OpenCodeDb::new(&path, true, false);
    let session = "ses-history";
    db.session(session, &env.project_root);
    db.message(
        "user",
        session,
        "user",
        1780394400701,
        r#"{"text":"integration prompt","time":{"created":1780394400701}}"#,
    );
    db.message("assistant", session, "assistant", 1780394400722,
        r#"{"model":{"id":"gpt-5","providerID":"openai"},"content":[{"type":"text","text":"integration answer"}],"time":{"created":1780394400722,"completed":1780394402000},"finish":"stop","cost":0.42,"tokens":{"input":100,"output":20,"reasoning":5}}"#);
    for event in ["session_created", "chat_message", "session_idle"] {
        let mut command = env.hook_command("opencode");
        command.env("RIMZ_OPENCODE_DATA_DIR", &data_dirs);
        assert_hook_succeeded_neutral(
            "opencode",
            env.spawn_payload(
                command,
                &json!({
                    "hook_event_name": event, "session_id": session, "cwd": env.project_root,
                    "prompt": "integration prompt"
                })
                .to_string(),
            )
            .wait_with_output()
            .unwrap(),
        );
        env.drain_hooks();
    }
    let history = env
        .rimz()
        .args(["agents", "history", session, "--json"])
        .output()
        .unwrap();
    assert!(
        history.status.success(),
        "native envelopes must make history readable: {}",
        String::from_utf8_lossy(&history.stderr)
    );
    let history: Value = serde_json::from_slice(&history.stdout).unwrap();
    assert_eq!(history[0]["prompt"], "integration prompt");
    assert_eq!(history[0]["outcome"], "done");
    assert_eq!(history[0]["fresh_input"], 100);
    assert_eq!(history[0]["output"], 25);
    assert_eq!(history[0]["cost_usd"], 0.42);
}

#[test]
fn cursor_lifecycle_hook_writes_state_and_returns_json_neutral() {
    let env = Env::new();
    env.record(&env.project_root);
    let payload = serde_json::to_string(&json!({
        "hook_event_name": "sessionStart",
        "conversation_id": "conv-cursor-01",
        "session_id": "conv-cursor-01",
        "cursor_version": "1.7.0",
        "model_id": "cursor/model"
    }))
    .expect("payload");
    let output = env.run_hook("cursor", &payload);
    assert!(
        output.status.success(),
        "cursor stderr: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    assert_eq!(String::from_utf8_lossy(&output.stdout), "{}\n");

    let snapshot = env.snapshot_json();
    let agents = snapshot["agents"].as_array().expect("agents array");
    assert_eq!(agents.len(), 1);
    assert_eq!(agents[0]["kind"], "cursor");
    assert_eq!(agents[0]["agent_id"], "conv-cursor-01");
    assert_eq!(agents[0]["status"], "idle");
    assert_eq!(agents[0]["model"], "cursor/model");
}

#[test]
fn cursor_parent_hook_derives_chats_store_children_once() {
    let env = Env::new();
    env.record(&env.project_root);
    let parent_id = "cursor-derived-parent";
    let child_id = "cursor-derived-child";
    let registered = env.run_hook(
        "cursor",
        &json!({
            "hook_event_name": "sessionStart",
            "conversation_id": parent_id,
        })
        .to_string(),
    );
    assert!(registered.status.success());
    assert_eq!(String::from_utf8_lossy(&registered.stdout), "{}\n");

    let cursor_home = env.home_root.join(".cursor");
    // Current Cursor writes chats under its config dir (`$XDG_CONFIG_HOME/cursor`
    // here); the Ask journey below keeps the legacy `~/.cursor/chats` root covered.
    let bucket = env
        .config_root()
        .join("cursor/chats")
        .join(hex::encode(Md5::digest(
            env.project_root.to_str().unwrap().as_bytes(),
        )));
    let child = bucket.join(child_id);
    std::fs::create_dir_all(&child).unwrap();
    let connection = Connection::open(child.join("store.db")).unwrap();
    connection
        .execute_batch(
            "PRAGMA user_version = 1;\
             CREATE TABLE meta(key TEXT PRIMARY KEY, value TEXT);",
        )
        .unwrap();
    connection
        .execute(
            "INSERT INTO meta(key, value) VALUES ('0', ?1)",
            [hex::encode(
                serde_json::to_vec(&json!({
                    "agentId": child_id,
                    "latestRootBlobId": "a".repeat(64),
                    "createdAt": Timestamp::now().as_millisecond(),
                    "subagentInfo": {
                        "parentAgentId": parent_id,
                        "rootParentAgentId": parent_id,
                        "toolCallId": "call-derived-child",
                        "typeName": "generalPurpose",
                    },
                }))
                .unwrap(),
            )],
        )
        .unwrap();
    drop(connection);
    let transcript = cursor_home
        .join("projects/project/agent-transcripts")
        .join(child_id)
        .join(format!("{child_id}.jsonl"));
    std::fs::create_dir_all(transcript.parent().unwrap()).unwrap();
    std::fs::write(
        &transcript,
        concat!(
            "{\"role\":\"user\",\"message\":{\"content\":[{\"type\":\"text\",\"text\":\"<user_query>\\ninspect the hook store\\n</user_query>\"}]}}\n",
            "{\"type\":\"turn_ended\",\"status\":\"success\"}\n"
        ),
    )
    .unwrap();

    let stop_payload = json!({
        "hook_event_name": "stop",
        "conversation_id": parent_id,
        "status": "completed",
    })
    .to_string();
    let stopped = env.run_hook("cursor", &stop_payload);
    assert!(
        stopped.status.success(),
        "cursor stderr: {}",
        String::from_utf8_lossy(&stopped.stderr)
    );
    assert_eq!(String::from_utf8_lossy(&stopped.stdout), "{}\n");

    let snapshot = env.snapshot_json();
    let agents = snapshot["agents"].as_array().expect("agents");
    let child = agents
        .iter()
        .find(|agent| agent["agent_id"] == child_id)
        .unwrap_or_else(|| panic!("derived child missing: {agents:?}"));
    assert_eq!(child["parent_agent_id"], parent_id);
    assert_eq!(child["name"], "generalPurpose");
    assert_eq!(child["role"], "generalPurpose");
    assert_eq!(child["task"], "inspect the hook store");
    assert_eq!(child["status"], "success");
    assert_eq!(
        child["transcript_path"],
        transcript.to_string_lossy().as_ref()
    );

    let derived_event_count = |env: &Env| {
        env.read_events()
            .iter()
            .filter(|event| {
                matches!(
                    event.kind(),
                    rimz::store::event::EventKind::AgentLifecycle(payload)
                        if payload.event_name.as_deref().is_some_and(|event_name| event_name.starts_with("chatsStoreSubagent"))
                )
            })
            .count()
    };
    assert_eq!(derived_event_count(&env), 2);
    let repeated = env.run_hook("cursor", &stop_payload);
    assert!(repeated.status.success());
    assert_eq!(derived_event_count(&env), 2, "derived facts dedupe");
}

#[test]
fn kimi_parent_hook_derives_failed_children_once() {
    let env = Env::new();
    env.record(&env.project_root);
    let session = env.home_root.join(".kimi-code/sessions/bucket/kimi-parent");
    std::fs::create_dir_all(session.join("agents/main")).unwrap();
    std::fs::write(
        session.join("state.json"),
        json!({"cwd":"/different/cwd"}).to_string(),
    )
    .unwrap();
    std::fs::write(session.join("agents/main/wire.jsonl"), concat!(
        "{\"type\":\"subagent.spawned\",\"subagentId\":\"child\",\"subagentName\":\"coder\",\"description\":\"inspect parser\"}\n",
        "{\"type\":\"subagent.failed\",\"subagentId\":\"child\",\"error\":\"boom\"}\n",
    )).unwrap();
    let payload =
        json!({"hook_event_name":"UserPromptSubmit","session_id":"kimi-parent","prompt":"work"})
            .to_string();
    assert!(env.run_hook("kimi", &payload).status.success());
    let snapshot = env.snapshot_json();
    let child = snapshot["agents"]
        .as_array()
        .unwrap()
        .iter()
        .find(|a| a["agent_id"] == "kimi-parent:child")
        .expect("durable child row");
    assert_eq!(child["parent_agent_id"], "kimi-parent");
    assert_eq!(child["status"], "failed");
    let derived_count = || {
        env.read_events().iter().filter(|event| matches!(event.kind(), rimz::store::event::EventKind::AgentLifecycle(payload) if payload.event_name.as_deref().is_some_and(|name| name.starts_with("chatsStoreSubagent")))).count()
    };
    assert_eq!(derived_count(), 2);
    assert!(env.run_hook("kimi", &payload).status.success());
    assert_eq!(derived_count(), 2);
}

#[test]
fn kimi_parent_hook_from_a_replaced_process_derives_no_children() {
    let env = Env::new();
    env.record(&env.project_root);
    let session = env.home_root.join(".kimi-code/sessions/bucket/kimi-parent");
    std::fs::create_dir_all(session.join("agents/main")).unwrap();
    std::fs::write(
        session.join("state.json"),
        json!({"cwd":"/different/cwd"}).to_string(),
    )
    .unwrap();
    std::fs::write(
        session.join("agents/main/wire.jsonl"),
        "{\"type\":\"subagent.spawned\",\"subagentId\":\"child\",\"subagentName\":\"coder\",\"description\":\"inspect parser\"}\n",
    )
    .unwrap();
    // A resumed swap moved the session's agent to epoch 1.
    env.store()
        .attach_agent_pane(
            &rimz::ids::AgentKind::new_unchecked("kimi"),
            &"kimi-parent".into(),
            Some(&"launch_kimi".into()),
            &rimz::ids::LoginName::default(),
            "session",
            &rimz::ids::PaneId::parse("tmux:%2").unwrap(),
            rimz::pane::RuntimeOwner::new(
                rimz::pane::RuntimeOwnerKind::Agent,
                "kimi-parent",
                env.agent_owner_pid(),
                None,
            ),
            None,
            None,
            Some(&rimz::agents::LaunchParams {
                epoch: Some(1),
                ..rimz::agents::LaunchParams::default()
            }),
        )
        .unwrap();
    let payload =
        json!({"hook_event_name":"UserPromptSubmit","session_id":"kimi-parent","prompt":"work"})
            .to_string();
    let mut command = env.hook_command("kimi");
    command
        .env(rimz::harness::launch::ENV_AGENT_ID, "launch_kimi")
        .env(rimz::harness::launch::ENV_AGENT_EPOCH, "0");
    let output = env
        .spawn_payload(command, &payload)
        .wait_with_output()
        .unwrap();
    env.drain_hooks();
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    let snapshot = env.snapshot_json();
    assert!(
        snapshot["agents"]
            .as_array()
            .unwrap()
            .iter()
            .all(|agent| agent["agent_id"] != "kimi-parent:child"),
        "the replaced process's frame ingests no child: {snapshot:#}"
    );
}

#[test]
fn cursor_user_hook_uses_project_dir_for_pinned_worktree_attribution() {
    let env = Env::new();
    env.record(&env.project_root);
    let cursor_cwd = env.home_root.join(".cursor");
    std::fs::create_dir_all(&cursor_cwd).unwrap();
    let payload = json!({
        "hook_event_name": "sessionStart",
        "conversation_id": "cursor-worktree-session",
        "session_id": "cursor-worktree-session",
        "cursor_version": "2026.07.09-a3815c0",
        "workspace_roots": [cursor_cwd],
    })
    .to_string();
    let mut command = env.hook_command("cursor");
    command
        .current_dir(&cursor_cwd)
        .env("CURSOR_PROJECT_DIR", &env.project_root);
    for (key, value) in rimz::workspace::pin_env(&env.workspace_id, &env.project_root) {
        command.env(key, value);
    }
    let output = env
        .spawn_payload(command, &payload)
        .wait_with_output()
        .unwrap();
    env.drain_hooks();
    assert!(
        output.status.success(),
        "cursor stderr: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    assert_eq!(String::from_utf8_lossy(&output.stdout), "{}\n");
    assert_eq!(
        lifecycle_event_count(&env),
        1,
        "the verified pin routes the hook into the room store"
    );

    // This hook fixture carries no TMUX_PANE stamp, so use Cursor's
    // provider-unique alias for the lazy cwd bind. The generic `agent` basename
    // deliberately requires native hook ownership before it can bind a pane.
    let snapshot =
        env.snapshot_json_with_panes(&[tmux_pane("%0", "cursor-agent", &env.project_root)]);
    let agent = snapshot["agents"]
        .as_array()
        .unwrap()
        .iter()
        .find(|agent| agent["agent_id"] == "cursor-worktree-session")
        .expect("Cursor agent");
    assert_eq!(
        agent["worktree_path"],
        env.project_root.to_string_lossy().as_ref()
    );
    let groups = snapshot["worktree_groups"].as_array().unwrap();
    assert!(
        groups.iter().all(|group| group["key"] != "external"),
        "Cursor belongs to its project/worktree group: {groups:?}"
    );
    assert!(groups.iter().any(|group| {
        group["rows"].as_array().is_some_and(|rows| {
            rows.iter()
                .any(|row| row["id"] == "cursor-worktree-session")
        })
    }));
}

#[test]
fn cursor_ask_local_store_waits_in_pane_without_creating_a_structured_ask() {
    #[derive(Clone, PartialEq, Message)]
    struct CursorRoot {
        #[prost(string, repeated, tag = "4")]
        pending_tool_calls: Vec<String>,
    }

    let env = Env::new();
    env.record(&env.project_root);
    let session_id = "22222222-2222-4222-8222-222222222222";
    let created_at_ms = Timestamp::now().as_millisecond() - 60_000;
    let cursor_home = env.home_root.join(".cursor");
    let bucket = cursor_home.join("chats").join(hex::encode(Md5::digest(
        env.project_root.to_str().unwrap().as_bytes(),
    )));
    let session = bucket.join(session_id);
    std::fs::create_dir_all(&session).unwrap();
    std::fs::write(
        session.join("meta.json"),
        serde_json::to_vec(&json!({
            "schemaVersion": 1,
            "createdAtMs": created_at_ms,
            "updatedAtMs": created_at_ms + 70_000,
            "hasConversation": true,
            "cwd": env.project_root,
        }))
        .unwrap(),
    )
    .unwrap();
    let public_transcript = cursor_home
        .join("projects/project/agent-transcripts")
        .join(session_id)
        .join(format!("{session_id}.jsonl"));
    std::fs::create_dir_all(public_transcript.parent().unwrap()).unwrap();
    std::fs::write(&public_transcript, "{\"type\":\"turn_started\"}\n").unwrap();

    let connection = Connection::open(session.join("store.db")).unwrap();
    connection
        .execute_batch(
            "PRAGMA journal_mode = WAL;\
             PRAGMA wal_autocheckpoint = 0;\
             PRAGMA user_version = 1;\
             CREATE TABLE blobs(id TEXT PRIMARY KEY, data BLOB);\
             CREATE TABLE meta(key TEXT PRIMARY KEY, value TEXT);",
        )
        .unwrap();
    let publish_root = |connection: &Connection, pending: Vec<String>| {
        let root = CursorRoot {
            pending_tool_calls: pending,
        }
        .encode_to_vec();
        let blob_id = hex::encode(Sha256::digest(&root));
        let store_metadata = hex::encode(
            serde_json::to_vec(&json!({
                "agentId": session_id,
                "createdAt": created_at_ms,
                "latestRootBlobId": blob_id,
            }))
            .unwrap(),
        );
        connection.execute("DELETE FROM blobs", []).unwrap();
        connection.execute("DELETE FROM meta", []).unwrap();
        connection
            .execute(
                "INSERT INTO blobs(id, data) VALUES (?1, ?2)",
                (&blob_id, &root),
            )
            .unwrap();
        connection
            .execute(
                "INSERT INTO meta(key, value) VALUES ('0', ?1)",
                [store_metadata],
            )
            .unwrap();
    };
    publish_root(
        &connection,
        vec![
            json!({
                "role": "assistant",
                "content": [{
                    "type": "tool-call",
                    "toolCallId": "ask-call",
                    "toolName": "AskQuestion",
                    "args": {
                        "questions": [{
                            "prompt": "  What color do you like most?  ",
                            "options": [{"label": "PRIVATE_OPTION_SENTINEL"}]
                        }]
                    }
                }],
                "providerOptions": {
                "cursor": {"pendingToolCallStartedAtMs": created_at_ms + 60_000}
                }
            })
            .to_string(),
        ],
    );

    for payload in [
        json!({
            "hook_event_name": "sessionStart",
            "conversation_id": session_id,
        }),
        json!({
            "hook_event_name": "beforeSubmitPrompt",
            "conversation_id": session_id,
            "prompt": "ask me",
        }),
    ] {
        let mut command = env.hook_command("cursor");
        command.env("TMUX_PANE", "%0");
        let output = env
            .spawn_payload(command, &payload.to_string())
            .wait_with_output()
            .unwrap();
        env.drain_hooks();
        assert!(
            output.status.success(),
            "cursor stderr: {}",
            String::from_utf8_lossy(&output.stderr)
        );
        assert_eq!(String::from_utf8_lossy(&output.stdout), "{}\n");
    }
    let pane = tmux_pane("%0", "cursor-agent", &env.project_root);
    let discovered = rimz::agents::session::discover_local_sessions_under(
        "cursor",
        &cursor_home,
        &[env.project_root.as_path()],
    );
    assert_eq!(discovered.len(), 1, "Cursor fixture must be discoverable");
    let waiting = env.snapshot_json_with_panes(std::slice::from_ref(&pane));
    let published_local_sessions =
        std::fs::read_to_string(env.runtime_paths().agent_projection_path())
            .unwrap_or_else(|error| format!("<unreadable: {error}>"));
    let agent = waiting["agents"]
        .as_array()
        .unwrap()
        .iter()
        .find(|agent| agent["agent_id"] == session_id)
        .expect("Cursor session");
    assert_eq!(
        agent["status"], "waiting",
        "published local sessions: {published_local_sessions}"
    );
    assert_eq!(agent["task"], "What color do you like most?");
    assert!(agent.get("open_ask").is_none_or(Value::is_null));
    assert_eq!(
        agent["transcript_path"],
        public_transcript.to_string_lossy().as_ref()
    );
    assert!(!agent.to_string().contains("PRIVATE_OPTION_SENTINEL"));
    let asks = env
        .rimz()
        .args(["asks", "--json"])
        .output()
        .expect("list asks");
    assert!(asks.status.success());
    assert_eq!(
        serde_json::from_slice::<Value>(&asks.stdout).unwrap(),
        json!([])
    );

    publish_root(&connection, Vec::new());
    drop(connection);
    let cleared = env.snapshot_json_with_panes(&[pane]);
    let agent = cleared["agents"]
        .as_array()
        .unwrap()
        .iter()
        .find(|agent| agent["agent_id"] == session_id)
        .expect("Cursor session after Ask closes");
    assert_eq!(agent["status"], "running");
    assert_eq!(agent["task"], "ask me");
}

#[test]
fn cursor_progress_hook_touches_activity_by_conversation_id() {
    let env = Env::new();
    env.record(&env.project_root);
    let payload = serde_json::to_string(&json!({
        "hook_event_name": "postToolUse",
        "conversation_id": "conv-cursor-progress",
        "cursor_version": "1.7.0",
        "tool_name": "Read",
        "duration": 12,
    }))
    .expect("payload");
    let mut command = env.hook_command("cursor");
    command
        .env("RIMZ_WORKSPACE_ID", env.workspace_id.as_str())
        .env("RIMZ_PROJECT_ROOT", &env.project_root);
    let output = env
        .spawn_payload(command, &payload)
        .wait_with_output()
        .expect("wait cursor hook");
    env.drain_hooks();
    assert!(
        output.status.success(),
        "cursor stderr: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    assert_eq!(String::from_utf8_lossy(&output.stdout), "{}\n");

    let touches = rimz::agent_activity::read_all(&env.runtime_paths());
    assert_eq!(touches.len(), 1, "progress hook writes one heartbeat");
    assert_eq!(touches[0].kind.as_str(), "cursor");
    assert_eq!(touches[0].agent_id.as_str(), "conv-cursor-progress");
}

#[test]
fn repeated_tool_payload_updates_and_restarts_the_activity_run() {
    let env = Env::new();
    env.record(&env.project_root);
    run_claude_lifecycle(
        &env,
        json!({
            "hook_event_name": "SessionStart",
            "session_id": "sess-repeat",
        }),
    );
    run_claude_lifecycle(
        &env,
        json!({
            "hook_event_name": "UserPromptSubmit",
            "session_id": "sess-repeat",
            "prompt": "check the project",
        }),
    );
    let hook = |event: &str, command: &str| {
        json!({
            "hook_event_name": event,
            "session_id": "sess-repeat",
            "tool_name": "Bash",
            "tool_input": {"command": command},
        })
    };
    let payload = |command: &str| hook("PostToolUse", command);

    // Claude fires PreToolUse before each PostToolUse; the pre-tool hook
    // advances only the tool clock and must not restart the run.
    for _ in 0..3 {
        run_claude_lifecycle(&env, hook("PreToolUse", "cargo check"));
        run_claude_lifecycle(&env, payload("cargo check"));
    }
    let runtime = env.runtime_paths();
    let repeated = rimz::agent_activity::read_for_keys(&runtime, [("claude", "sess-repeat")])
        .pop()
        .and_then(|activity| activity.repeat)
        .expect("open repeated-tool run");
    assert_eq!(repeated.tool, "Bash");
    assert_eq!(repeated.count, 3);

    for _ in 3..rimz::config::AttentionConfig::default()
        .tool_repeat_attention_after
        .get()
    {
        run_claude_lifecycle(&env, payload("cargo check"));
    }
    let escalated = rimz::agent_activity::read_for_keys(&runtime, [("claude", "sess-repeat")])
        .pop()
        .and_then(|activity| activity.repeat)
        .expect("escalated repeated-tool run");
    assert_eq!(
        escalated.count,
        rimz::config::AttentionConfig::default()
            .tool_repeat_attention_after
            .get()
    );
    let pane = tmux_pane("%0", "claude", &env.project_root);
    let looping = env.snapshot_json_with_panes(std::slice::from_ref(&pane));
    let looping_row = looping["worktree_groups"]
        .as_array()
        .expect("worktree groups")
        .iter()
        .flat_map(|group| group["rows"].as_array().expect("rows"))
        .find(|row| row["id"] == "sess-repeat")
        .expect("repeated-tool row");
    assert_eq!(looping_row["status"], "failed");

    let state_root = env.store().paths().root.clone();
    let diag_path =
        rimz::diag::DiagSink::under(state_root, env.workspace_id.clone(), "rimz-test", None)
            .log_path()
            .expect("diagnostic log path");
    let diagnostics = std::fs::read_to_string(diag_path).expect("tool-loop diagnostic");
    let escalations = diagnostics
        .lines()
        .filter_map(|line| {
            serde_json::from_str::<rimz::diag::record::DiagEnvelope>(line)
                .ok()
                .filter(|record| {
                    matches!(
                        record.event,
                        rimz::diag::record::DiagEvent::ToolLoopEscalated { .. }
                    )
                })
        })
        .collect::<Vec<_>>();
    assert_eq!(escalations.len(), 1, "attention crossing diagnoses once");
    assert!(matches!(
        &escalations[0].event,
        rimz::diag::record::DiagEvent::ToolLoopEscalated {
            agent_kind,
            agent_id,
            tool,
            count,
        } if agent_kind.as_str() == "claude"
            && agent_id.as_str() == "sess-repeat"
            && tool == "Bash"
            && *count == rimz::config::AttentionConfig::default().tool_repeat_attention_after.get()
    ));

    run_claude_lifecycle(&env, payload("cargo test"));
    let restarted =
        rimz::agent_activity::read_for_keys(&env.runtime_paths(), [("claude", "sess-repeat")])
            .pop()
            .and_then(|activity| activity.repeat)
            .expect("restarted tool run");
    assert_eq!(restarted.tool, "Bash");
    assert_eq!(restarted.count, 1);
    assert_ne!(restarted.digest, repeated.digest);
    let recovered = env.snapshot_json_with_panes(std::slice::from_ref(&pane));
    let recovered_row = recovered["worktree_groups"]
        .as_array()
        .expect("worktree groups")
        .iter()
        .flat_map(|group| group["rows"].as_array().expect("rows"))
        .find(|row| row["id"] == "sess-repeat")
        .expect("recovered repeated-tool row");
    assert_eq!(recovered_row["status"], "running");

    let events_before_pre_tools = lifecycle_event_count(&env);
    run_claude_lifecycle(&env, hook("PreToolUse", "cargo test"));
    assert_eq!(
        lifecycle_event_count(&env),
        events_before_pre_tools,
        "a plain PreToolUse stays out of the log: {:?}",
        env.read_events()
            .iter()
            .map(|event| &event.method)
            .collect::<Vec<_>>()
    );
    run_claude_lifecycle(
        &env,
        json!({
            "hook_event_name": "PreToolUse",
            "session_id": "sess-repeat",
            "tool_name": "REPL",
            "tool_use_id": "toolu_script",
            "tool_input": {"description": "Run the suite", "code": "await sleep(1)"},
        }),
    );
    assert_eq!(
        lifecycle_event_count(&env),
        events_before_pre_tools + 1,
        "a script start reaches the log: {:?}",
        env.read_events()
            .iter()
            .map(|event| &event.method)
            .collect::<Vec<_>>()
    );
    let scripted = env.snapshot_json();
    let scripts = scripted["agents"]
        .as_array()
        .expect("agents")
        .iter()
        .find(|agent| agent["agent_id"] == "sess-repeat")
        .expect("scripted agent")["background_scripts"]
        .as_array()
        .expect("background scripts");
    assert_eq!(scripts.len(), 1);
    assert_eq!(scripts[0]["id"], "toolu_script");
}

#[test]
fn cursor_concurrent_subagents_fold_independently_without_context_sidecars() {
    let env = Env::new();
    env.record(&env.project_root);
    let run = |payload: Value| {
        let event = payload["hook_event_name"]
            .as_str()
            .expect("hook event name")
            .to_owned();
        let output = env.run_hook("cursor", &serde_json::to_string(&payload).unwrap());
        assert!(
            output.status.success(),
            "{event} stderr: {}",
            String::from_utf8_lossy(&output.stderr)
        );
        assert_eq!(String::from_utf8_lossy(&output.stdout), "{}\n");
    };

    run(json!({
        "hook_event_name": "sessionStart",
        "conversation_id": "cursor-parent",
        "model_id": "parent-model",
    }));
    let mut context = rimz::agents::AgentContext::new("cursor", Timestamp::now());
    context.model_id = Some("parent-sidecar-model".to_owned());
    let parent_context =
        rimz::agents::context::record::AgentContextRecord::new("cursor", "cursor-parent", context);
    rimz::store::agent_context::write_record(&env.runtime_paths(), &parent_context)
        .expect("seed parent context");
    let parent_context_path =
        rimz::store::agent_context::path_for(&env.runtime_paths(), "cursor", "cursor-parent");
    let parent_context_before = std::fs::read(&parent_context_path).expect("parent context bytes");

    for (id, task, model, branch) in [
        ("cursor-child-a", "inspect hooks", "default", "feature/a"),
        (
            "cursor-child-b",
            "review identity",
            "cursor/small",
            "feature/b",
        ),
    ] {
        run(json!({
            "hook_event_name": "subagentStart",
            "conversation_id": "cursor-parent",
            "subagent_id": id,
            "parent_conversation_id": "cursor-parent",
            "subagent_type": "generalPurpose",
            "task": task,
            "subagent_model": model,
            "git_branch": branch,
            "model_id": "parent-model",
            "transcript_path": "/tmp/parent.jsonl",
        }));
    }

    run(json!({
        "hook_event_name": "subagentStop",
        "conversation_id": "cursor-parent",
        "subagent_id": "cursor-child-b",
        "parent_conversation_id": "cursor-parent",
        "status": "error",
        "transcript_path": "/tmp/parent.jsonl",
        "agent_transcript_path": "/tmp/cursor-child-b.jsonl",
        "model_id": "parent-model",
    }));
    run(json!({
        "hook_event_name": "subagentStop",
        "conversation_id": "cursor-parent",
        "subagent_id": "cursor-child-a",
        "parent_conversation_id": "cursor-parent",
        "status": "completed",
        "transcript_path": "/tmp/parent.jsonl",
        "agent_transcript_path": "/tmp/cursor-child-a.jsonl",
        "model_id": "parent-model",
    }));

    let snapshot =
        env.snapshot_json_with_panes(&[tmux_pane("%0", "cursor-agent", &env.project_root)]);
    let agents = snapshot["agents"].as_array().expect("agents");
    assert_eq!(agents.len(), 3, "one parent and two children: {agents:?}");
    for (id, task, model, branch, status, transcript) in [
        (
            "cursor-child-a",
            "inspect hooks",
            "auto",
            "feature/a",
            "success",
            "/tmp/cursor-child-a.jsonl",
        ),
        (
            "cursor-child-b",
            "review identity",
            "cursor/small",
            "feature/b",
            "failed",
            "/tmp/cursor-child-b.jsonl",
        ),
    ] {
        let child = agents
            .iter()
            .find(|agent| agent["agent_id"] == id)
            .unwrap_or_else(|| panic!("child {id} missing: {agents:?}"));
        assert_eq!(child["parent_agent_id"], "cursor-parent");
        assert_eq!(child["name"], "generalPurpose");
        assert_eq!(child["role"], "generalPurpose");
        assert_eq!(child["task"], task);
        assert_eq!(child["model"], model);
        assert_eq!(child["worktree_branch"], branch);
        assert_eq!(child["status"], status);
        assert_eq!(child["transcript_path"], transcript);
    }

    let rows: Vec<&Value> = snapshot["worktree_groups"]
        .as_array()
        .expect("groups")
        .iter()
        .flat_map(|group| group["rows"].as_array().expect("rows"))
        .collect();
    assert_eq!(
        rows.len(),
        1,
        "only the parent is a top-level row: {rows:?}"
    );
    assert_eq!(rows[0]["id"], "cursor-parent");
    assert_eq!(
        rows[0]["sub_agents"]
            .as_array()
            .expect("nested children")
            .len(),
        2
    );

    let activity = rimz::agent_activity::read_all(&env.runtime_paths());
    for id in ["cursor-child-a", "cursor-child-b"] {
        assert!(
            activity
                .iter()
                .any(|touch| touch.kind == "cursor" && touch.agent_id == id),
            "missing child-keyed activity for {id}: {activity:?}",
        );
        assert!(
            !rimz::store::agent_context::path_for(&env.runtime_paths(), "cursor", id).exists(),
            "child lifecycle must not create an agent-context sidecar",
        );
    }
    assert!(env.subagent_contexts().is_empty());
    assert_eq!(
        std::fs::read(&parent_context_path).expect("parent context after child hooks"),
        parent_context_before,
        "child transcript/model fields must not mutate the parent sidecar",
    );
}

#[test]
fn cursor_response_tokens_and_interruption_flow_end_to_end() {
    let env = Env::new();
    env.record(&env.project_root);
    let transcript_path = env.project_root.join("conv-cursor-flow.jsonl");
    std::fs::write(
        &transcript_path,
        concat!(
            "{\"role\":\"assistant\",\"message\":{\"content\":[{\"type\":\"text\",\"text\":\"THINKING_SENTINEL_DO_NOT_INGEST\"}]}}\n",
            "{\"type\":\"turn_ended\",\"status\":\"success\"}\n"
        ),
    )
    .unwrap();
    let transcript_path = transcript_path.to_string_lossy().into_owned();
    let run = |event: &str, extra: Value| {
        let mut payload = json!({
            "hook_event_name": event,
            "conversation_id": "conv-cursor-flow",
            "cursor_version": "2026.07.09-a3815c0",
            "transcript_path": transcript_path,
        });
        payload
            .as_object_mut()
            .unwrap()
            .extend(extra.as_object().expect("hook extra is an object").clone());
        let output = env.run_hook("cursor", &serde_json::to_string(&payload).unwrap());
        assert!(
            output.status.success(),
            "{event} stderr: {}",
            String::from_utf8_lossy(&output.stderr)
        );
        assert_eq!(String::from_utf8_lossy(&output.stdout), "{}\n");
    };

    run("sessionStart", json!({"model_id": "cursor/model"}));
    run("beforeSubmitPrompt", json!({"prompt": "fix it"}));
    run(
        "afterAgentResponse",
        json!({"text": "  safe final response  "}),
    );
    run(
        "stop",
        json!({
            "status": "completed",
            "input_tokens": 0,
            "output_tokens": 12,
            "cache_read_tokens": 3,
            "cache_write_tokens": 4,
        }),
    );

    let snapshot = env.snapshot_json();
    let agent = &snapshot["agents"][0];
    assert_eq!(agent["status"], "success");
    assert_eq!(agent["fresh_input_tokens"], 0);
    assert_eq!(agent["output_tokens"], 12);
    assert_eq!(agent["cache_read_input_tokens"], 3);
    assert_eq!(agent["cache_write_input_tokens"], 4);
    let entries = rimz::transcript::read_all(env.store().paths()).unwrap();
    assert_eq!(
        entries
            .iter()
            .filter(|entry| entry.entry == rimz::transcript::TranscriptKind::Assistant)
            .map(|entry| entry.text.as_str())
            .collect::<Vec<_>>(),
        ["safe final response"]
    );
    assert!(
        entries
            .iter()
            .all(|entry| !entry.text.contains("THINKING_SENTINEL_DO_NOT_INGEST"))
    );
    let context = rimz::store::agent_context::read_one(
        env.store().runtime_paths(),
        "cursor",
        "conv-cursor-flow",
    )
    .expect("cursor sidecar");
    assert_eq!(
        context.transcript_path.as_deref(),
        Some(transcript_path.as_str())
    );
    assert!(context.transcript_stat.is_some());

    let aborted = Env::new();
    aborted.record(&aborted.project_root);
    let payload = serde_json::to_string(&json!({
        "hook_event_name": "stop",
        "conversation_id": "conv-cursor-aborted",
        "status": "aborted",
    }))
    .unwrap();
    let output = aborted.run_hook("cursor", &payload);
    assert!(output.status.success());
    assert_eq!(aborted.snapshot_json()["agents"][0]["status"], "idle");
    assert!(
        rimz::transcript::read_all(aborted.store().paths())
            .unwrap()
            .is_empty()
    );
}

#[test]
fn cursor_transcript_recovery_does_not_settle_a_new_active_turn() {
    let env = Env::new();
    env.record(&env.project_root);
    let transcript_path = env.project_root.join("conv-cursor-recovery.jsonl");
    let terminal = "{\"type\":\"turn_ended\",\"status\":\"success\"}\n";
    let first_turn = concat!(
        "{\"role\":\"user\",\"message\":{\"content\":[{\"type\":\"text\",\"text\":\"turn one\"}]}}\n",
        "{\"role\":\"assistant\",\"message\":{\"content\":[{\"type\":\"text\",\"text\":\"first answer\"}]}}\n",
        "{\"type\":\"turn_ended\",\"status\":\"success\"}\n",
    );
    std::fs::write(&transcript_path, first_turn).unwrap();
    let transcript_path_string = transcript_path.to_string_lossy().into_owned();
    let run = |event: &str, extra: Value| {
        let mut payload = json!({
            "hook_event_name": event,
            "conversation_id": "conv-cursor-recovery",
            "transcript_path": transcript_path_string,
        });
        payload
            .as_object_mut()
            .unwrap()
            .extend(extra.as_object().expect("hook extra is an object").clone());
        let output = env.run_hook("cursor", &serde_json::to_string(&payload).unwrap());
        assert!(
            output.status.success(),
            "{event} stderr: {}",
            String::from_utf8_lossy(&output.stderr)
        );
    };

    run("sessionStart", json!({}));
    run("beforeSubmitPrompt", json!({"prompt": "turn two"}));
    let active_rewrite = concat!(
        "{\"role\":\"user\",\"message\":{\"content\":[{\"type\":\"text\",\"text\":\"turn one\"}]}}\n",
        "{\"role\":\"assistant\",\"message\":{\"content\":[{\"type\":\"text\",\"text\":\"first answer\"}]}}\n",
        "{\"role\":\"user\",\"message\":{\"content\":[{\"type\":\"text\",\"text\":\"turn two\"}]}}\n",
        "{\"role\":\"assistant\",\"message\":{\"content\":[{\"type\":\"text\",\"text\":\"THINKING_SENTINEL_DO_NOT_INGEST\"}]}}\n",
    );
    std::fs::write(&transcript_path, active_rewrite).unwrap();
    std::fs::File::options()
        .write(true)
        .open(&transcript_path)
        .unwrap()
        .set_times(
            std::fs::FileTimes::new()
                .set_modified(std::time::SystemTime::now() + Duration::from_secs(60)),
        )
        .unwrap();
    rimz::sidebar::refresh::refresh_session_transcript_context_from_watch(
        &env.runtime_paths(),
        "cursor",
        "conv-cursor-recovery",
        None,
        None,
        None,
    );

    let snapshot = env
        .store()
        .snapshot()
        .unwrap()
        .with_agent_context(env.agent_contexts());
    let active = snapshot
        .agents
        .iter()
        .find(|agent| agent.agent_id.as_str() == "conv-cursor-recovery")
        .unwrap();
    assert_eq!(
        active.effective_status(snapshot.now),
        rimz::agents::AgentStatus::Running
    );
    assert!(!rimz::store::message::gate_open(
        rimz::store::message::DeliveryGate::Done,
        active.effective_status(snapshot.now),
    ));

    std::fs::write(&transcript_path, format!("{active_rewrite}{terminal}")).unwrap();
    let file = std::fs::File::options()
        .write(true)
        .open(&transcript_path)
        .unwrap();
    file.set_times(
        std::fs::FileTimes::new()
            .set_modified(std::time::SystemTime::now() + Duration::from_secs(61)),
    )
    .unwrap();
    drop(file);
    rimz::sidebar::refresh::refresh_session_transcript_context_from_watch(
        &env.runtime_paths(),
        "cursor",
        "conv-cursor-recovery",
        None,
        None,
        None,
    );

    let snapshot = env
        .store()
        .snapshot()
        .unwrap()
        .with_agent_context(env.agent_contexts());
    let settled = snapshot
        .agents
        .iter()
        .find(|agent| agent.agent_id.as_str() == "conv-cursor-recovery")
        .unwrap();
    assert_eq!(
        settled.effective_status(snapshot.now),
        rimz::agents::AgentStatus::Success
    );
    assert!(rimz::store::message::gate_open(
        rimz::store::message::DeliveryGate::Done,
        settled.effective_status(snapshot.now),
    ));
    assert!(
        serde_json::to_string(&env.agent_contexts())
            .unwrap()
            .find("THINKING_SENTINEL_DO_NOT_INGEST")
            .is_none()
    );
}

#[test]
fn terminal_supervised_hook_settles_session_spend_once_but_not_for_peers() {
    for peer in [false, true] {
        let env = Env::new();
        env.record(&env.project_root);
        let transcript = env.project_root.join("spend.jsonl");
        let usage = |input, output| {
            json!({
            "type": "assistant", "timestamp": "2026-07-01T00:00:00Z",
            "sessionId": "spend-session", "costUSD": 0.25,
            "message": {"id": "response-1", "role": "assistant", "model": "claude-sonnet-4-6", "content": [{"type": "text", "text": "done"}], "usage": {"input_tokens": input, "output_tokens": output}}
        }).to_string()
        };
        std::fs::write(&transcript, usage(120, 30)).unwrap();
        let mut run = rimz::store::run::RunRecord::new(
            env.workspace_id.clone(),
            rimz::ids::AgentKind::new_unchecked("claude"),
            rimz::agents::PermissionMode::Auto,
            "go".into(),
            env.project_root.clone(),
        );
        run.agent_id = Some("spend-session".into());
        if peer {
            run.peer = Some(rimz::store::run::PeerRun {
                launch_id: "spend-session".into(),
                opened_by: Vec::new(),
            });
        }
        rimz::harness::run::create(env.store().paths(), &run).unwrap();
        let payload = json!({"hook_event_name": "Stop", "session_id": "spend-session", "transcript_path": transcript, "cwd": env.project_root}).to_string();
        let feed = || {
            let mut command = env.hook_command("claude");
            command.env(rimz::harness::launch::ENV_RUN_ID, run.run_id.as_str());
            assert_hook_succeeded_neutral(
                "claude",
                env.spawn_payload(command, &payload)
                    .wait_with_output()
                    .unwrap(),
            );
            env.drain_hooks();
            rimz::harness::run::load(env.store().paths(), &run.run_id).unwrap()
        };
        let settled = feed();
        assert!(settled.status.is_terminal());
        if peer {
            assert_eq!(
                (
                    settled.cost_usd,
                    settled.input_tokens,
                    settled.output_tokens
                ),
                (None, None, None)
            );
        } else {
            let cost = rimz::store::agent_context::read_one(
                &env.runtime_paths(),
                "claude",
                "spend-session",
            )
            .unwrap()
            .context
            .cost
            .unwrap()
            .total_cost_usd;
            assert!(cost.is_some());
            assert_eq!(settled.cost_usd, cost);
            assert_eq!(
                (settled.input_tokens, settled.output_tokens),
                (Some(120), Some(30))
            );
        }
        std::fs::write(&transcript, usage(900, 80)).unwrap();
        let replayed = feed();
        assert_eq!(
            (
                replayed.cost_usd,
                replayed.input_tokens,
                replayed.output_tokens
            ),
            (
                settled.cost_usd,
                settled.input_tokens,
                settled.output_tokens
            )
        );
    }
}

#[test]
fn duplicate_cursor_session_end_is_idempotent_beyond_audit_end_stamps() {
    let env = Env::new();
    env.record(&env.project_root);
    let transcript_path = env.project_root.join("conv-cursor-end.jsonl");
    std::fs::write(
        &transcript_path,
        concat!(
            "{\"role\":\"user\",\"message\":{\"content\":[{\"type\":\"text\",\"text\":\"safe\"}]}}\n",
            "{\"role\":\"assistant\",\"message\":{\"content\":[{\"type\":\"text\",\"text\":\"THINKING_SENTINEL_DO_NOT_INGEST\"}]}}\n",
            "{\"type\":\"turn_ended\",\"status\":\"success\"}\n",
        ),
    )
    .unwrap();
    let transcript_path = transcript_path.to_string_lossy().into_owned();
    let session_id = "conv-cursor-end";
    let session_start = json!({
        "hook_event_name": "sessionStart",
        "conversation_id": session_id,
        "session_id": session_id,
        "cursor_version": "2026.07.09-a3815c0",
        "model_id": "cursor/model",
        "transcript_path": transcript_path,
    })
    .to_string();
    let output = env.run_hook("cursor", &session_start);
    assert!(output.status.success());
    assert_eq!(String::from_utf8_lossy(&output.stdout), "{}\n");
    assert_eq!(env.snapshot_json()["agents"].as_array().unwrap().len(), 1);
    assert_eq!(env.agent_contexts().len(), 1);

    let snapshot = env.store().snapshot_cached().unwrap();
    let agent = snapshot
        .agents
        .iter()
        .find(|agent| agent.agent_id.as_str() == session_id)
        .unwrap();
    let message = rimz::store::message::MessageRecord::new(
        env.workspace_id.clone(),
        agent,
        "queued work".to_owned(),
        rimz::store::message::DeliveryGate::Done,
    );
    let message_id = message.message_id.clone();
    env.store().queue_message(&message, "rimz-test").unwrap();

    let run = rimz::store::run::RunRecord::new(
        env.workspace_id.clone(),
        rimz::ids::AgentKind::new_unchecked("cursor"),
        rimz::agents::PermissionMode::Auto,
        "go".to_owned(),
        env.project_root.clone(),
    );
    rimz::harness::run::create(env.store().paths(), &run).unwrap();
    let payload = json!({
        "hook_event_name": "sessionEnd",
        "conversation_id": session_id,
        "cursor_version": "2026.07.09-a3815c0",
        "duration_ms": 1,
        "final_status": "completed",
        "generation_id": "generation-sanitized",
        "is_background_agent": false,
        "model": "cursor/model",
        "reason": "completed",
        "session_id": session_id,
        "transcript_path": transcript_path,
        "workspace_roots": [env.project_root],
    })
    .to_string();
    let feed_end = || {
        let mut command = env.hook_command("cursor");
        command.env(rimz::harness::launch::ENV_RUN_ID, run.run_id.as_str());
        let output = env
            .spawn_payload(command, &payload)
            .wait_with_output()
            .unwrap();
        env.drain_hooks();
        assert!(
            output.status.success(),
            "sessionEnd stderr: {}",
            String::from_utf8_lossy(&output.stderr)
        );
        assert_eq!(String::from_utf8_lossy(&output.stdout), "{}\n");
    };
    let assert_ended_once = || {
        assert!(env.snapshot_json()["agents"].as_array().unwrap().is_empty());
        assert!(env.agent_contexts().is_empty());
        assert!(
            rimz::transcript::read_all(env.store().paths())
                .unwrap()
                .is_empty()
        );
        let archived = env.store().list_message_history().unwrap();
        assert_eq!(archived.len(), 1);
        assert_eq!(archived[0].message_id, message_id);
        assert_eq!(
            archived[0].status,
            rimz::store::message::MessageStatus::Archived
        );
        assert_eq!(
            env.read_events()
                .iter()
                .filter(|event| event.method == "message.archived")
                .count(),
            1,
        );
    };

    feed_end();
    assert_ended_once();
    let terminal_run = rimz::harness::run::load(env.store().paths(), &run.run_id).unwrap();
    assert_eq!(terminal_run.status, rimz::store::run::RunStatus::Failed);

    feed_end();
    assert_ended_once();
    assert_eq!(
        rimz::harness::run::load(env.store().paths(), &run.run_id).unwrap(),
        terminal_run,
        "the duplicate terminal hook must not rewrite the run record",
    );
    assert_eq!(
        lifecycle_event_count(&env),
        3,
        "sessionStart plus two audit end observations remain durable",
    );
}

#[test]
fn grok_load_uses_the_sessions_fork_lineage() {
    for (kind, parent, source, expected) in [
        ("fork", Some("parent"), "load", Some("forked")),
        ("worktree", Some("parent"), "load", Some("forked")),
        ("headless", Some("parent"), "load", Some("forked")),
        ("fork", None, "load", None),
        ("fork", Some(""), "load", None),
        ("interactive", Some("parent"), "load", None),
        ("interactive", None, "new", Some("fresh")),
    ] {
        let env = Env::new();
        env.record(&env.project_root);
        let session = env.home_root.join(".grok/sessions/lineage");
        std::fs::create_dir_all(&session).unwrap();
        let transcript = session.join("updates.jsonl");
        std::fs::write(&transcript, "").unwrap();
        std::fs::write(
            session.join("summary.json"),
            json!({"info":{"id":"lineage"}, "session_kind":kind, "parent_session_id":parent})
                .to_string(),
        )
        .unwrap();
        let payload = json!({"hookEventName":"session_start", "sessionId":"lineage", "source":source, "transcriptPath":transcript});
        let output = env
            .spawn_payload(env.hook_command("grok"), &payload.to_string())
            .wait_with_output()
            .unwrap();
        assert_hook_succeeded_neutral("grok", output);
        env.drain_hooks();
        let snapshot = env.snapshot_json();
        assert_eq!(
            snapshot["agents"][0]["origin"].as_str(),
            expected,
            "{kind}/{parent:?}/{source}"
        );
    }
}

#[test]
fn grok_idle_notification_cannot_settle_a_newer_prompt() {
    use rimz::agents::AgentStatus;
    let env = Env::new();
    env.record(&env.project_root);
    let send = |mut payload: Value| {
        payload["sessionId"] = json!("idle-grok");
        let output = env
            .spawn_payload(env.hook_command("grok"), &payload.to_string())
            .wait_with_output()
            .unwrap();
        assert_hook_succeeded_neutral("grok", output);
        env.drain_hooks();
    };
    let check = |expected, open| {
        let snapshot = env
            .store()
            .snapshot()
            .unwrap()
            .with_agent_context(env.agent_contexts());
        let agent = snapshot
            .agents
            .iter()
            .find(|agent| agent.agent_id.as_str() == "idle-grok")
            .unwrap();
        assert_eq!(agent.effective_status(snapshot.now), expected);
        assert_eq!(agent.holds_open_turn(), open);
    };
    send(json!({"hookEventName":"session_start", "source":"new"}));
    let old = Timestamp::now();
    send(json!({"hookEventName":"user_prompt_submit", "promptId":"p1", "prompt":"one"}));
    send(
        json!({"hookEventName":"notification", "notificationType":"idle_prompt", "timestamp":old.to_string()}),
    );
    check(AgentStatus::Running, true);
    send(
        json!({"hookEventName":"notification", "notificationType":"idle_prompt", "timestamp":Timestamp::now().to_string()}),
    );
    check(AgentStatus::Idle, false);
    send(json!({"hookEventName":"user_prompt_submit", "promptId":"p2", "prompt":"two"}));
    check(AgentStatus::Running, true);
}

#[test]
fn cross_kind_grok_envelopes_are_dropped_before_recording_or_reply() {
    for source in ["claude", "cursor"] {
        let env = Env::new();
        env.record(&env.project_root);
        let payload = json!({
            "hook_event_name": "SessionStart", "hookEventName": "session_start",
            "session_id": "grok-cross-kind", "sessionId": "grok-cross-kind",
            "workspaceRoot": env.project_root, "cwd": env.project_root,
            "source": "new"
        });
        let output = env
            .spawn_payload(env.hook_command(source), &payload.to_string())
            .wait_with_output()
            .unwrap();
        assert!(
            output.status.success(),
            "{}",
            String::from_utf8_lossy(&output.stderr)
        );
        assert!(output.stdout.is_empty(), "{source}: {:?}", output.stdout);
        let store = env.store();
        assert!(
            std::fs::read(&store.paths().hook_ingress_log)
                .unwrap_or_default()
                .is_empty()
        );
        assert_eq!(lifecycle_event_count(&env), 0);
        assert!(env.snapshot_json()["agents"].as_array().unwrap().is_empty());
        if source == "claude" {
            let payload = json!({"hook_event_name":"SessionStart", "session_id":"real-claude", "cwd":env.project_root, "source":"startup"});
            let output = env
                .spawn_payload(env.hook_command(source), &payload.to_string())
                .wait_with_output()
                .unwrap();
            assert!(output.status.success());
            env.drain_hooks();
            assert_eq!(env.snapshot_json()["agents"].as_array().unwrap().len(), 1);
        }
    }
}

#[test]
fn grok_managed_policy_refuses_install_and_preflight_before_missing_hooks() {
    let env = Env::new();
    let home = env.home_root.join(".grok");
    std::fs::create_dir_all(&home).unwrap();
    let user_policy = home.join("managed_config.toml");
    std::fs::write(&user_policy, "allow_managed_hooks_only = true").unwrap();
    let claude_policy = env.grok_policy_root().join(if cfg!(target_os = "macos") {
        "Library/Application Support/ClaudeCode/managed-settings.json"
    } else {
        "etc/claude-code/managed-settings.json"
    });
    std::fs::create_dir_all(claude_policy.parent().unwrap()).unwrap();
    std::fs::write(&claude_policy, r#"{"allowManagedHooksOnly": true}"#).unwrap();
    for policy in [&user_policy, &claude_policy] {
        for args in [
            vec!["agents", "grok", "summarize", "-p"],
            vec!["hooks", "install", "grok"],
        ] {
            let output = env.rimz().args(args).output().unwrap();
            assert!(!output.status.success());
            let error = String::from_utf8_lossy(&output.stderr);
            assert!(error.contains("allow_managed_hooks_only"), "{error}");
            assert!(error.contains(&policy.display().to_string()), "{error}");
            assert!(error.contains("rimz hooks feed --source grok"), "{error}");
            assert!(error.contains("/etc/grok/managed_config.toml"), "{error}");
            assert!(!error.contains("untrusted"), "{error}");
            assert!(!env.agent_config_path("grok").exists());
        }
        std::fs::remove_file(policy).unwrap();
    }
}

#[test]
fn internal_app_server_hook_is_suppressed_and_records_nothing() {
    // A `codex app-server` that RimZ cold-spawns for read-only enrichment fires
    // its own `SessionStart` hook on startup. The internal-app-server marker
    // rides that server's env into the hook child, so `rimz hooks feed` must
    // no-op — no rollup, no lifecycle row, no `refresh-context` spawn — which is
    // what keeps the refresh→spawn→hook→refresh recursion from forming. Without
    // the marker the identical payload rolls up an idle agent (see
    // `session_start_hooks_write_lifecycle_rows`).
    let env = Env::new();
    let payload = serde_json::to_string(&json!({
        "hook_event_name": "SessionStart",
        "session_id": "sess-internal-app-server",
        "approval_policy": "ask",
    }))
    .expect("payload");

    let mut cmd = env.hook_command("codex");
    cmd.env("RIMZ_CODEX_INTERNAL_APP_SERVER", "1");
    let output = env
        .spawn_payload(cmd, &payload)
        .wait_with_output()
        .expect("wait child");

    assert!(
        output.status.success(),
        "suppressed hook stderr: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    assert!(
        output.stdout.is_empty(),
        "suppressed hook stdout must stay empty, got: {:?}",
        String::from_utf8_lossy(&output.stdout)
    );

    let parsed = env.snapshot_json();
    let agents = parsed["agents"].as_array().expect("agents array");
    assert!(
        agents.is_empty(),
        "internal app-server hook must not roll up an agent: {agents:?}"
    );
    assert_eq!(
        lifecycle_event_count(&env),
        0,
        "internal app-server hook must append no lifecycle event"
    );
}

#[test]
fn permission_hook_sets_waiting_status() {
    for (source, payload) in permission_cases() {
        let env = Env::new();
        env.record(&env.project_root);
        let output = env.run_hook(source, &payload);
        assert_hook_succeeded_neutral(source, output);

        let parsed = env.snapshot_json();
        let agents = parsed["agents"].as_array().expect("agents array");
        assert_eq!(agents.len(), 1, "{source} should roll up one agent");
        assert_eq!(agents[0]["kind"], source);
        assert_eq!(agents[0]["status"], "waiting");
        assert!(agents[0]["waiting_since"].as_str().is_some());
        assert_eq!(agents[0]["open_ask"]["kind"], "permission");
        assert!(
            agents[0]["open_ask"]["id"]
                .as_str()
                .is_some_and(|id| id.starts_with("ask_"))
        );
        if source == "claude" {
            assert!(agents[0]["open_ask"]["detail"].as_str().is_some());
        }
    }
}

#[test]
fn permission_waiting_clears_on_tool_use() {
    let env = Env::new();
    env.record(&env.project_root);
    let output = env.run_hook("claude", &permission_payload("Bash"));
    assert_hook_succeeded_neutral("claude", output);

    let output = env.run_hook(
        "claude",
        &serde_json::to_string(&json!({
            "hook_event_name": "PostToolUse",
            "session_id": "sess-claude-permission",
            "tool_name": "Bash",
        }))
        .expect("payload"),
    );
    assert!(
        output.status.success(),
        "post-tool stderr: {}",
        String::from_utf8_lossy(&output.stderr)
    );

    let parsed = env.snapshot_json();
    assert_eq!(parsed["agents"][0]["status"], "running");
    assert!(parsed["agents"][0]["waiting_since"].is_null());
    assert!(parsed["agents"][0]["open_ask"].is_null());
}

#[test]
fn pi_tool_call_emits_neutral_and_no_waiting_row() {
    // Pi has no native permission prompt (`native_ask_ui` = false): with no
    // native UI the hook must answer neutral (empty stdout = the tool runs).
    let env = Env::new();
    let output = env.run_hook("pi", &pi_tool_call_payload("bash"));
    assert_hook_succeeded_neutral("pi", output);

    let parsed = env.snapshot_json();
    assert_eq!(
        parsed["agents"].as_array().expect("agents array").len(),
        0,
        "pi must not orphan an unanswerable waiting row: {parsed}"
    );
}

#[test]
fn codex_subagent_lifecycle_uses_child_agent_identity() {
    let env = Env::new();
    env.record(&env.project_root);
    let run = |payload: Value| {
        let payload = serde_json::to_string(&payload).expect("payload");
        let output = env
            .spawn_payload(env.hook_command("codex"), &payload)
            .wait_with_output()
            .expect("wait codex hook");
        env.drain_hooks();
        assert_hook_succeeded_neutral("codex", output);
    };
    // Seed before SessionStart so its detached root refresh cannot race the
    // parent snapshot used to check child isolation.
    let mut context = rimz::agents::AgentContext::new("codex", Timestamp::now());
    context.model_id = Some("parent-model".to_owned());
    let parent_context = rimz::agents::context::record::AgentContextRecord::new(
        "codex",
        "sess-codex-parent",
        context,
    );
    rimz::store::agent_context::write_record(&env.runtime_paths(), &parent_context)
        .expect("seed parent context");
    run(json!({
        "hook_event_name": "SessionStart",
        "session_id": "sess-codex-parent",
        "source": "startup",
    }));
    let parent_context_path =
        rimz::store::agent_context::path_for(&env.runtime_paths(), "codex", "sess-codex-parent");
    let parent_context_before = std::fs::read(&parent_context_path).expect("parent context bytes");

    let sessions = env.home_root.join(".codex/sessions/2026/06/26");
    std::fs::create_dir_all(&sessions).expect("mkdir codex sessions");
    let child_rollout = sessions.join("rollout-child-thread-1.jsonl");
    std::fs::write(
        &child_rollout,
        concat!(
            r#"{"timestamp":"2026-06-26T00:00:00Z","type":"session_meta","payload":{"id":"child-thread-1","thread_source":"subagent","parent_thread_id":"nested-parent","agent_nickname":"Atlas","agent_path":"/root/research/explore_hooks","agent_role":"explorer","multi_agent_version":"v2"}}"#,
            "\n",
            r#"{"type":"turn_context","payload":{"model":"gpt-5.5-codex","effort":"xhigh"}}"#,
            "\n",
            r#"{"type":"event_msg","payload":{"type":"token_count","info":{"last_token_usage":{"input_tokens":300,"cached_input_tokens":200,"output_tokens":21,"total_tokens":321},"model_context_window":1000}}}"#,
            "\n",
            r#"{"timestamp":"2026-06-26T00:00:05Z","type":"event_msg","payload":{"type":"stream_error","message":"child failed"}}"#,
            "\n",
        ),
    )
    .expect("write child rollout");

    let start_payload = serde_json::to_string(&json!({
        "hook_event_name": "SubagentStart",
        "session_id": "sess-codex-parent",
        "agent_id": "child-thread-1",
        "agent_type": "default",
        "permission_mode": "acceptEdits",
        "worktree_branch": "feature-x",
        "transcript_path": child_rollout.to_string_lossy(),
    }))
    .expect("payload");
    assert_hook_succeeded_neutral(
        "codex",
        env.spawn_payload(env.hook_command("codex"), &start_payload)
            .wait_with_output()
            .expect("wait start"),
    );
    env.drain_hooks();

    run(json!({
        "hook_event_name": "PostToolUse",
        "session_id": "sess-codex-parent",
        "agent_id": "child-thread-1",
        "agent_type": "default",
        "tool_name": "Bash",
        "transcript_path": child_rollout.to_string_lossy(),
    }));
    run(json!({
        "hook_event_name": "PermissionRequest",
        "session_id": "sess-codex-parent",
        "agent_id": "child-thread-1",
        "agent_type": "default",
        "tool_name": "Bash",
        "transcript_path": child_rollout.to_string_lossy(),
    }));

    let parsed = env.snapshot_json();
    let agents = parsed["agents"].as_array().expect("agents array");
    assert_eq!(agents.len(), 2, "one root plus one child: {agents:?}");
    let child = agents
        .iter()
        .find(|agent| agent["agent_id"] == "child-thread-1")
        .expect("child row");
    assert_eq!(child["status"], "waiting");
    assert_eq!(child["name"], "Atlas");
    assert_eq!(child["task"], "research/explore_hooks");
    assert_eq!(child["role"], "explorer");
    assert_eq!(child["model"], "gpt-5.5-codex");
    assert_eq!(child["effort"], "xhigh");
    assert_eq!(child["total_tokens"], 321);
    // The child keys off `agent_id`; the payload's `session_id` is captured as
    // the parent root so the sidebar can nest the child under it.
    assert_eq!(child["parent_agent_id"], "sess-codex-parent");

    run(json!({
        "hook_event_name": "SubagentStop",
        "session_id": "sess-codex-parent",
        "agent_id": "child-thread-1",
        "agent_type": "default",
        "agent_transcript_path": child_rollout.to_string_lossy(),
    }));
    assert_eq!(
        std::fs::read(&parent_context_path).expect("parent context after child hooks"),
        parent_context_before,
        "child hooks never merge transcript data into the parent sidecar"
    );

    let parsed = env.snapshot_json();
    let child = parsed["agents"]
        .as_array()
        .unwrap()
        .iter()
        .find(|agent| agent["agent_id"] == "child-thread-1")
        .unwrap();
    assert_eq!(child["status"], "failed");
    assert_eq!(child["name"], "Atlas");
    assert_eq!(child["task"], "research/explore_hooks");
    assert_eq!(child["parent_agent_id"], "sess-codex-parent");
    let activity = rimz::agent_activity::read_all(&env.runtime_paths());
    assert!(
        activity
            .iter()
            .any(|touch| { touch.kind == "codex" && touch.agent_id == "child-thread-1" })
    );
}

#[test]
fn codex_subagent_permission_without_parent_frame_stays_metadata_only() {
    let env = Env::new();
    env.record(&env.project_root);
    let start_payload = serde_json::to_string(&json!({
        "hook_event_name": "SubagentStart",
        "session_id": "sess-codex-parent",
        "agent_id": "child-thread-1",
        "agent_type": "review",
        "permission_mode": "default",
    }))
    .expect("payload");
    let output = env.run_hook("codex", &start_payload);
    assert!(output.status.success());

    let permission_payload = serde_json::to_string(&json!({
        "hook_event_name": "PermissionRequest",
        "session_id": "sess-codex-parent",
        "agent_id": "child-thread-1",
        "agent_type": "review",
        "tool_name": "Bash",
        "tool_input": { "command": "cargo test" },
    }))
    .expect("payload");
    let output = env.run_hook("codex", &permission_payload);
    assert!(output.status.success());
    assert!(output.stdout.is_empty());

    let parsed = env.snapshot_json();
    let groups = parsed["worktree_groups"].as_array().expect("groups");
    assert_eq!(
        groups.len(),
        0,
        "a child-only ask has no frame-backed parent card: {groups:?}"
    );
    let agents = parsed["agents"].as_array().expect("agents");
    assert_eq!(
        agents.len(),
        1,
        "the child waiting state remains store metadata"
    );
    assert_eq!(agents[0]["agent_id"], "child-thread-1");
    assert_eq!(agents[0]["status"], "waiting");
}

#[test]
fn claude_in_subagent_tool_event_folds_onto_child() {
    // Claude stamps `agent_id` on every payload fired inside a subagent, so a
    // backgrounded child's mutating tool arrives on the parent's session with a
    // foreign id. It must fold onto the child without advancing the parent.
    let env = Env::new();
    env.record(&env.project_root);
    let output = env.run_hook(
        "claude",
        &serde_json::to_string(&json!({
            "hook_event_name": "SessionStart",
            "session_id": "sess-claude-parent",
        }))
        .expect("payload"),
    );
    assert!(output.status.success());
    let parent_activity_before = env.snapshot_json()["agents"][0]["last_activity"].clone();
    let lifecycle_events_before = env
        .read_events()
        .iter()
        .filter(|event| event.method == "agent.lifecycle")
        .count();

    let output = env.run_hook(
        "claude",
        &serde_json::to_string(&json!({
            "hook_event_name": "PostToolUse",
            "session_id": "sess-claude-parent",
            "agent_id": "child-1",
            "tool_name": "Edit",
        }))
        .expect("payload"),
    );
    assert!(
        output.status.success(),
        "stderr: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    assert!(output.stdout.is_empty(), "lifecycle hook is silent");

    let lifecycle_events_after = env
        .read_events()
        .iter()
        .filter(|event| event.method == "agent.lifecycle")
        .count();
    assert_eq!(lifecycle_events_after, lifecycle_events_before + 1);
    let parsed = env.snapshot_json();
    let agents = parsed["agents"].as_array().expect("agents array");
    assert_eq!(agents.len(), 2, "one parent plus one child: {agents:?}");
    let parent = agents
        .iter()
        .find(|agent| agent["agent_id"] == "sess-claude-parent")
        .expect("parent row");
    let child = agents
        .iter()
        .find(|agent| agent["agent_id"] == "child-1")
        .expect("child row");
    assert_eq!(parent["last_activity"], parent_activity_before);
    assert_eq!(child["status"], "running");
    assert_eq!(child["parent_agent_id"], "sess-claude-parent");
}

#[test]
fn claude_subagent_ask_waits_and_clears_on_the_child() {
    let env = Env::new();
    env.record(&env.project_root);
    let run = |payload: Value| {
        let payload = serde_json::to_string(&payload).expect("payload");
        let output = env.run_hook("claude", &payload);
        assert_hook_succeeded_neutral("claude", output);
    };

    run(json!({
        "hook_event_name": "PreToolUse",
        "session_id": "sess-claude-parent",
        "tool_name": "AskUserQuestion",
        "tool_input": { "questions": [{ "question": "which fix shape?" }] },
    }));
    let parent_before = env.snapshot_json()["agents"][0].clone();

    run(json!({
        "hook_event_name": "PermissionRequest",
        "session_id": "sess-claude-parent",
        "agent_id": "child-1",
        "tool_name": "Bash",
        "tool_input": { "command": "cargo test" },
    }));

    let parsed = env.snapshot_json();
    let agents = parsed["agents"].as_array().expect("agents array");
    assert_eq!(agents.len(), 2, "one parent plus one child: {agents:?}");
    let parent = agents
        .iter()
        .find(|agent| agent["agent_id"] == "sess-claude-parent")
        .expect("parent row");
    let child = agents
        .iter()
        .find(|agent| agent["agent_id"] == "child-1")
        .expect("child row");
    assert_eq!(parent["waiting_since"], parent_before["waiting_since"]);
    assert_eq!(parent["open_ask"], parent_before["open_ask"]);
    assert_eq!(child["status"], "waiting");
    assert!(child["waiting_since"].as_str().is_some());
    assert_eq!(child["open_ask"]["kind"], "permission");
    assert_eq!(child["parent_agent_id"], "sess-claude-parent");

    // A permission ask is keyless — the wire carries no `tool_use_id` for it —
    // so the approved tool's keyed completion must still clear it.
    run(json!({
        "hook_event_name": "PostToolUse",
        "session_id": "sess-claude-parent",
        "agent_id": "child-1",
        "tool_name": "Bash",
        "tool_use_id": "toolu_child_bash",
    }));

    let parsed = env.snapshot_json();
    let child = parsed["agents"]
        .as_array()
        .expect("agents array")
        .iter()
        .find(|agent| agent["agent_id"] == "child-1")
        .expect("child row");
    assert_eq!(child["status"], "running");
    assert!(child["waiting_since"].is_null());
    assert!(child["open_ask"].is_null());
}

#[test]
fn waiting_agent_survives_backgrounded_child_tool() {
    // The asking-while-running regression lock: a parent blocked on a native
    // ask must stay `waiting` while a backgrounded subagent works. Before the
    // foreign-id drop, the child's mutating PostToolUse advanced the parent's
    // `last_activity` past the ask and the `waiting` fold dropped.
    let env = Env::new();
    env.record(&env.project_root);
    let run = |payload: &Value| {
        let payload = serde_json::to_string(payload).expect("payload");
        let output = env.run_installed_hook_in_pane("claude", &payload, &[("TMUX_PANE", "%0")]);
        assert!(
            output.status.success(),
            "stderr: {}",
            String::from_utf8_lossy(&output.stderr)
        );
    };

    run(&json!({
        "hook_event_name": "SessionStart",
        "session_id": "sess-claude-parent",
    }));
    run(&json!({
        "hook_event_name": "UserPromptSubmit",
        "session_id": "sess-claude-parent",
        "prompt": "fix the sidebar reload bug",
    }));

    // Blocking asks set Waiting.
    run(&json!({
        "hook_event_name": "PreToolUse",
        "tool_name": "AskUserQuestion",
        "tool_input": { "questions": [{ "question": "which fix shape?" }] },
        "session_id": "sess-claude-parent",
    }));

    // The backgrounded child keeps working while the parent blocks. Its event
    // folds onto a separate child row, so the parent's waiting edge remains.
    run(&json!({
        "hook_event_name": "PostToolUse",
        "session_id": "sess-claude-parent",
        "agent_id": "child-1",
        "tool_name": "Bash",
    }));

    let parsed = env.snapshot_json_with_panes(&[tmux_pane("%0", "claude", &env.project_root)]);
    let groups = parsed["worktree_groups"].as_array().expect("groups");
    let rows: Vec<&Value> = groups
        .iter()
        .flat_map(|group| group["rows"].as_array().expect("rows"))
        .collect();
    assert_eq!(rows.len(), 1, "one waiting parent row expected: {rows:?}");
    assert_eq!(rows[0]["status"], "waiting");
}

#[test]
fn manual_compact_then_pre_tool_use_resumes_running() {
    let env = Env::new();
    env.record(&env.project_root);
    let run = |payload: &serde_json::Value| {
        let payload = serde_json::to_string(payload).expect("payload");
        let output = env.run_hook("codex", &payload);
        assert!(
            output.status.success(),
            "stderr: {}",
            String::from_utf8_lossy(&output.stderr)
        );
        assert!(output.stdout.is_empty(), "lifecycle hook is silent");
    };

    run(&json!({
        "hook_event_name": "UserPromptSubmit",
        "session_id": "sess-codex-compact",
        "prompt": "continue after compact",
    }));
    run(&json!({
        "hook_event_name": "PostCompact",
        "session_id": "sess-codex-compact",
        "trigger": "manual",
    }));
    let after_manual = env.snapshot_json();
    assert_eq!(after_manual["agents"][0]["status"], "idle");
    let before = lifecycle_event_count(&env);

    run(&json!({
        "hook_event_name": "PreToolUse",
        "session_id": "sess-codex-compact",
        "tool_name": "shell",
    }));

    assert_eq!(
        lifecycle_event_count(&env),
        before + 1,
        "a resting-row PreToolUse reconciliation is persisted"
    );
    let resumed = env.snapshot_json();
    assert_eq!(resumed["agents"][0]["status"], "running");
}

// --- Claude PreToolUse blocking events ---
//
// `ExitPlanMode` and `AskUserQuestion` are PreToolUse blocking hooks. The
// agent expects the decision to carry `updatedInput`; neutral keeps stdout
// empty and the agent's own UI is the answer surface.

#[test]
fn claude_pre_tool_blocking_events_set_waiting() {
    for (tool, expected_kind) in [
        ("ExitPlanMode", "plan_approval"),
        ("AskUserQuestion", "question"),
    ] {
        let env = Env::new();
        env.record(&env.project_root);
        let output = env.run_hook("claude", &claude_pre_tool_use_payload(tool));
        assert!(
            output.status.success(),
            "stderr: {}",
            String::from_utf8_lossy(&output.stderr)
        );
        assert!(
            output.stdout.is_empty(),
            "neutral Claude blocking hook must keep stdout empty"
        );

        let parsed = env.snapshot_json();
        let agents = parsed["agents"].as_array().expect("agents array");
        assert_eq!(agents.len(), 1, "{tool}");
        assert_eq!(agents[0]["status"], "waiting", "{tool}");
        let event = env
            .read_events()
            .into_iter()
            .rev()
            .find(|event| event.method == "agent.lifecycle")
            .expect("lifecycle event");
        assert_eq!(
            event.params_value()["signal"]["kind"],
            expected_kind,
            "{tool}"
        );
    }
}

// --- Codex PreToolUse blocking events ---

#[test]
fn codex_request_user_input_sets_waiting() {
    let env = Env::new();
    env.record(&env.project_root);
    let output = env.run_hook("codex", &codex_pre_tool_use_payload());
    assert!(
        output.status.success(),
        "stderr: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    assert!(
        output.stdout.is_empty(),
        "neutral Codex blocking hook must keep stdout empty"
    );

    let parsed = env.snapshot_json();
    let agents = parsed["agents"].as_array().expect("agents array");
    assert_eq!(agents.len(), 1);
    assert_eq!(agents[0]["status"], "waiting");
    let event = env
        .read_events()
        .into_iter()
        .rev()
        .find(|event| event.method == "agent.lifecycle")
        .expect("lifecycle event");
    assert_eq!(event.params_value()["signal"]["kind"], "question");
}

// --- Claude lifecycle and install/uninstall ---

#[test]
fn claude_compaction_bracket_closers_clear_head() {
    for (session_id, closer, expect_running, expect_event_count) in [
        (
            "sess-claude-compact",
            json!({
                "hook_event_name": "SessionStart",
                "session_id": "sess-claude-compact",
                "source": "compact",
            }),
            true,
            None,
        ),
        (
            "sess-claude-pretool-close",
            json!({
                "hook_event_name": "PreToolUse",
                "session_id": "sess-claude-pretool-close",
                "tool_name": "Read",
            }),
            false,
            Some(3),
        ),
    ] {
        let env = Env::new();
        env.record(&env.project_root);
        run_claude_lifecycle(
            &env,
            json!({
                "hook_event_name": "UserPromptSubmit",
                "session_id": session_id,
                "prompt": "continue the turn",
            }),
        );
        run_claude_lifecycle(
            &env,
            json!({
                "hook_event_name": "PreCompact",
                "session_id": session_id,
            }),
        );
        run_claude_lifecycle(&env, closer);

        if let Some(count) = expect_event_count {
            assert_eq!(
                lifecycle_event_count(&env),
                count,
                "the non-mutating PreToolUse must be durable when it closes a compaction bracket"
            );
        }
        let parsed = env.snapshot_json();
        let agent = &parsed["agents"][0];
        assert!(
            agent.get("compaction_count").is_none_or(Value::is_null),
            "neither an echo nor a tool report counts a compaction on a native kind: {agent:?}"
        );
        assert!(
            agent.get("compacting_since").is_none_or(Value::is_null),
            "compacting head should be cleared: {agent:?}"
        );
        if expect_running {
            assert_eq!(agent["status"], "running");
            assert_eq!(agent["phase"], "reasoning");
            run_claude_lifecycle(
                &env,
                json!({
                    "hook_event_name": "PostCompact",
                    "session_id": session_id,
                    "trigger": "auto",
                }),
            );
            let completed = env.snapshot_json();
            assert_eq!(completed["agents"][0]["compaction_count"], 1);
        }
    }
}

#[cfg(unix)]
fn fake_agent_bin_dir(names: &[&str]) -> tempfile::TempDir {
    use std::os::unix::fs::PermissionsExt as _;

    let dir = tempfile::TempDir::new().expect("fake agent bin dir");
    for name in names {
        let path = dir.path().join(name);
        std::fs::write(&path, "#!/bin/sh\nexit 0\n").expect("write fake agent");
        let mut perms = std::fs::metadata(&path)
            .expect("fake agent metadata")
            .permissions();
        perms.set_mode(0o755);
        std::fs::set_permissions(&path, perms).expect("chmod fake agent");
    }
    dir
}

#[cfg(unix)]
#[test]
fn hooks_install_marks_a_removed_codex_rules_file() {
    let env = Env::new();
    let bin_dir = fake_agent_bin_dir(&["codex"]);
    env.install_agent_hooks("codex");
    let rules = env.home_root.join(".codex/rules/rimz.rules");
    assert!(rules.exists());
    std::fs::write(
        env.rimz_home().join("config.toml"),
        "[agents]\nallow-routine-rimz = false\n",
    )
    .unwrap();

    let install = env
        .rimz()
        .env("PATH", bin_dir.path())
        .args(["hooks", "install"])
        .output()
        .expect("spawn install");
    assert!(install.status.success(), "{install:?}");
    let stdout = String::from_utf8_lossy(&install.stdout);
    assert!(!rules.exists(), "{stdout}");
    assert!(stdout.contains("✓ codex  "), "{stdout}");
    assert!(
        stdout.contains("\n         removed → ~/.codex/rules/rimz.rules\n"),
        "{stdout}"
    );
    assert!(
        !stdout.contains("config → ~/.codex/rules/rimz.rules"),
        "{stdout}"
    );
    for line in stdout.lines().take_while(|line| !line.is_empty()) {
        assert!(line.chars().count() <= 80, "{line:?} passes 80 columns");
    }
}

#[cfg(unix)]
#[test]
fn hooks_install_and_uninstall_no_arg_round_trips_detected_agents() {
    let env = Env::new();
    let bin_dir = fake_agent_bin_dir(&["claude", "codex"]);
    let rules = env.home_root.join(".codex/rules/rimz.rules");
    let preview = env
        .rimz()
        .args(["hooks", "install", "--dry-run", "codex"])
        .output()
        .unwrap();
    assert!(preview.status.success(), "{preview:?}");
    let preview_stdout = String::from_utf8_lossy(&preview.stdout);
    assert!(preview_stdout.contains("rules/rimz.rules"));
    assert!(preview_stdout.contains("+prefix_rule(pattern=[\"rimz\", \"message\"]"));
    assert!(!rules.exists());

    let install = env
        .rimz()
        .env("PATH", bin_dir.path())
        .args(["hooks", "install"])
        .output()
        .expect("spawn install");
    assert!(
        install.status.success(),
        "install stderr: {}",
        String::from_utf8_lossy(&install.stderr)
    );
    let install_stdout = String::from_utf8_lossy(&install.stdout);
    assert!(install_stdout.contains("✓ claude  installed"));
    assert!(install_stdout.contains("~/.claude/settings.json"));
    assert!(install_stdout.contains("✓ codex   installed"));
    assert!(install_stdout.contains("~/.codex/config.toml"));
    assert!(env.agent_hooks_installed("claude"));
    assert!(env.agent_hooks_installed("codex"));
    assert!(rules.exists());
    assert!(install_stdout.contains("rules/rimz.rules"));

    let rerun = env
        .rimz()
        .env("PATH", bin_dir.path())
        .args(["hooks", "install"])
        .output()
        .expect("spawn install rerun");
    assert!(
        rerun.status.success(),
        "install rerun stderr: {}",
        String::from_utf8_lossy(&rerun.stderr)
    );
    let rerun_stdout = String::from_utf8_lossy(&rerun.stdout);
    assert!(rerun_stdout.contains("✓ claude  hooks up to date"));
    assert!(rerun_stdout.contains("✓ codex   hooks up to date"));

    let empty_path = fake_agent_bin_dir(&[]);
    let uninstall = env
        .rimz()
        .env("PATH", empty_path.path())
        .args(["hooks", "uninstall"])
        .output()
        .expect("spawn uninstall");
    assert!(
        uninstall.status.success(),
        "uninstall stderr: {}",
        String::from_utf8_lossy(&uninstall.stderr)
    );
    let uninstall_stdout = String::from_utf8_lossy(&uninstall.stdout);
    assert!(uninstall_stdout.contains("✓ claude  removed"));
    assert!(uninstall_stdout.contains("~/.claude/settings.json"));
    assert!(uninstall_stdout.contains("✓ codex  removed"));
    assert!(uninstall_stdout.contains("~/.codex/config.toml"));
    assert!(!env.agent_hooks_installed("claude"));
    assert!(!env.agent_hooks_installed("codex"));
    assert!(!rules.exists());
    assert!(uninstall_stdout.contains("rules/rimz.rules"));

    let empty = env
        .rimz()
        .env("PATH", empty_path.path())
        .args(["hooks", "uninstall"])
        .output()
        .expect("spawn empty uninstall");
    assert!(
        empty.status.success(),
        "empty uninstall stderr: {}",
        String::from_utf8_lossy(&empty.stderr)
    );
    assert_eq!(
        String::from_utf8_lossy(&empty.stdout),
        "No RimZ-managed hooks are installed; nothing to uninstall.\n"
    );
}

/// The statusline feed passes the JSON through to the wrapped command verbatim
/// and forwards its stdout, so the user's rendering is unaffected.
#[test]
fn statusline_feed_passes_json_through_to_wrapped_command() {
    let env = Env::new();
    let claude_settings = env.agent_config_path("claude");
    std::fs::create_dir_all(claude_settings.parent().unwrap()).unwrap();
    // Wrap `cat`, which echoes the JSON it receives on stdin straight back.
    std::fs::write(
        &claude_settings,
        r#"{ "statusLine": { "type": "command", "command": "cat" } }"#,
    )
    .unwrap();
    env.install_agent_hooks("claude");

    let payload = r#"{"session_id":"sess-1","model":{"id":"claude-opus-4-8"}}"#;
    let out = env.run_statusline_feed("claude", payload);
    assert!(
        out.status.success(),
        "feed stderr: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    assert_eq!(
        String::from_utf8_lossy(&out.stdout),
        payload,
        "wrapped command's stdout must be forwarded verbatim"
    );
}

/// A tmux room pins an unset `XDG_CONFIG_HOME` to `$HOME/.config`, so Cursor in
/// the room reads a different `cli-config.json` than Cursor in the shell that
/// ran `rimz start`. Both must see the statusline and agree it is installed.
#[test]
fn cursor_install_from_a_shell_without_xdg_is_current_inside_a_tmux_room() {
    let env = Env::new();
    let shell_install = || {
        env.rimz()
            .env_remove("XDG_CONFIG_HOME")
            .args(["hooks", "install", "cursor"])
            .output()
            .expect("spawn hooks install")
    };
    let out = shell_install();
    assert!(
        out.status.success(),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    for config in [
        env.home_root.join(".cursor/cli-config.json"),
        env.home_root.join(".config/cursor/cli-config.json"),
    ] {
        let text = std::fs::read_to_string(&config)
            .unwrap_or_else(|error| panic!("{}: {error}", config.display()));
        assert!(
            text.contains("rimz statusline feed --source cursor"),
            "{text}"
        );
    }

    let room_install = env
        .rimz()
        .env("XDG_CONFIG_HOME", env.home_root.join(".config"))
        .args(["hooks", "install", "cursor"])
        .output()
        .expect("spawn hooks install");
    let room_stdout = String::from_utf8_lossy(&room_install.stdout);
    assert!(room_stdout.contains("hooks up to date"), "{room_stdout}");
    let shell_again = shell_install();
    let shell_stdout = String::from_utf8_lossy(&shell_again.stdout);
    assert!(shell_stdout.contains("hooks up to date"), "{shell_stdout}");
}

#[test]
fn cursor_statusline_and_stop_hook_merge_rich_context_and_leave_auto_unpriced() {
    let env = Env::new();
    env.record(&env.project_root);
    let config = env.cursor_cli_config_path();
    std::fs::create_dir_all(config.parent().unwrap()).unwrap();
    std::fs::write(
        &config,
        r#"{ "statusLine": { "type": "command", "command": "cat", "padding": 2 } }"#,
    )
    .unwrap();
    env.install_agent_hooks("cursor");

    let transcript = env
        .home_root
        .join(".cursor/projects/fixture/agent-transcripts/sess-cursor/sess-cursor.jsonl");
    std::fs::create_dir_all(transcript.parent().unwrap()).unwrap();
    std::fs::write(
        &transcript,
        "{\"type\":\"turn_ended\",\"status\":\"success\"}\n",
    )
    .unwrap();

    let payload = r#"{
        "session_id": "sess-cursor",
        "model": {
            "id": "default",
            "display_name": "GPT-5.6 Sol 272K Medium",
            "param_summary": "272K Medium",
            "max_mode": false
        },
        "context_window": {
            "context_window_size": 200000,
            "used_percentage": 8.9,
            "current_usage": {
                "input_tokens": 14021,
                "output_tokens": 26,
                "cache_read_input_tokens": 8704,
                "cache_creation_input_tokens": 0
            }
        }
    }"#;
    let out = env.run_statusline_feed("cursor", payload);
    assert!(
        out.status.success(),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    assert_eq!(String::from_utf8_lossy(&out.stdout), payload);

    let out = env.run_statusline_feed("cursor", payload);
    assert!(
        out.status.success(),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    let settled = env
        .agent_contexts()
        .into_iter()
        .find(|record| record.agent_id.as_str() == "sess-cursor")
        .expect("Cursor statusline sidecar");
    assert!(
        settled.context.settle.is_some(),
        "continuous statusline refresh re-derives the transcript-tail settle marker"
    );

    let stop = r#"{
        "hook_event_name": "stop",
        "conversation_id": "sess-cursor",
        "generation_id": "gen-1",
        "status": "completed",
        "model_id": "default",
        "input_tokens": 22725,
        "output_tokens": 26,
        "cache_read_tokens": 8704,
        "cache_write_tokens": 0
    }"#;
    assert!(env.run_installed_hook("cursor", stop).status.success());
    assert!(env.run_installed_hook("cursor", stop).status.success());

    let record = env
        .agent_contexts()
        .into_iter()
        .find(|record| record.agent_id.as_str() == "sess-cursor")
        .expect("Cursor sidecar");
    assert_eq!(record.context.model_id.as_deref(), Some("auto"));
    assert_eq!(
        record.context.model_display_name.as_deref(),
        Some("GPT-5.6 Sol")
    );
    assert_eq!(record.context.effort.as_deref(), Some("medium"));
    let tokens = record.context.tokens.unwrap();
    assert_eq!(tokens.context_window_size, Some(200_000));
    assert_eq!(tokens.used_percentage, Some(9));
    assert_eq!(tokens.current_usage.unwrap().input_tokens, Some(14_021));
    assert_eq!(record.context.cost, None);
}

/// With no wrapped command, the feed prints nothing (Claude falls back to its
/// built-in statusline), captures the per-session context sidecar, and folds it
/// onto the session row once lifecycle creates that row.
#[test]
fn statusline_feed_with_no_wrap_captures_context_and_folds_snapshot() {
    let env = Env::new();
    env.record(&env.project_root);
    env.install_agent_hooks("claude");

    let payload = r#"{
        "session_id": "sess-ctx",
        "model": { "id": "claude-opus-4-8", "display_name": "Opus" },
        "context_window": { "used_percentage": 42 },
        "cost": { "total_cost_usd": 0.5 }
    }"#;
    let out = env.run_statusline_feed("claude", payload);
    assert!(out.status.success());
    assert!(
        out.stdout.is_empty(),
        "no wrap means empty stdout, got: {}",
        String::from_utf8_lossy(&out.stdout)
    );

    let contexts = env.agent_contexts();
    assert_eq!(contexts.len(), 1, "the session's context was captured");
    let record = &contexts[0];
    assert_eq!(record.kind, "claude");
    assert_eq!(record.agent_id, "sess-ctx");
    assert_eq!(record.context.model_display_name.as_deref(), Some("Opus"));
    assert_eq!(
        record.context.tokens.as_ref().unwrap().used_percentage,
        Some(42)
    );

    let start = env.run_installed_hook(
        "claude",
        r#"{ "hook_event_name": "SessionStart", "session_id": "sess-ctx", "permission_mode": "default" }"#,
    );
    assert!(start.status.success());

    let snapshot = env.snapshot_json();
    let agents = snapshot["agents"].as_array().expect("agents array");
    let agent = agents
        .iter()
        .find(|a| a["agent_id"] == "sess-ctx")
        .expect("session agent present");
    assert_eq!(agent["context"]["model_display_name"], "Opus");
    assert_eq!(agent["context"]["tokens"]["used_percentage"], 42);
}

#[test]
fn qwen_statusline_and_hook_fold_into_snapshot() {
    let env = Env::new();
    env.record(&env.project_root);
    rimz::agents::pricing::testkit::seed_cache(
        &env.runtime_paths(),
        r#"{"qwen3-coder-plus":{"input_cost_per_token":0.000001,"output_cost_per_token":0.000005,"cache_read_input_token_cost":0.0000002,"cache_creation_input_token_cost":0.0}}"#,
    );
    env.install_agent_hooks("qwen");
    assert!(env.agent_hooks_installed("qwen"));

    let statusline = json!({
        "session_id": "sess-qwen-rewind",
        "version": "0.19.10",
        "model": {"display_name": "[DeepSeek] deepseek-v4-pro"},
        "context_window": {
            "context_window_size": 1000000,
            "used_percentage": 3.9,
            "current_usage": 38727
        },
        "metrics": {
            "models": {
                "qwen3-coder-plus": {
                    "tokens": {
                        "prompt": 10000,
                        "completion": 2000,
                        "total": 12000,
                        "cached": 7000,
                        "thoughts": 500
                    }
                }
            },
            "files": {"total_lines_added": 17, "total_lines_removed": 4}
        },
        "vim": {"mode": "NORMAL"}
    })
    .to_string();
    let out = env.run_statusline_feed("qwen", &statusline);
    assert!(
        out.status.success(),
        "Qwen statusline stderr: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    assert!(
        out.stdout.is_empty(),
        "unwrapped Qwen statusline is neutral"
    );

    let contexts = env.agent_contexts();
    assert_eq!(contexts.len(), 1);
    let context = &contexts[0];
    assert_eq!(context.agent_id, "sess-qwen-rewind");
    assert_eq!(context.context.agent_version.as_deref(), Some("0.19.10"));
    assert_eq!(
        context.context.model_display_name.as_deref(),
        Some("deepseek-v4-pro")
    );
    assert_eq!(context.context.vim_mode.as_deref(), Some("NORMAL"));
    let tokens = context.context.tokens.as_ref().unwrap();
    assert_eq!(tokens.context_window_size, Some(1_000_000));
    assert_eq!(tokens.used_percentage, Some(4));
    assert_eq!(tokens.current_context_tokens, Some(38_727));
    assert_eq!(tokens.current_usage, None);
    assert_eq!(tokens.session_usage, None);
    let cost = context.context.cost.as_ref().unwrap();
    assert!(cost.total_cost_usd.is_some_and(|usd| usd > 0.0));
    assert_eq!(cost.coverage, rimz::agents::CostCoverage::Session);
    assert_eq!(cost.total_lines_added, Some(17));
    assert_eq!(cost.total_lines_removed, Some(4));

    let transcript = env.project_root.join("qwen-rewound-session.jsonl");
    std::fs::write(
        &transcript,
        include_str!("../../src/agents/adapters/qwen/tests/fixtures/rewound-session.jsonl"),
    )
    .unwrap();
    let hook = json!({
        "hook_event_name": "SessionStart",
        "session_id": "sess-qwen-rewind",
        "source": "startup",
        "transcript_path": transcript
    })
    .to_string();
    let out = env.run_installed_hook("qwen", &hook);
    assert_hook_succeeded_neutral("qwen", out);

    let snapshot = env.snapshot_json();
    let agents = snapshot["agents"].as_array().expect("agents array");
    assert_eq!(
        agents.len(),
        1,
        "statusline and hook fold onto one Qwen row"
    );
    let agent = &agents[0];
    assert_eq!(agent["kind"], "qwen");
    assert_eq!(agent["agent_id"], "sess-qwen-rewind");
    assert_eq!(agent["model"], "qwen-active-final");
    assert_eq!(agent["total_tokens"], 555);
    assert_eq!(agent["context_window"], 333_333);
    assert_eq!(agent["cache_read_input_tokens"], 50);
    assert_eq!(agent["fresh_input_tokens"], 400);
    assert_eq!(agent["output_tokens"], 105);
    assert_eq!(agent["context"]["model_display_name"], "deepseek-v4-pro");
    assert_eq!(agent["context"]["tokens"]["context_window_size"], 1_000_000);
    assert_eq!(agent["context"]["tokens"]["used_percentage"], 4);
    assert_eq!(agent["context"]["tokens"]["current_context_tokens"], 38_727);
    assert!(agent["context"]["tokens"]["current_usage"].is_null());
    assert!(agent["context"]["tokens"]["session_usage"].is_null());
    assert!(
        agent["context"]["cost"]["total_cost_usd"]
            .as_f64()
            .is_some_and(|usd| usd > 0.0)
    );
    assert_eq!(agent["context"]["cost"]["total_lines_added"], 17);
    assert_eq!(agent["context"]["cost"]["total_lines_removed"], 4);
}

#[test]
fn statusline_feed_captures_claude_turn_interruption() {
    let env = Env::new();
    env.record(&env.project_root);
    env.install_agent_hooks("claude");
    let transcript = env.project_root.join("session.jsonl");
    std::fs::write(
        &transcript,
        concat!(
            "{\"type\":\"user\",\"timestamp\":\"2026-06-04T03:01:00.000Z\",",
            "\"message\":{\"content\":\"[Request interrupted by user]\"}}\n",
            "{\"type\":\"system\",\"subtype\":\"turn_duration\"}\n",
        ),
    )
    .unwrap();
    let payload = json!({
        "session_id": "sess-interrupted",
        "transcript_path": transcript,
    })
    .to_string();

    let out = env.run_statusline_feed("claude", &payload);
    assert!(
        out.status.success(),
        "feed stderr: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    let contexts = env.agent_contexts();
    let marker = contexts
        .iter()
        .find(|record| record.agent_id == "sess-interrupted")
        .and_then(|record| record.context.settle)
        .expect("statusline feed persists the transcript interruption marker");
    assert_eq!(marker.outcome, rimz::agents::TurnSettleOutcome::Interrupted);
    assert_eq!(
        marker.at,
        "2026-06-04T03:01:00Z".parse::<Timestamp>().unwrap()
    );
}

/// The `--subagent` feed harvests every task in a `subagentStatusLine` payload
/// into one per-child sidecar, keyed by the task id, and emits nothing when no
/// wrap is configured (Claude renders its own child rows).
#[test]
fn subagent_statusline_feed_writes_one_sidecar_per_task() {
    let env = Env::new();
    env.record(&env.project_root);
    rimz::agents::pricing::testkit::seed_cache(
        &env.runtime_paths(),
        r#"{"child-model":{"input_cost_per_token":0.000001,"output_cost_per_token":0.000005,"cache_read_input_token_cost":0.0000001,"cache_creation_input_token_cost":0.00000125}}"#,
    );
    env.install_agent_hooks("claude");

    let parent_transcript = env.project_root.join("claude-session/chat.jsonl");
    let child_transcript = parent_transcript
        .parent()
        .unwrap()
        .join("subagents/agent-child-1.jsonl");
    std::fs::create_dir_all(child_transcript.parent().unwrap()).unwrap();
    std::fs::write(&parent_transcript, "").unwrap();
    std::fs::write(
        &child_transcript,
        json!({
            "type": "assistant",
            "agentId": "child-1",
            "requestId": "req-1",
            "message": {
                "id": "msg-1",
                "model": "child-model",
                "usage": {"input_tokens": 1000, "output_tokens": 100}
            }
        })
        .to_string()
            + "\n",
    )
    .unwrap();
    let payload = json!({
        "columns": 80,
        "transcript_path": parent_transcript,
        "tasks": [
            {
                "id": "child-1",
                "agentType": "Explore",
                "status": "running",
                "description": "locate the render seam",
                "startTime": 1700000000,
                "tokenCount": 12400
            },
            {
                "id": "child-2",
                "agentType": "review",
                "description": "audit the trust hash",
                "startTime": 1700000055,
                "tokenCount": 3100
            }
        ]
    })
    .to_string();
    let out = env.run_subagent_statusline_feed("claude", &payload);
    assert!(
        out.status.success(),
        "feed stderr: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    assert!(
        out.stdout.is_empty(),
        "no wrap means empty stdout, got: {}",
        String::from_utf8_lossy(&out.stdout)
    );

    let mut records = env.subagent_contexts();
    records.sort_by(|a, b| a.agent_id.cmp(&b.agent_id));
    assert_eq!(records.len(), 2, "one sidecar per task");
    assert_eq!(records[0].agent_id, "child-1");
    assert_eq!(
        records[0].context.description.as_deref(),
        Some("locate the render seam")
    );
    assert_eq!(
        records[0]
            .context
            .usage
            .as_ref()
            .and_then(|usage| usage.input_context_tokens()),
        Some(1_000)
    );
    assert_eq!(records[0].context.model.as_deref(), Some("child-model"));
    let first_cost = records[0]
        .context
        .cost_usd
        .expect("priced child transcript");
    assert!(first_cost > 0.0);
    assert!(
        records[0]
            .usage_cursor
            .as_ref()
            .is_some_and(|cursor| cursor.offset > 0)
    );
    assert!(records[0].context.started_at.is_some());
    assert_eq!(records[1].agent_id, "child-2");
    assert_eq!(records[1].context.usage, None);
    assert_eq!(records[1].context.cost_usd, None);
    assert_eq!(records[1].context.model, None);

    let mut child = std::fs::OpenOptions::new()
        .append(true)
        .open(&child_transcript)
        .unwrap();
    writeln!(
        child,
        "{}",
        json!({
            "type": "assistant",
            "agentId": "child-1",
            "requestId": "req-2",
            "message": {
                "id": "msg-2",
                "model": "child-model",
                "usage": {"input_tokens": 2000, "output_tokens": 200}
            }
        })
    )
    .unwrap();
    drop(child);

    let out = env.run_subagent_statusline_feed("claude", &payload);
    assert!(
        out.status.success(),
        "second feed stderr: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    let grown = env
        .subagent_contexts()
        .into_iter()
        .find(|record| record.agent_id == "child-1")
        .expect("grown child context");
    assert!(grown.context.cost_usd.expect("grown child cost") > first_cost);
    assert_eq!(grown.context.model.as_deref(), Some("child-model"));
    assert_eq!(
        grown
            .context
            .usage
            .as_ref()
            .and_then(|usage| usage.input_context_tokens()),
        Some(2_000)
    );
}

/// A parent transcript beside one priced child transcript, `child-1`'s, under
/// `subagents/` the way Claude lays them out.
fn seed_child_transcript(env: &Env) -> (std::path::PathBuf, std::path::PathBuf) {
    rimz::agents::pricing::testkit::seed_cache(
        &env.runtime_paths(),
        r#"{"child-model":{"input_cost_per_token":0.000001,"output_cost_per_token":0.000005,"cache_read_input_token_cost":0.0000001,"cache_creation_input_token_cost":0.00000125}}"#,
    );
    let parent = env.project_root.join("claude-session/chat.jsonl");
    let child = parent
        .parent()
        .unwrap()
        .join("subagents/agent-child-1.jsonl");
    std::fs::create_dir_all(child.parent().unwrap()).unwrap();
    std::fs::write(&parent, "").unwrap();
    append_child_request(&child, "req-1", 1000);
    (parent, child)
}

fn append_child_request(child: &std::path::Path, request: &str, input_tokens: u64) {
    let mut file = std::fs::OpenOptions::new()
        .create(true)
        .append(true)
        .open(child)
        .unwrap();
    writeln!(
        file,
        "{}",
        json!({
            "type": "assistant",
            "agentId": "child-1",
            "requestId": request,
            "message": {
                "id": format!("msg-{request}"),
                "model": "child-model",
                "usage": {"input_tokens": input_tokens, "output_tokens": 100}
            }
        })
    )
    .unwrap();
}

/// A mod envelope as `rimz.ts` writes it: `$.agent.list()` as Claude returns it,
/// plus a field a newer mod might add.
fn mod_envelope(event: &str, parent: &std::path::Path) -> String {
    json!({
        "v": "1.0.0",
        "event": event,
        "session_id": "parent-session",
        "transcript_path": parent,
        "claude_version": "2.1.326",
        "agent_id": "child-1",
        "from_a_newer_mod": [1, 2],
        "agents": [
            {"id": "child-1", "type": "Explore", "description": "locate the render seam",
             "status": "running", "kind": "local_agent", "startTime": 1_700_000_000_000_i64,
             "model": "claude-haiku-5-5", "cost": {"usd": 9.0},
             "lastRequest": {"effort": "low"}},
            {"id": "child-2", "type": "review", "description": "audit the trust hash",
             "effort": "high", "startTime": 1_700_000_055_000_i64}
        ]
    })
    .to_string()
}

/// The mod feed checks the session in and writes one sidecar per listed child:
/// the list's type, model, effort, description and start, and cost from the
/// child's own transcript (never the list's `cost.usd`), advanced per report.
#[test]
fn mod_feed_writes_one_sidecar_per_listed_child_and_checks_the_session_in() {
    let env = Env::new();
    env.record(&env.project_root);
    let (parent, child) = seed_child_transcript(&env);

    let out = env.run_mod_feed("claude", &mod_envelope("agent.spawn", &parent));
    assert!(
        out.status.success(),
        "feed stderr: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    assert!(out.stdout.is_empty(), "the feed prints nothing");

    let checkins = env.mod_checkins();
    assert_eq!(checkins.len(), 1, "{checkins:?}");
    assert_eq!(checkins[0].kind, "claude");
    assert_eq!(checkins[0].agent_id, "parent-session");
    assert_eq!(checkins[0].mod_version, "1.0.0");
    assert_eq!(checkins[0].provider_version.as_deref(), Some("2.1.326"));

    let mut records = env.subagent_contexts();
    records.sort_by(|a, b| a.agent_id.cmp(&b.agent_id));
    assert_eq!(records.len(), 2, "one sidecar per listed child");
    let first = &records[0];
    assert_eq!(first.agent_id, "child-1");
    assert_eq!(
        first.reporter,
        rimz::store::subagent_context::SubagentReporter::Mod
    );
    assert_eq!(first.context.agent_type.as_deref(), Some("Explore"));
    assert_eq!(
        first.context.description.as_deref(),
        Some("locate the render seam")
    );
    assert_eq!(first.context.effort.as_deref(), Some("low"));
    assert_eq!(
        first.context.started_at,
        Some(jiff::Timestamp::from_second(1_700_000_000).unwrap())
    );
    assert_eq!(
        first.context.model.as_deref(),
        Some("child-model"),
        "the transcript's model names the newest request"
    );
    let first_cost = first.context.cost_usd.expect("priced child transcript");
    assert!(first_cost > 0.0 && first_cost < 1.0, "{first_cost}");
    assert!(
        first
            .usage_cursor
            .as_ref()
            .is_some_and(|cursor| cursor.offset > 0)
    );
    let second = &records[1];
    assert_eq!(second.agent_id, "child-2");
    assert_eq!(second.context.effort.as_deref(), Some("high"));
    assert_eq!(second.context.model, None);
    assert_eq!(second.context.cost_usd, None, "no transcript, no cost");
    assert_eq!(second.usage_cursor, None);

    append_child_request(&child, "req-2", 2000);
    let out = env.run_mod_feed("claude", &mod_envelope("turn.complete", &parent));
    assert!(out.status.success());
    let grown = env
        .subagent_contexts()
        .into_iter()
        .find(|record| record.agent_id == "child-1")
        .unwrap();
    assert!(grown.context.cost_usd.unwrap() > first_cost);
    assert_eq!(
        grown
            .context
            .usage
            .as_ref()
            .and_then(|usage| usage.input_context_tokens()),
        Some(2_000)
    );

    let shorter = json!({
        "v": "1.0.0", "event": "tool.call", "session_id": "parent-session",
        "transcript_path": parent, "agents": [{"id": "child-2", "type": "review"}]
    })
    .to_string();
    assert!(env.run_mod_feed("claude", &shorter).status.success());
    let kept = env
        .subagent_contexts()
        .into_iter()
        .find(|record| record.agent_id == "child-1")
        .unwrap();
    assert_eq!(
        kept, grown,
        "a child the list no longer carries is left as it is"
    );
}

/// What the feed cannot act on exits 0 and writes nothing: an empty, malformed,
/// unknown-event or sessionless envelope, and any envelope outside a room.
#[test]
fn mod_feed_writes_nothing_for_reports_it_cannot_act_on() {
    let env = Env::new();
    env.record(&env.project_root);
    let (parent, _child) = seed_child_transcript(&env);
    let unknown_event = mod_envelope("session.measure", &parent);
    let mut sessionless: Value = serde_json::from_str(&mod_envelope("tool.call", &parent)).unwrap();
    sessionless.as_object_mut().unwrap().remove("session_id");
    for envelope in [
        String::new(),
        "not json".to_owned(),
        "[]".to_owned(),
        unknown_event,
        sessionless.to_string(),
    ] {
        let out = env.run_mod_feed("claude", &envelope);
        assert!(out.status.success(), "{envelope:?}");
        assert!(out.stdout.is_empty(), "{envelope:?}");
    }
    assert!(env.mod_checkins().is_empty());
    assert!(env.subagent_contexts().is_empty());

    let roomless = Env::new();
    let out = roomless.run_mod_feed("claude", &mod_envelope("session.start", &parent));
    assert!(
        out.status.success(),
        "outside a room: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    assert!(out.stdout.is_empty());
    assert!(roomless.mod_checkins().is_empty());
    assert!(roomless.subagent_contexts().is_empty());
}

/// What `$.session.usage()` answered in the live probe.
fn probe_usage() -> Value {
    json!({
        "startedAt": 1_794_967_641_885_i64,
        "context": {"tokens": 38_328, "window": 1_000_000, "percent": 4},
        "rateLimits": [{"kind": "seven_day", "percentUsed": 45,
                        "resetsAt": "2026-11-23T06:00:00.000Z"}],
        "cost": {"usd": 0.00459113}
    })
}

/// A main-loop report of a 1.1.0 mod over `transcript`.
fn main_loop_report(
    session: &str,
    event: &str,
    transcript: &std::path::Path,
    extra: Value,
) -> String {
    let mut envelope = json!({
        "v": "1.1.0", "event": event, "session_id": session,
        "transcript_path": transcript, "claude_version": "2.1.327",
        "usage": probe_usage(),
    });
    envelope
        .as_object_mut()
        .unwrap()
        .extend(extra.as_object().unwrap().clone());
    envelope.to_string()
}

const PROMPT_ROW: &str = r#"{"type":"user","timestamp":"2026-11-18T02:08:30.000Z","message":{"role":"user","content":"run it"}}"#;
const FAST_ROW: &str = r#"{"type":"assistant","timestamp":"2026-11-18T02:08:31.000Z","message":{"model":"claude-opus-5-5","usage":{"input_tokens":3,"cache_read_input_tokens":20000,"output_tokens":9,"speed":"fast"}}}"#;
const INTERRUPTED_ROW: &str = r#"{"type":"user","timestamp":"2026-11-18T02:08:34.490Z","message":{"role":"user","content":[{"type":"text","text":"[Request interrupted by user for tool use]"}]}}"#;
const DIED_ROW: &str = r#"{"type":"assistant","isApiErrorMessage":true,"timestamp":"2026-11-18T02:08:40.000Z","message":{"content":[{"type":"text","text":"API Error: Overloaded"}]}}"#;

fn root_context(env: &Env, session: &str) -> rimz::agents::AgentContext {
    env.agent_contexts()
        .into_iter()
        .find(|record| record.agent_id == session)
        .unwrap_or_else(|| panic!("no sidecar for {session}"))
        .context
}

/// A main-loop report merges the probe's readings and the transcript's fast
/// badge and markers into the session's own sidecar, the same markers a
/// status line push stores for that transcript, and stamps each signal.
#[test]
fn mod_feed_merges_the_readings_and_the_turn_scan_into_the_session_sidecar() {
    let env = Env::new();
    env.record(&env.project_root);
    let transcript = env.project_root.join("main.jsonl");
    std::fs::write(
        &transcript,
        format!("{PROMPT_ROW}\n{FAST_ROW}\n{INTERRUPTED_ROW}\n"),
    )
    .unwrap();

    let out = env.run_mod_feed(
        "claude",
        &main_loop_report("sess", "tool.call", &transcript, json!({})),
    );
    assert!(
        out.status.success(),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    assert!(out.stdout.is_empty());
    let context = root_context(&env, "sess");
    let tokens = context.tokens.as_ref().expect("readings");
    assert_eq!(
        (
            tokens.current_context_tokens,
            tokens.context_window_size,
            tokens.used_percentage
        ),
        (Some(38_328), Some(1_000_000), Some(4))
    );
    assert_eq!(
        context.cost.as_ref().unwrap().total_cost_usd,
        Some(0.00459113)
    );
    let window = &context.rate_limits.as_ref().unwrap().windows[0];
    assert_eq!(window.used_percentage, Some(45));
    assert_eq!(
        window.resets_at,
        Some(Timestamp::from_second(1_795_413_600).unwrap()),
        "ISO resetsAt is the status line's epoch seconds"
    );
    assert_eq!(
        context.fast,
        Some(true),
        "fast from the request's usage.speed"
    );
    let checkin = &env.mod_checkins()[0];
    assert!(checkin.readings_at.is_some() && checkin.turn_report_at.is_some());

    let statusline = json!({"session_id": "line", "transcript_path": transcript}).to_string();
    assert!(
        env.run_statusline_feed("claude", &statusline)
            .status
            .success()
    );
    let settle = context.settle.expect("the scan's interruption");
    assert_eq!(settle.outcome, rimz::agents::TurnSettleOutcome::Interrupted);
    assert_eq!(
        Some(settle),
        root_context(&env, "line").settle,
        "the status line's marker"
    );

    let mut file = std::fs::OpenOptions::new()
        .append(true)
        .open(&transcript)
        .unwrap();
    writeln!(file, "{DIED_ROW}").unwrap();
    let report = main_loop_report(
        "sess",
        "turn.complete",
        &transcript,
        json!({"reason": "answer"}),
    );
    assert!(env.run_mod_feed("claude", &report).status.success());
    assert!(
        env.run_statusline_feed("claude", &statusline)
            .status
            .success()
    );
    let died = root_context(&env, "sess");
    let marker = died.turn_error.expect("the scan's turn death");
    assert_eq!(
        marker.model.as_deref(),
        Some("claude-opus-5-5"),
        "stamped with the model the tail gave the mod"
    );
    assert_eq!(
        Some(rimz::agents::AgentTurnError {
            model: None,
            ..marker
        }),
        root_context(&env, "line").turn_error
    );
    assert_eq!(died.settle, Some(settle), "the interruption stays");
}

/// With no mod report and no status-line push, a Claude session's context,
/// cost and fast badge land from its hooks' transcript reads, and its
/// interruption, turn death and turn-ending denial from the watch refresh.
#[test]
fn claude_session_without_mod_or_status_line_lands_every_reading_and_marker() {
    let env = Env::new();
    env.record(&env.project_root);
    rimz::agents::pricing::testkit::seed_cache(
        &env.runtime_paths(),
        r#"{"claude-opus-5-5":{"input_cost_per_token":0.000005,"output_cost_per_token":0.000025,"cache_read_input_token_cost":0.0000005,"cache_creation_input_token_cost":0.00000625,"max_input_tokens":200000}}"#,
    );
    let session = "quiet-session";
    let transcript = env.project_root.join("quiet.jsonl");
    std::fs::write(&transcript, format!("{PROMPT_ROW}\n{FAST_ROW}\n")).unwrap();
    let hook = |event: &str| {
        let payload = json!({
            "hook_event_name": event, "session_id": session, "source": "startup",
            "prompt": "run it", "transcript_path": transcript,
            "tool_name": "Read", "tool_input": {"file_path": "src/lib.rs"}, "tool_response": {},
        });
        let output = env.run_hook("claude", &payload.to_string());
        assert!(
            output.status.success(),
            "{event}: {}",
            String::from_utf8_lossy(&output.stderr)
        );
    };
    let shown = || {
        let snapshot = env
            .store()
            .snapshot()
            .unwrap()
            .with_agent_context(env.agent_contexts());
        let agent = snapshot
            .agents
            .iter()
            .find(|agent| agent.agent_id.as_str() == session)
            .unwrap();
        (
            agent.effective_status(snapshot.now),
            agent.context_used_tokens(),
        )
    };
    let mut bumps = 0;
    let mut rest_on = |row: &str, stamp: &str| {
        hook("UserPromptSubmit");
        let row = row.replace(stamp, &Timestamp::now().to_string());
        let mut file = std::fs::OpenOptions::new()
            .append(true)
            .open(&transcript)
            .unwrap();
        writeln!(file, "{row}").unwrap();
        bumps += 1;
        file.set_times(
            std::fs::FileTimes::new()
                .set_modified(std::time::SystemTime::now() + Duration::from_secs(60 + bumps)),
        )
        .unwrap();
        drop(file);
        rimz::sidebar::refresh::refresh_session_transcript_context_from_watch(
            &env.runtime_paths(),
            "claude",
            session,
            None,
            None,
            None,
        );
        let (status, _) = shown();
        (status, root_context(&env, session))
    };

    for event in ["SessionStart", "UserPromptSubmit", "PostToolUse"] {
        hook(event);
    }
    let context = root_context(&env, session);
    assert_eq!(
        shown().1,
        Some(20_003),
        "context from the hook-time transcript read: {context:?}"
    );
    assert_eq!(context.fast, Some(true), "fast from the request's speed");
    hook("Stop");
    let cost = root_context(&env, session)
        .cost
        .and_then(|cost| cost.total_cost_usd);
    assert!(
        cost.is_some_and(|usd| usd > 0.0),
        "cost at turn close: {cost:?}"
    );

    let (status, context) = rest_on(INTERRUPTED_ROW, "2026-11-18T02:08:34.490Z");
    assert_eq!(
        context.settle.map(|settle| settle.outcome),
        Some(rimz::agents::TurnSettleOutcome::Interrupted)
    );
    assert_eq!(status, rimz::agents::AgentStatus::Idle, "{context:?}");

    let (status, context) = rest_on(DIED_ROW, "2026-11-18T02:08:40.000Z");
    assert!(context.turn_error.is_some(), "the turn death lands");
    assert_eq!(status, rimz::agents::AgentStatus::Paused, "{context:?}");

    let denied = json!({
        "type": "user", "timestamp": "STAMP", "toolDenialEndsTurn": true,
        "message": {"role": "user", "content": [{"type": "tool_result", "is_error": true,
            "content": "Bash was not run and this turn has ended.", "tool_use_id": "toolu_1"}]},
    });
    let before = context.turn_error;
    let (status, context) = rest_on(&denied.to_string(), "STAMP");
    assert_ne!(
        context.turn_error, before,
        "the denial lands as its own marker"
    );
    assert_eq!(status, rimz::agents::AgentStatus::Failed, "{context:?}");
    assert!(
        env.mod_checkins().is_empty(),
        "no mod report in this session"
    );
}

/// An `aborted` turn end over a transcript still missing its row reads again
/// until the row lands, and stores nothing when it never does; either way the
/// feed ends well inside the mod's 2-second report cap.
#[test]
fn mod_feed_rereads_an_aborted_turn_end_inside_the_report_cap() {
    let env = Env::new();
    env.record(&env.project_root);
    let report = |session: &str, transcript: &std::path::Path| {
        main_loop_report(
            session,
            "turn.complete",
            transcript,
            json!({"reason": "aborted"}),
        )
    };

    let late = env.project_root.join("late.jsonl");
    std::fs::write(&late, format!("{PROMPT_ROW}\n")).unwrap();
    let writer = {
        let late = late.clone();
        std::thread::spawn(move || {
            std::thread::sleep(std::time::Duration::from_millis(150));
            let mut file = std::fs::OpenOptions::new().append(true).open(late).unwrap();
            writeln!(file, "{INTERRUPTED_ROW}").unwrap();
        })
    };
    let started = std::time::Instant::now();
    assert!(
        env.run_mod_feed("claude", &report("late", &late))
            .status
            .success()
    );
    let late_took = started.elapsed();
    writer.join().unwrap();
    assert_eq!(
        root_context(&env, "late")
            .settle
            .map(|settle| settle.outcome),
        Some(rimz::agents::TurnSettleOutcome::Interrupted),
        "the row that landed inside the window"
    );

    let never = env.project_root.join("never.jsonl");
    std::fs::write(&never, format!("{PROMPT_ROW}\n")).unwrap();
    let started = std::time::Instant::now();
    assert!(
        env.run_mod_feed("claude", &report("never", &never))
            .status
            .success()
    );
    let never_took = started.elapsed();
    let context = root_context(&env, "never");
    assert_eq!(context.settle, None, "the reason itself is no marker");
    assert!(context.tokens.is_some(), "the readings still land");
    for took in [late_took, never_took] {
        assert!(took < std::time::Duration::from_secs(2), "{took:?}");
    }
}

/// A report whose usage has an unexpected shape still checks in, and one whose
/// transcript cannot be read still writes its readings without a turn report.
#[test]
fn mod_feed_keeps_what_it_can_from_a_partial_report() {
    let env = Env::new();
    env.record(&env.project_root);
    let missing = env.project_root.join("no-such.jsonl");
    let odd = main_loop_report(
        "odd",
        "tool.call",
        &missing,
        json!({"usage": "soon", "reason": 7}),
    );
    let out = env.run_mod_feed("claude", &odd);
    assert!(
        out.status.success(),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    let unread = main_loop_report("unread", "tool.call", &missing, json!({}));
    assert!(env.run_mod_feed("claude", &unread).status.success());

    let mut checkins = env.mod_checkins();
    checkins.sort_by(|left, right| left.agent_id.as_str().cmp(right.agent_id.as_str()));
    assert_eq!(checkins.len(), 2);
    assert_eq!(checkins[0].agent_id, "odd");
    assert_eq!(
        (checkins[0].readings_at, checkins[0].turn_report_at),
        (None, None)
    );
    assert_eq!(checkins[1].agent_id, "unread");
    assert!(checkins[1].readings_at.is_some());
    assert_eq!(
        checkins[1].turn_report_at, None,
        "no transcript, no turn report"
    );
    assert!(root_context(&env, "unread").tokens.is_some());
}

/// Once the mod has written a child's sidecar, a child status line push for it
/// changes nothing; before that, the status line writes as it always has.
#[test]
fn mod_report_stands_against_a_later_child_status_line_push() {
    let env = Env::new();
    env.record(&env.project_root);
    env.install_agent_hooks("claude");
    let (parent, _child) = seed_child_transcript(&env);
    let push = json!({
        "transcript_path": parent,
        "tasks": [{"id": "child-1", "agentType": "status-line-type", "startTime": 1_700_000_100}]
    })
    .to_string();
    let child_1 = || {
        env.subagent_contexts()
            .into_iter()
            .find(|record| record.agent_id == "child-1")
            .unwrap()
    };

    assert!(
        env.run_subagent_statusline_feed("claude", &push)
            .status
            .success()
    );
    let pushed = child_1();
    assert_eq!(
        pushed.context.agent_type.as_deref(),
        Some("status-line-type")
    );
    assert_eq!(
        pushed.reporter,
        rimz::store::subagent_context::SubagentReporter::StatusLine
    );

    assert!(
        env.run_mod_feed("claude", &mod_envelope("agent.spawn", &parent))
            .status
            .success()
    );
    let reported = child_1();
    assert_eq!(reported.context.agent_type.as_deref(), Some("Explore"));
    assert_eq!(
        reported.usage_cursor, pushed.usage_cursor,
        "the mod resumes the status line's cursor"
    );

    assert!(
        env.run_subagent_statusline_feed("claude", &push)
            .status
            .success()
    );
    assert_eq!(
        child_1(),
        reported,
        "the status line push leaves the mod's record"
    );
}

/// Build the `rimz hooks feed --source codex` command with `RIMZ_CODEX_BIN`
/// pointed at `codex_bin`, mirroring an installed hook. The detached
/// `rimz agents refresh-context` child inherits this env, so it spawns
/// `codex_bin app-server` for its read-only enrichment.
fn codex_hook_with_app_server(env: &Env, codex_bin: &std::path::Path) -> Command {
    let mut cmd = env.rimz();
    cmd.args(["hooks", "feed", "--source", "codex"])
        .env("RIMZ_AGENT_PID", std::process::id().to_string())
        .env("RIMZ_CODEX_BIN", codex_bin)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    cmd
}

/// A Codex turn boundary spawns a detached refresh that reads the app-server
/// (here, a stub) and writes the session's context sidecar with the rich
/// details Claude gets from its statusline: rate-limit windows, model display
/// name, and version. The context gauge (`tokens`) stays `None` — the
/// app-server exposes no read-only token usage, so that stays rollout-sourced.
#[test]
fn codex_turn_boundary_refreshes_context_sidecar_from_app_server() {
    let env = Env::new();
    env.record(&env.project_root);
    let payload = serde_json::to_string(&json!({
        "hook_event_name": "SessionStart",
        "session_id": "sess-codex-rt",
        "approval_policy": "ask",
        "model": "gpt-5.5-codex",
    }))
    .expect("payload");

    let cmd = codex_hook_with_app_server(&env, &codex_appserver_stub());
    let out = env
        .spawn_payload(cmd, &payload)
        .wait_with_output()
        .expect("wait hook");
    env.drain_hooks();
    assert!(
        out.status.success(),
        "stderr: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    assert!(out.stdout.is_empty(), "lifecycle hook is silent");

    // Local context can land synchronously; wait for the detached app-server
    // reading, whose owned fields are published together.
    let deadline = Instant::now() + Duration::from_secs(10);
    let record = loop {
        if let Some(record) = env.agent_contexts().into_iter().find(|record| {
            record.agent_id == "sess-codex-rt" && record.rate_limits_observed_at.is_some()
        }) {
            break record;
        }
        assert!(
            Instant::now() < deadline,
            "codex app-server context was never written"
        );
        std::thread::sleep(Duration::from_millis(50));
    };

    assert_eq!(record.kind, "codex");
    assert_eq!(record.context.source, "codex");
    let limits = record.context.rate_limits.expect("rate limits present");
    // Wire order preserved: primary (300 min) then secondary (10080 min).
    assert_eq!(limits.windows[0].duration_mins, Some(300));
    assert_eq!(limits.windows[0].used_percentage, Some(42));
    assert_eq!(limits.windows[1].duration_mins, Some(10080));
    assert_eq!(limits.windows[1].used_percentage, Some(7));
    assert_eq!(
        record.context.model_display_name.as_deref(),
        Some("GPT-5.5 Codex")
    );
    assert_eq!(
        record.context.effort, None,
        "model/list defaultReasoningEffort is not the session's actual effort"
    );
    assert_eq!(record.context.agent_version.as_deref(), Some("9.9.9"));
    assert!(
        record.context.tokens.is_none(),
        "no read-only token source for Codex — the gauge stays rollout-sourced"
    );
}

#[test]
fn codex_stop_over_error_rollout_writes_turn_error_sidecar() {
    let env = Env::new();
    env.record(&env.project_root);
    let session_id = "sess-codex-error";
    let sessions = env.home_root.join("codex-sessions");
    let day = sessions.join("2026").join("06").join("11");
    std::fs::create_dir_all(&day).expect("mkdir codex sessions");
    std::fs::write(
        day.join(format!("rollout-2026-06-11T07-18-00-{session_id}.jsonl")),
        json!({
            "timestamp": "2026-06-11T07:18:00.000Z",
            "type": "event_msg",
            "payload": {
                "type": "turn_error",
                "message": "You've hit your usage limit",
                "codexErrorInfo": "usageLimitExceeded"
            }
        })
        .to_string()
            + "\n",
    )
    .expect("write rollout");

    let payload = serde_json::to_string(&json!({
        "hook_event_name": "Stop",
        "session_id": session_id,
        "model": "gpt-5.5-codex",
    }))
    .expect("payload");
    let mut cmd = env.hook_command("codex");
    cmd.env("RIMZ_CODEX_SESSIONS", &sessions)
        .env("RIMZ_CODEX_BIN", "/nonexistent/codex-binary-xyz");
    let out = env
        .spawn_payload(cmd, &payload)
        .wait_with_output()
        .expect("wait hook");
    env.drain_hooks();
    assert!(
        out.status.success(),
        "stderr: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    assert!(out.stdout.is_empty(), "lifecycle hook is silent");

    let record = env
        .agent_contexts()
        .into_iter()
        .find(|record| record.agent_id == session_id)
        .expect("turn-error sidecar");
    let marker = record.context.turn_error.expect("turn-error marker");
    assert_eq!(marker.class, rimz::agents::TurnErrorClass::PausedRateLimit);
    assert_eq!(
        marker.at,
        "2026-06-11T07:18:00.000Z".parse::<Timestamp>().unwrap()
    );
    assert_eq!(marker.label.as_deref(), Some("You've hit your usage limit"));

    let snapshot = env.snapshot_json();
    let agent = snapshot["agents"]
        .as_array()
        .expect("agents array")
        .iter()
        .find(|agent| agent["agent_id"].as_str() == Some(session_id))
        .expect("codex agent in snapshot");
    assert_eq!(
        agent["status"].as_str(),
        Some("failed"),
        "Stop over rollout turn_error must not reduce as success"
    );
}

/// The sidebar's idle/account refresh path calls the uniform hidden
/// `agents refresh-usage --kind codex` helper, which reads codex's app-server
/// (its realtime channel, pollable while idle) and merges the windows into the
/// shared provider cache.
#[test]
fn codex_rate_limit_refresh_merges_account_cache_from_app_server() {
    let env = Env::new();
    let claim_id = env.seed_usage_claim("codex");
    let request = rimz::sidebar::refresh::usage::AccountUsageRefreshRequest {
        sub_provider: None,
        workspace_id: env.workspace_id.clone(),
        login: rimz::ids::LoginKey::default_for(rimz::ids::AgentKind::new_unchecked("codex")),
        claim_id: claim_id.parse().expect("valid usage claim id"),
    };
    let out = env
        .rimz()
        .env("RIMZ_CODEX_BIN", codex_appserver_stub())
        .args(rimz::child_process::agent_helper_argv(
            "refresh-usage",
            &request,
        ))
        .output()
        .expect("spawn agents refresh-usage codex");
    assert!(
        out.status.success(),
        "stderr: {}",
        String::from_utf8_lossy(&out.stderr)
    );

    let cache_path = rimz::agents::RateLimitsCache::shared_path(&env.runtime_paths());
    let cache: Value = serde_json::from_slice(&std::fs::read(cache_path).expect("rate cache"))
        .expect("rate cache json");
    assert_eq!(
        cache["entries"]["codex@default"]["limits"]["windows"][0]["used_percentage"], 42,
        "the short window comes from the app-server primary window"
    );
    assert_eq!(
        cache["entries"]["codex@default"]["limits"]["windows"][1]["used_percentage"], 7,
        "the long window comes from the app-server secondary window"
    );
    let credits_path = env.runtime_paths().shared_credits_path();
    let credits: Value =
        serde_json::from_slice(&std::fs::read(credits_path).expect("credits cache"))
            .expect("credits cache json");
    assert_eq!(
        credits["logins"]["codex@default"]["extra_credits"]["known"]["remaining_usd"], 0.74,
        "the app-server credits balance lands in the shared credits cache as dollars"
    );
    assert_eq!(
        credits["logins"]["codex@default"]["plan"], "team",
        "the app-server plan remains available after the session goes idle"
    );
}

#[test]
fn claude_limit_refusal_keeps_the_card_cache_clock_on_the_last_request_that_ran() {
    let env = Env::new();
    env.record(&env.project_root);
    let transcript = env.project_root.join("refused.jsonl");
    let append = |records: &[Value]| {
        let mut file = std::fs::OpenOptions::new()
            .create(true)
            .append(true)
            .open(&transcript)
            .unwrap();
        for record in records {
            writeln!(file, "{record}").unwrap();
        }
    };
    let hook = |event: &str, extra: Value| {
        let mut payload = json!({"hook_event_name": event, "session_id": "sess-refused",
            "cwd": env.project_root, "transcript_path": transcript});
        payload
            .as_object_mut()
            .unwrap()
            .extend(extra.as_object().unwrap().clone());
        let output =
            env.run_installed_hook_in_pane("claude", &payload.to_string(), &[("TMUX_PANE", "%0")]);
        assert!(
            output.status.success(),
            "{event}: {}",
            String::from_utf8_lossy(&output.stderr)
        );
    };
    let prompt = |text: &str| {
        json!({"type": "user", "isSidechain": false, "timestamp": Timestamp::now(),
            "message": {"role": "user", "content": text}})
    };
    let request = || {
        let at = Timestamp::now();
        let record = json!({"type": "api-request", "timestamp": at,
            "querySource": "repl_main_thread"});
        (at, record)
    };
    let usage = json!({"input_tokens": 0, "output_tokens": 0,
        "cache_creation_input_tokens": 0, "cache_read_input_tokens": 0});
    let system = |subtype: &str| {
        let at = Timestamp::now();
        json!({"type": "system", "subtype": subtype, "timestamp": at})
    };

    hook(
        "SessionStart",
        json!({"source": "startup", "model": "claude-sonnet-4-6"}),
    );
    hook("UserPromptSubmit", json!({"prompt": "A request that runs"}));
    let (ran, ran_record) = request();
    append(&[
        prompt("A request that runs"),
        ran_record,
        json!({"type": "assistant", "isSidechain": false, "timestamp": Timestamp::now(),
            "requestId": "req_ran", "message": {"id": "msg_ran", "model": "claude-sonnet-4-6",
                "role": "assistant", "content": [{"type": "text", "text": "Done."}],
                "usage": usage}}),
        system("turn_duration"),
    ]);
    hook("Stop", json!({"last_assistant_message": "Done."}));
    std::thread::sleep(Duration::from_millis(20));
    // Claude's real shape for a refusal: the prompt, a request record, the error entry, and
    // its bookkeeping, then `StopFailure` (real-transcripts.md).
    hook("UserPromptSubmit", json!({"prompt": "A refused request"}));
    let (_, refused_record) = request();
    append(&[
        prompt("A refused request"),
        refused_record,
        json!({"type": "assistant", "isSidechain": false, "timestamp": Timestamp::now(),
            "requestId": "req_refused", "error": "rate_limit", "apiErrorStatus": 429,
            "isApiErrorMessage": true, "message": {"id": "msg_refused", "model": "<synthetic>",
                "role": "assistant", "content": [{"type": "text",
                    "text": "You've hit your limit"}], "usage": usage}}),
        system("informational"),
        system("turn_duration"),
    ]);
    hook(
        "StopFailure",
        json!({"error": "rate_limit", "last_assistant_message": "You've hit your limit"}),
    );

    let snapshot = env.snapshot_json_with_panes(&[tmux_pane("%0", "claude", &env.project_root)]);
    let mut objects = vec![&snapshot];
    let mut caches = Vec::new();
    while let Some(value) = objects.pop() {
        match value {
            Value::Object(map) => {
                caches.extend(map.get("cache").filter(|cache| cache.is_object()));
                objects.extend(map.values());
            }
            Value::Array(items) => objects.extend(items),
            _ => {}
        }
    }
    let ran = ran.to_string();
    assert_eq!(
        caches
            .iter()
            .map(|cache| cache["last_request_at"].as_str())
            .collect::<Vec<_>>(),
        vec![Some(ran.as_str())],
        "{snapshot:#}"
    );
}
