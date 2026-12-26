//! Integration coverage for `rimz config` and the conservative `rimz setup`.

use std::io::{Read, Write};
use std::os::unix::fs::PermissionsExt;
use std::time::{Duration, Instant};

use assert_cmd::assert::OutputAssertExt;
use portable_pty::{CommandBuilder, PtySize, native_pty_system};
use predicates::prelude::PredicateBooleanExt;
use predicates::str::contains;

use crate::common::{COMMAND_TIMEOUT, Env};

const PI_EXTENSION_SOURCE: &str = include_str!("../../src/agents/adapters/pi/extension.ts");
const OPENCODE_PLUGIN_SOURCE: &str = include_str!("../../src/agents/adapters/opencode/index.ts");
const OPENCODE_TUI_SOURCE: &str = include_str!("../../src/agents/adapters/opencode/tui.ts");
const STALE_MANAGED_SOURCE: &str = "// old _rimz_managed source\n";

#[test]
fn machine_config_load_hook_records_strict_and_lenient_builds() {
    let env = Env::new();
    let loads = env.home_root.join("machine-config-loads");
    let commands: [&[&str]; 2] = [
        &["config", "get"],
        &[
            "sidebar",
            "snapshot",
            "--workspace-id",
            env.workspace_id.as_str(),
            "--mux",
            "tmux",
            "--json",
        ],
    ];
    let actual = commands
        .into_iter()
        .map(|args| {
            std::fs::write(&loads, "").unwrap();
            env.rimz()
                .args(args)
                .env("RIMZ_TEST_MACHINE_CONFIG_LOAD_LOG", &loads)
                .assert()
                .success();
            std::fs::read_to_string(&loads).unwrap()
        })
        .collect::<Vec<_>>();
    assert_eq!(actual, ["strict\n", "lenient\n"]);
}

#[test]
fn global_keep_warm_config_round_trips_and_rejects_invalid_values() {
    let env = Env::new();
    env.rimz()
        .args(["config", "get", "harness.keep_warm"])
        .assert()
        .success()
        .stdout("off\n");
    env.rimz()
        .args(["config", "get", "harness.keep_warm_min_ttl"])
        .assert()
        .success()
        .stdout("30m\n");
    for value in ["2h", "off"] {
        env.rimz()
            .args(["config", "set", "harness.keep_warm", value])
            .assert()
            .success();
        env.rimz()
            .args(["config", "get", "harness.keep_warm"])
            .assert()
            .success()
            .stdout(format!("{value}\n"));
        let output = env
            .rimz()
            .args(["config", "get", "--json"])
            .output()
            .unwrap();
        assert!(output.status.success());
        let effective: serde_json::Value = serde_json::from_slice(&output.stdout).unwrap();
        assert_eq!(effective["harness"]["keep_warm"], value);
    }
    let saved = std::fs::read_to_string(machine_config_path(&env)).unwrap();
    for value in [
        "0s",
        "on",
        "15",
        "true",
        "{ max = '2h' }",
        "{ while = 'team.stage!=Done' }",
    ] {
        env.rimz()
            .args(["config", "set", "harness.keep_warm", value])
            .assert()
            .failure()
            .stderr(contains(
                "harness.keep_warm must be off or a duration such as 2h",
            ));
        assert_eq!(
            std::fs::read_to_string(machine_config_path(&env)).unwrap(),
            saved
        );
    }
}

#[test]
fn team_notes_retention_config_round_trips_and_names_invalid_values() {
    let env = Env::new();
    let key = "gc.team_notes_retention";
    for value in ["forever", "30d"] {
        env.rimz()
            .args(["config", "set", key, value])
            .assert()
            .success();
        env.rimz()
            .args(["config", "get", key])
            .assert()
            .success()
            .stdout(contains(value));
    }
    for value in ["0d", "never", "30"] {
        env.rimz()
            .args(["config", "set", key, value])
            .assert()
            .failure()
            .stderr(contains(key));
    }
}

#[test]
fn config_unset_returns_a_key_to_its_default_and_refuses_an_unknown_key() {
    let env = Env::new();
    env.rimz()
        .args(["config", "set", "theme.display.highlight_steps.band", "128"])
        .assert()
        .success();
    env.rimz()
        .args(["config", "unset", "theme.display.highlight_steps.band"])
        .assert()
        .success()
        .stdout("unset theme.display.highlight_steps.band  (was 128; default 5)\n");
    let theme = std::fs::read_to_string(theme_config_path(&env)).unwrap();
    assert!(theme.contains("\n## band = 5 "), "{theme}");
    env.rimz()
        .args(["config", "unset", "theme.display.highlight_steps.band"])
        .assert()
        .success()
        .stdout("unset theme.display.highlight_steps.band  (unchanged)\n");
    env.rimz()
        .args(["config", "unset", "theme.nope"])
        .assert()
        .failure()
        .stderr(contains("unknown config key `theme.nope`"));
    assert_eq!(
        std::fs::read_to_string(theme_config_path(&env)).unwrap(),
        theme
    );
}

fn machine_config_path(env: &Env) -> std::path::PathBuf {
    env.rimz_home().join("config.toml")
}

fn theme_config_path(env: &Env) -> std::path::PathBuf {
    env.rimz_home().join("theme.toml")
}

fn legacy_agents_config_path(env: &Env) -> std::path::PathBuf {
    env.rimz_home().join("agents.toml")
}

fn loop_config_path(env: &Env) -> std::path::PathBuf {
    env.rimz_home().join("loop.toml")
}

fn write_machine_file(path: &std::path::Path, text: &str) {
    std::fs::create_dir_all(path.parent().expect("config file parent")).expect("mkdir config");
    std::fs::write(path, text).expect("write config seed");
}

#[test]
fn config_worktree_hooks_round_trip() {
    let env = Env::new();
    for event in ["created", "removed"] {
        let key = format!("agents.worktree.hooks.{event}");
        env.rimz()
            .args(["config", "set", &key, "echo hook"])
            .assert()
            .success();
        env.rimz()
            .args(["config", "get", &key])
            .assert()
            .success()
            .stdout(contains("echo hook"));
    }
}

#[test]
#[cfg(target_os = "linux")]
fn config_set_scoped_probes_bwrap_before_writing() {
    let env = Env::new();
    let path = machine_config_path(&env);
    let seed = "[agents]\nisolation = \"host\"\n";
    write_machine_file(&path, seed);
    let empty_bin = env.home_root.join("empty-bin");
    std::fs::create_dir(&empty_bin).expect("mkdir empty PATH");
    for value in ["scoped", "\"scoped\"", "'scoped'", "\"sco\\u0070ed\""] {
        env.rimz()
            .args(["config", "set", "agents.isolation", value])
            .env("PATH", &empty_bin)
            .assert()
            .failure()
            .stderr(contains("bubblewrap"))
            .stderr(contains("host"));
        assert_eq!(std::fs::read_to_string(&path).unwrap(), seed);
    }
    let bwrap = empty_bin.join("bwrap");
    let marker = env.home_root.join("bwrap-probed");
    std::fs::write(
        &bwrap,
        "#!/bin/sh\n: > \"$RIMZ_TEST_BWRAP_PROBE\"\nexit 0\n",
    )
    .expect("write working bwrap shim");
    std::fs::set_permissions(&bwrap, std::fs::Permissions::from_mode(0o755))
        .expect("chmod bwrap shim");
    env.rimz()
        .args(["config", "set", "agents.isolation", "scoped"])
        .env("PATH", &empty_bin)
        .env("RIMZ_TEST_BWRAP_PROBE", &marker)
        .assert()
        .success();
    assert!(marker.exists(), "scoped must execute the preflight probe");
    let config: toml::Value = toml::from_str(&std::fs::read_to_string(&path).unwrap()).unwrap();
    assert_eq!(config["agents"]["isolation"].as_str(), Some("scoped"));
    assert!(
        !legacy_agents_config_path(&env).exists(),
        "isolation belongs in config.toml"
    );
}

#[test]
fn config_set_host_never_probes_bwrap() {
    let env = Env::new();
    let path = machine_config_path(&env);
    write_machine_file(&path, "[agents]\nisolation = \"scoped\"\n");
    let bin = env.home_root.join("sandbox-bin");
    std::fs::create_dir(&bin).expect("mkdir bwrap PATH");
    let bwrap = bin.join("bwrap");
    let marker = env.home_root.join("bwrap-probed");
    std::fs::write(
        &bwrap,
        "#!/bin/sh\n: > \"$RIMZ_TEST_BWRAP_PROBE\"\nexit 1\n",
    )
    .expect("write bwrap shim");
    std::fs::set_permissions(&bwrap, std::fs::Permissions::from_mode(0o755))
        .expect("chmod bwrap shim");
    for value in ["host", "\"host\"", "'host'"] {
        env.rimz()
            .args(["config", "set", "agents.isolation", value])
            .env("PATH", &bin)
            .env("RIMZ_TEST_BWRAP_PROBE", &marker)
            .assert()
            .success();
        let config: toml::Value = toml::from_str(&std::fs::read_to_string(&path).unwrap()).unwrap();
        assert_eq!(config["agents"]["isolation"].as_str(), Some("host"));
        assert!(!marker.exists(), "host must not execute bwrap");
    }
    for value in [
        "\" scoped\"",
        "\"scoped \"",
        "\"scoped\" trailing",
        "[\"scoped\"]",
    ] {
        let before = std::fs::read(&path).unwrap();
        env.rimz()
            .args(["config", "set", "agents.isolation", value])
            .env("PATH", &bin)
            .env("RIMZ_TEST_BWRAP_PROBE", &marker)
            .assert()
            .failure();
        assert_eq!(std::fs::read(&path).unwrap(), before);
        assert!(!marker.exists(), "invalid isolation must not execute bwrap");
    }
}

#[test]
fn config_set_agent_shell_refuses_an_unusable_path_before_writing() {
    let env = Env::new();
    let path = machine_config_path(&env);
    let seed = "[agents]\nisolation = \"host\"\n";
    write_machine_file(&path, seed);
    let missing = env.home_root.join("missing").join("bash");
    let bin = env.home_root.join("shell-bin");
    for name in ["bash", "nologin", "false", "tcsh"] {
        crate::common::write_path_shim(&bin, name, "exit 0");
    }
    for value in [
        missing.display().to_string(),
        format!("\"{}\"", missing.display()),
    ] {
        env.rimz()
            .args(["config", "set", "agents.shell", &value])
            .assert()
            .failure()
            .stderr(contains("[agents] shell"))
            .stderr(contains("does not exist"));
        assert_eq!(std::fs::read_to_string(&path).unwrap(), seed);
    }
    let refusals = [
        ("missing-shell", "is not on PATH"),
        ("./bash", "is a relative path"),
        ("nologin", "disables logins"),
        ("false", "disables logins"),
        ("tcsh", "is a csh-family shell"),
    ]
    .map(|(value, reason)| {
        let output = env
            .rimz()
            .args(["config", "set", "agents.shell", value])
            .env("PATH", &bin)
            .output()
            .unwrap();
        assert_eq!(std::fs::read_to_string(&path).unwrap(), seed);
        let error = String::from_utf8_lossy(&output.stderr);
        !output.status.success()
            && output.stdout.is_empty()
            && error.contains(reason)
            && error.contains("set it to the name or full path")
    });
    assert_eq!(refusals, [true; 5]);
    env.rimz()
        .args(["config", "set", "agents.shell", "/bin/sh"])
        .assert()
        .success();
    let config: toml::Value = toml::from_str(&std::fs::read_to_string(&path).unwrap()).unwrap();
    assert_eq!(config["agents"]["shell"].as_str(), Some("/bin/sh"));
}

#[test]
fn config_set_prints_value_receipts_for_defaults_unset_and_unchanged_keys() {
    let fresh = ["5000", "100000"].map(|value| {
        let env = Env::new();
        let output = env
            .rimz()
            .args(["config", "set", "tmux.history_limit", value])
            .output()
            .unwrap();
        assert!(output.status.success(), "{output:?}");
        String::from_utf8(output.stdout).unwrap()
    });
    assert_eq!(
        fresh,
        [
            "set tmux.history_limit = 5000  (was 100000, the default)\n",
            "set tmux.history_limit = 100000  (unchanged)\n",
        ]
    );
    let env = Env::new();
    write_machine_file(
        &machine_config_path(&env),
        "[notifications]\ntriggers = [\"waiting\", \"failed\"] # keep this comment\n",
    );
    let actual = [
        ("agents.startup-relaunches", "5"),
        ("harness.idle_compact", "off"),
        ("theme", "Catppuccin Mocha"),
        ("notifications.triggers", "[\"waiting\"]"),
        ("agents.startup-relaunches", "5"),
        ("loop.default-timeout", "15m"),
        ("theme.pets.enabled", "false"),
        ("agents.isolation", "host"),
    ]
    .map(|(key, value)| {
        let output = env
            .rimz()
            .args(["config", "set", key, value])
            .output()
            .unwrap();
        assert!(output.status.success(), "{output:?}");
        String::from_utf8(output.stdout).unwrap()
    });
    assert_eq!(
        actual,
        [
            "set agents.startup-relaunches = 5  (was 3, the default)\n",
            "set harness.idle_compact = \"off\"  (was \"100k\", the default)\n",
            "set theme.scheme = \"Catppuccin Mocha\"  (was \"TokyoNight Night\", the default)\n",
            "set notifications.triggers = [\"waiting\"]  (was [\"waiting\", \"failed\"])\n",
            "set agents.startup-relaunches = 5  (unchanged)\n",
            "set loop.default-timeout = \"15m\"  (was unset)\n",
            "set theme.pets.enabled = false  (unchanged)\n",
            "set agents.isolation = \"host\"  (unchanged)\n",
        ]
    );
}

#[test]
fn config_set_receipts_render_tables_inline_and_ignore_comments_for_equality() {
    let env = Env::new();
    write_machine_file(
        &theme_config_path(&env),
        "[theme.display.context_meter.red]\npercent = 90 # old percent\ntokens = 400_000\n",
    );
    let actual = [
        "{percent=90, tokens=400_000}",
        "{percent=95, tokens=500000}",
        "{ tokens = 500_000, percent = 95 }",
    ]
    .map(|value| {
        let output = env
            .rimz()
            .args(["config", "set", "theme.display.context_meter.red", value])
            .output()
            .unwrap();
        assert!(output.status.success(), "{output:?}");
        String::from_utf8(output.stdout).unwrap()
    });
    assert_eq!(
        actual,
        [
            concat!(
                "set theme.display.context_meter.red = { percent = 90, tokens = 400_000 }  ",
                "(unchanged)\n"
            ),
            concat!(
                "set theme.display.context_meter.red = { percent = 95, tokens = 500000 }  ",
                "(was { percent = 90, tokens = 400_000 })\n"
            ),
            concat!(
                "set theme.display.context_meter.red = { tokens = 500_000, percent = 95 }  ",
                "(unchanged)\n"
            ),
        ]
    );
}

#[test]
fn config_set_receipts_keep_multiline_values_on_one_line() {
    let env = Env::new();
    write_machine_file(
        &machine_config_path(&env),
        "[agents.worktree.hooks]\ncreated = '''echo one\necho two'''\n",
    );
    let receipt = concat!(
        "set agents.worktree.hooks.created = \"echo three\\necho four\"  ",
        "(was \"echo one\\necho two\")\n"
    );
    env.rimz()
        .args([
            "config",
            "set",
            "agents.worktree.hooks.created",
            "'''echo three\necho four'''",
        ])
        .assert()
        .success()
        .stdout(receipt);
}

