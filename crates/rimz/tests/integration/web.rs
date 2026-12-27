use crate::common::{CommandTimeoutExt, Env, available_loopback_port, daemon_test_guard};
use std::io::{Read as _, Write as _};
use std::path::{Path, PathBuf};
use std::process::{Command, Output};

fn assert_success(output: &Output, action: &str) {
    assert!(
        output.status.success(),
        "{action} succeeds\nstderr:\n{}",
        String::from_utf8_lossy(&output.stderr)
    );
}

fn success_json(output: &Output, action: &str) -> serde_json::Value {
    assert_success(output, action);
    serde_json::from_slice(&output.stdout).unwrap_or_else(|err| {
        panic!(
            "{action} emits JSON: {err}\nstdout:\n{}",
            String::from_utf8_lossy(&output.stdout)
        )
    })
}

fn ttyd_shim() -> PathBuf {
    crate::common::cargo_bin("ttyd-trace", env!("CARGO_BIN_EXE_ttyd-trace"))
}

#[cfg(unix)]
fn write_ttyd_version_shim(path: &Path, version: &str) {
    use std::os::unix::fs::PermissionsExt as _;

    std::fs::write(
        path,
        format!(
            "#!/bin/sh\nif [ \"$1\" = \"--version\" ]; then\n  printf 'ttyd version %s\\n' '{version}'\n  exit 0\nfi\nexit 99\n"
        ),
    )
    .expect("write ttyd version shim");
    let permissions = std::fs::Permissions::from_mode(0o755);
    std::fs::set_permissions(path, permissions).expect("chmod ttyd version shim");
}

fn zellij_shim() -> PathBuf {
    crate::common::cargo_bin("zellij-trace", env!("CARGO_BIN_EXE_zellij-trace"))
}

#[test]
fn ttyd_pixel_layer_clips_real_draws_to_placeholder_cells() {
    let version = Command::new("node")
        .arg("--version")
        .output()
        .unwrap_or_else(|err| {
            panic!("Node.js 26 or newer is required for the ttyd pixel-layer tests: {err}")
        });
    assert_success(&version, "inspect Node.js version");
    let version_text = String::from_utf8_lossy(&version.stdout);
    let major = version_text
        .trim()
        .trim_start_matches('v')
        .split('.')
        .next()
        .and_then(|value| value.parse::<u32>().ok())
        .unwrap_or_else(|| panic!("could not parse Node.js version `{}`", version_text.trim()));
    assert!(
        major >= 26,
        "Node.js 26 or newer is required for the ttyd pixel-layer tests; found {}",
        version_text.trim()
    );

    let crate_root = Path::new(env!("CARGO_MANIFEST_DIR"));
    let output = Command::new("node")
        .arg(crate_root.join("tests/fixtures/pixel-layer/harness.mjs"))
        .arg(crate_root.join("src/web/ttyd/pixel_layer.js"))
        .arg(rimz::testkit::pixel_layer_config_json())
        .output()
        .expect("run ttyd pixel-layer Node harness");
    assert!(
        output.status.success(),
        "ttyd pixel-layer Node harness failed\nstdout:\n{}\nstderr:\n{}",
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    );
}

#[test]
fn ttyd_input_guard_stops_macos_option_keypress_before_xterm() {
    let crate_root = Path::new(env!("CARGO_MANIFEST_DIR"));
    let output = Command::new("node")
        .arg(crate_root.join("tests/fixtures/input-guard/harness.mjs"))
        .arg(crate_root.join("src/web/ttyd/input_guard.js"))
        .output()
        .expect("run ttyd input-guard Node harness");
    assert!(
        output.status.success(),
        "ttyd input-guard Node harness failed\nstdout:\n{}\nstderr:\n{}",
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    );
}

#[test]
fn ttyd_mouse_flow_paces_drag_reports() {
    let crate_root = Path::new(env!("CARGO_MANIFEST_DIR"));
    let output = Command::new("node")
        .arg(crate_root.join("tests/fixtures/mouse-flow/harness.mjs"))
        .arg(crate_root.join("src/web/ttyd/mouse_flow.js"))
        .arg(crate_root.join("src/web/ttyd/ws_url.js"))
        .output()
        .expect("run ttyd mouse-flow Node harness");
    assert!(
        output.status.success(),
        "ttyd mouse-flow Node harness failed\nstdout:\n{}\nstderr:\n{}",
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    );
}

fn write_machine_config(env: &Env, text: &str) {
    let path = env.rimz_home().join("config.toml");
    std::fs::create_dir_all(path.parent().expect("config parent")).expect("mkdir config parent");
    std::fs::write(path, text).expect("write machine config");
}

#[cfg(unix)]
fn tmux_shim(env: &Env) -> (PathBuf, PathBuf) {
    use std::os::unix::fs::PermissionsExt as _;

    let bin_dir = env.home_root.join("web-bin");
    std::fs::create_dir_all(&bin_dir).expect("mkdir web bin");
    let bin = bin_dir.join("tmux");
    std::fs::write(
        &bin,
        r#"#!/bin/sh
if [ "$1" = "-S" ]; then shift 3; fi
if [ "$1" = "-V" ]; then
  printf 'tmux 3.5\n'
elif [ "$1" = "list-sessions" ]; then
  printf '%b\n' "$RIMZ_TEST_TMUX_SESSIONS"
elif [ "$1" = "list-panes" ]; then
  # PATH holds only this directory, so the session comes from builtins: the
  # one `-t` names, else the first listed.
  session=${RIMZ_TEST_TMUX_SESSIONS%%\\n*}
  prev=
  for arg; do
    if [ "$prev" = "-t" ]; then session=$arg; fi
    prev=$arg
  done
  printf '%s,@1,%%1,sh,%s,%s,1,main,rimz-sidebar,0\n' "$session" "$RIMZ_TEST_TMUX_CWD" "$$"
elif [ "$1" = "split-window" ]; then
  printf '%s\n' "$RIMZ_TEST_TMUX_SPLIT_PANE"
fi
printf '%s\n' "$*" >> "$RIMZ_TEST_TMUX_LOG"
exit 0
"#,
    )
    .expect("write tmux shim");
    let mut permissions = std::fs::metadata(&bin)
        .expect("tmux metadata")
        .permissions();
    permissions.set_mode(0o755);
    std::fs::set_permissions(&bin, permissions).expect("chmod tmux shim");
    (bin_dir, env.project_root.join("tmux-web.log"))
}

#[cfg(unix)]
struct WebFixture {
    room: crate::common::room::ShimRoom,
    env: Env,
    workspace: rimz::ResolvedWorkspace,
    bin_dir: PathBuf,
    ttyd_bin: PathBuf,
    web_port: u16,
    share_port: u16,
    tmux_log: PathBuf,
    ttyd_log: PathBuf,
}

#[cfg(unix)]
impl WebFixture {
    fn new(log_name: &str) -> Self {
        let env = Env::new();
        env.record(&env.project_root);
        let workspace = env.resolve_workspace(&env.project_root);
        let (bin_dir, tmux_log) = tmux_shim(&env);
        let ttyd_bin = bin_dir.join("ttyd");
        std::os::unix::fs::symlink(ttyd_shim(), &ttyd_bin).expect("link named ttyd fixture");
        let ttyd_log = env.project_root.join(log_name);
        let web_port = available_loopback_port();
        let share_port = available_loopback_port();
        write_machine_config(
            &env,
            &format!("[web]\nport = {web_port}\nshare_port = {share_port}\n"),
        );
        let room = crate::common::room::ShimRoom::watch_tmux(
            env.runtime_paths(),
            &workspace.session_name,
            &tmux_log,
        );
        Self {
            room,
            env,
            workspace,
            bin_dir,
            ttyd_bin,
            web_port,
            share_port,
            tmux_log,
            ttyd_log,
        }
    }

    fn command(&self) -> Command {
        self.command_with_sessions(&self.workspace.session_name)
    }

    fn command_with_sessions(&self, sessions: &str) -> Command {
        let mut command = self.env.rimz();
        command
            .env("PATH", &self.bin_dir)
            .env("RIMZ_TTYD_BIN", &self.ttyd_bin)
            .env("RIMZ_TEST_TTYD_LOG", &self.ttyd_log)
            .env("RIMZ_WEB_FONTS_OFFLINE", "1")
            .env("RIMZ_TEST_TMUX_LOG", &self.tmux_log)
            .env("RIMZ_TEST_TMUX_SESSIONS", sessions)
            .env(
                "RIMZ_TEST_TMUX_SPLIT_PANE",
                crate::common::room::TMUX_SHIM_SIDEBAR_PANE,
            )
            .env("RIMZ_TEST_TMUX_CWD", &self.env.project_root);
        command
    }
}

#[test]
fn web_open_disabled_fails_before_room_side_effects() {
    let env = Env::new();
    env.record(&env.project_root);
    write_machine_config(&env, "[web]\nenabled = false\n");
    let workspace = env.resolve_workspace(&env.project_root);
    let log = env.project_root.join("ttyd-disabled.log");
    let output = env
        .rimz()
        .env("RIMZ_TTYD_BIN", ttyd_shim())
        .env("RIMZ_TEST_TTYD_LOG", &log)
        .args(["web", "open", "--session"])
        .arg(&workspace.session_name)
        .args(["--print", "--json"])
        .bounded_output()
        .expect("run rimz web open");

    assert!(!output.status.success(), "disabled web should fail");
    assert!(output.stdout.is_empty(), "disabled web printed a URL");
    assert!(String::from_utf8_lossy(&output.stderr).contains("Browser access is disabled"));
    assert!(!log.exists(), "disabled web should not invoke ttyd");
}

#[test]
fn web_start_and_restart_disabled_fail_before_daemon_side_effects() {
    for verb in ["start", "restart"] {
        let env = Env::new();
        write_machine_config(&env, "[web]\nenabled = false\n");
        let log = env.project_root.join("ttyd-disabled.log");
        let output = env
            .rimz()
            .env("RIMZ_TTYD_BIN", ttyd_shim())
            .env("RIMZ_TEST_TTYD_LOG", &log)
            .args(["web", verb])
            .bounded_output()
            .expect("run disabled web command");

        assert!(!output.status.success(), "disabled web {verb} should fail");
        assert!(
            output.stdout.is_empty(),
            "disabled web {verb} printed output"
        );
        assert!(String::from_utf8_lossy(&output.stderr).contains("Browser access is disabled"));
        assert!(!log.exists(), "disabled web {verb} should not invoke ttyd");
        assert!(
            !env.rimz_home().join("web").exists(),
            "disabled web {verb} should not create daemon state"
        );
    }
}

#[test]
fn auth_users_without_auth_header_refuses_start() {
    let env = Env::new();
    write_machine_config(&env, "[web]\nauth_users = [\"alice\"]\n");

    let output = env
        .rimz()
        .args(["web", "start"])
        .bounded_output()
        .expect("reject auth users without a header");

    assert!(!output.status.success());
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(
        stderr.contains("set [web] auth_header or remove [web] auth_users"),
        "{stderr}"
    );
}

#[cfg(unix)]
#[test]
fn offline_url_and_status_use_configured_shared_port_without_spawning() {
    let mut fixture = WebFixture::new("ttyd-offline.log");
    fixture
        .room
        .allow_no_trigger("URL and status inspection never starts a room");
    write_machine_config(
        &fixture.env,
        "[web]\nport = 9123\nbase_url = \"https://devbox.example/rimz\"\n",
    );
    let url = fixture
        .command()
        .args(["--mux", "tmux", "web", "url", "--session"])
        .arg(&fixture.workspace.session_name)
        .arg("--json")
        .bounded_output()
        .expect("print web URL");
    let url = success_json(&url, "offline web URL");
    assert_eq!(url["version"], "rimz.web.url.v1");
    assert_eq!(url["port"], 9123);
    assert_eq!(
        url["url"],
        format!(
            "https://devbox.example/rimz/?room={}",
            fixture.workspace.session_name
        )
    );
    assert!(url.get("credential").is_none());
    assert!(
        !fixture.env.rimz_home().join("web/web-tokens.json").exists(),
        "URL inspection persisted a credential"
    );

    let status = fixture
        .command()
        .args(["web", "status", "--json"])
        .bounded_output()
        .expect("status web daemon");
    let status = success_json(&status, "offline web status");
    assert_eq!(status["version"], "rimz.web.status.v1");
    assert_eq!(status["writable"]["online"], false);
    assert_eq!(status["writable"]["port"], 9123);
    assert_eq!(status["writable"]["url"], "https://devbox.example/rimz");
    assert_eq!(status["writable"]["tokens"], serde_json::json!([]));
    assert!(status["writable"]["gate_pid"].is_null());
    assert!(status.get("credential").is_none());
    assert!(!fixture.ttyd_log.exists(), "url/status must not spawn ttyd");
}

