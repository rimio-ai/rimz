//! Out-of-process CLI harness: drives the `rimz` binary with XDG roots scoped
//! to tempdirs, both multiplexer namespaces kept private, the workspace
//! resolved from the project root, and the hook helpers every CLI test repeats.

use std::io::{self, Write};
use std::os::unix::net::UnixDatagram;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Output, Stdio};
use std::time::{Duration, Instant};

use super::command::{ScrubSessionEnvExt, provider_home_keys};
use super::zellij::{HERMETIC_CONFIG_KDL, ZellijNamespace};
use rimz::diag::DiagSink;
use rimz::diag::record::DiagEnvelope;
use rimz::pane::PaneRef;
use rimz::testkit::sandbox::{SandboxSpec, TestSandbox};
use rimz::{EventEnvelope, RuntimePaths, StatePaths, Store, WorkspaceId, WorkspaceResolver};
use serde_json::Value;

/// How many trailing diagnostic records an assertion message carries.
const DIAG_TAIL_RECORDS: usize = 20;

const RIMZ_HOME_DIR: &str = "rimz-home";

/// Seeded into every fixture home (and `runtime_root` / `ZellijNamespace`, which
/// `ZellijBackend::with_runtime_dir` pins as `HOME`) so a real `/bin/sh` login
/// shell resets `PATH` to a missing path on every host, matching CI's login-profile
/// reset without exposing provider CLIs installed in system directories.
/// `xtask/src/sandbox.rs` writes the same line for the test-process HOME.
pub(super) const LOGIN_PROFILE: &str = "PATH=/nonexistent/rimz-test-login-path\n";

/// Keeps a panicking fixture's roots for a flake hunt to read.
const KEEP_FAILED_ENV: &str = "RIMZ_TEST_KEEP_FAILED";
const KEPT_PREFIX: &str = "rimz-test-kept-";

/// Canonicalize, falling back to the original path when it does not yet exist
/// (a project root the test is about to create). Workspace IDs hash the
/// canonical root, so harness and binary must agree on the same form.
pub fn canonical(path: &Path) -> PathBuf {
    path.canonicalize().unwrap_or_else(|_| path.to_path_buf())
}

/// A live tmux pane fixture for `Env::snapshot_json_with_panes`: the given raw
/// id (`%5`), foreground command, and cwd, in the harness session's one window.
pub fn tmux_pane(raw: &str, command: &str, cwd: &Path) -> PaneRef {
    PaneRef {
        pane_id: rimz::ids::PaneId::from_parts(rimz::ids::MuxName::Tmux, raw),
        session_name: "rimz-test".to_owned(),
        view_id: Some("@0".to_owned()),
        view_kind: Some(rimz::ids::ViewKind::Window),
        view_name: None,
        title: None,
        is_floating: false,
        command: Some(command.to_owned()),
        foreground_cmdline: None,
        spawn_command: None,
        cwd: Some(cwd.display().to_string()),
        pane_pid: None,
        pane_process_start: None,
        hosted_agent_kind: None,
        hosted_agent_process_start: None,
        resumed_session_id: None,
        elevated_agent: None,
        first_seen_at_ms: None,
    }
}

/// Out-of-process CLI harness: a tempdir `HOME` holding persistent roots plus a
/// `project/` workspace root under it — the shape a real machine has, so
/// per-user agent config and the workspace never share a directory — and a
/// configured `rimz` command builder pinned to private tmux and Zellij roots.
pub struct Env {
    /// The roots' only deleter; taken by `Drop` so the roots move after it reaps.
    sandbox: Option<TestSandbox>,
    /// The harness `$HOME`: per-user agent config (`.claude/`, `.codex/`) and
    /// the XDG roots live here.
    pub home_root: PathBuf,
    /// The workspace root — a bare `project/` directory under `home_root`, so
    /// the harness exercises the directory-workspace class by default.
    pub project_root: PathBuf,
    pub workspace_id: WorkspaceId,
    pub runtime_root: PathBuf,
    /// Where a panicking drop keeps both roots instead of removing them:
    /// `/tmp` when `RIMZ_TEST_KEEP_FAILED` is on at construction, else none.
    pub keep_failed_under: Option<PathBuf>,
    /// A session-scrubbed process whose `/proc` environment the journey hook
    /// fallback reads as launch identity (see [`Env::agent_owner_pid`]). Spawned
    /// on first use, shared across every harness of one test, and kept alive for
    /// the test's whole span.
    agent_owner: std::sync::OnceLock<Child>,
}

impl Drop for Env {
    fn drop(&mut self) {
        if let Some(owner) = self.agent_owner.get_mut() {
            let _ = owner.kill();
            let _ = owner.wait();
        }
        let Some(sandbox) = self.sandbox.take() else {
            return;
        };
        match &self.keep_failed_under {
            Some(parent) if std::thread::panicking() => {
                sandbox.reap_keeping_roots();
                self.move_kept_roots(parent);
            }
            _ => drop(sandbox),
        }
    }
}

