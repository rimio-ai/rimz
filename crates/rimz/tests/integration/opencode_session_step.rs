use super::*;
use base64::Engine as _;
use serde_json::{Value, json};
use std::io::BufRead;
use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::time::{Duration, Instant};

#[path = "opencode_session_wrapper.rs"]
mod wrapper;

const CATALOG: &str = r#"{"location":{},"data":[{"providerID":"opencode-go","id":"deepseek-v4.1-flash","variants":[{"id":"low"},{"id":"high"},{"id":"max"}]}]}"#;

fn fake_opencode(env: &Env) -> PathBuf {
    let dir = env.home_root.join("opencode-bin");
    crate::common::write_path_shim(
        &dir,
        "opencode",
        r#"
if [ "${1:-}" = --version ]; then echo 2.2.0; exit 0; fi
if [ "${1:-}" = serve ]; then
  printf '%s\n' "$$" >> "$CHECK_LOG/serve-pids"
  sleep 30 &
  printf '%s\n' "$!" >> "$CHECK_LOG/serve-workers"
  env > "$CHECK_LOG/helper-env"
  printf '{"url":"%s"}\n' "$CHECK_URL"
  while IFS= read -r line; do :; done
  printf 'closed\n' > "$CHECK_LOG/closed"
  exit 0
fi
printf '%s\n' "$$" > "$CHECK_LOG/final-pid"
printf '%s\000' "$@" > "$CHECK_LOG/final-argv"
env > "$CHECK_LOG/final-env"
if [ -e "$CHECK_LOG/serve-pids" ]; then
  while IFS= read -r pid; do
    if kill -0 "$pid" 2>/dev/null; then printf 'alive\n' > "$CHECK_LOG/helper-alive"; fi
  done < "$CHECK_LOG/serve-pids"
fi
"#,
    );
    dir
}

fn step_command(
    env: &Env,
    origin: &str,
    model: &str,
    session: Option<&str>,
    effort: Option<&str>,
    mini: bool,
) -> std::process::Command {
    let dir = fake_opencode(env);
    let mut command = env.rimz();
    command.args(["agents", "session-step", "opencode", "--model", model]);
    if let Some(effort) = effort {
        command.args(["--effort", effort]);
    }
    if let Some(session) = session {
        command.args(["--session", session]);
    }
    command.arg("--").arg(dir.join("opencode"));
    if mini {
        command.arg("mini");
    }
    if let Some(session) = session {
        command.args(["--session", session]);
    }
    command
        .args(["--standalone", "--prompt", "a task; $(not a command)"])
        .env("CHECK_URL", origin)
        .env("CHECK_LOG", &env.home_root)
        .env("PATH", path_with_front(&dir))
        .env("RIMZ_LAUNCH_REMINDERS", "keep for the TUI")
        .env("RIMZ_AGENT_MODEL", "not-the-requested-model")
        .env("OPENCODE_CONFIG_CONTENT", "{\"theme\":\"dark\"}");
    command
}

fn request_parts(request: &str) -> (&str, Value) {
    let (head, body) = request.split_once("\r\n\r\n").unwrap();
    let target = head
        .lines()
        .next()
        .unwrap()
        .split_whitespace()
        .nth(1)
        .unwrap();
    let body = if body.is_empty() {
        Value::Null
    } else {
        serde_json::from_str(body).unwrap()
    };
    (target, body)
}

fn final_args(root: &Path) -> Vec<String> {
    std::fs::read_to_string(root.join("final-argv"))
        .unwrap()
        .split_terminator('\0')
        .map(str::to_owned)
        .collect()
}

