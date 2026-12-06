//! Durable writes normally made by the shim room's renderer and child hooks.

use rimz::agents::LaunchParams;
use rimz::ids::{MuxName, PaneId};
use std::time::Duration;

/// The trace shim lists the room as live but runs no presence plugin, so a
/// launch that finds no fresh topology or sidebar heartbeat spends the whole
/// Zellij health-probe budget inspecting it. Seed both, as a live room has.
pub fn seed_live_zellij_room(
    runtime: &rimz::RuntimePaths,
    session_name: &str,
    panes: Vec<rimz::mux::zellij::pane_topology::PaneTopologyPane>,
) {
    runtime.ensure_dirs().expect("runtime dirs");
    rimz::mux::zellij::pane_topology::write_pane_topology_cache(
        runtime,
        &rimz::mux::zellij::pane_topology::PaneTopologyCache {
            session_name: session_name.to_owned(),
            produced_at_ms: rimz::utils::time::unix_now_ms(),
            writer: None,
            focused_pane: None,
            clients_withheld: false,
            clients: None,
            panes,
        },
    )
    .expect("write pane topology");
    seed_sidebar_heartbeat(runtime, MuxName::Zellij, session_name, "seeded");
}

const SEEDED_HEARTBEAT_LIFE: Duration = Duration::from_secs(24 * 60 * 60);

/// A live renderer rewrites its heartbeat every beat and the product treats
/// one as dead `SIDEBAR_HEARTBEAT_TTL` after its modification time. This seed
/// has no writer behind it, so it is dated ahead of the clock to stay a live
/// claim for the whole test, however slow the host.
pub fn seed_sidebar_heartbeat(
    runtime: &rimz::RuntimePaths,
    mux: MuxName,
    session_name: &str,
    label: &str,
) -> std::path::PathBuf {
    runtime.ensure_dirs().expect("runtime dirs");
    let heartbeat = rimz::wakeup::heartbeat::SidebarHeartbeat::new(
        runtime.workspace_id.clone(),
        rimz::ids::SidebarInstanceId::new(),
        mux,
        session_name,
        runtime.sock_dir.join(format!("{label}.sock")),
        None,
    );
    let path = runtime.heartbeat_dir.join(format!("sidebar.{label}.json"));
    rimz::disk::atomic::write_temp_then_rename_cache(&path, &heartbeat).expect("write heartbeat");
    date_heartbeat_as_live(&path);
    path
}

/// A live attachment renews its heartbeat mtime every beat; a one-shot seed has no
/// writer, so readers would rightly drop it, and the runtime-claim sweep reap
/// it, once the test outlasts `SIDEBAR_HEARTBEAT_TTL`. Give custom heartbeat
/// fixtures the same 24-hour lifetime as the shared seed.
pub fn date_heartbeat_as_live(path: &std::path::Path) {
    std::fs::File::options()
        .write(true)
        .open(path)
        .and_then(|file| file.set_modified(std::time::SystemTime::now() + SEEDED_HEARTBEAT_LIFE))
        .expect("date heartbeat ahead of the clock");
}

/// A materialized room, the sidebar pane plus one live terminal, as `ShimRoom`
/// publishes it as topology. The `zellij-trace` fixture's `handle_action_query`
/// answers `list-panes` for a born session with a copy of this literal, since
/// it cannot import the constant; keep the two in step.
pub const MATERIALIZED_ROOM_PANES: &str = r#"[{"id":1,"is_plugin":false,"tab_id":1,"title":"rimz-sidebar"},{"id":2,"is_plugin":false,"tab_id":1,"title":"sh"}]"#;

/// The pane id a tmux shim prints for a sidebar `split-window`, which
/// [`ShimRoom::watch_tmux`] names in the heartbeat it publishes.
pub const TMUX_SHIM_SIDEBAR_PANE: &str = "%2";

