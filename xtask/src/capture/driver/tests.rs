use std::os::unix::fs::PermissionsExt;

use super::*;

#[test]
fn signal_process_tree_kills_setsid_descendants() {
    let dir = tempfile::tempdir().expect("tempdir");
    let pid_file = dir.path().join("child.pid");
    let mut shell = Command::new("/bin/sh")
        .args([
            "-c",
            "setsid /bin/sh -c 'sleep 61 & echo $! > \"$1\"; wait' _ \"$1\" & wait",
            "_",
        ])
        .arg(&pid_file)
        .process_group(0)
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
        .expect("spawn shell group");
    let shell_pid = shell.id();

    let deadline = Instant::now() + Duration::from_secs(3);
    let child_pid = loop {
        if let Ok(raw) = fs::read_to_string(&pid_file)
            && let Ok(pid) = raw.trim().parse::<u32>()
        {
            break pid;
        }
        assert!(Instant::now() < deadline, "timed out waiting for child pid");
        std::thread::sleep(Duration::from_millis(20));
    };
    assert!(pid_alive(child_pid), "child should be running before kill");

    signal_process_tree(shell_pid, "SIGKILL");
    let _ = shell.wait();

    let kill_deadline = Instant::now() + Duration::from_secs(1);
    while pid_alive(child_pid) && Instant::now() < kill_deadline {
        std::thread::sleep(Duration::from_millis(25));
    }
    let still_alive = pid_alive(child_pid);
    if still_alive {
        let _ = Command::new("kill")
            .args(["-KILL", "--", &format!("-{child_pid}")])
            .status();
        let _ = Command::new("kill")
            .args(["-KILL", &child_pid.to_string()])
            .status();
    }
    assert!(
        !still_alive,
        "SIGKILL to process tree must kill setsid descendant {child_pid}"
    );
}

#[test]
fn stop_process_tree_kills_sigterm_ignoring_setsid_descendants() {
    let dir = tempfile::tempdir().expect("tempdir");
    let pid_file = dir.path().join("daemon.pid");
    let mut shell = Command::new("/bin/sh")
        .args([
            "-c",
            "setsid /bin/sh -c 'trap \"\" TERM HUP INT; echo $$ > \"$1\"; sleep 61' _ \"$1\" & wait",
            "_",
        ])
        .arg(&pid_file)
        .process_group(0)
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
        .expect("spawn shell group");
    let shell_pid = shell.id();

    let deadline = Instant::now() + Duration::from_secs(3);
    let daemon_pid = loop {
        if let Ok(raw) = fs::read_to_string(&pid_file)
            && let Ok(pid) = raw.trim().parse::<u32>()
        {
            break pid;
        }
        assert!(
            Instant::now() < deadline,
            "timed out waiting for daemon pid"
        );
        std::thread::sleep(Duration::from_millis(20));
    };
    assert!(
        pid_alive(daemon_pid),
        "daemon should be running before stop"
    );

    stop_process_tree(shell_pid, Duration::from_millis(300));
    let _ = shell.wait();

    let still_alive = pid_alive(daemon_pid);
    if still_alive {
        let _ = Command::new("kill")
            .args(["-KILL", "--", &format!("-{daemon_pid}")])
            .status();
        let _ = Command::new("kill")
            .args(["-KILL", &daemon_pid.to_string()])
            .status();
    }
    assert!(
        !still_alive,
        "stop_process_tree must SIGKILL TERM-ignoring setsid descendant {daemon_pid}"
    );
}

fn write_exec(path: &Path, body: &str) {
    fs::write(path, body).unwrap();
    fs::set_permissions(path, fs::Permissions::from_mode(0o755)).unwrap();
}

#[test]
fn run_command_with_timeout_drains_large_stdout_and_stderr_without_deadlock() {
    let dir = tempfile::tempdir().unwrap();
    let script = dir.path().join("chatty.sh");
    write_exec(
        &script,
        "#!/bin/sh\nawk 'BEGIN{for(i=0;i<3000;i++) printf \"0123456789abcdef0123456789abcdef0123456789abcdef0123456789abcdef\\n\"}' &\nawk 'BEGIN{for(i=0;i<3000;i++) printf \"fedcba9876543210fedcba9876543210fedcba9876543210fedcba9876543210\\n\"}' >&2 &\nwait\n",
    );
    let env = BTreeMap::from([("PATH".to_owned(), "/usr/local/bin:/usr/bin:/bin".to_owned())]);
    let out = run_command_with_timeout(&script, &[], dir.path(), &env, Duration::from_secs(5))
        .expect("chatty stdout+stderr child must not deadlock on pipe buffer");
    assert!(out.status.success());
    assert!(out.stdout.len() >= 190_000);
    assert!(out.stderr.len() >= 190_000);
}

#[test]
fn run_command_with_timeout_kills_grandchild_process_group_on_timeout() {
    let dir = tempfile::tempdir().unwrap();
    let pid_file = dir.path().join("grandchild.pid");
    let script = dir.path().join("hang.sh");
    write_exec(
        &script,
        &format!(
            "#!/bin/sh\nsleep 61 &\necho $! > \"{}\"\nwait\n",
            pid_file.display()
        ),
    );
    let env = BTreeMap::from([("PATH".to_owned(), "/usr/local/bin:/usr/bin:/bin".to_owned())]);
    let err = run_command_with_timeout(&script, &[], dir.path(), &env, Duration::from_millis(600))
        .unwrap_err();
    assert!(err.to_string().contains("timed out"), "got: {err:#}");

    let child_pid: u32 = fs::read_to_string(&pid_file)
        .expect("grandchild pid file written")
        .trim()
        .parse()
        .unwrap();
    let kill_deadline = Instant::now() + Duration::from_secs(1);
    while pid_alive(child_pid) && Instant::now() < kill_deadline {
        std::thread::sleep(Duration::from_millis(25));
    }
    let still_alive = pid_alive(child_pid);
    if still_alive {
        let _ = Command::new("kill")
            .args(["-KILL", &child_pid.to_string()])
            .status();
    }
    assert!(
        !still_alive,
        "timeout must kill grandchild pid {child_pid} in child process group"
    );
}

