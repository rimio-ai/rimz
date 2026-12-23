use std::ffi::OsString;
use std::path::{Path, PathBuf};

use super::Env;

/// The directory `hermetic_providers` puts alone on `PATH`; a test writes its
/// fake provider executables here.
pub fn provider_bin(env: &Env) -> PathBuf {
    let bin = env.home_root.join("provider-bin");
    std::fs::create_dir_all(&bin).expect("mkdir provider bin");
    bin
}

/// `accounts list` probes each account's login and reads its usage, so every
/// call runs where no host provider CLI is found and the usage API is off.
pub fn hermetic_providers<'a>(
    env: &Env,
    command: &'a mut std::process::Command,
) -> &'a mut std::process::Command {
    command
        .env_remove("CLAUDE_CONFIG_DIR")
        .env_remove("CODEX_HOME")
        .env("ANTHROPIC_CONFIG_DIR", env.home_root.join("anthropic"))
        .env_remove("ANTHROPIC_PROFILE")
        .env_remove("ANTHROPIC_AUTH_TOKEN")
        .env_remove("CLAUDE_CODE_OAUTH_TOKEN")
        .env_remove("CLAUDE_CODE_OAUTH_TOKEN_FILE_DESCRIPTOR")
        .env("PATH", provider_bin(env))
        .env("RIMZ_OAUTH_USAGE_OFFLINE", "1")
}

#[cfg(unix)]
pub(crate) fn write_gh_pr_head_shim(env: &Env, payload: &str) -> std::path::PathBuf {
    use std::os::unix::fs::PermissionsExt;

    let dir = env.home_root.join("forge-bin");
    std::fs::create_dir_all(&dir).expect("mkdir forge bin");
    let shim = dir.join("gh");
    std::fs::write(&shim, format!("#!/bin/sh\nprintf '%s\\n' '{payload}'\n"))
        .expect("write gh shim");
    let mut perms = std::fs::metadata(&shim)
        .expect("gh shim metadata")
        .permissions();
    perms.set_mode(0o755);
    std::fs::set_permissions(&shim, perms).expect("chmod gh shim");
    dir
}

#[cfg(unix)]
pub(crate) fn write_gt_pr_head_shim(env: &Env, payload: &str) -> std::path::PathBuf {
    use std::os::unix::fs::PermissionsExt;

    let dir = env.home_root.join("forge-bin");
    std::fs::create_dir_all(&dir).expect("mkdir forge bin");
    let shim = dir.join("gt");
    std::fs::write(
        &shim,
        format!(
            r#"#!/bin/sh
if [ "$#" -ne 5 ] || [ "$1" != "api" ] || [ "$2" != "repos/org/repo/pulls/1" ] || [ "$3" != "-R" ] || [ "$4" != "https://gitea.example.test/org/repo.git" ] || [ "$5" != "--no-input" ]; then
    printf 'gt shim: unexpected argv: <%s>\n' "$@" >&2
    exit 2
fi
printf '%s\n' '{payload}'
"#
        ),
    )
    .expect("write gt shim");
    let mut perms = std::fs::metadata(&shim)
        .expect("gt shim metadata")
        .permissions();
    perms.set_mode(0o755);
    std::fs::set_permissions(&shim, perms).expect("chmod gt shim");
    dir
}

#[cfg(unix)]
pub(crate) fn gh_same_repo_head() -> &'static str {
    r#"{"headRefName":"feature","headRepository":{"name":"repo"},"headRepositoryOwner":{"login":"org"},"isCrossRepository":false}"#
}

#[cfg(unix)]
pub(crate) fn gh_fork_head() -> &'static str {
    r#"{"headRefName":"feature","headRepository":{"name":"fork"},"headRepositoryOwner":{"login":"alice"},"isCrossRepository":true}"#
}

#[cfg(unix)]
pub(crate) fn gt_same_repo_head() -> &'static str {
    r#"{"head":{"label":"feature","ref":"refs/pull/1/head","repo":{"full_name":"org/repo","owner":{"login":"org"}}},"base":{"label":"main","ref":"main","repo":{"full_name":"org/repo"}}}"#
}

#[cfg(unix)]
pub(crate) fn gt_fork_head() -> &'static str {
    r#"{"head":{"label":"feature","ref":"refs/pull/1/head","repo":{"full_name":"alice/fork","owner":{"login":"alice"}}},"base":{"label":"main","ref":"main","repo":{"full_name":"org/repo"}}}"#
}
pub fn cargo_bin(name: &str, cargo_env_path: &str) -> PathBuf {
    archive_extracted_bin(name).unwrap_or_else(|| PathBuf::from(cargo_env_path))
}

