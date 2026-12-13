//! The runner `rimz mcp serve` is handed: it carries out each tool call by
//! calling the library function that owns the job, the one the CLI command of
//! the same job prints, and answers with the value that function returns. The
//! launch-bearing tools (`is_forwarded_tool`) run in a one-shot `rimz mcp
//! run-one` child; every other tool runs in the server's process. Nothing here
//! writes to stdout, which is the protocol's channel, or ends the process,
//! which serves every tool of the agent. A process-wide memo outlives the call:
//! a tool that writes what one caches (the loop config's `LOOP_MEMO`, the
//! machine config's `LOAD_MEMO`) invalidates it, as the server does after each
//! one-shot child, and a claim stamped with the server's pid reads as live
//! until the server exits. `tasks`, `join`, and `stop` act on what the agent
//! started, and `stop` also withdraws the caller's own raised ask, by an id
//! `start` defines and only on what `owned` traces back to the caller.

mod ask;
mod blackboard;
mod control;
mod join;
mod layout;
mod lsp;
mod message;
mod notes;
mod notices;
mod owned;
mod room;
mod schedule;
mod start;
mod stop;
mod subagent;
mod submit;
mod tasks;
mod wait;
mod workflow;

use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, MutexGuard};
use std::time::Instant;

use crate::mcp::catalog::Call;
use crate::mcp::{Answer, Failure, Runner};
use crate::reload::RoomBuildFollower;

pub(crate) use schedule::book_for_run;
pub use start::{Start, TaskKind};

/// The tools of one server: its start directory, which a call's relative
/// `cwd` and a call without one resolve against, and the room its pane pin
/// names, both read once at its start, with the follower of that room's
/// build.
pub struct Tools {
    start_dir: PathBuf,
    pinned_room: Option<PathBuf>,
    follower: Option<Mutex<RoomBuildFollower>>,
}

impl Tools {
    /// The tools of a server whose start directory is `start_dir`, the
    /// launch directory `serve --launch-env` reads, or else the directory the
    /// process started in.
    pub fn new(start_dir: Option<PathBuf>) -> Arc<Self> {
        let pinned_room = crate::launcher::checkout::pinned_room_root();
        let follower = pinned_room.as_deref().map(|root| {
            Mutex::new(RoomBuildFollower::new(
                &crate::ids::WorkspaceId::from_project_root(root),
            ))
        });
        Arc::new(Self {
            start_dir: start_dir.unwrap_or_else(|| {
                crate::utils::env::current_dir().unwrap_or_else(|_| PathBuf::from("."))
            }),
            pinned_room,
            follower,
        })
    }

    /// Build a one-shot runner for a forwarded host MCP tool call with explicit
    /// start directory and optional pinned room root.
    fn with_roots(start_dir: PathBuf, pinned_room: Option<PathBuf>) -> Self {
        Self {
            start_dir,
            pinned_room,
            follower: None,
        }
    }