impl Env {
    /// Move both reaped roots into one fresh `rimz-test-kept-*` directory under
    /// `parent` and name where each ended up; a root that cannot move stays put.
    fn move_kept_roots(&self, parent: &Path) {
        let kept = tempfile::Builder::new()
            .prefix(KEPT_PREFIX)
            .rand_bytes(6)
            .tempdir_in(parent)
            .map(tempfile::TempDir::keep)
            .map_err(|err| err.to_string());
        let mut placed = Vec::new();
        for (name, root) in [("home", &self.home_root), ("runtime", &self.runtime_root)] {
            let moved = kept.clone().and_then(|kept| {
                let target = kept.join(name);
                std::fs::rename(root, &target)
                    .map(|()| target)
                    .map_err(|err| err.to_string())
            });
            placed.push(match moved {
                Ok(target) => format!("{name} {}", target.display()),
                Err(err) => format!("{name} {} (not moved: {err})", root.display()),
            });
        }
        #[allow(
            clippy::print_stderr,
            reason = "the kept paths are the flake hunt's output"
        )]
        {
            eprintln!("{KEPT_PREFIX}roots: {}", placed.join(", "));
        }
    }
}

impl Env {
    pub fn new() -> Self {
        let home = tempfile::Builder::new()
            .prefix("rimz-test-home-")
            .rand_bytes(6)
            .tempdir()
            .expect("test HOME");
        let runtime = tempfile::Builder::new()
            .prefix("rr")
            .rand_bytes(6)
            .tempdir_in("/tmp")
            .expect("short runtime tempdir");
        let home_root = canonical(home.path());
        let runtime_root = runtime.path().to_path_buf();
        let sandbox = TestSandbox::arm(
            SandboxSpec {
                home_root: home_root.clone(),
                runtime_root: runtime_root.clone(),
            },
            &super::shim::cargo_bin("rimz-test-reaper", env!("CARGO_BIN_EXE_rimz-test-reaper")),
        )
        .expect("arm test sandbox reaper");
        // The armed sandbox now owns removal, and a kept root must survive.
        let _ = (home.keep(), runtime.keep());
        let project_root = home_root.join("project");
        std::fs::create_dir_all(&project_root).expect("mkdir project root");
        let workspace_id = WorkspaceId::from_project_root(&project_root);
        for dir in ["state", "config", RIMZ_HOME_DIR] {
            std::fs::create_dir_all(home_root.join(dir)).expect("mkdir env root");
        }
        let env = Env {
            sandbox: Some(sandbox),
            home_root,
            project_root,
            workspace_id,
            runtime_root,
            keep_failed_under: rimz::utils::env::flag_enabled(KEEP_FAILED_ENV)
                .then(|| PathBuf::from("/tmp")),
            agent_owner: std::sync::OnceLock::new(),
        };
        for dir in [
            env.cache_root(),
            env.data_root(),
            env.tmp_root(),
            env.tmux_tmpdir(),
            env.zellij_config_dir(),
        ] {
            std::fs::create_dir_all(&dir)
                .unwrap_or_else(|err| panic!("mkdir test root {}: {err}", dir.display()));
        }
        std::fs::write(
            env.zellij_config_dir().join("config.kdl"),
            HERMETIC_CONFIG_KDL,
        )
        .expect("write test Zellij config");
        for root in [&env.home_root, &env.runtime_root] {
            std::fs::write(root.join(".profile"), LOGIN_PROFILE)
                .unwrap_or_else(|err| panic!("write login profile in {}: {err}", root.display()));
        }
        // Pre-create the heartbeat dir so sidebar writes never race the store creating it.
        std::fs::create_dir_all(env.heartbeat_dir()).expect("mkdir heartbeat");
        env
    }

    pub fn seed_usage_claim(&self, kind: &str) -> String {
        let runtime = self.runtime_paths();
        runtime.ensure_dirs().expect("runtime dirs");
        let claim_id = uuid::Uuid::now_v7();
        std::fs::write(
            runtime.shared_credits_path(),
            serde_json::to_vec(&serde_json::json!({
                "refreshed_at_ms": 1,
                "logins": {
                    (rimz::ids::LoginKey::default_for(rimz::ids::AgentKind::new_unchecked(kind)).to_string()): {
                        "observed_at_ms": 0,
                        "ok": false,
                        "direct_query_claim": {
                            "nonce": claim_id,
                            "claimed_at_ms": 1,
                            "requested_scope": { "kind": "kind_wide" }
                        }
                    }
                }
            }))
            .expect("serialize usage claim"),
        )
        .expect("write usage claim");
        claim_id.to_string()
    }

    // --- paths ---

    /// `RIMZ_HOME` for every command this env builds.
    pub fn rimz_home(&self) -> PathBuf {
        self.home_root.join(RIMZ_HOME_DIR)
    }

    /// Resolve `start` under this env's RimZ home, as its `rimz` children do.
    pub fn resolve_workspace(&self, start: &Path) -> rimz::ResolvedWorkspace {
        WorkspaceResolver::resolve_under(start, None, &self.rimz_home())
            .unwrap_or_else(|err| panic!("resolve fixture workspace {}: {err}", start.display()))
    }

    /// `XDG_STATE_HOME`; RimZ no longer writes here, so a `rimz/` child is a
    /// legacy-root fixture.
    pub fn state_root(&self) -> PathBuf {
        self.home_root.join("state")
    }

    pub fn config_root(&self) -> PathBuf {
        self.home_root.join("config")
    }

    pub fn agents_home(&self) -> PathBuf {
        self.rimz_home()
    }

