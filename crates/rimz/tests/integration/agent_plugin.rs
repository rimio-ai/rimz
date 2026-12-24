//! Third-party agent plugin CLI and registry integration.

use std::fs;
use std::path::PathBuf;

use serde_json::Value;

use crate::common::{CommandTimeoutExt, Env};

#[test]
fn plugin_scaffold_registry_doctor_and_start_warnings_work_end_to_end() {
    let env = Env::new();
    env.record(&env.project_root);
    let reserved = env
        .rimz()
        .args(["agents", "register", "fallback"])
        .bounded_output()
        .expect("refuse reserved kind");
    assert!(
        !reserved.status.success()
            && String::from_utf8_lossy(&reserved.stderr).contains("reserved")
            && !env.rimz_home().join("agents.d/fallback").exists(),
        "reserved kind must refuse without a scaffold: {reserved:?}"
    );
    for builtin in ["claude", "agy", "mcode", "opencode-mini"] {
        let collision = env
            .rimz()
            .args(["agents", "register", builtin])
            .bounded_output()
            .expect("refuse built-in kind, alias, or variant");
        let stderr = String::from_utf8_lossy(&collision.stderr);
        let expected =
            format!("agent kind `{builtin}` is built in and cannot be registered as a plugin");
        assert!(
            !collision.status.success()
                && stderr.contains(&expected)
                && !env.rimz_home().join("agents.d").join(builtin).exists(),
            "{builtin} must refuse without a scaffold (expected {expected:?}): {collision:?}"
        );
    }
    let output = env
        .rimz()
        .args(["agents", "register", "testbot"])
        .bounded_output()
        .expect("register plugin");
    assert!(
        output.status.success(),
        "register failed: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    let plugin_dir = env.rimz_home().join("agents.d/testbot");
    for path in [
        "agent.toml",
        "README.md",
        "shim.sh",
        "probes/spend",
        "probes/account",
    ] {
        assert!(plugin_dir.join(path).is_file(), "missing scaffold {path}");
    }

    let repeated = env
        .rimz()
        .args(["agents", "register", "testbot"])
        .bounded_output()
        .expect("refuse installed plugin");
    let stderr = String::from_utf8_lossy(&repeated.stderr);
    assert!(
        !repeated.status.success()
            && stderr.contains(&format!(
                "agent plugin directory already exists at {}",
                plugin_dir.display()
            )),
        "an installed plugin must refuse by its directory: {repeated:?}"
    );

    let output = env
        .rimz()
        .args(["agents", "register", "--check"])
        .bounded_output()
        .expect("check plugin");
    assert!(
        output.status.success(),
        "check failed: {}",
        String::from_utf8_lossy(&output.stderr)
    );

    let output = env
        .rimz()
        .args(["coverage", "--json"])
        .bounded_output()
        .expect("plugin coverage");
    assert!(output.status.success(), "coverage failed");
    let report: Value = serde_json::from_slice(&output.stdout).expect("coverage json");
    assert!(
        report["capabilities"]["agents"]
            .as_array()
            .is_some_and(|agents| agents.iter().any(|kind| kind == "testbot")),
        "plugin missing from coverage: {report}"
    );

    let output = env
        .rimz()
        .args(["doctor", "--json"])
        .bounded_output()
        .expect("plugin doctor");
    assert!(output.status.success(), "doctor failed");
    let report: Value = serde_json::from_slice(&output.stdout).expect("doctor json");
    assert_eq!(report["plugins"][0]["kind"], "testbot");
    assert_eq!(report["plugins"][0]["valid"], true);

    let output = env.run_hook(
        "testbot",
        r#"{"protocol":1,"hook_event_name":"session_start","session_id":"plugin-session","cwd":"/tmp/project"}"#,
    );
    assert!(
        output.status.success(),
        "plugin hook failed: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    let output = env
        .rimz()
        .args(["doctor", "--audit", "--json"])
        .bounded_output()
        .expect("plugin rollup audit");
    let report: Value = serde_json::from_slice(&output.stdout).expect("doctor audit json");
    assert_eq!(report["agents"]["rows"][0]["kind"], "testbot");
    assert_eq!(report["agents"]["rows"][0]["agent_id"], "plugin-session");
    assert_eq!(report["agents"]["rows"][0]["status"], "idle");

    let manifest_path = plugin_dir.join("agent.toml");
    let manifest = fs::read_to_string(&manifest_path).expect("read manifest");
    fs::write(
        &manifest_path,
        manifest.replace("protocol = 1", "protocol = 9"),
    )
    .expect("corrupt manifest");

    let output =
        super::start::start_with_accounts(&env, "", &[], Some("broken plugins must permit birth"));
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(output.status.success(), "{stderr}");
    assert!(stderr.contains("agent.toml"), "{stderr}");
    assert!(stderr.contains("register --check"), "{stderr}");
    super::start::assert_skipped(
        &env,
        &stderr,
        &plugin_dir.join("agent.toml").display().to_string(),
        "register --check",
    );

    let output = env
        .rimz()
        .args(["hooks", "feed", "--source", "testbot"])
        .bounded_output()
        .expect("invalid plugin hook feed");
    assert!(
        output.status.success(),
        "invalid plugin broke hook path: {}",
        String::from_utf8_lossy(&output.stderr)
    );
}

#[test]
fn plugin_check_replays_example_envelopes_and_rejects_bad_input() {
    let env = Env::new();
    let source = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../examples/agent-plugin");
    let plugin_dir = env.rimz_home().join("agents.d/scriptbot");
    fs::create_dir_all(plugin_dir.join("fixtures")).expect("create plugin fixture directory");
    fs::copy(source.join("README.md"), plugin_dir.join("README.md")).expect("copy setup doc");
    fs::copy(
        source.join("fixtures/envelopes.jsonl"),
        plugin_dir.join("fixtures/envelopes.jsonl"),
    )
    .expect("copy replay fixture");
    let manifest = fs::read_to_string(source.join("agent.toml")).expect("read example manifest");
    let manifest = manifest
        .split_once("[probes]")
        .map_or(manifest.as_str(), |(manifest, _)| manifest);
    fs::write(plugin_dir.join("agent.toml"), manifest).expect("write probe-free test manifest");

    let replay = plugin_dir.join("fixtures/envelopes.jsonl");
    let output = env
        .rimz()
        .args([
            "agents",
            "check",
            "scriptbot",
            "--replay",
            replay.to_str().expect("utf-8 replay path"),
        ])
        .bounded_output()
        .expect("check plugin replay");
    assert!(
        output.status.success(),
        "check failed: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    let stdout = String::from_utf8(output.stdout)
        .expect("utf-8 report")
        .replace(plugin_dir.to_str().expect("utf-8 plugin path"), "$PLUGIN");
    assert_eq!(
        stdout,
        r#"plugin `scriptbot`
manifest: valid ($PLUGIN/agent.toml)
probes: none declared
replay: $PLUGIN/fixtures/envelopes.jsonl
LINE  EVENT           SIGNAL          STATE              RESULT
1     session_start   registered      idle               ok
2     turn_start      turn_started    running/reasoning  ok
3     context         context         running/reasoning  ok
4     tool_use        tool_used       running/acting     ok
5     awaiting_input  awaiting_input  waiting            ok
6     turn_end        turn_ended      success            ok
final AgentState:
  example-session: status=success, phase=idle, compacting=false
"#
    );

    let bad_replay = plugin_dir.join("fixtures/bad-envelopes.jsonl");
    fs::write(
        &bad_replay,
        r#"{"protocol":1,"hook_event_name":"awaiting_input","session_id":"example-session","ask":"unsupported"}
"#,
    )
    .expect("write bad replay");
    let output = env
        .rimz()
        .args([
            "agents",
            "check",
            "scriptbot",
            "--replay",
            bad_replay.to_str().expect("utf-8 replay path"),
        ])
        .bounded_output()
        .expect("check bad replay");
    assert!(!output.status.success(), "bad envelope passed check");
    let stdout = String::from_utf8_lossy(&output.stdout);
    assert!(stdout.contains("awaiting_input"), "{stdout}");
    assert!(stdout.contains("unknown variant `unsupported`"), "{stdout}");
    assert!(
        String::from_utf8_lossy(&output.stderr).contains("agent plugin check failed"),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
}

#[test]
fn plugin_check_warns_about_the_emblem_rows_it_will_not_draw() {
    let env = Env::new();
    let register = env
        .rimz()
        .args(["agents", "register", "testbot"])
        .bounded_output()
        .expect("register plugin");
    assert!(register.status.success(), "{register:?}");
    let manifest = env.rimz_home().join("agents.d/testbot/agent.toml");
    let scaffold = fs::read_to_string(&manifest).expect("read manifest");
    for (emblem, warning) in [
        (r"1\n2\n3\n4\n", None),
        (
            r"1\n2\n3\n4\n5\n6",
            Some("warning: `brand.emblem` has 6 rows; RimZ draws only the first 4"),
        ),
    ] {
        fs::write(
            &manifest,
            scaffold.replace("[brand]", &format!("[brand]\nemblem = \"{emblem}\"")),
        )
        .expect("write manifest");
        let output = env
            .rimz()
            .args(["agents", "check", "testbot"])
            .bounded_output()
            .expect("check plugin");
        assert!(output.status.success(), "{output:?}");
        let stdout = String::from_utf8_lossy(&output.stdout);
        assert_eq!(
            stdout.lines().find(|line| line.starts_with("warning:")),
            warning,
            "{stdout}"
        );
    }
}

#[test]
fn a_plugin_kind_with_a_prompt_flag_runs_on_the_claude_body_of_the_built_in_base() {
    let env = Env::new();
    env.record(&env.project_root);
    let output = env
        .rimz()
        .args(["agents", "register", "testbot"])
        .bounded_output()
        .unwrap();
    assert!(output.status.success(), "{output:?}");
    let manifest = env.rimz_home().join("agents.d/testbot/agent.toml");
    let text = fs::read_to_string(&manifest).unwrap();
    fs::write(
        &manifest,
        text.replace("# system-prompt-file-flag", "system-prompt-file-flag"),
    )
    .unwrap();
    crate::common::write_definition(
        &env,
        "agents",
        "worker",
        "description: Worker\nharness: testbot",
        "Craft.",
    );
    let claude = fs::read_to_string(
        PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("src/config/definitions/builtin/claude.md"),
    )
    .unwrap();
    let (_, body) = claude.split_once("\n---\n").unwrap();
    let output = env
        .rimz()
        .args(["agents", "explain", "worker", "--prompt"])
        .bounded_output()
        .unwrap();
    assert!(output.status.success(), "{output:?}");
    let prompt = String::from_utf8_lossy(&output.stdout);
    let base_at = prompt.find(body.trim()).expect("the claude.md body");
    assert!(prompt[base_at..].contains("Craft."), "{prompt}");
    let output = env
        .rimz()
        .args(["agents", "explain", "worker", "--json"])
        .bounded_output()
        .unwrap();
    assert!(output.status.success(), "{output:?}");
    let report: serde_json::Value = serde_json::from_slice(&output.stdout).unwrap();
    assert_eq!(
        report["prompt"]["sources"]
            .as_array()
            .unwrap()
            .iter()
            .map(|source| (source["builtin"].as_str(), source.get("path").is_some()))
            .collect::<Vec<_>>(),
        [(Some("harness base testbot"), false), (None, true)]
    );
}

#[test]
fn hooks_install_and_uninstall_for_plugin_point_at_setup_doc() {
    let env = Env::new();
    env.record(&env.project_root);
    let register = env
        .rimz()
        .args(["agents", "register", "testbot"])
        .bounded_output()
        .expect("register plugin");
    assert!(
        register.status.success(),
        "register failed: {}",
        String::from_utf8_lossy(&register.stderr)
    );
    let setup_doc = env.rimz_home().join("agents.d/testbot/README.md");
    let expected = format!("hook wiring is self-managed; see {}", setup_doc.display());

    for args in [
        &["hooks", "install", "testbot"][..],
        &["hooks", "install", "--dry-run", "testbot"][..],
        &["hooks", "uninstall", "testbot"][..],
    ] {
        let output = env
            .rimz()
            .args(args)
            .bounded_output()
            .expect("run hooks command");
        assert!(!output.status.success(), "{args:?} unexpectedly succeeded");
        let stderr = String::from_utf8_lossy(&output.stderr);
        assert!(
            stderr.contains(&expected),
            "{args:?} stderr missing setup doc guidance ({expected:?}): {stderr}"
        );
        assert!(
            !stderr.contains("not implemented for this adapter"),
            "{args:?} stderr kept generic message: {stderr}"
        );
    }
}

#[test]
fn plugin_compaction_retirement_follows_declared_compaction_end() {
    let env = Env::new();
    env.record(&env.project_root);
    for (kind, emits) in [
        (
            "fullbot",
            "\"session_start\", \"turn_start\", \"turn_end\", \"tool_use\", \"awaiting_input\", \"compaction_start\", \"compaction_end\", \"subagent_start\", \"subagent_end\", \"session_end\", \"context\"",
        ),
        ("minimalbot", "\"session_start\""),
    ] {
        let dir = env.rimz_home().join("agents.d").join(kind);
        fs::create_dir_all(&dir).expect("create plugin dir");
        fs::write(dir.join("README.md"), "setup\n").expect("write setup doc");
        fs::write(
            dir.join("agent.toml"),
            format!(
                "protocol = 1\nkind = \"{kind}\"\ndisplay-name = \"{kind}\"\nprocess-names = [\"{kind}\"]\nemits = [{emits}]\nsetup-doc = \"README.md\"\n"
            ),
        )
        .expect("write plugin manifest");
    }

    let feed = |kind: &str, session: &str, event: &str| {
        let payload = format!(
            r#"{{"protocol":1,"hook_event_name":"{event}","session_id":"{session}","cwd":"{}"}}"#,
            env.project_root.display()
        );
        let out = env.run_hook(kind, &payload);
        assert!(
            out.status.success(),
            "{kind} {event} failed: {}",
            String::from_utf8_lossy(&out.stderr)
        );
    };
    let count = |session: &str| {
        let snapshot = env.snapshot_json();
        snapshot["agents"]
            .as_array()
            .expect("snapshot agents")
            .iter()
            .find(|agent| agent["agent_id"] == session)
            .expect("agent row")
            .get("compaction_count")
            .and_then(Value::as_u64)
            .unwrap_or(0)
    };

    for (kind, session) in [("fullbot", "sess-full"), ("minimalbot", "sess-minimal")] {
        for event in [
            "session_start",
            "turn_start",
            "compaction_start",
            "turn_end",
        ] {
            feed(kind, session, event);
        }
    }
    assert_eq!(
        count("sess-full"),
        0,
        "plugin declaring compaction_end must not retire on turn_end"
    );
    assert_eq!(
        count("sess-minimal"),
        1,
        "plugin omitting compaction_end must retire an open bracket on turn_end"
    );

    feed("fullbot", "sess-full", "compaction_end");
    assert_eq!(
        count("sess-full"),
        1,
        "plugin declaring compaction_end retires on compaction_end"
    );
}

const BUILTIN_KINDS: [&str; 18] = [
    "amp",
    "antigravity",
    "claude",
    "codex",
    "copilot",
    "deepseek",
    "droid",
    "grok",
    "hermes",
    "kimi",
    "kiro",
    "minimax",
    "muse",
    "omp",
    "opencode",
    "pi",
    "qoder",
    "qwen",
];

const BUILTIN_BINS: [&str; 19] = [
    "agy", "amp", "claude", "codex", "copilot", "droid", "dsh", "dsh-tui", "grok", "hermes",
    "kimi", "kiro-cli", "mcode", "muse", "omp", "opencode", "pi", "qodercli", "qwen",
];

const TEST_PLUGINS: [(&str, &str); 2] = [
    (
        "testbot",
        "\"session_start\", \"turn_start\", \"turn_end\", \"context\"",
    ),
    ("minimalbot", "\"session_start\""),
];

/// An isolated `Env` with `testbot` and `minimalbot` manifests under `agents.d`
/// and two stub `PATH` directories: one carrying only the two plugin binaries,
/// and one carrying every built-in binary plus both plugins.
struct StubbedPluginEnv {
    env: Env,
    plugins_bin_dir: PathBuf,
    all_bin_dir: PathBuf,
}

impl StubbedPluginEnv {
    fn new() -> Self {
        let env = Env::new();
        env.record(&env.project_root);
        for (kind, emits) in TEST_PLUGINS {
            let dir = env.rimz_home().join("agents.d").join(kind);
            fs::create_dir_all(&dir).expect("create plugin dir");
            fs::write(dir.join("README.md"), "setup\n").expect("write setup doc");
            fs::write(
                dir.join("agent.toml"),
                format!(
                    "protocol = 1\nkind = \"{kind}\"\ndisplay-name = \"{kind}\"\nprocess-names = [\"{kind}\"]\nemits = [{emits}]\nsetup-doc = \"README.md\"\n"
                ),
            )
            .expect("write plugin manifest");
        }

        let plugins_bin_dir = env.home_root.join("plugin-stubs");
        let all_bin_dir = env.home_root.join("all-stubs");
        fs::create_dir_all(&plugins_bin_dir).expect("create plugin stub bin dir");
        fs::create_dir_all(&all_bin_dir).expect("create all stub bin dir");
        for (kind, _) in TEST_PLUGINS {
            install_version_stub(&plugins_bin_dir, kind);
            install_version_stub(&all_bin_dir, kind);
        }
        for bin in BUILTIN_BINS {
            install_version_stub(&all_bin_dir, bin);
        }
        Self {
            env,
            plugins_bin_dir,
            all_bin_dir,
        }
    }

    fn self_managed_reason(&self, kind: &str) -> String {
        let setup_doc = self
            .env
            .rimz_home()
            .join("agents.d")
            .join(kind)
            .join("README.md");
        format!("hook wiring is self-managed; see {}", setup_doc.display())
    }

    #[track_caller]
    fn assert_plugins_loaded(&self) {
        for (kind, _) in TEST_PLUGINS {
            let expected = self.self_managed_reason(kind);
            let output = self
                .env
                .rimz()
                .env("PATH", &self.plugins_bin_dir)
                .args(["hooks", "install", "--dry-run", kind])
                .bounded_output()
                .expect("run targeted dry-run for plugin");
            assert!(
                !output.status.success(),
                "targeted dry-run for {kind} unexpectedly succeeded"
            );
            let stderr = String::from_utf8_lossy(&output.stderr);
            assert!(
                stderr.contains(&expected),
                "plugin {kind} manifest did not load with setup-doc refusal ({expected:?}): {stderr}"
            );
            assert!(
                !stderr.contains("not implemented for this adapter"),
                "plugin {kind} kept generic refusal: {stderr}"
            );
        }
    }
}

fn install_version_stub(dir: &std::path::Path, name: &str) {
    use std::os::unix::fs::PermissionsExt as _;

    let path = dir.join(name);
    fs::write(&path, "#!/bin/sh\necho 99.0.0\n").expect("write stub");
    let mut perms = fs::metadata(&path).expect("stub metadata").permissions();
    perms.set_mode(0o755);
    fs::set_permissions(&path, perms).expect("chmod stub");
}

#[test]
fn hooks_install_dry_run_detects_every_builtin_and_skips_plugins() {
    let fixture = StubbedPluginEnv::new();

    // Positive proof in the same Env that both plugin manifests loaded before
    // asserting the negative dry-run skips below.
    fixture.assert_plugins_loaded();

    // Only plugin executables on PATH: detected_installable_adapters finds them
    // via locate_binary and skips both as self-managed.
    let plugins_only = fixture
        .env
        .rimz()
        .env("PATH", &fixture.plugins_bin_dir)
        .args(["hooks", "install", "--dry-run"])
        .bounded_output()
        .expect("run dry-run with only plugin binaries");
    assert!(
        !plugins_only.status.success(),
        "plugin-only PATH must detect no installable adapters"
    );
    let stderr = String::from_utf8_lossy(&plugins_only.stderr);
    assert!(
        stderr.contains("no supported coding agents detected on PATH"),
        "unexpected stderr: {stderr}"
    );

    // Every built-in binary plus both plugin binaries on PATH: all 18 built-ins
    // are previewed, and both plugins are skipped.
    let all = fixture
        .env
        .rimz()
        .env("PATH", &fixture.all_bin_dir)
        .args(["hooks", "install", "--dry-run"])
        .bounded_output()
        .expect("run dry-run with all built-in and plugin binaries");
    assert!(
        all.status.success(),
        "all-builtins dry-run failed:\nstdout: {}\nstderr: {}",
        String::from_utf8_lossy(&all.stdout),
        String::from_utf8_lossy(&all.stderr)
    );
    let stdout = String::from_utf8_lossy(&all.stdout);
    let previewed: Vec<&str> = BUILTIN_KINDS
        .into_iter()
        .filter(|kind| {
            stdout
                .lines()
                .any(|line| line.starts_with(&format!("  {kind} ")))
        })
        .collect();
    assert_eq!(
        previewed, BUILTIN_KINDS,
        "missing built-ins in dry-run stdout:\n{stdout}"
    );
    for (plugin, _) in TEST_PLUGINS {
        assert!(
            !stdout
                .lines()
                .any(|line| line.starts_with(&format!("  {plugin} "))),
            "plugin {plugin} must not be previewed:\n{stdout}"
        );
    }
}

/// Unwrap one hanging-indented report or review row (`prefix` followed by
/// continuation lines indented to `prefix.len()` spaces).
fn unwrap_indented_row(output: &str, prefix: &str) -> Option<String> {
    let indent = " ".repeat(prefix.len());
    let mut lines = output.lines();
    let first = lines.find_map(|line| line.strip_prefix(prefix))?;
    let mut parts = vec![first.trim()];
    for line in lines {
        let Some(rest) = line.strip_prefix(&indent) else {
            break;
        };
        let trimmed = rest.trim();
        if trimmed.is_empty() {
            break;
        }
        parts.push(trimmed);
    }
    Some(parts.join(" "))
}

#[test]
fn doctor_hooks_pin_every_builtin_and_plugins() {
    let fixture = StubbedPluginEnv::new();
    let output = fixture
        .env
        .rimz()
        .env("PATH", &fixture.all_bin_dir)
        .args(["doctor", "--json"])
        .bounded_output()
        .expect("run rimz doctor --json");
    assert!(
        output.status.success(),
        "rimz doctor --json failed:\nstdout: {}\nstderr: {}",
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    );
    let report: Value = serde_json::from_slice(&output.stdout).expect("doctor json");

    let mut plugins: Vec<_> = report["plugins"]
        .as_array()
        .expect("doctor plugins array")
        .iter()
        .map(|row| {
            (
                row["kind"].as_str().expect("plugin kind").to_owned(),
                row["valid"].as_bool().expect("plugin valid"),
            )
        })
        .collect();
    plugins.sort();
    assert_eq!(
        plugins,
        vec![
            ("minimalbot".to_owned(), true),
            ("testbot".to_owned(), true),
        ],
        "both plugin manifests must load cleanly in doctor:\n{report}"
    );

    let hooks = report["hooks"].as_array().expect("doctor hooks array");
    let undetected: Vec<_> = hooks
        .iter()
        .filter(|row| row["detected"].as_bool() != Some(true))
        .collect();
    assert!(
        undetected.is_empty(),
        "isolated stub PATH must detect every adapter row; missed: {undetected:?}"
    );

    let mut actual: Vec<(String, Option<String>)> = hooks
        .iter()
        .map(|row| {
            let kind = row["kind"].as_str().expect("hook kind").to_owned();
            let unsupported = (row["status"]["state"].as_str() == Some("unsupported")).then(|| {
                row["status"]["reason"]
                    .as_str()
                    .expect("unsupported hook reason")
                    .to_owned()
            });
            (kind, unsupported)
        })
        .collect();
    actual.sort_by(|(a, _), (b, _)| a.cmp(b));

    let mut expected: Vec<(String, Option<String>)> = BUILTIN_KINDS
        .into_iter()
        .map(|kind| (kind.to_owned(), None))
        .chain(
            TEST_PLUGINS
                .into_iter()
                .map(|(kind, _)| (kind.to_owned(), Some(fixture.self_managed_reason(kind)))),
        )
        .collect();
    expected.sort_by(|(a, _), (b, _)| a.cmp(b));
    assert_eq!(actual, expected, "doctor hooks report:\n{report}");
}

#[test]
fn setup_pins_hook_install_for_every_builtin_and_plugins() {
    let fixture = StubbedPluginEnv::new();

    // Non-interactive `rimz setup` prints `agents` (all binary-detected kinds)
    // and the `lacks_hooks()` count line when any detected kind has
    // `hook_install == true`.
    let plugins_non_tty = fixture
        .env
        .rimz()
        .env("PATH", &fixture.plugins_bin_dir)
        .arg("setup")
        .bounded_output()
        .expect("run non-interactive setup with plugins only");
    assert!(
        plugins_non_tty.status.success(),
        "non-interactive setup (plugins only) failed:\nstderr: {}",
        String::from_utf8_lossy(&plugins_non_tty.stderr)
    );
    let plugins_stdout = String::from_utf8_lossy(&plugins_non_tty.stdout);
    assert!(
        plugins_stdout
            .contains("  agents       minimalbot, testbot found · 18 more supported: rimz doctor"),
        "plugins-only setup must report both plugins detected:\n{plugins_stdout}"
    );
    assert!(
        !plugins_stdout.contains("rimz hooks install"),
        "plugins-only setup must report zero agents lacking hooks:\n{plugins_stdout}"
    );

    let all_non_tty = fixture
        .env
        .rimz()
        .env("PATH", &fixture.all_bin_dir)
        .arg("setup")
        .bounded_output()
        .expect("run non-interactive setup with all stubs");
    assert!(
        all_non_tty.status.success(),
        "non-interactive setup (all stubs) failed:\nstderr: {}",
        String::from_utf8_lossy(&all_non_tty.stderr)
    );
    let all_stdout = String::from_utf8_lossy(&all_non_tty.stdout);
    let mut all_kinds: Vec<&str> = BUILTIN_KINDS
        .into_iter()
        .chain(TEST_PLUGINS.into_iter().map(|(kind, _)| kind))
        .collect();
    all_kinds.sort_unstable();
    assert_eq!(
        unwrap_indented_row(&all_stdout, "  agents       ").as_deref(),
        Some(format!("{} found", all_kinds.join(", ")).as_str()),
        "all-stubs setup must report every built-in and plugin detected:\n{all_stdout}"
    );
    assert!(
        all_stdout
            .contains("  rimz hooks install         install hooks for the 18 agents without them"),
        "all-stubs setup must count all 18 built-ins and neither plugin:\n{all_stdout}"
    );

    // `hooks_row(&detect_agents())` renders on the interactive review screen:
    // bootstrap config once so PTY `rimz setup` opens straight on the review
    // screen and exits on `q`.
    let bootstrap = fixture
        .env
        .rimz()
        .env("PATH", &fixture.plugins_bin_dir)
        .args(["setup", "--config-only"])
        .bounded_output()
        .expect("bootstrap config for PTY setup review");
    assert!(
        bootstrap.status.success(),
        "setup --config-only failed:\nstderr: {}",
        String::from_utf8_lossy(&bootstrap.stderr)
    );

    let plugins_pty =
        super::config::run_setup_pty(&fixture.env, "q\n", Some(&fixture.plugins_bin_dir), &[]);
    assert!(
        plugins_pty.contains("  agents       minimalbot, testbot found"),
        "PTY setup (plugins only) must report both plugins detected:\n{plugins_pty}"
    );
    assert!(
        plugins_pty.contains("  1  room keys"),
        "PTY setup (plugins only) must omit the hooks review row:\n{plugins_pty}"
    );
    assert!(
        !plugins_pty.contains("  1  hooks")
            && !plugins_pty.contains("need an install or refresh")
            && !plugins_pty.contains("needs an install or refresh"),
        "PTY setup (plugins only) must not print a hooks row:\n{plugins_pty}"
    );

    let all_pty =
        super::config::run_setup_pty(&fixture.env, "q\n", Some(&fixture.all_bin_dir), &[]);
    let expected_hooks_row = format!("{} need an install or refresh", BUILTIN_KINDS.join(", "));
    assert_eq!(
        unwrap_indented_row(&all_pty, "  1  hooks        ").as_deref(),
        Some(expected_hooks_row.as_str()),
        "PTY setup hooks row must name every built-in and neither plugin:\n{all_pty}"
    );
}
