//! Shared harness for integration tests. Real tempdir, real store files —
//! no in-memory stubs.
//!
//! Two entry points, one module each:
//! - [`Env`] (`env`) drives the `rimz` binary out of process (the CLI tier): host state and both
//!   mux namespaces scoped to tempdirs, the workspace resolved from the project root, and repeated
//!   hook round-trip helpers.
//! - [`Harness`] (`harness`) opens a real [`rimz::Store`] in process (the library tier) for tests
//!   that drive store APIs directly.
//!
//! `payloads` holds the agent hook-payload fixtures and environment probes
//! shared across tiers; `codex` holds the hook and project trust setup a real
//! Codex launch needs.

#[cfg(target_os = "linux")]
pub(crate) mod builds;
mod codex;
mod command;
mod env;
pub(crate) mod git;
mod harness;
mod payloads;
#[cfg(unix)]
pub(crate) mod room;
mod shim;
mod skip;
#[cfg(unix)]
pub(crate) use shim::{
    gh_fork_head, gh_same_repo_head, gt_fork_head, gt_same_repo_head, write_gh_pr_head_shim,
    write_gt_pr_head_shim,
};
#[cfg(unix)]
pub(crate) mod ssh_trace;
pub(crate) mod wait;
pub(crate) mod workflow_run;
mod zellij;

use std::sync::{Arc, Mutex};
#[cfg(unix)]
use std::time::Duration;

pub use codex::{
    extract_hook_trust_fix, trust_codex_hooks, trust_codex_preflight_hooks, trust_codex_project,
    trust_codex_projects_at,
};
pub use command::{COMMAND_TIMEOUT, CommandTimeoutExt, ScrubSessionEnvExt};
pub use env::{Env, af_unix_bind_sandboxed, canonical, tmux_pane};
pub use harness::Harness;
pub use payloads::{
    claude_pre_tool_use_payload, codex_permission_payload, codex_pre_tool_use_payload,
    lifecycle_event, permission_payload, pi_tool_call_payload,
};
#[cfg(unix)]
pub(crate) use shim::codex_appserver_stub;
#[cfg(target_os = "linux")]
pub use shim::spawn_sibling_codex;
#[cfg(target_os = "linux")]
pub(crate) use shim::{SHIM_MCP_CALL_FN, SHIM_MCP_COMMAND_TIMEOUT};
#[cfg(unix)]
pub use shim::{cargo_bin, replacement_exec_request, resumed_pane, zellij_trace_shim};
pub use shim::{hermetic_providers, provider_bin};
#[cfg(unix)]
pub use shim::{
    path_with_front, write_env_dump_shim, write_failing_agent_shim, write_fake_bash_shell,
    write_fake_login_shell, write_hook_firing_agent, write_long_lived_agent_shim, write_path_shim,
};
pub use skip::{AF_UNIX_SANDBOXED, skip};
pub use zellij::{ZellijNamespace, zellij_cache_dir};

/// The private memory a resident `rimz` process (a parked or command wrapper, an idle MCP
/// server) may hold outside huge pages and its relocated image; docs/internals/performance.md
/// records the measurements behind it.
pub(crate) const WRAPPER_BUDGET_MIB: u64 = 4;
const WRAPPER_HUGE_BUDGET_MIB: u64 = 16;

/// One wrapper's private-memory figures, read from its `smaps_rollup` while it lives.
///
/// `relocated_kib` is the executable's read-only mappings the dynamic loader dirtied: its
/// GNU_RELRO segment (`.data.rel.ro`, `.got`), which every `rimz` process carries and which
/// grows with the code linked into the binary, not with the process measured, so the budgets
/// bound the figure outside it.
pub(crate) struct WrapperMemory {
    label: String,
    private_kib: u64,
    huge_kib: u64,
    relocated_kib: u64,
    mode: String,
}

pub(crate) fn assert_wrapper_memory_budget(label: &str, wrapper: u32, budget_kib: u64) {
    measure_wrapper_memory(label, wrapper, budget_kib).assert_within(budget_kib);
}

