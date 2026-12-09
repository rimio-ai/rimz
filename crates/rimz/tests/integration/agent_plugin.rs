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
coverage: 9 wired, 1 partial, 9 unsupported
lifecycle: 8 native, 1 derived, 2 absent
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