#[test]
fn hidden_step_creates_or_switches_then_execs_without_changing_environment() {
    let mut actual = Vec::new();
    let mut expected = Vec::new();
    for (mini, session) in [
        (false, None),
        (false, Some("ses_existing")),
        (true, None),
        (true, Some("ses_existing")),
    ] {
        let env = Env::new();
        let route = if session.is_some() {
            "POST /api/session/ses_existing/model"
        } else {
            "POST /api/session "
        };
        let (origin, server) = crate::oauth_usage::serve_http_routes(
            vec![
                ("GET /api/model?", 200, CATALOG.into()),
                (route, 204, String::new()),
            ],
            2,
        );
        let mut command = step_command(&env, &origin, "deepseek-v4.1-flash", session, None, mini);
        let child = command
            .stdout(Stdio::null())
            .stderr(Stdio::piped())
            .spawn()
            .unwrap();
        let pid = child.id();
        let output = child.wait_with_output().unwrap();
        assert!(
            output.status.success(),
            "{}",
            String::from_utf8_lossy(&output.stderr)
        );
        assert_eq!(
            std::fs::read_to_string(env.home_root.join("final-pid"))
                .unwrap()
                .trim(),
            pid.to_string()
        );
        let requests = server.join().unwrap();
        assert_eq!(requests.len(), 2, "{requests:?}");
        let (target, _) = request_parts(&requests[0]);
        let url = url::Url::parse(&format!("{origin}{target}")).unwrap();
        assert_eq!(
            url.query_pairs().collect::<Vec<_>>(),
            [(
                "location[directory]".into(),
                env.project_root.to_str().unwrap().into()
            )]
        );
        let (_, body) = request_parts(&requests[1]);
        assert_eq!(
            body["model"],
            json!({"providerID":"opencode-go", "id":"deepseek-v4.1-flash"})
        );
        let id = session.unwrap_or_else(|| body["id"].as_str().unwrap());
        assert!(id.starts_with("ses_"));
        if session.is_none() {
            assert_eq!(id.len(), 30);
            assert_eq!(
                body["location"]["directory"],
                env.project_root.to_str().unwrap()
            );
        }
        actual.push(final_args(&env.home_root));
        let mut args = vec![
            "--session",
            id,
            "--standalone",
            "--prompt",
            "a task; $(not a command)",
        ];
        if mini {
            args.insert(0, "mini");
        }
        expected.push(args.into_iter().map(str::to_owned).collect::<Vec<_>>());
        assert!(!env.home_root.join("helper-alive").exists());
        assert_eq!(
            std::fs::read_to_string(env.home_root.join("closed")).unwrap(),
            "closed\n"
        );
        // A worker in the helper's group dies with it, though the helper exited cleanly.
        let worker: u32 = std::fs::read_to_string(env.home_root.join("serve-workers"))
            .unwrap()
            .trim()
            .parse()
            .unwrap();
        let deadline = Instant::now() + Duration::from_secs(15);
        while rimz::proc::process_liveness(worker, None) == rimz::proc::ProcessLiveness::Live
            && Instant::now() < deadline
        {
            std::thread::sleep(Duration::from_millis(10));
        }
        assert_eq!(
            rimz::proc::process_liveness(worker, None),
            rimz::proc::ProcessLiveness::Dead
        );
        let helper_env = std::fs::read_to_string(env.home_root.join("helper-env")).unwrap();
        assert!(
            !helper_env
                .lines()
                .any(|line| line.starts_with("RIMZ_") || line.starts_with("RIMZ="))
        );
        let password = helper_env
            .lines()
            .find_map(|line| line.strip_prefix("OPENCODE_PASSWORD="))
            .unwrap();
        let auth = format!(
            "authorization: Basic {}",
            base64::engine::general_purpose::STANDARD.encode(format!("opencode:{password}"))
        );
        for request in &requests {
            assert!(request.lines().any(|line| line.eq_ignore_ascii_case(&auth)));
        }
        let final_env = std::fs::read_to_string(env.home_root.join("final-env")).unwrap();
        for expected in [
            "RIMZ_LAUNCH_REMINDERS=keep for the TUI",
            "RIMZ_AGENT_MODEL=not-the-requested-model",
            "OPENCODE_CONFIG_CONTENT={\"theme\":\"dark\"}",
        ] {
            assert!(
                final_env.lines().any(|line| line == expected),
                "missing {expected}"
            );
        }
        assert!(
            !final_env
                .lines()
                .any(|line| line.starts_with("OPENCODE_PASSWORD="))
        );
    }
    assert_eq!(actual, expected);
}