#[cfg(unix)]
#[test]
fn named_tokens_are_sorted_shown_and_revoked_with_daemon_restarts() {
    let _guard = daemon_test_guard();
    let mut fixture = WebFixture::new("ttyd-named-tokens.log");
    fixture
        .room
        .allow_no_trigger("token and daemon lifecycle only");
    for name in ["b", "a"] {
        let create = fixture
            .command()
            .args(["web", "token", "create", name])
            .bounded_output()
            .expect("create");
        assert_success(&create, "create named token");
        assert_eq!(
            String::from_utf8_lossy(&create.stdout),
            format!("created token {name}; the writable daemon is offline\n")
        );
    }
    let list = fixture
        .command()
        .args(["web", "token", "list", "--json"])
        .bounded_output()
        .expect("list");
    let list = success_json(&list, "list named tokens");
    assert_eq!(list["version"], "rimz.web.tokens.v1");
    assert_eq!(
        list["tokens"]
            .as_array()
            .expect("tokens")
            .iter()
            .map(|token| token["name"].as_str().expect("name"))
            .collect::<Vec<_>>(),
        ["a", "b"]
    );
    assert!(!String::from_utf8_lossy(&serde_json::to_vec(&list).expect("JSON")).contains("secret"));
    let duplicate = fixture
        .command()
        .args(["web", "token", "create", "a"])
        .bounded_output()
        .expect("duplicate");
    assert!(!duplicate.status.success());
    assert!(
        String::from_utf8_lossy(&duplicate.stderr)
            .contains("token `a` already exists; revoke it first or pick another name")
    );
    let store_path = fixture.env.rimz_home().join("web/web-tokens.json");
    let store: serde_json::Value =
        serde_json::from_slice(&std::fs::read(&store_path).expect("store")).expect("JSON");
    let show = fixture
        .command()
        .args(["web", "token", "show", "b"])
        .bounded_output()
        .expect("show");
    assert_success(&show, "show b");
    assert_eq!(
        String::from_utf8_lossy(&show.stdout),
        format!(
            "{}\n",
            store["tokens"][1]["secret"].as_str().expect("secret")
        )
    );
    assert!(show.stderr.is_empty());

    let start = fixture
        .command()
        .args(["web", "start"])
        .bounded_output()
        .expect("start");
    assert_success(&start, "start with named tokens");
    let daemon_path = fixture.env.rimz_home().join("web/web-ttyd.json");
    let before: serde_json::Value =
        serde_json::from_slice(&std::fs::read(&daemon_path).expect("record")).expect("JSON");
    let revoke = fixture
        .command()
        .args(["web", "token", "revoke", "a"])
        .bounded_output()
        .expect("revoke");
    assert_success(&revoke, "revoke a");
    assert_eq!(
        String::from_utf8_lossy(&revoke.stdout),
        "revoked token a and restarted the writable daemon\n"
    );
    let after: serde_json::Value =
        serde_json::from_slice(&std::fs::read(&daemon_path).expect("record")).expect("JSON");
    assert_ne!(before["pid"], after["pid"]);
    assert_ne!(before["gate"]["pid"], after["gate"]["pid"]);
    let restarted_store: serde_json::Value =
        serde_json::from_slice(&std::fs::read(&store_path).expect("store")).expect("JSON");
    assert_ne!(
        restarted_store["upstream"], store["upstream"],
        "token restart must rotate upstream credentials"
    );
    let missing = fixture
        .command()
        .args(["web", "token", "show", "a"])
        .bounded_output()
        .expect("missing");
    assert!(!missing.status.success());
    assert!(
        String::from_utf8_lossy(&missing.stderr)
            .contains("token `a` does not exist; existing tokens: b")
    );
    let revoke = fixture
        .command()
        .args(["web", "token", "revoke", "b"])
        .bounded_output()
        .expect("revoke");
    assert_success(&revoke, "revoke last token");
    assert_eq!(
        String::from_utf8_lossy(&revoke.stdout),
        "revoked token b and stopped the writable daemon (no tokens remain)\n"
    );
    assert!(!daemon_path.exists());
    let list = fixture
        .command()
        .args(["web", "token", "list"])
        .bounded_output()
        .expect("empty list");
    assert_success(&list, "empty list");
    assert_eq!(
        String::from_utf8_lossy(&list.stdout),
        "no tokens; run rimz web token create <name>\n"
    );
    let saved: serde_json::Value =
        serde_json::from_slice(&std::fs::read(store_path).expect("store")).expect("JSON");
    assert_ne!(
        saved["upstream"], restarted_store["upstream"],
        "last-token stop must rotate upstream credentials"
    );
    for name in ["a", "b"] {
        let create = fixture
            .command()
            .args(["web", "token", "create", name])
            .bounded_output()
            .expect("recreate");
        assert_success(&create, "recreate offline tokens");
    }
    let offline_store: serde_json::Value = serde_json::from_slice(
        &std::fs::read(fixture.env.rimz_home().join("web/web-tokens.json")).expect("store"),
    )
    .expect("JSON");
    assert_ne!(
        offline_store["upstream"], saved["upstream"],
        "offline changes must not revive an old upstream credential on the next start"
    );
    let list = fixture
        .command()
        .args(["web", "token", "list"])
        .bounded_output()
        .expect("human list");
    assert_success(&list, "human list");
    let list = String::from_utf8_lossy(&list.stdout);
    assert!(
        list.starts_with("a  created ") && list.contains("\nb  created ") && list.contains(" ago)"),
        "{list}"
    );
    let revoke = fixture
        .command()
        .args(["web", "token", "revoke-all"])
        .bounded_output()
        .expect("revoke all");
    assert_success(&revoke, "revoke all offline");
    assert_eq!(
        String::from_utf8_lossy(&revoke.stdout),
        "revoked 2 tokens; the writable daemon is offline\n"
    );
    let empty = fixture
        .command()
        .args(["web", "token", "revoke-all"])
        .bounded_output()
        .expect("empty revoke");
    assert_success(&empty, "empty revoke");
    assert_eq!(
        String::from_utf8_lossy(&empty.stdout),
        "no tokens to revoke\n"
    );
}

#[cfg(unix)]
#[test]
fn token_revocation_stops_before_a_failed_restart() {
    let _guard = daemon_test_guard();
    let mut fixture = WebFixture::new("ttyd-revoke-preflight.log");
    fixture.room.allow_no_trigger("token lifecycle only");
    for args in [
        vec!["web", "start"],
        vec!["web", "token", "create", "alice"],
    ] {
        assert_success(
            &fixture
                .command()
                .args(args)
                .bounded_output()
                .expect("prepare"),
            "prepare tokens",
        );
    }
    let store_path = fixture.env.rimz_home().join("web/web-tokens.json");
    let before: serde_json::Value =
        serde_json::from_slice(&std::fs::read(&store_path).expect("store")).expect("JSON");
    let output = fixture
        .command()
        .env("RIMZ_TTYD_BIN", fixture.bin_dir.join("missing-ttyd"))
        .args(["web", "token", "revoke", "rimz"])
        .bounded_output()
        .expect("revoke without ttyd");
    assert!(
        !fixture.env.rimz_home().join("web/web-ttyd.json").exists(),
        "failed restart must not leave the old gate running"
    );
    assert!(std::net::TcpStream::connect(("127.0.0.1", fixture.web_port)).is_err());
    assert_success(&output, "revoke succeeds even when restart fails");
    let after: serde_json::Value =
        serde_json::from_slice(&std::fs::read(&store_path).expect("store")).expect("JSON");
    assert_eq!(after["tokens"].as_array().expect("tokens").len(), 1);
    assert_eq!(after["tokens"][0]["name"], "alice");
    assert_ne!(before["upstream"], after["upstream"]);
    assert!(
        String::from_utf8_lossy(&output.stdout)
            .contains("stopped the writable daemon (restart failed)")
    );
    assert!(String::from_utf8_lossy(&output.stderr).contains("ttyd"));
}

#[cfg(unix)]
#[test]
fn web_start_does_not_read_the_broadcast_allowlist_for_its_url() {
    let _guard = daemon_test_guard();
    let mut fixture = WebFixture::new("ttyd-start-url.log");
    fixture.room.allow_no_trigger("daemon lifecycle only");
    write_machine_config(
        &fixture.env,
        &format!(
            "[web]\nport = {}\nbase_url = \"https://terminal.example/room\"\nstyle_client = false\n",
            fixture.web_port
        ),
    );
    let directory = fixture.env.rimz_home().join("web");
    std::fs::create_dir_all(&directory).expect("directory");
    std::fs::write(directory.join("web-share.json"), "not json")
        .expect("broken unrelated share list");
    let output = fixture
        .command()
        .args(["web", "start"])
        .bounded_output()
        .expect("start");
    assert_success(&output, "start ignores unrelated broadcast state");
    assert!(
        String::from_utf8_lossy(&output.stdout)
            .contains("writable daemon online at https://terminal.example/room")
    );
}

#[cfg(unix)]
#[test]
fn web_restart_starts_offline_and_replaces_online_daemons_with_the_current_profile() {
    let _guard = daemon_test_guard();
    let mut fixture = WebFixture::new("ttyd-restart.log");
    fixture
        .room
        .allow_no_trigger("shared daemon lifecycle does not start a room");
    write_machine_config(
        &fixture.env,
        &format!("[web]\nport = {}\nstyle_client = false\n", fixture.web_port),
    );

    let offline = fixture
        .command()
        .args(["web", "restart"])
        .bounded_output()
        .expect("restart offline web daemon");
    assert_success(&offline, "offline web restart");
    let stdout = String::from_utf8_lossy(&offline.stdout);
    assert!(stdout.contains("writable daemon was offline; started fresh"));
    let daemon_path = fixture.env.rimz_home().join("web/web-ttyd.json");
    let before: serde_json::Value =
        serde_json::from_slice(&std::fs::read(&daemon_path).expect("initial daemon record"))
            .expect("initial daemon JSON");

    write_machine_config(
        &fixture.env,
        &format!("[web]\nport = {}\nstyle_client = true\n", fixture.web_port),
    );
    let online = fixture
        .command()
        .args(["web", "restart"])
        .bounded_output()
        .expect("restart online web daemon");
    assert_success(&online, "online web restart");
    assert!(
        !String::from_utf8_lossy(&online.stdout).contains("was offline"),
        "{}",
        String::from_utf8_lossy(&online.stdout)
    );
    let after: serde_json::Value =
        serde_json::from_slice(&std::fs::read(&daemon_path).expect("replacement daemon record"))
            .expect("replacement daemon JSON");
    assert_ne!(before["pid"], after["pid"], "restart reused the daemon");
    let log = std::fs::read_to_string(&fixture.ttyd_log).expect("read restart log");
    let daemon_lines = log
        .lines()
        .filter(|line| line.contains("\tweb\texec"))
        .collect::<Vec<_>>();
    assert_eq!(daemon_lines.len(), 2, "{log}");
    assert!(
        !daemon_lines[0].contains("fontFamily="),
        "{}",
        daemon_lines[0]
    );
    assert!(
        daemon_lines[1].contains("fontFamily="),
        "{}",
        daemon_lines[1]
    );

    let stop = fixture
        .command()
        .args(["web", "stop"])
        .bounded_output()
        .expect("stop restarted daemon");
    assert_success(&stop, "stop restarted daemon");
}

#[cfg(unix)]
#[test]
fn two_rooms_reuse_one_shared_daemon_and_rotate_restarts_it() {
    let _guard = daemon_test_guard();
    let fixture = WebFixture::new("ttyd-shared.log");
    write_machine_config(
        &fixture.env,
        &format!("[web]\nport = {}\nstyle_client = false\n", fixture.web_port),
    );
    let second_root = fixture.env.project_root.join("second-room");
    std::fs::create_dir_all(&second_root).expect("mkdir second room");
    fixture.env.record(&second_root);
    let second = fixture.env.resolve_workspace(&second_root);
    let _second_room = crate::common::room::ShimRoom::watch_tmux(
        fixture.env.store_for(&second_root).runtime_paths().clone(),
        &second.session_name,
        &fixture.tmux_log,
    );
    let sessions = format!(
        "{}\\n{}",
        fixture.workspace.session_name, second.session_name
    );

    let mut shared_secret = None;
    for workspace in [&fixture.workspace, &second] {
        let open = fixture
            .command_with_sessions(&sessions)
            .args(["--mux", "tmux", "web", "open", "--session"])
            .arg(&workspace.session_name)
            .args(["--print", "--json"])
            .bounded_output()
            .expect("open shared web daemon");
        let payload = success_json(&open, "shared web open");
        assert_eq!(payload["version"], "rimz.web.v2");
        assert_eq!(payload["session"], workspace.session_name);
        assert_eq!(payload["port"], fixture.web_port);
        assert_eq!(
            payload["url"],
            format!(
                "http://127.0.0.1:{}/?room={}",
                fixture.web_port, workspace.session_name
            )
        );
        assert_eq!(payload["credential"]["username"], "rimz-upstream");
        let secret = payload["credential"]["secret"]
            .as_str()
            .expect("shared credential secret");
        if let Some(first) = &shared_secret {
            assert_eq!(secret, first);
        } else {
            shared_secret = Some(secret.to_owned());
        }
    }

    let log = std::fs::read_to_string(&fixture.ttyd_log).expect("read ttyd log");
    assert_eq!(
        log.lines().count(),
        2,
        "one stock-index fetch plus one shared daemon: {log}"
    );
    let daemon_argv = log
        .lines()
        .find(|line| line.contains("\tweb\texec"))
        .expect("shared daemon argv");
    assert!(
        daemon_argv.contains("-W\t-O\t-a\t-P\t3600\t-c\trimz-upstream:"),
        "{daemon_argv}"
    );
    assert!(!daemon_argv.contains("\t-b\t"), "{daemon_argv}");
    assert!(daemon_argv.contains("\t-I\t"), "{daemon_argv}");
    assert!(!daemon_argv.contains("fontFamily="), "{daemon_argv}");
    assert!(!daemon_argv.contains("theme="), "{daemon_argv}");
    let status = fixture
        .command_with_sessions(&sessions)
        .args(["web", "status", "--json"])
        .bounded_output()
        .expect("status shared daemon");
    let status = success_json(&status, "shared daemon status");
    assert_eq!(status["version"], "rimz.web.status.v1");
    assert_eq!(status["writable"]["online"], true);
    assert_eq!(status["writable"]["port"], fixture.web_port);
    assert!(status["writable"]["pid"].as_u64().is_some());
    assert!(status["writable"]["gate_pid"].as_u64().is_some());
    assert_eq!(status["writable"]["tokens"], serde_json::json!(["rimz"]));
    assert_eq!(status["writable"]["auth"]["mode"], "basic");

    let credential_path = fixture.env.rimz_home().join("web/web-tokens.json");
    let daemon_path = fixture.env.rimz_home().join("web/web-ttyd.json");
    let daemon: serde_json::Value =
        serde_json::from_slice(&std::fs::read(&daemon_path).expect("read capable daemon record"))
            .expect("parse capable daemon record");
    assert_eq!(daemon["pixel_protocol"], 3);
    let upstream_port = daemon["gate"]["upstream_port"]
        .as_u64()
        .expect("upstream port");
    assert_ne!(upstream_port, u64::from(fixture.web_port));
    assert!(
        daemon_argv.contains(&format!("\t-p\t{upstream_port}\t")),
        "{daemon_argv}"
    );
    assert!(
        daemon["index_key"]
            .as_str()
            .is_some_and(|key| !key.is_empty()),
        "{daemon}"
    );
    let credential_before = std::fs::read(&credential_path).expect("credential before bad revoke");
    let daemon_before = std::fs::read(&daemon_path).expect("daemon before bad revoke");
    let bad_revoke = fixture
        .command_with_sessions(&sessions)
        .args(["web", "token", "revoke", "other"])
        .bounded_output()
        .expect("reject unknown credential name");
    assert!(!bad_revoke.status.success());
    assert!(String::from_utf8_lossy(&bad_revoke.stderr).contains("token `other` does not exist"));
    assert_eq!(
        std::fs::read(&credential_path).expect("credential after bad revoke"),
        credential_before
    );
    assert_eq!(
        std::fs::read(&daemon_path).expect("daemon after bad revoke"),
        daemon_before
    );

    write_machine_config(&fixture.env, "[web]\nport = 9123\n");
    let url = fixture
        .command_with_sessions(&sessions)
        .args(["--mux", "tmux", "web", "url", "--session"])
        .arg(&fixture.workspace.session_name)
        .arg("--json")
        .bounded_output()
        .expect("inspect live shared daemon");
    let url = success_json(&url, "live shared URL");
    assert_eq!(
        url["port"], fixture.web_port,
        "live port wins over changed config"
    );
    assert_eq!(url["version"], "rimz.web.url.v1");
    assert!(url.get("credential").is_none());
    write_machine_config(
        &fixture.env,
        &format!("[web]\nport = {}\n", fixture.web_port),
    );

    std::fs::remove_file(fixture.env.rimz_home().join("web/web-tokens.json"))
        .expect("remove shared credential");
    let no_start = fixture
        .command_with_sessions(&sessions)
        .args(["--mux", "tmux", "web", "open", "--session"])
        .arg(&fixture.workspace.session_name)
        .args(["--print", "--no-start"])
        .bounded_output()
        .expect("open live daemon without credential");
    assert!(!no_start.status.success());
    assert!(
        String::from_utf8_lossy(&no_start.stderr).contains("browser token store is missing"),
        "{}",
        String::from_utf8_lossy(&no_start.stderr)
    );

    let rotate = fixture
        .command_with_sessions(&sessions)
        .args(["web", "token", "create", "rimz"])
        .bounded_output()
        .expect("rotate shared credential");
    assert_success(&rotate, "shared credential rotation");
    assert!(
        String::from_utf8_lossy(&rotate.stdout)
            .contains("created token rimz and restarted the writable daemon")
    );
    let log = std::fs::read_to_string(&fixture.ttyd_log).expect("read rotated log");
    assert_eq!(
        log.lines().count(),
        3,
        "rotation starts one replacement: {log}"
    );

    let stop = fixture
        .command_with_sessions(&sessions)
        .args(["web", "token", "revoke", "rimz"])
        .bounded_output()
        .expect("revoke shared credential");
    assert_success(&stop, "revoke shared credential");
    assert_eq!(
        String::from_utf8_lossy(&stop.stdout),
        "revoked token rimz and stopped the writable daemon (no tokens remain)\n"
    );
}

