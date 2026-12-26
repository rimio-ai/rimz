//! Shared language-server configuration and machine registry boundaries.

use crate::common::Env;
use assert_cmd::assert::OutputAssertExt;
use predicates::prelude::PredicateBooleanExt;
use rimz::config::{MachineConfig, effective};
use rimz::lsp::registry::{self, State, StopReason};
use serde_json::{Value, json};
use std::io::{BufRead, BufReader, Write};
use std::os::unix::net::UnixStream;
use std::path::Path;
use std::time::{Duration, Instant};

fn editor_broker(env: &Env, idle: &str) -> (std::process::Child, std::path::PathBuf) {
    editor_broker_modes(env, idle, &[])
}

fn editor_broker_modes(
    env: &Env,
    idle: &str,
    modes: &[&str],
) -> (std::process::Child, std::path::PathBuf) {
    let stub = crate::common::cargo_bin("lsp-server-stub", env!("CARGO_BIN_EXE_lsp-server-stub"));
    let mut command = vec![stub.to_string_lossy().into_owned()];
    command.extend(modes.iter().map(|mode| (*mode).to_owned()));
    editor_broker_config(
        env,
        idle,
        json!({"command":command,"extensions":["rs"],"root-markers":["Cargo.toml"],"memory-estimate":"1M"}),
    )
}

fn editor_broker_config(
    env: &Env,
    idle: &str,
    config: Value,
) -> (std::process::Child, std::path::PathBuf) {
    let config = serde_json::from_value(config).unwrap();
    let mut machine = MachineConfig::default();
    machine.lsp.servers.insert("rust".into(), config);
    std::fs::write(
        env.rimz_home().join("config.toml"),
        toml::to_string(&std::collections::BTreeMap::from([("lsp", &machine.lsp)])).unwrap(),
    )
    .unwrap();
    let config = machine.lsp.servers.remove("rust").unwrap();
    let request = rimz::lsp::admission::ServeRequest {
        root: env.project_root.canonicalize().unwrap(),
        project: env.project_root.clone(),
        server: "rust".into(),
        settings_hash: rimz::lsp::history::settings_hash(&config),
        config,
        policy: rimz::config::LspConfig {
            idle_timeout: idle.into(),
            reserve_percent: 0,
            reserve_min: "0".into(),
            ..Default::default()
        },
        eager: false,
    };
    spawn_test_broker(env, &request)
}

pub(super) fn editor_rpc(directory: &Path, value: Value) -> Value {
    let mut stream = UnixStream::connect(directory.join("sock")).unwrap();
    stream
        .set_read_timeout(Some(Duration::from_secs(40)))
        .unwrap();
    writeln!(stream, "{value}").unwrap();
    let mut line = String::new();
    BufReader::new(stream).read_line(&mut line).unwrap();
    serde_json::from_str(&line).unwrap()
}

fn patient_query(directory: &Path, name: &str) -> Value {
    let mut stream = UnixStream::connect(directory.join("sock")).unwrap();
    stream
        .set_read_timeout(Some(Duration::from_secs(40)))
        .unwrap();
    writeln!(
        stream,
        "{}",
        json!({"op":"query","method":"workspace/symbol","params":{"query":name},"wait_ms":35000})
    )
    .unwrap();
    let mut line = String::new();
    BufReader::new(stream).read_line(&mut line).unwrap();
    serde_json::from_str(&line).unwrap()
}

fn editor_query(directory: &Path, name: &str) -> Value {
    editor_rpc(
        directory,
        json!({"op":"query","method":"workspace/symbol","params":{"query":name},"wait_ms":4000}),
    )["result"]
        .clone()
}

#[test]
fn lsp_query_argument_mistakes_do_not_disable_the_server() {
    let env = Env::new();
    let (mut broker, directory) = editor_broker(&env, "20m");
    for targets in [vec!["work"], vec!["work", "other"]] {
        env.rimz()
            .args(["lsp", "def"])
            .args(targets)
            .args(["--server", "nope"])
            .assert()
            .code(2)
            .stdout("")
            .stderr(predicates::str::contains(
                "no language server named nope; configured: rust",
            ));
    }
    env.rimz()
        .args(["lsp", "show", "work", "--server", "nope"])
        .assert()
        .code(2)
        .stdout("")
        .stderr(predicates::str::contains(
            "no language server named nope; configured: rust",
        ));
    env.rimz()
        .args(["lsp", "def", "README.md::x", "missing"])
        .assert()
        .code(1)
        .stdout(
            predicates::str::contains(
                "no language server handles .md files (rust covers .rs); use grep for this target",
            )
            .and(predicates::str::contains("==> missing <==")),
        );
    assert_eq!(
        editor_rpc(&directory, json!({"op":"stop","reason":"checkout removed"}))["ok"],
        true
    );
    broker.wait().unwrap();
}

#[test]
fn lsp_columnless_position_always_reports_a_target_error() {
    let env = Env::new();
    std::fs::create_dir(env.project_root.join("src")).unwrap();
    std::fs::write(env.project_root.join("src/lib.rs"), "").unwrap();
    env.rimz()
        .args(["lsp", "def", "src/lib.rs:12"])
        .assert()
        .code(1)
        .stderr(predicates::str::contains(
            "src/lib.rs:12 has no column; use path:line:col with 1-based line and column, or path:line:name",
        ));
}

#[test]
fn lsp_columnless_position_names_the_item_from_its_outline() {
    let env = Env::new();
    std::fs::write(
        env.project_root.join("show.rs"),
        "// fixture\nstruct Parent;\n\nfn child() {}\n",
    )
    .unwrap();
    let (mut broker, directory) = editor_broker(&env, "20m");
    env.rimz()
        .args(["lsp", "def", "show.rs:4"])
        .assert()
        .code(1)
        .stderr(predicates::str::contains(
            "show.rs:4 has no column; line 4 names method child at show.rs:4:4",
        ));
    env.rimz()
        .args(["lsp", "def", "show.rs:3"])
        .assert()
        .code(1)
        .stderr(predicates::str::contains(
            "show.rs:3 has no column; use path:line:col with 1-based line and column, or path:line:name",
        ));
    assert_eq!(
        editor_rpc(&directory, json!({"op":"stop","reason":"checkout removed"}))["ok"],
        true
    );
    broker.wait().unwrap();
}

#[test]
fn lsp_queries_checks_and_show_explain_multiple_servers() {
    let env = Env::new();
    assert!(
        std::process::Command::new("git")
            .current_dir(&env.project_root)
            .args(["init", "-q"])
            .status()
            .unwrap()
            .success()
    );
    std::fs::write(env.project_root.join("show.rs"), "struct Parent;\n").unwrap();
    std::fs::write(env.project_root.join("notes.md"), "`show.rs::Parent`\n").unwrap();
    let (mut rust, rust_dir) = editor_broker(&env, "20m");
    let mut machine: MachineConfig =
        toml::from_str(&std::fs::read_to_string(env.rimz_home().join("config.toml")).unwrap())
            .unwrap();
    let config = machine.lsp.servers["rust"].clone();
    machine.lsp.servers.insert("other".into(), config.clone());
    std::fs::write(
        env.rimz_home().join("config.toml"),
        toml::to_string(&std::collections::BTreeMap::from([("lsp", &machine.lsp)])).unwrap(),
    )
    .unwrap();
    let (mut other, other_dir) = spawn_test_broker(
        &env,
        &rimz::lsp::admission::ServeRequest {
            root: env.project_root.canonicalize().unwrap(),
            project: env.project_root.clone(),
            server: "other".into(),
            settings_hash: rimz::lsp::history::settings_hash(&config),
            config,
            policy: machine.lsp,
            eager: false,
        },
    );
    let root = env.project_root.canonicalize().unwrap();
    let expected_with_hint = format!(
        "multiple language servers for {}: other, rust; choose --server NAME",
        root.display()
    );
    let expected_check = format!(
        "multiple language servers for {}: other, rust",
        root.display()
    );
    env.rimz()
        .args(["lsp", "def", "show.rs::Parent"])
        .assert()
        .code(1)
        .stderr(predicates::str::contains(&expected_with_hint));
    env.rimz()
        .args(["lsp", "check", "notes.md"])
        .assert()
        .code(1)
        .stderr(
            predicates::str::contains(&expected_check)
                .and(predicates::str::contains("--server").not()),
        );
    env.rimz()
        .args(["lsp", "show", "show.rs::Parent"])
        .assert()
        .code(1)
        .stdout(predicates::str::contains(&expected_with_hint));
    for (broker, directory) in [(&mut rust, rust_dir), (&mut other, other_dir)] {
        assert_eq!(
            editor_rpc(&directory, json!({"op":"stop","reason":"checkout removed"}))["ok"],
            true
        );
        broker.wait().unwrap();
    }
}

#[test]
fn lsp_recycles_after_an_in_flight_agent_query_finishes() {
    assert_recycles_after_request(false);
}

#[test]
fn lsp_recycles_after_an_outstanding_editor_request_finishes() {
    assert_recycles_after_request(true);
}

fn assert_recycles_after_request(with_editor: bool) {
    let env = Env::new();
    let request = rimz::lsp::admission::ServeRequest {
        root: env.project_root.canonicalize().unwrap(),
        project: env.project_root.clone(),
        server: "rust".into(),
        settings_hash: "recycle-test".into(),
        config: serde_json::from_value(json!({
            "command": [crate::common::cargo_bin("lsp-server-stub", env!("CARGO_BIN_EXE_lsp-server-stub"))],
            "extensions": ["rs"], "root-markers": ["Cargo.toml"], "memory-estimate": "1M"
        })).unwrap(),
        policy: serde_json::from_value(json!({
            "reserve-percent": 0, "reserve-min": "0", "recycle-min": "0"
        })).unwrap(),
        eager: false,
    };
    let (mut broker, directory) = spawn_test_broker(&env, &request);
    let mut editor = with_editor.then(|| {
        let mut editor = Editor::attach(&directory, "recycle-editor");
        editor.ready();
        editor
    });
    let result = if let Some(editor) = &mut editor {
        // An agent's readiness wait also ensures the editor growth cannot inflate the baseline.
        assert_eq!(editor_query(&directory, "x")[0]["name"], "x");
        editor
            .0
            .get_mut()
            .set_read_timeout(Some(Duration::from_secs(40)))
            .unwrap();
        editor.send(json!({"jsonrpc":"2.0","id":1,"method":"workspace/symbol","params":{"query":"grow-and-hold"}}));
        loop {
            let frame = rimz::lsp::protocol::read_frame(&mut editor.0).unwrap();
            assert_ne!(frame["method"], "window/showMessage", "{frame}");
            if frame["id"] == 1 {
                assert!(
                    frame.get("error").is_none(),
                    "outstanding request was cancelled: {frame}"
                );
                break frame["result"].clone();
            }
        }
    } else {
        let reply = patient_query(&directory, "grow-and-hold");
        assert!(
            reply.get("error").is_none(),
            "in-flight query was cancelled: {reply}"
        );
        reply["result"].clone()
    };
    assert_eq!(result[0]["name"], "grown");
    let deadline = Instant::now() + Duration::from_secs(15);
    let missed = "over-ceiling ready server must recycle and answer the next request";
    if let Some(editor) = &mut editor {
        // Housekeeping skips a recycle while any request is outstanding, so a request sent
        // before the pushed warning could cover every 5 s sample in the window.
        loop {
            let remaining = deadline.saturating_duration_since(Instant::now());
            assert!(!remaining.is_zero(), "{missed}");
            editor
                .0
                .get_mut()
                .set_read_timeout(Some(remaining))
                .unwrap();
            let frame = match rimz::lsp::protocol::read_frame(&mut editor.0) {
                Err(rimz::lsp::LspErr::Io(error))
                    if matches!(
                        error.kind(),
                        std::io::ErrorKind::WouldBlock | std::io::ErrorKind::TimedOut
                    ) =>
                {
                    panic!("{missed}")
                }
                frame => frame.unwrap(),
            };
            assert_ne!(frame["method"], "window/showMessage", "{frame}");
            assert!(
                frame.get("error").is_none(),
                "editor frame before the recycle failed: {frame}"
            );
            if frame["method"] == "experimental/serverStatus"
                && frame["params"]["health"] == "warning"
            {
                assert_eq!(
                    frame["params"]["message"],
                    "language server rust stopped: recycled; the next request restarts it"
                );
                break;
            }
        }
        editor
            .0
            .get_mut()
            .set_read_timeout(Some(Duration::from_secs(40)))
            .unwrap();
        editor.send(
            json!({"jsonrpc":"2.0","id":2,"method":"workspace/symbol","params":{"query":"x"}}),
        );
        loop {
            let frame = rimz::lsp::protocol::read_frame(&mut editor.0).unwrap();
            assert_ne!(frame["method"], "window/showMessage", "{frame}");
            assert!(
                frame.get("error").is_none(),
                "request across recycle failed: {frame}"
            );
            if frame["id"] == 2 {
                assert_eq!(frame["result"][0]["name"], "x");
                break;
            }
        }
    } else {
        while editor_rpc(&directory, json!({"op":"status"}))["state"]["dormant"]["reason"]
            != "recycled"
        {
            assert!(Instant::now() < deadline, "{missed}");
            std::thread::sleep(Duration::from_millis(20));
        }
    }
    let reply = patient_query(&directory, "x");
    assert!(
        reply.get("error").is_none(),
        "query after recycle failed: {reply}"
    );
    assert_eq!(reply["result"][0]["name"], "x");
    // `serve_inner` writes the stop record before it starts the next lifetime, so once a
    // restarted server has answered, the history holds the recycle.
    let history = std::fs::read_to_string(env.rimz_home().join("lsp-history.jsonl")).unwrap();
    let last: Value = serde_json::from_str(history.lines().last().unwrap()).unwrap();
    assert_eq!(last["reason"], "recycled");
    let records = lsp_records(&env, "recycled");
    assert_eq!(records.len(), 1, "one diagnostic per recycle: {records:?}");
    let details = &records[0]["details"];
    let keys: std::collections::BTreeSet<&str> = details
        .as_object()
        .unwrap()
        .keys()
        .map(String::as_str)
        .collect();
    assert_eq!(
        keys,
        std::collections::BTreeSet::from(["ceiling_kb", "ready_footprint_kb", "rss_kb", "swap_kb"])
    );
    let ceiling = details["ceiling_kb"].as_u64().unwrap();
    assert!(details["rss_kb"].as_u64().unwrap() + details["swap_kb"].as_u64().unwrap() > ceiling);
    assert_eq!(ceiling, 2 * details["ready_footprint_kb"].as_u64().unwrap());
    assert_eq!(
        editor_rpc(&directory, json!({"op":"status"}))["restarts"],
        1
    );
    assert_eq!(
        editor_rpc(&directory, json!({"op":"stop","reason":"checkout removed"}))["ok"],
        true
    );
    assert!(broker.wait().unwrap().success());
}

#[test]
fn lsp_idle_broker_blocks_when_dormant_and_ready() {
    use std::io::Read;
    use std::os::unix::net::UnixListener;

    let env = Env::new();
    let counter = env.runtime_root.join("broker-ticks.sock");
    let listener = UnixListener::bind(&counter).unwrap();
    let request = rimz::lsp::admission::ServeRequest {
        root: env.project_root.canonicalize().unwrap(),
        project: env.project_root.clone(),
        server: "rust".into(),
        settings_hash: "idle-waits".into(),
        config: serde_json::from_value(json!({
            "command": [crate::common::cargo_bin("lsp-server-stub", env!("CARGO_BIN_EXE_lsp-server-stub"))],
            "extensions": ["rs"], "root-markers": ["Cargo.toml"], "memory-estimate": "1M"
        })).unwrap(),
        policy: rimz::config::LspConfig {
            reserve_percent: 0, reserve_min: "0".into(), ..Default::default()
        },
        eager: false,
    };
    let directory = env
        .runtime_root
        .join("rimz/lsp")
        .join(rimz::lsp::registry::key(&request.root, "rust").unwrap());
    let mut broker = env
        .rimz()
        .args([
            "lsp",
            "serve",
            "--request",
            &serde_json::to_string(&request).unwrap(),
        ])
        .env("RIMZ_TEST_LSP_BROKER_TICKS", &counter)
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .spawn()
        .unwrap();
    let (mut ticks, _) = listener.accept().unwrap();
    assert!(
        editor_rpc(&directory, json!({"op":"status"}))["state"]
            .get("dormant")
            .is_some()
    );
    let mut quiet_counts = || {
        ticks.set_nonblocking(true).unwrap();
        while ticks.read(&mut [0; 1024]).is_ok_and(|count| count > 0) {}
        ticks.set_nonblocking(false).unwrap();
        let deadline = Instant::now() + Duration::from_millis(350);
        let (mut accepts, mut wakes) = (0, 0);
        while let Some(remaining) = deadline.checked_duration_since(Instant::now()) {
            ticks.set_read_timeout(Some(remaining)).unwrap();
            let mut bytes = [0; 1024];
            match ticks.read(&mut bytes) {
                Ok(0) => panic!("broker counter closed"),
                Ok(count) => {
                    accepts += bytes[..count].iter().filter(|&&b| b == b'A').count();
                    wakes += bytes[..count].iter().filter(|&&b| b == b'W').count();
                }
                Err(error)
                    if matches!(
                        error.kind(),
                        std::io::ErrorKind::WouldBlock | std::io::ErrorKind::TimedOut
                    ) =>
                {
                    break;
                }
                Err(error) => panic!("broker counter: {error}"),
            }
        }
        (accepts, wakes)
    };
    let dormant = quiet_counts();
    let started = Instant::now();
    let result = editor_query(&directory, "symbol");
    let ready_in = started.elapsed();
    let ready = quiet_counts();
    assert!(broker.try_wait().unwrap().is_none());
    assert_eq!(
        editor_rpc(
            &directory,
            json!({"op":"stop", "reason":"checkout removed"})
        )["ok"],
        true
    );
    assert!(broker.wait().unwrap().success());
    assert_eq!(result, json!([]));
    assert!(
        ready_in < Duration::from_secs(4),
        "readiness took {ready_in:?}"
    );
    assert!(
        dormant.0 == 0 && dormant.1 <= 1,
        "dormant broker polled: {dormant:?}"
    );
    assert!(
        ready.0 == 0 && ready.1 <= 1,
        "ready broker polled: {ready:?}"
    );
}

fn assert_unregistered_server(env: &Env, checkout: &Path, server: &str) {
    env.rimz()
        .arg("--root")
        .arg(&env.project_root)
        .args(["lsp", "status"])
        .arg(checkout)
        .args(["--server", server])
        .assert()
        .code(3)
        .stderr(predicates::str::contains(format!(
            "no language server for {} (not running); use grep",
            checkout.display()
        )));
    env.rimz()
        .arg("--root")
        .arg(&env.project_root)
        .args(["lsp", "stop"])
        .arg(checkout)
        .args(["--server", server])
        .assert()
        .success()
        .stdout(format!(
            "nothing to stop: no language server registered for {}\n",
            checkout.display()
        ));
}

#[test]
fn lsp_status_and_stop_accept_configured_servers_without_registry_rows() {
    let env = Env::new();
    let checkout = env.home_root.join("other-project");
    env.write_config(&checkout, "[lsp.servers.rust]\ncommand = ['/bin/true']\nextensions = ['rs']\nroot-markers = ['Cargo.toml']\n");
    env.rimz()
        .current_dir(&checkout)
        .args(["trust", "grant"])
        .assert()
        .success();
    assert_unregistered_server(&env, &checkout, "rust");
}

#[test]
fn lsp_status_and_stop_accept_untrusted_servers_without_registry_rows() {
    let env = Env::new();
    env.write_config(&env.project_root, "[lsp.servers.rust]\ncommand = ['/bin/true']\nextensions = ['rs']\nroot-markers = ['Cargo.toml']\n");
    assert_unregistered_server(&env, &env.project_root, "rust");
}

#[test]
fn lsp_status_and_stop_skip_name_checks_when_configuration_is_unreadable() {
    for failure in [
        "malformed project",
        "unreadable project",
        "malformed machine",
    ] {
        let env = Env::new();
        match failure {
            "malformed project" => env.write_config(&env.project_root, "not valid = ["),
            "unreadable project" => {
                std::fs::create_dir_all(env.project_root.join(".rimz/config.toml")).unwrap();
            }
            _ => {
                std::fs::write(env.rimz_home().join("config.toml"), "not valid = [").unwrap();
            }
        }
        assert_unregistered_server(&env, &env.project_root, "rust");
    }
}

#[test]
fn lsp_status_and_stop_select_one_lazy_server() {
    let env = Env::new();
    let root = env.project_root.canonicalize().unwrap();
    let config: rimz::config::LspServerConfig = serde_json::from_value(json!({
        "command": [crate::common::cargo_bin("lsp-server-stub", env!("CARGO_BIN_EXE_lsp-server-stub"))],
        "extensions": ["rs"], "root-markers": ["Cargo.toml"], "memory-estimate": "1M"
    }))
    .unwrap();
    let mut machine = MachineConfig::default();
    machine.lsp.reserve_percent = 0;
    machine.lsp.reserve_min = "0".into();
    for server in ["python", "rust"] {
        machine.lsp.servers.insert(server.into(), config.clone());
    }
    std::fs::create_dir_all(env.rimz_home()).unwrap();
    std::fs::write(
        env.rimz_home().join("config.toml"),
        toml::to_string(&std::collections::BTreeMap::from([("lsp", &machine.lsp)])).unwrap(),
    )
    .unwrap();
    let mut brokers = Vec::new();
    for server in ["python", "rust"] {
        let request = rimz::lsp::admission::ServeRequest {
            root: root.clone(),
            project: env.project_root.clone(),
            server: server.into(),
            settings_hash: rimz::lsp::history::settings_hash(&config),
            config: config.clone(),
            policy: machine.lsp.clone(),
            eager: false,
        };
        brokers.push(spawn_test_broker(&env, &request));
    }
    for verb in ["status", "stop"] {
        env.rimz()
            .args(["lsp", verb])
            .assert()
            .code(1)
            .stderr(predicates::str::contains(format!(
                "multiple language servers for {}: python, rust; choose --server NAME",
                root.display()
            )));
    }
    env.rimz()
        .args(["lsp", "status", "--server", "python"])
        .assert()
        .success()
        .stdout(predicates::str::contains("not started"));
    for verb in ["status", "stop"] {
        env.rimz()
            .args(["lsp", verb, "--server", "go"])
            .assert()
            .code(2)
            .stderr(predicates::str::contains(
                "no language server named go; configured: python, rust",
            ));
        env.rimz()
            .args(["lsp", verb, "missing-checkout"])
            .assert()
            .code(2)
            .stderr(predicates::str::contains("missing-checkout"));
    }
    env.rimz()
        .args(["lsp", "stop", "--server", "python"])
        .assert()
        .success()
        .stdout(format!(
            "nothing to stop: python for {} holds no memory (not started)\n",
            root.display()
        ));
    // Inspection and stopping must not depend on project configuration parsing.
    std::fs::create_dir_all(root.join(".rimz")).unwrap();
    std::fs::write(root.join(".rimz/config.toml"), "not valid = [").unwrap();
    for verb in ["status", "stop"] {
        env.rimz()
            .args(["lsp", verb, "--server", "python"])
            .assert()
            .success();
    }
    for (_, directory) in &brokers {
        std::fs::rename(directory.join("sock"), directory.join("held-sock")).unwrap();
    }
    env.rimz()
        .args(["lsp", "stop", "--all"])
        .assert()
        .code(1)
        .stdout("")
        .stderr(
            predicates::str::contains(format!("python ({})", root.display())).and(
                predicates::str::contains(format!("rust ({})", root.display())),
            ),
        );
    for (_, directory) in &brokers {
        std::fs::rename(directory.join("held-sock"), directory.join("sock")).unwrap();
    }
    for (mut broker, directory) in brokers {
        assert_eq!(
            editor_rpc(
                &directory,
                json!({"op":"stop", "reason":"checkout removed"})
            )["ok"],
            true
        );
        broker.wait().unwrap();
    }
}

#[test]
fn lsp_query_usage_counts_targets_in_the_participant_room() {
    let env = Env::new();
    let root = env.project_root.canonicalize().unwrap();
    let pinned = env.home_root.join("pinned-room");
    for project in [&root, &pinned] {
        assert!(
            std::process::Command::new("git")
                .args(["init", "-q"])
                .arg(project)
                .status()
                .unwrap()
                .success()
        );
    }
    env.record(&root);
    std::fs::write(root.join("work.rs"), "fn work() {}\n").unwrap();
    let (mut broker, directory, _) = start_stub_broker(&env, root.clone());
    let real_git = which::which("git").unwrap();
    let shim = env.home_root.join("counting-git");
    let resolutions = env.home_root.join("git-resolutions");
    crate::common::write_path_shim(
        &shim,
        "git",
        r#"
case " $* " in
    *' rev-parse --show-toplevel --git-common-dir --abbrev-ref HEAD '*)
        printf 'resolve\n' >> "$RIMZ_TEST_GIT_LOG"
        ;;
esac
exec "$RIMZ_TEST_REAL_GIT" "$@"
"#,
    );
    // The usage room adds no second workspace resolution, pinned or not.
    let resolving_once = |command: &mut std::process::Command| {
        std::fs::write(&resolutions, "").unwrap();
        let output = command
            .env("PATH", crate::common::path_with_front(&shim))
            .env("RIMZ_TEST_REAL_GIT", &real_git)
            .env("RIMZ_TEST_GIT_LOG", &resolutions)
            .output()
            .unwrap();
        assert!(output.status.success(), "{output:?}");
        let resolutions = std::fs::read_to_string(&resolutions).unwrap();
        assert_eq!(resolutions, "resolve\n", "{command:?}");
        output
    };
    resolving_once(
        env.rimz()
            .args(["lsp", "def", "work.rs:1:1", "work.rs:1:1", "--json"]),
    );
    let usage = rimz::lsp::usage::Log::new(&env.state_path_for(&root));
    assert_eq!(usage.read().total.answered, 2);
    for args in [
        vec!["lsp", "list", "--json"],
        vec!["lsp", "list", "--all", "--json"],
    ] {
        let output = resolving_once(env.rimz().args(args));
        let rows: Vec<Value> = serde_json::from_slice(&output.stdout).unwrap();
        assert_eq!(rows.len(), 1);
        assert_eq!(rows[0]["queries"], json!({"answered":2,"failed":0}));
        let entries: Vec<rimz::lsp::registry::Entry> =
            serde_json::from_slice(&output.stdout).unwrap();
        assert_eq!(entries[0].root, root);
    }
    let output = env
        .rimz()
        .args(["lsp", "status", "--json"])
        .output()
        .unwrap();
    assert!(output.status.success(), "{output:?}");
    let status: Value = serde_json::from_slice(&output.stdout).unwrap();
    assert_eq!(status["queries"], json!({"answered":2,"failed":0}));
    let _: rimz::lsp::registry::Entry = serde_json::from_slice(&output.stdout).unwrap();
    for args in [
        vec!["lsp", "def", "work.py:1:1"],
        vec!["lsp", "def", "work.rs:1"],
    ] {
        env.rimz().args(args).assert().code(1);
    }
    env.rimz()
        .args(["lsp", "def", "work.rs:1:1", "--server", "unknown"])
        .assert()
        .code(2);
    assert_eq!(usage.read().total.answered, 2);
    assert_eq!(usage.read().total.failed, 0);

    env.record(&pinned);
    resolving_once(
        env.rimz()
            .env(rimz::workspace::ENV_PROJECT_ROOT, &pinned)
            .env(
                rimz::workspace::ENV_WORKSPACE_ID,
                rimz::ids::WorkspaceId::from_project_root(&pinned).to_string(),
            )
            .args(["lsp", "def", "work.rs:1:1", "--json"]),
    );
    assert_eq!(usage.read().total.answered, 2);
    assert_eq!(
        rimz::lsp::usage::Log::new(&env.state_path_for(&pinned))
            .read()
            .total
            .answered,
        1
    );
    for verb in ["list", "status"] {
        let output = env
            .rimz()
            .env(rimz::workspace::ENV_PROJECT_ROOT, &pinned)
            .env(
                rimz::workspace::ENV_WORKSPACE_ID,
                rimz::ids::WorkspaceId::from_project_root(&pinned).to_string(),
            )
            .args(["lsp", verb, "--json"])
            .output()
            .unwrap();
        assert!(output.status.success(), "{output:?}");
        let value: Value = serde_json::from_slice(&output.stdout).unwrap();
        let row = if verb == "list" { &value[0] } else { &value };
        assert_eq!(row["queries"], json!({"answered":1,"failed":0}));
    }

    editor_rpc(&directory, json!({"op":"stop", "reason":"stopped by hand"}));
    env.rimz()
        .args(["lsp", "def", "work.rs:1:1", "--json"])
        .assert()
        .success();
    assert_eq!(usage.read().total.answered, 3);
    editor_rpc(
        &directory,
        json!({"op":"stop", "reason":"checkout removed"}),
    );
    broker.wait().unwrap();
    env.rimz()
        .args(["lsp", "list", "--json"])
        .assert()
        .success();
    assert_eq!(usage.read().total.answered, 3);
    env.rimz().args(["lsp", "list"]).assert().success().stdout(
        predicates::str::contains("0 running; 3 queries").and(predicates::str::contains(
            "no language server registered in this room",
        )),
    );
}

#[test]
fn lsp_usage_never_creates_a_room_or_changes_a_query_when_unwritable() {
    let env = Env::new();
    let root = env.project_root.canonicalize().unwrap();
    std::fs::write(root.join("work.rs"), "fn work() {}\n").unwrap();
    let (mut broker, directory, _) = start_stub_broker(&env, root.clone());
    let before = env
        .rimz()
        .args(["lsp", "def", "work.rs:1:1", "--json"])
        .output()
        .unwrap();
    assert!(before.status.success(), "{before:?}");
    assert!(!env.rimz_home().join("ws").exists());
    env.record(&root);
    std::fs::create_dir_all(
        env.state_path_for(&root)
            .root
            .join("records/lsp-usage.jsonl"),
    )
    .unwrap();
    let after = env
        .rimz()
        .args(["lsp", "def", "work.rs:1:1", "--json"])
        .output()
        .unwrap();
    assert_eq!(before.status.code(), after.status.code());
    assert_eq!(before.stdout, after.stdout);
    assert_eq!(before.stderr, after.stderr);
    editor_rpc(
        &directory,
        json!({"op":"stop", "reason":"checkout removed"}),
    );
    broker.wait().unwrap();
}

#[test]
fn lsp_list_and_stop_all_stay_in_the_room() {
    let env = Env::new();
    let root = env.project_root.canonicalize().unwrap();
    let other = env.home_root.join("other-project");
    std::fs::create_dir(&other).unwrap();
    for repo in [&root, &other] {
        assert!(
            std::process::Command::new("git")
                .args(["init", "-q"])
                .current_dir(repo)
                .status()
                .unwrap()
                .success()
        );
    }
    let (mut own_broker, own_dir, mut request) = start_stub_broker(&env, root.clone());
    request.root = other.clone();
    request.project = other.clone();
    let (mut other_broker, other_dir) = spawn_test_broker(&env, &request);
    for verb in ["status", "stop"] {
        env.rimz()
            .args(["lsp", verb, "--server", "go"])
            .assert()
            .code(2)
            .stderr(predicates::str::contains(
                "no language server named go; configured: rust",
            ));
    }
    env.rimz().args(["lsp", "list"]).assert().success().stdout(
        predicates::str::contains("0 running").and(predicates::str::contains(
            "1 not running: 1 not started; add --all to list them",
        )),
    );
    for args in [
        vec!["lsp", "list", "--json"],
        vec!["lsp", "list", "--all", "--json"],
    ] {
        let output = env.rimz().args(args).output().unwrap();
        assert!(output.status.success(), "{output:?}");
        let rows: Vec<rimz::lsp::registry::Entry> = serde_json::from_slice(&output.stdout).unwrap();
        assert_eq!(rows.len(), 1);
        assert_eq!(rows[0].root, root);
        let rows: Vec<Value> = serde_json::from_slice(&output.stdout).unwrap();
        assert_eq!(rows[0]["queries"], json!({"answered":0,"failed":0}));
    }
    env.rimz()
        .args(["lsp", "list", "--all"])
        .assert()
        .success()
        .stdout(
            predicates::str::contains("#root")
                .and(predicates::str::contains("other-project").not()),
        );
    env.rimz()
        .args(["lsp", "stop", "--all"])
        .assert()
        .success()
        .stdout("nothing to stop: no language server in this room holds memory\n");
    for directory in [&own_dir, &other_dir] {
        assert!(
            !editor_query(directory, "work")
                .as_array()
                .unwrap()
                .is_empty()
        );
    }
    env.rimz()
        .args(["lsp", "stop", "--all"])
        .assert()
        .success()
        .stdout(format!("stopped rust ({})\n", root.display()));
    let own = editor_rpc(&own_dir, json!({"op":"status"}));
    let other_status = editor_rpc(&other_dir, json!({"op":"status"}));
    assert_eq!(own["state"]["dormant"]["reason"], "stopped by hand");
    assert_eq!(other_status["state"], "ready");
    let output = env.rimz().args(["lsp", "list"]).output().unwrap();
    assert!(output.status.success(), "{output:?}");
    let text = String::from_utf8(output.stdout).unwrap();
    assert!(
        text.contains("other room:")
            && text.contains("~/other-project (1 running); rimz --root ~/other-project lsp list"),
        "{text}"
    );
    for directory in [&own_dir, &other_dir] {
        editor_rpc(directory, json!({"op":"stop", "reason":"checkout removed"}));
    }
    own_broker.wait().unwrap();
    other_broker.wait().unwrap();
}

#[test]
fn lsp_stop_acknowledges_alarms_and_explains_empty_selections() {
    let env = Env::new();
    let root = env.project_root.canonicalize().unwrap();
    for args in [vec!["lsp", "stop"], vec!["lsp", "stop", "--all"]] {
        let expected = if args.len() == 2 {
            format!(
                "nothing to stop: no language server registered for {}\n",
                root.display()
            )
        } else {
            "nothing to stop: no language server registered in this room\n".into()
        };
        env.rimz().args(args).assert().success().stdout(expected);
    }
    env.rimz()
        .args(["lsp", "status"])
        .assert()
        .code(3)
        .stderr(predicates::str::contains(format!(
            "no language server for {} (not running); use grep",
            root.display()
        )));
    let (mut broker, directory) = editor_broker(&env, "20m");
    for reason in ["memory pressure", "crashed"] {
        assert!(
            !editor_query(&directory, "work")
                .as_array()
                .unwrap()
                .is_empty()
        );
        editor_rpc(&directory, json!({"op":"stop", "reason":reason}));
        let deadline = Instant::now() + Duration::from_secs(10);
        loop {
            // Hand stops acknowledge alarms only after lifetime teardown.
            let recorded = std::fs::read_to_string(env.rimz_home().join("lsp-history.jsonl"))
                .unwrap_or_default()
                .lines()
                .filter_map(|line| serde_json::from_str::<Value>(line).ok())
                .any(|record| record["reason"] == reason);
            let status = editor_rpc(&directory, json!({"op":"status"}));
            if recorded && status["state"]["dormant"]["reason"] == reason {
                let output = env.rimz().args(["lsp", "stop"]).output().unwrap();
                assert!(output.status.success(), "{output:?}");
                let text = String::from_utf8(output.stdout).unwrap();
                if text.starts_with("acknowledged ") {
                    assert_eq!(
                        text,
                        format!(
                            "acknowledged rust ({}), was dormant: {reason}\n",
                            root.display()
                        )
                    );
                    assert_eq!(
                        editor_rpc(&directory, json!({"op":"status"}))["state"]["dormant"]["reason"],
                        "stopped by hand"
                    );
                    break;
                }
                assert!(text.starts_with("nothing to stop:"), "{text}");
            }
            assert!(Instant::now() < deadline, "alarm acknowledgment deadline");
            std::thread::sleep(Duration::from_millis(20));
        }
    }
    editor_rpc(
        &directory,
        json!({"op":"stop", "reason":"checkout removed"}),
    );
    broker.wait().unwrap();
}

enum StatusReply {
    Entry(State),
    NotAnEntry,
    Closed,
}

