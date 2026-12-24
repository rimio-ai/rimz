//! `rimz doctor` integration tests. Inject store and heartbeat state directly,
//! then run the binary and assert the report. The JSON report is the stable
//! contract checked here; a smoke test pins the human report's shape.

use assert_cmd::assert::OutputAssertExt;
use jiff::Timestamp;
use rimz::agents::lifecycle::LifecycleSignal;
use rimz::agents::{AgentLifecycleObservation, LaunchParams};
use rimz::diag::DiagSink;
use rimz::diag::record::{DiagEnvelope, DiagEvent, RendererExitCause};
use rimz::ids::{AgentKind, MuxName, PaneId, SidebarInstanceId};
use rimz::store::event::{
    EventEnvelope, LastDeathMarker, MessageEventMethod, SessionDeathAgent, SessionDeathCause,
};
use rimz::store::message::{DeliveryGate, MessageRecord, MessageSender, MessageStatus};
use rimz::wakeup::heartbeat::SidebarHeartbeat;
use serde_json::{Value, json};

use crate::common::{Env, trust_codex_hooks, trust_codex_preflight_hooks};
use std::ffi::OsString;
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::process::Output;

fn installed_git_pack(env: &Env) -> PathBuf {
    use crate::common::git::git;
    let repo = env.home_root.join("pack-source");
    std::fs::create_dir_all(repo.join("traits")).unwrap();
    std::fs::write(
        repo.join("rimz-packs.toml"),
        "[[pack]]\nname = 'crew'\ndescription = 'Test crew'\npath = '.'\n",
    )
    .unwrap();
    std::fs::write(repo.join("traits/craft.md"), "Craft.\n").unwrap();
    git(&repo, &["init", "-b", "main"]);
    git(&repo, &["config", "user.name", "Pack Test"]);
    git(&repo, &["config", "user.email", "packs@example.test"]);
    git(&repo, &["config", "commit.gpgsign", "false"]);
    git(&repo, &["add", "."]);
    git(&repo, &["commit", "-m", "fixture"]);
    let source = url::Url::from_directory_path(&repo).unwrap();
    let rimz::packs::InstallSource::Git(source) = source.as_str().parse().unwrap() else {
        panic!("file URL must be a Git source");
    };
    rimz::packs::transaction::Transaction::stage(&env.agents_home(), &source)
        .unwrap()
        .commit()
        .unwrap();
    let record = rimz::packs::Record::read(&env.agents_home()).unwrap();
    env.agents_home()
        .join("packs")
        .join(&record.sources[0].entry)
        .canonicalize()
        .unwrap()
}

#[test]
fn doctor_reports_modified_pack_checkouts_in_json_and_human_output() {
    if crate::common::git::git_missing() {
        return;
    }
    let env = Env::new();
    let checkout = installed_git_pack(&env);
    std::fs::write(checkout.join("traits/craft.md"), "Edited by hand.\n").unwrap();
    let output = env.rimz().args(["doctor", "--json"]).output().unwrap();
    let report = doctor_json(&output);
    let row = &report["packs"]["ready"]["checkouts"][0];
    assert_eq!(row["state"], "modified", "{report}");
    assert_eq!(row["path"], json!(checkout), "{row}");
    assert_eq!(row["packs"], json!(["crew"]), "{row}");
    assert_eq!(row["changed"], json!(["traits/craft.md"]), "{row}");
    assert!(row.get("head").is_none(), "{row}");
    let json_text = String::from_utf8_lossy(&output.stdout);
    let config_position = json_text.find("\"machine_config\"").unwrap();
    let packs_position = json_text.find("\"packs\"").unwrap();
    let sandbox_position = json_text.find("\"sandbox\"").unwrap();
    assert!(
        config_position < packs_position && packs_position < sandbox_position,
        "{json_text}"
    );
    let output = env.rimz().args(["doctor"]).output().unwrap();
    assert!(output.status.success(), "{output:?}");
    let text = String::from_utf8_lossy(&output.stdout);
    for expected in [
        "PACKS",
        "crew",
        "traits/craft.md",
        "overrides",
        "reset --hard",
        "clean -fd",
    ] {
        assert!(text.contains(expected), "missing {expected}: {text}");
    }
}

#[test]
fn doctor_reports_recorded_skipped_settings_in_room_json_and_text() {
    let env = Env::new();
    env.record(&env.project_root);
    let workspace = env.resolve_workspace(&env.project_root);
    let skipped = vec![rimz::workspace::record::SkippedSetting {
        setting: "agents.shell".to_owned(),
        message: "missing shell; fix agents.shell".to_owned(),
    }];
    env.store()
        .set_skipped_settings(&workspace, skipped.clone())
        .unwrap();
    let stub_dir = stub_mux_rooms(&env, StubRoomState::Absent, StubRoomState::Absent);
    let report = doctor_with_mux(&env, &stub_dir, "--zellij");
    assert_eq!(report["mux"]["ready"]["room"]["skipped"], json!(skipped));
    let output = env
        .rimz()
        .args(["--zellij", "doctor"])
        .env("PATH", path_with_only(&[stub_dir]))
        .output()
        .unwrap();
    let text = String::from_utf8_lossy(&output.stdout);
    assert!(
        text.contains("agents.shell") && text.contains("missing shell; fix agents.shell"),
        "{text}"
    );
}

#[test]
fn doctor_reports_saved_agent_shell_and_distinct_path_copies_without_writing() {
    let env = Env::new();
    env.record(&env.project_root);
    std::fs::write(
        env.rimz_home().join("config.toml"),
        "[agents]\nshell = \"bash\"\n",
    )
    .unwrap();
    let first = env.home_root.join("shell-first");
    let second = env.home_root.join("shell-second");
    let alias = env.home_root.join("shell-alias");
    let hit = crate::common::write_path_shim(&first, "bash", "exit 0");
    let other = crate::common::write_path_shim(&second, "bash", "exit 0");
    std::os::unix::fs::symlink(&first, &alias).unwrap();
    env.store()
        .set_room_birth_settings(
            &env.resolve_workspace(&env.project_root),
            Default::default(),
            Some(rimz::workspace::record::AgentShell {
                name: "bash".into(),
                path: hit.clone(),
            }),
        )
        .unwrap();
    let record = env.state_path_for(&env.project_root).workspace_record;
    let before = std::fs::read(&record).unwrap();
    let mux = stub_mux_rooms(&env, StubRoomState::Absent, StubRoomState::Absent);
    let path = path_with_only(&[second, alias, first, mux]);
    let report = doctor_json(
        &env.rimz()
            .args(["--zellij", "doctor", "--json"])
            .env("PATH", &path)
            .output()
            .unwrap(),
    );
    let output = env
        .rimz()
        .args(["--zellij", "doctor"])
        .env("PATH", &path)
        .output()
        .unwrap();
    assert!(output.status.success(), "{output:?}");
    assert_eq!(std::fs::read(&record).unwrap(), before);
    assert_eq!(report["schema"], "rimz.doctor.v1");
    assert_eq!(
        report["mux"]["ready"]["room"]["agent_shell"],
        json!({
            "name": "bash", "path": hit, "saved": true, "also_on_path": [other],
        })
    );
    let text = String::from_utf8(output.stdout).unwrap();
    assert!(
        text.contains(&format!("\"bash\" → {}", hit.display())),
        "{text}"
    );
    assert!(
        text.contains(&format!("rimz config set agents.shell {}", other.display())),
        "{text}"
    );
    assert!(!text.contains("shell-alias/bash"), "{text}");

    std::fs::remove_file(&hit).unwrap();
    let report = doctor_json(
        &env.rimz()
            .args(["--zellij", "doctor", "--json"])
            .env("PATH", &path)
            .output()
            .unwrap(),
    );
    assert_eq!(
        report["mux"]["ready"]["room"]["agent_shell"],
        json!({
            "name": "bash", "path": other, "saved": false, "also_on_path": [],
        })
    );
    let output = env
        .rimz()
        .args(["--zellij", "doctor"])
        .env("PATH", &path)
        .output()
        .unwrap();
    assert!(output.status.success(), "{output:?}");
    let text = String::from_utf8(output.stdout).unwrap();
    for expected in [
        format!("\"bash\" → {}", other.display()),
        format!(
            "(saved path {} is no longer a file; each launch looks it up)",
            hit.display()
        ),
    ] {
        assert!(text.contains(&expected), "{text}");
    }
    assert!(!text.contains(&format!("→ {}", hit.display())), "{text}");
    assert_eq!(std::fs::read(record).unwrap(), before);
}

#[test]
fn doctor_agent_shell_falls_back_or_is_omitted_for_non_bare_values() {
    let env = Env::new();
    env.record(&env.project_root);
    let mux = stub_mux_rooms(&env, StubRoomState::Absent, StubRoomState::Absent);
    let hit = crate::common::write_path_shim(&mux, "bash", "exit 0");
    let actual = [
        "[agents]\nshell = \"bash\"\n",
        "[agents]\nshell = \"missing-shell\"\n",
        "[agents]\nshell = \"/bin/sh\"\n",
        "",
    ]
    .map(|config| {
        std::fs::write(env.rimz_home().join("config.toml"), config).unwrap();
        let report = doctor_with_mux(&env, &mux, "--zellij");
        report["mux"]["ready"]["room"].get("agent_shell").cloned()
    });
    assert_eq!(
        actual,
        [
            Some(json!({"name": "bash", "path": hit, "saved": false, "also_on_path": []})),
            Some(
                json!({"name": "missing-shell", "path": null, "saved": false, "also_on_path": []})
            ),
            None,
            None,
        ]
    );
}

#[test]
fn doctor_empty_dir_omits_accounts_that_fresh_launches_can_grant() {
    let env = Env::new();
    let report = doctor_json(&env.rimz().args(["doctor", "--json"]).output().unwrap());
    assert_eq!(report["empty_dir"]["rows"], json!([]));
    crate::common::write_definition(
        &env,
        "subagents",
        "research",
        "description: Research\nharness: claude\ntools: [Read]\nempty-dir: true",
        "Research.",
    );
    env.rimz()
        .args(["accounts", "add", "claude", "work"])
        .output()
        .unwrap();
    let report = doctor_json(&env.rimz().args(["doctor", "--json"]).output().unwrap());
    assert_eq!(report["empty_dir"]["rows"], json!([]));
    let output = env.rimz().arg("doctor").output().unwrap();
    let text = String::from_utf8_lossy(&output.stdout);
    assert!(!text.contains("EMPTY-DIR"), "{text}");
    let bin = crate::common::write_env_dump_shim(&env, "claude");
    env.rimz()
        .env("PATH", crate::common::path_with_front(&bin))
        .args(["trust", "grant", "--empty-dir"])
        .output()
        .unwrap();
    let report = doctor_json(&env.rimz().args(["doctor", "--json"]).output().unwrap());
    assert_eq!(report["empty_dir"]["rows"], json!([]));
}

#[test]
fn doctor_empty_dir_merges_manual_accounts_but_keeps_json_per_account() {
    let env = Env::new();
    for (name, kind) in [
        ("critic", "codex"),
        ("newcomer", "codex"),
        ("reader", "claude"),
    ] {
        crate::common::write_definition(
            &env,
            "subagents",
            name,
            &format!("description: Research\nharness: {kind}\ntools: [Read]\nempty-dir: true"),
            "Research.",
        );
    }
    let work = env.home_root.join("codex-work");
    let output = env
        .rimz()
        .args(["accounts", "add", "codex", "work", "--home"])
        .arg(&work)
        .output()
        .unwrap();
    assert!(output.status.success(), "{output:?}");
    let empty = env.rimz_home().join("empty");
    for config in [env.agent_config_path("codex"), work.join("config.toml")] {
        std::fs::create_dir_all(config.parent().unwrap()).unwrap();
        std::fs::write(
            config,
            format!(
                "[projects.{}]\ntrust_level = 'untrusted'\n",
                toml::Value::String(empty.display().to_string())
            ),
        )
        .unwrap();
    }
    std::fs::write(env.home_root.join(".claude.json"), "{ malformed").unwrap();
    let report = doctor_json(&env.rimz().args(["doctor", "--json"]).output().unwrap());
    assert_eq!(
        report["empty_dir"]["rows"].as_array().unwrap().len(),
        3,
        "{report}"
    );
    let output = env.rimz().arg("doctor").output().unwrap();
    let text = String::from_utf8_lossy(&output.stdout);
    let section = text
        .split("EMPTY-DIR\n")
        .nth(1)
        .unwrap()
        .split("\n\n")
        .next()
        .unwrap();
    assert_eq!(
        section
            .lines()
            .filter(|line| line.contains("start in your project, not the empty folder"))
            .count(),
        2,
        "{section}"
    );
    assert!(section.contains("default, work"), "{section}");
    assert!(
        text.contains(concat!(
            "critic, newcomer start in your project: codex (default, work) ",
            "saved the empty folder as untrusted"
        )),
        "{text}"
    );
    assert!(
        text.contains(
            "reader starts in your project: claude (default) cannot write its folder trust"
        ),
        "{text}"
    );
    assert_eq!(
        text.matches("fix: pick Open restricted in the pane, or trust the folder in Codex")
            .count(),
        1,
        "{text}"
    );
}

#[test]
fn doctor_empty_dir_reports_kindless_inheriting_subagent_on_fallback_kinds() {
    let env = Env::new();
    crate::common::write_definition(
        &env,
        "subagents",
        "general",
        "description: General\nmodel: inherit\ncapabilities: [read]\nempty-dir: true",
        "Research.",
    );
    std::fs::write(env.home_root.join(".claude.json"), "{ malformed").unwrap();
    let report = doctor_json(&env.rimz().args(["doctor", "--json"]).output().unwrap());
    let rows = report["empty_dir"]["rows"].as_array().unwrap();
    assert!(
        rows.iter().any(|row| {
            row["kind"] == "claude"
                && row["profiles"]
                    .as_array()
                    .is_some_and(|profiles| profiles.iter().any(|name| name == "general"))
        }),
        "kindless inheriting empty-dir subagent must appear on fallback kinds: {report}"
    );
}

#[test]
fn doctor_empty_dir_warns_for_exact_key_grok_until_folder_trust_is_disabled() {
    let env = Env::new();
    crate::common::write_definition(
        &env,
        "subagents",
        "grok-research",
        "description: Research\nharness: grok\ntools: [Read]\nempty-dir: true",
        "Research.",
    );
    let report = doctor_json(&env.rimz().args(["doctor", "--json"]).output().unwrap());
    let rows = report["empty_dir"]["rows"].as_array().unwrap();
    assert_eq!(rows.len(), 1, "{report}");
    assert_eq!(rows[0]["kind"], "grok");
    assert_eq!(rows[0]["state"], "undecided");
    let fix = rows[0]["fix"].as_str().unwrap();
    assert!(
        fix.contains("trusts each folder separately")
            && !fix.contains("rimz trust grant --empty-dir"),
        "{fix}"
    );
    let output = env.rimz().arg("doctor").output().unwrap();
    let text = String::from_utf8_lossy(&output.stdout);
    assert!(
        text.contains(
            "grok-research starts in your project: grok (default) trusts each folder separately"
        ),
        "{text}"
    );
    assert!(
        !text.contains("rimz trust grant --empty-dir"),
        "doctor must not suggest --empty-dir for grok: {text}"
    );

    // When Grok folder trust is disabled, empty-dir applies and doctor omits the row.
    let grok_home = env.home_root.join(".grok");
    std::fs::create_dir_all(&grok_home).unwrap();
    std::fs::write(
        grok_home.join("config.toml"),
        "[folder_trust]\nenabled = false\n",
    )
    .unwrap();
    let report = doctor_json(&env.rimz().args(["doctor", "--json"]).output().unwrap());
    assert_eq!(report["empty_dir"]["rows"], json!([]));
}

#[test]
fn doctor_empty_dir_accepts_empty_codex_stubs() {
    let env = Env::new();
    let paths = env.store().paths().clone();
    for parent in [paths.empty_dir_root(), paths.empty_room_dir()] {
        for name in [".agents", ".aws", ".codex", ".git"] {
            std::fs::create_dir_all(parent.join(name)).unwrap();
        }
    }
    let checks = [&env.home_root, &env.project_root].map(|cwd| {
        let report = doctor_json(
            &env.rimz()
                .current_dir(cwd)
                .args(["doctor", "--json"])
                .output()
                .unwrap(),
        );
        report["empty_dir"]["check"].clone()
    });
    assert_eq!(checks, [json!({"ready": null}), json!({"ready": null})]);
}

#[test]
fn doctor_empty_dir_reports_dirty_root_without_workspace() {
    let env = Env::new();
    let root = env.rimz_home().join("empty");
    std::fs::create_dir_all(&root).unwrap();
    let stray = root.join("CLAUDE.md");
    std::fs::write(&stray, "instructions").unwrap();
    let report = doctor_json(
        &env.rimz()
            .current_dir(&env.home_root)
            .args(["doctor", "--json"])
            .output()
            .unwrap(),
    );
    let error = report["empty_dir"]["check"]["unavailable"]["error"]
        .as_str()
        .expect("dirty-root diagnostic");
    assert!(
        error.contains(stray.to_str().unwrap()) && error.contains("remove it"),
        "{error}"
    );
    let output = env
        .rimz()
        .current_dir(&env.home_root)
        .arg("doctor")
        .output()
        .unwrap();
    assert!(String::from_utf8_lossy(&output.stdout).contains(stray.to_str().unwrap()));
    std::fs::remove_file(stray).unwrap();
    let paths = env.store().paths().clone();
    std::fs::create_dir_all(paths.empty_room_dir()).unwrap();
    let stray = paths.empty_room_dir().join("CLAUDE.md");
    std::fs::write(&stray, "instructions").unwrap();
    let report = doctor_json(&env.rimz().args(["doctor", "--json"]).output().unwrap());
    let error = report["empty_dir"]["check"]["unavailable"]["error"]
        .as_str()
        .expect("dirty-room diagnostic");
    assert!(
        error.contains(stray.to_str().unwrap()) && error.contains("remove it"),
        "{error}"
    );
}

#[test]
fn doctor_reports_installed_but_disabled_copilot_hooks() {
    let env = Env::new();
    env.install_agent_hooks("copilot");
    let settings = env.home_root.join(".copilot/settings.json");
    let mut document: Value = serde_json::from_slice(&std::fs::read(&settings).unwrap()).unwrap();
    document["disableAllHooks"] = serde_json::json!(true);
    std::fs::write(&settings, serde_json::to_vec(&document).unwrap()).unwrap();
    let output = env.rimz().args(["doctor", "--json"]).output().unwrap();
    let report = doctor_json(&output);
    let row = hook(report["hooks"].as_array().unwrap(), "copilot");
    assert_eq!(row["status"]["state"], "installed_disabled");
    for part in [settings.to_str().unwrap(), "disableAllHooks", "false"] {
        assert!(fix(row).contains(part), "{row}");
    }
    let output = env.rimz().arg("doctor").output().unwrap();
    let rendered = String::from_utf8_lossy(&output.stdout);
    assert!(rendered.contains("installed, disabled"), "{rendered}");
}

#[test]
fn doctor_reports_installed_but_disabled_managed_integration_hooks() {
    let env = Env::new();
    env.install_agent_hooks("omp");

    let baseline = doctor_json(&env.rimz().args(["doctor", "--json"]).output().unwrap());
    let row = hook(baseline["hooks"].as_array().unwrap(), "omp");
    assert_eq!(row["status"]["state"], "installed");

    let output = env
        .rimz()
        .args(["doctor", "--json"])
        .env("PI_CODING_AGENT_DIR", "/tmp/elsewhere")
        .output()
        .unwrap();
    let report = doctor_json(&output);
    let row = hook(report["hooks"].as_array().unwrap(), "omp");
    assert_eq!(row["status"]["state"], "installed_disabled");
    for part in ["PI_CODING_AGENT_DIR", "unset"] {
        assert!(fix(row).contains(part), "{row}");
    }

    let rendered_output = env
        .rimz()
        .arg("doctor")
        .env("PI_CODING_AGENT_DIR", "/tmp/elsewhere")
        .output()
        .unwrap();
    let rendered = String::from_utf8_lossy(&rendered_output.stdout);
    assert!(rendered.contains("installed, disabled"), "{rendered}");
}