/// Absolute path to the built `codex app-server` stub fixture.
pub(crate) fn codex_appserver_stub() -> PathBuf {
    cargo_bin(
        "codex-appserver-stub",
        env!("CARGO_BIN_EXE_codex-appserver-stub"),
    )
}

/// The `zellij-trace` test binary: a fake `zellij` that logs each call.
pub fn zellij_trace_shim() -> PathBuf {
    cargo_bin("zellij-trace", env!("CARGO_BIN_EXE_zellij-trace"))
}

/// The pane a traced resume layout starts its agent in, with that pane's argv: the first
/// `pane` node whose `args` carry `--request-file`.
#[cfg(unix)]
pub fn resumed_pane(document: &kdl::KdlDocument) -> Option<(&kdl::KdlNode, Vec<String>)> {
    for node in document.nodes() {
        if node.name().value() == "pane"
            && let Some(args) = node.children().and_then(|children| children.get("args"))
        {
            let argv: Vec<String> = args
                .entries()
                .iter()
                .map(|entry| entry.value().as_string().unwrap().to_owned())
                .collect();
            if argv.iter().any(|arg| arg == "--request-file") {
                return Some((node, argv));
            }
        }
        if let Some(pane) = node.children().and_then(resumed_pane) {
            return Some(pane);
        }
    }
    None
}

/// Runs the hold a restart opened as its replacement pane, which the traced mux only logs, until
/// its order writes the request it relaunches the agent with. `command` is `rimz` in that room.
#[cfg(unix)]
pub fn replacement_exec_request(
    env: &Env,
    mut command: std::process::Command,
    trace_log: &Path,
) -> rimz::harness::launch::ExecRequest {
    let trace = std::fs::read_to_string(trace_log).expect("read the mux trace");
    let pane = trace
        .lines()
        .rfind(|line| line.contains("--hibernate-hold"))
        .unwrap_or_else(|| panic!("no replacement pane: {trace}"));
    let argv: Vec<_> = pane.split('\t').collect();
    let hold = argv
        .iter()
        .position(|arg| *arg == "--hibernate-hold")
        .unwrap();
    let requests = || -> std::collections::BTreeSet<PathBuf> {
        std::fs::read_dir(env.runtime_paths().prompt_dir())
            .expect("list the prompt directory")
            .map(|entry| entry.unwrap().path())
            .filter(|path| {
                let name = path.file_name().unwrap().to_string_lossy();
                name.starts_with("exec.") && name.ends_with(".json")
            })
            .collect()
    };
    let before = requests();
    let mut stderr = tempfile::tempfile().unwrap();
    let mut wrapper = command
        .args(["agents", "exec"])
        .args(&argv[hold - 1..=hold + 1])
        .arg("--root")
        .arg(&env.project_root)
        .env("ZELLIJ_PANE_ID", "9999")
        .env(
            "RIMZ_TEST_AGENT_ENV_DUMP",
            env.home_root.join("replacement-env.dump"),
        )
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::null())
        .stderr(stderr.try_clone().unwrap())
        .spawn()
        .expect("run the replacement's hold");
    let deadline = std::time::Instant::now() + super::COMMAND_TIMEOUT;
    let written = loop {
        if let Some(path) = requests().difference(&before).next() {
            break Some(path.clone());
        }
        if wrapper.try_wait().unwrap().is_some() || std::time::Instant::now() >= deadline {
            break requests().difference(&before).next().cloned();
        }
        std::thread::sleep(std::time::Duration::from_millis(5));
    };
    let _ = wrapper.kill();
    let _ = wrapper.wait();
    let written = written.unwrap_or_else(|| {
        use std::io::{Read as _, Seek as _};
        let mut text = String::new();
        stderr.rewind().unwrap();
        stderr.read_to_string(&mut text).unwrap();
        panic!("the replacement's hold relaunched nothing: {text}");
    });
    let payload = std::fs::read_to_string(written).unwrap();
    let wire: serde_json::Value = serde_json::from_str(&payload).unwrap();
    rimz::harness::launch::decode_exec_request(
        argv[hold - 1],
        wire["worktree_path"].as_str().map(Path::new),
        &payload,
    )
    .expect("the relaunched exec request")
}