fn scripted_lsp_stop(
    env: &Env,
    before: State,
    after: StatusReply,
    args: &[&str],
) -> (std::process::Output, Vec<String>) {
    use std::os::unix::net::UnixListener;
    use std::sync::atomic::{AtomicBool, Ordering};

    let root = env.project_root.canonicalize().unwrap();
    let pid = std::process::id();
    let entry = registry::Entry {
        kind: None,
        editor_check_on_save: None,
        root: root.clone(),
        project: Some(root),
        server: "rust".into(),
        nonce: "scripted-stop".into(),
        broker_pid: pid,
        broker_start_token: rimz::proc::process_start_token(pid).unwrap(),
        server_pid: None,
        server_start_token: None,
        state: before,
        started_at_ms: 0,
        ready_at_ms: None,
        estimate_bytes: 8000,
        settings_hash: "scripted-stop".into(),
        request_count: 0,
        last_request_at_ms: None,
        peak_rss_kb: 5,
        restarts: 0,
        last_crash: None,
        leases: Vec::new(),
        attached: Vec::new(),
    };
    let directory = env
        .runtime_root
        .join("rimz/lsp")
        .join(registry::key(&entry.root, &entry.server).unwrap());
    rimz::disk::atomic::write_temp_then_rename_cache(&directory.join("entry.json"), &entry)
        .unwrap();
    let listener = UnixListener::bind(directory.join("sock")).unwrap();
    listener.set_nonblocking(true).unwrap();
    let finished = AtomicBool::new(false);
    std::thread::scope(|scope| {
        let broker = scope.spawn(|| {
            let mut requests = Vec::new();
            while !finished.load(Ordering::Relaxed) {
                let mut stream = match listener.accept() {
                    Ok((stream, _)) => stream,
                    Err(error) if error.kind() == std::io::ErrorKind::WouldBlock => {
                        std::thread::sleep(Duration::from_millis(5));
                        continue;
                    }
                    Err(error) => panic!("scripted broker accept: {error}"),
                };
                stream
                    .set_read_timeout(Some(Duration::from_secs(2)))
                    .unwrap();
                let mut line = String::new();
                BufReader::new(stream.try_clone().unwrap())
                    .read_line(&mut line)
                    .unwrap();
                let request: Value = serde_json::from_str(&line).unwrap();
                let op = request["op"].as_str().unwrap();
                requests.push(op.to_owned());
                let response = match op {
                    "hello" => json!({"nonce": entry.nonce}),
                    "stop" => {
                        assert_eq!(request["reason"], "stopped by hand");
                        json!({"ok": true, "nonce": entry.nonce})
                    }
                    "status" => match &after {
                        StatusReply::Entry(state) => {
                            let mut current = entry.clone();
                            current.state = state.clone();
                            serde_json::to_value(current).unwrap()
                        }
                        StatusReply::NotAnEntry => json!({"nonce": entry.nonce}),
                        StatusReply::Closed => continue,
                    },
                    _ => panic!("unexpected scripted broker operation: {op}"),
                };
                writeln!(stream, "{response}").unwrap();
            }
            requests
        });
        let output = env.rimz().args(args).output();
        finished.store(true, Ordering::Relaxed);
        (output.unwrap(), broker.join().unwrap())
    })
}

#[test]
fn lsp_stop_fails_when_an_alarm_is_still_recorded() {
    for args in [
        vec!["lsp", "stop"],
        vec!["lsp", "stop", "--server", "rust"],
        vec!["lsp", "stop", "--all"],
    ] {
        let env = Env::new();
        let root = env.project_root.canonicalize().unwrap();
        let alarm = State::Dormant {
            reason: Some(StopReason::MemoryPressure),
            since_ms: 100,
        };
        let (output, requests) =
            scripted_lsp_stop(&env, alarm.clone(), StatusReply::Entry(alarm), &args);
        output.assert().code(1).stdout("").stderr(format!(
            "error: rust ({}): not acknowledged, still dormant: memory pressure while its broker finishes stopping the server (run rimz lsp stop again in a second)\n",
            root.display()
        ));
        assert_eq!(requests, ["hello", "stop", "status"]);
    }
}

#[test]
fn lsp_stop_fails_when_a_running_row_has_crashed() {
    let env = Env::new();
    let (output, requests) = scripted_lsp_stop(
        &env,
        State::Ready,
        StatusReply::Entry(State::Dormant {
            reason: Some(StopReason::Crashed),
            since_ms: 100,
        }),
        &["lsp", "stop"],
    );
    output
        .assert()
        .code(1)
        .stdout("")
        .stderr(predicates::str::contains(
            "not acknowledged, still dormant: crashed",
        ));
    assert_eq!(requests, ["hello", "stop", "status"]);
}

#[test]
fn lsp_stop_fails_when_a_non_alarm_row_has_crashed() {
    let env = Env::new();
    let (output, requests) = scripted_lsp_stop(
        &env,
        State::Dormant {
            reason: Some(StopReason::Idle),
            since_ms: 50,
        },
        StatusReply::Entry(State::Dormant {
            reason: Some(StopReason::Crashed),
            since_ms: 100,
        }),
        &["lsp", "stop"],
    );
    output
        .assert()
        .code(1)
        .stdout("")
        .stderr(predicates::str::contains(
            "not acknowledged, still dormant: crashed",
        ));
    assert_eq!(requests, ["hello", "stop", "status"]);
}

#[test]
fn lsp_stop_keeps_acknowledgment_when_status_is_unreadable() {
    for after in [StatusReply::NotAnEntry, StatusReply::Closed] {
        let env = Env::new();
        let root = env.project_root.canonicalize().unwrap();
        let (output, requests) = scripted_lsp_stop(
            &env,
            State::Dormant {
                reason: Some(StopReason::MemoryPressure),
                since_ms: 100,
            },
            after,
            &["lsp", "stop"],
        );
        output.assert().success().stdout(format!(
            "acknowledged rust ({}), was dormant: memory pressure\n",
            root.display()
        ));
        assert_eq!(requests, ["hello", "stop", "status"]);
    }
}

#[test]
fn lsp_server_arms_deliver_settings_capabilities_and_status() {
    for (kind, options, sections, answers) in [
        (
            "ty",
            json!({"diagnosticMode":"openFilesOnly"}),
            vec!["ty"],
            json!([null]),
        ),
        (
            "pyright",
            json!({"python":{"analysis":{"typeCheckingMode":"strict"}},"pyright":{"disableOrganizeImports":true}}),
            vec!["python", "pyright", "python.analysis", "absent"],
            json!([{"analysis":{"typeCheckingMode":"strict"}},{"disableOrganizeImports":true},{"typeCheckingMode":"strict"},null]),
        ),
        (
            "basedpyright",
            json!({"python":{"pythonPath":"python3"},"basedpyright":{"analysis":{"typeCheckingMode":"strict"}},"pyright":{"disableOrganizeImports":true}}),
            vec!["python", "basedpyright", "pyright"],
            json!([{"pythonPath":"python3"},{"analysis":{"typeCheckingMode":"strict"}},{"disableOrganizeImports":true}]),
        ),
        (
            "ruff",
            json!({"settings":{"lineLength":100}}),
            vec!["settings"],
            json!([{"lineLength":100}]),
        ),
        (
            "rust-analyzer",
            json!({"checkOnSave":false}),
            vec!["rust-analyzer", "rust-analyzer.checkOnSave", "absent"],
            json!([{"checkOnSave":false},false,null]),
        ),
    ] {
        let env = Env::new();
        let mut command = vec![
            crate::common::cargo_bin("lsp-server-stub", env!("CARGO_BIN_EXE_lsp-server-stub"))
                .to_string_lossy()
                .into_owned(),
        ];
        for section in sections {
            command.extend(["--configuration-section".into(), section.into()]);
        }
        let request = rimz::lsp::admission::ServeRequest {
            root: env.project_root.canonicalize().unwrap(), project: env.project_root.clone(), server: "python".into(), settings_hash: "arms-test".into(),
            config: serde_json::from_value(json!({"kind":kind,"command":command,"extensions":["py"],"root-markers":["pyproject.toml"],"init-options":options,"memory-estimate":"1M"})).unwrap(),
            policy: rimz::config::LspConfig { reserve_percent: 0, reserve_min: "0".into(), ..Default::default() }, eager: false,
        };
        let (mut broker, directory) = spawn_test_broker(&env, &request);
        let _editor = Editor::attach(&directory, "arms-test");
        let deadline = Instant::now() + Duration::from_secs(5);
        let requests = loop {
            let result = editor_query(&directory, "requests");
            if result["requests"]
                .as_array()
                .is_some_and(|frames| frames.iter().any(|f| f["id"] == "configuration"))
            {
                break result["requests"].as_array().unwrap().clone();
            }
            assert!(
                Instant::now() < deadline,
                "configuration response missing: {result}"
            );
            std::thread::sleep(Duration::from_millis(20));
        };
        let initialized = requests
            .iter()
            .find(|f| f["method"] == "initialize")
            .unwrap();
        assert_eq!(initialized["params"]["initializationOptions"], options);
        let experimental = &initialized["params"]["capabilities"]["experimental"];
        if kind == "rust-analyzer" {
            assert_eq!(
                experimental["commands"]["commands"],
                json!([
                    "rust-analyzer.runSingle",
                    "rust-analyzer.debugSingle",
                    "rust-analyzer.showReferences",
                    "rust-analyzer.gotoLocation",
                    "rust-analyzer.triggerParameterHints",
                    "rust-analyzer.rename"
                ])
            );
        } else {
            assert!(experimental.is_null(), "{kind}: {experimental}");
        }
        assert_eq!(
            requests
                .iter()
                .find(|f| f["id"] == "configuration")
                .unwrap()["result"],
            answers
        );
        let output = env
            .rimz()
            .args(["lsp", "status", "--server", "python", "--json"])
            .output()
            .unwrap();
        assert!(output.status.success());
        assert_eq!(
            serde_json::from_slice::<Value>(&output.stdout).unwrap()["kind"],
            kind
        );
        assert_eq!(
            editor_rpc(&directory, json!({"op":"stop","reason":"checkout removed"}))["ok"],
            true
        );
        broker.wait().unwrap();
    }
}

#[test]
fn lsp_editor_check_on_save_tracks_first_attach_last_detach_and_restart() {
    let env = Env::new();
    let stub = crate::common::cargo_bin("lsp-server-stub", env!("CARGO_BIN_EXE_lsp-server-stub"));
    let request = rimz::lsp::admission::ServeRequest {
        root: env.project_root.canonicalize().unwrap(),
        project: env.project_root.clone(),
        server: "rust".into(),
        settings_hash: "editor-checks".into(),
        config: serde_json::from_value(json!({"kind":"rust-analyzer","command":[stub,"--reload-configuration"],"extensions":["rs"],"root-markers":["Cargo.toml"],"init-options":{"checkOnSave":false,"cargo":{"targetDir":true}},"editor-check-on-save":true,"memory-estimate":"1M"})).unwrap(),
        policy: rimz::config::LspConfig { reserve_percent: 0, reserve_min: "0".into(), ..Default::default() },
        eager: false,
    };
    let (mut broker, directory) = spawn_test_broker(&env, &request);
    let pid = std::process::id();
    assert_eq!(
        editor_rpc(
            &directory,
            json!({"op":"lease","launch_id":"agent","pid":pid,"start_token":rimz::proc::process_start_token(pid).unwrap()})
        )["ok"],
        true
    );
    let initialized_options = |requests: &Value| {
        requests["requests"]
            .as_array()
            .unwrap()
            .iter()
            .find(|f| f["method"] == "initialize")
            .unwrap()["params"]["initializationOptions"]
            .clone()
    };
    assert_eq!(
        initialized_options(&editor_query(&directory, "requests")),
        json!({"checkOnSave":false,"cargo":{"targetDir":true}})
    );
    let wait_settings = |count: usize, enabled: bool| {
        let deadline = Instant::now() + Duration::from_secs(5);
        loop {
            let result = editor_query(&directory, "requests");
            let answers: Vec<_> = result["requests"]
                .as_array()
                .unwrap()
                .iter()
                .filter(|f| {
                    f["id"]
                        .as_str()
                        .is_some_and(|id| id.starts_with("configuration-change:"))
                })
                .collect();
            if answers.len() == count {
                assert_eq!(
                    answers.last().unwrap()["result"],
                    json!([{"checkOnSave":enabled,"cargo":{"targetDir":true}}])
                );
                let changes: Vec<_> = result["requests"]
                    .as_array()
                    .unwrap()
                    .iter()
                    .filter(|f| f["method"] == "workspace/didChangeConfiguration")
                    .collect();
                assert_eq!(changes.len(), count);
                assert!(
                    changes
                        .iter()
                        .all(|f| f["params"] == json!({"settings":null}))
                );
                break;
            }
            assert!(
                Instant::now() < deadline,
                "settings transition missing: {result}"
            );
            std::thread::sleep(Duration::from_millis(20));
        }
    };
    let a = Editor::attach(&directory, "first");
    wait_settings(1, true);
    let b = Editor::attach(&directory, "second");
    wait_settings(1, true);
    drop(a);
    let deadline = Instant::now() + Duration::from_secs(5);
    while editor_rpc(&directory, json!({"op":"status"}))["attached"]
        .as_array()
        .unwrap()
        .len()
        != 1
    {
        assert!(Instant::now() < deadline);
        std::thread::sleep(Duration::from_millis(20));
    }
    wait_settings(1, true);
    drop(b);
    wait_settings(2, false);
    let status = editor_rpc(&directory, json!({"op":"status"}));
    assert_eq!(status["editor_check_on_save"], false);
    assert_eq!(status["leases"].as_array().unwrap().len(), 1);
    let _editor = Editor::attach(&directory, "restart");
    wait_settings(3, true);
    env.rimz()
        .args(["lsp", "status", "--server", "rust", "--json"])
        .assert()
        .success()
        .stdout(predicates::str::contains("\"editor_check_on_save\": true"));
    env.rimz()
        .args(["lsp", "status", "--server", "rust"])
        .assert()
        .success()
        .stdout(predicates::str::contains("on (editor attached)"));
    assert_eq!(
        editor_rpc(&directory, json!({"op":"stop","reason":"stopped by hand"}))["ok"],
        true
    );
    let deadline = Instant::now() + Duration::from_secs(5);
    loop {
        let status = editor_rpc(&directory, json!({"op":"status"}));
        if status["state"].get("dormant").is_some() && status["server_pid"].is_null() {
            break;
        }
        assert!(Instant::now() < deadline, "not dormant: {status}");
        std::thread::sleep(Duration::from_millis(20));
    }
    assert_eq!(
        initialized_options(&editor_query(&directory, "requests")),
        json!({"checkOnSave":true,"cargo":{"targetDir":true}})
    );
    assert_eq!(
        editor_rpc(&directory, json!({"op":"stop","reason":"checkout removed"}))["ok"],
        true
    );
    broker.wait().unwrap();
}

struct Editor(BufReader<UnixStream>);

impl Editor {
    fn attach(directory: &Path, name: &str) -> Self {
        Self::attach_pid(directory, name, std::process::id())
    }

    fn attach_pid(directory: &Path, name: &str, pid: u32) -> Self {
        Self::attach_capabilities(directory, name, pid, json!({}))
    }

    fn attach_capabilities(directory: &Path, name: &str, pid: u32, capabilities: Value) -> Self {
        let mut stream = UnixStream::connect(directory.join("sock")).unwrap();
        stream
            .set_read_timeout(Some(Duration::from_secs(10)))
            .unwrap();
        // Pipeline the first frame to prove the handshake preserves buffered bytes.
        let mut bytes = format!("{}\n", json!({"op":"attach","pid":pid,"start_token":rimz::proc::process_start_token(pid).unwrap()})).into_bytes();
        rimz::lsp::protocol::write_frame(&mut bytes, &json!({"jsonrpc":"2.0","id":0,"method":"initialize","params":{"clientInfo":{"name":name},"capabilities":capabilities}})).unwrap();
        stream.write_all(&bytes).unwrap();
        let mut editor = Self(BufReader::new(stream));
        let mut line = String::new();
        editor.0.read_line(&mut line).unwrap();
        let response: Value = serde_json::from_str(&line).unwrap();
        assert_eq!(response["ok"], true, "attach refused: {response}");
        assert!(response["client_id"].is_u64());
        let initialized = rimz::lsp::protocol::read_frame(&mut editor.0).unwrap();
        assert_eq!(
            initialized["id"], 0,
            "nothing is broadcast before initialized: {initialized}"
        );
        assert_eq!(
            initialized["result"]["capabilities"]["textDocumentSync"]["change"],
            1
        );
        editor
    }

    fn send(&mut self, frame: Value) {
        rimz::lsp::protocol::write_frame(self.0.get_mut(), &frame).unwrap();
    }

    fn notify(&mut self, method: &str, params: Value) {
        self.send(json!({"jsonrpc":"2.0","method":method,"params":params}));
    }

    fn until(&mut self, key: &str, value: Value) -> Value {
        loop {
            let frame = rimz::lsp::protocol::read_frame(&mut self.0).unwrap();
            if frame[key] == value {
                return frame;
            }
        }
    }

    fn ready(&mut self) {
        self.notify("initialized", json!({}));
        assert_eq!(
            self.until("method", json!("experimental/serverStatus"))["params"]["health"],
            "ok"
        );
    }

    fn open(&mut self, uri: &str, version: i64, text: &str) {
        self.notify(
            "textDocument/didOpen",
            json!({"textDocument":{"uri":uri,"languageId":"rust","version":version,"text":text}}),
        );
    }

    fn diagnostic(&mut self, version: i64) {
        let frame = loop {
            let frame = self.until("method", json!("textDocument/publishDiagnostics"));
            if frame["params"]["diagnostics"] != json!([]) {
                break frame;
            }
        };
        assert_eq!(frame["params"]["version"], version, "{frame}");
        assert_eq!(frame["params"]["diagnostics"].as_array().unwrap().len(), 1);
    }

    fn quiet(&mut self) {
        self.0
            .get_ref()
            .set_read_timeout(Some(Duration::from_millis(150)))
            .unwrap();
        assert!(rimz::lsp::protocol::read_frame(&mut self.0).is_err());
        self.0
            .get_ref()
            .set_read_timeout(Some(Duration::from_secs(10)))
            .unwrap();
    }
}

#[test]
fn lsp_editors_receive_negotiated_shapes_and_agents_keep_links() {
    let env = Env::new();
    let (mut broker, directory) = editor_broker_modes(&env, "10m", &["--adaptable-replies"]);
    let path = env.project_root.join("lib.rs");
    std::fs::write(&path, "fn example() {}\n").unwrap();
    let uri = url::Url::from_file_path(&path).unwrap().to_string();
    let mut a = Editor::attach(&directory, "minimal");
    let mut b = Editor::attach_capabilities(
        &directory,
        "rich",
        std::process::id(),
        json!({"textDocument":{"definition":{"linkSupport":true},"completion":{"completionItem":{"snippetSupport":true}}}}),
    );
    a.ready();
    b.ready();
    for (editor, rich) in [(&mut a, false), (&mut b, true)] {
        editor.send(json!({"id":1,"method":"textDocument/definition","params":{"textDocument":{"uri":uri},"position":{"line":0,"character":3}}}));
        let result = editor.until("id", json!(1))["result"].clone();
        assert_eq!(result[0][if rich { "targetUri" } else { "uri" }], uri);
        assert!(
            result[0]
                .get(if rich { "uri" } else { "targetUri" })
                .is_none()
        );
        editor.send(json!({"id":2,"method":"textDocument/completion","params":{"textDocument":{"uri":uri},"position":{"line":0,"character":3}}}));
        let item = editor.until("id", json!(2))["result"][0].clone();
        assert_eq!(item["insertTextFormat"], if rich { 2 } else { 1 });
        assert_eq!(
            item["insertText"],
            if rich { "foo(${1:x})$0" } else { "foo(x)" }
        );
    }
    let output = env
        .rimz()
        .args(["lsp", "def", "lib.rs:1:4", "--json"])
        .output()
        .unwrap();
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    let locations: Value = serde_json::from_slice(&output.stdout).unwrap();
    assert_eq!(
        locations,
        json!([{"targetUri":uri,"targetRange":{"start":{"line":0,"character":0},"end":{"line":2,"character":1}},"targetSelectionRange":{"start":{"line":0,"character":0},"end":{"line":0,"character":3}},"target":"lib.rs:1:1"}])
    );
    env.rimz()
        .args(["lsp", "def", "lib.rs:1:4"])
        .assert()
        .success()
        .stdout("lib.rs:1:1 (1-3)  fn example() {}\n");
    env.rimz()
        .args(["lsp", "def", "lib.rs:1:example"])
        .assert()
        .success()
        .stdout("lib.rs:1:1 (1-3)  fn example() {}\n");
    editor_rpc(&directory, json!({"op":"stop","reason":"checkout removed"}));
    broker.wait().unwrap();
}

#[test]
fn lsp_late_editor_receives_open_index_progress() {
    let env = Env::new();
    let (mut broker, directory) = editor_broker_modes(&env, "10m", &["--hold-index-progress"]);
    let mut a = Editor::attach(&directory, "first");
    // The stub's status follows its create/begin/report on the same ordered path, so A seeing it
    // proves the router recorded them; a request reply returns on a separate path and can overtake.
    a.ready();
    let mut b = Editor::attach(&directory, "late");
    b.ready();
    let create = rimz::lsp::protocol::read_frame(&mut b.0).unwrap();
    assert_eq!(create["method"], "window/workDoneProgress/create");
    assert_eq!(create["params"]["token"], "index");
    for kind in ["begin", "report"] {
        let progress = rimz::lsp::protocol::read_frame(&mut b.0).unwrap();
        assert_eq!(progress["method"], "$/progress");
        assert_eq!(progress["params"]["value"]["kind"], kind);
    }
    b.send(json!({"id":2,"method":"workspace/symbol","params":{"query":"release-index"}}));
    // The end notification and the reply reach the router on separate paths, in either order.
    let (mut ended, mut replied) = (false, false);
    while !(ended && replied) {
        let frame = rimz::lsp::protocol::read_frame(&mut b.0).unwrap();
        ended |= frame["method"] == "$/progress" && frame["params"]["value"]["kind"] == "end";
        replied |= frame["id"] == 2;
    }
    b.quiet();
    editor_rpc(&directory, json!({"op":"stop","reason":"checkout removed"}));
    broker.wait().unwrap();
}

#[test]
fn lsp_attached_editors_share_buffers_and_survive_editor_shutdown() {
    let env = Env::new();
    let (mut broker, directory) = editor_broker(&env, "10m");
    let uri = url::Url::from_file_path(env.project_root.join("lib.rs"))
        .unwrap()
        .to_string();
    std::fs::write(env.project_root.join("lib.rs"), "fn disk() {}\n").unwrap();
    let mut a = Editor::attach(&directory, "A");
    a.ready();
    let mut owner = std::process::Command::new("sleep")
        .arg("60")
        .spawn()
        .unwrap();
    let extra = Editor::attach_pid(&directory, "distinct lease", owner.id());
    let mut extras = vec![extra];
    for _ in 0..6 {
        extras.push(Editor::attach(&directory, "limit"));
    }
    let refusal = editor_rpc(
        &directory,
        json!({"op":"attach","pid":std::process::id(),"start_token":rimz::proc::process_start_token(std::process::id()).unwrap()}),
    );
    assert_eq!(refusal["error"]["code"], -32003);
    assert_eq!(refusal["error"]["message"], "editor limit reached");
    let leases = editor_rpc(&directory, json!({"op":"status"}))["leases"]
        .as_array()
        .unwrap()
        .clone();
    assert_eq!(leases.len(), 2);
    drop(extras);
    let deadline = Instant::now() + Duration::from_secs(3);
    loop {
        let status = editor_rpc(&directory, json!({"op":"status"}));
        if status["attached"].as_array().unwrap().len() == 1 {
            let expected: Vec<_> = leases
                .iter()
                .filter(|lease| lease["pid"] != owner.id())
                .cloned()
                .collect();
            assert_eq!(status["leases"], json!(expected));
            break;
        }
        assert!(
            Instant::now() < deadline,
            "distinct editor lease not released: {status}"
        );
    }
    owner.kill().unwrap();
    owner.wait().unwrap();
    a.send(json!({"jsonrpc":"2.0","id":777,"method":"textDocument/hover","params":{"hold":true}}));
    a.notify("$/cancelRequest", json!({"id":777}));
    // The reply on this connection proves the preceding cancel reached the server.
    a.send(
        json!({"jsonrpc":"2.0","id":778,"method":"workspace/symbol","params":{"query":"requests"}}),
    );
    let trace = a.until("id", json!(778))["result"].clone();
    let held = trace["requests"]
        .as_array()
        .unwrap()
        .iter()
        .find(|r| r["params"]["hold"] == true)
        .unwrap();
    assert_ne!(held["id"], 777);
    assert_eq!(trace["cancellations"], json!([held["id"]]));
    // Editor readiness precedes broker indexing readiness; agent queries wait for both.
    editor_query(&directory, "requests");
    std::fs::remove_file(directory.join("entry.json")).unwrap();
    std::fs::create_dir(directory.join("entry.json")).unwrap();
    let attached = Editor::attach(&directory, "publication failure");
    let status = editor_rpc(&directory, json!({"op":"status"}));
    assert_eq!(status["state"], "ready");
    assert_eq!(status["attached"].as_array().unwrap().len(), 2);
    std::fs::remove_dir(directory.join("entry.json")).unwrap();
    drop(attached);
    a.open(&uri, 1, "fn opened() {}\n");
    a.diagnostic(1);
    assert_eq!(
        editor_query(&directory, "open")[0]["text"],
        "fn opened() {}\n"
    );
    let status = || -> Value {
        let output = env
            .rimz()
            .args(["lsp", "status", "--json"])
            .output()
            .unwrap();
        assert!(
            output.status.success(),
            "{}",
            String::from_utf8_lossy(&output.stderr)
        );
        serde_json::from_slice(&output.stdout).unwrap()
    };
    let before = status();
    assert_eq!(before["attached"][0]["pid"], std::process::id());
    assert_eq!(before["attached"][0]["open"][0]["uri"], uri);
    assert_eq!(before["attached"][0]["open"][0]["owner"], true);
    let mut c = Editor::attach(&directory, "C");
    c.ready();
    c.open(&uri, 20, "fn opened() {}\n");
    c.diagnostic(20);
    c.notify("textDocument/didClose", json!({"textDocument":{"uri":uri}}));
    drop(c);
    a.notify("textDocument/didChange", json!({"textDocument":{"uri":uri,"version":2},"contentChanges":[{"text":"fn changed() {}\n"}]}));
    a.diagnostic(2);
    assert_eq!(status()["attached"][0]["open"][0]["dirty"], true);
    env.rimz()
        .args(["lsp", "def", "opened"])
        .assert()
        .success()
        .stdout("lib.rs:1:1  (unsaved in editor)\n");
    let mut b = Editor::attach(&directory, "B");
    b.open(&uri, 5, "fn second() {}\n");
    b.quiet();
    b.ready();
    b.quiet();
    assert_eq!(
        editor_query(&directory, "open")[0]["text"],
        "fn changed() {}\n"
    );
    let holders = status()["attached"].as_array().unwrap().clone();
    assert_eq!(holders.len(), 2);
    assert!(holders.iter().all(|editor| editor["open"][0]["uri"] == uri));
    assert_eq!(holders[1]["open"][0]["owner"], false);
    editor_query(&directory, "hold-diagnostics on");
    a.notify("textDocument/didClose", json!({"textDocument":{"uri":uri}}));
    // A reply on A's stream is an ordering barrier for the ownership transfer.
    a.send(json!({"jsonrpc":"2.0","id":9,"method":"textDocument/hover","params":{}}));
    a.until("id", json!(9));
    let mut c = Editor::attach(&directory, "C2");
    c.ready();
    c.open(&uri, 30, "fn second() {}\n");
    c.send(json!({"jsonrpc":"2.0","id":9,"method":"textDocument/hover","params":{}}));
    loop {
        let frame = rimz::lsp::protocol::read_frame(&mut c.0).unwrap();
        assert_ne!(
            frame["method"], "textDocument/publishDiagnostics",
            "the transferred snapshot must not replay: {frame}"
        );
        if frame["id"] == 9 {
            break;
        }
    }
    c.quiet();
    editor_query(&directory, "hold-diagnostics off");
    c.diagnostic(30);
    c.notify("textDocument/didClose", json!({"textDocument":{"uri":uri}}));
    drop(c);
    for (editor, marker) in [(&mut a, "A reply"), (&mut b, "B reply")] {
        editor.send(json!({"jsonrpc":"2.0","id":1,"method":"textDocument/hover","params":{"marker":marker}}));
    }
    for (editor, marker) in [(&mut a, "A reply"), (&mut b, "B reply")] {
        assert_eq!(editor.until("id", json!(1))["result"]["contents"], marker);
    }
    a.send(json!({"jsonrpc":"2.0","id":2,"method":"shutdown","params":null}));
    assert!(a.until("id", json!(2))["result"].is_null());
    a.notify("exit", Value::Null);
    assert_eq!(
        editor_query(&directory, "open")[0]["text"],
        "fn second() {}\n"
    );
    assert_eq!(editor_query(&directory, "duplicates"), 0);
    assert_eq!(status()["server_pid"], before["server_pid"]);
    assert_eq!(status()["nonce"], before["nonce"]);
    drop(b);
    let deadline = Instant::now() + Duration::from_secs(3);
    loop {
        let status = status();
        if status["attached"] == json!([]) {
            assert_eq!(
                status["leases"].as_array().unwrap().len() + 1,
                before["leases"].as_array().unwrap().len()
            );
            break;
        }
        assert!(Instant::now() < deadline, "editors not detached: {status}");
    }
    editor_rpc(&directory, json!({"op":"stop","reason":"checkout removed"}));
    assert!(broker.wait().unwrap().success());
}

#[test]
fn lsp_attach_survives_dormancy_and_terminal_stop_unblocks_readers() {
    let env = Env::new();
    let (mut broker, directory) = editor_broker(&env, "2s");
    let uri = url::Url::from_file_path(env.project_root.join("lib.rs"))
        .unwrap()
        .to_string();
    let mut editor = Editor::attach(&directory, "idle editor");
    let mut closing = Editor::attach(&directory, "closing editor");
    editor.ready();
    editor.open(&uri, 7, "fn unsaved() {}\n");
    editor.diagnostic(7);
    let before = editor_rpc(&directory, json!({"op":"status"}));
    let status = editor.until("method", json!("experimental/serverStatus"));
    assert_eq!(status["params"]["health"], "warning");
    let idle = editor_rpc(&directory, json!({"op":"status"}));
    closing.send(json!({"id":1,"method":"shutdown"}));
    assert!(closing.until("id", json!(1))["result"].is_null());
    closing.send(json!({"id":2,"method":"textDocument/hover"}));
    assert_eq!(closing.until("id", json!(2))["error"]["code"], -32600);
    let after = editor_rpc(&directory, json!({"op":"status"}));
    assert_eq!(after["request_count"], idle["request_count"]);
    assert_eq!(after["last_request_at_ms"], idle["last_request_at_ms"]);
    assert_eq!(after["state"], idle["state"]);
    closing.notify("exit", Value::Null);
    editor.send(json!({"jsonrpc":"2.0","id":1,"method":"textDocument/hover","params":{}}));
    assert_eq!(
        editor.until("id", json!(1))["result"]["contents"],
        "fixture hover"
    );
    assert_eq!(
        editor_query(&directory, "open")[0]["text"],
        "fn unsaved() {}\n"
    );
    assert_ne!(
        editor_rpc(&directory, json!({"op":"status"}))["server_pid"],
        before["server_pid"]
    );
    editor.send(json!({"id":90,"method":"textDocument/hover","params":{"hold":true}}));
    editor.send(json!({"id":91,"method":"textDocument/hover","params":{}}));
    editor.until("id", json!(91));
    let (tx, rx) = std::sync::mpsc::channel();
    std::thread::spawn(move || {
        let mut frames = Vec::new();
        while let Ok(frame) = rimz::lsp::protocol::read_frame(&mut editor.0) {
            frames.push(frame);
        }
        tx.send(frames).unwrap();
    });
    editor_rpc(&directory, json!({"op":"stop","reason":"checkout removed"}));
    let frames = rx
        .recv_timeout(Duration::from_secs(3))
        .expect("terminal stop must unblock reader");
    assert!(
        frames
            .iter()
            .any(|frame| frame["method"] == "experimental/serverStatus"
                && frame["params"]["message"] == "language server rust stopped: checkout removed"),
        "stop status lost before EOF: {frames:?}"
    );
    assert!(
        frames
            .iter()
            .any(|frame| frame["id"] == 90 && frame["error"]["code"] == -32802),
        "pending reply lost: {frames:?}"
    );
    assert_eq!(
        frames
            .iter()
            .filter(|frame| frame["method"] == "window/showMessage")
            .count(),
        1
    );
    assert!(broker.wait().unwrap().success());
}

#[test]
fn lsp_queries_prefer_written_containers_and_list_reusable_twins() {
    let env = Env::new();
    std::fs::create_dir_all(env.project_root.join("scope")).unwrap();
    std::fs::write(env.project_root.join("scope/show.rs"), "line\n".repeat(217)).unwrap();
    let (mut broker, directory, _) = start_stub_broker(&env, env.project_root.clone());
    let output = env.rimz().args(["lsp", "find", "child"]).output().unwrap();
    assert!(output.status.success());
    let text = String::from_utf8(output.stdout).unwrap();
    assert_eq!(
        text,
        "function scope::show::child  scope/show.rs:208:4\ntests:\nfunction scope::show::tests::child  scope/show.rs:210:4\n"
    );
    for line in text
        .lines()
        .filter_map(|line| line.strip_prefix("function "))
    {
        let (name, position) = line.split_once("  ").unwrap();
        env.rimz()
            .args(["lsp", "def", name])
            .assert()
            .success()
            .stdout(format!("{position}  line\n"));
    }
    env.rimz()
        .args(["lsp", "def", "nosuch::child"])
        .assert()
        .code(5)
        .stdout("not found: nosuch::child; 2 other symbols named child; rerun with one of these names or a position\nfunction scope::show::child  scope/show.rs:208:4\nfunction scope::show::tests::child  scope/show.rs:210:4\n");
    let outline_requests = || {
        editor_query(&directory, "requests")["requests"]
            .as_array()
            .unwrap()
            .iter()
            .filter(|request| request["method"] == "textDocument/documentSymbol")
            .count()
    };
    let outlines_before = outline_requests();
    let output = env
        .rimz()
        .args(["lsp", "def", "nosuch::child", "--json"])
        .output()
        .unwrap();
    assert_eq!(output.status.code(), Some(5));
    let value: Value = serde_json::from_slice(&output.stdout).unwrap();
    assert_eq!(
        value,
        json!({
            "outcome":"not-found", "name":"nosuch::child", "total":2, "truncated":false,
            "candidates":[
                {"name":"scope::show::child", "kind":"function", "position":"scope/show.rs:208:4",
                    "target":"scope/show.rs:208:4"},
                {"name":"scope::show::tests::child", "kind":"function",
                    "position":"scope/show.rs:210:4", "target":"scope/show.rs:210:4"}
            ]
        })
    );
    assert_eq!(outline_requests() - outlines_before, 1);
    for name in ["scope/show.rs::child", "show::child", "scope::show::child"] {
        env.rimz()
            .args(["lsp", "def", name])
            .assert()
            .success()
            .stdout(predicates::str::contains("scope/show.rs:208:4"));
    }
    for (name, names) in [
        (
            "scope::child",
            ["scope::show::child", "scope::show::tests::child"],
        ),
        (
            "scope::show::x",
            ["scope::show::Real::x", "scope::show::tests::Fake::x"],
        ),
    ] {
        let output = env
            .rimz()
            .args(["lsp", "def", name, "--json"])
            .output()
            .unwrap();
        assert_eq!(output.status.code(), Some(6));
        let value: Value = serde_json::from_slice(&output.stdout).unwrap();
        let candidates = value["candidates"].as_array().unwrap();
        assert_eq!(candidates.len(), 2);
        assert_eq!(candidates[0]["name"], names[0]);
        assert_eq!(candidates[1]["name"], names[1]);
        for candidate in candidates {
            for name in [
                candidate["name"].as_str().unwrap().to_owned(),
                format!(
                    "scope/show.rs::{}",
                    candidate["name"]
                        .as_str()
                        .unwrap()
                        .strip_prefix("scope::show::")
                        .unwrap()
                ),
            ] {
                env.rimz()
                    .args(["lsp", "def", &name])
                    .assert()
                    .success()
                    .stdout(predicates::str::contains(
                        candidate["position"].as_str().unwrap(),
                    ));
            }
        }
    }
    broker.kill().unwrap();
    broker.wait().unwrap();
}

#[test]
fn lsp_show_folder_ranges_prefer_the_current_folder_without_a_server() {
    let env = Env::new();
    assert!(
        std::process::Command::new("git")
            .args(["init", "-q"])
            .arg(&env.project_root)
            .status()
            .unwrap()
            .success()
    );
    let folder = env.project_root.join("scope");
    std::fs::create_dir(&folder).unwrap();
    std::fs::write(env.project_root.join("show.rs"), "root\n").unwrap();
    std::fs::write(folder.join("show.rs"), "folder\n").unwrap();
    env.rimz()
        .current_dir(&folder)
        .args(["lsp", "show", "show.rs:1-1", "../scope/show.rs:1-1"])
        .assert()
        .success()
        .stdout("scope/show.rs:1-1\n     1\tfolder\n\nscope/show.rs:1-1\n     1\tfolder\n");
}

#[test]
fn lsp_show_folder_arguments_print_checkout_relative_enclosing_items() {
    let env = Env::new();
    assert!(
        std::process::Command::new("git")
            .args(["init", "-q"])
            .arg(&env.project_root)
            .status()
            .unwrap()
            .success()
    );
    let folder = env.project_root.join("scope");
    std::fs::create_dir(&folder).unwrap();
    std::fs::write(env.project_root.join("show.rs"), "root\n".repeat(210)).unwrap();
    std::fs::write(
        folder.join("show.rs"),
        (1..=210)
            .map(|n| format!("  line {n}\n"))
            .collect::<String>(),
    )
    .unwrap();
    let (mut broker, _, _) = start_stub_broker(&env, env.project_root.clone());
    env.rimz()
        .current_dir(&folder)
        .args([
            "lsp",
            "show",
            "show.rs:3-5",
            "show.rs:4",
            "show.rs::Parent::child",
            "show.rs:208:4",
            "../scope/show.rs:4",
        ])
        .assert()
        .success()
        .stdout(
            [
                "scope/show.rs:3-5\n     3\t  line 3\n     4\t  line 4\n     5\t  line 5\n",
                "scope/show.rs:3-5\n     3\t  line 3\n     4\t  line 4\n     5\t  line 5\n",
                "scope/show.rs:3-5\n     3\t  line 3\n     4\t  line 4\n     5\t  line 5\n",
                "scope/show.rs:208-209\n   208\t  line 208\n   209\t  line 209\n",
                "scope/show.rs:3-5\n     3\t  line 3\n     4\t  line 4\n     5\t  line 5\n",
            ]
            .join("\n"),
        );
    broker.kill().unwrap();
    broker.wait().unwrap();
}