/// Prints the wrapper's figures, and its mappings when they exceed a budget, without
/// asserting, so a caller measuring several subcases reports each before it fails.
#[expect(
    clippy::print_stdout,
    reason = "live memory measurements are test output"
)]
pub(crate) fn measure_wrapper_memory(label: &str, wrapper: u32, budget_kib: u64) -> WrapperMemory {
    let rollup = std::fs::read_to_string(format!("/proc/{wrapper}/smaps_rollup"))
        .expect("wrapper smaps_rollup");
    let field = |key: &str| -> u64 {
        rollup
            .lines()
            .find_map(|line| {
                line.strip_prefix(key)
                    .and_then(|value| value.split_whitespace().next())
                    .and_then(|value| value.parse().ok())
            })
            .expect("smaps_rollup field")
    };
    let enabled =
        std::fs::read_to_string("/sys/kernel/mm/transparent_hugepage/enabled").unwrap_or_default();
    let mappings =
        std::fs::read_to_string(format!("/proc/{wrapper}/smaps")).expect("wrapper mappings");
    let memory = WrapperMemory {
        label: label.to_owned(),
        private_kib: field("Pss_Anon:"),
        huge_kib: field("AnonHugePages:"),
        relocated_kib: relocated_image_kib(wrapper, &mappings),
        mode: enabled
            .split_whitespace()
            .find_map(|mode| mode.strip_prefix('[')?.strip_suffix(']'))
            .unwrap_or("unavailable")
            .to_owned(),
    };
    let WrapperMemory {
        private_kib,
        huge_kib,
        relocated_kib,
        ref mode,
        ..
    } = memory;
    let budgeted_kib = memory.budgeted_kib();
    println!(
        "{label}: {private_kib} KiB Pss_Anon; {} KiB Pss; {budgeted_kib} KiB outside huge pages \
         and the relocated image; relocated image {relocated_kib} KiB; AnonHugePages {huge_kib} \
         KiB; THP {mode}; threads [{}]",
        field("Pss:"),
        wrapper_thread_names(wrapper).join(", ")
    );
    if budgeted_kib > budget_kib || huge_kib > WRAPPER_HUGE_BUDGET_MIB * 1024 {
        println!(
            "{label} mappings (load {}):\n{mappings}",
            std::fs::read_to_string("/proc/loadavg")
                .unwrap_or_default()
                .trim(),
        );
    }
    memory
}

/// The `Anonymous` KiB of the wrapper's non-writable mappings of its own executable.
fn relocated_image_kib(wrapper: u32, mappings: &str) -> u64 {
    let exe = std::fs::read_link(format!("/proc/{wrapper}/exe")).expect("wrapper executable");
    let mut in_image = false;
    let mut kib = 0;
    for line in mappings.lines() {
        let mut fields = line.split_whitespace();
        if let Some(anonymous) = line.strip_prefix("Anonymous:") {
            if in_image {
                kib += anonymous
                    .split_whitespace()
                    .next()
                    .and_then(|value| value.parse::<u64>().ok())
                    .expect("smaps Anonymous field");
            }
        } else if fields.next().is_some_and(|range| range.contains('-'))
            && let Some(perms) = fields.next()
        {
            in_image = !perms.contains('w')
                && exe
                    .to_str()
                    .is_some_and(|exe| line.trim_end().ends_with(exe));
        }
    }
    kib
}

/// The wrapper's thread names from `/proc/<pid>/task/*/comm`, sorted, so a figure that moves by
/// one thread's stack and arena names that thread. A task that exits mid-read is skipped.
fn wrapper_thread_names(wrapper: u32) -> Vec<String> {
    let Ok(tasks) = std::fs::read_dir(format!("/proc/{wrapper}/task")) else {
        return Vec::new();
    };
    let mut names: Vec<String> = tasks
        .filter_map(Result::ok)
        .filter_map(|task| std::fs::read_to_string(task.path().join("comm")).ok())
        .map(|name| name.trim().to_owned())
        .collect();
    names.sort();
    names
}

impl WrapperMemory {
    fn budgeted_kib(&self) -> u64 {
        self.private_kib
            .saturating_sub(self.huge_kib)
            .saturating_sub(self.relocated_kib)
    }

    pub(crate) fn assert_within(&self, budget_kib: u64) {
        let Self {
            label,
            private_kib,
            huge_kib,
            relocated_kib,
            mode,
        } = self;
        let budgeted_kib = self.budgeted_kib();
        assert!(
            budgeted_kib <= budget_kib,
            "{label} {budgeted_kib} KiB outside huge pages and the relocated image exceeds its \
             {budget_kib} KiB budget; private {private_kib} KiB; relocated image \
             {relocated_kib} KiB; AnonHugePages {huge_kib} KiB; THP {mode}"
        );
        assert!(
            *huge_kib <= WRAPPER_HUGE_BUDGET_MIB * 1024,
            "{label} AnonHugePages {huge_kib} KiB exceeds {WRAPPER_HUGE_BUDGET_MIB} MiB; \
             private {private_kib} KiB; outside huge pages and the relocated image \
             {budgeted_kib} KiB; THP {mode}"
        );
    }
}