#[test]
fn config_set_bare_agent_shell_keeps_the_name_and_reports_distinct_path_copies() {
    let env = Env::new();
    let first = env.home_root.join("first");
    let second = env.home_root.join("second");
    let alias = env.home_root.join("alias");
    let hit = crate::common::write_path_shim(&first, "bash", "exit 0");
    let other = crate::common::write_path_shim(&second, "bash", "exit 0");
    std::os::unix::fs::symlink(&first, &alias).unwrap();
    let path = std::env::join_paths([&first, &alias, &second]).unwrap();
    let outputs = ["bash".to_owned(), other.display().to_string()].map(|value| {
        let output = env
            .rimz()
            .args(["config", "set", "agents.shell", &value])
            .env("PATH", &path)
            .output()
            .unwrap();
        assert!(output.status.success(), "{output:?}");
        let stored: toml::Value =
            toml::from_str(&std::fs::read_to_string(machine_config_path(&env)).unwrap()).unwrap();
        assert_eq!(stored["agents"]["shell"].as_str(), Some(value.as_str()));
        String::from_utf8(output.stdout).unwrap()
    });
    assert_eq!(
        outputs,
        [
            format!(
                "set agents.shell = \"bash\"  (was unset)\n  resolves to {} here\n  also on PATH: {}; pass its full path to use that one instead\n",
                hit.display(),
                other.display()
            ),
            format!(
                "set agents.shell = \"{}\"  (was \"bash\")\n",
                other.display()
            ),
        ]
    );
}

#[test]
fn agents_validate_refuses_what_launch_refuses() {
    let env = Env::new();
    write_machine_file(
        &env.rimz_home().join("config.toml"),
        "[agents.commands]\nprobe = \"echo\"\n",
    );
    crate::common::write_definition(
        &env,
        "agents",
        "worker",
        "description: Worker\nmodel: opus\ntools: [Bash]",
        "",
    );
    crate::common::write_definition(
        &env,
        "teams",
        "probe",
        "leader: lead\nstages: [Plan]\nroles:\n  - profile: worker\n    role: lead\n    owns: [Plan]",
        "Pipeline.",
    );
    env.rimz()
        .args(["agents", "explain", "worker"])
        .assert()
        .failure()
        .stderr(contains("probe"));
    env.rimz()
        .args(["agents", "validate"])
        .assert()
        .failure()
        .stdout(contains("probe"));
}

/// A machine team whose layout cell resolves in no machine table refuses `agents explain` on
/// its own name with its file's error, with `--tier` or without, in the trusted project that
/// defines the cell too, ahead of the built-in `peer` and an executable on PATH of its name,
/// and the other profiles and kinds still explain.
#[test]
fn agents_explain_refuses_only_a_machine_team_whose_layout_cell_does_not_resolve() {
    let env = Env::new();
    crate::common::write_definition(
        &env,
        "agents",
        "lead",
        "description: Lead\nharness: claude\ntools: []",
        "",
    );
    let crew = crate::common::write_definition(
        &env,
        "teams",
        "crew",
        "leader: lead\nstages: [Build]\nlayout: \"lead,proj\"\nroles:\n  - {role: lead, profile: lead, owns: [Build]}",
        "Build.",
    );
    let broken: Vec<_> = ["peer", "sh"]
        .into_iter()
        .map(|name| {
            let path = crate::common::write_definition(
                &env,
                "teams",
                name,
                "leader: lead\nstages: [Build]\nlayout: \"lead,ghost\"\n\
                 roles:\n  - {role: lead, profile: lead, owns: [Build]}",
                "Build.",
            );
            (name, path)
        })
        .collect();
    crate::common::write_repo_definition(
        &env,
        "agents",
        "proj",
        "description: Proj\nharness: codex",
        "",
    );
    let agent_bin = crate::common::write_failing_agent_shim(&env, "claude", 0);
    let shell = crate::common::write_fake_login_shell(&env, "explain-sh", &[]);
    let path = format!(
        "{}:{}",
        agent_bin.display(),
        std::env::var("PATH").unwrap_or_default()
    );
    env.rimz()
        .args(["trust", "grant"])
        .env("SHELL", &shell)
        .env("PATH", &path)
        .assert()
        .success();
    let refusals = std::iter::once(("crew", crew, "proj"))
        .chain(broken.into_iter().map(|(name, path)| (name, path, "ghost")));
    for (name, file, cell) in refusals {
        for tier in [&[][..], &["--tier", "senior"]] {
            env.rimz()
                .args(["agents", "explain", name])
                .args(tier)
                .env("SHELL", &shell)
                .env("PATH", &path)
                .assert()
                .code(1)
                .stderr(format!(
                    "error: {}: team `{name}` layout token `{cell}` is not a declared role or \
                     valid roleless cell\n",
                    file.display()
                ));
        }
    }
    for name in ["lead", "claude"] {
        env.rimz()
            .args(["agents", "explain", name])
            .env("SHELL", &shell)
            .env("PATH", &path)
            .assert()
            .success();
    }
}

#[test]
fn agents_validate_loads_live_pack_definitions_and_warns_for_unknown_manifest_keys() {
    let env = Env::new();
    let source = tempfile::tempdir().unwrap();
    std::fs::write(
        source.path().join("rimz-packs.toml"),
        "future = true\n[[pack]]\nname = 'crew'\ndescription = 'Crew'\npath = '.'\n",
    )
    .unwrap();
    std::fs::create_dir(source.path().join("agents")).unwrap();
    std::fs::write(
        source.path().join("agents/pi.md"),
        "---\ndescription: Pi base\n---\nBase.",
    )
    .unwrap();
    let definition = source.path().join("agents/packed.md");
    std::fs::write(
        &definition,
        "---\ndescription: Pack worker\nharness: pi\n---\n",
    )
    .unwrap();
    rimz::packs::install(&env.rimz_home(), source.path()).unwrap();
    let output = env
        .rimz()
        .args(["agents", "validate", "--json"])
        .output()
        .unwrap();
    assert!(output.status.success(), "{output:?}");
    let json: serde_json::Value = serde_json::from_slice(&output.stdout).unwrap();
    for row in json["rows"].as_array().unwrap() {
        assert_eq!(row["origin"], "pack", "{row}");
        assert_eq!(row["pack"], "crew", "{row}");
        assert!(row.get("inherits").is_none(), "{row}");
    }
    assert!(
        json["rows"]
            .as_array()
            .unwrap()
            .iter()
            .any(|row| row["name"] == "packed"),
        "{json}"
    );
    let output = env.rimz().args(["agents", "validate"]).output().unwrap();
    assert!(output.status.success(), "{output:?}");
    let text = String::from_utf8(output.stdout).unwrap();
    assert!(text.contains("ORIGIN  SOURCE"), "{text}");
    assert!(text.contains("crew    "), "{text}");
    assert!(json["errors"].as_array().unwrap().is_empty(), "{json}");
    assert!(
        json["warnings"]
            .as_array()
            .unwrap()
            .iter()
            .any(|warning| warning["message"].as_str().unwrap().contains("future")),
        "{json}"
    );
    std::fs::write(
        &definition,
        "---\ndescription: Edited pack worker\nharness: pi\n---\n",
    )
    .unwrap();
    env.rimz()
        .args(["agents", "profiles"])
        .assert()
        .success()
        .stdout(contains("Edited pack worker").and(contains("packed — pi · xhigh [crew]")));
}

#[test]
fn agents_validate_reports_pack_load_problems_as_definition_errors() {
    let env = Env::new();
    std::fs::create_dir_all(env.rimz_home().join("packs")).unwrap();
    std::fs::write(
        env.rimz_home().join("packs/installed.json"),
        "{\"version\":2}",
    )
    .unwrap();
    env.rimz()
        .args(["agents", "validate"])
        .assert()
        .failure()
        .stdout(contains("packs/installed.json").and(contains("newer RimZ")))
        .stderr(contains("definition error"));
}

#[test]
fn agents_validate_and_explain_refuse_a_non_prompt_kind_base_until_deleted() {
    let env = Env::new();
    let base = env.rimz_home().join("agents/amp.md");
    crate::common::write_definition(
        &env,
        "agents",
        "worker",
        "description: Worker\nharness: amp",
        "",
    );
    write_machine_file(&base, "---\ndescription: Base\n---\nBase.");
    env.rimz()
        .args(["agents", "validate"])
        .assert()
        .code(1)
        .stdout(
            contains("agents/amp.md")
                .and(contains("agents/worker.md"))
                .and(contains("takes no system prompt"))
                .and(contains("delete"))
                .and(contains("system-prompt-file").not()),
        );
    for name in ["worker", "amp"] {
        env.rimz()
            .args(["agents", "explain", name])
            .assert()
            .code(1)
            .stderr(
                contains(base.display().to_string())
                    .and(contains("delete"))
                    .and(contains("system-prompt-file").not()),
            );
    }
    std::fs::remove_file(&base).unwrap();
    env.rimz().args(["agents", "validate"]).assert().success();
    let agent_bin = crate::common::write_failing_agent_shim(&env, "amp", 0);
    let shell = crate::common::write_fake_login_shell(&env, "prompt-test-sh", &[]);
    env.rimz()
        .args(["agents", "explain", "worker"])
        .env("SHELL", shell)
        .env(
            "PATH",
            format!(
                "{}:{}",
                agent_bin.display(),
                std::env::var("PATH").unwrap_or_default()
            ),
        )
        .assert()
        .success();
}

#[test]
fn agents_explain_refuses_a_project_profile_on_a_failed_kind_base() {
    let env = Env::new();
    let base = env.rimz_home().join("agents/claude.md");
    write_machine_file(&base, "---\ndescription: Base\ntools: [Read]\n---\n");
    crate::common::write_repo_definition(
        &env,
        "agents",
        "myprof",
        "description: My profile\nharness: claude",
        "",
    );
    let agent_bin = crate::common::write_failing_agent_shim(&env, "claude", 0);
    let shell = crate::common::write_fake_login_shell(&env, "harness-base-test-sh", &[]);
    let path = format!(
        "{}:{}",
        agent_bin.display(),
        std::env::var("PATH").unwrap_or_default()
    );
    env.rimz()
        .args(["trust", "grant"])
        .env("SHELL", &shell)
        .env("PATH", &path)
        .assert()
        .success();
    env.rimz()
        .args(["agents", "explain", "myprof"])
        .env("SHELL", &shell)
        .env("PATH", &path)
        .assert()
        .code(1)
        .stderr(
            contains(format!(
                "{}: harness base has no prompt body — write the system prompt every \
                 claude definition starts from below the frontmatter",
                base.display()
            ))
            .and(contains("add system-prompt-file").not()),
        );
    write_machine_file(
        &base,
        "---\ndescription: Base\ntools: [Read]\n---\nBase prompt.\n",
    );
    env.rimz()
        .args(["agents", "explain", "myprof"])
        .env("SHELL", &shell)
        .env("PATH", &path)
        .assert()
        .success()
        .stdout(contains("--system-prompt-file"));
}