    fn follower(&self) -> Option<MutexGuard<'_, RoomBuildFollower>> {
        let follower = self.follower.as_ref()?;
        Some(
            follower
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner),
        )
    }

    /// The directory a call runs in: its `cwd` against the start directory,
    /// or the start directory, as its physical path, the one a command started
    /// there reads from `getcwd`.
    fn dir(&self, cwd: Option<&Path>) -> Result<PathBuf, Failure> {
        let dir = match cwd {
            Some(cwd) if crate::sandbox::is_forwarded() => {
                let mapped = crate::sandbox::map_caller_path(cwd);
                if mapped.is_absolute() {
                    mapped
                } else {
                    self.start_dir.join(mapped)
                }
            }
            Some(cwd) => self.start_dir.join(cwd),
            None => self.start_dir.clone(),
        };
        std::fs::canonicalize(&dir)
            .ok()
            .filter(|dir| dir.is_dir())
            .ok_or_else(|| Failure::new(format!("no directory {}", dir.display())))
    }

    /// Resolve `cwd` as a checkout root for a top-level workflow start or booking: an existing
    /// directory equal to the `worktree_root` a start from inside it would record.
    fn checkout_dir(&self, cwd: &Path, field: &str) -> Result<PathBuf, Failure> {
        let dir = self.dir(Some(cwd))?;
        let root = crate::workspace::WorkspaceResolver::resolve(&dir, None)
            .map_err(anyhow::Error::from)?
            .worktree_root;
        if root != dir {
            return Err(Failure::new(format!(
                "`{field}` {} is below checkout root {}; pass that checkout root, or pass `cwd` \
                 to a script's `workflow` call to work below it",
                dir.display(),
                root.display(),
            )));
        }
        Ok(dir)
    }

    fn run_local(&self, call: Call, cancelled: &dyn Fn() -> bool) -> Answer {
        let answered = match call {
            Call::Lsp(args) => lsp::run(self, &args),
            Call::Shell(args) => wait::shell(self, &args),
            Call::Watch(args) => wait::watch(self, &args),
            Call::Subagent(args) => subagent::launch(self, &args),
            Call::Agent(args) => layout::launch_agent(self, &args),
            Call::Team(args) => layout::launch_team(self, &args),
            Call::Workflow(args) => workflow::start(self, &args),
            Call::Schedule(args) => schedule::book(self, &args),
            Call::Message(args) => message::send(self, &args),
            Call::Ask(args) => ask::arm(self, &args),
            Call::Tasks(args) => tasks::tasks(self, &args),
            Call::Join(args) => join::join(self, &args, cancelled),
            Call::Stop(args) => stop::stop(self, &args),
            Call::SelfStop(args) => control::stop(self, &args),
            Call::SelfCompact(args) => control::compact(self, &args),
            Call::SelfMolt(args) => control::molt(self, &args),
            Call::Notes(args) => notes::add(self, args),
            Call::BlackboardFlip(args) => blackboard::flip(self, &args),
            Call::BlackboardRecord(args) => blackboard::record(self, &args),
            Call::Submit(args) => submit::submit(self, &args),
            Call::Guide(_) => Err(Failure::new("the server answers guide itself")),
        };
        answered.unwrap_or_else(Answer::Failure)
    }

    fn run_host_one_shot(&self, tool: &str, raw_arguments: serde_json::Value) -> Answer {
        use std::io::Write as _;
        use std::process::Stdio;

        use crate::sandbox::relay::{McpAnswerWire, McpOneShotRequest};

        let payload = McpOneShotRequest {
            tool: tool.to_owned(),
            arguments: raw_arguments,
            start_dir: self.start_dir.clone(),
            pinned_room: self.pinned_room.clone(),
            caller_view: None,
            view_cwd: None,
        };
        let payload_bytes = match serde_json::to_vec(&payload) {
            Ok(bytes) => bytes,
            Err(err) => {
                return Answer::Failure(Failure::new(format!("encoding host MCP request: {err}")));
            }
        };

        let mut cmd = crate::child_process::command(crate::proc::rimz_exe());
        cmd.args(["mcp", "run-one"])
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped());
        #[cfg(unix)]
        std::os::unix::process::CommandExt::process_group(&mut cmd, 0);

        let mut child = match cmd.spawn() {
            Ok(child) => child,
            Err(err) => {
                return Answer::Failure(Failure::new(format!("starting host MCP runner: {err}")));
            }
        };

        if let Some(mut stdin) = child.stdin.take() {
            let _ = stdin.write_all(&payload_bytes);
        }
        let output = match child.wait_with_output() {
            Ok(output) => output,
            Err(err) => {
                return Answer::Failure(Failure::new(format!(
                    "waiting for host MCP runner: {err}"
                )));
            }
        };

        match serde_json::from_slice::<McpAnswerWire>(output.stdout.trim_ascii()) {
            Ok(wire) => {
                if !output.stderr.is_empty() {
                    let _ = std::io::stderr().write_all(&output.stderr);
                }
                wire.into_answer()
            }
            Err(_) => {
                let stderr = String::from_utf8_lossy(&output.stderr);
                let detail = stderr.trim();
                let message = if detail.is_empty() {
                    format!("host MCP runner failed ({})", output.status)
                } else {
                    detail.to_owned()
                };
                Answer::Failure(Failure::new(message))
            }
        }
    }
}

/// Whether `tool` belongs to the closed set of launch-bearing MCP tools run
/// through one-shot `rimz mcp run-one` (directly on the host or across
/// `RIMZ_HOST_RELAY` inside a mount view).
pub fn is_forwarded_tool(tool: &str) -> bool {
    matches!(
        tool,
        "agent" | "team" | "subagent" | "workflow" | "schedule" | "message" | "self_molt"
    )
}