#[cfg(unix)]
pub(crate) struct DeliveryRendezvous {
    pub(crate) path: std::path::PathBuf,
    listener: std::os::unix::net::UnixListener,
}

#[cfg(unix)]
impl DeliveryRendezvous {
    pub(crate) fn new(env: &Env, name: &str) -> Self {
        let path = env.project_root.join(format!("{name}.sock"));
        let listener = std::os::unix::net::UnixListener::bind(&path).unwrap();
        listener.set_nonblocking(true).unwrap();
        Self { path, listener }
    }

    pub(crate) fn arrive(&self) -> std::os::unix::net::UnixStream {
        self.arrive_timeout(Duration::from_secs(60))
            .unwrap_or_else(|| panic!("delivery never reached {:?}", self.path))
    }

    pub(crate) fn arrive_timeout(
        &self,
        timeout: Duration,
    ) -> Option<std::os::unix::net::UnixStream> {
        let deadline = std::time::Instant::now() + timeout;
        loop {
            match self.listener.accept() {
                Ok((stream, _)) => return Some(stream),
                Err(error) if error.kind() == std::io::ErrorKind::WouldBlock => {
                    if std::time::Instant::now() >= deadline {
                        return None;
                    }
                    std::thread::sleep(Duration::from_millis(5));
                }
                Err(error) => panic!("delivery rendezvous: {error}"),
            }
        }
    }
}

pub(crate) fn trace_lines(path: &std::path::Path) -> Vec<String> {
    std::fs::read_to_string(path)
        .map(|raw| raw.lines().map(str::to_owned).collect())
        .unwrap_or_default()
}

pub(crate) const TRACE_PANE: &str = "terminal_3";

pub(crate) fn is_paste(line: &str, text: &str) -> bool {
    let payload = text
        .bytes()
        .map(|byte| if byte == b'\n' { b'\r' } else { byte })
        .map(|byte| byte.to_string())
        .collect::<Vec<_>>()
        .join("\t");
    line.ends_with(&format!(
        "\taction\twrite\t--pane-id\t{TRACE_PANE}\t27\t91\t50\t48\t48\t126\t{payload}\t27\t91\t50\t48\t49\t126"
    ))
}

pub(crate) fn is_enter_key(line: &str) -> bool {
    line.ends_with(&format!("\taction\twrite\t--pane-id\t{TRACE_PANE}\t13"))
}

/// Waits for a detached `message deliver` to paste `text` and press its Enter: the
/// record turns `Sent` between the two writes, so `Sent` alone does not cover the Enter.
pub(crate) fn wait_for_text_then_enter(trace_log: &std::path::Path, text: &str) {
    wait_for_text_then_key(trace_log, text, "13");
}

/// Waits for a detached `message deliver` to paste `text` and then write the key whose trace
/// bytes are `key`, such as Codex's Tab (`9`).
pub(crate) fn wait_for_text_then_key(trace_log: &std::path::Path, text: &str, key: &str) {
    let key_write = format!("\taction\twrite\t--pane-id\t{TRACE_PANE}\t{key}");
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(30);
    loop {
        let lines = trace_lines(trace_log);
        if lines
            .iter()
            .position(|line| is_paste(line, text))
            .is_some_and(|at| lines[at..].iter().any(|line| line.ends_with(&key_write)))
        {
            return;
        }
        assert!(
            std::time::Instant::now() < deadline,
            "timed out waiting for a paste of `{text}` and its key {key}; trace: {lines:?}"
        );
        std::thread::sleep(std::time::Duration::from_millis(25));
    }
}

/// Whether process `pid` currently has an open file descriptor referring to the same
/// `(dev, ino)` as `target` (checked via `/proc/<pid>/fd`).
#[cfg(target_os = "linux")]
fn process_holds_inode_open(pid: u32, target: &std::fs::Metadata) -> bool {
    use std::os::unix::fs::MetadataExt as _;

    std::fs::read_dir(format!("/proc/{pid}/fd"))
        .into_iter()
        .flatten()
        .flatten()
        .any(|fd| {
            std::fs::metadata(fd.path())
                .is_ok_and(|file| file.dev() == target.dev() && file.ino() == target.ino())
        })
}