#[test]
fn project_team_consensus_composes_the_kind_base() {
    let env = Env::new();
    let base = env.rimz_home().join("agents/claude.md");
    write_machine_file(
        &base,
        "---\ndescription: Base\ntools: [Read]\n---\nHarness base.\n",
    );
    write_machine_file(&env.rimz_home().join("traits/house.md"), "House rules.\n");
    crate::common::write_repo_definition(
        &env,
        "agents",
        "worker",
        "description: Worker\nharness: claude",
        "",
    );
    let crew = crate::common::write_repo_definition(
        &env,
        "teams",
        "crew",
        "leader: lead\nstages: [Plan, Reflect]\nconsensus: [reflect, house]\nroles:\n  - {role: lead, profile: worker, owns: [Plan, Reflect]}",
        "Pipeline.",
    );
    let agent_bin = crate::common::write_failing_agent_shim(&env, "claude", 0);
    let shell = crate::common::write_fake_login_shell(&env, "team-base-test-sh", &[]);
    let path = format!(
        "{}:{}",
        agent_bin.display(),
        std::env::var("PATH").unwrap_or_default()
    );
    env.rimz().args(["trust", "grant"]).assert().success();
    // The Board writes fragment follows the built-in consensus, and the seat, a staged team's
    // that no seat edit reaches, is served the blackboard tools it names and loads them up front.
    let composed = format!(
        "Harness base.\n\n{}\n\n## Board writes\n\nFlip with `blackboard_flip` and \
         record with `blackboard_record`.\n\n{}\n\nHouse rules.\n\nPipeline.",
        rimz::harness::team_prompt::BUILT_IN_CONSENSUS
            .trim()
            .replace("rimz(message)", "mcp(message)"),
        rimz::harness::team_prompt::SHIPPED_REFLECT.trim()
    );
    for target in ["crew", "crew.lead"] {
        env.rimz()
            .args(["agents", "explain", target])
            .env("SHELL", &shell)
            .env("PATH", &path)
            .assert()
            .success()
            .stdout(
                contains("--system-prompt-file")
                    .and(contains(composed.as_str()))
                    .and(contains("built-in team consensus"))
                    .and(contains(crew.display().to_string()))
                    .and(contains("built-in consensus piece reflect"))
                    .and(contains(r#""--always","rimz-blackboard""#)),
            );
    }
}

#[test]
fn project_team_consensus_refuses_reflect_without_its_stage() {
    let env = Env::new();
    crate::common::write_repo_definition(
        &env,
        "agents",
        "worker",
        "description: Worker\nharness: claude",
        "",
    );
    let crew = crate::common::write_repo_definition(
        &env,
        "teams",
        "crew",
        "leader: lead\nstages: [Plan]\nconsensus: [reflect]\nroles:\n  - {role: lead, profile: worker, owns: [Plan]}",
        "Pipeline.",
    );
    env.rimz().args(["trust", "grant"]).assert().success();
    env.rimz()
        .args(["agents", "explain", "crew"])
        .assert()
        .code(1)
        .stderr(contains(format!(
            "{}: team 'crew' lists the shipped `reflect` consensus piece but declares no \
             `Reflect` stage; add a `Reflect` stage, or drop `reflect` from `consensus`",
            crew.display()
        )));
}

#[test]
fn project_team_consensus_reports_a_failed_kind_base() {
    let env = Env::new();
    let base = env.rimz_home().join("agents/claude.md");
    write_machine_file(&base, "---\ndescription: Base\ntools: [Read]\n---\n");
    crate::common::write_repo_definition(
        &env,
        "agents",
        "worker",
        "description: Worker\nharness: claude",
        "",
    );
    crate::common::write_repo_definition(
        &env,
        "teams",
        "crew",
        "leader: lead\nstages: [Plan]\nroles:\n  - {role: lead, profile: worker, owns: [Plan]}",
        "Pipeline.",
    );
    env.rimz().args(["trust", "grant"]).assert().success();
    env.rimz()
        .args(["agents", "explain", "crew"])
        .assert()
        .code(1)
        .stderr(
            contains(format!(
                "{}: harness base has no prompt body — write the system prompt every \
                 claude definition starts from below the frontmatter",
                base.display()
            ))
            .and(contains("add system-prompt-file").not()),
        );
}

#[test]
fn agents_validate_refuses_a_non_prompt_craft_without_create_advice() {
    let env = Env::new();
    crate::common::write_definition(
        &env,
        "agents",
        "worker",
        "description: Worker\nharness: amp",
        "Craft.",
    );
    env.rimz()
        .args(["agents", "validate"])
        .assert()
        .code(1)
        .stdout(
            contains("agents/worker.md")
                .and(contains("craft body cannot be delivered"))
                .and(contains("remove the body"))
                .and(contains("create").not())
                .and(contains("system-prompt-file").not()),
        );
}

#[test]
fn agents_explain_names_definition_prompt_on_kind_override() {
    let env = Env::new();
    crate::common::write_definition(
        &env,
        "agents",
        "reviewer",
        "description: Reviewer\nharness: claude\ntools: [Read]",
        "Craft.",
    );
    env.rimz()
        .args([
            "agents",
            "explain",
            "reviewer",
            "--harness",
            "amp",
            "--model",
            "smart",
        ])
        .assert()
        .code(1)
        .stderr(
            contains(
                "reviewer: model 'smart' (amp) cannot run this definition: runs on amp, which \
                 takes no system prompt, so its craft body cannot be delivered; remove the body \
                 or run this definition on a kind that takes a system prompt",
            )
            .and(contains("agents/claude.md").not())
            .and(contains("does not support profile field `effort`").not())
            .and(contains("system-prompt-file").not()),
        );
}

#[test]
fn agents_validate_accepts_opencode_models_in_both_namespaces() {
    let env = Env::new();
    for namespace in ["agents", "subagents"] {
        crate::common::write_definition(
            &env,
            namespace,
            &format!("{namespace}-worker"),
            "description: Worker\nharness: opencode\nmodel: gpt-5\nfast: true\nauto-compact: 200k",
            "",
        );
    }
    let output = env
        .rimz()
        .args(["agents", "validate", "--json"])
        .output()
        .unwrap();
    assert!(output.status.success(), "{output:?}");
    let report: serde_json::Value = serde_json::from_slice(&output.stdout).unwrap();
    assert_eq!(report["errors"], serde_json::json!([]), "{report}");
}

#[test]
fn agents_validate_warns_only_for_explicit_sandbox_without_a_switch() {
    let env = Env::new();
    write_machine_file(
        &env.rimz_home().join("config.toml"),
        "[agents]\nisolation = 'sandbox'\n",
    );
    for (name, kind, isolation) in [
        ("no-switch", "amp", "isolation: sandbox\n"),
        ("native-switch", "claude", "isolation: sandbox\n"),
        ("codex-switch", "codex", "isolation: sandbox\n"),
        ("machine-default", "amp", ""),
    ] {
        let tools = if kind == "amp" { "" } else { "tools: []" };
        crate::common::write_definition(
            &env,
            "agents",
            name,
            &format!("harness: {kind}\ndescription: Worker\n{isolation}{tools}"),
            "",
        );
    }
    let output = env
        .rimz()
        .args(["agents", "validate", "--json"])
        .output()
        .unwrap();
    assert!(output.status.success(), "{output:?}");
    let report: serde_json::Value = serde_json::from_slice(&output.stdout).unwrap();
    let warnings = report["warnings"].as_array().unwrap();
    assert_eq!(warnings.len(), 1, "{report}");
    assert!(
        warnings[0]["path"]
            .as_str()
            .unwrap()
            .ends_with("no-switch.md")
    );
    let warning = warnings[0]["message"].as_str().unwrap();
    for text in ["amp", "no sandbox flag", "host"] {
        assert!(warning.contains(text), "{warning}");
    }
}

#[test]
fn keep_warm_while_refusals_follow_definition_loading_boundaries() {
    for repo in [false, true] {
        for (clause, expected) in [
            ("ci=passed", "only `team.stage`"),
            ("pr=open", "only `team.stage`"),
            ("pr.queue=queued", "only `team.stage`"),
            ("window.5h.left>10", "only `team.stage`"),
            ("team.stage=Missing", "Missing"),
            ("team.stage!=", "keep-warm"),
        ] {
            let env = Env::new();
            crate::common::write_definition(
                &env,
                "agents",
                "worker",
                "description: Worker\nmodel: opus\ntools: [Bash]",
                "",
            );
            let frontmatter = format!(
                "leader: lead\nstages: [Plan]\nkeep-warm: {{ while: '{clause}' }}\nroles:\n  - profile: worker\n    role: lead\n    owns: [Plan]"
            );
            if !repo {
                crate::common::write_definition(&env, "teams", "mill", &frontmatter, "Pipeline.");
                env.rimz()
                    .args(["agents", "validate"])
                    .assert()
                    .failure()
                    .stdout(contains(expected));
            } else {
                crate::common::write_repo_definition(
                    &env,
                    "agents",
                    "worker",
                    "description: Worker\nharness: claude\ntools: [Bash]",
                    "",
                );
                crate::common::write_repo_definition(
                    &env,
                    "teams",
                    "mill",
                    &frontmatter,
                    "Pipeline.",
                );
                env.rimz().args(["trust", "grant"]).assert().success();
                let effective = rimz::config::effective::load_with_roots(
                    &rimz::config::MachineConfig::default(),
                    &env.project_root,
                    &env.rimz_home(),
                )
                .expect("invalid repo Markdown team fails per definition, not the whole load");
                let error = effective
                    .definition_failure_for("mill")
                    .expect("invalid while must refuse repo team 'mill'");
                assert!(error.contains(expected), "{error}");
            }
            env.rimz()
                .args(["agents", "explain", "mill"])
                .assert()
                .failure()
                .stderr(contains(expected));
        }
    }
}

#[test]
fn agents_home_definitions_feed_both_profile_catalogues_without_kind_rows() {
    let env = Env::new();
    write_machine_file(
        &machine_config_path(&env),
        "[agents.commands]\nlocal = 'true'\n",
    );
    crate::common::write_kind_base(&env, "claude");
    crate::common::write_kind_base(&env, "codex");
    write_machine_file(
        &env.agents_home().join("agents/explorer.md"),
        "---\nharness: claude\ntools: []\ndescription: Maps the main workspace\n---\n",
    );
    write_machine_file(
        &env.agents_home().join("subagents/explorer-child.md"),
        "---\nharness: codex\ntools: []\ndescription: Maps a delegated workspace\n---\n",
    );

    for (doorway, expected_name, expected_harness, expected_description) in [
        ("agents", "explorer", "claude", "Maps the main workspace"),
        (
            "subagents",
            "explorer-child",
            "codex",
            "Maps a delegated workspace",
        ),
    ] {
        let output = env
            .rimz()
            .args([doorway, "profiles", "--json"])
            .output()
            .expect("run profile catalogue");
        assert!(
            output.status.success(),
            "{doorway} profiles failed:\n{}",
            String::from_utf8_lossy(&output.stderr)
        );
        let entries: Vec<serde_json::Value> =
            serde_json::from_slice(&output.stdout).expect("profile catalogue json");
        assert!(
            entries.iter().all(|entry| entry["source"] != "kind"),
            "{doorway} profiles must omit built-in kind rows: {entries:?}"
        );
        assert!(
            entries.iter().all(|entry| entry.get("agent").is_none()),
            "{doorway} profiles must not emit retired `agent` key: {entries:?}"
        );
        assert!(
            entries.iter().any(|entry| {
                entry["name"] == expected_name
                    && entry["source"] == "profile"
                    && entry["origin"] == "mine"
                    && entry.get("pack").is_none()
                    && entry.get("inherits").is_none()
                    && entry["harness"] == expected_harness
                    && entry["description"] == expected_description
            }),
            "{doorway} profiles must include its Markdown definition: {entries:?}"
        );
        assert!(
            entries.iter().all(|entry| entry.get("path").is_none()),
            "{doorway} profiles must omit paths unless requested: {entries:?}"
        );
        if doorway == "agents" {
            let command = entries
                .iter()
                .find(|entry| entry["name"] == "local")
                .unwrap();
            assert_eq!(
                command,
                &serde_json::json!({"name": "local", "source": "command", "origin": "mine"})
            );
        } else {
            assert!(
                entries
                    .iter()
                    .all(|entry| entry["name"] != "local" && entry["source"] != "command"),
                "{doorway} profiles must omit [agents.commands]: {entries:?}"
            );
        }
    }
}

pub(super) fn run_setup_pty(
    env: &Env,
    input: &str,
    path: Option<&std::path::Path>,
    adapter_paths: &[(&str, &std::path::Path)],
) -> String {
    run_setup_pty_args(env, &[], input, path, adapter_paths)
}

fn run_setup_pty_args(
    env: &Env,
    args: &[&str],
    input: &str,
    path: Option<&std::path::Path>,
    adapter_paths: &[(&str, &std::path::Path)],
) -> String {
    let pty = native_pty_system();
    let pair = pty
        .openpty(PtySize {
            rows: 40,
            cols: 120,
            pixel_width: 0,
            pixel_height: 0,
        })
        .expect("openpty");

    let mut cmd = CommandBuilder::new(env.rimz_bin());
    env.pin_pty_command(&mut cmd);
    cmd.arg("setup");
    cmd.args(args);
    cmd.cwd(env.project_root.as_os_str());
    cmd.env("RIMZ_PETS_OFFLINE", "1");
    cmd.env("TERM", "dumb");
    cmd.env_remove("COLORTERM");
    // A set `CI` turns colour on whatever `TERM` says, and these tests match plain text.
    cmd.env_remove("CI");
    let empty_path = env.home_root.join("empty-bin");
    std::fs::create_dir_all(&empty_path).expect("mkdir empty PATH");
    cmd.env("PATH", path.unwrap_or(&empty_path));
    for (name, value) in adapter_paths {
        cmd.env(name, value);
    }

    let mut child = pair.slave.spawn_command(cmd).expect("spawn rimz setup");
    drop(pair.slave);
    let mut reader = pair.master.try_clone_reader().expect("clone pty reader");
    let reader_thread = std::thread::spawn(move || {
        let mut output = Vec::new();
        let _ = reader.read_to_end(&mut output);
        output
    });
    let mut writer = pair.master.take_writer().expect("pty writer");
    writer
        .write_all(input.as_bytes())
        .expect("write setup input");
    writer.flush().expect("flush setup input");
    drop(writer);

    let deadline = Instant::now() + COMMAND_TIMEOUT;
    let mut status = None;
    while Instant::now() < deadline {
        if let Some(done) = child.try_wait().expect("poll rimz setup") {
            status = Some(done);
            break;
        }
        std::thread::sleep(Duration::from_millis(25));
    }
    if status.is_none() {
        let _ = child.kill();
        let _ = child.wait();
    }
    drop(pair.master);
    let output =
        String::from_utf8_lossy(&reader_thread.join().expect("join pty reader")).into_owned();
    let status = status.unwrap_or_else(|| panic!("rimz setup did not exit; output:\n{output}"));
    assert!(
        status.success(),
        "rimz setup failed with {status:?}; output:\n{output}"
    );
    output
}

struct SetupAgentFiles {
    bin_dir: std::path::PathBuf,
    antigravity_hooks: std::path::PathBuf,
    antigravity_settings: std::path::PathBuf,
    pi_extension: std::path::PathBuf,
    opencode_plugin: std::path::PathBuf,
}

fn seed_setup_agents(env: &Env) -> SetupAgentFiles {
    let bin_dir = env.home_root.join("agent-bin");
    std::fs::create_dir_all(&bin_dir).expect("mkdir agent PATH");
    for name in ["agy", "pi", "opencode"] {
        let path = bin_dir.join(name);
        std::fs::write(&path, "#!/bin/sh\nexit 0\n").expect("write agent stub");
        std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o755))
            .expect("chmod agent stub");
    }

    let files = SetupAgentFiles {
        bin_dir,
        antigravity_hooks: env.home_root.join("agent-config/antigravity/hooks.json"),
        antigravity_settings: env.home_root.join("agent-config/antigravity/settings.json"),
        pi_extension: env.home_root.join("agent-config/pi/rimz.ts"),
        opencode_plugin: env.home_root.join("agent-config/opencode/rimz"),
    };
    for path in [
        files.pi_extension.clone(),
        files.opencode_plugin.join("index.ts"),
        files.opencode_plugin.join("tui.ts"),
    ] {
        write_machine_file(&path, STALE_MANAGED_SOURCE);
    }
    files
}

fn run_setup_agents_pty(env: &Env, input: &str, files: &SetupAgentFiles) -> String {
    let adapter_paths = [
        ("RIMZ_ANTIGRAVITY_HOOKS", files.antigravity_hooks.as_path()),
        (
            "RIMZ_ANTIGRAVITY_SETTINGS",
            files.antigravity_settings.as_path(),
        ),
        ("RIMZ_PI_EXTENSION", files.pi_extension.as_path()),
        ("RIMZ_OPENCODE_PLUGIN", files.opencode_plugin.as_path()),
    ];
    run_setup_pty(env, input, Some(&files.bin_dir), &adapter_paths)
}

#[test]
fn config_init_prints_and_writes_the_template() {
    let env = Env::new();

    let expected_path = format!("{}\n", machine_config_path(&env).display());
    env.rimz()
        .args(["config", "path"])
        .assert()
        .success()
        .stdout(expected_path);

    env.rimz()
        .args(["config", "init", "--print"])
        .assert()
        .success()
        .stdout(contains("# === config.toml ==="))
        .stdout(contains("# === theme.toml ==="))
        .stdout(contains("# === agents.toml ===").not())
        .stdout(contains("# === loop.toml ==="))
        .stdout(contains("[agents.worktree]"))
        .stdout(contains("# [tasks]"))
        .stdout(contains("[theme.display]"));

    env.rimz()
        .args(["config", "init"])
        .assert()
        .success()
        .stdout(contains("wrote"));

    let path = machine_config_path(&env);
    let text = std::fs::read_to_string(&path).expect("read generated config");
    assert!(text.contains("[notifications]"));
    assert!(text.contains("# enabled = true"));
    let theme_text = std::fs::read_to_string(theme_config_path(&env)).expect("read theme config");
    assert!(theme_text.contains("[theme]"));
    assert!(theme_text.contains("## [colors.primary]"));
    assert!(!legacy_agents_config_path(&env).exists());
    assert!(text.contains("[agents.worktree]"));
    let loop_text = std::fs::read_to_string(loop_config_path(&env)).expect("read loop config");
    assert!(loop_text.contains("# [tasks]"));

    env.rimz()
        .args(["config", "init"])
        .assert()
        .failure()
        .stderr(contains("already exists"));

    env.rimz()
        .args(["config", "init", "--force"])
        .assert()
        .success();
}

#[test]
fn config_init_refuses_a_lone_existing_loop_file() {
    let env = Env::new();
    let path = loop_config_path(&env);
    let original = b"# keep this loop file\n[tasks]\n";
    write_machine_file(&path, std::str::from_utf8(original).expect("utf-8 fixture"));

    env.rimz()
        .args(["config", "init"])
        .assert()
        .failure()
        .stderr(contains(format!("{} already exists", path.display())));

    assert_eq!(std::fs::read(path).expect("read loop file"), original);
}