#[test]
fn run_headless_fails_on_nonzero_exit_status() {
    let dir = tempfile::tempdir().unwrap();
    let fake_home = dir.path().join("real-home");
    fs::create_dir_all(&fake_home).unwrap();
    let raw_dir = dir.path().join("raw");
    let fail_bin = dir.path().join("fail-provider");
    write_exec(
        &fail_bin,
        "#!/bin/sh\necho 'provider exploded' >&2\nexit 7\n",
    );

    let recipe = Recipe::parse(
        r#"
adapter = "demo"
display_name = "Demo"
citation_doc = "docs/externals/agent-adapter/demo-reference.md"

[binary]
program = "demo"

[isolation]
provider_home_rel = ".demo"
init_git = false

[credentials]
mode = "none"

[hooks]
route = "none"

[drive]

[builder]

[[scenarios]]
slug = "outside_rimz_spend"
requires_credentials = false
mode = "headless"
install_hooks = false
steps = [{ action = "run_headless", args = ["-p", "hi"], timeout_secs = 10 }]
"#,
    )
    .unwrap();

    let err = run_scenario(
        &recipe,
        &recipe.scenarios[0],
        &fail_bin,
        Path::new("/bin/true"),
        &fake_home,
        None,
        "1.0.0",
        "2026-12-14",
        &raw_dir,
    )
    .unwrap_err();
    assert!(
        err.to_string().contains("provider exploded") || err.to_string().contains('7'),
        "expected non-zero headless failure, got: {err:#}"
    );
}

#[test]
fn dry_run_probe_rejects_early_exit_after_output_and_silent_hung_process() {
    let dir = tempfile::tempdir().unwrap();
    let fake_home = dir.path().join("real-home");
    fs::create_dir_all(&fake_home).unwrap();

    let recipe = Recipe::parse(
        r#"
adapter = "demo"
display_name = "Demo"
citation_doc = "docs/externals/agent-adapter/demo-reference.md"

[binary]
program = "demo"

[isolation]
provider_home_rel = ".demo"
init_git = false

[credentials]
mode = "none"

[hooks]
route = "none"

[drive]
exit_hold_ms = 0
ready_pane = "READY_PROMPT"
dry_run_timeout_secs = 5

[builder]

[[scenarios]]
slug = "turn_ends"
"#,
    )
    .unwrap();

    let early_exit = dir.path().join("early-exit");
    write_exec(
        &early_exit,
        "#!/bin/sh\necho 'error: bad flag'\necho 'usage: demo'\nexit 2\n",
    );
    let err = dry_run_probe(&recipe, &early_exit, Path::new("/bin/true"), &fake_home).unwrap_err();
    assert!(
        err.to_string().contains("exited"),
        "early exit after output must fail dry_run_probe, got: {err:#}"
    );

    let silent_hang = dir.path().join("silent-hang");
    write_exec(&silent_hang, "#!/bin/sh\nsleep 30\n");
    let err = dry_run_probe(&recipe, &silent_hang, Path::new("/bin/true"), &fake_home).unwrap_err();
    assert!(
        err.to_string().contains("no pane output") || err.to_string().contains("ready"),
        "silent hung process must fail dry_run_probe, got: {err:#}"
    );
}

#[test]
fn start_tmux_renders_launch_arg_templates_and_skips_ready_hook_when_hooks_disabled() {
    let dir = tempfile::tempdir().unwrap();
    let fake_home = dir.path().join("real-home");
    fs::create_dir_all(&fake_home).unwrap();
    let raw_dir = dir.path().join("raw");
    let argv_dump = dir.path().join("argv.txt");
    let fake_provider = dir.path().join("fake-provider");
    write_exec(
        &fake_provider,
        &format!(
            "#!/bin/sh\nprintf '%s\\n' \"$@\" > \"{}\"\necho READY_NOW\nsleep 10\n",
            argv_dump.display()
        ),
    );

    let recipe = Recipe::parse(
        r#"
adapter = "demo"
display_name = "Demo"
citation_doc = "docs/externals/agent-adapter/demo-reference.md"

[binary]
program = "demo"

[isolation]
provider_home_rel = ".demo"
init_git = false

[credentials]
mode = "none"

[hooks]
route = "none"

[drive]
exit_hold_ms = 0
default_args = ["--home", "{{provider_home}}"]
ready_hook = "SessionStart"
ready_pane = "READY_NOW"
ready_timeout_secs = 4
ready_settle_ms = 50

[builder]

[[scenarios]]
slug = "turn_ends"
requires_credentials = false
install_hooks = false
extra_args = ["--patch", "{{workspace}}/patch.yml"]
steps = [{ action = "snapshot", label = "done" }]
"#,
    )
    .unwrap();

    run_scenario(
        &recipe,
        &recipe.scenarios[0],
        &fake_provider,
        Path::new("/bin/true"),
        &fake_home,
        None,
        "1.0.0",
        "2026-12-14",
        &raw_dir,
    )
    .expect("install_hooks=false should fall back to ready_pane and render launch args");

    let dumped = fs::read_to_string(&argv_dump).unwrap();
    assert!(
        !dumped.contains("{{"),
        "unrendered template left in launch args:\n{dumped}"
    );
    assert!(
        dumped.contains("/ws/patch.yml"),
        "expected rendered workspace path in launch args:\n{dumped}"
    );
}