/// Background watcher for a shim room's trace log.
///
/// Publishes durable state normally written by the renderer, presence plugin,
/// or child hooks; stops and joins its thread on drop, asserting at least one
/// match unless the current thread is already unwinding or exempted with
/// [`Self::allow_no_trigger`].
#[must_use = "bind the watcher to a named variable (`let _room = ...`) so it stays live"]
pub struct ShimRoom {
    stopped: std::sync::Arc<std::sync::atomic::AtomicBool>,
    writer: Option<std::thread::JoinHandle<usize>>,
    trace: std::path::PathBuf,
    expected: String,
    require_trigger: bool,
}

impl ShimRoom {
    /// Publish the renderer's first heartbeat after birth (not before the
    /// rebirth purge), and answer topology requests as the presence plugin
    /// would.
    ///
    /// Always answers with [`MATERIALIZED_ROOM_PANES`], for the topology reads
    /// that follow birth; the layout wait itself reads the shim's `list-panes`.
    pub fn watch(env: &super::Env, trace: &std::path::Path) -> Self {
        let runtime = env.runtime_paths();
        let workspace = env.resolve_workspace(&env.project_root);
        let mut topology = rimz::mux::zellij::pane_topology::PaneTopologyCache {
            session_name: workspace.session_name.clone(),
            produced_at_ms: 0,
            writer: None,
            focused_pane: None,
            clients_withheld: false,
            clients: None,
            panes: serde_json::from_str(MATERIALIZED_ROOM_PANES).expect("shim room panes"),
        };
        let expected = "\\tattach\\t--create-background\\t or \\trimz:dump_topology\\t".to_owned();
        Self::watch_trace(trace, expected, move |line| {
            if line.contains("\tattach\t--create-background\t") {
                seed_live_zellij_room(&runtime, &workspace.session_name, topology.panes.clone());
            } else if line.contains("\trimz:dump_topology\t") {
                topology.produced_at_ms = rimz::utils::time::unix_now_ms();
                rimz::mux::zellij::pane_topology::write_pane_topology_cache(&runtime, &topology)
                    .expect("publish shim room topology");
            } else {
                return false;
            }
            true
        })
    }

    /// Answers each sidebar `split-window` for `session_name` as the mounted
    /// renderer would: a heartbeat from [`TMUX_SHIM_SIDEBAR_PANE`], the pane id
    /// the shim prints, at the build of the binary the split runs, so the
    /// reconcile add's mount proof passes.
    pub fn watch_tmux(
        runtime: rimz::RuntimePaths,
        session_name: &str,
        trace: &std::path::Path,
    ) -> Self {
        let session_name = session_name.to_owned();
        let expected = format!("split-window with sidebar serve and --session-name {session_name}");
        Self::watch_trace(trace, expected, move |line| {
            let args = line.split_whitespace().collect::<Vec<_>>();
            let Some(serve) = args
                .windows(2)
                .position(|pair| pair == ["sidebar", "serve"])
            else {
                return false;
            };
            if args.first() != Some(&"split-window")
                || serve == 0
                || !args
                    .windows(2)
                    .any(|pair| pair == ["--session-name", &session_name])
            {
                return false;
            }
            let path = seed_sidebar_heartbeat(&runtime, MuxName::Tmux, &session_name, "seeded");
            let mut heartbeat =
                rimz::wakeup::heartbeat::SidebarHeartbeat::read_from(&path).expect("read seed");
            heartbeat.pane_id = Some(PaneId::from_parts(MuxName::Tmux, TMUX_SHIM_SIDEBAR_PANE));
            let build = rimz::build_id::of_file(std::path::Path::new(args[serve - 1]))
                .expect("build id of the split's sidebar binary");
            heartbeat.build = Some(build);
            rimz::disk::atomic::write_temp_then_rename_cache(&path, &heartbeat)
                .expect("write mounted heartbeat");
            date_heartbeat_as_live(&path);
            true
        })
    }

    fn watch_trace(
        trace: &std::path::Path,
        expected: String,
        mut publish: impl FnMut(&str) -> bool + Send + 'static,
    ) -> Self {
        let mut consumed = std::fs::read_to_string(trace)
            .unwrap_or_default()
            .lines()
            .count();
        Self::spawn_watcher(trace, expected, move |stop, trace| {
            let mut matched = 0;
            while !stop.load(std::sync::atomic::Ordering::Relaxed) {
                let log = std::fs::read_to_string(&trace).unwrap_or_default();
                let log = &log[..log.rfind('\n').map_or(0, |end| end + 1)];
                for line in log.lines().skip(consumed) {
                    matched += usize::from(publish(line));
                }
                consumed = log.lines().count();
                std::thread::sleep(Duration::from_millis(10));
            }
            matched
        })
    }