#[test]
fn profile_listings_warn_and_succeed_with_a_broken_theme() {
    let env = Env::new();
    let path = theme_config_path(&env);
    write_machine_file(&path, "[tokens");

    for command in ["agents", "subagents"] {
        env.rimz()
            .args([command, "profiles"])
            .assert()
            .success()
            .stderr(contains(path.display().to_string()))
            .stderr(contains("using built-in defaults for this file"));
    }
}

#[test]
fn config_get_refuses_a_broken_theme_without_defaulting() {
    let env = Env::new();
    let path = theme_config_path(&env);
    write_machine_file(&path, "[tokens");

    env.rimz()
        .args(["config", "get", "sidebar.focus_key"])
        .assert()
        .code(1)
        .stderr(contains(format!(
            "error: loading per-machine config: cannot load {} — the file has a TOML error\n",
            path.display()
        )))
        .stderr(contains("using built-in defaults").not());
}

#[test]
fn config_get_json_distinguishes_unset_and_unknown_keys() {
    let env = Env::new();

    env.rimz()
        .args(["config", "get", "--json"])
        .assert()
        .success()
        .stdout(contains("\"notifications\""));
    env.rimz()
        .args(["config", "get", "notifications", "--json"])
        .assert()
        .success()
        .stdout(contains("\"enabled\""));
    env.rimz()
        .args(["config", "get", "timezone"])
        .assert()
        .failure()
        .stderr(contains("config key `timezone` is unset"));
    env.rimz()
        .args(["config", "get", "not_a_config_key"])
        .assert()
        .failure()
        .stderr(contains("unknown config key `not_a_config_key`"));
}

#[test]
fn invalid_config_edit_preserves_existing_file_bytes() {
    let env = Env::new();
    let path = theme_config_path(&env);
    let original = b"# keep this comment\n[theme.display]\nmax_cols = 72\n";
    write_machine_file(&path, std::str::from_utf8(original).expect("utf-8 fixture"));

    env.rimz()
        .args(["config", "set", "theme.display.max_cols", "0"])
        .assert()
        .failure()
        .stderr(contains("invalid value 0 for `theme.display.max_cols`"));

    assert_eq!(std::fs::read(path).expect("read theme file"), original);
}

#[test]
fn config_get_set_round_trip_preserves_template_comments() {
    let env = Env::new();
    env.rimz().args(["config", "init"]).assert().success();

    env.rimz()
        .args(["config", "get", "notifications.triggers"])
        .assert()
        .success()
        .stdout("[\"waiting\", \"failed\"]\n");

    env.rimz()
        .args(["config", "set", "theme.display.max_cols", "80"])
        .assert()
        .success()
        .stdout(contains("set theme.display.max_cols"));

    env.rimz()
        .args(["config", "get", "theme.display.max_cols"])
        .assert()
        .success()
        .stdout("80\n");

    env.rimz()
        .args(["config", "set", "loop.default-timeout", "3h"])
        .assert()
        .success()
        .stdout(contains("set loop.default-timeout"));
    env.rimz()
        .args(["config", "get", "loop.default-timeout"])
        .assert()
        .success()
        .stdout("3h\n");
    let loop_text =
        std::fs::read_to_string(loop_config_path(&env)).expect("read updated loop config");
    assert!(
        loop_text.contains("default-timeout = \"3h\""),
        "{loop_text}"
    );

    env.rimz()
        .args(["config", "set", "theme.display.width_percent", "25"])
        .assert()
        .success()
        .stdout(contains("set theme.display.width_percent"));

    env.rimz()
        .args(["config", "get", "theme.display.width_percent"])
        .assert()
        .success()
        .stdout("25\n");

    let text = std::fs::read_to_string(theme_config_path(&env)).expect("read theme config");
    assert!(
        !text.contains("## width_percent = 30"),
        "set should replace the commented default:\n{text}"
    );
    assert!(
        text.contains(
            "width_percent = 25                 # fixed share; unset uses 30% above 240 cols, 25% at/below"
        ),
        "set should write the override with its template note:\n{text}"
    );
    assert!(
        !text.contains("## max_cols = 72"),
        "set should replace the commented default:\n{text}"
    );
    assert!(
        text.contains(
            "max_cols = 80                      # live column cap for sidebar pane width"
        ),
        "set should write the override with its template note:\n{text}"
    );

    for (key, value, expected) in [
        ("theme.mode", "truecolor", "truecolor\n"),
        ("theme.mode", "256", "256\n"),
        ("theme.scheme", "TokyoNight Night", "TokyoNight Night\n"),
        ("theme.good", "'#a3be8c'", "#a3be8c\n"),
        ("theme.caution", "214", "214\n"),
        ("theme.providers.claude.color", "'#D97757'", "#d97757\n"),
        ("theme.colors.normal.green", "'#00ff00'", "#00ff00\n"),
    ] {
        env.rimz()
            .args(["config", "set", key, value])
            .assert()
            .success()
            .stdout(contains(format!("set {key}")));
        env.rimz()
            .args(["config", "get", key])
            .assert()
            .success()
            .stdout(expected);
    }

    let theme_text = std::fs::read_to_string(theme_config_path(&env)).expect("read theme config");
    assert!(
        theme_text.contains("[colors.normal]") && theme_text.contains("green = '#00ff00'"),
        "theme.colors writes to root [colors] for Alacritty paste compatibility:\n{theme_text}"
    );

    env.rimz()
        .args(["config", "set", "theme", "Catppuccin Mocha"])
        .assert()
        .success()
        .stdout(contains("set theme"));
    env.rimz()
        .args(["config", "get", "theme.scheme"])
        .assert()
        .success()
        .stdout("Catppuccin Mocha\n");

    env.rimz()
        .args(["config", "set", "theme", "0x96f"])
        .assert()
        .success()
        .stdout(contains("set theme"));
    env.rimz()
        .args(["config", "get", "theme.scheme"])
        .assert()
        .success()
        .stdout("0x96f\n");
}

#[test]
fn remote_control_codex_config_set_applies_start_and_stop_immediately() {
    let env = Env::new();
    write_machine_file(
        &machine_config_path(&env),
        "[remote_control]\ncodex = false\n",
    );
    let codex = env
        .home_root
        .join(".codex/packages/standalone/current/codex");
    let log = env.home_root.join("codex-remote-control.log");
    std::fs::create_dir_all(codex.parent().expect("standalone parent"))
        .expect("mkdir standalone install");
    std::fs::write(
        &codex,
        format!("#!/bin/sh\nprintf '%s\\n' \"$*\" >> '{}'\n", log.display()),
    )
    .expect("write Codex standalone stub");
    std::fs::set_permissions(&codex, std::fs::Permissions::from_mode(0o755))
        .expect("chmod Codex standalone stub");

    env.rimz()
        .args(["config", "set", "remote_control.codex", "true"])
        .assert()
        .success()
        .stdout("set remote_control.codex = true  (was false)\n");
    env.rimz()
        .args(["config", "set", "remote_control.codex", "false"])
        .assert()
        .success()
        .stdout("set remote_control.codex = false  (was true)\n");

    assert_eq!(
        std::fs::read_to_string(log).expect("read Codex control log"),
        "remote-control start\nremote-control stop\n"
    );
}

/// A `claude` on PATH that answers the version probe and nothing else. Remote
/// control never runs here; readiness only needs the executable and its version.
fn write_claude_version_stub(env: &Env) -> std::path::PathBuf {
    let dir = env.home_root.join("claude-bin");
    std::fs::create_dir_all(&dir).expect("mkdir claude bin");
    let stub = dir.join("claude");
    std::fs::write(
        &stub,
        "#!/bin/sh\ncase \"$1\" in --version) echo '2.1.215 (Claude Code)';; *) exit 0;; esac\n",
    )
    .expect("write claude stub");
    std::fs::set_permissions(&stub, std::fs::Permissions::from_mode(0o755))
        .expect("chmod claude stub");
    dir
}

fn claude_global_config(env: &Env) -> std::path::PathBuf {
    env.home_root.join(".claude.json")
}

#[test]
fn remote_control_claude_config_set_records_the_first_run_dialog_answer() {
    let env = Env::new();
    let bin = write_claude_version_stub(&env);
    let global = claude_global_config(&env);
    // A machine that has run Claude but never its remote-control host: the
    // config exists and the dialog flag does not.
    std::fs::write(&global, "{\n  \"numStartups\": 7\n}\n").expect("write global config");

    env.rimz()
        .args(["config", "set", "remote_control.claude", "true"])
        .env("PATH", crate::common::path_with_front(&bin))
        .assert()
        .success()
        .stdout(contains("set remote_control.claude"));

    let recorded = std::fs::read_to_string(&global).expect("read global config");
    assert!(
        recorded.contains("\"remoteDialogSeen\": true"),
        "enabling the toggle records the dialog answer so the host serves unattended: {recorded}"
    );
    assert!(
        recorded.contains("\"numStartups\": 7"),
        "every key Claude owns survives the edit: {recorded}"
    );
}

#[test]
fn remote_control_claude_config_set_keeps_an_explicit_refusal() {
    let env = Env::new();
    let bin = write_claude_version_stub(&env);
    let global = claude_global_config(&env);
    let original = "{\n  \"remoteDialogSeen\": false\n}\n";
    std::fs::write(&global, original).expect("write global config");

    env.rimz()
        .args(["config", "set", "remote_control.claude", "true"])
        .env("PATH", crate::common::path_with_front(&bin))
        .assert()
        .failure()
        .stderr(contains("remoteDialogSeen"));

    assert_eq!(
        std::fs::read_to_string(&global).expect("read global config"),
        original,
        "an operator's explicit refusal is reported, never overwritten",
    );
}

#[test]
fn remote_control_claude_config_set_leaves_config_unchanged_when_blocked() {
    let env = Env::new();
    let config_path = machine_config_path(&env);
    let seed = "[remote_control]\nclaude = false\n";
    write_machine_file(&config_path, seed);
    let bin = write_claude_version_stub(&env);
    let global = claude_global_config(&env);
    std::fs::write(&global, "{\n  \"remoteDialogSeen\": false\n}\n").expect("write global config");

    let output = env
        .rimz()
        .args(["config", "set", "remote_control.claude", "true"])
        .env("PATH", crate::common::path_with_front(&bin))
        .output()
        .expect("run blocked config set");

    assert!(
        !output.status.success(),
        "blocked Claude host must fail config set: stdout={:?} stderr={:?}",
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr),
    );
    assert!(
        output.stdout.is_empty(),
        "blocked config set must print no receipt: {:?}",
        String::from_utf8_lossy(&output.stdout),
    );
    let stderr = String::from_utf8_lossy(&output.stderr);
    let path = global.display();
    let refusal = format!(
        "error: Claude remote-control is enabled (`[remote_control] claude = true`) but \
         `remoteDialogSeen` is not true in {path}.\n    - Set `remoteDialogSeen` to true in {path}\n"
    );
    assert!(
        stderr.ends_with(&refusal),
        "expected the full refusal in stderr: {stderr}",
    );
    assert!(
        !stderr.contains("rimz config set"),
        "blocked toggle must not suggest turning it off: {stderr}",
    );
    assert_eq!(
        std::fs::read_to_string(&config_path).expect("read config.toml"),
        seed,
        "blocked toggle must leave config.toml unchanged",
    );
}

#[test]
fn remote_control_claude_toggle_skips_unresolvable_room_and_handles_next() {
    let env = Env::new();
    let bin = write_claude_version_stub(&env);
    let trace_path = env.home_root.join("toggle.trace");

    let skipped_orig = env.home_root.join("aaa-orig");
    let skipped_moved = env.home_root.join("aaa-moved");
    let skipped_paths =
        rimz::StatePaths::for_project_root_under(&skipped_orig, &env.rimz_home()).expect("paths");
    skipped_paths.ensure_dirs().expect("dirs");
    let skipped_record: rimz::workspace::record::WorkspaceRecord =
        serde_json::from_value(serde_json::json!({
            "layout": 2,
            "workspace_id": skipped_paths.workspace_id,
            "session_name": "aaa-skipped",
            "project_root": skipped_moved,
            "updated_at": "2026-01-01T00:00:00Z",
        }))
        .expect("skipped record");
    rimz::workspace::record::write(&skipped_paths, &skipped_record).expect("write skipped record");

    let bad_root = env.home_root.join("bbb-bad-account");
    std::fs::create_dir_all(&bad_root).expect("mkdir bad room");
    let bad_root = bad_root.canonicalize().expect("canonicalize bad room");
    let bad_paths =
        rimz::StatePaths::for_project_root_under(&bad_root, &env.rimz_home()).expect("bad paths");
    bad_paths.ensure_dirs().expect("bad dirs");
    let bad_record: rimz::workspace::record::WorkspaceRecord =
        serde_json::from_value(serde_json::json!({
            "layout": 2,
            "workspace_id": bad_paths.workspace_id,
            "session_name": "bbb-bad-account",
            "project_root": bad_root,
            "pins": { "claude": "missing" },
            "updated_at": "2026-01-01T00:00:00Z",
        }))
        .expect("bad account record");
    rimz::workspace::record::write(&bad_paths, &bad_record).expect("write bad account record");

    let healthy_root = env.home_root.join("zzz-healthy");
    std::fs::create_dir_all(&healthy_root).expect("mkdir healthy room");
    let healthy_root = healthy_root
        .canonicalize()
        .expect("canonicalize healthy room");
    let healthy_paths = rimz::StatePaths::for_project_root_under(&healthy_root, &env.rimz_home())
        .expect("healthy paths");
    healthy_paths.ensure_dirs().expect("healthy dirs");
    let healthy_record: rimz::workspace::record::WorkspaceRecord =
        serde_json::from_value(serde_json::json!({
            "layout": 2,
            "workspace_id": healthy_paths.workspace_id,
            "session_name": "zzz-healthy",
            "project_root": healthy_root,
            "updated_at": "2026-01-01T00:00:00Z",
        }))
        .expect("healthy record");
    rimz::workspace::record::write(&healthy_paths, &healthy_record).expect("write healthy record");

    let global = claude_global_config(&env);
    std::fs::write(
        &global,
        serde_json::to_vec(&serde_json::json!({
            "projects": {
                bad_root.to_string_lossy().as_ref(): { "hasTrustDialogAccepted": true },
                healthy_root.to_string_lossy().as_ref(): { "hasTrustDialogAccepted": true },
            }
        }))
        .expect("serialize claude global"),
    )
    .expect("write claude global");

    let output = env
        .rimz()
        .args(["config", "set", "remote_control.claude", "true"])
        .env("PATH", crate::common::path_with_front(&bin))
        .env("RIMZ_ZELLIJ_BIN", crate::common::zellij_trace_shim())
        .env("RIMZ_TEST_ZELLIJ_LOG", &trace_path)
        .env(
            "RIMZ_TEST_ZELLIJ_LIST_SESSIONS",
            "aaa-skipped [Created 1m ago]\nbbb-bad-account [Created 1m ago]\nzzz-healthy [Created 1m ago]\n",
        )
        .env("RIMZ_TEST_ZELLIJ_LIST_PANES", "[]")
        .env(
            "RIMZ_TEST_ZELLIJ_LIST_CLIENTS",
            "CLIENT_ID ZELLIJ_PANE_ID RUNNING_COMMAND\n1 terminal_1 sh\n",
        )
        .output()
        .expect("run claude toggle");
    assert!(
        output.status.success(),
        "toggle failed: stdout={:?} stderr={:?}",
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr),
    );

    let trace = std::fs::read_to_string(&trace_path).expect("read zellij trace");
    assert!(
        !trace
            .lines()
            .any(|line| line.contains("--session\taaa-skipped")),
        "skipped room must not be touched by the toggle:\n{trace}",
    );
    assert!(
        !trace
            .lines()
            .any(|line| line.contains("--session\tbbb-bad-account") && line.contains("new-tab")),
        "room with unresolvable Claude account must not open rimzd:\n{trace}",
    );
    assert!(
        trace
            .lines()
            .any(|line| line.contains("--session\tzzz-healthy")
                && line.contains("action\tnew-tab")
                && line.contains("--name\trimzd")),
        "healthy room after skipped rooms must still open rimzd:\n{trace}",
    );
}