    pub fn cache_root(&self) -> PathBuf {
        self.home_root.join(".cache")
    }

    pub fn data_root(&self) -> PathBuf {
        self.home_root.join(".local").join("share")
    }

    pub fn tmp_root(&self) -> PathBuf {
        self.home_root.join("tmp")
    }

    pub fn tmux_tmpdir(&self) -> PathBuf {
        self.runtime_root.join("tmux")
    }

    pub fn zellij_config_dir(&self) -> PathBuf {
        self.config_root().join("zellij")
    }

    pub fn heartbeat_dir(&self) -> PathBuf {
        self.runtime_paths().heartbeat_dir
    }

    pub fn sock_dir(&self) -> PathBuf {
        self.runtime_paths().sock_dir
    }

    /// Absolute path to the built `rimz` binary, for helper scripts that shell out.
    pub fn rimz_bin(&self) -> PathBuf {
        super::shim::cargo_bin("rimz", env!("CARGO_BIN_EXE_rimz"))
    }

    /// Base command: persistent roots and mux servers scoped to tempdirs, HOME
    /// pinned, `RUST_LOG` cleared, stdin null, cwd at the project root. The workspace
    /// resolves from cwd — no `--root`; tests targeting another project
    /// override `current_dir`.
    pub fn rimz(&self) -> Command {
        self.rimz_at(&self.rimz_bin())
    }

    /// Base `rimz` command pointed at `namespace`'s Zellij server, sharing its
    /// socket base, config dir, and (on Linux, via `XDG_CACHE_HOME`) 0.46+
    /// session-index cache root while keeping this `Env`'s `RIMZ_HOME`, `HOME`,
    /// and store roots. On macOS Zellij resolves its cache root from `HOME`, so
    /// an `Env`/`ZellijNamespace` mix reads a different index there.
    pub fn rimz_in_zellij(&self, namespace: &ZellijNamespace) -> Command {
        let mut cmd = self.rimz();
        namespace.pin_rimz(&mut cmd);
        cmd
    }

    /// Raw `zellij` command scoped to this `Env`'s own runtime, cache, config,
    /// and home roots — matching a server born by [`Self::rimz`].
    pub fn zellij(&self) -> Command {
        self.rimz_at(Path::new("zellij"))
    }

    /// Base command using a caller-supplied rimz executable path.
    ///
    /// A change here also runs `cargo xtask test -P journey` and `-P live`,
    /// which `gate` does not run (docs/contributing/integration-tests.md,
    /// Live backend and journey tests).
    pub fn rimz_at(&self, rimz_bin: &Path) -> Command {
        let mut cmd = Command::new(rimz_bin);
        cmd.stdin(Stdio::null())
            .scrub_session_env()
            .env("RIMZ_HOME", self.rimz_home())
            .env("XDG_STATE_HOME", self.state_root())
            .env("XDG_RUNTIME_DIR", &self.runtime_root)
            .env("XDG_CONFIG_HOME", self.config_root())
            .env("XDG_DATA_HOME", self.data_root())
            .env("XDG_CACHE_HOME", self.cache_root())
            .env("ZELLIJ_CONFIG_DIR", self.zellij_config_dir())
            .env("TMUX_TMPDIR", self.tmux_tmpdir())
            .env("TMPDIR", self.tmp_root())
            .env("HOME", &self.home_root)
            .env("RIMZ_MESSAGE_INTERVAL_MS", "0")
            .env("RIMZ_TEST_STOP_OWNER_EXIT_MS", "50")
            .env("RIMZ_MESSAGE_COMMAND_SUBMIT_DELAY_MS", "0")
            // Room start probes browser access best-effort. Keep the suite off
            // the developer's real ttyd; web tests replace this with the trace fixture.
            .env("RIMZ_TTYD_BIN", self.home_root.join("missing-ttyd"))
            .env_remove("RUST_LOG")
            .env_remove("SSH_CONNECTION")
            .env_remove("SSH_TTY")
            .env_remove("RIMZ_GROK_HOOKS")
            .env("RIMZ_TEST_GROK_POLICY_ROOT", self.grok_policy_root())
            .env_remove("XAI_API_KEY")
            .current_dir(&self.project_root);
        cmd
    }

    /// Apply the same disposable host-state and mux roots as [`Self::rimz`] to
    /// a PTY command. Interactive integration tests use this instead of
    /// reconstructing a partial environment that can miss tmux isolation.
    ///
    /// A change here also runs `cargo xtask test -P journey` and `-P live`,
    /// which `gate` does not run (docs/contributing/integration-tests.md,
    /// Live backend and journey tests).
    pub fn pin_pty_command(&self, cmd: &mut portable_pty::CommandBuilder) {
        cmd.scrub_session_env();
        cmd.env("RIMZ_HOME", self.rimz_home());
        cmd.env("XDG_STATE_HOME", self.state_root());
        cmd.env("XDG_RUNTIME_DIR", &self.runtime_root);
        cmd.env("XDG_CONFIG_HOME", self.config_root());
        cmd.env("XDG_DATA_HOME", self.data_root());
        cmd.env("XDG_CACHE_HOME", self.cache_root());
        cmd.env("ZELLIJ_CONFIG_DIR", self.zellij_config_dir());
        cmd.env("TMUX_TMPDIR", self.tmux_tmpdir());
        cmd.env("TMPDIR", self.tmp_root());
        cmd.env("HOME", &self.home_root);
        cmd.env("RIMZ_MESSAGE_INTERVAL_MS", "0");
        cmd.env("RIMZ_TEST_STOP_OWNER_EXIT_MS", "50");
        cmd.env("RIMZ_MESSAGE_COMMAND_SUBMIT_DELAY_MS", "0");
        cmd.env("RIMZ_TTYD_BIN", self.home_root.join("missing-ttyd"));
        cmd.env_remove("RUST_LOG");
        cmd.env_remove("SSH_CONNECTION");
        cmd.env_remove("SSH_TTY");
        cmd.env("RIMZ_TEST_GROK_POLICY_ROOT", self.grok_policy_root());
    }