    fn spawn_watcher(
        trace: &std::path::Path,
        expected: String,
        run: impl FnOnce(std::sync::Arc<std::sync::atomic::AtomicBool>, std::path::PathBuf) -> usize
        + Send
        + 'static,
    ) -> Self {
        let stopped = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));
        let stop = stopped.clone();
        let trace_path = trace.to_owned();
        let thread_trace = trace_path.clone();
        let writer = std::thread::spawn(move || run(stop, thread_trace));
        Self {
            stopped,
            writer: Some(writer),
            trace: trace_path,
            expected,
            require_trigger: true,
        }
    }

    pub fn allow_no_trigger(&mut self, reason: &str) {
        assert!(!reason.is_empty(), "name why this room need not fire");
        self.require_trigger = false;
    }
}

impl Drop for ShimRoom {
    fn drop(&mut self) {
        self.stopped
            .store(true, std::sync::atomic::Ordering::Relaxed);
        if let Some(writer) = self.writer.take() {
            let result = writer.join();
            if !std::thread::panicking() {
                let matched = result.expect("shim room writer");
                assert!(
                    !self.require_trigger || matched > 0,
                    "shim room trace {} matched no trigger; expected {}",
                    self.trace.display(),
                    self.expected,
                );
            }
        }
    }
}

fn opened_child_handles(trace: &str) -> Vec<String> {
    let trace = &trace[..trace.rfind('\n').map_or(0, |end| end + 1)];
    let mut handles = Vec::new();
    for line in trace.lines().filter(|line| line.contains("\tnew-pane\t")) {
        let args = line.split('\t').collect::<Vec<_>>();
        let Some(title) = args
            .windows(2)
            .find(|args| args[0] == "--name")
            .map(|args| args[1])
        else {
            continue;
        };
        let Some((_, handle)) = title
            .strip_suffix(')')
            .and_then(|title| title.rsplit_once("(@"))
        else {
            continue;
        };
        if !handles.iter().any(|seen| seen == handle) {
            handles.push(handle.to_owned());
        }
    }
    handles
}

/// The trace shim opens child panes that run nothing, so no child hook binds a
/// launch and every child would sit out the whole subagent pane-bind wait.
/// Stand in for each child's session-start hook: bind each launch opened after
/// this call once the trace shows its pane opening, the order a live pane
/// produces. Hold the returned [`ShimRoom`] across the launch and its success
/// assertion so drop stops the watcher on any error or panic without masking
/// the launch's own failure.
pub fn bind_child_panes(
    store: &rimz::Store,
    trace_path: &std::path::Path,
    session_name: &str,
) -> ShimRoom {
    let store = store.clone();
    let session_name = session_name.to_owned();
    let expected = "\\tnew-pane\\t with --name matching a child run".to_owned();
    let mut bound = opened_child_handles(&std::fs::read_to_string(trace_path).unwrap_or_default());
    let prior = bound.len();
    ShimRoom::spawn_watcher(trace_path, expected, move |stop, trace| {
        while !stop.load(std::sync::atomic::Ordering::Relaxed) {
            let log = std::fs::read_to_string(&trace).unwrap_or_default();
            let opened = opened_child_handles(&log)
                .into_iter()
                .filter(|name| !bound.contains(name))
                .collect::<Vec<_>>();
            for name in opened {
                let records = rimz::harness::run::list(store.paths()).expect("list child runs");
                let Some(record) = records
                    .iter()
                    .find(|record| record.agent_name.as_deref() == Some(name.as_str()))
                else {
                    continue;
                };
                let agents = store
                    .runtime_projection(rimz::RuntimeScope::Audit)
                    .expect("child launch history")
                    .agents;
                let child = agents
                    .iter()
                    .find(|agent| agent.name.as_deref() == Some(name.as_str()))
                    .expect("opened pane has a launch");
                store
                    .bind_agent_launch(
                        &rimz::store::writer::AgentLaunchIdentity {
                            launch_id: None,
                            kind: child.kind.clone(),
                            agent_id: child.agent_id.clone(),
                            name: name.clone(),
                            name_explicit: false,
                            launch: LaunchParams {
                                mode: child.mode,
                                ..Default::default()
                            },
                            run_id: Some(record.run_id.clone()),
                            prompt: None,
                        },
                        &session_name,
                        &record.worktree_path,
                        &PaneId::from_parts(
                            MuxName::Zellij,
                            format!("terminal_{}", bound.len() + 3),
                        ),
                        None,
                    )
                    .expect("bind child pane");
                bound.push(name);
            }
            std::thread::sleep(Duration::from_millis(10));
        }
        bound.len() - prior
    })
}