/// The shipped-server rows come from each detected kind's installed server file: agy's plugin
/// `mcp_config.json` reads current, then drifted, missing, and disabled by its `config.json`.
#[test]
fn doctor_reports_the_shipped_antigravity_mcp_server() {
    let env = Env::new();
    let bin = crate::common::write_failing_agent_shim(&env, "agy", 0);
    let path = format!(
        "{}:{}",
        bin.display(),
        std::env::var("PATH").unwrap_or_default()
    );
    let install = env
        .rimz()
        .args(["hooks", "install", "antigravity"])
        .env("PATH", &path)
        .output()
        .unwrap();
    assert!(install.status.success(), "{install:?}");
    let config = env.home_root.join(".gemini/config");
    let server = config.join("plugins/rimz/mcp_config.json");
    let row = || {
        let report = doctor_json(
            &env.rimz()
                .args(["doctor", "--json"])
                .env("PATH", &path)
                .output()
                .unwrap(),
        );
        let rows = report["mcp_servers"].as_array().unwrap().clone();
        let mut rows = rows.into_iter().filter(|row| row["kind"] == "antigravity");
        let row = rows.next().expect("an antigravity row");
        assert!(rows.next().is_none(), "one row per kind");
        row
    };
    let fix = json!("run `rimz hooks install antigravity`");
    let current = row();
    assert_eq!(current["status"], "current", "{current}");
    assert_eq!(current["config"], json!(server), "{current}");
    assert!(current.get("fix").is_none(), "{current}");
    std::fs::write(&server, r#"{"mcpServers": {}}"#).unwrap();
    let drifted = row();
    assert_eq!(
        (&drifted["status"], &drifted["fix"]),
        (&json!("drifted"), &fix)
    );
    std::fs::remove_file(&server).unwrap();
    let missing = row();
    assert_eq!(
        (&missing["status"], &missing["fix"]),
        (&json!("missing"), &fix)
    );
    env.install_agent_hooks("antigravity");
    std::fs::write(
        config.join("config.json"),
        r#"{"plugins": {"rimz": {"enabled": false}}}"#,
    )
    .unwrap();
    let disabled = row();
    assert_eq!(disabled["status"], "disabled", "{disabled}");
}

#[test]
fn doctor_counts_antigravity_customization_budget_overflow_and_heals_legacy_agents() {
    let env = Env::new();
    let bin = crate::common::write_failing_agent_shim(&env, "agy", 0);
    let install = env
        .rimz()
        .args(["hooks", "install", "antigravity"])
        .env("PATH", &bin)
        .output()
        .unwrap();
    assert!(install.status.success(), "{install:?}");

    let budget_row = || {
        let report = doctor_json(
            &env.rimz()
                .args(["doctor", "--json"])
                .env("PATH", &bin)
                .output()
                .unwrap(),
        );
        let rows = report["customization_budgets"].as_array().unwrap().clone();
        let mut rows = rows.into_iter().filter(|row| row["kind"] == "antigravity");
        let row = rows.next().expect("an antigravity budget row");
        assert!(rows.next().is_none(), "one row per kind");
        row
    };

    let baseline = budget_row();
    assert_eq!(baseline["status"], "ok", "{baseline}");
    assert_eq!(baseline["warn_tokens"], 16_000, "{baseline}");
    assert_eq!(baseline["limit_tokens"], 20_000, "{baseline}");
    assert_eq!(baseline["unhidden_rimz_agents"], 0, "{baseline}");
    assert!(baseline.get("fix").is_none(), "{baseline}");

    let config = env.home_root.join(".gemini/config");
    let skill_dir = config.join("skills/heavy");
    std::fs::create_dir_all(&skill_dir).unwrap();
    std::fs::write(
        skill_dir.join("SKILL.md"),
        format!(
            "---\nname: heavy\ndescription: {}\n---\nBody.\n",
            "s".repeat(51_000)
        ),
    )
    .unwrap();
    let near = budget_row();
    assert_eq!(near["status"], "near_limit", "{near}");
    assert!(
        near["fix"]
            .as_str()
            .unwrap()
            .contains("disable or trim unused skills"),
        "{near}"
    );
    let human_near = String::from_utf8_lossy(
        &env.rimz()
            .args(["doctor", "--color", "never"])
            .env("PATH", &bin)
            .output()
            .unwrap()
            .stdout,
    )
    .into_owned();
    assert!(human_near.contains("near budget"), "{human_near}");
    assert!(
        human_near.contains("✗ HOOKS: antigravity: ~")
            && human_near.contains("fix: disable or trim unused skills"),
        "{human_near}"
    );

    std::fs::remove_dir_all(&skill_dir).unwrap();
    let agents_dir = config.join("plugins/rimz/agents");
    std::fs::create_dir_all(&agents_dir).unwrap();
    for idx in 0..8 {
        std::fs::write(
            agents_dir.join(format!("rimz-legacy-{idx:012x}.md")),
            format!(
                "---\nname: rimz-legacy-{idx:012x}\ndescription: \"{}\"\nmainAgent: true\ntools: [read_file]\n---\nBody.\n",
                "a".repeat(8_000)
            ),
        )
        .unwrap();
    }
    let over = budget_row();
    assert_eq!(over["status"], "over_limit", "{over}");
    assert_eq!(over["unhidden_rimz_agents"], 8, "{over}");
    assert!(
        over["fix"]
            .as_str()
            .unwrap()
            .contains("rimz hooks install antigravity"),
        "{over}"
    );

    let heal = env
        .rimz()
        .args(["hooks", "install", "antigravity"])
        .env("PATH", &bin)
        .output()
        .unwrap();
    assert!(heal.status.success(), "{heal:?}");
    let healed = budget_row();
    assert_eq!(healed["status"], "ok", "{healed}");
    assert_eq!(healed["unhidden_rimz_agents"], 0, "{healed}");
    assert!(healed.get("fix").is_none(), "{healed}");
    let human_healed = String::from_utf8_lossy(
        &env.rimz()
            .args(["doctor", "--color", "never"])
            .env("PATH", &bin)
            .output()
            .unwrap()
            .stdout,
    )
    .into_owned();
    assert!(
        human_healed.contains("· antigravity: ~")
            && !human_healed.contains("✗ HOOKS: antigravity:"),
        "{human_healed}"
    );
}

#[test]
fn doctor_reports_saved_untrusted_without_a_grant_fix() {
    let env = Env::new();
    let bin = crate::common::write_env_dump_shim(&env, "codex");
    let config = env.home_root.join("codex.toml");
    let original = format!(
        "[projects.{}]\ntrust_level = \"untrusted\"\n",
        toml::Value::String(env.project_root.display().to_string())
    );
    std::fs::write(&config, &original).unwrap();
    let output = env
        .rimz()
        .args(["doctor", "--json"])
        .env("PATH", &bin)
        .env("RIMZ_CODEX_CONFIG", &config)
        .output()
        .unwrap();
    let report = doctor_json(&output);
    let row = &report["folder_trust"]["ready"]["rows"][0];
    assert_eq!(row["state"], "restricted");
    assert!(row["fix"].as_str().unwrap().contains("Open restricted"));
    let output = env
        .rimz()
        .arg("doctor")
        .env("PATH", &bin)
        .env("RIMZ_CODEX_CONFIG", &config)
        .output()
        .unwrap();
    let stdout = String::from_utf8_lossy(&output.stdout);
    assert!(stdout.contains("restricted (saved untrusted)"), "{stdout}");
    assert_eq!(std::fs::read_to_string(config).unwrap(), original);
}

#[test]
fn doctor_reports_folder_trust_without_writing() {
    let env = Env::new();
    std::fs::create_dir(env.project_root.join(".git")).unwrap();
    std::fs::write(env.project_root.join(".git/HEAD"), "ref: refs/heads/main\n").unwrap();
    let bin = crate::common::write_env_dump_shim(&env, "codex");
    let config = env.home_root.join("codex.toml");
    std::fs::write(&config, "").unwrap();
    let output = env
        .rimz()
        .args(["doctor", "--json"])
        .env("PATH", &bin)
        .env("RIMZ_CODEX_CONFIG", &config)
        .output()
        .unwrap();
    let report = doctor_json(&output);
    let row = &report["folder_trust"]["ready"]["rows"][0];
    assert_eq!(row["kind"], "codex");
    assert_eq!(row["login"], "default");
    assert_eq!(row["state"], "undecided");
    assert!(
        row["fix"]
            .as_str()
            .unwrap()
            .contains("rimz trust grant --harness codex")
    );
    assert_eq!(std::fs::read_to_string(config).unwrap(), "");
    let output = env.rimz().arg("doctor").env("PATH", &bin).output().unwrap();
    assert!(String::from_utf8_lossy(&output.stdout).contains("FOLDER TRUST"));
}

#[test]
fn doctor_accounts_report_dangling_pins_and_blocked_inheritance() {
    doctor_failed_account(false);
}

#[test]
fn doctor_accounts_report_blocked_inheritance() {
    doctor_failed_account(true);
}

fn doctor_failed_account(blocked_only: bool) {
    let env = Env::new();
    env.record(&env.project_root);
    env.store()
        .switch_room_login(
            &env.resolve_workspace(&env.project_root),
            &AgentKind::new_unchecked("claude"),
            &"gone".parse().unwrap(),
        )
        .unwrap();
    env.write_config(&env.project_root, "[accounts]\ncodex = 'team'\n");
    let output = crate::common::hermetic_providers(&env, &mut env.rimz())
        .args(["doctor", "--json"])
        .output()
        .unwrap();
    let report = doctor_json(&output);
    let rows = report["accounts"]["ready"]["rows"].as_array().unwrap();
    if !blocked_only {
        let gone = rows
            .iter()
            .find(|row| row["kind"] == "claude" && row["name"] == "gone")
            .expect("doctor retains the dangling pin");
        assert_eq!(gone["room"], false);
        assert!(
            gone["problem"]
                .as_str()
                .unwrap()
                .contains("unknown claude account")
        );
        let output = crate::common::hermetic_providers(&env, &mut env.rimz())
            .arg("doctor")
            .output()
            .unwrap();
        assert!(output.status.success());
        let human = String::from_utf8_lossy(&output.stdout);
        assert!(
            human.lines().any(|line| line.contains("claude")
                && line.contains("gone")
                && line.contains("this room")),
            "{human}"
        );
        assert!(human.contains("rimz trust grant account:codex"), "{human}");
    }
    let blocked = rows
        .iter()
        .find(|row| row["kind"] == "codex" && !row["problem"].is_null())
        .expect("doctor reports the blocked inherited kind");
    let problem = blocked["problem"].as_str().unwrap();
    assert!(
        problem.contains("account:codex")
            && problem.contains("held (new)")
            && problem.contains("rimz trust grant account:codex"),
        "{problem}"
    );
    assert_eq!(blocked["room"], false);
    assert!(
        !rows
            .iter()
            .any(|row| row["kind"] == "pi" && !row["problem"].is_null()),
        "holding account:codex must not poison unrelated kinds: {rows:?}"
    );
}

fn inject_lifecycle(
    env: &Env,
    agent_kind: &str,
    agent_id: &str,
    signal: LifecycleSignal,
    branch: Option<&str>,
) {
    inject_lifecycle_with_launch(
        env,
        agent_kind,
        agent_id,
        signal,
        branch,
        LaunchParams::default(),
    );
}

fn inject_lifecycle_with_launch(
    env: &Env,
    agent_kind: &str,
    agent_id: &str,
    signal: LifecycleSignal,
    branch: Option<&str>,
    launch: LaunchParams,
) {
    let mut obs = AgentLifecycleObservation {
        launch_id: None,
        on_screen: None,
        state_snapshot: None,
        ask_queue: None,
        agent_id: Some(agent_id.into()),
        agent_name: None,
        launch,
        signal,
        end_reason: None,
        subagent_outcome: None,
        agent_pid: None,
        account_key: None,
        agent_process_start: None,
        runtime_owner: None,
        worktree_path: Some(env.project_root.display().to_string()),
        worktree_branch: branch.map(ToOwned::to_owned),
        task: None,
        prompt: None,
        description: None,
        transcript_path: None,
        origin: None,
        compacted_from: None,
        retired_context_tokens: None,
        compaction_evidence: None,
        usage: rimz::agents::AgentUsageSummary::default(),
        pane_id: None,
        pane_stamp: None,
        parent_agent_id: None,
        background_shells: None,
        background_scripts: None,
        script_ask: false,
    };
    crate::common::wait::stamp_hook_lane(env, &mut obs);
    let envelope = EventEnvelope::agent_lifecycle(
        env.workspace_id.clone(),
        "test-session",
        agent_kind,
        "SessionStart",
        &obs,
    );
    env.store().append_event(&envelope).expect("append");
}

/// Run `rimz doctor --json …` and parse the report, failing loudly on a non-zero
/// exit or non-JSON stdout.
fn doctor_json(output: &Output) -> Value {
    assert!(
        output.status.success(),
        "doctor failed: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    serde_json::from_slice(&output.stdout).expect("doctor --json emits valid json")
}

#[test]
fn doctor_account_standing_is_cache_only_and_empty_paid_credits_are_not_exhaustion() {
    let env = Env::new();
    env.record(&env.project_root);
    let output = env
        .rimz()
        .args(["accounts", "add", "codex", "team"])
        .output()
        .unwrap();
    assert!(output.status.success(), "{output:?}");
    let now = Timestamp::now();
    let reset = now + std::time::Duration::from_secs(3600);
    inject_lifecycle_with_launch(
        &env,
        "codex",
        "limit-agent",
        LifecycleSignal::TurnStarted { turn_id: None },
        Some("main"),
        LaunchParams {
            login: Some("team".parse().unwrap()),
            ..LaunchParams::default()
        },
    );
    let mut context = rimz::agents::AgentContext::new("codex", now);
    context.turn_error = Some(rimz::agents::AgentTurnError {
        model: None,
        ended_turn: false,
        class: rimz::agents::TurnErrorClass::PausedRateLimit,
        at: Timestamp::now(),
        label: Some("limit reached".into()),
        refill_at: None,
    });
    rimz::store::agent_context::write(
        &env.runtime_paths(),
        "codex",
        "limit-agent",
        &context,
        None,
        false,
    )
    .unwrap();
    let key = "codex@team".parse().unwrap();
    let mut cache = rimz::agents::account::RateLimitsCache::default();
    cache.entries.insert(key, serde_json::from_value(json!({
        "limits": {"windows": [{"duration_mins": 300, "used_percentage": 100, "resets_at": reset, "observed_at": now}]}
    })).unwrap());
    env.publish_rate_limits(&cache);
    let credit_time = now - std::time::Duration::from_secs(60);
    let credits = serde_json::to_vec(&json!({
        "refreshed_at_ms": credit_time.as_millisecond(),
        "logins": {"codex@team": {"ok": true, "observed_at_ms": credit_time.as_millisecond(),
            "extra_credits": {"known": {"remaining_usd": 0.0}}}}
    }))
    .unwrap();
    let credits_path = env.runtime_paths().shared_credits_path();
    std::fs::write(&credits_path, &credits).unwrap();
    for (used, resets_at, expected) in [
        (100, Some(reset), "spent"),
        (100, None, "exhausted"),
        (84, Some(reset), "ready"),
    ] {
        let entry = cache.entries.values_mut().next().unwrap();
        entry.limits.windows[0].used_percentage = Some(used);
        entry.limits.windows[0].resets_at = resets_at;
        env.publish_rate_limits(&cache);
        let report = doctor_json(&env.rimz().args(["doctor", "--json"]).output().unwrap());
        let row = report["accounts"]["ready"]["rows"]
            .as_array()
            .unwrap()
            .iter()
            .find(|row| row["kind"] == "codex" && row["name"] == "team")
            .unwrap();
        assert_eq!(row["usage"]["standing"], expected, "{row}");
        assert_eq!(row["usage"]["read_at"], json!(now));
        let agent = &report["agents"]["rows"][0];
        assert_eq!(agent["account"], "codex@team", "{report}");
        assert_eq!(
            agent["attributed_to_account"],
            expected != "ready",
            "{report}"
        );
        assert_eq!(
            row["usage"]["agents"].as_array().unwrap().len(),
            usize::from(expected != "ready")
        );
        assert_eq!(
            row["usage"]["resets_at"],
            json!(if expected == "spent" { resets_at } else { None })
        );
        assert_eq!(std::fs::read(&credits_path).unwrap(), credits);
    }
    cache.entries.values_mut().next().unwrap().limits.windows[0].observed_at = None;
    env.publish_rate_limits(&cache);
    let report = doctor_json(&env.rimz().args(["doctor", "--json"]).output().unwrap());
    let row = report["accounts"]["ready"]["rows"]
        .as_array()
        .unwrap()
        .iter()
        .find(|row| row["kind"] == "codex" && row["name"] == "team")
        .unwrap();
    assert_eq!(
        row["usage"]["read_at"],
        json!(Timestamp::from_millisecond(credit_time.as_millisecond()).unwrap())
    );
}

fn write_throttle_config(env: &Env, text: impl AsRef<str>) -> std::io::Result<()> {
    let mut tables: toml::Table = toml::from_str(text.as_ref()).unwrap();
    let core_path = env.rimz_home().join("config.toml");
    let mut core: toml::Table =
        toml::from_str(&std::fs::read_to_string(&core_path).unwrap_or_default()).unwrap();
    if let Some(throttle) = tables.remove("throttle") {
        core.insert("throttle".into(), throttle);
    }
    std::fs::write(core_path, toml::to_string(&core).unwrap())?;
    std::fs::write(
        env.rimz_home().join("loop.toml"),
        toml::to_string(&tables).unwrap(),
    )
}

#[test]
fn doctor_reads_fresh_throttle_disk_floors_without_admitting() {
    let env = Env::new();
    for (floor, free, held) in [
        (true, 12_000_000_000u64, true),
        (true, 20_000_000_000, false),
        (false, 1, false),
    ] {
        write_throttle_config(
            &env,
            format!(
                concat!(
                    "[throttle]\n{}",
                    "[tasks.first]\nspec='codex'\nsignal='ci.done'\nroot={:?}\n",
                    "[tasks.second]\nspec='codex'\nsignal='ci.done'\nroot={:?}\n",
                ),
                if floor { "min-disk='20GB'\n" } else { "" },
                env.project_root,
                env.project_root,
            ),
        )
        .unwrap();
        let report = doctor_json(
            &env.rimz()
                .args(["doctor", "--json"])
                .env("RIMZ_TEST_DISK_SPACE", format!("{free},100000000000"))
                .output()
                .unwrap(),
        );
        let holds = &report["loop_tasks"]["throttle_holds"];
        let text = format!("free disk 12 GB < 20 GB at {}", env.project_root.display());
        assert_eq!(
            holds,
            &if held {
                json!([{"hold":"disk", "text":text}])
            } else {
                json!([])
            }
        );
        assert!(!env.rimz_home().join("loops/throttle").exists());
        assert!(!env.rimz_home().join("loops/throttle.lock").exists());
        let output = env
            .rimz()
            .args(["doctor"])
            .env("RIMZ_TEST_DISK_SPACE", format!("{free},100000000000"))
            .output()
            .unwrap();
        assert!(output.status.success(), "{output:?}");
        let body = String::from_utf8(output.stdout).unwrap();
        assert_eq!(body.contains("disk floor"), held, "{body}");
        if held {
            assert!(
                body.contains(&text) && body.contains("[throttle] min-disk"),
                "{body}"
            );
        }
    }
}

#[test]
fn doctor_throttle_holds_include_trusted_project_tasks_in_other_rooms_without_repairs() {
    let env = Env::new();
    env.record(&env.project_root);
    let other = env.home_root.join("other");
    env.record(&other);
    env.write_config(
        &other,
        "[tasks.project-only]\nargs=['true']\ntimeout='1m'\ncron='0 * * * *'\n",
    );
    write_throttle_config(&env, "[throttle]\nmin-disk='20GB'\n").unwrap();
    let paths = env.state_path_for(&other);
    let record = std::fs::read(&paths.workspace_record).unwrap();
    let diagnostic_path = DiagSink::under(
        paths.root.clone(),
        paths.workspace_id.clone(),
        "other",
        None,
    )
    .log_path()
    .unwrap();
    let diagnostics = std::fs::read(&diagnostic_path).ok();
    let text = format!("free disk 12 GB < 20 GB at {}", other.display());
    for trusted in [false, true] {
        if trusted {
            env.rimz()
                .arg("--root")
                .arg(&other)
                .args(["trust", "grant"])
                .assert()
                .success();
        }
        let report = doctor_json(
            &env.rimz()
                .args(["doctor", "--json"])
                .env("RIMZ_TEST_DISK_SPACE", "12000000000,100000000000")
                .output()
                .unwrap(),
        );
        assert_eq!(
            report["loop_tasks"]["throttle_holds"],
            if trusted {
                json!([{"hold":"disk", "text":text}])
            } else {
                json!([])
            }
        );
        assert_eq!(report["loop_tasks"]["tasks"], json!([]));
        assert_eq!(std::fs::read(&paths.workspace_record).unwrap(), record);
        assert_eq!(std::fs::read(&diagnostic_path).ok(), diagnostics);
    }
    let output = env
        .rimz()
        .args(["doctor"])
        .env("RIMZ_TEST_DISK_SPACE", "12000000000,100000000000")
        .output()
        .unwrap();
    assert!(output.status.success(), "{output:?}");
    let body = String::from_utf8(output.stdout).unwrap();
    assert!(
        body.contains("disk floor") && body.contains(&text),
        "{body}"
    );

    write_throttle_config(&env, "[throttle]\nmax-parallel-automation=1\n").unwrap();
    if paths.events_log.exists() {
        std::fs::remove_file(&paths.events_log).unwrap();
    }
    std::fs::create_dir_all(&paths.events_log).unwrap();
    let report = doctor_json(&env.rimz().args(["doctor", "--json"]).output().unwrap());
    let holds = report["loop_tasks"]["throttle_holds"].as_array().unwrap();
    assert_eq!(holds.len(), 1);
    assert_eq!(holds[0]["hold"], "store");
    assert!(
        holds[0]["text"]
            .as_str()
            .unwrap()
            .contains(&paths.workspace_id.to_string())
    );
    assert_eq!(std::fs::read(&paths.workspace_record).unwrap(), record);
    assert_eq!(std::fs::read(&diagnostic_path).ok(), diagnostics);
}

#[test]
fn doctor_throttle_disk_floors_sample_each_fanout_checkout() {
    if crate::common::git::git_missing() {
        return;
    }
    let env = Env::new();
    crate::common::git::init_repo(&env.project_root);
    env.record(&env.project_root);
    let mut expected = Vec::new();
    for name in ["first", "second"] {
        env.rimz()
            .args(["worktree", "new", name])
            .assert()
            .success();
        let checkout = env.home_root.join("project-worktrees").join(name);
        expected.push(json!({
            "hold": "disk",
            "text": format!("free disk 12 GB < 20 GB at {}", checkout.display()),
        }));
    }
    write_throttle_config(
        &env,
        format!(
            concat!(
                "[throttle]\nmin-disk='20GB'\n[tasks.fanout]\nroot={:?}\n",
                "args=['true']\ntimeout='1m'\neach-worktree=true\n",
                "when=['pr=open']\nrepeat=true\n",
            ),
            env.project_root,
        ),
    )
    .unwrap();
    let report = doctor_json(
        &env.rimz()
            .args(["doctor", "--json"])
            .env("RIMZ_TEST_DISK_SPACE", "12000000000,100000000000")
            .output()
            .unwrap(),
    );
    assert_eq!(report["loop_tasks"]["throttle_holds"], json!(expected));
    assert!(!env.rimz_home().join("loops/throttle").exists());
}

#[test]
fn doctor_reports_an_unreadable_agent_count_only_with_a_cap() {
    let env = Env::new();
    env.record(&env.project_root);
    let paths = env.state_path_for(&env.project_root);
    if paths.events_log.exists() {
        std::fs::remove_file(&paths.events_log).unwrap();
    }
    std::fs::create_dir_all(&paths.events_log).unwrap();
    let record = std::fs::read(&paths.workspace_record).unwrap();
    for caps in ["max-parallel-agents=2\n", "max-parallel-automation=1\n", ""] {
        write_throttle_config(
            &env,
            format!(
                "[throttle]\n{caps}[tasks.nightly]\nspec='codex'\nsignal='ci.done'\nroot={:?}\n",
                env.project_root,
            ),
        )
        .unwrap();
        let report = doctor_json(&env.rimz().args(["doctor", "--json"]).output().unwrap());
        let holds = report["loop_tasks"]["throttle_holds"].as_array().unwrap();
        assert_eq!(holds.len(), usize::from(!caps.is_empty()), "{holds:?}");
        if !caps.is_empty() {
            assert_eq!(holds[0]["hold"], "store");
            let text = holds[0]["text"].as_str().unwrap();
            assert!(
                text.starts_with("cannot count open agents: workspace ")
                    && text.contains("unreadable"),
                "{text}"
            );
        }
        assert_eq!(std::fs::read(&paths.workspace_record).unwrap(), record);
        assert!(!env.rimz_home().join("loops/throttle").exists());
    }
}

#[test]
fn doctor_audit_widens_loop_and_language_server_tables() {
    let env = Env::new();
    std::fs::write(
        env.rimz_home().join("loop.toml"),
        format!(
            "[tasks.context-only]\nwait = {{ kind = 'claude', session = 's', handle = '@context' }}\nroot = '{}'\nsignal = 'ci.done'\nteam = 'forge#root'\n",
            env.project_root.display()
        ),
    )
    .unwrap();
    let directory = env
        .runtime_root
        .join("rimz/lsp")
        .join(rimz::lsp::registry::key(&env.project_root, "context-server").unwrap());
    std::fs::create_dir_all(&directory).unwrap();
    std::fs::write(directory.join("entry.json"), serde_json::to_vec(&json!({
        "root": env.project_root, "server": "context-server", "nonce": "nonce", "broker_pid": std::process::id(),
        "broker_start_token": rimz::proc::process_start_token(std::process::id()).unwrap(),
        "state": {"dormant": {"since_ms": 0, "reason": "memory pressure"}},
        "started_at_ms": 0, "estimate_bytes": 0, "settings_hash": "hash", "request_count": 0, "peak_rss_kb": 0, "leases": []
    })).unwrap()).unwrap();
    let report = doctor_json(&env.rimz().args(["doctor", "--json"]).output().unwrap());
    assert_eq!(report["loop_tasks"]["tasks"][0]["spec"], "@context");
    for (args, expanded) in [(vec!["doctor"], false), (vec!["doctor", "--audit"], true)] {
        let output = env.rimz().args(args).output().unwrap();
        assert!(output.status.success(), "{output:?}");
        let text = String::from_utf8(output.stdout).unwrap();
        assert_eq!(text.contains("context-only"), expanded, "{text}");
        assert_eq!(text.contains("context-server"), expanded, "{text}");
        if !expanded {
            assert!(
                text.contains("1 task, none need you — rimz loop list"),
                "{text}"
            );
            assert!(
                text.contains("1 more dormant or not started — rimz doctor --audit"),
                "{text}"
            );
        }
    }
}

#[test]
fn doctor_keeps_same_named_cross_root_instance_and_its_worktree_hold() {
    if crate::common::git::git_missing() {
        return;
    }
    let env = Env::new();
    crate::common::git::init_repo(&env.project_root);
    env.record(&env.project_root);
    assert!(
        env.rimz()
            .args(["worktree", "new", "followup"])
            .output()
            .unwrap()
            .status
            .success()
    );
    let worktree = env.home_root.join("project-worktrees/followup");
    let other = env.home_root.join("other");
    std::fs::create_dir(&other).unwrap();
    std::fs::write(
        env.rimz_home().join("loop.toml"),
        format!("[tasks.same]\nroot={other:?}\nargs=['true']\ntimeout='1m'\ncron='0 * * * *'\n"),
    )
    .unwrap();
    let instances = env
        .state_path_for(&env.project_root)
        .root
        .join("records/loop-instances.json");
    std::fs::create_dir_all(instances.parent().unwrap()).unwrap();
    std::fs::write(
        instances,
        serde_json::to_vec(&json!({"same": {
            "root": env.project_root, "dir": worktree, "args": ["true"], "timeout": "1m", "cron": "0 * * * *"
        }}))
        .unwrap(),
    )
    .unwrap();

    let report = doctor_json(&env.rimz().args(["doctor", "--json"]).output().unwrap());
    let tasks = report["loop_tasks"]["tasks"].as_array().unwrap();
    assert_eq!(tasks.len(), 2, "{report}");
    let instance = tasks
        .iter()
        .find(|task| task["root"] == json!(env.project_root))
        .unwrap();
    assert_eq!(instance["name"], "same");
    assert_eq!(instance["holds_worktrees"], json!([worktree]));
    let machine = tasks
        .iter()
        .find(|task| task["root"] == json!(other))
        .unwrap();
    assert_eq!(machine["name"], "same");
    assert_eq!(machine["holds_worktrees"], json!([]));
}

#[test]
fn doctor_names_loop_worktree_holds_in_json_and_normal_text() {
    if crate::common::git::git_missing() {
        return;
    }
    let env = Env::new();
    crate::common::git::init_repo(&env.project_root);
    env.record(&env.project_root);
    assert!(
        env.rimz()
            .args(["worktree", "new", "followup"])
            .output()
            .unwrap()
            .status
            .success()
    );
    let path = env.home_root.join("project-worktrees/followup");
    let subdir = path.join("src");
    std::fs::create_dir(&subdir).unwrap();
    std::fs::write(env.rimz_home().join("loop.toml"), format!("[tasks.nightly]\nargs = ['true']\ntimeout = '1m'\nrepeat = true\nroot = '{}'\ndir = '{}'\nwhen = ['ci=failed']\n[tasks.project]\nargs = ['true']\ntimeout = '1m'\nrepeat = true\nroot = '{}'\nwhen = ['ci=failed']\n", path.display(), subdir.display(), env.project_root.display())).unwrap();
    let report = doctor_json(&env.rimz().args(["doctor", "--json"]).output().unwrap());
    assert_eq!(
        report["loop_tasks"]["tasks"][0]["holds_worktrees"],
        json!([path])
    );
    assert_eq!(
        report["loop_tasks"]["tasks"][1]["holds_worktrees"],
        json!([])
    );
    std::fs::write(
        env.rimz_home().join("loop.toml"),
        format!(
            "[tasks.nightly]\nargs = ['true']\ntimeout = '1m'\nrepeat = true\nroot = '{}'\ndir = '{}'\nwhen = ['ci=failed']\n",
            env.project_root.display(),
            subdir.join("not-created-yet").display()
        ),
    )
    .unwrap();
    let report = doctor_json(&env.rimz().args(["doctor", "--json"]).output().unwrap());
    assert_eq!(
        report["loop_tasks"]["tasks"][0]["holds_worktrees"],
        json!([path])
    );
    let output = env.rimz().arg("doctor").output().unwrap();
    assert!(
        String::from_utf8(output.stdout)
            .unwrap()
            .contains("holds worktree followup")
    );
}

#[test]
fn doctor_flags_clock_tasks_without_a_scheduler() {
    let env = Env::new();
    std::fs::write(env.rimz_home().join("loop.toml"), format!(
        "[tasks.morning]\nargs = ['true']\ntimeout = '1m'\nroot = '{}'\ncron = '* * * * *'\n[tasks.signal]\nwait = {{ kind = 'claude', session = 's', handle = '@c' }}\nroot = '{}'\nsignal = 'ci.failed'\nteam = 'forge#root'\n", env.project_root.display(), env.project_root.display()
    )).unwrap();
    let report = doctor_json(&env.rimz().args(["doctor", "--json"]).output().unwrap());
    assert_eq!(report["loop_tasks"]["timer"]["state"], "not_installed");
    assert_eq!(report["loop_tasks"]["tasks"][0]["room_open"], false);
    assert_eq!(report["loop_tasks"]["unscheduled"], json!(["morning"]));
    let output = env.rimz().arg("doctor").output().unwrap();
    assert!(output.status.success());
    assert!(
        String::from_utf8(output.stdout)
            .unwrap()
            .contains("rimz loop timer install")
    );

    crate::common::room::seed_sidebar_heartbeat(
        &env.runtime_paths(),
        MuxName::Tmux,
        "rimz-test",
        "sidebar",
    );
    let report = doctor_json(&env.rimz().args(["doctor", "--json"]).output().unwrap());
    assert_eq!(report["loop_tasks"]["tasks"][0]["room_open"], true);
    assert_eq!(report["loop_tasks"]["unscheduled"], json!([]));
}

#[test]
fn doctor_reports_middleware_data_verdicts_and_a_missing_scheduler() {
    let env = Env::new();
    std::fs::write(
        env.rimz_home().join("config.toml"),
        concat!(
            "[middleware.data.broken]\ncommand = [\"sh\", \"-c\", \"echo nope >&2; exit 3\"]\n",
            "[middleware.data.fresh]\ncommand = [\"sh\", \"-c\", \"printf 1\"]\n",
            "[middleware.data.idle]\ncommand = [\"sh\", \"-c\", \"printf 2\"]\nevery = \"1h\"\n",
        ),
    )
    .unwrap();
    let refresh = env
        .rimz()
        .args(["middleware", "refresh", "broken", "fresh"])
        .output()
        .unwrap();
    assert_eq!(refresh.status.code(), Some(1), "{refresh:?}");

    let report = doctor_json(&env.rimz().args(["doctor", "--json"]).output().unwrap());
    let sources: Vec<_> = report["machine_config"]["data_sources"]
        .as_array()
        .unwrap()
        .iter()
        .map(|source| {
            (
                source["name"].clone(),
                source["every"].clone(),
                source["verdict"].clone(),
                source["error"].clone(),
                source["age_ms"].is_u64(),
            )
        })
        .collect();
    assert_eq!(
        sources,
        vec![
            (
                json!("broken"),
                json!("5m"),
                json!("failed"),
                json!("exited with status 3; stderr: nope"),
                false
            ),
            (json!("fresh"), json!("5m"), json!("ok"), Value::Null, true),
            (
                json!("idle"),
                json!("1h"),
                json!("never_run"),
                json!("not refreshed yet"),
                false
            ),
        ],
        "{report}"
    );
    assert_eq!(report["machine_config"]["data_sources_unscheduled"], true);
    let human = env
        .rimz()
        .args(["--color", "never", "doctor"])
        .output()
        .unwrap();
    assert!(human.status.success(), "{human:?}");
    let human = String::from_utf8(human.stdout).unwrap();
    for line in [
        "middleware data: broken, fresh, idle",
        "broken (`sh -c 'echo nope >&2; exit 3'`, every 5m): refresh failed: exited with status 3; stderr: nope",
        "fresh (`sh -c 'printf 1'`, every 5m): last read ",
        "idle (`sh -c 'printf 2'`, every 1h): not refreshed yet",
        "middleware data refreshes only while a room is open or the loop timer is active, and neither is",
        "run `rimz middleware refresh --force broken`",
        "run `rimz middleware refresh idle`",
    ] {
        assert!(human.contains(line), "missing {line:?} in:\n{human}");
    }
    assert!(!human.contains("launches refuse"), "{human}");

    env.record(&env.project_root);
    crate::common::room::seed_sidebar_heartbeat(
        &env.runtime_paths(),
        MuxName::Tmux,
        "rimz-test",
        "sidebar",
    );
    let report = doctor_json(&env.rimz().args(["doctor", "--json"]).output().unwrap());
    assert!(
        report["machine_config"]
            .get("data_sources_unscheduled")
            .is_none(),
        "an open room keeps time: {report}"
    );
}

#[test]
fn doctor_checks_selected_servers_and_reports_startup_causes() {
    let env = Env::new();
    std::fs::write(env.project_root.join("Cargo.toml"), "").unwrap();
    let stub = crate::common::cargo_bin("lsp-server-stub", env!("CARGO_BIN_EXE_lsp-server-stub"));
    let mut machine = rimz::config::MachineConfig::default();
    for (name, command, marker) in [
        (
            "broken",
            json!([
                "sh",
                "-c",
                "echo \"error: Unknown binary 'rust-analyzer' in official toolchain '1.98.1-x86_64-unknown-linux-gnu'.\" >&2; exit 1"
            ]),
            "Cargo.toml",
        ),
        ("healthy", json!([stub]), "Cargo.toml"),
        ("skipped", json!(["does-not-exist"]), "absent.marker"),
        (
            "missing",
            json!(["rimz-doctor-missing-server"]),
            "Cargo.toml",
        ),
    ] {
        machine.lsp.servers.insert(
            name.into(),
            serde_json::from_value(json!({
                "command": command, "extensions": ["rs"], "root-markers": [marker]
            }))
            .unwrap(),
        );
    }
    std::fs::write(
        env.rimz_home().join("config.toml"),
        toml::to_string(&std::collections::BTreeMap::from([("lsp", &machine.lsp)])).unwrap(),
    )
    .unwrap();
    let report = doctor_json(&env.rimz().args(["doctor", "--json"]).output().unwrap());
    let checks = report["lsp"]["ready"]["checks"]
        .as_array()
        .expect("startup checks");
    assert_eq!(checks.len(), 3);
    assert_eq!(checks[0]["server"], "broken");
    assert_eq!(checks[0]["outcome"], "failed");
    assert_eq!(checks[0]["cause"]["exit_code"], 1);
    assert!(
        checks[0]["cause"]["stderr_tail"]
            .as_str()
            .unwrap()
            .contains("Unknown binary")
    );
    assert_eq!(
        checks[0]["fix"],
        "rustup component add rust-analyzer --toolchain 1.98.1-x86_64-unknown-linux-gnu"
    );
    assert_eq!(checks[1]["outcome"], "started");
    assert_eq!(checks[2]["outcome"], "failed");
    assert_eq!(
        checks[2]["fix"],
        "rimz-doctor-missing-server not found on PATH; install it or remove [lsp.servers.missing]"
    );
    let output = env.rimz().arg("doctor").output().unwrap();
    let human = String::from_utf8(output.stdout).unwrap();
    assert!(human.contains("broken cannot start in"), "{human}");
    assert!(human.contains("exit code 1"), "{human}");
    assert!(human.contains("healthy starts"), "{human}");
    assert!(human.contains("fix: rustup component add"), "{human}");
    assert!(human.contains("problems"), "{human}");
}

#[test]
fn doctor_does_not_execute_untrusted_project_servers() {
    let env = Env::new();
    std::fs::create_dir_all(env.project_root.join(".rimz")).unwrap();
    std::fs::write(env.project_root.join("Cargo.toml"), "").unwrap();
    std::fs::write(env.project_root.join(".rimz/config.toml"), "[lsp.servers.untrusted]\ncommand = ['sh', '-c', 'touch doctor-sentinel']\nextensions = ['rs']\nroot-markers = ['Cargo.toml']\n").unwrap();
    let report = doctor_json(&env.rimz().args(["doctor", "--json"]).output().unwrap());
    assert_eq!(report["lsp"]["ready"]["checks"][0]["outcome"], "held");
    assert_eq!(report["lsp"]["ready"]["checks"][0]["item"], "lsp:untrusted");
    assert_eq!(report["lsp"]["ready"]["checks"][0]["state"], "new");
    assert_eq!(
        report["lsp"]["ready"]["checks"][0]["fix"],
        "run `rimz trust grant lsp:untrusted`"
    );
    assert!(!env.project_root.join("doctor-sentinel").exists());
}

#[test]
fn doctor_keeps_the_lsp_table_when_project_config_is_malformed() {
    let env = Env::new();
    std::fs::create_dir_all(env.project_root.join(".rimz")).unwrap();
    std::fs::write(
        env.project_root.join(".rimz/config.toml"),
        "[lsp.servers.broken\n",
    )
    .unwrap();
    let report = doctor_json(&env.rimz().args(["doctor", "--json"]).output().unwrap());
    let lsp = &report["lsp"]["ready"];
    assert!(lsp["servers"].is_array(), "{report}");
    assert!(
        lsp["checks_error"]
            .as_str()
            .is_some_and(|error| error.contains("config.toml")),
        "{report}"
    );
    let human = String::from_utf8(env.rimz().arg("doctor").output().unwrap().stdout).unwrap();
    assert!(
        human.contains("cannot check this checkout's language servers"),
        "{human}"
    );
}

#[test]
fn doctor_does_not_create_state_for_an_unopened_project() {
    let env = Env::new();
    let state = env.state_path_for(&env.project_root);
    assert!(!state.root.exists());
    // Probing tmux is what used to create the socket directory, and a host
    // without tmux on PATH never reaches that read path, so the backend is
    // stubbed rather than left to whatever the machine happens to have.
    let tmux = path_with_only(&[stub_mux_version(&env, "mux-bin", "tmux", "-V", "tmux 3.5")]);

    for (args, path) in [
        (vec!["doctor"], None),
        (vec!["doctor", "--json", "--audit"], None),
        (vec!["doctor", "--mux", "tmux"], Some(&tmux)),
    ] {
        let home_before = tree_listing(&env.rimz_home());
        let runtime_before = tree_listing(&env.runtime_root);
        let mut command = env.rimz();
        command.args(&args);
        if let Some(path) = path {
            command.env("PATH", path);
        }
        let output = command.output().expect("spawn doctor");
        assert!(output.status.success(), "{output:?}");
        assert_eq!(tree_listing(&env.rimz_home()), home_before);
        assert_eq!(tree_listing(&env.runtime_root), runtime_before);
        assert!(!state.root.exists());

        if args.contains(&"--json") {
            let report = doctor_json(&output);
            let room = &report["disk_usage"]["room"];
            assert_eq!(room["present"], false, "{room}");
            assert_eq!(room["entries"], 0, "{room}");
            assert_eq!(room["bytes"], 0, "{room}");
            let folders = room["folders"].as_array().expect("ten absent folder rows");
            assert_eq!(folders.len(), 10, "{room}");
            assert!(
                folders.iter().all(|folder| folder["present"] == false
                    && folder["entries"] == 0
                    && folder["bytes"] == 0
                    && folder.get("largest").is_none()
                    && folder.get("fix").is_none()),
                "{room}"
            );
            assert_eq!(report["agents"]["state"], "none");
            assert_eq!(
                report["messages"]["ready"],
                json!({
                    "open": {"queued": 0, "claimed": 0, "sent": 0},
                    "stuck": [],
                    "recent_failures": []
                    ,"failure_counts": {}
                })
            );
        } else {
            let report = String::from_utf8(output.stdout).expect("human report");
            assert!(report.contains("AGENTS\n  none observed"), "{report}");
            assert!(report.contains("MESSAGES\n  no open messages"), "{report}");
        }
    }
}

/// Every entry's size and modification time, so a same-size rewrite and a
/// directory that gained and lost an entry both show up as a difference.
fn tree_listing(root: &Path) -> Vec<(PathBuf, Option<u64>, std::time::SystemTime)> {
    let mut listing = Vec::new();
    let mut pending = vec![root.to_path_buf()];
    while let Some(path) = pending.pop() {
        let metadata = std::fs::symlink_metadata(&path).expect("tree metadata");
        listing.push((
            path.strip_prefix(root)
                .expect("relative path")
                .to_path_buf(),
            metadata.is_file().then_some(metadata.len()),
            metadata.modified().expect("entry mtime"),
        ));
        if metadata.is_dir() {
            for entry in std::fs::read_dir(path).expect("list directory") {
                pending.push(entry.expect("directory entry").path());
            }
        }
    }
    listing.sort();
    listing
}

#[test]
fn doctor_preserves_existing_workspace_record() {
    let env = Env::new();
    let git_available = std::process::Command::new("git")
        .arg("--version")
        .output()
        .is_ok_and(|output| output.status.success());
    if git_available {
        installed_git_pack(&env);
    }
    inject_lifecycle(
        &env,
        "claude",
        "read-only-agent",
        LifecycleSignal::TurnEnded {
            errored: true,
            parked_on_background: false,
            turn_id: None,
        },
        Some("main"),
    );
    env.record(&env.project_root);
    let record = env.state_path_for(&env.project_root).workspace_record;
    let before = std::fs::read(&record).expect("workspace record before doctor");
    let report = doctor_json(
        &env.rimz()
            .args(["doctor", "--json"])
            .output()
            .expect("spawn doctor"),
    );
    assert_eq!(
        std::fs::read(record).expect("workspace record after doctor"),
        before
    );
    assert_eq!(report["agents"]["state"], "observed");
    assert_eq!(report["agents"]["counts"]["failed"], 1);
    assert_eq!(report["agents"]["rows"][0]["agent_id"], "read-only-agent");
    if git_available {
        assert_eq!(
            report["packs"]["ready"]["checkouts"][0]["state"], "clean",
            "{report}"
        );
    }
    for args in [["doctor", "--no-log-text"], ["doctor", "--audit"]] {
        let home_before = tree_listing(&env.rimz_home());
        let runtime_before = tree_listing(&env.runtime_root);
        let output = env.rimz().args(args).output().expect("spawn doctor");
        assert!(output.status.success(), "{output:?}");
        assert_eq!(tree_listing(&env.rimz_home()), home_before);
        assert_eq!(tree_listing(&env.runtime_root), runtime_before);
    }
}

#[test]
fn doctor_json_reports_legacy_roots_and_an_agents_home_override() {
    let env = Env::new();
    let legacy = env.state_root().join("rimz");
    std::fs::create_dir_all(&legacy).expect("seed legacy root");
    let agents_home = env.home_root.join("agents-home");
    std::fs::create_dir_all(&agents_home).expect("mkdir agents home");

    let report = doctor_json(
        &env.rimz()
            .env("RIMZ_AGENTS_HOME", &agents_home)
            .args(["doctor", "--json"])
            .output()
            .expect("spawn doctor"),
    );
    let home = &report["home"];
    assert_eq!(home["path"], env.rimz_home().display().to_string());
    assert_eq!(home["from_env"], true);
    assert_eq!(
        home["agents_home_override"],
        agents_home.display().to_string()
    );
    assert_eq!(home["legacy_roots"], json!([legacy.display().to_string()]));
    let fix = home["fix"].as_str().expect("fix beside legacy roots");
    assert!(fix.contains("moving-from-the-xdg-roots"), "{fix}");
    let output = env.rimz().arg("doctor").output().unwrap();
    let text = String::from_utf8(output.stdout).unwrap();
    let (body, closing) = text.split_at(text.rfind("\n✗ ").or_else(|| text.rfind("\n! ")).unwrap());
    assert!(
        body.contains("legacy roots ~/state/rimz are still on disk and not read"),
        "{body}"
    );
    assert!(!body.contains("fix:"), "{body}");
    assert!(
        closing.contains("move what you still need from ~/state/rimz"),
        "{closing}"
    );
}

#[test]
fn doctor_reports_a_legacy_cache_for_deletion_without_blocking_start() {
    let env = Env::new();
    let cache = env.cache_root().join("rimz");
    std::fs::create_dir_all(&cache).expect("seed legacy cache");
    let report = doctor_json(
        &env.rimz()
            .args(["doctor", "--json"])
            .output()
            .expect("spawn doctor"),
    );
    assert_eq!(report["home"]["legacy_roots"], json!([cache]));
    let fix = report["home"]["fix"].as_str().expect("cache fix");
    assert!(fix.contains("delete the obsolete cache"), "{fix}");
    assert!(fix.contains("moving-from-the-xdg-roots"), "{fix}");
    assert!(!fix.contains("move"), "{fix}");
    assert!(!fix.contains("or set RIMZ_HOME"), "{fix}");

    // Workspace resolution still refuses a missing project before any birth.
    let missing_project = env.home_root.join("missing-project");
    assert!(!env.rimz_home().join("config.toml").exists());
    let output = env
        .rimz()
        .args(["start", "--no-attach"])
        .arg(&missing_project)
        .output()
        .expect("start with cache only");
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(!output.status.success(), "{stderr}");
    assert!(stderr.contains("resolving workspace at"), "{stderr}");
    assert!(
        stderr.contains(&missing_project.display().to_string()),
        "{stderr}"
    );
    assert!(!stderr.contains("legacy RimZ roots exist"), "{stderr}");

    let config = env.config_root().join("rimz");
    std::fs::create_dir_all(&config).expect("seed legacy config");
    let output = env
        .rimz()
        .args(["start", "--no-attach"])
        .arg(&missing_project)
        .output()
        .expect("start with legacy config");
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(!output.status.success(), "{stderr}");
    assert!(stderr.contains("resolving workspace at"), "{stderr}");
    assert!(
        stderr.contains(&missing_project.display().to_string()),
        "{stderr}"
    );
    assert!(!env.rimz_home().join("config.toml").exists());
}

/// A live Claude session the RimZ mod never reported for is a warning with its
/// fix; its first mod report (any event) checks it in, and other kinds never
/// show the finding. A checked-in session whose row finished a turn without a
/// signal is flagged per missing signal until a report brings both.
#[test]
fn doctor_flags_a_live_claude_session_until_the_mod_checks_it_in() {
    let env = Env::new();
    env.record(&env.project_root);
    for (kind, id) in [("claude", "silent-session"), ("codex", "codex-session")] {
        inject_lifecycle(&env, kind, id, LifecycleSignal::Registered, Some("main"));
    }
    let flagged = |report: &Value| -> Vec<String> {
        report["agents"]["rows"]
            .as_array()
            .into_iter()
            .flatten()
            .filter(|row| row["mod_missing"] == json!(true))
            .map(|row| row["agent_id"].as_str().unwrap().to_owned())
            .collect()
    };

    let report = doctor_json(&env.rimz().args(["doctor", "--json"]).output().unwrap());
    assert_eq!(flagged(&report), ["silent-session"], "{report:#}");
    let text = env.rimz().args(["doctor"]).output().unwrap();
    let text = String::from_utf8_lossy(&text.stdout);
    assert!(text.contains("the RimZ mod never reported"), "{text}");
    assert!(text.contains("run `rimz hooks install claude`"), "{text}");

    let envelope = json!({"v": "1.0.0", "event": "turn.complete", "session_id": "silent-session"});
    let fed = env.run_mod_feed("claude", &envelope.to_string());
    assert!(
        fed.status.success(),
        "{}",
        String::from_utf8_lossy(&fed.stderr)
    );
    let report = doctor_json(&env.rimz().args(["doctor", "--json"]).output().unwrap());
    assert!(flagged(&report).is_empty(), "{report:#}");
    let text = env.rimz().args(["doctor"]).output().unwrap();
    assert!(!String::from_utf8_lossy(&text.stdout).contains("RimZ mod never reported"));

    // That check-in carried no readings and read no transcript: once the row
    // finishes a turn, each missing signal is its own warning.
    let signals = |report: &Value| report["agents"]["rows"][0]["mod_signals_missing"].clone();
    let report = doctor_json(&env.rimz().args(["doctor", "--json"]).output().unwrap());
    assert_eq!(
        signals(&report),
        Value::Null,
        "no turn finished since: {report:#}"
    );
    std::thread::sleep(std::time::Duration::from_millis(20));
    for signal in [
        LifecycleSignal::TurnStarted { turn_id: None },
        LifecycleSignal::TurnEnded {
            errored: false,
            parked_on_background: false,
            turn_id: None,
        },
    ] {
        inject_lifecycle(&env, "claude", "silent-session", signal, Some("main"));
    }
    let report = doctor_json(&env.rimz().args(["doctor", "--json"]).output().unwrap());
    assert_eq!(
        signals(&report),
        json!(["readings", "turn_report"]),
        "{report:#}"
    );
    let text = env.rimz().args(["doctor"]).output().unwrap();
    let text = String::from_utf8_lossy(&text.stdout);
    assert!(text.contains("the RimZ mod sent no readings"), "{text}");
    assert!(text.contains("the RimZ mod sent no turn report"), "{text}");

    let transcript = env.project_root.join("silent.jsonl");
    std::fs::write(&transcript, "").unwrap();
    let envelope = json!({
        "v": "1.1.0", "event": "turn.complete", "session_id": "silent-session",
        "transcript_path": transcript, "reason": "answer",
        "usage": {"context": {"tokens": 10, "window": 200_000, "percent": 0}}
    });
    assert!(
        env.run_mod_feed("claude", &envelope.to_string())
            .status
            .success()
    );
    let report = doctor_json(&env.rimz().args(["doctor", "--json"]).output().unwrap());
    assert!(
        report["agents"]["rows"]
            .as_array()
            .into_iter()
            .flatten()
            .all(|row| row.get("mod_signals_missing").is_none()),
        "{report:#}"
    );
}

/// Under a managed policy that keeps the mod from loading, the login's Claude
/// rows show the policy and never a missing check-in or missing signal. The
/// registration and turn are injected: a real session registers only under
/// `allowManagedModsOnly`, since the other two keys turn its hooks off, and
/// for those this pins the row a registered session would get.
fn assert_doctor_shows_the_claude_mod_policy(key: &str, disables_hooks: bool) {
    let env = Env::new();
    env.record(&env.project_root);
    let policy = env.grok_policy_root().join(if cfg!(target_os = "macos") {
        "Library/Application Support/ClaudeCode/managed-settings.json"
    } else {
        "etc/claude-code/managed-settings.json"
    });
    std::fs::create_dir_all(policy.parent().unwrap()).unwrap();
    std::fs::write(&policy, format!(r#"{{"{key}": true}}"#)).unwrap();
    inject_lifecycle(
        &env,
        "claude",
        "blocked-session",
        LifecycleSignal::Registered,
        Some("main"),
    );
    std::thread::sleep(std::time::Duration::from_millis(20));
    for signal in [
        LifecycleSignal::TurnStarted { turn_id: None },
        LifecycleSignal::TurnEnded {
            errored: false,
            parked_on_background: false,
            turn_id: None,
        },
    ] {
        inject_lifecycle(&env, "claude", "blocked-session", signal, Some("main"));
    }

    let report = doctor_json(&env.rimz().args(["doctor", "--json"]).output().unwrap());
    let row = &report["agents"]["rows"][0];
    assert_eq!(
        row["mod_blocked"],
        json!({"key": key, "file": policy, "disables_hooks": disables_hooks}),
        "{report:#}"
    );
    assert!(row.get("mod_missing").is_none(), "{report:#}");
    assert!(row.get("mod_signals_missing").is_none(), "{report:#}");
    let text = env.rimz().args(["doctor"]).output().unwrap();
    let text = String::from_utf8_lossy(&text.stdout);
    assert!(
        text.contains(&format!("RimZ mod blocked by `{key}`")),
        "{text}"
    );
    assert!(!text.contains("RimZ mod never reported"), "{text}");
}

#[test]
fn doctor_shows_allow_managed_mods_only() {
    assert_doctor_shows_the_claude_mod_policy("allowManagedModsOnly", false);
}

#[test]
fn doctor_shows_allow_managed_hooks_only() {
    assert_doctor_shows_the_claude_mod_policy("allowManagedHooksOnly", true);
}

#[test]
fn doctor_shows_disable_all_hooks() {
    assert_doctor_shows_the_claude_mod_policy("disableAllHooks", true);
}

#[test]
fn doctor_json_folds_one_row_per_agent() {
    let env = Env::new();
    env.record(&env.project_root);
    inject_lifecycle(
        &env,
        "claude",
        "claude-session-abc",
        LifecycleSignal::Registered,
        Some("main"),
    );
    inject_lifecycle(
        &env,
        "claude",
        "claude-session-abc",
        LifecycleSignal::TurnStarted { turn_id: None },
        Some("main"),
    );
    inject_lifecycle(
        &env,
        "claude",
        "claude-session-abc",
        LifecycleSignal::TurnEnded {
            errored: true,
            parked_on_background: false,
            turn_id: None,
        },
        Some("main"),
    );
    inject_lifecycle(
        &env,
        "codex",
        "codex-session-xyz",
        LifecycleSignal::TurnStarted { turn_id: None },
        Some("feature-migration"),
    );
    let now = Timestamp::now();
    let mut context = rimz::agents::AgentContext::new("claude", now);
    context.turn_error = Some(rimz::agents::AgentTurnError {
        model: None,
        ended_turn: false,
        class: rimz::agents::TurnErrorClass::Failed,
        at: now,
        label: Some("request rejected".into()),
        refill_at: None,
    });
    rimz::store::agent_context::write(
        &env.runtime_paths(),
        "claude",
        "claude-session-abc",
        &context,
        None,
        false,
    )
    .unwrap();

    let output = env
        .rimz()
        .args(["doctor", "--json"])
        .output()
        .expect("spawn doctor");
    let report = doctor_json(&output);
    assert_eq!(report["schema"], "rimz.doctor.v1");
    assert_eq!(report["audit"], false);

    let agents = &report["agents"];
    assert_eq!(agents["state"], "observed");
    assert_eq!(agents["counts"]["running"], 1);
    assert_eq!(agents["counts"]["failed"], 1);
    let rows = agents["rows"].as_array().expect("rows array");
    assert_eq!(
        rows.len(),
        1,
        "default doctor shows only problem rows: {rows:?}"
    );
    assert_eq!(rows[0]["kind"], "claude");
    assert_eq!(rows[0]["agent_id"], "claude-session-abc");
    assert_eq!(rows[0]["branch"], "main");
    assert_eq!(rows[0]["status"], "failed");
    assert_eq!(rows[0]["handle"], "@claude");
    assert_eq!(rows[0]["account"], "claude@default");
    assert_eq!(rows[0]["turn_error"], "request rejected");
    assert_eq!(rows[0]["attributed_to_account"], false);

    let audit = doctor_json(
        &env.rimz()
            .args(["doctor", "--audit", "--json"])
            .output()
            .expect("spawn audit doctor"),
    );
    let rows = audit["agents"]["rows"].as_array().expect("audit rows");
    assert_eq!(audit["audit"], true);
    assert_eq!(
        rows.len(),
        2,
        "audit widens to every observed session: {rows:?}"
    );
    let codex_row = rows
        .iter()
        .find(|row| row["kind"] == "codex")
        .expect("codex row");
    assert_eq!(codex_row["agent_id"], "codex-session-xyz");
    assert_eq!(codex_row["branch"], "feature-migration");
    assert_eq!(codex_row["status"], "running");
}

#[test]
fn doctor_audit_does_not_turn_ended_failures_into_findings() {
    let env = Env::new();
    env.record(&env.project_root);
    for id in ["active", "ended"] {
        inject_lifecycle(
            &env,
            "claude",
            id,
            LifecycleSignal::TurnStarted { turn_id: None },
            None,
        );
        inject_lifecycle(
            &env,
            "claude",
            id,
            LifecycleSignal::TurnEnded {
                errored: true,
                parked_on_background: false,
                turn_id: None,
            },
            None,
        );
    }
    inject_lifecycle(&env, "claude", "ended", LifecycleSignal::Ended, None);
    for signal in [
        LifecycleSignal::Registered,
        LifecycleSignal::TurnStarted { turn_id: None },
        LifecycleSignal::TurnEnded {
            errored: true,
            parked_on_background: false,
            turn_id: None,
        },
        LifecycleSignal::Ended,
    ] {
        inject_lifecycle_with_launch(
            &env,
            "codex",
            "ended-child",
            signal,
            None,
            LaunchParams {
                parent_agent_id: Some("active".into()),
                parent_agent_kind: Some(AgentKind::new_unchecked("claude")),
                launch_depth: Some(1),
                ..Default::default()
            },
        );
    }
    let runtime = env
        .store()
        .runtime_projection(rimz::RuntimeScope::Runtime)
        .unwrap();
    let child = runtime
        .agents
        .iter()
        .find(|agent| agent.agent_id.as_str() == "ended-child")
        .expect("ended launched child remains visible under its live parent");
    assert!(
        child.ended_at.is_some() && child.is_launched_child(),
        "{child:?}"
    );
    assert_eq!(child.status, rimz::agents::AgentStatus::Failed);
    let closing = |audit| {
        let mut command = env.rimz();
        command.arg("doctor").env("RIMZ_TEST_DISK_SPACE", "100,100");
        if audit {
            command.arg("--audit");
        }
        let output = command.output().unwrap();
        assert!(output.status.success(), "{output:?}");
        let text = String::from_utf8(output.stdout).unwrap();
        let start = text
            .lines()
            .position(|line| {
                line.contains(" problems in ")
                    || line.contains(" problem in ")
                    || line.contains(" warnings in ")
                    || line.contains(" warning in ")
                    || line.starts_with("✓ everything")
            })
            .unwrap();
        let closing = text.lines().skip(start).collect::<Vec<_>>().join("\n");
        assert!(!closing.contains("on codex@default is failed"), "{closing}");
        closing
    };
    assert_eq!(closing(false), closing(true));
}

#[test]
fn doctor_reports_machine_task_root_problem() {
    let env = Env::new();
    std::fs::write(
        env.rimz_home().join("loop.toml"),
        "[tasks.one]\nargs=['true']\ntimeout='1m'\ncron='0 * * * *'\n",
    )
    .unwrap();
    let report = doctor_json(&env.rimz().args(["doctor", "--json"]).output().unwrap());
    let tasks = report["loop_tasks"]["tasks"].as_array().unwrap();
    assert_eq!(tasks.len(), 1, "{report}");
    let row = &tasks[0];
    assert_eq!(row["name"], "one", "{report}");
    assert_eq!(row["valid"], false, "{report}");
    assert_eq!(row["root"], "", "{report}");
    assert_eq!(row["room_open"], false, "{report}");
    assert_eq!(row["holds_worktrees"], json!([]), "{report}");
    let when = row["when"].as_str().unwrap();
    assert!(
        when.starts_with("invalid:") && when.contains("no `root`"),
        "{report}"
    );
    assert_eq!(report["loop_tasks"]["unscheduled"], json!([]), "{report}");
    let output = env.rimz().arg("doctor").output().unwrap();
    let text = String::from_utf8_lossy(&output.stdout);
    assert!(text.contains("✗ LOOP TASKS: one:"), "{text}");
    assert!(
        text.contains("absolute path") && text.contains("rimz loop remove one"),
        "{text}"
    );
    assert!(!text.contains("one has no scheduler"), "{text}");
    assert!(
        !text.contains("repair the task's trigger or action"),
        "{text}"
    );
}

#[test]
fn doctor_counts_an_invalid_loop_action() {
    let env = Env::new();
    std::fs::write(
        env.rimz_home().join("loop.toml"),
        format!(
            "[tasks.broken]\nroot = '{}'\nwhen = ['ci=failed']\n",
            env.project_root.display()
        ),
    )
    .unwrap();
    let report = doctor_json(&env.rimz().args(["doctor", "--json"]).output().unwrap());
    assert_eq!(report["loop_tasks"]["tasks"][0]["valid"], false, "{report}");
    let output = env.rimz().arg("doctor").output().unwrap();
    let text = String::from_utf8_lossy(&output.stdout);
    assert!(text.contains("✗ LOOP TASKS: broken:"), "{text}");
}

#[test]
fn doctor_reports_outdated_pi_extension_in_json_and_text_without_writing() {
    let env = Env::new();
    let stub_dir = stub_agent_binaries(&env, &["pi"]);
    env.install_agent_hooks("pi");
    let path = env.home_root.join(".pi/agent/extensions/rimz.ts");
    let stale = "// _rimz_managed\n// old extension\n";
    std::fs::write(&path, stale).unwrap();
    let report = doctor_json(
        &env.rimz()
            .args(["doctor", "--json"])
            .env("PATH", &stub_dir)
            .output()
            .unwrap(),
    );
    let row = hook(report["hooks"].as_array().unwrap(), "pi");
    assert_eq!(
        row["status"],
        json!({
            "state": "outdated", "files": [path],
            "fix": "run `rimz hooks install pi` to update ~/.pi/agent/extensions/rimz.ts",
        })
    );
    let output = env
        .rimz()
        .arg("doctor")
        .env("PATH", &stub_dir)
        .output()
        .unwrap();
    assert!(output.status.success(), "{output:?}");
    let text = String::from_utf8_lossy(&output.stdout);
    assert!(
        text.lines()
            .any(|line| line.split_whitespace().eq(["!", "pi", "out", "of", "date"])),
        "{text}"
    );
    assert!(text.contains("! HOOKS: pi out of date"), "{text}");
    assert_eq!(
        text.matches("fix: run `rimz hooks install pi` to update ~/.pi/agent/extensions/rimz.ts")
            .count(),
        1,
        "{text}"
    );
    assert!(
        text.lines()
            .any(|line| line.contains("reporting to RimZ:") && line.contains("pi")),
        "{text}"
    );
    assert_eq!(std::fs::read_to_string(path).unwrap(), stale);
}

#[test]
fn doctor_reports_a_stale_claude_mod_and_a_missing_mod_entry_without_writing() {
    let env = Env::new();
    let stub_dir = stub_agent_binaries(&env, &["claude"]);
    env.install_agent_hooks("claude");
    let doctor = || {
        let report = doctor_json(
            &env.rimz()
                .args(["doctor", "--json"])
                .env("PATH", &stub_dir)
                .output()
                .unwrap(),
        );
        hook(report["hooks"].as_array().unwrap(), "claude")["status"].clone()
    };
    assert_eq!(doctor()["state"], "installed", "fresh install");

    let module = env.rimz_home().join("mods/claude/hooks/rimz.ts");
    std::fs::write(&module, "stale").unwrap();
    let status = doctor();
    assert_eq!(status["state"], "outdated", "{status}");
    assert_eq!(status["files"], json!([module]), "{status}");
    assert_eq!(std::fs::read_to_string(&module).unwrap(), "stale");

    env.install_agent_hooks("claude");
    let settings = env.home_root.join(".claude/settings.json");
    let mut root: serde_json::Value =
        serde_json::from_slice(&std::fs::read(&settings).unwrap()).unwrap();
    root.as_object_mut().unwrap().remove("env");
    std::fs::write(&settings, root.to_string()).unwrap();
    let status = doctor();
    assert_eq!(status["state"], "outdated", "{status}");
    assert_eq!(status["files"], json!([settings]), "{status}");
    let output = env
        .rimz()
        .arg("doctor")
        .env("PATH", &stub_dir)
        .output()
        .unwrap();
    let text = String::from_utf8_lossy(&output.stdout);
    assert!(text.contains("! HOOKS: claude out of date"), "{text}");
}

#[test]
fn doctor_reports_outdated_relative_override_with_absolute_file_path() {
    let env = Env::new();
    let stub_dir = stub_agent_binaries(&env, &["pi"]);
    let path = env.project_root.join("old-pi.ts");
    std::fs::write(&path, "// _rimz_managed\n// old extension\n").unwrap();
    let report = doctor_json(
        &env.rimz()
            .args(["doctor", "--json"])
            .env("PATH", &stub_dir)
            .env("RIMZ_PI_EXTENSION", "./old-pi.ts")
            .output()
            .unwrap(),
    );
    let row = hook(report["hooks"].as_array().unwrap(), "pi");
    assert_eq!(row["status"]["state"], "outdated", "{row}");
    assert_eq!(row["status"]["files"], json!([path]), "{row}");
    assert_eq!(
        fix(row),
        "run `rimz hooks install pi` to update ~/project/old-pi.ts"
    );
}

#[test]
fn doctor_reports_outdated_claude_owned_handler_but_missing_events_are_not_installed() {
    let env = Env::new();
    let stub_dir = stub_agent_binaries(&env, &["claude"]);
    env.install_agent_hooks("claude");
    let path = env.home_root.join(".claude/settings.json");
    let mut settings: Value = serde_json::from_slice(&std::fs::read(&path).unwrap()).unwrap();
    settings["hooks"]["Stop"][0]["hooks"][0]["timeout"] = json!(999);
    std::fs::write(&path, serde_json::to_vec(&settings).unwrap()).unwrap();
    let report = doctor_json(
        &env.rimz()
            .args(["doctor", "--json"])
            .env("PATH", &stub_dir)
            .output()
            .unwrap(),
    );
    let row = hook(report["hooks"].as_array().unwrap(), "claude");
    assert_eq!(row["status"]["state"], "outdated", "{row}");
    assert_eq!(row["status"]["files"], json!([path]));
    assert_eq!(
        fix(row),
        "run `rimz hooks install claude` to update ~/.claude/settings.json"
    );

    settings["hooks"].as_object_mut().unwrap().remove("Stop");
    std::fs::write(path, serde_json::to_vec(&settings).unwrap()).unwrap();
    let report = doctor_json(
        &env.rimz()
            .args(["doctor", "--json"])
            .env("PATH", &stub_dir)
            .output()
            .unwrap(),
    );
    assert_eq!(
        hook(report["hooks"].as_array().unwrap(), "claude")["status"]["state"],
        "not_installed"
    );
}

#[test]
fn doctor_reports_outdated_antigravity_plugin_but_missing_events_or_mcp_are_not_installed() {
    let env = Env::new();
    let stub_dir = stub_agent_binaries(&env, &["agy"]);
    env.install_agent_hooks("antigravity");
    let plugin = env.home_root.join(".gemini/config/plugins/rimz");
    let mcp_path = plugin.join("mcp_config.json");
    let hooks_path = plugin.join("hooks.json");

    let mut mcp: Value = serde_json::from_slice(&std::fs::read(&mcp_path).unwrap()).unwrap();
    mcp["mcpServers"]["tools"]["description"] = json!("RimZ tools");
    std::fs::write(&mcp_path, serde_json::to_vec(&mcp).unwrap()).unwrap();

    let report = doctor_json(
        &env.rimz()
            .args(["doctor", "--json"])
            .env("PATH", &stub_dir)
            .output()
            .unwrap(),
    );
    let row = hook(report["hooks"].as_array().unwrap(), "antigravity");
    assert_eq!(row["status"]["state"], "outdated", "{row}");
    assert_eq!(row["status"]["files"], json!([mcp_path]));
    assert_eq!(
        fix(row),
        "run `rimz hooks install antigravity` to update ~/.gemini/config/plugins/rimz/mcp_config.json"
    );

    let canonical_hooks = std::fs::read(&hooks_path).unwrap();
    let mut hooks: Value = serde_json::from_slice(&canonical_hooks).unwrap();
    hooks["rimz"].as_object_mut().unwrap().remove("Stop");
    std::fs::write(&hooks_path, serde_json::to_vec(&hooks).unwrap()).unwrap();
    let report = doctor_json(
        &env.rimz()
            .args(["doctor", "--json"])
            .env("PATH", &stub_dir)
            .output()
            .unwrap(),
    );
    assert_eq!(
        hook(report["hooks"].as_array().unwrap(), "antigravity")["status"]["state"],
        "not_installed"
    );

    std::fs::write(&hooks_path, &canonical_hooks).unwrap();
    mcp["mcpServers"]["tools"]["disabled"] = json!(true);
    std::fs::write(&mcp_path, serde_json::to_vec(&mcp).unwrap()).unwrap();
    let report = doctor_json(
        &env.rimz()
            .args(["doctor", "--json"])
            .env("PATH", &stub_dir)
            .output()
            .unwrap(),
    );
    assert_eq!(
        hook(report["hooks"].as_array().unwrap(), "antigravity")["status"]["state"],
        "not_installed"
    );

    std::fs::remove_file(&mcp_path).unwrap();
    let report = doctor_json(
        &env.rimz()
            .args(["doctor", "--json"])
            .env("PATH", &stub_dir)
            .output()
            .unwrap(),
    );
    assert_eq!(
        hook(report["hooks"].as_array().unwrap(), "antigravity")["status"]["state"],
        "not_installed"
    );
}

#[test]
fn doctor_reports_outdated_named_claude_only_in_accounts_and_deduplicates_shared_files() {
    let env = Env::new();
    let stub_dir = stub_agent_binaries(&env, &["claude"]);
    env.install_agent_hooks("claude");
    for name in ["work", "work-alias"] {
        env.rimz()
            .args(["accounts", "add", "claude", name])
            .env("PATH", &stub_dir)
            .assert()
            .success();
    }
    let path = env.rimz_home().join("accounts/claude/work/settings.json");
    let settings = std::fs::read(&path).unwrap();
    std::fs::remove_file(&path).unwrap();
    std::fs::write(&path, settings).unwrap();
    let alias = env
        .rimz_home()
        .join("accounts/claude/work-alias/settings.json");
    std::fs::remove_file(&alias).unwrap();
    std::os::unix::fs::symlink(&path, &alias).unwrap();
    let mut settings: Value = serde_json::from_slice(&std::fs::read(&path).unwrap()).unwrap();
    settings["hooks"]["Stop"][0]["hooks"][0]["timeout"] = json!(999);
    std::fs::write(&path, serde_json::to_vec(&settings).unwrap()).unwrap();
    let report = doctor_json(
        &env.rimz()
            .args(["doctor", "--json"])
            .env("PATH", &stub_dir)
            .output()
            .unwrap(),
    );
    let rows = report["accounts"]["ready"]["rows"].as_array().unwrap();
    let work = rows
        .iter()
        .find(|row| row["kind"] == "claude" && row["name"] == "work")
        .unwrap();
    let expected_fix = concat!(
        "run `rimz accounts add claude work` to update ",
        "~/rimz-home/accounts/claude/work/settings.json"
    );
    assert_eq!(
        work["outdated"],
        json!({
            "files": [path],
            "fix": expected_fix,
        }),
        "{work}"
    );
    assert!(work.get("problem").is_none(), "{work}");
    let alias = rows
        .iter()
        .find(|row| row["kind"] == "claude" && row["name"] == "work-alias")
        .unwrap();
    assert!(alias.get("outdated").is_none(), "{alias}");
    assert_eq!(
        hook(report["hooks"].as_array().unwrap(), "claude")["status"]["state"],
        "installed"
    );
    let output = env
        .rimz()
        .arg("doctor")
        .env("PATH", &stub_dir)
        .output()
        .unwrap();
    let text = String::from_utf8_lossy(&output.stdout);
    assert!(
        text.contains("! ACCOUNTS: claude@work: integration out of date"),
        "{text}"
    );
    assert!(text.contains(&format!("fix: {expected_fix}")), "{text}");
    env.rimz()
        .args(["accounts", "add", "claude", "work"])
        .env("PATH", &stub_dir)
        .assert()
        .success();
    let report = doctor_json(
        &env.rimz()
            .args(["doctor", "--json"])
            .env("PATH", &stub_dir)
            .output()
            .unwrap(),
    );
    let work = report["accounts"]["ready"]["rows"]
        .as_array()
        .unwrap()
        .iter()
        .find(|row| row["kind"] == "claude" && row["name"] == "work")
        .unwrap();
    assert!(work.get("outdated").is_none(), "{work}");
}

#[test]
fn doctor_reports_outdated_shared_pi_extension_once_under_default_hooks() {
    let env = Env::new();
    let stub_dir = stub_agent_binaries(&env, &["pi"]);
    env.rimz()
        .args(["accounts", "add", "pi", "work"])
        .env("PATH", &stub_dir)
        .assert()
        .success();
    let path = env.home_root.join(".pi/agent/extensions/rimz.ts");
    let shared = env.rimz_home().join("accounts/pi/work/extensions");
    assert!(shared.is_symlink());
    assert_eq!(
        shared.join("rimz.ts").canonicalize().unwrap(),
        path.canonicalize().unwrap()
    );
    std::fs::write(&path, "// _rimz_managed\n// old extension\n").unwrap();
    let report = doctor_json(
        &env.rimz()
            .args(["doctor", "--json"])
            .env("PATH", &stub_dir)
            .output()
            .unwrap(),
    );
    let row = hook(report["hooks"].as_array().unwrap(), "pi");
    assert_eq!(row["status"]["state"], "outdated", "{row}");
    assert_eq!(row["status"]["files"], json!([path]));
    let work = report["accounts"]["ready"]["rows"]
        .as_array()
        .unwrap()
        .iter()
        .find(|row| row["kind"] == "pi" && row["name"] == "work")
        .unwrap();
    assert!(work.get("outdated").is_none(), "{work}");
    assert!(work.get("problem").is_none(), "{work}");
    let output = env
        .rimz()
        .arg("doctor")
        .env("PATH", &stub_dir)
        .output()
        .unwrap();
    let text = String::from_utf8_lossy(&output.stdout);
    assert_eq!(
        text.matches("to update ~/.pi/agent/extensions/rimz.ts")
            .count(),
        1,
        "{text}"
    );
    assert!(!text.contains("pi@work: integration out of date"), "{text}");
}

#[test]
fn doctor_uses_configured_rule_install_options_and_prioritizes_untrusted_hooks() {
    let env = Env::new();
    let stub_dir = stub_agent_binaries(&env, &["codex"]);
    env.install_agent_hooks("codex");
    env.rimz()
        .args(["accounts", "add", "codex", "work"])
        .env("PATH", &stub_dir)
        .assert()
        .success();
    let path = env.home_root.join(".codex/rules/rimz.rules");
    std::fs::remove_file(&path).unwrap();
    let report = doctor_json(
        &env.rimz()
            .args(["doctor", "--json"])
            .env("PATH", &stub_dir)
            .output()
            .unwrap(),
    );
    assert_eq!(
        hook(report["hooks"].as_array().unwrap(), "codex")["status"]["state"],
        "installed_untrusted"
    );
    trust_codex_hooks(&env);
    let report = doctor_json(
        &env.rimz()
            .args(["doctor", "--json"])
            .env("PATH", &stub_dir)
            .output()
            .unwrap(),
    );
    let row = hook(report["hooks"].as_array().unwrap(), "codex");
    assert_eq!(row["status"]["state"], "outdated", "{row}");
    assert_eq!(row["status"]["files"], json!([path]));
    let work = report["accounts"]["ready"]["rows"]
        .as_array()
        .unwrap()
        .iter()
        .find(|row| row["kind"] == "codex" && row["name"] == "work")
        .unwrap();
    assert!(
        work.get("outdated").is_none(),
        "missing shared rules still deduplicate: {work}"
    );

    std::fs::write(
        env.rimz_home().join("config.toml"),
        "[agents]\nallow-routine-rimz = false\n",
    )
    .unwrap();
    env.install_agent_hooks("codex");
    std::fs::write(&path, "# _rimz_managed\n# old rules\n").unwrap();
    let report = doctor_json(
        &env.rimz()
            .args(["doctor", "--json"])
            .env("PATH", &stub_dir)
            .output()
            .unwrap(),
    );
    let row = hook(report["hooks"].as_array().unwrap(), "codex");
    assert_eq!(row["status"]["state"], "outdated", "{row}");
    assert_eq!(row["status"]["files"], json!([path]));
    env.install_agent_hooks("codex");
    assert!(!path.exists());
    let report = doctor_json(
        &env.rimz()
            .args(["doctor", "--json"])
            .env("PATH", &stub_dir)
            .output()
            .unwrap(),
    );
    assert_eq!(
        hook(report["hooks"].as_array().unwrap(), "codex")["status"]["state"],
        "installed"
    );
}

#[test]
fn doctor_prioritizes_disabled_hooks_over_outdated_files() {
    let env = Env::new();
    let stub_dir = stub_agent_binaries(&env, &["copilot"]);
    env.install_agent_hooks("copilot");
    let path = env.home_root.join(".copilot/hooks/rimz.json");
    let mut hooks = std::fs::read_to_string(&path).unwrap();
    hooks.push('\n');
    std::fs::write(path, hooks).unwrap();
    let report = doctor_json(
        &env.rimz()
            .args(["doctor", "--json"])
            .env("PATH", &stub_dir)
            .output()
            .unwrap(),
    );
    let row = hook(report["hooks"].as_array().unwrap(), "copilot");
    assert_eq!(row["status"]["state"], "outdated", "{row}");
    let settings = env.copilot_settings_path();
    let mut document: Value = serde_json::from_slice(&std::fs::read(&settings).unwrap()).unwrap();
    document["disableAllHooks"] = json!(true);
    std::fs::write(settings, serde_json::to_vec(&document).unwrap()).unwrap();
    let report = doctor_json(
        &env.rimz()
            .args(["doctor", "--json"])
            .env("PATH", &stub_dir)
            .output()
            .unwrap(),
    );
    assert_eq!(
        hook(report["hooks"].as_array().unwrap(), "copilot")["status"]["state"],
        "installed_disabled"
    );
}

#[test]
fn doctor_json_reports_agent_hook_install_and_trust_states() {
    let env = Env::new();
    let stub_dir = stub_agent_binaries(&env, &["codex", "claude", "kiro-cli"]);
    let report = doctor_json(
        &env.rimz()
            .args(["doctor", "--json"])
            .env("PATH", &stub_dir)
            .output()
            .expect("spawn"),
    );
    let hooks = report["hooks"].as_array().expect("hooks array");
    let codex = hook(hooks, "codex");
    assert_eq!(codex["status"]["state"], "not_installed");
    assert_eq!(codex["detected"], true);
    assert!(
        fix(codex).contains("rimz hooks install codex"),
        "names the codex wiring command: {codex}"
    );
    assert!(
        fix(hook(hooks, "claude")).contains("rimz hooks install claude"),
        "names the claude wiring command"
    );
    let kiro = hook(hooks, "kiro");
    assert_eq!(kiro["status"]["state"], "not_installed");
    assert!(
        fix(kiro).contains("rimz hooks install kiro"),
        "names the kiro wiring command: {kiro}"
    );
    let grok = hook(hooks, "grok");
    assert_eq!(grok["status"]["state"], "not_detected");
    assert_eq!(grok["detected"], false);

    let env = Env::new();
    let stub_dir = stub_agent_binaries(&env, &["codex", "claude"]);
    env.install_agent_hooks("codex");
    let report = doctor_json(
        &env.rimz()
            .args(["doctor", "--json"])
            .env("PATH", &stub_dir)
            .output()
            .expect("spawn"),
    );
    let hooks = report["hooks"].as_array().expect("hooks array");
    let codex = hook(hooks, "codex");
    assert_eq!(
        codex["status"]["state"], "installed_untrusted",
        "freshly installed hooks are untrusted until /hooks"
    );
    assert!(
        fix(codex).contains("run /hooks inside codex and trust the RimZ hooks"),
        "doctor names the trust fix: {codex}"
    );
    assert_eq!(
        hook(hooks, "claude")["status"]["state"],
        "not_installed",
        "claude is still unwired"
    );

    let env = Env::new();
    let stub_dir = stub_agent_binaries(&env, &["codex"]);
    env.install_agent_hooks("codex");
    trust_codex_preflight_hooks(&env);
    let report = doctor_json(
        &env.rimz()
            .args(["doctor", "--json"])
            .env("PATH", &stub_dir)
            .output()
            .expect("spawn"),
    );
    let codex = hook(report["hooks"].as_array().expect("hooks array"), "codex");
    assert_eq!(codex["status"]["state"], "installed_untrusted");
    assert_eq!(codex["status"]["events"], json!(["Interrupt"]));

    let env = Env::new();
    let stub_dir = stub_agent_binaries(&env, &["codex", "claude"]);
    env.install_agent_hooks("codex");
    trust_codex_hooks(&env);
    let report = doctor_json(
        &env.rimz()
            .args(["doctor", "--json"])
            .env("PATH", &stub_dir)
            .output()
            .expect("spawn"),
    );
    let hooks = report["hooks"].as_array().expect("hooks array");
    assert_eq!(
        hook(hooks, "codex")["status"]["state"],
        "installed",
        "trusted hooks read plain installed"
    );
}

fn hook<'a>(hooks: &'a [Value], kind: &str) -> &'a Value {
    hooks
        .iter()
        .find(|hook| hook["kind"] == kind)
        .unwrap_or_else(|| panic!("hook row for {kind}"))
}

fn fix(hook: &Value) -> &str {
    hook["status"]["fix"].as_str().expect("fix string")
}

#[test]
fn doctor_human_report_renders_titled_sections() {
    let env = Env::new();
    let stub_dir = stub_agent_binaries(&env, &["claude"]);
    let output = env
        .rimz()
        .arg("doctor")
        .env("PATH", &stub_dir)
        .output()
        .expect("spawn doctor");
    assert!(
        output.status.success(),
        "doctor failed: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    let stdout = String::from_utf8(output.stdout).expect("utf8");

    for title in [
        "WORKSPACE",
        "MACHINE CONFIG",
        "HOOKS",
        "STORAGE",
        "TEMP UNITS",
        "PROTOCOLS",
        "AGENTS",
        "MESSAGES",
    ] {
        assert!(stdout.contains(title), "missing section {title}:\n{stdout}");
    }
    assert!(
        !stdout.contains("ROOMS"),
        "rooms inventory moved out:\n{stdout}"
    );
    assert!(
        !stdout.contains("renderer:"),
        "static sidebar renderer line is gone:\n{stdout}"
    );
    assert!(
        !stdout.contains("AGENT COVERAGE") && !stdout.contains("HOOKS MATRIX"),
        "static adapter matrices moved to `rimz coverage`:\n{stdout}"
    );
    assert!(
        stdout.contains("rimz hooks install claude"),
        "the closing block carries the wiring command:\n{stdout}"
    );
    let (body, closing) = stdout.split_at(stdout.rfind("\n✗ ").unwrap());
    assert!(
        !body.contains("fix:")
            && !body
                .lines()
                .any(|line| line.split_whitespace().any(|word| word == "FIX")),
        "{body}"
    );
    assert!(
        closing.contains("✗ HOOKS: claude not installed")
            && closing.contains("fix: run `rimz hooks install claude`"),
        "{closing}"
    );
    let not_detected = stdout
        .lines()
        .find(|line| line.contains("not found on this machine:"))
        .expect("absent-agent footer");
    assert!(not_detected.contains("grok"), "{not_detected}");
    assert!(
        !stdout
            .lines()
            .any(|line| line.contains('✗') && line.contains("grok")),
        "absent grok is not an alarm row:\n{stdout}"
    );
    assert!(
        stdout.contains("problems")
            || stdout.contains("warnings")
            || stdout.contains("no problems found"),
        "the report ends with a verdict line:\n{stdout}"
    );
}

#[test]
fn doctor_default_json_omits_unmeasured_disk_bytes() {
    let env = Env::new();
    let report = doctor_json(&env.rimz().args(["doctor", "--json"]).output().unwrap());
    assert!(report.get("disk_usage").is_none(), "{report}");
    let units = &report["temp_units"]["ready"];
    assert!(units.is_object(), "{report}");
    assert!(units.get("reclaimable_bytes").is_none(), "{units}");
    assert!(units.get("in_use_bytes").is_none(), "{units}");
}

#[test]
fn doctor_audit_json_keeps_measured_disk_bytes() {
    let env = Env::new();
    env.record(&env.project_root);
    let paths = env.state_path_for(&env.project_root);
    std::fs::create_dir_all(paths.room_shared_dir.join("run")).unwrap();
    std::fs::write(paths.room_shared_dir.join("run/report"), "report").unwrap();
    let report = doctor_json(
        &env.rimz()
            .args(["doctor", "--audit", "--json"])
            .output()
            .unwrap(),
    );
    assert!(report["disk_usage"]["total_bytes"].is_u64(), "{report}");
    let room = &report["disk_usage"]["room"];
    assert_eq!(room["path"], json!(paths.root), "{room}");
    assert_eq!(room["present"], true, "{room}");
    assert!(room["entries"].is_u64() && room["bytes"].is_u64(), "{room}");
    let folders = room["folders"].as_array().expect("room folder breakdown");
    let names: Vec<_> = folders
        .iter()
        .map(|folder| folder["name"].as_str())
        .collect();
    assert_eq!(
        names,
        [
            "log",
            "records",
            "audit",
            "cache",
            "owned",
            "tmp",
            "shared",
            "team-notes",
            "out",
            "locks"
        ]
        .map(Some)
    );
    assert!(
        folders.iter().all(|folder| folder["entries"].is_u64()
            && folder["bytes"].is_u64()
            && folder["present"].is_boolean()
            && folder["path"].is_string()
            && folder.get("fix").is_none()),
        "{room}"
    );
    let never_swept: Vec<_> = folders
        .iter()
        .map(|folder| folder["never_swept"].as_bool())
        .collect();
    assert_eq!(
        never_swept,
        [
            false, false, false, true, false, false, true, true, false, false
        ]
        .map(Some)
    );
    assert_eq!(folders[6]["entries"], 2, "{room}");
    assert_eq!(folders[6]["largest"], json!({"name": "run", "entries": 2}));
    let units = &report["temp_units"]["ready"];
    assert!(units["reclaimable_bytes"].is_u64(), "{units}");
    assert!(units["in_use_bytes"].is_u64(), "{units}");

    write_machine_config(&env, "[gc]\nteam_notes_retention = \"30d\"\n");
    let report = doctor_json(
        &env.rimz()
            .args(["doctor", "--audit", "--json"])
            .output()
            .unwrap(),
    );
    assert_eq!(
        report["disk_usage"]["room"]["folders"][7]["never_swept"],
        false
    );
}

#[test]
fn doctor_audit_without_workspace_omits_room_breakdown() {
    let env = Env::new();
    std::fs::write(env.rimz_home().join("ws"), "not a directory").unwrap();
    let report = doctor_json(
        &env.rimz()
            .args(["doctor", "--audit", "--json"])
            .output()
            .unwrap(),
    );
    assert!(report["workspace"].get("unavailable").is_some(), "{report}");
    assert!(report["disk_usage"].is_object(), "{report}");
    assert!(report["disk_usage"].get("room").is_none(), "{report}");
}

#[test]
fn doctor_reclaimable_empty_units_warn_in_both_modes() {
    let env = Env::new();
    env.record(&env.project_root);
    write_machine_config(
        &env,
        "[gc]\ntmp_floor_percent = 10\ntmp_floor_min = \"0\"\n",
    );
    std::fs::create_dir_all(
        env.state_path_for(&env.project_root)
            .temp_unit_dir(Some("empty")),
    )
    .unwrap();
    for audit in [false, true] {
        let mut command = env.rimz();
        command.arg("doctor").env("RIMZ_TEST_DISK_SPACE", "1,100");
        if audit {
            command.arg("--audit");
        }
        let output = command.output().unwrap();
        let text = String::from_utf8(output.stdout).unwrap();
        assert!(
            text.contains("rimz gc --tmp-floor"),
            "audit={audit}: {text}"
        );
        assert!(!text.contains("stop or restart"), "audit={audit}: {text}");
    }
}

#[test]
fn doctor_temp_units_reports_pressure_without_writing_state() {
    let env = Env::new();
    env.record(&env.project_root);
    write_machine_config(
        &env,
        "[gc]\ntmp_floor_percent = 10\ntmp_floor_min = \"0\"\n",
    );
    let paths = env.state_path_for(&env.project_root);
    let unit = paths.temp_unit_dir(Some("orphan"));
    std::fs::create_dir_all(&unit).unwrap();
    std::fs::write(unit.join("scratch"), "data").unwrap();
    let before = tree_listing(&env.rimz_home());
    let output = env
        .rimz()
        .args(["doctor", "--json"])
        .env("RIMZ_TEST_DISK_SPACE", "1,100")
        .output()
        .unwrap();
    let report = doctor_json(&output);
    assert_eq!(report["temp_units"]["ready"]["free_bytes"], 1);
    assert_eq!(report["temp_units"]["ready"]["floor_bytes"], 10);
    assert_eq!(report["temp_units"]["ready"]["eviction_paused"], false);
    assert_eq!(report["temp_units"]["ready"]["reclaimable_units"], 1);
    assert_eq!(report["temp_units"]["ready"]["past_grace_units"], 0);
    assert_eq!(report["temp_units"]["ready"]["in_use_units"], 0);
    assert_eq!(tree_listing(&env.rimz_home()), before);
    let text = env
        .rimz()
        .arg("doctor")
        .env("RIMZ_TEST_DISK_SPACE", "1,100")
        .output()
        .unwrap();
    let text = String::from_utf8(text.stdout).unwrap();
    assert!(text.contains("TEMP UNITS"), "{text}");
    assert!(text.contains("rimz gc --tmp-floor"), "{text}");
    std::fs::remove_dir_all(&unit).unwrap();
    let text = env
        .rimz()
        .arg("doctor")
        .env("RIMZ_TEST_DISK_SPACE", "1,100")
        .output()
        .unwrap();
    let text = String::from_utf8(text.stdout).unwrap();
    assert!(text.contains("stop or restart"), "{text}");
}

#[test]
fn doctor_temp_units_reports_paused_eviction_and_the_resume_fix() {
    let env = Env::new();
    env.record(&env.project_root);
    write_machine_config(
        &env,
        "[gc]\nauto = false\ntmp_floor_percent = 10\ntmp_floor_min = \"0\"\n",
    );
    let unit = env
        .state_path_for(&env.project_root)
        .temp_unit_dir(Some("orphan"));
    std::fs::create_dir_all(&unit).unwrap();
    let before = tree_listing(&env.rimz_home());
    let output = env
        .rimz()
        .args(["doctor", "--json"])
        .env("RIMZ_TEST_DISK_SPACE", "1,100")
        .output()
        .unwrap();
    let report = doctor_json(&output);
    let units = &report["temp_units"]["ready"];
    assert_eq!(units["reclaimable_units"], 1);
    assert_eq!(units["past_grace_units"], 0);
    let output = env
        .rimz()
        .arg("doctor")
        .env("RIMZ_TEST_DISK_SPACE", "1,100")
        .output()
        .unwrap();
    let text = String::from_utf8(output.stdout).unwrap();
    assert_eq!(tree_listing(&env.rimz_home()), before);
    assert_eq!(
        (
            units["eviction_paused"].as_bool(),
            text.lines()
                .any(|line| line.trim_start().starts_with("eviction:")
                    && line.contains("pressure eviction is paused by gc.auto = false")),
            text.contains("rimz config set gc.auto true"),
            text.contains("rimz gc --tmp-floor"),
            text.contains("rimz gc --all"),
        ),
        (Some(true), true, true, false, false),
        "{units}\n{text}"
    );
}

#[test]
fn doctor_reports_unparseable_machine_config_in_json_and_human_output() {
    let env = Env::new();
    let path = env.rimz_home().join("theme.toml");
    std::fs::create_dir_all(path.parent().expect("config parent")).expect("mkdir config");
    std::fs::write(&path, "[theme.display]\nmax_cols = 64\nmax_cols = 72\n")
        .expect("write broken theme config");

    let report = doctor_json(
        &env.rimz()
            .args(["doctor", "--json"])
            .output()
            .expect("spawn doctor"),
    );
    let broken = report["machine_config"]["broken_files"]
        .as_array()
        .expect("broken files array");
    assert_eq!(broken.len(), 1, "one broken config file: {broken:?}");
    assert_eq!(broken[0]["path"], path.display().to_string());
    assert_eq!(
        broken[0]["error"],
        format!(
            "line 3: `max_cols` is defined more than once in the same table; fix: remove the extra `max_cols` at {}:3, then re-run",
            path.display()
        ),
        "classified parse error: {broken:?}",
    );
    assert_eq!(report["remote_control"]["state"], "off");

    let output = env.rimz().arg("doctor").output().expect("spawn doctor");
    assert!(
        output.status.success(),
        "doctor succeeds with broken config"
    );
    let stdout = String::from_utf8(output.stdout).expect("utf8 human report");
    assert!(stdout.contains("MACHINE CONFIG"), "{stdout}");
    assert!(stdout.contains("theme.toml is unparseable"), "{stdout}");
    assert!(
        stdout.contains("line 3: `max_cols` is defined more than once"),
        "{stdout}",
    );
    let (body, closing) = stdout.split_at(stdout.rfind("\n✗ ").unwrap());
    assert!(!body.contains("fix:"), "{body}");
    assert!(
        closing.contains("fix: remove the extra `max_cols`"),
        "{closing}"
    );
}

#[test]
fn doctor_reports_remote_control_unavailable_with_a_broken_core_config() {
    let env = Env::new();
    let path = env.rimz_home().join("config.toml");
    std::fs::create_dir_all(path.parent().expect("config parent")).expect("mkdir config");
    std::fs::write(&path, "[remote_control]\nclaude = true\nclaude = false\n")
        .expect("write broken core config");

    let report = doctor_json(
        &env.rimz()
            .args(["doctor", "--json"])
            .output()
            .expect("spawn doctor"),
    );
    assert_eq!(report["remote_control"]["state"], "unavailable");
    assert_eq!(
        report["remote_control"]["error"],
        format!(
            "line 3: `claude` is defined more than once in the same table; fix: remove the extra `claude` at {}:3, then re-run",
            path.display()
        )
    );

    let output = env.rimz().arg("doctor").output().expect("spawn doctor");
    assert!(
        output.status.success(),
        "doctor succeeds with broken config"
    );
    let stdout = String::from_utf8(output.stdout).expect("utf8 human report");
    let remote = stdout
        .lines()
        .find(|line| line.contains("config unavailable"))
        .expect("remote-control config failure");
    assert!(!remote.contains("fix:"), "{remote}");
}

#[test]
fn doctor_classifies_an_unparseable_project_config() {
    let env = Env::new();
    let path = env.project_root.join(".rimz/config.toml");
    env.write_config(
        &env.project_root,
        "[profiles.planner]\nharness = \"claude\"\nharness = \"codex\"\n",
    );

    let report = doctor_json(
        &env.rimz()
            .args(["doctor", "--json"])
            .output()
            .expect("spawn doctor"),
    );

    assert_eq!(
        report["trust"]["unavailable"]["error"],
        format!(
            "line 3: `harness` is defined more than once in the same table; fix: remove the extra `harness` at {}:3, then re-run",
            path.display()
        )
    );
}

#[test]
fn doctor_ttyd_follows_web_enabled_on_both_backends() {
    for (mux, version_arg, version) in [
        ("zellij", "--version", "zellij 0.44.3"),
        ("tmux", "-V", "tmux 3.5"),
    ] {
        let env = Env::new();
        let stub_dir = stub_mux_version(&env, "mux-bin", mux, version_arg, version);
        let path = path_with_only(&[stub_dir]);

        for enabled in [true, false] {
            if !enabled {
                write_machine_config(&env, "[web]\nenabled = false\n");
            }
            let report = doctor_json(
                &env.rimz()
                    .args(["doctor", "--json", "--mux", mux])
                    .env("PATH", &path)
                    .output()
                    .expect("spawn doctor"),
            );
            let ready = &report["mux"]["ready"];
            assert_eq!(ready["name"], mux, "{report}");
            assert_eq!(ready.get("ttyd").is_some(), enabled, "{report}");
        }
    }
}

#[test]
fn doctor_reports_duplicate_mux_binaries() {
    let env = Env::new();
    let first_dir = stub_mux_version(&env, "mux-one", "zellij", "--version", "zellij 0.44.3-a");
    let second_dir = stub_mux_version(&env, "mux-two", "zellij", "--version", "zellij 0.44.3-b");
    let path = path_with_only(&[first_dir.clone(), second_dir.clone()]);

    let report = doctor_json(
        &env.rimz()
            .args(["doctor", "--json"])
            .env("PATH", &path)
            .output()
            .expect("spawn doctor"),
    );
    let mux = &report["mux"]["ready"];
    assert_eq!(mux["name"], "zellij");
    assert_eq!(
        mux["binaries"]["active"]["path"],
        first_dir.join("zellij").display().to_string()
    );
    assert_eq!(mux["binaries"]["active"]["version"], "zellij 0.44.3-a");
    let duplicates = mux["binaries"]["duplicates"]
        .as_array()
        .expect("duplicates");
    assert_eq!(duplicates.len(), 1, "{duplicates:?}");
    assert_eq!(
        duplicates[0]["path"],
        second_dir.join("zellij").display().to_string()
    );
    assert_eq!(duplicates[0]["version"], "zellij 0.44.3-b");

    let output = env
        .rimz()
        .arg("doctor")
        .env("PATH", &path)
        .output()
        .expect("spawn doctor");
    assert!(
        output.status.success(),
        "doctor failed: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    let stdout = String::from_utf8(output.stdout).expect("utf8");
    assert!(
        stdout.contains("multiple zellij binaries on PATH"),
        "human report names duplicate mux binaries:\n{stdout}"
    );
}

#[test]
fn doctor_reports_zellij_server_log_excerpt() {
    let env = Env::new();
    let stub_dir = stub_mux_version(&env, "mux-bin", "zellij", "--version", "zellij 0.44.3");
    let tmp = env.home_root.join("tmp");
    let uid = nix::unistd::Uid::current().as_raw();
    let log_path = tmp
        .join(format!("zellij-{uid}"))
        .join("zellij-log")
        .join("zellij.log");
    std::fs::create_dir_all(log_path.parent().expect("log parent")).expect("mkdir log dir");
    std::fs::write(
        &log_path,
        concat!(
            "INFO boot\nWARN first warning\nINFO WARN mid-line ignored\nERROR failed\nPanic occured: boom\n",
            "ERROR a non-fatal error occured\nCaused by:\n    0: reading /private/doctor-path-marker\n    1: doctor-cause-marker\n",
        ),
    )
    .expect("write zellij log");

    let report = doctor_json(
        &env.rimz()
            .args(["doctor", "--json"])
            .env("PATH", path_with_only(std::slice::from_ref(&stub_dir)))
            .env("TMPDIR", &tmp)
            .output()
            .expect("spawn doctor"),
    );
    let log = &report["mux"]["ready"]["log"];
    assert_eq!(log["state"], "ready");
    assert_eq!(log["path"], log_path.display().to_string());
    assert_eq!(log["scope"]["kind"], "host_user");
    assert_eq!(log["scope"]["uid"], uid);
    assert_eq!(log["logical_records"], 6);
    assert_eq!(log["problem_records"], 4);
    assert_eq!(log["log_text_omitted"], false);
    assert_eq!(log["omitted_issue_groups"], 0);
    let issues = log["issues"].as_array().expect("issues");
    assert_eq!(issues.len(), 4, "{issues:?}");
    assert_eq!(issues[0]["source_severity"], "warn");
    assert_eq!(issues[0]["state"], "investigate");
    assert_eq!(issues[0]["impact"], "warn");
    assert_eq!(issues[0]["samples"][0], "WARN first warning");
    assert_eq!(issues[1]["source_severity"], "error");
    assert_eq!(issues[1]["samples"][0], "ERROR failed");
    assert_eq!(issues[2]["source_severity"], "panic");
    assert_eq!(issues[2]["impact"], "alarm");
    assert_eq!(issues[2]["samples"][0], "Panic occured: boom");
    assert_eq!(
        issues[3]["summary"],
        "reading /private/doctor-path-marker: doctor-cause-marker"
    );
    assert!(
        issues[3]["samples"][0]
            .as_str()
            .unwrap()
            .contains("Caused by:\n")
    );

    let stripped = doctor_json(
        &env.rimz()
            .args(["doctor", "--json", "--no-log-text"])
            .env("PATH", path_with_only(std::slice::from_ref(&stub_dir)))
            .env("TMPDIR", &tmp)
            .output()
            .expect("spawn stripped doctor"),
    );
    let serialized = serde_json::to_string(&stripped).expect("serialize report");
    for marker in [
        "first warning",
        "ERROR failed",
        "Panic occured: boom",
        "/private/doctor-path-marker",
        "doctor-cause-marker",
        "Caused by:",
    ] {
        assert!(!serialized.contains(marker), "leaked {marker}");
    }
    let stripped_log = &stripped["mux"]["ready"]["log"];
    assert_eq!(stripped_log["log_text_omitted"], true);
    assert_eq!(stripped_log["problem_records"], log["problem_records"]);
    let stripped_issues = stripped_log["issues"].as_array().expect("stripped issues");
    assert_eq!(stripped_issues.len(), issues.len());
    for (included, omitted) in issues.iter().zip(stripped_issues) {
        assert_eq!(included["occurrences"], omitted["occurrences"]);
        assert!(omitted["samples"].as_array().unwrap().is_empty());
        assert_eq!(omitted["evidence_truncated"], false);
    }

    std::fs::write(&log_path, "INFO boot\nINFO WARN still ignored\n").expect("rewrite zellij log");
    let clean = doctor_json(
        &env.rimz()
            .args(["doctor", "--json"])
            .env("PATH", path_with_only(&[stub_dir]))
            .env("TMPDIR", &tmp)
            .output()
            .expect("spawn doctor"),
    );
    assert_eq!(clean["mux"]["ready"]["log"]["state"], "ready");
    assert_eq!(clean["mux"]["ready"]["log"]["problem_records"], 0);
    assert_eq!(
        clean["mux"]["ready"]["log"]["issues"]
            .as_array()
            .expect("issues")
            .len(),
        0
    );
}

#[test]
fn doctor_json_surfaces_stuck_and_failed_messages() {
    let env = Env::new();
    env.record(&env.project_root);
    inject_lifecycle(
        &env,
        "codex",
        "sess-doctor-message",
        LifecycleSignal::Registered,
        Some("messages"),
    );
    let snapshot = env.store().snapshot_cached().expect("snapshot");
    let agent = snapshot
        .agents
        .iter()
        .find(|agent| agent.agent_id.as_str() == "sess-doctor-message")
        .expect("message agent");

    let mut stuck = MessageRecord::new(
        env.workspace_id.clone(),
        agent,
        "stuck".to_owned(),
        DeliveryGate::Done,
    )
    .with_channel(agent.lane_name());
    stuck.agent_name = Some("coder".to_owned());
    stuck.attempts = 3;
    stuck.last_error = Some("pane rejected".to_owned());
    let stuck_id = stuck.message_id.to_string();
    env.store()
        .queue_message(&stuck, "test-session")
        .expect("queue stuck message");

    let mut failed = MessageRecord::new(
        env.workspace_id.clone(),
        agent,
        "failed".to_owned(),
        DeliveryGate::Done,
    )
    .with_channel(agent.lane_name());
    failed.status = MessageStatus::Errored;
    let failed_id = failed.message_id.to_string();
    env.store()
        .append_event(&EventEnvelope::message_event(
            &failed,
            "test-session",
            MessageEventMethod::Errored,
            Some("pane rejected input"),
        ))
        .expect("append failed message event");

    let mut delivered = MessageRecord::new(
        env.workspace_id.clone(),
        agent,
        "delivered".to_owned(),
        DeliveryGate::Done,
    )
    .with_channel(agent.lane_name());
    delivered.status = MessageStatus::Delivered;
    let delivered_id = delivered.message_id.to_string();
    env.store()
        .append_event(&EventEnvelope::message_event(
            &delivered,
            "test-session",
            MessageEventMethod::Delivered,
            None,
        ))
        .expect("append delivered message event");

    let report = doctor_json(
        &env.rimz()
            .args(["doctor", "--json"])
            .output()
            .expect("spawn"),
    );
    let messages = &report["messages"]["ready"];
    assert_eq!(messages["open"]["queued"], 1);
    let stuck_rows = messages["stuck"].as_array().expect("stuck rows");
    assert_eq!(stuck_rows.len(), 1, "{stuck_rows:?}");
    assert_eq!(stuck_rows[0]["message_id"], stuck_id);
    assert_eq!(stuck_rows[0]["status"], "queued");
    assert_eq!(stuck_rows[0]["target"], "@codex#root");
    assert!(
        stuck_rows[0]["problem"]
            .as_str()
            .expect("problem")
            .contains("attempts 3"),
        "{stuck_rows:?}"
    );
    assert!(
        stuck_rows[0]["problem"]
            .as_str()
            .expect("problem")
            .contains("pane rejected"),
        "{stuck_rows:?}"
    );

    let failures = messages["recent_failures"]
        .as_array()
        .expect("failure rows");
    assert_eq!(failures.len(), 1, "{failures:?}");
    assert_eq!(failures[0]["message_id"], failed_id);
    assert_eq!(failures[0]["status"], "errored");
    assert_eq!(failures[0]["problem"], "pane rejected input");
    assert_eq!(messages["failure_counts"], json!({"errored": 1}));
    assert!(
        !failures.iter().any(|row| row["message_id"] == delivered_id),
        "delivered terminal events stay out of doctor health rows: {failures:?}"
    );
    let listed = env
        .rimz()
        .args(["message", "list", "--all", "--system"])
        .output()
        .unwrap();
    assert!(listed.status.success(), "{listed:?}");
    let listed = String::from_utf8(listed.stdout).unwrap();
    assert!(listed.contains(&failed.message_id.shown()), "{listed}");
    for (args, show_failure) in [(vec!["doctor"], false), (vec!["doctor", "--audit"], true)] {
        let output = env.rimz().args(args).output().unwrap();
        assert!(output.status.success(), "{output:?}");
        let text = String::from_utf8(output.stdout).unwrap();
        assert_eq!(
            text.contains(&failed.message_id.shown()),
            show_failure,
            "{text}"
        );
        assert!(text.contains("1 recent failure: 1 errored"), "{text}");
    }
    for _ in 0..11 {
        let mut failure = MessageRecord::new(
            env.workspace_id.clone(),
            agent,
            "timed out".into(),
            DeliveryGate::Done,
        );
        failure.status = MessageStatus::TimedOut;
        let event = EventEnvelope::message_event(
            &failure,
            "test-session",
            MessageEventMethod::TimedOut,
            Some("deadline passed"),
        );
        env.store().append_event(&event).unwrap();
        env.store().append_event(&event).unwrap();
    }
    for (args, expected_rows) in [
        (vec!["doctor", "--json"], 10),
        (vec!["doctor", "--json", "--audit"], 12),
    ] {
        let report = doctor_json(&env.rimz().args(args).output().unwrap());
        let messages = &report["messages"]["ready"];
        assert_eq!(
            messages["failure_counts"],
            json!({"errored": 1, "timed_out": 11})
        );
        assert_eq!(
            messages["recent_failures"].as_array().unwrap().len(),
            expected_rows
        );
    }
}

#[test]
fn doctor_clear_dismisses_recorded_history() {
    let env = Env::new();
    env.record(&env.project_root);
    write_diag_record(&env, 0, None);
    let _ = write_last_death_marker(&env, SessionDeathCause::Crash, Some(2));
    let mut failed = EventEnvelope::unresolved_message_event(
        env.workspace_id.clone(),
        "test-session",
        "@missing".to_owned(),
        None,
        MessageSender::Human,
        6,
        "receiver not found".to_owned(),
    );
    failed.timestamp = Timestamp::UNIX_EPOCH;
    env.store()
        .append_event(&failed)
        .expect("append failed message event");

    let report = doctor_json(
        &env.rimz()
            .args(["doctor", "--clear", "--json"])
            .output()
            .expect("spawn clear doctor"),
    );
    let cleared_at: Timestamp = report["history_cleared_at"]
        .as_str()
        .expect("history watermark")
        .parse()
        .expect("watermark timestamp");
    assert!(
        report["diagnostics"]["incidents"]
            .as_array()
            .expect("diagnostic incidents")
            .is_empty(),
        "old diagnostics are dismissed: {report}"
    );
    assert!(
        report.get("last_incident").is_none(),
        "old incident is dismissed: {report}"
    );
    assert!(
        report["messages"]["ready"]["recent_failures"]
            .as_array()
            .expect("recent failures")
            .is_empty(),
        "old message failure is dismissed: {report}"
    );

    let paths = env.state_path_for(&env.project_root);
    assert!(paths.doctor_watermark.exists(), "watermark is durable");
    assert!(
        paths.last_death_marker.exists(),
        "incident evidence remains"
    );
    assert!(diag_log_path(&env).exists(), "diagnostic evidence remains");
    assert!(paths.events_log.exists(), "event evidence remains");

    let next = doctor_json(
        &env.rimz()
            .args(["doctor", "--json"])
            .output()
            .expect("spawn doctor after clear"),
    );
    assert_eq!(next["history_cleared_at"], report["history_cleared_at"]);
    assert!(
        next["diagnostics"]["incidents"]
            .as_array()
            .expect("diagnostic incidents")
            .is_empty()
    );
    assert!(next.get("last_incident").is_none());
    assert!(
        next["messages"]["ready"]["recent_failures"]
            .as_array()
            .expect("recent failures")
            .is_empty()
    );

    write_diag_record(
        &env,
        u64::try_from(cleared_at.as_millisecond() + 1).expect("positive timestamp"),
        None,
    );
    let fresh = doctor_json(
        &env.rimz()
            .args(["doctor", "--json"])
            .output()
            .expect("spawn doctor with fresh diagnostic"),
    );
    assert_eq!(
        fresh["diagnostics"]["incidents"]
            .as_array()
            .expect("diagnostic incidents")
            .len(),
        1,
        "post-clear records remain visible: {fresh}"
    );
}

/// `--clear` covers the multiplexer's own log too: a server log spans days of
/// unrelated sessions, so a report that ignores the watermark keeps re-raising
/// history the operator already dismissed.
#[test]
fn doctor_clear_cuts_the_multiplexer_log_at_the_watermark() {
    let env = Env::new();
    let stub_dir = stub_mux_version(&env, "mux-bin", "zellij", "--version", "zellij 0.44.3");
    let tmp = env.home_root.join("tmp");
    let uid = nix::unistd::Uid::current().as_raw();
    let log_path = tmp
        .join(format!("zellij-{uid}"))
        .join("zellij-log")
        .join("zellij.log");
    std::fs::create_dir_all(log_path.parent().expect("log parent")).expect("mkdir log dir");

    // Zellij stamps records in local wall-clock time with no offset. The test
    // writes UTC and runs doctor under `TZ=UTC`, since a local stamp in the hour
    // a daylight-saving change repeats names two instants.
    let stamp = |offset: jiff::Span| {
        jiff::Timestamp::now()
            .to_zoned_datetime(jiff::tz::TimeZone::UTC)
            .checked_add(offset)
            .expect("shifted time")
            .strftime("%Y-%m-%d %H:%M:%S%.3f")
            .to_string()
    };
    let record = |at: &str, message: &str| {
        format!(
            "ERROR  |zellij_server::pty       | {at} [pty] zellij-server/src/pty.rs:9: {message}\n"
        )
    };
    std::fs::write(
        &log_path,
        record(&stamp(jiff::Span::new().hours(-2)), "old trouble"),
    )
    .expect("write zellij log");

    let cleared = env
        .rimz()
        .args(["doctor", "--clear", "--json"])
        .env("PATH", path_with_only(std::slice::from_ref(&stub_dir)))
        .env("TMPDIR", &tmp)
        .env("TZ", "UTC")
        .output()
        .expect("spawn clear doctor");
    let cleared = doctor_json(&cleared);
    let log = &cleared["mux"]["ready"]["log"];
    assert_eq!(log["records_before_cutoff"], 1);
    assert_eq!(
        log["problem_records"], 0,
        "the dismissed record stops counting: {log}"
    );

    let mut appended = std::fs::read_to_string(&log_path).expect("read log");
    appended.push_str(&record(&stamp(jiff::Span::new().minutes(5)), "new trouble"));
    std::fs::write(&log_path, appended).expect("append zellij log");

    let after = doctor_json(
        &env.rimz()
            .args(["doctor", "--json"])
            .env("PATH", path_with_only(&[stub_dir]))
            .env("TMPDIR", &tmp)
            .env("TZ", "UTC")
            .output()
            .expect("spawn doctor after clear"),
    );
    let log = &after["mux"]["ready"]["log"];
    assert_eq!(log["records_before_cutoff"], 1);
    assert_eq!(log["problem_records"], 1);
    let issues = log["issues"].as_array().expect("issues");
    assert_eq!(issues.len(), 1, "{issues:?}");
    assert_eq!(issues[0]["summary"], "new trouble");
}

#[test]
fn doctor_labels_stale_build_diagnostics() {
    let env = Env::new();
    env.record(&env.project_root);
    write_diag_record(&env, rimz::utils::time::unix_now_ms(), Some("stale-build"));

    let report = doctor_json(
        &env.rimz()
            .args(["doctor", "--json"])
            .output()
            .expect("spawn doctor"),
    );
    let rows = report["diagnostics"]["incidents"]
        .as_array()
        .expect("diagnostic incidents");
    assert_eq!(rows.len(), 1, "one diagnostic row: {rows:?}");
    assert_eq!(rows[0]["build"], "stale-build");
    assert_eq!(rows[0]["stale_build"], true);

    let output = env.rimz().arg("doctor").output().expect("spawn doctor");
    assert!(
        output.status.success(),
        "doctor failed: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    let stdout = String::from_utf8(output.stdout).expect("utf8 human report");
    assert!(stdout.contains("old build stale-build"), "{stdout}");
}

#[test]
fn doctor_writes_json_report_to_file() {
    let env = Env::new();
    let path = env.home_root.join("doctor-report.json");
    let output = env
        .rimz()
        .args(["doctor", "--json", "--output"])
        .arg(&path)
        .output()
        .expect("spawn doctor");
    assert!(
        output.status.success(),
        "doctor failed: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    assert!(
        output.stdout.is_empty(),
        "a file dump writes nothing to stdout: {:?}",
        String::from_utf8_lossy(&output.stdout)
    );
    let bytes = std::fs::read(&path).expect("report file on disk");
    let report: Value = serde_json::from_slice(&bytes).expect("valid json on disk");
    assert!(report["hooks"].is_array(), "report is the full document");
}

#[test]
fn doctor_reports_last_incident() {
    let env = Env::new();
    let archive = write_last_death_marker(&env, SessionDeathCause::Crash, Some(2))
        .expect("crash marker creates archive");
    let report = doctor_json(
        &env.rimz()
            .args(["doctor", "--json"])
            .output()
            .expect("spawn"),
    );
    let incident = &report["last_incident"];
    assert_eq!(incident["cause"], "crash");
    assert_eq!(incident["recovered"], 2);
    assert_eq!(
        incident["lost_agents"]
            .as_array()
            .expect("lost agents")
            .len(),
        2
    );
    assert!(
        incident["forensics"]
            .as_str()
            .expect("forensics path")
            .ends_with(archive.file_name().expect("archive name").to_str().unwrap()),
        "{incident}"
    );

    let env = Env::new();
    let _ = write_last_death_marker(&env, SessionDeathCause::Reboot, Some(1));
    let report = doctor_json(
        &env.rimz()
            .args(["doctor", "--json"])
            .output()
            .expect("spawn"),
    );
    let incident = report["last_incident"]
        .as_object()
        .expect("last incident object");
    assert_eq!(incident["cause"], "reboot");
    assert_eq!(incident["recovered"], 1);
    assert!(
        !incident.contains_key("forensics"),
        "reboot has no crash archive pointer: {incident:?}"
    );
}

fn write_last_death_marker(
    env: &Env,
    cause: SessionDeathCause,
    recovered: Option<usize>,
) -> Option<PathBuf> {
    let paths = env.state_path_for(&env.project_root);
    let marker = LastDeathMarker {
        cause,
        lost_agents: vec![
            SessionDeathAgent {
                kind: AgentKind::new_unchecked("claude"),
                agent_id: "sess-a".into(),
                name: Some("lucid-atlas".to_owned()),
            },
            SessionDeathAgent {
                kind: AgentKind::new_unchecked("codex"),
                agent_id: "sess-b".into(),
                name: Some("quiet-comet".to_owned()),
            },
        ],
        at: Timestamp::UNIX_EPOCH,
        recovered,
    };
    rimz::disk::atomic::write_temp_then_rename(&paths.last_death_marker, &marker)
        .expect("write last death marker");
    (cause == SessionDeathCause::Crash).then(|| {
        std::fs::create_dir_all(paths.crashes_dir.join("20260708T082717Z"))
            .expect("mkdir older crash archive");
        let archive = paths.crashes_dir.join("20260709T082717Z");
        std::fs::create_dir_all(&archive).expect("mkdir crash archive");
        archive
    })
}

fn write_diag_record(env: &Env, at_ms: u64, build: Option<&str>) {
    write_diag_event(
        env,
        at_ms,
        build,
        DiagEvent::RendererExit {
            cause: RendererExitCause::DegradedGaveUp,
        },
    );
}

fn write_diag_event(env: &Env, at_ms: u64, build: Option<&str>, event: DiagEvent) {
    let mut record = DiagEnvelope::new(
        env.workspace_id.clone(),
        "test-session".to_owned(),
        None,
        at_ms,
        event,
    );
    record.build = build.map(ToOwned::to_owned);
    let mut line = serde_json::to_vec(&record).expect("encode diagnostic record");
    line.push(b'\n');
    rimz::disk::atomic::append_record_bytes(&diag_log_path(env), &line)
        .expect("append diagnostic record");
}

fn diag_log_path(env: &Env) -> PathBuf {
    let paths = env.state_path_for(&env.project_root);
    DiagSink::under(paths.root, env.workspace_id.clone(), "test-session", None)
        .log_path()
        .expect("diagnostic log path")
}

fn hook_lag() -> DiagEvent {
    DiagEvent::HookDrainLag {
        ingress: rimz::ids::EventId::new(),
        hook_event: Some("Stop".into()),
        lag_ms: 1_399_944,
        pending_bytes: 5_474_624,
    }
}

#[test]
fn doctor_recent_hook_lag_counts_a_diagnostics_warning() {
    let env = Env::new();
    env.record(&env.project_root);
    write_diag_event(
        &env,
        rimz::utils::time::unix_now_ms() - 60_000,
        None,
        hook_lag(),
    );
    let output = env.rimz().arg("doctor").output().unwrap();
    let text = String::from_utf8(output.stdout).unwrap();
    assert!(
        text.lines().any(|line| line.contains("warning")
            && line.contains(" in ")
            && line.contains("DIAGNOSTICS")),
        "{text}"
    );
    let report = doctor_json(&env.rimz().args(["doctor", "--json"]).output().unwrap());
    let incident = &report["diagnostics"]["incidents"][0];
    assert_eq!(incident["state"], "investigate");
    assert_eq!(incident["impact"], "warn");
    assert_eq!(
        incident["drain_lag"],
        json!({"worst_lag_ms": 1_399_944, "peak_pending_bytes": 5_474_624})
    );
}

#[test]
fn doctor_quiet_hook_lag_is_settled_without_a_diagnostics_warning() {
    let env = Env::new();
    env.record(&env.project_root);
    write_diag_event(
        &env,
        rimz::utils::time::unix_now_ms() - 1_200_000,
        None,
        hook_lag(),
    );
    let report = doctor_json(&env.rimz().args(["doctor", "--json"]).output().unwrap());
    let incident = &report["diagnostics"]["incidents"][0];
    assert_eq!(incident["state"], "recovered");
    assert_eq!(incident["impact"], "info");
    let output = env.rimz().arg("doctor").output().unwrap();
    let text = String::from_utf8(output.stdout).unwrap();
    assert!(
        text.contains("1 handled and closed themselves: hook_drain_lag"),
        "{text}"
    );
    assert!(
        !text.lines().any(|line| line.contains("warning")
            && line.contains(" in ")
            && line.contains("DIAGNOSTICS")),
        "{text}"
    );
}

#[test]
fn doctor_clear_dismisses_recent_hook_lag() {
    let env = Env::new();
    env.record(&env.project_root);
    write_diag_event(
        &env,
        rimz::utils::time::unix_now_ms() - 60_000,
        None,
        hook_lag(),
    );
    let report = doctor_json(
        &env.rimz()
            .args(["doctor", "--clear", "--json"])
            .output()
            .unwrap(),
    );
    assert!(
        report["diagnostics"]["incidents"]
            .as_array()
            .unwrap()
            .is_empty()
    );
    let output = env.rimz().arg("doctor").output().unwrap();
    let text = String::from_utf8(output.stdout).unwrap();
    assert!(!text.contains("hook_drain_lag"), "{text}");
    assert!(
        diag_log_path(&env).is_file(),
        "clearing history preserves the evidence"
    );
}

#[test]
fn doctor_lists_sidebar_key_and_upload_failures_by_default() {
    let env = Env::new();
    env.record(&env.project_root);
    let now = rimz::utils::time::unix_now_ms();
    write_diag_event(
        &env,
        now - 20_000,
        None,
        DiagEvent::SidebarKeyFailed {
            action: rimz::diag::record::SidebarKeyAction::Reopen,
            target: Some("@coder".into()),
            error: "cannot reopen @coder: parent ended".into(),
        },
    );
    write_diag_event(
        &env,
        now - 10_000,
        None,
        DiagEvent::UploadFailed {
            reason: "5 B is over the 4 B upload limit (paste_max)".into(),
        },
    );
    let output = env.rimz().arg("doctor").output().unwrap();
    let text = String::from_utf8(output.stdout).unwrap();
    for part in [
        "sidebar_key_failed",
        "sidebar key failed: reopen @coder: cannot reopen @coder: parent ended",
        "upload_failed",
        "upload failed: 5 B is over the 4 B upload limit (paste_max)",
    ] {
        assert!(text.contains(part), "missing {part}:\n{text}");
    }
    let report = doctor_json(&env.rimz().args(["doctor", "--json"]).output().unwrap());
    let incidents = report["diagnostics"]["incidents"].as_array().unwrap();
    assert_eq!(incidents.len(), 2, "{incidents:?}");
    for kind in ["sidebar_key_failed", "upload_failed"] {
        let row = incidents
            .iter()
            .find(|item| item["kind"] == kind)
            .unwrap_or_else(|| panic!("missing {kind}: {incidents:?}"));
        assert_eq!(row["state"], "investigate");
        assert_eq!(row["impact"], "warn");
    }
}

#[test]
fn doctor_keeps_older_investigate_incident_behind_routine_diagnostics() {
    let env = Env::new();
    env.record(&env.project_root);
    let now = rimz::utils::time::unix_now_ms();
    let oldest = now - 20 * 61_000;
    write_diag_event(
        &env,
        oldest,
        None,
        DiagEvent::SidebarKeyFailed {
            action: rimz::diag::record::SidebarKeyAction::Reopen,
            target: Some("@coder".into()),
            error: "cannot reopen @coder: parent ended".into(),
        },
    );
    for i in 1..=13_u64 {
        write_diag_event(
            &env,
            oldest + i * 61_000,
            None,
            DiagEvent::FetchCycleStats {
                interval_ms: 60_100,
                cycles: 5,
                content_reductions: 2,
                unchanged_reductions: 3,
                fold_ms: 4,
                backstop_cycles: 1,
                deadline_cycles: 0,
                normal_request_cycles: 2,
                fresh_panes_request_cycles: 1,
                hard_refresh_request_cycles: 1,
                unwatched_cycles: 0,
            },
        );
    }
    for (offset, cols) in [(14_u64, 32_u16), (15_u64, 34_u16)] {
        write_diag_event(
            &env,
            oldest + offset * 61_000,
            None,
            DiagEvent::SidebarWidthSettle {
                settled_cols: cols,
                learned_step: None,
                outcome: rimz::diag::record::SidebarWidthSettleOutcome::ReachedTolerance,
            },
        );
    }

    let default_out = env
        .rimz()
        .arg("doctor")
        .env("NO_COLOR", "1")
        .output()
        .unwrap();
    let default_text = String::from_utf8(default_out.stdout).unwrap();
    for part in [
        "16 recent incidents (",
        "sidebar_key_failed",
        "cannot reopen @coder: parent ended",
        "15 handled and closed themselves: fetch_cycle_stats · sidebar_width_settle",
        "! DIAGNOSTICS: sidebar_key_failed:",
    ] {
        assert!(
            default_text.contains(part),
            "missing `{part}` in default output:\n{default_text}"
        );
    }
    assert!(
        default_text.lines().any(|line| line.contains("warning")
            && line.contains(" in ")
            && line.contains("DIAGNOSTICS")),
        "missing DIAGNOSTICS warning in headline:\n{default_text}"
    );
    assert!(
        !default_text.contains("everything checked is healthy"),
        "{default_text}"
    );
    assert!(
        !default_text.contains('\x1b'),
        "NO_COLOR=1 must strip ANSI:\n{default_text}"
    );

    let audit_out = env
        .rimz()
        .args(["doctor", "--audit"])
        .env("NO_COLOR", "1")
        .output()
        .unwrap();
    let audit_text = String::from_utf8(audit_out.stdout).unwrap();
    for part in [
        "16 recent incidents (",
        "sidebar_key_failed",
        "fetch_cycle_stats",
        "sidebar_width_settle",
        "3 older settled incidents omitted",
    ] {
        assert!(
            audit_text.contains(part),
            "missing `{part}` in audit output:\n{audit_text}"
        );
    }

    let report = doctor_json(&env.rimz().args(["doctor", "--json"]).output().unwrap());
    let diagnostics = &report["diagnostics"];
    assert_eq!(diagnostics["state"], "ready");
    assert_eq!(diagnostics["omitted_investigate"], 0);
    assert_eq!(diagnostics["omitted_settled"], 3);
    assert_eq!(
        diagnostics["settled_counts"],
        json!({"fetch_cycle_stats": 13, "sidebar_width_settle": 2})
    );
    let incidents = diagnostics["incidents"].as_array().unwrap();
    assert_eq!(incidents.len(), 13, "{incidents:?}");
    assert_eq!(incidents[0]["kind"], "sidebar_key_failed");
    assert_eq!(incidents[0]["state"], "investigate");
    assert_eq!(incidents[0]["impact"], "warn");
}

fn write_machine_config(env: &Env, text: &str) -> PathBuf {
    let dir = env.rimz_home();
    std::fs::create_dir_all(&dir).expect("mkdir config");
    let path = dir.join("config.toml");
    std::fs::write(&path, text).expect("write machine config");
    path
}

fn write_claude_settings(env: &Env, text: &str) -> PathBuf {
    let path = env.home_root.join("claude-settings.json");
    std::fs::write(&path, text).expect("write claude settings");
    path
}

fn stub_agent_binaries(env: &Env, agents: &[&str]) -> PathBuf {
    let dir = env.home_root.join("bin");
    std::fs::create_dir_all(&dir).expect("mkdir agent bin");
    for agent in agents {
        let path = dir.join(agent);
        std::fs::write(&path, "#!/bin/sh\nexit 0\n").expect("write agent stub");
        std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o755))
            .expect("chmod agent stub");
    }
    dir
}

fn stub_claude_version(env: &Env, version: &str) -> PathBuf {
    let dir = env.home_root.join("bin");
    std::fs::create_dir_all(&dir).expect("mkdir bin");
    let path = dir.join("claude");
    std::fs::write(
        &path,
        format!(
            "#!/bin/sh\nif [ \"$1\" = \"--version\" ]; then echo '{version}'; exit 0; fi\nexit 1\n"
        ),
    )
    .expect("write claude stub");
    let mut perms = std::fs::metadata(&path).expect("metadata").permissions();
    perms.set_mode(0o755);
    std::fs::set_permissions(&path, perms).expect("chmod claude stub");
    dir
}

fn stub_mux_version(
    env: &Env,
    dir_name: &str,
    program: &str,
    version_arg: &str,
    version: &str,
) -> PathBuf {
    let dir = env.home_root.join(dir_name);
    std::fs::create_dir_all(&dir).expect("mkdir mux bin");
    let path = dir.join(program);
    std::fs::write(
        &path,
        format!(
            "#!/bin/sh\nif [ \"${{1:-}}\" = \"-S\" ]; then shift 3; fi\nif [ \"${{1:-}}\" = \"{version_arg}\" ]; then printf '%s\\n' '{version}'; exit 0; fi\nexit 0\n"
        ),
    )
    .expect("write mux stub");
    let mut perms = std::fs::metadata(&path).expect("metadata").permissions();
    perms.set_mode(0o755);
    std::fs::set_permissions(&path, perms).expect("chmod mux stub");
    dir
}

#[derive(Clone, Copy)]
enum StubRoomState {
    Live,
    Exited,
    Absent,
    Unavailable,
}

fn workspace_session_name(env: &Env) -> String {
    env.state_path_for(&env.project_root).dir_name.to_string()
}

fn stub_mux_rooms(env: &Env, zellij: StubRoomState, tmux: StubRoomState) -> PathBuf {
    let dir = env.home_root.join("mux-rooms");
    std::fs::create_dir_all(&dir).expect("mkdir mux rooms");
    let session = workspace_session_name(env);
    let zellij_list = match zellij {
        StubRoomState::Live => format!("printf '%s [Created 1m ago]\\n' '{session}'; exit 0"),
        StubRoomState::Exited => format!(
            "printf '%s [Created 1m ago] (EXITED - attach to resurrect)\\n' '{session}'; exit 0"
        ),
        StubRoomState::Absent => {
            "printf '%s\\n' 'No active zellij sessions found.' >&2; exit 1".to_owned()
        }
        StubRoomState::Unavailable => "printf '%s\\n' 'permission denied' >&2; exit 1".to_owned(),
    };
    write_executable(
        &dir.join("zellij"),
        &format!(
            "#!/bin/sh\nif [ \"${{1:-}}\" = \"--version\" ]; then printf '%s\\n' 'zellij 0.44.3'; exit 0; fi\nif [ \"${{1:-}}\" = \"list-sessions\" ]; then {zellij_list}; fi\nexit 1\n"
        ),
    );

    let tmux_list = match tmux {
        StubRoomState::Live | StubRoomState::Exited => {
            format!("printf '%s\\n' '{session}'; exit 0")
        }
        StubRoomState::Absent => "printf '%s\\n' 'no server running' >&2; exit 1".to_owned(),
        StubRoomState::Unavailable => "printf '%s\\n' 'permission denied' >&2; exit 1".to_owned(),
    };
    // RimZ addresses its own server, so every tmux argv leads with
    // `-S <socket> -u`; the stub steps past it before matching the verb.
    write_executable(
        &dir.join("tmux"),
        &format!(
            "#!/bin/sh\nif [ \"${{1:-}}\" = \"-S\" ]; then shift 3; fi\nif [ \"${{1:-}}\" = \"-V\" ]; then printf '%s\\n' 'tmux 3.5'; exit 0; fi\nif [ \"${{1:-}}\" = \"list-sessions\" ]; then {tmux_list}; fi\nexit 1\n"
        ),
    );
    dir
}

fn write_executable(path: &Path, contents: &str) {
    std::fs::write(path, contents).expect("write executable stub");
    std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o755))
        .expect("chmod executable stub");
}

/// The stubs list a live Zellij room they can never answer a health probe
/// for, so bound the probe: at the default budget every doctor call on a live
/// stub waits the full 8 s before reporting the same outcome.
fn doctor_with_mux(env: &Env, stub_dir: &Path, flag: &str) -> Value {
    doctor_json(
        &env.rimz()
            .args([flag, "doctor", "--json"])
            .env("PATH", path_with_only(&[stub_dir.to_path_buf()]))
            .env("RIMZ_TEST_ZELLIJ_HEALTH_PROBE_MS", "100")
            .output()
            .expect("spawn doctor with mux stubs"),
    )
}

fn write_presence_stamp(env: &Env, mux: Option<MuxName>, session_name: Option<&str>) {
    let runtime = env.runtime_paths();
    runtime.ensure_dirs().expect("runtime dirs");
    let stamp = rimz::sidebar::cache::PresenceStamp {
        written_at_ms: rimz::utils::time::unix_now_ms(),
        mux,
        session_name: session_name.map(ToOwned::to_owned),
    };
    rimz::disk::atomic::write_temp_then_rename_cache(
        &rimz::sidebar::cache::presence_stamp_path(&runtime),
        &stamp,
    )
    .expect("write presence stamp");
}

#[test]
fn doctor_reads_a_live_room_keys_record_against_saved_keys() {
    let env = Env::new();
    env.record(&env.project_root);
    let config =
        |keymap: &str| format!("[room]\nstyle = \"rimz\"\n[keys]\nkeymap = \"{keymap}\"\n");
    std::fs::write(env.rimz_home().join("config.toml"), config("tmux")).unwrap();
    let keymap = |name: &str| {
        rimz::config::MachineConfig::parse_text(
            Path::new("config.toml"),
            &config(name),
            Path::new("missing-definitions"),
        )
        .unwrap()
        .room_keymap()
    };
    let (saved, bound) = (keymap("tmux"), keymap("rimz"));
    let sent_at_ms = rimz::utils::time::unix_now_ms() - 120_000;
    let runtime = env.runtime_paths();
    let record = runtime
        .root
        .parent()
        .unwrap()
        .parent()
        .unwrap()
        .join("tmux-keys.json");
    std::fs::create_dir_all(record.parent().unwrap()).unwrap();
    std::fs::write(
        &record,
        serde_json::to_vec(&json!({
            "version": 1,
            "applied": {
                "fingerprint": bound.fingerprint(),
                "keymap_name": bound.keymap_name(),
                "room_style": bound.room_style(),
                "applied_at_ms": sent_at_ms - 60_000,
            },
            "sent": {
                "fingerprint": saved.fingerprint(),
                "keymap_name": saved.keymap_name(),
                "room_style": saved.room_style(),
                "sent_at_ms": sent_at_ms,
            },
        }))
        .unwrap(),
    )
    .unwrap();
    assert!(
        rimz::mux::room_settings::applied_keys(&runtime, MuxName::Tmux).is_some(),
        "the seeded tmux keys record must be readable"
    );

    let live = stub_mux_rooms(&env, StubRoomState::Absent, StubRoomState::Live);
    let report = doctor_with_mux(&env, &live, "--tmux");
    assert_eq!(
        report["mux"]["ready"]["room_keys"],
        json!({
            "saved": "tmux keymap",
            "bound": "rimz keymap",
            "state": "not_taken",
            "sent_at_ms": sent_at_ms,
        })
    );
    let output = env
        .rimz()
        .args(["--tmux", "doctor"])
        .env("PATH", path_with_only(&[live]))
        .output()
        .unwrap();
    let text = String::from_utf8_lossy(&output.stdout);
    assert!(
        text.lines()
            .map(str::trim)
            .any(|line| line.starts_with("room keys")
                && line.ends_with(
                    "! saved tmux keymap · bound rimz keymap · tried 2m ago, not taken"
                )),
        "{text}"
    );

    let absent = stub_mux_rooms(&env, StubRoomState::Absent, StubRoomState::Absent);
    let report = doctor_with_mux(&env, &absent, "--tmux");
    assert!(
        report["mux"]["ready"].get("room_keys").is_none(),
        "a room that is not live shows no keys row: {report}"
    );
}

#[test]
fn doctor_scopes_room_health_and_presence_to_selected_backend() {
    let env = Env::new();
    let stub_dir = stub_mux_rooms(&env, StubRoomState::Live, StubRoomState::Absent);

    let report = doctor_with_mux(&env, &stub_dir, "--tmux");
    let mux = &report["mux"]["ready"];
    assert_eq!(mux["room"]["selected_state"]["state"], "absent");
    assert_eq!(mux["room"]["live_on"], serde_json::json!(["zellij"]));
    assert!(mux.get("session_health").is_none(), "{mux}");
    assert!(mux.get("daemon_tab").is_none(), "{mux}");
    assert_eq!(mux["presence"]["mode"], "not_applicable");
    assert!(
        mux["presence"]["reason"]
            .as_str()
            .is_some_and(|reason| reason.contains("live on zellij, not tmux")),
        "{mux}"
    );
    assert_eq!(mux["version"]["state"], "reported");
    assert!(mux.get("capabilities").is_some(), "{mux}");
    assert!(mux.get("binaries").is_some(), "{mux}");
    assert!(mux.get("log").is_some(), "{mux}");
}

#[test]
fn doctor_accepts_only_matching_or_unambiguous_legacy_presence_stamps() {
    let env = Env::new();
    let stub_dir = stub_mux_rooms(&env, StubRoomState::Live, StubRoomState::Absent);
    let session = workspace_session_name(&env);

    write_presence_stamp(&env, Some(MuxName::Zellij), Some(&session));
    let report = doctor_with_mux(&env, &stub_dir, "--zellij");
    assert_eq!(
        report["mux"]["ready"]["room"]["selected_state"]["state"],
        "live"
    );
    assert_eq!(report["mux"]["ready"]["presence"]["mode"], "event");

    write_presence_stamp(&env, Some(MuxName::Zellij), None);
    let report = doctor_with_mux(&env, &stub_dir, "--zellij");
    assert_eq!(report["mux"]["ready"]["presence"]["mode"], "event");

    for (mux, stamp_session) in [
        (Some(MuxName::Tmux), Some(session.as_str())),
        (Some(MuxName::Zellij), Some("rimz-wrong")),
    ] {
        write_presence_stamp(&env, mux, stamp_session);
        let report = doctor_with_mux(&env, &stub_dir, "--zellij");
        assert_ne!(
            report["mux"]["ready"]["presence"]["mode"], "event",
            "mismatched stamp must not enable event mode: {report}"
        );
    }

    write_presence_stamp(&env, None, None);
    let report = doctor_with_mux(&env, &stub_dir, "--zellij");
    assert_eq!(report["mux"]["ready"]["presence"]["mode"], "event");
}

#[test]
fn doctor_reports_cross_backend_room_conflicts_and_duplicate_groups() {
    let env = Env::new();
    let stub_dir = stub_mux_rooms(&env, StubRoomState::Live, StubRoomState::Live);
    let runtime = env.runtime_paths();
    let session = workspace_session_name(&env);
    for (name, mux, pane) in [
        ("zellij", MuxName::Zellij, "zellij:terminal_1"),
        ("tmux", MuxName::Tmux, "tmux:%2"),
    ] {
        let heartbeat = SidebarHeartbeat::new(
            env.workspace_id.clone(),
            SidebarInstanceId::new(),
            mux,
            &session,
            runtime.sock_dir.join(format!("event.{name}.sock")),
            Some(PaneId::parse(pane).expect("pane id")),
        );
        let path = runtime.heartbeat_dir.join(format!("sidebar.{name}.json"));
        rimz::disk::atomic::write_temp_then_rename(&path, &heartbeat).expect("write heartbeat");
        crate::common::room::date_heartbeat_as_live(&path);
    }

    let report = doctor_with_mux(&env, &stub_dir, "--tmux");
    let mux = &report["mux"]["ready"];
    assert_eq!(mux["room"]["conflict"], true);
    assert_eq!(
        mux["room"]["live_on"],
        serde_json::json!(["zellij", "tmux"])
    );
    let groups = mux["duplicate_sessions"]["ready"]["groups"]
        .as_array()
        .expect("duplicate groups");
    assert_eq!(groups.len(), 2, "{groups:?}");
    assert!(groups.iter().any(|group| group["mux"] == "zellij"));
    assert!(groups.iter().any(|group| group["mux"] == "tmux"));
}

#[test]
fn doctor_keeps_rival_probe_failures_unavailable() {
    let env = Env::new();
    let stub_dir = stub_mux_rooms(&env, StubRoomState::Unavailable, StubRoomState::Absent);

    let report = doctor_with_mux(&env, &stub_dir, "--tmux");
    let room = &report["mux"]["ready"]["room"];
    assert_eq!(room["selected_state"]["state"], "absent");
    assert_eq!(room["zellij"]["state"], "unavailable");
    assert!(
        room["zellij"]["error"]
            .as_str()
            .is_some_and(|error| error.contains("permission denied")),
        "{room}"
    );
}

#[test]
fn doctor_reports_exited_zellij_room_preflight_health() {
    let env = Env::new();
    let stub_dir = stub_mux_rooms(&env, StubRoomState::Exited, StubRoomState::Absent);

    let report = doctor_with_mux(&env, &stub_dir, "--zellij");
    let mux = &report["mux"]["ready"];
    assert_eq!(mux["room"]["selected_state"]["state"], "exited");
    assert_eq!(mux["session_health"]["ready"]["state"], "stuck");
    assert!(mux.get("daemon_tab").is_none(), "{mux}");
    assert_eq!(mux["presence"]["mode"], "not_applicable");
}

fn path_with_stub_first(stub_dir: &Path) -> String {
    let current = std::env::var_os("PATH").unwrap_or_default();
    format!("{}:{}", stub_dir.display(), current.to_string_lossy())
}

fn path_with_only(dirs: &[PathBuf]) -> OsString {
    std::env::join_paths(dirs).expect("join PATH")
}

#[test]
fn doctor_json_reports_uninstalled_claude_remote_control() {
    let env = Env::new();
    write_machine_config(&env, "[remote_control]\nclaude = true\n");
    let output = env
        .rimz()
        .args(["doctor", "--json"])
        .env("PATH", path_with_only(&[]))
        .output()
        .expect("spawn doctor");
    let report = doctor_json(&output);
    let remote = &report["remote_control"];
    assert_eq!(
        remote["agents"],
        serde_json::json!([
            {"kind": "claude", "detail": "enabled, not on PATH", "ready": false}
        ])
    );
    assert_eq!(remote["refusals"], serde_json::json!([]));
}

#[test]
fn doctor_json_reports_remote_control_refusals_and_skips() {
    let env = Env::new();
    write_machine_config(&env, "[remote_control]\nclaude = true\ncodex = true\n");
    let settings = write_claude_settings(&env, r#"{ "disableRemoteControl": true }"#);
    let stub_dir = stub_claude_version(&env, "2.1.173 (Claude Code)");
    let codex_home = env.home_root.join("codex-home");

    let output = env
        .rimz()
        .args(["doctor", "--json"])
        .env("PATH", path_with_stub_first(&stub_dir))
        .env("CODEX_HOME", &codex_home)
        .env("RIMZ_CLAUDE_SETTINGS", &settings)
        .output()
        .expect("spawn doctor");
    let report = doctor_json(&output);

    let remote = &report["remote_control"];
    assert_eq!(remote["state"], "on");
    let agents: Vec<(&str, &str)> = remote["agents"]
        .as_array()
        .expect("agents")
        .iter()
        .map(|agent| {
            (
                agent["kind"].as_str().expect("kind"),
                agent["detail"].as_str().expect("detail"),
            )
        })
        .collect();
    assert!(
        agents.contains(&("claude", "enabled, blocked")),
        "{agents:?}"
    );
    assert!(
        agents.contains(&("codex", "enabled, managed install missing")),
        "{agents:?}"
    );

    let refusals = remote["refusals"]
        .as_array()
        .expect("refusals")
        .iter()
        .map(|refusal| refusal.as_str().expect("refusal string"))
        .collect::<Vec<_>>()
        .join("\n");
    assert!(
        refusals.contains("`disableRemoteControl: true`"),
        "{refusals}"
    );
    assert!(
        refusals.contains("Remove `disableRemoteControl` or set it to false"),
        "{refusals}"
    );
    assert!(
        !refusals.contains("managed Codex install is missing"),
        "{refusals}"
    );

    let skipped = remote["skipped"]
        .as_array()
        .expect("skipped")
        .iter()
        .map(|skip| skip.as_str().expect("skipped string"))
        .collect::<Vec<_>>()
        .join("\n");
    assert!(
        skipped.contains("managed Codex install is missing"),
        "{skipped}"
    );
    assert!(
        skipped.contains("[remote_control] codex = false"),
        "{skipped}"
    );
}

#[test]
fn doctor_json_reports_protocol_version_mismatches() {
    let env = Env::new();

    let mut event = EventEnvelope::new(
        env.workspace_id.clone(),
        "test-session",
        "rimz",
        "cli",
        "event.emit",
        serde_json::json!({ "kind": "build.started" }),
    );
    event.schema_version = "rimz.event.v0".to_owned();
    env.store().append_event(&event).expect("append old event");

    let rt = env.runtime_paths();
    rt.ensure_dirs().expect("runtime dirs");

    let mut sidebar = SidebarHeartbeat::new(
        env.workspace_id.clone(),
        SidebarInstanceId::new(),
        MuxName::Tmux,
        "rimz-test",
        rt.sock_dir.join("event.old.sock"),
        None,
    );
    sidebar.protocol_version = "rimz.plugin.v0".to_owned();
    rimz::disk::atomic::write_temp_then_rename(
        &rt.heartbeat_dir.join("sidebar.old.json"),
        &sidebar,
    )
    .expect("write old sidebar heartbeat");

    let report = doctor_json(
        &env.rimz()
            .args(["doctor", "--json"])
            .output()
            .expect("spawn"),
    );
    let protocols = &report["protocols"];
    assert_eq!(protocols["event"], "rimz.event.v2");
    assert_eq!(protocols["sidebar"], "rimz.plugin.v6");

    let warnings = protocols["warnings"]
        .as_array()
        .expect("warnings")
        .iter()
        .map(|warning| warning.as_str().expect("warning string"))
        .collect::<Vec<_>>()
        .join("\n");
    assert!(
        warnings.contains("event log schema rimz.event.v0 seen 1 record (expected rimz.event.v2)"),
        "{warnings}"
    );
    assert!(
        warnings.contains(
            "sidebar heartbeat sidebar.old.json uses rimz.plugin.v0 (expected rimz.plugin.v6)"
        ),
        "{warnings}"
    );
}

#[test]
fn doctor_reports_mixed_build_writers() {
    let env = Env::new();
    let rt = env.runtime_paths();
    rt.ensure_dirs().expect("runtime dirs");

    for (name, build, pane) in [("a", "0f3a9c21d4be", "%31"), ("b", "8e7d6c5b4a39", "%32")] {
        let mut sidebar = SidebarHeartbeat::new(
            env.workspace_id.clone(),
            SidebarInstanceId::new(),
            MuxName::Tmux,
            "rimz-test",
            rt.sock_dir.join(format!("event.{name}.sock")),
            Some(PaneId::from_parts(MuxName::Tmux, pane)),
        );
        sidebar.build = Some(build.to_owned());
        let path = rt.heartbeat_dir.join(format!("sidebar.{name}.json"));
        rimz::disk::atomic::write_temp_then_rename(&path, &sidebar)
            .expect("write sidebar heartbeat");
        crate::common::room::date_heartbeat_as_live(&path);
    }

    let report = doctor_json(
        &env.rimz()
            .args(["doctor", "--json"])
            .output()
            .expect("spawn"),
    );
    let writers = report["protocols"]["build_drift"]["writers"]
        .as_array()
        .expect("build drift writers");
    assert!(writers.len() >= 2, "{writers:?}");
    for (build, pane) in [("0f3a9c21d4be", "tmux:%31"), ("8e7d6c5b4a39", "tmux:%32")] {
        let writer = writers
            .iter()
            .find(|writer| writer["build"] == build)
            .unwrap_or_else(|| panic!("writer for {build}: {writers:?}"));
        assert_eq!(writer["sidebar_count"], 1);
        assert_eq!(
            writer["pane_ids"].as_array().expect("pane ids"),
            &[Value::String(pane.to_owned())]
        );
    }

    let output = env.rimz().arg("doctor").output().expect("spawn doctor");
    assert!(
        output.status.success(),
        "doctor failed: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    let stdout = String::from_utf8(output.stdout).expect("utf8");
    assert!(
        stdout.contains("mixed rimz builds writing this workspace")
            && stdout.contains("rimz reload"),
        "human report names mixed builds and remedy:\n{stdout}"
    );
}

#[test]
fn doctor_reports_broken_repo_workflow_embedded_definition_against_its_own_file() {
    let env = Env::new();
    let broken_rel = ".rimz/workflows/ship/agents/broken.md";
    let broken_path = env.project_root.join(broken_rel);
    std::fs::create_dir_all(broken_path.parent().unwrap()).unwrap();
    std::fs::write(
        env.project_root.join(".rimz/workflows/ship/workflow.js"),
        "",
    )
    .unwrap();
    std::fs::write(
        &broken_path,
        "---\ndescription: Broken\nextends: nonexistent_parent\n---\nBroken.\n",
    )
    .unwrap();
    env.rimz().args(["trust", "grant"]).assert().success();

    let report = doctor_json(
        &env.rimz()
            .args(["doctor", "--json"])
            .output()
            .expect("spawn doctor --json"),
    );
    let trust = &report["trust"]["ready"];
    assert_eq!(trust["items"][0]["id"], "workflow:ship", "{report:#}");
    assert_eq!(trust["items"][0]["state"], "granted", "{report:#}");
    assert!(
        trust.get("definition_errors").is_none(),
        "workflow-only repo must not populate config definition_errors: {trust:#}"
    );
    let wf_errors = trust["workflow_definition_errors"]
        .as_array()
        .expect("workflow_definition_errors array");
    assert_eq!(wf_errors.len(), 1, "{trust:#}");
    assert_eq!(wf_errors[0]["path"], broken_rel, "{trust:#}");
    assert!(
        wf_errors[0]["message"]
            .as_str()
            .unwrap_or_default()
            .contains("nonexistent_parent"),
        "{trust:#}"
    );

    let output = env
        .rimz()
        .args(["--color", "never", "doctor"])
        .output()
        .expect("spawn doctor");
    assert!(
        output.status.success(),
        "doctor failed: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    let stdout = String::from_utf8(output.stdout).expect("utf8");
    assert!(
        !stdout.contains('\x1b'),
        "color never must emit no ANSI:\n{stdout}"
    );
    assert!(
        stdout.contains(&format!(
            "! {broken_rel}: follows unknown profile 'nonexistent_parent'"
        )),
        "TRUST section must print the workflow file warning:\n{stdout}"
    );
    assert!(
        stdout.contains(&format!("fix: repair {broken_rel};")),
        "closing tally must offer a fix naming the workflow file:\n{stdout}"
    );
    assert!(
        !stdout.contains(".rimz/config.toml"),
        "doctor must not blame .rimz/config.toml for a workflow-only repository:\n{stdout}"
    );
}

#[test]
fn doctor_renders_true_fixes_for_retired_toml_rows_and_repo_harness_bases() {
    let env = Env::new();
    let config = env.project_root.join(".rimz/config.toml");
    let claude_base = env.project_root.join(".rimz/agents/claude.md");
    let agy_base = env.project_root.join(".rimz/agents/agy.md");
    let broken_agent = env.project_root.join(".rimz/agents/broken.md");
    std::fs::create_dir_all(claude_base.parent().unwrap()).unwrap();
    std::fs::write(
        &config,
        "[profiles.old-p]\nagent = \"claude\"\n\n[agents.teams.old-t]\nlayout = \"claude\"\n",
    )
    .unwrap();
    std::fs::write(&claude_base, "---\ndescription: Repo claude\n---\nBase.\n").unwrap();
    std::fs::write(&agy_base, "---\ndescription: Repo agy\n---\nBase.\n").unwrap();
    std::fs::write(
        &broken_agent,
        "---\nharness: claude\n---\nMissing description.\n",
    )
    .unwrap();

    env.rimz().args(["trust", "grant"]).assert().success();

    let output = env
        .rimz()
        .args(["--color", "never", "doctor"])
        .output()
        .expect("spawn doctor");
    assert!(
        output.status.success(),
        "doctor failed: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    let stdout = String::from_utf8(output.stdout).expect("utf8");
    assert!(
        !stdout.contains("fix: repair the reported row in .rimz/config.toml"),
        "retired TOML rows must not prescribe repairing them in .rimz/config.toml:\n{stdout}"
    );
    assert!(
        !stdout.contains("fix: repair .rimz/agents/claude.md;"),
        "repo harness base must not prescribe repairing .rimz/agents/claude.md:\n{stdout}"
    );
    assert!(
        !stdout.contains("fix: repair .rimz/agents/agy.md;"),
        "repo harness base alias must not prescribe repairing .rimz/agents/agy.md:\n{stdout}"
    );
    assert!(
        !stdout.contains("fix: repair .rimz/agents/broken.md;"),
        "repo definition findings should use the unified fix line:\n{stdout}"
    );
    for subject in [
        ".rimz/config.toml",
        ".rimz/agents/claude.md",
        ".rimz/agents/agy.md",
        ".rimz/agents/broken.md",
    ] {
        assert!(
            stdout.contains(&format!(
                "fix: resolve {subject} as reported under TRUST; a launch selecting a definition it fails is refused until then"
            )),
            "missing unified fix line for {subject}:\n{stdout}"
        );
    }
}

#[test]
fn doctor_reports_ignored_repo_keys_unreadable_files_refused_tasks_and_broken_repo_task_file() {
    let env = Env::new();
    let config = env.project_root.join(".rimz/config.toml");
    let ship_dir = env.project_root.join(".rimz/workflows/ship");
    std::fs::create_dir_all(&ship_dir).unwrap();
    std::fs::write(
        &config,
        concat!(
            "[[hooks]]\n",
            "event = 'stop'\n",
            "command = 'true'\n\n",
            "[tiers]\n",
            "fast = 'haiku'\n\n",
            "[tasks.healthy]\n",
            "cron = '0 * * * *'\n",
            "timeout = '1m'\n",
            "args = ['true']\n",
            "expires = '2099-01-01T00:00:00Z'\n\n",
            "[tasks.one_shot]\n",
            "when = ['pr=open']\n",
            "timeout = '1m'\n",
            "args = ['true']\n\n",
            "[tasks.sync]\n",
            "cron = '0 * * * *'\n",
            "args = ['true']\n",
        ),
    )
    .unwrap();
    #[cfg(unix)]
    std::os::unix::fs::symlink("workflow.js", ship_dir.join("workflow.js")).unwrap();

    let other = env.home_root.join("broken-repo");
    std::fs::create_dir_all(other.join(".rimz")).unwrap();
    std::fs::write(
        other.join(".rimz/config.toml"),
        "[tasks.sync]\ncron = '0 * * * *'\ntimeout = '1m'\nargs = ['true']\n",
    )
    .unwrap();
    env.rimz()
        .current_dir(&other)
        .args(["trust", "grant"])
        .assert()
        .success();
    std::fs::write(other.join(".rimz/config.toml"), "not toml = [\n").unwrap();

    let report = doctor_json(&env.rimz().args(["doctor", "--json"]).output().unwrap());
    let unread_keys: Vec<&str> = report["trust"]["ready"]["unread_keys"]
        .as_array()
        .unwrap()
        .iter()
        .filter_map(|item| item["key"].as_str())
        .collect();
    assert!(
        unread_keys.contains(&"hooks")
            && unread_keys.contains(&"tiers")
            && unread_keys.contains(&"tasks.healthy.expires"),
        "expected removed, machine-only, and task-row ignored keys: {unread_keys:?}"
    );
    #[cfg(unix)]
    {
        let wf_errors = report["trust"]["ready"]["workflow_definition_errors"]
            .as_array()
            .unwrap();
        assert!(
            wf_errors.iter().any(|item| {
                item["path"] == ".rimz/workflows/ship"
                    && item["message"]
                        .as_str()
                        .is_some_and(|message| message.contains("ship"))
            }),
            "missing unreadable workflow error: {wf_errors:?}"
        );
    }

    let tasks = report["loop_tasks"]["tasks"].as_array().unwrap();
    assert!(
        !tasks.iter().any(|row| row["name"] == "healthy"),
        "healthy project tasks stay out of doctor loop_tasks.tasks: {tasks:?}"
    );
    let refused = tasks
        .iter()
        .find(|row| row["name"] == "one_shot")
        .unwrap_or_else(|| panic!("missing refused repo task row: {tasks:?}"));
    assert_eq!(refused["valid"], false, "{refused}");
    assert_eq!(refused["spec"], "<invalid>", "{refused}");
    assert!(
        refused["when"]
            .as_str()
            .is_some_and(|when| when.starts_with("invalid:") && when.contains("must repeat")),
        "{refused}"
    );
    let action_refused = tasks
        .iter()
        .find(|row| row["name"] == "sync")
        .unwrap_or_else(|| panic!("missing action-invalid refused repo task row: {tasks:?}"));
    assert_eq!(action_refused["valid"], false, "{action_refused}");
    assert_eq!(action_refused["spec"], "<invalid>", "{action_refused}");
    assert!(
        action_refused["when"]
            .as_str()
            .is_some_and(|when| when.starts_with("invalid:") && when.contains("timeout")),
        "{action_refused}"
    );
    let broken_root = other.canonicalize().unwrap_or_else(|_| other.clone());
    let whole_file = tasks
        .iter()
        .find(|row| {
            row["name"] == ".rimz/config.toml"
                && row["root"].as_str().is_some_and(|root| {
                    let path = std::path::Path::new(root);
                    path == other.as_path()
                        || path.canonicalize().ok().as_deref() == Some(broken_root.as_path())
                })
        })
        .unwrap_or_else(|| panic!("missing whole-file repo task error row: {tasks:?}"));
    assert_eq!(whole_file["valid"], false, "{whole_file}");
    assert_eq!(whole_file["spec"], "<invalid>", "{whole_file}");
    assert!(
        whole_file["when"]
            .as_str()
            .is_some_and(|when| when.starts_with("invalid:")),
        "{whole_file}"
    );

    let output = env
        .rimz()
        .args(["--color", "never", "doctor"])
        .output()
        .unwrap();
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    let stdout = String::from_utf8(output.stdout).unwrap();
    assert!(stdout.contains("one_shot"), "{stdout}");
    assert!(stdout.contains("must repeat"), "{stdout}");
    assert!(stdout.contains(".rimz/config.toml"), "{stdout}");
    assert!(
        stdout.contains("repair or remove `[tasks.one_shot]`"),
        "refused repo task fix must point at .rimz/config.toml:\n{stdout}"
    );
    assert!(
        stdout.contains("sync")
            && stdout.contains("timeout")
            && stdout.contains("repair or remove `[tasks.sync]`"),
        "action-invalid refused repo task must surface in human doctor:\n{stdout}"
    );
    assert!(
        !stdout.contains("repair the task's trigger or action in loop.toml"),
        "refused repo task fix must not blame loop.toml:\n{stdout}"
    );
}

#[test]
fn doctor_escapes_control_chars_in_refused_repo_task_name_and_diagnostic() {
    let env = Env::new();
    let config = env.project_root.join(".rimz/config.toml");
    std::fs::create_dir_all(config.parent().unwrap()).unwrap();
    std::fs::write(
        &config,
        "[tasks.\"x\\u001b[2J\\nFAKE\"]\ncron = '0 * * * *'\nargs = ['true']\ntimeout = '1m'\n",
    )
    .unwrap();
    env.rimz().args(["trust", "grant"]).assert().success();
    env.rimz().args(["loop", "tick"]).assert().success();

    let output = env
        .rimz()
        .args(["--color", "always", "doctor"])
        .output()
        .unwrap();
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    let stdout = String::from_utf8(output.stdout).unwrap();
    assert!(
        !stdout.contains("\u{1b}[2J"),
        "raw ESC sequence leaked into doctor output:\n{stdout:?}"
    );
    assert!(
        !stdout.lines().any(|line| line.starts_with("FAKE")),
        "forged newline line leaked into doctor output:\n{stdout}"
    );
    let escaped = r"x\u{1b}[2J\nFAKE";
    assert!(
        stdout.contains(&format!("repair or remove `[tasks.{escaped}]`")),
        "doctor fix missing escaped task name:\n{stdout}"
    );
    assert!(
        stdout.contains(&format!("refused `{escaped}`:")),
        "doctor diagnostics missing escaped task name:\n{stdout}"
    );
}

#[test]
fn doctor_reports_launch_middleware_chain_and_omits_it_when_core_is_unreadable() {
    let env = Env::new();
    let config = env.rimz_home().join("config.toml");
    let theme = env.rimz_home().join("theme.toml");
    std::fs::create_dir_all(config.parent().unwrap()).unwrap();

    let empty_json = doctor_json(&env.rimz().args(["doctor", "--json"]).output().unwrap());
    assert_eq!(
        empty_json["machine_config"]["launch_middleware"],
        json!([]),
        "{empty_json}"
    );
    let empty_human = env
        .rimz()
        .args(["--color", "never", "doctor"])
        .output()
        .unwrap();
    assert!(empty_human.status.success(), "{empty_human:?}");
    let empty_text = String::from_utf8(empty_human.stdout).unwrap();
    assert!(
        !empty_text.contains("launch middleware"),
        "unset chain should omit the human line:\n{empty_text}"
    );

    std::fs::write(&config, "[middleware]\nlaunch = [\"alpha\", \"beta\"]\n").unwrap();
    std::fs::write(&theme, "[theme\n").unwrap();
    let set_json = doctor_json(&env.rimz().args(["doctor", "--json"]).output().unwrap());
    assert_eq!(
        set_json["machine_config"]["launch_middleware"],
        json!(["alpha", "beta"]),
        "readable core should list chain in order even with broken theme.toml:\n{set_json}"
    );
    let set_human = env
        .rimz()
        .args(["--color", "never", "doctor"])
        .output()
        .unwrap();
    assert!(set_human.status.success(), "{set_human:?}");
    let set_text = String::from_utf8(set_human.stdout).unwrap();
    assert!(
        set_text.contains("MACHINE CONFIG")
            && set_text.contains("launch middleware")
            && set_text.contains("alpha, beta")
            && set_text.contains("settings in this file use built-in defaults"),
        "human report should list chain in order and keep theme fallback wording:\n{set_text}"
    );

    let _ = std::fs::remove_file(&theme);
    for (label, broken_core) in [
        ("toml syntax error", "[middleware\n"),
        (
            "malformed middleware entry",
            "[middleware]\nlaunch = [\"bad/name\"]\n",
        ),
    ] {
        std::fs::write(&config, broken_core).unwrap();
        let broken_json = doctor_json(&env.rimz().args(["doctor", "--json"]).output().unwrap());
        assert!(
            broken_json["machine_config"]
                .get("launch_middleware")
                .is_none(),
            "{label}: broken core must omit launch_middleware rather than reporting empty:\n{broken_json}"
        );
        assert!(
            broken_json["machine_config"]["broken_files"]
                .as_array()
                .is_some_and(|files| !files.is_empty()),
            "{label}: broken_files should report the core failure:\n{broken_json}"
        );
        let broken_human = env
            .rimz()
            .args(["--color", "never", "doctor"])
            .output()
            .unwrap();
        assert!(broken_human.status.success(), "{label}: {broken_human:?}");
        let broken_text = String::from_utf8(broken_human.stdout).unwrap();
        assert!(
            !broken_text.contains("launch middleware"),
            "{label}: broken core must not render launch middleware line:\n{broken_text}"
        );
        assert!(
            broken_text.contains("built-in defaults apply to the room, and launches refuse"),
            "{label}: broken core doctor row must say launches refuse:\n{broken_text}"
        );
    }
}

#[test]
fn doctor_json_reports_extra_unreadable_count_beside_granted_items() {
    let env = Env::new();
    let coder = env.project_root.join(".rimz/agents/coder.md");
    std::fs::create_dir_all(coder.parent().unwrap()).unwrap();
    std::fs::write(&coder, "---\ndescription: Coder\nharness: claude\n---\n").unwrap();
    env.rimz().args(["trust", "grant"]).assert().success();

    let clean = doctor_json(&env.rimz().args(["doctor", "--json"]).output().unwrap());
    assert!(
        clean["trust"]["ready"]
            .get("extra_unreadable_count")
            .is_none(),
        "clean repo must omit extra_unreadable_count:\n{clean}"
    );

    std::fs::write(env.project_root.join(".rimz/config.toml"), "[[broken\n").unwrap();
    std::fs::write(
        env.project_root.join(".rimz/workflows"),
        "not a directory\n",
    )
    .unwrap();

    let broken = doctor_json(&env.rimz().args(["doctor", "--json"]).output().unwrap());
    assert_eq!(
        broken["trust"]["ready"]["extra_unreadable_count"], 2,
        "broken config.toml and non-directory workflows beside granted items must appear in doctor JSON:\n{broken}"
    );
}

#[test]
fn doctor_checks_each_listed_launch_middleware_file_loads() {
    let env = Env::new();
    let config = env.rimz_home().join("config.toml");
    let mw_dir = env.rimz_home().join("middleware");
    std::fs::create_dir_all(&mw_dir).unwrap();
    std::fs::write(
        &config,
        "[middleware]\nlaunch = [\"ok\", \"missing\", \"syntax\", \"no_default\", \"escape\"]\n",
    )
    .unwrap();
    std::fs::write(
        mw_dir.join("ok.js"),
        "export default function (req, ctx, next) { return next(req); }\n",
    )
    .unwrap();
    std::fs::write(
        mw_dir.join("syntax.js"),
        "export default function (req, ctx, next) {\n  const = 1;\n}\n",
    )
    .unwrap();
    std::fs::write(mw_dir.join("no_default.js"), "export const x = 1;\n").unwrap();
    std::fs::write(
        mw_dir.join("escape.js"),
        "import x from '../outside.js';\nexport default (r, c, n) => n(r);\n",
    )
    .unwrap();

    let json = doctor_json(&env.rimz().args(["doctor", "--json"]).output().unwrap());
    let checks = json["machine_config"]["launch_middleware_checks"]
        .as_array()
        .unwrap_or_else(|| panic!("expected launch_middleware_checks array:\n{json}"));
    assert_eq!(checks.len(), 5, "{json}");

    assert_eq!(checks[0]["stem"], "ok");
    assert_eq!(checks[0]["ok"], true);
    assert!(checks[0].get("error").is_none(), "{checks:?}");

    assert_eq!(checks[1]["stem"], "missing");
    assert_eq!(checks[1]["ok"], false);
    assert!(
        checks[1]["file"]
            .as_str()
            .is_some_and(|file| file.ends_with("middleware/missing.js")),
        "{checks:?}"
    );
    assert!(
        checks[1]["error"]
            .as_str()
            .is_some_and(|err| !err.is_empty()),
        "{checks:?}"
    );

    assert_eq!(checks[2]["stem"], "syntax");
    assert_eq!(checks[2]["ok"], false);
    assert!(
        checks[2]["error"]
            .as_str()
            .is_some_and(|err| err.contains("line 2")),
        "syntax error must name its line: {checks:?}"
    );

    assert_eq!(checks[3]["stem"], "no_default");
    assert_eq!(checks[3]["ok"], false);
    assert!(
        checks[3]["error"]
            .as_str()
            .is_some_and(|err| err.to_ascii_lowercase().contains("default")),
        "missing default export error must explain why: {checks:?}"
    );

    assert_eq!(checks[4]["stem"], "escape");
    assert_eq!(checks[4]["ok"], false);
    assert!(
        checks[4]["error"]
            .as_str()
            .is_some_and(|err| err.contains("leaves the middleware directory")),
        "escaping import must report load error: {checks:?}"
    );

    let human = env
        .rimz()
        .args(["--color", "never", "doctor"])
        .output()
        .unwrap();
    assert!(human.status.success(), "{human:?}");
    let text = String::from_utf8(human.stdout).unwrap();
    assert!(
        text.contains("ok (") && text.contains("middleware/ok.js): loads"),
        "human report should show valid middleware loads:\n{text}"
    );
    for stem in ["missing", "syntax", "no_default", "escape"] {
        assert!(
            text.contains(&format!("middleware/{stem}.js): "))
                && text.contains("launches refuse until it loads"),
            "human report should warn on failing middleware `{stem}`:\n{text}"
        );
    }
    assert!(
        text.contains("fix: repair or create the middleware file"),
        "human report tally should offer middleware fix:\n{text}"
    );
}