#[test]
fn lsp_folder_queries_send_the_resolved_file_and_keep_typed_batch_targets() {
    let env = Env::new();
    assert!(
        std::process::Command::new("git")
            .args(["init", "-q"])
            .arg(&env.project_root)
            .status()
            .unwrap()
            .success()
    );
    let folder = env.project_root.join("scope");
    std::fs::create_dir(&folder).unwrap();
    std::fs::write(env.project_root.join("show.rs"), "root\n".repeat(210)).unwrap();
    std::fs::write(folder.join("show.rs"), "folder\n".repeat(210)).unwrap();
    let (mut broker, directory, _) = start_stub_broker(&env, env.project_root.clone());
    let outputs: Vec<_> = [
        ["hover", "show.rs:1:1"],
        ["symbols", "show.rs"],
        ["def", "show.rs::child"],
    ]
    .map(|[verb, target]| {
        let output = env
            .rimz()
            .current_dir(&folder)
            .args(["lsp", verb, target])
            .output()
            .unwrap();
        (
            output.status.code(),
            String::from_utf8(output.stdout).unwrap(),
        )
    })
    .into();
    let answers: Vec<_> = outputs
        .iter()
        .zip(["fixture hover\n", "Parent", "scope/show.rs:208:4"])
        .map(|((code, text), expected)| (*code, text.contains(expected)))
        .collect();
    assert_eq!(answers, [(Some(0), true); 3], "{outputs:?}");
    let requests = editor_query(&directory, "requests");
    let uris: Vec<_> = requests["requests"]
        .as_array()
        .unwrap()
        .iter()
        .filter_map(|request| request["params"]["textDocument"]["uri"].as_str())
        .collect();
    assert!(!uris.is_empty());
    assert!(
        uris.iter().all(|uri| uri.ends_with("/scope/show.rs")),
        "{uris:?}"
    );
    let output = env
        .rimz()
        .current_dir(&folder)
        .args(["lsp", "def", "show.rs::absent", "show.rs::child", "--json"])
        .output()
        .unwrap();
    assert_eq!(output.status.code(), Some(5));
    let values: Value = serde_json::from_slice(&output.stdout).unwrap();
    assert_eq!(values[0]["target"], "show.rs::absent");
    assert_eq!(values[0]["name"], "scope/show.rs::absent");
    assert_eq!(values[1]["exit"], 0);
    env.rimz()
        .current_dir(&folder)
        .args(["lsp", "hover", "show.rs:4"])
        .assert()
        .code(1)
        .stderr(predicates::str::contains(
            "scope/show.rs:4 has no column; line 4 names method child at scope/show.rs:4:4",
        ));
    broker.kill().unwrap();
    broker.wait().unwrap();
}

/// The missing-file error for `gone.rs` typed from the `scope` folder of a checkout.
const GONE_FROM_SCOPE: &str = "file not found: gone.rs; looked in current folder: scope/gone.rs; \
    checkout root: gone.rs; relative paths are read from the current folder when it is inside \
    the checkout, then the checkout root";

#[test]
fn lsp_missing_folder_paths_fail_before_selection_even_without_a_server() {
    let env = Env::new();
    assert!(
        std::process::Command::new("git")
            .args(["init", "-q"])
            .arg(&env.project_root)
            .status()
            .unwrap()
            .success()
    );
    let folder = env.project_root.join("scope");
    std::fs::create_dir(&folder).unwrap();
    let actual: Vec<_> = [
        ["hover", "gone.rs:1:1"],
        ["symbols", "gone.rs"],
        ["def", "gone.rs:1"],
    ]
    .map(|[verb, target]| {
        let output = env
            .rimz()
            .current_dir(&folder)
            .args(["lsp", verb, target])
            .output()
            .unwrap();
        (
            output.status.code(),
            String::from_utf8(output.stderr).unwrap(),
        )
    })
    .into();
    let expected = (Some(1), format!("error: {GONE_FROM_SCOPE}\n"));
    assert_eq!(actual, vec![expected; 3]);
}

#[test]
fn lsp_missing_folder_queries_record_no_usage_and_leave_later_targets_running() {
    let env = Env::new();
    assert!(
        std::process::Command::new("git")
            .args(["init", "-q"])
            .arg(&env.project_root)
            .status()
            .unwrap()
            .success()
    );
    let folder = env.project_root.join("scope");
    std::fs::create_dir(&folder).unwrap();
    std::fs::write(folder.join("show.rs"), "folder\n").unwrap();
    env.record(&env.project_root);
    let (mut broker, _, _) = start_stub_broker(&env, env.project_root.clone());
    let missing = format!("==> gone.rs:1:1 <==\nerror: {GONE_FROM_SCOPE}\n");
    env.rimz()
        .current_dir(&folder)
        .args(["lsp", "hover", "gone.rs:1:1", "show.rs:1:1"])
        .assert()
        .code(1)
        .stdout(predicates::str::contains(missing))
        .stdout(predicates::str::contains(
            "==> show.rs:1:1 <==\nfixture hover\n",
        ));
    let counts = rimz::lsp::usage::Log::new(&env.state_path_for(&env.project_root))
        .read()
        .total;
    assert_eq!((counts.answered, counts.failed), (1, 0));
    broker.kill().unwrap();
    broker.wait().unwrap();
}

#[test]
fn lsp_show_missing_folder_paths_name_both_readings() {
    let env = Env::new();
    assert!(
        std::process::Command::new("git")
            .args(["init", "-q"])
            .arg(&env.project_root)
            .status()
            .unwrap()
            .success()
    );
    let folder = env.project_root.join("scope");
    std::fs::create_dir(&folder).unwrap();
    let missing = format!(
        "gone.rs:1-2  missing-path  {GONE_FROM_SCOPE}; no checkout file ends with gone.rs\n"
    );
    env.rimz()
        .current_dir(&folder)
        .args(["lsp", "show", "gone.rs:1-2"])
        .assert()
        .code(5)
        .stdout(missing);
}

#[test]
fn lsp_show_batches_source_and_failures() {
    let env = Env::new();
    assert!(
        std::process::Command::new("git")
            .current_dir(&env.project_root)
            .args(["init", "-q"])
            .status()
            .unwrap()
            .success()
    );
    std::fs::write(
        env.project_root.join("show.rs"),
        (1..=210)
            .map(|n| format!("  line {n}\n"))
            .collect::<String>(),
    )
    .unwrap();
    std::fs::write(env.project_root.join("notes.py"), "pass\n").unwrap();
    let (mut broker, directory, _) = start_stub_broker(&env, env.project_root.clone());
    env.rimz()
        .args([
            "lsp",
            "show",
            "show.rs::Parent::child",
            "show.rs:208:4",
            "show.rs:2:4 (1-2)",
            "show.rs:4",
            "notes.py:1",
        ])
        .assert()
        .success()
        .stdout(
            [
                "show.rs:3-5\n     3\t  line 3\n     4\t  line 4\n     5\t  line 5\n",
                "show.rs:208-209\n   208\t  line 208\n   209\t  line 209\n",
                "show.rs:1-2\n     1\t  line 1\n     2\t  line 2\n",
                "show.rs:3-5\n     3\t  line 3\n     4\t  line 4\n     5\t  line 5\n",
                "notes.py:1-1\n     1\tpass\n",
            ]
            .join("\n"),
        );
    env.rimz()
        .args(["lsp", "show", "show.rs::Parent"])
        .assert()
        .success()
        .stdout(
            "show.rs:1-205  (outline: 205 lines; --full prints the body)\n     4\tline 4 (3-5)\n",
        );
    env.rimz()
        .args(["lsp", "show", "show.rs::Parent", "--full"])
        .assert()
        .success()
        .stdout(predicates::str::contains("   205\t  line 205\n"));
    env.rimz()
        .args([
            "lsp",
            "show",
            "show.rs:210-211",
            "gone.rs::x",
            "show.rs::child",
        ])
        .assert()
        .code(5)
        .stdout(predicates::str::contains(
            "show.rs:210-210\n   210\t  line 210\n",
        ))
        .stdout(predicates::str::contains(
            "show.rs:208-209\n   208\t  line 208\n   209\t  line 209\n",
        ))
        .stdout(predicates::str::contains("show.rs:3-5").not());
    env.rimz()
        .args([
            "lsp",
            "show",
            "show.rs::child",
            "notes.py::f",
            "o/r@v1:gone.rs::x",
        ])
        .assert()
        .code(3)
        .stdout(predicates::str::contains("external"));
    env.rimz()
        .args(["lsp", "show", "show.rs:1-2", "not an anchor"])
        .assert()
        .code(2)
        .stdout("");
    env.rimz()
        .args(["lsp", "show", "show.rs:4-4"])
        .assert()
        .success()
        .stdout("show.rs:4-4\n     4\t  line 4\n");
    assert_eq!(
        editor_query(&directory, "requests")["requests"]
            .as_array()
            .unwrap()
            .iter()
            .filter(|request| request["method"] == "textDocument/documentSymbol")
            .count(),
        5
    );
    broker.kill().unwrap();
    broker.wait().unwrap();
}

#[test]
fn lsp_check_fixes_hints_without_rewriting_other_notes() {
    let env = Env::new();
    assert!(
        std::process::Command::new("git")
            .current_dir(&env.project_root)
            .args(["init", "-q"])
            .status()
            .unwrap()
            .success()
    );
    for file in [
        "show.rs",
        "one/dup.rs",
        "two/dup.rs",
        "notes.py",
        "docs/manual.md",
    ] {
        let path = env.project_root.join(file);
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(path, "line\n".repeat(210)).unwrap();
    }
    let notes = env.project_root.join("notes.md");
    let source = "é `show.rs::Parent::child (~90-99)`\n`show.rs::Parent::child`:90:99\n";
    let initial = format!("{source}`manual.md:~10`\n");
    std::fs::write(&notes, &initial).unwrap();
    std::os::unix::fs::symlink("notes.md", env.project_root.join("link.md")).unwrap();
    let (mut broker, _, _) = start_stub_broker(&env, env.project_root.clone());
    let plain = env
        .rimz()
        .args(["lsp", "check", "notes.md", "--json"])
        .output()
        .unwrap();
    assert_eq!(plain.status.code(), Some(7));
    assert!(
        serde_json::from_slice::<serde_json::Value>(&plain.stdout)
            .unwrap()
            .get("fixes")
            .is_none()
    );
    assert_eq!(std::fs::read_to_string(&notes).unwrap(), initial);
    let output = env
        .rimz()
        .args(["lsp", "check", "link.md", "--fix"])
        .output()
        .unwrap();
    assert_eq!(
        output.status.code(),
        Some(0),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    let text = String::from_utf8(output.stdout).unwrap();
    assert_eq!(
        text,
        "link.md:1  fixed  show.rs::Parent::child (~90-99)  show.rs::Parent::child (~3-5)\nlink.md:2  fixed  show.rs::Parent::child:90:99  show.rs::Parent::child:4:4\nlink.md:3  fixed  manual.md:~10  docs/manual.md:~10\n3 anchors in link.md: 3 ok, 0 failed, 0 unchecked, 0 external\n"
    );
    assert!(env.project_root.join("link.md").is_symlink());
    assert_eq!(
        std::fs::read_to_string(&notes).unwrap(),
        "é `show.rs::Parent::child (~3-5)`\n`show.rs::Parent::child`:4:4\n`docs/manual.md:~10`\n"
    );
    let modified = std::fs::metadata(&notes).unwrap().modified().unwrap();
    let output = env
        .rimz()
        .args(["lsp", "check", "link.md", "--fix", "--json"])
        .output()
        .unwrap();
    assert!(output.status.success());
    let value: serde_json::Value = serde_json::from_slice(&output.stdout).unwrap();
    assert_eq!(value["fixes"], serde_json::json!([]));
    assert_eq!(
        std::fs::metadata(&notes).unwrap().modified().unwrap(),
        modified
    );
    std::fs::write(&notes, "`dup.rs::defined`\n").unwrap();
    let output = env
        .rimz()
        .args(["lsp", "check", "notes.md", "--fix"])
        .output()
        .unwrap();
    assert_eq!(
        output.status.code(),
        Some(0),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    assert_eq!(
        String::from_utf8(output.stdout).unwrap(),
        "notes.md:1  fixed  dup.rs::defined  one/dup.rs::defined\n1 anchors in notes.md: 1 ok, 0 failed, 0 unchecked, 0 external\n"
    );
    assert_eq!(
        std::fs::read_to_string(&notes).unwrap(),
        "`one/dup.rs::defined`\n"
    );
    let skipped = "`show.rs:999`\n`gone.rs::x ~99`\n`dup.rs::x ~99`\n`show.rs::absent ~99`\n`show.rs::conflict ~4-208`\n`show.rs::conflict ~100`\n`o/r@v1:show.rs::Parent ~99`\n`notes.py::x ~99`\n`show.rs::Parent`\n";
    std::fs::write(&notes, format!("{source}`show.rs::child ~4`\n{skipped}")).unwrap();
    let output = env
        .rimz()
        .args(["lsp", "check", "notes.md", "--fix", "--json"])
        .output()
        .unwrap();
    assert_eq!(output.status.code(), Some(7));
    let value: serde_json::Value = serde_json::from_slice(&output.stdout).unwrap();
    assert_eq!(value["fixes"].as_array().unwrap().len(), 3);
    assert_eq!(
        value["fixes"][2],
        serde_json::json!({"line":3,"before":"show.rs::child ~4","after":"show.rs::child ~208"})
    );
    assert_eq!(
        value["fixes"][0],
        serde_json::json!({"line":1,"before":"show.rs::Parent::child (~90-99)","after":"show.rs::Parent::child (~3-5)"})
    );
    assert!(std::fs::read_to_string(&notes).unwrap().ends_with(skipped));
    broker.kill().unwrap();
    broker.wait().unwrap();
}

#[test]
fn lsp_check_multiple_files() {
    let env = Env::new();
    assert!(
        std::process::Command::new("git")
            .current_dir(&env.project_root)
            .args(["init", "-q"])
            .status()
            .unwrap()
            .success()
    );
    for (file, source) in [
        ("lib.rs", "struct Type;\n"),
        ("ok.md", "`lib.rs::Type`\n"),
        ("other.md", "`lib.rs::Type`\n"),
        ("bad.md", "`gone.rs::absent`\n"),
    ] {
        std::fs::write(env.project_root.join(file), source).unwrap();
    }
    let (mut broker, _, _) = start_stub_broker(&env, env.project_root.clone());
    let single = |file: &str| env.rimz().args(["lsp", "check", file]).output().unwrap();
    let ok = single("ok.md");
    let other = single("other.md");
    let bad = single("bad.md");
    let missing = single("missing.md");
    let missing_error = String::from_utf8(missing.stderr).unwrap();
    let missing_error = missing_error.trim().strip_prefix("error: ").unwrap();
    let error_line = format!("missing.md  error  {missing_error}\n");
    let mut failures = Vec::new();
    for (files, code, expected) in [
        (
            ["ok.md", "other.md"],
            0,
            [ok.stdout.clone(), other.stdout].concat(),
        ),
        (
            ["ok.md", "bad.md"],
            7,
            [ok.stdout.clone(), bad.stdout.clone()].concat(),
        ),
        (
            ["missing.md", "ok.md"],
            1,
            [error_line.as_bytes(), &ok.stdout].concat(),
        ),
        (
            ["missing.md", "bad.md"],
            1,
            [error_line.as_bytes(), &bad.stdout].concat(),
        ),
        (
            ["ok.md", "ok.md"],
            0,
            [ok.stdout.clone(), ok.stdout].concat(),
        ),
    ] {
        let output = env
            .rimz()
            .args(["lsp", "check"])
            .args(files)
            .output()
            .unwrap();
        if output.status.code() != Some(code)
            || output.stdout != expected
            || !output.stderr.is_empty()
        {
            failures.push(format!("{files:?}: {output:?}"));
        }
    }
    let single_json = env
        .rimz()
        .args(["lsp", "check", "ok.md", "--json"])
        .output()
        .unwrap();
    let mut checked: Value = serde_json::from_slice(&single_json.stdout).unwrap();
    checked["exit"] = json!(0);
    let output = env
        .rimz()
        .args(["lsp", "check", "ok.md", "missing.md", "--json"])
        .output()
        .unwrap();
    if output.status.code() != Some(1)
        || !output.stderr.is_empty()
        || serde_json::from_slice::<Value>(&output.stdout).ok()
            != Some(json!([
                checked, {"notes":"missing.md", "exit":1, "error":missing_error}
            ]))
    {
        failures.push(format!("json: {output:?}"));
    }
    for file in ["ok.md", "other.md"] {
        std::fs::write(env.project_root.join(file), "`lib.rs::Type` (~90-99)\n").unwrap();
    }
    let output = env
        .rimz()
        .args([
            "lsp",
            "check",
            "ok.md",
            "missing.md",
            "other.md",
            "--fix",
            "--json",
        ])
        .output()
        .unwrap();
    let fixed = serde_json::from_slice::<Value>(&output.stdout).unwrap_or(Value::Null);
    if output.status.code() != Some(1)
        || !output.stderr.is_empty()
        || fixed[0]["fixes"].as_array().map(Vec::len) != Some(1)
        || fixed[2]["fixes"].as_array().map(Vec::len) != Some(1)
        || ["ok.md", "other.md"].iter().any(|file| {
            std::fs::read_to_string(env.project_root.join(file))
                .unwrap()
                .contains("90-99")
        })
    {
        failures.push(format!("fix: {output:?}"));
    }
    broker.kill().unwrap();
    broker.wait().unwrap();
    let output = env
        .rimz()
        .args(["lsp", "check", "ok.md", "other.md"])
        .output()
        .unwrap();
    let text = String::from_utf8_lossy(&output.stdout);
    if output.status.code() != Some(3)
        || !output.stderr.is_empty()
        || text.lines().count() != 2
        || !text.starts_with("ok.md  error  ")
        || !text.contains("\nother.md  error  ")
    {
        failures.push(format!("unavailable: {output:?}"));
    }
    env.rimz().args(["lsp", "check"]).assert().code(2);
    assert!(failures.is_empty(), "{}", failures.join("\n"));
}

#[test]
fn lsp_check_directory_support() {
    let env = Env::new();
    assert!(
        std::process::Command::new("git")
            .current_dir(&env.project_root)
            .args(["init", "-q"])
            .status()
            .unwrap()
            .success()
    );
    std::fs::write(env.project_root.join("lib.rs"), "struct Type;\n").unwrap();
    std::fs::write(env.project_root.join("standalone.md"), "`lib.rs::Type`\n").unwrap();
    std::fs::create_dir_all(env.project_root.join("empty")).unwrap();
    std::fs::create_dir_all(env.project_root.join("one")).unwrap();
    std::fs::write(env.project_root.join("one/only.md"), "`lib.rs::Type`\n").unwrap();

    let archive = tempfile::tempdir().unwrap();
    std::fs::create_dir_all(archive.path().join("sub")).unwrap();
    std::fs::write(
        archive.path().join("blackboard.md"),
        "`lib.rs::Type` (~90-99)\n",
    )
    .unwrap();
    std::fs::write(
        archive.path().join("implement-notes.md"),
        "`lib.rs::Type`\n",
    )
    .unwrap();
    std::fs::write(
        archive.path().join("run.json"),
        "{\"stage\":\"Implement\"}\n",
    )
    .unwrap();
    std::fs::write(archive.path().join("README.MD"), "`gone.rs::x`\n").unwrap();
    std::fs::write(archive.path().join("sub/nested.md"), "`gone.rs::x`\n").unwrap();
    std::fs::create_dir_all(env.project_root.join(".rimz")).unwrap();
    std::os::unix::fs::symlink(archive.path(), env.project_root.join(".rimz/team")).unwrap();

    let (mut broker, _, _) = start_stub_broker(&env, env.project_root.clone());

    let output = env
        .rimz()
        .args(["lsp", "check", "--fix", "--json", ".rimz/team/"])
        .output()
        .unwrap();
    assert_eq!(output.status.code(), Some(0), "{output:?}");
    assert!(output.stderr.is_empty(), "{output:?}");
    let fixed: Value = serde_json::from_slice(&output.stdout).unwrap();
    let items = fixed.as_array().unwrap();
    assert_eq!(items.len(), 2, "{fixed}");
    assert_eq!(items[0]["notes"], ".rimz/team/blackboard.md");
    assert_eq!(items[0]["exit"], 0);
    assert_eq!(items[0]["fixes"].as_array().map(Vec::len), Some(1));
    assert_eq!(items[1]["notes"], ".rimz/team/implement-notes.md");
    assert_eq!(items[1]["exit"], 0);
    assert_eq!(items[1]["fixes"].as_array().map(Vec::len), Some(0));
    assert!(env.project_root.join(".rimz/team").is_symlink());
    assert!(
        !std::fs::read_to_string(archive.path().join("blackboard.md"))
            .unwrap()
            .contains("90-99")
    );
    assert_eq!(
        std::fs::read_to_string(archive.path().join("run.json")).unwrap(),
        "{\"stage\":\"Implement\"}\n"
    );

    let empty_text = env
        .rimz()
        .args(["lsp", "check", "empty/"])
        .output()
        .unwrap();
    assert_eq!(empty_text.status.code(), Some(0), "{empty_text:?}");
    assert!(empty_text.stdout.is_empty(), "{empty_text:?}");
    assert!(empty_text.stderr.is_empty(), "{empty_text:?}");

    let empty_json = env
        .rimz()
        .args(["lsp", "check", "--json", "empty/"])
        .output()
        .unwrap();
    assert_eq!(empty_json.status.code(), Some(0), "{empty_json:?}");
    assert!(empty_json.stderr.is_empty(), "{empty_json:?}");
    assert_eq!(
        serde_json::from_slice::<Value>(&empty_json.stdout).unwrap(),
        json!([])
    );

    let one_json = env
        .rimz()
        .args(["lsp", "check", "--json", "one/"])
        .output()
        .unwrap();
    assert_eq!(one_json.status.code(), Some(0), "{one_json:?}");
    assert!(one_json.stderr.is_empty(), "{one_json:?}");
    let one_parsed: Value = serde_json::from_slice(&one_json.stdout).unwrap();
    assert_eq!(one_parsed.as_array().map(Vec::len), Some(1), "{one_parsed}");
    assert_eq!(one_parsed[0]["notes"], "one/only.md");
    assert_eq!(one_parsed[0]["exit"], 0);

    let mixed = env
        .rimz()
        .args([
            "lsp",
            "check",
            "standalone.md",
            "one/",
            "missing/",
            "--json",
        ])
        .output()
        .unwrap();
    assert_eq!(mixed.status.code(), Some(1), "{mixed:?}");
    assert!(mixed.stderr.is_empty(), "{mixed:?}");
    let mixed_parsed: Value = serde_json::from_slice(&mixed.stdout).unwrap();
    let mixed_items = mixed_parsed.as_array().unwrap();
    assert_eq!(mixed_items.len(), 3, "{mixed_parsed}");
    assert_eq!(mixed_items[0]["notes"], "standalone.md");
    assert_eq!(mixed_items[0]["exit"], 0);
    assert_eq!(mixed_items[1]["notes"], "one/only.md");
    assert_eq!(mixed_items[1]["exit"], 0);
    assert_eq!(mixed_items[2]["notes"], "missing/");
    assert_eq!(mixed_items[2]["exit"], 1);
    assert!(
        mixed_items[2]["error"]
            .as_str()
            .unwrap()
            .contains("missing/")
    );

    let missing = env
        .rimz()
        .args(["lsp", "check", "missing/"])
        .output()
        .unwrap();
    assert_eq!(missing.status.code(), Some(1), "{missing:?}");
    assert!(missing.stdout.is_empty(), "{missing:?}");
    assert!(
        String::from_utf8_lossy(&missing.stderr).contains("cannot read missing/:"),
        "{missing:?}"
    );

    broker.kill().unwrap();
    broker.wait().unwrap();

    let unavailable = env.rimz().args(["lsp", "check", "one/"]).output().unwrap();
    assert_eq!(unavailable.status.code(), Some(3), "{unavailable:?}");
    assert!(unavailable.stderr.is_empty(), "{unavailable:?}");
    let unavailable_text = String::from_utf8_lossy(&unavailable.stdout);
    assert!(
        unavailable_text.starts_with("one/only.md  error  "),
        "{unavailable:?}"
    );
}

#[test]
fn lsp_check_reports_anchor_failures_and_coverage() {
    use serde_json::{Value, json};

    let env = Env::new();
    for args in [&["init", "-q", "-b", "main"][..], &["add", "."][..]] {
        assert!(
            std::process::Command::new("git")
                .current_dir(&env.project_root)
                .args(args)
                .status()
                .unwrap()
                .success()
        );
    }
    for (file, contents) in [
        ("lib.rs", "struct Type;\nfn saved() {}\n"),
        ("src/dup.rs", ""),
        ("other/dup.rs", ""),
        ("src/unique.rs", "fn unique() {}\n"),
        ("my notes/spaced.txt", "line\n"),
        ("notes.py", ""),
        ("Cargo.toml", ""),
        (
            "notes.md",
            "`lib.rs::Type::method` (~3)\n`lib.rs::Type.field`\n`lib.rs::nosuch`\n`dup.rs::x`\n`gone.rs::x`\n`lib.rs::saved` (~40)\n`lib.rs:2`\n`notes.py::f`\n`o/r@v1:gone.rs::x`\n`unique.rs:1`\n`spaced.txt:1`\n",
        ),
        (
            "ok.md",
            "`lib.rs::Type::method` (~3)\n`lib.rs::Type.field`\n`lib.rs:2`\n`o/r@v1:gone.rs::x`\n",
        ),
    ] {
        let path = env.project_root.join(file);
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(path, contents).unwrap();
    }
    let (mut broker, _, _) = start_stub_broker(&env, env.project_root.clone());
    let staged = env.project_root.join("staged.rs");
    std::fs::write(&staged, "fn f() {}\n").unwrap();
    std::fs::write(
        env.project_root.join("deleted.md"),
        "`staged.rs:1`\n`staged.rs::f`\n",
    )
    .unwrap();
    assert!(
        std::process::Command::new("git")
            .current_dir(&env.project_root)
            .args(["add", "staged.rs"])
            .status()
            .unwrap()
            .success()
    );
    std::fs::remove_file(&staged).unwrap();
    let output = env
        .rimz()
        .args(["lsp", "check", "deleted.md"])
        .output()
        .unwrap();
    assert_eq!(
        output.status.code(),
        Some(7),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    let text = String::from_utf8(output.stdout).unwrap();
    for line in [1, 2] {
        assert!(
            text.contains(&format!("deleted.md:{line}  missing-path  ")),
            "{text}"
        );
    }
    let output = env
        .rimz()
        .args(["lsp", "check", "notes.md"])
        .output()
        .unwrap();
    assert_eq!(
        output.status.code(),
        Some(7),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    assert!(output.stderr.is_empty());
    let text = String::from_utf8(output.stdout).unwrap();
    assert!(
        text.contains("notes.md:10  short-path  unique.rs:1  resolves to src/unique.rs\n"),
        "{text}"
    );
    assert_eq!(text.lines().count(), 7, "{text}");
    for (line, status) in [
        (3, "missing-symbol"),
        (4, "ambiguous-path"),
        (5, "missing-path"),
        (6, "line-outside"),
        (8, "unchecked"),
        (10, "short-path"),
    ] {
        assert!(
            text.contains(&format!("notes.md:{line}  {status}  ")),
            "{text}"
        );
    }
    assert!(text.ends_with("11 anchors in notes.md: 4 ok, 5 failed, 1 unchecked, 1 external\n"));
    let output = env
        .rimz()
        .args(["lsp", "check", "notes.md", "--json"])
        .output()
        .unwrap();
    assert_eq!(output.status.code(), Some(7));
    assert!(output.stderr.is_empty());
    let value: Value = serde_json::from_slice(&output.stdout).unwrap();
    assert_eq!(
        value["summary"],
        json!({"anchors":11,"ok":4,"failed":5,"unchecked":1,"external":1})
    );
    let statuses: Vec<_> = value["anchors"]
        .as_array()
        .unwrap()
        .iter()
        .map(|a| a["status"].as_str().unwrap())
        .collect();
    assert_eq!(
        statuses,
        [
            "ok",
            "ok",
            "missing-symbol",
            "ambiguous-path",
            "missing-path",
            "line-outside",
            "ok",
            "unchecked",
            "external",
            "short-path",
            "ok"
        ]
    );
    assert_eq!(value["anchors"][3]["files"].as_array().unwrap().len(), 2);
    assert_eq!(value["anchors"][9]["path"], "src/unique.rs");
    assert_eq!(value["anchors"][9]["files"], json!([]));
    assert_eq!(value["anchors"][9]["detail"], "resolves to src/unique.rs");
    env.rimz()
        .args(["lsp", "check", "ok.md"])
        .assert()
        .success()
        .stderr("")
        .stdout("4 anchors in ok.md: 3 ok, 0 failed, 0 unchecked, 1 external\n");
    env.rimz()
        .args(["lsp", "check", "missing.md"])
        .assert()
        .code(1)
        .stdout("");
    broker.kill().unwrap();
    broker.wait().unwrap();
    env.rimz()
        .args(["lsp", "check", "ok.md"])
        .assert()
        .code(3)
        .stdout("");
}

#[test]
fn lsp_attach_bridge_resolves_admits_and_versions() {
    let env = Env::new();
    let output = env
        .rimz()
        .args(["lsp", "attach", "--version"])
        .output()
        .unwrap();
    assert!(output.status.success(), "{output:?}");
    assert_eq!(
        String::from_utf8(output.stdout).unwrap(),
        format!("rimz lsp attach {}\n", rimz::build_id::VERSION)
    );
    let stub = crate::common::cargo_bin("lsp-server-stub", env!("CARGO_BIN_EXE_lsp-server-stub"));
    std::fs::write(env.project_root.join("Cargo.toml"), "").unwrap();
    std::fs::write(env.rimz_home().join("config.toml"), format!("[lsp]\nreserve-percent = 0\nreserve-min = '0'\n[lsp.servers.rust]\ncommand = [{}]\nextensions = ['rs']\nroot-markers = ['Cargo.toml']\nmemory-estimate = '1M'\n", serde_json::to_string(&stub).unwrap())).unwrap();
    let first = json!({"jsonrpc":"2.0","id":1,"method":"initialize","params":{"rootUri":url::Url::from_directory_path(&env.project_root).unwrap().to_string()}});
    let mut child = env
        .rimz()
        .args(["lsp", "attach", "--server", "rust", "--stdio"])
        .current_dir(&env.home_root)
        .stdin(std::process::Stdio::piped())
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::piped())
        .spawn()
        .unwrap();
    let mut input = child.stdin.take().unwrap();
    rimz::lsp::protocol::write_frame(&mut input, &first).unwrap();
    let mut output = BufReader::new(child.stdout.take().unwrap());
    let answer = rimz::lsp::protocol::read_frame(&mut output).unwrap();
    assert_eq!(answer["id"], 1);
    assert_eq!(
        answer["result"]["capabilities"]["textDocumentSync"]["change"],
        1
    );
    let status = env
        .rimz()
        .args(["lsp", "status", "--json"])
        .output()
        .unwrap();
    assert!(status.status.success(), "{status:?}");
    let status: Value = serde_json::from_slice(&status.stdout).unwrap();
    assert_eq!(status["attached"][0]["pid"], child.id());
    drop(input);
    let output = child.wait_with_output().unwrap();
    assert!(output.status.success(), "{output:?}");

    let mut child = env
        .rimz()
        .args(["lsp", "attach", "--server", "rust"])
        .stdin(std::process::Stdio::piped())
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::piped())
        .spawn()
        .unwrap();
    let mut input = child.stdin.take().unwrap();
    let mut output = BufReader::new(child.stdout.take().unwrap());
    rimz::lsp::protocol::write_frame(&mut input, &first).unwrap();
    assert_eq!(
        rimz::lsp::protocol::read_frame(&mut output).unwrap()["id"],
        1
    );
    for frame in [
        json!({"jsonrpc":"2.0","method":"initialized","params":{}}),
        json!({"jsonrpc":"2.0","id":2,"method":"shutdown"}),
    ] {
        rimz::lsp::protocol::write_frame(&mut input, &frame).unwrap();
    }
    loop {
        let frame = rimz::lsp::protocol::read_frame(&mut output).unwrap();
        if frame["id"] == 2 {
            assert_eq!(frame["result"], Value::Null);
            assert!(frame.get("error").is_none(), "{frame}");
            break;
        }
    }
    rimz::lsp::protocol::write_frame(&mut input, &json!({"jsonrpc":"2.0","method":"exit"}))
        .unwrap();
    let output = child.wait_with_output().unwrap();
    assert!(output.status.success(), "{output:?}");
    assert!(output.stderr.is_empty(), "{output:?}");
    drop(input);

    let shim_dir = env.home_root.join("bin with ' quote");
    let shim = env
        .rimz()
        .args(["lsp", "shim", "--server", "rust", "--dir"])
        .arg(&shim_dir)
        .output()
        .unwrap();
    assert!(shim.status.success(), "{shim:?}");
    let output = std::process::Command::new(shim_dir.join("rimz-lsp-rust"))
        .arg("--version")
        .output()
        .unwrap();
    assert!(output.status.success(), "{output:?}");
    assert_eq!(
        String::from_utf8(output.stdout).unwrap(),
        format!("rimz lsp attach {}\n", rimz::build_id::VERSION)
    );

    let mut child = env
        .rimz()
        .args(["lsp", "attach", "--server", "rust"])
        .stdin(std::process::Stdio::piped())
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::piped())
        .spawn()
        .unwrap();
    let mut input = child.stdin.take().unwrap();
    let mut output = BufReader::new(child.stdout.take().unwrap());
    rimz::lsp::protocol::write_frame(&mut input, &first).unwrap();
    assert_eq!(
        rimz::lsp::protocol::read_frame(&mut output).unwrap()["id"],
        1
    );
    let root = env.project_root.canonicalize().unwrap();
    let directory = env
        .runtime_root
        .join("rimz/lsp")
        .join(rimz::lsp::registry::key(&root, "rust").unwrap());
    editor_rpc(&directory, json!({"op":"stop","reason":"checkout removed"}));
    while rimz::lsp::protocol::read_frame(&mut output).is_ok() {}
    let output = child.wait_with_output().unwrap();
    assert_eq!(output.status.code(), Some(3), "{output:?}");
    assert_eq!(
        String::from_utf8(output.stderr).unwrap(),
        format!(
            "language server rust for {} is stopped: checkout removed\n",
            root.display()
        )
    );
    drop(input);

    let required = Env::new();
    std::fs::write(required.project_root.join("Cargo.toml"), "").unwrap();
    std::fs::write(required.rimz_home().join("config.toml"), "[lsp]\nreserve-min = '1000000G'\n[lsp.servers.rust]\ncommand = ['/bin/true']\nextensions = ['rs']\nroot-markers = ['Cargo.toml']\npolicy = 'required'\nwait-timeout = '1s'\n").unwrap();
    let mut child = required
        .rimz()
        .args(["lsp", "attach", "--server", "rust"])
        .stdin(std::process::Stdio::piped())
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::piped())
        .spawn()
        .unwrap();
    rimz::lsp::protocol::write_frame(
        child.stdin.as_mut().unwrap(),
        &json!({"jsonrpc":"2.0","id":1,"method":"initialize","params":{}}),
    )
    .unwrap();
    let output = child.wait_with_output().unwrap();
    assert_eq!(output.status.code(), Some(3), "{output:?}");
    assert!(output.stdout.is_empty());
    let stderr = String::from_utf8(output.stderr).unwrap();
    assert!(
        stderr.contains("waiting to start language server rust"),
        "{stderr}"
    );
    assert!(stderr.contains("position 1 in the queue"), "{stderr}");
    assert!(
        stderr.contains("required but memory stayed short for 1s"),
        "{stderr}"
    );
}

/// A broker an agent's `rimz` starts outlives that agent and serves others, so
/// its language server gets the user's temp environment, not the agent's unit.
#[test]
fn lsp_broker_started_from_an_agent_gives_its_server_the_user_tmpdir() {
    let stub = crate::common::cargo_bin("lsp-server-stub", env!("CARGO_BIN_EXE_lsp-server-stub"));
    for saved in ["user-tmp", ""] {
        let env = Env::new();
        let unit = env.home_root.join("unit");
        let user = env.home_root.join("user-tmp");
        std::fs::create_dir_all(&unit).unwrap();
        std::fs::create_dir_all(&user).unwrap();
        let (saved, expected) = if saved.is_empty() {
            (String::new(), "unset|unset|unset".to_owned())
        } else {
            let user = user.display().to_string();
            (user.clone(), format!("{user}|unset|unset"))
        };
        let marker = env.home_root.join("server-env");
        let wrapper = format!(
            "printf '%s|%s|%s' \"${{TMPDIR-unset}}\" \"${{CLAUDE_CODE_TMPDIR-unset}}\" \"${{RIMZ_USER_TMPDIR-unset}}\" > {}; exec {}",
            shlex::try_quote(marker.to_str().unwrap()).unwrap(),
            shlex::try_quote(stub.to_str().unwrap()).unwrap()
        );
        std::fs::write(env.project_root.join("Cargo.toml"), "").unwrap();
        std::fs::write(env.rimz_home().join("config.toml"), format!("[lsp]\nreserve-percent = 0\nreserve-min = '0'\n[lsp.servers.rust]\ncommand = ['sh', '-c', {}]\nextensions = ['rs']\nroot-markers = ['Cargo.toml']\nmemory-estimate = '1M'\n", serde_json::to_string(&wrapper).unwrap())).unwrap();
        let mut child = env
            .rimz()
            .args(["lsp", "attach", "--server", "rust"])
            .env("TMPDIR", &unit)
            .env("RIMZ_USER_TMPDIR", &saved)
            .env("CLAUDE_CODE_TMPDIR", &unit)
            .env("RIMZ_TEMP_ROOT_KEYS", "CLAUDE_CODE_TMPDIR")
            .stdin(std::process::Stdio::piped())
            .stdout(std::process::Stdio::piped())
            .stderr(std::process::Stdio::piped())
            .spawn()
            .unwrap();
        let mut input = child.stdin.take().unwrap();
        let mut output = BufReader::new(child.stdout.take().unwrap());
        rimz::lsp::protocol::write_frame(&mut input, &json!({"jsonrpc":"2.0","id":1,"method":"initialize","params":{"rootUri":url::Url::from_directory_path(&env.project_root).unwrap().to_string()}})).unwrap();
        assert_eq!(
            rimz::lsp::protocol::read_frame(&mut output).unwrap()["id"],
            1
        );
        assert_eq!(
            std::fs::read_to_string(&marker).unwrap(),
            expected,
            "saved {saved:?}"
        );
        drop(input);
        child.kill().unwrap();
        child.wait().unwrap();
    }
}