#[test]
fn config_set_compaction_defaults_accept_off_and_native_windows() {
    let env = Env::new();
    env.rimz()
        .args(["config", "get", "harness.auto_compact"])
        .assert()
        .failure()
        .stderr(contains("is unset"));
    for (key, values) in [
        ("harness.smart_compact", vec!["off"]),
        ("harness.auto_compact", vec!["off", "272k", "372k"]),
    ] {
        for raw in values {
            let set = env
                .rimz()
                .args(["config", "set", key, raw])
                .output()
                .unwrap();
            assert!(set.status.success(), "{key} = {raw}: {set:?}");
            env.rimz()
                .args(["config", "get", key])
                .assert()
                .success()
                .stdout(contains(raw));
        }
    }
}

#[test]
fn config_set_rejects_unknown_keys_and_bad_values() {
    let env = Env::new();

    env.rimz()
        .args(["config", "set", "sidebar.nope", "80"])
        .assert()
        .failure()
        .stderr(contains("unknown config key `sidebar.nope`"));

    env.rimz()
        .args(["config", "set", "theme.display.max_cols", "0"])
        .assert()
        .failure()
        .stderr(contains("invalid value 0 for `theme.display.max_cols`"));

    env.rimz()
        .args(["config", "set", "theme.scheme", "does-not-exist"])
        .assert()
        .failure()
        .stderr(contains("unknown sidebar theme scheme `does-not-exist`"));

    env.rimz()
        .args(["config", "set", "theme", "auto"])
        .assert()
        .failure()
        .stderr(contains("unknown sidebar theme scheme `auto`"));

    env.rimz()
        .args(["config", "set", "harness.smart_compact", "abc"])
        .assert()
        .failure()
        .stderr(contains("harness.smart_compact must be off, a token count"));

    env.rimz()
        .args(["config", "set", "harness.auto_compact", "abc"])
        .assert()
        .failure()
        .stderr(contains(
            "harness.auto_compact must be off or a token count from 100k through 1M",
        ));

    env.rimz()
        .args(["config", "set", "loop.default-timeout", "forever"])
        .assert()
        .failure()
        .stderr(contains(
            "invalid value \"forever\" for `loop.default-timeout`",
        ));

    env.rimz()
        .args(["config", "set", "loop.default-timeout", "0s"])
        .assert()
        .failure()
        .stderr(contains(
            "invalid value \"0s\" for `loop.default-timeout`: must be greater than zero",
        ));

    let config_path = machine_config_path(&env).display().to_string();
    env.rimz()
        .args(["config", "set", "remote_control.claude", "flase"])
        .assert()
        .failure()
        .stderr(contains(
            "invalid value \"flase\" for `remote_control.claude`",
        ))
        .stderr(contains("must be a boolean (true or false)"))
        .stderr(contains("TOML parse error").not())
        .stderr(contains(config_path).not());

    let bad_scheme = env.home_root.join("bad-theme.toml");
    std::fs::write(&bad_scheme, "[colors.primary]\nbackground = 'nothex'\n")
        .expect("write bad scheme");
    env.rimz()
        .args([
            "config",
            "set",
            "theme.scheme",
            bad_scheme.to_str().expect("utf-8 path"),
        ])
        .assert()
        .failure()
        .stderr(contains("colors.primary.background"));

    let config_path = machine_config_path(&env);
    write_machine_file(&config_path, "[remote_control]\ncodex = \"nope\"\n");
    env.rimz()
        .args(["config", "set", "remote_control.claude", "true"])
        .assert()
        .failure()
        .stderr(contains(
            "cannot set `remote_control.claude`: the existing config is invalid",
        ))
        .stderr(contains(config_path.display().to_string()))
        .stderr(contains("invalid value true").not());
}

#[test]
fn config_set_reports_a_duplicate_key_with_its_fix() {
    let env = Env::new();
    let path = machine_config_path(&env);
    write_machine_file(
        &path,
        "[resume]\nauto_continue = false\nauto_continue = true\n",
    );

    let output = env
        .rimz()
        .args(["config", "set", "remote_control.claude", "true"])
        .output()
        .expect("run config set");

    assert!(!output.status.success(), "duplicate key blocks editing");
    assert_eq!(
        String::from_utf8(output.stderr).expect("utf8 stderr"),
        format!(
            "error: cannot edit {} — the file has a TOML error\n  3 | auto_continue = true\n    | `auto_continue` is defined more than once in the same table\n  fix: remove the extra `auto_continue` at {}:3, then re-run\n",
            path.display(),
            path.display(),
        )
    );
}

#[test]
fn setup_without_tty_reports_and_writes_nothing() {
    let env = Env::new();
    let files = seed_setup_agents(&env);

    let output = env
        .rimz()
        .arg("setup")
        .env("PATH", &files.bin_dir)
        .env("RIMZ_ANTIGRAVITY_HOOKS", &files.antigravity_hooks)
        .env("RIMZ_ANTIGRAVITY_SETTINGS", &files.antigravity_settings)
        .env("RIMZ_PI_EXTENSION", &files.pi_extension)
        .env("RIMZ_OPENCODE_PLUGIN", &files.opencode_plugin)
        .output()
        .expect("run setup");
    assert!(output.status.success(), "setup exits zero");
    let stdout = String::from_utf8_lossy(&output.stdout);
    let stderr = String::from_utf8_lossy(&output.stderr);

    assert!(stdout.contains("rimz setup · this machine"), "{stdout}");
    assert!(
        stdout.contains("antigravity, opencode, pi found · "),
        "{stdout}"
    );
    assert!(stdout.contains("more supported: rimz doctor"), "{stdout}");
    assert!(
        stdout.contains("Setup changed nothing: there is no terminal to ask from."),
        "{stdout}"
    );
    assert!(stdout.contains("  rimz setup --config-only   write the default config (installs no hooks, grants no trust)"), "{stdout}");
    assert!(
        stdout.contains("  rimz hooks install         install hooks for the 1 agent without them"),
        "{stdout}"
    );
    assert!(!stdout.contains("refresh"), "{stdout}");
    assert!(!stdout.contains("Use truecolor?"));
    assert!(!stderr.contains("Use truecolor?"));
    assert!(!stdout.contains("Use Nerd Font icons?"));
    assert!(!stderr.contains("Use Nerd Font icons?"));
    assert!(!stdout.contains("Want a pet?"));
    assert!(!stderr.contains("Want a pet?"));
    assert!(!stdout.contains("Room keys?"));
    assert!(!stderr.contains("Room keys?"));

    assert!(!machine_config_path(&env).exists());
    assert!(!env.rimz_home().join("teams/consensus.md").exists());
    assert!(!files.antigravity_hooks.exists());
    assert!(!files.antigravity_settings.exists());
    for path in [
        files.pi_extension.clone(),
        files.opencode_plugin.join("index.ts"),
        files.opencode_plugin.join("tui.ts"),
    ] {
        assert_eq!(
            std::fs::read(path).unwrap(),
            STALE_MANAGED_SOURCE.as_bytes()
        );
    }
}

#[test]
fn setup_without_tty_omits_hook_hint_when_no_agents_need_hooks() {
    let env = Env::new();
    let empty_path = env.home_root.join("empty-bin");
    std::fs::create_dir_all(&empty_path).unwrap();
    let output = env
        .rimz()
        .arg("setup")
        .env("PATH", empty_path)
        .output()
        .unwrap();
    assert!(output.status.success());
    let stdout = String::from_utf8_lossy(&output.stdout);
    assert!(stdout.contains("Setup changed nothing"), "{stdout}");
    assert!(stdout.contains("rimz setup --config-only"), "{stdout}");
    assert!(!stdout.contains("rimz hooks install"), "{stdout}");
    assert!(!stdout.contains("refresh"), "{stdout}");
    assert!(!machine_config_path(&env).exists());
}

#[test]
fn setup_help_exposes_config_only_not_yes() {
    let env = Env::new();
    let output = env.rimz().args(["setup", "--help"]).output().unwrap();
    assert!(output.status.success());
    let stdout = String::from_utf8_lossy(&output.stdout);
    assert!(stdout.contains("--config-only"), "{stdout}");
    assert!(!stdout.contains("--yes"), "{stdout}");
}