fn archive_extracted_bin(name: &str) -> Option<PathBuf> {
    let exe = std::env::current_exe().ok()?;
    let debug_dir = exe.parent()?.parent()?;
    let candidate = debug_dir.join(format!("{name}{}", std::env::consts::EXE_SUFFIX));
    candidate.is_file().then_some(candidate)
}

#[cfg(unix)]
pub fn write_env_dump_shim(env: &Env, agent: &str) -> PathBuf {
    let dir = env.home_root.join("agent-bin");
    std::fs::create_dir_all(&dir).expect("mkdir agent bin");
    let shim = dir.join(agent);
    std::fs::write(
        &shim,
        "#!/bin/sh\n\
         {\n\
           printf 'ARGV=%s\\n' \"$*\"\n\
           printf 'ARGC=%s\\n' \"$#\"\n\
           i=1\n\
           for arg in \"$@\"; do\n\
             printf 'ARGV_%s=%s\\n' \"$i\" \"$arg\"\n\
             i=$((i + 1))\n\
           done\n\
           env\n\
         } > \"$RIMZ_TEST_AGENT_ENV_DUMP\"\n",
    )
    .expect("write agent shim");
    chmod_executable(&shim);
    dir
}

/// Write a provider stand-in that stays alive without firing a hook, so the
/// row it backs keeps a live runtime owner and never registers.
///
/// It answers `--version` at once with no readable version: the in-pane
/// session step probes `<agent> --version` under a 3 s budget before it
/// execs the provider, and a stand-in that hangs there delays the provider by
/// the whole budget.
#[cfg(unix)]
pub fn write_long_lived_agent_shim(env: &Env, agent: &str) -> PathBuf {
    let dir = env.home_root.join("agent-bin");
    std::fs::create_dir_all(&dir).expect("mkdir agent bin");
    let shim = dir.join(agent);
    std::fs::write(
        &shim,
        "#!/bin/sh\n[ \"$1\" = --version ] && exit 1\nexec sleep 300\n",
    )
    .expect("write agent shim");
    chmod_executable(&shim);
    dir
}

#[cfg(unix)]
pub fn write_failing_agent_shim(env: &Env, agent: &str, code: u8) -> PathBuf {
    let dir = env.home_root.join("agent-bin");
    std::fs::create_dir_all(&dir).expect("mkdir agent bin");
    let shim = dir.join(agent);
    std::fs::write(&shim, format!("#!/bin/sh\nexit {code}\n")).expect("write agent shim");
    chmod_executable(&shim);
    dir
}

/// Write an executable `/bin/sh` shim named `program` into `dir`, for a test
/// that needs a command found on PATH to behave a fixed way.
#[cfg(unix)]
pub fn write_path_shim(dir: &Path, program: &str, body: &str) -> PathBuf {
    std::fs::create_dir_all(dir).expect("mkdir shim dir");
    let shim = dir.join(program);
    std::fs::write(&shim, format!("#!/bin/sh\n{body}\n")).expect("write path shim");
    chmod_executable(&shim);
    shim
}