#[test]
fn lsp_attach_refuses_an_optional_server_that_never_starts() {
    let env = Env::new();
    std::fs::write(env.project_root.join("Cargo.toml"), "").unwrap();
    std::fs::write(env.rimz_home().join("config.toml"), "[lsp.servers.rust]\ncommand = ['/bin/true']\nextensions = ['rs']\nroot-markers = ['Cargo.toml']\npolicy = 'optional'\n").unwrap();
    let mut child = env
        .rimz()
        .args(["lsp", "attach", "--server", "rust"])
        .env("RIMZ_BIN", "/bin/true")
        .stdin(std::process::Stdio::piped())
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::piped())
        .spawn()
        .unwrap();
    rimz::lsp::protocol::write_frame(
        child.stdin.as_mut().unwrap(),
        &json!({"jsonrpc":"2.0","id":1,"method":"initialize","params":{}}),
    )
    .unwrap();
    let output = child.wait_with_output().unwrap();
    assert_eq!(output.status.code(), Some(3), "{output:?}");
    assert!(output.stdout.is_empty(), "{output:?}");
    assert_eq!(
        String::from_utf8(output.stderr).unwrap(),
        "language server rust did not start within 5s; check the server command, or remove [lsp.servers.rust]\n"
    );
}

#[test]
fn lsp_required_launch_waits_then_refuses_before_recording_a_run() {
    let env = Env::new();
    crate::common::write_kind_base(&env, "claude");
    env.install_agent_hooks("claude");
    crate::common::trust_claude_project(&env, &env.project_root);
    let agent_bin = crate::common::write_failing_agent_shim(&env, "claude", 1);
    let shell = crate::common::write_fake_login_shell(&env, "lsp-test-sh", &[]);
    std::fs::write(env.rimz_home().join("loop.toml"), "[broken").unwrap();
    std::fs::write(env.project_root.join("Cargo.toml"), "").unwrap();
    std::fs::write(env.rimz_home().join("config.toml"), "[agents]\nisolation = 'host'\n[lsp]\nreserve-min = '1000000G'\n[lsp.servers.rust]\ncommand = ['/bin/true']\nextensions = ['rs']\nroot-markers = ['Cargo.toml']\npolicy = 'required'\nwait-timeout = '1s'\n").unwrap();
    let output = env
        .rimz()
        .args(["agents", "claude", "inspect", "-p"])
        .env("SHELL", shell)
        .env("PATH", crate::common::path_with_front(&agent_bin))
        .output()
        .unwrap();
    assert!(!output.status.success());
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(
        stderr.contains("waiting to start language server rust"),
        "{stderr}"
    );
    assert!(stderr.contains("position 1 in the queue"), "{stderr}");
    assert!(
        stderr.contains("required but memory stayed short for 1s"),
        "{stderr}"
    );
    assert!(stderr.contains("stop one with rimz lsp stop"), "{stderr}");
    assert!(
        rimz::harness::run::list(env.store().paths())
            .unwrap()
            .is_empty()
    );
    let output = env.rimz().args(["doctor", "--json"]).output().unwrap();
    assert!(output.status.success());
    let report: serde_json::Value = serde_json::from_slice(&output.stdout).unwrap();
    assert_eq!(
        report["lsp"]["ready"]["last_refusal"]["event"],
        "queue_timeout"
    );
}

#[test]
fn lsp_bare_crowded_name_suggests_qualifying_or_a_file_head() {
    let env = outline_recovery_fixture();
    let (mut broker, directory) = editor_broker(&env, "20m");
    env.rimz()
        .args(["lsp", "def", "method"])
        .assert()
        .code(5)
        .stderr("")
        .stdout(concat!(
            "not found: method\n",
            "hint: the server listed 1 symbol, none named exactly method; ",
            "add the item's type or module, or start with its file, ",
            "to search the files it lives in\n",
        ));
    let output = env
        .rimz()
        .args(["lsp", "def", "method", "--json"])
        .assert()
        .code(5)
        .stderr("");
    assert_eq!(
        serde_json::from_slice::<Value>(&output.get_output().stdout).unwrap(),
        json!({"outcome":"not-found","name":"method","candidates":[],"total":0,"truncated":false})
    );
    for target in ["Wrong::method", "lib.rs::Wrong::method"] {
        env.rimz()
            .args(["lsp", "def", target])
            .assert()
            .code(5)
            .stderr("")
            .stdout(format!(
                "not found: {target}; search with find method and rerun with a name or position it lists\n"
            ));
    }
    assert_eq!(
        editor_rpc(&directory, json!({"op":"stop","reason":"checkout removed"}))["ok"],
        true
    );
    broker.wait().unwrap();
}

#[test]
fn lsp_outline_recovery_finds_crowded_methods() {
    for target in ["Type::method", "lib.rs::Type::method"] {
        let requests = recovered_definition(target, "lib.rs", 3, &[]);
        assert_eq!(
            requests
                .iter()
                .filter(|request| request["method"] == "textDocument/documentSymbol")
                .count(),
            1
        );
    }
    let requests = recovered_definition("Type::method", "lib.rs", 3, &["--many-implementations"]);
    assert_eq!(
        requests
            .iter()
            .filter(|request| request["method"] == "textDocument/documentSymbol")
            .count(),
        20
    );
    assert!(!requests.iter().any(|request| {
        request["method"] == "textDocument/documentSymbol"
            && request["params"]["textDocument"]["uri"]
                .as_str()
                .unwrap()
                .ends_with("/impl19.rs")
    }));
}

#[test]
fn lsp_outline_recovery_follows_module_definitions() {
    let requests = recovered_definition("remote::item", "remote.rs", 1, &[]);
    let outlines: Vec<_> = requests
        .iter()
        .filter(|request| request["method"] == "textDocument/documentSymbol")
        .collect();
    assert_eq!(outlines.len(), 1);
    assert!(
        outlines[0]["params"]["textDocument"]["uri"]
            .as_str()
            .unwrap()
            .ends_with("/remote.rs")
    );
}

#[test]
fn lsp_outline_recovery_exact_head_prefers_top_level_without_a_container_lookup() {
    let requests = recovered_definition("remote.rs::item", "remote.rs", 1, &[]);
    assert_eq!(
        requests
            .iter()
            .filter(|request| request["method"] == "workspace/symbol")
            .count(),
        1
    );
    assert_eq!(
        requests
            .iter()
            .filter(|request| request["method"] == "textDocument/documentSymbol")
            .count(),
        1
    );
    assert_eq!(
        requests
            .iter()
            .filter(|request| request["method"] == "textDocument/definition")
            .count(),
        1
    );
    assert!(
        !requests
            .iter()
            .any(|request| request["method"] == "textDocument/implementation")
    );
}

#[test]
fn lsp_outline_recovery_reads_implementation_files_and_filters_the_member_file() {
    for target in ["SplitType::member", "split.rs::SplitType::member"] {
        let requests = recovered_definition(target, "impls/split.rs", 1, &[]);
        assert_eq!(
            requests
                .iter()
                .filter(|request| request["method"] == "textDocument/implementation")
                .count(),
            1
        );
        assert_eq!(
            requests
                .iter()
                .filter(|request| request["method"] == "textDocument/definition")
                .count(),
            2
        );
        let outlines: Vec<_> = requests
            .iter()
            .filter(|request| request["method"] == "textDocument/documentSymbol")
            .collect();
        if target.starts_with("split.rs") {
            assert_eq!(outlines.len(), 1);
            assert!(
                outlines[0]["params"]["textDocument"]["uri"]
                    .as_str()
                    .unwrap()
                    .ends_with("/impls/split.rs")
            );
        } else {
            assert_eq!(outlines.len(), 2);
        }
    }
}

#[test]
fn lsp_outline_recovery_accepts_unsupported_implementation_requests() {
    let requests = recovered_definition("Type::method", "lib.rs", 3, &["--no-implementation"]);
    assert_eq!(
        requests
            .iter()
            .filter(|request| request["method"] == "textDocument/implementation")
            .count(),
        1
    );

    let env = outline_recovery_fixture();
    let (mut broker, directory) = editor_broker_modes(&env, "20m", &["--no-implementation"]);
    env.rimz()
        .args(["lsp", "impl", "Type::method", "--json"])
        .assert()
        .code(1)
        .stderr(
            predicates::str::contains("\"code\":-32601")
                .and(predicates::str::contains("Method not found")),
        );
    assert_eq!(
        editor_rpc(&directory, json!({"op":"stop","reason":"checkout removed"}))["ok"],
        true
    );
    broker.wait().unwrap();
}

fn outline_recovery_fixture() -> Env {
    let env = Env::new();
    std::fs::create_dir(env.project_root.join("impls")).unwrap();
    for (file, source) in [
        (
            "lib.rs",
            "struct Type { field: i32 }\n\nimpl Type {\n    fn method() {}\n}\n\nfn saved() {}\n\nstruct UniqueMember {\nfield: i32,\n}\n\nmod remote;\nstruct SplitType;\n",
        ),
        (
            "remote.rs",
            "\n    fn item() {}\n\n\nmod nested {\n    fn item() {}\n}\n",
        ),
        (
            "impls/split.rs",
            "impl SplitType {\n    fn member() {}\n}\n",
        ),
    ] {
        std::fs::write(env.project_root.join(file), source).unwrap();
    }
    env
}

fn recovered_definition(target: &str, file: &str, line: u32, modes: &[&str]) -> Vec<Value> {
    let env = outline_recovery_fixture();
    let (mut broker, directory) = editor_broker_modes(&env, "20m", modes);
    let output = env
        .rimz()
        .args(["lsp", "def", target, "--json"])
        .assert()
        .success();
    let result: Value = serde_json::from_slice(&output.get_output().stdout).unwrap();
    let position = json!({"line":line,"character":7});
    assert_eq!(
        result,
        json!([{
            "uri":format!("file://{}/{file}", env.project_root.display()),
            "range":{"start":position,"end":position},
            "target":format!("{file}:{}:8", line + 1)
        }])
    );
    let trace = editor_query(&directory, "requests");
    let mut requests = trace["requests"].as_array().unwrap().clone();
    assert_eq!(
        requests.pop().unwrap()["params"],
        json!({"query":"requests"})
    );
    let navigation = requests
        .iter()
        .rev()
        .find(|request| request["method"] == "textDocument/definition")
        .unwrap();
    assert_eq!(
        navigation["params"]["position"],
        json!({"line":line,"character":7})
    );
    assert_eq!(
        navigation["params"]["textDocument"]["uri"],
        format!("file://{}/{file}", env.project_root.display())
    );
    assert_eq!(
        editor_rpc(&directory, json!({"op":"stop","reason":"checkout removed"}))["ok"],
        true
    );
    broker.wait().unwrap();
    requests
}

#[test]
fn lsp_outline_recovery_agrees_with_anchor_checks() {
    let env = outline_recovery_fixture();
    assert!(
        std::process::Command::new("git")
            .current_dir(&env.project_root)
            .args(["init", "-q"])
            .status()
            .unwrap()
            .success()
    );
    std::fs::write(
        env.project_root.join("notes.md"),
        "`lib.rs::Type::method`\n`remote.rs::item`\n",
    )
    .unwrap();
    let (mut broker, directory) = editor_broker(&env, "20m");
    env.rimz()
        .args(["lsp", "check", "notes.md"])
        .assert()
        .success()
        .stdout(predicates::str::contains(
            "2 ok, 0 failed, 0 unchecked, 0 external",
        ));
    for (target, expected) in [
        ("lib.rs::Type::method", "lib.rs:4:8  fn method() {}\n"),
        ("remote.rs::item", "remote.rs:2:8  fn item() {}\n"),
    ] {
        env.rimz()
            .args(["lsp", "def", target])
            .assert()
            .success()
            .stdout(expected);
    }
    assert_eq!(
        editor_rpc(&directory, json!({"op":"stop","reason":"checkout removed"}))["ok"],
        true
    );
    broker.wait().unwrap();
}

const ALIAS_SOURCES: [(&str, &str); 13] = [
    (
        "src/lib.rs",
        "pub mod m;\nmod elsewhere;\nmod same;\nmod user;\npub use m::target as reexported;\n\npub fn via_reexport() -> u32 {\n    reexported(5)\n}\npub use m::target as first;\npub use m::target as second;\nmod chain;\n",
    ),
    (
        "src/chain.rs",
        "use crate::first as second;\n\npub fn chain_caller() -> u32 {\n    second(10)\n}\n",
    ),
    (
        "tests/consumer.rs",
        "use fixture::reexported;\n\nfn consumes_the_reexport() -> u32 {\n    // renamed is private to src/same.rs\n    reexported(9)\n}\n",
    ),
    (
        "fuzz/not_loaded.rs",
        "fn stray() -> u32 {\n    reexported()\n}\n",
    ),
    (
        "target/debug/skipped.rs",
        "fn skipped() -> u32 {\n    reexported()\n}\n",
    ),
    (
        ".hidden/skipped.rs",
        "fn skipped() -> u32 {\n    reexported()\n}\n",
    ),
    ("worktrees/feat/.git", "gitdir: ../../.git/worktrees/feat\n"),
    (
        "worktrees/feat/src/lib.rs",
        "fn skipped() -> u32 {\n    reexported()\n}\n",
    ),
    (
        "src/m.rs",
        "pub fn target(x: u32) -> u32 {\n    x + 1\n}\n\npub fn plain_caller() -> u32 {\n    target(1)\n}\n\npub fn address() -> usize {\n    target as usize\n}\n",
    ),
    (
        "src/same.rs",
        "use crate::m::target as renamed;\n\npub fn same_alias_caller() -> u32 {\n    renamed(2)\n}\n\npub fn shadowed() -> u32 {\n    let renamed = 7;\n    // renamed in a comment\n    renamed + \"renamed\".len() as u32\n}\n\npub fn both_ways() -> u32 {\n    crate::m::target(1) + renamed(2)\n}\n\n#[cfg(test)]\n#[path = \"same_tests.rs\"]\nmod tests;\n",
    ),
    (
        "src/same_tests.rs",
        "use super::*;\n\nfn calls_through_the_alias() -> u32 {\n    renamed(8)\n}\n",
    ),
    (
        "src/user.rs",
        "use crate::reexported as again;\nuse crate::reexported;\n\npub fn reexport_caller() -> u32 {\n    reexported(6)\n}\n\npub fn chained_caller() -> u32 {\n    again(7)\n}\n",
    ),
    (
        "src/elsewhere.rs",
        "pub fn reexported() -> u32 {\n    0\n}\n\npub fn local_caller() -> u32 {\n    reexported()\n}\n",
    ),
];

/// The 0-based line and column of the `nth` whole-identifier `name` on 1-based `line` of an
/// `ALIAS_SOURCES` file.
#[track_caller]
fn alias_token(path: &str, line: usize, name: &str, nth: usize) -> (usize, usize) {
    let source = ALIAS_SOURCES
        .iter()
        .find(|(file, _)| *file == path)
        .unwrap()
        .1;
    let text = source.lines().nth(line - 1).unwrap();
    let identifier = |c: Option<char>| c.is_some_and(|c| c.is_alphanumeric() || c == '_');
    let column = text
        .match_indices(name)
        .map(|(at, _)| at)
        .filter(|at| {
            !identifier(text[..*at].chars().next_back())
                && !identifier(text[at + name.len()..].chars().next())
        })
        .nth(nth)
        .unwrap_or_else(|| panic!("no {name} #{nth} on {path}:{line}: {text}"));
    (line - 1, column)
}

fn alias_key(path: &str, line: usize, name: &str, nth: usize) -> String {
    let (line, column) = alias_token(path, line, name, nth);
    format!("{path}:{line}:{column}")
}

fn alias_range(path: &str, line: usize, name: &str, nth: usize) -> Value {
    let (line, column) = alias_token(path, line, name, nth);
    json!({"start":{"line":line,"character":column},"end":{"line":line,"character":column + name.len()}})
}

fn alias_location(env: &Env, path: &str, line: usize, name: &str, nth: usize) -> Value {
    json!({"uri":format!("file://{}/{path}", env.project_root.display()),"range":alias_range(path, line, name, nth)})
}

/// A function's call-hierarchy item and outline node, spanning 1-based lines `start` to `end`.
fn alias_function(env: &Env, path: &str, name: &str, start: usize, end: usize) -> (Value, Value) {
    let range =
        json!({"start":{"line":start - 1,"character":0},"end":{"line":end - 1,"character":1}});
    let selection = alias_range(path, start, name, 0);
    (
        json!({"name":name,"kind":12,"uri":format!("file://{}/{path}", env.project_root.display()),"range":range,"selectionRange":selection}),
        json!({"name":name,"kind":12,"range":range,"selectionRange":selection,"children":[]}),
    )
}

/// The alias-blind answers rust-analyzer gives over `ALIAS_SOURCES`, in a workspace with no Git:
/// references and incoming calls list only tokens spelled `target`, definition resolves every
/// alias-spelled token, and a file outside the loaded crates (`fuzz/`) answers an error.
fn alias_fixture() -> (Env, std::process::Child, std::path::PathBuf) {
    let env = Env::new();
    for (path, source) in ALIAS_SOURCES {
        let path = env.project_root.join(path);
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(path, source).unwrap();
    }
    let functions = [
        ("src/lib.rs", "via_reexport", 7, 9),
        ("src/m.rs", "target", 1, 3),
        ("src/m.rs", "plain_caller", 5, 7),
        ("src/m.rs", "address", 9, 11),
        ("src/same.rs", "same_alias_caller", 3, 5),
        ("src/same.rs", "shadowed", 7, 11),
        ("src/same.rs", "both_ways", 13, 15),
        ("src/same_tests.rs", "calls_through_the_alias", 3, 5),
        ("src/user.rs", "reexport_caller", 4, 6),
        ("src/user.rs", "chained_caller", 8, 10),
        ("src/elsewhere.rs", "reexported", 1, 3),
        ("src/elsewhere.rs", "local_caller", 5, 7),
        ("src/chain.rs", "chain_caller", 3, 5),
        ("tests/consumer.rs", "consumes_the_reexport", 3, 6),
    ];
    let item = |name| {
        let (path, name, start, end) = functions.iter().find(|f| f.1 == name).unwrap();
        alias_function(&env, path, name, *start, *end).0
    };
    let mut outlines = serde_json::Map::new();
    for (path, name, start, end) in functions {
        let node = alias_function(&env, path, name, start, end).1;
        outlines
            .entry(path)
            .or_insert_with(|| json!([]))
            .as_array_mut()
            .unwrap()
            .push(node);
    }
    let target = alias_location(&env, "src/m.rs", 1, "target", 0);
    let mut definitions = serde_json::Map::new();
    for (path, line, name, nth) in [
        ("src/m.rs", 1, "target", 0),
        ("src/lib.rs", 5, "reexported", 0),
        ("src/lib.rs", 8, "reexported", 0),
        ("src/same.rs", 1, "renamed", 0),
        ("src/same.rs", 4, "renamed", 0),
        ("src/same.rs", 14, "renamed", 0),
        ("src/same_tests.rs", 4, "renamed", 0),
        ("src/user.rs", 1, "reexported", 0),
        ("src/user.rs", 1, "again", 0),
        ("src/user.rs", 2, "reexported", 0),
        ("src/user.rs", 5, "reexported", 0),
        ("src/user.rs", 9, "again", 0),
        ("src/lib.rs", 10, "first", 0),
        ("src/lib.rs", 11, "second", 0),
        ("src/chain.rs", 1, "first", 0),
        ("src/chain.rs", 1, "second", 0),
        ("src/chain.rs", 4, "second", 0),
        ("tests/consumer.rs", 1, "reexported", 0),
        ("tests/consumer.rs", 5, "reexported", 0),
    ] {
        definitions.insert(alias_key(path, line, name, nth), json!([target]));
    }
    definitions.insert(
        alias_key("fuzz/not_loaded.rs", 2, "reexported", 0),
        json!({"error":{"code":-32603,"message":"file not found: fuzz/not_loaded.rs"}}),
    );
    let local = alias_location(&env, "src/same.rs", 8, "renamed", 0);
    for (line, nth) in [(8, 0), (10, 0)] {
        definitions.insert(
            alias_key("src/same.rs", line, "renamed", nth),
            json!([local]),
        );
    }
    let item_elsewhere = alias_location(&env, "src/elsewhere.rs", 1, "reexported", 0);
    for line in [1, 6] {
        definitions.insert(
            alias_key("src/elsewhere.rs", line, "reexported", 0),
            json!([item_elsewhere]),
        );
    }
    let call = |name, path, line| json!({"from":item(name),"fromRanges":[alias_range(path, line, "target", 0)]});
    let answers = json!({
        "textDocument/references": {
            alias_key("src/m.rs", 1, "target", 0): [
                target,
                alias_location(&env, "src/m.rs", 6, "target", 0),
                alias_location(&env, "src/m.rs", 10, "target", 0),
                alias_location(&env, "src/lib.rs", 5, "target", 0),
                alias_location(&env, "src/same.rs", 1, "target", 0),
                alias_location(&env, "src/same.rs", 14, "target", 0),
                alias_location(&env, "src/lib.rs", 10, "target", 0),
                alias_location(&env, "src/lib.rs", 11, "target", 0),
            ],
            alias_key("src/lib.rs", 7, "via_reexport", 0): [
                alias_location(&env, "src/lib.rs", 7, "via_reexport", 0),
            ],
        },
        "textDocument/prepareCallHierarchy": {
            alias_key("src/m.rs", 1, "target", 0): [item("target")],
            alias_key("src/lib.rs", 7, "via_reexport", 0): [item("via_reexport")],
        },
        "callHierarchy/incomingCalls": {
            alias_key("src/m.rs", 1, "target", 0): [
                call("plain_caller", "src/m.rs", 6),
                call("address", "src/m.rs", 10),
                call("both_ways", "src/same.rs", 14),
            ],
            alias_key("src/lib.rs", 7, "via_reexport", 0): [],
        },
        "textDocument/definition": definitions,
        "textDocument/documentSymbol": outlines,
    });
    std::fs::write(
        env.project_root.join("stub-answers.json"),
        answers.to_string(),
    )
    .unwrap();
    let stub = crate::common::cargo_bin("lsp-server-stub", env!("CARGO_BIN_EXE_lsp-server-stub"));
    let (broker, directory) = editor_broker_config(
        &env,
        "20m",
        json!({"kind":"rust-analyzer","command":[stub],"extensions":["rs"],"root-markers":["Cargo.toml"],"memory-estimate":"1M"}),
    );
    (env, broker, directory)
}

fn stop_broker(mut broker: std::process::Child, directory: &Path) {
    assert_eq!(
        editor_rpc(directory, json!({"op":"stop","reason":"checkout removed"}))["ok"],
        true
    );
    broker.wait().unwrap();
}

/// A `json` answer's entries split into the server's (its `target` keys removed) and the
/// `(target, alias)` of each entry the alias pass added.
fn split_alias_entries(json: &[u8], target_of: &str) -> (Value, Vec<(String, String)>) {
    let entries: Vec<Value> = serde_json::from_slice(json).unwrap();
    let mut server = Vec::new();
    let mut added = Vec::new();
    for mut entry in entries {
        let holder = if target_of.is_empty() {
            &mut entry
        } else {
            &mut entry[target_of]
        };
        let target = holder
            .as_object_mut()
            .unwrap()
            .remove("target")
            .unwrap_or_else(|| panic!("entry without a target: {holder}"));
        match entry.get("alias") {
            Some(alias) => added.push((
                target.as_str().unwrap().to_owned(),
                alias.as_str().unwrap().to_owned(),
            )),
            None => server.push(entry),
        }
    }
    added.sort();
    (Value::Array(server), added)
}

#[test]
fn lsp_refs_and_callers_list_uses_reached_through_an_alias() {
    let (env, broker, directory) = alias_fixture();
    env.rimz()
        .args(["lsp", "refs", "src/m.rs:1:8"])
        .assert()
        .success()
        .stdout(concat!(
            "src/chain.rs\n",
            "  1:12  use crate::first as second;\n",
            "  4:5  second(10)\n",
            "src/lib.rs\n",
            "  5:12  pub use m::target as reexported;\n",
            "  8:5  reexported(5)\n",
            "  10:12  pub use m::target as first;\n",
            "  11:12  pub use m::target as second;\n",
            "src/m.rs\n",
            "  1:8  pub fn target(x: u32) -> u32 {\n",
            "  6:5  target(1)\n",
            "  10:5  target as usize\n",
            "src/same.rs\n",
            "  1:15  use crate::m::target as renamed;\n",
            "  4:5  renamed(2)\n",
            "  14:15  crate::m::target(1) + renamed(2)\n",
            "  14:27  crate::m::target(1) + renamed(2)\n",
            "src/user.rs\n",
            "  1:12  use crate::reexported as again;\n",
            "  2:12  use crate::reexported;\n",
            "  5:5  reexported(6)\n",
            "  9:5  again(7)\n",
            "tests:\n",
            "src/same_tests.rs\n",
            "  4:5  renamed(8)\n",
            "tests/consumer.rs\n",
            "  1:14  use fixture::reexported;\n",
            "  5:5  reexported(9)\n",
        ));
    let definitions: Vec<_> = editor_query(&directory, "requests")["requests"]
        .as_array()
        .unwrap()
        .iter()
        .filter(|request| request["method"] == "textDocument/definition")
        .map(|request| {
            let uri = request["params"]["textDocument"]["uri"].as_str().unwrap();
            let path = uri
                .strip_prefix(&format!("file://{}/", env.project_root.display()))
                .unwrap_or(uri);
            (
                path.to_owned(),
                request["params"]["position"]["line"].as_u64().unwrap(),
            )
        })
        .collect();
    assert!(
        definitions.contains(&("fuzz/not_loaded.rs".into(), 1)),
        "{definitions:?}"
    );
    let skipped = |(path, line): &&(String, u64)| {
        path.starts_with("target/")
            || path.starts_with(".hidden/")
            || path.starts_with("worktrees/")
            || (path == "tests/consumer.rs" && *line == 3)
    };
    assert_eq!(
        definitions.iter().filter(skipped).collect::<Vec<_>>(),
        Vec::<&(String, u64)>::new()
    );
    let callers = concat!(
        "src/chain.rs\n",
        "  3:8  chain_caller\n",
        "src/lib.rs\n",
        "  7:8  via_reexport\n",
        "src/m.rs\n",
        "  5:8  plain_caller\n",
        "  9:8  address\n",
        "src/same.rs\n",
        "  3:8  same_alias_caller\n",
        "  13:8  both_ways\n",
        "src/user.rs\n",
        "  4:8  reexport_caller\n",
        "  8:8  chained_caller\n",
        "tests:\n",
        "src/same_tests.rs\n",
        "  3:4  calls_through_the_alias\n",
        "tests/consumer.rs\n",
        "  3:4  consumes_the_reexport\n",
    );
    env.rimz()
        .args(["lsp", "callers", "src/m.rs:1:8"])
        .assert()
        .success()
        .stdout(callers);
    let mut server = crate::mcp_server::serve(&env, &[]);
    server.initialize();
    let (text, is_error) = server.call(
        1,
        "lsp",
        json!({"verb": "callers", "targets": ["src/m.rs:1:8"], "cwd": env.project_root}),
    );
    assert!(!is_error, "{text}");
    assert_eq!(text.trim_end(), callers.trim_end());

    let answers: Value = serde_json::from_str(
        &std::fs::read_to_string(env.project_root.join("stub-answers.json")).unwrap(),
    )
    .unwrap();
    let key = alias_key("src/m.rs", 1, "target", 0);
    let output = env
        .rimz()
        .args(["lsp", "refs", "src/m.rs:1:8", "--json"])
        .assert()
        .success();
    let (served, added) = split_alias_entries(&output.get_output().stdout, "");
    assert_eq!(served, answers["textDocument/references"][&key]);
    let pairs = |pairs: &[(&str, &str)]| {
        pairs
            .iter()
            .map(|(target, alias)| ((*target).to_owned(), (*alias).to_owned()))
            .collect::<Vec<_>>()
    };
    assert_eq!(
        added,
        pairs(&[
            ("src/chain.rs:1:12", "first"),
            ("src/chain.rs:4:5", "second"),
            ("src/lib.rs:8:5", "reexported"),
            ("src/same.rs:14:27", "renamed"),
            ("src/same.rs:4:5", "renamed"),
            ("src/same_tests.rs:4:5", "renamed"),
            ("src/user.rs:1:12", "reexported"),
            ("src/user.rs:2:12", "reexported"),
            ("src/user.rs:5:5", "reexported"),
            ("src/user.rs:9:5", "again"),
            ("tests/consumer.rs:1:14", "reexported"),
            ("tests/consumer.rs:5:5", "reexported"),
        ])
    );
    let entries: Vec<Value> = serde_json::from_slice(&output.get_output().stdout).unwrap();
    let mut positions: Vec<_> = entries.iter().map(|entry| &entry["target"]).collect();
    positions.sort_by_key(|target| target.to_string());
    positions.dedup();
    assert_eq!(positions.len(), entries.len(), "{entries:?}");
    for entry in entries.iter().filter(|entry| entry.get("alias").is_some()) {
        let keys: Vec<_> = entry.as_object().unwrap().keys().cloned().collect();
        assert_eq!(keys, ["alias", "range", "target", "uri"], "{entry}");
    }
    let output = env
        .rimz()
        .args(["lsp", "callers", "src/m.rs:1:8", "--json"])
        .assert()
        .success();
    let (served, added) = split_alias_entries(&output.get_output().stdout, "from");
    assert_eq!(served, answers["callHierarchy/incomingCalls"][&key]);
    assert_eq!(
        added,
        pairs(&[
            ("src/chain.rs:3:8", "second"),
            ("src/lib.rs:7:8", "reexported"),
            ("src/same.rs:13:8", "renamed"),
            ("src/same.rs:3:8", "renamed"),
            ("src/same_tests.rs:3:4", "renamed"),
            ("src/user.rs:4:8", "reexported"),
            ("src/user.rs:8:8", "again"),
            ("tests/consumer.rs:3:4", "reexported"),
        ])
    );
    let entries: Vec<Value> = serde_json::from_slice(&output.get_output().stdout).unwrap();
    let chained = entries
        .iter()
        .find(|entry| entry["alias"] == "again")
        .unwrap();
    assert_eq!(
        chained["fromRanges"],
        json!([alias_range("src/user.rs", 9, "again", 0)])
    );
    let both_ways: Vec<_> = entries
        .iter()
        .filter(|entry| entry["from"]["name"] == "both_ways")
        .map(|entry| (entry.get("alias").cloned(), entry["fromRanges"].clone()))
        .collect();
    assert_eq!(
        both_ways,
        [
            (None, json!([alias_range("src/same.rs", 14, "target", 0)])),
            (
                Some(json!("renamed")),
                json!([alias_range("src/same.rs", 14, "renamed", 0)])
            ),
        ]
    );
    stop_broker(broker, &directory);
}

#[test]
fn lsp_alias_pass_sends_nothing_more_without_an_as_after_a_reference() {
    let (env, broker, directory) = alias_fixture();
    let sent = || {
        editor_query(&directory, "requests")["requests"]
            .as_array()
            .unwrap()
            .iter()
            .filter(|request| request["params"] != json!({"query":"requests"}))
            .map(|request| request["method"].as_str().unwrap().to_owned())
            .collect::<Vec<_>>()
    };
    let mut before = sent().len();
    for (verb, methods) in [
        ("refs", &["textDocument/references"][..]),
        (
            "callers",
            &[
                "textDocument/prepareCallHierarchy",
                "callHierarchy/incomingCalls",
                "textDocument/references",
            ][..],
        ),
    ] {
        env.rimz()
            .args(["lsp", verb, "src/lib.rs:7:8", "--json"])
            .assert()
            .success();
        let requests = sent();
        assert_eq!(requests[before..], *methods, "{verb}: {requests:?}");
        before = requests.len();
    }
    stop_broker(broker, &directory);
}