#[cfg(unix)]
#[test]
fn read_only_broadcast_allowlist_reuses_restarts_and_stops_its_daemon() {
    let _guard = daemon_test_guard();
    let mut fixture = WebFixture::new("ttyd-broadcast.log");
    fixture
        .room
        .allow_no_trigger("broadcast sharing uses existing rooms without starting a sidebar");
    write_machine_config(
        &fixture.env,
        &format!(
            "[web]\nport = {}\nshare_port = {}\ninterface = \"0.0.0.0\"\nshare_base_url = \"https://watch.example/rimz\"\nstyle_client = false\n",
            fixture.web_port, fixture.share_port
        ),
    );
    let second_root = fixture.env.project_root.join("broadcast-second");
    std::fs::create_dir_all(&second_root).expect("mkdir second room");
    fixture.env.record(&second_root);
    let second = fixture.env.resolve_workspace(&second_root);
    let sessions = format!(
        "{}\\n{}",
        fixture.workspace.session_name, second.session_name
    );

    let first = fixture
        .command_with_sessions(&sessions)
        .args(["--mux", "tmux", "web", "share", "--session"])
        .arg(&fixture.workspace.session_name)
        .args(["--print", "--json"])
        .bounded_output()
        .expect("share first room");
    let first_payload = success_json(&first, "share first room");
    assert_eq!(first_payload["version"], "rimz.web.share.v1");
    assert_eq!(first_payload["port"], fixture.share_port);
    assert_eq!(
        first_payload["url"],
        format!(
            "https://watch.example/rimz/?room={}",
            fixture.workspace.session_name
        )
    );
    assert!(
        String::from_utf8_lossy(&first.stderr).contains("broadcast is unauthenticated"),
        "{}",
        String::from_utf8_lossy(&first.stderr)
    );
    let daemon_path = fixture.env.rimz_home().join("web/web-ttyd-share.json");
    let allowlist_path = fixture.env.rimz_home().join("web/web-share.json");
    let first_daemon: serde_json::Value =
        serde_json::from_slice(&std::fs::read(&daemon_path).expect("first share record"))
            .expect("first share JSON");
    assert_eq!(first_daemon["launch_context_scrubbed"], true);
    assert!(
        first_daemon["index_key"]
            .as_str()
            .is_some_and(|key| !key.is_empty()),
        "{first_daemon}"
    );

    let second_share = fixture
        .command_with_sessions(&sessions)
        .args(["--mux", "tmux", "web", "share", "--session"])
        .arg(&second.session_name)
        .args(["--print", "--json"])
        .bounded_output()
        .expect("share second room");
    assert_success(&second_share, "share second room");
    let reused_daemon: serde_json::Value =
        serde_json::from_slice(&std::fs::read(&daemon_path).expect("reused share record"))
            .expect("reused share JSON");
    assert_eq!(first_daemon["pid"], reused_daemon["pid"]);
    let allowlist: serde_json::Value =
        serde_json::from_slice(&std::fs::read(&allowlist_path).expect("broadcast allowlist"))
            .expect("allowlist JSON");
    let mut expected_sessions = vec![
        fixture.workspace.session_name.clone(),
        second.session_name.clone(),
    ];
    expected_sessions.sort();
    assert_eq!(
        allowlist["sessions"],
        serde_json::to_value(expected_sessions).expect("expected sessions JSON")
    );
    let log = std::fs::read_to_string(&fixture.ttyd_log).expect("broadcast ttyd log");
    let share_argv = log
        .lines()
        .find(|line| line.contains("\tweb\texec\t--share"))
        .expect("broadcast daemon argv");
    assert!(
        !share_argv.split('\t').any(|arg| arg == "-W"),
        "{share_argv}"
    );
    assert!(
        !share_argv.split('\t').any(|arg| arg == "-c"),
        "{share_argv}"
    );

    let status = fixture
        .command_with_sessions(&sessions)
        .args(["web", "status", "--json"])
        .bounded_output()
        .expect("broadcast status");
    let status = success_json(&status, "broadcast status");
    assert_eq!(status["broadcast"]["online"], true);
    assert_eq!(status["broadcast"]["port"], fixture.share_port);
    assert_eq!(status["broadcast"]["sessions"], allowlist["sessions"]);

    let attach = fixture
        .command_with_sessions(&sessions)
        .args(["--mux", "tmux", "web", "exec", "--share"])
        .arg(&fixture.workspace.session_name)
        .bounded_output()
        .expect("run read-only attach shim");
    assert_success(&attach, "read-only attach shim");
    assert_eq!(
        String::from_utf8_lossy(&attach.stdout),
        format!(
            "\x1b]7717;rimz-session={}\x07\x1b]7717;rimz-name=project\x07",
            fixture.workspace.session_name
        )
    );
    let tmux_log = std::fs::read_to_string(&fixture.tmux_log).expect("tmux attach log");
    assert!(
        tmux_log.contains(&format!(
            "attach -t {} -r -f ignore-size",
            fixture.workspace.session_name
        )),
        "{tmux_log}"
    );

    let unshare_first = fixture
        .command_with_sessions(&sessions)
        .args(["web", "unshare", "--session"])
        .arg(&fixture.workspace.session_name)
        .bounded_output()
        .expect("unshare first room");
    assert_success(&unshare_first, "unshare first room");
    assert_eq!(
        String::from_utf8_lossy(&unshare_first.stdout),
        format!(
            "stopped sharing `{}`; viewers of 1 other shared room were disconnected and will reconnect\n",
            fixture.workspace.session_name
        )
    );
    let restarted_daemon: serde_json::Value =
        serde_json::from_slice(&std::fs::read(&daemon_path).expect("restarted share record"))
            .expect("restarted share JSON");
    assert_ne!(reused_daemon["pid"], restarted_daemon["pid"]);

    let refused = fixture
        .command_with_sessions(&sessions)
        .args(["--mux", "tmux", "web", "exec", "--share"])
        .arg(&fixture.workspace.session_name)
        .bounded_output()
        .expect("refuse unshared room");
    assert!(!refused.status.success());
    let refused = String::from_utf8_lossy(&refused.stderr);
    assert!(refused.contains("this room is not shared"), "{refused}");
    assert!(!refused.contains("Live RimZ sessions"), "{refused}");
    assert!(!refused.contains(&second.session_name), "{refused}");

    let unshare_second = fixture
        .command_with_sessions(&sessions)
        .args(["web", "unshare", "--session"])
        .arg(&second.session_name)
        .bounded_output()
        .expect("unshare second room");
    assert_success(&unshare_second, "unshare second room");
    assert!(!daemon_path.exists(), "last unshare stops broadcast daemon");
    let empty: serde_json::Value =
        serde_json::from_slice(&std::fs::read(&allowlist_path).expect("empty allowlist"))
            .expect("empty allowlist JSON");
    assert_eq!(empty["sessions"], serde_json::json!([]));
}

#[cfg(unix)]
#[test]
fn broadcast_revocation_stops_old_daemon_before_replacement_validation() {
    let _guard = daemon_test_guard();
    let mut fixture = WebFixture::new("ttyd-broadcast-revocation.log");
    fixture
        .room
        .allow_no_trigger("broadcast sharing uses existing rooms without starting a sidebar");
    let second_root = fixture.env.project_root.join("broadcast-revocation-second");
    std::fs::create_dir_all(&second_root).expect("mkdir second room");
    fixture.env.record(&second_root);
    let second = fixture.env.resolve_workspace(&second_root);
    let sessions = format!(
        "{}\\n{}",
        fixture.workspace.session_name, second.session_name
    );
    for session in [&fixture.workspace.session_name, &second.session_name] {
        let share = fixture
            .command_with_sessions(&sessions)
            .args(["--mux", "tmux", "web", "share", "--session"])
            .arg(session)
            .bounded_output()
            .expect("share room");
        assert_success(&share, "share room");
    }

    let daemon_path = fixture.env.rimz_home().join("web/web-ttyd-share.json");
    let daemon: serde_json::Value =
        serde_json::from_slice(&std::fs::read(&daemon_path).expect("broadcast daemon record"))
            .expect("broadcast daemon JSON");
    let old_pid = daemon["pid"].as_u64().expect("broadcast daemon pid") as u32;
    write_machine_config(&fixture.env, "[web]\ninterface = \"invalid\"\n");

    let unshare = fixture
        .command_with_sessions(&sessions)
        .args(["web", "unshare", "--session"])
        .arg(&fixture.workspace.session_name)
        .bounded_output()
        .expect("unshare room with invalid replacement config");
    assert!(!unshare.status.success());
    assert!(
        !daemon_path.exists(),
        "old broadcast daemon record survived"
    );
    assert!(
        !rimz::proc::list_processes()
            .iter()
            .any(|process| process.pid == old_pid),
        "old broadcast daemon survived failed replacement"
    );
    let allowlist: serde_json::Value = serde_json::from_slice(
        &std::fs::read(fixture.env.rimz_home().join("web/web-share.json"))
            .expect("broadcast allowlist"),
    )
    .expect("broadcast allowlist JSON");
    assert_eq!(
        allowlist["sessions"],
        serde_json::json!([second.session_name])
    );
}

#[cfg(unix)]
#[test]
fn web_stop_stops_writable_and_broadcast_daemons() {
    let _guard = daemon_test_guard();
    let mut fixture = WebFixture::new("ttyd-stop-both.log");
    fixture
        .room
        .allow_no_trigger("broadcast sharing uses existing rooms without starting a sidebar");
    write_machine_config(
        &fixture.env,
        &format!(
            "[web]\nport = {}\nshare_port = {}\nstyle_client = false\n",
            fixture.web_port, fixture.share_port
        ),
    );
    assert_success(
        &fixture
            .command()
            .args(["web", "start"])
            .bounded_output()
            .expect("start writable daemon"),
        "start writable daemon",
    );
    assert_success(
        &fixture
            .command()
            .args(["--mux", "tmux", "web", "share", "--session"])
            .arg(&fixture.workspace.session_name)
            .args(["--print"])
            .bounded_output()
            .expect("start broadcast daemon"),
        "start broadcast daemon",
    );

    let stop = fixture
        .command()
        .args(["web", "stop"])
        .bounded_output()
        .expect("stop both daemons");
    assert_success(&stop, "stop both daemons");
    assert_eq!(
        String::from_utf8_lossy(&stop.stdout),
        "stopped the writable daemon and the broadcast daemon; the share list is kept\n"
    );
    assert!(!fixture.env.rimz_home().join("web/web-ttyd.json").exists());
    assert!(
        !fixture
            .env
            .rimz_home()
            .join("web/web-ttyd-share.json")
            .exists()
    );
}

#[cfg(unix)]
#[test]
fn basic_open_prints_a_password_pointer_and_status_has_two_daemon_blocks() {
    let _guard = daemon_test_guard();
    let fixture = WebFixture::new("ttyd-human-open.log");
    let open = fixture
        .command()
        .args(["--mux", "tmux", "web", "open", "--session"])
        .arg(&fixture.workspace.session_name)
        .arg("--print")
        .bounded_output()
        .expect("open");
    assert_success(&open, "open");
    assert_eq!(String::from_utf8_lossy(&open.stdout).lines().count(), 1);
    assert!(
        String::from_utf8_lossy(&open.stderr)
            .contains("rimz: sign in as user rimz; password: rimz web token show rimz")
    );
    let store: serde_json::Value = serde_json::from_slice(
        &std::fs::read(fixture.env.rimz_home().join("web/web-tokens.json")).expect("store"),
    )
    .expect("JSON");
    let json = fixture
        .command()
        .args(["--mux", "tmux", "web", "open", "--session"])
        .arg(&fixture.workspace.session_name)
        .arg("--json")
        .bounded_output()
        .expect("JSON open");
    let payload = success_json(&json, "JSON open");
    assert_eq!(payload["version"], "rimz.web.v2");
    assert_eq!(payload["credential"], store["upstream"]);
    let record: serde_json::Value = serde_json::from_slice(
        &std::fs::read(fixture.env.rimz_home().join("web/web-ttyd.json")).expect("record"),
    )
    .expect("JSON");
    assert_eq!(payload["tunnel_port"], record["gate"]["upstream_port"]);
    for secret in [&store["tokens"][0]["secret"], &store["upstream"]["secret"]] {
        assert!(!String::from_utf8_lossy(&open.stderr).contains(secret.as_str().expect("secret")));
    }
    let show = fixture
        .command()
        .args(["web", "token", "show"])
        .bounded_output()
        .expect("default show");
    assert_success(&show, "default show");
    assert_eq!(
        String::from_utf8_lossy(&show.stdout),
        format!(
            "{}\n",
            store["tokens"][0]["secret"].as_str().expect("secret")
        )
    );
    let status = fixture
        .command()
        .args(["web", "status", "--json"])
        .bounded_output()
        .expect("status");
    let status = success_json(&status, "status");
    assert_eq!(status["version"], "rimz.web.status.v1");
    assert_eq!(status["writable"]["tokens"], serde_json::json!(["rimz"]));
    assert_eq!(
        status["writable"]["url"],
        format!("http://127.0.0.1:{}", fixture.web_port)
    );
    assert_eq!(
        status["broadcast"]["url"],
        format!("http://127.0.0.1:{}", fixture.share_port)
    );
    assert!(status["writable"]["gate_pid"].is_number());
    let human = fixture
        .command()
        .args(["web", "status"])
        .bounded_output()
        .expect("human status");
    assert_success(&human, "human status");
    let human = String::from_utf8_lossy(&human.stdout);
    assert_eq!(human.lines().count(), 4);
    assert!(
        human.contains("sign-in: tokens rimz (rimz web token show rimz)"),
        "{human}"
    );
    let stop = fixture
        .command()
        .args(["web", "stop"])
        .bounded_output()
        .expect("stop");
    assert_success(&stop, "stop");
}