/// Write a stub `codex` or `claude` that fires a scripted session's hooks.
/// Account probes (`codex login status`, `claude auth status`) exit before any
/// session work, so a sidebar probe never registers an agent or reads as a
/// launch to a test tracing invocations.
///
/// Before its first hook, a `claude` stub saves a one-line conversation at
/// `${CLAUDE_CONFIG_DIR:-$HOME/.claude}/projects/<flattened $PWD>/<session>.jsonl`,
/// as Claude does, so resume, restart and rebirth planning find the session.
/// Journey and live tests that `gate` does not run depend on that file.
///
/// `RIMZ_TEST_AGENT_LAUNCH_LOG` names a file that gains one line per session
/// launch (a hook helper's `app-server` call is not one), and the first
/// `RIMZ_TEST_AGENT_STARTUP_DEATHS` of those launches exit 7 before any hook,
/// each printing its launch number alone, so a narrow pane cannot wrap it.
///
/// The hook order is load-bearing: `PostToolUse` is the last hook before the
/// `RIMZ_TEST_AGENT_SLEEP_MS` sleep, and
/// `journey::deep::wait_for_quiet_account_run` reads its landing as the run
/// having settled into that sleep.
///
/// When the launch arguments carry the subagent result-file instruction
/// (`write your whole result to `<path>``), the stub writes `"stub done\n"` to
/// `<path>` before emitting `Stop`, so result-file subagent runs settle with a
/// response instead of parking for a reminder.
#[cfg(unix)]
pub fn write_hook_firing_agent(env: &Env, agent: &str) -> PathBuf {
    assert!(matches!(agent, "codex" | "claude"));
    let dir = env.home_root.join("agent-bin");
    std::fs::create_dir_all(&dir).expect("mkdir agent bin");
    let shim = dir.join(agent);
    let version = match agent {
        "claude" => "2.1.158 (Claude Code)",
        _ => "0.163.0",
    };
    let body = format!(
        "#!/bin/sh\n\
         if [ \"${{1:-}}\" = \"--version\" ]; then\n\
           printf '%s\\n' {version}\n\
           exit 0\n\
         fi\n\
         rimz={rimz}\n\
         agent={agent}\n\
         if [ \"$agent\" = codex ] && [ \"${{1:-}}\" = login ] && [ \"${{2:-}}\" = status ]; then\n\
           printf 'Not logged in\\n' >&2\n\
           exit 1\n\
         fi\n\
         if [ \"$agent\" = claude ] && [ \"${{1:-}}\" = auth ]; then\n\
           printf 'Not logged in\\n' >&2\n\
           exit 1\n\
         fi\n\
         launch_log=${{RIMZ_TEST_AGENT_LAUNCH_LOG:-}}\n\
         if [ -n \"$launch_log\" ] && [ \"${{1:-}}\" != app-server ]; then\n\
           printf 'launch\\n' >> \"$launch_log\"\n\
           launches=$(($(wc -l < \"$launch_log\")))\n\
           if [ \"$launches\" -le \"${{RIMZ_TEST_AGENT_STARTUP_DEATHS:-0}}\" ]; then\n\
             printf '%s\\n' \"$launches\" >&2\n\
             exit 7\n\
           fi\n\
         fi\n\
         session=${{RIMZ_TEST_AGENT_SESSION:-sess-hook-agent}}\n\
         worktree=${{PWD:-.}}\n\
         branch=${{RIMZ_TEST_AGENT_BRANCH:-main}}\n\
         exit_code=${{RIMZ_TEST_AGENT_EXIT:-0}}\n\
         sleep_ms=${{RIMZ_TEST_AGENT_SLEEP_MS:-0}}\n\
         wait_stdin=${{RIMZ_TEST_AGENT_WAIT_STDIN:-0}}\n\
         feed() {{\n\
           printf '%s\\n' \"$1\" | RIMZ_AGENT_PID=${{RIMZ_AGENT_PID:-$$}} \"$rimz\" hooks feed --source \"$agent\" >/dev/null\n\
         }}\n\
         if [ \"$agent\" = claude ]; then\n\
           bucket=$(printf '%s' \"$PWD\" | LC_ALL=C tr -c 'A-Za-z0-9' '-')\n\
           project=\"${{CLAUDE_CONFIG_DIR:-$HOME/.claude}}/projects/$bucket\"\n\
           mkdir -p \"$project\" || exit 1\n\
           printf '{{}}\\n' > \"$project/$session.jsonl\" || exit 1\n\
         fi\n\
         feed '{{\"hook_event_name\":\"SessionStart\",\"session_id\":\"'\"$session\"'\",\"model\":\"GPT-5.5\",\"reasoning_effort\":\"high\",\"worktree_path\":\"'\"$worktree\"'\",\"worktree_branch\":\"'\"$branch\"'\"}}'\n\
         feed '{{\"hook_event_name\":\"UserPromptSubmit\",\"session_id\":\"'\"$session\"'\",\"prompt\":\"summarize the diff\"}}'\n\
         feed '{{\"hook_event_name\":\"PostToolUse\",\"session_id\":\"'\"$session\"'\",\"tool_name\":\"apply_patch\"}}'\n\
         if [ \"$sleep_ms\" != 0 ]; then\n\
           sleep_sec=$((sleep_ms / 1000))\n\
           sleep_rem=$((sleep_ms % 1000))\n\
           if [ \"$sleep_sec\" -gt 0 ]; then sleep \"$sleep_sec\"; fi\n\
           if [ \"$sleep_rem\" -gt 0 ]; then sleep 1; fi\n\
         fi\n\
         if [ \"$exit_code\" != 0 ]; then\n\
           exit \"$exit_code\"\n\
         fi\n\
         result_file=\n\
         for arg in \"$@\"; do\n\
           case \"$arg\" in\n\
             *'write your whole result to `'*)\n\
               tail=${{arg#*'write your whole result to `'}}\n\
               result_file=${{tail%%'`'*}}\n\
               break\n\
               ;;\n\
           esac\n\
         done\n\
         if [ -n \"$result_file\" ]; then\n\
           mkdir -p \"$(dirname \"$result_file\")\" || exit 1\n\
           printf 'stub done\\n' > \"$result_file\" || exit 1\n\
         fi\n\
         feed '{{\"hook_event_name\":\"Stop\",\"session_id\":\"'\"$session\"'\",\"last_assistant_message\":\"stub done\"}}'\n\
         if [ \"$wait_stdin\" = 1 ]; then\n\
           while IFS= read -r line; do printf '%s\\n' \"$line\"; done\n\
         fi\n\
         exit 0\n",
        version = sh_quote(version),
        rimz = sh_quote(&env.rimz_bin().display().to_string()),
        agent = sh_quote(agent),
    );
    std::fs::write(&shim, body).expect("write hook-firing agent shim");
    chmod_executable(&shim);
    dir
}