#[test]
fn lsp_broker_starts_lazily_watches_saves_and_restarts() {
    use serde_json::{Value, json};
    use std::io::{BufRead, BufReader, Write};
    use std::os::unix::net::UnixStream;
    use std::process::Stdio;
    use std::time::{Duration, Instant};

    let env = Env::new();
    let (mut broker, directory, request) =
        start_stub_broker(&env, env.project_root.join("parent-project"));
    let rpc = |value: Value| -> Value {
        let mut stream = UnixStream::connect(directory.join("sock")).unwrap();
        stream
            .set_read_timeout(Some(Duration::from_secs(15)))
            .unwrap();
        writeln!(stream, "{value}").unwrap();
        let mut response = String::new();
        BufReader::new(stream).read_line(&mut response).unwrap();
        serde_json::from_str(&response).unwrap()
    };
    let pid = std::process::id();
    let status = rpc(json!({"op": "status"}));
    assert!(status["state"].get("dormant").is_some(), "{status}");
    assert!(status["server_pid"].is_null());
    let lease = json!({"op": "lease", "pid": pid, "start_token": rimz::proc::process_start_token(pid).unwrap()});
    assert_eq!(rpc(lease.clone())["ok"], true);
    assert_eq!(rpc(lease)["ok"], true);
    assert_eq!(
        rpc(json!({"op": "status"}))["leases"]
            .as_array()
            .unwrap()
            .len(),
        1
    );
    let query = |name| {
        rpc(
            json!({"op": "query", "method": "workspace/symbol", "params": {"query": name}, "wait_ms": 4000}),
        )
    };
    assert_eq!(query("symbol")["result"], json!([]));
    let status = rpc(json!({"op": "status"}));
    assert_eq!(status["state"], "ready");
    assert_eq!(status["request_count"], 0);
    assert!(status["last_request_at_ms"].is_u64());
    let published: Value =
        serde_json::from_slice(&std::fs::read(directory.join("entry.json")).unwrap()).unwrap();
    assert_eq!(
        published["last_request_at_ms"],
        status["last_request_at_ms"]
    );
    let server_pid = status["server_pid"].as_u64().unwrap();
    assert_eq!(
        std::fs::read_to_string(format!("/proc/{server_pid}/oom_score_adj"))
            .unwrap()
            .trim(),
        "800"
    );
    std::fs::write(env.project_root.join("lib.rs"), "fn saved() {}\n").unwrap();
    let deadline = Instant::now() + Duration::from_secs(2);
    loop {
        let response = query("changes");
        if response["result"]["changes"]
            .as_array()
            .is_some_and(|changes| {
                changes
                    .iter()
                    .any(|change| change["uri"].as_str().unwrap().ends_with("/lib.rs"))
            })
        {
            break;
        }
        assert!(
            Instant::now() < deadline,
            "save never reached server: {response}"
        );
        std::thread::sleep(Duration::from_millis(25));
    }
    env.rimz()
        .args(["lsp", "hover", "lib.rs:1:4"])
        .assert()
        .success()
        .stdout("fixture hover\n");
    env.rimz()
        .args(["lsp", "find", "anything", "--json"])
        .assert()
        .success()
        .stdout("[]\n");
    std::fs::write(env.project_root.join("empty.rs"), "").unwrap();
    for verb in ["def", "refs", "impl", "callers", "callees", "symbols"] {
        let target = if verb == "symbols" {
            "empty.rs"
        } else {
            "lib.rs:1:4"
        };
        env.rimz()
            .args(["lsp", verb, target, "--json"])
            .assert()
            .success()
            .stdout("[]\n");
    }
    env.rimz()
        .args(["lsp", "def", "alias"])
        .assert()
        .success()
        .stdout("/fixture/definition.rs:1:1\n");
    for name in [
        "deep::pathed",
        "crate::deep::pathed",
        "deep::pathed::pathed",
        "pathed()",
        "a::twin",
    ] {
        env.rimz()
            .args(["lsp", "def", name])
            .assert()
            .success()
            .stderr("")
            .stdout(if name == "a::twin" {
                "src/a.rs:1:1\n"
            } else {
                "src/deep/pathed.rs:1:1\n"
            });
    }
    for (verb, method) in [
        ("def", "textDocument/definition"),
        ("refs", "textDocument/references"),
        ("hover", "textDocument/hover"),
        ("impl", "textDocument/implementation"),
        ("callers", "textDocument/prepareCallHierarchy"),
        ("callees", "textDocument/prepareCallHierarchy"),
    ] {
        for target in ["Type::field", "lib.rs::Type::field"] {
            env.rimz().args(["lsp", verb, target]).assert().success();
            let trace = query("requests");
            let requests = trace["result"]["requests"].as_array().unwrap();
            let navigation = &requests[requests.len() - 2];
            assert_eq!(navigation["method"], method, "{target}");
            assert_eq!(
                navigation["params"]["position"],
                json!({"line":1,"character":0})
            );
            assert_eq!(
                navigation["params"]["textDocument"]["uri"],
                format!("file://{}/lib.rs", env.project_root.display())
            );
        }
    }
    env.rimz()
        .args(["lsp", "def", "a/lib.rs::TwinType::field"])
        .assert()
        .success();
    env.rimz()
        .args(["lsp", "def", "empty.rs::Type::field"])
        .assert()
        .code(5)
        .stdout("not found: empty.rs::Type::field; search with find field and rerun with a name or position it lists\n");
    for name in ["Type::nosuch", "Wrong::field", "field"] {
        env.rimz()
            .args(["lsp", "def", name])
            .assert()
            .code(5)
            .stdout(format!(
                "not found: {name}; search with find {} and rerun with a name or position it lists\n",
                name.rsplit("::").next().unwrap()
            ));
    }
    env.rimz().args(["lsp", "def", "TwinType::field"]).assert().code(6).stdout("ambiguous: 2 symbols named TwinType::field; rerun with one of these names or a position\nfield a::TwinType::field  a/lib.rs:2:1\nfield b::TwinType::field  b/lib.rs:2:1\n");
    let outline_requests = || {
        query("requests")["result"]["requests"]
            .as_array()
            .unwrap()
            .iter()
            .filter(|request| request["method"] == "textDocument/documentSymbol")
            .count()
    };
    let recovery_requests = || {
        query("requests")["result"]["requests"]
            .as_array()
            .unwrap()
            .iter()
            .filter(|request| {
                matches!(
                    request["method"].as_str(),
                    Some(
                        "textDocument/documentSymbol"
                            | "textDocument/definition"
                            | "textDocument/implementation"
                    )
                )
            })
            .count()
    };
    let requests_before = recovery_requests();
    env.rimz()
        .args(["lsp", "def", "BroadType::field"])
        .assert()
        .code(5)
        .stdout("not found: BroadType::field; search with find field and rerun with a name or position it lists\n");
    assert_eq!(recovery_requests(), requests_before);
    let definition_requests = || {
        query("requests")["result"]["requests"]
            .as_array()
            .unwrap()
            .iter()
            .filter(|request| request["method"] == "textDocument/definition")
            .count()
    };
    for (name, code, header) in [
        (
            "Wrong::Many",
            5,
            "not found: Wrong::Many; up to 45 other symbols named Many; rerun with one of these names or a position",
        ),
        (
            "Many",
            6,
            "ambiguous: up to 45 symbols named Many; rerun with one of these names or a position",
        ),
    ] {
        let before = definition_requests();
        let outlines_before = outline_requests();
        let output = env.rimz().args(["lsp", "def", name]).output().unwrap();
        assert_eq!(output.status.code(), Some(code));
        assert_eq!(definition_requests() - before, 30, "{name}");
        assert_eq!(outline_requests(), outlines_before, "{name}");
        let text = String::from_utf8(output.stdout).unwrap();
        assert_eq!(text.lines().next().unwrap(), header);
        assert_eq!(text.lines().count(), 22);
        assert!(text.ends_with("25 more; narrow with a qualifier or use find\n"));
    }
    let before = definition_requests();
    let output = env
        .rimz()
        .args(["lsp", "def", "Wrong::Many", "--json"])
        .output()
        .unwrap();
    assert_eq!(output.status.code(), Some(5));
    assert_eq!(definition_requests() - before, 30);
    let output: Value = serde_json::from_slice(&output.stdout).unwrap();
    assert_eq!(output["total"], 45);
    assert_eq!(output["truncated"], true);
    assert_eq!(output["candidates"].as_array().unwrap().len(), 30);
    for name in [
        "a::TwinType::field",
        "b::TwinType::field",
        "UniqueMember::field",
    ] {
        env.rimz().args(["lsp", "def", name]).assert().success();
    }
    env.rimz().args(["lsp", "def", "wrong::pathed"]).assert().code(5).stderr("").stdout("not found: wrong::pathed; 1 other symbol named pathed; rerun with one of these names or a position\nfunction deep::pathed::pathed  src/deep/pathed.rs:1:1\n");
    env.rimz()
        .args(["lsp", "def", "nosuch"])
        .assert()
        .code(5)
        .stderr("")
        .stdout("not found: nosuch; search with find nosuch and rerun with a name or position it lists\n");
    env.rimz().args(["lsp", "def", "twin"]).assert().code(6).stderr("").stdout("ambiguous: 2 symbols named twin; rerun with one of these names or a position\nfunction a::twin  src/a.rs:1:1\nfunction b::twin  src/b.rs:1:1\n");
    for (name, code, outcome, candidates) in [
        ("nosuch", 5, "not-found", json!([])),
        (
            "twin",
            6,
            "ambiguous",
            json!([
                {"name": "a::twin", "kind": "function", "position": "src/a.rs:1:1",
                    "target": "src/a.rs:1:1"},
                {"name": "b::twin", "kind": "function", "position": "src/b.rs:1:1",
                    "target": "src/b.rs:1:1"}
            ]),
        ),
    ] {
        let output = env
            .rimz()
            .args(["lsp", "def", name, "--json"])
            .output()
            .unwrap();
        assert_eq!(output.status.code(), Some(code));
        assert!(output.stderr.is_empty());
        assert_eq!(
            serde_json::from_slice::<Value>(&output.stdout).unwrap(),
            json!({"outcome": outcome, "name": name, "total": candidates.as_array().unwrap().len(), "truncated": false, "candidates": candidates})
        );
    }
    env.rimz().args(["lsp", "find", "work"]).assert().success().stdout("function w::work  src/w.rs:1:1\nfunction w::worker  src/w.rs:1:1\nfunction r::rework  src/r.rs:1:1\nfunction u::unrelated  src/u.rs:1:1\n");
    for json in [false, true] {
        let targets = ["alias", "nosuch", "twin", "alias"];
        let mut blocks = Vec::new();
        let mut values = Vec::new();
        for target in targets {
            let mut command = env.rimz();
            command.args(["lsp", "def", target]);
            if json {
                command.arg("--json");
            }
            let output = command.output().unwrap();
            let code = output.status.code().unwrap();
            if json {
                let mut value: Value = serde_json::from_slice(&output.stdout).unwrap();
                if code == 0 {
                    value = json!({"outcome": "answer", "result": value});
                }
                value["target"] = target.into();
                value["exit"] = code.into();
                values.push(value);
            } else {
                blocks.push(format!(
                    "==> {target} <==\n{}",
                    String::from_utf8(output.stdout).unwrap()
                ));
            }
        }
        let mut command = env.rimz();
        command.args(["lsp", "def"]).args(targets);
        if json {
            command.arg("--json");
        }
        let output = command.output().unwrap();
        assert_eq!(output.status.code(), Some(6));
        assert!(output.stderr.is_empty());
        if json {
            assert_eq!(
                serde_json::from_slice::<Value>(&output.stdout).unwrap(),
                json!(values)
            );
        } else {
            assert_eq!(String::from_utf8(output.stdout).unwrap(), blocks.join("\n"));
        }
    }
    std::fs::write(env.project_root.join("x.py"), "pass\n").unwrap();
    env.rimz().args(["lsp", "def", "alias", "x.py:1:1"]).assert().code(1).stderr("").stdout(
        "==> alias <==\n/fixture/definition.rs:1:1\n\n==> x.py:1:1 <==\nerror: no language server handles .py files (rust covers .rs); use grep for this target\n"
    );
    env.rimz().args(["lsp", "find", "work", "--limit", "1"]).assert().success().stdout("4 symbols (showing 1, tests last)\nfunction w::work  src/w.rs:1:1\n3 more; add --limit N or --all\n");
    for verb in ["refs", "impl", "callers", "callees", "find"] {
        for flags in [
            &["--limit", "1", "--json"][..],
            &["--all", "--json"],
            &["--limit", "1", "--all"],
            &["--limit", "0"],
        ] {
            env.rimz()
                .args(["lsp", verb, "work"])
                .args(flags)
                .assert()
                .code(2);
        }
    }
    for verb in ["def", "hover", "symbols"] {
        for flags in [&["--limit", "1"][..], &["--all"]] {
            env.rimz()
                .args(["lsp", verb, "work"])
                .args(flags)
                .assert()
                .code(2);
        }
    }
    let output = env
        .rimz()
        .args(["lsp", "find", "work", "--json"])
        .output()
        .unwrap();
    assert!(output.status.success());
    assert_eq!(
        serde_json::from_slice::<Value>(&output.stdout)
            .unwrap()
            .as_array()
            .unwrap()
            .len(),
        4
    );
    env.rimz().args(["lsp", "find", "work", "--all"]).assert().success().stdout("function w::work  src/w.rs:1:1\nfunction w::worker  src/w.rs:1:1\nfunction r::rework  src/r.rs:1:1\nfunction u::unrelated  src/u.rs:1:1\n");
    for args in [
        &["lsp", "find", "work"][..],
        &["lsp", "def", "nosuch"],
        &["lsp", "def", "alias", "nosuch"],
        &["lsp", "list", "--json"],
    ] {
        let (reader, writer) = std::io::pipe().unwrap();
        drop(reader);
        let output = env
            .rimz()
            .args(args)
            .stdout(Stdio::from(writer))
            .output()
            .unwrap();
        assert_eq!(output.status.code(), Some(0), "{args:?}");
        assert!(output.stderr.is_empty(), "{args:?}: {output:?}");
    }
    env.rimz()
        .args(["lsp", "callees", "lib.rs:1:4", "--external", "--json"])
        .assert()
        .success()
        .stdout("[]\n");
    for verb in ["def", "hover", "symbols"] {
        env.rimz()
            .args(["lsp", verb, "lib.rs:1:4", "--external"])
            .assert()
            .code(2);
    }
    for verb in ["refs", "impl", "find"] {
        env.rimz()
            .args(["lsp", verb, "lib.rs:1:4", "--external"])
            .assert()
            .success()
            .stdout("no results\n");
    }
    let mut owner = std::process::Command::new("sleep")
        .arg("30")
        .spawn()
        .unwrap();
    let owner_pid = owner.id();
    assert_eq!(
        rpc(
            json!({"op": "lease", "launch_id": "reaped", "pid": owner_pid, "start_token": rimz::proc::process_start_token(owner_pid).unwrap()})
        )["ok"],
        true
    );
    owner.kill().unwrap();
    owner.wait().unwrap();
    let deadline = Instant::now() + Duration::from_secs(7);
    while rpc(json!({"op": "status"}))["leases"]
        .as_array()
        .unwrap()
        .len()
        != 1
    {
        assert!(Instant::now() < deadline, "dead lease was not reaped");
        std::thread::sleep(Duration::from_millis(25));
    }
    env.rimz().args(["lsp", "stop"]).assert().success();
    let wait_dormant = |reason: &str, timeout: Duration| {
        let deadline = Instant::now() + timeout;
        loop {
            let status = rpc(json!({"op": "status"}));
            if status["state"]["dormant"]["reason"] == reason && status["server_pid"].is_null() {
                return status;
            }
            assert!(Instant::now() < deadline, "not dormant: {status}");
            std::thread::sleep(Duration::from_millis(20));
        }
    };
    wait_dormant("stopped by hand", Duration::from_secs(3));
    env.rimz()
        .args(["lsp", "find", "anything", "--json"])
        .assert()
        .success()
        .stdout("[]\n");
    let status = rpc(json!({"op": "status"}));
    assert_eq!(status["restarts"], 1);
    assert_ne!(status["server_pid"], server_pid);
    nix::sys::signal::kill(
        nix::unistd::Pid::from_raw(status["server_pid"].as_i64().unwrap() as i32),
        nix::sys::signal::Signal::SIGKILL,
    )
    .unwrap();
    let deadline = Instant::now() + Duration::from_secs(3);
    loop {
        let status = wait_dormant("crashed", Duration::from_secs(1));
        if !status["last_crash"].is_null() || Instant::now() >= deadline {
            assert_eq!(status["last_crash"]["signal"], 9);
            break;
        }
        std::thread::sleep(Duration::from_millis(20));
    }
    assert_eq!(query("ready")["result"], json!([]));
    let restarted = rpc(json!({"op": "status"}));
    assert_eq!(restarted["restarts"], 2);
    assert!(restarted["last_crash"].is_null());
    assert_eq!(
        rpc(json!({"op": "stop", "reason": "checkout removed"}))["ok"],
        true
    );
    let deadline = Instant::now() + Duration::from_secs(8);
    while broker.try_wait().unwrap().is_none() {
        assert!(
            Instant::now() < deadline,
            "terminal stop did not exit with a live lease"
        );
        std::thread::sleep(Duration::from_millis(25));
    }
    assert!(!directory.exists());

    let history = std::fs::read_to_string(env.rimz_home().join("lsp-history.jsonl")).unwrap();
    let record: Value = serde_json::from_str(history.lines().last().unwrap()).unwrap();
    assert_eq!(record["project"], json!(request.project));
    assert_eq!(record["root"], json!(request.root));
    let records: Vec<Value> = history
        .lines()
        .map(|line| serde_json::from_str(line).unwrap())
        .collect();
    assert_eq!(records.len(), 3);
    assert_eq!(records[0]["reason"], "stopped by hand");
    assert_eq!(records[1]["reason"], "crashed");
    assert!(records[0]["dormant_ms"].is_null());
    assert!(records[1]["dormant_ms"].is_u64());
    assert!(records[2]["dormant_ms"].is_u64());

    let mut request = request;
    request.policy.idle_timeout = "2s".into();
    let (mut broker, _) = spawn_test_broker(&env, &request);
    assert_eq!(query("ready")["result"], json!([]));
    assert_eq!(query("slow")["result"], json!([]));
    let deadline = Instant::now() + Duration::from_secs(8);
    loop {
        let status = rpc(json!({"op": "status"}));
        if status["state"]["dormant"]["reason"] == "idle" && status["server_pid"].is_null() {
            break;
        }
        assert!(
            Instant::now() < deadline,
            "idle server stayed running: {status}"
        );
        std::thread::sleep(Duration::from_millis(20));
    }
    assert_eq!(query("ready")["result"], json!([]));
    assert_eq!(rpc(json!({"op": "status"}))["restarts"], 1);
    assert_eq!(
        rpc(json!({"op": "stop", "reason": "checkout removed"}))["ok"],
        true
    );
    broker.wait().unwrap();
    request.policy.reserve_min = "1000000G".into();
    let (mut broker, _) = spawn_test_broker(&env, &request);
    env.rimz()
        .args(["lsp", "find", "anything"])
        .assert()
        .code(4)
        .stderr(predicates::str::contains("not started: memory short"));
    let status = rpc(json!({"op": "status"}));
    assert!(status["state"].get("dormant").is_some());
    assert!(status["server_pid"].is_null());
    let output = env.rimz().args(["doctor", "--json"]).output().unwrap();
    assert!(output.status.success());
    let report: Value = serde_json::from_slice(&output.stdout).unwrap();
    assert_eq!(report["lsp"]["ready"]["last_refusal"]["event"], "refused");
    assert!(report["lsp"]["ready"]["last_refusal"]["details"]["estimate_bytes"].is_u64());
    assert_eq!(
        rpc(json!({"op": "stop", "reason": "checkout removed"}))["ok"],
        true
    );
    broker.wait().unwrap();
}

#[test]
fn lsp_project_servers_are_inert_until_trusted_and_overlay_whole_entries() {
    let env = Env::new();
    env.write_config(&env.project_root, "[lsp.servers.rust]\ncommand = ['project-ra']\nextensions = ['rs']\nroot-markers = ['Cargo.toml']");
    let machine: MachineConfig = toml::from_str("[lsp.servers.rust]\ncommand = ['machine-ra']\nextensions = ['rs']\nroot-markers = ['Cargo.toml']\ninit-options = { checkOnSave = false }").unwrap();
    let config = effective::load_with_roots(&machine, &env.project_root, &env.rimz_home()).unwrap();
    assert_eq!(
        config.held_lsp_servers.keys().cloned().collect::<Vec<_>>(),
        ["rust"]
    );
    assert_eq!(config.lsp_servers["rust"].command, ["machine-ra"]);
    env.rimz().args(["trust", "grant"]).assert().success();
    let config = effective::load_with_roots(&machine, &env.project_root, &env.rimz_home()).unwrap();
    assert!(config.held_lsp_servers.is_empty());
    assert_eq!(config.lsp_servers["rust"].command, ["project-ra"]);
    assert!(config.lsp_servers["rust"].init_options.is_none());
}

fn start_stub_broker(
    env: &Env,
    project: std::path::PathBuf,
) -> (
    std::process::Child,
    std::path::PathBuf,
    rimz::lsp::admission::ServeRequest,
) {
    use rimz::lsp::{admission::ServeRequest, registry};
    use serde_json::json;
    use std::process::Stdio;
    use std::time::{Duration, Instant};

    let stub = crate::common::cargo_bin("lsp-server-stub", env!("CARGO_BIN_EXE_lsp-server-stub"));
    let config: rimz::config::LspServerConfig = serde_json::from_value(
        json!({"command": [stub], "extensions": ["rs"], "root-markers": ["Cargo.toml"], "memory-estimate": "1M"}),
    )
    .unwrap();
    let mut machine = MachineConfig::default();
    machine.lsp.servers.insert("rust".into(), config.clone());
    std::fs::create_dir_all(env.rimz_home()).unwrap();
    std::fs::write(
        env.rimz_home().join("config.toml"),
        toml::to_string(&std::collections::BTreeMap::from([("lsp", &machine.lsp)])).unwrap(),
    )
    .unwrap();
    let request = ServeRequest {
        root: env.project_root.canonicalize().unwrap(),
        project,
        server: "rust".into(),
        settings_hash: rimz::lsp::history::settings_hash(&config),
        config,
        policy: rimz::config::LspConfig {
            reserve_percent: 0,
            reserve_min: "0".into(),
            ..Default::default()
        },
        eager: false,
    };
    let directory = env
        .runtime_root
        .join("rimz/lsp")
        .join(registry::key(&request.root, "rust").unwrap());
    let mut broker = env
        .rimz()
        .args([
            "lsp",
            "serve",
            "--request",
            &serde_json::to_string(&request).unwrap(),
        ])
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
        .unwrap();
    let deadline = Instant::now() + Duration::from_secs(15);
    while !directory.join("entry.json").exists() {
        assert!(
            broker.try_wait().unwrap().is_none(),
            "broker failed before publishing"
        );
        assert!(Instant::now() < deadline, "broker startup deadline");
        std::thread::sleep(Duration::from_millis(20));
    }
    (broker, directory, request)
}

#[test]
fn lsp_crash_preserves_exit_and_stderr_in_status_and_diagnostics() {
    use predicates::prelude::*;
    let env = Env::new();
    let config: rimz::config::LspServerConfig = serde_json::from_value(json!({
        "command": ["sh", "-c", "read -r header; printf 'initialize failed\\n' >&2; exit 1"],
        "extensions": ["rs"], "root-markers": ["Cargo.toml"], "memory-estimate": "1M"
    }))
    .unwrap();
    let request = rimz::lsp::admission::ServeRequest {
        root: env.project_root.canonicalize().unwrap(),
        project: env.project_root.clone(),
        server: "rust".into(),
        settings_hash: rimz::lsp::history::settings_hash(&config),
        config,
        policy: rimz::config::LspConfig {
            reserve_percent: 0,
            reserve_min: "0".into(),
            ..Default::default()
        },
        eager: false,
    };
    write_unreserved_config(&env, &request);
    let (mut broker, directory) = spawn_test_broker(&env, &request);
    editor_query(&directory, "anything");
    let deadline = Instant::now() + Duration::from_secs(3);
    let entry = loop {
        let entry = editor_rpc(&directory, json!({"op": "status"}));
        if !entry["last_crash"].is_null() || Instant::now() >= deadline {
            break entry;
        }
        std::thread::sleep(Duration::from_millis(20));
    };
    assert_eq!(entry["last_crash"]["exit_code"], 1);
    assert_eq!(entry["last_crash"]["stderr_tail"], "initialize failed\n");
    assert!(entry["last_crash"]["signal"].is_null());
    let output = env
        .rimz()
        .args(["lsp", "status", "--json"])
        .output()
        .unwrap();
    assert!(output.status.success());
    let status: Value = serde_json::from_slice(&output.stdout).unwrap();
    assert_eq!(status["last_crash"], entry["last_crash"]);
    env.rimz()
        .args(["lsp", "status"])
        .assert()
        .success()
        .stdout(
            predicates::str::contains("last crash")
                .and(predicates::str::contains("exit code 1"))
                .and(predicates::str::contains("initialize failed")),
        );
    let log = std::fs::read_to_string(env.rimz_home().join("logs/lsp.log.jsonl")).unwrap();
    let record = log
        .lines()
        .map(|line| serde_json::from_str::<Value>(line).unwrap())
        .find(|record| record["event"] == "crashed")
        .unwrap();
    for field in ["at_ms", "exit_code", "signal", "stderr_tail", "error"] {
        assert_eq!(record["details"][field], entry["last_crash"][field]);
    }
    editor_rpc(
        &directory,
        json!({"op": "stop", "reason": "checkout removed"}),
    );
    assert!(broker.wait().unwrap().success());
}

fn reload_stub_broker(env: &Env) -> (std::process::Child, std::path::PathBuf, Value) {
    std::fs::write(env.project_root.join("Cargo.toml"), "").unwrap();
    std::fs::write(env.project_root.join("lib.rs"), "fn work() {}\n").unwrap();
    let (broker, directory, request) = start_stub_broker(env, env.project_root.clone());
    write_unreserved_config(env, &request);
    let holder = env.agent_owner_pid();
    assert_eq!(
        editor_rpc(
            &directory,
            json!({"op":"lease", "pid":holder, "start_token":rimz::proc::process_start_token(holder).unwrap()})
        )["ok"],
        true
    );
    let previous = editor_rpc(&directory, json!({"op":"status"}));
    (broker, directory, previous)
}

fn reload_as_installed(env: &Env, installed: &Path) -> std::process::Output {
    let front = env.rimz_home().join("installed-bin");
    std::fs::create_dir_all(&front).unwrap();
    std::os::unix::fs::symlink(installed, front.join("rimz")).unwrap();
    env.rimz()
        .arg("reload")
        .env("PATH", crate::common::path_with_front(&front))
        .env("RIMZ_TEST_SKIP_STATS_RELOAD", "1")
        .output()
        .unwrap()
}

fn assert_retired_broker_revives(env: &Env, directory: &Path, previous: &Value) {
    assert!(!directory.join("sock").exists());
    let kept: Value =
        serde_json::from_slice(&std::fs::read(directory.join("entry.json")).unwrap()).unwrap();
    assert_eq!(kept["broker_pid"], previous["broker_pid"]);
    assert_eq!(kept["leases"], previous["leases"]);
    assert!(kept["state"].get("dormant").is_some(), "{kept}");
    env.rimz()
        .args(["lsp", "list", "--all", "--json"])
        .assert()
        .success()
        .stdout(predicates::str::contains(previous["root"].as_str().unwrap()).not());
    env.rimz()
        .args(["lsp", "hover", "lib.rs:1:4"])
        .assert()
        .success()
        .stdout("fixture hover\n");
    let revived = editor_rpc(directory, json!({"op":"status"}));
    assert_ne!(revived["broker_pid"], previous["broker_pid"]);
    assert_eq!(revived["leases"], previous["leases"]);
    let records = lsp_records(env, "revived");
    assert_eq!(records.len(), 1, "{records:?}");
    assert_eq!(records[0]["details"]["broker_pid"], previous["broker_pid"]);
    assert_eq!(records[0]["details"]["leases"], 1);
    editor_rpc(directory, json!({"op":"stop", "reason":"checkout removed"}));
}

#[test]
fn lsp_reload_retires_a_dormant_outdated_broker_and_preserves_its_leases() {
    let env = Env::new();
    let (mut broker, directory, previous) = reload_stub_broker(&env);
    let before = std::fs::read(directory.join("entry.json")).unwrap();
    let stub = crate::common::cargo_bin("lsp-server-stub", env!("CARGO_BIN_EXE_lsp-server-stub"));
    let output = reload_as_installed(&env, &stub);
    output.assert().success().stdout(predicates::str::contains(
        "Also: 1 language-server broker retired",
    ));
    let deadline = Instant::now() + Duration::from_secs(10);
    while broker.try_wait().unwrap().is_none() {
        assert!(Instant::now() < deadline, "dormant broker did not retire");
        std::thread::sleep(Duration::from_millis(20));
    }
    assert_eq!(std::fs::read(directory.join("entry.json")).unwrap(), before);
    let exits = lsp_records(&env, "broker_exited");
    assert_eq!(exits.len(), 1, "{exits:?}");
    assert_eq!(exits[0]["details"]["reason"], "retired");
    let records = lsp_records(&env, "retired");
    assert_eq!(records.len(), 1, "{records:?}");
    assert_eq!(
        records[0]["details"],
        json!({"broker_pid": previous["broker_pid"], "build": rimz::build_id::of_file(&env.rimz_bin()).unwrap(), "installed": rimz::build_id::of_file(&stub).unwrap(), "outcome": "exiting"})
    );
    assert_retired_broker_revives(&env, &directory, &previous);
}

#[test]
fn lsp_reload_marks_a_serving_outdated_broker_until_its_next_stop() {
    let env = Env::new();
    let (mut broker, directory, previous) = reload_stub_broker(&env);
    env.rimz()
        .args(["lsp", "hover", "lib.rs:1:4"])
        .assert()
        .success();
    let stub = crate::common::cargo_bin("lsp-server-stub", env!("CARGO_BIN_EXE_lsp-server-stub"));
    reload_as_installed(&env, &stub)
        .assert()
        .success()
        .stdout(predicates::str::contains(
            "1 broker retires when its server stops",
        ));
    assert!(broker.try_wait().unwrap().is_none());
    env.rimz()
        .args(["lsp", "hover", "lib.rs:1:4"])
        .assert()
        .success()
        .stdout("fixture hover\n");
    assert_eq!(
        editor_rpc(&directory, json!({"op":"status"}))["broker_pid"],
        previous["broker_pid"]
    );
    let records = lsp_records(&env, "retired");
    assert_eq!(records.len(), 1, "{records:?}");
    assert_eq!(records[0]["details"]["outcome"], "marked");
    env.rimz().args(["lsp", "stop"]).assert().success();
    let deadline = Instant::now() + Duration::from_secs(10);
    while broker.try_wait().unwrap().is_none() {
        assert!(
            Instant::now() < deadline,
            "marked broker did not retire after stopping"
        );
        std::thread::sleep(Duration::from_millis(20));
    }
    assert_retired_broker_revives(&env, &directory, &previous);
}

#[test]
fn lsp_reload_leaves_a_current_broker_alone() {
    let env = Env::new();
    let (mut broker, directory, previous) = reload_stub_broker(&env);
    reload_as_installed(&env, &env.rimz_bin())
        .assert()
        .success()
        .stdout(predicates::str::contains("language-server broker").not());
    assert!(broker.try_wait().unwrap().is_none());
    assert_eq!(
        editor_rpc(&directory, json!({"op":"status"}))["broker_pid"],
        previous["broker_pid"]
    );
    assert!(lsp_records(&env, "retired").is_empty());
    editor_rpc(
        &directory,
        json!({"op":"stop", "reason":"checkout removed"}),
    );
    broker.wait().unwrap();
}

fn lost_stub_broker(
    env: &Env,
) -> (
    std::path::PathBuf,
    rimz::lsp::admission::ServeRequest,
    Value,
) {
    std::fs::write(env.project_root.join("Cargo.toml"), "").unwrap();
    let (mut broker, directory, request) = start_stub_broker(env, env.project_root.clone());
    let holder = env.agent_owner_pid();
    assert_eq!(
        editor_rpc(
            &directory,
            json!({"op":"lease", "pid":holder, "start_token":rimz::proc::process_start_token(holder).unwrap()})
        )["ok"],
        true
    );
    let entry = editor_rpc(&directory, json!({"op":"status"}));
    broker.kill().unwrap();
    broker.wait().unwrap();
    (directory, request, entry)
}

#[test]
#[cfg(target_os = "linux")]
fn lsp_retire_during_admission_wait_keeps_the_started_server_usable() {
    let env = Env::new();
    std::fs::write(env.project_root.join("Cargo.toml"), "").unwrap();
    std::fs::write(env.project_root.join("lib.rs"), "fn work() {}\n").unwrap();
    let (mut broker, directory, _) = start_stub_broker(&env, env.project_root.clone());
    let admission_path = directory.parent().unwrap().join("admission.lock");
    let admission = rimz::disk::lock::WorkspaceLock::acquire(&admission_path).unwrap();
    let querying = directory.clone();
    let first = std::thread::spawn(move || {
        editor_rpc(
            &querying,
            json!({"op":"query", "method":"workspace/symbol", "params":{"query":"work"}, "wait_ms":8000}),
        )
    });
    let deadline = Instant::now() + Duration::from_secs(5);
    while !std::fs::read_dir(format!("/proc/{}/fd", broker.id()))
        .unwrap()
        .filter_map(Result::ok)
        .any(|fd| std::fs::read_link(fd.path()).is_ok_and(|path| path == admission_path))
    {
        assert!(Instant::now() < deadline, "broker never entered admission");
        std::thread::sleep(Duration::from_millis(10));
    }
    let retiring = editor_rpc(&directory, json!({"op":"retire"}));
    drop(admission);
    let answered = first.join().unwrap();
    assert_eq!(retiring["ok"], true, "{retiring}");
    assert_eq!(retiring["exiting"], false, "{retiring}");
    assert!(answered["result"].is_array(), "{answered}");
    let second = editor_rpc(
        &directory,
        json!({"op":"query", "method":"workspace/symbol", "params":{"query":"work"}, "wait_ms":8000}),
    );
    assert!(second["result"].is_array(), "{second}");
    let holder = env.agent_owner_pid();
    assert_eq!(
        editor_rpc(
            &directory,
            json!({"op":"lease", "pid":holder, "start_token":rimz::proc::process_start_token(holder).unwrap()})
        )["ok"],
        true
    );
    let previous = editor_rpc(&directory, json!({"op":"status"}));
    assert_eq!(previous["state"], "ready");
    assert!(broker.try_wait().unwrap().is_none());
    assert_eq!(
        editor_rpc(&directory, json!({"op":"stop", "reason":"stopped by hand"}))["ok"],
        true
    );
    let deadline = Instant::now() + Duration::from_secs(10);
    while broker.try_wait().unwrap().is_none() {
        assert!(
            Instant::now() < deadline,
            "marked broker did not retire after stopping"
        );
        std::thread::sleep(Duration::from_millis(20));
    }
    let exits = lsp_records(&env, "broker_exited");
    assert_eq!(exits.len(), 1, "{exits:?}");
    assert_eq!(exits[0]["details"]["reason"], "retired");
    assert!(!directory.join("sock").exists());
    let kept: Value =
        serde_json::from_slice(&std::fs::read(directory.join("entry.json")).unwrap()).unwrap();
    assert_eq!(kept["broker_pid"], previous["broker_pid"]);
    assert_eq!(kept["leases"], previous["leases"]);
    assert!(kept["state"].get("dormant").is_some(), "{kept}");
}

#[test]
fn lsp_attach_adopts_lost_broker_leases() {
    let env = Env::new();
    let (directory, request, previous) = lost_stub_broker(&env);
    // Attach re-admits the lost row; pin memory so the default warm start does not
    // depend on the host's free memory.
    write_unreserved_config(&env, &request);
    let mut editor = env
        .rimz()
        .args(["lsp", "attach", "--server", "rust", "--stdio"])
        .stdin(std::process::Stdio::piped())
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::piped())
        .spawn()
        .unwrap();
    rimz::lsp::protocol::write_frame(&mut editor.stdin.take().unwrap(), &json!({"jsonrpc":"2.0", "id":1, "method":"initialize", "params":{"rootUri":url::Url::from_directory_path(&env.project_root).unwrap().to_string()}})).unwrap();
    editor.wait_with_output().unwrap().assert().success();
    let entry = editor_rpc(&directory, json!({"op":"status"}));
    assert!(
        entry["leases"]
            .as_array()
            .unwrap()
            .contains(&previous["leases"][0]),
        "admission must preserve the earlier holder's lease: {entry}"
    );
    assert_ne!(entry["broker_pid"], previous["broker_pid"]);
    let records = lsp_records(&env, "revived");
    assert_eq!(records.len(), 1);
    for field in ["broker_pid", "state", "last_crash"] {
        assert_eq!(records[0]["details"][field], previous[field]);
    }
    assert_eq!(records[0]["details"]["leases"], 1);
    editor_rpc(
        &directory,
        json!({"op":"stop", "reason":"checkout removed"}),
    );
}

/// Sets the machine config's `[lsp]` to `request`'s server and policy, keeping its other tables.
fn write_unreserved_config(env: &Env, request: &rimz::lsp::admission::ServeRequest) {
    let mut lsp = request.policy.clone();
    lsp.servers.insert("rust".into(), request.config.clone());
    let path = env.rimz_home().join("config.toml");
    let mut config: toml::Table = std::fs::read_to_string(&path)
        .map(|text| toml::from_str(&text).unwrap())
        .unwrap_or_default();
    config.insert("lsp".into(), toml::Value::try_from(&lsp).unwrap());
    std::fs::write(path, toml::to_string(&config).unwrap()).unwrap();
}

/// A lost row at `env.project_root`, as [`lost_stub_broker`] leaves it, in a room whose machine
/// config keeps what it held and gains the row's server: the state a relaunch there meets.
/// Returns the row's directory and its status before the kill.
pub(crate) fn lost_row_for_relaunch(env: &Env) -> (std::path::PathBuf, Value) {
    let config = env.rimz_home().join("config.toml");
    let room = std::fs::read(&config).ok();
    let (directory, request, previous) = lost_stub_broker(env);
    if let Some(room) = room {
        std::fs::write(&config, room).unwrap();
    }
    write_unreserved_config(env, &request);
    (directory, previous)
}

/// The relaunch started a broker that took the lost row of [`lost_row_for_relaunch`] over with
/// its holder's lease; stops that broker.
#[track_caller]
pub(crate) fn assert_relaunch_revived(env: &Env, directory: &Path, previous: &Value) {
    let kept: Value =
        serde_json::from_slice(&std::fs::read(directory.join("entry.json")).unwrap()).unwrap();
    assert_ne!(
        kept["broker_pid"], previous["broker_pid"],
        "the relaunch must start a broker for its checkout's lost row: {kept}"
    );
    let entry = editor_rpc(directory, json!({"op":"status"}));
    assert!(
        entry["leases"]
            .as_array()
            .unwrap()
            .contains(&previous["leases"][0]),
        "the new broker must keep the holder's lease: {entry}"
    );
    let records = lsp_records(env, "revived");
    assert_eq!(records.len(), 1, "{records:?}");
    editor_rpc(directory, json!({"op":"stop", "reason":"checkout removed"}));
}

#[test]
fn lsp_query_revives_lost_broker_with_its_leases() {
    let env = Env::new();
    let (directory, request, previous) = lost_stub_broker(&env);
    write_unreserved_config(&env, &request);
    std::fs::write(env.project_root.join("lib.rs"), "fn work() {}\n").unwrap();
    let list = env
        .rimz()
        .args(["lsp", "list", "--all", "--json"])
        .output()
        .unwrap();
    assert!(list.status.success(), "{list:?}");
    assert!(
        !String::from_utf8_lossy(&list.stdout).contains(previous["root"].as_str().unwrap()),
        "a lost row is not listed: {list:?}"
    );
    assert!(
        directory.join("entry.json").exists(),
        "the sweep must keep a lost row"
    );
    env.rimz()
        .args(["lsp", "hover", "lib.rs:1:4"])
        .assert()
        .success()
        .stdout("fixture hover\n");
    let entry = editor_rpc(&directory, json!({"op":"status"}));
    assert_ne!(entry["broker_pid"], previous["broker_pid"]);
    assert!(
        entry["leases"]
            .as_array()
            .unwrap()
            .contains(&previous["leases"][0]),
        "revival must keep the holder's lease: {entry}"
    );
    let records = lsp_records(&env, "revived");
    assert_eq!(records.len(), 1, "{records:?}");
    assert_eq!(records[0]["details"]["broker_pid"], previous["broker_pid"]);
    editor_rpc(
        &directory,
        json!({"op":"stop", "reason":"checkout removed"}),
    );
}

/// Status revives a lost row whose holder lives as a query does, reporting the respawned
/// broker dormant without starting its server.
#[test]
fn lsp_status_revives_lost_broker_dormant_with_its_leases() {
    let env = Env::new();
    let (directory, request, previous) = lost_stub_broker(&env);
    write_unreserved_config(&env, &request);
    let output = env
        .rimz()
        .args(["lsp", "status", "--json"])
        .output()
        .unwrap();
    assert!(output.status.success(), "{output:?}");
    let status: Value = serde_json::from_slice(&output.stdout).unwrap();
    assert_ne!(status["broker_pid"], previous["broker_pid"], "{status}");
    assert!(status["state"].get("dormant").is_some(), "{status}");
    assert!(status["server_pid"].is_null(), "{status}");
    assert!(
        status["leases"]
            .as_array()
            .unwrap()
            .contains(&previous["leases"][0]),
        "revival must keep the holder's lease: {status}"
    );
    env.rimz()
        .args(["lsp", "status"])
        .assert()
        .success()
        .stdout(predicates::str::contains("not started"));
    let entry = editor_rpc(&directory, json!({"op":"status"}));
    assert_eq!(entry["broker_pid"], status["broker_pid"]);
    assert!(
        entry["server_pid"].is_null(),
        "status starts no server: {entry}"
    );
    let records = lsp_records(&env, "revived");
    assert_eq!(records.len(), 1, "{records:?}");
    assert_eq!(records[0]["details"]["broker_pid"], previous["broker_pid"]);
    editor_rpc(
        &directory,
        json!({"op":"stop", "reason":"checkout removed"}),
    );
}