    /// Stands in for `/` when the Grok policy probe reads machine-wide policy
    /// (`/etc/grok`, Claude's managed settings), so the host's own files stay out.
    pub fn grok_policy_root(&self) -> PathBuf {
        self.home_root.join("machine-root")
    }

    // --- hooks ---

    /// The pid of this test's long-lived, session-scrubbed owner process. A
    /// journey hook stamps it as `RIMZ_AGENT_PID`, so the lifecycle fallback
    /// reads a clean `/proc` environment — a developer's ambient room channel
    /// never leaks into a fixture. The process is spawned once and outlives every
    /// [`RoomHarness`], so a detach/reattach never kills the simulated agent it
    /// owns and the reattach reads a still-live owner.
    pub fn agent_owner_pid(&self) -> u32 {
        self.agent_owner
            .get_or_init(|| {
                let mut command = Command::new("sleep");
                command
                    .arg("600")
                    .scrub_session_env()
                    .stdin(Stdio::null())
                    .stdout(Stdio::null())
                    .stderr(Stdio::null());
                self.sandbox
                    .as_ref()
                    .expect("the sandbox is taken only by Drop")
                    .pin_identity(&mut command);
                command.spawn().expect("spawn journey agent owner")
            })
            .id()
    }

    /// `rimz hooks feed --source <source>` with all three stdio piped, ready
    /// for extra `.env(...)` before spawning.
    pub fn hook_command(&self, source: &str) -> Command {
        let mut cmd = self.rimz();
        cmd.args(["hooks", "feed", "--source", source])
            .env("RIMZ_AGENT_PID", self.agent_owner_pid().to_string())
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped());
        cmd
    }

    /// Copilot's installed hook commands carry the native event name as an
    /// explicit flag because its payload has no event-name field.
    pub fn copilot_hook_command(&self, event: &str) -> Command {
        let mut cmd = self.hook_command("copilot");
        cmd.args(["--event", event]);
        cmd
    }

    pub fn run_copilot_hook(&self, event: &str, payload: &str) -> Output {
        let output = self
            .spawn_payload(self.copilot_hook_command(event), payload)
            .wait_with_output()
            .expect("wait Copilot hook");
        self.drain_hooks();
        output
    }

    /// Spawn a prepared command and write `payload` to its stdin.
    pub fn spawn_payload(&self, mut cmd: Command, payload: &str) -> Child {
        let mut child = cmd.spawn().expect("spawn rimz");
        child
            .stdin
            .take()
            .expect("child stdin")
            .write_all(payload.as_bytes())
            .expect("write stdin");
        child
    }

    /// Spawn the hook and feed it `payload`, returning the live child.
    pub fn spawn_hook(&self, source: &str, payload: &str) -> Child {
        self.spawn_payload(self.hook_command(source), payload)
    }

    /// Run the hook to completion — the one-shot waiting / neutral path.
    pub fn run_hook(&self, source: &str, payload: &str) -> Output {
        let output = self
            .spawn_hook(source, payload)
            .wait_with_output()
            .expect("wait hook");
        self.drain_hooks();
        output
    }

    /// Wait for every hook frame queued in this room before reading its effects.
    pub fn drain_hooks(&self) {
        self.drain_hooks_for(&self.project_root);
    }

    pub fn drain_hooks_for(&self, project_root: &Path) {
        if !self
            .state_path_for(project_root)
            .hook_ingress_log
            .metadata()
            .is_ok_and(|metadata| metadata.len() > 0)
        {
            return;
        }
        let output = self
            .rimz()
            .args(["hooks", "drain", "--project-root"])
            .arg(project_root)
            .arg("--once")
            .output()
            .expect("drain hooks");
        assert!(output.status.success(), "{output:?}");
        assert!(output.stdout.is_empty(), "{output:?}");
    }

    // --- agent onboarding (the user's `rimz hooks install` setup step) ---
    //
    // A real agent only ever fires `rimz hooks feed` when its per-user config
    // carries a RimZ-managed hook block — i.e. the user ran `rimz hooks
    // install`. Until then the agent runs but never calls RimZ, so the sidebar
    // stays empty. These helpers let the journey reproduce that wiring instead
    // of hand-firing the hook unconditionally.

    /// Per-user agent config path under the harness `HOME` (`project_root`).
    /// The installer writes here because [`Env::rimz`] pins `HOME` to the
    /// project root, and the sidebar's snapshot subprocess reads the same path.
    pub fn agent_config_path(&self, source: &str) -> PathBuf {
        match source {
            "codex" => self.home_root.join(".codex").join("config.toml"),
            "claude" => self.home_root.join(".claude").join("settings.json"),
            "copilot" => self.home_root.join(".copilot/hooks/rimz.json"),
            "pi" => self
                .home_root
                .join(".pi")
                .join("agent")
                .join("extensions")
                .join("rimz.ts"),
            "qwen" => self.home_root.join(".qwen").join("settings.json"),
            "qoder" => self.home_root.join(".qoder").join("settings.json"),
            "grok" => self.home_root.join(".grok/hooks/rimz.json"),
            "kiro" => self.home_root.join(".kiro/hooks/rimz.json"),
            "hermes" => self.home_root.join(".hermes/config.yaml"),
            "muse" => self.config_root().join("muse/rimz-hooks.json"),
            "deepseek" => self.home_root.join(".dsh/profiles/dsh-tui/rimz.mjs"),
            other => panic!("unknown agent `{other}`"),
        }
    }

    pub fn copilot_settings_path(&self) -> PathBuf {
        self.home_root.join(".copilot").join("settings.json")
    }

    /// Wire an agent the way the user does: `rimz hooks install <source>`. The
    /// install wires the full lifecycle (prompt + tool events) so the journey
    /// can exercise every phase.
    pub fn install_agent_hooks(&self, source: &str) {
        let out = self
            .rimz()
            .args(["hooks", "install", source])
            .output()
            .expect("spawn hooks install");
        assert!(
            out.status.success(),
            "hooks install `{source}` failed\nstdout:\n{}\nstderr:\n{}",
            String::from_utf8_lossy(&out.stdout),
            String::from_utf8_lossy(&out.stderr),
        );
    }

    /// Whether `source`'s per-user config carries RimZ-managed hooks. A real
    /// agent fires `rimz hooks feed` only when this holds; otherwise it never
    /// calls RimZ at all.
    pub fn agent_hooks_installed(&self, source: &str) -> bool {
        let Ok(text) = std::fs::read_to_string(self.agent_config_path(source)) else {
            return false;
        };
        match source {
            "codex" => text.contains("rimz hooks feed --source codex"),
            "hermes" => text.contains("rimz hooks feed --source hermes"),
            "muse" => {
                text.contains("rimz hooks feed --source muse")
                    && std::fs::read_to_string(self.config_root().join("muse/settings.json"))
                        .is_ok_and(|settings| settings.contains("managed_hooks_path"))
            }
            "claude" | "pi" | "qwen" | "grok" | "kiro" | "qoder" => text.contains("_rimz_managed"),
            "copilot" => {
                text.contains("_rimz_managed")
                    && std::fs::read_to_string(self.copilot_settings_path()).is_ok_and(|settings| {
                        settings.contains("rimz statusline feed --source copilot")
                    })
            }
            "deepseek" => {
                text.contains("_rimz_managed")
                    && std::fs::read_to_string(
                        self.home_root
                            .join(".dsh/profiles/dsh-tui/cordis.patch.yml"),
                    )
                    .is_ok_and(|patch| patch.contains("rimz-deepseek"))
            }
            _ => false,
        }
    }

    /// Fire the exact command an installed hook runs: `rimz hooks feed
    /// --source <source>` with `payload` on stdin. The event is read from the
    /// payload's `hook_event_name` — no `--event` flag, mirroring the installed
    /// command. This is what a supported agent invokes when the event fires.
    pub fn run_installed_hook(&self, source: &str, payload: &str) -> Output {
        self.run_installed_hook_in_pane(source, payload, &[])
    }

    /// Fire an installed hook with the per-pane env the mux exports
    /// (`TMUX_PANE` / `ZELLIJ_PANE_ID`), so the hook stamps the pane it ran
    /// inside exactly as it does under a real multiplexer. Any mux pane var
    /// leaking from the test runner is cleared first, so the stamp is
    /// deterministic.
    pub fn run_installed_hook_in_pane(
        &self,
        source: &str,
        payload: &str,
        pane_env: &[(&str, &str)],
    ) -> Output {
        let output = self
            .spawn_installed_hook_in_pane(source, payload, pane_env)
            .wait_with_output()
            .expect("wait installed hook");
        self.drain_hooks();
        output
    }

    pub fn spawn_installed_hook_in_pane(
        &self,
        source: &str,
        payload: &str,
        pane_env: &[(&str, &str)],
    ) -> Child {
        let mut cmd = self.rimz();
        cmd.args(["hooks", "feed", "--source", source])
            .env("RIMZ_AGENT_PID", std::process::id().to_string())
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped());
        for (key, value) in pane_env {
            cmd.env(key, value);
        }
        self.spawn_payload(cmd, payload)
    }

    // --- statusline datasource ---

    /// `rimz statusline feed --source <source>` with all three stdio piped,
    /// mirroring how Claude's installed `statusLine` command invokes it.
    pub fn statusline_feed_command(&self, source: &str) -> Command {
        let mut cmd = self.rimz();
        cmd.args(["statusline", "feed", "--source", source])
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped());
        cmd
    }

    /// Run the statusline feed to completion, writing `payload` to its stdin.
    pub fn run_statusline_feed(&self, source: &str, payload: &str) -> Output {
        self.spawn_payload(self.statusline_feed_command(source), payload)
            .wait_with_output()
            .expect("wait statusline feed")
    }

    /// `rimz statusline feed --source <source> --subagent`, mirroring how
    /// Claude's installed `subagentStatusLine` command invokes it.
    pub fn run_subagent_statusline_feed(&self, source: &str, payload: &str) -> Output {
        let mut cmd = self.statusline_feed_command(source);
        cmd.arg("--subagent");
        self.spawn_payload(cmd, payload)
            .wait_with_output()
            .expect("wait subagent statusline feed")
    }

    /// `rimz mod feed --source <source>`, as the RimZ mod's `$.process.run`
    /// invokes it, with `envelope` on stdin.
    pub fn run_mod_feed(&self, source: &str, envelope: &str) -> Output {
        let mut cmd = self.rimz();
        cmd.args(["mod", "feed", "--source", source])
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped());
        self.spawn_payload(cmd, envelope)
            .wait_with_output()
            .expect("wait mod feed")
    }

    /// Read every persisted mod check-in for the harness workspace.
    pub fn mod_checkins(&self) -> Vec<rimz::store::mod_checkin::ModCheckinRecord> {
        rimz::store::mod_checkin::read_all(&self.runtime_paths())
    }

    /// Read every persisted agent-context sidecar for the harness workspace.
    pub fn agent_contexts(&self) -> Vec<rimz::agents::context::record::AgentContextRecord> {
        rimz::store::agent_context::read_all(&self.runtime_paths())
    }

    /// Read every persisted subagent-context sidecar for the harness workspace.
    pub fn subagent_contexts(&self) -> Vec<rimz::store::subagent_context::SubagentContextRecord> {
        rimz::store::subagent_context::read_all(&self.runtime_paths())
    }

    pub fn snapshot_json(&self) -> Value {
        let out = self
            .rimz()
            .args([
                "sidebar",
                "snapshot",
                "--workspace-id",
                self.workspace_id.as_str(),
                "--json",
            ])
            .output()
            .expect("spawn sidebar snapshot");
        assert!(
            out.status.success(),
            "sidebar snapshot failed: {}",
            String::from_utf8_lossy(&out.stderr)
        );
        serde_json::from_slice(&out.stdout).expect("snapshot json")
    }

    pub fn snapshot_json_with_panes(&self, panes: &[PaneRef]) -> Value {
        let path = self.write_pane_fixture(panes);
        let out = self
            .rimz()
            .args([
                "sidebar",
                "snapshot",
                "--workspace-id",
                self.workspace_id.as_str(),
                "--mux",
                "tmux",
                "--session-name",
                "rimz-test",
                "--json",
            ])
            .env("RIMZ_TEST_PANE_LIST", &path)
            .output()
            .expect("spawn sidebar snapshot");
        assert!(
            out.status.success(),
            "sidebar snapshot failed: {}",
            String::from_utf8_lossy(&out.stderr)
        );
        serde_json::from_slice(&out.stdout).expect("snapshot json")
    }

    pub fn write_pane_fixture(&self, panes: &[PaneRef]) -> PathBuf {
        std::fs::create_dir_all(&self.runtime_root).expect("mkdir runtime root");
        let path = self.runtime_root.join("snapshot-panes.json");
        let tmp = self.runtime_root.join("snapshot-panes.json.tmp");
        std::fs::write(&tmp, serde_json::to_vec_pretty(panes).expect("pane json"))
            .expect("write pane fixture temp");
        std::fs::rename(&tmp, &path).expect("publish pane fixture");
        path
    }

    // --- store access (per project root) ---

    /// The state paths `rimz` resolves for `project_root`: its existing
    /// `ws/<name>` dir, or the name birth would mint.
    pub fn state_path_for(&self, project_root: &Path) -> StatePaths {
        StatePaths::for_project_root_under(&canonical(project_root), &self.rimz_home())
            .expect("state paths")
    }

    pub fn store_for(&self, project_root: &Path) -> Store {
        let state = self.state_path_for(project_root);
        let runtime = self.runtime_paths_for(&state);
        Store::open(state, runtime).expect("open store")
    }

    /// Open the store for the harness's own project root.
    ///
    /// `Store::snapshot` folds in the test process against the ambient plugin registry, so a test
    /// with plugins under the fixture's `agents.d` reads kind-keyed decisions through
    /// [`Self::snapshot_json`] instead (docs/contributing/integration-tests.md, Fixtures and their
    /// processes).
    pub fn store(&self) -> Store {
        self.store_for(&self.project_root)
    }

    /// Runtime paths (heartbeat/sock dirs) for the harness workspace.
    pub fn runtime_paths(&self) -> RuntimePaths {
        self.runtime_paths_for(&self.state_path_for(&self.project_root))
    }

    pub fn publish_accounts(&self, accounts: &rimz::agents::account::AccountsCache) {
        rimz::disk::atomic::write_temp_then_rename_cache(
            &self.runtime_paths().shared_accounts_path(),
            accounts,
        )
        .expect("publish accounts cache");
    }

    pub fn publish_rate_limits(&self, cache: &rimz::agents::account::RateLimitsCache) {
        rimz::disk::atomic::write_temp_then_rename_cache(
            &rimz::agents::RateLimitsCache::shared_path(&self.runtime_paths()),
            cache,
        )
        .expect("publish rate-limit cache");
    }

    fn runtime_paths_for(&self, state: &StatePaths) -> RuntimePaths {
        let mut paths = RuntimePaths::for_state_under(state, &self.runtime_root);
        paths.persistent_shared_root = self.rimz_home().join("cache").join("providers");
        paths
    }

    /// Resolve and record a workspace so `rimz list`/`workspace` see it.
    pub fn record(&self, project_root: &Path) {
        std::fs::create_dir_all(project_root).expect("mkdir project");
        let workspace = self.resolve_workspace(project_root);
        self.store_for(project_root)
            .record_workspace(&workspace)
            .expect("record workspace");
    }

    /// Write `<project_root>/.rimz/config.toml`.
    pub fn write_config(&self, project_root: &Path, body: &str) {
        let dir = project_root.join(".rimz");
        std::fs::create_dir_all(&dir).expect("mkdir .rimz");
        std::fs::write(dir.join("config.toml"), body).expect("write config");
    }

    /// Read the harness project's event log through the public `Store` API,
    /// so test code never hand-rolls the length framing.
    pub fn read_events(&self) -> Vec<EventEnvelope> {
        self.store().read_events().expect("read events")
    }

    // --- diagnostics ---

    /// Every diagnostic record `session` has written, decoded into the typed
    /// envelope. The path comes from [`rimz::diag::DiagSink`], so a test never
    /// spells the log's file name itself.
    pub fn diag_records(&self, session: &str) -> Vec<DiagEnvelope> {
        let Some(path) = self.diag_sink(session).log_path() else {
            return Vec::new();
        };
        let Ok(text) = std::fs::read_to_string(&path) else {
            return Vec::new();
        };
        text.lines()
            .filter(|line| !line.trim().is_empty())
            .filter_map(|line| serde_json::from_str::<DiagEnvelope>(line).ok())
            .filter(|record| record.session_name == session)
            .collect()
    }

    /// Poll `session`'s diagnostic log until a record satisfies `predicate`,
    /// returning it. Matching on the decoded [`DiagEnvelope`] instead of the
    /// serialized text keeps a test from silently waiting out its budget on a
    /// field spelling serde never emits. Panics with the log tail on timeout.
    pub fn wait_for_diag(
        &self,
        session: &str,
        predicate: impl Fn(&DiagEnvelope) -> bool,
        budget: Duration,
    ) -> DiagEnvelope {
        let deadline = Instant::now() + budget;
        loop {
            if let Some(found) = self
                .diag_records(session)
                .into_iter()
                .find(|record| predicate(record))
            {
                return found;
            }
            assert!(
                Instant::now() < deadline,
                "no diagnostic record matched within {budget:?}; log tail:\n{}",
                self.diag_tail(session, DIAG_TAIL_RECORDS)
            );
            std::thread::sleep(Duration::from_millis(50));
        }
    }

    /// The last `limit` diagnostic records of `session`, one debug line each —
    /// evidence for an assertion message.
    pub fn diag_tail(&self, session: &str, limit: usize) -> String {
        let records = self.diag_records(session);
        records
            .iter()
            .skip(records.len().saturating_sub(limit))
            .map(|record| format!("{record:?}\n"))
            .collect()
    }

    fn diag_sink(&self, session: &str) -> DiagSink {
        let state = self.state_path_for(&self.project_root);
        DiagSink::under(state.root, self.workspace_id.clone(), session, None)
    }

    /// `true`, after recording the self-skip, when the sandbox forbids binding
    /// AF_UNIX datagram sockets; the test returns early. Ensures `sock_dir` exists first.
    pub fn skip_if_sandboxed(&self) -> bool {
        std::fs::create_dir_all(self.sock_dir()).expect("mkdir sock");
        if af_unix_bind_sandboxed(&self.sock_dir()) {
            super::skip(super::AF_UNIX_SANDBOXED);
            return true;
        }
        false
    }
}