#[cfg(unix)]
#[test]
fn codex_account_probe_does_not_emit_session_hooks() {
    assert_account_probe_is_inert("codex", &["login", "status"]);
}

#[cfg(unix)]
#[test]
fn claude_account_probe_does_not_emit_session_hooks() {
    assert_account_probe_is_inert("claude", &["auth", "status"]);
}

#[cfg(unix)]
fn assert_account_probe_is_inert(agent: &str, probe: &[&str]) {
    use super::CommandTimeoutExt;

    let env = Env::new();
    let bin = write_hook_firing_agent(&env, agent).join(agent);
    let output = env
        .rimz_at(&bin)
        .args(probe)
        .bounded_output()
        .expect("probe fake agent account");
    let snapshot = env
        .store()
        .runtime_projection(rimz::RuntimeScope::Audit)
        .expect("read probe effects");
    assert!(
        snapshot.agents.is_empty(),
        "probe created sessions: {:?}",
        snapshot.agents
    );
    assert!(!output.status.success());
    assert_eq!(
        String::from_utf8_lossy(&output.stderr).trim(),
        "Not logged in"
    );
}

#[cfg(unix)]
pub fn write_fake_login_shell(env: &Env, name: &str, exports: &[(&str, &str)]) -> PathBuf {
    let dir = env.home_root.join("shell-bin");
    std::fs::create_dir_all(&dir).expect("mkdir shell bin");
    let shell = dir.join(name);
    let mut body = "#!/bin/sh\n".to_owned();
    for (key, value) in exports {
        assert!(
            key.chars()
                .all(|ch| ch.is_ascii_alphanumeric() || ch == '_')
        );
        assert!(
            value
                .chars()
                .all(|ch| ch.is_ascii_alphanumeric() || matches!(ch, '_' | '-'))
        );
        body.push_str(&format!("export {key}='{value}'\n"));
    }
    body.push_str(
        "if [ \"$#\" -eq 0 ]; then\n\
           if [ -n \"${RIMZ_TEST_IDLE_SHELL_MARKER:-}\" ]; then\n\
             printf 'idle shell\\n' > \"$RIMZ_TEST_IDLE_SHELL_MARKER\"\n\
             exit 0\n\
           fi\n\
           exit 127\n\
         fi\n\
         while [ \"$#\" -gt 0 ]; do\n\
           case \"$1\" in\n\
             -c)\n\
               shift\n\
               script=$1\n\
               shift\n\
               exec /bin/sh -c \"$script\" \"$@\"\n\
               ;;\n\
             *) shift ;;\n\
           esac\n\
         done\n\
         exit 127\n",
    );
    std::fs::write(&shell, body).expect("write shell shim");
    chmod_executable(&shell);
    shell
}

#[cfg(unix)]
pub fn write_fake_bash_shell(env: &Env) -> PathBuf {
    let dir = env.home_root.join("shell-bin");
    std::fs::create_dir_all(&dir).expect("mkdir shell bin");
    let shell = dir.join("bash");
    std::fs::write(
        &shell,
        "#!/bin/sh\n\
         while [ \"$#\" -gt 0 ]; do\n\
           case \"$1\" in\n\
             -i)\n\
               if [ -f \"$HOME/.bashrc\" ]; then\n\
                 . \"$HOME/.bashrc\"\n\
               fi\n\
               shift\n\
               ;;\n\
             -c)\n\
               shift\n\
               script=$1\n\
               shift\n\
               exec /bin/sh -c \"$script\" \"$@\"\n\
               ;;\n\
             *) shift ;;\n\
           esac\n\
         done\n\
         exit 127\n",
    )
    .expect("write bash shell shim");
    chmod_executable(&shell);
    shell
}