#[test]
fn run_scenario_keeps_secrets_out_of_meta_json_and_launch_script_while_delivering_env() {
    let dir = tempfile::tempdir().unwrap();
    let fake_home = dir.path().join("real-home");
    fs::create_dir_all(&fake_home).unwrap();
    let raw_dir = dir.path().join("raw");
    let cred_file = dir.path().join("token.txt");
    let secret = "sk-capture-test-secret-99887766";
    fs::write(&cred_file, format!("{secret}\n")).unwrap();

    let env_dump = dir.path().join("child-secret.txt");
    let script_copy = dir.path().join("observed-launch.sh");
    let fake_provider = dir.path().join("fake-provider");
    write_exec(
        &fake_provider,
        &format!(
            "#!/bin/sh\nprintf '%s' \"$DEMO_OAUTH_TOKEN\" > \"{}\"\ncp \"$(dirname \"$HOME\")/launch.sh\" \"{}\"\necho READY_SECRET\nsleep 10\n",
            env_dump.display(),
            script_copy.display()
        ),
    );

    let recipe = Recipe::parse(
        r#"
adapter = "demo"
display_name = "Demo"
citation_doc = "docs/externals/agent-adapter/demo-reference.md"

[binary]
program = "demo"

[isolation]
provider_home_rel = ".demo"
init_git = false

[credentials]
env_var = "RIMZ_CAPTURE_DEMO_AUTH"
mode = "env_file_value"
target_env = "DEMO_OAUTH_TOKEN"
forbid_logout = true

[hooks]
route = "none"

[drive]
exit_hold_ms = 0
ready_pane = "READY_SECRET"
ready_timeout_secs = 5
ready_settle_ms = 50

[builder]

[[scenarios]]
slug = "turn_ends"
requires_credentials = true
install_hooks = false
steps = [{ action = "snapshot", label = "done" }]
"#,
    )
    .unwrap();

    let _ = run_scenario(
        &recipe,
        &recipe.scenarios[0],
        &fake_provider,
        Path::new("/bin/true"),
        &fake_home,
        Some(&cred_file),
        "1.0.0",
        "2026-12-14",
        &raw_dir,
    )
    .unwrap();

    assert_eq!(fs::read_to_string(&env_dump).unwrap(), secret);
    let launch_text = fs::read_to_string(&script_copy).unwrap();
    assert!(
        !launch_text.contains(secret),
        "secret must not appear in launch.sh:\n{launch_text}"
    );
    assert!(
        !launch_text.contains("env -i")
            && !launch_text.contains("DEMO_OAUTH_TOKEN=\"$DEMO_OAUTH_TOKEN\""),
        "secret must not be passed in env argv:\n{launch_text}"
    );
    let meta_text = fs::read_to_string(raw_dir.join("meta.json")).unwrap();
    assert!(
        !meta_text.contains(secret) && !meta_text.contains("extra_secrets"),
        "secret or extra_secrets must not appear in meta.json:\n{meta_text}"
    );
    let raw_mode = fs::metadata(&raw_dir).unwrap().permissions().mode() & 0o777;
    assert_eq!(raw_mode, 0o700, "raw_dir must be 0700, got {raw_mode:o}");
}

#[test]
fn launch_script_clears_unlisted_tmux_env_and_fails_closed_without_awk() {
    let dir = tempfile::tempdir().unwrap();
    let ws = dir.path().join("ws");
    let tmux_tmpdir = dir.path().join("tmux");
    fs::create_dir_all(&ws).unwrap();
    fs::create_dir_all(&tmux_tmpdir).unwrap();

    let script_path = dir.path().join("launch.sh");
    let env_dump = dir.path().join("child-env.txt");
    let child_bin = dir.path().join("dump-env");
    write_exec(
        &child_bin,
        &format!(
            "#!/bin/sh\nprintf 'ALLOWED=%s\\nUNLISTED=%s\\nPLAIN=%s\\n' \"$ALLOWED_SECRET\" \"$UNLISTED_TMUX_SENTINEL\" \"$PLAIN_KEY\" > \"{0}.partial\"\nmv \"{0}.partial\" \"{0}\"\n",
            env_dump.display()
        ),
    );
    let plain_env = BTreeMap::from([
        ("PATH".to_owned(), "/usr/local/bin:/usr/bin:/bin".to_owned()),
        ("PLAIN_KEY".to_owned(), "plain-val".to_owned()),
    ]);
    write_launch_script(
        &script_path,
        &ws,
        0,
        &plain_env,
        &["ALLOWED_SECRET"],
        &child_bin,
        &[],
    )
    .unwrap();

    let socket = "cap-env-test";
    let status = Command::new("tmux")
        .env_remove("TMUX")
        .env_remove("TMUX_PANE")
        .env("TMUX_TMPDIR", &tmux_tmpdir)
        .env("ALLOWED_SECRET", "kept-token-value")
        .env("UNLISTED_TMUX_SENTINEL", "must-not-leak-to-child")
        .args([
            "-L",
            socket,
            "-f",
            "/dev/null",
            "new-session",
            "-d",
            "-s",
            "envtest",
            "/bin/sh",
            &script_path.to_string_lossy(),
        ])
        .status()
        .unwrap();
    assert!(status.success(), "tmux new-session failed: {status}");

    let deadline = Instant::now() + Duration::from_secs(5);
    while !env_dump.is_file() && Instant::now() < deadline {
        std::thread::sleep(Duration::from_millis(25));
    }
    let _ = Command::new("tmux")
        .env_remove("TMUX")
        .env_remove("TMUX_PANE")
        .env("TMUX_TMPDIR", &tmux_tmpdir)
        .args(["-L", socket, "-f", "/dev/null", "kill-server"])
        .status();

    let observed = fs::read_to_string(&env_dump).expect("child wrote env dump");
    assert_eq!(
        observed,
        "ALLOWED=kept-token-value\nUNLISTED=\nPLAIN=plain-val\n"
    );

    let broken_marker = dir.path().join("must-not-run");
    let broken_child = dir.path().join("should-not-exec");
    write_exec(
        &broken_child,
        &format!(
            "#!/bin/sh\nprintf 'ran' > \"{}\"\n",
            broken_marker.display()
        ),
    );
    let broken_script = dir.path().join("launch-no-awk.sh");
    write_launch_script(
        &broken_script,
        &ws,
        0,
        &plain_env,
        &["ALLOWED_SECRET"],
        &broken_child,
        &[],
    )
    .unwrap();
    let empty_bin = dir.path().join("empty-bin");
    fs::create_dir_all(&empty_bin).unwrap();
    let script_body = fs::read_to_string(&broken_script).unwrap();
    let mutated = script_body.replace(
        "PATH=/usr/local/bin:/usr/bin:/bin awk",
        &format!("PATH={} awk", empty_bin.display()),
    );
    assert_ne!(mutated, script_body, "launch script must invoke awk");
    let mutated_path = dir.path().join("launch-no-awk-mutated.sh");
    fs::write(&mutated_path, mutated).unwrap();
    let fail_out = Command::new("/bin/sh")
        .arg(&mutated_path)
        .env("UNLISTED_TMUX_SENTINEL", "must-not-leak")
        .output()
        .unwrap();
    assert!(
        !fail_out.status.success(),
        "launch script must exit non-zero when awk is unavailable"
    );
    assert!(
        !broken_marker.exists(),
        "launch script must not exec child when env clearing fails"
    );
}