#[cfg(target_os = "linux")]
fn process_tree_holds_inode_open(root_pid: u32, target: &std::fs::Metadata) -> bool {
    let mut seen = std::collections::HashSet::new();
    let mut stack = vec![root_pid];
    while let Some(pid) = stack.pop() {
        if !seen.insert(pid) {
            continue;
        }
        if process_holds_inode_open(pid, target) {
            return true;
        }
        stack.extend(rimz::proc::children(pid));
    }
    false
}

/// Waits until `child` or one of its descendants holds `lock_path` open in `/proc/<pid>/fd`
/// (proving it reached a held `WorkspaceLock::acquire`), or falls back to a 500 ms sleep off
/// Linux.
///
/// Returns `Ok(None)` once the child is observed waiting on the lock (or survived the off-Linux
/// sleep), `Ok(Some(status))` if the child exited before opening `lock_path`, or `Err(timeout)`
/// if `timeout` elapsed on Linux while the child stayed alive without opening `lock_path`.
pub(crate) fn wait_for_child_on_lock(
    child: &mut std::process::Child,
    lock_path: &std::path::Path,
    timeout: std::time::Duration,
) -> Result<Option<std::process::ExitStatus>, std::time::Duration> {
    #[cfg(target_os = "linux")]
    {
        let target = std::fs::metadata(lock_path)
            .unwrap_or_else(|err| panic!("stat lock {}: {err}", lock_path.display()));
        let deadline = std::time::Instant::now() + timeout;
        while !process_tree_holds_inode_open(child.id(), &target) {
            if let Some(status) = child.try_wait().expect("poll child waiting on lock") {
                return Ok(Some(status));
            }
            if std::time::Instant::now() >= deadline {
                return Err(timeout);
            }
            std::thread::sleep(std::time::Duration::from_millis(20));
        }
        Ok(None)
    }
    #[cfg(not(target_os = "linux"))]
    {
        let _ = (lock_path, timeout);
        std::thread::sleep(std::time::Duration::from_millis(500));
        Ok(child.try_wait().expect("poll child waiting on lock"))
    }
}

pub(crate) fn append_frame(
    env: &Env,
    frame: rimz::store::ingress::HookIngress,
) -> (rimz::store::ingress::HookIngress, u64) {
    let store = env.store();
    let lock =
        rimz::disk::lock::SharedAppendLock::acquire(&store.paths().hook_ingress_lock).unwrap();
    let end = rimz::store::ingress::append(store.paths(), &frame, &lock).unwrap();
    (frame, end)
}

/// Fails every launch no wrapper has bound yet, as a start that never came up is failed.
pub fn fail_starting_launches(store: &rimz::Store) {
    use rimz::store::event::{AgentLaunchState, EventEnvelope, EventKind};

    let now = jiff::Timestamp::now();
    let agents = store
        .runtime_projection(rimz::RuntimeScope::Audit)
        .expect("launch history")
        .agents;
    for event in store.read_events().expect("event log") {
        let EventKind::AgentLaunch(payload) = event.kind() else {
            continue;
        };
        let starting = agents
            .iter()
            .find(|agent| agent.agent_id == payload.agent_id && agent.is_starting(now));
        if let Some(agent) = starting {
            let mut failed = payload.clone();
            failed.state = AgentLaunchState::Failed;
            store
                .append_event(&EventEnvelope::agent_launched(
                    event.workspace_id.clone(),
                    &event.session_name,
                    &agent.kind,
                    failed,
                ))
                .expect("fail the launch");
        }
    }
}

pub fn trust_claude_project(env: &Env, root: &std::path::Path) {
    let path = env.home_root.join(".claude.json");
    let mut config: serde_json::Value = match std::fs::read(&path) {
        Ok(bytes) => serde_json::from_slice(&bytes).expect("Claude config"),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => serde_json::json!({}),
        Err(error) => panic!("read Claude config: {error}"),
    };
    config["projects"][root.to_str().unwrap()]["hasTrustDialogAccepted"] = true.into();
    std::fs::write(path, serde_json::to_vec(&config).unwrap()).expect("write Claude trust");
}

pub(crate) fn write_claude_conversation(env: &Env, root: &std::path::Path, session_id: &str) {
    let bucket: String = root
        .as_os_str()
        .as_encoded_bytes()
        .iter()
        .map(|byte| {
            if byte.is_ascii_alphanumeric() {
                char::from(*byte)
            } else {
                '-'
            }
        })
        .collect();
    let project = env.home_root.join(".claude/projects").join(bucket);
    std::fs::create_dir_all(&project).expect("create Claude project directory");
    std::fs::write(project.join(format!("{session_id}.jsonl")), "{}\n")
        .expect("write Claude conversation");
}