#[cfg(unix)]
pub fn path_with_front(dir: &Path) -> OsString {
    let original = std::env::var_os("PATH").unwrap_or_default();
    let mut paths = vec![dir.to_path_buf()];
    paths.extend(std::env::split_paths(&original));
    std::env::join_paths(paths).expect("join PATH")
}

#[cfg(unix)]
fn chmod_executable(path: &Path) {
    use std::os::unix::fs::PermissionsExt;

    let mut perms = std::fs::metadata(path)
        .expect("shim metadata")
        .permissions();
    perms.set_mode(0o755);
    std::fs::set_permissions(path, perms).expect("chmod shim");
}

#[cfg(unix)]
fn sh_quote(value: &str) -> String {
    format!("'{}'", value.replace('\'', "'\\''"))
}

#[cfg(target_os = "linux")]
pub(crate) const SHIM_MCP_COMMAND_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(60);

#[cfg(target_os = "linux")]
pub(crate) const SHIM_MCP_CALL_FN: &str = r#"mcp_call() {
  out="$1"; err="$2"; req="$3"; shift 3
  fifo="/tmp/mcp-in-$$.fifo"
  rm -f "$fifo"; mkfifo "$fifo"
  "$@" "$RIMZ_TEST_BIN" mcp serve < "$fifo" > "$out" 2> "$err" &
  srv=$!
  exec 3> "$fifo"
  printf '%s\n' '{"jsonrpc":"2.0","id":1,"method":"initialize","params":{"protocolVersion":"2025-11-25","capabilities":{},"clientInfo":{"name":"test","version":"0"}}}' >&3
  printf '%s\n' '{"jsonrpc":"2.0","method":"notifications/initialized"}' >&3
  printf '%s\n' "$req" >&3
  i=0
  while [ "$i" -lt 600 ]; do
    grep -q '"id":2' "$out" 2>/dev/null && break
    sleep 0.05
    i=$((i + 1))
  done
  exec 3>&-
  wait "$srv"
  rm -f "$fifo"
}"#;

/// A fake in-pane `codex` carrying the room's pin: a sleeper script whose
/// kernel `comm` is the script name `codex`, parked at `cwd` with the pin in
/// its environment — the sibling process a daemon-routed hook recovers from, or with
/// `app-server` the shared daemon a hook names as its owner.
/// Killed on drop so a failing assertion never leaks the sleeper. Each
/// sibling owns its script directory: a shared path would let the next
/// spawn's write truncate a script `sh` has exec'd but not yet read.
#[cfg(target_os = "linux")]
pub struct SiblingAgent {
    pub child: std::process::Child,
    _script_dir: tempfile::TempDir,
}

#[cfg(target_os = "linux")]
impl Drop for SiblingAgent {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

#[cfg(target_os = "linux")]
pub fn spawn_sibling_codex(
    env: &crate::common::Env,
    cwd: &std::path::Path,
    args: &[&str],
) -> SiblingAgent {
    let script_dir = tempfile::tempdir_in(&env.home_root).expect("sibling script dir");
    // Plain `sleep` (no `exec`) keeps the interpreter — and so the `codex`
    // comm — alive for the scan.
    let script = crate::common::write_path_shim(script_dir.path(), "codex", "sleep 30");
    let child = std::process::Command::new(&script)
        .args(args)
        .current_dir(cwd)
        .env("HOME", &env.home_root)
        .env("RIMZ_HOME", env.rimz_home())
        .env("XDG_RUNTIME_DIR", &env.runtime_root)
        .env(rimz::workspace::ENV_WORKSPACE_ID, env.workspace_id.as_str())
        .env(rimz::workspace::ENV_PROJECT_ROOT, &env.project_root)
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .spawn()
        .expect("spawn sibling codex");

    // `spawn` returns at fork; wait for the exec so the kernel comm reads
    // `codex` before the hook scans /proc.
    let sibling = SiblingAgent {
        child,
        _script_dir: script_dir,
    };
    let comm_path = format!("/proc/{}/comm", sibling.child.id());
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(5);
    loop {
        match std::fs::read_to_string(&comm_path) {
            Ok(comm) if comm.trim() == "codex" => break,
            _ => {
                assert!(std::time::Instant::now() < deadline, "sibling never exec'd");
                std::thread::sleep(std::time::Duration::from_millis(10));
            }
        }
    }
    sibling
}