#[test]
fn hidden_step_refuses_unknown_models_and_http_errors_without_exec() {
    let gone = r#"{"_tag":"SessionNotFoundError","message":"Session not found: ses_gone"}"#;
    for (model, session, routes, reason) in [
        (
            "unrelated",
            None,
            vec![("GET /api/model?", 200, CATALOG.into())],
            "unknown model; run `opencode models` to list configured models",
        ),
        (
            "deepseek-4-1-flash",
            None,
            vec![("GET /api/model?", 404, r#"{"message":"Not Found"}"#.into())],
            "model list returned HTTP 404 Not Found: Not Found; model selection is verified on OpenCode 2.2.0; ",
        ),
        (
            "deepseek-v4.1-flash",
            Some("ses_gone"),
            vec![
                ("GET /api/model?", 200, CATALOG.into()),
                ("POST /api/session/ses_gone/model", 404, gone.into()),
            ],
            "session model returned HTTP 404 Not Found: Session not found: ses_gone",
        ),
    ] {
        let env = Env::new();
        let requests = routes.len();
        let (origin, server) = crate::oauth_usage::serve_http_routes(routes, requests);
        let output = step_command(&env, &origin, model, session, None, false)
            .bounded_output()
            .unwrap();
        assert_eq!(output.status.code(), Some(78));
        let stderr = String::from_utf8(output.stderr).unwrap();
        let line = format!("rimz: OpenCode model check refused {model:?}: {reason}");
        if reason.ends_with("; ") {
            assert!(stderr.starts_with(&line), "{stderr}");
            assert!(stderr.contains("opencode upgrade --major"), "{stderr}");
        } else {
            // A name refusal or a vanished session names the cause, not the version.
            assert_eq!(stderr.trim(), line);
        }
        assert_eq!(stderr.lines().count(), 1, "{stderr}");
        assert_eq!(server.join().unwrap().len(), requests);
        assert!(!env.home_root.join("final-argv").exists());
        assert_eq!(
            std::fs::read_to_string(env.home_root.join("serve-pids"))
                .unwrap()
                .lines()
                .count(),
            1
        );
    }
}

#[test]
fn hidden_step_applies_offered_effort_to_created_and_resumed_sessions() {
    for session in [None, Some("ses_existing")] {
        let env = Env::new();
        let route = if session.is_some() {
            "POST /api/session/ses_existing/model"
        } else {
            "POST /api/session "
        };
        let (origin, server) = crate::oauth_usage::serve_http_routes(
            vec![
                ("GET /api/model?", 200, CATALOG.into()),
                (route, 204, String::new()),
            ],
            2,
        );
        let output = step_command(
            &env,
            &origin,
            "deepseek-v4.1-flash",
            session,
            Some("high"),
            false,
        )
        .bounded_output()
        .unwrap();
        assert!(
            output.status.success(),
            "{}",
            String::from_utf8_lossy(&output.stderr)
        );
        let requests = server.join().unwrap();
        let (_, body) = request_parts(&requests[1]);
        assert_eq!(
            body["model"],
            json!({
                "providerID":"opencode-go", "id":"deepseek-v4.1-flash", "variant":"high"
            })
        );
        assert!(env.home_root.join("final-argv").exists());
    }
}

#[test]
fn hidden_step_refuses_unoffered_effort_without_posting_or_execing() {
    for (effort, variants, reason) in [
        (
            "xhigh",
            json!([{"id":"low"},{"id":"high"},{"id":"max"}]),
            "opencode-go/deepseek-v4.1-flash offers no effort xhigh; set effort to one of: low, high, max",
        ),
        (
            "High",
            json!([{"id":"high"}]),
            "opencode-go/deepseek-v4.1-flash offers no effort High; set effort to one of: high",
        ),
        (
            "default",
            json!([{"id":"high"}]),
            "opencode-go/deepseek-v4.1-flash offers no effort default; set effort to one of: high",
        ),
        (
            "high",
            json!([]),
            "opencode-go/deepseek-v4.1-flash offers no effort levels; remove effort",
        ),
    ] {
        let env = Env::new();
        let mut catalog: Value = serde_json::from_str(CATALOG).unwrap();
        catalog["data"][0]["variants"] = variants;
        let (origin, server) = crate::oauth_usage::serve_http_routes(
            vec![("GET /api/model?", 200, catalog.to_string())],
            1,
        );
        let output = step_command(
            &env,
            &origin,
            "deepseek-v4.1-flash",
            None,
            Some(effort),
            false,
        )
        .bounded_output()
        .unwrap();
        assert_eq!(
            output.status.code(),
            Some(78),
            "{}",
            String::from_utf8_lossy(&output.stderr)
        );
        assert_eq!(
            String::from_utf8(output.stderr).unwrap().trim(),
            format!("rimz: OpenCode model check refused \"deepseek-v4.1-flash\": {reason}")
        );
        assert_eq!(server.join().unwrap().len(), 1);
        assert!(!env.home_root.join("final-argv").exists());
    }
}

#[test]
fn killing_the_step_closes_the_helpers_stdin_lease() {
    let env = Env::new();
    let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let origin = format!("http://{}", listener.local_addr().unwrap());
    let (requested, request_seen) = std::sync::mpsc::channel();
    let (release, released) = std::sync::mpsc::channel();
    let server = std::thread::spawn(move || {
        let (stream, _) = listener.accept().unwrap();
        stream
            .set_read_timeout(Some(Duration::from_secs(15)))
            .unwrap();
        let mut line = String::new();
        std::io::BufReader::new(&stream)
            .read_line(&mut line)
            .unwrap();
        requested.send(line).unwrap();
        let _ = released.recv_timeout(Duration::from_secs(15));
    });
    let mut command = step_command(&env, &origin, "deepseek-v4.1-flash", None, None, false);
    let mut child = command
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
        .unwrap();
    let request = request_seen.recv_timeout(Duration::from_secs(15));
    assert!(
        request
            .as_ref()
            .is_ok_and(|line| line.starts_with("GET /api/model?")),
        "the step must issue its model GET: {request:?}"
    );
    let pid: u32 = std::fs::read_to_string(env.home_root.join("serve-pids"))
        .unwrap()
        .trim()
        .parse()
        .unwrap();
    assert_eq!(
        rimz::proc::process_liveness(pid, None),
        rimz::proc::ProcessLiveness::Live,
        "the helper must hold its stdin lease during the request"
    );
    child.kill().unwrap();
    child.wait().unwrap();
    release.send(()).unwrap();
    server.join().unwrap();
    let deadline = Instant::now() + Duration::from_secs(15);
    while rimz::proc::process_liveness(pid, None) == rimz::proc::ProcessLiveness::Live
        && Instant::now() < deadline
    {
        std::thread::sleep(Duration::from_millis(10));
    }
    assert_eq!(
        rimz::proc::process_liveness(pid, None),
        rimz::proc::ProcessLiveness::Dead
    );
    assert_eq!(
        std::fs::read_to_string(env.home_root.join("closed")).unwrap(),
        "closed\n"
    );
    assert!(!env.home_root.join("final-argv").exists());
}

fn provider_shim(dir: &Path, program: &str, version: &str) -> PathBuf {
    crate::common::write_path_shim(
        dir,
        program,
        &format!(
            "if [ \"${{1:-}}\" = --version ]; then {version}; fi\nprintf '%s\\000' \"$@\" > \"$CHECK_LOG/final-argv\"\n"
        ),
    )
}

#[test]
fn hidden_step_execs_the_program_it_resolves_on_its_own_path_or_refuses() {
    let missing = "rimz-test-no-such-provider";
    for (label, version, refuses) in [
        ("missing", "echo 2.2.0; exit 0", true),
        ("old", "echo 1.9.0; exit 0", true),
        ("unreadable", "exit 1", false),
        ("path", "echo 2.2.0; exit 0", false),
    ] {
        let env = Env::new();
        let dir = env.home_root.join("provider-bin");
        let shim = provider_shim(&dir, "opencode", version);
        let (program, path) = match label {
            "missing" => (missing.to_owned(), path_with_front(&dir)),
            "path" => (
                shim.display().to_string(),
                std::env::var_os("PATH").unwrap(),
            ),
            _ => ("opencode".to_owned(), path_with_front(&dir)),
        };
        let output = env
            .rimz()
            .args(["agents", "session-step", "opencode", "--"])
            .args([program.as_str(), "--standalone"])
            .env("CHECK_LOG", &env.home_root)
            .env("PATH", path)
            .bounded_output()
            .unwrap();
        let stderr = String::from_utf8_lossy(&output.stderr);
        if !refuses {
            assert!(output.status.success(), "{label}: {stderr}");
            assert_eq!(final_args(&env.home_root), ["--standalone"], "{label}");
            continue;
        }
        let reason = if label == "missing" {
            format!("cannot find `{missing}` on PATH")
        } else {
            format!(
                "opencode 1.9.0 at {} is older than 2.0.0, the oldest release RimZ supports; run `opencode upgrade --major`",
                shim.display()
            )
        };
        assert_eq!(output.status.code(), Some(78), "{label}: {stderr}");
        assert_eq!(stderr.trim_end(), format!("rimz: {reason}"), "{label}");
        assert!(!env.home_root.join("final-argv").exists(), "{label}");
    }
}

#[test]
fn hidden_step_adds_the_changed_prompt_switch_by_the_resolved_claude_version() {
    for (version, changed, expected) in [
        ("2.1.257", true, true),
        ("2.1.256", true, false),
        ("unknown", true, false),
        ("2.1.296", false, false),
    ] {
        let env = Env::new();
        let dir = env.home_root.join("provider-bin");
        provider_shim(
            &dir,
            "claude",
            &format!("echo '{version} (Claude Code)'; exit 0"),
        );
        let mut command = env.rimz();
        command.args(["agents", "session-step", "claude"]);
        if changed {
            command.arg("--changed-system-prompt");
        }
        let output = command
            .args(["--", "claude", "--resume", "ses"])
            .env("CHECK_LOG", &env.home_root)
            .env("PATH", path_with_front(&dir))
            .bounded_output()
            .unwrap();
        assert!(
            output.status.success(),
            "{version}: {}",
            String::from_utf8_lossy(&output.stderr)
        );
        let mut args = vec!["--resume", "ses"];
        if expected {
            args.extend(["--system-prompt-snapshot", "off"]);
        }
        assert_eq!(
            final_args(&env.home_root),
            args,
            "{version} changed={changed}"
        );
    }
}

#[test]
fn hidden_step_records_refusal_only_for_its_explicit_owned_run() {
    use rimz::store::run::{RunRecord, RunStatus};

    let missing = "rimz-test-no-such-provider";

    // 1. No --run-id argument: even with RIMZ_RUN_ID set to a live run, the step writes nothing.
    let env = Env::new();
    env.record(&env.project_root);
    let workspace = env.resolve_workspace(&env.project_root);
    let live_run = RunRecord::new(
        workspace.workspace_id.clone(),
        AgentKind::new_unchecked("opencode"),
        rimz::agents::PermissionMode::Auto,
        "task".into(),
        env.project_root.clone(),
    );
    rimz::harness::run::create(&env.state_path_for(&env.project_root), &live_run).unwrap();
    let output = env
        .rimz()
        .args(["agents", "session-step", "opencode", "--", missing])
        .env("RIMZ_RUN_ID", live_run.run_id.as_str())
        .bounded_output()
        .unwrap();
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert_eq!(output.status.code(), Some(78), "{stderr}");
    assert_eq!(
        stderr.trim_end(),
        format!("rimz: cannot find `{missing}` on PATH"),
        "{stderr}"
    );
    let untouched =
        rimz::harness::run::load(&env.state_path_for(&env.project_root), &live_run.run_id).unwrap();
    assert_eq!(
        (untouched.status, untouched.failure_tail),
        (RunStatus::Pending, None),
        "no --run-id must never touch RIMZ_RUN_ID"
    );

    // 2. Explicit --run-id for a run handed over from this pane: left alone, still exits 78.
    let mut handed_over = RunRecord::new(
        workspace.workspace_id.clone(),
        AgentKind::new_unchecked("opencode"),
        rimz::agents::PermissionMode::Auto,
        "task".into(),
        env.project_root.clone(),
    );
    handed_over.handed_over_from = Some(rimz::ids::PaneId::parse("tmux:%7").unwrap());
    rimz::harness::run::create(&env.state_path_for(&env.project_root), &handed_over).unwrap();
    let output = env
        .rimz()
        .args([
            "agents",
            "session-step",
            "opencode",
            "--run-id",
            handed_over.run_id.as_str(),
            "--",
            missing,
        ])
        .env("TMUX_PANE", "%7")
        .bounded_output()
        .unwrap();
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert_eq!(output.status.code(), Some(78), "{stderr}");
    let kept =
        rimz::harness::run::load(&env.state_path_for(&env.project_root), &handed_over.run_id)
            .unwrap();
    assert_eq!(
        (kept.status, kept.failure_tail),
        (RunStatus::Pending, None),
        "superseded pane must leave handed-over run alone"
    );

    // 3. Exec failure with --run-id fails the run through the same refuse path.
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;

        let exec_run = RunRecord::new(
            workspace.workspace_id.clone(),
            AgentKind::new_unchecked("opencode"),
            rimz::agents::PermissionMode::Auto,
            "task".into(),
            env.project_root.clone(),
        );
        rimz::harness::run::create(&env.state_path_for(&env.project_root), &exec_run).unwrap();
        let bad_dir = env.home_root.join("bad-exec");
        std::fs::create_dir_all(&bad_dir).unwrap();
        let bad_bin = bad_dir.join("opencode");
        std::fs::write(&bad_bin, "#!/no/such/rimz-test-interpreter\n").unwrap();
        std::fs::set_permissions(&bad_bin, std::fs::Permissions::from_mode(0o755)).unwrap();
        let output = env
            .rimz()
            .args([
                "agents",
                "session-step",
                "opencode",
                "--run-id",
                exec_run.run_id.as_str(),
                "--",
                "opencode",
            ])
            .env("PATH", path_with_front(&bad_dir))
            .bounded_output()
            .unwrap();
        let stderr = String::from_utf8_lossy(&output.stderr);
        assert_eq!(output.status.code(), Some(78), "{stderr}");
        assert!(
            stderr
                .trim_end()
                .starts_with("rimz: could not exec provider `opencode`: "),
            "{stderr}"
        );
        let failed =
            rimz::harness::run::load(&env.state_path_for(&env.project_root), &exec_run.run_id)
                .unwrap();
        assert_eq!(failed.status, RunStatus::Failed, "{stderr}");
        assert_eq!(
            failed.failure_tail.as_deref(),
            stderr.trim_end().strip_prefix("rimz: "),
            "{stderr}"
        );
    }

    // 4. Unopenable store with --run-id: still prints only the refusal last and exits 78.
    let no_room = Env::new();
    let orphan_id = rimz::ids::RunId::new();
    let output = no_room
        .rimz()
        .args([
            "agents",
            "session-step",
            "opencode",
            "--run-id",
            orphan_id.as_str(),
            "--",
            missing,
        ])
        .bounded_output()
        .unwrap();
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert_eq!(output.status.code(), Some(78), "{stderr}");
    assert_eq!(
        stderr,
        format!("rimz: cannot find `{missing}` on PATH\n"),
        "store write error must not print to stderr"
    );
}