#[test]
fn setup_config_only_writes_default_config_without_hook_or_trust_side_effects() {
    let env = Env::new();
    let files = seed_setup_agents(&env);
    let pi_extension = env.home_root.join("setup-yes/pi/rimz.ts");
    let opencode_plugin = env.home_root.join("setup-yes/opencode/rimz");
    write_machine_file(&pi_extension, STALE_MANAGED_SOURCE);
    write_machine_file(&opencode_plugin.join("index.ts"), STALE_MANAGED_SOURCE);
    write_machine_file(&opencode_plugin.join("tui.ts"), STALE_MANAGED_SOURCE);
    write_machine_file(
        &env.project_root.join(".rimz/config.toml"),
        "[harness]\nauto_continue = true\n\n[tasks.noop]\ncron = '0 * * * *'\ntimeout = '1m'\nargs = ['true']\n",
    );

    let output = env
        .rimz()
        .args(["setup", "--config-only"])
        .env("PATH", &files.bin_dir)
        .env("RIMZ_ANTIGRAVITY_HOOKS", &files.antigravity_hooks)
        .env("RIMZ_ANTIGRAVITY_SETTINGS", &files.antigravity_settings)
        .env("RIMZ_PI_EXTENSION", &pi_extension)
        .env("RIMZ_OPENCODE_PLUGIN", &opencode_plugin)
        .output()
        .expect("run setup --config-only");
    assert!(
        output.status.success(),
        "setup --config-only exits zero: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    let stdout = String::from_utf8_lossy(&output.stdout);
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(stdout.contains("Wrote"));
    assert!(
        stdout.contains("Installed no hooks and granted no trust."),
        "{stdout}"
    );
    assert!(!stdout.contains("Use truecolor?"));
    assert!(!stderr.contains("Use truecolor?"));
    assert!(!stdout.contains("Use Nerd Font icons?"));
    assert!(!stderr.contains("Use Nerd Font icons?"));
    assert!(!stdout.contains("Want a pet?"));
    assert!(!stderr.contains("Want a pet?"));
    assert!(!stdout.contains("Room keys?"));
    assert!(!stderr.contains("Room keys?"));

    let text = std::fs::read_to_string(machine_config_path(&env)).expect("read setup config");
    assert!(text.contains("[resume]"));
    assert!(text.contains("# on_rebirth = true"));
    assert!(
        !text
            .lines()
            .any(|line| line.trim() == "auto_continue = true"),
        "--yes should not opt into auto-continue:\n{text}"
    );
    assert!(
        !text
            .lines()
            .any(|line| line.trim().starts_with("idle_compact =")),
        "--yes should not opt into idle compaction:\n{text}"
    );
    assert!(theme_config_path(&env).exists());
    assert!(!legacy_agents_config_path(&env).exists());
    assert!(loop_config_path(&env).exists());
    for path in [
        pi_extension.clone(),
        opencode_plugin.join("index.ts"),
        opencode_plugin.join("tui.ts"),
    ] {
        assert_eq!(
            std::fs::read(path).expect("read stale managed source"),
            STALE_MANAGED_SOURCE.as_bytes(),
            "setup --yes preserves managed sources byte-for-byte",
        );
    }
    assert!(!files.antigravity_hooks.exists());
    assert!(!files.antigravity_settings.exists());
    let trust = env
        .rimz()
        .args(["trust", "status", "--json"])
        .output()
        .unwrap();
    assert!(trust.status.success());
    let trust: serde_json::Value = serde_json::from_slice(&trust.stdout).unwrap();
    assert_eq!(trust["items"][0]["id"], "task:noop", "{trust}");
    assert_eq!(trust["items"][0]["state"], "new", "{trust}");
    let theme_text = std::fs::read_to_string(theme_config_path(&env)).expect("read theme config");
    assert!(
        !theme_text
            .lines()
            .any(|line| line.trim() == "enabled = true"),
        "--yes should not opt into pets:\n{theme_text}"
    );

    let consensus = env.rimz_home().join("teams/consensus.md");
    let copy = std::fs::read_to_string(&consensus).expect("setup publishes the consensus copy");
    assert!(copy.starts_with("<!-- Generated by rimz "), "{copy}");
    assert!(copy.contains("# Team consensus"), "{copy}");
    assert!(stdout.contains(&format!("Wrote {}", consensus.display())));
    let rerun = env
        .rimz()
        .args(["setup", "--yes"])
        .env("PATH", &files.bin_dir)
        .env("RIMZ_ANTIGRAVITY_HOOKS", &files.antigravity_hooks)
        .env("RIMZ_ANTIGRAVITY_SETTINGS", &files.antigravity_settings)
        .env("RIMZ_PI_EXTENSION", &pi_extension)
        .env("RIMZ_OPENCODE_PLUGIN", &opencode_plugin)
        .output()
        .expect("rerun setup --yes");
    assert!(rerun.status.success(), "setup --yes reruns");
    assert!(
        String::from_utf8_lossy(&rerun.stdout).contains("Installed no hooks and granted no trust.")
    );
    assert!(!files.antigravity_hooks.exists());
    assert!(!files.antigravity_settings.exists());
    for path in [
        pi_extension.clone(),
        opencode_plugin.join("index.ts"),
        opencode_plugin.join("tui.ts"),
    ] {
        assert_eq!(
            std::fs::read(path).unwrap(),
            STALE_MANAGED_SOURCE.as_bytes()
        );
    }
    assert!(
        !String::from_utf8_lossy(&rerun.stdout).contains(&consensus.display().to_string()),
        "an unchanged consensus copy is not rewritten"
    );
    let validate = env
        .rimz()
        .args(["agents", "validate"])
        .output()
        .expect("run agents validate");
    assert!(
        !String::from_utf8_lossy(&validate.stdout).contains("consensus.md")
            && !String::from_utf8_lossy(&validate.stderr).contains("consensus.md"),
        "the consensus copy is not a team definition"
    );
}

#[test]
fn setup_retires_idle_compaction_keys_and_reruns_on() {
    let env = Env::new();
    write_machine_file(
        &machine_config_path(&env),
        "[harness]\nidle_compact = \"auto\"\nidle_compact_after = \"59m\"\n",
    );
    let output = env.rimz().args(["setup", "--yes"]).output().unwrap();
    assert!(output.status.success());
    let stdout = String::from_utf8_lossy(&output.stdout);
    assert!(
        stdout.contains("✓ removed harness.idle_compact_after (no longer read)"),
        "{stdout}"
    );
    assert!(
        stdout.contains("✓ removed harness.idle_compact = \"auto\" (no longer read)"),
        "{stdout}"
    );
    let output = env.rimz().args(["setup", "--yes"]).output().unwrap();
    assert!(output.status.success());
    let output = env
        .rimz()
        .args(["config", "get", "harness.idle_compact"])
        .output()
        .unwrap();
    assert!(output.status.success());
    assert_eq!(String::from_utf8_lossy(&output.stdout).trim(), "100k");
}

fn machine_file_bytes(env: &Env) -> Vec<Option<Vec<u8>>> {
    [
        machine_config_path(env),
        theme_config_path(env),
        loop_config_path(env),
    ]
    .iter()
    .map(|path| std::fs::read(path).ok())
    .collect()
}

fn config_get(env: &Env, key: &str) -> String {
    let output = env.rimz().args(["config", "get", key]).output().unwrap();
    assert!(output.status.success(), "config get {key}");
    String::from_utf8_lossy(&output.stdout).trim().to_owned()
}

#[test]
fn setup_pty_fresh_walk_writes_at_the_review_and_a_rerun_keeps_every_answer() {
    let env = Env::new();

    let output = run_setup_pty(&env, "3\ny\ny\ny\n1 2\n\n", None, &[]);

    assert!(output.contains("rimz setup · this machine"), "{output}");
    assert!(output.contains("(new)"), "{output}");
    assert!(output.contains(&format!("Wrote {}", loop_config_path(&env).display())));
    assert!(
        output.contains("5 questions. Enter keeps the answer in [brackets]."),
        "{output}"
    );
    for heading in [
        "1 of 5 · Room keys",
        "2 of 5 · Color",
        "3 of 5 · Icons",
        "4 of 5 · Pet",
        "5 of 5 · While you're away",
    ] {
        assert_eq!(output.matches(heading).count(), 1, "{heading}:\n{output}");
    }
    assert!(
        !output.contains("Reporting hooks"),
        "no agent needs hooks:\n{output}"
    );
    assert!(
        !output.contains("auto-redeem"),
        "no Codex on PATH:\n{output}"
    );
    assert!(output.contains("Enter writes 7 changes to "), "{output}");
    assert!(output.contains("✓ wrote 7 settings"), "{output}");
    assert!(
        output.contains("Next:  cd into a project and run `rimz`"),
        "{output}"
    );
    let answers = [
        ("room.style", "rimz"),
        ("keys.keymap", "tmux"),
        ("theme.mode", "truecolor"),
        ("theme.glyphs.set", "nerd_font"),
        ("theme.pets.enabled", "true"),
        ("resume.auto_continue", "true"),
        ("harness.idle_compact", "off"),
    ];
    for (key, value) in answers {
        assert_eq!(config_get(&env, key), value, "{key}");
    }
    let theme = std::fs::read_to_string(theme_config_path(&env)).unwrap();
    assert!(
        !theme.lines().any(|line| line.trim().starts_with("style =")),
        "style stays unset:\n{theme}"
    );

    let before = machine_file_bytes(&env);
    let output = run_setup_pty(&env, "\n", None, &[]);
    assert!(output.contains("(present)"), "{output}");
    assert!(
        output.contains("This machine is set up. Enter keeps every setting; a number changes one."),
        "{output}"
    );
    assert!(
        !output.contains("of 5 ·"),
        "a rerun opens on the review:\n{output}"
    );
    assert!(
        !output.contains("Merged"),
        "the merge receipt is --config-only's:\n{output}"
    );
    assert!(
        output.contains("  1  room keys    RimZ + tmux, prefix Ctrl+b"),
        "{output}"
    );
    assert!(
        output.contains("Nothing to write: Enter leaves every setting as it is."),
        "{output}"
    );
    assert!(
        output.contains("✓ nothing to write; your settings are unchanged"),
        "{output}"
    );
    assert_eq!(
        machine_file_bytes(&env),
        before,
        "a rerun's Enter writes nothing"
    );
    for (key, value) in answers {
        assert_eq!(config_get(&env, key), value, "the rerun merge keeps {key}");
    }

    let output = run_setup_pty(&env, "a\n\n\n\n\n\n\n", None, &[]);
    assert!(output.contains("1 of 5 · Room keys"), "{output}");
    assert_eq!(
        machine_file_bytes(&env),
        before,
        "Enter through a full walk writes nothing"
    );

    let output = run_setup_pty(&env, "3\nn\n\n", None, &[]);
    assert!(
        output.contains("  3  icons        plain   was: Nerd Font"),
        "{output}"
    );
    assert!(output.contains("✓ wrote 1 setting"), "{output}");
    assert_eq!(config_get(&env, "theme.glyphs.set"), "unicode");
}

#[test]
fn setup_pty_quit_and_end_of_input_leave_every_file_byte_identical() {
    let env = Env::new();
    write_machine_file(
        &machine_config_path(&env),
        "[resume]\nauto_continue = true\n",
    );
    write_machine_file(
        &loop_config_path(&env),
        "[tasks.keep]\nargs = [\"true\"]\ntimeout = \"1m\"\nlabel = \"keep this task\"\nroot = \"/r\"\ncron = \"*/15 * * * *\"\n",
    );
    run_setup_pty(&env, "\n", None, &[]);
    let before = machine_file_bytes(&env);
    assert!(
        String::from_utf8_lossy(before[2].as_deref().unwrap()).contains("keep this task"),
        "the rerun merge keeps a hand-written loop task"
    );

    // The pty writer ends every input with a newline and an EOF on drop, so an
    // explicit `\x04` at the start of a line is what reads as end of input.
    for input in [
        "q\n",
        "\x04",
        "2\ny\nq\n",
        "2\ny\n\x04",
        "a\n\nq\n",
        "a\n\x04",
    ] {
        let output = run_setup_pty(&env, input, None, &[]);
        assert!(
            output.contains("Quit: your settings are unchanged; hooks you installed stay."),
            "input {input:?}:\n{output}"
        );
        assert_eq!(
            machine_file_bytes(&env),
            before,
            "input {input:?}:\n{output}"
        );
    }

    let fresh = Env::new();
    let output = run_setup_pty(&fresh, "\n\nq\n", None, &[]);
    assert!(
        output.contains("Quit: your settings are unchanged"),
        "{output}"
    );
    let templates = machine_file_bytes(&fresh);
    assert!(
        templates.iter().all(Option::is_some),
        "a fresh machine gets its templates before the first question"
    );
    let enter = Env::new();
    run_setup_pty(&enter, &"\n".repeat(8), None, &[]);
    assert_eq!(
        machine_file_bytes(&enter),
        templates,
        "Enter at every question on a fresh machine leaves the templates as written"
    );
}

#[test]
fn setup_pty_offers_auto_redeem_only_with_codex() {
    let env = Env::new();
    let codex_bin = env.home_root.join("codex-bin");
    std::fs::create_dir_all(&codex_bin).expect("mkdir codex PATH");
    let codex = codex_bin.join("codex");
    std::fs::write(&codex, "#!/bin/sh\nexit 0\n").expect("write codex stub");
    std::fs::set_permissions(&codex, std::fs::Permissions::from_mode(0o755))
        .expect("chmod codex stub");

    let output = run_setup_pty(&env, "n\n\n\n\n\n2\n\n\n", Some(&codex_bin), &[]);

    assert!(output.contains("1 of 6 · Reporting hooks"), "{output}");
    assert!(output.contains("6 of 6 · While you're away"), "{output}");
    assert!(output.contains("auto-redeem"), "Codex on PATH:\n{output}");
    assert!(
        output.contains("  1  hooks        codex needs an install or refresh"),
        "{output}"
    );
    assert_eq!(config_get(&env, "harness.auto_redeem.codex.level"), "paced");
    assert_eq!(config_get(&env, "harness.idle_compact"), "100k");
}

#[test]
fn setup_reset_refuses_without_a_terminal_and_conflicts_with_config_only() {
    let env = Env::new();
    write_machine_file(
        &machine_config_path(&env),
        "[resume]\nauto_continue = true\n",
    );
    let before = machine_file_bytes(&env);

    let output = env.rimz().args(["setup", "--reset"]).output().unwrap();
    assert!(!output.status.success());
    assert_eq!(
        String::from_utf8_lossy(&output.stderr).trim_end(),
        "error: rimz setup --reset asks before it overwrites your config, and there is no terminal to ask from; nothing changed"
    );
    assert_eq!(machine_file_bytes(&env), before);

    let output = env
        .rimz()
        .args(["setup", "--reset", "--config-only"])
        .output()
        .unwrap();
    assert_eq!(output.status.code(), Some(2));
    assert!(String::from_utf8_lossy(&output.stderr).contains("cannot be used with"));
    assert_eq!(machine_file_bytes(&env), before);
}

#[test]
fn setup_pty_reset_no_changes_nothing_and_yes_rewrites_all_three_files() {
    let env = Env::new();
    write_machine_file(
        &machine_config_path(&env),
        "[resume]\nauto_continue = true\n",
    );
    write_machine_file(&theme_config_path(&env), "[theme]\nmode = \"truecolor\"\n");
    write_machine_file(
        &loop_config_path(&env),
        "[tasks.keep]\nargs = [\"true\"]\ntimeout = \"1m\"\nlabel = \"keep this task\"\nroot = \"/r\"\ncron = \"*/15 * * * *\"\n",
    );
    let before = machine_file_bytes(&env);

    for input in ["\n", "n\n", "\x04"] {
        let output = run_setup_pty_args(&env, &["--reset"], input, None, &[]);
        assert!(
            output.contains("--reset overwrites config.toml, theme.toml, loop.toml in "),
            "{output}"
        );
        let reset_lines: Vec<&str> = output
            .lines()
            .skip_while(|line| !line.starts_with("--reset overwrites"))
            .take(2)
            .collect();
        assert_eq!(
            reset_lines.get(1).map(|line| line.trim_end()),
            Some("with the shipped templates and keeps no backup."),
            "{output}"
        );
        for line in reset_lines {
            assert!(
                line.trim_end().chars().count() <= 80,
                "{line:?} passes 80 columns"
            );
        }
        assert!(output.contains("Reset them? Your settings and loop tasks there are lost. [y/N]"));
        assert!(
            output.contains("Nothing changed."),
            "input {input:?}:\n{output}"
        );
        assert!(!output.contains("Room keys"), "input {input:?}:\n{output}");
        assert_eq!(machine_file_bytes(&env), before, "input {input:?}");
    }

    let output = run_setup_pty_args(
        &env,
        &["--reset"],
        &format!("y\n{}", "\n".repeat(7)),
        None,
        &[],
    );
    assert!(
        output.contains("5 questions."),
        "a reset continues as a fresh run:\n{output}"
    );
    assert!(output.contains("1 of 5 · Room keys"), "{output}");
    let after = machine_file_bytes(&env);
    for (index, (old, new)) in before.iter().zip(&after).enumerate() {
        assert_ne!(old, new, "file {index} is rewritten");
    }
    let fresh = Env::new();
    run_setup_pty(&fresh, &"\n".repeat(8), None, &[]);
    assert_eq!(
        after,
        machine_file_bytes(&fresh),
        "all three files hold the templates"
    );
}

#[test]
fn setup_pty_installs_and_refreshes_detected_agent_hooks_together() {
    let env = Env::new();
    let files = seed_setup_agents(&env);
    let claude_bin = files.bin_dir.join("claude");
    std::fs::write(&claude_bin, "#!/bin/sh\nexit 0\n").unwrap();
    std::fs::set_permissions(&claude_bin, std::fs::Permissions::from_mode(0o755)).unwrap();
    env.install_agent_hooks("claude");
    let settings = env.home_root.join(".claude/settings.json");
    let mut root: serde_json::Value =
        serde_json::from_slice(&std::fs::read(&settings).unwrap()).unwrap();
    root["hooks"]["Stop"][0]["hooks"][0]["timeout"] = serde_json::json!(999);
    std::fs::write(&settings, root.to_string()).unwrap();
    let output = run_setup_agents_pty(&env, &format!("y\n{}", "\n".repeat(7)), &files);

    assert!(output.contains("1 of 6 · Reporting hooks"), "{output}");
    assert!(output.contains("2 of 6 · Room keys"), "{output}");
    assert!(!output.contains("first-run setup"), "{output}");
    assert_eq!(
        output
            .matches("Install or refresh reporting hooks?")
            .count(),
        1,
        "{output}"
    );
    for name in ["antigravity", "pi", "opencode", "claude"] {
        let result = output
            .lines()
            .find(|line| line.starts_with("✓ ") && line.split_whitespace().nth(1) == Some(name))
            .unwrap_or_else(|| panic!("no result line for {name}:\n{output}"));
        assert!(result.chars().count() <= 80, "{result:?} passes 80 columns");
        assert!(
            result.contains("installed") || result.contains("refreshed"),
            "{result}"
        );
    }
    assert!(output.contains("hooks.json"), "{output}");
    assert!(output.contains("settings.json"), "{output}");
    assert!(output.contains("updates existing config"), "{output}");
    assert!(output.contains("new file"), "{output}");
    assert!(
        output.contains("All set — your agents appear in the sidebar as they run."),
        "{output}"
    );
    assert!(
        output.contains("  1  hooks        antigravity, claude, opencode, pi installed"),
        "{output}"
    );

    let plugin_hooks = files
        .antigravity_hooks
        .with_file_name("plugins")
        .join("rimz/hooks.json");
    let hooks = std::fs::read_to_string(&plugin_hooks).expect("read the RimZ plugin's hooks");
    let settings =
        std::fs::read_to_string(&files.antigravity_settings).expect("read settings config");
    assert!(
        hooks.contains("rimz hooks feed --source antigravity"),
        "{hooks}"
    );
    assert!(
        !files.antigravity_hooks.exists(),
        "the global hooks file is never created"
    );
    assert!(
        settings.contains("rimz statusline feed --source antigravity")
            && !settings.contains("_rimz_"),
        "{settings}"
    );
    assert_eq!(
        std::fs::read_to_string(&files.pi_extension).expect("read Pi extension"),
        PI_EXTENSION_SOURCE,
    );
    assert_eq!(
        std::fs::read_to_string(files.opencode_plugin.join("index.ts"))
            .expect("read OpenCode plugin"),
        OPENCODE_PLUGIN_SOURCE,
    );
    assert_eq!(
        std::fs::read_to_string(files.opencode_plugin.join("tui.ts")).unwrap(),
        OPENCODE_TUI_SOURCE
    );
}

fn agent_stub_dir(env: &Env, names: &[&str]) -> std::path::PathBuf {
    let bin_dir = env.home_root.join("agent-stubs");
    std::fs::create_dir_all(&bin_dir).expect("mkdir agent stubs");
    for name in names {
        let path = bin_dir.join(name);
        std::fs::write(&path, "#!/bin/sh\nexit 0\n").expect("write agent stub");
        std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o755))
            .expect("chmod agent stub");
    }
    bin_dir
}