/// Writes `<namespace>/<name>.md` under the agents home. For an agent or subagent on a kind
/// whose launch replaces the system prompt from a file, it first writes that kind's home base
/// (`write_kind_base`) unless one exists, and that base replaces the built-in harness base: a test
/// of what the built-in base supplies (its `code-mode`, its prompt body) writes its
/// definition by hand.
pub fn write_definition(
    env: &Env,
    namespace: &str,
    name: &str,
    frontmatter: &str,
    body: &str,
) -> std::path::PathBuf {
    if matches!(namespace, "agents" | "subagents") {
        let fields: serde_json::Value =
            serde_saphyr::from_str(frontmatter).expect("definition YAML");
        let kind = fields["harness"]
            .as_str()
            .filter(|kind| rimz::agents::find_definition(kind).is_some())
            .or_else(|| {
                fields["model"]
                    .as_str()
                    .and_then(rimz::agents::definition_model_kind)
            });
        let replaces_system_prompt = |kind: &str| {
            rimz::agents::find_definition(kind).is_some_and(|definition| {
                definition
                    .spec()
                    .launch
                    .preset_arg_matcher(rimz::agents::PresetField::SystemPromptFile)
                    .is_some()
            })
        };
        if let Some(kind) = kind.filter(|kind| replaces_system_prompt(kind)) {
            write_kind_base(env, kind);
        }
    }
    let directory = env.agents_home().join(namespace);
    std::fs::create_dir_all(&directory).expect("create definitions directory");
    let path = directory.join(format!("{name}.md"));
    std::fs::write(&path, format!("---\n{frontmatter}\n---\n{body}\n")).expect("write definition");
    path
}

#[allow(dead_code)]
pub fn write_repo_definition(
    env: &Env,
    namespace: &str,
    name: &str,
    frontmatter: &str,
    body: &str,
) -> std::path::PathBuf {
    let directory = env.project_root.join(".rimz").join(namespace);
    std::fs::create_dir_all(&directory).expect("create repo definitions directory");
    let path = directory.join(format!("{name}.md"));
    std::fs::write(&path, format!("---\n{frontmatter}\n---\n{body}\n"))
        .expect("write repo definition");
    path
}

pub fn write_kind_base(env: &Env, kind: &str) {
    if !env.agents_home().join(format!("agents/{kind}.md")).exists() {
        write_definition(
            env,
            "agents",
            kind,
            &format!("description: {kind} base"),
            &format!("{kind} base."),
        );
    }
}

#[cfg(unix)]
pub fn daemon_test_guard() -> rimz::disk::lock::WorkspaceLock {
    // Nextest gives every test its own process, so an in-process mutex leaves
    // the machine-wide listener and ttyd's ephemeral stock-index listener
    // contended. `cargo xtask test` gives the whole run one shared TMPDIR,
    // making this lock run-wide and isolated across runs.
    let path = std::env::temp_dir().join("rimz-web-daemon-tests.lock");
    rimz::disk::lock::WorkspaceLock::acquire_with_timeout(&path, Duration::from_secs(120))
        .unwrap_or_else(|err| panic!("acquire web daemon test lock {}: {err}", path.display()))
}

/// Keep the probe below the ephemeral range's low end so a port-0 bind cannot
/// take it between this probe and the child's availability check or bind.
/// A host whose range starts at or below 20000 leaves no such window, and the
/// scan then runs inside the range rather than failing the test outright.
#[track_caller]
pub(crate) fn available_loopback_port() -> u16 {
    use std::hash::{BuildHasher as _, RandomState};
    use std::iter::Chain;
    use std::ops::Range;
    use std::sync::LazyLock;

    static PORTS: LazyLock<Mutex<Chain<Range<u16>, Range<u16>>>> = LazyLock::new(|| {
        let ceiling = std::fs::read_to_string("/proc/sys/net/ipv4/ip_local_port_range")
            .ok()
            .and_then(|range| range.split_whitespace().next()?.parse::<u16>().ok())
            .filter(|low| *low > 20000)
            .unwrap_or(32768);
        let offset = RandomState::new().hash_one(()) % u64::from(ceiling - 20000);
        let start = 20000 + u16::try_from(offset).expect("probe offset fits below the ceiling");
        Mutex::new((start..ceiling).chain(20000..start))
    });
    PORTS
        .lock()
        .expect("loopback port cursor")
        .find(|port| std::net::TcpListener::bind(("127.0.0.1", *port)).is_ok())
        .expect("unused loopback port for a child")
}