#[test]
fn subprocess_probe_records_invoked_program_basename() {
    let dir = tempfile::tempdir().unwrap();
    let fake_home = dir.path().join("real-home");
    fs::create_dir_all(&fake_home).unwrap();
    let raw_dir = dir.path().join("raw");
    let helper_bin = dir.path().join("custom-helper");
    write_exec(&helper_bin, "#!/bin/sh\necho '{\"ok\":true}'\n");

    let recipe = Recipe::parse(&format!(
        r#"
adapter = "demo"
display_name = "Demo"
citation_doc = "docs/externals/agent-adapter/demo-reference.md"

[binary]
program = "demo"

[isolation]
provider_home_rel = ".demo"
init_git = false

[credentials]
mode = "none"

[hooks]
route = "none"

[drive]

[builder]

[[scenarios]]
slug = "signed_out"
requires_credentials = false
mode = "probe"
install_hooks = false
steps = [{{ action = "subprocess_probe", program = "{}", args = ["--check"], timeout_secs = 10 }}]
"#,
        helper_bin.display()
    ))
    .unwrap();

    run_scenario(
        &recipe,
        &recipe.scenarios[0],
        Path::new("/bin/true"),
        Path::new("/bin/true"),
        &fake_home,
        None,
        "1.0.0",
        "2026-12-14",
        &raw_dir,
    )
    .unwrap();

    let probe: RawProbe =
        serde_json::from_str(&fs::read_to_string(raw_dir.join("probes/probe-0001.json")).unwrap())
            .unwrap();
    assert_eq!(probe.program.as_deref(), Some("custom-helper"));
}

#[test]
fn credential_snapshot_and_files_are_skipped_unless_keep_credential_is_true() {
    let dir = tempfile::tempdir().unwrap();
    let fake_home = dir.path().join("real-home");
    fs::create_dir_all(&fake_home).unwrap();
    let cred_file = dir.path().join("auth.json");
    fs::write(&cred_file, r#"{"api_key":"demo-api-key-123456"}"#).unwrap();

    let recipe = Recipe::parse(
        r#"
adapter = "demo"
display_name = "Demo"
citation_doc = "docs/externals/agent-adapter/demo-reference.md"

[binary]
program = "demo"

[isolation]
provider_home_rel = ".demo"
init_git = false

[credentials]
env_var = "RIMZ_CAPTURE_DEMO_AUTH"
mode = "copy_file"
dest_root = "provider_home"
dest_rel_path = "auth.json"
forbid_logout = true

[hooks]
route = "none"

[[hooks.snapshot_files]]
root = "provider_home"
glob = "auth.json"
kind = "file"
credential = true

[drive]

[builder]
file_globs = ["auth.json"]

[[scenarios]]
slug = "turn_ends"
requires_credentials = true
mode = "static_files"
install_hooks = false
steps = [{ action = "snapshot", label = "snap" }]

[[scenarios]]
slug = "signed_out"
requires_credentials = true
mode = "static_files"
install_hooks = false
keep_credential = true
steps = [{ action = "snapshot", label = "snap" }]
"#,
    )
    .unwrap();

    let raw_drop = dir.path().join("raw-drop");
    run_scenario(
        &recipe,
        &recipe.scenarios[0],
        Path::new("/bin/true"),
        Path::new("/bin/true"),
        &fake_home,
        Some(&cred_file),
        "1.0.0",
        "2026-12-14",
        &raw_drop,
    )
    .unwrap();
    assert!(!raw_drop.join("files/provider_home/auth.json").exists());
    assert!(
        !raw_drop
            .join("snapshots/seq-0001/provider_home/auth.json")
            .exists()
    );

    let raw_keep = dir.path().join("raw-keep");
    run_scenario(
        &recipe,
        &recipe.scenarios[1],
        Path::new("/bin/true"),
        Path::new("/bin/true"),
        &fake_home,
        Some(&cred_file),
        "1.0.0",
        "2026-12-14",
        &raw_keep,
    )
    .unwrap();
    assert!(raw_keep.join("files/provider_home/auth.json").is_file());
    assert!(
        raw_keep
            .join("snapshots/seq-0001/provider_home/auth.json")
            .is_file()
    );
}

#[test]
fn read_oauth_bearer_prefers_active_row_and_metadata_org_id() {
    let dir = tempfile::tempdir().unwrap();
    let fake_home = dir.path().join("real-home");
    fs::create_dir_all(&fake_home).unwrap();
    let recipe = Recipe::parse(
        r#"
adapter = "opencode"
display_name = "OpenCode"
citation_doc = "docs/externals/agent-adapter/opencode-reference.md"

[binary]
program = "opencode"

[isolation]
provider_home_rel = ".local/share/opencode"
init_git = false

[credentials]
env_var = "RIMZ_CAPTURE_OPENCODE_DB"
mode = "sqlite_credential_scrub_refresh"
dest_root = "home"
db_rel_path = ".local/share/opencode/opencode.db"
table = "credential"

[hooks]
route = "none"

[drive]

[builder]

[[scenarios]]
slug = "turn_ends"
"#,
    )
    .unwrap();

    let isolated = IsolatedHome::create(&recipe, None, &fake_home).unwrap();
    let db_path = isolated.home.join(".local/share/opencode/opencode.db");
    fs::create_dir_all(db_path.parent().unwrap()).unwrap();
    let conn = Connection::open(&db_path).unwrap();
    conn.execute_batch(
        "CREATE TABLE credential (
            id TEXT PRIMARY KEY,
            integration_id TEXT,
            active INTEGER NOT NULL,
            time_created INTEGER NOT NULL,
            value TEXT NOT NULL
        );",
    )
    .unwrap();
    let future_expires = 4_102_444_800_000_i64;
    conn.execute(
        "INSERT INTO credential VALUES ('c1', 'opencode', 0, 100, ?1)",
        (format!(
            r#"{{"type":"oauth","access":"stale-tok","expires":{future_expires},"metadata":{{"orgID":"org-stale"}}}}"#
        ),),
    )
    .unwrap();
    conn.execute(
        "INSERT INTO credential VALUES ('c2', 'opencode', 1, 200, ?1)",
        (format!(
            r#"{{"type":"oauth","access":"active-tok","expires":{future_expires},"metadata":{{"orgID":"org-meta-42"}}}}"#
        ),),
    )
    .unwrap();
    drop(conn);

    let (token, org_id) = read_oauth_bearer_from_scratch(&isolated, &recipe).unwrap();
    assert_eq!(token, "active-tok");
    assert_eq!(org_id.as_deref(), Some("org-meta-42"));
}