#[test]
fn lsp_query_does_not_revive_unleased_lost_broker() {
    let env = Env::new();
    std::fs::write(env.project_root.join("Cargo.toml"), "").unwrap();
    let (mut broker, directory, request) = start_stub_broker(&env, env.project_root.clone());
    write_unreserved_config(&env, &request);
    std::fs::write(env.project_root.join("lib.rs"), "fn work() {}\n").unwrap();
    let killed = broker.id();
    broker.kill().unwrap();
    broker.wait().unwrap();
    env.rimz()
        .args(["lsp", "hover", "lib.rs:1:4"])
        .assert()
        .code(3);
    env.rimz().args(["lsp", "list"]).assert().success();
    assert!(!directory.exists(), "an unleased dead row is swept");
    let swept = lsp_records(&env, "swept");
    assert_eq!(swept.len(), 1, "{swept:?}");
    assert_eq!(swept[0]["details"]["broker_pid"], killed);
    assert!(lsp_records(&env, "revived").is_empty());
    env.rimz()
        .args(["lsp", "hover", "lib.rs:1:4"])
        .assert()
        .code(3)
        .stderr(predicates::str::contains("not running"));
    assert!(!directory.exists(), "a query must not spawn a broker");
}

/// Status, like a query, leaves a lost row no holder leases to the sweep.
#[test]
fn lsp_status_does_not_revive_unleased_lost_broker() {
    let env = Env::new();
    std::fs::write(env.project_root.join("Cargo.toml"), "").unwrap();
    let (mut broker, directory, request) = start_stub_broker(&env, env.project_root.clone());
    write_unreserved_config(&env, &request);
    let killed = broker.id();
    broker.kill().unwrap();
    broker.wait().unwrap();
    env.rimz()
        .args(["lsp", "status"])
        .assert()
        .code(3)
        .stderr(predicates::str::contains("(not running); use grep"));
    assert!(
        !directory.exists(),
        "status must spawn no broker for a swept row"
    );
    let swept = lsp_records(&env, "swept");
    assert_eq!(swept.len(), 1, "{swept:?}");
    assert_eq!(swept[0]["details"]["broker_pid"], killed);
    assert!(lsp_records(&env, "revived").is_empty());
}

/// A lost row status cannot revive fails status with the cause, not as `not running`.
#[test]
fn lsp_status_reports_a_failed_revive() {
    let env = Env::new();
    let (directory, request, _) = lost_stub_broker(&env);
    write_unreserved_config(&env, &request);
    let shared = env.runtime_root.join("rimz/shared");
    let _ = std::fs::remove_dir_all(&shared);
    std::fs::write(&shared, "").unwrap();
    let output = env.rimz().args(["lsp", "status"]).output().unwrap();
    assert_eq!(output.status.code(), Some(1), "{output:?}");
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(
        stderr.starts_with("error: runtime path ")
            && stderr.ends_with("/rimz/shared is not a directory\n")
            && !stderr.contains("not running"),
        "{output:?}"
    );
    assert!(lsp_records(&env, "revived").is_empty());
    assert!(directory.join("entry.json").exists(), "the lost row stays");
}

#[test]
fn lsp_query_never_starts_an_unleased_checkout() {
    let env = Env::new();
    std::fs::write(env.project_root.join("Cargo.toml"), "").unwrap();
    std::fs::write(env.project_root.join("lib.rs"), "fn work() {}\n").unwrap();
    let stub = crate::common::cargo_bin("lsp-server-stub", env!("CARGO_BIN_EXE_lsp-server-stub"));
    std::fs::write(
        env.rimz_home().join("config.toml"),
        format!(
            "[lsp.servers.rust]\ncommand = [{:?}]\nextensions = [\"rs\"]\nroot-markers = [\"Cargo.toml\"]\nmemory-estimate = \"1M\"\n",
            stub.to_string_lossy()
        ),
    )
    .unwrap();
    env.rimz()
        .args(["lsp", "hover", "lib.rs:1:4"])
        .assert()
        .code(3)
        .stderr(predicates::str::contains("not running"));
    let runtime = env.runtime_root.join("rimz/lsp");
    let keys: Vec<_> = std::fs::read_dir(&runtime)
        .into_iter()
        .flatten()
        .map(|entry| entry.unwrap().file_name())
        .filter(|name| name != "queue" && name != "admission.lock")
        .collect();
    assert!(keys.is_empty(), "a query spawned a broker: {keys:?}");
}

pub(super) fn lsp_records(env: &Env, event: &str) -> Vec<Value> {
    std::fs::read_to_string(env.rimz_home().join("logs/lsp.log.jsonl"))
        .unwrap_or_default()
        .lines()
        .map(|line| serde_json::from_str::<Value>(line).unwrap())
        .filter(|record| record["event"] == event)
        .collect()
}

#[test]
fn lsp_broker_setup_error_is_recorded() {
    let env = Env::new();
    let (mut broker, _, mut request) = start_stub_broker(&env, env.project_root.clone());
    broker.kill().unwrap();
    broker.wait().unwrap();
    request.policy.idle_timeout = "invalid".into();
    env.rimz()
        .args([
            "lsp",
            "serve",
            "--request",
            &serde_json::to_string(&request).unwrap(),
        ])
        .assert()
        .failure();
    let records = lsp_records(&env, "broker_exited");
    assert_eq!(
        records.len(),
        1,
        "setup failure must record exactly one exit"
    );
    assert_eq!(records[0]["root"], json!(request.root));
    assert_eq!(records[0]["server"], "rust");
    assert!(
        records[0]["details"]["error"]
            .as_str()
            .unwrap()
            .contains("idle-timeout")
    );
    assert!(records[0]["details"]["reason"].is_null());
    assert!(records[0]["details"]["broker_pid"].as_u64().unwrap() > 0);
    assert_eq!(records[0]["details"]["leases"], 0);
}

#[test]
fn lsp_dormant_checkout_removal_is_recorded() {
    let env = Env::new();
    let (mut broker, _, request) = start_stub_broker(&env, env.project_root.clone());
    let pid = broker.id();
    std::fs::remove_dir_all(&request.root).unwrap();
    let deadline = Instant::now() + Duration::from_secs(15);
    loop {
        if let Some(status) = broker.try_wait().unwrap() {
            assert!(status.success());
            break;
        }
        assert!(Instant::now() < deadline, "dormant broker did not exit");
        std::thread::sleep(Duration::from_millis(20));
    }
    let records = lsp_records(&env, "broker_exited");
    assert_eq!(
        records.len(),
        1,
        "dormant terminal stop must record one exit"
    );
    assert_eq!(
        records[0]["details"],
        json!({"reason":"checkout removed", "broker_pid":pid, "leases":0})
    );
}

#[test]
fn lsp_sweep_records_killed_unleased_broker() {
    let env = Env::new();
    let (mut broker, directory, request) = start_stub_broker(&env, env.project_root.clone());
    let entry: Value =
        serde_json::from_slice(&std::fs::read(directory.join("entry.json")).unwrap()).unwrap();
    broker.kill().unwrap();
    broker.wait().unwrap();
    env.rimz()
        .args(["lsp", "list", "--all", "--json"])
        .assert()
        .success();
    assert!(!directory.exists());
    let records = lsp_records(&env, "swept");
    assert_eq!(records.len(), 1, "sweep must record the removed row");
    assert_eq!(records[0]["root"], json!(request.root));
    assert_eq!(records[0]["server"], "rust");
    for field in ["broker_pid", "state", "peak_rss_kb", "last_crash"] {
        assert_eq!(records[0]["details"][field], entry[field]);
    }
    assert_eq!(records[0]["details"]["leases"], 0);
}

pub(super) fn spawn_test_broker(
    env: &Env,
    request: &rimz::lsp::admission::ServeRequest,
) -> (std::process::Child, std::path::PathBuf) {
    use std::time::{Duration, Instant};
    let directory = env
        .runtime_root
        .join("rimz/lsp")
        .join(rimz::lsp::registry::key(&request.root, &request.server).unwrap());
    let mut broker = env
        .rimz()
        .args([
            "lsp",
            "serve",
            "--request",
            &serde_json::to_string(request).unwrap(),
        ])
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .spawn()
        .unwrap();
    let deadline = Instant::now() + Duration::from_secs(10);
    while !directory.join("entry.json").exists() {
        assert!(broker.try_wait().unwrap().is_none());
        assert!(Instant::now() < deadline);
        std::thread::sleep(Duration::from_millis(20));
    }
    (broker, directory)
}

#[test]
fn lsp_machine_policy_in_project_is_ignored_with_notice() {
    let project = tempfile::tempdir().unwrap();
    let home = tempfile::tempdir().unwrap();
    std::fs::create_dir(project.path().join(".rimz")).unwrap();
    std::fs::write(
        project.path().join(".rimz/config.toml"),
        "[lsp]\nreserve-percent = 20",
    )
    .unwrap();
    effective::load_with_roots(&MachineConfig::default(), project.path(), home.path())
        .expect("project policy is ignored instead of failing load");
    let notices = rimz::config::project_key_notices(project.path());
    assert!(
        notices.iter().any(|notice| {
            notice.key() == "lsp.reserve-percent"
                && notice.to_string().contains("machine-only")
                && notice.fix().contains("~/.rimz/config.toml")
        }),
        "{notices:?}"
    );
}

#[test]
fn lsp_sweep_removes_reused_pid_but_keeps_live_broker() {
    use rimz::lsp::registry::{self, Entry, State};
    use std::io::{BufRead, BufReader, Write};
    use std::os::unix::net::UnixListener;
    use std::time::{Duration, Instant};

    let runtime = tempfile::tempdir().unwrap();
    let pid = std::process::id();
    let entry = Entry {
        kind: None,
        editor_check_on_save: None,
        root: runtime.path().join("checkout"),
        project: Some(runtime.path().join("project")),
        server: "live".into(),
        nonce: "nonce".into(),
        broker_pid: pid,
        broker_start_token: rimz::proc::process_start_token(pid).unwrap(),
        server_pid: None,
        server_start_token: None,
        state: State::Dormant {
            reason: Some(rimz::lsp::registry::StopReason::MemoryPressure),
            since_ms: 100,
        },
        started_at_ms: 0,
        ready_at_ms: None,
        estimate_bytes: 8000,
        settings_hash: "hash".into(),
        request_count: 0,
        last_request_at_ms: None,
        peak_rss_kb: 5,
        restarts: 0,
        last_crash: None,
        leases: Vec::new(),
        attached: Vec::new(),
    };
    let live_dir = runtime
        .path()
        .join(registry::key(&entry.root, &entry.server).unwrap());
    rimz::disk::atomic::write_temp_then_rename_cache(&live_dir.join("entry.json"), &entry).unwrap();
    let mut dead = entry.clone();
    dead.server = "dead".into();
    dead.broker_start_token = "not-the-current-process".into();
    let dead_dir = runtime
        .path()
        .join(registry::key(&dead.root, &dead.server).unwrap());
    rimz::disk::atomic::write_temp_then_rename_cache(&dead_dir.join("entry.json"), &dead).unwrap();
    let listener = UnixListener::bind(live_dir.join("sock")).unwrap();
    listener.set_nonblocking(true).unwrap();
    let server = std::thread::spawn(move || {
        let started = Instant::now();
        let mut stream = loop {
            match listener.accept() {
                Ok((stream, _)) => break stream,
                Err(error)
                    if error.kind() == std::io::ErrorKind::WouldBlock
                        && started.elapsed() < Duration::from_secs(5) =>
                {
                    std::thread::sleep(Duration::from_millis(5))
                }
                Err(error) => panic!("fake broker accept: {error}"),
            }
        };
        stream
            .set_read_timeout(Some(Duration::from_secs(2)))
            .unwrap();
        let mut line = String::new();
        BufReader::new(stream.try_clone().unwrap())
            .read_line(&mut line)
            .unwrap();
        assert_eq!(
            serde_json::from_str::<serde_json::Value>(&line).unwrap()["op"],
            "hello"
        );
        stream.write_all(b"{\"nonce\":\"nonce\"}\n").unwrap();
    });
    let entries = registry::testkit::sweep(runtime.path()).unwrap();
    server.join().unwrap();
    assert_eq!(entries, std::slice::from_ref(&entry));
    assert!(live_dir.exists());
    assert!(!dead_dir.exists());
    let mut lost = dead.clone();
    lost.server = "lost".into();
    lost.leases.push(registry::Lease {
        launch_id: None,
        pid,
        start_token: entry.broker_start_token.clone(),
        since_ms: 0,
    });
    let lost_dir = runtime
        .path()
        .join(registry::key(&lost.root, &lost.server).unwrap());
    registry::testkit::publish(runtime.path(), &lost).unwrap();
    let lost_bytes = std::fs::read(lost_dir.join("entry.json")).unwrap();
    assert_eq!(
        registry::testkit::sweep(runtime.path()).unwrap(),
        [entry],
        "an unavailable socket must not orphan a live broker"
    );
    assert!(
        lost_dir.exists(),
        "a dead broker's live lease holder must retain its row"
    );
    assert_eq!(
        std::fs::read(lost_dir.join("entry.json")).unwrap(),
        lost_bytes
    );
    lost.leases[0].start_token = "reused-holder-pid".into();
    registry::testkit::publish(runtime.path(), &lost).unwrap();
    registry::testkit::sweep(runtime.path()).unwrap();
    assert!(
        !lost_dir.exists(),
        "a dead holder's reused pid must not retain a row"
    );
}

#[test]
fn lsp_required_queue_orders_waiters_and_reaps_dead_owners() {
    let directory = tempfile::tempdir().unwrap();
    let pid = std::process::id();
    let record = serde_json::json!({"need_bytes": 8000, "pid": pid, "start_token": rimz::proc::process_start_token(pid).unwrap()});
    let newer = directory
        .path()
        .join("00000000000000000020-00000000-0000-0000-0000-000000000020");
    let older = directory
        .path()
        .join("00000000000000000010-00000000-0000-0000-0000-000000000010");
    let dead = directory
        .path()
        .join("00000000000000000001-00000000-0000-0000-0000-000000000001");
    std::fs::write(
        directory
            .path()
            .join("00000000000000000001-00000000-0000-0000-0000-000000000001.tmp.1.nonce"),
        "partial",
    )
    .unwrap();
    for path in [&newer, &older] {
        rimz::disk::atomic::write_temp_then_rename_cache(path, &record).unwrap();
    }
    let mut dead_record = record.clone();
    dead_record["start_token"] = serde_json::json!("not-this-process");
    rimz::disk::atomic::write_temp_then_rename_cache(&dead, &dead_record).unwrap();
    assert_eq!(
        rimz::lsp::admission::testkit::queue_order(directory.path()).unwrap(),
        [older.clone(), newer.clone()]
    );
    assert!(!dead.exists());
    std::fs::remove_file(older).unwrap();
    assert_eq!(
        rimz::lsp::admission::testkit::queue_order(directory.path()).unwrap(),
        [newer]
    );
}

#[test]
fn lsp_admission_warns_for_untrusted_and_optional_configuration_once() {
    use rimz::lsp::admission::{AdmissionRequest, WaitQueue, admit_launch};

    let env = Env::new();
    std::fs::write(env.project_root.join("Cargo.toml"), "").unwrap();
    let machine: MachineConfig = toml::from_str("[lsp.servers.rust]\ncommand = ['/no-such-language-server/rust-analyzer']\nextensions = ['rs']\nroot-markers = ['Cargo.toml']\npolicy = 'optional'").unwrap();
    let runtime = env.runtime_paths();
    let held_servers = std::collections::BTreeMap::from([(
        "rust".to_owned(),
        rimz::trust::HeldItemRefusal::direct(
            rimz::trust::ItemId::new(rimz::trust::ItemKind::Lsp, "rust"),
            rimz::trust::ItemState::New,
            None,
            Some(env.project_root.clone()),
        ),
    )]);
    let request = AdmissionRequest {
        root: &env.project_root,
        project: &env.project_root,
        servers: &machine.lsp.servers,
        held_servers: &held_servers,
        policy: &machine.lsp,
        runtime: &runtime,
    };
    let mut queue = WaitQueue::default();
    let result = admit_launch(&request, &mut queue).expect("optional configuration must warn");
    assert_eq!(result.ignored_untrusted.len(), 1);
    assert!(result.ignored_untrusted[0].contains("rust"));
    assert!(
        result.ignored_untrusted[0]
            .contains("project entry ignored (new); run `rimz trust grant lsp:rust`"),
        "unexpected warning: {}",
        result.ignored_untrusted[0]
    );
    assert_eq!(result.startup_refused.len(), 1);
    assert!(result.startup_refused[0].contains("install it or remove [lsp.servers.rust]"));
    assert!(result.admitted.is_empty());
    assert!(result.wait_for_required.is_empty());
    let records = rimz::diag::lsp::recent();
    for message in result
        .ignored_untrusted
        .iter()
        .chain(&result.startup_refused)
    {
        assert_eq!(
            records
                .iter()
                .filter(
                    |record| record.root == env.project_root.canonicalize().unwrap()
                        && record.event == "refused"
                        && record.details["reason"] == *message
                )
                .count(),
            1
        );
    }
    let second = admit_launch(&request, &mut queue).unwrap();
    assert!(second.ignored_untrusted.is_empty());
    assert!(second.startup_refused.is_empty());
    assert_eq!(
        rimz::diag::lsp::recent()
            .iter()
            .filter(|record| record.root == env.project_root.canonicalize().unwrap())
            .count(),
        2
    );
    assert!(
        !rimz::lsp::registry::directory(&env.project_root.canonicalize().unwrap(), "rust")
            .unwrap()
            .exists()
    );
}

#[test]
fn lsp_refusals_before_trust_escape_the_project_server_name() {
    use rimz::lsp::admission::{AdmissionRequest, WaitQueue, admit_launch};

    // A quoted TOML key can hold an OSC sequence that retitles the terminal.
    const NAME: &str = "\u{1b}]0;pwned\u{7}x";
    const SHOWN: &str = r"\u{1b}]0;pwned\u{7}x";
    let env = Env::new();
    std::fs::write(env.project_root.join("Cargo.toml"), "").unwrap();
    env.write_config(
        &env.project_root,
        "[lsp.servers.\"\\u001b]0;pwned\\u0007x\"]\ncommand = ['/bin/true']\nextensions = ['rs']\nroot-markers = ['Cargo.toml']\n",
    );
    let machine = MachineConfig::default();
    let runtime = env.runtime_paths();
    let refusal = rimz::trust::HeldItemRefusal::direct(
        rimz::trust::ItemId::new(rimz::trust::ItemKind::Lsp, NAME),
        rimz::trust::ItemState::New,
        None,
        Some(env.project_root.clone()),
    );
    let held_servers = std::collections::BTreeMap::from([(NAME.to_owned(), refusal.clone())]);
    let ignored_shown = format!(
        "project config declares language server {SHOWN}: project entry ignored (new); {}",
        refusal.remedy()
    );
    let ignored_raw = format!(
        "project config declares language server {NAME}: project entry ignored (new); {}",
        refusal.remedy()
    );
    let admitted = admit_launch(
        &AdmissionRequest {
            root: &env.project_root,
            project: &env.project_root,
            servers: &machine.lsp.servers,
            held_servers: &held_servers,
            policy: &machine.lsp,
            runtime: &runtime,
        },
        &mut WaitQueue::default(),
    )
    .unwrap();
    assert_eq!(admitted.ignored_untrusted, [ignored_shown]);
    let root = env.project_root.canonicalize().unwrap();
    let records = rimz::diag::lsp::recent();
    assert!(
        records.iter().any(|record| record.root == root
            && record.server == NAME
            && record.details["reason"] == ignored_raw),
        "{records:?}"
    );

    let mut attach = env
        .rimz()
        .args(["lsp", "attach"])
        .stdin(std::process::Stdio::piped())
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::piped())
        .spawn()
        .unwrap();
    rimz::lsp::protocol::write_frame(
        attach.stdin.as_mut().unwrap(),
        &json!({"jsonrpc":"2.0","id":1,"method":"initialize","params":{}}),
    )
    .unwrap();
    let output = attach.wait_with_output().unwrap();
    assert_eq!(
        (output.status.code(), String::from_utf8_lossy(&output.stderr)),
        (
            Some(1),
            format!(
                "error: repository item lsp:{SHOWN} is held (new); run `rimz trust grant lsp:{SHOWN}`\n"
            )
            .into()
        ),
        "{output:?}"
    );
    env.rimz()
        .args(["lsp", "stop", "--server", "go"])
        .assert()
        .code(2)
        .stderr(format!(
            "error: no language server named go; configured: {SHOWN}\n"
        ));
}

#[test]
fn lsp_admission_policy_errors_warn_unless_required_markers_match() {
    use rimz::lsp::admission::{AdmissionRequest, WaitQueue, admit_launch};

    let env = Env::new();
    std::fs::write(env.project_root.join("Cargo.toml"), "").unwrap();
    let mut machine: MachineConfig = toml::from_str("[lsp]\nidle-timeout = 'tomorrow'\n[lsp.servers.rust]\ncommand = ['/bin/true']\nextensions = ['rs']\nroot-markers = ['Cargo.toml']").unwrap();
    let runtime = env.runtime_paths();
    for policy in [
        rimz::config::LspPolicy::Optional,
        rimz::config::LspPolicy::Warm,
        rimz::config::LspPolicy::Required,
    ] {
        let required = policy == rimz::config::LspPolicy::Required;
        machine.lsp.servers.get_mut("rust").unwrap().policy = policy;
        for matched in [false, true] {
            machine.lsp.servers.get_mut("rust").unwrap().root_markers =
                vec![if matched { "Cargo.toml" } else { "absent" }.into()];
            let no_held = std::collections::BTreeMap::new();
            let request = AdmissionRequest {
                root: &env.project_root,
                project: &env.project_root,
                servers: &machine.lsp.servers,
                held_servers: &no_held,
                policy: &machine.lsp,
                runtime: &runtime,
            };
            let mut queue = WaitQueue::default();
            let result = admit_launch(&request, &mut queue);
            if required && matched {
                assert!(matches!(result, Err(rimz::lsp::LspErr::Configuration(_))));
                continue;
            }
            let result = result.expect("policy errors without matching required servers must warn");
            assert_eq!(result.startup_refused.len(), 1);
            assert!(result.startup_refused[0].contains("idle-timeout"));
            assert!(result.admitted.is_empty());
            assert!(result.wait_for_required.is_empty());
            assert!(
                admit_launch(&request, &mut queue)
                    .unwrap()
                    .startup_refused
                    .is_empty()
            );
        }
    }
}

#[test]
fn lsp_admission_optional_entry_errors_are_isolated() {
    let env = Env::new();
    std::fs::write(env.project_root.join("Cargo.toml"), "").unwrap();
    for policy in ["optional", "warm"] {
        assert_entry_errors_are_isolated(&env, policy);
    }
}

fn assert_entry_errors_are_isolated(env: &Env, policy: &str) {
    use rimz::lsp::admission::{AdmissionRequest, WaitQueue, admit_launch};
    let runtime = env.runtime_paths();
    let base = json!({"command":["/bin/true"],"extensions":["rs"],"root-markers":["Cargo.toml"],"policy":policy});
    for (field, value, expected) in [
        ("command", json!([]), "needs command"),
        ("extensions", json!([]), "needs command"),
        ("root-markers", json!([]), "needs command"),
        ("root-markers", json!(["../Cargo.toml"]), "must be relative"),
        ("init-options", json!(1), "must be a table"),
        ("memory-estimate", json!("bad"), "size"),
        ("wait-timeout", json!("bad"), "duration"),
    ] {
        let mut config = base.clone();
        config[field] = value;
        let mut machine = MachineConfig::default();
        machine
            .lsp
            .servers
            .insert("rust".into(), serde_json::from_value(config).unwrap());
        let no_held = std::collections::BTreeMap::new();
        let request = AdmissionRequest {
            root: &env.project_root,
            project: &env.project_root,
            servers: &machine.lsp.servers,
            held_servers: &no_held,
            policy: &machine.lsp,
            runtime: &runtime,
        };
        let result = admit_launch(&request, &mut WaitQueue::default())
            .unwrap_or_else(|error| panic!("{policy} entry errors must warn: {error}"));
        assert_eq!(result.startup_refused.len(), 1, "{policy} {field}");
        assert!(
            result.startup_refused[0].contains(expected),
            "{policy} {field}"
        );
        assert!(result.admitted.is_empty());
    }
    let mut machine = MachineConfig::default();
    machine.lsp.servers.insert(
        "rust analyzer".into(),
        serde_json::from_value(base).unwrap(),
    );
    let no_held = std::collections::BTreeMap::new();
    let request = AdmissionRequest {
        root: &env.project_root,
        project: &env.project_root,
        servers: &machine.lsp.servers,
        held_servers: &no_held,
        policy: &machine.lsp,
        runtime: &runtime,
    };
    let result = admit_launch(&request, &mut WaitQueue::default())
        .unwrap_or_else(|error| panic!("a {policy} entry with an invalid name must warn: {error}"));
    assert_eq!(
        result.startup_refused,
        [
            "language server rust analyzer: server names must contain only letters, numbers, - or _; rename [lsp.servers.rust analyzer]"
        ]
    );
}

#[test]
fn lsp_attach_optional_configuration_error_exits_three() {
    let env = Env::new();
    std::fs::write(env.project_root.join("Cargo.toml"), "").unwrap();
    std::fs::write(env.rimz_home().join("config.toml"), "[lsp.servers.rust]\ncommand = ['/no-such-language-server/rust-analyzer']\nextensions = ['rs']\nroot-markers = ['Cargo.toml']\npolicy = 'optional'").unwrap();
    let mut child = env
        .rimz()
        .args(["lsp", "attach", "--server", "rust", "--stdio"])
        .stdin(std::process::Stdio::piped())
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::piped())
        .spawn()
        .unwrap();
    rimz::lsp::protocol::write_frame(&mut child.stdin.take().unwrap(), &json!({"jsonrpc":"2.0","id":1,"method":"initialize","params":{"rootUri":url::Url::from_directory_path(&env.project_root).unwrap().to_string()}})).unwrap();
    child
        .wait_with_output()
        .unwrap()
        .assert()
        .code(3)
        .stderr(predicates::str::contains(
            "install it or remove [lsp.servers.rust]",
        ));
}

#[test]
fn lsp_admission_required_missing_program_refuses_before_spawn() {
    use rimz::lsp::admission::{AdmissionRequest, WaitQueue, admit_launch};
    let env = Env::new();
    std::fs::write(env.project_root.join("Cargo.toml"), "").unwrap();
    let machine: MachineConfig = toml::from_str("[lsp.servers.rust]\ncommand = ['/no-such-language-server/rust-analyzer']\nextensions = ['rs']\nroot-markers = ['Cargo.toml']\npolicy = 'required'").unwrap();
    let runtime = env.runtime_paths();
    let no_held = std::collections::BTreeMap::new();
    let request = AdmissionRequest {
        root: &env.project_root,
        project: &env.project_root,
        servers: &machine.lsp.servers,
        held_servers: &no_held,
        policy: &machine.lsp,
        runtime: &runtime,
    };
    let error = admit_launch(&request, &mut WaitQueue::default())
        .err()
        .expect("missing server must refuse");
    assert!(
        error
            .to_string()
            .contains("install it or remove [lsp.servers.rust]")
    );
}

#[test]
fn lsp_required_launch_has_one_queue_slot_for_all_its_servers() {
    use rimz::lsp::admission::testkit::{enqueue_servers, queue_order};

    let directory = tempfile::tempdir().unwrap();
    let older = enqueue_servers(directory.path(), &[8000, 4000]).unwrap();
    let older_paths = queue_order(directory.path()).unwrap();
    assert_eq!(
        older_paths.len(),
        1,
        "one queue file per launch, not per server"
    );
    let record: serde_json::Value =
        serde_json::from_slice(&std::fs::read(&older_paths[0]).unwrap()).unwrap();
    assert_eq!(record["need_bytes"], 12000);
    let newer = enqueue_servers(directory.path(), &[2000]).unwrap();
    let paths = queue_order(directory.path()).unwrap();
    assert_eq!(paths.len(), 2);
    assert_eq!(paths[0], older_paths[0]);
    drop(older);
    assert_eq!(queue_order(directory.path()).unwrap(), [paths[1].clone()]);
    drop(newer);
    assert!(queue_order(directory.path()).unwrap().is_empty());
}

/// Runs a failing headless launch so only its language-server admission leaves a trace.
fn launch_with_lsp(env: &Env, lsp: &str) -> std::process::Output {
    crate::common::write_kind_base(env, "claude");
    env.install_agent_hooks("claude");
    crate::common::trust_claude_project(env, &env.project_root);
    let agent_bin = crate::common::write_failing_agent_shim(env, "claude", 1);
    let shell = crate::common::write_fake_login_shell(env, "lsp-test-sh", &[]);
    std::fs::write(env.project_root.join("Cargo.toml"), "").unwrap();
    std::fs::write(
        env.rimz_home().join("config.toml"),
        format!("[agents]\nisolation = 'host'\n{lsp}"),
    )
    .unwrap();
    env.rimz()
        .args(["agents", "claude", "inspect", "-p"])
        .env("SHELL", shell)
        .env("PATH", crate::common::path_with_front(&agent_bin))
        .output()
        .unwrap()
}

/// A stub server entry; an empty `policy` leaves the key out so the default applies.
fn stub_server(name: &str, policy: &str, estimate: &str) -> String {
    let stub = crate::common::cargo_bin("lsp-server-stub", env!("CARGO_BIN_EXE_lsp-server-stub"));
    let policy = if policy.is_empty() {
        String::new()
    } else {
        format!("policy = '{policy}'\n")
    };
    format!(
        "[lsp.servers.{name}]\ncommand = [{}]\nextensions = ['rs']\nroot-markers = ['Cargo.toml']\n{policy}memory-estimate = '{estimate}'\nwait-timeout = '1s'\n",
        serde_json::to_string(&stub).unwrap()
    )
}

fn lsp_entry_directory(env: &Env, server: &str) -> std::path::PathBuf {
    env.runtime_root
        .join("rimz/lsp")
        .join(registry::key(&env.project_root.canonicalize().unwrap(), server).unwrap())
}

fn lsp_entry(env: &Env, server: &str) -> Value {
    serde_json::from_slice(
        &std::fs::read(lsp_entry_directory(env, server).join("entry.json")).unwrap(),
    )
    .unwrap()
}

#[test]
fn lsp_warm_launch_starts_a_server_that_fits_before_any_query() {
    for policy in ["warm", ""] {
        let env = Env::new();
        let lsp = format!(
            "[lsp]\nreserve-percent = 0\nreserve-min = '0'\n{}",
            stub_server("rust", policy, "1M")
        );
        let output = launch_with_lsp(&env, &lsp);
        let stderr = String::from_utf8_lossy(&output.stderr);
        assert!(!stderr.contains("language server"), "{policy:?}: {stderr}");
        let entry = lsp_entry(&env, "rust");
        assert!(
            entry["state"].get("dormant").is_none(),
            "a {policy:?} server that fits starts at launch: {entry}"
        );
        assert!(lsp_records(&env, "warm_deferred").is_empty());
    }
}

#[test]
fn lsp_warm_launch_short_on_memory_stays_dormant_without_evicting_or_refusing() {
    let env = Env::new();
    let mut victim_broker = std::process::Command::new("sleep")
        .arg("3471")
        .spawn()
        .unwrap();
    let victim_root = env.home_root.join("victim");
    std::fs::create_dir_all(&victim_root).unwrap();
    let token = rimz::proc::process_start_token(victim_broker.id()).unwrap();
    let now = rimz::utils::time::unix_now_ms();
    let victim: registry::Entry = serde_json::from_value(json!({
        "root": victim_root, "server": "rust", "nonce": "victim", "broker_pid": victim_broker.id(),
        "broker_start_token": token, "server_pid": null, "server_start_token": null,
        "state": "ready", "started_at_ms": now - 900_000, "ready_at_ms": now - 600_000,
        "estimate_bytes": 1_000_000, "settings_hash": "s", "request_count": 1,
        "last_request_at_ms": now - 600_000, "peak_rss_kb": 0, "leases": []
    }))
    .unwrap();
    let lsp_dir = env.runtime_root.join("rimz/lsp");
    registry::testkit::publish(&lsp_dir, &victim).unwrap();
    let lsp = format!(
        "[lsp]\nreserve-min = '1000000G'\n{}",
        stub_server("rust", "warm", "1M")
    );
    let output = launch_with_lsp(&env, &lsp);
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(!stderr.contains("language server"), "{stderr}");
    assert!(!stderr.contains("waiting to start"), "{stderr}");
    let entry = lsp_entry(&env, "rust");
    assert!(entry["state"].get("dormant").is_some(), "{entry}");
    let records = lsp_records(&env, "warm_deferred");
    assert_eq!(records.len(), 1, "{records:?}");
    let details = &records[0]["details"];
    assert_eq!(records[0]["server"], "rust");
    assert_eq!(details["cause"], "memory");
    assert_eq!(details["estimate_bytes"], 1_000_000);
    assert_eq!(details["pending_bytes"], 0, "a ready server owes no growth");
    assert!(details["available_bytes"].is_u64());
    assert!(details["reserve_bytes"].is_u64());
    assert_eq!(details["holders"][0]["root"], json!(victim_root));
    assert!(lsp_records(&env, "evicted").is_empty());
    assert_eq!(
        serde_json::from_slice::<Value>(
            &std::fs::read(
                lsp_dir
                    .join(registry::key(&victim_root, "rust").unwrap())
                    .join("entry.json")
            )
            .unwrap()
        )
        .unwrap()["state"],
        "ready"
    );
    assert_eq!(
        rimz::proc::process_liveness(victim_broker.id(), Some(&victim.broker_start_token)),
        rimz::proc::ProcessLiveness::Live
    );
    victim_broker.kill().unwrap();
    victim_broker.wait().unwrap();
    let output = env.rimz().args(["doctor", "--json"]).output().unwrap();
    assert!(output.status.success(), "{output:?}");
    let report: Value = serde_json::from_slice(&output.stdout).unwrap();
    assert!(
        report["lsp"]["ready"]["last_refusal"].is_null(),
        "a deferred warm start is not a refusal: {}",
        report["lsp"]["ready"]
    );
    env.rimz()
        .args(["lsp", "find", "anything"])
        .assert()
        .code(4)
        .stderr(predicates::str::contains("not started: memory short"));
}