#[cfg(unix)]
#[test]
fn sharing_a_stopped_room_names_the_start_command() {
    let mut fixture = WebFixture::new("ttyd-stopped-share.log");
    fixture.room.allow_no_trigger("stopped room must not start");
    let share = fixture
        .command_with_sessions("")
        .args(["--mux", "tmux", "web", "share", "--session"])
        .arg(&fixture.workspace.session_name)
        .arg("--print")
        .bounded_output()
        .expect("share");
    assert!(!share.status.success());
    assert!(String::from_utf8_lossy(&share.stderr).contains(&format!("{} is not running, and only a running room can be shared; start it with `rimz start`, then retry", fixture.workspace.session_name)), "{}", String::from_utf8_lossy(&share.stderr));
}

#[cfg(unix)]
fn browser_launch_case(shim: Option<&str>, ssh: bool) -> (Output, Option<String>) {
    let _guard = daemon_test_guard();
    let fixture = WebFixture::new("ttyd-browser-launch.log");
    let browser_log = fixture.env.project_root.join("browser.log");
    let opener = if cfg!(target_os = "macos") {
        "open"
    } else {
        "xdg-open"
    };
    if let Some(shim) = shim {
        use std::os::unix::fs::PermissionsExt as _;
        let path = fixture.bin_dir.join(opener);
        std::fs::write(&path, shim).expect("write browser shim");
        std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o755)).expect("chmod");
    }
    let mut command = fixture.command();
    command
        .env_remove("SSH_CONNECTION")
        .env_remove("SSH_TTY")
        .env_remove("DISPLAY")
        .env_remove("WAYLAND_DISPLAY")
        .env("RIMZ_TEST_BROWSER_LOG", &browser_log);
    if ssh {
        command.env("SSH_CONNECTION", "192.0.2.1 1234 192.0.2.2 22");
    }
    let output = command
        .args(["--mux", "tmux", "web", "open", "--session"])
        .arg(&fixture.workspace.session_name)
        .bounded_output()
        .expect("open");
    let stop = fixture
        .command()
        .args(["web", "stop"])
        .bounded_output()
        .expect("stop");
    assert_success(&stop, "stop");
    if shim.is_some_and(|shim| shim.starts_with("#!/bin/sh")) && !ssh {
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(3);
        while !browser_log.exists() && std::time::Instant::now() < deadline {
            std::thread::sleep(std::time::Duration::from_millis(10));
        }
    }
    (output, std::fs::read_to_string(browser_log).ok())
}

#[cfg(unix)]
#[test]
fn browser_launch_reports_the_opener_and_passes_the_url() {
    let (output, log) = browser_launch_case(
        Some("#!/bin/sh\nprintf '%s\\n' \"$1\" > \"$RIMZ_TEST_BROWSER_LOG\"\n"),
        false,
    );
    assert_success(&output, "open with browser");
    let opener = if cfg!(target_os = "macos") {
        "open"
    } else {
        "xdg-open"
    };
    assert!(String::from_utf8_lossy(&output.stderr).contains(&format!("rimz: launched {opener}")));
    assert_eq!(
        log.expect("browser log"),
        String::from_utf8_lossy(&output.stdout)
    );
}

#[cfg(unix)]
#[test]
fn browser_launch_skips_ssh_without_a_display() {
    let (output, log) = browser_launch_case(
        Some("#!/bin/sh\nprintf '%s\\n' \"$1\" > \"$RIMZ_TEST_BROWSER_LOG\"\n"),
        true,
    );
    assert_success(&output, "open over SSH");
    assert!(String::from_utf8_lossy(&output.stderr).contains(
        "no browser launched (this is an SSH session with no display); open the URL above"
    ));
    assert!(log.is_none());
}

#[cfg(unix)]
#[test]
fn browser_launch_reports_a_missing_opener() {
    let (output, _) = browser_launch_case(None, false);
    assert_success(&output, "open without browser");
    assert!(
        String::from_utf8_lossy(&output.stderr).contains("is not installed); open the URL above")
    );
}

#[cfg(unix)]
#[test]
fn browser_launch_reports_a_spawn_failure() {
    let (output, _) = browser_launch_case(Some("#!/missing-rimz-test-interpreter\n"), false);
    assert_success(&output, "open with broken opener");
    assert!(String::from_utf8_lossy(&output.stderr).contains("failed to start:"));
}

#[test]
fn invalid_token_names_report_the_username_rule() {
    let mut fixture = WebFixture::new("ttyd-read-only-token.log");
    fixture
        .room
        .allow_no_trigger("invalid token arguments refuse before room birth");
    for name in ["-alice", ".alice", "_alice", "bad:name"] {
        let output = fixture
            .command()
            .args(["web", "token", "create", "--", name])
            .bounded_output()
            .expect("reject read-only token");

        assert!(!output.status.success());
        assert!(
            String::from_utf8_lossy(&output.stderr)
                .contains("1-64 characters of [A-Za-z0-9._-], starting with a letter or digit"),
            "{}",
            String::from_utf8_lossy(&output.stderr)
        );
    }
}

#[cfg(unix)]
#[test]
fn trusted_header_open_uses_a_token_auth_and_migrates_stale_records() {
    let _guard = daemon_test_guard();
    let fixture = WebFixture::new("ttyd-trusted-header.log");
    write_machine_config(
        &fixture.env,
        &format!(
            "[web]\nport = {}\nauth_header = \"X-Authentik-Username\"\nauth_users = [\"alice\"]\nstyle_client = false\n",
            fixture.web_port
        ),
    );

    let human = fixture
        .command()
        .args(["--mux", "tmux", "web", "open", "--session"])
        .arg(&fixture.workspace.session_name)
        .args(["--print"])
        .bounded_output()
        .expect("open trusted-header daemon");
    assert_success(&human, "trusted-header web open");
    let stderr = String::from_utf8_lossy(&human.stderr);
    assert!(
        stderr.contains("rimz: sign in through your reverse proxy (header X-Authentik-Username)"),
        "{stderr}"
    );
    assert!(!stderr.contains("password"), "{stderr}");

    let json = fixture
        .command()
        .args(["--mux", "tmux", "web", "open", "--session"])
        .arg(&fixture.workspace.session_name)
        .args(["--print", "--json"])
        .bounded_output()
        .expect("inspect trusted-header daemon");
    let payload = success_json(&json, "trusted-header JSON open");
    assert_eq!(payload["auth"]["mode"], "trusted_header");
    assert_eq!(payload["auth"]["header"], "X-Authentik-Username");
    assert_eq!(payload["credential"]["username"], "rimz-upstream");
    assert!(
        fixture.env.rimz_home().join("web/web-tokens.json").exists(),
        "trusted-header mode did not mint its upstream credential"
    );

    let daemon_path = fixture.env.rimz_home().join("web/web-ttyd.json");
    let mut record: serde_json::Value =
        serde_json::from_slice(&std::fs::read(&daemon_path).expect("trusted-header daemon record"))
            .expect("trusted-header daemon JSON");
    assert_eq!(record["token_auth"], true);
    assert_eq!(record["launch_context_scrubbed"], true);
    let initial_pid = record["pid"].as_u64().expect("initial ttyd pid");
    let gate_pid = record["gate"]["pid"].as_u64().expect("gate pid") as u32;
    let upstream_port = record["gate"]["upstream_port"]
        .as_u64()
        .expect("upstream port");
    assert_ne!(upstream_port, u64::from(fixture.web_port));
    assert_eq!(payload["tunnel_port"], upstream_port);
    let gate_process = rimz::proc::list_processes()
        .into_iter()
        .find(|process| process.pid == gate_pid)
        .expect("live trusted-header gate");
    assert!(
        gate_process
            .cmdline
            .contains("--auth-header X-Authentik-Username"),
        "{}",
        gate_process.cmdline
    );
    assert!(
        gate_process.cmdline.contains("--auth-user alice"),
        "{}",
        gate_process.cmdline
    );

    let log = std::fs::read_to_string(&fixture.ttyd_log).expect("read trusted-header log");
    let daemon_argv = log
        .lines()
        .find(|line| line.contains("\tweb\texec"))
        .expect("trusted-header daemon argv");
    assert!(
        daemon_argv.contains("\t-c\trimz-upstream:"),
        "{daemon_argv}"
    );
    assert!(!daemon_argv.contains("\t-H\t"), "{daemon_argv}");

    record
        .as_object_mut()
        .expect("daemon object")
        .remove("token_auth");
    record
        .as_object_mut()
        .expect("daemon object")
        .remove("launch_context_scrubbed");
    std::fs::write(
        &daemon_path,
        serde_json::to_vec(&record).expect("serialize stale record"),
    )
    .expect("write stale daemon record");
    let migrate = fixture
        .command()
        .args(["web", "start"])
        .bounded_output()
        .expect("migrate stale trusted-header record");
    assert_success(&migrate, "stale trusted-header migration");
    let migrated: serde_json::Value =
        serde_json::from_slice(&std::fs::read(&daemon_path).expect("migrated daemon record"))
            .expect("migrated daemon JSON");
    assert_ne!(migrated["pid"], initial_pid, "stale record reused ttyd");
    assert_eq!(migrated["token_auth"], true);
    assert_eq!(migrated["launch_context_scrubbed"], true);

    let token = fixture
        .command()
        .args(["web", "token", "create", "alice"])
        .bounded_output()
        .expect("rotate trusted-header credential");
    assert_success(&token, "trusted-header credential rotation");
    let stderr = String::from_utf8_lossy(&token.stderr);
    assert!(stderr.contains("rimz: token alice: password "), "{stderr}");
    assert!(
        String::from_utf8_lossy(&token.stdout)
            .contains("created token alice and restarted the writable daemon")
    );

    let before: serde_json::Value =
        serde_json::from_slice(&std::fs::read(&daemon_path).expect("trusted-header daemon record"))
            .expect("trusted-header daemon JSON");
    write_machine_config(
        &fixture.env,
        &format!("[web]\nport = {}\nstyle_client = false\n", fixture.web_port),
    );
    let basic = fixture
        .command()
        .args(["--mux", "tmux", "web", "open", "--session"])
        .arg(&fixture.workspace.session_name)
        .args(["--print", "--json"])
        .bounded_output()
        .expect("restart daemon in Basic-Auth mode");
    let payload = success_json(&basic, "Basic-Auth restart");
    assert_eq!(payload["auth"]["mode"], "basic");
    assert_eq!(payload["credential"]["username"], "rimz-upstream");
    let after: serde_json::Value =
        serde_json::from_slice(&std::fs::read(&daemon_path).expect("Basic daemon record"))
            .expect("Basic daemon JSON");
    assert_ne!(before["pid"], after["pid"], "auth drift reused the daemon");

    let stop = fixture
        .command()
        .args(["web", "stop"])
        .bounded_output()
        .expect("stop restarted daemon");
    assert_success(&stop, "stop restarted daemon");
}

#[cfg(unix)]
#[test]
fn legacy_web_credential_is_adopted_without_changing_the_password() {
    let mut fixture = WebFixture::new("ttyd-adoption.log");
    fixture.room.allow_no_trigger("offline token read");
    let legacy = fixture.env.rimz_home().join("web/web-ttyd-credential.json");
    std::fs::create_dir_all(legacy.parent().expect("web directory")).expect("mkdir");
    std::fs::write(
        &legacy,
        r#"{"name":"rimz","created_at":"2024-01-01T00:00:00Z","secret":"saved-password"}"#,
    )
    .expect("legacy credential");
    let list = fixture
        .command()
        .args(["web", "token", "list"])
        .bounded_output()
        .expect("list");
    assert_success(&list, "read legacy token");
    assert!(
        !legacy.exists(),
        "adoption removes the legacy file after publishing the store"
    );
    let store_path = fixture.env.rimz_home().join("web/web-tokens.json");
    let store: serde_json::Value =
        serde_json::from_slice(&std::fs::read(&store_path).expect("store")).expect("JSON");
    assert_eq!(store["tokens"][0]["name"], "rimz");
    assert_eq!(store["tokens"][0]["secret"], "saved-password");
    assert_eq!(store["upstream"]["username"], "rimz-upstream");
    assert_ne!(store["upstream"]["secret"], "saved-password");
    use std::os::unix::fs::PermissionsExt as _;
    assert_eq!(
        std::fs::metadata(store_path)
            .expect("metadata")
            .permissions()
            .mode()
            & 0o777,
        0o600
    );
}

#[cfg(unix)]
#[test]
fn empty_token_store_is_reseeded_when_ensuring_an_online_daemon() {
    let _guard = daemon_test_guard();
    let mut fixture = WebFixture::new("ttyd-empty-tokens.log");
    fixture.room.allow_no_trigger("daemon lifecycle only");
    let start = fixture
        .command()
        .args(["web", "start"])
        .bounded_output()
        .expect("start");
    assert_success(&start, "start");
    let store_path = fixture.env.rimz_home().join("web/web-tokens.json");
    let mut store: serde_json::Value =
        serde_json::from_slice(&std::fs::read(&store_path).expect("store")).expect("JSON");
    store["tokens"] = serde_json::json!([]);
    std::fs::write(&store_path, serde_json::to_vec(&store).expect("JSON")).expect("empty store");
    let ensure = fixture
        .command()
        .args(["web", "start"])
        .bounded_output()
        .expect("ensure");
    assert_success(&ensure, "ensure with empty tokens");
    let saved: serde_json::Value =
        serde_json::from_slice(&std::fs::read(&store_path).expect("store")).expect("JSON");
    assert_eq!(
        saved["tokens"][0]["name"], "rimz",
        "ensure must mint a default token even when a daemon is already online"
    );
    assert_eq!(
        saved["upstream"], store["upstream"],
        "upstream credential is stable"
    );
    let stop = fixture
        .command()
        .args(["web", "stop"])
        .bounded_output()
        .expect("stop");
    assert_success(&stop, "stop");
}