/// Run a single forwarded MCP tool call decoded from `input` JSON and return
/// its serialized [`crate::sandbox::relay::McpAnswerWire`] JSON.
pub fn run_one_shot(input: &str) -> Result<String, String> {
    use crate::sandbox::relay::{McpAnswerWire, McpOneShotRequest};

    let req: McpOneShotRequest =
        serde_json::from_str(input).map_err(|err| format!("decoding MCP request: {err}"))?;
    if !is_forwarded_tool(&req.tool) {
        let wire = McpAnswerWire::from_answer(Answer::Failure(Failure::new(format!(
            "MCP tool `{}` is not forwarded by the host launch relay",
            req.tool
        ))));
        return serde_json::to_string(&wire).map_err(|err| err.to_string());
    }
    if let Some(caller_view) = req.caller_view {
        crate::sandbox::install_forwarded_session(
            crate::sandbox::ForwardedSession::without_verify(caller_view, req.view_cwd),
        );
    }
    let Some(tool) = crate::mcp::catalog::find_tool(&req.tool) else {
        let wire = McpAnswerWire::from_answer(Answer::Failure(Failure::new(format!(
            "unknown tool: {:?}",
            req.tool
        ))));
        return serde_json::to_string(&wire).map_err(|err| err.to_string());
    };
    let answer = match tool.call(req.arguments) {
        Ok(call) => {
            let tools = Tools::with_roots(req.start_dir, req.pinned_room);
            tools.run_local(call, &|| false)
        }
        Err(failure) => Answer::Failure(failure),
    };
    serde_json::to_string(&McpAnswerWire::from_answer(answer)).map_err(|err| err.to_string())
}

impl Runner for Tools {
    fn run(
        &self,
        tool: &str,
        raw_arguments: serde_json::Value,
        call: Call,
        cancelled: &dyn Fn() -> bool,
    ) -> Answer {
        if is_forwarded_tool(tool) {
            let answer = if crate::config::Isolation::process_in_mount_view() {
                let ignore_hangup = matches!(call, Call::SelfMolt(_));
                crate::sandbox::relay::forward_mcp(
                    tool,
                    raw_arguments,
                    &self.start_dir,
                    self.pinned_room.as_deref(),
                    ignore_hangup,
                    cancelled,
                )
                .unwrap_or_else(Answer::Failure)
            } else {
                self.run_host_one_shot(tool, raw_arguments)
            };
            crate::config::forget_loop_memos();
            return answer;
        }
        self.run_local(call, cancelled)
    }

    fn poll_build(&self, now: Instant) -> Option<PathBuf> {
        self.follower()?.poll_if_due(now)
    }

    fn next_build_poll(&self) -> Option<Instant> {
        Some(self.follower()?.next_poll())
    }

    fn recheck_build(&self) -> Option<PathBuf> {
        self.follower()?.recheck()
    }
}