pub fn exec_args(env: &Env, request: &rimz::harness::launch::ExecRequest) -> Vec<String> {
    rimz::harness::launch::exec_argv(std::path::Path::new("rimz"), &env.runtime_paths(), request)
        .expect("encode hidden exec request")
        .into_iter()
        .skip(1)
        .collect()
}

/// The `loop show` refusal for a name with `count` retained runs, from `error: ` on. The age is
/// read back from `stderr`: a run the producer stamped just now can cross a `rel_age` boundary
/// between the subprocess and the assertion.
pub fn retained_runs_refusal(stderr: &str, name: &str, count: usize) -> String {
    let age = stderr
        .split_once(", last ")
        .and_then(|(_, rest)| rest.split_once(": `"))
        .map(|(age, _)| age)
        .unwrap_or_else(|| panic!("no retained-runs hint in {stderr:?}"));
    let noun = if count == 1 { "run" } else { "runs" };
    format!(
        "error: no loop task named `{name}`; see `rimz loop list`\n  {count} retained {noun}, last {age}: `rimz loop logs {name}`\n"
    )
}

const OUTPUT_TAIL_BYTES: usize = 64 * 1024;
const MAX_OSC_TITLE_BYTES: usize = 64 * 1024;

#[derive(Default)]
pub(crate) struct PtyRecorder {
    output: Arc<Mutex<PtyOutput>>,
}

#[derive(Default)]
struct PtyOutput {
    tail: Vec<u8>,
    titles: Vec<String>,
    marker: Option<OutputMarker>,
    screen: Option<vt100::Parser>,
}

impl PtyRecorder {
    pub(crate) fn with_screen(rows: u16, cols: u16) -> Self {
        Self {
            output: Arc::new(Mutex::new(PtyOutput {
                screen: Some(vt100::Parser::new(
                    rows.try_into().unwrap(),
                    cols.try_into().unwrap(),
                    0,
                )),
                ..Default::default()
            })),
        }
    }

    pub(crate) fn screen(&self) -> String {
        self.output
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .screen
            .as_ref()
            .expect("sized PTY recorder")
            .screen()
            .contents()
    }

    pub(crate) fn watch_output(&self, needle: &[u8]) {
        self.output
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .marker = Some(OutputMarker::new(needle));
    }

    pub(crate) fn output_seen(&self) -> bool {
        self.output
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .marker
            .as_ref()
            .is_some_and(|marker| marker.seen)
    }

    pub(crate) fn read_from(
        &self,
        mut reader: impl std::io::Read + Send + 'static,
    ) -> std::thread::JoinHandle<()> {
        let output = Arc::clone(&self.output);
        std::thread::spawn(move || {
            // A respawn keeps completed titles, but cannot complete the old PTY's partial OSC.
            let mut scanner = OscTitleScanner::default();
            let mut buffer = [0u8; 4096];
            loop {
                let read = match reader.read(&mut buffer) {
                    Ok(0) | Err(_) => return,
                    Ok(read) => read,
                };
                let titles = scanner.feed(&buffer[..read]);
                let mut output = output
                    .lock()
                    .unwrap_or_else(std::sync::PoisonError::into_inner);
                if let Some(screen) = &mut output.screen {
                    screen.process(&buffer[..read]);
                }
                output.titles.extend(titles);
                if let Some(marker) = &mut output.marker {
                    marker.feed(&buffer[..read]);
                }
                let tail = &mut output.tail;
                tail.extend_from_slice(&buffer[..read]);
                let excess = tail.len().saturating_sub(OUTPUT_TAIL_BYTES);
                if excess > 0 {
                    tail.drain(..excess);
                }
            }
        })
    }

    pub(crate) fn output_bytes(&self) -> Vec<u8> {
        self.output
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .tail
            .clone()
    }

    pub(crate) fn titles(&self) -> Vec<String> {
        self.output
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .titles
            .clone()
    }
}

struct OutputMarker {
    needle: Vec<u8>,
    carry: Vec<u8>,
    seen: bool,
}

impl OutputMarker {
    fn new(needle: &[u8]) -> Self {
        assert!(!needle.is_empty(), "output marker must not be empty");
        Self {
            needle: needle.to_vec(),
            carry: Vec::new(),
            seen: false,
        }
    }