#[cfg(unix)]
#[test]
fn no_start_with_empty_token_store_succeeds_and_names_token_create() {
    let _guard = daemon_test_guard();
    let mut fixture = WebFixture::new("ttyd-no-start-empty-tokens.log");
    fixture
        .room
        .allow_no_trigger("no-start open on an existing live room");
    let start = fixture
        .command()
        .args(["web", "start"])
        .bounded_output()
        .expect("start");
    assert_success(&start, "start");

    let store_path = fixture.env.rimz_home().join("web/web-tokens.json");
    let mut store: serde_json::Value =
        serde_json::from_slice(&std::fs::read(&store_path).expect("store")).expect("JSON");
    store["tokens"] = serde_json::json!([]);
    std::fs::write(&store_path, serde_json::to_vec(&store).expect("JSON")).expect("empty store");

    let open = fixture
        .command()
        .args(["--mux", "tmux", "web", "open", "--session"])
        .arg(&fixture.workspace.session_name)
        .args(["--no-start", "--print"])
        .bounded_output()
        .expect("open --no-start with empty token store");
    assert_success(&open, "open --no-start with empty token store");
    assert_eq!(
        String::from_utf8_lossy(&open.stdout),
        format!(
            "http://127.0.0.1:{}/?room={}\n",
            fixture.web_port, fixture.workspace.session_name
        )
    );
    let stderr = String::from_utf8_lossy(&open.stderr);
    assert!(
        stderr.contains("rimz: no sign-in tokens exist; run rimz web token create <name>"),
        "{stderr}"
    );
    assert!(!stderr.contains("sign in as one of"), "{stderr}");

    let open_json = fixture
        .command()
        .args(["--mux", "tmux", "web", "open", "--session"])
        .arg(&fixture.workspace.session_name)
        .args(["--no-start", "--json"])
        .bounded_output()
        .expect("open --no-start --json with empty token store");
    let payload = success_json(&open_json, "open --no-start --json");
    assert_eq!(payload["version"], "rimz.web.v2");
    assert_eq!(payload["credential"], store["upstream"]);

    let saved: serde_json::Value =
        serde_json::from_slice(&std::fs::read(&store_path).expect("store")).expect("JSON");
    assert_eq!(
        saved["tokens"],
        serde_json::json!([]),
        "--no-start must not reseed the token store"
    );

    std::fs::remove_file(&store_path).expect("remove token store");
    let missing = fixture
        .command()
        .args(["--mux", "tmux", "web", "open", "--session"])
        .arg(&fixture.workspace.session_name)
        .args(["--no-start", "--print"])
        .bounded_output()
        .expect("open --no-start without token store");
    assert!(!missing.status.success());
    assert!(
        String::from_utf8_lossy(&missing.stderr).contains("the browser token store is missing"),
        "{}",
        String::from_utf8_lossy(&missing.stderr)
    );

    let stop = fixture
        .command()
        .args(["web", "stop"])
        .bounded_output()
        .expect("stop");
    assert_success(&stop, "stop");
}

#[cfg(unix)]
#[test]
fn basic_daemon_uses_a_private_upstream_and_authenticates_at_the_gate() {
    use base64::Engine as _;

    let _guard = daemon_test_guard();
    let mut fixture = WebFixture::new("ttyd-basic-gate.log");
    fixture.room.allow_no_trigger("daemon lifecycle only");
    let start = fixture
        .command()
        .args(["web", "start"])
        .bounded_output()
        .expect("start");
    assert_success(&start, "start basic daemon");
    let record: serde_json::Value = serde_json::from_slice(
        &std::fs::read(fixture.env.rimz_home().join("web/web-ttyd.json")).expect("record"),
    )
    .expect("record JSON");
    assert!(
        record["gate"].is_object(),
        "Basic mode must run the public gate"
    );
    let store: serde_json::Value = serde_json::from_slice(
        &std::fs::read(fixture.env.rimz_home().join("web/web-tokens.json")).expect("token store"),
    )
    .expect("store JSON");
    assert_eq!(store["version"], "rimz.web.tokens.v1");
    assert_eq!(store["upstream"]["username"], "rimz-upstream");
    assert_eq!(store["tokens"][0]["name"], "rimz");
    assert_ne!(store["tokens"][0]["secret"], store["upstream"]["secret"]);
    let password = store["tokens"][0]["secret"].as_str().expect("password");
    let valid = base64::engine::general_purpose::STANDARD.encode(format!("rimz:{password}"));
    for (header, status) in [
        (String::new(), "401 Unauthorized"),
        (
            "Authorization: Basic cmltejpiYWQ=\r\n".to_owned(),
            "401 Unauthorized",
        ),
        (format!("Authorization: Basic {valid}\r\n"), "200 OK"),
    ] {
        let mut stream =
            std::net::TcpStream::connect(("127.0.0.1", fixture.web_port)).expect("connect");
        stream
            .set_read_timeout(Some(std::time::Duration::from_secs(5)))
            .expect("timeout");
        write!(
            stream,
            "GET / HTTP/1.1\r\nHost: localhost\r\n{header}Connection: close\r\n\r\n"
        )
        .expect("request");
        let mut response = String::new();
        stream.read_to_string(&mut response).expect("response");
        assert!(
            response.starts_with(&format!("HTTP/1.1 {status}")),
            "{response}"
        );
        if status == "401 Unauthorized" {
            assert!(
                response.contains("WWW-Authenticate: Basic realm=\"RimZ\""),
                "{response}"
            );
        }
    }
    let stop = fixture
        .command()
        .args(["web", "stop"])
        .bounded_output()
        .expect("stop");
    assert_success(&stop, "stop basic daemon");
}

#[cfg(unix)]
#[test]
fn trusted_proxy_gate_forwards_loopback_and_stops_both_processes() {
    use base64::Engine as _;
    let _guard = daemon_test_guard();
    let mut fixture = WebFixture::new("ttyd-trusted-proxy.log");
    fixture
        .room
        .allow_no_trigger("shared daemon lifecycle does not start a room");
    write_machine_config(
        &fixture.env,
        &format!(
            "[web]\nport = {}\ntrusted_proxies = [\"192.0.2.0/24\"]\nstyle_client = false\n",
            fixture.web_port
        ),
    );

    let start = fixture
        .command()
        .args(["web", "start"])
        .bounded_output()
        .expect("start trusted-proxy gate");
    assert_success(&start, "trusted-proxy gate start");

    let daemon_path = fixture.env.rimz_home().join("web/web-ttyd.json");
    let record: serde_json::Value =
        serde_json::from_slice(&std::fs::read(&daemon_path).expect("gated daemon record"))
            .expect("gated daemon JSON");
    let ttyd_pid = record["pid"].as_u64().expect("ttyd pid") as u32;
    let gate_pid = record["gate"]["pid"].as_u64().expect("gate pid") as u32;
    let upstream_port = record["gate"]["upstream_port"]
        .as_u64()
        .expect("upstream port") as u16;
    assert_ne!(upstream_port, fixture.web_port);

    let url = fixture
        .command()
        .args(["--mux", "tmux", "web", "url", "--session"])
        .arg(&fixture.workspace.session_name)
        .arg("--json")
        .bounded_output()
        .expect("inspect gated web payload");
    let payload = success_json(&url, "gated web payload");
    assert_eq!(payload["port"], fixture.web_port);
    assert_eq!(payload["tunnel_port"], upstream_port);
    assert_eq!(payload["version"], "rimz.web.url.v1");
    assert!(payload.get("credential").is_none());

    let log = std::fs::read_to_string(&fixture.ttyd_log).expect("read gated ttyd log");
    let daemon_argv = log
        .lines()
        .find(|line| line.contains("\tweb\texec"))
        .expect("gated daemon argv");
    assert!(daemon_argv.contains("\t-i\t127.0.0.1\t"), "{daemon_argv}");
    assert!(
        daemon_argv.contains(&format!("\t-p\t{upstream_port}\t")),
        "{daemon_argv}"
    );

    let mut stream = std::net::TcpStream::connect(("127.0.0.1", fixture.web_port))
        .expect("connect through gate");
    let store: serde_json::Value = serde_json::from_slice(
        &std::fs::read(fixture.env.rimz_home().join("web/web-tokens.json")).expect("token store"),
    )
    .expect("JSON");
    let credential = base64::engine::general_purpose::STANDARD.encode(format!(
        "rimz:{}",
        store["tokens"][0]["secret"].as_str().expect("token")
    ));
    stream
        .write_all(format!("GET / HTTP/1.1\r\nHost: localhost\r\nAuthorization: Basic {credential}\r\nConnection: close\r\n\r\n").as_bytes())
        .expect("write through gate");
    let mut response = String::new();
    stream
        .read_to_string(&mut response)
        .expect("read through gate");
    assert!(response.starts_with("HTTP/1.1 200 OK"), "{response:?}");

    let stop = fixture
        .command()
        .args(["web", "stop"])
        .bounded_output()
        .expect("stop gated daemon");
    assert_success(&stop, "stop gated daemon");
    let live = rimz::proc::list_processes();
    assert!(!live.iter().any(|process| process.pid == ttyd_pid));
    assert!(!live.iter().any(|process| process.pid == gate_pid));
}

#[cfg(unix)]
#[test]
fn stale_gated_daemon_terminates_its_surviving_gate_and_can_restart() {
    use nix::sys::signal::{Signal, kill};
    use nix::unistd::Pid;

    let _guard = daemon_test_guard();
    let mut fixture = WebFixture::new("ttyd-stale-gate.log");
    fixture
        .room
        .allow_no_trigger("shared daemon lifecycle does not start a room");
    write_machine_config(
        &fixture.env,
        &format!(
            "[web]\nport = {}\ntrusted_proxies = [\"192.0.2.0/24\"]\nstyle_client = false\n",
            fixture.web_port
        ),
    );
    let start = fixture
        .command()
        .args(["web", "start"])
        .bounded_output()
        .expect("start gated daemon");
    assert_success(&start, "initial gated daemon start");

    let daemon_path = fixture.env.rimz_home().join("web/web-ttyd.json");
    let record: serde_json::Value =
        serde_json::from_slice(&std::fs::read(&daemon_path).expect("gated daemon record"))
            .expect("gated daemon JSON");
    let ttyd_pid = record["pid"].as_u64().expect("ttyd pid") as u32;
    let gate_pid = record["gate"]["pid"].as_u64().expect("gate pid") as u32;
    kill(
        Pid::from_raw(i32::try_from(ttyd_pid).expect("test pid fits i32")),
        Signal::SIGKILL,
    )
    .expect("kill ttyd fixture");
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(2);
    while rimz::proc::list_processes()
        .iter()
        .any(|process| process.pid == ttyd_pid)
        && std::time::Instant::now() < deadline
    {
        std::thread::sleep(std::time::Duration::from_millis(10));
    }
    assert!(
        !rimz::proc::list_processes()
            .iter()
            .any(|process| process.pid == ttyd_pid),
        "killed ttyd fixture remained live"
    );

    let status = fixture
        .command()
        .args(["web", "status", "--json"])
        .bounded_output()
        .expect("reconcile stale gated daemon");
    let status = success_json(&status, "stale gated daemon status");
    assert_eq!(status["writable"]["online"], false);
    assert!(!daemon_path.exists(), "stale daemon record survived");
    assert!(
        !rimz::proc::list_processes()
            .iter()
            .any(|process| process.pid == gate_pid),
        "gate survived stale-record reconciliation"
    );

    let restart = fixture
        .command()
        .args(["web", "start"])
        .bounded_output()
        .expect("restart after partial daemon death");
    assert_success(&restart, "restart after partial daemon death");
    let stop = fixture
        .command()
        .args(["web", "stop"])
        .bounded_output()
        .expect("stop recovered gated daemon");
    assert_success(&stop, "stop recovered gated daemon");
}

#[cfg(unix)]
#[test]
fn markerless_stock_index_keeps_daemon_pixel_incapable() {
    let _guard = daemon_test_guard();
    let fixture = WebFixture::new("ttyd-markerless.log");
    let open = fixture
        .command()
        .env(
            "RIMZ_TEST_TTYD_INDEX",
            "<html><body>markerless</body></html>",
        )
        .args(["--mux", "tmux", "web", "open", "--session"])
        .arg(&fixture.workspace.session_name)
        .args(["--print", "--json"])
        .bounded_output()
        .expect("open web with markerless stock page");
    success_json(&open, "markerless web open");

    let daemon: serde_json::Value = serde_json::from_slice(
        &std::fs::read(fixture.env.rimz_home().join("web/web-ttyd.json"))
            .expect("read markerless daemon record"),
    )
    .expect("parse markerless daemon record");
    assert!(daemon.get("pixel_protocol").is_none(), "{daemon}");
    assert!(daemon.get("index_key").is_none(), "{daemon}");
    let log = std::fs::read_to_string(&fixture.ttyd_log).expect("read markerless ttyd log");
    let daemon_argv = log
        .lines()
        .find(|line| line.contains("\tweb\texec"))
        .expect("markerless daemon argv");
    assert!(!daemon_argv.contains("\t-I\t"), "{daemon_argv}");

    let stop = fixture
        .command()
        .args(["web", "stop"])
        .bounded_output()
        .expect("stop markerless daemon");
    assert_success(&stop, "stop markerless daemon");
}

#[cfg(unix)]
#[test]
fn concurrent_start_calls_create_one_shared_daemon() {
    let _guard = daemon_test_guard();
    let mut fixture = WebFixture::new("ttyd-concurrent.log");
    fixture
        .room
        .allow_no_trigger("shared daemon lifecycle does not start a room");
    let mut first = fixture.command();
    first.args(["web", "start"]);
    let mut second = fixture.command();
    second.args(["web", "start"]);

    let (first, second) = std::thread::scope(|scope| {
        let first = scope.spawn(move || first.bounded_output().expect("first web start"));
        let second = scope.spawn(move || second.bounded_output().expect("second web start"));
        (
            first.join().expect("first start thread"),
            second.join().expect("second start thread"),
        )
    });
    assert_success(&first, "first concurrent start");
    assert_success(&second, "second concurrent start");

    let log = std::fs::read_to_string(&fixture.ttyd_log).expect("read ttyd log");
    assert_eq!(
        log.lines()
            .filter(|line| line.contains("\tweb\texec"))
            .count(),
        1,
        "concurrent starts must share one daemon: {log}"
    );

    let stop = fixture
        .command()
        .args(["web", "stop"])
        .bounded_output()
        .expect("stop concurrent daemon");
    assert_success(&stop, "stop concurrent daemon");
}