#[cfg(test)]
mod tests {
    use super::{bind_child_panes, opened_child_handles};
    use crate::common::{COMMAND_TIMEOUT, Harness};
    use rimz::agents::{LaunchParams, PermissionMode};
    use rimz::ids::{AgentKind, AgentSessionId, MuxName, PaneId};
    use rimz::store::event::{AgentLaunchPayload, AgentLaunchState, EventEnvelope};
    use rimz::store::run::RunRecord;
    use std::path::Path;
    use std::time::{Duration, Instant};

    fn seed_child(
        harness: &Harness,
        session_name: &str,
        name: &str,
        state: AgentLaunchState,
        pane_id: Option<PaneId>,
    ) {
        let worktree = harness.store.paths().root.clone();
        let mut run = RunRecord::new(
            harness.workspace_id.clone(),
            AgentKind::new_unchecked("codex"),
            PermissionMode::Auto,
            "task".into(),
            worktree.clone(),
        );
        run.subagent = true;
        run.agent_name = Some(name.to_owned());
        rimz::harness::run::create(harness.store.paths(), &run).expect("create child run");
        harness
            .store
            .append_event(&EventEnvelope::agent_launched(
                harness.workspace_id.clone(),
                session_name,
                &AgentKind::new_unchecked("codex"),
                AgentLaunchPayload {
                    system_prompt_digest: None,
                    agent_id: AgentSessionId::from(format!("launch-{name}")),
                    launch_id: Some(AgentSessionId::from(format!("launch-{name}"))),
                    agent_name: name.to_owned(),
                    agent_name_explicit: false,
                    launch: LaunchParams::default(),
                    state,
                    run_id: Some(run.run_id),
                    pane_id,
                    runtime_owner: None,
                    worktree_path: Some(worktree.display().to_string()),
                    worktree_branch: None,
                    prompt: None,
                    description: None,
                },
            ))
            .expect("append child launch");
    }

    fn new_pane_line(handle: &str) -> String {
        format!("zellij\taction\tnew-pane\t--name\tworker (@{handle})\n")
    }

    fn panic_message(payload: Box<dyn std::any::Any + Send>) -> String {
        if let Some(message) = payload.downcast_ref::<String>() {
            message.clone()
        } else if let Some(message) = payload.downcast_ref::<&str>() {
            (*message).to_owned()
        } else {
            "<non-string panic>".to_owned()
        }
    }

    fn wait_for_bound_pane(harness: &Harness, name: &str) -> Option<PaneId> {
        let deadline = Instant::now() + COMMAND_TIMEOUT;
        while Instant::now() < deadline {
            let agents = harness
                .store
                .runtime_projection(rimz::RuntimeScope::Audit)
                .expect("audit projection")
                .agents;
            if let Some(pane) = agents
                .iter()
                .find(|agent| agent.name.as_deref() == Some(name))
                .and_then(|agent| agent.pane.as_ref().map(|pane| pane.pane_id.clone()))
            {
                return Some(pane);
            }
            std::thread::sleep(Duration::from_millis(10));
        }
        None
    }

