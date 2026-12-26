//! Agent mount-view coverage at the real exec boundary.

use std::collections::BTreeMap;
use std::os::unix::ffi::OsStringExt;
use std::path::{Path, PathBuf};

use rimz::agents::ManualSkill;
use rimz::agents::skills::SkillChain;
use rimz::config::Isolation;
use rimz::harness::launch::ExecRequest;
use rimz::ids::AgentKind;
use rimz::sandbox::{
    AccountViewInputs, Mount, SandboxErr, SandboxInputs, SandboxPlan, SkillInputs, SkipReason,
};

use crate::common::{
    CommandTimeoutExt, Env, exec_args, path_with_front, write_env_dump_shim, write_fake_login_shell,
};

fn available() -> bool {
    match rimz::sandbox::preflight(Isolation::Scoped) {
        Ok(_) => true,
        Err(err) => {
            crate::common::skip(&format!("bubblewrap unusable: {err}"));
            false
        }
    }
}

fn enable(env: &Env) {
    let path = env.rimz_home().join("config.toml");
    std::fs::create_dir_all(path.parent().unwrap()).unwrap();
    std::fs::write(path, "[agents]\nisolation = \"scoped\"\n").unwrap();
}

fn install_skill_pack(home: &Path, source: &Path, name: &str, skills: &[&str]) -> PathBuf {
    std::fs::create_dir_all(source).unwrap();
    std::fs::write(
        source.join("rimz-packs.toml"),
        format!("[[pack]]\nname = '{name}'\ndescription = 'Skills'\npath = '.'\n"),
    )
    .unwrap();
    for skill in skills {
        let dir = source.join("skills").join(skill);
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(
            dir.join("SKILL.md"),
            format!("---\nname: {skill}\ndescription: Pack skill\n---\nSkill."),
        )
        .unwrap();
    }
    rimz::packs::install(home, source).unwrap();
    rimz::packs::resolve(home)
        .packs
        .into_iter()
        .find(|pack| pack.name.as_str() == name)
        .unwrap()
        .root
}

#[test]
#[cfg(target_os = "linux")]
fn scoped_exec_guard_restores_and_records_replacements() {
    scoped_exec_guard_replacement(false);
}

#[test]
#[cfg(target_os = "linux")]
fn scoped_exec_guard_records_helper_spawn_failure_in_doctor() {
    scoped_exec_guard_replacement(true);
}

#[cfg(target_os = "linux")]
fn scoped_exec_guard_replacement(fail_helper: bool) {
    use std::time::{Duration, Instant};

    if !available() {
        return;
    }
    let env = Env::new();
    env.record(&env.project_root);
    enable(&env);
    env.install_agent_hooks("claude");
    crate::common::trust_claude_project(&env, &env.project_root);
    let path = env.home_root.join(".gitconfig");
    std::fs::write(&path, "original\n").unwrap();
    let bin = crate::common::write_long_lived_agent_shim(&env, "claude");
    crate::common::write_path_shim(
        &bin,
        "claude",
        r#"
if [ "$1" = --version ]; then echo 'claude 9.0.0'; exit 0; fi
printf ready > "$RIMZ_TEST_GUARD_READY"
while [ ! -f "$RIMZ_TEST_GUARD_GO" ]; do sleep 0.02; done
if (printf agent >> "$HOME/.gitconfig") 2>/dev/null; then result=writable; else result=readonly; fi
printf '%s' "$result" > "$RIMZ_TEST_GUARD_RESULT"
while [ ! -f "$RIMZ_TEST_GUARD_EXIT" ]; do sleep 0.02; done
"#,
    );
    let ready = env.project_root.join("guard-ready");
    let go = env.project_root.join("guard-go");
    let result = env.project_root.join("guard-result");
    let exit = env.project_root.join("guard-exit");
    let helper_dir = tempfile::tempdir_in(env.rimz_bin().parent().unwrap()).unwrap();
    let helper = helper_dir.path().join("rimz");
    std::fs::hard_link(env.rimz_bin(), &helper).unwrap();
    let mut request = ExecRequest::bare_launch(AgentKind::new_unchecked("claude"), Vec::new());
    request.identity.name = Some("guard-worker".into());
    let mut wrapper = env
        .rimz()
        .args(exec_args(&env, &request))
        .env("PATH", path_with_front(&bin))
        .env("SHELL", write_fake_login_shell(&env, "guard-shell", &[]))
        .env("RIMZ_BIN", &helper)
        .env("RIMZ_TEST_GUARD_READY", &ready)
        .env("RIMZ_TEST_GUARD_GO", &go)
        .env("RIMZ_TEST_GUARD_RESULT", &result)
        .env("RIMZ_TEST_GUARD_EXIT", &exit)
        .spawn()
        .unwrap();
    let deadline = Instant::now() + Duration::from_secs(30);
    while !ready.exists()
        || !rimz::proc::argv(wrapper.id())
            .is_some_and(|argv| argv.iter().any(|arg| arg == "--supervise"))
    {
        assert!(
            wrapper.try_wait().unwrap().is_none(),
            "wrapper exited before park"
        );
        assert!(Instant::now() < deadline, "wrapper never entered park");
        std::thread::sleep(Duration::from_millis(10));
    }
    if fail_helper {
        std::fs::remove_file(&helper).unwrap();
    }
    let sink = rimz::diag::DiagSink::under(
        env.store().paths().root.clone(),
        env.workspace_id.clone(),
        "test",
        None,
    );
    let kind = if fail_helper {
        "scoped_bind_restore_failed"
    } else {
        "scoped_bind_restored"
    };
    std::fs::write(path.with_extension("lock"), "replacement\n").unwrap();
    std::fs::rename(path.with_extension("lock"), &path).unwrap();
    let deadline = Instant::now() + Duration::from_secs(30);
    let event = loop {
        let log = std::fs::read_to_string(sink.log_path().unwrap()).unwrap_or_default();
        if let Some(event) = log
            .lines()
            .filter_map(|line| serde_json::from_str::<serde_json::Value>(line).ok())
            .map(|record| record["event"].clone())
            .find(|event| event["kind"] == kind)
        {
            break event;
        }
        assert!(
            Instant::now() < deadline,
            "protected replacement must produce {kind}: {log}"
        );
        std::thread::sleep(Duration::from_millis(10));
    };
    assert_eq!(event["agent_kind"], "claude");
    assert_eq!(event["agent_name"], "guard-worker");
    assert_eq!(event["paths"], serde_json::json!([path]));
    if fail_helper {
        assert_eq!(
            event["error"],
            "spawning scoped bind helper: No such file or directory (os error 2)"
        );
        assert!(!event["error"].as_str().unwrap().contains("timed out"));
    }
    std::fs::write(&go, "go").unwrap();
    let deadline = Instant::now() + Duration::from_secs(30);
    let observed = loop {
        if let Ok(value) = std::fs::read_to_string(&result)
            && !value.is_empty()
        {
            break value;
        }
        assert!(
            Instant::now() < deadline,
            "provider never attempted its write"
        );
        std::thread::sleep(Duration::from_millis(10));
    };
    assert_eq!(observed, if fail_helper { "writable" } else { "readonly" });
    std::fs::write(&path, "host write\n").unwrap();
    let output = env.rimz().args(["doctor", "--json"]).output().unwrap();
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    let report: serde_json::Value = serde_json::from_slice(&output.stdout).unwrap();
    let row = report["diagnostics"]["incidents"]
        .as_array()
        .unwrap()
        .iter()
        .find(|row| row["kind"] == kind)
        .expect("doctor must list the guard outcome");
    assert_eq!(
        row["state"],
        if fail_helper {
            "investigate"
        } else {
            "recovered"
        }
    );
    std::fs::write(exit, "exit").unwrap();
    let deadline = Instant::now() + Duration::from_secs(30);
    loop {
        if let Some(status) = wrapper.try_wait().unwrap() {
            assert!(status.success());
            break;
        }
        assert!(
            Instant::now() < deadline,
            "wrapper must exit with its provider"
        );
        std::thread::sleep(Duration::from_millis(10));
    }
}

#[test]
#[cfg(target_os = "linux")]
fn scoped_exec_guard_arm_refusal_names_the_limit_without_spawning() {
    if !available() {
        return;
    }
    let env = Env::new();
    env.record(&env.project_root);
    enable(&env);
    let bin = crate::common::write_long_lived_agent_shim(&env, "claude");
    crate::common::write_path_shim(
        &bin,
        "claude",
        "[ \"$1\" = --version ] && exit 1; printf spawned > \"$HOME/provider-spawned\"",
    );
    std::fs::write(env.home_root.join(".gitconfig"), "original").unwrap();
    for (errno, reason) in [
        (
            24,
            "scoped protected-file guard: Too many open files (os error 24); raise fs.inotify.max_user_instances",
        ),
        (
            28,
            "scoped protected-file guard: No space left on device (os error 28); raise fs.inotify.max_user_watches",
        ),
    ] {
        let request = ExecRequest::bare_launch(AgentKind::new_unchecked("claude"), Vec::new());
        let output = env
            .rimz()
            .args(exec_args(&env, &request))
            .env("PATH", path_with_front(&bin))
            .env("SHELL", write_fake_login_shell(&env, "guard-shell", &[]))
            .env("RIMZ_TEST_SCOPED_BIND_ARM_ERRNO", errno.to_string())
            .output()
            .unwrap();
        let stderr = String::from_utf8_lossy(&output.stderr);
        assert!(
            !output.status.success(),
            "unarmed scoped launch must refuse: {stderr}"
        );
        assert_eq!(stderr.lines().last().unwrap(), format!("error: {reason}"));
        assert!(
            !stderr.contains("running bwrap") && !stderr.contains("timed out"),
            "{stderr}"
        );
        assert!(!env.home_root.join("provider-spawned").exists());
    }
}

#[test]
fn provider_sandbox_admits_every_provider_without_a_view() {
    for kind in rimz::agents::known_kinds() {
        assert_eq!(
            rimz::sandbox::preflight_launch(
                Isolation::Sandbox,
                &AgentKind::new_unchecked(kind),
                true,
                ManualSkill::Unsupported,
            )
            .unwrap(),
            None,
            "{kind}"
        );
    }
}

#[test]
fn provider_sandbox_claude_launches_without_host_sandbox_tools() {
    let env = Env::new();
    env.record(&env.project_root);
    let shims = env.home_root.join("native-sandbox-bin");
    std::fs::create_dir(&shims).unwrap();
    let mut request = ExecRequest::bare_launch(AgentKind::new_unchecked("claude"), Vec::new());
    request.identity.params.isolation = Some(Isolation::Sandbox);
    crate::common::write_path_shim(
        &shims,
        "claude",
        "printf '%s\\n' \"$@\" > \"$RIMZ_TEST_AGENT_ENV_DUMP\"",
    );
    let probe = env.home_root.join("provider-argv");
    let output = env
        .rimz()
        .args(exec_args(&env, &request))
        .env("PATH", &shims)
        .env("SHELL", write_fake_login_shell(&env, "native-shell", &[]))
        .env("RIMZ_TEST_AGENT_ENV_DUMP", &probe)
        .bounded_output()
        .unwrap();
    assert!(output.status.success(), "{output:?}");
    let dump = std::fs::read_to_string(probe).unwrap();
    let argv = dump.lines().collect::<Vec<_>>();
    let settings = argv
        .windows(2)
        .find(|pair| pair[0] == "--settings")
        .unwrap()[1];
    let settings: serde_json::Value = serde_json::from_str(settings).unwrap();
    let sandbox = &settings["sandbox"];
    assert_eq!(sandbox["enabled"], true);
    assert_eq!(sandbox.as_object().unwrap().len(), 3);
    assert!(
        sandbox["filesystem"]["allowWrite"]
            .as_array()
            .unwrap()
            .contains(&serde_json::json!(env.store().paths().root))
    );
    assert!(
        sandbox["excludedCommands"]
            .as_array()
            .unwrap()
            .contains(&serde_json::json!("rimz message *"))
    );
}

#[test]
fn provider_sandbox_config_set_does_not_probe() {
    let env = Env::new();
    let shims = env.home_root.join("no-sandbox-tools");
    std::fs::create_dir(&shims).unwrap();
    let output = env
        .rimz()
        .args(["config", "set", "agents.isolation", "sandbox"])
        .env("PATH", &shims)
        .output()
        .unwrap();
    assert!(output.status.success(), "{output:?}");
    assert!(
        std::fs::read_to_string(env.rimz_home().join("config.toml"))
            .unwrap()
            .contains("sandbox")
    );
}

#[cfg(target_os = "linux")]
fn drainer_lease_command(env: &Env) -> std::process::Command {
    env.record(&env.project_root);
    enable(env);
    let shims = env.home_root.join("lease-bin");
    crate::common::write_path_shim(
        &shims,
        "bwrap",
        "while [ \"$1\" != -- ]; do shift; done; shift; exec \"$@\"",
    );
    crate::common::write_path_shim(
        &shims,
        "claude",
        "case \"$1\" in --version) echo 'claude 9.0.0'; exit 0;; auth) exit 0;; esac; printf ready > \"$RIMZ_TEST_PROVIDER_READY\"; while [ ! -f \"$RIMZ_TEST_PROVIDER_EXIT\" ]; do /usr/bin/sleep 0.02; done",
    );
    let request = ExecRequest::bare_launch(AgentKind::new_unchecked("claude"), Vec::new());
    let mut command = env.rimz();
    command
        .args(exec_args(env, &request))
        .env("PATH", path_with_front(&shims))
        .env("SHELL", write_fake_login_shell(env, "lease-shell", &[]))
        .env(
            "RIMZ_TEST_PROVIDER_READY",
            env.project_root.join("provider-ready"),
        )
        .env(
            "RIMZ_TEST_PROVIDER_EXIT",
            env.project_root.join("provider-exit"),
        )
        .env("RIMZ_TEST_HOOK_DRAIN_IDLE_MS", "100");
    command
}

#[test]
#[cfg(target_os = "linux")]
fn hook_drainer_outage_lease_is_released_on_recovery_and_drop() {
    use rimz::harness::drainer_outage::{LeaseRefresh, Tracker, Transition, testkit};
    use std::time::{Duration, Instant};

    let env = Env::new();
    let runtime = env.runtime_paths();
    let mut tracker = Tracker::new(
        &runtime,
        AgentKind::new_unchecked("claude"),
        Some("coder".into()),
    );
    let started = Instant::now() - Duration::from_secs(30);
    let crossed = started + Duration::from_secs(11);
    assert!(matches!(
        tracker.observe(started, crossed, Err("refused".into())),
        Some(Transition::Unreachable {
            recovered_after_ms: None,
            ..
        })
    ));
    let records = testkit::read(&runtime);
    assert_eq!(records.len(), 1);
    assert_eq!(records[0]["agent_name"], "coder");
    assert_eq!(records[0]["agent_kind"], "claude");
    let recovered = crossed + Duration::from_secs(1);
    assert!(matches!(
        tracker.observe(recovered, recovered, Ok(LeaseRefresh::Reconnected)),
        Some(Transition::Unreachable {
            recovered_after_ms: Some(_),
            ..
        })
    ));
    assert_eq!(testkit::read(&runtime).len(), 1);
    let released = recovered + Duration::from_secs(3);
    assert!(
        tracker
            .observe(released, released, Ok(LeaseRefresh::Healthy))
            .is_none()
    );
    assert!(testkit::read(&runtime).is_empty());
    assert!(
        !runtime
            .lane_path("hook-drainer-outages")
            .join(std::process::id().to_string())
            .exists()
    );
    tracker.observe(
        released,
        released + Duration::from_secs(11),
        Err("refused again".into()),
    );
    assert_eq!(testkit::read(&runtime).len(), 1);
    drop(tracker);
    assert!(testkit::read(&runtime).is_empty());
}

#[test]
#[cfg(target_os = "linux")]
fn sandbox_wrapper_keeps_and_reconnects_the_host_drainer_until_provider_exit() {
    let env = Env::new();
    let exit = env.project_root.join("provider-exit");
    let wrapper = spawn_parked_drainer_wrapper(&env, drainer_lease_command(&env));
    let socket = env.store().runtime_paths().hook_drainer_socket_path();
    assert!(
        socket.exists(),
        "the host wrapper must establish a lease before starting the sandbox provider"
    );
    // Observe the parked lease beyond the drainer's 100 ms idle deadline.
    std::thread::sleep(std::time::Duration::from_millis(400));
    assert!(
        std::os::unix::net::UnixStream::connect(&socket).is_ok(),
        "a quiet provider must keep the drainer past its idle deadline"
    );
    let stream = std::os::unix::net::UnixStream::connect(&socket).unwrap();
    let pid = nix::sys::socket::getsockopt(&stream, nix::sys::socket::sockopt::PeerCredentials)
        .unwrap()
        .pid();
    drop(stream);
    let spawning =
        rimz::disk::lock::WorkspaceLock::acquire(&env.runtime_paths().hook_drainer_spawn_lock())
            .unwrap();
    nix::sys::signal::kill(
        nix::unistd::Pid::from_raw(pid),
        nix::sys::signal::Signal::SIGKILL,
    )
    .unwrap();
    // Leave polling slack around the 650 ms gap whose diagnostic we assert below.
    std::thread::sleep(std::time::Duration::from_millis(1100));
    drop(spawning);
    wait_for_drainer("wrapper never recorded reconnection", || {
        hook_drainer_diagnostics(&env).iter().any(|event| {
            matches!(
                event,
                rimz::diag::record::DiagEvent::HookDrainerReconnected { .. }
            )
        })
    });
    std::fs::write(exit, "exit").unwrap();
    let output = wrapper.wait_with_output().unwrap();
    assert_drainer_silent(&output);
    let records = hook_drainer_diagnostics(&env);
    assert!(
        matches!(
            records.as_slice(),
            [rimz::diag::record::DiagEvent::HookDrainerReconnected {
                agent_kind, gap_ms, error: Some(error), ..
            }] if agent_kind.as_str() == "claude" && *gap_ms >= 650 && !error.is_empty()
        ),
        "one quiet gap must leave one diagnostic: {records:?}"
    );
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(5);
    while socket.exists() {
        assert!(
            std::time::Instant::now() < deadline,
            "the exited wrapper must release the lease"
        );
        std::thread::sleep(std::time::Duration::from_millis(5));
    }
}

#[cfg(target_os = "linux")]
fn hook_drainer_diagnostics(env: &Env) -> Vec<rimz::diag::record::DiagEvent> {
    use rimz::diag::record::{DiagEnvelope, DiagEvent};

    let workspace = env.resolve_workspace(&env.project_root);
    let sink = rimz::diag::DiagSink::under(
        env.store().paths().root.clone(),
        workspace.workspace_id,
        workspace.session_name,
        None,
    );
    std::fs::read_to_string(sink.log_path().unwrap())
        .unwrap_or_default()
        .lines()
        .filter_map(|line| serde_json::from_str::<DiagEnvelope>(line).ok())
        .map(|record| record.event)
        .filter(|event| {
            matches!(
                event,
                DiagEvent::HookDrainerReconnected { .. } | DiagEvent::HookDrainerUnreachable { .. }
            )
        })
        .collect()
}

#[cfg(target_os = "linux")]
fn assert_drainer_silent(output: &std::process::Output) {
    assert!(output.status.success(), "{output:?}");
    for stream in [&output.stdout, &output.stderr] {
        let text = String::from_utf8_lossy(stream);
        assert!(
            !text.contains("hook drainer"),
            "pane must stay clean: {text}"
        );
    }
}

#[cfg(target_os = "linux")]
fn wait_for_drainer(reason: &str, mut ready: impl FnMut() -> bool) {
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(10);
    while !ready() {
        assert!(std::time::Instant::now() < deadline, "{reason}");
        std::thread::sleep(std::time::Duration::from_millis(5));
    }
}

#[cfg(target_os = "linux")]
fn spawn_parked_drainer_wrapper(
    env: &Env,
    mut command: std::process::Command,
) -> std::process::Child {
    use std::io::Write as _;
    use std::os::unix::net::UnixListener;

    let barrier = env.runtime_paths().sock_dir.join("outage-handoff.sock");
    let listener = UnixListener::bind(&barrier).unwrap();
    listener.set_nonblocking(true).unwrap();
    let wrapper = command
        .env("RIMZ_TEST_DRAINER_LEASE_HANDOVER", &barrier)
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::piped())
        .spawn()
        .unwrap();
    wait_for_drainer("provider did not start", || {
        env.project_root.join("provider-ready").exists()
    });
    let mut release = None;
    wait_for_drainer("parked image never reached the lease handoff", || {
        release = listener.accept().ok().map(|(stream, _)| stream);
        release.is_some()
    });
    let socket_targets = || -> std::collections::BTreeSet<String> {
        std::fs::read_dir(format!("/proc/{}/fd", wrapper.id()))
            .unwrap()
            .flatten()
            .filter_map(|entry| std::fs::read_link(entry.path()).ok())
            .map(|target| target.to_string_lossy().into_owned())
            .filter(|target| target.starts_with("socket:["))
            .collect()
    };
    // The parked image panics when no release arrives within 10 s of its connect, so
    // only the read the release needs runs before it.
    let before_sockets = socket_targets();
    release.unwrap().write_all(&[1]).unwrap();
    let argv = rimz::proc::argv(wrapper.id()).unwrap();
    let state_index = argv.iter().position(|arg| arg == "--supervise").unwrap() + 1;
    let state: serde_json::Value =
        serde_json::from_slice(&std::fs::read(&argv[state_index]).unwrap()).unwrap();
    assert!(
        state["drainer_lease_fd"].as_i64().is_some(),
        "park state must carry the inherited drainer lease fd"
    );
    // Successful handover closes the rendezvous socket and then, after its own lease is
    // answered, the CLOEXEC-adopted inherited lease socket.
    wait_for_drainer("parked image never acquired its own drainer lease", || {
        let now = socket_targets();
        before_sockets.difference(&now).count() >= 2
    });
    wrapper
}

#[cfg(target_os = "linux")]
const QUIET_WRAPPER_MAX_SWITCHES: u64 = 2;

#[cfg(target_os = "linux")]
const QUIET_WRAPPER_MAX_CPU_NS: u64 = 100_000_000;

#[cfg(target_os = "linux")]
#[derive(Clone, Copy, Debug)]
struct MainThreadCounters {
    voluntary_switches: u64,
    cpu_ns: u64,
}

#[cfg(target_os = "linux")]
impl MainThreadCounters {
    fn read(pid: u32) -> Self {
        let status_path = format!("/proc/{pid}/task/{pid}/status");
        let status = std::fs::read_to_string(&status_path)
            .unwrap_or_else(|error| panic!("reading {status_path}: {error}"));
        let voluntary_switches = status
            .lines()
            .find_map(|line| line.strip_prefix("voluntary_ctxt_switches:"))
            .unwrap_or_else(|| {
                panic!("voluntary_ctxt_switches missing from {status_path}:\n{status}")
            })
            .trim()
            .parse::<u64>()
            .unwrap_or_else(|error| {
                panic!("parsing voluntary_ctxt_switches from {status_path}: {error}")
            });
        let schedstat_path = format!("/proc/{pid}/task/{pid}/schedstat");
        let schedstat = std::fs::read_to_string(&schedstat_path)
            .unwrap_or_else(|error| panic!("reading {schedstat_path}: {error}"));
        let cpu_ns = schedstat
            .split_whitespace()
            .next()
            .unwrap_or_else(|| panic!("cpu_ns missing from {schedstat_path}:\n{schedstat}"))
            .parse::<u64>()
            .unwrap_or_else(|error| panic!("parsing cpu_ns from {schedstat_path}: {error}"));
        Self {
            voluntary_switches,
            cpu_ns,
        }
    }

    fn over(wrapper: &mut std::process::Child, window: std::time::Duration) -> Self {
        let before = Self::read(wrapper.id());
        std::thread::sleep(window);
        assert!(
            wrapper.try_wait().unwrap().is_none(),
            "wrapper exited during the sampled window"
        );
        let after = Self::read(wrapper.id());
        Self {
            voluntary_switches: after.voluntary_switches - before.voluntary_switches,
            cpu_ns: after.cpu_ns - before.cpu_ns,
        }
    }

    #[track_caller]
    fn assert_quiet(self, state: &str) {
        assert!(
            self.cpu_ns <= QUIET_WRAPPER_MAX_CPU_NS,
            "wrapper main thread burned CPU {state}: {self:?}"
        );
        assert!(
            self.voluntary_switches <= QUIET_WRAPPER_MAX_SWITCHES,
            "wrapper main thread kept waking {state}: {self:?}"
        );
    }
}

#[cfg(target_os = "linux")]
fn exercise_wrapper_outage(recover: bool) {
    use rimz::diag::record::DiagEvent;
    use rimz::harness::drainer_outage::testkit;
    use std::time::Duration;

    let env = Env::new();
    let mut command = drainer_lease_command(&env);
    command.env("RIMZ_TEST_HOOK_DRAINER_OUTAGE_MS", "300");
    let mut wrapper = spawn_parked_drainer_wrapper(&env, command);
    let runtime = env.runtime_paths();
    let spawning =
        rimz::disk::lock::WorkspaceLock::acquire(&runtime.hook_drainer_spawn_lock()).unwrap();
    let stream =
        std::os::unix::net::UnixStream::connect(runtime.hook_drainer_socket_path()).unwrap();
    let pid = nix::sys::socket::getsockopt(&stream, nix::sys::socket::sockopt::PeerCredentials)
        .unwrap()
        .pid();
    drop(stream);
    nix::sys::signal::kill(
        nix::unistd::Pid::from_raw(pid),
        nix::sys::signal::Signal::SIGKILL,
    )
    .unwrap();
    wait_for_drainer("wrapper never published its prolonged outage", || {
        testkit::read(&runtime).len() == 1 && hook_drainer_diagnostics(&env).len() == 1
    });
    // Keep the crossed state open through several more lease polls.
    std::thread::sleep(Duration::from_millis(650));
    let records = testkit::read(&runtime);
    assert_eq!(records.len(), 1);
    assert_eq!(records[0]["agent_kind"], "claude");
    assert!(records[0]["since_ms"].as_u64().unwrap() > 0);
    assert!(matches!(
        hook_drainer_diagnostics(&env).as_slice(),
        [DiagEvent::HookDrainerUnreachable {
            recovered_after_ms: None,
            ..
        }]
    ));
    let mut post_recovery = None;
    if recover {
        drop(spawning);
        wait_for_drainer("wrapper never recorded recovery", || {
            testkit::read(&runtime).is_empty() && hook_drainer_diagnostics(&env).len() == 2
        });
        assert!(matches!(
            hook_drainer_diagnostics(&env).as_slice(),
            [
                DiagEvent::HookDrainerUnreachable { recovered_after_ms: None, .. },
                DiagEvent::HookDrainerUnreachable {
                    recovered_after_ms: Some(gap_ms), error: Some(error), ..
                },
            ] if *gap_ms >= 300 && !error.is_empty()
        ));
        std::thread::sleep(Duration::from_millis(250));
        post_recovery = Some(MainThreadCounters::over(
            &mut wrapper,
            Duration::from_millis(1600),
        ));
    }
    std::fs::write(env.project_root.join("provider-exit"), "exit").unwrap();
    assert_drainer_silent(&wrapper.wait_with_output().unwrap());
    assert!(testkit::read(&runtime).is_empty());
    assert_eq!(
        hook_drainer_diagnostics(&env).len(),
        if recover { 2 } else { 1 }
    );
    if let Some(after_recovery) = post_recovery {
        after_recovery.assert_quiet("after its drainer outage recovered");
    }
}

#[test]
#[cfg(target_os = "linux")]
fn sandbox_wrapper_records_a_prolonged_drainer_outage_and_its_recovery() {
    exercise_wrapper_outage(true);
}

#[test]
#[cfg(target_os = "linux")]
fn sandbox_wrapper_releases_a_drainer_outage_when_the_provider_exits() {
    exercise_wrapper_outage(false);
}

#[test]
#[cfg(target_os = "linux")]
fn sandbox_wrapper_holds_the_same_drainer_across_the_park_handoff() {
    use std::io::{BufRead as _, BufReader, Write as _};
    use std::os::unix::net::{UnixListener, UnixStream};
    use std::time::{Duration, Instant};

    let env = Env::new();
    let mut command = drainer_lease_command(&env);
    let barrier = env.runtime_paths().sock_dir.join("lease-handoff.sock");
    let listener = UnixListener::bind(&barrier).unwrap();
    listener.set_nonblocking(true).unwrap();
    let mut wrapper = command
        .env("RIMZ_TEST_DRAINER_LEASE_HANDOVER", &barrier)
        .spawn()
        .unwrap();
    let deadline = Instant::now() + Duration::from_secs(10);
    let mut release = loop {
        if let Ok((stream, _)) = listener.accept() {
            break stream;
        }
        assert!(
            wrapper.try_wait().unwrap().is_none(),
            "wrapper exited before the handoff"
        );
        assert!(
            Instant::now() < deadline,
            "parked image never reached the handoff"
        );
        std::thread::sleep(Duration::from_millis(5));
    };
    let socket = env.runtime_paths().hook_drainer_socket_path();
    let probe = || {
        let stream = UnixStream::connect(&socket);
        assert!(
            stream.is_ok(),
            "the parked image must inherit a live drainer lease: {stream:?}"
        );
        let mut stream = stream.unwrap();
        stream
            .set_read_timeout(Some(Duration::from_secs(3)))
            .unwrap();
        let pid = nix::sys::socket::getsockopt(&stream, nix::sys::socket::sockopt::PeerCredentials)
            .unwrap()
            .pid();
        writeln!(
            stream,
            "{}",
            serde_json::json!({"through":0,"reply_for":null})
        )
        .unwrap();
        let mut line = String::new();
        BufReader::new(stream).read_line(&mut line).unwrap();
        serde_json::from_str::<rimz::hook_drain::DrainReceipt>(&line).unwrap();
        pid as u32
    };
    let before = probe();
    // The probe is closed before this window: only the wrapper may keep the lease alive.
    std::thread::sleep(Duration::from_millis(500));
    assert_eq!(
        rimz::proc::process_liveness(before, None),
        rimz::proc::ProcessLiveness::Live,
        "the inherited lease must keep the same drainer alive while the parked image is held"
    );
    assert_eq!(
        probe(),
        before,
        "the same drainer must still answer requests"
    );
    release.write_all(&[1]).unwrap();
    std::fs::write(env.project_root.join("provider-exit"), "exit").unwrap();
    assert!(wrapper.wait().unwrap().success());
    let deadline = Instant::now() + Duration::from_secs(5);
    while rimz::disk::lock::WorkspaceLock::try_acquire(&env.runtime_paths().hook_drainer_lock())
        .unwrap()
        .is_none()
    {
        assert!(
            Instant::now() < deadline,
            "provider exit must release the lease"
        );
        std::thread::sleep(Duration::from_millis(5));
    }
    assert!(
        !socket.exists(),
        "the released drainer must unlink its socket"
    );
}

#[test]
#[cfg(target_os = "linux")]
fn sandbox_wrapper_stays_quiet_while_its_drainer_lease_is_healthy() {
    use std::time::Duration;

    let env = Env::new();
    let exit = env.project_root.join("provider-exit");
    let mut wrapper = spawn_parked_drainer_wrapper(&env, drainer_lease_command(&env));

    std::thread::sleep(Duration::from_millis(250));
    let idle = MainThreadCounters::over(&mut wrapper, Duration::from_millis(1600));

    let socket = env.runtime_paths().hook_drainer_socket_path();
    assert!(
        std::os::unix::net::UnixStream::connect(&socket).is_ok(),
        "healthy drainer lease must stay open during idle window"
    );
    let diagnostics = hook_drainer_diagnostics(&env);
    assert!(
        diagnostics.is_empty(),
        "healthy idle lease must leave no drainer diagnostics: {diagnostics:?}"
    );

    std::fs::write(exit, "exit").unwrap();
    let output = wrapper.wait_with_output().unwrap();
    assert_drainer_silent(&output);
    idle.assert_quiet("while its drainer lease was healthy");
}

#[test]
#[cfg(target_os = "linux")]
fn sandbox_wrapper_does_not_spin_during_a_fast_failing_drainer_gap() {
    use rimz::harness::drainer_outage::testkit;
    use std::time::Duration;

    let env = Env::new();
    let mut command = drainer_lease_command(&env);
    command.env("RIMZ_TEST_HOOK_DRAINER_OUTAGE_MS", "300");
    let mut wrapper = spawn_parked_drainer_wrapper(&env, command);
    let runtime = env.runtime_paths();
    let record_path = env.store().paths().workspace_record.clone();
    let saved_record = std::fs::read(&record_path).unwrap();
    std::fs::remove_file(&record_path).unwrap();
    std::fs::create_dir(&record_path).unwrap();

    let stream =
        std::os::unix::net::UnixStream::connect(runtime.hook_drainer_socket_path()).unwrap();
    let drainer_pid =
        nix::sys::socket::getsockopt(&stream, nix::sys::socket::sockopt::PeerCredentials)
            .unwrap()
            .pid();
    drop(stream);
    nix::sys::signal::kill(
        nix::unistd::Pid::from_raw(drainer_pid),
        nix::sys::signal::Signal::SIGKILL,
    )
    .unwrap();

    wait_for_drainer("wrapper never published its fast-failing outage", || {
        testkit::read(&runtime).len() == 1
    });

    let gap = MainThreadCounters::over(&mut wrapper, Duration::from_millis(650));

    std::fs::remove_dir(&record_path).unwrap();
    std::fs::write(&record_path, &saved_record).unwrap();
    std::fs::write(env.project_root.join("provider-exit"), "exit").unwrap();
    let output = wrapper.wait_with_output().unwrap();
    assert_drainer_silent(&output);
    assert!(
        gap.cpu_ns <= QUIET_WRAPPER_MAX_CPU_NS,
        "wrapper main thread spun through a fast-failing drainer gap: {gap:?}"
    );
}

#[track_caller]
fn child_cap_launch(parent_isolation: Isolation, explicit_host: bool) {
    use rimz::agents::LaunchParams;
    use rimz::store::event::{AgentLaunchPayload, AgentLaunchState, EventEnvelope};

    let env = Env::new();
    env.record(&env.project_root);
    crate::common::write_definition(
        &env,
        "subagents",
        "sysadmin",
        "description: Host worker\nharness: claude\ntools: []\nisolation: host\nmode: yolo",
        "Work.",
    );
    env.install_agent_hooks("claude");
    let store = env.store();
    let maps_scoped_tmp =
        cfg!(target_os = "linux") && parent_isolation == Isolation::Scoped && !explicit_host;
    // A scoped caller's `/tmp` maps to its own temp unit through the host relay.
    let cwd = if maps_scoped_tmp {
        let dir = store.paths().temp_unit_dir(Some("parent")).join("clean");
        std::fs::create_dir_all(&dir).unwrap();
        dir
    } else {
        env.project_root.clone()
    };
    crate::common::trust_claude_project(&env, &cwd);
    let workspace = env.resolve_workspace(&env.project_root);
    store
        .append_event(&EventEnvelope::agent_launched(
            env.workspace_id.clone(),
            &workspace.session_name,
            &AgentKind::new_unchecked("claude"),
            AgentLaunchPayload {
                system_prompt_digest: None,
                agent_id: "parent-session".into(),
                launch_id: Some("parent-launch".into()),
                agent_name: "parent".to_owned(),
                agent_name_explicit: true,
                launch: LaunchParams::default(),
                state: AgentLaunchState::Bound,
                run_id: None,
                pane_id: Some(rimz::ids::PaneId::from_parts(
                    rimz::ids::MuxName::Zellij,
                    "terminal_2",
                )),
                runtime_owner: None,
                worktree_path: Some(env.project_root.display().to_string()),
                worktree_branch: None,
                prompt: None,
                description: None,
            },
        ))
        .unwrap();
    crate::common::room::seed_live_zellij_room(
        store.runtime_paths(),
        &workspace.session_name,
        serde_json::from_value(serde_json::json!([
            {"id":1,"is_plugin":false,"tab_id":1,"title":"rimz-sidebar"},
            {"id":2,"is_plugin":false,"tab_id":1,"title":"sh"}
        ]))
        .unwrap(),
    );
    let shell = write_fake_login_shell(&env, "rimz-test-sh", &[]);
    let presence = env.project_root.join("presence.wasm");
    std::fs::write(&presence, b"test-presence").unwrap();
    if cfg!(target_os = "linux") && parent_isolation == Isolation::Scoped && !available() {
        return;
    }
    let expect_refusal = parent_isolation == Isolation::Sandbox && explicit_host;
    let trace = env.project_root.join("mux.log");
    let binder = (!expect_refusal)
        .then(|| crate::common::room::bind_child_panes(&store, &trace, &workspace.session_name));
    let (succeeded, stderr) = if cfg!(target_os = "linux") && parent_isolation == Isolation::Scoped
    {
        enable(&env);
        crate::common::trust_claude_project(&env, &env.project_root);
        let shims = env.home_root.join("scoped-cap-shims");
        let err_file = env.project_root.join("subagent.err");
        let code_file = env.project_root.join("subagent.code");
        let extra_flag = if explicit_host {
            "--isolation host"
        } else {
            "--cwd /tmp/clean"
        };
        crate::common::write_path_shim(
            &shims,
            "claude",
            &format!(
                r#"
if [ "$1" = --version ]; then echo 'claude 9.0.0'; exit 0; fi
"$RIMZ_TEST_BIN" --mux zellij subagents sysadmin work {extra_flag} 2> "$RIMZ_TEST_ERR"
printf '%s' "$?" > "$RIMZ_TEST_CODE"
"#
            ),
        );
        let mut request = ExecRequest::bare_launch(AgentKind::new_unchecked("claude"), Vec::new());
        request.identity.launch_id = Some("parent-launch".into());
        request.identity.name = Some("parent".into());
        let mut command = env.rimz();
        command
            .args(exec_args(&env, &request))
            .env("RIMZ_TEST_BIN", env.rimz_bin())
            .env("RIMZ_TEST_ERR", &err_file)
            .env("RIMZ_TEST_CODE", &code_file)
            .env("SHELL", shell)
            .env("PATH", path_with_front(&shims))
            .env(
                "RIMZ_ZELLIJ_BIN",
                crate::common::cargo_bin("zellij-trace", env!("CARGO_BIN_EXE_zellij-trace")),
            )
            .env("RIMZ_TEST_ZELLIJ_LOG", env.project_root.join("mux.log"))
            .env("RIMZ_PRESENCE_PLUGIN", presence)
            .env("ZELLIJ_PANE_ID", "2")
            .env("ZELLIJ_SESSION_NAME", &workspace.session_name)
            .env(
                "RIMZ_TEST_ZELLIJ_LIST_SESSIONS",
                format!("{} [Created 1s ago]\n", workspace.session_name),
            )
            .env(
                "RIMZ_TEST_ZELLIJ_LIST_PANES",
                crate::common::room::MATERIALIZED_ROOM_PANES,
            );
        let wrapper_output = command.bounded_output().unwrap();
        assert!(
            wrapper_output.status.success(),
            "wrapper failed: {}",
            String::from_utf8_lossy(&wrapper_output.stderr)
        );
        (
            std::fs::read_to_string(&code_file).unwrap() == "0",
            std::fs::read_to_string(&err_file).unwrap(),
        )
    } else {
        let shim = crate::common::write_failing_agent_shim(&env, "claude", 1);
        let mut command = env.rimz();
        command.args(["--mux", "zellij", "subagents", "sysadmin", "work"]);
        if explicit_host {
            command.args(["--isolation", "host"]);
        }
        command
            .env("RIMZ_ISOLATION", parent_isolation.to_string())
            .env(rimz::harness::launch::ENV_AGENT_KIND, "claude")
            .env(rimz::harness::launch::ENV_AGENT_ID, "parent-launch")
            .env(rimz::harness::launch::ENV_AGENT_NAME, "parent")
            .env("SHELL", shell)
            .env("PATH", path_with_front(&shim))
            .env(
                "RIMZ_ZELLIJ_BIN",
                crate::common::cargo_bin("zellij-trace", env!("CARGO_BIN_EXE_zellij-trace")),
            )
            .env("RIMZ_TEST_ZELLIJ_LOG", env.project_root.join("mux.log"))
            .env("RIMZ_PRESENCE_PLUGIN", presence)
            .env("ZELLIJ_PANE_ID", "2")
            .env(
                "RIMZ_TEST_ZELLIJ_LIST_SESSIONS",
                format!("{} [Created 1s ago]\n", workspace.session_name),
            )
            .env(
                "RIMZ_TEST_ZELLIJ_LIST_PANES",
                crate::common::room::MATERIALIZED_ROOM_PANES,
            );
        let output = command.bounded_output().unwrap();
        (
            output.status.success(),
            String::from_utf8_lossy(&output.stderr).into_owned(),
        )
    };
    if expect_refusal {
        assert!(!succeeded, "{stderr}");
        assert!(
            stderr.contains("sandbox parent")
                && stderr.contains("--isolation host")
                && stderr.contains("launch it from a host agent or a host shell")
                && !stderr.contains("a subagent never runs looser than its parent"),
            "{stderr}"
        );
        let events = store.read_events().unwrap();
        assert_eq!(events.len(), 1, "events={events:?}");
        return;
    }
    assert!(succeeded, "{stderr}");
    drop(binder);
    assert!(
        stderr.contains(
            "sysadmin runs in auto mode: its definition asks for yolo, and a subagent never runs looser than its parent"
        ),
        "{stderr}"
    );
    let agents = store.snapshot().unwrap().agents;
    let child = agents
        .iter()
        .find(|agent| agent.profile.as_deref() == Some("sysadmin"))
        .unwrap();
    assert_eq!(child.mode, Some(rimz::agents::PermissionMode::Auto));
    let runs = rimz::harness::run::list(store.paths()).unwrap();
    assert_eq!(runs.len(), 1);
    assert_eq!(runs[0].permission_mode, rimz::agents::PermissionMode::Auto);
    if parent_isolation == Isolation::Sandbox {
        assert!(
            stderr.lines().any(|line| {
                line.contains("sysadmin runs sandbox: its definition asks for host isolation")
                    && !line.contains("a subagent never runs looser than its parent")
            }),
            "{stderr}"
        );
        assert_eq!(child.isolation, Some(Isolation::Sandbox));
    } else {
        assert!(
            !stderr.contains("isolation"),
            "scoped parent must emit no isolation clamp notice: {stderr}"
        );
        assert_eq!(
            child.isolation,
            explicit_host.then_some(Isolation::Host),
            "scoped parent must leave child isolation unrecorded unless explicit"
        );
    }
    if maps_scoped_tmp {
        assert_eq!(child.worktree_path.as_deref(), cwd.to_str());
        let trace = std::fs::read_to_string(env.project_root.join("mux.log")).unwrap();
        assert!(
            trace.contains(&format!("\t--cwd\t{}\t", cwd.display())),
            "{trace}"
        );
    }
}

#[test]
fn sandbox_parent_refuses_explicit_host_subagent_without_launch_event() {
    child_cap_launch(Isolation::Sandbox, true);
}

#[test]
fn sandbox_parent_clamps_host_profile_subagent_and_records_override() {
    child_cap_launch(Isolation::Sandbox, false);
}

#[test]
fn scoped_parent_launches_host_subagent_without_clamping() {
    child_cap_launch(Isolation::Scoped, false);
    child_cap_launch(Isolation::Scoped, true);
}

fn permission_cap_command(env: &Env, mode: rimz::agents::PermissionMode) -> std::process::Command {
    use rimz::agents::LaunchParams;
    use rimz::store::event::{AgentLaunchPayload, AgentLaunchState, EventEnvelope};

    env.record(&env.project_root);
    env.install_agent_hooks("claude");
    let store = env.store();
    let workspace = env.resolve_workspace(&env.project_root);
    store
        .append_event(&EventEnvelope::agent_launched(
            env.workspace_id.clone(),
            &workspace.session_name,
            &AgentKind::new_unchecked("claude"),
            AgentLaunchPayload {
                system_prompt_digest: None,
                agent_id: "parent-session".into(),
                launch_id: Some("parent-launch".into()),
                agent_name: "parent".into(),
                agent_name_explicit: true,
                launch: LaunchParams {
                    mode: Some(mode),
                    ..Default::default()
                },
                state: AgentLaunchState::Bound,
                run_id: None,
                pane_id: Some(rimz::ids::PaneId::from_parts(
                    rimz::ids::MuxName::Zellij,
                    "terminal_2",
                )),
                runtime_owner: None,
                worktree_path: Some(env.project_root.display().to_string()),
                worktree_branch: None,
                prompt: None,
                description: None,
            },
        ))
        .unwrap();
    crate::common::room::seed_live_zellij_room(
        store.runtime_paths(),
        &workspace.session_name,
        serde_json::from_value(serde_json::json!([
            {"id":1,"is_plugin":false,"tab_id":1,"title":"rimz-sidebar"},
            {"id":2,"is_plugin":false,"tab_id":1,"title":"sh"}
        ]))
        .unwrap(),
    );
    let mut command = env.rimz();
    command
        .args(["--mux", "zellij"])
        .env("RIMZ_ISOLATION", "host")
        .env(rimz::harness::launch::ENV_AGENT_KIND, "claude")
        .env(rimz::harness::launch::ENV_AGENT_ID, "parent-launch")
        .env(rimz::harness::launch::ENV_AGENT_NAME, "parent")
        .env(
            "RIMZ_ZELLIJ_BIN",
            crate::common::cargo_bin("zellij-trace", env!("CARGO_BIN_EXE_zellij-trace")),
        )
        .env("RIMZ_TEST_ZELLIJ_LOG", env.project_root.join("mux.log"))
        .env("ZELLIJ_PANE_ID", "2")
        .env(
            "RIMZ_TEST_ZELLIJ_LIST_SESSIONS",
            format!("{} [Created 1s ago]\n", workspace.session_name),
        )
        .env(
            "RIMZ_TEST_ZELLIJ_LIST_PANES",
            crate::common::room::MATERIALIZED_ROOM_PANES,
        );
    command
}

#[test]
fn auto_parent_refuses_explicit_yolo_subagent_without_launch_event() {
    let env = Env::new();
    let mut command = permission_cap_command(&env, rimz::agents::PermissionMode::Auto);
    let store = env.store();
    let before = store.read_events().unwrap().len();
    let output = command
        .args(["subagents", "claude", "work", "--yolo"])
        .bounded_output()
        .unwrap();
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(!output.status.success(), "{stderr}");
    for text in [
        "requested yolo mode",
        "parent",
        "auto",
        "a subagent never runs looser than its parent",
        "--yolo",
        "mode: yolo",
    ] {
        assert!(stderr.contains(text), "{stderr}");
    }
    assert_eq!(store.read_events().unwrap().len(), before);
}

#[test]
fn parent_message_refuses_to_resume_a_child_above_its_current_mode() {
    use rimz::agents::{AgentLifecycleObservation, LaunchParams, LifecycleSignal, PermissionMode};
    use rimz::store::event::{AgentLaunchPayload, AgentLaunchState, EventEnvelope};

    let env = Env::new();
    let mut command = permission_cap_command(&env, PermissionMode::Ask);
    let store = env.store();
    let workspace = env.resolve_workspace(&env.project_root);
    store
        .append_event(&EventEnvelope::agent_launched(
            env.workspace_id.clone(),
            &workspace.session_name,
            &AgentKind::new_unchecked("claude"),
            AgentLaunchPayload {
                system_prompt_digest: None,
                agent_id: "child-session".into(),
                launch_id: Some("child-launch".into()),
                agent_name: "otter".into(),
                agent_name_explicit: true,
                launch: LaunchParams {
                    mode: Some(PermissionMode::Yolo),
                    parent_agent_id: Some("parent-session".into()),
                    parent_agent_kind: Some(AgentKind::new_unchecked("claude")),
                    launch_depth: Some(1),
                    ..Default::default()
                },
                state: AgentLaunchState::Bound,
                run_id: None,
                pane_id: None,
                runtime_owner: None,
                worktree_path: Some(env.project_root.display().to_string()),
                worktree_branch: None,
                prompt: None,
                description: None,
            },
        ))
        .unwrap();
    store
        .append_event(&EventEnvelope::agent_lifecycle(
            env.workspace_id.clone(),
            &workspace.session_name,
            "claude",
            "test-ended",
            &AgentLifecycleObservation::new(Some("child-session".into()), LifecycleSignal::Ended),
        ))
        .unwrap();
    let before = store.read_events().unwrap().len();
    let output = command
        .args(["message", "@otter", "Follow up."])
        .bounded_output()
        .unwrap();
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(!output.status.success(), "{stderr}");
    for text in ["cannot resume @otter", "yolo", "ask", "launch a new child"] {
        assert!(stderr.contains(text), "{stderr}");
    }
    assert!(
        store.read_events().unwrap()[before..]
            .iter()
            .all(|event| event.method != "agent.launched")
    );
}

#[test]
fn parent_message_isolation_cap_applies_only_under_sandbox_parent() {
    use rimz::agents::{AgentLifecycleObservation, LaunchParams, LifecycleSignal, PermissionMode};
    use rimz::store::event::{AgentLaunchPayload, AgentLaunchState, EventEnvelope};

    let cases = [
        (Isolation::Sandbox, Some(Isolation::Host), true, false),
        (Isolation::Sandbox, None, false, true),
        (Isolation::Scoped, Some(Isolation::Host), false, false),
        (Isolation::Scoped, None, false, false),
    ];
    let mut outcomes = Vec::new();
    for (parent_isolation, child_isolation, _, _) in cases {
        let env = Env::new();
        let shim = crate::common::write_failing_agent_shim(&env, "claude", 1);
        let mut command = permission_cap_command(&env, PermissionMode::Auto);
        command
            .env("RIMZ_ISOLATION", parent_isolation.to_string())
            .env("PATH", path_with_front(&shim));
        let store = env.store();
        let workspace = env.resolve_workspace(&env.project_root);
        store
            .append_event(&EventEnvelope::agent_launched(
                env.workspace_id.clone(),
                &workspace.session_name,
                &AgentKind::new_unchecked("claude"),
                AgentLaunchPayload {
                    system_prompt_digest: None,
                    agent_id: "child-session".into(),
                    launch_id: Some("child-launch".into()),
                    agent_name: "otter".into(),
                    agent_name_explicit: true,
                    launch: LaunchParams {
                        mode: Some(PermissionMode::Auto),
                        isolation: child_isolation,
                        parent_agent_id: Some("parent-session".into()),
                        parent_agent_kind: Some(AgentKind::new_unchecked("claude")),
                        launch_depth: Some(1),
                        ..Default::default()
                    },
                    state: AgentLaunchState::Bound,
                    run_id: None,
                    pane_id: None,
                    runtime_owner: None,
                    worktree_path: Some(env.project_root.display().to_string()),
                    worktree_branch: None,
                    prompt: None,
                    description: None,
                },
            ))
            .unwrap();
        store
            .append_event(&EventEnvelope::agent_lifecycle(
                env.workspace_id.clone(),
                &workspace.session_name,
                "claude",
                "test-ended",
                &AgentLifecycleObservation::new(
                    Some("child-session".into()),
                    LifecycleSignal::Ended,
                ),
            ))
            .unwrap();
        let before = store.read_events().unwrap().len();
        let output = command
            .args(["message", "@otter", "Follow up."])
            .bounded_output()
            .unwrap();
        let stderr = String::from_utf8_lossy(&output.stderr);
        assert!(!output.status.success(), "{stderr}");
        let refused_on_isolation = stderr.contains("sandbox parent")
            && stderr.contains("--isolation host")
            && !stderr.contains("a subagent never runs looser than its parent");
        let clamped_to_sandbox = stderr
            .contains("runs sandbox: machine policy asks for host isolation")
            && !stderr.contains("a subagent never runs looser than its parent");
        if !refused_on_isolation {
            assert!(
                !stderr.contains("is unavailable"),
                "unexpected isolation refusal for ({parent_isolation}, {child_isolation:?}): {stderr}"
            );
            if !clamped_to_sandbox {
                assert!(
                    !stderr.contains("isolation"),
                    "unexpected isolation note for ({parent_isolation}, {child_isolation:?}): {stderr}"
                );
            }
        }
        let after = store.read_events().unwrap();
        assert!(
            after[before..]
                .iter()
                .all(|event| event.method != "agent.launched"),
            "events={:?}",
            &after[before..]
        );
        outcomes.push((
            parent_isolation,
            child_isolation,
            refused_on_isolation,
            clamped_to_sandbox,
        ));
    }
    assert_eq!(outcomes, cases);
}

fn environment(env: &Env) -> BTreeMap<String, String> {
    [
        ("HOME", env.home_root.clone()),
        ("XDG_CONFIG_HOME", env.config_root()),
        ("XDG_RUNTIME_DIR", env.runtime_root.clone()),
        ("RIMZ_HOME", env.rimz_home()),
        ("XDG_STATE_HOME", env.state_root()),
        ("TMPDIR", "/tmp".into()),
    ]
    .into_iter()
    .map(|(key, path)| (key.to_owned(), path.display().to_string()))
    .collect()
}

fn ssh_config_plan(env: &Env, source: &Path) -> SandboxPlan {
    let state = env.store();
    rimz::sandbox::plan(&SandboxInputs {
        env: &environment(env),
        cwd: &env.project_root,
        project_root: &env.project_root,
        worktree: None,
        checkout: None,
        add_dirs: &[],
        tmp_dir: &state.paths().temp_unit_dir(None),
        skills_dir: &state.paths().skills_dir,
        ssh_config_file: source,
        ssh_config_copies_dir: &state.paths().ssh_config_copies_dir,
        provider_home: None,
        provider_home_env_keys: &[],
        default_home: None,
        skills: SkillInputs {
            kind: "claude",
            home: None,
            manual: ManualSkill::Frontmatter,
            withheld: &[],
            callable: None,
            grant: None,
        },
        host_mnt_ns: None,
        host_relay: None,
    })
    .unwrap()
}

struct AccountViewFixture {
    env: Env,
    copies_dir: PathBuf,
    default_dir: PathBuf,
    solo_dir: PathBuf,
    work_dir: PathBuf,
    file_binds: Vec<(PathBuf, PathBuf)>,
    ssh_root: PathBuf,
}

impl AccountViewFixture {
    fn new() -> Self {
        let env = Env::new();
        let copies_dir = env.store().paths().ssh_config_copies_dir.clone();
        let default_dir = env.home_root.join(".gemini/antigravity-cli");
        let solo_dir = env.home_root.join("accounts/solo");
        let work_dir = env.home_root.join("accounts/work");
        std::fs::create_dir_all(&solo_dir).unwrap();
        std::fs::create_dir_all(&work_dir).unwrap();
        let token_src = work_dir.join("antigravity-oauth-token");
        let id_src = work_dir.join("installation_id");
        std::fs::write(&token_src, "work-token").unwrap();
        std::fs::write(&id_src, "work-id").unwrap();
        let file_binds = vec![
            (token_src, default_dir.join("antigravity-oauth-token")),
            (id_src, default_dir.join("installation_id")),
        ];

        let include_dir = env.home_root.join("account-ssh.d");
        std::fs::create_dir(&include_dir).unwrap();
        std::fs::write(
            include_dir.join("10-host.conf"),
            "Host example.invalid\n  User alice\n",
        )
        .unwrap();
        let ssh_root = env.home_root.join("account-ssh_config");
        std::fs::write(&ssh_root, "Include account-ssh.d/*.conf\n").unwrap();

        Self {
            env,
            copies_dir,
            default_dir,
            solo_dir,
            work_dir,
            file_binds,
            ssh_root,
        }
    }

    fn plan(
        &self,
        account_dir: &Path,
        file_binds: &[(PathBuf, PathBuf)],
        ssh_config_file: &Path,
    ) -> Result<rimz::sandbox::AccountView, SandboxErr> {
        rimz::sandbox::plan_account_view(&AccountViewInputs {
            account_dir,
            target: &self.default_dir,
            file_binds,
            ssh_config_file,
            ssh_config_copies_dir: &self.copies_dir,
        })
    }

    fn plan_shared(
        &self,
        ssh_config_file: &Path,
    ) -> Result<rimz::sandbox::AccountView, SandboxErr> {
        self.plan(&self.work_dir, &self.file_binds, ssh_config_file)
    }

    fn plan_standalone(
        &self,
        account_dir: &Path,
        ssh_config_file: &Path,
    ) -> Result<rimz::sandbox::AccountView, SandboxErr> {
        self.plan(account_dir, &[], ssh_config_file)
    }

    fn file_bind_mounts(&self) -> Vec<Mount> {
        self.file_binds
            .iter()
            .map(|(source, target)| Mount::Bind {
                source: source.clone(),
                target: target.clone(),
            })
            .collect()
    }
}

#[test]
fn sandbox_ssh_config_captures_regular_targets_without_writes() {
    use std::os::unix::fs::{PermissionsExt, symlink};

    let env = Env::new();
    let state = env.store();
    let real = env.home_root.join("system-ssh");
    std::fs::create_dir(&real).unwrap();
    let source = env.home_root.join("ssh_config");
    let root = env.home_root.join("system-ssh.conf");
    symlink(&root, &source).unwrap();
    std::fs::write(
        &root,
        "# root\r\ninclude=\"system-ssh/*.conf\" missing.conf\nInclude ~/.ssh/config\nInclude absent-*.conf",
    )
    .unwrap();
    std::fs::set_permissions(&root, std::fs::Permissions::from_mode(0o644)).unwrap();
    let regular = real.join("10-regular.conf");
    let nested_dir = env.home_root.join("nested config");
    std::fs::create_dir(&nested_dir).unwrap();
    let nested = nested_dir.join("10-regular.conf");
    let regular_text = format!(
        "Host nomatch.invalid\n  INCLUDE \"{}\"\nInclude ssh_config\n",
        nested.display()
    );
    std::fs::write(&regular, &regular_text).unwrap();
    std::fs::set_permissions(&regular, std::fs::Permissions::from_mode(0o664)).unwrap();
    let outside = env.home_root.join("outside.conf");
    let outside_text = "include='relative file.conf'\n";
    std::fs::write(&outside, outside_text).unwrap();
    std::fs::set_permissions(&outside, std::fs::Permissions::from_mode(0o600)).unwrap();
    std::fs::write(&nested, "Include outside.conf\n").unwrap();
    std::fs::set_permissions(&nested, std::fs::Permissions::from_mode(0o644)).unwrap();
    let relative = env.home_root.join("relative file.conf");
    std::fs::write(&relative, "Include system-ssh/10-regular.conf\r\n").unwrap();
    std::fs::set_permissions(&relative, std::fs::Permissions::from_mode(0o644)).unwrap();
    symlink(&outside, real.join("20-linked.conf")).unwrap();
    symlink(real.join("absent"), real.join("30-dangling.conf")).unwrap();
    std::fs::create_dir(real.join("40-directory.conf")).unwrap();
    nix::unistd::mkfifo(
        &real.join("50-fifo.conf"),
        nix::sys::stat::Mode::S_IRUSR | nix::sys::stat::Mode::S_IWUSR,
    )
    .unwrap();

    let plan = ssh_config_plan(&env, &source);
    assert_eq!(plan.copies.len(), 1, "the Include graph needs one mirror");
    let copy = &plan.copies[0];
    assert_eq!(copy.source, source);
    assert_eq!(
        copy.target.parent().unwrap(),
        state.paths().ssh_config_copies_dir
    );
    let mirrors: BTreeMap<_, _> = plan
        .plan
        .mounts
        .iter()
        .filter_map(|mount| match mount {
            rimz::sandbox::Mount::RoBind { source, target }
                if source.parent() == Some(copy.target.as_path()) =>
            {
                Some((target.clone(), source.clone()))
            }
            _ => None,
        })
        .collect();
    assert_eq!(mirrors.len(), 1, "only the rewritten root must be bound");
    let root_copy = &mirrors[&root.canonicalize().unwrap()];
    assert_eq!(
        plan.plan.mounts.last(),
        Some(&rimz::sandbox::Mount::RoBind {
            source: root_copy.clone(),
            target: root.canonicalize().unwrap(),
        })
    );
    assert!(!state.paths().ssh_config_copies_dir.exists());
    assert!(!plan.plan.host_bound_paths().contains(&copy.target));
    let repeated = ssh_config_plan(&env, &source);
    assert_eq!(repeated.copies[0].target, copy.target);
    assert_eq!(repeated.plan.mounts, plan.plan.mounts);
    let extra_dangling = real.join("60-new-dangling.conf");
    symlink(real.join("absent"), &extra_dangling).unwrap();
    assert_ne!(ssh_config_plan(&env, &source).copies[0].target, copy.target);
    std::fs::remove_file(extra_dangling).unwrap();
    std::fs::set_permissions(&regular, std::fs::Permissions::from_mode(0o644)).unwrap();
    assert_eq!(ssh_config_plan(&env, &source).copies[0].target, copy.target);
    std::fs::write(&regular, "Host edited-after-plan\n").unwrap();
    assert_ne!(ssh_config_plan(&env, &source).copies[0].target, copy.target);

    rimz::sandbox::apply(&plan).unwrap();
    rimz::sandbox::apply(&plan).unwrap();
    assert_eq!(std::fs::read_dir(&copy.target).unwrap().count(), 5);
    let root_bytes = std::fs::read_to_string(root_copy).unwrap();
    let root_paths = shlex::split(root_bytes.lines().nth(1).unwrap()).unwrap();
    assert_eq!(root_paths.len(), 6);
    let regular_copy = Path::new(&root_paths[1]);
    let outside_copy = Path::new(&root_paths[2]);
    let nested_copy = shlex::split(
        std::fs::read_to_string(regular_copy)
            .unwrap()
            .lines()
            .nth(1)
            .unwrap(),
    )
    .unwrap()[1]
        .clone();
    let relative_copy =
        shlex::split(std::fs::read_to_string(outside_copy).unwrap().trim_end()).unwrap()[1].clone();
    assert_eq!(
        root_bytes,
        format!(
            "# root\r\nInclude \"{}\" \"{}\" \"{}\" \"{}\" \"{}\"\nInclude \"~/.ssh/config\"\n# Include absent-*.conf",
            regular_copy.display(),
            outside_copy.display(),
            real.join("30-dangling.conf").display(),
            real.join("40-directory.conf").display(),
            real.join("50-fifo.conf").display(),
        )
    );
    for (path, bytes, mode) in [
        (root_copy.as_path(), root_bytes, 0o644),
        (
            regular_copy,
            format!(
                "Host nomatch.invalid\nInclude \"{nested_copy}\"\nInclude \"{}\"\n",
                root_copy.display()
            ),
            0o644,
        ),
        (
            outside_copy,
            format!("Include \"{relative_copy}\"\n"),
            0o600,
        ),
        (
            Path::new(&nested_copy),
            format!("Include \"{}\"\n", outside_copy.display()),
            0o644,
        ),
        (
            Path::new(&relative_copy),
            format!("Include \"{}\"\n", regular_copy.display()),
            0o644,
        ),
    ] {
        assert_eq!(path.parent(), Some(copy.target.as_path()));
        assert!(std::fs::symlink_metadata(path).unwrap().is_file());
        assert_eq!(std::fs::read_to_string(path).unwrap(), bytes);
        assert_eq!(
            std::fs::metadata(path).unwrap().permissions().mode() & 0o777,
            mode
        );
    }

    let empty = env.home_root.join("empty-ssh");
    std::fs::write(&empty, "Host *\n  Port 22\n").unwrap();
    let skipped = env.home_root.join("skipped-ssh");
    std::fs::create_dir(&skipped).unwrap();
    symlink(real.join("absent"), skipped.join("dangling.conf")).unwrap();
    std::fs::create_dir(skipped.join("directory.conf")).unwrap();
    let skipped_root = env.home_root.join("skipped-ssh.conf");
    std::fs::write(
        &skipped_root,
        "Include skipped-ssh/* system-ssh/50-fifo.conf ~/.ssh/config\n",
    )
    .unwrap();
    for source in [env.home_root.join("missing-ssh"), empty, real, skipped_root] {
        let plan = ssh_config_plan(&env, &source);
        assert!(plan.copies.is_empty(), "{}", source.display());
        assert!(!plan.plan.mounts.iter().any(|mount| matches!(mount,
            rimz::sandbox::Mount::RoBind { target, .. } if target == &source
        )));
    }
}

#[test]
fn sandbox_ssh_config_skips_unusable_sources() {
    let env = Env::new();
    let source = env.home_root.join("ssh_config");
    std::fs::write(&source, "Include *.conf\n").unwrap();
    let entry = env.home_root.join("unusable.conf");
    std::fs::create_dir(&entry).unwrap();
    let readable = env.home_root.join("readable.conf");
    std::fs::write(&readable, "Host readable\n").unwrap();
    let plan = ssh_config_plan(&env, &source);
    assert_eq!(
        plan.copies.len(),
        1,
        "readable includes must survive a bad sibling"
    );
    rimz::sandbox::apply(&plan).unwrap();
    assert_eq!(
        std::fs::read_dir(&plan.copies[0].target).unwrap().count(),
        2
    );
    let Some(rimz::sandbox::Mount::RoBind {
        source: root_copy,
        target,
    }) = plan.plan.mounts.last()
    else {
        panic!("missing root mirror");
    };
    assert_eq!(target, &source.canonicalize().unwrap());
    let root_bytes = std::fs::read_to_string(root_copy).unwrap();
    let paths = shlex::split(root_bytes.trim_end()).unwrap();
    assert_eq!(paths.len(), 3);
    let readable_copy = Path::new(&paths[1]);
    assert_eq!(
        readable_copy.parent(),
        Some(plan.copies[0].target.as_path())
    );
    assert_eq!(
        std::fs::read_to_string(readable_copy).unwrap(),
        "Host readable\n"
    );
    assert_eq!(
        root_bytes,
        format!(
            "Include \"{}\" \"{}\"\n",
            readable_copy.display(),
            entry.display()
        )
    );
    std::fs::remove_file(&source).unwrap();
    std::fs::create_dir(&source).unwrap();
    let plan = ssh_config_plan(&env, &source);
    assert!(plan.copies.is_empty());
}

#[cfg(target_os = "linux")]
fn ssh_config_available() -> bool {
    if !available() {
        return false;
    }
    match std::process::Command::new("ssh").arg("-V").output() {
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
            crate::common::skip("ssh not on PATH");
            return false;
        }
        result => assert!(result.unwrap().status.success()),
    }
    true
}

#[test]
#[cfg(target_os = "linux")]
fn sandbox_ssh_config_accepts_root_owned_host_includes() {
    use std::os::unix::fs::MetadataExt;

    if !ssh_config_available() {
        return;
    }
    let source = Path::new("/etc/ssh/ssh_config");
    let env = Env::new();
    let plan = ssh_config_plan(&env, source);
    let uid = nix::unistd::getuid().as_raw();
    if plan.copies.is_empty() || std::fs::metadata(source).unwrap().uid() == uid {
        crate::common::skip("no system SSH include owned by another uid");
        return;
    }
    rimz::sandbox::apply(&plan).unwrap();
    let entries: Vec<_> = std::fs::read_dir(&plan.copies[0].target)
        .unwrap()
        .map(|entry| entry.unwrap().path())
        .collect();
    let mut command = vec![
        "/bin/sh".into(),
        "-c".into(),
        "ssh -G rimz-scoped-ssh.invalid >/dev/null && cat /etc/ssh/ssh_config && printf '\\0' && stat -Lc '%u %a' -- \"$@\"".into(),
        "ssh-config-view".into(),
    ];
    command.extend(entries.iter().map(|path| path.display().to_string()));
    let argv = rimz::sandbox::bwrap_argv(
        &rimz::sandbox::preflight(Isolation::Scoped)
            .unwrap()
            .unwrap(),
        &plan.plan,
        &env.project_root,
        &command,
    );
    let output = std::process::Command::new(&argv[0])
        .args(&argv[1..])
        .bounded_output()
        .unwrap();
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    let stdout = String::from_utf8(output.stdout).unwrap();
    let (root_bytes, stats) = stdout.split_once('\0').unwrap();
    let included_copies: Vec<_> = root_bytes
        .lines()
        .filter_map(shlex::split)
        .filter(|args| args.first().is_some_and(|keyword| keyword == "Include"))
        .flat_map(|args| args.into_iter().skip(1))
        .collect();
    assert!(!included_copies.is_empty());
    assert!(
        included_copies
            .iter()
            .all(|path| entries.contains(&PathBuf::from(path)))
    );
    assert_eq!(stats.lines().count(), entries.len());
    for line in stats.lines() {
        let (owner, mode) = line.split_once(' ').unwrap();
        assert_eq!(owner.parse::<u32>().unwrap(), uid);
        assert_eq!(u32::from_str_radix(mode, 8).unwrap() & 0o022, 0);
    }
}

#[test]
#[cfg(target_os = "linux")]
fn sandbox_ssh_config_accepts_nested_root_owned_include_in_inactive_host() {
    use std::os::unix::fs::MetadataExt;

    if !ssh_config_available() {
        return;
    }
    let host_config = Path::new("/etc/ssh/ssh_config");
    if !host_config.is_file()
        || std::fs::metadata(host_config).unwrap().uid() == nix::unistd::getuid().as_raw()
    {
        crate::common::skip("no system SSH include owned by another uid");
        return;
    }
    let env = Env::new();
    let root = env.home_root.join("ssh_config");
    let nested = env.home_root.join("nested.conf");
    std::fs::write(&root, format!("Include {}\n", nested.display())).unwrap();
    std::fs::write(
        &nested,
        "Host nomatch.invalid\n  Include /etc/ssh/ssh_config\n",
    )
    .unwrap();
    let plan = ssh_config_plan(&env, &root);
    rimz::sandbox::apply(&plan).unwrap();
    let argv = rimz::sandbox::bwrap_argv(
        &rimz::sandbox::preflight(Isolation::Scoped)
            .unwrap()
            .unwrap(),
        &plan.plan,
        &env.project_root,
        &[
            "ssh".into(),
            "-G".into(),
            "-F".into(),
            root.display().to_string(),
            "rimz-scoped-ssh.invalid".into(),
        ],
    );
    let output = std::process::Command::new(&argv[0])
        .args(&argv[1..])
        .bounded_output()
        .unwrap();
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
}

#[test]
fn account_view_appends_ssh_config_mirror_and_applies_only_the_copy() {
    let fixture = AccountViewFixture::new();
    let canonical_ssh_root = fixture.ssh_root.canonicalize().unwrap();

    let shared = fixture.plan_shared(&fixture.ssh_root).unwrap();
    let standalone = fixture
        .plan_standalone(&fixture.solo_dir, &fixture.ssh_root)
        .unwrap();

    assert!(
        !fixture.copies_dir.exists(),
        "plan_account_view must not write copies dir"
    );
    assert!(
        !fixture.default_dir.exists(),
        "plan_account_view must not create mounted target dir"
    );

    let shared_copy = shared
        .ssh_config_copy
        .as_ref()
        .expect("shared account view must plan the SSH mirror");
    assert_eq!(shared_copy.source, fixture.ssh_root);
    assert_eq!(
        shared_copy.target.parent(),
        Some(fixture.copies_dir.as_path())
    );
    let Some(Mount::RoBind {
        source: mirror_src,
        target: mirror_dst,
    }) = shared.plan.mounts.last()
    else {
        panic!(
            "shared view must end in RoBind mirror: {:?}",
            shared.plan.mounts
        );
    };
    assert_eq!(mirror_src.parent(), Some(shared_copy.target.as_path()));
    assert_eq!(mirror_dst, &canonical_ssh_root);

    let mut expected_shared = fixture.file_bind_mounts();
    expected_shared.push(Mount::RoBind {
        source: mirror_src.clone(),
        target: canonical_ssh_root.clone(),
    });
    assert_eq!(shared.plan.mounts, expected_shared);

    let standalone_copy = standalone
        .ssh_config_copy
        .as_ref()
        .expect("standalone account view must plan the SSH mirror");
    assert_eq!(standalone_copy.target, shared_copy.target);
    assert_eq!(
        standalone.plan.mounts,
        vec![
            Mount::Bind {
                source: fixture.solo_dir.clone(),
                target: fixture.default_dir.clone(),
            },
            Mount::RoBind {
                source: mirror_src.clone(),
                target: canonical_ssh_root,
            },
        ]
    );

    rimz::sandbox::apply_account_view(&shared).unwrap();
    assert!(shared_copy.target.is_dir());
    assert!(mirror_src.is_file());
    assert!(
        !fixture.default_dir.exists(),
        "apply_account_view must write only the copy, never login-file placeholders or target dirs"
    );
}

#[test]
fn account_view_refuses_bad_targets_paths_and_blocked_copy() {
    use std::os::unix::fs::symlink;

    let fixture = AccountViewFixture::new();

    // Copy write failure propagates SandboxErr::Io naming the blocked target (root-safe via file).
    let blocked_view = fixture
        .plan_standalone(&fixture.solo_dir, &fixture.ssh_root)
        .unwrap();
    let blocked_target = blocked_view
        .ssh_config_copy
        .as_ref()
        .unwrap()
        .target
        .clone();
    std::fs::create_dir_all(&fixture.copies_dir).unwrap();
    std::fs::write(&blocked_target, "not-a-dir").unwrap();
    let apply_err = rimz::sandbox::apply_account_view(&blocked_view)
        .expect_err("file blocking copy target must fail apply_account_view");
    let SandboxErr::Io { path, source } = &apply_err else {
        panic!(
            "expected SandboxErr::Io at {}, got {apply_err:?}",
            blocked_target.display()
        );
    };
    assert_eq!(path, &blocked_target);
    assert_eq!(
        source.kind(),
        std::io::ErrorKind::NotADirectory,
        "{apply_err}"
    );

    // Login-file destinations that are symlinks or directories are refused.
    let token_dst = &fixture.file_binds[0].1;
    std::fs::create_dir_all(&fixture.default_dir).unwrap();
    let elsewhere = fixture.env.home_root.join("elsewhere-token");
    std::fs::write(&elsewhere, "{}").unwrap();
    symlink(&elsewhere, token_dst).unwrap();
    let symlink_err = fixture
        .plan_shared(&fixture.ssh_root)
        .err()
        .expect("symlink login-file destination must be refused");
    assert_eq!(
        symlink_err.to_string(),
        format!(
            "scoped view cannot access {}: mounted login file destination is a symlink, not a regular file; replace or remove it; fix the path before launching",
            token_dst.display()
        )
    );
    std::fs::remove_file(token_dst).unwrap();

    std::fs::create_dir(token_dst).unwrap();
    let dir_err = fixture
        .plan_shared(&fixture.ssh_root)
        .err()
        .expect("directory login-file destination must be refused");
    assert_eq!(
        dir_err.to_string(),
        format!(
            "scoped view cannot access {}: mounted login file destination is not a regular file; replace or remove it; fix the path before launching",
            token_dst.display()
        )
    );
    std::fs::remove_dir(token_dst).unwrap();

    let relative_err = fixture
        .plan_standalone(Path::new("relative/account"), &fixture.ssh_root)
        .err()
        .expect("relative account_dir must fail validation");
    assert_eq!(
        relative_err.to_string(),
        "scoped view requires an absolute UTF-8 path, got \"relative/account\"; use an absolute UTF-8 path"
    );
}

#[test]
fn plan_and_plan_account_view_refuse_bad_login_file_source_before_bad_target() {
    use std::ffi::OsStr;
    use std::os::unix::ffi::OsStrExt as _;

    let fixture = AccountViewFixture::new();
    let state = fixture.env.store();
    let vars = environment(&fixture.env);
    let unit = state.paths().temp_unit_dir(None);
    let missing_ssh = fixture.env.home_root.join("missing-ssh-config");

    let cases = [
        (PathBuf::from(""), PathBuf::from("relative-target")),
        (
            fixture.work_dir.join(OsStr::from_bytes(b"bad-\xff")),
            PathBuf::from("relative-target"),
        ),
    ];

    for (bad_source, bad_target) in cases {
        let file_binds = vec![(bad_source.clone(), bad_target.clone())];
        let plan_err = rimz::sandbox::plan(&SandboxInputs {
            env: &vars,
            cwd: &fixture.env.project_root,
            project_root: &fixture.env.project_root,
            worktree: None,
            checkout: None,
            add_dirs: &[],
            tmp_dir: &unit,
            skills_dir: &state.paths().skills_dir,
            ssh_config_file: &missing_ssh,
            ssh_config_copies_dir: &fixture.copies_dir,
            provider_home: Some(rimz::sandbox::ProviderHome {
                source: fixture.default_dir.clone(),
                target: fixture.default_dir.clone(),
                file_binds: file_binds.clone(),
            }),
            provider_home_env_keys: &[],
            default_home: Some(fixture.default_dir.clone()),
            skills: SkillInputs {
                kind: "antigravity",
                home: None,
                manual: ManualSkill::Frontmatter,
                withheld: &[],
                callable: None,
                grant: None,
            },
            host_mnt_ns: None,
            host_relay: None,
        })
        .err()
        .expect("bad login-file source must fail plan");

        let account_err = fixture
            .plan(&fixture.work_dir, &file_binds, &missing_ssh)
            .err()
            .expect("bad login-file source must fail plan_account_view");

        assert!(
            matches!(&plan_err, SandboxErr::InvalidPath(path) if path == &bad_source),
            "plan returned {plan_err:?}, expected InvalidPath({bad_source:?})"
        );
        assert!(
            matches!(&account_err, SandboxErr::InvalidPath(path) if path == &bad_source),
            "plan_account_view returned {account_err:?}, expected InvalidPath({bad_source:?})"
        );
        assert_eq!(plan_err.to_string(), account_err.to_string());
    }
}

#[test]
fn account_view_without_ssh_includes_keeps_account_binds_alone() {
    let fixture = AccountViewFixture::new();
    let plain_ssh = fixture.env.home_root.join("plain-ssh_config");
    std::fs::write(&plain_ssh, "Host *\n  Port 22\n").unwrap();
    let expected_mounts = fixture.file_bind_mounts();

    for source in [plain_ssh, fixture.env.home_root.join("missing-ssh_config")] {
        let view = fixture.plan_shared(&source).unwrap();
        assert!(view.ssh_config_copy.is_none(), "{}", source.display());
        assert_eq!(view.plan.mounts, expected_mounts);
        rimz::sandbox::apply_account_view(&view).unwrap();
        assert!(
            !fixture.copies_dir.exists(),
            "apply_account_view with no copy must leave copies dir absent"
        );
    }
}

#[test]
#[cfg(target_os = "linux")]
fn account_view_ssh_config_accepts_root_owned_host_includes() {
    use std::os::unix::fs::MetadataExt;

    if !ssh_config_available() {
        return;
    }
    let uid = nix::unistd::getuid().as_raw();
    let has_foreign_include = std::fs::read_dir("/etc/ssh/ssh_config.d")
        .ok()
        .into_iter()
        .flatten()
        .filter_map(Result::ok)
        .any(|entry| {
            // The Include glob skips dot-files, as ssh's does.
            !entry.file_name().to_string_lossy().starts_with('.')
                && entry.path().extension().is_some_and(|ext| ext == "conf")
                && std::fs::metadata(entry.path())
                    .is_ok_and(|metadata| metadata.is_file() && metadata.uid() != uid)
        });
    if !has_foreign_include {
        crate::common::skip("no system SSH include owned by another uid");
        return;
    }

    let fixture = AccountViewFixture::new();
    let fixture_root = fixture.env.home_root.join("host-include-ssh_config");
    std::fs::write(&fixture_root, "Include /etc/ssh/ssh_config.d/*.conf\n").unwrap();
    std::fs::create_dir_all(&fixture.default_dir).unwrap();
    for (_, dest) in &fixture.file_binds {
        std::fs::write(dest, "default").unwrap();
    }

    let view = fixture.plan_shared(&fixture_root).unwrap();
    assert!(
        view.ssh_config_copy.is_some(),
        "a foreign-owned include must give the view a mirror: {:?}",
        view.plan.mounts
    );
    rimz::sandbox::apply_account_view(&view).unwrap();

    let canonical_source = fixture_root.canonicalize().unwrap();
    let command = vec![
        "/bin/sh".into(),
        "-c".into(),
        "ssh -G -F \"$1\" rimz-account-view-ssh.invalid >/dev/null && cat \"$2\"".into(),
        "account-view-ssh".into(),
        canonical_source.display().to_string(),
        fixture.file_binds[0].1.display().to_string(),
    ];
    let argv = rimz::sandbox::bwrap_argv(
        &rimz::sandbox::preflight(Isolation::Scoped)
            .unwrap()
            .unwrap(),
        &view.plan,
        &fixture.env.project_root,
        &command,
    );
    let output = std::process::Command::new(&argv[0])
        .args(&argv[1..])
        .bounded_output()
        .unwrap();
    assert!(
        output.status.success(),
        "ssh -G inside account view failed: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    assert_eq!(String::from_utf8(output.stdout).unwrap(), "work-token");
}

#[test]
fn antigravity_shared_login_file_binds_overlay_default_home_under_tmp() {
    if !available() {
        return;
    }
    let env = Env::new();
    let home = &env.home_root;
    let default_dir = home.join(".gemini/antigravity-cli");
    let account_dir = home.join("accounts/work");
    std::fs::create_dir_all(&default_dir).unwrap();
    std::fs::create_dir_all(&account_dir).unwrap();
    std::fs::write(default_dir.join("antigravity-oauth-token"), "default-token").unwrap();
    std::fs::write(default_dir.join("installation_id"), "default-id").unwrap();
    std::fs::write(default_dir.join("settings.json"), "{\"shared\":true}").unwrap();
    std::fs::write(account_dir.join("antigravity-oauth-token"), "work-token").unwrap();
    std::fs::write(account_dir.join("installation_id"), "work-id").unwrap();

    let state = env.store();
    let vars = environment(&env);
    let plan = rimz::sandbox::plan(&SandboxInputs {
        env: &vars,
        cwd: home,
        project_root: home,
        worktree: None,
        checkout: None,
        add_dirs: &[],
        tmp_dir: &state.paths().temp_unit_dir(None),
        skills_dir: &state.paths().skills_dir,
        ssh_config_file: &env.home_root.join("missing-ssh-config"),
        ssh_config_copies_dir: &env.home_root.join("ssh-config-copies"),
        provider_home: Some(rimz::sandbox::ProviderHome {
            source: default_dir.clone(),
            target: default_dir.clone(),
            file_binds: vec![
                (
                    account_dir.join("antigravity-oauth-token"),
                    default_dir.join("antigravity-oauth-token"),
                ),
                (
                    account_dir.join("installation_id"),
                    default_dir.join("installation_id"),
                ),
            ],
        }),
        provider_home_env_keys: &["RIMZ_ANTIGRAVITY_HOME", "RIMZ_ANTIGRAVITY_LOGIN_HOME"],
        default_home: Some(default_dir.clone()),
        skills: SkillInputs {
            kind: "antigravity",
            home: None,
            manual: ManualSkill::Frontmatter,
            withheld: &[],
            callable: None,
            grant: None,
        },
        host_mnt_ns: None,
        host_relay: None,
    })
    .unwrap();
    rimz::sandbox::apply(&plan).unwrap();
    let bwrap = rimz::sandbox::preflight(Isolation::Scoped)
        .unwrap()
        .unwrap();
    let argv = rimz::sandbox::bwrap_argv(&bwrap, &plan.plan, home, &[]);
    let output = std::process::Command::new(&argv[0])
        .args(&argv[1..])
        .args([
            "sh",
            "-c",
            "printf '%s|%s|%s' \"$(cat \"$1/antigravity-oauth-token\")\" \"$(cat \"$1/installation_id\")\" \"$(cat \"$1/settings.json\")\" && printf 'refreshed' > \"$1/antigravity-oauth-token\" && printf 'turn' > \"$1/history.jsonl\"",
            "check",
            default_dir.to_str().unwrap(),
        ])
        .output()
        .unwrap();
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    assert_eq!(
        String::from_utf8_lossy(&output.stdout),
        "work-token|work-id|{\"shared\":true}"
    );
    // In-place token refresh landed in account_dir while default's token stayed untouched,
    // and history landed in default_dir.
    assert_eq!(
        std::fs::read_to_string(account_dir.join("antigravity-oauth-token")).unwrap(),
        "refreshed"
    );
    assert_eq!(
        std::fs::read_to_string(default_dir.join("antigravity-oauth-token")).unwrap(),
        "default-token"
    );
    assert_eq!(
        std::fs::read_to_string(default_dir.join("history.jsonl")).unwrap(),
        "turn"
    );
    assert!(!account_dir.join("history.jsonl").exists());
}

#[test]
fn sandbox_shared_antigravity_account_directory_under_tmp_stays_reachable() {
    let env = Env::new();
    let home = &env.home_root;
    let default_dir = home.join(".gemini/antigravity-cli");
    std::fs::create_dir_all(&default_dir).unwrap();
    let state = env.store();
    let vars = environment(&env);
    // Outside the home, so no other rebound root contains the account.
    let outside = tempfile::tempdir_in("/tmp").unwrap();
    let directory = outside.path().join("directory");
    std::fs::create_dir(&directory).unwrap();
    std::fs::write(directory.join("antigravity-oauth-token"), "work-token").unwrap();
    let symlink = outside.path().join("symlink");
    std::os::unix::fs::symlink(&directory, &symlink).unwrap();
    let missing = outside.path().join("missing");

    for (account_dir, rebound) in [(&directory, true), (&symlink, true), (&missing, false)] {
        let plan = rimz::sandbox::plan(&SandboxInputs {
            env: &vars,
            cwd: home,
            project_root: home,
            worktree: None,
            checkout: None,
            add_dirs: &[],
            tmp_dir: &state.paths().temp_unit_dir(None),
            skills_dir: &state.paths().skills_dir,
            ssh_config_file: &env.home_root.join("missing-ssh-config"),
            ssh_config_copies_dir: &env.home_root.join("ssh-config-copies"),
            provider_home: Some(rimz::sandbox::ProviderHome {
                source: default_dir.clone(),
                target: default_dir.clone(),
                file_binds: vec![(
                    account_dir.join("antigravity-oauth-token"),
                    default_dir.join("antigravity-oauth-token"),
                )],
            }),
            provider_home_env_keys: &["RIMZ_ANTIGRAVITY_HOME", "RIMZ_ANTIGRAVITY_LOGIN_HOME"],
            default_home: Some(default_dir.clone()),
            skills: SkillInputs {
                kind: "antigravity",
                home: None,
                manual: ManualSkill::Frontmatter,
                withheld: &[],
                callable: None,
                grant: None,
            },
            host_mnt_ns: None,
            host_relay: None,
        })
        .unwrap();
        let argv = rimz::sandbox::bwrap_argv(Path::new("/usr/bin/bwrap"), &plan.plan, home, &[]);
        let account = account_dir.to_str().unwrap();
        assert_eq!(
            argv.windows(3)
                .any(|args| args == ["--bind", account, account]),
            rebound,
            "{account}: {argv:?}"
        );
    }
}

#[test]
fn sandbox_shared_antigravity_file_bind_entry_kinds() {
    use std::os::unix::fs::{PermissionsExt as _, symlink};

    let env = Env::new();
    let home = &env.home_root;
    let state = env.store();
    let vars = environment(&env);
    let account_dir = home.join("accounts/work");
    std::fs::create_dir_all(&account_dir).unwrap();
    let account_token = account_dir.join("antigravity-oauth-token");
    std::fs::write(&account_token, "work-token").unwrap();

    let make_plan = |default_dir: &Path, dst: &Path| {
        rimz::sandbox::plan(&SandboxInputs {
            env: &vars,
            cwd: home,
            project_root: home,
            worktree: None,
            checkout: None,
            add_dirs: &[],
            tmp_dir: &state.paths().temp_unit_dir(None),
            skills_dir: &state.paths().skills_dir,
            ssh_config_file: &env.home_root.join("missing-ssh-config"),
            ssh_config_copies_dir: &env.home_root.join("ssh-config-copies"),
            provider_home: Some(rimz::sandbox::ProviderHome {
                source: default_dir.to_path_buf(),
                target: default_dir.to_path_buf(),
                file_binds: vec![(account_token.clone(), dst.to_path_buf())],
            }),
            provider_home_env_keys: &["RIMZ_ANTIGRAVITY_HOME", "RIMZ_ANTIGRAVITY_LOGIN_HOME"],
            default_home: Some(default_dir.to_path_buf()),
            skills: SkillInputs {
                kind: "antigravity",
                home: None,
                manual: ManualSkill::Frontmatter,
                withheld: &[],
                callable: None,
                grant: None,
            },
            host_mnt_ns: None,
            host_relay: None,
        })
    };

    // 1. Missing destination and missing parent: plan writes nothing; apply creates 0600 file.
    let missing_dir = home.join("case-missing/.gemini/antigravity-cli");
    let missing_token = missing_dir.join("antigravity-oauth-token");
    let plan = make_plan(&missing_dir, &missing_token).unwrap();
    assert!(!missing_dir.exists(), "plan must not write on disk");
    rimz::sandbox::apply(&plan).unwrap();
    let meta = std::fs::symlink_metadata(&missing_token).unwrap();
    assert!(meta.is_file());
    assert_eq!(meta.len(), 0);
    assert_eq!(meta.permissions().mode() & 0o777, 0o600);

    // 2. Concurrent file appearing between plan and apply is never overwritten.
    let race_dir = home.join("case-race/.gemini/antigravity-cli");
    let race_token = race_dir.join("antigravity-oauth-token");
    let plan = make_plan(&race_dir, &race_token).unwrap();
    std::fs::create_dir_all(&race_dir).unwrap();
    std::fs::write(&race_token, "appeared-concurrently").unwrap();
    rimz::sandbox::apply(&plan).unwrap();
    assert_eq!(
        std::fs::read_to_string(&race_token).unwrap(),
        "appeared-concurrently"
    );

    // 3. Symlink to an existing regular file is refused by plan with the path named.
    let sym_dir = home.join("case-symlink/.gemini/antigravity-cli");
    std::fs::create_dir_all(&sym_dir).unwrap();
    let real_file = home.join("real-token");
    std::fs::write(&real_file, "real").unwrap();
    let sym_token = sym_dir.join("antigravity-oauth-token");
    symlink(&real_file, &sym_token).unwrap();
    let err = make_plan(&sym_dir, &sym_token).err().unwrap().to_string();
    assert!(err.contains(&sym_token.display().to_string()), "{err}");
    assert!(err.contains("symlink"), "{err}");

    // 4. Dangling symlink is refused by plan with the path named.
    let dangling_dir = home.join("case-dangling/.gemini/antigravity-cli");
    std::fs::create_dir_all(&dangling_dir).unwrap();
    let dangling_token = dangling_dir.join("antigravity-oauth-token");
    symlink(home.join("no-such-file"), &dangling_token).unwrap();
    let err = make_plan(&dangling_dir, &dangling_token)
        .err()
        .unwrap()
        .to_string();
    assert!(err.contains(&dangling_token.display().to_string()), "{err}");
    assert!(err.contains("symlink"), "{err}");

    // 5. Directory at destination is refused by plan with the path named.
    let dir_case = home.join("case-dir/.gemini/antigravity-cli");
    let dir_token = dir_case.join("antigravity-oauth-token");
    std::fs::create_dir_all(&dir_token).unwrap();
    let err = make_plan(&dir_case, &dir_token).err().unwrap().to_string();
    assert!(err.contains(&dir_token.display().to_string()), "{err}");
    assert!(err.contains("regular file"), "{err}");
}

#[test]
#[cfg(target_os = "linux")]
fn sandbox_shared_antigravity_missing_default_token_leaves_owner_writable_file() {
    use std::os::unix::fs::PermissionsExt as _;

    if !available() {
        return;
    }
    let env = Env::new();
    let home = &env.home_root;
    let default_dir = home.join(".gemini/antigravity-cli");
    let default_token = default_dir.join("antigravity-oauth-token");
    let account_dir = home.join("accounts/work");
    std::fs::create_dir_all(&default_dir).unwrap();
    std::fs::create_dir_all(&account_dir).unwrap();
    std::fs::write(account_dir.join("antigravity-oauth-token"), "work-token").unwrap();
    assert!(!default_token.exists());

    let state = env.store();
    let vars = environment(&env);
    let plan = rimz::sandbox::plan(&SandboxInputs {
        env: &vars,
        cwd: home,
        project_root: home,
        worktree: None,
        checkout: None,
        add_dirs: &[],
        tmp_dir: &state.paths().temp_unit_dir(None),
        skills_dir: &state.paths().skills_dir,
        ssh_config_file: &env.home_root.join("missing-ssh-config"),
        ssh_config_copies_dir: &env.home_root.join("ssh-config-copies"),
        provider_home: Some(rimz::sandbox::ProviderHome {
            source: default_dir.clone(),
            target: default_dir.clone(),
            file_binds: vec![(
                account_dir.join("antigravity-oauth-token"),
                default_token.clone(),
            )],
        }),
        provider_home_env_keys: &["RIMZ_ANTIGRAVITY_HOME", "RIMZ_ANTIGRAVITY_LOGIN_HOME"],
        default_home: Some(default_dir.clone()),
        skills: SkillInputs {
            kind: "antigravity",
            home: None,
            manual: ManualSkill::Frontmatter,
            withheld: &[],
            callable: None,
            grant: None,
        },
        host_mnt_ns: None,
        host_relay: None,
    })
    .unwrap();
    rimz::sandbox::apply(&plan).unwrap();
    let bwrap = rimz::sandbox::preflight(Isolation::Scoped)
        .unwrap()
        .unwrap();
    let argv = rimz::sandbox::bwrap_argv(&bwrap, &plan.plan, home, &[]);
    let output = std::process::Command::new(&argv[0])
        .args(&argv[1..])
        .args([
            "sh",
            "-c",
            "cat \"$1/antigravity-oauth-token\"",
            "check",
            default_dir.to_str().unwrap(),
        ])
        .output()
        .unwrap();
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    assert_eq!(String::from_utf8_lossy(&output.stdout), "work-token");

    // After bwrap exits, the default token is 0600 owner-writable (never 0444) and empty,
    // so a subsequent sign-in on default can write to it in place.
    let meta = std::fs::symlink_metadata(&default_token).unwrap();
    assert!(meta.is_file());
    assert_eq!(meta.len(), 0);
    assert_eq!(
        meta.permissions().mode() & 0o777,
        0o600,
        "missing default token must be 0600 owner-writable, not bwrap's 0444"
    );
    std::fs::write(&default_token, "default-signin").unwrap();
    assert_eq!(
        std::fs::read_to_string(&default_token).unwrap(),
        "default-signin"
    );
}

#[test]
#[cfg(target_os = "linux")]
fn sandbox_ssh_config_survives_include_replacement_in_a_running_view() {
    use std::os::unix::fs::{MetadataExt, symlink};
    use std::process::Stdio;
    use std::time::{Duration, Instant};

    if !ssh_config_available() {
        return;
    }
    let host_config = Path::new("/etc/ssh/ssh_config");
    if !host_config.is_file()
        || std::fs::metadata(host_config).unwrap().uid() == nix::unistd::getuid().as_raw()
    {
        crate::common::skip("no system SSH include owned by another uid");
        return;
    }
    let env = Env::new();
    let root = env.home_root.join("ssh_config");
    let nested = env.home_root.join("nested.conf");
    let alias = env.home_root.join("included.conf");
    symlink(&nested, &alias).unwrap();
    std::fs::write(&root, format!("Include {}\n", alias.display())).unwrap();
    std::fs::write(&nested, "Host nomatch.invalid\n  User snapshot-user\n").unwrap();
    let plan = ssh_config_plan(&env, &root);
    rimz::sandbox::apply(&plan).unwrap();
    let unit = env.store().paths().temp_unit_dir(None);
    let argv = rimz::sandbox::bwrap_argv(
        &rimz::sandbox::preflight(Isolation::Scoped)
            .unwrap()
            .unwrap(),
        &plan.plan,
        &env.project_root,
        &[
            "/bin/sh".into(),
            "-c".into(),
            ": > /tmp/ssh-ready; while [ ! -e /tmp/ssh-go ]; do sleep 0.01; done; exec ssh -G -F \"$1\" rimz-scoped-ssh.invalid".into(),
            "ssh-config-rename".into(),
            root.display().to_string(),
        ],
    );
    let mut child = std::process::Command::new(&argv[0])
        .args(&argv[1..])
        .env("HOME", &env.home_root)
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    let deadline = Instant::now() + Duration::from_secs(15);
    while !unit.join("ssh-ready").exists() {
        assert!(
            child.try_wait().unwrap().is_none(),
            "view exited before ready"
        );
        if Instant::now() >= deadline {
            child.kill().unwrap();
            child.wait().unwrap();
            panic!("view did not signal readiness");
        }
        std::thread::sleep(Duration::from_millis(10));
    }
    let replacement = nested.with_extension("new");
    symlink(host_config, &replacement).unwrap();
    std::fs::rename(replacement, &nested).unwrap();
    std::fs::write(unit.join("ssh-go"), "").unwrap();
    let output = child.wait_with_output().unwrap();
    assert_eq!(
        output.status.code(),
        Some(0),
        "ssh exit {:?}: {}",
        output.status.code(),
        String::from_utf8_lossy(&output.stderr)
    );
}

fn skill_prepare(
    env: &Env,
    vars: &BTreeMap<String, String>,
    skills: SkillInputs<'_>,
) -> Result<SandboxPlan, SandboxErr> {
    let state = env.store();
    let plan = rimz::sandbox::plan(&SandboxInputs {
        env: vars,
        cwd: &env.project_root,
        project_root: &env.project_root,
        worktree: None,
        checkout: None,
        add_dirs: &[],
        tmp_dir: &state.paths().temp_unit_dir(None),
        skills_dir: &state.paths().skills_dir,
        ssh_config_file: &env.home_root.join("missing-ssh-config"),
        ssh_config_copies_dir: &env.home_root.join("ssh-config-copies"),
        provider_home: None,
        provider_home_env_keys: &[],
        default_home: None,
        skills,
        host_mnt_ns: None,
        host_relay: None,
    })?;
    rimz::sandbox::apply(&plan)?;
    Ok(plan)
}

fn skill_argv(
    env: &Env,
    vars: &BTreeMap<String, String>,
    skills: SkillInputs<'_>,
) -> Result<Vec<String>, SandboxErr> {
    let prepared = skill_prepare(env, vars, skills)?;
    Ok(rimz::sandbox::bwrap_argv(
        Path::new("/usr/bin/bwrap"),
        &prepared.plan,
        &env.project_root,
        &[],
    ))
}

fn skill_bind_source(argv: &[String], target: &Path) -> PathBuf {
    let args = argv
        .windows(3)
        .find(|args| args[0] == "--ro-bind" && Path::new(&args[2]) == target)
        .unwrap();
    PathBuf::from(&args[1])
}

fn guard_fixture(env: &Env, checkout: &Path) -> Vec<PathBuf> {
    for args in [
        vec!["init"],
        vec![
            "-c",
            "user.name=Test",
            "-c",
            "user.email=test@example.com",
            "commit",
            "--allow-empty",
            "-m",
            "initial",
        ],
        vec![
            "worktree",
            "add",
            "-b",
            "linked",
            checkout.to_str().unwrap(),
        ],
    ] {
        let output = std::process::Command::new("git")
            .env("HOME", &env.home_root)
            .env("GIT_CONFIG_NOSYSTEM", "1")
            .arg("-C")
            .arg(&env.project_root)
            .args(args)
            .output()
            .unwrap();
        assert!(
            output.status.success(),
            "{}",
            String::from_utf8_lossy(&output.stderr)
        );
    }
    let mut entries = Vec::new();
    for name in [
        ".profile",
        ".bashrc",
        ".bash_profile",
        ".bash_login",
        ".bash_logout",
        ".zshenv",
        ".zprofile",
        ".zshrc",
        ".zlogin",
        ".zlogout",
        ".config/fish",
        ".gitconfig",
        ".ssh",
        ".config/systemd/user",
    ] {
        let path = env.home_root.join(name);
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        if [".config/fish", ".ssh", ".config/systemd/user"].contains(&name) {
            std::fs::create_dir_all(&path).unwrap();
            std::fs::write(path.join("sentinel"), "original").unwrap();
        } else {
            std::fs::write(&path, "original").unwrap();
        }
        entries.push(path);
    }
    let hooks = env.project_root.join(".git/hooks");
    std::fs::write(hooks.join("sentinel"), "original").unwrap();
    entries.extend([hooks, env.project_root.join(".git/config")]);
    for root in [checkout, &env.project_root] {
        for name in [".claude", ".codex", ".agents", ".mcp.json"] {
            let path = root.join(name);
            if name == ".mcp.json" {
                std::fs::write(&path, "original").unwrap();
            } else {
                std::fs::create_dir(&path).unwrap();
                std::fs::write(path.join("sentinel"), "original").unwrap();
            }
            entries.push(path);
        }
    }
    let claude_mod = env.rimz_home().join("mods/claude");
    std::fs::create_dir_all(&claude_mod).unwrap();
    std::fs::write(claude_mod.join("sentinel"), "original").unwrap();
    entries.push(claude_mod);
    entries
}

#[test]
fn sandbox_guarded_entries_follow_protected_identity_binds() {
    use std::os::unix::fs::symlink;

    let env = Env::new();
    let checkout = env.home_root.join("linked");
    let entries = guard_fixture(&env, &checkout);
    let target = env.home_root.join("startup-target");
    std::fs::rename(&entries[0], &target).unwrap();
    symlink(&target, &entries[0]).unwrap();
    std::fs::remove_file(&entries[1]).unwrap();
    symlink(&target, &entries[1]).unwrap();
    let missing = env.home_root.join(".bash_logout");
    std::fs::remove_file(&missing).unwrap();
    let provider = checkout.join(".codex");
    let provider_entry = env.home_root.join(".zshrc");
    std::fs::remove_file(&provider_entry).unwrap();
    symlink(provider.join("sentinel"), &provider_entry).unwrap();
    let overlay = checkout.join(".agents");
    let skills = overlay.join("skills");
    std::fs::create_dir(&skills).unwrap();
    let library = env.rimz_home().join("skills/library");
    std::fs::create_dir_all(&library).unwrap();
    std::fs::write(library.join("SKILL.md"), "library body").unwrap();
    let vars = environment(&env);
    let state = env.store();
    let inputs = SandboxInputs {
        env: &vars,
        cwd: &checkout,
        project_root: &env.project_root,
        worktree: Some(&checkout),
        checkout: Some(&checkout),
        add_dirs: &[],
        tmp_dir: &state.paths().temp_unit_dir(None),
        skills_dir: &state.paths().skills_dir,
        ssh_config_file: &env.home_root.join("missing-ssh-config"),
        ssh_config_copies_dir: &env.home_root.join("ssh-config-copies"),
        provider_home: None,
        provider_home_env_keys: &[],
        default_home: Some(provider.clone()),
        skills: SkillInputs {
            kind: "codex",
            home: Some(skills),
            manual: ManualSkill::OpenAiPolicy,
            withheld: &[],
            callable: Some(&[]),
            grant: None,
        },
        host_mnt_ns: None,
        host_relay: None,
    };
    let plan = rimz::sandbox::plan(&inputs).unwrap();
    let mut planned_paths: Vec<_> = entries
        .into_iter()
        .filter(|p| p != &missing && p != &provider && p != &provider_entry && p != &overlay)
        .collect();
    planned_paths.sort();
    let mut expected = Vec::new();
    for path in planned_paths {
        let canonical = path.canonicalize().unwrap();
        if !expected.contains(&canonical) {
            expected.push(canonical);
        }
    }
    assert_eq!(plan.guarded_entries(), expected);
    let mount_kind = |path: &Path| {
        plan.plan
            .mounts
            .iter()
            .filter_map(|mount| match mount {
                Mount::Bind { target, .. } if target == path => Some("bind"),
                Mount::RoBind { target, .. } if target == path => Some("ro-bind"),
                Mount::RoBindTry { target, .. } if target == path => Some("ro-bind-try"),
                _ => None,
            })
            .collect::<Vec<_>>()
    };
    let skip_if_absent: std::collections::BTreeSet<_> = plan
        .plan
        .mounts
        .iter()
        .filter_map(|mount| match mount {
            Mount::RoBindTry { source, target } => {
                assert_eq!(source, target, "a protected bind is an identity bind");
                assert!(plan.plan.host_bound_paths().contains(target));
                Some(target.canonicalize().unwrap())
            }
            _ => None,
        })
        .collect();
    assert_eq!(
        skip_if_absent,
        expected.iter().cloned().collect(),
        "exactly the guarded protected entries bind skip-if-absent"
    );
    assert_eq!(mount_kind(&overlay), ["bind"]);
    let library_entry = overlay.join("skills/library");
    assert_eq!(mount_kind(&library_entry), ["ro-bind"]);

    let plan = rimz::sandbox::plan(&SandboxInputs {
        project_root: &checkout,
        ..inputs
    })
    .unwrap();
    let mut unique = plan.guarded_entries().to_vec();
    unique.sort();
    unique.dedup();
    assert_eq!(
        unique.len(),
        plan.guarded_entries().len(),
        "duplicate roots or aliases must not duplicate guards"
    );
}

/// Plans a view over the project root holding `.agents/sentinel`, `.claude/sentinel` and
/// `.mcp.json`, as a Codex neighbour's tool call can leave them just before a launch.
fn vanishing_entries_plan(env: &Env) -> SandboxPlan {
    for dir in [".agents", ".claude"] {
        std::fs::create_dir(env.project_root.join(dir)).unwrap();
        std::fs::write(env.project_root.join(dir).join("sentinel"), "original").unwrap();
    }
    std::fs::write(env.project_root.join(".mcp.json"), "original").unwrap();
    let vars = environment(env);
    let state = env.store();
    let plan = rimz::sandbox::plan(&SandboxInputs {
        env: &vars,
        cwd: &env.project_root,
        project_root: &env.project_root,
        worktree: None,
        checkout: None,
        add_dirs: &[],
        tmp_dir: &state.paths().temp_unit_dir(None),
        skills_dir: &state.paths().skills_dir,
        ssh_config_file: &env.home_root.join("missing-ssh-config"),
        ssh_config_copies_dir: &env.home_root.join("ssh-config-copies"),
        provider_home: None,
        provider_home_env_keys: &[],
        default_home: None,
        skills: SkillInputs {
            kind: "codex",
            home: None,
            manual: ManualSkill::OpenAiPolicy,
            withheld: &[],
            callable: None,
            grant: None,
        },
        host_mnt_ns: None,
        host_relay: None,
    })
    .unwrap();
    rimz::sandbox::apply(&plan).unwrap();
    for name in [".agents", ".claude", ".mcp.json"] {
        assert!(
            plan.guarded_entries()
                .contains(&env.project_root.join(name).canonicalize().unwrap()),
            "{name} must be planned as a protected entry"
        );
    }
    plan
}

#[test]
#[cfg(target_os = "linux")]
fn sandbox_view_starts_without_protected_entries_removed_after_plan() {
    if !available() {
        return;
    }
    let env = Env::new();
    let plan = vanishing_entries_plan(&env);
    let agents = env.project_root.join(".agents");
    let mcp = env.project_root.join(".mcp.json");
    std::fs::remove_dir_all(&agents).unwrap();
    std::fs::remove_file(&mcp).unwrap();
    let argv = rimz::sandbox::bwrap_argv(
        &rimz::sandbox::preflight(Isolation::Scoped)
            .unwrap()
            .unwrap(),
        &plan.plan,
        &env.project_root,
        &[
            "/bin/sh".into(),
            "-c".into(),
            r#"
                test ! -e "$1" || exit 10
                test ! -e "$2" || exit 11
                test "$(cat "$3/sentinel")" = original || exit 12
                if (printf bad >> "$3/sentinel") 2>/dev/null; then exit 13; fi
            "#
            .into(),
            "vanished".into(),
            agents.display().to_string(),
            mcp.display().to_string(),
            env.project_root.join(".claude").display().to_string(),
        ],
    );
    let output = std::process::Command::new(&argv[0])
        .args(&argv[1..])
        .env("HOME", &env.home_root)
        .env("RIMZ_HOME", env.rimz_home())
        .output()
        .unwrap();
    assert_eq!(
        output.status.code(),
        Some(0),
        "a protected entry removed after the plan must not fail the view: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    assert!(!agents.exists() && !mcp.exists());
}

#[test]
#[cfg(target_os = "linux")]
fn sandbox_guard_protects_an_entry_that_reappears_after_a_vanished_start() {
    use rimz::sandbox::BindGuard;
    use std::process::Stdio;
    use std::sync::mpsc;
    use std::time::{Duration, Instant};

    if !available() {
        return;
    }
    let env = Env::new();
    let plan = vanishing_entries_plan(&env);
    let unit = env.store().paths().temp_unit_dir(None);
    let agents = env.project_root.join(".agents");
    std::fs::remove_dir_all(&agents).unwrap();
    let (tx, rx) = mpsc::channel();
    let guard = BindGuard::arm(plan.guarded_entries(), &env.rimz_bin(), move |outcome| {
        tx.send(outcome).unwrap();
    })
    .unwrap()
    .unwrap();
    let argv = rimz::sandbox::bwrap_argv(
        &rimz::sandbox::preflight(Isolation::Scoped).unwrap().unwrap(),
        &plan.plan,
        &env.project_root,
        &[
            "/bin/sh".into(),
            "-c".into(),
            r#"
                test ! -e "$1" || exit 10
                : > /tmp/guard-ready
                while [ ! -e /tmp/guard-go ]; do sleep 0.01; done
                test "$(cat "$1/sentinel")" = reappeared || exit 11
                if (printf bad >> "$1/sentinel") 2>/dev/null; then exit 12; fi
                test "$(awk -v p="$1" '$5 == p { n++ } END { print n+0 }' /proc/self/mountinfo)" = 1 || exit 13
            "#
            .into(),
            "reappeared".into(),
            agents.display().to_string(),
        ],
    );
    let mut child = std::process::Command::new(&argv[0])
        .args(&argv[1..])
        .env("HOME", &env.home_root)
        .env("RIMZ_HOME", env.rimz_home())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    let deadline = Instant::now() + Duration::from_secs(30);
    while !unit.join("guard-ready").exists() {
        if child.try_wait().unwrap().is_some() {
            let output = child.wait_with_output().unwrap();
            panic!(
                "view exited before readiness ({:?}): {}",
                output.status,
                String::from_utf8_lossy(&output.stderr)
            );
        }
        assert!(Instant::now() < deadline, "view did not signal readiness");
        std::thread::sleep(Duration::from_millis(10));
    }
    guard.point(child.id());
    let staging = env.project_root.join("agents-staging");
    std::fs::create_dir(&staging).unwrap();
    std::fs::write(staging.join("sentinel"), "reappeared").unwrap();
    std::fs::rename(&staging, &agents).unwrap();
    let canonical = agents.canonicalize().unwrap();
    let restored = rx.recv_timeout(Duration::from_secs(30));
    assert!(
        restored
            .as_ref()
            .is_ok_and(|o| o.paths == [canonical.clone()] && o.result.is_ok()),
        "a reappeared protected entry must be bound read-only: {restored:?}"
    );
    std::fs::write(unit.join("guard-go"), "").unwrap();
    let output = child.wait_with_output().unwrap();
    assert_eq!(
        output.status.code(),
        Some(0),
        "view exit {:?}: {}",
        output.status,
        String::from_utf8_lossy(&output.stderr)
    );
    drop(guard);
    assert_eq!(
        std::fs::read_to_string(agents.join("sentinel")).unwrap(),
        "reappeared"
    );
}

#[test]
#[cfg(target_os = "linux")]
fn sandbox_guard_restores_replaced_entries_in_a_running_view() {
    use rimz::sandbox::BindGuard;
    use std::os::unix::fs::symlink;
    use std::process::Stdio;
    use std::sync::mpsc;
    use std::time::{Duration, Instant};

    if !available() {
        return;
    }
    let env = Env::new();
    let checkout = env.home_root.join("linked");
    let mut entries = guard_fixture(&env, &checkout);
    let target = env.home_root.join("startup-target");
    std::fs::rename(&entries[0], &target).unwrap();
    symlink("startup-target", &entries[0]).unwrap();
    entries[0] = target;
    let provider = env.home_root.join("provider");
    std::fs::create_dir(&provider).unwrap();
    let vars = environment(&env);
    let state = env.store();
    let unit = state.paths().temp_unit_dir(None);
    let plan = rimz::sandbox::plan(&SandboxInputs {
        env: &vars,
        cwd: &checkout,
        project_root: &env.project_root,
        worktree: Some(&checkout),
        checkout: Some(&checkout),
        add_dirs: &[],
        tmp_dir: &unit,
        skills_dir: &state.paths().skills_dir,
        ssh_config_file: &env.home_root.join("missing-ssh-config"),
        ssh_config_copies_dir: &env.home_root.join("ssh-config-copies"),
        provider_home: None,
        provider_home_env_keys: &[],
        default_home: Some(provider.clone()),
        skills: SkillInputs {
            kind: "codex",
            home: None,
            manual: ManualSkill::OpenAiPolicy,
            withheld: &[],
            callable: None,
            grant: None,
        },
        host_mnt_ns: None,
        host_relay: None,
    })
    .unwrap();
    rimz::sandbox::apply(&plan).unwrap();
    let mut guarded = plan.guarded_entries().to_vec();
    guarded.sort();
    let mut fixture = entries.clone();
    fixture.sort();
    assert_eq!(guarded, fixture, "the plan must guard every fixture entry");
    let (tx, rx) = mpsc::channel();
    let mut guard = BindGuard::arm(plan.guarded_entries(), &env.rimz_bin(), move |outcome| {
        tx.send(outcome).unwrap();
    })
    .unwrap()
    .unwrap();
    let argv = rimz::sandbox::bwrap_argv(
        &rimz::sandbox::preflight(Isolation::Scoped).unwrap().unwrap(), &plan.plan, &checkout,
        &["/bin/sh".into(), "-c".into(), r#"
            : > /tmp/guard-ready
            while [ ! -e /tmp/guard-go ]; do sleep 0.01; done
            provider=$1; shift
            for path do
                value=$path
                if [ -d "$path" ]; then value=$path/sentinel; fi
                test "$(cat "$value")" = replacement-host || exit 10
                if (printf bad >> "$value") 2>/dev/null; then exit 11; fi
                rm -rf /tmp/rename-source
                if [ -d "$path" ]; then mkdir /tmp/rename-source; else : > /tmp/rename-source; fi
                if mv -T /tmp/rename-source "$path" 2>/dev/null; then exit 12; fi
                test "$(awk -v p="$path" '$5 == p { n++ } END { print n+0 }' /proc/self/mountinfo)" = 1 || exit 13
            done
            printf writable > checkout-write
            printf writable > "$provider/provider-write"
        "#.into(), "guard-test".into(), provider.display().to_string()],
    );
    let mut child = std::process::Command::new(&argv[0])
        .args(&argv[1..])
        .args(&entries)
        .env("HOME", &env.home_root)
        .env("RIMZ_HOME", env.rimz_home())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    let deadline = Instant::now() + Duration::from_secs(30);
    while !unit.join("guard-ready").exists() {
        if child.try_wait().unwrap().is_some() {
            let output = child.wait_with_output().unwrap();
            panic!(
                "view exited before readiness: {}",
                String::from_utf8_lossy(&output.stderr)
            );
        }
        assert!(Instant::now() < deadline, "view did not signal readiness");
        std::thread::sleep(Duration::from_millis(10));
    }
    // The queue must survive the park handoff even before the first point.
    let first = &entries[0];
    std::fs::write(first.with_extension("lock"), "replacement").unwrap();
    std::fs::rename(first.with_extension("lock"), first).unwrap();
    let fd_flags: BTreeMap<_, _> = std::fs::read_dir("/proc/self/fdinfo")
        .unwrap()
        .flatten()
        .filter_map(|entry| {
            let fd: i32 = entry.file_name().to_str()?.parse().ok()?;
            let info = std::fs::read_to_string(entry.path()).ok()?;
            let flags = info
                .lines()
                .find_map(|line| line.strip_prefix("flags:\t"))?;
            Some((fd, i32::from_str_radix(flags, 8).ok()?))
        })
        .collect();
    let fd = guard.prepare_handoff().unwrap();
    let (tx, handed_rx) = mpsc::channel();
    let handed = BindGuard::handover(
        Some(fd),
        plan.guarded_entries(),
        &env.rimz_bin(),
        move |outcome| {
            tx.send(outcome).unwrap();
        },
    )
    .unwrap();
    // A real exec discards the old owner without running its destructor.
    std::mem::forget(guard);
    let guard = handed.unwrap();
    guard.point(child.id());
    let restored = handed_rx.recv_timeout(Duration::from_secs(30));
    assert!(
        restored
            .as_ref()
            .is_ok_and(|o| o.paths.contains(first) && o.result.is_ok()),
        "queued replacement must be repaired after handoff: {restored:?}"
    );
    assert!(
        rx.try_recv().is_err(),
        "an unpointed guard must retain events"
    );
    assert_ne!(
        fd_flags[&fd] & nix::fcntl::OFlag::O_CLOEXEC.bits(),
        0,
        "the armed fd must be CLOEXEC"
    );

    for path in entries.iter().skip(1).chain(std::iter::once(first)) {
        if path.is_dir() {
            std::fs::rename(path, path.with_extension("old")).unwrap();
            std::fs::create_dir(path).unwrap();
            std::fs::write(path.join("sentinel"), "replacement").unwrap();
        } else {
            std::fs::write(path.with_extension("lock"), "replacement").unwrap();
            std::fs::rename(path.with_extension("lock"), path).unwrap();
        }
        let restored = handed_rx.recv_timeout(Duration::from_secs(30));
        assert!(
            restored
                .as_ref()
                .is_ok_and(|o| o.paths.contains(path) && o.result.is_ok()),
            "replacement of {path:?} must be repaired: {restored:?}"
        );
    }
    for path in &entries {
        let value = if path.is_dir() {
            path.join("sentinel")
        } else {
            path.clone()
        };
        use std::io::Write;
        write!(
            std::fs::OpenOptions::new()
                .append(true)
                .open(value)
                .unwrap(),
            "-host"
        )
        .unwrap();
    }
    // A second helper pass must not stack mounts over already repaired entries.
    let view = rimz::proc::children(child.id())[0];
    let output = env
        .rimz()
        .arg("--scoped-bind-restore")
        .arg(view.to_string())
        .args(&entries)
        .output()
        .unwrap();
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    let dangling = [
        env.home_root.join("dangling-one"),
        env.home_root.join("dangling-two"),
    ];
    for path in &dangling {
        symlink(env.home_root.join("absent-target"), path).unwrap();
    }
    let output = env
        .rimz()
        .arg("--scoped-bind-restore")
        .arg(view.to_string())
        .arg(env.home_root.join("absent-entry"))
        .args(&dangling)
        .output()
        .unwrap();
    assert_eq!(output.status.code(), Some(1));
    assert!(
        output.stdout.is_empty(),
        "the helper must not write to stdout"
    );
    assert_eq!(
        String::from_utf8(output.stderr).unwrap(),
        dangling
            .iter()
            .map(|path| format!("{path:?}: No such file or directory (os error 2)\n"))
            .collect::<String>()
    );
    std::fs::write(unit.join("guard-go"), "").unwrap();
    let output = child.wait_with_output().unwrap();
    assert!(
        output.status.success(),
        "view exit {:?}: {}",
        output.status,
        String::from_utf8_lossy(&output.stderr)
    );
    let mut guard = guard;
    let fd = guard.prepare_handoff().unwrap();
    drop(guard);
    assert!(
        !Path::new(&format!("/proc/self/fd/{fd}")).exists(),
        "drop must close the guard fd before returning"
    );
    assert_eq!(
        std::fs::read_to_string(checkout.join("checkout-write")).unwrap(),
        "writable"
    );
    assert_eq!(
        std::fs::read_to_string(provider.join("provider-write")).unwrap(),
        "writable"
    );
}

#[test]
#[cfg(target_os = "linux")]
fn bind_guard_handover_reports_ebadf_as_worker_and_closes_inherited_fd() {
    use rimz::sandbox::{BindGuard, BindGuardErr};
    use std::os::fd::AsRawFd as _;

    let dir = tempfile::tempdir().unwrap();
    let watched = dir.path().join("guarded");
    std::fs::write(&watched, "v1").unwrap();

    let pad_a = std::fs::File::open("/dev/null").unwrap();
    let pad_b = std::fs::File::open("/dev/null").unwrap();
    let probe = std::fs::File::open("/dev/null").unwrap();
    let closed_fd = probe.as_raw_fd();
    drop((pad_a, pad_b, probe));

    let err = match BindGuard::handover(
        Some(closed_fd),
        std::slice::from_ref(&watched),
        Path::new("/no/helper"),
        |_| {},
    ) {
        Ok(_) => panic!("closed fd {closed_fd} must fail BindGuard::handover"),
        Err(err) => err,
    };
    match err {
        BindGuardErr::Worker(io_err) => {
            assert_eq!(
                io_err.raw_os_error(),
                Some(nix::errno::Errno::EBADF as i32),
                "expected EBADF, got {io_err:?}"
            );
        }
        other => panic!("expected BindGuardErr::Worker(EBADF), got {other:?}"),
    }

    let pad_a = std::fs::File::open("/dev/null").unwrap();
    let pad_b = std::fs::File::open("/dev/null").unwrap();
    let mut guard = BindGuard::arm(
        std::slice::from_ref(&watched),
        Path::new("/no/helper"),
        |_| {},
    )
    .unwrap()
    .unwrap();
    let fd = guard.prepare_handoff().unwrap();
    std::mem::forget(guard);
    drop((pad_a, pad_b));

    let handed = BindGuard::handover(Some(fd), &[watched], Path::new("/no/helper"), |_| {})
        .unwrap()
        .unwrap();
    assert!(
        !Path::new(&format!("/proc/self/fd/{fd}")).exists(),
        "BindGuard::handover must close the inherited fd {fd}"
    );
    drop(handed);
}

/// A stopped view needs nothing from the target process: SIGSTOP proves the repair joins the view
/// through its namespace files alone.
#[test]
#[cfg(target_os = "linux")]
fn sandbox_guard_restores_a_replaced_entry_while_the_view_is_stopped() {
    use nix::sys::signal::{Signal, kill};
    use nix::unistd::Pid;
    use rimz::sandbox::BindGuard;
    use std::io::Write;
    use std::os::unix::fs::MetadataExt;
    use std::process::Stdio;
    use std::sync::mpsc;
    use std::time::{Duration, Instant};

    fn state(pid: u32) -> Option<char> {
        let stat = std::fs::read_to_string(format!("/proc/{pid}/stat")).ok()?;
        stat[stat.rfind(')')? + 1..].trim_start().chars().next()
    }
    fn signal_tree(pid: u32, signal: Signal) -> Vec<u32> {
        let mut tree = vec![pid];
        let mut index = 0;
        while index < tree.len() {
            let _ = kill(Pid::from_raw(tree[index] as i32), signal);
            tree.extend(rimz::proc::children(tree[index]));
            index += 1;
        }
        tree
    }

    if !available() {
        return;
    }
    let env = Env::new();
    let checkout = env.home_root.join("linked");
    guard_fixture(&env, &checkout);
    let config = env.project_root.join(".git/config");
    let vars = environment(&env);
    let state_paths = env.store();
    let unit = state_paths.paths().temp_unit_dir(None);
    let plan = rimz::sandbox::plan(&SandboxInputs {
        env: &vars,
        cwd: &checkout,
        project_root: &env.project_root,
        worktree: Some(&checkout),
        checkout: Some(&checkout),
        add_dirs: &[],
        tmp_dir: &unit,
        skills_dir: &state_paths.paths().skills_dir,
        ssh_config_file: &env.home_root.join("missing-ssh-config"),
        ssh_config_copies_dir: &env.home_root.join("ssh-config-copies"),
        provider_home: None,
        provider_home_env_keys: &[],
        default_home: None,
        skills: SkillInputs {
            kind: "codex",
            home: None,
            manual: ManualSkill::OpenAiPolicy,
            withheld: &[],
            callable: None,
            grant: None,
        },
        host_mnt_ns: None,
        host_relay: None,
    })
    .unwrap();
    rimz::sandbox::apply(&plan).unwrap();
    assert!(plan.guarded_entries().contains(&config));
    let (tx, rx) = mpsc::channel();
    let guard = BindGuard::arm(plan.guarded_entries(), &env.rimz_bin(), move |outcome| {
        tx.send(outcome).unwrap();
    })
    .unwrap()
    .unwrap();
    // The view waits in a builtin read, forking nothing: a child stopped between vfork and exec
    // would hold its shell in `D`, which no SIGSTOP turns into `T`.
    nix::unistd::mkfifo(
        &unit.join("guard-go"),
        nix::sys::stat::Mode::S_IRUSR | nix::sys::stat::Mode::S_IWUSR,
    )
    .unwrap();
    let argv = rimz::sandbox::bwrap_argv(
        &rimz::sandbox::preflight(Isolation::Scoped).unwrap().unwrap(), &plan.plan, &checkout,
        &["/bin/sh".into(), "-c".into(), r#"
            : > /tmp/guard-ready
            read _ < /tmp/guard-go
            test "$(cat "$1")" = replacement || exit 10
            if (printf bad >> "$1") 2>/dev/null; then exit 11; fi
            test "$(awk -v p="$1" '$5 == p { n++ } END { print n+0 }' /proc/self/mountinfo)" = 1 || exit 13
        "#.into(), "guard-test".into(), config.display().to_string()],
    );
    let mut child = std::process::Command::new(&argv[0])
        .args(&argv[1..])
        .env("HOME", &env.home_root)
        .env("RIMZ_HOME", env.rimz_home())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    let deadline = Instant::now() + Duration::from_secs(30);
    while !unit.join("guard-ready").exists() {
        if child.try_wait().unwrap().is_some() {
            let output = child.wait_with_output().unwrap();
            panic!(
                "view exited before readiness: {}",
                String::from_utf8_lossy(&output.stderr)
            );
        }
        assert!(Instant::now() < deadline, "view did not signal readiness");
        std::thread::sleep(Duration::from_millis(10));
    }
    guard.point(child.id());
    let view = rimz::proc::children(child.id())[0];
    let tree = signal_tree(child.id(), Signal::SIGSTOP);
    let deadline = Instant::now() + Duration::from_secs(30);
    while !tree
        .iter()
        .all(|pid| matches!(state(*pid), None | Some('T' | 'Z')))
    {
        assert!(Instant::now() < deadline, "view did not stop: {tree:?}");
        std::thread::sleep(Duration::from_millis(10));
    }

    std::fs::write(config.with_extension("lock"), "replacement").unwrap();
    std::fs::rename(config.with_extension("lock"), &config).unwrap();
    let restored = rx.recv_timeout(Duration::from_secs(30));
    assert!(
        restored
            .as_ref()
            .is_ok_and(|o| o.paths == [config.clone()] && o.result.is_ok()),
        "replacement under a stopped view must be repaired: {restored:?}"
    );
    assert_eq!(
        state(view),
        Some('T'),
        "the repair must not resume the view"
    );
    let inside = Path::new(&format!("/proc/{view}/root")).join(config.strip_prefix("/").unwrap());
    assert_eq!(
        std::fs::metadata(&inside).unwrap().ino(),
        std::fs::metadata(&config).unwrap().ino(),
        "the view must see the replacement"
    );
    let mounts: Vec<_> = std::fs::read_to_string(format!("/proc/{view}/mountinfo"))
        .unwrap()
        .lines()
        .filter(|line| line.split(' ').nth(4) == Some(config.to_str().unwrap()))
        .map(|line| line.split(' ').nth(5).unwrap().to_owned())
        .collect();
    assert_eq!(mounts.len(), 1, "one mount at the entry: {mounts:?}");
    assert!(
        mounts[0].split(',').any(|option| option == "ro"),
        "the entry must be read-only again: {mounts:?}"
    );
    let write = std::fs::OpenOptions::new().append(true).open(&inside);
    assert_eq!(
        write.err().and_then(|error| error.raw_os_error()),
        Some(nix::libc::EROFS)
    );

    signal_tree(child.id(), Signal::SIGCONT);
    // Opened read-write, the FIFO neither blocks nor drops the line before the view's read opens.
    let mut go = std::fs::OpenOptions::new()
        .read(true)
        .write(true)
        .open(unit.join("guard-go"))
        .unwrap();
    go.write_all(b"\n").unwrap();
    let output = child.wait_with_output().unwrap();
    drop(go);
    assert!(
        output.status.success(),
        "view exit {:?}: {}",
        output.status,
        String::from_utf8_lossy(&output.stderr)
    );
    drop(guard);
}

#[test]
#[cfg(target_os = "linux")]
fn sandbox_guard_refuses_unwatchable_entries_and_empty_sets_need_no_helper() {
    use rimz::sandbox::{BindGuard, BindGuardErr};

    assert!(
        BindGuard::arm(&[], Path::new("/no/helper"), |_| {})
            .unwrap()
            .is_none()
    );
    let env = Env::new();
    let path = env.home_root.join("missing-parent/entry");
    let result = BindGuard::arm(&[path], &env.rimz_bin(), |_| {});
    assert!(
        matches!(result, Err(BindGuardErr::Watch { .. })),
        "a missing watched parent must refuse the guard"
    );
}

#[test]
#[cfg(target_os = "linux")]
fn sandbox_guard_bounds_view_lookup_and_reaps_timed_out_helpers() {
    use rimz::sandbox::{BindGuard, MountPlan};
    use std::io::Write;
    use std::os::unix::fs::PermissionsExt;
    use std::process::Stdio;
    use std::sync::mpsc;
    use std::time::{Duration, Instant};

    if !available() {
        return;
    }
    let env = Env::new();
    let path = env.home_root.join(".gitconfig");
    std::fs::write(&path, "original").unwrap();
    let helper = env.home_root.join("slow-helper");
    let helper_pid = helper.with_extension("pid");
    std::fs::write(
        &helper,
        "#!/bin/sh\nprintf '%s\\n' $$ >> \"$0.pid\"\nexec sleep 120\n",
    )
    .unwrap();
    std::fs::set_permissions(&helper, std::fs::Permissions::from_mode(0o700)).unwrap();
    let entries = vec![path.clone()];
    let (tx, rx) = mpsc::channel();
    let guard = BindGuard::arm(&entries, &helper, move |outcome| {
        tx.send(outcome).unwrap();
    })
    .unwrap()
    .unwrap();
    // A live process in our own namespace must time out, not run the helper.
    guard.point(std::process::id());
    std::fs::write(path.with_extension("lock"), "replacement").unwrap();
    std::fs::rename(path.with_extension("lock"), &path).unwrap();
    let outcome = rx.recv_timeout(Duration::from_secs(30));
    assert!(
        outcome.as_ref().is_ok_and(
            |o| o.paths == entries && o.result == Err("scoped view lookup timed out".into())
        ),
        "a live provider without an assembled view must report its bounded lookup failure: {outcome:?}"
    );
    assert!(
        !helper_pid.exists(),
        "an unassembled view must not spawn a repair"
    );

    let ready = env.home_root.join("view-ready");
    let plan = MountPlan {
        mounts: vec![Mount::RoBind {
            source: path.clone(),
            target: path.clone(),
        }],
    };
    let argv = rimz::sandbox::bwrap_argv(
        &rimz::sandbox::preflight(Isolation::Scoped)
            .unwrap()
            .unwrap(),
        &plan,
        &env.project_root,
        &[
            "/bin/sh".into(),
            "-c".into(),
            ": > \"$1\"; read answer".into(),
            "guard-errors".into(),
            ready.display().to_string(),
        ],
    );
    let mut child = std::process::Command::new(&argv[0])
        .args(&argv[1..])
        .env("HOME", &env.home_root)
        .env("RIMZ_HOME", env.rimz_home())
        .stdin(Stdio::piped())
        .spawn()
        .unwrap();
    let deadline = Instant::now() + Duration::from_secs(30);
    while !ready.exists() {
        assert!(
            child.try_wait().unwrap().is_none(),
            "view exited before readiness"
        );
        assert!(Instant::now() < deadline, "view did not signal readiness");
        std::thread::sleep(Duration::from_millis(10));
    }
    guard.point(child.id());
    std::fs::write(path.with_extension("lock"), "replacement").unwrap();
    std::fs::rename(path.with_extension("lock"), &path).unwrap();
    let outcome = rx.recv_timeout(Duration::from_secs(30)).unwrap();
    assert_eq!(outcome.paths, entries);
    assert_eq!(outcome.result, Err("scoped bind helper timed out".into()));
    drop(guard);
    let pids: Vec<u32> = std::fs::read_to_string(helper_pid)
        .unwrap()
        .lines()
        .map(|pid| pid.parse().unwrap())
        .collect();
    assert_eq!(pids.len(), 1, "one helper per repair batch: {pids:?}");
    assert_eq!(
        rimz::proc::process_liveness(pids[0], None),
        rimz::proc::ProcessLiveness::Dead,
        "timed-out helper must be killed and reaped"
    );
    let missing = env.home_root.join("missing-helper");
    let (tx, rx) = mpsc::channel();
    let guard = BindGuard::arm(&entries, &missing, move |outcome| {
        tx.send(outcome).unwrap();
    })
    .unwrap()
    .unwrap();
    guard.point(child.id());
    std::fs::write(path.with_extension("lock"), "replacement").unwrap();
    std::fs::rename(path.with_extension("lock"), &path).unwrap();
    let outcome = rx.recv_timeout(Duration::from_secs(30)).unwrap();
    assert_eq!(outcome.paths, entries);
    assert_eq!(
        outcome.result,
        Err("spawning scoped bind helper: No such file or directory (os error 2)".into())
    );
    assert!(!outcome.result.unwrap_err().contains("timed out"));
    drop(guard);
    writeln!(child.stdin.take().unwrap(), "done").unwrap();
    assert!(child.wait().unwrap().success());
}

#[test]
#[cfg(target_os = "linux")]
fn scoped_protects_startup_git_and_project_configuration_in_linked_checkouts() {
    if !available() {
        return;
    }
    let env = Env::new();
    let checkout = env.home_root.join("linked");
    for args in [
        vec!["init"],
        vec![
            "-c",
            "user.name=Test",
            "-c",
            "user.email=test@example.com",
            "commit",
            "--allow-empty",
            "-m",
            "initial",
        ],
        vec![
            "worktree",
            "add",
            "-b",
            "linked",
            checkout.to_str().unwrap(),
        ],
    ] {
        let output = std::process::Command::new("git")
            .env("HOME", &env.home_root)
            .env("GIT_CONFIG_NOSYSTEM", "1")
            .arg("-C")
            .arg(&env.project_root)
            .args(args)
            .output()
            .unwrap();
        assert!(
            output.status.success(),
            "{}",
            String::from_utf8_lossy(&output.stderr)
        );
    }
    let mut protected = Vec::new();
    for entry in [
        ".profile",
        ".bashrc",
        ".bash_profile",
        ".bash_login",
        ".bash_logout",
        ".zshenv",
        ".zprofile",
        ".zshrc",
        ".zlogin",
        ".zlogout",
        ".gitconfig",
        ".config/fish/config.fish",
        ".ssh/config",
        ".config/systemd/user/test.service",
    ] {
        let path = env.home_root.join(entry);
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(&path, "original").unwrap();
        protected.push(path);
    }
    for root in [&checkout, &env.project_root] {
        for entry in [
            ".claude/settings.local.json",
            ".codex/config.toml",
            ".agents/agent.md",
            ".mcp.json",
        ] {
            let path = root.join(entry);
            std::fs::create_dir_all(path.parent().unwrap()).unwrap();
            std::fs::write(&path, "original").unwrap();
            protected.push(path);
        }
    }
    protected.extend([
        env.project_root.join(".git/config"),
        env.project_root.join(".git/hooks/x"),
    ]);
    let skills = checkout.join(".agents/skills");
    std::fs::create_dir_all(&skills).unwrap();
    let library = env.rimz_home().join("skills/library");
    std::fs::create_dir_all(&library).unwrap();
    std::fs::write(library.join("SKILL.md"), "library body").unwrap();
    protected.push(skills.join("added"));
    let cwd = checkout.join("nested");
    std::fs::create_dir(&cwd).unwrap();
    let vars = environment(&env);
    let state = env.store();
    let inputs = SandboxInputs {
        env: &vars,
        cwd: &cwd,
        project_root: &env.project_root,
        worktree: Some(&checkout),
        checkout: Some(&checkout),
        add_dirs: &[],
        tmp_dir: &state.paths().temp_unit_dir(None),
        skills_dir: &state.paths().skills_dir,
        ssh_config_file: &env.home_root.join("missing-ssh-config"),
        ssh_config_copies_dir: &env.home_root.join("ssh-config-copies"),
        provider_home: None,
        provider_home_env_keys: &[],
        default_home: None,
        skills: SkillInputs {
            kind: "codex",
            home: Some(skills.clone()),
            manual: ManualSkill::OpenAiPolicy,
            withheld: &[],
            callable: None,
            grant: None,
        },
        host_mnt_ns: None,
        host_relay: None,
    };
    let plan = rimz::sandbox::plan(&inputs).unwrap();
    rimz::sandbox::apply(&plan).unwrap();
    let argv = rimz::sandbox::bwrap_argv(Path::new("/usr/bin/bwrap"), &plan.plan, &cwd, &[]);
    let common_hooks = env.project_root.join(".git/hooks").display().to_string();
    assert!(argv.contains(&common_hooks), "{argv:?}");
    assert!(!argv.iter().any(|arg| arg.contains("/../")), "{argv:?}");
    let output = std::process::Command::new(&argv[0]).args(&argv[1..])
        .args(["sh", "-c", "test -f ../.agents/skills/library/SKILL.md || exit 2; for path do if (printf changed >> \"$path\") 2>/dev/null; then printf 'wrote %s\\n' \"$path\"; exit 1; fi; done; printf ok > writable", "protected"])
        .args(&protected).output().unwrap();
    assert!(
        output.status.success(),
        "{}{}",
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    );
    assert_eq!(std::fs::read_to_string(cwd.join("writable")).unwrap(), "ok");

    // Absent entries are not created, and cannot prevent launching the view.
    for root in [&checkout, &env.project_root] {
        std::fs::remove_file(root.join(".mcp.json")).unwrap();
    }
    std::fs::remove_dir_all(env.home_root.join(".ssh")).unwrap();
    let plan = rimz::sandbox::plan(&inputs).unwrap();
    let argv = rimz::sandbox::bwrap_argv(Path::new("/usr/bin/bwrap"), &plan.plan, &cwd, &[]);
    let output = std::process::Command::new(&argv[0])
        .args(&argv[1..])
        .args(["true"])
        .output()
        .unwrap();
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    assert!(!checkout.join(".mcp.json").exists());
    assert!(!env.home_root.join(".ssh").exists());
}

#[test]
#[cfg(target_os = "linux")]
fn scoped_protection_keeps_provider_homes_writable() {
    if !available() {
        return;
    }
    let env = Env::new();
    let home = &env.home_root;
    let output = std::process::Command::new("git")
        .args(["init", home.to_str().unwrap()])
        .output()
        .unwrap();
    assert!(output.status.success(), "{output:?}");
    let native = home.join("accounts/codex/default");
    let account = home.join("accounts/codex/work");
    std::fs::create_dir_all(native.join("sessions")).unwrap();
    std::fs::create_dir_all(&account).unwrap();
    std::os::unix::fs::symlink(&native, home.join(".codex")).unwrap();
    std::os::unix::fs::symlink(home.join(".codex/sessions"), account.join("sessions")).unwrap();
    std::fs::write(home.join(".mcp.json"), "original").unwrap();
    std::fs::create_dir(home.join(".claude")).unwrap();
    let state = env.store();
    let vars = environment(&env);
    let mut inputs = SandboxInputs {
        env: &vars,
        cwd: home,
        project_root: home,
        worktree: None,
        checkout: Some(home),
        add_dirs: &[],
        tmp_dir: &state.paths().temp_unit_dir(None),
        skills_dir: &state.paths().skills_dir,
        ssh_config_file: &env.home_root.join("missing-ssh-config"),
        ssh_config_copies_dir: &env.home_root.join("ssh-config-copies"),
        provider_home: Some(rimz::sandbox::ProviderHome {
            source: account.clone(),
            target: account.clone(),
            file_binds: Vec::new(),
        }),
        provider_home_env_keys: &["CODEX_HOME"],
        default_home: Some(home.join(".codex")),
        skills: SkillInputs {
            kind: "codex",
            home: None,
            manual: ManualSkill::Unsupported,
            withheld: &[],
            callable: None,
            grant: None,
        },
        host_mnt_ns: None,
        host_relay: None,
    };
    for contains_home in [false, true] {
        if contains_home {
            std::fs::remove_file(home.join(".codex")).unwrap();
            std::fs::create_dir_all(home.join(".codex/account")).unwrap();
            let account = home.join(".codex/account");
            inputs.provider_home = Some(rimz::sandbox::ProviderHome {
                source: account.clone(),
                target: account,
                file_binds: Vec::new(),
            });
            inputs.default_home = None;
        }
        let skills = home.join(".codex/skills");
        std::fs::create_dir_all(skills.join("hidden")).unwrap();
        std::fs::write(skills.join("hidden/SKILL.md"), "skill body\n").unwrap();
        inputs.skills.home = Some(skills.clone());
        inputs.skills.manual = ManualSkill::OpenAiPolicy;
        inputs.skills.callable = Some(&[]);
        let plan = rimz::sandbox::plan(&inputs).unwrap();
        rimz::sandbox::apply(&plan).unwrap();
        let argv = rimz::sandbox::bwrap_argv(Path::new("/usr/bin/bwrap"), &plan.plan, home, &[]);
        let provider = &inputs.provider_home.as_ref().unwrap().target;
        let mut writes = vec![
            provider.join("written"),
            home.join(".codex/direct"),
            skills.join("added"),
        ];
        if !contains_home {
            writes.extend([account.join("sessions/rollout"), native.join("direct")]);
        }
        let output = std::process::Command::new(&argv[0])
            .args(&argv[1..])
            .args([
                "sh",
                "-c",
                "for path do printf ok > \"$path\" || exit 1; done",
                "writable",
            ])
            .args(&writes)
            .output()
            .unwrap();
        assert!(
            output.status.success(),
            "{}",
            String::from_utf8_lossy(&output.stderr)
        );
        let protected = if contains_home {
            home.join(".codex")
        } else {
            native.clone()
        };
        for mount in &plan.plan.mounts {
            if let rimz::sandbox::Mount::RoBind { target, .. }
            | rimz::sandbox::Mount::RoBindTry { target, .. }
            | rimz::sandbox::Mount::RemountRo { target } = mount
            {
                assert_ne!(
                    target.canonicalize().unwrap(),
                    protected.canonicalize().unwrap(),
                    "provider home must stay writable"
                );
            }
        }
        let output = std::process::Command::new(&argv[0])
            .args(&argv[1..])
            .args([
                "sh",
                "-c",
                "for path do if (printf bad >> \"$path\") 2>/dev/null; then exit 1; fi; done",
                "protected",
            ])
            .args([
                home.join(".mcp.json"),
                home.join(".claude/added"),
                home.join(".git/hooks/x"),
            ])
            .output()
            .unwrap();
        assert!(output.status.success(), "{output:?}");
        assert!(!home.join(".agents").exists());
    }
}

#[test]
#[cfg(target_os = "linux")]
fn scoped_protects_separate_git_directory() {
    if !available() {
        return;
    }
    let env = Env::new();
    let git = env.home_root.join("git-admin");
    let output = std::process::Command::new("git")
        .env("HOME", &env.home_root)
        .env("GIT_CONFIG_NOSYSTEM", "1")
        .arg("-C")
        .arg(&env.project_root)
        .args(["init", "--separate-git-dir"])
        .arg(&git)
        .output()
        .unwrap();
    assert!(output.status.success(), "{output:?}");
    let hook = git.join("hooks/test-hook");
    std::fs::write(&hook, "original").unwrap();
    let vars = environment(&env);
    let state = env.store();
    let plan = rimz::sandbox::plan(&SandboxInputs {
        env: &vars,
        cwd: &env.project_root,
        project_root: &env.project_root,
        worktree: None,
        checkout: Some(&env.project_root),
        add_dirs: &[],
        tmp_dir: &state.paths().temp_unit_dir(None),
        skills_dir: &state.paths().skills_dir,
        ssh_config_file: &env.home_root.join("missing-ssh-config"),
        ssh_config_copies_dir: &env.home_root.join("ssh-config-copies"),
        provider_home: None,
        provider_home_env_keys: &[],
        default_home: None,
        skills: SkillInputs {
            kind: "codex",
            home: None,
            manual: ManualSkill::Unsupported,
            withheld: &[],
            callable: None,
            grant: None,
        },
        host_mnt_ns: None,
        host_relay: None,
    })
    .unwrap();
    rimz::sandbox::apply(&plan).unwrap();
    let argv = rimz::sandbox::bwrap_argv(
        Path::new("/usr/bin/bwrap"),
        &plan.plan,
        &env.project_root,
        &[],
    );
    let output = std::process::Command::new(&argv[0])
        .args(&argv[1..])
        .args(["sh", "-c", "for path do if (printf changed >> \"$path\") 2>/dev/null; then printf 'wrote %s\\n' \"$path\"; exit 1; fi; done", "protected"])
        .args([git.join("config"), hook])
        .output()
        .unwrap();
    assert!(output.status.success(), "{output:?}");
}

#[test]
fn sandbox_unconfigured_skills_without_library_add_no_mounts() {
    let env = Env::new();
    let root = env.home_root.join(".agents/skills");
    std::fs::create_dir_all(root.join("native")).unwrap();
    // Even a shadowed library entry leaves the native view unchanged.
    let library = env.rimz_home().join("skills/native");
    for shadowed in [false, true] {
        if shadowed {
            std::fs::create_dir_all(&library).unwrap();
        }
        let argv = skill_argv(
            &env,
            &environment(&env),
            SkillInputs {
                kind: "codex",
                home: Some(root.clone()),
                manual: ManualSkill::OpenAiPolicy,
                withheld: &[],
                callable: None,
                grant: None,
            },
        )
        .unwrap();
        assert!(
            !argv
                .iter()
                .any(|arg| arg == "--tmpfs" || arg == "--ro-bind")
        );
        assert!(!env.store().paths().skills_dir.exists());
    }
}

#[test]
fn sandbox_listed_library_marker_errors_keep_the_read_failure() {
    let env = Env::new();
    let marker = env.agents_home().join("skills/broken/SKILL.md");
    std::fs::create_dir_all(marker.parent().unwrap()).unwrap();
    std::os::unix::fs::symlink("SKILL.md", &marker).unwrap();
    let listed = vec!["broken".parse().unwrap()];
    let result = skill_prepare(
        &env,
        &environment(&env),
        SkillInputs {
            kind: "codex",
            home: Some(env.home_root.join(".agents/skills")),
            manual: ManualSkill::OpenAiPolicy,
            withheld: &[],
            callable: Some(&listed),
            grant: None,
        },
    );
    assert!(
        matches!(
            &result,
            Err(SandboxErr::SkillDiscovery(rimz::agents::skills::SkillErr::Io { path, .. }))
                if path == &marker
        ),
        "a listed library marker's read failure must not become UnknownSkill: {:?}",
        result.as_ref().err()
    );
}

#[test]
fn sandbox_unconfigured_unreadable_skills_keep_native_launch_behavior() {
    let execute = available();
    for invalid_name in [false, true] {
        let env = Env::new();
        env.record(&env.project_root);
        let root = env.home_root.join(".agents/skills");
        std::fs::create_dir_all(root.parent().unwrap()).unwrap();
        if invalid_name {
            std::fs::create_dir(&root).unwrap();
            std::fs::write(
                root.join(std::ffi::OsString::from_vec(vec![0xff])),
                "native",
            )
            .unwrap();
        } else {
            std::os::unix::fs::symlink("skills", &root).unwrap();
        }
        let vars = environment(&env);
        for callable in [None, Some(&[][..])] {
            let result = skill_argv(
                &env,
                &vars,
                SkillInputs {
                    kind: "codex",
                    home: Some(root.clone()),
                    manual: ManualSkill::OpenAiPolicy,
                    withheld: &[],
                    callable,
                    grant: None,
                },
            );
            if callable.is_some() {
                assert!(result.is_err());
            } else {
                assert!(
                    !result
                        .unwrap()
                        .iter()
                        .any(|arg| arg == "--tmpfs" || arg == "--ro-bind")
                );
            }
        }
        if !execute {
            continue;
        }
        enable(&env);
        let shell = write_fake_login_shell(&env, "skills-shell", &[]);
        let shim_dir = write_env_dump_shim(&env, "codex");
        std::fs::write(
            shim_dir.join("codex"),
            "#!/bin/sh\nprintf ran > /tmp/skill-probe\n",
        )
        .unwrap();
        let mut request = ExecRequest::bare_launch(AgentKind::new_unchecked("codex"), Vec::new());
        let probe = env.store().paths().temp_unit_dir(None).join("skill-probe");
        env.rimz()
            .args(exec_args(&env, &request))
            .env("SHELL", &shell)
            .env("PATH", path_with_front(&shim_dir))
            .assert_success_within_timeout("unconfigured native skill discovery");
        assert_eq!(std::fs::read_to_string(&probe).unwrap(), "ran");
        std::fs::remove_file(&probe).unwrap();
        request.skills = Some(Vec::new());
        let output = env
            .rimz()
            .args(exec_args(&env, &request))
            .env("SHELL", &shell)
            .env("PATH", path_with_front(&shim_dir))
            .bounded_output()
            .unwrap();
        assert!(!output.status.success());
        assert!(
            !probe.exists(),
            "configured discovery errors must refuse before provider exec"
        );
    }
}

#[test]
fn sandbox_unusable_unlisted_skill_is_omitted_with_warning() {
    let env = Env::new();
    let root = env.home_root.join(".claude/skills");
    for name in ["listed", "plain", "bad"] {
        std::fs::create_dir_all(root.join(name)).unwrap();
        std::fs::write(root.join(name).join("SKILL.md"), "body\n").unwrap();
    }
    let metadata = "---\nname: bad\ndescription: &d x\nsummary: *d\n---\nbody\n";
    let bad = root.join("bad/SKILL.md");
    std::fs::write(&bad, metadata).unwrap();
    std::os::unix::fs::symlink("bad", root.join("alias")).unwrap();
    let library = env.rimz_home().join("skills");
    std::fs::create_dir_all(&library).unwrap();
    std::os::unix::fs::symlink(root.join("bad"), library.join("library-alias")).unwrap();
    std::fs::write(root.join("listed/SKILL.md"), metadata).unwrap();
    let vars = environment(&env);
    let state = env.store();
    let prepared = rimz::sandbox::plan(&SandboxInputs {
        env: &vars,
        cwd: &env.project_root,
        project_root: &env.project_root,
        worktree: None,
        checkout: None,
        add_dirs: &[],
        tmp_dir: &state.paths().temp_unit_dir(None),
        skills_dir: &state.paths().skills_dir,
        ssh_config_file: &env.home_root.join("missing-ssh-config"),
        ssh_config_copies_dir: &env.home_root.join("ssh-config-copies"),
        provider_home: None,
        provider_home_env_keys: &[],
        default_home: None,
        skills: SkillInputs {
            kind: "claude",
            home: Some(root.clone()),
            manual: ManualSkill::Frontmatter,
            withheld: &[],
            callable: Some(&["listed".parse().unwrap()]),
            grant: None,
        },
        host_mnt_ns: None,
        host_relay: None,
    })
    .unwrap();
    assert!(!state.paths().skills_dir.exists());
    assert!(!state.paths().tmp_dir.exists());
    assert_eq!(prepared.skipped.len(), 3);
    for (skipped, name) in prepared
        .skipped
        .iter()
        .zip(["alias", "bad", "library-alias"])
    {
        assert_eq!(skipped.name, name);
        assert_eq!(skipped.path, bad);
        assert!(matches!(&skipped.reason, SkipReason::Metadata(_)));
        assert!(
            skipped
                .to_string()
                .contains(&format!("starting without skill {name:?}"))
        );
    }
    let argv = rimz::sandbox::bwrap_argv(
        Path::new("/usr/bin/bwrap"),
        &prepared.plan,
        &env.project_root,
        &[],
    );
    assert!(
        argv.windows(2)
            .any(|args| args[0] == "--tmpfs" && Path::new(&args[1]) == root)
    );
    assert_eq!(
        skill_bind_source(&argv, &root.join("listed")),
        root.join("listed").canonicalize().unwrap()
    );
    let copy = skill_bind_source(&argv, &root.join("plain"));
    assert!(copy.starts_with(&state.paths().skills_dir));
    assert!(!copy.starts_with(&state.paths().tmp_dir));
    assert!(!copy.exists());
    rimz::sandbox::apply(&prepared).unwrap();
    assert!(state.paths().tmp_dir.is_dir());
    assert_eq!(
        std::fs::read_to_string(copy.join("SKILL.md")).unwrap(),
        "---\ndisable-model-invocation: true\n---\nbody\n"
    );
    assert!(!argv.iter().any(|arg| Path::new(arg) == root.join("bad")));
    for name in ["alias", "library-alias"] {
        assert!(!argv.iter().any(|arg| Path::new(arg) == root.join(name)));
    }
    assert_eq!(std::fs::read(&bad).unwrap(), metadata.as_bytes());
    assert!(
        std::fs::read_dir(&state.paths().skills_dir)
            .unwrap()
            .all(|entry| !entry
                .unwrap()
                .file_name()
                .as_encoded_bytes()
                .starts_with(b"."))
    );
}

#[test]
fn sandbox_unreadable_unlisted_skill_is_omitted_with_warning() {
    let env = Env::new();
    let root = env.home_root.join(".claude/skills");
    std::fs::create_dir_all(root.join("bad/scripts")).unwrap();
    std::fs::write(root.join("bad/SKILL.md"), "body\n").unwrap();
    // A self-referential symlink fails `canonicalize()` with `ELOOP` even as root.
    let unreadable = root.join("bad/scripts/run.sh");
    std::os::unix::fs::symlink("run.sh", &unreadable).unwrap();
    let vars = environment(&env);
    let prepared = skill_prepare(
        &env,
        &vars,
        SkillInputs {
            kind: "claude",
            home: Some(root.clone()),
            manual: ManualSkill::Frontmatter,
            withheld: &[],
            callable: Some(&[]),
            grant: None,
        },
    )
    .unwrap();
    assert_eq!(prepared.skipped.len(), 1);
    let skipped = &prepared.skipped[0];
    assert_eq!(skipped.name, "bad");
    assert_eq!(skipped.path, unreadable);
    assert!(matches!(&skipped.reason, SkipReason::Unreadable(_)));
    assert!(
        skipped
            .to_string()
            .contains("starting without skill \"bad\"")
    );
    let argv = rimz::sandbox::bwrap_argv(
        Path::new("/usr/bin/bwrap"),
        &prepared.plan,
        &env.project_root,
        &[],
    );
    assert!(
        argv.windows(2)
            .any(|args| args[0] == "--tmpfs" && Path::new(&args[1]) == root)
    );
    assert!(!argv.iter().any(|arg| Path::new(arg) == root.join("bad")));
}

#[test]
fn sandbox_skills_state_failure_still_refuses() {
    let env = Env::new();
    let root = env.home_root.join(".claude/skills");
    std::fs::create_dir_all(root.join("plain")).unwrap();
    std::fs::write(root.join("plain/SKILL.md"), "body\n").unwrap();
    let state = env.store();
    std::fs::create_dir_all(state.paths().skills_dir.parent().unwrap()).unwrap();
    std::fs::write(&state.paths().skills_dir, "not a directory").unwrap();
    assert!(
        skill_argv(
            &env,
            &environment(&env),
            SkillInputs {
                kind: "claude",
                home: Some(root),
                manual: ManualSkill::Frontmatter,
                withheld: &[],
                callable: Some(&[]),
                grant: None,
            },
        )
        .is_err()
    );
}

#[test]
fn sandboxed_exec_merges_library_without_native_skill_root() {
    if !available() {
        return;
    }
    let env = Env::new();
    env.record(&env.project_root);
    enable(&env);
    let root = env.home_root.join(".agents/skills");
    let library = env.rimz_home().join("skills/library-only");
    std::fs::create_dir_all(&library).unwrap();
    std::fs::write(library.join("SKILL.md"), "library body").unwrap();
    assert!(!root.exists());
    let shim_dir = write_env_dump_shim(&env, "codex");
    std::fs::write(
        shim_dir.join("codex"),
        r#"#!/bin/sh
set -eu
test "$(cat "$HOME/.agents/skills/library-only/SKILL.md")" = 'library body'
if touch "$HOME/.agents/skills/library-only/changed" 2>/dev/null; then exit 1; fi
printf consumed > /tmp/library-probe
"#,
    )
    .unwrap();
    let request = ExecRequest::bare_launch(AgentKind::new_unchecked("codex"), Vec::new());
    env.rimz()
        .args(exec_args(&env, &request))
        .env("SHELL", write_fake_login_shell(&env, "library-shell", &[]))
        .env("PATH", path_with_front(&shim_dir))
        .assert_success_within_timeout("library-only skill discovery");
    assert_eq!(
        std::fs::read_to_string(
            env.store()
                .paths()
                .temp_unit_dir(None)
                .join("library-probe")
        )
        .unwrap(),
        "consumed"
    );
    assert!(root.is_dir());
    assert_eq!(std::fs::read_dir(root).unwrap().count(), 0);
    assert_eq!(
        std::fs::read_to_string(library.join("SKILL.md")).unwrap(),
        "library body"
    );
    assert!(!library.join("changed").exists());
}

#[test]
fn sandbox_merges_rimz_library_and_provider_root_wins() {
    let env = Env::new();
    let root = env.home_root.join(".claude/skills");
    std::fs::create_dir_all(root.join("shared")).unwrap();
    std::fs::write(root.join("shared/SKILL.md"), "provider\n").unwrap();
    for source in ["rimz_home", "home", "override"] {
        let mut vars = environment(&env);
        let library = match source {
            "rimz_home" => env.rimz_home().join("skills"),
            "home" => {
                vars.remove("RIMZ_HOME");
                env.home_root.join(".rimz/skills")
            }
            _ => {
                let root = env.home_root.join("relocated");
                vars.insert("RIMZ_AGENTS_HOME".to_owned(), root.display().to_string());
                root.join("skills")
            }
        };
        for name in ["shared", "library-only"] {
            std::fs::create_dir_all(library.join(name)).unwrap();
            std::fs::write(library.join(name).join("SKILL.md"), "library\n").unwrap();
        }
        let pack = install_skill_pack(
            library.parent().unwrap(),
            &env.home_root.join(format!("source-{source}")),
            "crew",
            &["shared", "library-only", "pack-only", "excluded"],
        );
        rimz::packs::exclude(
            library.parent().unwrap(),
            &"crew".parse().unwrap(),
            &rimz::packs::ExclusionTarget::Item(rimz::packs::ItemKey {
                kind: rimz::packs::ItemType::Skills,
                name: "excluded".into(),
            }),
        )
        .unwrap();
        std::os::unix::fs::symlink(pack.join("skills/excluded"), root.join("excluded")).unwrap();
        std::fs::write(library.join("notes"), "not a skill").unwrap();
        std::fs::create_dir_all(library.join("not-a-skill")).unwrap();
        let argv = skill_argv(
            &env,
            &vars,
            SkillInputs {
                kind: "claude",
                home: Some(root.clone()),
                manual: ManualSkill::Frontmatter,
                withheld: &[],
                callable: None,
                grant: None,
            },
        )
        .unwrap();
        assert_eq!(
            skill_bind_source(&argv, &root.join("shared")),
            root.join("shared").canonicalize().unwrap()
        );
        assert_eq!(
            skill_bind_source(&argv, &root.join("library-only")),
            library.join("library-only").canonicalize().unwrap()
        );
        assert_eq!(
            skill_bind_source(&argv, &root.join("pack-only")),
            pack.join("skills/pack-only").canonicalize().unwrap()
        );
        for name in ["excluded", "notes", "not-a-skill"] {
            assert!(
                !argv.iter().any(|arg| Path::new(arg) == root.join(name)),
                "{argv:?}"
            );
        }
        assert_eq!(
            argv.windows(2).filter(|args| args[0] == "--tmpfs").count(),
            1
        );
        assert!(
            argv.windows(2)
                .any(|args| args[0] == "--tmpfs" && Path::new(&args[1]) == root)
        );
        assert!(!root.join("library-only").exists());
        assert!(!env.store().paths().skills_dir.exists());
        std::fs::remove_file(root.join("excluded")).unwrap();
    }
}

#[test]
fn sandbox_matching_owned_pack_links_need_no_view_but_stale_links_do() {
    let env = Env::new();
    let pack = install_skill_pack(
        &env.agents_home(),
        &env.home_root.join("source"),
        "crew",
        &["packed"],
    );
    let root = env.home_root.join(".claude/skills");
    std::fs::create_dir_all(&root).unwrap();
    std::os::unix::fs::symlink(pack.join("skills/packed"), root.join("packed")).unwrap();
    for excluded in [false, true] {
        if excluded {
            rimz::packs::exclude(
                &env.agents_home(),
                &"crew".parse().unwrap(),
                &rimz::packs::ExclusionTarget::Type(rimz::packs::ItemType::Skills),
            )
            .unwrap();
        }
        let argv = skill_argv(
            &env,
            &environment(&env),
            SkillInputs {
                kind: "claude",
                home: Some(root.clone()),
                manual: ManualSkill::Frontmatter,
                withheld: &[],
                callable: None,
                grant: None,
            },
        )
        .unwrap();
        assert_eq!(
            argv.iter().any(|arg| arg == "--tmpfs"),
            excluded,
            "{argv:?}"
        );
        assert!(
            !argv.iter().any(|arg| Path::new(arg) == root.join("packed")),
            "{argv:?}"
        );
    }
}

/// A grant with no `skills` list withholds each `rimz-*` skill the view enumerates and the grant
/// leaves out, keeping the user's own and the granted ones, with no outside list of names.
#[test]
fn scoped_skill_view_withholds_the_rimz_skills_a_grant_leaves_out() {
    let env = Env::new();
    let root = env.home_root.join(".claude/skills");
    let names = ["commit", "rimz-lsp", "rimz-watch"];
    for name in names {
        std::fs::create_dir_all(root.join(name)).unwrap();
        std::fs::write(root.join(name).join("SKILL.md"), format!("{name}\n")).unwrap();
    }
    let root = root.canonicalize().unwrap();
    let grant: Vec<rimz::config::RimzEntry> = vec!["rimz-lsp".parse().unwrap()];
    let vars = environment(&env);
    let argv = skill_argv(
        &env,
        &vars,
        SkillInputs {
            kind: "claude",
            home: Some(root.clone()),
            manual: ManualSkill::Frontmatter,
            withheld: &[],
            callable: None,
            grant: Some(&grant),
        },
    )
    .unwrap();
    let shown: Vec<String> = names
        .iter()
        .map(|name| {
            let target = root.join(name);
            let source = argv
                .windows(3)
                .find(|args| args[0] == "--ro-bind" && Path::new(&args[2]) == target)
                .map_or(target.clone(), |args| PathBuf::from(&args[1]));
            std::fs::read_to_string(source.join("SKILL.md")).unwrap()
        })
        .collect();
    assert_eq!(
        shown,
        [
            "commit\n",
            "rimz-lsp\n",
            "---\ndisable-model-invocation: true\n---\nrimz-watch\n"
        ]
    );
}

#[test]
fn scoped_child_skill_view_withholds_only_delegation_without_a_profile_list() {
    let env = Env::new();
    let root = env.home_root.join(".claude/skills");
    for name in ["commit", "rimz-subagents"] {
        std::fs::create_dir_all(root.join(name)).unwrap();
        std::fs::write(root.join(name).join("SKILL.md"), format!("{name}\n")).unwrap();
    }
    let root = root.canonicalize().unwrap();
    let state = env.store();
    let runtime_root = tempfile::tempdir().unwrap();
    let runtime = rimz::disk::paths::RuntimePaths::under(
        rimz::WorkspaceId::from_project_root(&env.project_root),
        runtime_root.path(),
    )
    .unwrap();
    let machine = rimz::config::MachineConfig::default();
    let vars = environment(&env);
    let mut actual = Vec::new();
    // A parent that serves no RimZ capability keeps the skill; one that serves
    // `rimz-subagents` withholds it as it withholds any served capability's skill.
    for (child, mcps) in [(false, Some(Vec::new())), (false, None), (true, None)] {
        let mut request = ExecRequest::bare_launch(AgentKind::new_unchecked("claude"), Vec::new());
        request.subagent = child;
        request.mcps = mcps;
        let plan =
            rimz::harness::launch_plan::compile(rimz::harness::launch_plan::LaunchPlanInputs {
                request: &request,
                cwd: &env.project_root,
                project_root: &env.project_root,
                rimz_bin: Path::new("/bin/rimz"),
                runtime: &runtime,
                state: state.paths(),
                effective: None,
                machine: &machine,
                accounts: &machine.accounts,
                isolation: Isolation::Scoped,
                bwrap: Some(Path::new("/usr/bin/bwrap")),
                agents: Ok(&rimz::store::runtime::AuditRows::default()),
                ambient_env: &vars,
                agent_shell: None,
                recorded_system_prompt_digest: None,
                host_mnt_ns: None,
                host_relay: None,
            })
            .unwrap();
        rimz::harness::launch_plan::apply(&plan).unwrap();
        let argv = &plan.process().argv;
        let mut shown = Vec::new();
        for name in ["commit", "rimz-subagents"] {
            let target = root.join(name);
            let source = argv
                .windows(3)
                .find(|args| args[0] == "--ro-bind" && Path::new(&args[2]) == target)
                .map_or(target.as_path(), |args| Path::new(&args[1]));
            shown.push(std::fs::read_to_string(source.join("SKILL.md")).unwrap());
            assert_eq!(
                std::fs::read_to_string(target.join("SKILL.md")).unwrap(),
                format!("{name}\n")
            );
        }
        actual.push(shown);
    }
    assert_eq!(
        actual,
        [
            vec!["commit\n", "rimz-subagents\n"],
            vec![
                "commit\n",
                "---\ndisable-model-invocation: true\n---\nrimz-subagents\n"
            ],
            vec![
                "commit\n",
                "---\ndisable-model-invocation: true\n---\nrimz-subagents\n"
            ],
        ]
    );
    for (home, manual) in [
        (None, ManualSkill::Frontmatter),
        (Some(root), ManualSkill::Unsupported),
    ] {
        let plan = skill_prepare(
            &env,
            &environment(&env),
            SkillInputs {
                kind: "unregistered",
                home,
                manual,
                callable: None,
                grant: None,
                withheld: &["rimz-subagents"],
            },
        );
        assert!(
            plan.is_ok(),
            "an unconfigured child keeps native discovery when withholding is unsupported"
        );
    }
}

/// A scoped launch that registers a capability's tools marks the rimz skill
/// of the same name user-only, on Claude and Codex, with a profile list and
/// without one; a launch that registers none of them marks nothing.
#[test]
fn scoped_view_hides_each_skill_whose_mcp_tools_the_launch_registers() {
    let env = Env::new();
    let state = env.store();
    let runtime_root = tempfile::tempdir().unwrap();
    let runtime = rimz::disk::paths::RuntimePaths::under(
        rimz::WorkspaceId::from_project_root(&env.project_root),
        runtime_root.path(),
    )
    .unwrap();
    let machine = rimz::config::MachineConfig::default();
    let vars = environment(&env);
    let names = ["commit", "rimz-lsp", "rimz-watch"];
    let mut actual = Vec::new();
    let mut expected = Vec::new();
    for (kind, root) in [("claude", ".claude/skills"), ("codex", ".agents/skills")] {
        let root = env.home_root.join(root);
        for name in names {
            std::fs::create_dir_all(root.join(name)).unwrap();
            std::fs::write(
                root.join(name).join("SKILL.md"),
                format!("---\nname: {name}\ndescription: {name}\n---\n{name}\n"),
            )
            .unwrap();
        }
        let root = root.canonicalize().unwrap();
        for (listed, mcps, off, hidden) in [
            (false, None, false, &["rimz-lsp", "rimz-watch"][..]),
            (true, None, false, &["rimz-lsp", "rimz-watch"][..]),
            (true, Some(&["rimz-lsp"][..]), false, &["rimz-lsp"][..]),
            (false, Some(&[][..]), false, &[][..]),
            (false, None, true, &[][..]),
        ] {
            if off && kind != "codex" {
                continue;
            }
            let args = if off {
                vec!["-c".to_owned(), "mcp_servers.rimz.enabled=false".to_owned()]
            } else {
                Vec::new()
            };
            let mut request = ExecRequest::bare_launch(AgentKind::new_unchecked(kind), args);
            request.skills = listed.then(|| names.map(|name| name.parse().unwrap()).to_vec());
            request.mcps = mcps.map(|mcps| mcps.iter().map(|name| name.parse().unwrap()).collect());
            let plan =
                rimz::harness::launch_plan::compile(rimz::harness::launch_plan::LaunchPlanInputs {
                    request: &request,
                    cwd: &env.project_root,
                    project_root: &env.project_root,
                    rimz_bin: Path::new("/bin/rimz"),
                    runtime: &runtime,
                    state: state.paths(),
                    effective: None,
                    machine: &machine,
                    accounts: &machine.accounts,
                    isolation: Isolation::Scoped,
                    bwrap: Some(Path::new("/usr/bin/bwrap")),
                    agents: Ok(&rimz::store::runtime::AuditRows::default()),
                    ambient_env: &vars,
                    agent_shell: None,
                    recorded_system_prompt_digest: None,
                    host_mnt_ns: None,
                    host_relay: None,
                })
                .unwrap();
            let argv = &plan.process().argv;
            let marked: Vec<_> = names
                .into_iter()
                .filter(|name| {
                    let target = root.join(name);
                    argv.windows(3).any(|args| {
                        args[0] == "--ro-bind"
                            && Path::new(&args[2]) == target
                            && Path::new(&args[1]) != target
                    })
                })
                .collect();
            let case = format!("{kind} listed={listed} {mcps:?} off={off}");
            actual.push((case.clone(), marked));
            expected.push((case, hidden.to_vec()));
        }
    }
    assert_eq!(actual, expected);
}

#[test]
fn sandbox_empty_skill_list_makes_every_skill_manual() {
    let env = Env::new();
    let root = env.home_root.join(".claude/skills");
    let library = env.rimz_home().join("skills");
    for (source, name) in [(&root, "native"), (&library, "library-only")] {
        std::fs::create_dir_all(source.join(name)).unwrap();
        std::fs::write(source.join(name).join("SKILL.md"), format!("{name}\n")).unwrap();
    }
    let argv = skill_argv(
        &env,
        &environment(&env),
        SkillInputs {
            kind: "claude",
            home: Some(root.clone()),
            manual: ManualSkill::Frontmatter,
            withheld: &[],
            callable: Some(&[]),
            grant: None,
        },
    )
    .unwrap();
    assert_eq!(
        argv.windows(3)
            .filter(|args| args[0] == "--ro-bind")
            .count(),
        2,
        "library copies bind only at the discovery path, not over the host library"
    );
    for (source, name) in [(&root, "native"), (&library, "library-only")] {
        let copy = skill_bind_source(&argv, &root.join(name));
        assert!(copy.starts_with(&env.store().paths().skills_dir));
        assert_eq!(
            std::fs::read_to_string(copy.join("SKILL.md")).unwrap(),
            format!("---\ndisable-model-invocation: true\n---\n{name}\n")
        );
        assert_eq!(
            std::fs::read_to_string(source.join(name).join("SKILL.md")).unwrap(),
            format!("{name}\n")
        );
    }
}

#[test]
fn sandbox_manual_copies_are_content_addressed() {
    use std::os::unix::fs::PermissionsExt;

    let env = Env::new();
    let root = env.home_root.join(".claude/skills");
    let source = root.join("manual");
    std::fs::create_dir_all(source.join("scripts")).unwrap();
    std::fs::write(source.join("SKILL.md"), "manual body\n").unwrap();
    std::fs::write(source.join("scripts/run.sh"), "echo original\n").unwrap();
    std::fs::set_permissions(
        source.join("scripts/run.sh"),
        std::fs::Permissions::from_mode(0o755),
    )
    .unwrap();
    let companion = env.home_root.join("companion.bin");
    std::fs::write(&companion, [0, 0xff, 1]).unwrap();
    std::os::unix::fs::symlink(&companion, source.join("companion.bin")).unwrap();
    std::os::unix::fs::symlink("missing", source.join("broken")).unwrap();
    let prepare = || {
        let argv = skill_argv(
            &env,
            &environment(&env),
            SkillInputs {
                kind: "claude",
                home: Some(root.clone()),
                manual: ManualSkill::Frontmatter,
                withheld: &[],
                callable: Some(&[]),
                grant: None,
            },
        )
        .unwrap();
        skill_bind_source(&argv, &source)
    };
    let barrier = std::sync::Barrier::new(4);
    let first = std::thread::scope(|scope| {
        let handles: Vec<_> = (0..4)
            .map(|_| {
                scope.spawn(|| {
                    barrier.wait();
                    prepare()
                })
            })
            .collect();
        let copies: Vec<_> = handles
            .into_iter()
            .map(|handle| handle.join().unwrap())
            .collect();
        assert!(copies.iter().all(|copy| copy == &copies[0]));
        copies[0].clone()
    });
    assert_eq!(first, prepare());
    let state = env.store();
    assert_eq!(
        std::fs::read_dir(&state.paths().skills_dir)
            .unwrap()
            .count(),
        1
    );
    assert_eq!(
        std::fs::read(first.join("companion.bin")).unwrap(),
        [0, 0xff, 1]
    );
    assert!(!first.join("companion.bin").is_symlink());
    assert!(!first.join("broken").exists());
    assert_eq!(
        std::fs::metadata(first.join("scripts/run.sh"))
            .unwrap()
            .permissions()
            .mode()
            & 0o777,
        0o755
    );
    assert_eq!(
        std::fs::read_to_string(first.join("scripts/run.sh")).unwrap(),
        "echo original\n"
    );
    std::fs::write(source.join("scripts/run.sh"), "echo edited\n").unwrap();
    let second = prepare();
    assert_ne!(first, second);
    assert_eq!(
        std::fs::read_dir(&state.paths().skills_dir)
            .unwrap()
            .count(),
        2
    );
    assert_eq!(
        std::fs::read_to_string(first.join("scripts/run.sh")).unwrap(),
        "echo original\n"
    );
    assert_eq!(
        std::fs::read_to_string(second.join("scripts/run.sh")).unwrap(),
        "echo edited\n"
    );
    assert_eq!(
        std::fs::read_to_string(source.join("SKILL.md")).unwrap(),
        "manual body\n"
    );
    assert!(source.join("companion.bin").is_symlink());
    assert!(source.join("broken").is_symlink());
    assert_eq!(std::fs::read(companion).unwrap(), [0, 0xff, 1]);
}

#[test]
fn sandbox_codex_manual_writes_openai_policy() {
    let env = Env::new();
    let root = env.home_root.join(".agents/skills");
    let metadata =
        "interface:\n  display_name: Keep me\npolicy:\n  allow_implicit_invocation: true\n";
    for name in ["existing", "missing", "callable"] {
        std::fs::create_dir_all(root.join(name)).unwrap();
        std::fs::write(root.join(name).join("SKILL.md"), "codex body\n").unwrap();
    }
    std::fs::create_dir_all(root.join("existing/agents")).unwrap();
    std::fs::write(root.join("existing/agents/openai.yaml"), metadata).unwrap();
    let argv = skill_argv(
        &env,
        &environment(&env),
        SkillInputs {
            kind: "codex",
            home: Some(root.clone()),
            manual: ManualSkill::OpenAiPolicy,
            withheld: &[],
            callable: Some(&["callable".parse().unwrap()]),
            grant: None,
        },
    )
    .unwrap();
    for name in ["existing", "missing"] {
        let copy = skill_bind_source(&argv, &root.join(name));
        let expected = if name == "existing" {
            metadata.replace("true", "false")
        } else {
            "policy:\n  allow_implicit_invocation: false\n".to_owned()
        };
        assert_eq!(
            std::fs::read_to_string(copy.join("agents/openai.yaml")).unwrap(),
            expected
        );
        assert_eq!(
            std::fs::read_to_string(copy.join("SKILL.md")).unwrap(),
            "codex body\n"
        );
    }
    assert_eq!(
        skill_bind_source(&argv, &root.join("callable")),
        root.join("callable").canonicalize().unwrap()
    );
    assert_eq!(
        std::fs::read_to_string(root.join("existing/agents/openai.yaml")).unwrap(),
        metadata
    );
    assert!(!root.join("missing/agents").exists());
    assert!(!root.join("callable/agents").exists());
}

#[test]
fn sandbox_unsupported_provider_refuses_skill_list() {
    let env = Env::new();
    let root = env.home_root.join(".agents/skills");
    for installed in [false, true] {
        if installed {
            std::fs::create_dir_all(root.join("native")).unwrap();
        }
        let callable = ["native".parse().unwrap()];
        for list in [&[][..], &callable[..]] {
            let err = skill_argv(
                &env,
                &environment(&env),
                SkillInputs {
                    kind: "amp",
                    home: Some(root.clone()),
                    manual: ManualSkill::Unsupported,
                    withheld: &[],
                    callable: Some(list),
                    grant: None,
                },
            )
            .unwrap_err();
            assert!(matches!(&err, SandboxErr::ManualSkillsUnsupported { kind } if kind == "amp"));
            assert!(err.to_string().ends_with("remove the profile skills list"));
            assert!(!env.store().paths().tmp_dir.exists());
            assert!(!env.store().paths().skills_dir.exists());
        }
    }
    let err = skill_argv(
        &env,
        &environment(&env),
        SkillInputs {
            kind: "plugin",
            home: None,
            manual: ManualSkill::Unsupported,
            withheld: &[],
            callable: Some(&[]),
            grant: None,
        },
    )
    .unwrap_err();
    assert!(matches!(err, SandboxErr::SkillsNeedRoot { .. }));
    // A grant restricts only what it would withhold: a rootless view plans as with no grant, and
    // a kind that cannot mark skills user-only refuses only over a `rimz-*` skill left out.
    let rootless = SkillInputs {
        kind: "plugin",
        home: None,
        manual: ManualSkill::Unsupported,
        withheld: &[],
        callable: None,
        grant: Some(&[]),
    };
    assert!(skill_argv(&env, &environment(&env), rootless).is_ok());
    let grant: Vec<rimz::config::RimzEntry> = vec!["rimz-watch".parse().unwrap()];
    let granted = || SkillInputs {
        kind: "plugin",
        home: Some(root.clone()),
        manual: ManualSkill::Unsupported,
        withheld: &[],
        callable: None,
        grant: Some(&grant),
    };
    for name in ["rimz-watch", "native"] {
        std::fs::create_dir_all(root.join(name)).unwrap();
        std::fs::write(root.join(name).join("SKILL.md"), "body\n").unwrap();
    }
    assert!(skill_argv(&env, &environment(&env), granted()).is_ok());
    // A skill withheld under a grant refuses only once the inventory holds it.
    let withheld = ["rimz-ask"];
    let asking: Vec<rimz::config::RimzEntry> =
        vec!["rimz-watch".parse().unwrap(), "rimz-ask".parse().unwrap()];
    let withholding = || SkillInputs {
        withheld: &withheld,
        grant: Some(&asking),
        ..granted()
    };
    assert!(skill_argv(&env, &environment(&env), withholding()).is_ok());
    std::fs::create_dir_all(root.join("rimz-ask")).unwrap();
    std::fs::write(root.join("rimz-ask/SKILL.md"), "body\n").unwrap();
    let err = skill_argv(&env, &environment(&env), withholding()).unwrap_err();
    assert!(matches!(&err, SandboxErr::ManualSkillsUnsupported { kind } if kind == "plugin"));
    assert_eq!(
        err.to_string(),
        "provider plugin cannot mark skills user-only; remove the profile skills list"
    );
    std::fs::remove_dir_all(root.join("rimz-ask")).unwrap();
    std::fs::create_dir_all(root.join("rimz-lsp")).unwrap();
    std::fs::write(root.join("rimz-lsp/SKILL.md"), "body\n").unwrap();
    let err = skill_argv(&env, &environment(&env), granted()).unwrap_err();
    assert!(matches!(err, SandboxErr::GrantNeedsView { .. }));
    assert_eq!(
        err.to_string(),
        "provider plugin has no skill view to withhold the RimZ skills the profile's \
         `capabilities:` list leaves out; launch it at host isolation, or write its `tools:` instead"
    );
}

#[test]
fn sandbox_antigravity_skill_list_views_its_global_root() {
    let env = Env::new();
    let vars = environment(&env);
    let agy = rimz::agents::definition_by_kind("antigravity").unwrap();
    let root = env.home_root.join(".gemini/config/skills");
    assert_eq!(agy.skills_home(&vars), Some(root.clone()));
    assert!(!matches!(
        rimz::sandbox::preflight_launch(
            Isolation::Scoped,
            &AgentKind::new_unchecked("antigravity"),
            true,
            agy.manual_skill(),
        ),
        Err(SandboxErr::ManualSkillsUnsupported { .. })
    ));
    for name in ["listed", "hidden"] {
        std::fs::create_dir_all(root.join(name)).unwrap();
        std::fs::write(root.join(name).join("SKILL.md"), "body\n").unwrap();
    }
    let native = [
        env.home_root.join(".gemini/skills"),
        env.home_root.join(".gemini/antigravity-cli/skills"),
    ];
    for native_root in &native {
        std::fs::create_dir_all(native_root.join("native")).unwrap();
        std::fs::write(native_root.join("native/SKILL.md"), "body\n").unwrap();
    }
    let argv = skill_argv(
        &env,
        &vars,
        SkillInputs {
            kind: "antigravity",
            home: agy.skills_home(&vars),
            manual: agy.manual_skill(),
            withheld: &[],
            callable: Some(&["listed".parse().unwrap()]),
            grant: None,
        },
    )
    .unwrap();
    assert!(
        argv.windows(2)
            .any(|args| args[0] == "--tmpfs" && Path::new(&args[1]) == root)
    );
    assert_eq!(
        skill_bind_source(&argv, &root.join("listed")),
        root.join("listed").canonicalize().unwrap()
    );
    let copy = skill_bind_source(&argv, &root.join("hidden"));
    assert_eq!(
        std::fs::read_to_string(copy.join("SKILL.md")).unwrap(),
        "---\ndisable-model-invocation: true\n---\nbody\n"
    );
    for native_root in &native {
        assert!(
            !argv
                .iter()
                .any(|arg| Path::new(arg).starts_with(native_root)),
            "{} stays native: {argv:?}",
            native_root.display()
        );
    }
}

#[test]
fn sandbox_prepare_preserves_symlinked_skill_sources() {
    let env = Env::new();
    let root = env.home_root.join(".agents/skills");
    let source = env.home_root.join("library/visible");
    std::fs::create_dir_all(&source).unwrap();
    std::fs::create_dir_all(root.join("hidden")).unwrap();
    std::fs::write(root.join("hidden/SKILL.md"), "manual body\n").unwrap();
    std::os::unix::fs::symlink(&source, root.join("visible")).unwrap();
    std::os::unix::fs::symlink("missing", root.join("broken")).unwrap();
    let mut vars = environment(&env);
    vars.insert(
        "CLAUDE_CONFIG_DIR".to_owned(),
        env.home_root.join(".claude").display().to_string(),
    );
    let callable = ["visible".parse().unwrap()];
    let state = env.store();
    let mut inputs = SandboxInputs {
        env: &vars,
        cwd: &env.project_root,
        project_root: &env.project_root,
        worktree: None,
        checkout: None,
        add_dirs: &[],
        tmp_dir: &state.paths().temp_unit_dir(None),
        skills_dir: &state.paths().skills_dir,
        ssh_config_file: &env.home_root.join("missing-ssh-config"),
        ssh_config_copies_dir: &env.home_root.join("ssh-config-copies"),
        provider_home: None,
        provider_home_env_keys: &["CODEX_HOME"],
        default_home: None,
        skills: SkillInputs {
            kind: "codex",
            home: Some(root.clone()),
            manual: ManualSkill::OpenAiPolicy,
            withheld: &[],
            callable: Some(&callable),
            grant: None,
        },
        host_mnt_ns: None,
        host_relay: None,
    };
    let plan = rimz::sandbox::plan(&inputs).unwrap();
    rimz::sandbox::apply(&plan).unwrap();
    assert_eq!(plan.pins["CODEX_HOME"], rimz::sandbox::EnvPin::Unset);
    assert!(!plan.pins.contains_key("CLAUDE_CONFIG_DIR"));
    assert_eq!(
        plan.pins["HOME"],
        rimz::sandbox::EnvPin::Set(env.home_root.display().to_string())
    );
    assert_eq!(
        plan.pins["TMPDIR"],
        rimz::sandbox::EnvPin::Set("/tmp".to_owned())
    );
    assert_eq!(
        plan.pins["SCCACHE_CLIENT_SIDE"],
        rimz::sandbox::EnvPin::Set("1".to_owned())
    );
    assert!(!plan.pins.contains_key("PATH"));
    let argv = rimz::sandbox::bwrap_argv(
        Path::new("/usr/bin/bwrap"),
        &plan.plan,
        inputs.cwd,
        &["true".into()],
    );
    assert!(argv.windows(3).any(|args| args
        == [
            "--symlink",
            source.to_str().unwrap(),
            root.join("visible").to_str().unwrap()
        ]));
    assert!(argv.iter().any(|arg| arg.ends_with("/hidden")));
    let copy = skill_bind_source(&argv, &root.join("hidden"));
    assert!(copy.starts_with(&state.paths().skills_dir));
    assert_eq!(
        std::fs::read_to_string(copy.join("agents/openai.yaml")).unwrap(),
        "policy:\n  allow_implicit_invocation: false\n"
    );
    assert_eq!(
        std::fs::read_to_string(root.join("hidden/SKILL.md")).unwrap(),
        "manual body\n"
    );
    assert!(!root.join("hidden/agents").exists());
    assert!(!argv.iter().any(|arg| arg.ends_with("/broken")));
    let unknown = ["absent".parse().unwrap()];
    inputs.skills.callable = Some(&unknown);
    let err = rimz::sandbox::plan(&inputs).err().unwrap();
    assert!(matches!(err, SandboxErr::UnknownSkill { .. }));
    assert!(err.to_string().contains(root.to_str().unwrap()));
}

#[test]
fn sandbox_symlinked_manual_skills_resolve_shared_modules() {
    let env = Env::new();
    env.record(&env.project_root);
    let root = env.home_root.join(".claude/skills");
    let source = env.home_root.join(".agents/skills/manual");
    let shared = source.parent().unwrap().join("_shared");
    std::fs::create_dir_all(&root).unwrap();
    std::fs::create_dir_all(source.join("scripts")).unwrap();
    std::fs::create_dir_all(&shared).unwrap();
    std::fs::write(source.join("SKILL.md"), "manual body\n").unwrap();
    std::fs::write(shared.join("probe.py"), "value = 'shared module'\n").unwrap();
    std::fs::write(
        source.join("scripts/run.py"),
        "from pathlib import Path\nimport sys\nroot = Path(__file__).resolve().parents[2]\nsys.path.insert(0, str(root / '_shared'))\nfrom probe import value\nassert 'disable-model-invocation: true' in (root / 'manual/SKILL.md').read_text()\nprint(value)\n",
    )
    .unwrap();
    std::os::unix::fs::symlink("../../.agents/skills/manual", root.join("relative")).unwrap();
    std::os::unix::fs::symlink(&source, root.join("absolute")).unwrap();
    std::fs::write(root.join("AGENTS.md"), "root instructions\n").unwrap();
    std::os::unix::fs::symlink("AGENTS.md", root.join("CLAUDE.md")).unwrap();
    let execute = available() && {
        let python3 = which::which("python3").is_ok();
        if !python3 {
            crate::common::skip("python3 not on PATH");
        }
        python3
    };
    for workaround in [false, true] {
        if workaround {
            std::os::unix::fs::symlink("../../.agents/skills/_shared", root.join("_shared"))
                .unwrap();
        }
        let argv = skill_argv(
            &env,
            &environment(&env),
            SkillInputs {
                kind: "claude",
                home: Some(root.clone()),
                manual: ManualSkill::Frontmatter,
                withheld: &[],
                callable: Some(&[]),
                grant: None,
            },
        )
        .unwrap();
        for (name, target) in [
            ("relative", Path::new("../../.agents/skills/manual")),
            ("absolute", source.as_path()),
            ("CLAUDE.md", Path::new("AGENTS.md")),
        ] {
            assert!(argv.windows(3).any(|args| args[0] == "--symlink"
                && Path::new(&args[1]) == target
                && Path::new(&args[2]) == root.join(name)));
        }
        let copy = skill_bind_source(&argv, &source);
        assert!(copy.starts_with(&env.store().paths().skills_dir));
        assert_eq!(
            argv.windows(3)
                .filter(|args| args[0] == "--ro-bind" && Path::new(&args[2]) == source)
                .count(),
            1
        );
        assert!(!argv.windows(3).any(|args| args[0] == "--ro-bind"
            && (Path::new(&args[2]) == shared || Path::new(&args[2]) == root.join("_shared"))));
        assert_eq!(
            std::fs::read_dir(&env.store().paths().skills_dir)
                .unwrap()
                .count(),
            1
        );
        assert_eq!(
            std::fs::read_to_string(source.join("SKILL.md")).unwrap(),
            "manual body\n"
        );
        if !execute {
            continue;
        }
        enable(&env);
        let shim_dir = write_env_dump_shim(&env, "claude");
        std::fs::write(
            shim_dir.join("claude"),
            "#!/bin/sh\nset -eu\ntest -L \"$HOME/.claude/skills/relative\"\ntest -L \"$HOME/.claude/skills/absolute\"\ntest -L \"$HOME/.claude/skills/CLAUDE.md\"\ntest \"$(cat \"$HOME/.claude/skills/CLAUDE.md\")\" = 'root instructions'\npython3 \"$HOME/.claude/skills/relative/scripts/run.py\" > /tmp/probe-shared\n",
        )
        .unwrap();
        let mut request = ExecRequest::bare_launch(AgentKind::new_unchecked("claude"), Vec::new());
        request.skills = Some(vec![]);
        env.rimz()
            .args(exec_args(&env, &request))
            .env(
                "SHELL",
                write_fake_login_shell(&env, "symlink-skills-shell", &[]),
            )
            .env("PATH", path_with_front(&shim_dir))
            .env_remove("CLAUDE_CONFIG_DIR")
            .assert_success_within_timeout("symlinked skill shared module import");
        assert_eq!(
            std::fs::read_to_string(env.store().paths().temp_unit_dir(None).join("probe-shared"))
                .unwrap(),
            "shared module\n"
        );
    }
}

#[test]
fn sandbox_skill_aliases_require_matching_invocation_policies() {
    let env = Env::new();
    let root = env.home_root.join(".agents/skills");
    let source = root.join("native");
    std::fs::create_dir_all(&source).unwrap();
    std::fs::write(source.join("SKILL.md"), "native body\n").unwrap();
    std::os::unix::fs::symlink("native", root.join("alias")).unwrap();
    for names in [
        vec!["alias"],
        vec!["native"],
        vec![],
        vec!["alias", "native"],
    ] {
        let callable: Vec<_> = names.iter().map(|name| name.parse().unwrap()).collect();
        let result = skill_argv(
            &env,
            &environment(&env),
            SkillInputs {
                kind: "codex",
                home: Some(root.clone()),
                manual: ManualSkill::OpenAiPolicy,
                withheld: &[],
                callable: Some(&callable),
                grant: None,
            },
        );
        if names.len() == 1 {
            let err = result.unwrap_err();
            assert!(
                matches!(&err, SandboxErr::ConflictingSkillAliases { listed, unlisted, path }
                if listed == names[0] && unlisted != listed && path == &source)
            );
            assert!(
                err.to_string()
                    .ends_with("list both names or neither in the profile skills list")
            );
            assert!(!env.store().paths().skills_dir.exists());
            continue;
        }
        let argv = result.unwrap();
        if names.is_empty() {
            assert!(skill_bind_source(&argv, &source).starts_with(&env.store().paths().skills_dir));
            assert_eq!(
                argv.windows(3)
                    .filter(|args| args[0] == "--ro-bind")
                    .count(),
                1
            );
        } else {
            assert!(!argv.iter().any(|arg| arg == "--tmpfs"));
        }
    }
}

#[test]
fn sandbox_non_skill_entries_are_never_materialized() {
    let env = Env::new();
    let root = env.home_root.join(".agents/skills");
    std::fs::create_dir_all(root.join("_shared")).unwrap();
    std::fs::write(root.join("_shared/module.py"), "shared\n").unwrap();
    std::fs::write(root.join("AGENTS.md"), "instructions\n").unwrap();
    std::os::unix::fs::symlink("AGENTS.md", root.join("CLAUDE.md")).unwrap();
    for overlay in [false, true] {
        if overlay {
            let library = env.rimz_home().join("skills/library-only");
            std::fs::create_dir_all(&library).unwrap();
            std::fs::write(library.join("SKILL.md"), "library\n").unwrap();
        }
        let callable = if overlay {
            vec!["library-only".parse().unwrap()]
        } else {
            vec![]
        };
        let argv = skill_argv(
            &env,
            &environment(&env),
            SkillInputs {
                kind: "codex",
                home: Some(root.clone()),
                manual: ManualSkill::OpenAiPolicy,
                withheld: &[],
                callable: Some(&callable),
                grant: None,
            },
        )
        .unwrap();
        assert!(!env.store().paths().skills_dir.exists());
        assert!(!root.join("_shared/agents").exists());
        if overlay {
            assert_eq!(
                skill_bind_source(&argv, &root.join("_shared")),
                root.join("_shared")
            );
            assert_eq!(
                skill_bind_source(&argv, &root.join("AGENTS.md")),
                root.join("AGENTS.md")
            );
        } else {
            assert!(!argv.iter().any(|arg| arg == "--tmpfs"));
        }
    }
}

#[test]
fn sandbox_prepare_rebinds_tmp_rooted_runtime() {
    let env = Env::new();
    let vars = environment(&env);
    let state = env.store();
    let mut inputs = SandboxInputs {
        env: &vars,
        cwd: &env.project_root,
        project_root: &env.project_root,
        worktree: None,
        checkout: None,
        add_dirs: &[],
        tmp_dir: &state.paths().temp_unit_dir(None),
        skills_dir: &state.paths().skills_dir,
        ssh_config_file: &env.home_root.join("missing-ssh-config"),
        ssh_config_copies_dir: &env.home_root.join("ssh-config-copies"),
        provider_home: None,
        provider_home_env_keys: &[],
        default_home: None,
        skills: SkillInputs {
            kind: "codex",
            home: Some(env.home_root.join(".agents/skills")),
            manual: ManualSkill::OpenAiPolicy,
            withheld: &[],
            callable: None,
            grant: None,
        },
        host_mnt_ns: None,
        host_relay: None,
    };
    let plan = rimz::sandbox::plan(&inputs).unwrap();
    rimz::sandbox::apply(&plan).unwrap();
    let argv = rimz::sandbox::bwrap_argv(Path::new("/usr/bin/bwrap"), &plan.plan, inputs.cwd, &[]);
    assert!(argv.windows(3).any(|args| args
        == [
            "--bind",
            env.runtime_root.to_str().unwrap(),
            env.runtime_root.to_str().unwrap()
        ]));
    let var_tmp = tempfile::tempdir_in("/var/tmp").unwrap();
    inputs.cwd = var_tmp.path();
    let plan = rimz::sandbox::plan(&inputs).unwrap();
    rimz::sandbox::apply(&plan).unwrap();
    let argv = rimz::sandbox::bwrap_argv(Path::new("/usr/bin/bwrap"), &plan.plan, inputs.cwd, &[]);
    let cwd = var_tmp.path().to_str().unwrap();
    assert!(
        argv.windows(3).any(|args| args == ["--bind", cwd, cwd]),
        "a required path under /var/tmp stays reachable"
    );
    for mount in ["/tmp", "/var/tmp"] {
        inputs.cwd = Path::new(mount);
        assert!(matches!(
            rimz::sandbox::plan(&inputs),
            Err(SandboxErr::TmpCollision { path }) if path == Path::new(mount)
        ));
    }
}

#[test]
fn sandboxed_exec_shows_profile_skill_view_and_shared_temp_unit() {
    if !available() {
        return;
    }
    let env = Env::new();
    env.record(&env.project_root);
    enable(&env);
    let cwd = env
        .store()
        .paths()
        .temp_unit_dir(Some("scout"))
        .join("clean");
    std::fs::create_dir_all(&cwd).unwrap();
    assert!(
        std::process::Command::new("git")
            .args(["init", "--quiet"])
            .arg(cwd.parent().unwrap())
            .status()
            .unwrap()
            .success()
    );
    for dir in [
        ".claude/skills/a",
        ".agents/skills/b",
        ".agents/skills/c",
        ".agents/skills/d/agents",
        ".codex",
    ] {
        std::fs::create_dir_all(env.home_root.join(dir)).unwrap();
    }
    for name in ["b", "c", "d"] {
        std::fs::write(
            env.home_root
                .join(".agents/skills")
                .join(name)
                .join("SKILL.md"),
            "skill body\n",
        )
        .unwrap();
    }
    std::fs::write(env.home_root.join(".codex/config.toml"), "sandbox-test").unwrap();
    let bad = env.home_root.join(".agents/skills/d/agents/openai.yaml");
    let metadata = "policy: *alias\n";
    std::fs::write(&bad, metadata).unwrap();
    std::os::unix::fs::symlink(
        env.home_root.join(".agents/skills/b"),
        env.home_root.join(".claude/skills/b"),
    )
    .unwrap();
    let shim_dir = write_env_dump_shim(&env, "codex");
    std::fs::write(
        shim_dir.join("codex"),
        r#"#!/bin/sh
set -eu
ls "$HOME/.claude/skills" > /tmp/claude-skills
printf '%s\n' "$PWD" > /tmp/provider-cwd
ls "$HOME/.agents/skills" > /tmp/agent-skills
printf '%s\n' "$TMPDIR" > /tmp/tmpdir
printf '%s\n' "$HOME" > /tmp/provider-home
printf '%s' "$RIMZ_TEST_NON_UTF8" > /tmp/non-utf8
test "$CLAUDE_CONFIG_DIR" = "$HOME/elsewhere"
test "$SCCACHE_CLIENT_SIDE" = 1
test "${CODEX_HOME+x}" != x
test ! -e "$HOME/.agents/skills/b/agents/openai.yaml"
test "$(cat "$HOME/.agents/skills/c/agents/openai.yaml")" = 'policy:
  allow_implicit_invocation: false'
test -d "$XDG_RUNTIME_DIR/rimz/ws/$RIMZ_TEST_WORKSPACE_DIR"
test -c /dev/null
test "$RIMZ_SHARED" = "$RIMZ_TEST_SHARED"
test -d "$RIMZ_SHARED"
printf parent > /tmp/same-name
test "$(cat /var/tmp/same-name)" = parent
test "$(cat "$HOME/.codex/config.toml")" = sandbox-test
if touch "$HOME/.agents/skills/b/changed" 2>/dev/null; then exit 1; fi
test ! -e "$RIMZ_TEST_HOST_TMP_FILE"
test ! -e "$RIMZ_TEST_HOST_VAR_TMP_FILE"
"#,
    )
    .unwrap();
    let shell = write_fake_login_shell(
        &env,
        "sandbox-shell",
        &[("TMPDIR", "wrong-shell-tmp"), ("SCCACHE_CLIENT_SIDE", "0")],
    );
    let shell_body = std::fs::read_to_string(&shell).unwrap();
    std::fs::write(&shell, shell_body.replacen("#!/bin/sh\n", "#!/bin/sh\nexport CLAUDE_CONFIG_DIR=$HOME/elsewhere\nexport CODEX_HOME=$HOME/elsewhere\nexport XDG_RUNTIME_DIR=/tmp/wrong-runtime\nexport HOME=/tmp/evil\n", 1)).unwrap();
    let host_tmp = tempfile::NamedTempFile::new_in("/tmp").unwrap();
    let host_var_tmp = tempfile::NamedTempFile::new_in("/var/tmp").unwrap();
    let mut request = ExecRequest::bare_launch(AgentKind::new_unchecked("codex"), Vec::new());
    request.skills = Some(vec!["b".parse().unwrap()]);
    request.identity.name = Some("scout".to_owned());
    let output = env
        .rimz()
        .args(exec_args(&env, &request))
        .current_dir(&cwd)
        .envs(rimz::workspace::pin_env(
            &env.workspace_id,
            &env.project_root,
        ))
        .env("PATH", path_with_front(&shim_dir))
        .env("SHELL", shell)
        .env("RIMZ_TEST_HOST_TMP_FILE", host_tmp.path())
        .env("RIMZ_TEST_HOST_VAR_TMP_FILE", host_var_tmp.path())
        .env("RIMZ_TEST_SHARED", &env.store().paths().room_shared_dir)
        .env(
            "RIMZ_TEST_WORKSPACE_DIR",
            env.state_path_for(&env.project_root).dir_name.as_str(),
        )
        .env(
            "RIMZ_TEST_NON_UTF8",
            std::ffi::OsString::from_vec(vec![0xff, 0xfe]),
        )
        .env_remove("CLAUDE_CONFIG_DIR")
        .env_remove("CODEX_HOME")
        .bounded_output()
        .unwrap();
    assert!(
        output.status.success(),
        "sandbox skill view: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    assert!(String::from_utf8_lossy(&output.stderr).contains("rimz: starting without skill \"d\""));
    assert_eq!(std::fs::read(&bad).unwrap(), metadata.as_bytes());
    let store = env.store();
    let tmp = &store.paths().temp_unit_dir(Some("scout"));
    assert_eq!(
        std::fs::read_to_string(tmp.join("provider-cwd")).unwrap(),
        "/tmp/clean\n"
    );
    assert_eq!(std::fs::read(tmp.join("non-utf8")).unwrap(), [0xff, 0xfe]);
    assert_eq!(
        std::fs::read_to_string(tmp.join("claude-skills")).unwrap(),
        "a\nb\n"
    );
    assert_eq!(
        std::fs::read_to_string(tmp.join("agent-skills")).unwrap(),
        "b\nc\n"
    );
    assert_eq!(
        std::fs::read_to_string(tmp.join("tmpdir")).unwrap(),
        "/tmp\n"
    );
    assert!(env.home_root.join(".agents/skills/c").is_dir());
    assert!(!env.home_root.join(".agents/skills/c/agents").exists());
    assert!(env.home_root.join(".claude/skills/b").is_symlink());
    assert_eq!(
        std::fs::read_to_string(tmp.join("provider-home"))
            .unwrap()
            .trim(),
        env.home_root.to_str().unwrap()
    );

    assert_eq!(
        std::fs::read_to_string(tmp.join("same-name")).unwrap(),
        "parent"
    );

    // A launched child shares its parent's unit, found through the parent's row.
    let workspace = env.resolve_workspace(&env.project_root);
    store
        .append_event(&rimz::store::event::EventEnvelope::agent_launched(
            env.workspace_id.clone(),
            &workspace.session_name,
            &AgentKind::new_unchecked("codex"),
            rimz::store::event::AgentLaunchPayload {
                system_prompt_digest: None,
                agent_id: "scout-session".into(),
                launch_id: Some("scout-launch".into()),
                agent_name: "scout".to_owned(),
                agent_name_explicit: true,
                launch: rimz::agents::LaunchParams::default(),
                state: rimz::store::event::AgentLaunchState::Bound,
                run_id: None,
                pane_id: None,
                runtime_owner: None,
                worktree_path: None,
                worktree_branch: None,
                prompt: None,
                description: None,
            },
        ))
        .unwrap();
    std::fs::write(
        shim_dir.join("codex"),
        "#!/bin/sh\nset -eu\ntest \"$(cat /tmp/same-name)\" = parent\nprintf child > /tmp/child-file\n",
    )
    .unwrap();
    request.subagent = true;
    request.identity.name = Some("otter".to_owned());
    request.identity.params.parent_agent_id = Some("scout-launch".into());
    request.identity.params.parent_agent_kind = Some(AgentKind::new_unchecked("codex"));
    let temp_unit_shell = write_fake_login_shell(&env, "temp-unit-shell", &[]);
    env.rimz()
        .args(exec_args(&env, &request))
        .env("SHELL", &temp_unit_shell)
        .env("PATH", path_with_front(&shim_dir))
        .env_remove("CLAUDE_CONFIG_DIR")
        .env_remove("CODEX_HOME")
        .assert_success_within_timeout("sandbox subagent shares its parent's tmp");
    assert_eq!(
        std::fs::read_to_string(tmp.join("child-file")).unwrap(),
        "child"
    );

    // A peer gets a unit of its own.
    std::fs::write(
        shim_dir.join("codex"),
        "#!/bin/sh\nset -eu\ntest ! -e /tmp/same-name\ntest ! -e /var/tmp/child-file\nprintf peer > /tmp/peer-file\n",
    )
    .unwrap();
    request.subagent = false;
    request.identity.name = Some("fox".to_owned());
    request.identity.params.parent_agent_id = None;
    request.identity.params.parent_agent_kind = None;
    env.rimz()
        .args(exec_args(&env, &request))
        .env("SHELL", &temp_unit_shell)
        .env("PATH", path_with_front(&shim_dir))
        .env_remove("CLAUDE_CONFIG_DIR")
        .env_remove("CODEX_HOME")
        .assert_success_within_timeout("sandbox peer sees its own tmp");
    assert_eq!(
        std::fs::read_to_string(store.paths().temp_unit_dir(Some("fox")).join("peer-file"))
            .unwrap(),
        "peer"
    );
}

#[test]
fn sandboxed_exec_uses_probed_bwrap_with_trusted_path() {
    if !available() {
        return;
    }
    let env = Env::new();
    env.record(&env.project_root);
    enable(&env);
    let shim_dir = write_env_dump_shim(&env, "codex");
    std::fs::write(
        shim_dir.join("codex"),
        "#!/bin/sh\nprintf '%s' \"$PATH\" > /tmp/provider-path\n",
    )
    .unwrap();
    env.write_config(
        &env.project_root,
        &format!(
            "[[agents]]\nname = \"codex\"\nenv = {{ PATH = {:?} }}\n",
            shim_dir.to_str().unwrap()
        ),
    );
    env.rimz()
        .args(["trust", "grant"])
        .assert_success_within_timeout("grant trusted provider PATH");
    let request = ExecRequest::bare_launch(AgentKind::new_unchecked("codex"), Vec::new());
    env.rimz()
        .args(exec_args(&env, &request))
        .env("SHELL", "/definitely/not/a/shell")
        .assert_success_within_timeout("sandbox with provider-only PATH");
    assert_eq!(
        std::fs::read_to_string(
            env.store()
                .paths()
                .temp_unit_dir(None)
                .join("provider-path")
        )
        .unwrap(),
        shim_dir.to_str().unwrap()
    );
}

#[test]
fn a_shared_account_writes_its_history_into_the_default_home_under_both_isolations() {
    for (isolation, empty_dir) in [("host", false), ("scoped", false), ("scoped", true)] {
        if isolation == "scoped" && !available() {
            continue;
        }
        let env = Env::new();
        env.record(&env.project_root);
        let work = env.home_root.join("work");
        let native = if empty_dir {
            std::fs::create_dir(env.home_root.join(".git")).unwrap();
            let native = env.home_root.join("accounts/codex/default");
            std::fs::create_dir_all(&native).unwrap();
            std::os::unix::fs::symlink(&native, env.home_root.join(".codex")).unwrap();
            native
        } else {
            env.home_root.join(".codex")
        };
        std::fs::create_dir_all(native.join("sessions")).unwrap();
        std::fs::create_dir_all(&work).unwrap();
        std::fs::write(work.join("auth.json"), "work").unwrap();
        let config = env.rimz_home().join("config.toml");
        std::fs::create_dir_all(config.parent().unwrap()).unwrap();
        std::fs::write(
            config,
            format!(
                "[agents]\nisolation = {isolation:?}\n[accounts.codex.work]\nhome = {:?}\n",
                work.to_str().unwrap()
            ),
        )
        .unwrap();
        let shim_dir = write_env_dump_shim(&env, "codex");
        std::fs::write(
            shim_dir.join("codex"),
            "#!/bin/sh\nprintf turn > \"$CODEX_HOME/sessions/rollout.jsonl\"\n\
             printf '%s' \"$CODEX_SQLITE_HOME\" > \"$CODEX_HOME/sessions/databases\"\n",
        )
        .unwrap();
        env.write_config(
            &env.project_root,
            &format!(
                "[[agents]]\nname = \"codex\"\nenv = {{ PATH = {:?} }}\n",
                path_with_front(&shim_dir).to_str().unwrap()
            ),
        );
        env.rimz()
            .args(["trust", "grant"])
            .assert_success_within_timeout("grant trusted provider PATH");
        let mut request = ExecRequest::bare_launch(AgentKind::new_unchecked("codex"), Vec::new());
        request.identity.params.login = Some("work".parse().unwrap());
        let cwd = if empty_dir {
            let cwd = env.store().paths().empty_agent_dir("reader");
            std::fs::create_dir_all(&cwd).unwrap();
            cwd
        } else {
            env.project_root.clone()
        };
        env.rimz()
            .current_dir(&cwd)
            .arg("--root")
            .arg(&env.project_root)
            .args(exec_args(&env, &request))
            .env_remove("CODEX_HOME")
            .env("SHELL", "/definitely/not/a/shell")
            .assert_success_within_timeout("launch on a shared account");
        assert_eq!(
            std::fs::read_link(work.join("sessions")).unwrap(),
            Path::new("../.codex/sessions"),
            "{isolation}"
        );
        assert_eq!(
            std::fs::read_to_string(native.join("sessions/rollout.jsonl")).unwrap(),
            "turn",
            "{isolation}"
        );
        assert_eq!(
            std::fs::read_to_string(native.join("sessions/databases")).unwrap(),
            env.home_root.join(".codex").to_str().unwrap(),
            "{isolation}"
        );
        assert!(!work.join("auth.json").is_symlink(), "{isolation}");
        assert!(!native.join("auth.json").exists(), "{isolation}");
    }
}

#[test]
fn a_sandboxed_named_account_reaches_a_default_home_under_tmp_outside_home() {
    if !available() {
        return;
    }
    // A shared account links its history into the provider's own home, and a
    // standalone one its settings: both reach through the account home.
    for history in ["shared", "standalone"] {
        let env = Env::new();
        env.record(&env.project_root);
        let work = env.home_root.join("work");
        // The provider's own home, moved by its native override to a `/tmp`
        // path no rebound root contains: the temp unit mounted over `/tmp`
        // hides it unless the mount plan rebinds it.
        let native_root = tempfile::tempdir_in("/tmp").unwrap();
        let native = native_root.path().join("codex-home");
        assert!(!native.starts_with(&env.home_root));
        std::fs::create_dir_all(native.join("sessions")).unwrap();
        std::fs::write(native.join("AGENTS.md"), "native manual").unwrap();
        std::fs::create_dir_all(&work).unwrap();
        let config = env.rimz_home().join("config.toml");
        std::fs::create_dir_all(config.parent().unwrap()).unwrap();
        std::fs::write(
            config,
            format!(
                "[agents]\nisolation = \"scoped\"\n[accounts.codex.work]\nhome = {:?}\nhistory = {history:?}\n",
                work.to_str().unwrap()
            ),
        )
        .unwrap();
        let shim_dir = write_env_dump_shim(&env, "codex");
        std::fs::write(
            shim_dir.join("codex"),
            "#!/bin/sh\ncat \"$CODEX_HOME/AGENTS.md\" > \"$CODEX_HOME/seen\"\n\
             if [ -d \"$CODEX_HOME/sessions\" ]; then printf turn > \"$CODEX_HOME/sessions/rollout.jsonl\"; fi\n",
        )
        .unwrap();
        env.write_config(
            &env.project_root,
            &format!(
                "[[agents]]\nname = \"codex\"\nenv = {{ PATH = {:?} }}\n",
                path_with_front(&shim_dir).to_str().unwrap()
            ),
        );
        env.rimz()
            .args(["trust", "grant"])
            .assert_success_within_timeout("grant trusted provider PATH");
        let mut request = ExecRequest::bare_launch(AgentKind::new_unchecked("codex"), Vec::new());
        request.identity.params.login = Some("work".parse().unwrap());
        env.rimz()
            .args(exec_args(&env, &request))
            .env("CODEX_HOME", &native)
            .env("SHELL", "/definitely/not/a/shell")
            .assert_success_within_timeout("launch on a named account");
        assert_eq!(
            std::fs::read_link(work.join("AGENTS.md")).unwrap(),
            native.join("AGENTS.md"),
            "{history}"
        );
        assert_eq!(
            std::fs::read_to_string(work.join("seen")).unwrap(),
            "native manual",
            "{history}"
        );
        if history == "shared" {
            assert_eq!(
                std::fs::read_link(work.join("sessions")).unwrap(),
                native.join("sessions")
            );
            assert_eq!(
                std::fs::read_to_string(native.join("sessions/rollout.jsonl")).unwrap(),
                "turn"
            );
        } else {
            assert!(!work.join("sessions").is_symlink());
        }
    }
}

#[test]
fn sandbox_skills_under_host_use_provider_switches() {
    let env = Env::new();
    env.record(&env.project_root);
    let shell = write_fake_login_shell(&env, "host-skills-shell", &[]);
    let probe = env.home_root.join("provider-env");
    let library_skill = env.agents_home().join("skills/unlisted-dir");
    std::fs::create_dir_all(&library_skill).unwrap();
    std::fs::write(
        library_skill.join("SKILL.md"),
        "---\nname: provider-name\n---\nSkill.\n",
    )
    .unwrap();
    install_skill_pack(
        &env.agents_home(),
        &env.home_root.join("pack-source"),
        "crew",
        &["packed", "rimz-packed"],
    );
    let settings = env.home_root.join("settings.json");
    std::fs::write(
        &settings,
        r#"{"env":{"ANTHROPIC_API_KEY":"sk-secret-123"},"theme":"dark","skillOverrides":{"kept":"enabled"}}"#,
    )
    .unwrap();
    for kind in ["codex", "amp", "claude"] {
        if kind == "claude" {
            for name in ["rimz-probe", "commit"] {
                let dir = env.agents_home().join("skills").join(name);
                std::fs::create_dir_all(&dir).unwrap();
                std::fs::write(
                    dir.join("SKILL.md"),
                    format!("---\nname: {name}\ndescription: test\n---\nSkill."),
                )
                .unwrap();
            }
        }
        let shim_dir = write_env_dump_shim(&env, kind);
        let args = if kind == "claude" {
            vec!["--settings".into(), settings.display().to_string()]
        } else {
            Vec::new()
        };
        let mut request = ExecRequest::bare_launch(AgentKind::new_unchecked(kind), args);
        request.identity.name = Some(format!("host-{kind}"));
        let unit = env
            .store()
            .paths()
            .temp_unit_dir(request.identity.name.as_deref());
        let mut lists = vec![vec!["missing-skill"], vec![]];
        lists.push(vec!["packed"]);
        if kind == "claude" {
            lists.push(vec!["commit"]);
        }
        for skills in lists {
            let missing = skills.contains(&"missing-skill");
            let commit_listed = skills.contains(&"commit");
            let pack_listed = skills.contains(&"packed");
            request.skills = Some(skills.iter().map(|name| name.parse().unwrap()).collect());
            // The listed-skill Claude launch is also fast: its rendered
            // `fastMode` member lands in the same one settings file.
            let fast = commit_listed;
            if kind == "claude" {
                let mut args = vec!["--settings".to_owned(), settings.display().to_string()];
                if fast {
                    args.extend(["--settings".to_owned(), r#"{"fastMode":true}"#.to_owned()]);
                }
                *request.action.extra_args_mut() = args;
            }
            let output = env
                .rimz()
                .args(exec_args(&env, &request))
                .env("SHELL", &shell)
                .env("PATH", path_with_front(&shim_dir))
                .env("RIMZ_TEST_AGENT_ENV_DUMP", &probe)
                .bounded_output()
                .unwrap();
            let stderr = String::from_utf8_lossy(&output.stderr);
            if kind != "amp" && missing {
                assert!(!output.status.success(), "missing host skill must refuse");
                assert!(stderr.contains("missing-skill"), "{stderr}");
                assert!(
                    stderr.contains(if kind == "claude" {
                        ".claude/skills"
                    } else {
                        ".agents/skills"
                    }),
                    "{stderr}"
                );
                assert!(
                    stderr.contains(&env.agents_home().join("skills").display().to_string()),
                    "{stderr}"
                );
                continue;
            }
            if kind == "amp" {
                assert!(stderr.contains("no per-launch skill switch"), "{stderr}");
            }
            assert!(
                output.status.success(),
                "host launch applies profile skills for {kind}: {}",
                String::from_utf8_lossy(&output.stderr)
            );
            let dump = std::fs::read_to_string(&probe).unwrap();
            let argv: Vec<_> = dump
                .lines()
                .filter(|line| line.starts_with("ARGV_"))
                .map(|line| line.split_once('=').unwrap().1)
                .collect();
            if kind == "codex" {
                let config = argv
                    .iter()
                    .find(|arg| arg.starts_with("skills.config="))
                    .unwrap();
                assert!(
                    config.contains("{name=\"provider-name\",enabled=false}"),
                    "{argv:?}"
                );
                assert!(
                    config.contains("{name=\"rimz-packed\",enabled=false}"),
                    "{argv:?}"
                );
                assert_eq!(
                    config.contains("{name=\"packed\",enabled=false}"),
                    !pack_listed,
                    "{argv:?}"
                );
            } else if kind == "claude" {
                use std::os::unix::fs::PermissionsExt;
                assert!(!dump.contains("sk-secret-123"));
                assert_eq!(argv.iter().filter(|arg| **arg == "--settings").count(), 1);
                let index = argv.iter().position(|arg| *arg == "--settings").unwrap();
                let path = Path::new(argv[index + 1]);
                assert_eq!(
                    std::fs::metadata(path).unwrap().permissions().mode() & 0o777,
                    0o600
                );
                let mut settings: serde_json::Value =
                    serde_json::from_slice(&std::fs::read(path).unwrap()).unwrap();
                let routine = settings.as_object_mut().unwrap();
                let permissions = routine.remove("permissions").unwrap();
                let allow = permissions["allow"].as_array().unwrap();
                assert!(allow.contains(&serde_json::json!("Skill(rimz-probe)")));
                assert!(allow.contains(&serde_json::json!("Skill(rimz-packed)")));
                assert_eq!(
                    allow.contains(&serde_json::json!("Skill(packed)")),
                    pack_listed
                );
                assert_eq!(
                    allow.contains(&serde_json::json!("Skill(commit)")),
                    commit_listed
                );
                assert!(!allow.contains(&serde_json::json!("Skill(unlisted-dir)")));
                assert!(routine.remove("autoMode").is_some(), "{routine:?}");
                assert!(
                    routine.contains_key("sandbox"),
                    "every launch needs sandbox room grants: {routine:?}"
                );
                let sandbox = routine.remove("sandbox").unwrap();
                assert!(
                    sandbox["filesystem"]["allowWrite"]
                        .as_array()
                        .unwrap()
                        .contains(&serde_json::json!(env.store().paths().root))
                );
                assert!(
                    sandbox["excludedCommands"]
                        .as_array()
                        .unwrap()
                        .contains(&serde_json::json!("rimz message *"))
                );
                assert!(sandbox.get("enableWeakerNestedSandbox").is_none());
                let mut overrides = serde_json::json!({"kept":"enabled", "unlisted-dir":"user-invocable-only", "rimz-probe":"user-invocable-only"});
                overrides["rimz-packed"] = serde_json::json!("user-invocable-only");
                if !pack_listed {
                    overrides["packed"] = serde_json::json!("user-invocable-only");
                }
                if !commit_listed {
                    overrides["commit"] = serde_json::json!("user-invocable-only");
                }
                let mut expected = serde_json::json!({"env":{"ANTHROPIC_API_KEY":"sk-secret-123"}, "theme":"dark", "skillOverrides":overrides});
                expected["idleCompaction"] = serde_json::json!(false);
                if fast {
                    expected["fastMode"] = serde_json::json!(true);
                }
                assert_eq!(settings, expected);
            }
            assert!(
                dump.lines()
                    .any(|line| line == format!("TMPDIR={}", unit.display())),
                "host launch exports its temp unit's host path for {kind}"
            );
            assert_eq!(
                dump.lines()
                    .any(|line| line == format!("CLAUDE_CODE_TMPDIR={}", unit.display())),
                kind == "claude",
                "only Claude's own temp root follows the unit, {kind}"
            );
            assert!(unit.is_dir());
            std::fs::remove_file(&probe).unwrap();
            assert!(!env.store().paths().skills_dir.exists());
        }
    }
}

/// A launch inside another agent's tree unsets the temp root that agent listed
/// unless it owns the key, so a nested provider never writes into the parent's
/// unit. `SHELL` is set, so the unset also survives shell startup.
#[test]
fn a_nested_launch_drops_a_parent_temp_root_it_does_not_own() {
    let env = Env::new();
    env.record(&env.project_root);
    let shell = write_fake_login_shell(&env, "nested-temp-shell", &[]);
    let probe = env.home_root.join("provider-env");
    let parent = env.home_root.join("parent-unit");
    std::fs::create_dir_all(&parent).unwrap();
    for kind in ["codex", "claude"] {
        let shim_dir = write_env_dump_shim(&env, kind);
        let mut request = ExecRequest::bare_launch(AgentKind::new_unchecked(kind), Vec::new());
        request.identity.name = Some(format!("nested-{kind}"));
        let unit = env
            .store()
            .paths()
            .temp_unit_dir(request.identity.name.as_deref());
        let output = env
            .rimz()
            .args(exec_args(&env, &request))
            .env("SHELL", &shell)
            .env("PATH", path_with_front(&shim_dir))
            .env("RIMZ_TEST_AGENT_ENV_DUMP", &probe)
            .env("CLAUDE_CODE_TMPDIR", &parent)
            .env("RIMZ_TEMP_ROOT_KEYS", "CLAUDE_CODE_TMPDIR")
            .bounded_output()
            .unwrap();
        assert!(
            output.status.success(),
            "{kind}: {}",
            String::from_utf8_lossy(&output.stderr)
        );
        let dump = std::fs::read_to_string(&probe).unwrap();
        let line = |key: &str| {
            dump.lines()
                .find_map(|line| line.strip_prefix(key)?.strip_prefix('='))
                .map(str::to_owned)
        };
        if kind == "codex" {
            assert_eq!(line("CLAUDE_CODE_TMPDIR"), None, "{dump}");
            assert_eq!(line("RIMZ_TEMP_ROOT_KEYS").as_deref(), Some(""), "{dump}");
        } else {
            assert_eq!(
                line("CLAUDE_CODE_TMPDIR"),
                Some(unit.display().to_string()),
                "{dump}"
            );
            assert_eq!(
                line("RIMZ_TEMP_ROOT_KEYS").as_deref(),
                Some("CLAUDE_CODE_TMPDIR"),
                "{dump}"
            );
        }
        std::fs::remove_file(&probe).unwrap();
    }
}

#[test]
fn provider_sandbox_no_switch_warning_reaches_stderr_and_agent_card() {
    for from_config in [false, true] {
        let env = Env::new();
        env.record(&env.project_root);
        if from_config {
            std::fs::write(
                env.rimz_home().join("config.toml"),
                "[agents]\nisolation = 'sandbox'\n",
            )
            .unwrap();
        }
        let shell = write_fake_login_shell(&env, "warning-shell", &[]);
        let shim = write_env_dump_shim(&env, "amp");
        let probe = env.home_root.join("warning-provider-env");
        let workspace = env.resolve_workspace(&env.project_root);
        env.store()
            .append_event(&rimz::store::event::EventEnvelope::new(
                env.workspace_id.clone(),
                &workspace.session_name,
                "amp",
                "agent",
                "agent.launched",
                serde_json::json!({"agent_id": "launch-warning", "launch_id": "launch-warning",
            "agent_name": "warning-agent", "agent_name_explicit": true, "state": "starting"}),
            ))
            .unwrap();
        let mut request = ExecRequest::bare_launch(AgentKind::new_unchecked("amp"), Vec::new());
        request.identity.launch_id = Some("launch-warning".into());
        request.identity.name = Some("warning-agent".into());
        request.identity.params.isolation = (!from_config).then_some(Isolation::Sandbox);
        let output = env
            .rimz()
            .args(exec_args(&env, &request))
            .env("SHELL", &shell)
            .env("PATH", path_with_front(&shim))
            .env("RIMZ_TEST_AGENT_ENV_DUMP", &probe)
            .bounded_output()
            .unwrap();
        let stderr = String::from_utf8_lossy(&output.stderr);
        assert!(output.status.success(), "{stderr}");
        let dump = std::fs::read_to_string(&probe).unwrap();
        assert!(
            dump.lines().any(|line| line == "RIMZ_ISOLATION=sandbox"),
            "{dump}"
        );
        let warnings: Vec<_> = stderr
            .lines()
            .filter_map(|line| line.strip_prefix("rimz: "))
            .filter(|text| !text.starts_with("agent "))
            .collect();
        assert_eq!(warnings.len(), 1, "{stderr}");
        let warning = warnings[0];
        for text in ["amp", "no sandbox flag", "host"] {
            assert!(warning.contains(text), "{warning}");
        }
        let shown = env
            .rimz()
            .args(["agents", "show", "@warning-agent", "--json"])
            .bounded_output()
            .unwrap();
        assert!(shown.status.success(), "{shown:?}");
        let report: serde_json::Value = serde_json::from_slice(&shown.stdout).unwrap();
        assert_eq!(
            report["agent"]["launch_warnings"],
            serde_json::json!(warnings)
        );
    }
}

#[test]
fn launch_warnings_reach_agents_show_and_clean_relaunch_clears_them() {
    let env = Env::new();
    env.record(&env.project_root);
    let shell = write_fake_login_shell(&env, "warning-shell", &[]);
    let shim = write_env_dump_shim(&env, "amp");
    let probe = env.home_root.join("warning-provider-env");
    let workspace = env.resolve_workspace(&env.project_root);
    env.store()
        .append_event(&rimz::store::event::EventEnvelope::new(
            env.workspace_id.clone(),
            &workspace.session_name,
            "amp",
            "agent",
            "agent.launched",
            serde_json::json!({"agent_id": "launch-warning", "launch_id": "launch-warning",
            "agent_name": "warning-agent", "agent_name_explicit": true, "state": "starting"}),
        ))
        .unwrap();
    let mut request = ExecRequest::bare_launch(AgentKind::new_unchecked("amp"), Vec::new());
    request.identity.launch_id = Some("launch-warning".into());
    request.identity.name = Some("warning-agent".into());
    request.identity.params.isolation = Some(Isolation::Host);
    for skills in [Some(Vec::new()), None] {
        request.skills = skills;
        let output = env
            .rimz()
            .args(exec_args(&env, &request))
            .env("SHELL", &shell)
            .env("PATH", path_with_front(&shim))
            .env("RIMZ_TEST_AGENT_ENV_DUMP", &probe)
            .bounded_output()
            .unwrap();
        let stderr = String::from_utf8_lossy(&output.stderr);
        assert!(output.status.success(), "{stderr}");
        let warnings: Vec<_> = stderr
            .lines()
            .filter_map(|line| line.strip_prefix("rimz: "))
            // The exit hint shares the prefix but is no launch warning.
            .filter(|text| !text.starts_with("agent "))
            .collect();
        if request.skills.is_some() {
            assert!(
                warnings
                    .iter()
                    .any(|text| text.contains("no per-launch skill switch")),
                "{stderr}"
            );
        } else {
            assert!(warnings.is_empty(), "{stderr}");
        }
        let shown = env
            .rimz()
            .args(["agents", "show", "@warning-agent", "--json"])
            .bounded_output()
            .unwrap();
        assert!(
            shown.status.success(),
            "{}",
            String::from_utf8_lossy(&shown.stderr)
        );
        let report: serde_json::Value = serde_json::from_slice(&shown.stdout).unwrap();
        assert_eq!(
            report["agent"]["launch_warnings"],
            serde_json::json!(warnings)
        );
    }
}

#[test]
fn unseen_resume_launch_warnings_reach_agents_show() {
    let env = Env::new();
    env.record(&env.project_root);
    let shell = write_fake_login_shell(&env, "warning-shell", &[]);
    let shim = write_env_dump_shim(&env, "amp");
    let probe = env.home_root.join("warning-provider-env");
    let mut request = ExecRequest::bare_launch(AgentKind::new_unchecked("amp"), Vec::new());
    request.action = rimz::harness::launch::ExecAction::Resume {
        session_id: "unseen-warning-session".into(),
        extra_args: Vec::new(),
    };
    request.identity.launch_id = Some("resume-warning-launch".into());
    request.identity.params.isolation = Some(Isolation::Host);
    request.skills = Some(Vec::new());
    let output = env
        .rimz()
        .args(exec_args(&env, &request))
        .env("SHELL", &shell)
        .env("PATH", path_with_front(&shim))
        .env("RIMZ_TEST_AGENT_ENV_DUMP", &probe)
        .env("TMUX_PANE", "%4")
        .bounded_output()
        .unwrap();
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(output.status.success(), "{stderr}");
    let warnings: Vec<_> = stderr
        .lines()
        .filter_map(|line| line.strip_prefix("rimz: "))
        // The exit hint shares the prefix but is no launch warning.
        .filter(|text| !text.starts_with("agent "))
        .collect();
    assert!(
        warnings
            .iter()
            .any(|text| text.contains("no per-launch skill switch")),
        "{stderr}"
    );
    let shown = env
        .rimz()
        .args(["agents", "show", "unseen-warning-session", "--json"])
        .bounded_output()
        .unwrap();
    assert!(
        shown.status.success(),
        "{}",
        String::from_utf8_lossy(&shown.stderr)
    );
    let report: serde_json::Value = serde_json::from_slice(&shown.stdout).unwrap();
    assert_eq!(
        report["agent"]["launch_warnings"],
        serde_json::json!(warnings)
    );
}

#[test]
fn host_skill_links_reconcile_only_owned_entries() {
    use rimz::agents::skill_links::{self, Desired, SkillLinkAction};
    use std::os::unix::fs::symlink;

    let env = Env::new();
    let library = env.agents_home().join("skills");
    let root = env.home_root.join(".agents/skills");
    let chain = SkillChain::from_home(&env.agents_home());
    let empty = skill_links::plan(&root, &chain, Desired::Library).unwrap();
    assert!(empty.is_empty());
    skill_links::apply(&empty).unwrap();
    assert!(!root.exists());
    assert!(!library.exists());
    for name in ["created", "directory", "foreign", "wrong"] {
        std::fs::create_dir_all(library.join(name)).unwrap();
        std::fs::write(library.join(name).join("SKILL.md"), "skill").unwrap();
    }
    std::fs::create_dir_all(library.join("not-a-skill")).unwrap();
    symlink("created", library.join("alias")).unwrap();
    std::fs::create_dir_all(root.join("directory")).unwrap();
    std::fs::write(root.join("directory/keep"), "mine").unwrap();
    symlink("/foreign/missing", root.join("foreign")).unwrap();
    symlink(library.join("gone"), root.join("stale")).unwrap();
    symlink(library.join("created"), root.join("wrong")).unwrap();
    let plan = skill_links::plan(&root, &chain, Desired::Library).unwrap();
    assert_eq!(plan.shadowed(), ["directory", "foreign"]);
    assert!(plan.actions().windows(2).any(|actions| matches!(actions,
        [SkillLinkAction::Unlink { name }, SkillLinkAction::Link { name: next, .. }]
            if name == "wrong" && next == name
    )));
    let outcome = skill_links::apply(&plan).unwrap();
    assert_eq!((outcome.linked, outcome.unlinked_names.len()), (3, 2));
    assert!(outcome.shadowed.is_empty());
    for name in ["created", "alias", "wrong"] {
        assert_eq!(
            std::fs::read_link(root.join(name)).unwrap(),
            library.join(name)
        );
    }
    assert!(!root.join("stale").is_symlink());
    assert!(!root.join("not-a-skill").exists());
    let repeated = skill_links::plan(&root, &chain, Desired::Library).unwrap();
    assert!(repeated.actions().is_empty());
    assert_eq!(repeated.shadowed(), ["directory", "foreign"]);
    for name in ["directory", "foreign"] {
        std::fs::remove_dir_all(library.join(name)).unwrap();
    }
    assert!(
        skill_links::plan(&root, &chain, Desired::Library)
            .unwrap()
            .is_empty()
    );
    let remove = skill_links::plan(&root, &chain, Desired::None).unwrap();
    assert!(remove.shadowed().is_empty());
    assert_eq!(skill_links::apply(&remove).unwrap().unlinked_names.len(), 3);
    assert_eq!(skill_links::apply(&remove).unwrap().unlinked_names.len(), 0);
    assert_eq!(
        std::fs::read_to_string(root.join("directory/keep")).unwrap(),
        "mine"
    );
    assert_eq!(
        std::fs::read_link(root.join("foreign")).unwrap(),
        Path::new("/foreign/missing")
    );
    symlink(library.join("gone"), root.join("stale")).unwrap();
    std::fs::remove_dir_all(&library).unwrap();
    let stale = skill_links::plan(&root, &chain, Desired::Library).unwrap();
    assert_eq!(skill_links::apply(&stale).unwrap().unlinked_names.len(), 1);

    let pack = install_skill_pack(
        &env.agents_home(),
        &env.home_root.join("source"),
        "crew",
        &["packed", "new"],
    );
    let chain = SkillChain::from_home(&env.agents_home());
    let target = pack.join("skills/packed");
    symlink(&target, root.join("packed")).unwrap();
    symlink(pack.join("skills/gone"), root.join("stale-pack")).unwrap();
    let prune = skill_links::plan(&root, &chain, Desired::Prune).unwrap();
    let outcome = skill_links::apply(&prune).unwrap();
    assert_eq!((outcome.linked, outcome.unlinked_names.len()), (0, 1));
    assert_eq!(std::fs::read_link(root.join("packed")).unwrap(), target);
    assert!(!root.join("new").exists());
    let full = skill_links::plan(&root, &chain, Desired::Library).unwrap();
    assert_eq!(skill_links::apply(&full).unwrap().linked, 1);
    assert_eq!(
        std::fs::read_link(root.join("new")).unwrap(),
        pack.join("skills/new")
    );
    rimz::packs::remove(&env.agents_home(), &"crew".parse().unwrap()).unwrap();
    let chain = SkillChain::from_home(&env.agents_home());
    assert_eq!(
        skill_links::apply(&skill_links::plan(&root, &chain, Desired::Prune).unwrap())
            .unwrap()
            .unlinked_names
            .len(),
        2
    );
    assert!(root.join("foreign").is_symlink());
}

#[test]
fn host_skill_links_leave_a_library_overlapping_the_provider_root_untouched() {
    use rimz::agents::skill_links::{self, Desired};
    use std::os::unix::ffi::OsStrExt;
    use std::os::unix::fs::symlink;

    let env = Env::new();
    let root = env.home_root.join(".agents/skills");
    std::fs::create_dir_all(root.join("created")).unwrap();
    std::fs::write(root.join("created/SKILL.md"), "skill").unwrap();
    symlink("created", root.join("alias")).unwrap();
    symlink("loop", root.join("loop")).unwrap();
    std::fs::write(root.join(std::ffi::OsStr::from_bytes(b"\xff")), "mine").unwrap();

    let linked = env.home_root.join(".claude/skills");
    std::fs::create_dir_all(linked.parent().unwrap()).unwrap();
    symlink(&root, &linked).unwrap();
    symlink(root.join("created"), root.join("absolute")).unwrap();

    let chain = SkillChain::from_home(root.parent().unwrap());
    for provider in [&root, &linked] {
        for desired in [Desired::Library, Desired::None, Desired::Prune] {
            let plan = skill_links::plan(provider, &chain, desired).unwrap();
            assert!(plan.is_empty(), "{plan:?}");
            skill_links::apply(&plan).unwrap();
        }
    }
    assert_eq!(
        std::fs::read_link(root.join("absolute")).unwrap(),
        root.join("created")
    );
    let nested = skill_links::plan(&root, &SkillChain::from_home(&root), Desired::Library).unwrap();
    assert!(nested.is_empty(), "{nested:?}");
    assert_eq!(
        std::fs::read_link(root.join("alias")).unwrap(),
        Path::new("created")
    );

    let separate = env.agents_home().join("skills");
    std::fs::create_dir_all(separate.join("shared")).unwrap();
    std::fs::write(separate.join("shared/SKILL.md"), "skill").unwrap();
    symlink("loop", separate.join("loop")).unwrap();
    let chain = SkillChain::from_home(&env.agents_home());
    let plan = skill_links::plan(&root, &chain, Desired::Library).unwrap();
    assert_eq!(plan.shadowed(), Vec::<String>::new());
    assert_eq!(plan.actions().len(), 1, "{plan:?}");
    let pack_root = env.agents_home().join("packs");
    for root in [&pack_root, &pack_root.join("entry")] {
        let plan = skill_links::plan(root, &chain, Desired::Library).unwrap();
        assert!(plan.is_empty(), "{plan:?}");
    }

    std::fs::remove_dir_all(&separate).unwrap();
    install_skill_pack(
        &env.agents_home(),
        &env.home_root.join("source"),
        "crew",
        &["packed"],
    );
    let account = env.home_root.join("linked-account");
    symlink(env.agents_home(), &account).unwrap();
    let chain = SkillChain::from_home(&env.agents_home());
    let plan = skill_links::plan(&account.join("skills"), &chain, Desired::Library).unwrap();
    assert!(plan.is_empty(), "a library yet to be made: {plan:?}");
}

#[test]
fn host_skill_links_apply_tolerates_siblings_and_reports_foreign_races() {
    use rimz::agents::skill_links::{self, Desired};
    use std::os::unix::fs::symlink;

    let env = Env::new();
    let root = env.home_root.join("provider/skills");
    let library = env.agents_home().join("skills");
    let chain = SkillChain::from_home(&env.agents_home());
    std::fs::create_dir_all(library.join("skill")).unwrap();
    std::fs::write(library.join("skill/SKILL.md"), "skill").unwrap();
    let plan = skill_links::plan(&root, &chain, Desired::Library).unwrap();
    assert_eq!(skill_links::apply(&plan).unwrap().linked, 1);
    let sibling = skill_links::apply(&plan).unwrap();
    assert_eq!(sibling.linked, 0);
    assert!(sibling.shadowed.is_empty());
    std::fs::remove_file(root.join("skill")).unwrap();
    std::fs::create_dir(root.join("skill")).unwrap();
    assert_eq!(skill_links::apply(&plan).unwrap().shadowed, ["skill"]);
    std::fs::remove_dir(root.join("skill")).unwrap();
    symlink(library.join("gone"), root.join("skill")).unwrap();
    let replace = skill_links::plan(&root, &chain, Desired::Library).unwrap();
    std::fs::remove_file(root.join("skill")).unwrap();
    symlink("/foreign/skill", root.join("skill")).unwrap();
    assert_eq!(skill_links::apply(&replace).unwrap().shadowed, ["skill"]);
    assert_eq!(
        std::fs::read_link(root.join("skill")).unwrap(),
        Path::new("/foreign/skill")
    );
}

#[test]
fn host_exec_links_library_into_codex_and_claude_account_roots_once() {
    for kind in ["codex", "claude"] {
        let env = Env::new();
        env.record(&env.project_root);
        let library = env.agents_home().join("skills");
        std::fs::create_dir_all(library.join("shared")).unwrap();
        std::fs::write(library.join("shared/SKILL.md"), "shared skill").unwrap();
        let pack = install_skill_pack(
            &env.agents_home(),
            &env.home_root.join("source"),
            "crew",
            &["packed"],
        );
        let account = env.home_root.join("named-claude");
        let root = if kind == "claude" {
            account.join("skills")
        } else {
            env.home_root.join(".agents/skills")
        };
        let shell = write_fake_login_shell(&env, "host-skills-shell", &[]);
        let shim_dir = write_env_dump_shim(&env, kind);
        let request = ExecRequest::bare_launch(AgentKind::new_unchecked(kind), Vec::new());
        for first in [true, false] {
            let output = env
                .rimz()
                .args(exec_args(&env, &request))
                .env("CLAUDE_CONFIG_DIR", &account)
                .env("SHELL", &shell)
                .env("PATH", path_with_front(&shim_dir))
                .env(
                    "RIMZ_TEST_AGENT_ENV_DUMP",
                    env.home_root.join("provider-env"),
                )
                .bounded_output()
                .unwrap();
            let stderr = String::from_utf8_lossy(&output.stderr);
            assert!(output.status.success(), "{stderr}");
            assert_eq!(
                stderr.contains(&format!("linked 2 skill(s) into {}", root.display())),
                first,
                "{stderr}"
            );
            assert_eq!(
                std::fs::read_link(root.join("shared")).unwrap(),
                library.join("shared")
            );
            assert_eq!(
                std::fs::read_link(root.join("packed")).unwrap(),
                pack.join("skills/packed")
            );
            assert!(!env.store().paths().skills_dir.exists());
        }
        assert!(!env.home_root.join(".claude/skills").exists());
    }
}

#[test]
fn host_exec_claims_no_skill_link_it_could_not_make() {
    let env = Env::new();
    env.record(&env.project_root);
    let skill = env.agents_home().join("skills/shared");
    std::fs::create_dir_all(&skill).unwrap();
    std::fs::write(skill.join("SKILL.md"), "shared skill").unwrap();
    let account = env.home_root.join("named-claude");
    std::fs::create_dir_all(&account).unwrap();
    std::os::unix::fs::symlink(env.home_root.join("gone/skills"), account.join("skills")).unwrap();
    let shell = write_fake_login_shell(&env, "host-skills-shell", &[]);
    let shim_dir = write_env_dump_shim(&env, "claude");
    let request = ExecRequest::bare_launch(AgentKind::new_unchecked("claude"), Vec::new());
    let output = env
        .rimz()
        .args(exec_args(&env, &request))
        .env("CLAUDE_CONFIG_DIR", &account)
        .env("SHELL", &shell)
        .env("PATH", path_with_front(&shim_dir))
        .env(
            "RIMZ_TEST_AGENT_ENV_DUMP",
            env.home_root.join("provider-env"),
        )
        .bounded_output()
        .unwrap();
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(!output.status.success(), "{stderr}");
    assert!(
        stderr.contains("cannot reconcile RimZ skill links"),
        "{stderr}"
    );
    assert!(!stderr.contains("skill(s) into"), "{stderr}");
}

#[test]
fn host_skill_links_explain_is_read_only_and_reports_shadowed() {
    let env = Env::new();
    let library = env.agents_home().join("skills");
    let root = env.home_root.join(".agents/skills");
    let empty = env
        .rimz()
        .args(["agents", "explain", "codex", "--json"])
        .bounded_output()
        .unwrap();
    assert!(empty.status.success());
    let empty: serde_json::Value = serde_json::from_slice(&empty.stdout).unwrap();
    assert!(empty.get("skill_links").is_none());
    assert!(!root.exists());
    for name in ["shared", "foreign"] {
        std::fs::create_dir_all(library.join(name)).unwrap();
        std::fs::write(library.join(name).join("SKILL.md"), "skill").unwrap();
    }
    std::fs::create_dir_all(root.join("foreign")).unwrap();
    let output = env
        .rimz()
        .args(["agents", "explain", "codex", "--json"])
        .bounded_output()
        .unwrap();
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    let report: serde_json::Value = serde_json::from_slice(&output.stdout).unwrap();
    assert_eq!(report["skill_links"]["root"], root.to_str().unwrap());
    assert_eq!(report["skill_links"]["library"], library.to_str().unwrap());
    assert_eq!(
        report["skill_links"]["shadowed"],
        serde_json::json!(["foreign"])
    );
    assert_eq!(
        report["skill_links"]["actions"][0]["Link"]["name"],
        "shared"
    );
    assert!(
        report["warnings"]
            .as_array()
            .unwrap()
            .iter()
            .any(|warning| warning
                .as_str()
                .unwrap()
                .contains("these entries are yours"))
    );
    let human = env
        .rimz()
        .args(["agents", "explain", "codex"])
        .bounded_output()
        .unwrap();
    assert!(human.status.success());
    let human = String::from_utf8_lossy(&human.stdout);
    assert!(human.contains("Skill links"));
    assert!(human.contains("link: shared"));
    assert!(human.contains("shadowed: foreign"));
    assert!(!root.join("shared").exists());
    assert!(!env.store().paths().tmp_dir.exists());
    assert!(!env.store().paths().skills_dir.exists());
}

#[test]
fn sandbox_preserves_host_library_link_without_duplicate_bind() {
    let env = Env::new();
    let library = env.agents_home().join("skills");
    let root = env.home_root.join(".agents/skills");
    std::fs::create_dir_all(library.join("shared")).unwrap();
    std::fs::write(library.join("shared/SKILL.md"), "shared skill").unwrap();
    std::fs::create_dir_all(&root).unwrap();
    std::os::unix::fs::symlink(library.join("shared"), root.join("shared")).unwrap();
    let native = skill_prepare(
        &env,
        &environment(&env),
        SkillInputs {
            kind: "codex",
            home: Some(root.clone()),
            manual: ManualSkill::OpenAiPolicy,
            withheld: &[],
            callable: None,
            grant: None,
        },
    )
    .unwrap();
    assert!(!native.plan.mounts.iter().any(|mount| matches!(mount,
        rimz::sandbox::Mount::RoBind { target, .. } | rimz::sandbox::Mount::Bind { target, .. } if target == &root.join("shared")
    )));
    assert_eq!(
        std::fs::read_link(root.join("shared")).unwrap(),
        library.join("shared")
    );
    std::fs::create_dir_all(library.join("library-only")).unwrap();
    std::fs::write(library.join("library-only/SKILL.md"), "library skill").unwrap();
    let plan = skill_prepare(
        &env,
        &environment(&env),
        SkillInputs {
            kind: "codex",
            home: Some(root.clone()),
            manual: ManualSkill::OpenAiPolicy,
            withheld: &[],
            callable: None,
            grant: None,
        },
    )
    .unwrap();
    assert_eq!(plan.plan.mounts.iter().filter(|mount| matches!(mount,
        rimz::sandbox::Mount::Symlink { target, path } if target == &library.join("shared") && path == &root.join("shared")
    )).count(), 1);
    assert!(!plan.plan.mounts.iter().any(|mount| matches!(mount,
        rimz::sandbox::Mount::RoBind { target, .. } | rimz::sandbox::Mount::Bind { target, .. } if target == &root.join("shared")
    )));
    assert!(plan.copies.is_empty());
}

#[test]
fn sandbox_skill_root_symlink_keeps_its_manual_view() {
    if !available() {
        return;
    }
    let env = Env::new();
    let real = env.home_root.join("skill-library");
    for name in ["visible", "manual"] {
        std::fs::create_dir_all(real.join(name)).unwrap();
        std::fs::write(real.join(name).join("SKILL.md"), "skill body\n").unwrap();
    }
    std::fs::create_dir_all(env.home_root.join(".agents")).unwrap();
    let root = env.home_root.join(".agents/skills");
    std::os::unix::fs::symlink(&real, &root).unwrap();
    let vars = environment(&env);
    let state = env.store();
    let plan = rimz::sandbox::plan(&SandboxInputs {
        env: &vars,
        cwd: &env.project_root,
        project_root: &env.project_root,
        worktree: None,
        checkout: None,
        add_dirs: &[],
        tmp_dir: &state.paths().temp_unit_dir(None),
        skills_dir: &state.paths().skills_dir,
        ssh_config_file: &env.home_root.join("missing-ssh-config"),
        ssh_config_copies_dir: &env.home_root.join("ssh-config-copies"),
        provider_home: None,
        provider_home_env_keys: &[],
        default_home: None,
        skills: SkillInputs {
            kind: "claude",
            home: Some(root.clone()),
            manual: ManualSkill::Frontmatter,
            withheld: &[],
            callable: Some(&["visible".parse().unwrap()]),
            grant: None,
        },
        host_mnt_ns: None,
        host_relay: None,
    })
    .unwrap();
    rimz::sandbox::apply(&plan).unwrap();
    let argv = rimz::sandbox::bwrap_argv(
        &rimz::sandbox::preflight(Isolation::Scoped)
            .unwrap()
            .unwrap(),
        &plan.plan,
        &env.project_root,
        &[
            "/bin/sh".into(),
            "-c".into(),
            "test \"$(cat \"$1/visible/SKILL.md\")\" = 'skill body' && test \"$(cat \"$1/manual/SKILL.md\")\" = '---\ndisable-model-invocation: true\n---\nskill body'".into(),
            "skill-view".into(),
            root.display().to_string(),
        ],
    );
    let output = std::process::Command::new(&argv[0])
        .args(&argv[1..])
        .envs(&vars)
        .output()
        .unwrap();
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    assert!(root.is_symlink());
    assert_eq!(
        std::fs::read_to_string(real.join("manual/SKILL.md")).unwrap(),
        "skill body\n"
    );
}

#[test]
fn sandboxed_run_timeout_stops_provider() {
    use rimz::store::run::{RunRecord, RunStatus};
    use std::process::Stdio;
    use std::time::{Duration, Instant};

    if !available() {
        return;
    }
    let env = Env::new();
    enable(&env);
    env.record(&env.project_root);
    let store = env.store();
    let mut run = RunRecord::new(
        env.workspace_id.clone(),
        AgentKind::new_unchecked("codex"),
        rimz::agents::PermissionMode::Auto,
        "timeout task".to_owned(),
        env.project_root.clone(),
    );
    run.status = RunStatus::Running;
    run.subagent = true;
    run.keep = true;
    rimz::harness::run::create(store.paths(), &run).unwrap();
    let shim_dir = write_env_dump_shim(&env, "codex");
    std::fs::write(
        shim_dir.join("codex"),
        "#!/bin/sh\n[ \"$1\" = --version ] && exit 0\nprintf '%s' \"$$\" > /tmp/provider-pid\nexec /usr/bin/sleep 60\n",
    )
    .unwrap();
    let mut request = ExecRequest::bare_launch(run.kind.clone(), Vec::new());
    request.run_id = Some(run.run_id.clone());
    request.exit_on_run_completion = true;
    let mut child = env
        .rimz()
        .args(exec_args(&env, &request))
        .env("SHELL", write_fake_login_shell(&env, "timeout-shell", &[]))
        .env("PATH", path_with_front(&shim_dir))
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
        .unwrap();
    let pid_path = store.paths().temp_unit_dir(None).join("provider-pid");
    let deadline = Instant::now() + Duration::from_secs(10);
    let provider = loop {
        run = rimz::harness::run::load(store.paths(), &run.run_id).unwrap();
        if let Some(provider) = std::fs::read_to_string(&pid_path)
            .ok()
            .and_then(|text| text.parse::<u32>().ok())
            && run.provider_pid.is_some()
        {
            break provider;
        }
        assert!(Instant::now() < deadline, "provider did not become ready");
        assert!(
            child.try_wait().unwrap().is_none(),
            "wrapper exited before provider startup"
        );
        std::thread::sleep(Duration::from_millis(20));
    };
    let start = rimz::proc::process_start_token(provider).unwrap();
    assert_ne!(
        run.provider_pid,
        Some(provider),
        "supervisor records the bubblewrap wrapper, not the provider child"
    );
    run.deadline_at = Some(jiff::Timestamp::now() - Duration::from_secs(1));
    rimz::harness::run::create(store.paths(), &run).unwrap();
    let timeout = rimz::harness::run_timeout::RunTimeoutRequest {
        workspace_id: env.workspace_id.clone(),
        run_id: run.run_id.clone(),
        interrupted_at: None,
        turn_started_at: None,
    };
    env.rimz()
        .args(rimz::child_process::agent_helper_argv(
            "run-timeout",
            &timeout,
        ))
        .assert_success_within_timeout("sandbox provider timeout");
    let deadline = Instant::now() + Duration::from_secs(5);
    while rimz::proc::process_liveness(provider, Some(&start)) == rimz::proc::ProcessLiveness::Live
        && Instant::now() < deadline
    {
        std::thread::sleep(Duration::from_millis(20));
    }
    let live =
        rimz::proc::process_liveness(provider, Some(&start)) == rimz::proc::ProcessLiveness::Live;
    let _ = child.kill();
    let _ = child.wait();
    assert!(!live, "provider survived timeout of its bubblewrap parent");
    assert_eq!(
        rimz::harness::run::load(store.paths(), &run.run_id)
            .unwrap()
            .status,
        RunStatus::TimedOut
    );
}

/// A sandboxed agent's detached writer on its `/tmp`, alive after the agent's
/// wrapper and bubblewrap are gone.
struct ViewWriter {
    env: Env,
    pid: u32,
    start: String,
    unit: PathBuf,
}

impl ViewWriter {
    fn start() -> Option<Self> {
        use rimz::store::run::{RunRecord, RunStatus};
        use std::process::Stdio;
        use std::time::{Duration, Instant};

        if !available() {
            return None;
        }
        let env = Env::new();
        enable(&env);
        env.record(&env.project_root);
        let store = env.store();
        let mut run = RunRecord::new(
            env.workspace_id.clone(),
            AgentKind::new_unchecked("codex"),
            rimz::agents::PermissionMode::Auto,
            "detached tmp writer".to_owned(),
            env.project_root.clone(),
        );
        run.status = RunStatus::Running;
        run.subagent = true;
        run.keep = true;
        rimz::harness::run::create(store.paths(), &run).unwrap();
        let shim_dir = write_env_dump_shim(&env, "codex");
        // The session step probes `--version` inside the view before the provider, and a
        // writer that inherits the shim's stdio would hold that probe's pipes.
        std::fs::write(
            shim_dir.join("codex"),
            "#!/bin/sh\n\
             [ \"$1\" = --version ] && exit 0\n\
             setsid sh -c 'echo $$ > /tmp/writer-pid; i=0; while :; do i=$((i+1)); mkdir -p /tmp/d$((i%50)); : > /tmp/d$((i%50))/f$i; done' </dev/null >/dev/null 2>&1 &\n\
             echo $$ > /tmp/agent-pid\n\
             exec /usr/bin/sleep 60\n",
        )
        .unwrap();
        let mut request = ExecRequest::bare_launch(run.kind.clone(), Vec::new());
        request.run_id = Some(run.run_id.clone());
        request.exit_on_run_completion = true;
        let mut wrapper = env
            .rimz()
            .args(exec_args(&env, &request))
            .env(
                "SHELL",
                write_fake_login_shell(&env, "reset-writer-shell", &[]),
            )
            .env("PATH", path_with_front(&shim_dir))
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn()
            .unwrap();
        let unit = store.paths().temp_unit_dir(None);
        let read_pid = |name: &str| {
            std::fs::read_to_string(unit.join(name))
                .ok()
                .and_then(|text| text.trim().parse::<u32>().ok())
        };
        let deadline = Instant::now() + Duration::from_secs(15);
        let (pid, agent) = loop {
            if let (Some(pid), Some(agent)) = (read_pid("writer-pid"), read_pid("agent-pid"))
                && unit.join("d3").is_dir()
            {
                break (pid, agent);
            }
            assert!(Instant::now() < deadline, "writer did not start");
            assert!(
                wrapper.try_wait().unwrap().is_none(),
                "wrapper exited before writer startup"
            );
            std::thread::sleep(Duration::from_millis(20));
        };
        let start = rimz::proc::process_start_token(pid).unwrap();
        wrapper.kill().unwrap();
        wrapper.wait().unwrap();
        let deadline = Instant::now() + Duration::from_secs(5);
        while rimz::proc::process_liveness(agent, None) == rimz::proc::ProcessLiveness::Live {
            assert!(Instant::now() < deadline, "agent outlived its wrapper");
            std::thread::sleep(Duration::from_millis(20));
        }
        let writer = Self {
            env,
            pid,
            start,
            unit,
        };
        assert!(writer.is_live(), "writer died with its agent");
        Some(writer)
    }

    fn is_live(&self) -> bool {
        rimz::proc::process_liveness(self.pid, Some(&self.start))
            == rimz::proc::ProcessLiveness::Live
    }

    fn reset(&self, hard: bool) -> std::process::Output {
        let mut args = vec!["--mux", "zellij", "reset", "--no-start", "--yes"];
        if hard {
            args.push("--hard");
        }
        self.env.rimz().args(args).bounded_output().unwrap()
    }

    fn assert_hard_reset_ends_it(&self) {
        let output = self.reset(true);
        let stderr = String::from_utf8_lossy(&output.stderr);
        assert!(output.status.success(), "hard reset failed: {stderr}");
        assert!(stderr.contains("Scoped views: ended "), "{stderr}");
        assert!(!self.is_live(), "writer survived the hard reset");
        let tmp = &self.env.state_path_for(&self.env.project_root).tmp_dir;
        assert!(!tmp.exists(), "tmp/ survived the hard reset");
        assert!(
            !tmp.with_extension("reset").exists(),
            "tmp.reset/ survived the hard reset"
        );
    }
}

#[test]
fn hard_reset_ends_a_detached_writer_inside_a_sandbox_view() {
    let Some(writer) = ViewWriter::start() else {
        return;
    };
    let mut bystander = std::process::Command::new("/usr/bin/sleep");
    bystander.arg("60");
    for (key, value) in writer.env.rimz().get_envs() {
        match value {
            Some(value) => bystander.env(key, value),
            None => bystander.env_remove(key),
        };
    }
    let mut bystander = bystander.spawn().unwrap();
    writer.assert_hard_reset_ends_it();
    let spared = bystander.try_wait().unwrap().is_none();
    let _ = bystander.kill();
    let _ = bystander.wait();
    assert!(spared, "hard reset ended a host process outside any view");
}

#[test]
fn hard_reset_ends_a_writer_an_earlier_failed_reset_left_detached() {
    let Some(writer) = ViewWriter::start() else {
        return;
    };
    let tmp = writer.env.state_path_for(&writer.env.project_root).tmp_dir;
    std::fs::rename(&tmp, tmp.with_extension("reset")).unwrap();
    writer.assert_hard_reset_ends_it();
}

#[test]
fn soft_reset_spares_a_detached_writer_inside_a_sandbox_view() {
    let Some(writer) = ViewWriter::start() else {
        return;
    };
    let output = writer.reset(false);
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(output.status.success(), "soft reset failed: {stderr}");
    assert!(!stderr.contains("Scoped views"), "{stderr}");
    assert!(writer.is_live(), "soft reset ended the writer");
    assert!(writer.unit.join("writer-pid").is_file());
}

#[test]
fn sandboxed_caller_prompt_file_under_tmp_resolves_to_its_temp_unit() {
    if !available() {
        return;
    }
    let env = Env::new();
    env.record(&env.project_root);
    enable(&env);
    env.install_agent_hooks("claude");
    crate::common::trust_claude_project(&env, &env.project_root);

    let shims = env.home_root.join("caller-tmp-shims");
    let out_file = env.project_root.join("explain.json");
    let err_file = env.project_root.join("explain.err");
    let code_file = env.project_root.join("explain.code");
    // The caller writes `/tmp/brief.md` inside its view; the host relay maps it to its temp unit.
    crate::common::write_path_shim(
        &shims,
        "claude",
        r#"
if [ "$1" = --version ]; then echo 'claude 9.0.0'; exit 0; fi
printf 'Brief.\n' > /tmp/brief.md
"$RIMZ_TEST_BIN" agents explain codex --system-prompt-file /tmp/brief.md --json > "$RIMZ_TEST_OUT" 2> "$RIMZ_TEST_ERR"
printf '%s' "$?" > "$RIMZ_TEST_CODE"
"#,
    );

    let mut request = ExecRequest::bare_launch(AgentKind::new_unchecked("claude"), Vec::new());
    request.identity.name = Some("scout".into());
    let mut command = env.rimz();
    command
        .args(exec_args(&env, &request))
        .env("RIMZ_TEST_BIN", env.rimz_bin())
        .env("RIMZ_TEST_OUT", &out_file)
        .env("RIMZ_TEST_ERR", &err_file)
        .env("RIMZ_TEST_CODE", &code_file)
        .env("PATH", path_with_front(&shims))
        .env("SHELL", write_fake_login_shell(&env, "caller-tmp-sh", &[]));
    let output = command.bounded_output().unwrap();
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    assert_eq!(
        std::fs::read_to_string(&code_file).unwrap(),
        "0",
        "{}",
        std::fs::read_to_string(&err_file).unwrap()
    );
    let unit = env.store().paths().temp_unit_dir(Some("scout"));
    let report: serde_json::Value =
        serde_json::from_str(&std::fs::read_to_string(&out_file).unwrap()).unwrap();
    assert_eq!(
        report["prompt"]["sources"][0]["path"],
        unit.join("brief.md")
            .canonicalize()
            .unwrap()
            .to_str()
            .unwrap()
    );
}

#[cfg(target_os = "linux")]
fn host_launch_zellij_env(env: &Env, command: &mut std::process::Command, shim_dir: &Path) {
    let store = env.store();
    let workspace = env.resolve_workspace(&env.project_root);
    crate::common::room::seed_live_zellij_room(
        store.runtime_paths(),
        &workspace.session_name,
        serde_json::from_value(serde_json::json!([
            {"id":1,"is_plugin":false,"tab_id":1,"title":"rimz-sidebar"},
            {"id":2,"is_plugin":false,"tab_id":1,"title":"sh"}
        ]))
        .unwrap(),
    );
    let shell = write_fake_login_shell(env, "rimz-host-launch-sh", &[]);
    let presence = env.project_root.join("presence.wasm");
    std::fs::write(&presence, b"test-presence").unwrap();
    command
        .env("SHELL", shell)
        .env("PATH", path_with_front(shim_dir))
        .env(
            "RIMZ_ZELLIJ_BIN",
            crate::common::cargo_bin("zellij-trace", env!("CARGO_BIN_EXE_zellij-trace")),
        )
        .env("RIMZ_TEST_ZELLIJ_LOG", env.project_root.join("mux.log"))
        .env("RIMZ_PRESENCE_PLUGIN", presence)
        .env("ZELLIJ_PANE_ID", "2")
        .env("ZELLIJ_SESSION_NAME", &workspace.session_name)
        .env(
            "RIMZ_TEST_ZELLIJ_LIST_SESSIONS",
            format!("{} [Created 1s ago]\n", workspace.session_name),
        )
        .env(
            "RIMZ_TEST_ZELLIJ_LIST_PANES",
            crate::common::room::MATERIALIZED_ROOM_PANES,
        );
}

#[cfg(target_os = "linux")]
fn seed_bound_agent_row(env: &Env, launch_id: &str, name: &str) {
    use rimz::agents::LaunchParams;
    use rimz::store::event::{AgentLaunchPayload, AgentLaunchState, EventEnvelope};

    let store = env.store();
    let workspace = env.resolve_workspace(&env.project_root);
    store
        .append_event(&EventEnvelope::agent_launched(
            env.workspace_id.clone(),
            &workspace.session_name,
            &AgentKind::new_unchecked("claude"),
            AgentLaunchPayload {
                system_prompt_digest: None,
                agent_id: format!("{launch_id}-session").into(),
                launch_id: Some(launch_id.into()),
                agent_name: name.to_owned(),
                agent_name_explicit: true,
                launch: LaunchParams::default(),
                state: AgentLaunchState::Bound,
                run_id: None,
                pane_id: Some(rimz::ids::PaneId::from_parts(
                    rimz::ids::MuxName::Zellij,
                    "terminal_2",
                )),
                runtime_owner: None,
                worktree_path: Some(env.project_root.display().to_string()),
                worktree_branch: None,
                prompt: None,
                description: None,
            },
        ))
        .unwrap();
}

#[cfg(target_os = "linux")]
#[track_caller]
fn run_scoped_caller_host_profile_launch(
    env: &Env,
    shim_body: &str,
    extra_env: &[(&str, &Path)],
    timeout: std::time::Duration,
) {
    env.record(&env.project_root);
    enable(env);
    env.install_agent_hooks("claude");
    crate::common::trust_claude_project(env, &env.project_root);
    let claude_skills = env.home_root.join(".claude/skills");
    for (skill, body) in [
        (
            "issue",
            "---\nname: issue\ndescription: Host callable skill\n---\nIssue skill.\n",
        ),
        (
            "other",
            "---\nname: other\ndescription: Caller skill\n---\nOther skill.\n",
        ),
    ] {
        let dir = claude_skills.join(skill);
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(dir.join("SKILL.md"), body).unwrap();
    }
    crate::common::write_definition(
        env,
        "agents",
        "target-host",
        "description: Host target\nharness: claude\nisolation: host\ntools: [Skill]\nskills: [issue]",
        "Target.",
    );
    seed_bound_agent_row(env, "caller-launch", "caller-agent");

    let shims = env.home_root.join("host-launch-shims");
    let view_skill = env.project_root.join("view-issue.md");
    crate::common::write_path_shim(
        &shims,
        "claude",
        &format!(
            "if [ \"$1\" = --version ]; then echo 'claude 9.0.0'; exit 0; fi\n\
             cat \"$HOME/.claude/skills/issue/SKILL.md\" > \"$RIMZ_TEST_VIEW_SKILL\"\n\
             {shim_body}\n"
        ),
    );

    let mut request = ExecRequest::bare_launch(AgentKind::new_unchecked("claude"), Vec::new());
    request.identity.launch_id = Some("caller-launch".into());
    request.identity.name = Some("caller-agent".into());
    request.skills = Some(vec!["other".parse().unwrap()]);
    let mut command = env.rimz();
    command
        .args(exec_args(env, &request))
        .env("RIMZ_TEST_BIN", env.rimz_bin())
        .env("RIMZ_TEST_VIEW_SKILL", &view_skill)
        .env("RIMZ_MUX", "zellij");
    for (key, value) in extra_env {
        command.env(key, value);
    }
    host_launch_zellij_env(env, &mut command, &shims);
    let output = command.bounded_output_within(timeout).unwrap();
    assert!(
        output.status.success(),
        "wrapper failed: stdout={} stderr={}",
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    );
    let rewritten = std::fs::read_to_string(&view_skill).unwrap();
    assert!(
        rewritten.contains("disable-model-invocation: true"),
        "precondition: caller view must rewrite unlisted skill `issue` to user-only, got:\n{rewritten}"
    );
}

#[cfg(target_os = "linux")]
#[track_caller]
fn assert_target_host_launch_event(env: &Env) {
    let launches: Vec<_> = env
        .read_events()
        .into_iter()
        .filter(|event| {
            matches!(
                event.kind(),
                rimz::store::event::EventKind::AgentLaunch(payload)
                    if payload.launch.profile.as_deref() == Some("target-host")
            )
        })
        .collect();
    assert_eq!(
        launches.len(),
        1,
        "expected one launch event for target-host, got {}: {launches:?}",
        launches.len()
    );
}

#[test]
#[cfg(target_os = "linux")]
fn scoped_caller_launches_host_profile_listing_rewritten_skill_via_cli() {
    if !available() {
        return;
    }
    let env = Env::new();
    let cli_out = env.project_root.join("cli.out");
    let cli_err = env.project_root.join("cli.err");
    let cli_code = env.project_root.join("cli.code");
    run_scoped_caller_host_profile_launch(
        &env,
        r#"
"$RIMZ_TEST_BIN" --mux zellij agents target-host "work from cli" > "$RIMZ_TEST_CLI_OUT" 2> "$RIMZ_TEST_CLI_ERR"
printf '%s' "$?" > "$RIMZ_TEST_CLI_CODE"
"#,
        &[
            ("RIMZ_TEST_CLI_OUT", &cli_out),
            ("RIMZ_TEST_CLI_ERR", &cli_err),
            ("RIMZ_TEST_CLI_CODE", &cli_code),
        ],
        crate::common::COMMAND_TIMEOUT,
    );
    let code = std::fs::read_to_string(&cli_code).unwrap();
    let err = std::fs::read_to_string(&cli_err).unwrap();
    assert_eq!(code, "0", "CLI launch from scoped view refused: {err}");
    assert_target_host_launch_event(&env);
}

#[test]
#[cfg(target_os = "linux")]
fn scoped_caller_launches_host_profile_listing_rewritten_skill_via_mcp() {
    if !available() {
        return;
    }
    let env = Env::new();
    let mcp_out = env.project_root.join("mcp.out");
    let mcp_err = env.project_root.join("mcp.err");
    run_scoped_caller_host_profile_launch(
        &env,
        &format!(
            r#"
{mcp_call}
mcp_call "$RIMZ_TEST_MCP_OUT" "$RIMZ_TEST_MCP_ERR" \
  '{{"jsonrpc":"2.0","id":2,"method":"tools/call","params":{{"name":"agent","arguments":{{"profile":"target-host","prompt":"work from mcp"}}}}}}'
"#,
            mcp_call = crate::common::SHIM_MCP_CALL_FN,
        ),
        &[
            ("RIMZ_TEST_MCP_OUT", &mcp_out),
            ("RIMZ_TEST_MCP_ERR", &mcp_err),
        ],
        crate::common::SHIM_MCP_COMMAND_TIMEOUT,
    );
    let mcp_lines = std::fs::read_to_string(&mcp_out).unwrap();
    let mcp_reply = mcp_lines
        .lines()
        .filter_map(|line| serde_json::from_str::<serde_json::Value>(line).ok())
        .find(|msg| msg["id"] == 2)
        .unwrap_or_else(|| {
            panic!(
                "missing MCP tools/call response; stdout={mcp_lines} stderr={}",
                std::fs::read_to_string(&mcp_err).unwrap_or_default()
            )
        });
    assert!(
        mcp_reply.get("error").is_none(),
        "MCP agent launch returned JSON-RPC error: {mcp_reply}"
    );
    let result = mcp_reply["result"]
        .as_object()
        .unwrap_or_else(|| panic!("MCP agent launch missing result object: {mcp_reply}"));
    assert_eq!(
        result.get("isError").and_then(serde_json::Value::as_bool),
        Some(false),
        "MCP agent launch from scoped view refused: {mcp_reply}"
    );
    let structured = result
        .get("structuredContent")
        .and_then(serde_json::Value::as_object)
        .unwrap_or_else(|| {
            panic!("MCP agent launch missing structuredContent receipt: {mcp_reply}")
        });
    assert!(
        structured
            .get("id")
            .and_then(serde_json::Value::as_str)
            .is_some_and(|id| id.starts_with("agent:")),
        "MCP agent launch receipt must name launched agent id: {mcp_reply}"
    );
    assert_eq!(
        structured.get("status").and_then(serde_json::Value::as_str),
        Some("running"),
        "MCP agent launch receipt must report running status: {mcp_reply}"
    );
    assert_target_host_launch_event(&env);
}

/// A workflow started via CLI `workflow run`, started via MCP `workflow`, or woken via
/// `workflow advance` from inside a mount-view pane runs its `shell` step command on the host
/// outside the view and drops the scoped caller's identity set.
#[test]
#[cfg(target_os = "linux")]
fn scoped_workflow_start_and_wake_run_step_commands_on_the_host() {
    if !available() {
        return;
    }
    let env = Env::new();
    env.record(&env.project_root);
    enable(&env);
    env.install_agent_hooks("claude");
    crate::common::trust_claude_project(&env, &env.project_root);

    let claude_skills = env.home_root.join(".claude/skills");
    for (skill, body) in [
        (
            "issue",
            "---\nname: issue\ndescription: Host callable skill\n---\nIssue skill.\n",
        ),
        (
            "other",
            "---\nname: other\ndescription: Caller skill\n---\nOther skill.\n",
        ),
    ] {
        let dir = claude_skills.join(skill);
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(dir.join("SKILL.md"), body).unwrap();
    }

    let install_workflow = |name: &str, body: &str| {
        let dir = env.rimz_home().join("workflows").join(name);
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(
            dir.join("workflow.js"),
            format!(
                "export const meta = {{ name: '{name}', description: 'sandbox probe' }}\nexport default async function () {{\n{body}\n}}\n"
            ),
        )
        .unwrap();
    };
    let probe_cmd = concat!(
        "leaked=''; ",
        "for k in RIMZ_ISOLATION RIMZ_SANDBOX_HOST_PATHS RIMZ_HOST_MNT_NS RIMZ_HOST_RELAY ",
        "RIMZ_CHANNEL RIMZ_AGENT_ID RIMZ_AGENT_KIND RIMZ_AGENT_NAME ",
        "RIMZ_AGENT_PROFILE RIMZ_AGENT_ROLE RIMZ_AGENT_MODEL RIMZ_AGENT_EFFORT ",
        "RIMZ_AGENT_BUDGET RIMZ_AGENT_PID RIMZ_RUN_ID RIMZ_TEAM RIMZ_LAUNCH_GROUP ",
        "RIMZ_LAUNCH_ORDINAL RIMZ_WORKFLOW_STEP RIMZ_LOOP_TASK RIMZ_LOOP_FIRE ",
        "RIMZ_LOOP_TRIGGER RIMZ_LOOP_BOOKED_BY RIMZ_LOOP_ON ",
        "ZELLIJ_PANE_ID TMUX_PANE; do ",
        "  eval \"is_set=\\${$k+set}\"; ",
        "  if [ -n \"$is_set\" ]; then leaked=\"$leaked $k\"; fi; ",
        "done; ",
        "printf 'LEAKED=%s\\nWT=%s\\nSKILL:\\n' \"$leaked\" \"${RIMZ_WORKTREE_PATH-unset}\"; ",
        "cat \"$HOME/.claude/skills/issue/SKILL.md\""
    );
    install_workflow(
        "host-probe",
        &format!(
            "const step = await shell({{ command: {probe_cmd:?}, timeout: '1m' }})\n\
             return step.stdout"
        ),
    );
    install_workflow(
        "wake-probe",
        &format!(
            "await watch({{ when: 'team.stage=Done' }})\n\
             const step = await shell({{ command: {probe_cmd:?}, timeout: '1m' }})\n\
             return step.stdout"
        ),
    );

    // Arm `wake-probe` on the host so it pauses at `watch`, then flip the board without waking it.
    let board = env.project_root.join(".rimz/team/blackboard.md");
    std::fs::create_dir_all(board.parent().unwrap()).unwrap();
    std::fs::write(&board, "Stage: Review\n").unwrap();
    let wake_start = env
        .rimz()
        .current_dir(&env.project_root)
        .args(["workflow", "run", "wake-probe"])
        .output()
        .unwrap();
    assert!(
        wake_start.status.success(),
        "failed to start wake-probe: {}",
        String::from_utf8_lossy(&wake_start.stderr)
    );
    let wake_id = String::from_utf8_lossy(&wake_start.stdout)
        .split_whitespace()
        .find(|word| word.starts_with("wf_"))
        .unwrap_or_else(|| panic!("missing wake run id: {:?}", wake_start))
        .to_owned();
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(60);
    loop {
        let shown_out = env
            .rimz()
            .current_dir(&env.project_root)
            .args(["workflow", "show", &wake_id, "--json"])
            .output()
            .unwrap();
        assert!(shown_out.status.success());
        let shown: serde_json::Value = serde_json::from_slice(&shown_out.stdout).unwrap();
        if shown["record"]["open"]
            .as_object()
            .is_some_and(|open| open.values().any(|step| step["block"] == "watch"))
        {
            break;
        }
        assert!(
            std::time::Instant::now() < deadline,
            "wake-probe did not reach watch step: {shown:#}"
        );
        std::thread::sleep(std::time::Duration::from_millis(50));
    }
    crate::common::wait::wait_for_workflow_run_to_exit(&env, &wake_id);
    std::fs::write(&board, "Stage: Done\n").unwrap();

    seed_bound_agent_row(&env, "caller-workflow", "caller-agent");

    let shims = env.home_root.join("host-workflow-shims");
    let view_skill = env.project_root.join("view-issue.md");
    let cli_out = env.project_root.join("wf-cli.out");
    let cli_err = env.project_root.join("wf-cli.err");
    let cli_code = env.project_root.join("wf-cli.code");
    let mcp_out = env.project_root.join("wf-mcp.out");
    let mcp_err = env.project_root.join("wf-mcp.err");
    let wake_out = env.project_root.join("wf-wake.out");
    let wake_err = env.project_root.join("wf-wake.err");
    let wake_code = env.project_root.join("wf-wake.code");
    crate::common::write_path_shim(
        &shims,
        "claude",
        &format!(
            r#"
if [ "$1" = --version ]; then echo 'claude 9.0.0'; exit 0; fi
{mcp_call}
cat "$HOME/.claude/skills/issue/SKILL.md" > "$RIMZ_TEST_VIEW_SKILL"
"$RIMZ_TEST_BIN" workflow run host-probe --detach > "$RIMZ_TEST_CLI_OUT" 2> "$RIMZ_TEST_CLI_ERR"
printf '%s' "$?" > "$RIMZ_TEST_CLI_CODE"
mcp_call "$RIMZ_TEST_MCP_OUT" "$RIMZ_TEST_MCP_ERR" \
  '{{"jsonrpc":"2.0","id":2,"method":"tools/call","params":{{"name":"workflow","arguments":{{"name":"host-probe","detach":true}}}}}}'
"$RIMZ_TEST_BIN" workflow advance "$RIMZ_TEST_WAKE_ID" > "$RIMZ_TEST_WAKE_OUT" 2> "$RIMZ_TEST_WAKE_ERR"
printf '%s' "$?" > "$RIMZ_TEST_WAKE_CODE"
"#,
            mcp_call = crate::common::SHIM_MCP_CALL_FN,
        ),
    );

    let mut request = ExecRequest::bare_launch(AgentKind::new_unchecked("claude"), Vec::new());
    request.identity.launch_id = Some("caller-workflow".into());
    request.identity.name = Some("caller-agent".into());
    request.skills = Some(vec!["other".parse().unwrap()]);
    let mut command = env.rimz();
    command
        .args(exec_args(&env, &request))
        .env(
            "SHELL",
            write_fake_login_shell(&env, "rimz-host-wf-sh", &[]),
        )
        .env("PATH", path_with_front(&shims))
        .env("RIMZ_TEST_BIN", env.rimz_bin())
        .env("RIMZ_TEST_VIEW_SKILL", &view_skill)
        .env("RIMZ_TEST_CLI_OUT", &cli_out)
        .env("RIMZ_TEST_CLI_ERR", &cli_err)
        .env("RIMZ_TEST_CLI_CODE", &cli_code)
        .env("RIMZ_TEST_MCP_OUT", &mcp_out)
        .env("RIMZ_TEST_MCP_ERR", &mcp_err)
        .env("RIMZ_TEST_WAKE_ID", &wake_id)
        .env("RIMZ_TEST_WAKE_OUT", &wake_out)
        .env("RIMZ_TEST_WAKE_ERR", &wake_err)
        .env("RIMZ_TEST_WAKE_CODE", &wake_code)
        .env("RIMZ_CHANNEL", "scoped-channel")
        .env("RIMZ_WORKTREE_PATH", "/foreign/scoped-checkout")
        .env("RIMZ_RUN_ID", "run_stale")
        .env("RIMZ_TEAM", "forge")
        .env("RIMZ_LAUNCH_GROUP", "group-1")
        .env("RIMZ_LAUNCH_ORDINAL", "2")
        .env("RIMZ_WORKFLOW_STEP", "9.1")
        .env("RIMZ_LOOP_TASK", "foreign-task")
        .env("RIMZ_LOOP_FIRE", "fire_0190b8172c0070008000000000000009")
        .env("RIMZ_LOOP_TRIGGER", "foreign trigger")
        .env("RIMZ_LOOP_BOOKED_BY", "[]")
        .env("RIMZ_LOOP_ON", "{}")
        .env("ZELLIJ_PANE_ID", "7")
        .env("TMUX_PANE", "%7");
    let output = command
        .bounded_output_within(crate::common::SHIM_MCP_COMMAND_TIMEOUT)
        .unwrap();
    assert!(
        output.status.success(),
        "wrapper failed: stdout={} stderr={}",
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    );

    let rewritten = std::fs::read_to_string(&view_skill).unwrap();
    assert!(
        rewritten.contains("disable-model-invocation: true"),
        "precondition: scoped view must rewrite unlisted skill `issue`, got:\n{rewritten}"
    );

    assert_eq!(
        std::fs::read_to_string(&cli_code).unwrap(),
        "0",
        "CLI workflow run from scoped view refused: {}",
        std::fs::read_to_string(&cli_err).unwrap_or_default()
    );
    let cli_stdout = std::fs::read_to_string(&cli_out).unwrap();
    let cli_id = cli_stdout
        .split_whitespace()
        .find(|word| word.starts_with("wf_"))
        .unwrap_or_else(|| panic!("missing CLI workflow run id in: {cli_stdout}"))
        .to_owned();

    let mcp_lines = std::fs::read_to_string(&mcp_out).unwrap();
    let mcp_reply = mcp_lines
        .lines()
        .filter_map(|line| serde_json::from_str::<serde_json::Value>(line).ok())
        .find(|msg| msg["id"] == 2)
        .unwrap_or_else(|| {
            panic!(
                "missing MCP workflow tools/call response; stdout={mcp_lines} stderr={}",
                std::fs::read_to_string(&mcp_err).unwrap_or_default()
            )
        });
    assert!(
        mcp_reply.get("error").is_none(),
        "MCP workflow start returned JSON-RPC error: {mcp_reply}"
    );
    assert_eq!(
        mcp_reply["result"]["isError"].as_bool(),
        Some(false),
        "MCP workflow start from scoped view refused: {mcp_reply}"
    );
    let mcp_id = mcp_reply["result"]["structuredContent"]["id"]
        .as_str()
        .and_then(|id| id.strip_prefix("workflow:"))
        .unwrap_or_else(|| panic!("missing workflow:<id> in MCP receipt: {mcp_reply}"))
        .to_owned();

    assert_eq!(
        std::fs::read_to_string(&wake_code).unwrap(),
        "0",
        "workflow advance from scoped view failed: {}",
        std::fs::read_to_string(&wake_err).unwrap_or_default()
    );

    for (label, run_id) in [("cli", cli_id), ("mcp", mcp_id), ("wake", wake_id)] {
        let waited = env
            .rimz()
            .current_dir(&env.project_root)
            .args(["workflow", "wait", &run_id, "--timeout", "60s"])
            .output()
            .unwrap();
        assert!(
            waited.status.success(),
            "{label} run {run_id} did not finish done: stdout={} stderr={}",
            String::from_utf8_lossy(&waited.stdout),
            String::from_utf8_lossy(&waited.stderr)
        );
        let shown_out = env
            .rimz()
            .current_dir(&env.project_root)
            .args(["workflow", "show", &run_id, "--json"])
            .output()
            .unwrap();
        assert!(shown_out.status.success());
        let shown: serde_json::Value = serde_json::from_slice(&shown_out.stdout).unwrap();
        let body = shown["record"]["ended"]["ending"]["result"]
            .as_str()
            .unwrap_or_else(|| panic!("{label} missing string result: {shown:#}"));
        assert!(
            body.contains("Host callable skill")
                && !body.contains("disable-model-invocation: true"),
            "{label}: step command must run on the host outside the mount view, got:\n{body}"
        );
        let expected_prefix = format!("LEAKED=\nWT={}\n", env.project_root.display());
        assert!(
            body.starts_with(&expected_prefix),
            "{label}: step command leaked view markers/caller identity or wrong worktree (expected prefix {expected_prefix:?}):\n{body}"
        );
    }
}

/// Rule 5 bullet 2: a scoped caller launching a scoped target with a bad listed skill
/// refuses before opening any tab or writing a launch event.
#[test]
#[cfg(target_os = "linux")]
fn scoped_caller_refuses_scoped_target_with_bad_listed_skill_before_opening_tab() {
    if !available() {
        return;
    }
    let env = Env::new();
    env.record(&env.project_root);
    enable(&env);
    env.install_agent_hooks("claude");
    crate::common::trust_claude_project(&env, &env.project_root);
    crate::common::write_definition(
        &env,
        "agents",
        "bad-scoped",
        "description: Bad scoped target\nharness: claude\nisolation: scoped\ntools: [Skill]\nskills: [no-such-skill]",
        "Bad.",
    );
    seed_bound_agent_row(&env, "caller-launch", "caller-agent");

    let shims = env.home_root.join("bad-scoped-shims");
    let cli_err = env.project_root.join("cli.err");
    let cli_code = env.project_root.join("cli.code");
    crate::common::write_path_shim(
        &shims,
        "claude",
        r#"
if [ "$1" = --version ]; then echo 'claude 9.0.0'; exit 0; fi
"$RIMZ_TEST_BIN" --mux zellij agents bad-scoped "work" 2> "$RIMZ_TEST_CLI_ERR"
printf '%s' "$?" > "$RIMZ_TEST_CLI_CODE"
"#,
    );

    let mut request = ExecRequest::bare_launch(AgentKind::new_unchecked("claude"), Vec::new());
    request.identity.launch_id = Some("caller-launch".into());
    request.identity.name = Some("caller-agent".into());
    let mut command = env.rimz();
    command
        .args(exec_args(&env, &request))
        .env("RIMZ_TEST_BIN", env.rimz_bin())
        .env("RIMZ_TEST_CLI_ERR", &cli_err)
        .env("RIMZ_TEST_CLI_CODE", &cli_code);
    host_launch_zellij_env(&env, &mut command, &shims);
    let output = command.bounded_output().unwrap();
    assert!(
        output.status.success(),
        "wrapper failed: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    let code = std::fs::read_to_string(&cli_code).unwrap();
    let err = std::fs::read_to_string(&cli_err).unwrap();
    assert_ne!(
        code, "0",
        "bad scoped target must refuse before opening a tab"
    );
    assert!(
        err.contains("no-such-skill"),
        "refusal must name the missing skill: {err}"
    );
    let mux_log = std::fs::read_to_string(env.project_root.join("mux.log")).unwrap_or_default();
    assert!(
        !mux_log.contains("new-tab") && !mux_log.contains("new-pane"),
        "refused launch must open no tab or pane:\n{mux_log}"
    );
    let events = env.read_events();
    assert!(
        !events.iter().any(|event| {
            matches!(
                event.kind(),
                rimz::store::event::EventKind::AgentLaunch(payload)
                    if payload.launch.profile.as_deref() == Some("bad-scoped")
            )
        }),
        "refused launch must write no launch event"
    );
}

/// Rule 5 bullet 3: in a view with no `RIMZ_HOST_RELAY`, and in one whose relay is gone,
/// a forwarded command refuses with Contract 8's facts and writes no launch event.
#[test]
#[cfg(target_os = "linux")]
fn in_view_missing_or_dead_relay_refuses_with_restart_fix_and_no_launch_event() {
    if !available() {
        return;
    }
    let env = Env::new();
    env.record(&env.project_root);
    enable(&env);
    env.install_agent_hooks("claude");
    crate::common::trust_claude_project(&env, &env.project_root);
    let shims = env.home_root.join("relay-refusal-shims");
    crate::common::write_path_shim(
        &shims,
        "claude",
        "if [ \"$1\" = --version ]; then echo 'claude 9.0.0'; exit 0; fi; exit 0",
    );
    let before_events = env.read_events().len();

    // Case A: real bwrap view, RIMZ_SANDBOX_HOST_PATHS set, no RIMZ_HOST_RELAY (old pane).
    // Uses a real launch command (`agents claude "work"`) that would write an `agent.launched`
    // event if not refused.
    let mut missing = std::process::Command::new("bwrap");
    missing
        .args(["--bind", "/", "/", "--dev-bind", "/dev", "/dev", "--"])
        .arg(env.rimz_bin())
        .args(["--mux", "zellij", "agents", "claude", "work"])
        .current_dir(&env.project_root)
        .env("HOME", &env.home_root)
        .env("RIMZ_HOME", env.rimz_home())
        .env("RIMZ_AGENTS_HOME", env.rimz_home())
        .env("XDG_RUNTIME_DIR", &env.runtime_root)
        .envs(rimz::workspace::pin_env(
            &env.workspace_id,
            &env.project_root,
        ))
        .env(Isolation::SCOPED_HOST_PATHS_ENV, "[]")
        .env(rimz::harness::launch::ENV_AGENT_KIND, "claude")
        .env(rimz::harness::launch::ENV_AGENT_NAME, "scout")
        .env_remove("RIMZ_HOST_RELAY")
        .env_remove("RIMZ_HOST_MNT_NS");
    host_launch_zellij_env(&env, &mut missing, &shims);
    let missing_out = missing.bounded_output().unwrap();
    let missing_err = String::from_utf8_lossy(&missing_out.stderr);
    assert!(
        !missing_out.status.success(),
        "missing RIMZ_HOST_RELAY in view must refuse; stdout={}",
        String::from_utf8_lossy(&missing_out.stdout)
    );
    assert!(
        missing_err.contains("rimz agents restart @scout") && missing_err.contains("room terminal"),
        "missing relay refusal must carry handle and restart fix: {missing_err}"
    );

    // Case B: real bwrap view with a dead relay socket.
    let dead_sock = env.runtime_paths().sock_dir.join("relay.dead00000001.sock");
    std::fs::create_dir_all(dead_sock.parent().unwrap()).unwrap();
    drop(std::os::unix::net::UnixListener::bind(&dead_sock).unwrap());
    let mut dead = std::process::Command::new("bwrap");
    dead.args(["--bind", "/", "/", "--dev-bind", "/dev", "/dev", "--"])
        .arg(env.rimz_bin())
        .args(["--mux", "zellij", "agents", "claude", "work"])
        .current_dir(&env.project_root)
        .env("HOME", &env.home_root)
        .env("RIMZ_HOME", env.rimz_home())
        .env("RIMZ_AGENTS_HOME", env.rimz_home())
        .env("XDG_RUNTIME_DIR", &env.runtime_root)
        .envs(rimz::workspace::pin_env(
            &env.workspace_id,
            &env.project_root,
        ))
        .env(Isolation::SCOPED_HOST_PATHS_ENV, "[]")
        .env(rimz::harness::launch::ENV_AGENT_KIND, "claude")
        .env(rimz::harness::launch::ENV_AGENT_NAME, "scout")
        .env("RIMZ_HOST_RELAY", &dead_sock)
        .env_remove("RIMZ_HOST_MNT_NS");
    host_launch_zellij_env(&env, &mut dead, &shims);
    let dead_out = dead.bounded_output().unwrap();
    let dead_err = String::from_utf8_lossy(&dead_out.stderr);
    assert!(
        !dead_out.status.success(),
        "dead RIMZ_HOST_RELAY in view must refuse; stdout={}",
        String::from_utf8_lossy(&dead_out.stdout)
    );
    assert!(
        dead_err.contains("ended") && dead_err.contains("room terminal"),
        "dead relay refusal must report ended owner and room terminal fix: {dead_err}"
    );
    assert_eq!(
        env.read_events().len(),
        before_events,
        "refused launches must write no launch event"
    );
}

/// Rule 5 bullet 4: on the host, `RIMZ_SANDBOX_HOST_PATHS` with a matching `RIMZ_HOST_MNT_NS`
/// (a host hook-apply helper's env) runs natively without forwarding or skipping host checks.
#[test]
#[cfg(target_os = "linux")]
fn host_hook_apply_env_with_matching_mnt_ns_runs_natively() {
    use std::os::unix::fs::MetadataExt as _;

    let env = Env::new();
    env.record(&env.project_root);
    crate::common::write_definition(
        &env,
        "agents",
        "broken-skill",
        "description: Broken\nharness: codex\ntools: [Skill]\nskills: [missing-host-skill]",
        "Body.",
    );
    let meta = std::fs::metadata("/proc/self/ns/mnt").unwrap();
    let own_ns = format!("{}:{}", meta.dev(), meta.ino());
    let output = env
        .rimz()
        .args(["agents", "validate", "--json"])
        .env(Isolation::SCOPED_HOST_PATHS_ENV, "[]")
        .env("RIMZ_HOST_MNT_NS", &own_ns)
        .env_remove("RIMZ_HOST_RELAY")
        .bounded_output()
        .unwrap();
    let stdout = String::from_utf8_lossy(&output.stdout);
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(
        !stderr.contains("inside a scoped view"),
        "host process with matching RIMZ_HOST_MNT_NS must not read as a view: {stderr}"
    );
    let report: serde_json::Value = serde_json::from_str(&stdout).unwrap_or_else(|err| {
        panic!("validate JSON failed: {err}\nstdout={stdout}\nstderr={stderr}")
    });
    let errors = report["errors"].as_array().unwrap();
    assert!(
        errors.iter().any(|e| {
            e["message"]
                .as_str()
                .is_some_and(|m| m.contains("missing-host-skill"))
        }),
        "host process with matching RIMZ_HOST_MNT_NS must run full host skill checks: {report}"
    );
}

/// Rule 5 bullet 5: a subagent caller's prompt file under `/tmp` resolves to its parent's unit.
#[test]
#[cfg(target_os = "linux")]
fn scoped_subagent_prompt_file_under_tmp_resolves_to_parents_unit() {
    if !available() {
        return;
    }
    let env = Env::new();
    env.record(&env.project_root);
    enable(&env);
    env.install_agent_hooks("claude");
    crate::common::trust_claude_project(&env, &env.project_root);
    seed_bound_agent_row(&env, "parent-launch", "parent-agent");

    let shims = env.home_root.join("subagent-tmp-shims");
    let out_file = env.project_root.join("explain.json");
    let err_file = env.project_root.join("explain.err");
    let code_file = env.project_root.join("explain.code");
    crate::common::write_path_shim(
        &shims,
        "claude",
        r#"
if [ "$1" = --version ]; then echo 'claude 9.0.0'; exit 0; fi
printf 'Subagent brief.\n' > /tmp/brief.md
"$RIMZ_TEST_BIN" agents explain codex --system-prompt-file /tmp/brief.md --json > "$RIMZ_TEST_OUT" 2> "$RIMZ_TEST_ERR"
printf '%s' "$?" > "$RIMZ_TEST_CODE"
"#,
    );

    let mut request = ExecRequest::bare_launch(AgentKind::new_unchecked("claude"), Vec::new());
    request.subagent = true;
    request.identity.launch_id = Some("child-launch".into());
    request.identity.name = Some("child-worker".into());
    request.identity.params.parent_agent_kind = Some(AgentKind::new_unchecked("claude"));
    request.identity.params.parent_agent_id = Some("parent-launch".into());
    let mut command = env.rimz();
    command
        .args(exec_args(&env, &request))
        .env("RIMZ_TEST_BIN", env.rimz_bin())
        .env("RIMZ_TEST_OUT", &out_file)
        .env("RIMZ_TEST_ERR", &err_file)
        .env("RIMZ_TEST_CODE", &code_file)
        .env("PATH", path_with_front(&shims))
        .env(
            "SHELL",
            write_fake_login_shell(&env, "subagent-tmp-sh", &[]),
        );
    let output = command.bounded_output().unwrap();
    assert!(
        output.status.success(),
        "wrapper failed: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    let code = std::fs::read_to_string(&code_file).unwrap();
    let err = std::fs::read_to_string(&err_file).unwrap();
    assert_eq!(code, "0", "subagent explain failed: {err}");
    let report: serde_json::Value =
        serde_json::from_str(&std::fs::read_to_string(&out_file).unwrap()).unwrap();
    let parent_unit = env.store().paths().temp_unit_dir(Some("parent-agent"));
    assert_eq!(
        report["prompt"]["sources"][0]["path"],
        parent_unit
            .join("brief.md")
            .canonicalize()
            .unwrap()
            .to_str()
            .unwrap()
    );
}

/// Rule 5 bullet 6: the relay socket and both pins survive the park re-exec, and the socket
/// is unlinked when the wrapper exits.
#[test]
#[cfg(target_os = "linux")]
fn relay_socket_and_pins_survive_park_reexec_and_unlink_on_exit() {
    use std::io::Write as _;
    use std::os::unix::net::UnixListener;
    use std::time::{Duration, Instant};

    if !available() {
        return;
    }
    let env = Env::new();
    env.record(&env.project_root);
    enable(&env);
    env.install_agent_hooks("claude");
    crate::common::trust_claude_project(&env, &env.project_root);

    let shims = env.home_root.join("park-relay-shims");
    let pins_file = env.project_root.join("pins.txt");
    let ready = env.project_root.join("ready");
    let go = env.project_root.join("go");
    let explain_code = env.project_root.join("explain.code");
    let explain_err = env.project_root.join("explain.err");
    crate::common::write_path_shim(
        &shims,
        "claude",
        r#"
if [ "$1" = --version ]; then echo 'claude 9.0.0'; exit 0; fi
printf '%s\n%s\n' "${RIMZ_HOST_RELAY:-}" "${RIMZ_HOST_MNT_NS:-}" > "$RIMZ_TEST_PINS"
printf ready > "$RIMZ_TEST_READY"
while [ ! -f "$RIMZ_TEST_GO" ]; do /usr/bin/sleep 0.02; done
"$RIMZ_TEST_BIN" agents explain codex --json > /dev/null 2> "$RIMZ_TEST_EXPLAIN_ERR"
printf '%s' "$?" > "$RIMZ_TEST_EXPLAIN_CODE"
"#,
    );

    let barrier = env.runtime_paths().sock_dir.join("relay-park-handoff.sock");
    std::fs::create_dir_all(barrier.parent().unwrap()).unwrap();
    let listener = UnixListener::bind(&barrier).unwrap();
    listener.set_nonblocking(true).unwrap();

    let mut request = ExecRequest::bare_launch(AgentKind::new_unchecked("claude"), Vec::new());
    request.identity.name = Some("park-relay".into());
    let mut wrapper = env
        .rimz()
        .args(exec_args(&env, &request))
        .env("RIMZ_TEST_BIN", env.rimz_bin())
        .env("RIMZ_TEST_PINS", &pins_file)
        .env("RIMZ_TEST_READY", &ready)
        .env("RIMZ_TEST_GO", &go)
        .env("RIMZ_TEST_EXPLAIN_CODE", &explain_code)
        .env("RIMZ_TEST_EXPLAIN_ERR", &explain_err)
        .env("RIMZ_TEST_DRAINER_LEASE_HANDOVER", &barrier)
        .env("PATH", path_with_front(&shims))
        .env("SHELL", write_fake_login_shell(&env, "park-relay-sh", &[]))
        .spawn()
        .unwrap();

    // Wait for the parked image to reach the handover barrier (past re-exec).
    let deadline = Instant::now() + Duration::from_secs(10);
    let mut release = loop {
        if let Ok((stream, _)) = listener.accept() {
            break stream;
        }
        assert!(
            wrapper.try_wait().unwrap().is_none(),
            "wrapper exited before park handoff"
        );
        assert!(
            Instant::now() < deadline,
            "parked image never reached handover barrier"
        );
        std::thread::sleep(Duration::from_millis(5));
    };
    release.write_all(&[1]).unwrap();
    drop(release);

    while !ready.exists() {
        assert!(Instant::now() < deadline, "provider never became ready");
        std::thread::sleep(Duration::from_millis(10));
    }
    let pins = std::fs::read_to_string(&pins_file).unwrap();
    let mut lines = pins.lines();
    let relay_path = PathBuf::from(lines.next().unwrap_or_default());
    let host_ns = lines.next().unwrap_or_default().to_owned();
    assert!(
        !relay_path.as_os_str().is_empty() && relay_path.exists(),
        "RIMZ_HOST_RELAY must point to a live relay socket after park: {pins:?}"
    );
    assert!(
        !host_ns.is_empty(),
        "RIMZ_HOST_MNT_NS must be pinned in the view: {pins:?}"
    );

    // Let the provider invoke a forwarded command through the parked wrapper's relay.
    std::fs::write(&go, "go").unwrap();
    assert!(wrapper.wait().unwrap().success());
    let code = std::fs::read_to_string(&explain_code).unwrap();
    let err = std::fs::read_to_string(&explain_err).unwrap();
    assert_eq!(
        code, "0",
        "forwarded command through parked relay failed: {err}"
    );
    assert!(
        !relay_path.exists(),
        "relay socket must be unlinked after wrapper exits: {}",
        relay_path.display()
    );
}

#[test]
#[cfg(target_os = "linux")]
fn parked_wrapper_relay_survives_later_staging_past_build_grace() {
    use std::io::Write as _;
    use std::os::unix::net::UnixListener;
    use std::time::{Duration, Instant, SystemTime};

    if !available() {
        return;
    }
    let env = Env::new();
    let builds = crate::common::builds::RoomBuilds::new(&env);
    let first_id = rimz::build_id::of_file(&builds.first).unwrap();
    let second_id = rimz::build_id::of_file(&builds.second).unwrap();
    builds.record(&env, &builds.second);
    enable(&env);
    env.install_agent_hooks("claude");
    crate::common::trust_claude_project(&env, &env.project_root);

    let shims = env.home_root.join("swept-build-relay-shims");
    let ready = env.project_root.join("ready");
    let go = env.project_root.join("go");
    let explain_code = env.project_root.join("explain.code");
    let explain_err = env.project_root.join("explain.err");
    crate::common::write_path_shim(
        &shims,
        "claude",
        r#"
if [ "$1" = --version ]; then echo 'claude 9.0.0'; exit 0; fi
printf ready > "$RIMZ_TEST_READY"
while [ ! -f "$RIMZ_TEST_GO" ]; do /usr/bin/sleep 0.02; done
"$RIMZ_TEST_BIN" agents explain codex --json > /dev/null 2> "$RIMZ_TEST_EXPLAIN_ERR"
printf '%s' "$?" > "$RIMZ_TEST_EXPLAIN_CODE"
"#,
    );

    let barrier = env
        .runtime_paths()
        .sock_dir
        .join("swept-build-handoff.sock");
    std::fs::create_dir_all(barrier.parent().unwrap()).unwrap();
    let listener = UnixListener::bind(&barrier).unwrap();
    listener.set_nonblocking(true).unwrap();

    let mut request = ExecRequest::bare_launch(AgentKind::new_unchecked("claude"), Vec::new());
    request.identity.name = Some("park-relay".into());
    let mut wrapper = env
        .rimz_at(&builds.second)
        .args(exec_args(&env, &request))
        .env("RIMZ_TEST_BIN", &builds.first)
        .env("RIMZ_TEST_READY", &ready)
        .env("RIMZ_TEST_GO", &go)
        .env("RIMZ_TEST_EXPLAIN_CODE", &explain_code)
        .env("RIMZ_TEST_EXPLAIN_ERR", &explain_err)
        .env("RIMZ_TEST_DRAINER_LEASE_HANDOVER", &barrier)
        .env("PATH", path_with_front(&shims))
        .env("SHELL", write_fake_login_shell(&env, "swept-relay-sh", &[]))
        .spawn()
        .unwrap();

    // Wait for the parked wrapper to pass re-exec from its staged build.
    let deadline = Instant::now() + Duration::from_secs(10);
    let mut release = loop {
        if let Ok((stream, _)) = listener.accept() {
            break stream;
        }
        assert!(
            wrapper.try_wait().unwrap().is_none(),
            "wrapper exited before park handoff"
        );
        assert!(
            Instant::now() < deadline,
            "parked image never reached handover barrier"
        );
        std::thread::sleep(Duration::from_millis(5));
    };
    release.write_all(&[1]).unwrap();
    drop(release);

    while !ready.exists() {
        assert!(Instant::now() < deadline, "provider never became ready");
        std::thread::sleep(Duration::from_millis(10));
    }

    // Seed a live room so `rimz reload` moves the workspace record to `builds.first`
    // without sweeping live runtime claims, then stage again past the build grace.
    let workspace = env.resolve_workspace(&env.project_root);
    crate::common::room::seed_live_zellij_room(
        &env.runtime_paths(),
        &workspace.session_name,
        Vec::new(),
    );
    for (path, mut heartbeat) in
        rimz::wakeup::heartbeat::read_current_heartbeats(&env.runtime_paths().heartbeat_dir)
            .unwrap()
    {
        heartbeat.build = Some(first_id.clone());
        rimz::disk::atomic::write_temp_then_rename_cache(&path, &heartbeat).unwrap();
        crate::common::room::date_heartbeat_as_live(&path);
    }
    let run_reload = |label: &str| {
        let output = env
            .rimz_at(&builds.first)
            .arg("reload")
            .env("RIMZ_ZELLIJ_BIN", crate::common::zellij_trace_shim())
            .env(
                "RIMZ_TEST_ZELLIJ_LOG",
                env.project_root.join(format!("reload-{label}.trace")),
            )
            .env("RIMZ_TEST_ZELLIJ_LIST_SESSIONS", &workspace.session_name)
            .env(
                "RIMZ_TEST_ZELLIJ_LIST_PANES",
                crate::common::room::MATERIALIZED_ROOM_PANES,
            )
            .env("RIMZ_TEST_SKIP_STATS_RELOAD", "1")
            .bounded_output()
            .unwrap();
        assert!(
            output.status.success(),
            "reload ({label}) failed: stdout={} stderr={}",
            String::from_utf8_lossy(&output.stdout),
            String::from_utf8_lossy(&output.stderr),
        );
    };

    run_reload("move-record");
    let record = rimz::workspace::record::read(&env.store().paths().workspace_record).unwrap();
    assert_eq!(
        record.rimz_build.as_deref(),
        Some(first_id.as_str()),
        "workspace record must no longer name the wrapper's build {second_id}"
    );

    let wrapper_build_dir = builds.second.parent().unwrap();
    std::fs::File::open(wrapper_build_dir)
        .unwrap()
        .set_modified(SystemTime::now() - Duration::from_secs(120))
        .unwrap();
    run_reload("sweep-past-grace");

    // Let the provider invoke a forwarded command through the parked wrapper's relay.
    std::fs::write(&go, "go").unwrap();
    assert!(wrapper.wait().unwrap().success());
    let code = std::fs::read_to_string(&explain_code).unwrap();
    let err = std::fs::read_to_string(&explain_err).unwrap();
    assert_eq!(
        code, "0",
        "forwarded command through parked relay failed after later staging: {err}"
    );
    assert!(
        builds.second.is_file(),
        "wrapper's staged build must have survived while the wrapper ran: {}",
        builds.second.display()
    );

    // Once the wrapper has exited and been reaped, the next staging sweeps its build.
    run_reload("sweep-after-exit");
    assert!(
        !wrapper_build_dir.exists(),
        "staged build must be swept after the wrapper exits: {}",
        wrapper_build_dir.display()
    );
}

/// Rule 5 bullet 7: a process inside a view never starts the hook drainer.
#[test]
#[cfg(target_os = "linux")]
fn process_inside_view_never_starts_hook_drainer() {
    if !available() {
        return;
    }
    let env = Env::new();
    env.record(&env.project_root);
    let socket = env.runtime_paths().hook_drainer_socket_path();
    assert!(!socket.exists());

    // Seed a pending hook ingress frame and run `rimz gc` inside a real bwrap view.
    let store = env.store();
    let frame = rimz::store::ingress::HookIngress {
        soft_compact_claim: None,
        boot_id: rimz::proc::boot_id(),
        schema_version: "1".to_owned(),
        event_id: rimz::EventId::new(),
        ts: jiff::Timestamp::now(),
        source: AgentKind::new_unchecked("claude"),
        event: Some("Stop".to_owned()),
        payload: r#"{"session_id":"s1","hook_event_name":"Stop"}"#.to_owned(),
        cwd: env.project_root.clone(),
        hook_pid: std::process::id(),
        env: BTreeMap::new(),
    };
    let lock =
        rimz::disk::lock::SharedAppendLock::acquire(&store.paths().hook_ingress_lock).unwrap();
    rimz::store::ingress::append(store.paths(), &frame, &lock).unwrap();
    drop(lock);

    // Run `rimz hooks drain --once` (which calls `hook_drain::drain_through` -> `spawn`)
    // inside a real bwrap view; it must never start a drainer inside the view.
    let _output = std::process::Command::new("bwrap")
        .args(["--bind", "/", "/", "--dev-bind", "/dev", "/dev", "--"])
        .arg(env.rimz_bin())
        .args(["hooks", "drain", "--once", "--project-root"])
        .arg(&env.project_root)
        .current_dir(&env.project_root)
        .env("HOME", &env.home_root)
        .env("RIMZ_HOME", env.rimz_home())
        .env("RIMZ_AGENTS_HOME", env.rimz_home())
        .env("XDG_RUNTIME_DIR", &env.runtime_root)
        .envs(rimz::workspace::pin_env(
            &env.workspace_id,
            &env.project_root,
        ))
        .env(Isolation::SCOPED_HOST_PATHS_ENV, "[]")
        .env("RIMZ_TEST_HOOK_DRAIN_IDLE_MS", "2000")
        .env("RIMZ_TEST_HOOK_DRAIN_ONCE_WAIT_MS", "400")
        .env_remove("RIMZ_HOST_MNT_NS")
        .bounded_output()
        .unwrap();
    // Give any mistakenly spawned drainer a brief moment to bind its socket.
    std::thread::sleep(std::time::Duration::from_millis(150));
    assert!(
        !socket.exists(),
        "a process inside a view must never start the hook drainer"
    );
    assert!(
        rimz::disk::lock::WorkspaceLock::try_acquire(&env.runtime_paths().hook_drainer_lock())
            .unwrap()
            .is_some(),
        "hook drainer lock must remain free when nudged from inside a view"
    );
}

/// Finding 1: EOF after `ServerHello::Ok` reports that the host command ended without an
/// answer (CLI stderr + non-zero exit, MCP error), while EOF before `ServerHello` keeps
/// the restart refusal.
#[test]
#[cfg(target_os = "linux")]
fn host_relay_eof_after_hello_reports_ended_host_command() {
    use std::io::{BufRead as _, BufReader, Write as _};
    use std::os::unix::net::UnixListener;
    use std::process::Stdio;

    let env = Env::new();
    let sock_dir = env.runtime_paths().sock_dir.clone();
    std::fs::create_dir_all(&sock_dir).unwrap();

    // Helper: bind a mock relay that reads ClientHello, optionally sends ServerHello::Ok,
    // and then immediately closes the socket (simulating a host child killed mid-call).
    let spawn_mock_relay =
        |name: &str, send_hello: bool| -> (PathBuf, std::thread::JoinHandle<()>) {
            let path = sock_dir.join(name);
            let _ = std::fs::remove_file(&path);
            let listener = UnixListener::bind(&path).unwrap();
            let handle = std::thread::spawn(move || {
                for _ in 0..2 {
                    let Ok((stream, _)) = listener.accept() else {
                        break;
                    };
                    let mut reader = BufReader::new(stream.try_clone().unwrap());
                    let mut line = String::new();
                    let _ = reader.read_line(&mut line);
                    if send_hello {
                        let mut writer = stream;
                        let hello = rimz::sandbox::relay::ServerHello {
                            v: rimz::sandbox::relay::CLIENT_PROTOCOL_VERSION,
                            status: rimz::sandbox::relay::HelloStatus::Ok,
                        };
                        let _ = writeln!(writer, "{}", serde_json::to_string(&hello).unwrap());
                        let _ = writer.flush();
                    }
                }
            });
            (path, handle)
        };

    let call_mcp = |relay_sock: &Path| -> serde_json::Value {
        let mut mcp_child = env
            .rimz()
            .args(["mcp", "serve"])
            .env(Isolation::SCOPED_HOST_PATHS_ENV, "[]")
            .env("RIMZ_HOST_MNT_NS", "0:0")
            .env("RIMZ_HOST_RELAY", relay_sock)
            .env("RIMZ_AGENT_NAME", "scout")
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .unwrap();
        let mut stdin = mcp_child.stdin.take().unwrap();
        let mut stdout = BufReader::new(mcp_child.stdout.take().unwrap());
        writeln!(
            stdin,
            r#"{{"jsonrpc":"2.0","id":1,"method":"initialize","params":{{"protocolVersion":"2025-03-26","capabilities":{{}},"clientInfo":{{"name":"test","version":"1"}}}}}}"#
        )
        .unwrap();
        writeln!(
            stdin,
            r#"{{"jsonrpc":"2.0","method":"notifications/initialized"}}"#
        )
        .unwrap();
        writeln!(
            stdin,
            r#"{{"jsonrpc":"2.0","id":2,"method":"tools/call","params":{{"name":"agent","arguments":{{"profile":"claude","prompt":"hi"}}}}}}"#
        )
        .unwrap();
        stdin.flush().unwrap();

        let mut seen = Vec::new();
        let resp = loop {
            let mut line = String::new();
            let n = stdout.read_line(&mut line).unwrap();
            assert!(
                n > 0,
                "MCP server exited before answering id=2; saw {seen:?}"
            );
            if let Ok(val) = serde_json::from_str::<serde_json::Value>(line.trim()) {
                if val.get("id") == Some(&serde_json::json!(2)) {
                    break val;
                }
                seen.push(val);
            }
        };
        drop(stdin);
        let _ = mcp_child.wait();
        resp
    };

    // Case A: EOF after ServerHello::Ok.
    let (after_sock, after_thread) = spawn_mock_relay("mock-eof-after.sock", true);
    let cli_out = env
        .rimz()
        .args(["agents", "explain", "claude"])
        .env(Isolation::SCOPED_HOST_PATHS_ENV, "[]")
        .env("RIMZ_HOST_MNT_NS", "0:0")
        .env("RIMZ_HOST_RELAY", &after_sock)
        .env("RIMZ_AGENT_NAME", "scout")
        .bounded_output()
        .unwrap();
    assert!(
        !cli_out.status.success(),
        "CLI must exit non-zero on mid-call EOF"
    );
    let cli_err = String::from_utf8_lossy(&cli_out.stderr);
    assert!(
        cli_err.contains("ended without an answer"),
        "CLI stderr must report ended host command on post-hello EOF, got: {cli_err:?}"
    );
    assert!(
        !cli_err.contains("rimz agents restart"),
        "post-hello EOF must not ask for a restart: {cli_err:?}"
    );

    let call_resp = call_mcp(&after_sock);
    let resp_text = call_resp.to_string();
    assert!(
        resp_text.contains("ended without an answer"),
        "MCP post-hello EOF must report ended host command, got: {resp_text}"
    );
    assert!(
        !resp_text.contains("rimz agents restart"),
        "MCP post-hello EOF must not ask for a restart, got: {resp_text}"
    );
    after_thread.join().unwrap();

    // Case B: EOF before ServerHello keeps the restart refusal.
    let (before_sock, before_thread) = spawn_mock_relay("mock-eof-before.sock", false);
    let cli_before = env
        .rimz()
        .args(["agents", "explain", "claude"])
        .env(Isolation::SCOPED_HOST_PATHS_ENV, "[]")
        .env("RIMZ_HOST_MNT_NS", "0:0")
        .env("RIMZ_HOST_RELAY", &before_sock)
        .env("RIMZ_AGENT_NAME", "scout")
        .bounded_output()
        .unwrap();
    assert!(!cli_before.status.success());
    let cli_before_err = String::from_utf8_lossy(&cli_before.stderr);
    let host_changed = "RimZ on the host changed since this agent (@scout) started";
    assert!(
        cli_before_err.contains(host_changed)
            && cli_before_err.contains("rimz agents restart @scout"),
        "pre-hello EOF must keep restart refusal, got: {cli_before_err:?}"
    );

    let before_resp = call_mcp(&before_sock).to_string();
    assert!(
        before_resp.contains(host_changed) && before_resp.contains("rimz agents restart @scout"),
        "MCP pre-hello EOF must keep restart refusal, got: {before_resp}"
    );
    before_thread.join().unwrap();
}

/// Finding 2: `agents host-relay` must not send SIGHUP to the child's process group after
/// the host command has already exited (neither in `serve_cli` nor in `serve_mcp`).
#[test]
#[cfg(target_os = "linux")]
fn host_relay_does_not_sighup_process_group_after_command_exits() {
    use std::ffi::OsString;
    use std::io::{BufRead as _, BufReader, Write as _};
    use std::os::fd::OwnedFd;
    use std::os::unix::net::UnixStream;
    use std::process::Stdio;
    use std::time::{Duration, Instant};

    let env = Env::new();
    let wrapper_ctx = rimz::sandbox::relay::WrapperContext {
        v: rimz::sandbox::relay::WRAPPER_EDGE_VERSION,
        caller_view: rimz::sandbox::CallerView {
            temp_unit_dir: None,
            host_bound_paths: Vec::new(),
        },
        wrapper_temp_env: BTreeMap::new(),
        wrapper_identity_env: BTreeMap::new(),
        agent_handle: Some("scout".to_owned()),
    };
    let context_json = serde_json::to_string(&wrapper_ctx).unwrap();

    for mode in ["cli", "mcp"] {
        let shim_dir = env.home_root.join(format!("hup-shim-{mode}"));
        let pid_file = env.project_root.join(format!("survivor-{mode}.pid"));
        let hup_file = env.project_root.join(format!("survivor-{mode}.hup"));
        let ready_file = env.project_root.join(format!("survivor-{mode}.ready"));
        let body = if mode == "cli" {
            r#"
(
  trap 'printf SIGHUP > "$RIMZ_TEST_HUP"; exit 0' HUP
  if [ "${1:-}" = "--host-relay-fd" ] && [ -n "${2:-}" ]; then eval "exec $2>&-"; fi
  printf ready > "$RIMZ_TEST_READY"
  sleep 30
) </dev/null >/dev/null 2>&1 &
printf '%s' "$!" > "$RIMZ_TEST_PID"
while [ ! -f "$RIMZ_TEST_READY" ]; do sleep 0.01; done
exit 0
"#
        } else {
            r#"
(
  trap 'printf SIGHUP > "$RIMZ_TEST_HUP"; exit 0' HUP
  printf ready > "$RIMZ_TEST_READY"
  sleep 30
) </dev/null >/dev/null 2>&1 &
printf '%s' "$!" > "$RIMZ_TEST_PID"
while [ ! -f "$RIMZ_TEST_READY" ]; do sleep 0.01; done
printf '{"kind":"text","text":"ok"}\n'
exit 0
"#
        };
        crate::common::write_path_shim(&shim_dir, "fake-rimz", body);
        let fake_rimz = shim_dir.join("fake-rimz");

        let (mut client, server) = UnixStream::pair().unwrap();
        let mut relay = env
            .rimz()
            .args([
                "agents",
                "host-relay",
                "--version",
                &rimz::sandbox::relay::WRAPPER_EDGE_VERSION.to_string(),
                "--context",
                &context_json,
            ])
            .env("RIMZ_BIN", &fake_rimz)
            .stdin(Stdio::from(OwnedFd::from(server)))
            .stdout(Stdio::null())
            .stderr(Stdio::piped())
            .spawn()
            .unwrap();

        let client_env = vec![
            (
                OsString::from("PATH"),
                std::env::var_os("PATH").unwrap_or_default(),
            ),
            (
                OsString::from("RIMZ_TEST_PID"),
                pid_file.as_os_str().to_owned(),
            ),
            (
                OsString::from("RIMZ_TEST_HUP"),
                hup_file.as_os_str().to_owned(),
            ),
            (
                OsString::from("RIMZ_TEST_READY"),
                ready_file.as_os_str().to_owned(),
            ),
        ];
        let request = if mode == "cli" {
            rimz::sandbox::relay::ClientRequest::Cli {
                argv: vec![
                    OsString::from("rimz"),
                    OsString::from("agents"),
                    OsString::from("validate"),
                ],
                cwd: env.project_root.clone(),
                env: client_env,
                ignore_hangup: false,
            }
        } else {
            rimz::sandbox::relay::ClientRequest::Mcp {
                tool: "message".to_owned(),
                arguments: serde_json::json!({"to": "@nobody", "message": "hi"}),
                start_dir: env.project_root.clone(),
                pinned_room: None,
                cwd: env.project_root.clone(),
                env: client_env,
                ignore_hangup: false,
            }
        };
        let hello = rimz::sandbox::relay::ClientHello {
            v: rimz::sandbox::relay::CLIENT_PROTOCOL_VERSION,
            request,
        };
        writeln!(client, "{}", serde_json::to_string(&hello).unwrap()).unwrap();
        client.flush().unwrap();

        let mut reader = BufReader::new(client.try_clone().unwrap());
        let mut line = String::new();
        reader.read_line(&mut line).unwrap();
        let server_hello: rimz::sandbox::relay::ServerHello =
            serde_json::from_str(line.trim()).unwrap();
        assert_eq!(server_hello.status, rimz::sandbox::relay::HelloStatus::Ok);

        loop {
            line.clear();
            let n = reader.read_line(&mut line).unwrap();
            assert!(n > 0, "{mode}: relay closed before final frame");
            let frame: rimz::sandbox::relay::ServerFrame =
                serde_json::from_str(line.trim()).unwrap();
            if matches!(
                frame,
                rimz::sandbox::relay::ServerFrame::Exit { .. }
                    | rimz::sandbox::relay::ServerFrame::McpAnswer { .. }
            ) {
                break;
            }
        }
        // Close the client socket on normal completion, as forward_cli/forward_mcp do.
        drop(reader);
        drop(client);
        let status = relay.wait().unwrap();
        assert!(status.success(), "{mode}: host-relay failed: {status}");

        // Wait briefly so any stray SIGHUP from the reader thread has time to be handled.
        let deadline = Instant::now() + Duration::from_millis(200);
        while !hup_file.exists() && Instant::now() < deadline {
            std::thread::sleep(Duration::from_millis(10));
        }

        let survivor_pid: i32 = std::fs::read_to_string(&pid_file)
            .unwrap()
            .trim()
            .parse()
            .unwrap();
        let got_hup = hup_file.exists();
        // Always clean up the survivor process before asserting.
        let _ = nix::sys::signal::kill(
            nix::unistd::Pid::from_raw(survivor_pid),
            nix::sys::signal::Signal::SIGKILL,
        );
        assert!(
            !got_hup,
            "{mode}: host-relay sent SIGHUP to process group after command exited"
        );
    }
}

/// Finding 3: `agents host-relay` enforces the closed Contract 6 forward table on the host
/// side, refusing non-forwarded CLI commands and non-forwarded MCP tools without running them.
#[test]
#[cfg(target_os = "linux")]
fn host_relay_refuses_non_forwarded_cli_and_mcp_requests() {
    use std::ffi::OsString;
    use std::io::{BufRead as _, BufReader, Write as _};
    use std::os::fd::OwnedFd;
    use std::os::unix::net::UnixStream;
    use std::process::Stdio;

    let env = Env::new();
    let canary_dir = env.home_root.join("closed-table-canary");
    let canary_file = env.project_root.join("canary.ran");
    crate::common::write_path_shim(
        &canary_dir,
        "fake-rimz",
        "printf 'RAN %s\\n' \"$*\" >> \"$RIMZ_TEST_CANARY\"\nexit 0\n",
    );
    let fake_rimz = canary_dir.join("fake-rimz");

    let wrapper_ctx = rimz::sandbox::relay::WrapperContext {
        v: rimz::sandbox::relay::WRAPPER_EDGE_VERSION,
        caller_view: rimz::sandbox::CallerView {
            temp_unit_dir: None,
            host_bound_paths: Vec::new(),
        },
        wrapper_temp_env: BTreeMap::new(),
        wrapper_identity_env: BTreeMap::new(),
        agent_handle: Some("scout".to_owned()),
    };
    let context_json = serde_json::to_string(&wrapper_ctx).unwrap();

    let send_hello =
        |request: rimz::sandbox::relay::ClientRequest| -> Vec<rimz::sandbox::relay::ServerFrame> {
            let (mut client, server) = UnixStream::pair().unwrap();
            let mut relay = env
                .rimz()
                .args([
                    "agents",
                    "host-relay",
                    "--version",
                    &rimz::sandbox::relay::WRAPPER_EDGE_VERSION.to_string(),
                    "--context",
                    &context_json,
                ])
                .env("RIMZ_BIN", &fake_rimz)
                .stdin(Stdio::from(OwnedFd::from(server)))
                .stdout(Stdio::null())
                .stderr(Stdio::piped())
                .spawn()
                .unwrap();

            let hello = rimz::sandbox::relay::ClientHello {
                v: rimz::sandbox::relay::CLIENT_PROTOCOL_VERSION,
                request,
            };
            writeln!(client, "{}", serde_json::to_string(&hello).unwrap()).unwrap();
            client.flush().unwrap();

            let mut reader = BufReader::new(client.try_clone().unwrap());
            let mut line = String::new();
            reader.read_line(&mut line).unwrap();
            let server_hello: rimz::sandbox::relay::ServerHello =
                serde_json::from_str(line.trim()).unwrap();
            assert_eq!(server_hello.status, rimz::sandbox::relay::HelloStatus::Ok);

            let mut frames = Vec::new();
            loop {
                line.clear();
                if reader.read_line(&mut line).unwrap() == 0 {
                    break;
                }
                frames.push(serde_json::from_str(line.trim()).unwrap());
            }
            drop(reader);
            drop(client);
            assert!(relay.wait().unwrap().success());
            frames
        };

    let base_env = vec![(
        OsString::from("RIMZ_TEST_CANARY"),
        canary_file.as_os_str().to_owned(),
    )];

    // Non-forwarded CLI commands must be refused without executing the child.
    for (argv, expected_name) in [
        (vec!["rimz", "config", "set", "foo", "bar"], "config"),
        (vec!["rimz", "worktree", "remove", "lane"], "worktree"),
        (vec!["rimz", "ping"], "ping"),
    ] {
        let frames = send_hello(rimz::sandbox::relay::ClientRequest::Cli {
            argv: argv.into_iter().map(OsString::from).collect(),
            cwd: env.project_root.clone(),
            env: base_env.clone(),
            ignore_hangup: false,
        });
        let error_msg = frames.iter().find_map(|frame| match frame {
            rimz::sandbox::relay::ServerFrame::Error { message } => Some(message.as_str()),
            _ => None,
        });
        assert!(
            error_msg
                .is_some_and(|msg| msg.contains(expected_name) && msg.contains("not forwarded")),
            "expected refusal naming `{expected_name}` for CLI request, got frames: {frames:?}"
        );
        assert!(
            !canary_file.exists(),
            "non-forwarded CLI command `{expected_name}` must never run on host"
        );
    }

    // Non-forwarded MCP tools must be refused without executing the runner.
    for tool in ["shell", "lsp", "notes"] {
        let frames = send_hello(rimz::sandbox::relay::ClientRequest::Mcp {
            tool: tool.to_owned(),
            arguments: serde_json::json!({}),
            start_dir: env.project_root.clone(),
            pinned_room: None,
            cwd: env.project_root.clone(),
            env: base_env.clone(),
            ignore_hangup: false,
        });
        let refusal = frames.iter().find_map(|frame| match frame {
            rimz::sandbox::relay::ServerFrame::McpAnswer {
                answer: rimz::sandbox::relay::McpAnswerWire::Failure { error, .. },
            } => Some(error.as_str()),
            rimz::sandbox::relay::ServerFrame::Error { message } => Some(message.as_str()),
            _ => None,
        });
        assert!(
            refusal.is_some_and(|msg| msg.contains(tool) && msg.contains("not forwarded")),
            "expected refusal naming `{tool}` for MCP request, got frames: {frames:?}"
        );
        assert!(
            !canary_file.exists(),
            "non-forwarded MCP tool `{tool}` must never run on host"
        );
    }
}

/// B2: `agents host-relay` must unblock SIGHUP/SIGTERM/SIGINT inherited from a parked wrapper's
/// accept thread so client `Interrupt` actually stops a running forwarded command.
#[test]
#[cfg(target_os = "linux")]
fn host_relay_unblocks_cleanup_signals_so_client_sigint_stops_command() {
    use std::ffi::OsString;
    use std::io::{BufRead as _, BufReader, Write as _};
    use std::os::fd::OwnedFd;
    use std::os::unix::net::UnixStream;
    use std::process::Stdio;
    use std::time::Duration;

    let env = Env::new();
    let shim_dir = env.home_root.join("sigint-shim");
    crate::common::write_path_shim(
        &shim_dir,
        "fake-rimz",
        "printf 'ready\\n'\nexec /usr/bin/sleep 30\n",
    );
    let fake_rimz = shim_dir.join("fake-rimz");

    let wrapper_ctx = rimz::sandbox::relay::WrapperContext {
        v: rimz::sandbox::relay::WRAPPER_EDGE_VERSION,
        caller_view: rimz::sandbox::CallerView {
            temp_unit_dir: None,
            host_bound_paths: Vec::new(),
        },
        wrapper_temp_env: BTreeMap::new(),
        wrapper_identity_env: BTreeMap::new(),
        agent_handle: Some("scout".to_owned()),
    };
    let context_json = serde_json::to_string(&wrapper_ctx).unwrap();
    let (mut client, server) = UnixStream::pair().unwrap();

    // Block SIGHUP/SIGTERM/SIGINT around spawn, reproducing the parked wrapper's accept thread.
    let mut relay = {
        let _mask = rimz::child_process::CleanupSignalMask::block().unwrap();
        env.rimz()
            .args([
                "agents",
                "host-relay",
                "--version",
                &rimz::sandbox::relay::WRAPPER_EDGE_VERSION.to_string(),
                "--context",
                &context_json,
            ])
            .env("RIMZ_BIN", &fake_rimz)
            .stdin(Stdio::from(OwnedFd::from(server)))
            .stdout(Stdio::null())
            .stderr(Stdio::piped())
            .spawn()
            .unwrap()
    };

    let hello = rimz::sandbox::relay::ClientHello {
        v: rimz::sandbox::relay::CLIENT_PROTOCOL_VERSION,
        request: rimz::sandbox::relay::ClientRequest::Cli {
            argv: vec![
                OsString::from("rimz"),
                OsString::from("agents"),
                OsString::from("validate"),
            ],
            cwd: env.project_root.clone(),
            env: vec![(
                OsString::from("PATH"),
                std::env::var_os("PATH").unwrap_or_default(),
            )],
            ignore_hangup: false,
        },
    };
    writeln!(client, "{}", serde_json::to_string(&hello).unwrap()).unwrap();
    client.flush().unwrap();

    let read_stream = client.try_clone().unwrap();
    read_stream
        .set_read_timeout(Some(Duration::from_secs(3)))
        .unwrap();
    let mut reader = BufReader::new(read_stream);
    let mut line = String::new();
    reader.read_line(&mut line).unwrap();
    let server_hello: rimz::sandbox::relay::ServerHello =
        serde_json::from_str(line.trim()).unwrap();
    assert_eq!(server_hello.status, rimz::sandbox::relay::HelloStatus::Ok);

    // Wait for child to print "ready" before interrupting.
    loop {
        line.clear();
        let n = reader.read_line(&mut line).unwrap();
        assert!(n > 0, "relay closed before child became ready");
        let frame: rimz::sandbox::relay::ServerFrame = serde_json::from_str(line.trim()).unwrap();
        if let rimz::sandbox::relay::ServerFrame::Stdout { data } = frame
            && String::from_utf8_lossy(&data).contains("ready")
        {
            break;
        }
    }

    writeln!(
        client,
        "{}",
        serde_json::to_string(&rimz::sandbox::relay::ClientFrame::Interrupt).unwrap()
    )
    .unwrap();
    client.flush().unwrap();

    let exit_code = loop {
        line.clear();
        match reader.read_line(&mut line) {
            Ok(0) => {
                let _ = relay.kill();
                let _ = relay.wait();
                panic!("relay closed without sending Exit after Interrupt");
            }
            Ok(_) => {
                let frame: rimz::sandbox::relay::ServerFrame =
                    serde_json::from_str(line.trim()).unwrap();
                if let rimz::sandbox::relay::ServerFrame::Exit { code } = frame {
                    break code;
                }
            }
            Err(err) => {
                let _ = relay.kill();
                let _ = relay.wait();
                panic!("host command ignored client SIGINT (likely still blocked): {err}");
            }
        }
    };
    drop(reader);
    drop(client);
    assert!(relay.wait().unwrap().success());
    assert_eq!(
        exit_code,
        128 + nix::sys::signal::Signal::SIGINT as i32,
        "expected SIGINT exit code 130, got {exit_code}"
    );
}

/// B3: Once the client disconnects on a hangup-immune command (`ignore_hangup: true`), `serve_cli`
/// stops sending frames but keeps draining child stdout and stderr to EOF so the command finishes
/// without EPIPE.
#[test]
#[cfg(target_os = "linux")]
fn host_relay_hangup_immune_command_completes_after_client_disconnect() {
    use std::ffi::OsString;
    use std::io::{BufRead as _, BufReader, Write as _};
    use std::os::fd::OwnedFd;
    use std::os::unix::net::UnixStream;
    use std::process::Stdio;
    use std::time::Duration;

    let env = Env::new();
    let shim_dir = env.home_root.join("epipe-shim");
    let go_file = env.project_root.join("go");
    let done_file = env.project_root.join("done");
    crate::common::write_path_shim(
        &shim_dir,
        "fake-rimz",
        r#"
set -e
printf 'started\n'
while [ ! -f "$RIMZ_TEST_GO" ]; do /usr/bin/sleep 0.01; done
# Write 256 KiB (> 64 KiB Linux pipe buffer) to both stdout and stderr.
dd if=/dev/zero bs=4096 count=64 2>/dev/null | tr '\0' 'a'
dd if=/dev/zero bs=4096 count=64 2>/dev/null | tr '\0' 'b' >&2
printf 'ok' > "$RIMZ_TEST_DONE"
"#,
    );
    let fake_rimz = shim_dir.join("fake-rimz");

    let wrapper_ctx = rimz::sandbox::relay::WrapperContext {
        v: rimz::sandbox::relay::WRAPPER_EDGE_VERSION,
        caller_view: rimz::sandbox::CallerView {
            temp_unit_dir: None,
            host_bound_paths: Vec::new(),
        },
        wrapper_temp_env: BTreeMap::new(),
        wrapper_identity_env: BTreeMap::new(),
        agent_handle: Some("scout".to_owned()),
    };
    let context_json = serde_json::to_string(&wrapper_ctx).unwrap();
    let (mut client, server) = UnixStream::pair().unwrap();

    let mut relay = env
        .rimz()
        .args([
            "agents",
            "host-relay",
            "--version",
            &rimz::sandbox::relay::WRAPPER_EDGE_VERSION.to_string(),
            "--context",
            &context_json,
        ])
        .env("RIMZ_BIN", &fake_rimz)
        .stdin(Stdio::from(OwnedFd::from(server)))
        .stdout(Stdio::null())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();

    let hello = rimz::sandbox::relay::ClientHello {
        v: rimz::sandbox::relay::CLIENT_PROTOCOL_VERSION,
        request: rimz::sandbox::relay::ClientRequest::Cli {
            argv: vec![
                OsString::from("rimz"),
                OsString::from("agents"),
                OsString::from("restart"),
                OsString::from("@dummy"),
            ],
            cwd: env.project_root.clone(),
            env: vec![
                (
                    OsString::from("PATH"),
                    std::env::var_os("PATH").unwrap_or_default(),
                ),
                (
                    OsString::from("RIMZ_TEST_GO"),
                    go_file.as_os_str().to_owned(),
                ),
                (
                    OsString::from("RIMZ_TEST_DONE"),
                    done_file.as_os_str().to_owned(),
                ),
            ],
            ignore_hangup: true,
        },
    };
    writeln!(client, "{}", serde_json::to_string(&hello).unwrap()).unwrap();
    client.flush().unwrap();

    let read_stream = client.try_clone().unwrap();
    read_stream
        .set_read_timeout(Some(Duration::from_secs(5)))
        .unwrap();
    let mut reader = BufReader::new(read_stream);
    let mut line = String::new();
    reader.read_line(&mut line).unwrap();
    let server_hello: rimz::sandbox::relay::ServerHello =
        serde_json::from_str(line.trim()).unwrap();
    assert_eq!(server_hello.status, rimz::sandbox::relay::HelloStatus::Ok);

    loop {
        line.clear();
        let n = reader.read_line(&mut line).unwrap();
        assert!(n > 0, "relay closed before started");
        let frame: rimz::sandbox::relay::ServerFrame = serde_json::from_str(line.trim()).unwrap();
        if let rimz::sandbox::relay::ServerFrame::Stdout { data } = frame
            && String::from_utf8_lossy(&data).contains("started")
        {
            break;
        }
    }

    // Disconnect client mid-run, simulating self-restart closing its own pane.
    drop(reader);
    drop(client);
    std::fs::write(&go_file, "go").unwrap();

    let status = relay.wait().unwrap();
    assert!(status.success(), "host-relay failed: {status}");
    assert_eq!(
        std::fs::read_to_string(&done_file).ok().as_deref(),
        Some("ok"),
        "hangup-immune host command aborted (likely EPIPE) instead of completing"
    );
}

/// B4 + D2: Forwarded host commands must inherit no extra socket fd beyond `--host-relay-fd`,
/// and while `DrainerLease::handover` pauses before `acquire`, the parked wrapper's relay listener
/// must already accept connections and spawn `agents host-relay` without leaking the inherited
/// lease fd or any other wrapper socket.
#[test]
#[cfg(target_os = "linux")]
fn host_relay_forwarded_command_inherits_no_extra_sockets_or_lease_fds() {
    use std::ffi::OsString;
    use std::io::{BufRead as _, BufReader, Write as _};
    use std::os::fd::OwnedFd;
    use std::os::unix::net::{UnixListener, UnixStream};
    use std::process::Stdio;
    use std::time::{Duration, Instant};

    // Part 1: forwarded command spawned by `agents host-relay` sees only `--host-relay-fd` as a
    // socket.
    let env = Env::new();
    let shim_dir = env.home_root.join("fd-audit-shim");
    crate::common::write_path_shim(
        &shim_dir,
        "fake-rimz",
        r#"
host_fd=""
if [ "${1:-}" = "--host-relay-fd" ]; then host_fd="$2"; fi
printf 'HOST_FD=%s\n' "$host_fd"
for entry in /proc/$$/fd/*; do
  fd="${entry##*/}"
  target="$(readlink "$entry" 2>/dev/null || true)"
  case "$target" in
    socket:*) printf 'SOCK=%s\n' "$fd" ;;
  esac
done
"#,
    );
    let fake_rimz = shim_dir.join("fake-rimz");

    let wrapper_ctx = rimz::sandbox::relay::WrapperContext {
        v: rimz::sandbox::relay::WRAPPER_EDGE_VERSION,
        caller_view: rimz::sandbox::CallerView {
            temp_unit_dir: None,
            host_bound_paths: Vec::new(),
        },
        wrapper_temp_env: BTreeMap::new(),
        wrapper_identity_env: BTreeMap::new(),
        agent_handle: Some("scout".to_owned()),
    };
    let context_json = serde_json::to_string(&wrapper_ctx).unwrap();
    let (mut client, server) = UnixStream::pair().unwrap();

    let mut relay = env
        .rimz()
        .args([
            "agents",
            "host-relay",
            "--version",
            &rimz::sandbox::relay::WRAPPER_EDGE_VERSION.to_string(),
            "--context",
            &context_json,
        ])
        .env("RIMZ_BIN", &fake_rimz)
        .stdin(Stdio::from(OwnedFd::from(server)))
        .stdout(Stdio::null())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();

    let hello = rimz::sandbox::relay::ClientHello {
        v: rimz::sandbox::relay::CLIENT_PROTOCOL_VERSION,
        request: rimz::sandbox::relay::ClientRequest::Cli {
            argv: vec![
                OsString::from("rimz"),
                OsString::from("agents"),
                OsString::from("validate"),
            ],
            cwd: env.project_root.clone(),
            env: vec![(
                OsString::from("PATH"),
                std::env::var_os("PATH").unwrap_or_default(),
            )],
            ignore_hangup: false,
        },
    };
    writeln!(client, "{}", serde_json::to_string(&hello).unwrap()).unwrap();
    client.flush().unwrap();

    let mut reader = BufReader::new(client.try_clone().unwrap());
    let mut line = String::new();
    reader.read_line(&mut line).unwrap();
    let server_hello: rimz::sandbox::relay::ServerHello =
        serde_json::from_str(line.trim()).unwrap();
    assert_eq!(server_hello.status, rimz::sandbox::relay::HelloStatus::Ok);

    let mut stdout_text = String::new();
    loop {
        line.clear();
        let n = reader.read_line(&mut line).unwrap();
        assert!(n > 0, "relay closed before Exit");
        let frame: rimz::sandbox::relay::ServerFrame = serde_json::from_str(line.trim()).unwrap();
        match frame {
            rimz::sandbox::relay::ServerFrame::Stdout { data } => {
                stdout_text.push_str(&String::from_utf8_lossy(&data));
            }
            rimz::sandbox::relay::ServerFrame::Exit { code } => {
                assert_eq!(code, 0, "fd audit shim failed: {stdout_text}");
                break;
            }
            _ => {}
        }
    }
    drop(reader);
    drop(client);
    assert!(relay.wait().unwrap().success());

    let mut advertised_fd = None;
    let mut socket_fds = Vec::new();
    for out_line in stdout_text.lines() {
        if let Some(fd) = out_line.strip_prefix("HOST_FD=") {
            advertised_fd = Some(fd.to_owned());
        } else if let Some(fd) = out_line.strip_prefix("SOCK=") {
            socket_fds.push(fd.to_owned());
        }
    }
    let advertised_fd = advertised_fd.expect("missing HOST_FD line");
    assert_eq!(
        socket_fds,
        vec![advertised_fd],
        "forwarded command inherited extra socket fd(s): {stdout_text}"
    );

    // Part 2: while DrainerLease::handover pauses at its barrier (still holding the inherited
    // lease open), the relay listener must already accept connections and answer ServerHello, and
    // the spawned `agents host-relay` child must inherit none of the wrapper's socket fds (no
    // drainer lease fd, no listener fd, no bind-guard socket).
    if !available() {
        return;
    }
    let park_env = Env::new();
    park_env.record(&park_env.project_root);
    enable(&park_env);
    park_env.install_agent_hooks("claude");
    crate::common::trust_claude_project(&park_env, &park_env.project_root);

    let shims = park_env.home_root.join("park-fd-shims");
    let pins_file = park_env.project_root.join("pins.txt");
    let ready = park_env.project_root.join("ready");
    let go = park_env.project_root.join("go");
    crate::common::write_path_shim(
        &shims,
        "claude",
        r#"
if [ "$1" = --version ]; then echo 'claude 9.0.0'; exit 0; fi
printf '%s\n' "${RIMZ_HOST_RELAY:-}" > "$RIMZ_TEST_PINS"
printf ready > "$RIMZ_TEST_READY"
while [ ! -f "$RIMZ_TEST_GO" ]; do /usr/bin/sleep 0.02; done
"#,
    );

    let barrier = park_env
        .runtime_paths()
        .sock_dir
        .join("relay-lease-order.sock");
    std::fs::create_dir_all(barrier.parent().unwrap()).unwrap();
    let listener = UnixListener::bind(&barrier).unwrap();
    listener.set_nonblocking(true).unwrap();

    let mut request = ExecRequest::bare_launch(AgentKind::new_unchecked("claude"), Vec::new());
    request.identity.name = Some("park-lease".into());
    let mut wrapper = park_env
        .rimz()
        .args(exec_args(&park_env, &request))
        .env("RIMZ_TEST_PINS", &pins_file)
        .env("RIMZ_TEST_READY", &ready)
        .env("RIMZ_TEST_GO", &go)
        .env("RIMZ_TEST_DRAINER_LEASE_HANDOVER", &barrier)
        .env("PATH", path_with_front(&shims))
        .env(
            "SHELL",
            write_fake_login_shell(&park_env, "park-lease-sh", &[]),
        )
        .spawn()
        .unwrap();

    let deadline = Instant::now() + Duration::from_secs(10);
    let mut release = loop {
        if let Ok((stream, _)) = listener.accept() {
            break stream;
        }
        assert!(wrapper.try_wait().unwrap().is_none());
        assert!(
            Instant::now() < deadline,
            "never hit lease handover barrier"
        );
        std::thread::sleep(Duration::from_millis(5));
    };
    while !ready.exists() {
        assert!(Instant::now() < deadline, "provider never wrote pins");
        std::thread::sleep(Duration::from_millis(10));
    }
    let relay_path = PathBuf::from(std::fs::read_to_string(&pins_file).unwrap().trim());

    let read_socket_targets = |pid: u32| -> std::collections::BTreeSet<String> {
        let Ok(entries) = std::fs::read_dir(format!("/proc/{pid}/fd")) else {
            return std::collections::BTreeSet::new();
        };
        entries
            .flatten()
            .filter_map(|entry| std::fs::read_link(entry.path()).ok())
            .map(|target| target.to_string_lossy().into_owned())
            .filter(|target| target.starts_with("socket:["))
            .collect()
    };
    let wrapper_sockets = read_socket_targets(wrapper.id());

    // Connect while the parked wrapper is still paused inside DrainerLease::handover, before
    // sending ClientHello so `agents host-relay` stays paused waiting to read it while we inspect
    // `/proc/<pid>/fd`.
    let mut probe = UnixStream::connect(&relay_path).unwrap();
    let accept_deadline = Instant::now() + Duration::from_secs(3);
    let host_relay_pid = loop {
        let found = rimz::proc::children(wrapper.id()).into_iter().find(|&pid| {
            rimz::proc::argv(pid)
                .is_some_and(|argv| argv.windows(2).any(|pair| pair == ["agents", "host-relay"]))
        });
        if let Some(pid) = found {
            break Some(pid);
        }
        if Instant::now() >= accept_deadline {
            break None;
        }
        std::thread::sleep(Duration::from_millis(10));
    };

    let mut relay_sockets = std::collections::BTreeSet::new();
    let mut early_hello = None;
    let mut early_exit = None;
    let mut early_stderr = String::new();
    if let Some(relay_pid) = host_relay_pid {
        relay_sockets = read_socket_targets(relay_pid);
        let probe_hello = rimz::sandbox::relay::ClientHello {
            v: rimz::sandbox::relay::CLIENT_PROTOCOL_VERSION,
            request: rimz::sandbox::relay::ClientRequest::Cli {
                argv: vec![
                    OsString::from("rimz"),
                    OsString::from("agents"),
                    OsString::from("validate"),
                ],
                cwd: park_env.project_root.clone(),
                env: vec![
                    (
                        OsString::from("HOME"),
                        park_env.home_root.as_os_str().to_owned(),
                    ),
                    (
                        OsString::from("RIMZ_HOME"),
                        park_env.rimz_home().as_os_str().to_owned(),
                    ),
                    (
                        OsString::from("XDG_RUNTIME_DIR"),
                        park_env.runtime_root.as_os_str().to_owned(),
                    ),
                    (
                        OsString::from("PATH"),
                        std::env::var_os("PATH").unwrap_or_default(),
                    ),
                ],
                ignore_hangup: false,
            },
        };
        writeln!(probe, "{}", serde_json::to_string(&probe_hello).unwrap()).unwrap();
        writeln!(
            probe,
            "{}",
            serde_json::to_string(&rimz::sandbox::relay::ClientFrame::StdinEof).unwrap()
        )
        .unwrap();
        probe.flush().unwrap();

        probe
            .set_read_timeout(Some(Duration::from_secs(5)))
            .unwrap();
        let mut probe_reader = BufReader::new(probe.try_clone().unwrap());
        let mut line = String::new();
        if matches!(probe_reader.read_line(&mut line), Ok(n) if n > 0) {
            early_hello = Some(line.clone());
            loop {
                line.clear();
                match probe_reader.read_line(&mut line) {
                    Ok(0) | Err(_) => break,
                    Ok(_) => {
                        match serde_json::from_str::<rimz::sandbox::relay::ServerFrame>(line.trim())
                        {
                            Ok(rimz::sandbox::relay::ServerFrame::Stderr { data }) => {
                                early_stderr.push_str(&String::from_utf8_lossy(&data));
                            }
                            Ok(rimz::sandbox::relay::ServerFrame::Exit { code }) => {
                                early_exit = Some(code);
                                break;
                            }
                            _ => {}
                        }
                    }
                }
            }
        }
    }

    // Release the barrier and clean up before asserting so the wrapper never hangs.
    drop(probe);
    release.write_all(&[1]).unwrap();
    drop(release);
    std::fs::write(&go, "go").unwrap();
    assert!(wrapper.wait().unwrap().success());

    assert!(
        !wrapper_sockets.is_empty(),
        "wrapper must hold open sockets (drainer lease + relay listener) at handover barrier"
    );
    let relay_pid = host_relay_pid.expect(
        "relay listener did not accept connection while DrainerLease::handover barrier was held",
    );
    assert!(
        !relay_sockets.is_empty(),
        "agents host-relay (pid {relay_pid}) had no open socket fds"
    );
    let leaked: Vec<_> = relay_sockets
        .intersection(&wrapper_sockets)
        .cloned()
        .collect();
    assert!(
        leaked.is_empty(),
        "agents host-relay (pid {relay_pid}) inherited wrapper socket fd(s) {leaked:?} while \
         DrainerLease::handover held the inherited lease (relay={relay_sockets:?}, \
         wrapper={wrapper_sockets:?})"
    );
    let hello_line = early_hello
        .expect("client did not receive ServerHello while DrainerLease::handover barrier was held");
    let server_hello: rimz::sandbox::relay::ServerHello =
        serde_json::from_str(hello_line.trim()).unwrap();
    assert_eq!(server_hello.status, rimz::sandbox::relay::HelloStatus::Ok);
    assert_eq!(
        early_exit,
        Some(0),
        "forwarded command did not finish while DrainerLease::handover barrier was held: \
         stderr={early_stderr}"
    );
}

/// A1: Both CLI and MCP classify a malformed or unknown-version `ServerHello`, and the host's
/// `version_mismatch` answer, as the restart refusal (`VersionMismatch`) whose fact is a host-side
/// RimZ change, not `invalid relay frame`.
#[test]
#[cfg(target_os = "linux")]
fn host_relay_malformed_hello_refuses_with_restart_on_both_cli_and_mcp() {
    use std::io::{BufRead as _, BufReader, Write as _};
    use std::os::unix::net::UnixListener;
    use std::process::Stdio;

    let env = Env::new();
    let sock_dir = env.runtime_paths().sock_dir.clone();
    std::fs::create_dir_all(&sock_dir).unwrap();
    let host_changed = "RimZ on the host changed since this agent (@scout) started";

    for (label, bad_hello) in [
        ("garbage", "not-json\n"),
        (
            "future-version",
            "{\"v\":99,\"status\":{\"kind\":\"future_variant\"}}\n",
        ),
        (
            "host-mismatch",
            "{\"v\":1,\"status\":{\"kind\":\"version_mismatch\",\"handle\":\"scout\"}}\n",
        ),
    ] {
        let sock_path = sock_dir.join(format!("mock-bad-hello-{label}.sock"));
        let _ = std::fs::remove_file(&sock_path);
        let listener = UnixListener::bind(&sock_path).unwrap();
        let reply = bad_hello.to_owned();
        let server = std::thread::spawn(move || {
            for _ in 0..2 {
                let Ok((mut stream, _)) = listener.accept() else {
                    break;
                };
                let mut reader = BufReader::new(stream.try_clone().unwrap());
                let mut line = String::new();
                let _ = reader.read_line(&mut line);
                let _ = stream.write_all(reply.as_bytes());
                let _ = stream.flush();
            }
        });

        let cli_out = env
            .rimz()
            .args(["agents", "explain", "claude"])
            .env(Isolation::SCOPED_HOST_PATHS_ENV, "[]")
            .env("RIMZ_HOST_MNT_NS", "0:0")
            .env("RIMZ_HOST_RELAY", &sock_path)
            .env("RIMZ_AGENT_NAME", "scout")
            .bounded_output()
            .unwrap();
        assert!(!cli_out.status.success(), "{label}: CLI must refuse");
        let cli_err = String::from_utf8_lossy(&cli_out.stderr);
        assert!(
            cli_err.contains(host_changed) && cli_err.contains("rimz agents restart @scout"),
            "{label}: CLI must give restart refusal, got: {cli_err:?}"
        );

        let mut mcp_child = env
            .rimz()
            .args(["mcp", "serve"])
            .env(Isolation::SCOPED_HOST_PATHS_ENV, "[]")
            .env("RIMZ_HOST_MNT_NS", "0:0")
            .env("RIMZ_HOST_RELAY", &sock_path)
            .env("RIMZ_AGENT_NAME", "scout")
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .unwrap();
        let mut stdin = mcp_child.stdin.take().unwrap();
        let mut stdout = BufReader::new(mcp_child.stdout.take().unwrap());
        writeln!(
            stdin,
            r#"{{"jsonrpc":"2.0","id":1,"method":"initialize","params":{{"protocolVersion":"2025-03-26","capabilities":{{}},"clientInfo":{{"name":"test","version":"1"}}}}}}"#
        )
        .unwrap();
        writeln!(
            stdin,
            r#"{{"jsonrpc":"2.0","method":"notifications/initialized"}}"#
        )
        .unwrap();
        writeln!(
            stdin,
            r#"{{"jsonrpc":"2.0","id":2,"method":"tools/call","params":{{"name":"agent","arguments":{{"profile":"claude","prompt":"hi"}}}}}}"#
        )
        .unwrap();
        stdin.flush().unwrap();
        let resp = loop {
            let mut line = String::new();
            let n = stdout.read_line(&mut line).unwrap();
            assert!(n > 0, "{label}: MCP server exited without answering id=2");
            if let Ok(val) = serde_json::from_str::<serde_json::Value>(line.trim())
                && val.get("id") == Some(&serde_json::json!(2))
            {
                break val;
            }
        };
        drop(stdin);
        let _ = mcp_child.wait();
        server.join().unwrap();

        let resp_text = resp.to_string();
        assert!(
            resp_text.contains(host_changed) && resp_text.contains("rimz agents restart @scout"),
            "{label}: MCP must give restart refusal (not invalid relay frame), got: {resp_text}"
        );
    }
}

/// A2: Client pumps stdin only when the forwarded command reads it (`while read ...; do rimz
/// message ...` keeps its input), and host writes child stdin off the control thread so `Interrupt`
/// is never blocked behind ignored stdin.
#[test]
#[cfg(target_os = "linux")]
fn forward_cli_stdin_only_pumps_when_needed_and_host_writes_off_control_thread() {
    use std::ffi::OsString;
    use std::io::{BufRead as _, BufReader, Write as _};
    use std::os::fd::OwnedFd;
    use std::os::unix::net::{UnixListener, UnixStream};
    use std::process::Stdio;
    use std::sync::{Arc, Mutex};
    use std::time::Duration;

    // Part 1: client inside a shell `while read` loop keeps stdin intact when command ignores
    // stdin.
    let env = Env::new();
    let sock_dir = env.runtime_paths().sock_dir.clone();
    std::fs::create_dir_all(&sock_dir).unwrap();
    let sock_path = sock_dir.join("mock-no-stdin.sock");
    let _ = std::fs::remove_file(&sock_path);
    let listener = UnixListener::bind(&sock_path).unwrap();
    let saw_stdin_frame = Arc::new(Mutex::new(false));
    let saw_flag = saw_stdin_frame.clone();
    let server = std::thread::spawn(move || {
        for _ in 0..3 {
            let Ok((mut stream, _)) = listener.accept() else {
                break;
            };
            let mut reader = BufReader::new(stream.try_clone().unwrap());
            let mut line = String::new();
            let _ = reader.read_line(&mut line);
            let hello = rimz::sandbox::relay::ServerHello {
                v: rimz::sandbox::relay::CLIENT_PROTOCOL_VERSION,
                status: rimz::sandbox::relay::HelloStatus::Ok,
            };
            let _ = writeln!(stream, "{}", serde_json::to_string(&hello).unwrap());
            let _ = stream.flush();
            // Read the first client frame (must be StdinEof, not Stdin).
            line.clear();
            if reader.read_line(&mut line).unwrap_or(0) > 0
                && matches!(
                    serde_json::from_str::<rimz::sandbox::relay::ClientFrame>(line.trim()),
                    Ok(rimz::sandbox::relay::ClientFrame::Stdin { .. })
                )
            {
                *saw_flag.lock().unwrap() = true;
            }
            let _ = writeln!(
                stream,
                "{}",
                serde_json::to_string(&rimz::sandbox::relay::ServerFrame::Exit { code: 0 })
                    .unwrap()
            );
            let _ = stream.flush();
        }
    });

    let mut sh = std::process::Command::new("/bin/sh");
    sh.args([
        "-c",
        r#"while IFS= read -r item; do "$RIMZ_TEST_BIN" message @nobody "hi $item" >/dev/null 2>&1; printf '%s\n' "$item"; done"#,
    ])
    .env("RIMZ_TEST_BIN", env.rimz_bin())
    .env("HOME", &env.home_root)
    .env("RIMZ_HOME", env.rimz_home())
    .env("XDG_RUNTIME_DIR", &env.runtime_root)
    .env(Isolation::SCOPED_HOST_PATHS_ENV, "[]")
    .env("RIMZ_HOST_MNT_NS", "0:0")
    .env("RIMZ_HOST_RELAY", &sock_path)
    .stdin(Stdio::piped())
    .stdout(Stdio::piped())
    .stderr(Stdio::piped());
    let mut sh_child = sh.spawn().unwrap();
    {
        let mut stdin = sh_child.stdin.take().unwrap();
        stdin.write_all(b"first\nsecond\nthird\n").unwrap();
    }
    let sh_out = sh_child.wait_with_output().unwrap();
    // Connect once if fewer than 3 iterations ran so server thread doesn't hang.
    let _ = UnixStream::connect(&sock_path);
    let _ = UnixStream::connect(&sock_path);
    let _ = server.join();
    assert_eq!(
        String::from_utf8_lossy(&sh_out.stdout),
        "first\nsecond\nthird\n",
        "forwarded `rimz message` drained shell loop's stdin; stderr={}",
        String::from_utf8_lossy(&sh_out.stderr)
    );
    assert!(
        !*saw_stdin_frame.lock().unwrap(),
        "client must not send ClientFrame::Stdin when command does not read stdin"
    );

    // Part 2: host-relay writes child stdin off the control thread so >64 KiB of ignored stdin
    // never blocks ClientFrame::Interrupt.
    let shim_dir = env.home_root.join("stdin-deadlock-shim");
    crate::common::write_path_shim(
        &shim_dir,
        "fake-rimz",
        "printf 'ready\\n'\nexec /usr/bin/sleep 30\n",
    );
    let fake_rimz = shim_dir.join("fake-rimz");
    let wrapper_ctx = rimz::sandbox::relay::WrapperContext {
        v: rimz::sandbox::relay::WRAPPER_EDGE_VERSION,
        caller_view: rimz::sandbox::CallerView {
            temp_unit_dir: None,
            host_bound_paths: Vec::new(),
        },
        wrapper_temp_env: BTreeMap::new(),
        wrapper_identity_env: BTreeMap::new(),
        agent_handle: Some("scout".to_owned()),
    };
    let context_json = serde_json::to_string(&wrapper_ctx).unwrap();
    let (mut client, server_end) = UnixStream::pair().unwrap();
    let mut relay = env
        .rimz()
        .args([
            "agents",
            "host-relay",
            "--version",
            &rimz::sandbox::relay::WRAPPER_EDGE_VERSION.to_string(),
            "--context",
            &context_json,
        ])
        .env("RIMZ_BIN", &fake_rimz)
        .stdin(Stdio::from(OwnedFd::from(server_end)))
        .stdout(Stdio::null())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();

    let hello = rimz::sandbox::relay::ClientHello {
        v: rimz::sandbox::relay::CLIENT_PROTOCOL_VERSION,
        request: rimz::sandbox::relay::ClientRequest::Cli {
            argv: vec![
                OsString::from("rimz"),
                OsString::from("agents"),
                OsString::from("validate"),
            ],
            cwd: env.project_root.clone(),
            env: vec![(
                OsString::from("PATH"),
                std::env::var_os("PATH").unwrap_or_default(),
            )],
            ignore_hangup: false,
        },
    };
    writeln!(client, "{}", serde_json::to_string(&hello).unwrap()).unwrap();
    client.flush().unwrap();

    let read_stream = client.try_clone().unwrap();
    read_stream
        .set_read_timeout(Some(Duration::from_secs(3)))
        .unwrap();
    let mut reader = BufReader::new(read_stream);
    let mut line = String::new();
    reader.read_line(&mut line).unwrap();
    loop {
        line.clear();
        reader.read_line(&mut line).unwrap();
        if matches!(
            serde_json::from_str::<rimz::sandbox::relay::ServerFrame>(line.trim()),
            Ok(rimz::sandbox::relay::ServerFrame::Stdout { .. })
        ) {
            break;
        }
    }

    // Flood 256 KiB (> 64 KiB pipe buffer) of Stdin frames to a child that never reads stdin,
    // then send Interrupt.
    let chunk = vec![b'x'; 16 * 1024];
    for _ in 0..16 {
        writeln!(
            client,
            "{}",
            serde_json::to_string(&rimz::sandbox::relay::ClientFrame::Stdin {
                data: chunk.clone(),
            })
            .unwrap()
        )
        .unwrap();
    }
    writeln!(
        client,
        "{}",
        serde_json::to_string(&rimz::sandbox::relay::ClientFrame::Interrupt).unwrap()
    )
    .unwrap();
    client.flush().unwrap();

    let exited = loop {
        line.clear();
        match reader.read_line(&mut line) {
            Ok(0) => break false,
            Ok(_) => {
                if matches!(
                    serde_json::from_str::<rimz::sandbox::relay::ServerFrame>(line.trim()),
                    Ok(rimz::sandbox::relay::ServerFrame::Exit { .. })
                ) {
                    break true;
                }
            }
            Err(_) => break false,
        }
    };
    if !exited {
        let _ = relay.kill();
    }
    drop(reader);
    drop(client);
    let _ = relay.wait();
    assert!(
        exited,
        "ClientFrame::Interrupt was blocked behind child stdin pipe writes"
    );

    // Part 3: when stdin is closed (`<&-`, producing POLLNVAL), `wants_stdin: true` sends
    // `StdinEof` and exits cleanly instead of spinning in `pump_stdin_to_relay`.
    let pollnval_sock = sock_dir.join("mock-pollnval.sock");
    let _ = std::fs::remove_file(&pollnval_sock);
    let pollnval_listener = UnixListener::bind(&pollnval_sock).unwrap();
    let saw_eof = Arc::new(Mutex::new(false));
    let saw_eof_flag = saw_eof.clone();
    let pollnval_server = std::thread::spawn(move || {
        let Ok((mut stream, _)) = pollnval_listener.accept() else {
            return;
        };
        let mut reader = BufReader::new(stream.try_clone().unwrap());
        let mut line = String::new();
        let _ = reader.read_line(&mut line);
        let hello = rimz::sandbox::relay::ServerHello {
            v: rimz::sandbox::relay::CLIENT_PROTOCOL_VERSION,
            status: rimz::sandbox::relay::HelloStatus::Ok,
        };
        let _ = writeln!(stream, "{}", serde_json::to_string(&hello).unwrap());
        let _ = stream.flush();
        line.clear();
        if reader.read_line(&mut line).unwrap_or(0) > 0
            && matches!(
                serde_json::from_str::<rimz::sandbox::relay::ClientFrame>(line.trim()),
                Ok(rimz::sandbox::relay::ClientFrame::StdinEof)
            )
        {
            *saw_eof_flag.lock().unwrap() = true;
        }
        let _ = writeln!(
            stream,
            "{}",
            serde_json::to_string(&rimz::sandbox::relay::ServerFrame::Exit { code: 0 }).unwrap()
        );
        let _ = stream.flush();
    });
    let closed_out = std::process::Command::new("/bin/sh")
        .args(["-c", r#""$RIMZ_TEST_BIN" message @nobody --stdin <&-"#])
        .env("RIMZ_TEST_BIN", env.rimz_bin())
        .env("HOME", &env.home_root)
        .env("RIMZ_HOME", env.rimz_home())
        .env("XDG_RUNTIME_DIR", &env.runtime_root)
        .env(Isolation::SCOPED_HOST_PATHS_ENV, "[]")
        .env("RIMZ_HOST_MNT_NS", "0:0")
        .env("RIMZ_HOST_RELAY", &pollnval_sock)
        .bounded_output()
        .unwrap();
    pollnval_server.join().unwrap();
    assert!(
        closed_out.status.success(),
        "closed-stdin (`<&-`) forwarded command failed: {}",
        String::from_utf8_lossy(&closed_out.stderr)
    );
    assert!(
        *saw_eof.lock().unwrap(),
        "closed-stdin (`<&-`, POLLNVAL) must emit ClientFrame::StdinEof"
    );

    // Part 4 (D4): forwarded commands whose native handler warns on ignored piped stdin print
    // that warning once from the in-view client without consuming the pipe, commands that do not
    // warn stay silent, and a forwarded host child never emits a spurious second warning.
    let warn_sock = sock_dir.join("mock-warn-stdin.sock");
    let _ = std::fs::remove_file(&warn_sock);
    let warn_listener = UnixListener::bind(&warn_sock).unwrap();
    let warn_server = std::thread::spawn(move || {
        for _ in 0..3 {
            let Ok((mut stream, _)) = warn_listener.accept() else {
                break;
            };
            let mut reader = BufReader::new(stream.try_clone().unwrap());
            let mut line = String::new();
            let _ = reader.read_line(&mut line);
            let hello = rimz::sandbox::relay::ServerHello {
                v: rimz::sandbox::relay::CLIENT_PROTOCOL_VERSION,
                status: rimz::sandbox::relay::HelloStatus::Ok,
            };
            let _ = writeln!(stream, "{}", serde_json::to_string(&hello).unwrap());
            let _ = stream.flush();
            line.clear();
            let _ = reader.read_line(&mut line);
            let _ = writeln!(
                stream,
                "{}",
                serde_json::to_string(&rimz::sandbox::relay::ServerFrame::Exit { code: 0 })
                    .unwrap()
            );
            let _ = stream.flush();
        }
    });
    const IGNORED_STDIN_WARNING: &str =
        "rimz: stdin has data but --stdin was not passed; ignoring it";
    for (argv, expect_warn) in [
        (&["message", "@nobody", "hi"][..], true),
        (&["agents", "claude", "-p", "hi"][..], true),
        (&["agents", "validate"][..], false),
    ] {
        use std::io::Read as _;

        let (read_end, write_end) = nix::unistd::pipe().unwrap();
        let read_check = rustix::io::fcntl_dupfd_cloexec(&read_end, 0).unwrap();
        nix::unistd::write(&write_end, b"ignored context\n").unwrap();
        let child = std::process::Command::new(env.rimz_bin())
            .args(argv)
            .env("HOME", &env.home_root)
            .env("RIMZ_HOME", env.rimz_home())
            .env("XDG_RUNTIME_DIR", &env.runtime_root)
            .env(Isolation::SCOPED_HOST_PATHS_ENV, "[]")
            .env("RIMZ_HOST_MNT_NS", "0:0")
            .env("RIMZ_HOST_RELAY", &warn_sock)
            .stdin(Stdio::from(read_end))
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .unwrap();
        let out = child.wait_with_output().unwrap();
        drop(write_end);
        let mut remaining = String::new();
        std::fs::File::from(read_check)
            .read_to_string(&mut remaining)
            .unwrap();
        let stderr = String::from_utf8_lossy(&out.stderr);
        assert!(
            out.status.success(),
            "forwarded {argv:?} failed: stderr={stderr}"
        );
        assert_eq!(
            remaining, "ignored context\n",
            "forwarded {argv:?} consumed piped stdin; stderr={stderr}"
        );
        let count = stderr.matches(IGNORED_STDIN_WARNING).count();
        let expected = usize::from(expect_warn);
        assert_eq!(
            count, expected,
            "forwarded {argv:?}: expected {expected} ignored-stdin warning(s), got {count}; \
             stderr={stderr}"
        );
    }
    warn_server.join().unwrap();

    // Host side must never emit a spurious ignored-stdin warning when serving a forwarded
    // command, even if the peer sends Stdin frames onto its pipe.
    env.record(&env.project_root);
    seed_bound_agent_row(&env, "warn-peer", "peer");
    let host_out = run_host_relay_cli(
        &env,
        &wrapper_ctx,
        vec![
            OsString::from("rimz"),
            OsString::from("--root"),
            env.project_root.as_os_str().to_owned(),
            OsString::from("message"),
            OsString::from("@peer"),
            OsString::from("hi"),
        ],
        env.project_root.clone(),
        &[],
        Some(b"buffered-on-host-pipe\n"),
    );
    assert!(
        !host_out.stderr.contains(IGNORED_STDIN_WARNING),
        "forwarded host child must not emit a spurious ignored-stdin warning; stderr={}",
        host_out.stderr
    );
}

/// A4: A relative caller path from view cwd `/tmp` pointing into a host-bound `/tmp/<project>`
/// resolves to the host-bound directory (not the temp unit), and `message - --worktree`
/// (the `send_selected` path) maps `--worktree` just as single-target `message --worktree` does.
#[test]
#[cfg(target_os = "linux")]
fn host_relay_maps_relative_paths_against_view_cwd_and_filtered_message_worktree() {
    use std::ffi::OsString;
    use std::io::{BufRead as _, BufReader, Write as _};
    use std::os::fd::OwnedFd;
    use std::os::unix::net::UnixStream;
    use std::process::Stdio;

    let env = Env::new();
    env.record(&env.project_root);
    let unit = env.store().paths().temp_unit_dir(Some("scout"));
    std::fs::create_dir_all(&unit).unwrap();

    // Create a host directory under `/tmp` that is identity-bound in the caller's view.
    let host_project = tempfile::tempdir_in("/tmp").unwrap();
    let project_name = host_project
        .path()
        .file_name()
        .unwrap()
        .to_str()
        .unwrap()
        .to_owned();
    let note_file = host_project.path().join("note.md");
    std::fs::write(&note_file, "Host-bound note.\n").unwrap();

    let wrapper_ctx = rimz::sandbox::relay::WrapperContext {
        v: rimz::sandbox::relay::WRAPPER_EDGE_VERSION,
        caller_view: rimz::sandbox::CallerView {
            temp_unit_dir: Some(unit.clone()),
            host_bound_paths: vec![
                host_project.path().to_path_buf(),
                env.home_root.clone(),
                env.runtime_root.clone(),
                env.project_root.clone(),
            ],
        },
        wrapper_temp_env: BTreeMap::new(),
        wrapper_identity_env: BTreeMap::new(),
        agent_handle: Some("scout".to_owned()),
    };
    let context_json = serde_json::to_string(&wrapper_ctx).unwrap();

    let run_relayed_cli = |argv: Vec<OsString>, cwd: PathBuf, stdin_bytes: Option<&[u8]>| {
        let (mut client, server) = UnixStream::pair().unwrap();
        let mut relay = env
            .rimz()
            .args([
                "agents",
                "host-relay",
                "--version",
                &rimz::sandbox::relay::WRAPPER_EDGE_VERSION.to_string(),
                "--context",
                &context_json,
            ])
            .stdin(Stdio::from(OwnedFd::from(server)))
            .stdout(Stdio::null())
            .stderr(Stdio::piped())
            .spawn()
            .unwrap();

        let hello = rimz::sandbox::relay::ClientHello {
            v: rimz::sandbox::relay::CLIENT_PROTOCOL_VERSION,
            request: rimz::sandbox::relay::ClientRequest::Cli {
                argv,
                cwd,
                env: vec![
                    (OsString::from("HOME"), env.home_root.as_os_str().to_owned()),
                    (
                        OsString::from("RIMZ_HOME"),
                        env.rimz_home().as_os_str().to_owned(),
                    ),
                    (
                        OsString::from("XDG_RUNTIME_DIR"),
                        env.runtime_root.as_os_str().to_owned(),
                    ),
                    (
                        OsString::from("PATH"),
                        std::env::var_os("PATH").unwrap_or_default(),
                    ),
                ],
                ignore_hangup: false,
            },
        };
        writeln!(client, "{}", serde_json::to_string(&hello).unwrap()).unwrap();
        if let Some(bytes) = stdin_bytes {
            writeln!(
                client,
                "{}",
                serde_json::to_string(&rimz::sandbox::relay::ClientFrame::Stdin {
                    data: bytes.to_vec(),
                })
                .unwrap()
            )
            .unwrap();
        }
        writeln!(
            client,
            "{}",
            serde_json::to_string(&rimz::sandbox::relay::ClientFrame::StdinEof).unwrap()
        )
        .unwrap();
        client.flush().unwrap();

        let mut reader = BufReader::new(client.try_clone().unwrap());
        let mut line = String::new();
        reader.read_line(&mut line).unwrap();
        let mut stdout_text = String::new();
        let mut stderr_text = String::new();
        let mut exit_code = -1;
        loop {
            line.clear();
            if reader.read_line(&mut line).unwrap() == 0 {
                break;
            }
            match serde_json::from_str::<rimz::sandbox::relay::ServerFrame>(line.trim()).unwrap() {
                rimz::sandbox::relay::ServerFrame::Stdout { data } => {
                    stdout_text.push_str(&String::from_utf8_lossy(&data));
                }
                rimz::sandbox::relay::ServerFrame::Stderr { data } => {
                    stderr_text.push_str(&String::from_utf8_lossy(&data));
                }
                rimz::sandbox::relay::ServerFrame::Exit { code } => {
                    exit_code = code;
                    break;
                }
                _ => {}
            }
        }
        drop(reader);
        drop(client);
        assert!(relay.wait().unwrap().success());
        (exit_code, stdout_text, stderr_text)
    };

    // Part 1: relative path from view cwd `/tmp` pointing into host-bound `/tmp/<project>`.
    let rel_note = format!("{project_name}/note.md");
    let (exit_code, stdout_text, stderr_text) = run_relayed_cli(
        vec![
            OsString::from("rimz"),
            OsString::from("--root"),
            env.project_root.as_os_str().to_owned(),
            OsString::from("agents"),
            OsString::from("explain"),
            OsString::from("codex"),
            OsString::from("--system-prompt-file"),
            OsString::from(&rel_note),
            OsString::from("--json"),
        ],
        PathBuf::from("/tmp"),
        None,
    );
    assert_eq!(
        exit_code, 0,
        "relative path from view cwd `/tmp` into host-bound dir failed: {stderr_text}"
    );
    let report: serde_json::Value = serde_json::from_str(&stdout_text).unwrap();
    assert_eq!(
        report["prompt"]["sources"][0]["path"],
        note_file.canonicalize().unwrap().to_str().unwrap()
    );

    // Part 2: `message - --worktree /tmp/wt` (taking `send_selected`) maps `--worktree`
    // through the caller's view onto the temp unit's host path.
    seed_bound_agent_row(&env, "peer-1", "peer");
    let (_msg_exit, msg_out, msg_err) = run_relayed_cli(
        vec![
            OsString::from("rimz"),
            OsString::from("--root"),
            env.project_root.as_os_str().to_owned(),
            OsString::from("message"),
            OsString::from("-"),
            OsString::from("--worktree"),
            OsString::from("/tmp/wt"),
            OsString::from("hello"),
        ],
        env.project_root.clone(),
        Some(b"@peer\n"),
    );
    let expected_host_wt = unit.join("wt").display().to_string();
    let combined = format!("{msg_out}\n{msg_err}");
    assert!(
        combined.contains(&expected_host_wt),
        "expected `message - --worktree /tmp/wt` to map to `{expected_host_wt}`, got: {combined}"
    );
}

#[cfg(target_os = "linux")]
struct HostRelayCliOutput {
    exit_code: i32,
    stdout: String,
    stderr: String,
}

#[cfg(target_os = "linux")]
fn run_host_relay_cli(
    env: &Env,
    context: &rimz::sandbox::relay::WrapperContext,
    argv: Vec<std::ffi::OsString>,
    cwd: PathBuf,
    extra_env: &[(std::ffi::OsString, std::ffi::OsString)],
    stdin_bytes: Option<&[u8]>,
) -> HostRelayCliOutput {
    use std::ffi::OsString;
    use std::io::{BufRead as _, BufReader, Write as _};
    use std::os::fd::OwnedFd;
    use std::os::unix::net::UnixStream;
    use std::process::Stdio;

    let context_json = serde_json::to_string(context).unwrap();
    let (mut client, server) = UnixStream::pair().unwrap();
    let mut relay = env
        .rimz()
        .args([
            "agents",
            "host-relay",
            "--version",
            &rimz::sandbox::relay::WRAPPER_EDGE_VERSION.to_string(),
            "--context",
            &context_json,
        ])
        .stdin(Stdio::from(OwnedFd::from(server)))
        .stdout(Stdio::null())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();

    let mut client_env = vec![
        (OsString::from("HOME"), env.home_root.as_os_str().to_owned()),
        (
            OsString::from("RIMZ_HOME"),
            env.rimz_home().as_os_str().to_owned(),
        ),
        (
            OsString::from("XDG_RUNTIME_DIR"),
            env.runtime_root.as_os_str().to_owned(),
        ),
        (
            OsString::from("PATH"),
            std::env::var_os("PATH").unwrap_or_default(),
        ),
    ];
    client_env.extend(extra_env.iter().cloned());

    let hello = rimz::sandbox::relay::ClientHello {
        v: rimz::sandbox::relay::CLIENT_PROTOCOL_VERSION,
        request: rimz::sandbox::relay::ClientRequest::Cli {
            argv,
            cwd,
            env: client_env,
            ignore_hangup: false,
        },
    };
    writeln!(client, "{}", serde_json::to_string(&hello).unwrap()).unwrap();
    if let Some(bytes) = stdin_bytes {
        writeln!(
            client,
            "{}",
            serde_json::to_string(&rimz::sandbox::relay::ClientFrame::Stdin {
                data: bytes.to_vec(),
            })
            .unwrap()
        )
        .unwrap();
    }
    writeln!(
        client,
        "{}",
        serde_json::to_string(&rimz::sandbox::relay::ClientFrame::StdinEof).unwrap()
    )
    .unwrap();
    client.flush().unwrap();

    let mut reader = BufReader::new(client.try_clone().unwrap());
    let mut line = String::new();
    reader.read_line(&mut line).unwrap();
    let server_hello: rimz::sandbox::relay::ServerHello =
        serde_json::from_str(line.trim()).unwrap();
    assert_eq!(server_hello.status, rimz::sandbox::relay::HelloStatus::Ok);

    let mut stdout = String::new();
    let mut stderr = String::new();
    let mut exit_code = -1;
    loop {
        line.clear();
        if reader.read_line(&mut line).unwrap() == 0 {
            break;
        }
        match serde_json::from_str::<rimz::sandbox::relay::ServerFrame>(line.trim()).unwrap() {
            rimz::sandbox::relay::ServerFrame::Stdout { data } => {
                stdout.push_str(&String::from_utf8_lossy(&data));
            }
            rimz::sandbox::relay::ServerFrame::Stderr { data } => {
                stderr.push_str(&String::from_utf8_lossy(&data));
            }
            rimz::sandbox::relay::ServerFrame::Exit { code } => {
                exit_code = code;
                break;
            }
            _ => {}
        }
    }
    drop(reader);
    drop(client);
    assert!(relay.wait().unwrap().success());
    HostRelayCliOutput {
        exit_code,
        stdout,
        stderr,
    }
}

/// D1: A forwarded `rimz loop add` with the default `--root .` books under the calling agent's
/// checkout even when its shell cwd lies outside that checkout (e.g. `/tmp` -> temp unit), while
/// an explicit relative `--root sub` still maps against the caller's view cwd.
#[test]
#[cfg(target_os = "linux")]
fn forwarded_loop_add_default_root_books_under_caller_checkout() {
    use std::ffi::OsString;

    let env = Env::new();
    env.record(&env.project_root);
    {
        use rimz::agents::LaunchParams;
        use rimz::store::event::{AgentLaunchPayload, AgentLaunchState, EventEnvelope};

        let workspace = env.resolve_workspace(&env.project_root);
        let checkout = env.project_root.canonicalize().unwrap();
        env.store()
            .append_event(&EventEnvelope::agent_launched(
                env.workspace_id.clone(),
                &workspace.session_name,
                &AgentKind::new_unchecked("claude"),
                AgentLaunchPayload {
                    system_prompt_digest: None,
                    agent_id: "scout-loop-session".into(),
                    launch_id: Some("scout-loop".into()),
                    agent_name: "scout".to_owned(),
                    agent_name_explicit: true,
                    launch: LaunchParams {
                        checkout: Some(checkout.display().to_string()),
                        ..LaunchParams::default()
                    },
                    state: AgentLaunchState::Bound,
                    run_id: None,
                    pane_id: Some(rimz::ids::PaneId::from_parts(
                        rimz::ids::MuxName::Zellij,
                        "terminal_2",
                    )),
                    runtime_owner: None,
                    worktree_path: Some(checkout.display().to_string()),
                    worktree_branch: None,
                    prompt: None,
                    description: None,
                },
            ))
            .unwrap();
    }
    let unit = env.store().paths().temp_unit_dir(Some("scout"));
    let sub_dir = unit.join("sub");
    std::fs::create_dir_all(&sub_dir).unwrap();

    let wrapper_ctx = rimz::sandbox::relay::WrapperContext {
        v: rimz::sandbox::relay::WRAPPER_EDGE_VERSION,
        caller_view: rimz::sandbox::CallerView {
            temp_unit_dir: Some(unit.clone()),
            host_bound_paths: vec![
                env.home_root.clone(),
                env.runtime_root.clone(),
                env.project_root.clone(),
            ],
        },
        wrapper_temp_env: BTreeMap::new(),
        wrapper_identity_env: BTreeMap::new(),
        agent_handle: Some("scout".to_owned()),
    };
    let caller_env = vec![
        (
            OsString::from(rimz::workspace::ENV_WORKSPACE_ID),
            OsString::from(env.workspace_id.as_str()),
        ),
        (
            OsString::from(rimz::workspace::ENV_PROJECT_ROOT),
            env.project_root.as_os_str().to_owned(),
        ),
        (
            OsString::from(rimz::harness::launch::ENV_AGENT_KIND),
            OsString::from("claude"),
        ),
        (
            OsString::from(rimz::harness::launch::ENV_AGENT_ID),
            OsString::from("scout-loop"),
        ),
        (
            OsString::from(rimz::harness::launch::ENV_AGENT_NAME),
            OsString::from("scout"),
        ),
    ];
    let run_relayed_loop = |argv: Vec<OsString>| {
        run_host_relay_cli(
            &env,
            &wrapper_ctx,
            argv,
            PathBuf::from("/tmp"),
            &caller_env,
            None,
        )
    };

    let checkout_root = env.project_root.canonicalize().unwrap();
    let sub_root = sub_dir.canonicalize().unwrap();

    // Default `--root .`: must book under the calling agent's checkout, not the temp unit cwd.
    let default_out = run_relayed_loop(vec![
        OsString::from("rimz"),
        OsString::from("loop"),
        OsString::from("add"),
        OsString::from("d1-default"),
        OsString::from("--cron"),
        OsString::from("0 * * * *"),
        OsString::from("--"),
        OsString::from("true"),
    ]);
    assert_eq!(
        default_out.exit_code, 0,
        "forwarded `loop add` failed: stdout={} stderr={}",
        default_out.stdout, default_out.stderr
    );
    assert!(
        default_out.stdout.contains(&format!(
            "live while a room for {} is open",
            checkout_root.display()
        )),
        "default `--root .` did not book under caller checkout `{}`; stdout={} stderr={}",
        checkout_root.display(),
        default_out.stdout,
        default_out.stderr
    );

    // `--project` with default `--root .`: comparison must measure against the caller workspace.
    let proj_out = run_relayed_loop(vec![
        OsString::from("rimz"),
        OsString::from("loop"),
        OsString::from("add"),
        OsString::from("d1-project"),
        OsString::from("--project"),
        OsString::from("--cron"),
        OsString::from("0 * * * *"),
        OsString::from("--"),
        OsString::from("true"),
    ]);
    assert_eq!(
        proj_out.exit_code, 0,
        "forwarded `loop add --project` failed: stdout={} stderr={}",
        proj_out.stdout, proj_out.stderr
    );

    // Explicit relative `--root sub`: still maps against the caller's view cwd (`/tmp/sub` ->
    // `<unit>/sub`).
    let sub_out = run_relayed_loop(vec![
        OsString::from("rimz"),
        OsString::from("loop"),
        OsString::from("add"),
        OsString::from("d1-sub"),
        OsString::from("--root"),
        OsString::from("sub"),
        OsString::from("--cron"),
        OsString::from("0 * * * *"),
        OsString::from("--"),
        OsString::from("true"),
    ]);
    assert_eq!(
        sub_out.exit_code, 0,
        "forwarded `loop add --root sub` failed: stdout={} stderr={}",
        sub_out.stdout, sub_out.stderr
    );
    assert!(
        sub_out.stdout.contains(&format!(
            "live while a room for {} is open",
            sub_root.display()
        )),
        "explicit `--root sub` did not map against view cwd `{}`; stdout={} stderr={}",
        sub_root.display(),
        sub_out.stdout,
        sub_out.stderr
    );
}

#[test]
#[cfg(target_os = "linux")]
fn forwarded_workflow_run_reads_args_from_relayed_stdin() {
    use std::ffi::OsString;

    let env = Env::new();
    env.record(&env.project_root);
    let flow_dir = env.rimz_home().join("workflows/strict");
    std::fs::create_dir_all(&flow_dir).unwrap();
    std::fs::write(
        flow_dir.join("workflow.js"),
        "export const meta = {\n\
           name: 'strict',\n\
           description: 'Strict args',\n\
           args: '{ base: string }',\n\
         }\n\
         export default async function () { return args }\n",
    )
    .unwrap();

    let wrapper_ctx = rimz::sandbox::relay::WrapperContext {
        v: rimz::sandbox::relay::WRAPPER_EDGE_VERSION,
        caller_view: rimz::sandbox::CallerView {
            temp_unit_dir: None,
            host_bound_paths: vec![
                env.home_root.clone(),
                env.runtime_root.clone(),
                env.project_root.clone(),
            ],
        },
        wrapper_temp_env: BTreeMap::new(),
        wrapper_identity_env: BTreeMap::new(),
        agent_handle: Some("scout".to_owned()),
    };

    let ok = run_host_relay_cli(
        &env,
        &wrapper_ctx,
        vec![
            OsString::from("rimz"),
            OsString::from("workflow"),
            OsString::from("run"),
            OsString::from("strict"),
            OsString::from("--args"),
            OsString::from("-"),
        ],
        env.project_root.clone(),
        &[],
        Some(br#"{"base":"relayed"}"#),
    );
    assert_eq!(
        ok.exit_code, 0,
        "forwarded `workflow run --args -` failed: stdout={} stderr={}",
        ok.stdout, ok.stderr
    );
    let run_id = ok
        .stdout
        .split_whitespace()
        .find(|word| word.starts_with("wf_"))
        .unwrap_or_else(|| panic!("expected run id: {}", ok.stdout))
        .to_owned();
    let waited = env
        .rimz()
        .current_dir(&env.project_root)
        .args(["workflow", "wait", &run_id, "--timeout", "60s"])
        .output()
        .unwrap();
    assert!(
        waited.status.success(),
        "{}{}",
        String::from_utf8_lossy(&waited.stdout),
        String::from_utf8_lossy(&waited.stderr)
    );
    let shown_out = env
        .rimz()
        .current_dir(&env.project_root)
        .args(["workflow", "show", &run_id, "--json"])
        .output()
        .unwrap();
    assert!(shown_out.status.success());
    let shown: serde_json::Value = serde_json::from_slice(&shown_out.stdout).unwrap();
    assert_eq!(
        shown["record"]["args"],
        serde_json::json!({ "base": "relayed" })
    );
    assert_eq!(
        shown["record"]["ended"]["ending"],
        serde_json::json!({ "state": "done", "result": { "base": "relayed" } })
    );
}