#[cfg(unix)]
#[test]
fn no_start_requires_an_online_daemon() {
    let fixture = WebFixture::new("ttyd-no-start.log");
    let output = fixture
        .command()
        .args(["--mux", "tmux", "web", "open", "--session"])
        .arg(&fixture.workspace.session_name)
        .args(["--print", "--no-start"])
        .bounded_output()
        .expect("open web without start");

    assert!(!output.status.success(), "offline ttyd should fail");
    assert!(String::from_utf8_lossy(&output.stderr).contains("writable browser daemon is offline"));
    assert!(!fixture.ttyd_log.exists(), "--no-start must not spawn ttyd");

    assert_success(
        &fixture
            .command()
            .args(["web", "start"])
            .bounded_output()
            .expect("start"),
        "start daemon",
    );
    let path = fixture.env.rimz_home().join("web/web-ttyd.json");
    let mut record: serde_json::Value =
        serde_json::from_slice(&std::fs::read(&path).expect("record")).expect("JSON");
    record.as_object_mut().expect("object").remove("token_auth");
    std::fs::write(&path, serde_json::to_vec(&record).expect("JSON")).expect("legacy record");
    let output = fixture
        .command()
        .args(["web", "open", "--session"])
        .arg(&fixture.workspace.session_name)
        .args(["--no-start", "--json"])
        .bounded_output()
        .expect("open legacy daemon");
    assert!(
        !output.status.success(),
        "--no-start must refuse a pre-token-auth daemon"
    );
    assert!(String::from_utf8_lossy(&output.stderr).contains("daemon is offline"));
}

#[cfg(unix)]
#[test]
fn stale_daemon_record_never_signals_a_reused_non_ttyd_pid() {
    let env = Env::new();
    let listener = std::net::TcpListener::bind(("127.0.0.1", 0)).expect("bind foreign listener");
    let port = listener
        .local_addr()
        .expect("foreign listener address")
        .port();
    let mut unrelated = Command::new("sleep")
        .arg("60")
        .spawn()
        .expect("spawn unrelated process");
    let state = env.rimz_home().join("web");
    std::fs::create_dir_all(&state).expect("mkdir web state");
    std::fs::write(
        state.join("web-ttyd.json"),
        serde_json::to_vec(&serde_json::json!({
            "pid": unrelated.id(),
            "port": port
        }))
        .expect("serialize stale daemon state"),
    )
    .expect("write stale daemon state");

    let stop = env
        .rimz()
        .args(["web", "stop"])
        .bounded_output()
        .expect("stop stale daemon record");
    assert_success(&stop, "discard stale daemon record");
    assert!(String::from_utf8_lossy(&stop.stdout).contains("no browser daemon was running"));
    assert!(
        unrelated
            .try_wait()
            .expect("query unrelated process")
            .is_none(),
        "stale daemon record signalled unrelated process"
    );
    unrelated.kill().expect("kill unrelated fixture");
    unrelated.wait().expect("reap unrelated fixture");
}

#[cfg(unix)]
#[test]
fn web_exec_rejects_unknown_session_and_lists_live_rimz_rooms() {
    let mut fixture = WebFixture::new("ttyd-exec-reject.log");
    fixture
        .room
        .allow_no_trigger("unknown session refuses before attach");
    let hostile = "not-a-rimz-room;--create";
    let output = fixture
        .command()
        .args(["--mux", "tmux", "web", "exec", hostile])
        .bounded_output()
        .expect("reject unknown web session");

    assert!(!output.status.success());
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(
        stderr.contains(&format!("session `{hostile}` is not a live RimZ room")),
        "{stderr}"
    );
    assert!(stderr.contains("Live RimZ sessions:"), "{stderr}");
    assert!(stderr.contains(&fixture.workspace.session_name), "{stderr}");
    let log = std::fs::read_to_string(&fixture.tmux_log).expect("read tmux trace");
    assert!(!log.lines().any(|line| line.contains("attach")), "{log}");
}

#[cfg(unix)]
#[test]
fn web_exec_after_separator_treats_flag_like_url_args_as_sessions() {
    let _guard = daemon_test_guard();
    let mut fixture = WebFixture::new("ttyd-exec-separator.log");
    fixture
        .room
        .allow_no_trigger("share and exec validation only");

    let start = fixture
        .command()
        .args(["web", "start"])
        .bounded_output()
        .expect("start writable daemon");
    assert_success(&start, "start writable daemon");

    let share = fixture
        .command()
        .args(["--mux", "tmux", "web", "share", "--session"])
        .arg(&fixture.workspace.session_name)
        .args(["--print"])
        .bounded_output()
        .expect("share room");
    assert_success(&share, "share room");

    let ttyd_log = std::fs::read_to_string(&fixture.ttyd_log).expect("read ttyd log");
    assert!(
        ttyd_log
            .lines()
            .any(|line| line.ends_with("\tweb\texec\t--")),
        "writable daemon argv must terminate options before ttyd -a args:\n{ttyd_log}"
    );
    assert!(
        ttyd_log
            .lines()
            .any(|line| line.ends_with("\tweb\texec\t--share\t--")),
        "broadcast daemon argv must terminate options before ttyd -a args:\n{ttyd_log}"
    );

    for injected in ["--help", "--share", "--mux"] {
        let writable = fixture
            .command()
            .args(["web", "exec", "--", injected])
            .bounded_output()
            .expect("run writable exec with flag-like arg");
        assert!(!writable.status.success(), "{injected} must fail");
        let stderr = String::from_utf8_lossy(&writable.stderr);
        assert!(
            stderr.contains(&format!("session `{injected}` is not a live RimZ room")),
            "{injected}: {stderr}"
        );
        assert!(
            !String::from_utf8_lossy(&writable.stdout).contains("Usage:"),
            "{injected} must not print help"
        );

        let broadcast = fixture
            .command()
            .args(["web", "exec", "--share", "--", injected])
            .bounded_output()
            .expect("run broadcast exec with flag-like arg");
        assert!(!broadcast.status.success(), "{injected} must fail");
        let stderr = String::from_utf8_lossy(&broadcast.stderr);
        assert!(
            stderr.contains("this room is not shared"),
            "{injected}: {stderr}"
        );
        assert!(
            !String::from_utf8_lossy(&broadcast.stdout).contains("Usage:"),
            "{injected} must not print help"
        );
    }

    let extra_args = fixture
        .command()
        .args(["web", "exec", "--share", "--", "--mux", "tmux"])
        .arg(&fixture.workspace.session_name)
        .bounded_output()
        .expect("run broadcast exec with multiple injected args");
    assert!(
        !extra_args.status.success(),
        "multiple injected args after -- must fail without parsing flags"
    );

    let tmux_log = std::fs::read_to_string(&fixture.tmux_log).unwrap_or_default();
    assert!(
        !tmux_log.lines().any(|line| line.contains("attach")),
        "rejected flag-like args must not attach:\n{tmux_log}"
    );

    let valid_share = fixture
        .command()
        .args(["web", "exec", "--share", "--"])
        .arg(&fixture.workspace.session_name)
        .bounded_output()
        .expect("run broadcast exec with valid shared room after --");
    assert_success(&valid_share, "broadcast exec after --");
    let tmux_log = std::fs::read_to_string(&fixture.tmux_log).expect("read tmux log");
    assert!(
        tmux_log.contains(&format!(
            "attach -t {} -r -f ignore-size",
            fixture.workspace.session_name
        )),
        "{tmux_log}"
    );

    let stop = fixture
        .command()
        .args(["web", "stop"])
        .bounded_output()
        .expect("stop daemons");
    assert_success(&stop, "stop daemons");
}

#[cfg(unix)]
#[test]
fn web_exec_rejects_known_stopped_session_before_attach() {
    let mut fixture = WebFixture::new("ttyd-exec-stopped.log");
    fixture
        .room
        .allow_no_trigger("stopped session refuses before attach");
    let stopped_root = fixture.env.project_root.join("stopped-room");
    std::fs::create_dir_all(&stopped_root).expect("mkdir stopped room");
    fixture.env.record(&stopped_root);
    let stopped = fixture.env.resolve_workspace(&stopped_root);
    let second_live_root = fixture.env.project_root.join("second-live-room");
    std::fs::create_dir_all(&second_live_root).expect("mkdir second live room");
    fixture.env.record(&second_live_root);
    let second_live = fixture.env.resolve_workspace(&second_live_root);
    let live_sessions = format!(
        "{}\\n{}",
        second_live.session_name, fixture.workspace.session_name
    );

    let output = fixture
        .command_with_sessions(&live_sessions)
        .args(["--mux", "tmux", "web", "exec"])
        .arg(&stopped.session_name)
        .bounded_output()
        .expect("reject stopped web session");

    assert!(!output.status.success());
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(
        stderr.contains(&format!(
            "session `{}` is not a live RimZ room",
            stopped.session_name
        )),
        "{stderr}"
    );
    assert!(stderr.contains(&fixture.workspace.session_name), "{stderr}");
    assert!(stderr.contains(&second_live.session_name), "{stderr}");
    assert!(
        !stderr.contains(&format!("  {} (", stopped.session_name)),
        "{stderr}"
    );
    let mut sorted = [
        fixture.workspace.session_name.as_str(),
        second_live.session_name.as_str(),
    ];
    sorted.sort_unstable();
    assert!(
        stderr.find(sorted[0]).expect("first live session")
            < stderr.find(sorted[1]).expect("second live session"),
        "{stderr}"
    );
    let log = std::fs::read_to_string(&fixture.tmux_log).expect("read tmux trace");
    assert!(!log.lines().any(|line| line.contains("attach")), "{log}");
}

#[cfg(unix)]
#[test]
fn custom_font_is_inlined_into_the_shared_client_index() {
    let _guard = daemon_test_guard();
    let fixture = WebFixture::new("ttyd-custom-font.log");
    let font = fixture.env.home_root.join("custom-font.woff2");
    std::fs::copy(
        Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/dummy-font.woff2"),
        &font,
    )
    .expect("copy dummy font under sandbox HOME");
    write_machine_config(
        &fixture.env,
        &format!(
            "[web]\nport = {}\nfont = \"RimZ Test Font\"\nfont_source = \"~/custom-font.woff2\"\n",
            fixture.web_port
        ),
    );

    let open = fixture
        .command()
        .args(["--mux", "tmux", "web", "open", "--session"])
        .arg(&fixture.workspace.session_name)
        .args(["--print", "--json"])
        .bounded_output()
        .expect("open web with custom font");
    success_json(&open, "custom-font web open");

    let log = std::fs::read_to_string(&fixture.ttyd_log).expect("read ttyd log");
    let daemon_argv = log
        .lines()
        .find(|line| line.contains("\tweb\texec"))
        .expect("shared daemon argv");
    assert!(
        daemon_argv.contains("\t-t\tfontFamily=RimZ Test Font,monospace"),
        "{daemon_argv}"
    );
    let args = daemon_argv.split('\t').collect::<Vec<_>>();
    let index = args
        .windows(2)
        .find(|pair| pair[0] == "-I")
        .map(|pair| PathBuf::from(pair[1]))
        .expect("generated -I path");
    let index = std::fs::read_to_string(index).expect("read generated ttyd index");
    assert!(index.contains("font-family:\"RimZ Test Font\""), "{index}");
    assert!(
        index.contains("data:font/woff2;base64,cmlteiBicm93c2VyIGZvbnQgZml4dHVyZQo="),
        "{index}"
    );

    let stop = fixture
        .command()
        .args(["web", "stop"])
        .bounded_output()
        .expect("stop custom-font daemon");
    assert_success(&stop, "stop custom-font daemon");
}

#[cfg(unix)]
#[test]
fn zellij_room_uses_the_same_shared_ttyd_daemon() {
    let _guard = daemon_test_guard();
    let env = Env::new();
    env.record(&env.project_root);
    let workspace = env.resolve_workspace(&env.project_root);
    let ttyd_log = env.project_root.join("ttyd-zellij.log");
    let zellij_log = env.project_root.join("zellij-web.log");
    let ttyd_bin = env.home_root.join("zellij-web-bin/ttyd");
    std::fs::create_dir_all(ttyd_bin.parent().expect("ttyd fixture parent"))
        .expect("mkdir ttyd fixture parent");
    std::os::unix::fs::symlink(ttyd_shim(), &ttyd_bin).expect("link named ttyd fixture");
    let web_port = available_loopback_port();
    write_machine_config(&env, &format!("[web]\nport = {web_port}\n"));
    crate::common::room::seed_sidebar_heartbeat(
        &env.runtime_paths(),
        rimz::MuxName::Zellij,
        &workspace.session_name,
        "live",
    );
    let output = env
        .rimz()
        .args(["--mux", "zellij", "web", "open", "--session"])
        .arg(&workspace.session_name)
        .args(["--print", "--json"])
        .env("RIMZ_TTYD_BIN", &ttyd_bin)
        .env("RIMZ_TEST_TTYD_LOG", &ttyd_log)
        .env("RIMZ_WEB_FONTS_OFFLINE", "1")
        .env("RIMZ_ZELLIJ_BIN", zellij_shim())
        .env("RIMZ_TEST_ZELLIJ_LOG", &zellij_log)
        .env(
            "RIMZ_TEST_ZELLIJ_LIST_SESSIONS",
            format!("{} [Created 0s ago]\n", workspace.session_name),
        )
        .env(
            "RIMZ_TEST_ZELLIJ_LIST_PANES",
            crate::common::room::MATERIALIZED_ROOM_PANES,
        )
        .bounded_output()
        .expect("open Zellij room through ttyd");
    let payload = success_json(&output, "Zellij ttyd web open");
    assert_eq!(payload["version"], "rimz.web.v2");
    assert_eq!(payload["session"], workspace.session_name);
    assert_eq!(
        payload["url"],
        format!(
            "http://127.0.0.1:{web_port}/?room={}",
            workspace.session_name
        )
    );

    let ttyd_log = std::fs::read_to_string(&ttyd_log).expect("read ttyd log");
    assert!(ttyd_log.lines().any(|line| line.contains("\tweb\texec")));
    let zellij_log = std::fs::read_to_string(&zellij_log).expect("read zellij log");
    assert!(!zellij_log.contains("share_session"), "{zellij_log}");
    assert!(!zellij_log.contains("web-sharing"), "{zellij_log}");

    let stop = env
        .rimz()
        .args(["web", "stop"])
        .bounded_output()
        .expect("stop shared daemon after Zellij open");
    assert_success(&stop, "stop shared daemon after Zellij open");
}