    fn append_trace(path: &Path, text: &str) {
        use std::io::Write;

        let mut file = std::fs::OpenOptions::new()
            .create(true)
            .append(true)
            .open(path)
            .expect("open trace for append");
        file.write_all(text.as_bytes()).expect("append trace");
    }

    #[test]
    fn opened_child_handles_ignores_unterminated_trailing_line_and_deduplicates() {
        let trace = concat!(
            "zellij\taction\tlist-panes\n",
            "zellij\taction\tnew-pane\t--name\tscout (@alpha-one)\n",
            "zellij\taction\tnew-pane\t--name\tscout (@alpha-one)\n",
            "zellij\taction\tnew-pane\t--name\tplain-title\n",
            "zellij\taction\tnew-pane\t--name\tscout (@beta-two)",
        );
        assert_eq!(opened_child_handles(trace), vec!["alpha-one"]);
    }

    #[test]
    fn bind_child_panes_stops_on_launch_panic_and_preserves_its_error() {
        let harness = Harness::new();
        let dir = tempfile::tempdir().expect("trace dir");
        let trace = dir.path().join("launch.log");
        let store = harness.store.clone();

        let (tx, rx) = std::sync::mpsc::channel();
        let worker = std::thread::spawn(move || {
            let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                let _binder = bind_child_panes(&store, &trace, "test-session");
                panic!("launch timed out after 30s");
            }));
            let _ = tx.send(result.err().map(panic_message));
        });

        let panic = rx
            .recv_timeout(Duration::from_secs(5))
            .expect("binder hung instead of stopping on launch panic")
            .expect("launch panic must propagate");
        worker.join().expect("worker thread");
        assert_eq!(panic, "launch timed out after 30s");
    }

    #[test]
    fn bind_child_panes_fails_on_drop_when_no_new_pane_was_bound() {
        let harness = Harness::new();
        let dir = tempfile::tempdir().expect("trace dir");
        let trace = dir.path().join("launch.log");
        seed_child(
            &harness,
            "test-session",
            "prior-child",
            AgentLaunchState::Bound,
            Some(PaneId::from_parts(MuxName::Zellij, "terminal_3")),
        );
        append_trace(&trace, &new_pane_line("prior-child"));

        let err = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            let binder = bind_child_panes(&harness.store, &trace, "test-session");
            drop(binder);
        }))
        .expect_err("dropping without binding a new pane must fail");
        let message = panic_message(err);
        assert!(
            message.contains("matched no trigger")
                && message.contains("\\tnew-pane\\t with --name matching a child run"),
            "unexpected drop panic: {message}"
        );
    }

    #[test]
    fn bind_child_panes_binds_new_child_and_skips_prior_trace_entries() {
        let harness = Harness::new();
        let dir = tempfile::tempdir().expect("trace dir");
        let trace = dir.path().join("launch.log");
        seed_child(
            &harness,
            "test-session",
            "prior-child",
            AgentLaunchState::Bound,
            Some(PaneId::from_parts(MuxName::Zellij, "terminal_3")),
        );
        seed_child(
            &harness,
            "test-session",
            "fresh-child",
            AgentLaunchState::Starting,
            None,
        );
        append_trace(&trace, &new_pane_line("prior-child"));

        let binder = bind_child_panes(&harness.store, &trace, "test-session");
        append_trace(&trace, &new_pane_line("fresh-child"));
        let bound_pane = wait_for_bound_pane(&harness, "fresh-child")
            .expect("binder must bind the newly opened child pane");
        drop(binder);

        assert_eq!(
            bound_pane,
            PaneId::from_parts(MuxName::Zellij, "terminal_4"),
            "new child must receive the next pane slot after prior trace entries"
        );
        let agents = harness
            .store
            .runtime_projection(rimz::RuntimeScope::Audit)
            .expect("audit projection")
            .agents;
        let prior_agent = agents
            .iter()
            .find(|agent| agent.name.as_deref() == Some("prior-child"))
            .expect("prior child row");
        assert_eq!(
            prior_agent.pane.as_ref().map(|pane| &pane.pane_id),
            Some(&PaneId::from_parts(MuxName::Zellij, "terminal_3")),
            "prior child binding must stay untouched"
        );
    }
}