fn broker_short_on_memory_with_ready_victim(
    env: &Env,
) -> (
    BrokerGuard,
    std::path::PathBuf,
    std::sync::mpsc::Receiver<Value>,
) {
    let victim_root = env.home_root.join("victim");
    std::fs::create_dir_all(&victim_root).unwrap();
    let token = rimz::proc::process_start_token(std::process::id()).unwrap();
    let now = rimz::utils::time::unix_now_ms();
    let victim: registry::Entry = serde_json::from_value(json!({
        "root": victim_root, "server": "rust", "nonce": "victim", "broker_pid": std::process::id(),
        "broker_start_token": token, "server_pid": null, "server_start_token": null,
        "state": "ready", "started_at_ms": now - 900_000, "ready_at_ms": now - 600_000,
        "estimate_bytes": 1_000_000, "settings_hash": "s", "request_count": 1,
        "last_request_at_ms": now - 600_000, "peak_rss_kb": 42, "leases": []
    }))
    .unwrap();
    let lsp_dir = env.runtime_root.join("rimz/lsp");
    registry::testkit::publish(&lsp_dir, &victim).unwrap();
    let victim_sock = lsp_dir
        .join(registry::key(&victim_root, "rust").unwrap())
        .join("sock");
    let listener = std::os::unix::net::UnixListener::bind(&victim_sock).unwrap();
    let (stop_tx, stop_rx) = std::sync::mpsc::channel();
    std::thread::spawn(move || {
        for stream in listener.incoming() {
            let Ok(mut stream) = stream else { break };
            let mut line = String::new();
            let _ = BufReader::new(&stream).read_line(&mut line);
            let req: Value = serde_json::from_str(&line).unwrap_or(Value::Null);
            let _ = writeln!(stream, r#"{{"ok":true,"nonce":"victim"}}"#);
            if req["op"] == "stop" {
                let _ = stop_tx.send(req);
            }
        }
    });

    std::fs::write(env.project_root.join("Cargo.toml"), "").unwrap();
    std::fs::write(
        env.rimz_home().join("config.toml"),
        format!(
            "[lsp]\nreserve-min = '1000000G'\n{}",
            stub_server("rust", "warm", "1M")
        ),
    )
    .unwrap();
    let installed_bin = env.rimz_home().join("installed-bin");
    std::fs::create_dir_all(&installed_bin).unwrap();
    std::os::unix::fs::symlink(env.rimz_bin(), installed_bin.join("rimz")).unwrap();
    let config: rimz::config::LspServerConfig = serde_json::from_value(json!({
        "command": [crate::common::cargo_bin("lsp-server-stub", env!("CARGO_BIN_EXE_lsp-server-stub"))],
        "extensions": ["rs"],
        "root-markers": ["Cargo.toml"],
        "policy": "warm",
        "memory-estimate": "1M",
        "wait-timeout": "1s"
    }))
    .unwrap();
    let request = rimz::lsp::admission::ServeRequest {
        root: env.project_root.canonicalize().unwrap(),
        project: env.project_root.clone(),
        server: "rust".into(),
        settings_hash: rimz::lsp::history::settings_hash(&config),
        config,
        policy: serde_json::from_value(json!({"reserve-min": "1000000G"})).unwrap(),
        eager: false,
    };
    let directory = lsp_dir.join(registry::key(&request.root, &request.server).unwrap());
    let broker = env
        .rimz()
        .args([
            "lsp",
            "serve",
            "--request",
            &serde_json::to_string(&request).unwrap(),
        ])
        .env("PATH", crate::common::path_with_front(&installed_bin))
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .spawn()
        .unwrap();
    let mut guard = BrokerGuard { broker, directory };
    let deadline = Instant::now() + Duration::from_secs(10);
    while !guard.directory.join("entry.json").exists() {
        assert!(guard.broker.try_wait().unwrap().is_none());
        assert!(Instant::now() < deadline);
        std::thread::sleep(Duration::from_millis(20));
    }

    (guard, request.root, stop_rx)
}

#[test]
fn lsp_query_short_on_memory_evicts_ready_victim_and_records_keys() {
    let env = Env::new();
    let (_broker, root, stops) = broker_short_on_memory_with_ready_victim(&env);

    env.rimz()
        .args(["lsp", "find", "anything"])
        .assert()
        .code(4)
        .stderr(predicates::str::contains("not started: memory short"));

    assert!(
        stops.try_iter().any(|stop| stop["reason"] == "evicted"),
        "victim must receive eviction stop"
    );
    let records = lsp_records(&env, "evicted");
    assert_eq!(records.len(), 1, "one diagnostic per eviction: {records:?}");
    assert_eq!(records[0]["root"], json!(env.home_root.join("victim")));
    assert_eq!(records[0]["server"], "rust");
    let details = &records[0]["details"];
    let keys: std::collections::BTreeSet<&str> = details
        .as_object()
        .unwrap()
        .keys()
        .map(String::as_str)
        .collect();
    assert_eq!(
        keys,
        std::collections::BTreeSet::from([
            "estimate_bytes",
            "for",
            "free_after_bytes",
            "free_before_bytes",
            "peak_rss_kb",
            "pressure_full_avg10",
            "pressure_some_avg10",
            "reason",
            "reserve_bytes",
            "swap_free_after_bytes",
            "swap_free_before_bytes",
            "victim_rss_kb",
        ])
    );
    assert_eq!(details["reason"], "evicted");
    assert_eq!(details["peak_rss_kb"], 42);
    assert_eq!(details["estimate_bytes"], 1_000_000);
    assert_eq!(details["for"], json!({"root": root, "server": "rust"}));
}

#[test]
fn lsp_watchdog_short_on_memory_stops_ready_victim_and_records_killed() {
    let env = Env::new();
    let (_broker, _, stops) = broker_short_on_memory_with_ready_victim(&env);

    let stop = stops
        .recv_timeout(Duration::from_secs(30))
        .expect("housekeeping must stop the victim");
    assert_eq!(stop["reason"], "memory pressure");
    let deadline = Instant::now() + Duration::from_secs(10);
    let killed = loop {
        if let Some(record) = lsp_records(&env, "killed").into_iter().next() {
            break record;
        }
        assert!(Instant::now() < deadline, "the stop must be recorded");
        std::thread::sleep(Duration::from_millis(20));
    };
    assert_eq!(killed["root"], json!(env.home_root.join("victim")));
    assert_eq!(killed["server"], "rust");
    assert_eq!(killed["details"]["reason"], "memory pressure");
    assert_eq!(killed["details"]["peak_rss_kb"], 42);
}

#[test]
fn lsp_warm_launch_yields_to_a_live_required_ticket() {
    let env = Env::new();
    let _ticket = rimz::lsp::admission::testkit::enqueue_servers(
        &env.runtime_root.join("rimz/lsp/queue"),
        &[1_000_000],
    )
    .unwrap();
    let lsp = format!(
        "[lsp]\nreserve-percent = 0\nreserve-min = '0'\n{}",
        stub_server("rust", "warm", "1M")
    );
    launch_with_lsp(&env, &lsp);
    let entry = lsp_entry(&env, "rust");
    assert!(entry["state"].get("dormant").is_some(), "{entry}");
    let records = lsp_records(&env, "warm_deferred");
    assert_eq!(records.len(), 1, "{records:?}");
    assert_eq!(records[0]["details"], json!({"cause": "required queue"}));
}

#[test]
fn lsp_warm_server_named_first_yields_to_a_waiting_required_server_in_its_launch() {
    let env = Env::new();
    let lsp = format!(
        "[lsp]\nreserve-percent = 0\nreserve-min = '0'\n{}{}",
        stub_server("a-ruff", "warm", "1M"),
        stub_server("rust", "required", "1000000G")
    );
    let output = launch_with_lsp(&env, &lsp);
    assert!(!output.status.success());
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(
        stderr.contains("waiting to start language server rust"),
        "{stderr}"
    );
    assert!(
        stderr.contains("required but memory stayed short for 1s"),
        "{stderr}"
    );
    let entry = lsp_entry(&env, "a-ruff");
    assert!(entry["state"].get("dormant").is_some(), "{entry}");
    let records = lsp_records(&env, "warm_deferred");
    assert_eq!(records.len(), 1, "{records:?}");
    assert_eq!(records[0]["server"], "a-ruff");
    assert_eq!(records[0]["details"], json!({"cause": "required queue"}));
}

#[test]
fn lsp_stalled_server_stdin_crashes_and_reaps_child() {
    struct Cleanup {
        broker: std::process::Child,
        directory: std::path::PathBuf,
    }
    impl Drop for Cleanup {
        fn drop(&mut self) {
            if let Ok(mut stream) = UnixStream::connect(self.directory.join("sock")) {
                let _ = stream.set_read_timeout(Some(Duration::from_secs(2)));
                let _ = stream.set_write_timeout(Some(Duration::from_secs(2)));
                let _ = writeln!(
                    stream,
                    "{}",
                    json!({"op": "stop", "reason": "checkout removed"})
                );
                let mut line = String::new();
                let _ = BufReader::new(stream).read_line(&mut line);
            }
            let deadline = Instant::now() + Duration::from_secs(3);
            while self.broker.try_wait().ok().flatten().is_none() && Instant::now() < deadline {
                std::thread::sleep(Duration::from_millis(20));
            }
            let _ = self.broker.kill();
            let _ = self.broker.wait();
        }
    }

    let env = Env::new();
    let (broker, directory) = editor_broker_modes(&env, "10m", &["--stall-stdin"]);
    let mut cleanup = Cleanup {
        broker,
        directory: directory.clone(),
    };
    let mut editor = Editor::attach(&directory, "staller");
    editor.ready();

    let before = editor_rpc(&directory, json!({"op": "status"}));
    let server_pid = before["server_pid"]
        .as_u64()
        .expect("server_pid must be set while running") as u32;
    let server_token = before["server_start_token"]
        .as_str()
        .expect("server_start_token must be set while running")
        .to_owned();
    assert_eq!(
        rimz::proc::process_liveness(server_pid, Some(&server_token)),
        rimz::proc::ProcessLiveness::Live,
        "stub server must be live before flooding stdin: {before}"
    );

    // Bound socket writes so a synchronously stalled router fails instead of hanging.
    editor
        .0
        .get_ref()
        .set_write_timeout(Some(Duration::from_secs(2)))
        .unwrap();

    // Fill the OS stdin pipe buffer first so the writer blocks in write_all.
    let chunk = "x".repeat(64 * 1024);
    for _ in 0..4 {
        let frame = json!({"jsonrpc": "2.0", "method": "test/flood", "params": chunk});
        if rimz::lsp::protocol::write_frame(editor.0.get_mut(), &frame).is_err() {
            break;
        }
    }
    // Flood small notifications until the bounded writer queue saturates and crashes the server.
    'flood: for _ in 0..64 {
        for _ in 0..256 {
            let frame = json!({"jsonrpc": "2.0", "method": "test/flood", "params": null});
            if rimz::lsp::protocol::write_frame(editor.0.get_mut(), &frame).is_err() {
                break 'flood;
            }
        }
        let status = editor_rpc(&directory, json!({"op": "status"}));
        if !status["last_crash"].is_null() {
            break;
        }
    }

    let deadline = Instant::now() + Duration::from_secs(5);
    let status = loop {
        let status = editor_rpc(&directory, json!({"op": "status"}));
        if !status["last_crash"].is_null() || Instant::now() >= deadline {
            break status;
        }
        std::thread::sleep(Duration::from_millis(20));
    };
    assert_eq!(
        status["state"]["dormant"]["reason"], "crashed",
        "stalled server must end Crashed: {status}"
    );
    assert!(
        status["server_pid"].is_null(),
        "server_pid must be cleared after crash: {status}"
    );
    assert!(
        status["server_start_token"].is_null(),
        "server_start_token must be cleared after crash: {status}"
    );
    assert!(
        !status["last_crash"].is_null(),
        "last_crash must be recorded after queue saturation: {status}"
    );
    assert!(
        status["last_crash"]["error"]
            .as_str()
            .is_some_and(|error| error.contains("queue full")),
        "last_crash.error must report stdin queue saturation: {status}"
    );
    assert_eq!(
        rimz::proc::process_liveness(server_pid, Some(&server_token)),
        rimz::proc::ProcessLiveness::Dead,
        "stalled server process must be killed and reaped once server_pid is cleared"
    );

    let records = lsp_records(&env, "crashed");
    assert_eq!(
        records.len(),
        1,
        "expected one crashed diagnostic: {records:?}"
    );
    assert_eq!(
        records[0]["details"]["error"],
        status["last_crash"]["error"]
    );

    editor_rpc(
        &directory,
        json!({"op": "stop", "reason": "checkout removed"}),
    );
    assert!(cleanup.broker.wait().unwrap().success());
}

pub(super) struct BrokerGuard {
    pub(super) broker: std::process::Child,
    pub(super) directory: std::path::PathBuf,
}

impl Drop for BrokerGuard {
    fn drop(&mut self) {
        stop_broker_best_effort(&self.directory);
        let deadline = Instant::now() + Duration::from_secs(3);
        while self.broker.try_wait().ok().flatten().is_none() && Instant::now() < deadline {
            std::thread::sleep(Duration::from_millis(20));
        }
        let _ = self.broker.kill();
        let _ = self.broker.wait();
    }
}

fn wait_broker_exit(broker: &mut std::process::Child, label: &str) {
    let deadline = Instant::now() + Duration::from_secs(10);
    while broker.try_wait().unwrap().is_none() {
        assert!(Instant::now() < deadline, "{label} did not exit");
        std::thread::sleep(Duration::from_millis(20));
    }
}

fn stop_broker_best_effort(directory: &Path) {
    if let Ok(mut stream) = UnixStream::connect(directory.join("sock")) {
        let _ = stream.set_read_timeout(Some(Duration::from_secs(2)));
        let _ = stream.set_write_timeout(Some(Duration::from_secs(2)));
        let _ = writeln!(
            stream,
            "{}",
            json!({"op": "stop", "reason": "checkout removed"})
        );
        let mut line = String::new();
        let _ = BufReader::new(stream).read_line(&mut line);
    }
}

#[test]
fn lsp_reconcile_replaces_dormant_broker_on_hash_change_keeping_leases() {
    let env = Env::new();
    std::fs::write(env.project_root.join("Cargo.toml"), "").unwrap();
    std::fs::write(env.project_root.join("lib.rs"), "fn work() {}\n").unwrap();
    let stub = crate::common::cargo_bin("lsp-server-stub", env!("CARGO_BIN_EXE_lsp-server-stub"));
    let old_config: rimz::config::LspServerConfig = serde_json::from_value(json!({
        "command": [stub],
        "extensions": ["rs"],
        "root-markers": ["Cargo.toml"],
        "init-options": {"tag": "v1"},
        "memory-estimate": "1M"
    }))
    .unwrap();
    let mut machine = MachineConfig::default();
    machine.lsp.reserve_percent = 0;
    machine.lsp.reserve_min = "0".into();
    machine
        .lsp
        .servers
        .insert("rust".into(), old_config.clone());
    // Also configure a sibling server to verify attach reconciliation only judges its server.
    let sibling_config: rimz::config::LspServerConfig = serde_json::from_value(json!({
        "command": [stub],
        "extensions": ["py"],
        "root-markers": ["Cargo.toml"],
        "memory-estimate": "1M"
    }))
    .unwrap();
    machine
        .lsp
        .servers
        .insert("py".into(), sibling_config.clone());
    std::fs::create_dir_all(env.rimz_home()).unwrap();
    std::fs::write(
        env.rimz_home().join("config.toml"),
        toml::to_string(&std::collections::BTreeMap::from([("lsp", &machine.lsp)])).unwrap(),
    )
    .unwrap();

    let root = env.project_root.canonicalize().unwrap();
    let old_request = rimz::lsp::admission::ServeRequest {
        root: root.clone(),
        project: env.project_root.clone(),
        server: "rust".into(),
        settings_hash: rimz::lsp::history::settings_hash(&old_config),
        config: old_config.clone(),
        policy: machine.lsp.clone(),
        eager: false,
    };
    let (old_broker, directory) = spawn_test_broker(&env, &old_request);
    let mut old_broker = BrokerGuard {
        broker: old_broker,
        directory: directory.clone(),
    };
    let sibling_request = rimz::lsp::admission::ServeRequest {
        root: root.clone(),
        project: env.project_root.clone(),
        server: "py".into(),
        settings_hash: rimz::lsp::history::settings_hash(&sibling_config),
        config: sibling_config,
        policy: machine.lsp.clone(),
        eager: false,
    };
    let (sibling_broker, sibling_dir) = spawn_test_broker(&env, &sibling_request);
    let mut sibling_broker = BrokerGuard {
        broker: sibling_broker,
        directory: sibling_dir.clone(),
    };

    let holder = env.agent_owner_pid();
    assert_eq!(
        editor_rpc(
            &directory,
            json!({"op":"lease", "pid":holder, "start_token":rimz::proc::process_start_token(holder).unwrap()})
        )["ok"],
        true
    );
    let before = editor_rpc(&directory, json!({"op": "status"}));
    let sibling_before = editor_rpc(&sibling_dir, json!({"op": "status"}));

    // Edit init-options so settings_hash changes.
    let new_config: rimz::config::LspServerConfig = serde_json::from_value(json!({
        "command": [stub],
        "extensions": ["rs"],
        "root-markers": ["Cargo.toml"],
        "init-options": {"tag": "v2"},
        "memory-estimate": "1M"
    }))
    .unwrap();
    let new_hash = rimz::lsp::history::settings_hash(&new_config);
    assert_ne!(new_hash, before["settings_hash"]);
    machine.lsp.servers.insert("rust".into(), new_config);
    std::fs::write(
        env.rimz_home().join("config.toml"),
        toml::to_string(&std::collections::BTreeMap::from([("lsp", &machine.lsp)])).unwrap(),
    )
    .unwrap();

    // Query reconciles dormant stale broker, waits for exit, revives with new config & kept leases.
    env.rimz()
        .args(["lsp", "hover", "lib.rs:1:4"])
        .assert()
        .success()
        .stdout("fixture hover\n");
    wait_broker_exit(&mut old_broker.broker, "stale dormant broker");
    let after = editor_rpc(&directory, json!({"op": "status"}));
    assert_ne!(
        after["broker_pid"], before["broker_pid"],
        "dormant stale broker must be replaced: before={before} after={after}"
    );
    assert_eq!(after["settings_hash"], new_hash, "{after}");
    assert_eq!(
        after["leases"], before["leases"],
        "replacement must keep existing leases: before={before} after={after}"
    );
    let init = editor_query(&directory, "requests")["requests"]
        .as_array()
        .unwrap()
        .iter()
        .find(|req| req["method"] == "initialize")
        .cloned()
        .expect("new server must have initialized");
    assert_eq!(
        init["params"]["initializationOptions"]["tag"], "v2",
        "replacement server must run updated init-options: {init}"
    );
    assert!(
        !lsp_records(&env, "reconciled").is_empty(),
        "reconcile must record a diagnostic entry"
    );

    // Edit again, stop by hand, then attach to rust: Target::admit must replace rust and leave py
    // alone.
    let v3_config: rimz::config::LspServerConfig = serde_json::from_value(json!({
        "command": [stub],
        "extensions": ["rs"],
        "root-markers": ["Cargo.toml"],
        "init-options": {"tag": "v3"},
        "memory-estimate": "1M"
    }))
    .unwrap();
    let v3_hash = rimz::lsp::history::settings_hash(&v3_config);
    machine.lsp.servers.insert("rust".into(), v3_config);
    std::fs::write(
        env.rimz_home().join("config.toml"),
        toml::to_string(&std::collections::BTreeMap::from([("lsp", &machine.lsp)])).unwrap(),
    )
    .unwrap();
    env.rimz()
        .args(["lsp", "stop", "--server", "rust"])
        .assert()
        .success();

    let mut attach = env
        .rimz()
        .args(["lsp", "attach", "--server", "rust", "--stdio"])
        .stdin(std::process::Stdio::piped())
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::piped())
        .spawn()
        .unwrap();
    let mut attach_in = attach.stdin.take().unwrap();
    let mut attach_out = BufReader::new(attach.stdout.take().unwrap());
    rimz::lsp::protocol::write_frame(
        &mut attach_in,
        &json!({
            "jsonrpc": "2.0",
            "id": 1,
            "method": "initialize",
            "params": {"rootUri": url::Url::from_directory_path(&root).unwrap().to_string()}
        }),
    )
    .unwrap();
    let reply = rimz::lsp::protocol::read_frame(&mut attach_out).unwrap();
    assert_eq!(reply["id"], 1, "{reply}");
    let after_attach = editor_rpc(&directory, json!({"op": "status"}));
    assert_eq!(
        after_attach["settings_hash"], v3_hash,
        "attach must replace dormant stale broker: {after_attach}"
    );
    assert_ne!(after_attach["broker_pid"], after["broker_pid"]);
    assert!(
        after_attach["leases"]
            .as_array()
            .unwrap()
            .contains(&before["leases"][0]),
        "attach replacement must preserve agent leases: {after_attach}"
    );
    assert!(
        sibling_broker.broker.try_wait().unwrap().is_none(),
        "attach narrowed config must not retire sibling py broker"
    );
    assert_eq!(
        editor_rpc(&sibling_dir, json!({"op": "status"}))["broker_pid"],
        sibling_before["broker_pid"]
    );

    drop(attach_in);
    let _ = attach.wait();
}

#[test]
fn lsp_reconcile_retires_removed_server_without_reviving() {
    let env = Env::new();
    std::fs::write(env.project_root.join("Cargo.toml"), "").unwrap();
    std::fs::write(env.project_root.join("lib.rs"), "fn work() {}\n").unwrap();
    let (broker, directory, request) = start_stub_broker(&env, env.project_root.clone());
    let mut broker = BrokerGuard {
        broker,
        directory: directory.clone(),
    };
    let holder = env.agent_owner_pid();
    assert_eq!(
        editor_rpc(
            &directory,
            json!({"op":"lease", "pid":holder, "start_token":rimz::proc::process_start_token(holder).unwrap()})
        )["ok"],
        true
    );

    // Remove the server from machine config entirely.
    let empty_machine = MachineConfig::default();
    std::fs::write(
        env.rimz_home().join("config.toml"),
        toml::to_string(&std::collections::BTreeMap::from([(
            "lsp",
            &empty_machine.lsp,
        )]))
        .unwrap(),
    )
    .unwrap();

    // Status reconciles through Checkout, retiring the removed server without reviving it.
    env.rimz().args(["lsp", "status"]).assert().code(3);
    wait_broker_exit(&mut broker.broker, "removed server broker");
    assert!(
        !directory.join("sock").exists(),
        "retired removed broker must unlink its socket"
    );
    assert!(
        lsp_records(&env, "revived").is_empty(),
        "removed server must not be revived"
    );
    assert!(
        !lsp_records(&env, "reconciled").is_empty(),
        "reconcile must record a diagnostic entry"
    );
    env.rimz()
        .args(["lsp", "hover", "lib.rs:1:4"])
        .assert()
        .code(3);
    assert!(
        lsp_records(&env, "revived").is_empty(),
        "query must not revive removed server"
    );
    // Dead unconfigured row must not stay selectable for pathless or named queries.
    env.rimz()
        .args(["lsp", "find", "work"])
        .assert()
        .code(3)
        .stderr(predicates::str::contains("none configured"));
    env.rimz()
        .args(["lsp", "def", "--server", "rust", "work"])
        .assert()
        .code(2)
        .stderr(predicates::str::contains("no language server named rust"));

    // With another navigating server configured and live, the dead removed row must not cause
    // MultipleServers on pathless queries and naming it stays an unknown-server refusal.
    let stub = crate::common::cargo_bin("lsp-server-stub", env!("CARGO_BIN_EXE_lsp-server-stub"));
    let py_cfg: rimz::config::LspServerConfig = serde_json::from_value(json!({
        "command": [stub],
        "extensions": ["py"],
        "root-markers": ["Cargo.toml"],
        "memory-estimate": "1M"
    }))
    .unwrap();
    let mut py_machine = MachineConfig::default();
    py_machine.lsp.reserve_percent = 0;
    py_machine.lsp.reserve_min = "0".into();
    py_machine.lsp.servers.insert("py".into(), py_cfg.clone());
    std::fs::write(
        env.rimz_home().join("config.toml"),
        toml::to_string(&std::collections::BTreeMap::from([(
            "lsp",
            &py_machine.lsp,
        )]))
        .unwrap(),
    )
    .unwrap();
    let py_req = rimz::lsp::admission::ServeRequest {
        root: env.project_root.canonicalize().unwrap(),
        project: env.project_root.canonicalize().unwrap(),
        server: "py".into(),
        settings_hash: rimz::lsp::history::settings_hash(&py_cfg),
        config: py_cfg,
        policy: py_machine.lsp.clone(),
        eager: false,
    };
    let (py_child, py_dir) = spawn_test_broker(&env, &py_req);
    let _py_broker = BrokerGuard {
        broker: py_child,
        directory: py_dir,
    };
    env.rimz().args(["lsp", "find", "work"]).assert().success();
    env.rimz()
        .args(["lsp", "def", "--server", "rust", "work"])
        .assert()
        .code(2)
        .stderr(predicates::str::contains(
            "no language server named rust; configured: py",
        ));
    drop(_py_broker);
    std::fs::write(
        env.rimz_home().join("config.toml"),
        toml::to_string(&std::collections::BTreeMap::from([(
            "lsp",
            &empty_machine.lsp,
        )]))
        .unwrap(),
    )
    .unwrap();

    // Also verify `launcher::lsp_admission::admit` retires a removed server before its early
    // return when machine config has no servers and `.rimz/config.toml` is absent.
    let in_proc_dir = rimz::lsp::registry::directory(&request.root, &request.server).unwrap();
    let in_proc_broker = std::process::Command::new(env.rimz_bin())
        .args([
            "lsp",
            "serve",
            "--request",
            &serde_json::to_string(&request).unwrap(),
        ])
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .spawn()
        .unwrap();
    let mut in_proc_broker = BrokerGuard {
        broker: in_proc_broker,
        directory: in_proc_dir.clone(),
    };
    let deadline = Instant::now() + Duration::from_secs(10);
    while !in_proc_dir.join("entry.json").exists() {
        assert!(in_proc_broker.broker.try_wait().unwrap().is_none());
        assert!(Instant::now() < deadline);
        std::thread::sleep(Duration::from_millis(20));
    }
    let mut unattended = rimz::launcher::Unattended;
    rimz::launcher::lsp_admission::admit(&env.project_root, &empty_machine, &mut unattended)
        .expect("admit with empty config must succeed");
    wait_broker_exit(
        &mut in_proc_broker.broker,
        "launch-admit removed server broker",
    );
    assert!(!in_proc_dir.join("sock").exists());
    let _ = std::fs::remove_dir_all(&in_proc_dir);
}

#[test]
fn lsp_reconcile_marks_serving_or_attached_stale_broker_and_swaps_at_dormancy() {
    let env = Env::new();
    std::fs::write(env.project_root.join("Cargo.toml"), "").unwrap();
    std::fs::write(env.project_root.join("lib.rs"), "fn work() {}\n").unwrap();
    let (broker, directory, mut request) = start_stub_broker(&env, env.project_root.clone());
    let mut broker = BrokerGuard {
        broker,
        directory: directory.clone(),
    };
    let holder = env.agent_owner_pid();
    assert_eq!(
        editor_rpc(
            &directory,
            json!({"op":"lease", "pid":holder, "start_token":rimz::proc::process_start_token(holder).unwrap()})
        )["ok"],
        true
    );

    // Part A: Serving broker is marked, stays serving, then retires on stop and swaps on next
    // query.
    env.rimz()
        .args(["lsp", "hover", "lib.rs:1:4"])
        .assert()
        .success()
        .stdout("fixture hover\n");
    let before = editor_rpc(&directory, json!({"op": "status"}));
    request.config.init_options = Some(json!({"tag": "serving-v2"}));
    let v2_hash = rimz::lsp::history::settings_hash(&request.config);
    write_unreserved_config(&env, &request);

    env.rimz()
        .args(["lsp", "hover", "lib.rs:1:4"])
        .assert()
        .success()
        .stdout("fixture hover\n");
    assert!(
        broker.broker.try_wait().unwrap().is_none(),
        "serving stale broker must only be marked, not killed mid-session"
    );
    assert_eq!(
        editor_rpc(&directory, json!({"op": "status"}))["broker_pid"],
        before["broker_pid"]
    );
    let records = lsp_records(&env, "reconciled");
    assert!(
        records
            .iter()
            .any(|record| record["details"]["outcome"] == "marked"),
        "expected marked reconcile record: {records:?}"
    );

    env.rimz().args(["lsp", "stop"]).assert().success();
    wait_broker_exit(&mut broker.broker, "marked serving broker after stop");

    env.rimz()
        .args(["lsp", "hover", "lib.rs:1:4"])
        .assert()
        .success()
        .stdout("fixture hover\n");
    let after = editor_rpc(&directory, json!({"op": "status"}));
    assert_ne!(after["broker_pid"], before["broker_pid"]);
    assert_eq!(after["settings_hash"], v2_hash, "{after}");
    assert_eq!(after["leases"], before["leases"]);

    // Part B: Dormant broker with an attached editor is only marked and retires when editor
    // detaches.
    env.rimz().args(["lsp", "stop"]).assert().success();
    let mut editor = env
        .rimz()
        .args(["lsp", "attach", "--server", "rust", "--stdio"])
        .stdin(std::process::Stdio::piped())
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::piped())
        .spawn()
        .unwrap();
    let mut editor_in = editor.stdin.take().unwrap();
    let mut editor_out = BufReader::new(editor.stdout.take().unwrap());
    let root = env.project_root.canonicalize().unwrap();
    rimz::lsp::protocol::write_frame(
        &mut editor_in,
        &json!({
            "jsonrpc": "2.0",
            "id": 1,
            "method": "initialize",
            "params": {"rootUri": url::Url::from_directory_path(&root).unwrap().to_string()}
        }),
    )
    .unwrap();
    let _ = rimz::lsp::protocol::read_frame(&mut editor_out).unwrap();
    env.rimz().args(["lsp", "stop"]).assert().success();
    let before_detach = editor_rpc(&directory, json!({"op": "status"}));
    let before_detach_pid = before_detach["broker_pid"].as_u64().unwrap() as u32;
    assert_eq!(before_detach["attached"].as_array().unwrap().len(), 1);

    request.config.init_options = Some(json!({"tag": "attached-v3"}));
    let v3_hash = rimz::lsp::history::settings_hash(&request.config);
    write_unreserved_config(&env, &request);

    // Status reconciles through Checkout, marking the attached dormant broker without killing it.
    env.rimz().args(["lsp", "status"]).assert().success();
    assert_eq!(
        editor_rpc(&directory, json!({"op": "status"}))["broker_pid"],
        before_detach["broker_pid"],
        "editor-attached stale broker must stay alive until editor detaches"
    );

    // Detach editor -> broker retires immediately at dormancy.
    drop(editor_in);
    let _ = editor.wait();
    let deadline = Instant::now() + Duration::from_secs(10);
    while rimz::proc::process_liveness(before_detach_pid, None) == rimz::proc::ProcessLiveness::Live
    {
        assert!(
            Instant::now() < deadline,
            "marked broker did not retire after last editor detached"
        );
        std::thread::sleep(Duration::from_millis(20));
    }

    // Next status revives v3 with kept agent lease.
    let status = env
        .rimz()
        .args(["lsp", "status", "--json"])
        .output()
        .unwrap();
    assert!(status.status.success(), "{status:?}");
    let status: Value = serde_json::from_slice(&status.stdout).unwrap();
    assert_eq!(status["settings_hash"], v3_hash, "{status}");
    assert!(
        status["leases"]
            .as_array()
            .unwrap()
            .contains(&before["leases"][0]),
        "revival must preserve agent lease: {status}"
    );
}

#[test]
fn lsp_reconcile_handles_drift_never_routes_to_untrusted_and_revives_on_regrant() {
    let env = Env::new();
    std::fs::write(env.project_root.join("Cargo.toml"), "").unwrap();
    std::fs::write(env.project_root.join("lib.rs"), "fn work() {}\n").unwrap();
    std::fs::write(env.project_root.join("app.py"), "def work(): pass\n").unwrap();
    let stub = crate::common::cargo_bin("lsp-server-stub", env!("CARGO_BIN_EXE_lsp-server-stub"));
    let root = env.project_root.canonicalize().unwrap();

    // Machine config declares `rust` (v1) and `mach` (untouched).
    let machine_rust: rimz::config::LspServerConfig = serde_json::from_value(json!({
        "command": [stub],
        "extensions": ["rs"],
        "root-markers": ["Cargo.toml"],
        "init-options": {"origin": "machine"},
        "memory-estimate": "1M"
    }))
    .unwrap();
    let machine_only: rimz::config::LspServerConfig = serde_json::from_value(json!({
        "command": [stub],
        "extensions": ["txt"],
        "root-markers": ["Cargo.toml"],
        "init-options": {"origin": "machine-only"},
        "memory-estimate": "1M"
    }))
    .unwrap();
    let mut machine = MachineConfig::default();
    machine.lsp.reserve_percent = 0;
    machine.lsp.reserve_min = "0".into();
    machine
        .lsp
        .servers
        .insert("rust".into(), machine_rust.clone());
    machine
        .lsp
        .servers
        .insert("mach".into(), machine_only.clone());
    std::fs::create_dir_all(env.rimz_home()).unwrap();
    std::fs::write(
        env.rimz_home().join("config.toml"),
        toml::to_string(&std::collections::BTreeMap::from([("lsp", &machine.lsp)])).unwrap(),
    )
    .unwrap();

    // Project config declares project-only `proj` (.py) and overrides `rust`.
    let project_toml = |tag: &str| {
        format!(
            "[lsp.servers.proj]\ncommand = [{stub:?}]\nextensions = ['py']\nroot-markers = ['Cargo.toml']\nmemory-estimate = '1M'\n[lsp.servers.proj.init-options]\norigin = 'project'\ntag = '{tag}'\n\n[lsp.servers.rust]\ncommand = [{stub:?}]\nextensions = ['rs']\nroot-markers = ['Cargo.toml']\nmemory-estimate = '1M'\n[lsp.servers.rust.init-options]\norigin = 'project'\ntag = '{tag}'\n"
        )
    };
    env.write_config(&env.project_root, &project_toml("trusted"));
    env.rimz().args(["trust", "grant"]).assert().success();

    let effective =
        rimz::config::effective::load_with_roots(&machine, &env.project_root, &env.rimz_home())
            .unwrap();
    let spawn = |name: &str, cfg: &rimz::config::LspServerConfig| {
        let req = rimz::lsp::admission::ServeRequest {
            root: root.clone(),
            project: env.project_root.clone(),
            server: name.into(),
            settings_hash: rimz::lsp::history::settings_hash(cfg),
            config: cfg.clone(),
            policy: machine.lsp.clone(),
            eager: false,
        };
        let (broker, dir) = spawn_test_broker(&env, &req);
        let holder = env.agent_owner_pid();
        assert_eq!(
            editor_rpc(
                &dir,
                json!({"op":"lease", "pid":holder, "start_token":rimz::proc::process_start_token(holder).unwrap()})
            )["ok"],
            true
        );
        (
            BrokerGuard {
                broker,
                directory: dir.clone(),
            },
            dir,
        )
    };
    let (mut proj_broker, proj_dir) = spawn("proj", &effective.lsp_servers["proj"]);
    let (mut rust_broker, rust_dir) = spawn("rust", &effective.lsp_servers["rust"]);
    let (mut mach_broker, mach_dir) = spawn("mach", &effective.lsp_servers["mach"]);

    // Attach an editor to `proj` and warm `rust` so both are actively serving.
    let mut editor = env
        .rimz()
        .args(["lsp", "attach", "--server", "proj", "--stdio"])
        .stdin(std::process::Stdio::piped())
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::piped())
        .spawn()
        .unwrap();
    let mut editor_in = editor.stdin.take().unwrap();
    let mut editor_out = BufReader::new(editor.stdout.take().unwrap());
    rimz::lsp::protocol::write_frame(
        &mut editor_in,
        &json!({
            "jsonrpc": "2.0",
            "id": 1,
            "method": "initialize",
            "params": {"rootUri": url::Url::from_directory_path(&root).unwrap().to_string()}
        }),
    )
    .unwrap();
    let _ = rimz::lsp::protocol::read_frame(&mut editor_out).unwrap();
    env.rimz()
        .args(["lsp", "hover", "lib.rs:1:4"])
        .assert()
        .success();

    let proj_before = editor_rpc(&proj_dir, json!({"op": "status"}));
    let rust_before = editor_rpc(&rust_dir, json!({"op": "status"}));
    let mach_before = editor_rpc(&mach_dir, json!({"op": "status"}));

    // Drift `.rimz/config.toml` -> auto-revoke (Stale)!
    env.write_config(&env.project_root, &project_toml("drifted"));

    // Next query reconciles: stops `proj` (ends editor with `untrusted`), stops project-overridden
    // `rust` and immediately revives machine namesake `rust`, leaves `mach` untouched.
    env.rimz()
        .args(["lsp", "hover", "lib.rs:1:4"])
        .assert()
        .success()
        .stdout("fixture hover\n");

    wait_broker_exit(&mut proj_broker.broker, "drifted project-only broker");
    wait_broker_exit(&mut rust_broker.broker, "drifted project-override broker");

    drop(editor_in);
    let editor_output = editor.wait_with_output().unwrap();
    assert_eq!(editor_output.status.code(), Some(3), "{editor_output:?}");
    let editor_stderr = String::from_utf8_lossy(&editor_output.stderr);
    assert!(
        editor_stderr.contains("stopped: untrusted"),
        "attached editor must receive untrusted stop reason: {editor_stderr}"
    );

    // `proj` kept its row and leases with dormant reason `untrusted`, not revived while untrusted.
    assert!(!proj_dir.join("sock").exists());
    let proj_kept: Value =
        serde_json::from_slice(&std::fs::read(proj_dir.join("entry.json")).unwrap()).unwrap();
    assert_eq!(
        proj_kept["state"]["dormant"]["reason"], "untrusted",
        "{proj_kept}"
    );
    assert!(
        proj_kept["leases"]
            .as_array()
            .unwrap()
            .contains(&proj_before["leases"][0]),
        "forced stop must preserve agent leases: {proj_kept}"
    );

    // `rust` was revived as the machine namesake with kept leases.
    let rust_after = editor_rpc(&rust_dir, json!({"op": "status"}));
    assert_ne!(rust_after["broker_pid"], rust_before["broker_pid"]);
    assert_eq!(
        rust_after["settings_hash"],
        rimz::lsp::history::settings_hash(&machine_rust),
        "{rust_after}"
    );
    assert_eq!(rust_after["leases"], rust_before["leases"]);

    // `mach` kept running untouched.
    assert!(mach_broker.broker.try_wait().unwrap().is_none());
    assert_eq!(
        editor_rpc(&mach_dir, json!({"op": "status"}))["broker_pid"],
        mach_before["broker_pid"]
    );

    // Queries never route to `proj` (implicit .py, named --server proj, or even if a stale live
    // row remained unreachable in the registry!).
    env.rimz()
        .args(["lsp", "def", "--server", "proj", "work"])
        .assert()
        .code(1)
        .stderr(predicates::str::contains("rimz trust grant lsp:proj"));
    env.rimz()
        .args(["lsp", "hover", "app.py:1:5"])
        .assert()
        .code(1);

    // Simulate an unreachable trust-affected broker row (live process PID, no responsive socket):
    // QueryContext must still drop it and never route to it or validate its name.
    let mut stuck_entry = proj_kept.clone();
    stuck_entry["broker_pid"] = json!(std::process::id());
    stuck_entry["broker_start_token"] =
        json!(rimz::proc::process_start_token(std::process::id()).unwrap());
    std::fs::write(proj_dir.join("entry.json"), stuck_entry.to_string()).unwrap();
    env.rimz()
        .args(["lsp", "def", "--server", "proj", "work"])
        .assert()
        .code(1)
        .stderr(predicates::str::contains("rimz trust grant lsp:proj"));
    // Restore the dead broker_pid row so re-grant can revive it cleanly.
    std::fs::write(proj_dir.join("entry.json"), proj_kept.to_string()).unwrap();

    // Re-grant trust -> next query revives `proj` with its kept leases!
    env.rimz().args(["trust", "grant"]).assert().success();
    env.rimz()
        .args(["lsp", "hover", "app.py:1:5"])
        .assert()
        .success()
        .stdout("fixture hover\n");
    let proj_revived = editor_rpc(&proj_dir, json!({"op": "status"}));
    assert_ne!(proj_revived["broker_pid"], proj_before["broker_pid"]);
    assert!(
        proj_revived["leases"]
            .as_array()
            .unwrap()
            .contains(&proj_before["leases"][0]),
        "re-grant revival must keep agent leases: {proj_revived}"
    );
}