#[cfg(unix)]
#[test]
fn configured_port_owned_by_another_process_names_the_fix() {
    let env = Env::new();
    let listener = std::net::TcpListener::bind(("127.0.0.1", 0)).expect("reserve loopback port");
    let port = listener.local_addr().expect("listener address").port();
    write_machine_config(&env, &format!("[web]\nport = {port}\n"));
    let output = env
        .rimz()
        .args(["web", "start"])
        .env("RIMZ_TTYD_BIN", ttyd_shim())
        .env(
            "RIMZ_TEST_TTYD_LOG",
            env.project_root.join("foreign-port.log"),
        )
        .env("RIMZ_WEB_FONTS_OFFLINE", "1")
        .bounded_output()
        .expect("start shared daemon on occupied port");

    assert!(!output.status.success(), "occupied port should fail");
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(
        stderr.contains(&format!("[web] port {port} is already in use")),
        "{stderr}"
    );
    assert!(stderr.contains("choose a free port"), "{stderr}");
}

#[cfg(unix)]
#[test]
fn web_start_rejects_ttyd_below_the_browser_minimum() {
    let env = Env::new();
    let ttyd = env.project_root.join("ttyd-old");
    write_ttyd_version_shim(&ttyd, "1.7.4");
    let output = env
        .rimz()
        .args(["web", "start"])
        .env("RIMZ_TTYD_BIN", ttyd)
        .bounded_output()
        .expect("reject old ttyd");

    assert!(
        !output.status.success(),
        "old ttyd should fail explicit web start"
    );
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(stderr.contains("ttyd 1.7.4 is too old"), "{stderr}");
    assert!(stderr.contains("requires ttyd 1.7.5 or newer"), "{stderr}");
    assert!(stderr.contains("brew upgrade ttyd"), "{stderr}");
    assert!(stderr.contains("apt repository"), "{stderr}");
}