#[test]
fn setup_pty_withholds_all_set_for_a_current_agent_still_untrusted() {
    let env = Env::new();
    let bin_dir = agent_stub_dir(&env, &["claude", "codex"]);
    env.install_agent_hooks("codex");
    let output = run_setup_pty(&env, &format!("y\n{}", "\n".repeat(7)), Some(&bin_dir), &[]);

    assert!(output.contains("1 of 6 · Reporting hooks"), "{output}");
    assert!(
        output.contains("RimZ found 1 coding agent: claude."),
        "{output}"
    );
    assert!(output.contains("! codex ignores"), "{output}");
    assert!(output.contains("✓ claude  installed"), "{output}");
    assert!(
        !output.contains("All set"),
        "codex's trust is still pending:\n{output}"
    );
}

#[test]
fn setup_pty_marks_a_removed_codex_rules_file() {
    let env = Env::new();
    let bin_dir = agent_stub_dir(&env, &["codex"]);
    env.install_agent_hooks("codex");
    let rules = env.home_root.join(".codex/rules/rimz.rules");
    assert!(rules.exists());
    write_machine_file(
        &machine_config_path(&env),
        "[agents]\nallow-routine-rimz = false\n",
    );
    let output = run_setup_pty(&env, "1\ny\n\n", Some(&bin_dir), &[]);

    assert!(!rules.exists(), "{output}");
    assert!(
        output.contains("\n         removed → ~/.codex/rules/rimz.rules"),
        "{output}"
    );
    let result: Vec<&str> = output
        .lines()
        .skip_while(|line| !line.starts_with("✓ codex"))
        .take(2)
        .collect();
    assert_eq!(result.len(), 2, "{output}");
    for line in result {
        assert!(
            line.trim_end().chars().count() <= 80,
            "{line:?} passes 80 columns"
        );
    }
}

#[test]
fn setup_pty_reports_a_refused_preview_and_still_offers_the_rest() {
    let env = Env::new();
    let bin_dir = agent_stub_dir(&env, &["claude", "pi"]);
    let pi_extension = env.home_root.join("agent-config/pi/rimz.ts");
    write_machine_file(&pi_extension, "// my own extension\n");
    let output = run_setup_pty(
        &env,
        &format!("y\n{}", "\n".repeat(7)),
        Some(&bin_dir),
        &[("RIMZ_PI_EXTENSION", pi_extension.as_path())],
    );

    assert!(output.contains("1 of 6 · Reporting hooks"), "{output}");
    assert!(
        output.contains("RimZ found 1 coding agent: claude."),
        "{output}"
    );
    assert!(
        output.contains("! pi hooks not installed: refusing to overwrite an")
            && output.contains("unmarked user"),
        "{output}"
    );
    assert!(output.contains("✓ claude  installed"), "{output}");
    assert!(
        !output.contains("All set"),
        "pi is still pending:\n{output}"
    );
    assert!(output.contains("2 of 6 · Room keys"), "{output}");
    assert!(output.contains("✓ nothing to write"), "{output}");
    assert_eq!(
        std::fs::read_to_string(&pi_extension).unwrap(),
        "// my own extension\n"
    );
}

#[test]
fn setup_pty_decline_preserves_every_hook_candidate() {
    let env = Env::new();
    let files = seed_setup_agents(&env);
    let output = run_setup_agents_pty(&env, &format!("n\n{}", "\n".repeat(7)), &files);

    assert!(
        output.contains(
            "Nothing changed - install or refresh agents any time with `rimz hooks install`."
        ),
        "{output}"
    );
    assert!(!files.antigravity_hooks.exists());
    assert!(!files.antigravity_settings.exists());
    assert_eq!(
        std::fs::read(&files.pi_extension).unwrap(),
        STALE_MANAGED_SOURCE.as_bytes()
    );
    for name in ["index.ts", "tui.ts"] {
        assert_eq!(
            std::fs::read(files.opencode_plugin.join(name)).unwrap(),
            STALE_MANAGED_SOURCE.as_bytes()
        );
    }
}

#[test]
fn setup_yes_merges_overrides_and_skips_incompatible_keys() {
    let env = Env::new();
    write_machine_file(
        &machine_config_path(&env),
        r#"
[notifications]
enabled = false
bogus_key = 1

[zellij]
on_force_close = "explode"
"#,
    );

    env.rimz()
        .args(["setup", "--yes"])
        .assert()
        .success()
        .stdout(contains("Merged"))
        .stdout(contains("kept 1 setting(s)"))
        .stdout(contains(
            "skipped notifications.bogus_key (invalid: unknown config key `notifications.bogus_key`)",
        ))
        .stdout(contains("skipped zellij.on_force_close (invalid:"))
        .stdout(contains("Wrote"))
        .stdout(contains("Installed no hooks and granted no trust."));

    let text = std::fs::read_to_string(machine_config_path(&env)).expect("read merged config");
    assert!(text.contains("enabled = false"), "override kept:\n{text}");
    assert!(
        text.contains("# on_rebirth = true"),
        "template comments kept:\n{text}"
    );
    assert!(
        !text.contains("bogus_key"),
        "unknown key should be dropped:\n{text}"
    );
    assert!(
        !text.contains("on_force_close = \"explode\""),
        "invalid key should be dropped:\n{text}"
    );
    assert!(theme_config_path(&env).exists());
    assert!(!legacy_agents_config_path(&env).exists());
    assert!(loop_config_path(&env).exists());
}

#[test]
fn setup_yes_leaves_unparseable_config_untouched() {
    let env = Env::new();
    let path = theme_config_path(&env);
    let broken = b"[theme.display]\nmax_cols = 64\nmax_cols = 72\n";
    write_machine_file(&path, std::str::from_utf8(broken).expect("utf8 fixture"));

    env.rimz()
        .args(["setup", "--yes"])
        .assert()
        .success()
        .stdout(contains(format!(
            "Left {} untouched - unparseable:",
            path.display()
        )))
        .stdout(contains(
            "line 3: `max_cols` is defined more than once in the same table",
        ))
        .stdout(contains("fix the file and rerun rimz setup"));

    assert_eq!(
        std::fs::read(&path).expect("read preserved config"),
        broken,
        "setup preserves the broken file byte-for-byte",
    );
}

#[test]
fn interactive_setup_stops_cleanly_before_partial_setup_for_unparseable_config() {
    let env = Env::new();
    let path = theme_config_path(&env);
    let broken = "[theme.display]\nmax_cols = 64\nmax_cols = 72\n";
    write_machine_file(&path, broken);

    let output = run_setup_pty(&env, "\n", None, &[]);

    assert!(
        output.contains("Left "),
        "merge outcome is visible:\n{output}"
    );
    assert!(output.contains("theme.toml untouched"), "{output}");
    assert!(
        output.contains("Fix the unparseable file(s), then rerun `rimz setup`."),
        "clean early-exit guidance:\n{output}",
    );
    assert!(!output.contains("Error:"), "no raw error:\n{output}");
    assert!(
        !output.contains("Room keys?"),
        "setting questions do not start:\n{output}",
    );
    assert!(
        !env.rimz_home().join("remote.toml").exists(),
        "remote setup does not partially run",
    );
    assert_eq!(
        std::fs::read_to_string(&path).expect("read preserved theme"),
        broken,
    );
}

#[test]
fn setup_yes_preserves_sentry_keys_during_merge() {
    let env = Env::new();
    write_machine_file(
        &machine_config_path(&env),
        r#"
[sentry]
dsn = "https://k@o0.ingest.sentry.io/0"
"#,
    );

    env.rimz().args(["setup", "--yes"]).assert().success();

    let text = std::fs::read_to_string(machine_config_path(&env)).expect("read merged config");
    assert!(
        text.contains("dsn = \"https://k@o0.ingest.sentry.io/0\""),
        "sentry dsn should survive:\n{text}"
    );
}

#[test]
fn setup_yes_keeps_markdown_team_and_launch_preferences() {
    let env = Env::new();
    let team_path = env.agents_home().join("teams/duo.md");
    let source = "---\nleader: lead\nstages: [Plan]\nroles:\n  - profile: worker\n    role: lead\n    owns: [Plan]\n---\nPipeline.";
    write_machine_file(
        &env.agents_home().join("agents/codex.md"),
        "---\ndescription: Base\n---\nBase.",
    );
    write_machine_file(
        &env.agents_home().join("agents/worker.md"),
        "---\ndescription: Worker\nharness: codex\ntools: []\n---\n",
    );
    write_machine_file(&team_path, source);
    write_machine_file(&machine_config_path(&env), "[agents]\nplacement = 'tab'\n");
    env.rimz()
        .args(["setup", "--yes"])
        .assert()
        .success()
        .stdout(contains("Merged"));
    assert_eq!(std::fs::read_to_string(team_path).unwrap(), source);
    env.rimz()
        .args(["config", "get", "agents.teams.duo.roles", "--json"])
        .assert()
        .success()
        .stdout(contains("duo.lead"));
    env.rimz()
        .args(["config", "get", "agents.placement", "--json"])
        .assert()
        .success()
        .stdout(contains("tab"));
}

#[test]
fn setup_yes_merges_loop_tasks_as_table_blocks() {
    let env = Env::new();
    write_machine_file(
        &loop_config_path(&env),
        r#"
[tasks.self_wait]
wait = { kind = "claude", session = "s1", handle = "@planner" }
prompt = "resume"
root = "/r"

[tasks.pr_watch]
args = ["gh", "pr", "checks"]
timeout = "5m"
root = "/r"
cron = "*/15 * * * *"
"#,
    );

    env.rimz()
        .args(["setup", "--yes"])
        .assert()
        .success()
        .stdout(contains("Merged"))
        .stdout(contains("Installed no hooks and granted no trust."));

    let text = std::fs::read_to_string(loop_config_path(&env)).expect("read merged loop");
    assert!(
        text.contains("[tasks.self_wait]"),
        "task should render as a table block:\n{text}"
    );
    assert!(
        text.contains("[tasks.pr_watch]"),
        "wait-less task should render as a table block:\n{text}"
    );
    assert!(
        text.contains("[tasks.self_wait.wait]"),
        "wait should render as a nested table block:\n{text}"
    );
    assert!(
        !text.contains("tasks = {"),
        "tasks should not collapse to one inline table:\n{text}"
    );
    assert!(
        text.contains("args = [\"gh\", \"pr\", \"checks\"]")
            && text.contains("cron = \"*/15 * * * *\"")
            && text.contains("session = \"s1\""),
        "task fields should survive:\n{text}"
    );
}

#[test]
fn setup_yes_keeps_legacy_agents_file_byte_for_byte() {
    let env = Env::new();
    let source = "# legacy, ignored\n[agents.teams.duo]\nlayout = 'missing'\n";
    write_machine_file(&legacy_agents_config_path(&env), source);
    env.rimz().args(["setup", "--yes"]).assert().success();
    assert_eq!(
        std::fs::read_to_string(legacy_agents_config_path(&env)).unwrap(),
        source
    );
    env.rimz()
        .args(["config", "get", "agents.teams", "--json"])
        .assert()
        .success()
        .stdout(contains("duo").not());
}

#[test]
fn setup_yes_preserves_kind_base_definitions() {
    let env = Env::new();
    let path = env.agents_home().join("agents/codex.md");
    let source = "---\ndescription: Base\n---\nBase instructions.";
    write_machine_file(&path, source);
    env.rimz().args(["setup", "--yes"]).assert().success();
    assert_eq!(std::fs::read_to_string(path).unwrap(), source);
    env.rimz()
        .args(["config", "get", "agents.profiles.codex", "--json"])
        .assert()
        .success()
        .stdout(contains("Base instructions."));
}

#[test]
fn setup_yes_ignores_broken_legacy_fragments_and_preserves_broken_markdown() {
    let env = Env::new();
    let legacy = env.agents_home().join("teams/broken/team.toml");
    let definition = env.agents_home().join("teams/broken.md");
    write_machine_file(&legacy, "not = = toml");
    write_machine_file(&definition, "not frontmatter");
    env.rimz().args(["setup", "--yes"]).assert().success();
    assert_eq!(std::fs::read_to_string(legacy).unwrap(), "not = = toml");
    assert_eq!(
        std::fs::read_to_string(&definition).unwrap(),
        "not frontmatter"
    );
    env.rimz()
        .args(["config", "get", "agents", "--json"])
        .assert()
        .success();
}

#[test]
fn setup_yes_preserves_template_comments_for_untouched_config() {
    let env = Env::new();
    write_machine_file(
        &machine_config_path(&env),
        rimz::config::ConfigEditor::machine().files().ordered()[0].template(),
    );

    env.rimz().args(["setup", "--yes"]).assert().success();

    let text = std::fs::read_to_string(machine_config_path(&env)).expect("read merged config");
    assert!(
        text.contains(
            "mouse_click_through = true            # single click on a card jumps to the agent"
        ),
        "zellij inline comment should stay attached:\n{text}"
    );
    assert!(
        text.contains("pane_border_status = \"top\"           # \"top\" (default), \"bottom\", \"off\", or \"inherit\""),
        "tmux border mode comment should stay attached:\n{text}"
    );
}

#[test]
fn config_account_month_caps_edit_round_trip_and_refuse_shared_history() {
    let env = Env::new();
    env.rimz()
        .args(["config", "set", "accounts.budget.pi", "100/month"])
        .assert()
        .success();
    env.rimz()
        .args(["config", "get", "accounts.budget.pi"])
        .assert()
        .success()
        .stdout(contains("100/month"));
    env.rimz()
        .args(["config", "set", "accounts.budget.pi", "+5/month"])
        .assert()
        .failure()
        .stderr(
            contains(
                "invalid account budget `+5/month`; use a non-negative dollar amount ending in `/day` or `/month`, such as `50/day` or `300/month`",
            )
            .and(contains("`20/day`").not()),
        );
    env.rimz()
        .args(["config", "set", "accounts.claude.work.budget", "300/month"])
        .assert()
        .failure()
        .stderr(
            contains("accounts.claude.work.budget")
                .and(contains("history = \"standalone\""))
                .and(contains("claude@default"))
                .and(contains("[accounts.budget].claude")),
        );
    env.rimz()
        .args([
            "config",
            "set",
            "accounts.claude.work.history",
            "standalone",
        ])
        .assert()
        .success();
    env.rimz()
        .args(["config", "set", "accounts.claude.work.budget", "300/month"])
        .assert()
        .success();
    env.rimz()
        .args(["config", "get", "accounts.claude.work.budget"])
        .assert()
        .success()
        .stdout(contains("300/month"));
    env.rimz()
        .args(["config", "set", "harness.budget", "100/month"])
        .assert()
        .failure();
}