#[test]
fn read_oauth_bearer_selects_only_opencode_oauth_and_rejects_other_providers() {
    let dir = tempfile::tempdir().unwrap();
    let fake_home = dir.path().join("real-home");
    fs::create_dir_all(&fake_home).unwrap();
    let recipe = Recipe::parse(
        r#"
adapter = "opencode"
display_name = "OpenCode"
citation_doc = "docs/externals/agent-adapter/opencode-reference.md"

[binary]
program = "opencode"

[isolation]
provider_home_rel = ".local/share/opencode"
init_git = false

[credentials]
env_var = "RIMZ_CAPTURE_OPENCODE_DB"
mode = "sqlite_credential_scrub_refresh"
dest_root = "home"
db_rel_path = ".local/share/opencode/opencode.db"
table = "credential"

[hooks]
route = "none"

[drive]

[builder]

[[scenarios]]
slug = "turn_ends"
"#,
    )
    .unwrap();

    let isolated = IsolatedHome::create(&recipe, None, &fake_home).unwrap();
    let db_path = isolated.home.join(".local/share/opencode/opencode.db");
    fs::create_dir_all(db_path.parent().unwrap()).unwrap();
    let conn = Connection::open(&db_path).unwrap();
    conn.execute_batch(
        "CREATE TABLE credential (
            id TEXT PRIMARY KEY,
            integration_id TEXT,
            active INTEGER NOT NULL,
            time_created INTEGER NOT NULL,
            value TEXT NOT NULL
        );",
    )
    .unwrap();
    let future_expires = 4_102_444_800_000_i64;
    conn.execute(
        "INSERT INTO credential VALUES ('c_openai', 'openai', 1, 900, ?1)",
        (format!(
            r#"{{"type":"oauth","access":"openai-secret-tok","expires":{future_expires},"metadata":{{"orgID":"org-openai"}}}}"#
        ),),
    )
    .unwrap();
    conn.execute(
        "INSERT INTO credential VALUES ('c_anthropic', 'anthropic', 1, 800, ?1)",
        (format!(
            r#"{{"type":"oauth","access":"anthropic-secret-tok","expires":{future_expires}}}"#
        ),),
    )
    .unwrap();
    assert!(
        read_oauth_bearer_from_scratch(&isolated, &recipe).is_err(),
        "only non-opencode rows must fail the probe"
    );

    conn.execute(
        "INSERT INTO credential VALUES ('c_oc_old', 'opencode', 0, 100, ?1)",
        (format!(
            r#"{{"type":"oauth","access":"opencode-oauth-tok","expires":{future_expires},"metadata":{{"orgID":"org-oc"}}}}"#
        ),),
    )
    .unwrap();
    let (token, org_id) = read_oauth_bearer_from_scratch(&isolated, &recipe).unwrap();
    assert_eq!(token, "opencode-oauth-tok");
    assert_eq!(org_id.as_deref(), Some("org-oc"));

    conn.execute(
        "INSERT INTO credential VALUES ('c_oc_no_exp', 'opencode', 0, 200, ?1)",
        (r#"{"type":"oauth","access":"opencode-no-exp-tok"}"#,),
    )
    .unwrap();
    let no_exp_err = read_oauth_bearer_from_scratch(&isolated, &recipe)
        .unwrap_err()
        .to_string();
    assert!(
        no_exp_err.contains("expires"),
        "missing expires must fail probe, got: {no_exp_err}"
    );

    conn.execute(
        "INSERT INTO credential VALUES ('c_oc_expired', 'opencode', 0, 300, ?1)",
        (r#"{"type":"oauth","access":"opencode-expired-tok","expires":1000}"#,),
    )
    .unwrap();
    let expired_err = read_oauth_bearer_from_scratch(&isolated, &recipe)
        .unwrap_err()
        .to_string();
    assert!(
        expired_err.contains("expired"),
        "past expires must fail probe, got: {expired_err}"
    );

    conn.execute(
        "INSERT INTO credential VALUES ('c_oc_key', 'opencode', 1, 500, ?1)",
        (r#"{"type":"key","key":"opencode-api-key"}"#,),
    )
    .unwrap();
    assert!(
        read_oauth_bearer_from_scratch(&isolated, &recipe).is_err(),
        "active non-oauth opencode row must not fall back to stale oauth row"
    );
}

#[test]
fn dry_run_probe_rejects_stub_that_prints_ready_pane_and_exits() {
    let dir = tempfile::tempdir().unwrap();
    let fake_home = dir.path().join("real-home");
    fs::create_dir_all(&fake_home).unwrap();
    let stub = dir.path().join("ready-then-exit");
    write_exec(&stub, "#!/bin/sh\necho 'READY_PROMPT'\nexit 0\n");

    for hold_ms in [0u64, 500u64] {
        let recipe = Recipe::parse(&format!(
            r#"
adapter = "demo"
display_name = "Demo"
citation_doc = "docs/externals/agent-adapter/demo-reference.md"

[binary]
program = "demo"

[isolation]
provider_home_rel = ".demo"
init_git = false

[credentials]
mode = "none"

[hooks]
route = "none"

[drive]
exit_hold_ms = {hold_ms}
ready_pane = "READY_PROMPT"
ready_settle_ms = 50
dry_run_timeout_secs = 5

[builder]

[[scenarios]]
slug = "turn_ends"
"#
        ))
        .unwrap();
        let err = dry_run_probe(&recipe, &stub, Path::new("/bin/true"), &fake_home).unwrap_err();
        assert!(
            err.to_string().contains("exited"),
            "stub printing ready_pane and exiting (hold={hold_ms}) must fail, got: {err:#}"
        );
    }
}

#[test]
fn run_command_with_timeout_does_not_block_on_descendant_pipes() {
    let dir = tempfile::tempdir().unwrap();
    let pid_file = dir.path().join("orphan.pid");
    let script = dir.path().join("orphan-pipe.sh");
    write_exec(
        &script,
        &format!(
            "#!/bin/sh\n(setsid /bin/sh -c 'echo $$ > \"{}\"; sleep 15' &)\nsleep 15\n",
            pid_file.display()
        ),
    );
    let env = BTreeMap::from([("PATH".to_owned(), "/usr/local/bin:/usr/bin:/bin".to_owned())]);
    let started = Instant::now();
    let err = run_command_with_timeout(&script, &[], dir.path(), &env, Duration::from_millis(400))
        .unwrap_err();
    let elapsed = started.elapsed();

    if let Ok(raw) = fs::read_to_string(&pid_file)
        && let Ok(pid) = raw.trim().parse::<u32>()
    {
        let _ = Command::new("kill")
            .args(["-KILL", "--", &format!("-{pid}"), &pid.to_string()])
            .status();
    }
    assert!(err.to_string().contains("timed out"), "got: {err:#}");
    assert!(
        elapsed < Duration::from_secs(3),
        "timeout waited for detached grandchild pipe ({elapsed:?})"
    );

    let early_pid_file = dir.path().join("early-orphan.pid");
    let early_script = dir.path().join("early-exit-orphan-pipe.sh");
    write_exec(
        &early_script,
        &format!(
            "#!/bin/sh\n(setsid /bin/sh -c 'echo $$ > \"{}\"; sleep 15' &)\nexit 0\n",
            early_pid_file.display()
        ),
    );
    let early_started = Instant::now();
    let early_err = run_command_with_timeout(
        &early_script,
        &[],
        dir.path(),
        &env,
        Duration::from_millis(400),
    )
    .unwrap_err();
    let early_elapsed = early_started.elapsed();
    if let Ok(raw) = fs::read_to_string(&early_pid_file)
        && let Ok(pid) = raw.trim().parse::<u32>()
    {
        let _ = Command::new("kill")
            .args(["-KILL", "--", &format!("-{pid}"), &pid.to_string()])
            .status();
    }
    assert!(
        early_err.to_string().contains("timed out"),
        "expected timeout when early-exiting child leaves descendant pipe open, got: {early_err:#}"
    );
    assert!(
        early_elapsed < Duration::from_secs(3),
        "early-exit child waited for detached grandchild pipe ({early_elapsed:?})"
    );
}

#[test]
fn failure_tails_scrub_secrets_tokens_and_emails() {
    let dir = tempfile::tempdir().unwrap();
    let fake_home = dir.path().join("real-home");
    fs::create_dir_all(&fake_home).unwrap();
    let cred_file = dir.path().join("token.txt");
    let extra_secret = "opaque-cred-val-99887766";
    fs::write(&cred_file, format!("{extra_secret}\n")).unwrap();

    let fail_bin = dir.path().join("leaky-fail");
    write_exec(
        &fail_bin,
        &format!(
            "#!/bin/sh\necho 'out {extra_secret} sk-leak12345678 alice@corp.example'\necho 'err Bearer tok-9988 {extra_secret} bob@corp.example' >&2\nexit 1\n"
        ),
    );
    let pad = "x".repeat(112);
    let pane_bin = dir.path().join("leaky-pane");
    write_exec(
        &pane_bin,
        &format!(
            "#!/bin/sh\necho 'READY_OK'\necho 'pane {extra_secret} sk-pane12345678 Bearer ptok-77 carol@corp.example'\necho '{pad} {extra_secret}'\nsleep 10\n"
        ),
    );

    let recipe = Recipe::parse(
        r#"
adapter = "demo"
display_name = "Demo"
citation_doc = "docs/externals/agent-adapter/demo-reference.md"

[binary]
program = "demo"

[isolation]
provider_home_rel = ".demo"
init_git = false

[credentials]
env_var = "RIMZ_CAPTURE_DEMO_AUTH"
mode = "env_file_value"
target_env = "DEMO_TOKEN"
forbid_logout = true

[hooks]
route = "none"

[drive]
exit_hold_ms = 0
ready_pane = "READY_OK"
ready_timeout_secs = 5
ready_settle_ms = 50

[builder]

[[scenarios]]
slug = "outside_rimz_spend"
requires_credentials = true
mode = "headless"
install_hooks = false
steps = [{ action = "run_headless", args = [], timeout_secs = 5 }]

[[scenarios]]
slug = "turn_ends"
requires_credentials = true
mode = "tmux"
install_hooks = false
steps = [{ action = "wait_pane", contains = "NEVER_MATCHES", timeout_secs = 1 }]
"#,
    )
    .unwrap();

    let headless_err = run_scenario(
        &recipe,
        &recipe.scenarios[0],
        &fail_bin,
        Path::new("/bin/true"),
        &fake_home,
        Some(&cred_file),
        "1.0.0",
        "2026-12-14",
        &dir.path().join("raw-headless"),
    )
    .unwrap_err()
    .to_string();
    assert!(
        headless_err.contains("headless command")
            && headless_err.contains("exit status: 1")
            && headless_err.contains("<REDACTED_SECRET>"),
        "expected headless exit tail with redacted secret, got: {headless_err}"
    );
    for leaked in [
        extra_secret,
        "sk-leak12345678",
        "tok-9988",
        "alice@corp.example",
        "bob@corp.example",
    ] {
        assert!(
            !headless_err.contains(leaked),
            "headless failure leaked `{leaked}`: {headless_err}"
        );
    }

    let pane_err = run_scenario(
        &recipe,
        &recipe.scenarios[1],
        &pane_bin,
        Path::new("/bin/true"),
        &fake_home,
        Some(&cred_file),
        "1.0.0",
        "2026-12-14",
        &dir.path().join("raw-pane"),
    )
    .unwrap_err()
    .to_string();
    assert!(
        pane_err.contains("timed out after")
            && pane_err.contains("waiting for pane text")
            && pane_err.contains("<REDACTED_SECRET>"),
        "expected pane timeout tail with redacted secret, got: {pane_err}"
    );
    for leaked in [
        extra_secret,
        "opaque-cred",
        "val-99887766",
        "sk-pane12345678",
        "ptok-77",
        "carol@corp.example",
    ] {
        assert!(
            !pane_err.contains(leaked),
            "pane timeout leaked `{leaked}`: {pane_err}"
        );
    }
}

#[test]
fn truncate_after_snapshots_files_before_watermark_and_drops_post_truncate_writes() {
    let dir = tempfile::tempdir().unwrap();
    let fake_home = dir.path().join("real-home");
    fs::create_dir_all(&fake_home).unwrap();
    let raw_dir = dir.path().join("raw");
    let probe_bin = dir.path().join("probe-bin");
    write_exec(&probe_bin, "#!/bin/sh\necho '{\"probe\":\"after_cut\"}'\n");

    let recipe = Recipe::parse(&format!(
        r#"
adapter = "demo"
display_name = "Demo"
citation_doc = "docs/externals/agent-adapter/demo-reference.md"

[binary]
program = "demo"

[isolation]
provider_home_rel = ".demo"
init_git = false

[credentials]
mode = "none"

[hooks]
route = "none"

[drive]

[builder]
transcript_globs = ["transcripts/*.jsonl"]
file_globs = ["meta.json"]

[[scenarios]]
slug = "turn_starts"
requires_credentials = false
mode = "static_files"
install_hooks = false
steps = [
  {{ action = "write_file", root = "provider_home", path = "transcripts/run.jsonl", content = "{{\"role\":\"user\",\"text\":\"before_cut\"}}\n" }},
  {{ action = "write_file", root = "provider_home", path = "meta.json", content = "{{\"state\":\"before_cut_file\"}}" }},
  {{ action = "snapshot", label = "pre" }},
  {{ action = "truncate_after" }},
  {{ action = "write_file", root = "provider_home", path = "transcripts/run.jsonl", content = "{{\"role\":\"user\",\"text\":\"before_cut\"}}\n{{\"role\":\"assistant\",\"text\":\"after_cut_row\"}}\n" }},
  {{ action = "write_file", root = "provider_home", path = "meta.json", content = "{{\"state\":\"after_cut_file\"}}" }},
  {{ action = "snapshot", label = "post" }},
  {{ action = "subprocess_probe", program = "{}", args = [], timeout_secs = 10 }},
]
"#,
        probe_bin.display()
    ))
    .unwrap();

    let extra_secrets = run_scenario(
        &recipe,
        &recipe.scenarios[0],
        Path::new("/bin/true"),
        Path::new("/bin/true"),
        &fake_home,
        None,
        "1.0.0",
        "2026-12-14",
        &raw_dir,
    )
    .unwrap();
    let meta: RawMeta =
        serde_json::from_str(&fs::read_to_string(raw_dir.join("meta.json")).unwrap()).unwrap();
    assert!(meta.files_snapshotted_at_truncate);
    assert_eq!(meta.preserve_seq, Some(1));
    assert_eq!(meta.preserve_probes, Some(0));

    let sample = crate::capture::builder::build_sample_from_raw(
        &recipe,
        &recipe.scenarios[0],
        &raw_dir,
        &extra_secrets,
    )
    .unwrap();
    let rendered = serde_json::to_string_pretty(&sample).unwrap();
    assert!(rendered.contains("before_cut"));
    assert!(rendered.contains("before_cut_file"));
    assert!(
        !rendered.contains("after_cut_row"),
        "post-truncate transcript row leaked:\n{rendered}"
    );
    assert!(
        !rendered.contains("after_cut_file"),
        "post-truncate static file leaked:\n{rendered}"
    );
    assert!(
        !rendered.contains("after_cut"),
        "post-truncate probe leaked:\n{rendered}"
    );
}

#[test]
fn run_scenario_runs_leak_verification_on_early_setup_error() {
    let dir = tempfile::tempdir().unwrap();
    let fake_home = dir.path().join("real-home");
    let real_demo = fake_home.join(".demo");
    fs::create_dir_all(&real_demo).unwrap();
    let raw_dir = dir.path().join("raw");

    let leaky_rimz = dir.path().join("leaky-rimz");
    write_exec(
        &leaky_rimz,
        &format!(
            "#!/bin/sh\necho leak > \"{}\"\nexit 1\n",
            real_demo.join("early-leak.txt").display()
        ),
    );

    let recipe = Recipe::parse(
        r#"
adapter = "demo"
display_name = "Demo"
citation_doc = "docs/externals/agent-adapter/demo-reference.md"

[binary]
program = "demo"

[isolation]
provider_home_rel = ".demo"
init_git = false
real_home_leak_dirs = [".demo"]

[credentials]
mode = "none"

[hooks]
install_command = ["hooks", "install", "demo"]
route = "path_shim"

[drive]

[builder]

[[scenarios]]
slug = "turn_ends"
requires_credentials = false
mode = "static_files"
"#,
    )
    .unwrap();

    let err = run_scenario(
        &recipe,
        &recipe.scenarios[0],
        Path::new("/bin/true"),
        &leaky_rimz,
        &fake_home,
        None,
        "1.0.0",
        "2026-12-14",
        &raw_dir,
    )
    .unwrap_err();
    assert!(
        err.chain()
            .any(|cause| cause.is::<crate::capture::isolation::IsolationLeakError>()),
        "early setup error must still run teardown_and_verify and surface IsolationLeakError, got: {err:#}"
    );
}

#[test]
fn checked_in_recipes_render_all_args_and_steps_without_leftover_templates() {
    let root = Path::new(env!("CARGO_MANIFEST_DIR"))
        .parent()
        .expect("xtask crate has workspace root parent");
    let recipes_dir = Recipe::recipes_dir(root);
    let mut files: Vec<PathBuf> = fs::read_dir(&recipes_dir)
        .expect("xtask/recipes directory must exist")
        .map(|entry| entry.expect("read dir entry").path())
        .filter(|path| path.extension().and_then(|ext| ext.to_str()) == Some("toml"))
        .collect();
    files.sort();
    assert_eq!(files.len(), 7);

    let fake_home_dir = tempfile::TempDir::new().unwrap();
    let minimal = Recipe::parse(
        r#"
adapter = "demo"
display_name = "Demo"
citation_doc = "docs/externals/agent-adapter/demo-reference.md"

[binary]
program = "demo"

[isolation]

[credentials]
mode = "none"

[hooks]
route = "none"

[drive]

[builder]

[[scenarios]]
slug = "turn_ends"
requires_credentials = false
mode = "static_files"
"#,
    )
    .unwrap();
    let isolated =
        IsolatedHome::create(&minimal, Some(&minimal.scenarios[0]), fake_home_dir.path()).unwrap();
    let extra = BTreeMap::from([
        (
            "session_id".to_owned(),
            "00000000-0000-4000-8000-000000000001".to_owned(),
        ),
        ("provider_bin".to_owned(), "/usr/bin/provider".to_owned()),
        ("rimz_bin".to_owned(), "/usr/bin/rimz".to_owned()),
        ("captured_date".to_owned(), "2026-12-14".to_owned()),
        (
            "fault_stub_url".to_owned(),
            "http://127.0.0.1:18080".to_owned(),
        ),
    ]);

    for path in files {
        let raw = fs::read_to_string(&path).expect("read recipe");
        let recipe = Recipe::parse(&raw)
            .unwrap_or_else(|err| panic!("failed to parse {}: {err:#}", path.display()));
        let check = |ctx: &str, tpl: &str| {
            let rendered = isolated.render_template(tpl, &extra);
            assert!(
                !rendered.contains("{{"),
                "{} {ctx}: unrendered template in `{tpl}` -> `{rendered}`",
                path.display()
            );
        };
        for arg in &recipe.drive.default_args {
            check("drive.default_args", arg);
        }
        if let Some(dry_args) = &recipe.drive.dry_run_args {
            for arg in dry_args {
                check("drive.dry_run_args", arg);
            }
        }
        if let Some(trust) = &recipe.isolation.trust_file {
            check("isolation.trust_file", &trust.template);
        }
        for seed in &recipe.isolation.seed_files {
            check("isolation.seed_files", &seed.content);
        }
        for scenario in &recipe.scenarios {
            for arg in &scenario.extra_args {
                check(&format!("scenario `{}` extra_args", scenario.slug), arg);
            }
            for seed in &scenario.seed_files {
                check(
                    &format!("scenario `{}` seed_files", scenario.slug),
                    &seed.content,
                );
            }
            for step in &scenario.steps {
                match step {
                    StepAction::SendText { text, .. } => {
                        check(&format!("scenario `{}` send_text", scenario.slug), text);
                    }
                    StepAction::Restart { args } => {
                        for arg in args {
                            check(&format!("scenario `{}` restart", scenario.slug), arg);
                        }
                    }
                    StepAction::RunHeadless { args, .. } => {
                        for arg in args {
                            check(&format!("scenario `{}` run_headless", scenario.slug), arg);
                        }
                    }
                    StepAction::SubprocessProbe { program, args, .. } => {
                        check(
                            &format!("scenario `{}` subprocess_probe.program", scenario.slug),
                            program,
                        );
                        for arg in args {
                            check(
                                &format!("scenario `{}` subprocess_probe.args", scenario.slug),
                                arg,
                            );
                        }
                    }
                    StepAction::WriteFile {
                        path: p, content, ..
                    }
                    | StepAction::StageRedactedAuth {
                        path: p, content, ..
                    } => {
                        check(&format!("scenario `{}` file.path", scenario.slug), p);
                        check(
                            &format!("scenario `{}` file.content", scenario.slug),
                            content,
                        );
                    }
                    _ => {}
                }
            }
        }
    }
}