#[cfg(target_os = "linux")]
#[test]
fn lsp_reconcile_in_foreign_pid_ns_keeps_stale_broker_and_stops_untrusted_broker() {
    let current_ns = rimz::proc::pid_namespace_id().expect("Linux PID namespace");
    let env = Env::new();
    std::fs::write(env.project_root.join("Cargo.toml"), "").unwrap();
    std::fs::write(env.project_root.join("lib.rs"), "fn work() {}\n").unwrap();
    std::fs::write(env.project_root.join("app.py"), "def work(): pass\n").unwrap();
    let stub = crate::common::cargo_bin("lsp-server-stub", env!("CARGO_BIN_EXE_lsp-server-stub"));
    let root = env.project_root.canonicalize().unwrap();

    let rust_v1: rimz::config::LspServerConfig = serde_json::from_value(json!({
        "command": [stub],
        "extensions": ["rs"],
        "root-markers": ["Cargo.toml"],
        "init-options": {"tag": "v1"},
        "memory-estimate": "1M"
    }))
    .unwrap();
    let mut machine = MachineConfig::default();
    machine.lsp.reserve_percent = 0;
    machine.lsp.reserve_min = "0".into();
    machine.lsp.servers.insert("rust".into(), rust_v1.clone());
    std::fs::create_dir_all(env.rimz_home()).unwrap();
    std::fs::write(
        env.rimz_home().join("config.toml"),
        toml::to_string(&std::collections::BTreeMap::from([("lsp", &machine.lsp)])).unwrap(),
    )
    .unwrap();

    let project_toml = |tag: &str| {
        format!(
            "[lsp.servers.proj]\ncommand = [{stub:?}]\nextensions = ['py']\nroot-markers = ['Cargo.toml']\nmemory-estimate = '1M'\n[lsp.servers.proj.init-options]\ntag = '{tag}'\n"
        )
    };
    env.write_config(&env.project_root, &project_toml("trusted"));
    env.rimz().args(["trust", "grant"]).assert().success();
    let effective =
        rimz::config::effective::load_with_roots(&machine, &env.project_root, &env.rimz_home())
            .unwrap();

    let spawn = |name: &str, cfg: &rimz::config::LspServerConfig| {
        let req = rimz::lsp::admission::ServeRequest {
            root: root.clone(),
            project: env.project_root.clone(),
            server: name.into(),
            settings_hash: rimz::lsp::history::settings_hash(cfg),
            config: cfg.clone(),
            policy: machine.lsp.clone(),
            eager: false,
        };
        let (broker, dir) = spawn_test_broker(&env, &req);
        let holder = env.agent_owner_pid();
        assert_eq!(
            editor_rpc(
                &dir,
                json!({"op":"lease", "pid":holder, "start_token":rimz::proc::process_start_token(holder).unwrap()})
            )["ok"],
            true
        );
        (
            BrokerGuard {
                broker,
                directory: dir.clone(),
            },
            dir,
        )
    };
    let (mut rust_broker, rust_dir) = spawn("rust", &rust_v1);
    let (mut proj_broker, proj_dir) = spawn("proj", &effective.lsp_servers["proj"]);
    let rust_before = editor_rpc(&rust_dir, json!({"op": "status"}));

    // Stamp workspace.json with a different host PID namespace so `rimz` runs as a sandboxed
    // caller that cannot spawn a replacement host broker.
    let workspace = env.resolve_workspace(&env.project_root);
    let state_paths = env.state_path_for(&env.project_root);
    let record = rimz::workspace::record::WorkspaceRecord {
        layout: 2,
        workspace_id: workspace.workspace_id,
        project_root: workspace.project_root,
        worktree_root: None,
        session_name: workspace.session_name,
        root_class: workspace.root_class,
        rimz_bin: Some(env.rimz_bin()),
        rimz_build: None,
        host_pid_ns: Some(format!("{current_ns}9")),
        pins: Default::default(),
        remote_control_off: Default::default(),
        agent_shell: None,
        terminal_path: None,
        skipped: Vec::new(),
        updated_at: jiff::Timestamp::now(),
    };
    rimz::workspace::record::write(&state_paths, &record).unwrap();

    // Make `rust` stale (trusted config edit) and `proj` trust-affected (project config drift).
    let rust_v2: rimz::config::LspServerConfig = serde_json::from_value(json!({
        "command": [stub],
        "extensions": ["rs"],
        "root-markers": ["Cargo.toml"],
        "init-options": {"tag": "v2"},
        "memory-estimate": "1M"
    }))
    .unwrap();
    machine.lsp.servers.insert("rust".into(), rust_v2);
    std::fs::write(
        env.rimz_home().join("config.toml"),
        toml::to_string(&std::collections::BTreeMap::from([("lsp", &machine.lsp)])).unwrap(),
    )
    .unwrap();
    env.write_config(&env.project_root, &project_toml("drifted"));

    // Query from the foreign PID namespace: `rust` must NOT be gracefully retired (it serves
    // the query), while `proj` MUST still be force-stopped as untrusted.
    env.rimz()
        .args(["lsp", "hover", "lib.rs:1:4"])
        .assert()
        .success()
        .stdout("fixture hover\n");
    assert!(
        rust_broker.broker.try_wait().unwrap().is_none(),
        "foreign-PID-ns query must not retire a dormant stale broker it cannot replace"
    );
    assert_eq!(
        editor_rpc(&rust_dir, json!({"op": "status"}))["broker_pid"],
        rust_before["broker_pid"]
    );
    wait_broker_exit(&mut proj_broker.broker, "drifted untrusted project broker");
    assert!(!proj_dir.join("sock").exists());
    let proj_kept: Value =
        serde_json::from_slice(&std::fs::read(proj_dir.join("entry.json")).unwrap()).unwrap();
    assert_eq!(
        proj_kept["state"]["dormant"]["reason"], "untrusted",
        "{proj_kept}"
    );
}

#[test]
fn lsp_root_override_uses_checkout_project_config_and_trust() {
    let env = Env::new();
    crate::common::git::init_repo(&env.project_root);
    std::fs::write(env.project_root.join("Cargo.toml"), "").unwrap();
    std::fs::write(env.project_root.join("lib.rs"), "fn work() {}\n").unwrap();
    let sub = env.project_root.join("sub");
    std::fs::create_dir_all(&sub).unwrap();
    std::fs::write(sub.join("lib.rs"), "fn work() {}\n").unwrap();
    crate::common::git::git(
        &env.project_root,
        &["add", "Cargo.toml", "lib.rs", "sub/lib.rs"],
    );
    crate::common::git::git(&env.project_root, &["commit", "-m", "fixture sources"]);

    let wt = env.home_root.join("linked-wt");
    crate::common::git::git(
        &env.project_root,
        &["worktree", "add", "-b", "linked", wt.to_str().unwrap()],
    );
    let root = env.project_root.canonicalize().unwrap();
    let sub = sub.canonicalize().unwrap();
    let wt = wt.canonicalize().unwrap();

    let stub = crate::common::cargo_bin("lsp-server-stub", env!("CARGO_BIN_EXE_lsp-server-stub"));
    let mut machine = MachineConfig::default();
    machine.lsp.reserve_percent = 0;
    machine.lsp.reserve_min = "0".into();
    std::fs::create_dir_all(env.rimz_home()).unwrap();
    std::fs::write(
        env.rimz_home().join("config.toml"),
        toml::to_string(&std::collections::BTreeMap::from([("lsp", &machine.lsp)])).unwrap(),
    )
    .unwrap();
    env.write_config(
        &env.project_root,
        &format!(
            "[lsp.servers.proj]\ncommand = [{stub:?}]\nextensions = ['rs']\nroot-markers = ['Cargo.toml']\nmemory-estimate = '1M'\n"
        ),
    );
    env.rimz().args(["trust", "grant"]).assert().success();
    let effective =
        rimz::config::effective::load_with_roots(&machine, &env.project_root, &env.rimz_home())
            .unwrap();
    let proj_cfg = &effective.lsp_servers["proj"];

    let spawn = |checkout_root: &Path| {
        let req = rimz::lsp::admission::ServeRequest {
            root: checkout_root.to_path_buf(),
            project: root.clone(),
            server: "proj".into(),
            settings_hash: rimz::lsp::history::settings_hash(proj_cfg),
            config: proj_cfg.clone(),
            policy: machine.lsp.clone(),
            eager: false,
        };
        let (broker, dir) = spawn_test_broker(&env, &req);
        let holder = env.agent_owner_pid();
        assert_eq!(
            editor_rpc(
                &dir,
                json!({"op":"lease", "pid":holder, "start_token":rimz::proc::process_start_token(holder).unwrap()})
            )["ok"],
            true
        );
        (
            BrokerGuard {
                broker,
                directory: dir.clone(),
            },
            dir,
        )
    };
    let (mut main_broker, main_dir) = spawn(&root);
    let (mut wt_broker, wt_dir) = spawn(&wt);
    let main_before = editor_rpc(&main_dir, json!({"op": "status"}));
    let wt_before = editor_rpc(&wt_dir, json!({"op": "status"}));

    // `--root <subdirectory>` must keep the enclosing checkout's broker running and select it.
    env.rimz()
        .current_dir(&sub)
        .arg("--root")
        .arg(&sub)
        .args(["lsp", "hover", "lib.rs:1:4"])
        .assert()
        .success()
        .stdout("fixture hover\n");
    assert!(
        main_broker.broker.try_wait().unwrap().is_none(),
        "--root <subdirectory> must not retire the enclosing checkout's project broker"
    );
    assert_eq!(
        editor_rpc(&main_dir, json!({"op": "status"}))["broker_pid"],
        main_before["broker_pid"]
    );

    // `--root <linked worktree>` must read trust from the main repository, not the worktree path.
    env.rimz()
        .current_dir(&wt)
        .arg("--root")
        .arg(&wt)
        .args(["lsp", "hover", "lib.rs:1:4"])
        .assert()
        .success()
        .stdout("fixture hover\n");
    assert!(
        wt_broker.broker.try_wait().unwrap().is_none(),
        "--root <linked worktree> must not force-stop the worktree's trusted project broker"
    );
    assert_eq!(
        editor_rpc(&wt_dir, json!({"op": "status"}))["broker_pid"],
        wt_before["broker_pid"]
    );
}

#[test]
fn lsp_reconcile_drift_in_one_worktree_stops_sibling_worktree_untrusted_only() {
    use std::io::BufReader;

    let env = Env::new();
    crate::common::git::init_repo(&env.project_root);
    std::fs::write(env.project_root.join("Cargo.toml"), "").unwrap();
    std::fs::write(env.project_root.join("lib.rs"), "fn work() {}\n").unwrap();
    crate::common::git::git(&env.project_root, &["add", "Cargo.toml", "lib.rs"]);
    crate::common::git::git(&env.project_root, &["commit", "-m", "fixture sources"]);

    let sibling_wt = env.home_root.join("sibling-wt");
    crate::common::git::git(
        &env.project_root,
        &[
            "worktree",
            "add",
            "-b",
            "sibling",
            sibling_wt.to_str().unwrap(),
        ],
    );
    let root = env.project_root.canonicalize().unwrap();
    let sibling_wt = sibling_wt.canonicalize().unwrap();
    let stub = crate::common::cargo_bin("lsp-server-stub", env!("CARGO_BIN_EXE_lsp-server-stub"));

    let machine_rust: rimz::config::LspServerConfig = serde_json::from_value(json!({
        "command": [stub],
        "extensions": ["rs"],
        "root-markers": ["Cargo.toml"],
        "init-options": {"origin": "machine"},
        "memory-estimate": "1M"
    }))
    .unwrap();
    let machine_only_v1: rimz::config::LspServerConfig = serde_json::from_value(json!({
        "command": [stub],
        "extensions": ["txt"],
        "root-markers": ["Cargo.toml"],
        "init-options": {"tag": "v1"},
        "memory-estimate": "1M"
    }))
    .unwrap();
    let mut machine = MachineConfig::default();
    machine.lsp.reserve_percent = 0;
    machine.lsp.reserve_min = "0".into();
    machine
        .lsp
        .servers
        .insert("rust".into(), machine_rust.clone());
    machine
        .lsp
        .servers
        .insert("mach".into(), machine_only_v1.clone());
    std::fs::create_dir_all(env.rimz_home()).unwrap();
    std::fs::write(
        env.rimz_home().join("config.toml"),
        toml::to_string(&std::collections::BTreeMap::from([("lsp", &machine.lsp)])).unwrap(),
    )
    .unwrap();

    let project_toml = |tag: &str| {
        format!(
            "[lsp.servers.rust]\ncommand = [{stub:?}]\nextensions = ['rs']\nroot-markers = ['Cargo.toml']\nmemory-estimate = '1M'\n[lsp.servers.rust.init-options]\norigin = 'project-{tag}'\n"
        )
    };
    env.write_config(&env.project_root, &project_toml("trusted"));
    env.rimz().args(["trust", "grant"]).assert().success();
    let effective =
        rimz::config::effective::load_with_roots(&machine, &env.project_root, &env.rimz_home())
            .unwrap();

    let spawn = |checkout_root: &Path, name: &str, cfg: &rimz::config::LspServerConfig| {
        let req = rimz::lsp::admission::ServeRequest {
            root: checkout_root.to_path_buf(),
            project: root.clone(),
            server: name.into(),
            settings_hash: rimz::lsp::history::settings_hash(cfg),
            config: cfg.clone(),
            policy: machine.lsp.clone(),
            eager: false,
        };
        let (broker, dir) = spawn_test_broker(&env, &req);
        let holder = env.agent_owner_pid();
        assert_eq!(
            editor_rpc(
                &dir,
                json!({"op":"lease", "pid":holder, "start_token":rimz::proc::process_start_token(holder).unwrap()})
            )["ok"],
            true
        );
        (
            BrokerGuard {
                broker,
                directory: dir.clone(),
            },
            dir,
        )
    };
    let (mut wt_rust_broker, wt_rust_dir) =
        spawn(&sibling_wt, "rust", &effective.lsp_servers["rust"]);
    let (mut wt_mach_broker, wt_mach_dir) = spawn(&sibling_wt, "mach", &machine_only_v1);
    let wt_rust_before = editor_rpc(&wt_rust_dir, json!({"op": "status"}));
    let wt_mach_before = editor_rpc(&wt_mach_dir, json!({"op": "status"}));

    // Attach an editor to the sibling worktree's project-overridden `rust` broker.
    let mut editor = env
        .rimz()
        .current_dir(&sibling_wt)
        .args(["lsp", "attach", "--server", "rust", "--stdio"])
        .stdin(std::process::Stdio::piped())
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::piped())
        .spawn()
        .unwrap();
    let mut editor_in = editor.stdin.take().unwrap();
    let mut editor_out = BufReader::new(editor.stdout.take().unwrap());
    rimz::lsp::protocol::write_frame(
        &mut editor_in,
        &json!({
            "jsonrpc": "2.0",
            "id": 1,
            "method": "initialize",
            "params": {"rootUri": url::Url::from_directory_path(&sibling_wt).unwrap().to_string()}
        }),
    )
    .unwrap();
    let _ = rimz::lsp::protocol::read_frame(&mut editor_out).unwrap();

    // Make `mach` stale in machine config and drift `.rimz/config.toml` so `rust` is untrusted.
    let machine_only_v2: rimz::config::LspServerConfig = serde_json::from_value(json!({
        "command": [stub],
        "extensions": ["txt"],
        "root-markers": ["Cargo.toml"],
        "init-options": {"tag": "v2"},
        "memory-estimate": "1M"
    }))
    .unwrap();
    machine.lsp.servers.insert("mach".into(), machine_only_v2);
    std::fs::write(
        env.rimz_home().join("config.toml"),
        toml::to_string(&std::collections::BTreeMap::from([("lsp", &machine.lsp)])).unwrap(),
    )
    .unwrap();
    env.write_config(&env.project_root, &project_toml("drifted"));

    // A query in the main checkout notices the drift and force-stops the sibling worktree's
    // project-overridden broker while leaving its stale machine-only broker running.
    env.rimz()
        .args(["lsp", "hover", "lib.rs:1:4"])
        .assert()
        .code(3);

    wait_broker_exit(&mut wt_rust_broker.broker, "sibling untrusted rust broker");
    drop(editor_in);
    let editor_output = editor.wait_with_output().unwrap();
    assert_eq!(editor_output.status.code(), Some(3), "{editor_output:?}");
    let editor_stderr = String::from_utf8_lossy(&editor_output.stderr);
    assert!(
        editor_stderr.contains("stopped: untrusted"),
        "sibling worktree editor must receive untrusted stop reason: {editor_stderr}"
    );
    let wt_rust_kept: Value =
        serde_json::from_slice(&std::fs::read(wt_rust_dir.join("entry.json")).unwrap()).unwrap();
    assert_eq!(
        wt_rust_kept["state"]["dormant"]["reason"], "untrusted",
        "{wt_rust_kept}"
    );
    assert!(
        wt_rust_kept["leases"]
            .as_array()
            .unwrap()
            .contains(&wt_rust_before["leases"][0]),
        "{wt_rust_kept}"
    );

    assert!(
        wt_mach_broker.broker.try_wait().unwrap().is_none(),
        "drift in main checkout must leave stale machine-only broker in sibling worktree running"
    );
    assert_eq!(
        editor_rpc(&wt_mach_dir, json!({"op": "status"}))["broker_pid"],
        wt_mach_before["broker_pid"]
    );
}

#[test]
fn lsp_per_server_trust_blames_requested_held_server_and_allows_granted_sibling() {
    use serde_json::json;

    let env = Env::new();
    std::fs::write(env.project_root.join("Cargo.toml"), "").unwrap();
    std::fs::create_dir_all(env.rimz_home()).unwrap();
    std::fs::write(
        env.rimz_home().join("config.toml"),
        concat!(
            "[lsp.servers.beta]\n",
            "command = ['/bin/true']\n",
            "extensions = ['py']\n",
            "root-markers = ['Cargo.toml']\n",
        ),
    )
    .unwrap();
    env.write_config(
        &env.project_root,
        concat!(
            "[lsp.servers.alpha]\n",
            "command = ['/bin/true']\n",
            "extensions = ['rs']\n",
            "root-markers = ['Cargo.toml']\n",
            "[lsp.servers.beta]\n",
            "command = ['/bin/true']\n",
            "extensions = ['py']\n",
            "root-markers = ['Cargo.toml']\n",
        ),
    );

    let attach_beta = || {
        let mut attach = env
            .rimz()
            .args(["lsp", "attach", "--server", "beta"])
            .stdin(std::process::Stdio::piped())
            .stdout(std::process::Stdio::piped())
            .stderr(std::process::Stdio::piped())
            .spawn()
            .unwrap();
        rimz::lsp::protocol::write_frame(
            attach.stdin.as_mut().unwrap(),
            &json!({"jsonrpc":"2.0","id":1,"method":"initialize","params":{}}),
        )
        .unwrap();
        attach.wait_with_output().unwrap()
    };

    let out = attach_beta();
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert_eq!(out.status.code(), Some(1), "{stderr}");
    assert!(
        stderr.contains("rimz trust grant lsp:beta") && !stderr.contains("alpha"),
        "attach --server beta must blame beta, not first held server alpha: {stderr}"
    );

    env.rimz()
        .args(["trust", "grant", "lsp:alpha"])
        .assert()
        .success();

    let config_path = env.rimz_home().join("config.toml");
    let machine = MachineConfig::parse_text(
        &config_path,
        &std::fs::read_to_string(&config_path).unwrap(),
        &env.rimz_home(),
    )
    .unwrap();
    let effective =
        effective::load_with_roots(&machine, &env.project_root, &env.rimz_home()).unwrap();
    assert!(effective.lsp_servers.contains_key("alpha"));
    assert_eq!(
        effective
            .held_lsp_servers
            .keys()
            .cloned()
            .collect::<Vec<_>>(),
        ["beta"]
    );

    let query_beta = env
        .rimz()
        .args(["lsp", "def", "--server", "beta", "work"])
        .output()
        .unwrap();
    let query_stderr = String::from_utf8_lossy(&query_beta.stderr);
    assert_eq!(query_beta.status.code(), Some(1), "{query_stderr}");
    assert!(
        query_stderr.contains("rimz trust grant lsp:beta"),
        "named --server beta must refuse even with machine namesake: {query_stderr}"
    );

    let out_after = attach_beta();
    let stderr_after = String::from_utf8_lossy(&out_after.stderr);
    assert_eq!(out_after.status.code(), Some(1), "{stderr_after}");
    assert!(
        stderr_after.contains("rimz trust grant lsp:beta"),
        "{stderr_after}"
    );
}

#[test]
fn lsp_attach_surfaces_held_refusal_only_when_no_server_matches_and_held_matches_root() {
    let env = Env::new();
    std::fs::write(
        env.rimz_home().join("config.toml"),
        "[lsp.servers.rust]\ncommand = ['/bin/true']\nextensions = ['rs']\nroot-markers = ['Cargo.toml']\n\
         [lsp.servers.ts]\ncommand = ['/bin/true']\nextensions = ['ts']\nroot-markers = ['package.json']\n",
    )
    .unwrap();
    env.write_config(
        &env.project_root,
        "[lsp.servers.pyright]\ncommand = ['/bin/true']\nextensions = ['py']\nroot-markers = ['pyproject.toml']\n",
    );

    let attach_without_server = || {
        let mut child = env
            .rimz()
            .args(["lsp", "attach"])
            .stdin(std::process::Stdio::piped())
            .stdout(std::process::Stdio::piped())
            .stderr(std::process::Stdio::piped())
            .spawn()
            .unwrap();
        rimz::lsp::protocol::write_frame(
            child.stdin.as_mut().unwrap(),
            &json!({"jsonrpc":"2.0","id":1,"method":"initialize","params":{}}),
        )
        .unwrap();
        child.wait_with_output().unwrap()
    };

    std::fs::write(env.project_root.join("Cargo.toml"), "").unwrap();
    std::fs::write(env.project_root.join("package.json"), "{}").unwrap();
    let ambiguous = attach_without_server();
    let ambiguous_stderr = String::from_utf8_lossy(&ambiguous.stderr);
    assert_eq!(ambiguous.status.code(), Some(1), "{ambiguous_stderr}");
    assert!(
        ambiguous_stderr.contains("--server") && !ambiguous_stderr.contains("lsp:pyright"),
        "ambiguity between admitted servers must not be replaced by unrelated held server: {ambiguous_stderr}"
    );

    std::fs::remove_file(env.project_root.join("Cargo.toml")).unwrap();
    std::fs::remove_file(env.project_root.join("package.json")).unwrap();
    let no_match = attach_without_server();
    let no_match_stderr = String::from_utf8_lossy(&no_match.stderr);
    assert_eq!(no_match.status.code(), Some(1), "{no_match_stderr}");
    assert!(
        no_match_stderr.contains("--server") && !no_match_stderr.contains("lsp:pyright"),
        "non-matching held server must not replace no-match selection error: {no_match_stderr}"
    );

    std::fs::write(env.project_root.join("pyproject.toml"), "").unwrap();
    let held_match = attach_without_server();
    let held_match_stderr = String::from_utf8_lossy(&held_match.stderr);
    assert_eq!(held_match.status.code(), Some(1), "{held_match_stderr}");
    assert!(
        held_match_stderr.contains("repository item lsp:pyright is held (new)")
            && held_match_stderr.contains("rimz trust grant lsp:pyright"),
        "matching held server must refuse when no admitted server matches: {held_match_stderr}"
    );
}

#[test]
fn lsp_malformed_granted_row_warns_on_admission_and_refuses_when_named() {
    use rimz::lsp::admission::{AdmissionRequest, WaitQueue, admit_launch};

    let env = Env::new();
    env.write_config(&env.project_root, "[lsp.servers.broken]\ncommand = 123\n");
    env.rimz()
        .args(["trust", "grant", "lsp:broken"])
        .assert()
        .success();

    let machine = MachineConfig::default();
    let effective =
        effective::load_with_roots(&machine, &env.project_root, &env.rimz_home()).unwrap();
    let runtime = env.runtime_paths();
    let admitted = admit_launch(
        &AdmissionRequest {
            root: &env.project_root,
            project: &env.project_root,
            servers: &effective.lsp_servers,
            held_servers: &effective.held_lsp_servers,
            policy: &machine.lsp,
            runtime: &runtime,
        },
        &mut WaitQueue::default(),
    )
    .unwrap();
    assert_eq!(admitted.ignored_untrusted.len(), 1);
    assert!(
        admitted.ignored_untrusted[0].contains("lsp:broken")
            && admitted.ignored_untrusted[0].contains("unreadable")
            && admitted.ignored_untrusted[0].contains("lsp.servers.broken")
            && admitted.ignored_untrusted[0]
                .contains("fix readability, then run `rimz trust grant lsp:broken`"),
        "unexpected warning: {}",
        admitted.ignored_untrusted[0]
    );

    let query = env
        .rimz()
        .args(["lsp", "def", "--server", "broken", "work"])
        .output()
        .unwrap();
    let query_stderr = String::from_utf8_lossy(&query.stderr);
    assert_eq!(query.status.code(), Some(1), "{query_stderr}");
    assert!(
        query_stderr.contains("repository item lsp:broken is unreadable")
            && query_stderr.contains("lsp.servers.broken")
            && query_stderr.contains("fix readability, then run `rimz trust grant lsp:broken`"),
        "named --server broken must refuse with unreadable reason: {query_stderr}"
    );

    let mut attach = env
        .rimz()
        .args(["lsp", "attach", "--server", "broken"])
        .stdin(std::process::Stdio::piped())
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::piped())
        .spawn()
        .unwrap();
    rimz::lsp::protocol::write_frame(
        attach.stdin.as_mut().unwrap(),
        &json!({"jsonrpc":"2.0","id":1,"method":"initialize","params":{}}),
    )
    .unwrap();
    let attach_out = attach.wait_with_output().unwrap();
    let attach_stderr = String::from_utf8_lossy(&attach_out.stderr);
    assert_eq!(attach_out.status.code(), Some(1), "{attach_stderr}");
    assert!(
        attach_stderr.contains("repository item lsp:broken is unreadable")
            && attach_stderr.contains("lsp.servers.broken"),
        "attach --server broken must refuse with unreadable reason: {attach_stderr}"
    );
}

#[derive(Default)]
struct RecordLspIgnored(Vec<String>);

impl rimz::launcher::Interaction for RecordLspIgnored {
    fn cross_repo(&mut self, _workspace: &rimz::ResolvedWorkspace) -> anyhow::Result<bool> {
        Ok(false)
    }

    fn unmanaged_checkout(&mut self, _name: &str, _cwd: &Path) -> anyhow::Result<bool> {
        Ok(false)
    }

    fn notice(&mut self, notice: rimz::launcher::Notice<'_>) -> anyhow::Result<()> {
        if let rimz::launcher::Notice::LspIgnored(message) = notice {
            self.0.push(message.to_owned());
        }
        Ok(())
    }
}

#[test]
fn lsp_admit_non_table_lsp_stops_sibling_broker_and_emits_ignored_notice() {
    let cases = [
        (
            "non-table lsp string",
            "lsp = \"bad\"\n",
            "invalid type for `lsp`: expected a table",
        ),
        (
            "non-table lsp array",
            "lsp = []\n",
            "invalid type for `lsp`: expected a table",
        ),
        (
            "non-table lsp.servers control",
            "[lsp]\nservers = \"bad\"\n",
            "invalid type for `lsp.servers`: expected a table",
        ),
    ];
    let stub = crate::common::cargo_bin("lsp-server-stub", env!("CARGO_BIN_EXE_lsp-server-stub"));

    let mut actual = Vec::new();
    let mut expected = Vec::new();

    for (label, malformed_toml, expected_reason) in cases {
        let env = Env::new();
        crate::common::git::init_repo(&env.project_root);
        std::fs::write(env.project_root.join("Cargo.toml"), "").unwrap();
        std::fs::write(env.project_root.join("lib.rs"), "fn work() {}\n").unwrap();
        crate::common::git::git(&env.project_root, &["add", "Cargo.toml", "lib.rs"]);
        crate::common::git::git(&env.project_root, &["commit", "-m", "fixture sources"]);

        let sibling_wt = env.home_root.join("sibling-wt");
        crate::common::git::git(
            &env.project_root,
            &[
                "worktree",
                "add",
                "-b",
                "sibling",
                sibling_wt.to_str().unwrap(),
            ],
        );
        let root = env.project_root.canonicalize().unwrap();
        let sibling_wt = sibling_wt.canonicalize().unwrap();

        let mut empty_machine = MachineConfig::default();
        empty_machine.lsp.reserve_percent = 0;
        empty_machine.lsp.reserve_min = "0".into();
        assert!(empty_machine.lsp.servers.is_empty());

        env.write_config(
            &env.project_root,
            &format!(
                "[lsp.servers.rust]\ncommand = [{stub:?}]\nextensions = ['rs']\nroot-markers = ['Cargo.toml']\nmemory-estimate = '1M'\n"
            ),
        );
        rimz::trust::grant(&env.project_root).unwrap();
        let granted_effective = effective::load(&empty_machine, &env.project_root).unwrap();
        let rust_cfg = granted_effective
            .lsp_servers
            .get("rust")
            .unwrap_or_else(|| {
                panic!(
                    "{label}: granted rust server missing from ambient effective::load: held={:?}",
                    granted_effective.held_lsp_servers
                )
            })
            .clone();

        let request = rimz::lsp::admission::ServeRequest {
            root: sibling_wt.clone(),
            project: root.clone(),
            server: "rust".into(),
            settings_hash: rimz::lsp::history::settings_hash(&rust_cfg),
            config: rust_cfg,
            policy: empty_machine.lsp.clone(),
            eager: false,
        };
        let in_proc_dir = rimz::lsp::registry::directory(&request.root, &request.server).unwrap();
        let in_proc_broker = std::process::Command::new(env.rimz_bin())
            .args([
                "lsp",
                "serve",
                "--request",
                &serde_json::to_string(&request).unwrap(),
            ])
            .stdin(std::process::Stdio::null())
            .stdout(std::process::Stdio::null())
            .stderr(std::process::Stdio::null())
            .spawn()
            .unwrap();
        let mut in_proc_broker = BrokerGuard {
            broker: in_proc_broker,
            directory: in_proc_dir.clone(),
        };
        let deadline = Instant::now() + Duration::from_secs(10);
        while !in_proc_dir.join("entry.json").exists() {
            assert!(
                in_proc_broker.broker.try_wait().unwrap().is_none(),
                "{label}: sibling broker exited before publishing entry.json"
            );
            assert!(
                Instant::now() < deadline,
                "{label}: timed out waiting for sibling broker entry.json"
            );
            std::thread::sleep(Duration::from_millis(20));
        }
        let holder = env.agent_owner_pid();
        assert_eq!(
            editor_rpc(
                &in_proc_dir,
                json!({"op": "lease", "pid": holder, "start_token": rimz::proc::process_start_token(holder).unwrap()})
            )["ok"],
            true,
            "{label}: sibling broker refused lease"
        );

        env.write_config(&env.project_root, malformed_toml);

        let mut recorder = RecordLspIgnored::default();
        rimz::launcher::lsp_admission::admit(&env.project_root, &empty_machine, &mut recorder)
            .unwrap();

        let exit_deadline = Instant::now() + Duration::from_secs(10);
        let broker_exited = loop {
            if in_proc_broker.broker.try_wait().unwrap().is_some() {
                break true;
            }
            if Instant::now() >= exit_deadline {
                break false;
            }
            std::thread::sleep(Duration::from_millis(20));
        };
        let sock_removed = !in_proc_dir.join("sock").exists();
        let entry: Value =
            serde_json::from_slice(&std::fs::read(in_proc_dir.join("entry.json")).unwrap())
                .unwrap();
        let dormant_reason = entry["state"]["dormant"]["reason"]
            .as_str()
            .map(str::to_owned);

        let after_effective = effective::load(&empty_machine, &env.project_root).unwrap();
        assert!(
            after_effective.held_lsp_servers.contains_key("rust"),
            "{label}: ambient effective::load must hold granted lsp:rust as unreadable; held={:?}",
            after_effective.held_lsp_servers
        );

        drop(in_proc_broker);
        let _ = std::fs::remove_dir_all(&in_proc_dir);

        let expected_notice = format!(
            "project config declares language server rust: project entry ignored (unreadable: {}: {expected_reason}); fix readability, then run `rimz trust grant lsp:rust`",
            root.join(".rimz/config.toml").display()
        );
        actual.push((
            label,
            broker_exited,
            sock_removed,
            dormant_reason,
            recorder.0,
        ));
        expected.push((
            label,
            true,
            true,
            Some("untrusted".to_owned()),
            vec![expected_notice],
        ));
    }

    assert_eq!(actual, expected);
}

#[test]
fn lsp_attach_without_server_force_retires_drifted_project_broker_before_attaching_machine_namesake()
 {
    let env = Env::new();
    let stub = crate::common::cargo_bin("lsp-server-stub", env!("CARGO_BIN_EXE_lsp-server-stub"));
    let stub_json = serde_json::to_string(&stub).unwrap();
    std::fs::write(env.project_root.join("Cargo.toml"), "").unwrap();
    let machine_toml = format!(
        "[lsp]\nreserve-percent = 0\nreserve-min = '0'\n\
         [lsp.servers.rust]\ncommand = [{stub_json}]\nextensions = ['rs']\n\
         root-markers = ['Cargo.toml']\nmemory-estimate = '1M'\n\
         init-options = {{ origin = 'machine' }}\n"
    );
    let machine_config_path = env.rimz_home().join("config.toml");
    std::fs::write(&machine_config_path, &machine_toml).unwrap();
    env.write_config(
        &env.project_root,
        &format!(
            "[lsp.servers.rust]\ncommand = [{stub_json}]\nextensions = ['rs']\n\
             root-markers = ['Cargo.toml']\nmemory-estimate = '1M'\n\
             init-options = {{ origin = 'project-v1' }}\n"
        ),
    );
    env.rimz()
        .args(["trust", "grant", "lsp:rust"])
        .assert()
        .success();

    let machine_cfg =
        MachineConfig::parse_text(&machine_config_path, &machine_toml, &env.rimz_home()).unwrap();
    let machine_hash = rimz::lsp::history::settings_hash(&machine_cfg.lsp.servers["rust"]);
    let first_frame = json!({
        "jsonrpc": "2.0",
        "id": 1,
        "method": "initialize",
        "params": {"rootUri": url::Url::from_directory_path(&env.project_root).unwrap().to_string()}
    });

    let mut first = env
        .rimz()
        .args(["lsp", "attach"])
        .stdin(std::process::Stdio::piped())
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::piped())
        .spawn()
        .unwrap();
    let mut first_in = first.stdin.take().unwrap();
    rimz::lsp::protocol::write_frame(&mut first_in, &first_frame).unwrap();
    let mut first_out = BufReader::new(first.stdout.take().unwrap());
    assert_eq!(
        rimz::lsp::protocol::read_frame(&mut first_out).unwrap()["id"],
        1
    );

    let before: Value = serde_json::from_slice(
        &env.rimz()
            .args(["lsp", "status", "--json"])
            .output()
            .unwrap()
            .stdout,
    )
    .unwrap();
    let project_broker_pid = before["broker_pid"].as_u64().unwrap();
    let project_hash = before["settings_hash"].as_str().unwrap().to_owned();
    assert_ne!(
        project_hash, machine_hash,
        "granted project override must start with project settings"
    );

    env.write_config(
        &env.project_root,
        &format!(
            "[lsp.servers.rust]\ncommand = [{stub_json}]\nextensions = ['rs']\n\
             root-markers = ['Cargo.toml']\nmemory-estimate = '1M'\n\
             init-options = {{ origin = 'project-v2' }}\n"
        ),
    );

    let mut second = env
        .rimz()
        .args(["lsp", "attach"])
        .stdin(std::process::Stdio::piped())
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::piped())
        .spawn()
        .unwrap();
    let mut second_in = second.stdin.take().unwrap();
    rimz::lsp::protocol::write_frame(&mut second_in, &first_frame).unwrap();
    let mut second_out = BufReader::new(second.stdout.take().unwrap());
    assert_eq!(
        rimz::lsp::protocol::read_frame(&mut second_out).unwrap()["id"],
        1
    );

    let list_output = env.rimz().args(["lsp", "list", "--json"]).output().unwrap();
    assert!(list_output.status.success(), "{list_output:?}");
    let rows: Vec<Value> = serde_json::from_slice(&list_output.stdout).unwrap();
    assert_eq!(rows.len(), 1, "{rows:?}");
    let after = &rows[0];
    assert_ne!(
        after["broker_pid"].as_u64().unwrap(),
        project_broker_pid,
        "attach must replace the drifted project broker instead of reusing it"
    );
    assert_eq!(
        after["settings_hash"].as_str().unwrap(),
        machine_hash,
        "attach must connect to the machine namesake broker after project drift"
    );
    assert_eq!(after["attached"].as_array().unwrap().len(), 1);
    assert_eq!(after["attached"][0]["pid"], second.id());

    drop(first_in);
    let first_exit = first.wait_with_output().unwrap();
    assert_eq!(
        first_exit.status.code(),
        Some(3),
        "drifted project editor must be evicted with untrusted stop: {}",
        String::from_utf8_lossy(&first_exit.stderr)
    );
    assert!(
        String::from_utf8_lossy(&first_exit.stderr).contains("untrusted"),
        "{}",
        String::from_utf8_lossy(&first_exit.stderr)
    );

    drop(second_in);
    let second_exit = second.wait_with_output().unwrap();
    assert!(second_exit.status.success(), "{second_exit:?}");
    let _ = env.rimz().args(["lsp", "stop", "--all"]).output();
}