/// Probe whether the current sandbox forbids binding AF_UNIX datagram
/// sockets. Returns `true` when a bind under `dir` fails with `EPERM` /
/// `EACCES` (`io::ErrorKind::PermissionDenied`) — the shape we see in
/// hermetic CI sandboxes that block `bind(2)` on Unix sockets. Tests that
/// would otherwise hard-fail should call this at the top, record the skip
/// through [`super::skip`], and return early — mirroring the "skip if mux binary
/// missing" idiom used by the zellij/tmux backend tests.
pub fn af_unix_bind_sandboxed(dir: &std::path::Path) -> bool {
    let probe = dir.join("rimz-af-unix-probe.sock");
    let _ = std::fs::remove_file(&probe);
    match UnixDatagram::bind(&probe) {
        Ok(sock) => {
            drop(sock);
            let _ = std::fs::remove_file(&probe);
            false
        }
        Err(e) if matches!(e.kind(), io::ErrorKind::PermissionDenied) => true,
        Err(_) => false,
    }
}

#[test]
fn rimz_command_pins_persistent_roots_and_both_mux_namespaces() {
    let env = Env::new();
    let command = env.rimz();
    let configured = |key: &str| {
        command
            .get_envs()
            .find_map(|(name, value)| (name == key).then(|| value.map(PathBuf::from)))
            .flatten()
            .unwrap_or_else(|| panic!("{key} missing from Env::rimz"))
    };

    assert_eq!(configured("HOME"), env.home_root);
    assert_eq!(configured("RIMZ_HOME"), env.rimz_home());
    assert_eq!(configured("XDG_CONFIG_HOME"), env.config_root());
    assert_eq!(configured("XDG_DATA_HOME"), env.data_root());
    assert_eq!(configured("XDG_CACHE_HOME"), env.cache_root());
    assert_eq!(configured("XDG_STATE_HOME"), env.state_root());
    assert_eq!(configured("XDG_RUNTIME_DIR"), env.runtime_root);
    assert_eq!(configured("ZELLIJ_CONFIG_DIR"), env.zellij_config_dir());
    assert_eq!(configured("TMUX_TMPDIR"), env.tmux_tmpdir());
    assert!(env.tmux_tmpdir().starts_with(&env.runtime_root));
    let codex_bin = configured("RIMZ_CODEX_BIN");
    assert!(!codex_bin.exists(), "the default codex binary is missing");
    assert_eq!(configured("RIMZ_PRICING_OFFLINE").as_os_str(), "1");

    let mut pty = portable_pty::CommandBuilder::new("rimz");
    pty.env("CODEX_HOME", "/ambient/codex");
    pty.env("RIMZ_PRICING_OFFLINE", "0");
    env.pin_pty_command(&mut pty);
    assert_eq!(pty.get_env("RIMZ_CODEX_BIN"), Some(codex_bin.as_os_str()));
    assert_eq!(
        pty.get_env("RIMZ_PRICING_OFFLINE"),
        Some(std::ffi::OsStr::new("1"))
    );
    let scrubbed: Vec<_> = provider_home_keys().collect();
    assert!(scrubbed.contains(&"CODEX_HOME") && scrubbed.contains(&"CLAUDE_CONFIG_DIR"));
    for key in scrubbed {
        assert!(
            command
                .get_envs()
                .any(|(name, value)| name == key && value.is_none()),
            "{key} not scrubbed from Env::rimz"
        );
        assert_eq!(
            pty.get_env(key),
            None,
            "{key} not scrubbed from a PTY command"
        );
    }
}