/// Replace this process with its own binary under the parent's variables the
/// server's environment lacks, so each call resolves the agent, home, and room
/// its parent names; a process that already holds every one of them goes on.
/// The parent's environment being unreadable, or the restart failing, leaves
/// the server on its own environment, with a warning.
pub fn restore_parent_env() {
    #[cfg(unix)]
    {
        use std::os::unix::process::CommandExt;

        let Some(parent) = crate::proc::environ(std::os::unix::process::parent_id()) else {
            tracing::warn!(
                "rimz mcp serve: the parent's environment is unreadable; calls run with the server's own"
            );
            return;
        };
        let lacking: Vec<(String, String)> = parent
            .into_iter()
            .filter(|(name, _)| crate::utils::env::process::var_os(name).is_none())
            .collect();
        if lacking.is_empty() {
            return;
        }
        let err = crate::utils::env::process::current_exe().map_or_else(
            |err| err,
            |exe| {
                crate::child_process::command(exe)
                    .args(crate::utils::env::process::args_os().skip(1))
                    .envs(lacking)
                    .exec()
            },
        );
        tracing::warn!(%err, "rimz mcp serve: restarting under the parent's environment; calls run with the server's own");
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::sandbox::CallerView;
    use crate::sandbox::relay::{McpAnswerWire, McpOneShotRequest};

    #[test]
    fn forwarded_tools_match_catalog_set() {
        let forwarded: Vec<&str> = crate::mcp::catalog::TOOLS
            .iter()
            .filter(|tool| is_forwarded_tool(tool.name))
            .map(|tool| tool.name)
            .collect();
        assert_eq!(
            forwarded,
            vec![
                "subagent",
                "agent",
                "team",
                "workflow",
                "schedule",
                "message",
                "self_molt",
            ]
        );
    }

    #[test]
    fn run_one_shot_refuses_non_forwarded_tool() {
        for tool in ["shell", "lsp", "notes", "stop"] {
            let req = McpOneShotRequest {
                tool: tool.to_owned(),
                arguments: serde_json::json!({}),
                start_dir: PathBuf::from("."),
                pinned_room: None,
                caller_view: Some(CallerView {
                    temp_unit_dir: None,
                    host_bound_paths: Vec::new(),
                }),
                view_cwd: None,
            };
            let raw = run_one_shot(&serde_json::to_string(&req).unwrap()).unwrap();
            let answer: McpAnswerWire = serde_json::from_str(&raw).unwrap();
            match answer {
                McpAnswerWire::Failure { error, .. } => {
                    assert!(
                        error.contains(tool) && error.contains("not forwarded"),
                        "expected refusal naming `{tool}`, got: {error:?}"
                    );
                }
                other => panic!("expected failure for non-forwarded tool `{tool}`, got: {other:?}"),
            }
        }
    }

    #[test]
    fn run_one_shot_host_payload_leaves_forwarded_view_unset() {
        let host_json = serde_json::json!({
            "tool": "schedule",
            "arguments": {},
            "start_dir": ".",
            "pinned_room": null,
        })
        .to_string();
        let raw = run_one_shot(&host_json).expect("host payload without caller_view should decode");
        assert!(
            !crate::sandbox::is_forwarded(),
            "host run_one_shot must not install a forwarded mount-view session"
        );
        let answer: McpAnswerWire = serde_json::from_str(&raw).unwrap();
        assert!(
            matches!(answer, McpAnswerWire::Failure { .. }),
            "expected argument failure wire, got: {answer:?}"
        );

        let relay_json = serde_json::json!({
            "tool": "schedule",
            "arguments": {},
            "start_dir": ".",
            "pinned_room": null,
            "caller_view": {"temp_unit_dir": null, "host_bound_paths": []},
            "view_cwd": null,
        })
        .to_string();
        let relay_req: McpOneShotRequest =
            serde_json::from_str(&relay_json).expect("legacy relay payload should decode");
        assert!(
            relay_req.caller_view.is_some(),
            "legacy relay payload with caller_view object must decode as Some"
        );
    }

    #[test]
    fn mcp_answer_wire_round_trips_all_variants() {
        let mut data = serde_json::Map::new();
        data.insert("id".to_owned(), serde_json::json!("schedule:nightly"));
        let mut extra = serde_json::Map::new();
        extra.insert("warnings".to_owned(), serde_json::json!(["heads up"]));
        let cases = [
            (
                Answer::Data(data.clone()),
                Answer::Data(data),
                serde_json::json!({"kind": "data", "data": {"id": "schedule:nightly"}}),
            ),
            (
                Answer::Text("plain answer".to_owned()),
                Answer::Text("plain answer".to_owned()),
                serde_json::json!({"kind": "text", "text": "plain answer"}),
            ),
            (
                Answer::Failure(Failure {
                    error: "something broke".to_owned(),
                    hint: Some("try again".to_owned()),
                    extra: extra.clone(),
                }),
                Answer::Failure(Failure {
                    error: "something broke".to_owned(),
                    hint: Some("try again".to_owned()),
                    extra,
                }),
                serde_json::json!({
                    "kind": "failure",
                    "error": "something broke",
                    "hint": "try again",
                    "extra": {"warnings": ["heads up"]},
                }),
            ),
        ];
        for (input, expected, expected_json) in cases {
            let wire = McpAnswerWire::from_answer(input);
            let encoded = serde_json::to_string(&wire).unwrap();
            assert_eq!(
                serde_json::from_str::<serde_json::Value>(&encoded).unwrap(),
                expected_json,
                "wire JSON mismatch for {encoded}"
            );
            let decoded: McpAnswerWire = serde_json::from_str(&encoded).unwrap();
            assert_eq!(
                decoded.into_answer(),
                expected,
                "round-trip mismatch for {encoded}"
            );
        }
    }
}