    fn feed(&mut self, bytes: &[u8]) {
        if self.seen {
            return;
        }
        self.carry.extend_from_slice(bytes);
        if self
            .carry
            .windows(self.needle.len())
            .any(|window| window == self.needle)
        {
            self.seen = true;
            self.carry.clear();
            return;
        }
        let excess = self.carry.len().saturating_sub(self.needle.len() - 1);
        self.carry.drain(..excess);
    }
}

#[derive(Default)]
struct OscTitleScanner {
    state: OscTitleState,
    payload: Vec<u8>,
}

#[derive(Clone, Copy, Default)]
enum OscTitleState {
    #[default]
    Ground,
    Escape,
    Osc,
    Separator,
    Payload,
    PayloadEscape,
    Discard,
    DiscardEscape,
}

impl OscTitleScanner {
    fn feed(&mut self, bytes: &[u8]) -> Vec<String> {
        use OscTitleState::*;

        let mut titles = Vec::new();
        for &byte in bytes {
            self.state = match (self.state, byte) {
                (Escape, b']') => Osc,
                (Osc, b'0' | b'1' | b'2') => Separator,
                (Separator, b';') => Payload,
                (Payload | PayloadEscape, 0x07) | (PayloadEscape, b'\\') => {
                    if byte == b'\\' {
                        self.payload.pop();
                    }
                    titles.push(String::from_utf8_lossy(&self.payload).into_owned());
                    self.payload.clear();
                    Ground
                }
                (Payload | PayloadEscape, 0x1b) => {
                    self.payload.push(byte);
                    PayloadEscape
                }
                (Payload | PayloadEscape, _) => {
                    self.payload.push(byte);
                    Payload
                }
                (Discard | DiscardEscape, 0x07) | (DiscardEscape, b'\\') => Ground,
                (Discard | DiscardEscape, 0x1b) => DiscardEscape,
                (Discard | DiscardEscape, _) => Discard,
                (_, 0x1b) => Escape,
                _ => Ground,
            };
            // Oversized sequences are ignored through their terminator, without growing carry.
            if self.payload.len() > MAX_OSC_TITLE_BYTES {
                self.payload.clear();
                self.state = if byte == 0x1b { DiscardEscape } else { Discard };
            }
        }
        titles
    }
}

#[cfg(test)]
mod tests {
    use super::{
        MAX_OSC_TITLE_BYTES, OUTPUT_TAIL_BYTES, OscTitleScanner, OutputMarker, PtyRecorder,
    };

    #[test]
    fn child_loopback_ports_are_distinct_bindable_and_below_the_ephemeral_range() {
        let ports = [
            super::available_loopback_port(),
            super::available_loopback_port(),
        ];
        assert_ne!(ports[0], ports[1], "separate children need distinct ports");
        let range =
            std::fs::read_to_string("/proc/sys/net/ipv4/ip_local_port_range").unwrap_or_default();
        let low = range
            .split_whitespace()
            .next()
            .and_then(|low| low.parse::<u16>().ok());
        for port in ports {
            assert!(
                port >= 20000,
                "child port {port} is below the helper's window"
            );
            if let Some(low) = low.filter(|low| *low > 20000) {
                assert!(
                    port < low,
                    "child port {port} is in the ephemeral range starting at {low}"
                );
            }
            let _listener = std::net::TcpListener::bind(("127.0.0.1", port))
                .unwrap_or_else(|error| panic!("child port {port} cannot bind: {error}"));
        }
    }

    #[test]
    fn output_marker_is_independent_of_read_boundaries() {
        let stream = b"noiseTITLE_DONEtail";
        let marker_end = b"noiseTITLE_DONE".len();
        let mut marker = OutputMarker::new(b"TITLE_DONE");
        for (index, byte) in stream.iter().enumerate() {
            marker.feed(std::slice::from_ref(byte));
            assert_eq!(
                marker.seen,
                index + 1 >= marker_end,
                "one byte per read at {index}"
            );
        }
        for split in 0..=stream.len() {
            let mut marker = OutputMarker::new(b"TITLE_DONE");
            marker.feed(&stream[..split]);
            assert_eq!(marker.seen, split >= marker_end, "before split at {split}");
            marker.feed(&stream[split..]);
            assert!(marker.seen, "split at {split}");
        }
    }

    #[test]
    fn output_marker_ignores_partial_matches_and_bounds_carry() {
        let mut marker = OutputMarker::new(b"TITLE_DONE");
        marker.feed(b"TITLE_DON");
        assert!(!marker.seen);
        for _ in 0..32 {
            marker.feed(&[b'x'; 4096]);
            assert!(!marker.seen);
            assert!(marker.carry.len() < marker.needle.len());
        }
        marker.feed(b"TITLE_DONTITLE_DONE");
        assert!(marker.seen, "recover from an incomplete earlier match");
        marker.feed(b"later output");
        assert!(marker.seen, "a completed marker stays seen");
    }