#[test]
fn config_set_account_history_declares_the_pool_and_leaves_links_to_accounts_add() {
    let env = Env::new();
    env.record(&env.project_root);
    let rimz = || {
        let mut command = env.rimz();
        command
            .env_remove("CLAUDE_CONFIG_DIR")
            .env_remove("CODEX_HOME");
        command
    };
    let stdout = |assert: assert_cmd::assert::Assert| {
        String::from_utf8_lossy(&assert.get_output().stdout).into_owned()
    };
    let native = env.home_root.join(".claude");
    std::fs::create_dir_all(native.join("projects")).unwrap();
    let claude_home = env.home_root.join("claude-work");
    for kind in ["claude", "codex"] {
        let home = env.home_root.join(format!("{kind}-work"));
        rimz()
            .args([
                "accounts",
                "add",
                kind,
                "work",
                "--home",
                home.to_str().unwrap(),
            ])
            .assert()
            .success();
        let key = format!("accounts.{kind}.work.history");
        for (mode, scope) in [("standalone", "work"), ("shared", "default")] {
            rimz()
                .args(["config", "set", &key, mode])
                .assert()
                .success();
            let declared: toml::Table =
                toml::from_str(&std::fs::read_to_string(machine_config_path(&env)).unwrap())
                    .unwrap();
            assert_eq!(
                declared["accounts"][kind]["work"]["history"].as_str(),
                Some(mode),
                "{declared}"
            );
            // `get` reads the loaded config, which omits the shared default.
            let get = rimz().args(["config", "get", &key]).assert();
            if mode == "standalone" {
                assert_eq!(stdout(get.success()).trim(), mode);
            } else {
                let failed = get.failure();
                let stderr = String::from_utf8_lossy(&failed.get_output().stderr);
                assert!(
                    stderr.contains(&format!("config key `{key}` is unset")),
                    "{stderr}"
                );
            }
            let rows: Vec<serde_json::Value> = serde_json::from_str(&stdout(
                crate::common::hermetic_providers(&env, &mut rimz())
                    .args(["accounts", "list", "--json"])
                    .assert()
                    .success(),
            ))
            .unwrap();
            let row = rows
                .iter()
                .find(|row| row["account"] == format!("{kind}@work"))
                .unwrap_or_else(|| panic!("no {kind} work row: {rows:?}"));
            assert_eq!(row["history"], mode, "{kind}");
            rimz()
                .args(["budget", "--account", &format!("{kind}@work")])
                .assert()
                .success()
                .stdout(contains(if scope == "default" {
                    format!("{kind}@work (shares the {kind}@default pool with default)")
                } else {
                    format!("{kind}@work (pool {kind}@work)")
                }));
        }
        let config = machine_config_path(&env);
        let before = std::fs::read(&config).unwrap();
        rimz()
            .args(["config", "set", &key, "pooled"])
            .assert()
            .failure()
            .stderr(contains("shared").and(contains("standalone")));
        assert_eq!(std::fs::read(&config).unwrap(), before, "{kind}");
    }

    // `set` only declares the mode: the shared link stays until `accounts add`
    // reconciles the account's links.
    let link = claude_home.join("projects");
    assert_eq!(
        std::fs::read_link(&link).unwrap(),
        std::path::Path::new("../.claude/projects")
    );
    rimz()
        .args([
            "config",
            "set",
            "accounts.claude.work.history",
            "standalone",
        ])
        .assert()
        .success();
    assert_eq!(
        std::fs::read_link(&link).unwrap(),
        std::path::Path::new("../.claude/projects")
    );
    rimz()
        .args(["accounts", "add", "claude", "work"])
        .assert()
        .success()
        .stdout(contains("unlinked from"));
    assert!(!link.exists() && !link.is_symlink());
    assert!(native.join("projects").is_dir());
}

#[test]
fn config_set_get_account_label_validates_only_the_label_write() {
    let env = Env::new();
    let key = "accounts.codex.team-1.label";
    env.rimz()
        .args(["config", "set", key, "work"])
        .assert()
        .success();
    env.rimz()
        .args(["config", "get", key])
        .assert()
        .success()
        .stdout("work\n");
    let declared = std::fs::read_to_string(machine_config_path(&env)).unwrap();
    for (label, rule) in [
        ("", "empty"),
        (" work", "leading or trailing whitespace"),
        ("wo\nrk", "control characters"),
        ("\n", "control characters"),
        (&"界".repeat(17), "at most 32 columns wide"),
        (&"x".repeat(33), "at most 32 columns wide"),
        ("\u{200b}", "empty"),
    ] {
        env.rimz()
            .args(["config", "set", key, label])
            .assert()
            .failure()
            .stderr(contains(rule));
        assert_eq!(
            std::fs::read_to_string(machine_config_path(&env)).unwrap(),
            declared
        );
    }
    std::fs::write(
        machine_config_path(&env),
        declared.replace("label = \"work\"", "label = ''"),
    )
    .unwrap();
    env.rimz()
        .args([
            "config",
            "set",
            "accounts.codex.team-1.history",
            "standalone",
        ])
        .assert()
        .success();
}

#[test]
fn config_get_models_renders_merged_inline_tables_marks_and_json() {
    let env = Env::new();

    let models_out = env
        .rimz()
        .args(["config", "get", "models"])
        .output()
        .expect("config get models");
    assert!(
        models_out.status.success(),
        "stderr: {}",
        String::from_utf8_lossy(&models_out.stderr)
    );
    let models_text = String::from_utf8(models_out.stdout).expect("utf8");
    let claude_pos = models_text
        .find("[models.claude]\n")
        .unwrap_or_else(|| panic!("missing [models.claude]:\n{models_text}"));
    let codex_pos = models_text
        .find("[models.codex]\n")
        .unwrap_or_else(|| panic!("missing [models.codex]:\n{models_text}"));
    let agy_pos = models_text
        .find("[models.antigravity]\n")
        .unwrap_or_else(|| panic!("missing [models.antigravity]:\n{models_text}"));
    assert!(
        claude_pos < codex_pos && codex_pos < agy_pos,
        "{models_text}"
    );
    assert!(
        models_text.contains(r#"opus   = { tier = "senior", effort = "xhigh" }"#),
        "{models_text}"
    );
    assert!(
        models_text
            .contains(r#"sol   = { tier = "junior", effort = "xhigh" }  # follows the newest sol"#),
        "{models_text}"
    );
    assert!(
        models_text.contains(r#"gemini-pro-orchestrator-neon  = { effort = false }"#),
        "{models_text}"
    );
    assert!(!models_text.contains("# yours"), "{models_text}");

    let agy_out = env
        .rimz()
        .args(["config", "get", "models.antigravity"])
        .output()
        .expect("config get models.antigravity");
    assert!(agy_out.status.success());
    let agy_text = String::from_utf8(agy_out.stdout).expect("utf8");
    assert!(!agy_text.contains("[models.antigravity]"), "{agy_text}");
    assert!(
        agy_text.contains(
            r#"helium                        = { id = "gemini-helium", tier = "junior", effort = "high", max-effort = "xhigh" }"#
        ),
        "{agy_text}"
    );

    env.rimz()
        .args(["config", "get", "models.codex.sol"])
        .assert()
        .success()
        .stdout("sol = { tier = \"junior\", effort = \"xhigh\" }  # follows the newest sol\n");
    env.rimz()
        .args(["config", "get", "models.antigravity.neon.id"])
        .assert()
        .success()
        .stdout("gemini-4-neon\n");
    env.rimz()
        .args(["config", "get", "models.antigravity.argon.tier"])
        .assert()
        .success()
        .stdout("senior\n");
    env.rimz()
        .args([
            "config",
            "get",
            "models.antigravity.gemini-pro-orchestrator-neon.effort",
        ])
        .assert()
        .success()
        .stdout("false\n");
    env.rimz()
        .args(["config", "get", "models.codex.sol.id"])
        .assert()
        .failure()
        .stderr(contains("config key `models.codex.sol.id` is unset"));
    env.rimz()
        .args(["config", "get", "models.pi"])
        .assert()
        .failure()
        .stderr(contains("config key `models.pi` is unset"));
    env.rimz()
        .args(["config", "get", "models.bogus"])
        .assert()
        .failure()
        .stderr(contains("unknown config key `models.bogus`"));

    let json_out = env
        .rimz()
        .args(["config", "get", "models", "--json"])
        .output()
        .expect("config get models --json");
    assert!(json_out.status.success());
    let json_text = String::from_utf8(json_out.stdout).expect("utf8");
    assert!(!json_text.contains("# "), "{json_text}");
    let json_val: serde_json::Value = serde_json::from_str(&json_text).expect("valid json");
    assert_eq!(json_val["codex"]["sol"]["tier"], "junior");
    assert!(json_val["codex"]["sol"].get("id").is_none(), "{json_val}");
    assert_eq!(
        json_val["antigravity"]["gemini-pro-orchestrator-neon"]["effort"],
        false
    );

    let sol_json_out = env
        .rimz()
        .args(["config", "get", "models.codex.sol", "--json"])
        .output()
        .expect("config get models.codex.sol --json");
    assert!(sol_json_out.status.success());
    let sol_json: serde_json::Value =
        serde_json::from_slice(&sol_json_out.stdout).expect("valid json");
    assert_eq!(
        sol_json,
        serde_json::json!({ "tier": "junior", "effort": "xhigh" })
    );

    write_machine_file(
        &machine_config_path(&env),
        r#"
[models.antigravity]
xenon = { id = "gemini-xenon", effort = "high" }
argon = { tier = "principal" }

[models.codex]
sol = { effort = "high" }

[models.opencode]
"deepseek-v4.1-flash" = { tier = "junior" }

[tiers]
junior = ["xenon", "sol"]
"#,
    );

    let agy_custom = env
        .rimz()
        .args(["config", "get", "models.antigravity"])
        .output()
        .expect("config get models.antigravity custom");
    assert!(agy_custom.status.success());
    let agy_custom_text = String::from_utf8(agy_custom.stdout).expect("utf8");
    assert!(
        agy_custom_text.contains(
            r#"argon                         = { id = "gemini-4-argon", tier = "principal", effort = "high", max-effort = "high" }  # yours: tier"#
        ),
        "{agy_custom_text}"
    );
    assert!(
        agy_custom_text.ends_with(
            "xenon                         = { id = \"gemini-xenon\", tier = \"junior\", effort = \"high\" }  # yours\n"
        ),
        "{agy_custom_text}"
    );

    env.rimz()
        .args(["config", "get", "models.codex.sol"])
        .assert()
        .success()
        .stdout(
            "sol = { tier = \"junior\", effort = \"high\" }  # yours: effort; follows the newest sol\n",
        );

    let all_custom = env
        .rimz()
        .args(["config", "get", "models"])
        .output()
        .expect("config get models custom");
    assert!(all_custom.status.success());
    let all_custom_text = String::from_utf8(all_custom.stdout).expect("utf8");
    assert!(
        all_custom_text.contains(
            "[models.opencode]\n\"deepseek-v4.1-flash\" = { tier = \"junior\" }  # yours\n"
        ),
        "{all_custom_text}"
    );

    let bare_out = env
        .rimz()
        .args(["config", "get"])
        .output()
        .expect("bare config get");
    assert!(bare_out.status.success());
    let bare_text = String::from_utf8(bare_out.stdout).expect("utf8");
    assert!(
        bare_text.contains(
            r#"argon                         = { id = "gemini-4-argon", tier = "principal", effort = "high", max-effort = "high" }  # yours: tier"#
        ),
        "{bare_text}"
    );
    assert!(
        bare_text.contains(
            r#"sol   = { tier = "junior", effort = "high" }  # yours: effort; follows the newest sol"#
        ),
        "{bare_text}"
    );
    let models_start = bare_text
        .find("[models.claude]\n")
        .expect("bare config get includes [models.claude]");
    assert!(
        !bare_text[models_start..].contains("\n[tiers]"),
        "models block should come last in bare config get:\n{bare_text}"
    );
    toml::from_str::<toml::Value>(&bare_text).expect("bare config get must be valid TOML");

    env.rimz()
        .args(["config", "unset", "models.antigravity.argon.tier"])
        .assert()
        .success()
        .stdout("unset models.antigravity.argon.tier  (was \"principal\"; default \"senior\")\n");

    let bare_json_out = env
        .rimz()
        .args(["config", "get", "--json"])
        .output()
        .expect("bare config get --json");
    assert!(bare_json_out.status.success());
    let bare_json: serde_json::Value =
        serde_json::from_slice(&bare_json_out.stdout).expect("valid json");
    assert_eq!(
        bare_json["models"]["antigravity"]["xenon"]["tier"],
        "junior"
    );
    assert_eq!(bare_json["models"]["claude"]["opus"]["tier"], "senior");
}

#[test]
fn pasting_config_get_models_into_empty_config_changes_only_marks() {
    let env = Env::new();

    let before_out = env
        .rimz()
        .args(["config", "get", "models"])
        .output()
        .expect("before get models");
    assert!(before_out.status.success());
    let before_text = String::from_utf8(before_out.stdout).expect("utf8");

    let before_json = env
        .rimz()
        .args(["config", "get", "models", "--json"])
        .output()
        .expect("before get models --json");
    assert!(before_json.status.success());

    write_machine_file(&machine_config_path(&env), &before_text);

    let after_out = env
        .rimz()
        .args(["config", "get", "models"])
        .output()
        .expect("after get models");
    assert!(
        after_out.status.success(),
        "pasted config must load cleanly: {}",
        String::from_utf8_lossy(&after_out.stderr)
    );
    let after_text = String::from_utf8(after_out.stdout).expect("utf8");

    let after_json = env
        .rimz()
        .args(["config", "get", "models", "--json"])
        .output()
        .expect("after get models --json");
    assert!(after_json.status.success());
    assert_eq!(
        String::from_utf8(before_json.stdout).unwrap(),
        String::from_utf8(after_json.stdout).unwrap(),
        "pasting must keep effective JSON identical"
    );

    let strip_comments = |text: &str| -> Vec<String> {
        text.lines()
            .map(|line| line.split('#').next().unwrap_or(line).trim_end().to_owned())
            .collect()
    };
    assert_eq!(
        strip_comments(&before_text),
        strip_comments(&after_text),
        "pasting must change only comment marks"
    );
    assert!(
        after_text.contains(
            r#"sol   = { tier = "junior", effort = "xhigh" }  # yours: tier, effort; follows the newest sol"#
        ),
        "{after_text}"
    );
    assert!(
        after_text.contains(
            r#"helium                        = { id = "gemini-helium", tier = "junior", effort = "high", max-effort = "xhigh" }  # yours: id, tier, effort, max-effort"#
        ),
        "{after_text}"
    );

    let loaded: rimz::config::MachineConfig =
        toml::from_str(&before_text).expect("pasted config loads strictly");
    assert_eq!(loaded.models().resolve_id("codex", "sol"), None);
    let defaults = rimz::config::MachineConfig::default();
    for (kind, name) in [
        ("claude", "opus"),
        ("claude", "fable"),
        ("codex", "sol"),
        ("antigravity", "helium"),
        ("antigravity", "argon"),
        ("antigravity", "gemini-pro-orchestrator-neon"),
    ] {
        assert_eq!(
            loaded.models().infer_kind(name),
            defaults.models().infer_kind(name),
            "{kind}.{name} infer_kind"
        );
        assert_eq!(
            loaded.models().takes_effort(kind, Some(name)),
            defaults.models().takes_effort(kind, Some(name)),
            "{kind}.{name} takes_effort"
        );
        assert_eq!(
            loaded.models().effort_default(kind, Some(name)),
            defaults.models().effort_default(kind, Some(name)),
            "{kind}.{name} effort_default"
        );
        assert_eq!(
            loaded.models().effort_ceiling(kind, Some(name)),
            defaults.models().effort_ceiling(kind, Some(name)),
            "{kind}.{name} effort_ceiling"
        );
    }
}