#[cfg(unix)]
#[test]
fn room_start_warns_when_browser_daemon_cannot_start() {
    let fixture = WebFixture::new("ttyd-best-effort.log");
    let output = fixture
        .command()
        .args(["--mux", "tmux", "start", "--no-attach"])
        .env("RIMZ_TTYD_BIN", fixture.env.home_root.join("missing-ttyd"))
        .bounded_output()
        .expect("start room without ttyd");

    assert_success(&output, "room start without ttyd");
    assert!(
        String::from_utf8_lossy(&output.stderr).contains("browser daemon was not started"),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
}

#[cfg(unix)]
#[test]
fn room_start_warns_without_failing_when_ttyd_is_too_old() {
    let fixture = WebFixture::new("ttyd-too-old.log");
    let ttyd = fixture.env.project_root.join("ttyd-old");
    write_ttyd_version_shim(&ttyd, "1.7.4");
    let output = fixture
        .command()
        .args(["--mux", "tmux", "start", "--no-attach"])
        .env("RIMZ_TTYD_BIN", ttyd)
        .bounded_output()
        .expect("start room with old ttyd");

    assert_success(&output, "room start with old ttyd");
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(
        stderr.contains("browser daemon was not started"),
        "{stderr}"
    );
    assert!(stderr.contains("ttyd 1.7.4 is too old"), "{stderr}");
    assert!(stderr.contains("requires ttyd 1.7.5 or newer"), "{stderr}");
}

#[cfg(unix)]
#[test]
fn offline_font_warnings_report_uncached_and_corrupt_sources() {
    let _guard = daemon_test_guard();
    let mut fixture = WebFixture::new("ttyd-font-warnings.log");
    fixture.room.allow_no_trigger("daemon lifecycle only");

    let https_source = "https://fonts.example/test.woff2";
    write_machine_config(
        &fixture.env,
        &format!(
            "[web]\nport = {}\nfont_source = \"{https_source}\"\n",
            fixture.web_port
        ),
    );
    let https_output = fixture
        .command()
        .args(["web", "start"])
        .bounded_output()
        .expect("start with uncached https font");
    assert_success(&https_output, "start with uncached https font");
    assert_eq!(
        String::from_utf8_lossy(&https_output.stderr),
        format!(
            "rimz: skipping browser font: font `{https_source}` is not cached and RIMZ_WEB_FONTS_OFFLINE is set\n"
        )
    );

    write_machine_config(
        &fixture.env,
        &format!("[web]\nport = {}\n", fixture.web_port),
    );
    let preset_output = fixture
        .command()
        .args(["web", "start"])
        .bounded_output()
        .expect("start with uncached preset font");
    assert_success(&preset_output, "start with uncached preset font");
    assert_eq!(
        String::from_utf8_lossy(&preset_output.stderr),
        "rimz: skipping browser font: font `JetBrainsMonoNerdFontMono-Regular.ttf` is not cached and RIMZ_WEB_FONTS_OFFLINE is set\n\
         rimz: skipping browser font: font `JetBrainsMonoNerdFontMono-Bold.ttf` is not cached and RIMZ_WEB_FONTS_OFFLINE is set\n"
    );

    let font_cache_dir = fixture.env.rimz_home().join("cache/web-fonts");
    std::fs::create_dir_all(&font_cache_dir).expect("mkdir font cache");
    let corrupt_preset = font_cache_dir.join("JetBrainsMonoNerdFontMono-Regular.ttf");
    std::fs::write(&corrupt_preset, b"wrong font bytes").expect("write corrupt cached preset");
    let corrupt_output = fixture
        .command()
        .args(["web", "start"])
        .bounded_output()
        .expect("start with corrupt preset font cache");
    assert_success(&corrupt_output, "start with corrupt preset font cache");
    assert_eq!(
        String::from_utf8_lossy(&corrupt_output.stderr),
        format!(
            "rimz: skipping browser font: cached font `{}` failed checksum verification and RIMZ_WEB_FONTS_OFFLINE is set\n\
             rimz: skipping browser font: font `JetBrainsMonoNerdFontMono-Bold.ttf` is not cached and RIMZ_WEB_FONTS_OFFLINE is set\n",
            corrupt_preset.display()
        )
    );

    let stop = fixture
        .command()
        .args(["web", "stop"])
        .bounded_output()
        .expect("stop daemon");
    assert_success(&stop, "stop daemon");
}

#[cfg(unix)]
#[test]
fn broken_web_config_leaves_live_daemon_running_on_restart_and_reload() {
    let _guard = daemon_test_guard();
    let mut fixture = WebFixture::new("ttyd-broken-config.log");
    fixture.room.allow_no_trigger("daemon lifecycle only");
    write_machine_config(
        &fixture.env,
        &format!("[web]\nport = {}\nstyle_client = false\n", fixture.web_port),
    );

    let start = fixture
        .command_with_sessions("")
        .args(["web", "start"])
        .bounded_output()
        .expect("start writable daemon");
    assert_success(&start, "start writable daemon");

    let daemon_path = fixture.env.rimz_home().join("web/web-ttyd.json");
    let before_bytes =
        std::fs::read(&daemon_path).expect("read daemon record before broken config");
    let before: serde_json::Value =
        serde_json::from_slice(&before_bytes).expect("parse daemon record");
    let ttyd_pid = before["pid"].as_u64().expect("ttyd pid") as u32;
    let gate_pid = before["gate"]["pid"].as_u64().expect("gate pid") as u32;

    write_machine_config(&fixture.env, "[web]\ninterface = \"not-an-ip\"\n");

    let assert_daemon_still_live = |action: &str| {
        assert_eq!(
            std::fs::read(&daemon_path).expect("daemon record survives"),
            before_bytes,
            "{action} altered web-ttyd.json"
        );
        let live = rimz::proc::list_processes();
        assert!(
            live.iter().any(|process| process.pid == ttyd_pid),
            "{action} killed live ttyd pid {ttyd_pid}"
        );
        assert!(
            live.iter().any(|process| process.pid == gate_pid),
            "{action} killed live gate pid {gate_pid}"
        );
        std::net::TcpStream::connect(("127.0.0.1", fixture.web_port))
            .unwrap_or_else(|err| panic!("{action} closed public web listener: {err}"));
    };

    let restart = fixture
        .command_with_sessions("")
        .args(["web", "restart"])
        .bounded_output()
        .expect("restart with broken web config");
    assert!(
        !restart.status.success(),
        "restart with broken config should fail"
    );
    let restart_stderr = String::from_utf8_lossy(&restart.stderr);
    assert!(
        restart_stderr.contains(
            "[web] interface `not-an-ip` is not an IP address; set it to an IPv4 or IPv6 address in `rimz config path`"
        ),
        "{restart_stderr}"
    );
    assert_daemon_still_live("rimz web restart");

    let reload = fixture
        .command_with_sessions("")
        .arg("reload")
        .bounded_output()
        .expect("reload with broken web config");
    assert!(
        !reload.status.success(),
        "reload with broken config and live daemon should fail"
    );
    let reload_stdout = String::from_utf8_lossy(&reload.stdout);
    let reload_flat = reload_stdout
        .split_whitespace()
        .collect::<Vec<_>>()
        .join(" ");
    assert!(
        reload_flat.contains(
            "web daemon restart failed: [web] interface `not-an-ip` is not an IP address; set it to an IPv4 or IPv6 address in `rimz config path`"
        ),
        "{reload_stdout}"
    );
    assert_daemon_still_live("rimz reload");

    let stop = fixture
        .command_with_sessions("")
        .args(["web", "stop"])
        .bounded_output()
        .expect("stop live daemon");
    assert_success(&stop, "stop live daemon");

    let offline_reload = fixture
        .command_with_sessions("")
        .arg("reload")
        .bounded_output()
        .expect("reload offline with broken web config");
    assert!(
        offline_reload.status.success(),
        "offline reload ignores broken web config\nstdout:\n{}\nstderr:\n{}",
        String::from_utf8_lossy(&offline_reload.stdout),
        String::from_utf8_lossy(&offline_reload.stderr),
    );
}

#[cfg(unix)]
#[test]
fn unreadable_config_toml_refuses_web_starts_while_leaving_read_and_stop_verbs_lenient() {
    let _guard = daemon_test_guard();
    let mut fixture = WebFixture::new("ttyd-unreadable-config-verbs.log");
    fixture
        .room
        .allow_no_trigger("config readability gate only");

    let valid_config = format!(
        "[web]\nport = {}\nshare_port = {}\nstyle_client = false\n",
        fixture.web_port, fixture.share_port
    );
    write_machine_config(&fixture.env, &valid_config);
    assert_success(
        &fixture
            .command()
            .args(["web", "token", "create", "alice"])
            .bounded_output()
            .expect("seed token while config is valid"),
        "seed token while config is valid",
    );

    let config_path = fixture.env.rimz_home().join("config.toml");
    let config_display = config_path.display().to_string();
    write_machine_config(&fixture.env, "[web\nenabled = false\n");

    let assert_refused = |output: &Output, label: &str| {
        assert!(!output.status.success(), "{label} must refuse");
        let stderr = String::from_utf8_lossy(&output.stderr);
        assert!(
            stderr.contains(&config_display),
            "{label} error must name config.toml ({config_display}):\n{stderr}"
        );
        assert!(
            stderr.contains("then retry") && stderr.contains("rimz config get"),
            "{label} error must name the fix:\n{stderr}"
        );
    };

    for (label, args) in [
        ("web start", vec!["web", "start"]),
        ("web restart", vec!["web", "restart"]),
        (
            "web open",
            vec![
                "--mux",
                "tmux",
                "web",
                "open",
                "--session",
                &fixture.workspace.session_name,
                "--print",
            ],
        ),
        (
            "web open --no-start",
            vec![
                "--mux",
                "tmux",
                "web",
                "open",
                "--session",
                &fixture.workspace.session_name,
                "--no-start",
                "--print",
            ],
        ),
        (
            "web share",
            vec![
                "--mux",
                "tmux",
                "web",
                "share",
                "--session",
                &fixture.workspace.session_name,
                "--print",
            ],
        ),
    ] {
        let output = fixture.command().args(&args).bounded_output().expect(label);
        assert_refused(&output, label);
    }
    assert!(
        !fixture.ttyd_log.exists(),
        "refused verbs must not spawn ttyd"
    );

    std::fs::remove_file(&config_path).expect("remove broken config.toml");
    std::fs::create_dir(&config_path).expect("replace config.toml with unreadable directory");
    let unreadable_start = fixture
        .command()
        .args(["web", "start"])
        .bounded_output()
        .expect("web start with unreadable config.toml");
    assert_refused(&unreadable_start, "web start (unreadable dir)");
    std::fs::remove_dir(&config_path).expect("remove directory config.toml");

    write_machine_config(&fixture.env, "[web\nenabled = false\n");
    for (label, args) in [
        (
            "web url",
            vec!["web", "url", "--session", &fixture.workspace.session_name],
        ),
        ("web status", vec!["web", "status"]),
        ("web stop", vec!["web", "stop"]),
        ("web unshare --all", vec!["web", "unshare", "--all"]),
        ("web token show", vec!["web", "token", "show", "alice"]),
        ("web token list", vec!["web", "token", "list"]),
    ] {
        let output = fixture.command().args(&args).bounded_output().expect(label);
        assert_success(&output, label);
    }

    write_machine_config(&fixture.env, &valid_config);
    std::fs::write(fixture.env.rimz_home().join("theme.toml"), "[theme\n")
        .expect("write broken theme.toml");
    std::fs::write(fixture.env.rimz_home().join("loop.toml"), "[tasks\n")
        .expect("write broken loop.toml");

    for (label, args) in [
        ("web start with broken theme/loop", vec!["web", "start"]),
        (
            "web open with broken theme/loop",
            vec![
                "--mux",
                "tmux",
                "web",
                "open",
                "--session",
                &fixture.workspace.session_name,
                "--print",
            ],
        ),
        (
            "web share with broken theme/loop",
            vec![
                "--mux",
                "tmux",
                "web",
                "share",
                "--session",
                &fixture.workspace.session_name,
                "--print",
            ],
        ),
        ("web restart with broken theme/loop", vec!["web", "restart"]),
        ("web stop with broken theme/loop", vec!["web", "stop"]),
    ] {
        let output = fixture.command().args(&args).bounded_output().expect(label);
        assert_success(&output, label);
    }
}

#[cfg(unix)]
#[test]
fn unreadable_config_toml_preserves_live_daemons_on_restart_and_reload() {
    let _guard = daemon_test_guard();
    let mut fixture = WebFixture::new("ttyd-unreadable-config-live.log");
    fixture.room.allow_no_trigger("daemon lifecycle only");
    let valid_config = format!(
        "[web]\nport = {}\nshare_port = {}\nstyle_client = false\n",
        fixture.web_port, fixture.share_port
    );
    write_machine_config(&fixture.env, &valid_config);

    assert_success(
        &fixture
            .command()
            .args(["web", "start"])
            .bounded_output()
            .expect("start writable daemon"),
        "start writable daemon",
    );
    assert_success(
        &fixture
            .command()
            .args(["--mux", "tmux", "web", "share", "--session"])
            .arg(&fixture.workspace.session_name)
            .args(["--print"])
            .bounded_output()
            .expect("start broadcast daemon"),
        "start broadcast daemon",
    );

    let writable_path = fixture.env.rimz_home().join("web/web-ttyd.json");
    let share_path = fixture.env.rimz_home().join("web/web-ttyd-share.json");
    let writable_bytes = std::fs::read(&writable_path).expect("writable record");
    let share_bytes = std::fs::read(&share_path).expect("share record");
    let writable_json: serde_json::Value =
        serde_json::from_slice(&writable_bytes).expect("writable JSON");
    let share_json: serde_json::Value = serde_json::from_slice(&share_bytes).expect("share JSON");
    let writable_pid = writable_json["pid"].as_u64().expect("writable pid") as u32;
    let gate_pid = writable_json["gate"]["pid"].as_u64().expect("gate pid") as u32;
    let share_pid = share_json["pid"].as_u64().expect("share pid") as u32;

    let config_display = fixture
        .env
        .rimz_home()
        .join("config.toml")
        .display()
        .to_string();
    write_machine_config(&fixture.env, "[web\n");

    let assert_both_live = |action: &str| {
        assert_eq!(
            std::fs::read(&writable_path).expect("writable record survives"),
            writable_bytes,
            "{action} altered web-ttyd.json"
        );
        assert_eq!(
            std::fs::read(&share_path).expect("share record survives"),
            share_bytes,
            "{action} altered web-ttyd-share.json"
        );
        let live = rimz::proc::list_processes();
        assert!(
            live.iter().any(|p| p.pid == writable_pid),
            "{action} killed live writable ttyd {writable_pid}"
        );
        assert!(
            live.iter().any(|p| p.pid == gate_pid),
            "{action} killed live gate {gate_pid}"
        );
        assert!(
            live.iter().any(|p| p.pid == share_pid),
            "{action} killed live broadcast ttyd {share_pid}"
        );
        std::net::TcpStream::connect(("127.0.0.1", fixture.web_port))
            .unwrap_or_else(|err| panic!("{action} closed writable listener: {err}"));
        std::net::TcpStream::connect(("127.0.0.1", fixture.share_port))
            .unwrap_or_else(|err| panic!("{action} closed broadcast listener: {err}"));
    };

    let restart = fixture
        .command_with_sessions("")
        .args(["web", "restart"])
        .bounded_output()
        .expect("restart with unreadable config.toml");
    assert!(!restart.status.success());
    let restart_stderr = String::from_utf8_lossy(&restart.stderr);
    assert!(restart_stderr.contains(&config_display), "{restart_stderr}");
    assert_both_live("rimz web restart");

    let reload = fixture
        .command_with_sessions("")
        .arg("reload")
        .bounded_output()
        .expect("reload with unreadable config.toml");
    assert!(!reload.status.success());
    let reload_stdout = String::from_utf8_lossy(&reload.stdout);
    let reload_flat = reload_stdout
        .split_whitespace()
        .collect::<Vec<_>>()
        .join(" ");
    assert!(
        reload_flat.contains("web daemon restart failed:") && reload_flat.contains(&config_display),
        "{reload_stdout}"
    );
    assert_both_live("rimz reload (both online)");

    assert_success(
        &fixture
            .command_with_sessions("")
            .args(["web", "stop"])
            .bounded_output()
            .expect("stop daemons"),
        "stop daemons",
    );

    write_machine_config(&fixture.env, &valid_config);
    assert_success(
        &fixture
            .command()
            .args(["--mux", "tmux", "web", "share", "--session"])
            .arg(&fixture.workspace.session_name)
            .args(["--print"])
            .bounded_output()
            .expect("start broadcast daemon alone"),
        "start broadcast daemon alone",
    );
    let share_only_bytes = std::fs::read(&share_path).expect("broadcast-only record");
    let share_only_json: serde_json::Value =
        serde_json::from_slice(&share_only_bytes).expect("broadcast-only JSON");
    let share_only_pid = share_only_json["pid"].as_u64().expect("broadcast pid") as u32;

    write_machine_config(&fixture.env, "[web\n");
    let reload_broadcast = fixture
        .command_with_sessions("")
        .arg("reload")
        .bounded_output()
        .expect("reload with only broadcast online and unreadable config.toml");
    assert!(!reload_broadcast.status.success());
    let reload_broadcast_out = String::from_utf8_lossy(&reload_broadcast.stdout);
    let reload_broadcast_flat = reload_broadcast_out
        .split_whitespace()
        .collect::<Vec<_>>()
        .join(" ");
    assert!(
        reload_broadcast_flat.contains("web daemon restart failed:")
            && reload_broadcast_flat.contains(&config_display),
        "{reload_broadcast_out}"
    );
    assert_eq!(
        std::fs::read(&share_path).expect("broadcast record survives reload"),
        share_only_bytes
    );
    assert!(
        rimz::proc::list_processes()
            .iter()
            .any(|p| p.pid == share_only_pid),
        "reload with unreadable config.toml killed live broadcast daemon"
    );

    let allowlist_path = fixture.env.rimz_home().join("web/web-share.json");
    std::fs::write(&allowlist_path, br#"{"sessions":[]}"#).expect("empty allowlist");
    let reload_empty_share = fixture
        .command_with_sessions("")
        .arg("reload")
        .bounded_output()
        .expect("reload with empty share list and unreadable config.toml");
    let share_record_after_empty = share_path.exists();
    let share_live_after_empty = rimz::proc::list_processes()
        .iter()
        .any(|p| p.pid == share_only_pid);
    let share_port_after_empty =
        std::net::TcpStream::connect(("127.0.0.1", fixture.share_port)).is_ok();
    if share_live_after_empty {
        let _ = fixture
            .command_with_sessions("")
            .args(["web", "stop"])
            .bounded_output();
    }
    assert_success(
        &reload_empty_share,
        "reload stops online broadcast daemon with empty share list even when config.toml is unreadable",
    );
    assert!(
        !share_record_after_empty,
        "reload left web-ttyd-share.json after empty-list stop"
    );
    assert!(
        !share_live_after_empty,
        "reload left live broadcast daemon running after share list emptied"
    );
    assert!(
        !share_port_after_empty,
        "reload left broadcast port listening after empty-list stop"
    );

    let offline_reload = fixture
        .command_with_sessions("")
        .arg("reload")
        .bounded_output()
        .expect("reload offline with unreadable config.toml");
    assert_success(
        &offline_reload,
        "offline reload ignores unreadable config.toml",
    );
}

#[cfg(unix)]
#[test]
fn unreadable_config_toml_keeps_save_and_stop_order_for_tokens_and_unshare() {
    let _guard = daemon_test_guard();
    let mut fixture = WebFixture::new("ttyd-unreadable-config-mutations.log");
    fixture
        .room
        .allow_no_trigger("token and share revocation lifecycle only");
    let valid_config = format!(
        "[web]\nport = {}\nshare_port = {}\nstyle_client = false\n",
        fixture.web_port, fixture.share_port
    );
    write_machine_config(&fixture.env, &valid_config);

    let second_root = fixture.env.project_root.join("unreadable-unshare-second");
    std::fs::create_dir_all(&second_root).expect("mkdir second room");
    fixture.env.record(&second_root);
    let second = fixture.env.resolve_workspace(&second_root);
    let sessions = format!(
        "{}\\n{}",
        fixture.workspace.session_name, second.session_name
    );

    for args in [
        vec!["web", "start"],
        vec!["web", "token", "create", "alice"],
    ] {
        assert_success(
            &fixture
                .command_with_sessions(&sessions)
                .args(args)
                .bounded_output()
                .expect("prepare writable"),
            "prepare writable",
        );
    }
    for session in [&fixture.workspace.session_name, &second.session_name] {
        assert_success(
            &fixture
                .command_with_sessions(&sessions)
                .args(["--mux", "tmux", "web", "share", "--session"])
                .arg(session)
                .args(["--print"])
                .bounded_output()
                .expect("share room"),
            "share room",
        );
    }

    let store_path = fixture.env.rimz_home().join("web/web-tokens.json");
    let writable_path = fixture.env.rimz_home().join("web/web-ttyd.json");
    let share_path = fixture.env.rimz_home().join("web/web-ttyd-share.json");
    let allowlist_path = fixture.env.rimz_home().join("web/web-share.json");
    let config_display = fixture
        .env
        .rimz_home()
        .join("config.toml")
        .display()
        .to_string();

    write_machine_config(&fixture.env, "[web\n");

    let create = fixture
        .command_with_sessions(&sessions)
        .args(["web", "token", "create", "bob"])
        .bounded_output()
        .expect("token create with broken config.toml");
    assert_success(&create, "token create succeeds when restart fails");
    assert!(
        !writable_path.exists(),
        "old writable daemon must stop on token create"
    );
    assert!(std::net::TcpStream::connect(("127.0.0.1", fixture.web_port)).is_err());
    let create_stdout = String::from_utf8_lossy(&create.stdout);
    let create_stderr = String::from_utf8_lossy(&create.stderr);
    assert!(
        create_stdout.contains("created token bob; the writable daemon is offline"),
        "{create_stdout}"
    );
    assert!(
        create_stderr
            .contains("tokens saved; the writable daemon is stopped because restart failed:")
            && create_stderr.contains(&config_display),
        "{create_stderr}"
    );
    let saved_after_create: serde_json::Value =
        serde_json::from_slice(&std::fs::read(&store_path).expect("token store")).expect("JSON");
    assert_eq!(
        saved_after_create["tokens"]
            .as_array()
            .expect("tokens")
            .iter()
            .map(|token| token["name"].as_str().expect("name"))
            .collect::<Vec<_>>(),
        ["alice", "bob", "rimz"]
    );

    write_machine_config(&fixture.env, &valid_config);
    assert_success(
        &fixture
            .command_with_sessions(&sessions)
            .args(["web", "start"])
            .bounded_output()
            .expect("restart writable daemon for revoke"),
        "restart writable daemon for revoke",
    );
    write_machine_config(&fixture.env, "[web\n");

    let revoke = fixture
        .command_with_sessions(&sessions)
        .args(["web", "token", "revoke", "rimz"])
        .bounded_output()
        .expect("token revoke with broken config.toml");
    assert_success(&revoke, "token revoke succeeds when restart fails");
    assert!(
        !writable_path.exists(),
        "old writable daemon must stop on token revoke"
    );
    assert!(std::net::TcpStream::connect(("127.0.0.1", fixture.web_port)).is_err());
    let revoke_stdout = String::from_utf8_lossy(&revoke.stdout);
    let revoke_stderr = String::from_utf8_lossy(&revoke.stderr);
    assert!(
        revoke_stdout
            .contains("revoked token rimz and stopped the writable daemon (restart failed)"),
        "{revoke_stdout}"
    );
    assert!(
        revoke_stderr
            .contains("tokens saved; the writable daemon is stopped because restart failed:")
            && revoke_stderr.contains(&config_display),
        "{revoke_stderr}"
    );
    let saved_after_revoke: serde_json::Value =
        serde_json::from_slice(&std::fs::read(&store_path).expect("token store")).expect("JSON");
    assert_eq!(
        saved_after_revoke["tokens"]
            .as_array()
            .expect("tokens")
            .iter()
            .map(|token| token["name"].as_str().expect("name"))
            .collect::<Vec<_>>(),
        ["alice", "bob"]
    );

    write_machine_config(&fixture.env, &valid_config);
    assert_success(
        &fixture
            .command_with_sessions(&sessions)
            .args(["web", "start"])
            .bounded_output()
            .expect("restart writable daemon for revoke-all"),
        "restart writable daemon for revoke-all",
    );
    write_machine_config(&fixture.env, "[web\n");

    let revoke_all = fixture
        .command_with_sessions(&sessions)
        .args(["web", "token", "revoke-all"])
        .bounded_output()
        .expect("token revoke-all with broken config.toml");
    assert_success(&revoke_all, "token revoke-all with broken config.toml");
    assert!(!writable_path.exists());
    let saved_after_revoke_all: serde_json::Value =
        serde_json::from_slice(&std::fs::read(&store_path).expect("token store")).expect("JSON");
    assert_eq!(saved_after_revoke_all["tokens"], serde_json::json!([]));

    let share_before: serde_json::Value =
        serde_json::from_slice(&std::fs::read(&share_path).expect("share daemon record"))
            .expect("share JSON");
    let old_share_pid = share_before["pid"].as_u64().expect("share pid") as u32;

    let unshare_one = fixture
        .command_with_sessions(&sessions)
        .args(["web", "unshare", "--session"])
        .arg(&fixture.workspace.session_name)
        .bounded_output()
        .expect("unshare first room with broken config.toml");
    assert!(!unshare_one.status.success());
    let unshare_stderr = String::from_utf8_lossy(&unshare_one.stderr);
    assert!(unshare_stderr.contains(&config_display), "{unshare_stderr}");
    assert!(
        !share_path.exists(),
        "old broadcast daemon must stop before refusal"
    );
    assert!(
        !rimz::proc::list_processes()
            .iter()
            .any(|p| p.pid == old_share_pid),
        "old broadcast daemon survived failed replacement"
    );
    let allowlist: serde_json::Value =
        serde_json::from_slice(&std::fs::read(&allowlist_path).expect("allowlist")).expect("JSON");
    assert_eq!(
        allowlist["sessions"],
        serde_json::json!([second.session_name])
    );

    let unshare_last = fixture
        .command_with_sessions(&sessions)
        .args(["web", "unshare", "--session"])
        .arg(&second.session_name)
        .bounded_output()
        .expect("unshare last room with broken config.toml");
    assert_success(&unshare_last, "unshare last room succeeds without restart");
    let allowlist: serde_json::Value =
        serde_json::from_slice(&std::fs::read(&allowlist_path).expect("allowlist")).expect("JSON");
    assert_eq!(allowlist["sessions"], serde_json::json!([]));
}

#[cfg(unix)]
#[test]
fn room_start_opens_with_warning_and_no_web_daemon_when_config_toml_is_broken() {
    let fixture = WebFixture::new("ttyd-start-broken-config.log");
    let config_display = fixture
        .env
        .rimz_home()
        .join("config.toml")
        .display()
        .to_string();
    write_machine_config(&fixture.env, "[web\nenabled = false\n");

    let output = fixture
        .command()
        .args(["--mux", "tmux", "start", "--no-attach"])
        .bounded_output()
        .expect("start room with broken config.toml");

    assert_success(&output, "room start with broken config.toml");
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(
        stderr.contains("browser daemon was not started:")
            && stderr.contains(&config_display)
            && stderr.contains("rimz config get"),
        "{stderr}"
    );
    assert!(
        !fixture.env.rimz_home().join("web/web-ttyd.json").exists(),
        "room start must not start a web daemon on defaulted settings"
    );
    assert!(
        !fixture.ttyd_log.exists(),
        "room start must not spawn ttyd on defaulted settings"
    );
}