    #[test]
    fn pty_recorder_retains_output_marker_after_byte_tail_eviction() {
        use std::io::Read;

        let recorder = PtyRecorder::default();
        recorder.watch_output(b"TITLE_DONE");
        let first = std::io::Cursor::new(b"\x1b]2;marvin@evil:~/leak\x07TITLE_");
        let mut rest = b"DONE".to_vec();
        rest.extend(vec![b'x'; OUTPUT_TAIL_BYTES + 4096]);
        recorder
            .read_from(first.chain(std::io::Cursor::new(rest)))
            .join()
            .expect("reader thread");
        assert!(recorder.output_seen(), "marker survives tail eviction");
        assert_eq!(recorder.titles(), ["marvin@evil:~/leak"]);
        assert_eq!(recorder.output_bytes(), vec![b'x'; OUTPUT_TAIL_BYTES]);
    }

    #[test]
    fn osc_titles_parses_bel_and_st_terminators() {
        assert_eq!(
            OscTitleScanner::default()
                .feed(b"noise\x1b]0;zero\x07\x1b]1;one\x1b\\\x1b]2;two\x07tail"),
            ["zero", "one", "two"],
        );
    }

    #[test]
    fn osc_titles_are_independent_of_read_boundaries() {
        let stream = b"noise\x1b]0;zero\x07\x1b]1;one\x1b\\\x1b]2;tw\xc3\xb6;two\x07tail";
        let expected = ["zero", "one", "twö;two"];
        let mut scanner = OscTitleScanner::default();
        let titles: Vec<_> = stream
            .iter()
            .flat_map(|byte| scanner.feed(std::slice::from_ref(byte)))
            .collect();
        assert_eq!(titles, expected, "one byte per read");
        for split in 0..=stream.len() {
            let mut scanner = OscTitleScanner::default();
            let mut titles = scanner.feed(&stream[..split]);
            titles.extend(scanner.feed(&stream[split..]));
            assert_eq!(titles, expected, "split at {split}");
        }
    }

    #[test]
    fn osc_titles_ignore_other_osc_and_unterminated_sequences() {
        assert_eq!(
            OscTitleScanner::default()
                .feed(b"\x1b]8;;https://example.com\x07link\x1b]8;;\x1b\\\x1b]2;title\x07\x1b]0;unfinished\x1b"),
            ["title"],
        );
    }

    #[test]
    fn osc_titles_bound_unterminated_payload_and_recover() {
        let mut scanner = OscTitleScanner::default();
        assert!(scanner.feed(b"\x1b]2;").is_empty());
        for _ in 0..32 {
            assert!(scanner.feed(&[b'x'; 4096]).is_empty());
            assert!(scanner.payload.len() <= MAX_OSC_TITLE_BYTES);
        }
        assert_eq!(
            scanner.feed(b"\x1b\\\x1b]1;after\x07"),
            ["after"],
            "discard the oversized title, then resume scanning",
        );
    }

    #[test]
    fn pty_recorder_retains_titles_after_byte_tail_eviction() {
        let recorder = PtyRecorder::default();
        let mut stream = b"\x1b]0;room | shell\x07\x1b]2;marvin@evil:~/leak\x1b\\".to_vec();
        stream.extend(vec![b'x'; OUTPUT_TAIL_BYTES + 4096]);
        recorder
            .read_from(std::io::Cursor::new(stream))
            .join()
            .expect("reader thread");
        assert_eq!(recorder.titles(), ["room | shell", "marvin@evil:~/leak"]);
        assert_eq!(recorder.output_bytes(), vec![b'x'; OUTPUT_TAIL_BYTES]);
    }

    #[test]
    fn pty_recorder_keeps_completed_titles_but_not_partial_sequences_across_readers() {
        let recorder = PtyRecorder::default();
        let first = b"\x1b]0;first\x07\x1b]2;partial";
        let second = b"suffix\x07\x1b]1;second\x1b\\";
        for stream in [first.as_slice(), second.as_slice()] {
            recorder
                .read_from(std::io::Cursor::new(stream.to_vec()))
                .join()
                .expect("reader thread");
        }
        assert_eq!(recorder.titles(), ["first", "second"]);
        assert_eq!(
            recorder.output_bytes(),
            [first.as_slice(), second.as_slice()].concat()
        );
    }
}