#[test]
fn rimz_command_pins_the_codex_app_server_to_a_missing_binary() {
    let env = Env::new();
    let command = env.rimz();
    let codex = command
        .get_envs()
        .find_map(|(name, value)| (name == "RIMZ_CODEX_BIN").then(|| value.map(PathBuf::from)))
        .flatten()
        .expect("RIMZ_CODEX_BIN missing from Env::rimz");
    assert!(!codex.exists(), "{} exists", codex.display());
}

#[test]
fn rimz_in_zellij_and_zellij_share_server_runtime_and_cache_roots() {
    let env = Env::new();
    let namespace = ZellijNamespace::new();
    let configured = |cmd: &Command, key: &str| {
        cmd.get_envs()
            .find_map(|(name, value)| (name == key).then(|| value.map(PathBuf::from)))
            .flatten()
            .unwrap_or_else(|| panic!("{key} missing from command"))
    };

    let in_ns = env.rimz_in_zellij(&namespace);
    assert_eq!(configured(&in_ns, "XDG_RUNTIME_DIR"), namespace.path());
    assert_eq!(configured(&in_ns, "XDG_CACHE_HOME"), namespace.path());
    assert_eq!(configured(&in_ns, "TMPDIR"), namespace.path());
    assert_eq!(
        configured(&in_ns, "ZELLIJ_CONFIG_DIR"),
        namespace.path().join(".config/zellij"),
    );
    assert_eq!(configured(&in_ns, "HOME"), env.home_root);
    assert_eq!(configured(&in_ns, "RIMZ_HOME"), env.rimz_home());
    assert!(
        in_ns
            .get_envs()
            .all(|(name, value)| name != "ZELLIJ_SOCKET_DIR" || value.is_none()),
        "ZELLIJ_SOCKET_DIR must stay unset to match ZellijNamespace::command",
    );

    let raw = env.zellij();
    assert_eq!(configured(&raw, "XDG_RUNTIME_DIR"), env.runtime_root);
    assert_eq!(configured(&raw, "XDG_CACHE_HOME"), env.cache_root());
    assert_eq!(configured(&raw, "HOME"), env.home_root);
    assert_eq!(configured(&raw, "TMPDIR"), env.tmp_root());
    assert_eq!(
        configured(&raw, "ZELLIJ_CONFIG_DIR"),
        env.zellij_config_dir()
    );
    assert!(
        raw.get_envs()
            .all(|(name, value)| name != "ZELLIJ_SOCKET_DIR" || value.is_none()),
        "ZELLIJ_SOCKET_DIR must stay unset to match Env::rimz",
    );
}

#[test]
fn env_seeds_login_profile_in_home_and_runtime_roots() {
    let env = Env::new();
    let actual = [
        (
            "home_root",
            std::fs::read_to_string(env.home_root.join(".profile")).ok(),
        ),
        (
            "runtime_root",
            std::fs::read_to_string(env.runtime_root.join(".profile")).ok(),
        ),
    ];
    let expected = Some("PATH=/nonexistent/rimz-test-login-path\n".to_owned());
    assert_eq!(
        actual,
        [("home_root", expected.clone()), ("runtime_root", expected)],
        "Env::new must seed the login profile in home_root and runtime_root",
    );
}
