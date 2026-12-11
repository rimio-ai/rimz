//! Hook subcommands. Installed hooks `exec` into these — stdout is the
//! agent decision channel; stderr is for diagnostics. The CLI marks the
//! whole subtree `hide = true` because users don't run it by hand.
//!
//! Ask hooks queue their payload and return the agent-native neutral no-op.
//! The drainer records `Waiting` when the agent has its own prompt surface;
//! the agent's UI stays the answer surface.

use std::io::{self, Read};
use std::path::{Path, PathBuf};

use anyhow::{Context, Result};
use clap::{Args, Subcommand};
use serde_json::Value;
use tracing::{debug, warn};

use super::{GlobalFlags, open_existing_store};
use rimz::Store;
use rimz::agents::{
    AgentDefinition, AgentHookClass, HookIngressAcceptance, HookIngressDecision, HookOutput,
    definition_by_kind,
};
use rimz::disk::lock::SharedAppendLock;
use rimz::hook_drain::{
    self, HookAgentPid, ancestor_matches_workspace, hook_agent_pid, process_frame,
    sibling_agent_pins,
};
use rimz::ids::EventId;
use rimz::store::ingress::{self, HookIngress};
use rimz::workspace::{self, WorkspaceResolver};

mod hook_install;
mod install;

#[cfg(test)]
mod tests;

pub(in crate::cli) use hook_install::{
    HookInstallMode, ensure_detected_agent_hooks, install_hooks_quietly,
};
pub(crate) use install::uninstall_managed_hooks;
use install::{run_install, run_uninstall};

/// How long Antigravity and later prompt-context replies (for delivered stage notices)
/// wait for the drainer before they return neutral on a miss; a first prompt's
/// Environment block is built here in the frontend.
const REPLY_WAIT: std::time::Duration = std::time::Duration::from_millis(1_200);
/// Sampling window for high-rate nested tool hooks, per session and class.
const HOOK_SAMPLE_WINDOW: std::time::Duration = std::time::Duration::from_secs(1);

#[derive(Debug, Args)]
pub struct HooksArgs {
    #[command(subcommand)]
    command: HooksSubcmd,
}

#[derive(Debug, Subcommand)]
enum HooksSubcmd {
    /// Receive a hook payload on stdin and route it through the agent
    /// adapter. Prints the agent-native stdout payload.
    #[command(hide = true)]
    Feed {
        #[arg(long)]
        source: String,
        /// Optional explicit event name. If absent, parsed from the payload.
        #[arg(long)]
        event: Option<String>,
    },
    #[command(hide = true)]
    Drain {
        #[arg(long)]
        project_root: PathBuf,
        #[arg(long)]
        once: bool,
    },
    #[command(hide = true)]
    Apply {
        #[arg(long)]
        recover_from: Option<String>,
        #[arg(long)]
        with_lifetime_lock: bool,
        #[arg(long, conflicts_with_all = ["recover_from", "with_lifetime_lock"])]
        stream: bool,
    },
    /// Install the adapter's hooks into the agent's per-user config file.
    /// Pass --dry-run to preview the config diff without writing files.
    /// Visible top-level command (not hidden) — the help text doubles as the
    /// install instruction.
    Install {
        /// Preview the hook config diff without writing files.
        #[arg(long)]
        dry_run: bool,
        /// Agent kind. Omit to install every detected agent.
        agent: Option<String>,
    },
    /// Remove the adapter's RimZ-managed hook block.
    Uninstall {
        /// Agent kind. Omit to remove every RimZ-managed hook set.
        agent: Option<String>,
    },
}

impl HooksArgs {
    #[cfg(unix)]
    pub(super) fn restore_owner_env(&self) -> io::Result<()> {
        use std::os::unix::process::CommandExt;

        let HooksSubcmd::Feed { source, .. } = &self.command else {
            return Ok(());
        };
        let Some(env) = rimz::agents::definition::hook_owner_env(source)? else {
            return Ok(());
        };
        let mut command = std::process::Command::new(std::env::current_exe()?);
        rimz::child_process::clear_env_preserving_coverage(&mut command);
        Err(command.args(std::env::args_os().skip(1)).envs(env).exec())
    }

    /// The low-cardinality command label and the agent it acts on — the hook
    /// `source` for `feed`, the named agent for install/uninstall — for the
    /// Sentry command scope.
    pub(crate) fn scope(&self) -> (&'static str, Option<&str>) {
        match &self.command {
            HooksSubcmd::Feed { source, .. } => ("hooks feed", Some(source.as_str())),
            HooksSubcmd::Drain { .. } => ("hooks drain", None),
            HooksSubcmd::Apply { .. } => ("hooks apply", None),
            HooksSubcmd::Install { agent, .. } => ("hooks install", agent.as_deref()),
            HooksSubcmd::Uninstall { agent } => ("hooks uninstall", agent.as_deref()),
        }
    }
}

pub fn run(args: HooksArgs, globals: &GlobalFlags) -> Result<()> {
    match args.command {
        HooksSubcmd::Feed { source, event } => run_feed(source, event, globals),
        HooksSubcmd::Drain { project_root, once } => run_drain(project_root, once),
        HooksSubcmd::Apply { stream: true, .. } => hook_drain::apply_stream(io::stdin()),
        HooksSubcmd::Apply {
            recover_from,
            with_lifetime_lock,
            stream: false,
        } => emit_reply(&hook_drain::apply_stdin(
            io::stdin(),
            recover_from.as_deref(),
            with_lifetime_lock,
        )?),
        HooksSubcmd::Install { agent, dry_run } => run_install(agent, dry_run),
        HooksSubcmd::Uninstall { agent } => run_uninstall(agent),
    }
}

fn reply_wait() -> std::time::Duration {
    test_duration("RIMZ_TEST_HOOK_REPLY_WAIT_MS", REPLY_WAIT)
}

fn hook_sample_window() -> std::time::Duration {
    test_duration("RIMZ_TEST_HOOK_SAMPLE_WINDOW_MS", HOOK_SAMPLE_WINDOW)
}

/// A product duration, replaced under `testkit` by the milliseconds in `name`.
fn test_duration(name: &str, default: std::time::Duration) -> std::time::Duration {
    #[cfg(feature = "testkit")]
    if let Some(ms) = std::env::var(name).ok().and_then(|raw| raw.parse().ok()) {
        return std::time::Duration::from_millis(ms);
    }
    #[cfg(not(feature = "testkit"))]
    let _ = name;
    default
}

fn run_drain(project_root: PathBuf, once: bool) -> Result<()> {
    let workspace =
        WorkspaceResolver::resolve_participant(&project_root, Some(project_root.clone()))?;
    let store =
        open_existing_store(&workspace)?.context("hook drainer requires an existing room")?;
    if once {
        let wait = test_duration(
            "RIMZ_TEST_HOOK_DRAIN_ONCE_WAIT_MS",
            std::time::Duration::from_secs(30),
        );
        hook_drain::drain_through(&store, 0, None, wait)?;
    } else {
        rimz::disk::capped_log::watch_own_stderr(store.paths(), &store.paths().hook_drainer_log());
        hook_drain::run(&store)?;
    }
    Ok(())
}

fn run_feed(source: String, event: Option<String>, globals: &GlobalFlags) -> Result<()> {
    let result = run_feed_inner(source.clone(), event.clone(), globals);
    if let Err(error) = &result {
        rimz::diag::hook_feed::append(&rimz::diag::hook_feed::Record {
            at: jiff::Timestamp::now(),
            source,
            event,
            error: format!("{error:#}"),
        });
    }
    result
}

fn run_feed_inner(source: String, event: Option<String>, globals: &GlobalFlags) -> Result<()> {
    let resolved_agent_pid = hook_agent_pid(&source);
    let raw_agent_pid = resolved_agent_pid.map(HookAgentPid::pid);
    let adapter = definition_by_kind(&source);
    let ingress = adapter
        .as_ref()
        .ok()
        .map(|adapter| adapter.hook_ingress(raw_agent_pid));
    if let Some(HookIngressDecision::Ignore(reason)) = ingress.as_ref() {
        debug!(
            source = %source,
            reason = reason.as_str(),
            "hooks feed: suppressed by adapter ingress policy",
        );
        return Ok(());
    }

    let agent = match adapter {
        Ok(agent) => agent,
        Err(err)
            if rimz::agents::plugins::loaded()
                .errors
                .iter()
                .any(|load_error| load_error.kind_hint.as_deref() == Some(source.as_str())) =>
        {
            warn!(source, error = %err, "hooks feed: invalid agent plugin skipped");
            return Ok(());
        }
        Err(err) => return Err(err.into()),
    };
    let acceptance = match ingress {
        Some(HookIngressDecision::Accept(acceptance)) => acceptance,
        Some(HookIngressDecision::Ignore(_)) => return Ok(()),
        None => HookIngressAcceptance::agent(raw_agent_pid),
    };
    let mut ingress_owner = acceptance.owner;
    let scan = |cwd: &Path| sibling_agent_pins(&source, cwd);
    // A daemon's environment is unattributable: it can carry a valid workspace
    // pin for the unrelated room that launched the shared daemon. Daemon-owned
    // hooks never consult it. Pane-owned hooks keep the env pin first and use
    // sibling recovery when a daemon route cannot be classified.
    let mut env = hook_drain::capture_ingress_env(ingress_owner);
    let pinned_root = (globals.root.is_none()
        && ingress_owner.kind != rimz::RuntimeOwnerKind::Daemon)
        .then(|| {
            workspace::verify_pin(
                env.get(workspace::ENV_WORKSPACE_ID)?,
                Path::new(env.get(workspace::ENV_PROJECT_ROOT)?),
            )
        })
        .flatten();
    let project_root = if let Some(root) = pinned_root {
        root
    } else if ingress_owner.kind == rimz::RuntimeOwnerKind::Daemon {
        WorkspaceResolver::resolve_daemon_participant_with_pin_recovery(
            ".",
            globals.root.clone(),
            &scan,
        )?
        .project_root
    } else {
        WorkspaceResolver::resolve_participant_with_pin_recovery(".", globals.root.clone(), &scan)?
            .project_root
    };
    let mut buf = String::new();
    io::stdin()
        .read_to_string(&mut buf)
        .context("reading hook stdin")?;
    let payload: Value = if buf.trim().is_empty() {
        Value::Null
    } else {
        serde_json::from_str(&buf).context("parsing hook payload")?
    };
    if agent.is_foreign_hook_payload(&payload) {
        return Ok(());
    }
    let event_name = event
        .or_else(|| {
            payload
                .get("hook_event_name")
                .or_else(|| payload.get("hookEventName"))
                .and_then(Value::as_str)
                .map(ToOwned::to_owned)
        })
        .unwrap_or_else(|| "unknown".to_owned());
    let mut reply = agent.payload_hook_reply(&event_name, &payload);
    let paths = rimz::StatePaths::for_project_root(&project_root)?;
    let runtime = rimz::RuntimePaths::for_state(&paths)?;
    let Some(store) = Store::open_existing(paths, runtime) else {
        warn!(
            "rimz hooks feed: no room at {}; ignoring {} (run `rimz start` there)",
            project_root.display(),
            event_name,
        );
        return emit_reply(&reply);
    };
    // A hook without `RIMZ_AGENT_PID` must not adopt an ancestor from another
    // verified room in the same state world (such as a host agent pane above
    // `xtask sandbox in`). Clear the owner pid and `RIMZ_AGENT_PID` before
    // building the ingress frame so replay copies neither liveness nor env.
    if matches!(resolved_agent_pid, Some(HookAgentPid::Ancestor(_)))
        && ingress_owner.kind != rimz::RuntimeOwnerKind::Daemon
        && ingress_owner
            .pid
            .is_some_and(|pid| !ancestor_matches_workspace(pid, &store.paths().workspace_id))
    {
        ingress_owner.pid = None;
        env.remove("RIMZ_AGENT_PID");
    }
    env.extend(workspace::pin_env(
        &store.paths().workspace_id,
        &project_root,
    ));
    let reminder = claim_reminder(&store, agent, ingress_owner.kind, &event_name, &payload);
    let sampled_class = agent.sampled_hook_class(&event_name, &payload);
    let session = payload_session(&payload)
        .map(str::trim)
        .filter(|session| !session.is_empty());
    let now = jiff::Timestamp::now();
    let kind = agent.spec().kind_id();
    if let (Some(class), Some(session)) = (sampled_class.as_deref(), session) {
        if reminder.is_some() {
            ingress::record_sampled(store.runtime_paths(), &kind, session, class, now);
        } else if !ingress::admit_sampled(
            store.runtime_paths(),
            &kind,
            session,
            class,
            now,
            hook_sample_window(),
        ) {
            let context = attach_context(
                &store,
                agent,
                ingress_owner.kind,
                &event_name,
                &payload,
                None,
            );
            if context != rimz::agents::HookReply::Silent {
                reply = context;
            }
            return emit_reply(&reply);
        }
    }
    let queued = agent
        .queued_hook_payload(&event_name, &payload)
        .and_then(|queued| serde_json::to_string(&queued).ok());
    let frame = HookIngress {
        soft_compact_claim: reminder.clone(),
        boot_id: rimz::proc::boot_id(),
        schema_version: "1".to_owned(),
        event_id: EventId::new(),
        ts: now,
        source: kind.clone(),
        event: Some(event_name.clone()),
        payload: queued.unwrap_or(buf),
        cwd: match Path::new(".").canonicalize() {
            Ok(cwd) => cwd,
            Err(error) if error.kind() == io::ErrorKind::NotFound => {
                let lexical = std::env::current_dir()
                    .ok()
                    .or_else(|| {
                        std::env::var_os("PWD")
                            .map(PathBuf::from)
                            .filter(|cwd| cwd.is_absolute())
                    })
                    .unwrap_or_else(|| project_root.clone());
                rimz::utils::path::normalize_path_lexical(&lexical)
            }
            Err(error) => return Err(error.into()),
        },
        hook_pid: std::process::id(),
        env,
    };
    let first_prompt =
        check_first_prompt_claim(&store, agent, ingress_owner, &event_name, &payload);
    let unpinned_scoped = frame
        .env
        .get(rimz::config::Isolation::ENV)
        .map(String::as_str)
        == Some("scoped")
        && !frame
            .env
            .contains_key(rimz::config::Isolation::SCOPED_HOST_PATHS_ENV);
    let sandbox_connection = if rimz::config::Isolation::in_mount_view(&frame.env)
        || unpinned_scoped
    {
        match (!unpinned_scoped).then(|| hook_drain::Connection::connect(&store)) {
            Some(Ok(connection)) => Some(connection),
            connection => {
                if let Some(Err(error)) = connection {
                    debug!(%error, "hooks feed: host drainer unavailable; applying in caller view");
                }
                let inline =
                    hook_drain::with_frame_env(&frame, hook_drain::FrameAttempt::First, || {
                        process_frame(&store, &frame, &[])
                    })?;
                if sampled_class.is_none()
                    && let Some(session) = session
                {
                    ingress::clear_sampled(store.runtime_paths(), &kind, session);
                }
                if inline != rimz::agents::HookReply::Silent {
                    reply = inline;
                }
                spend_side_conversation_claim(
                    &store,
                    agent,
                    ingress_owner,
                    &event_name,
                    &payload,
                    &frame.env,
                );
                if let Some(claim) = first_prompt {
                    let block = (reply == rimz::agents::HookReply::Silent)
                        .then(|| sample_frontend_runtime_env(&frame, &source))
                        .flatten();
                    if claim.spend()
                        && let Some(block) = block
                    {
                        reply = attach_prompt_context_reply(agent, &event_name, &block);
                    }
                }
                let context = attach_context(
                    &store,
                    agent,
                    ingress_owner.kind,
                    &event_name,
                    &payload,
                    reminder.as_ref(),
                );
                if context != rimz::agents::HookReply::Silent {
                    reply = context;
                }
                return emit_reply(&reply);
            }
        }
    } else {
        None
    };
    let through = {
        let lock = SharedAppendLock::acquire(&store.paths().hook_ingress_lock)?;
        ingress::append(store.paths(), &frame, &lock)?
    };
    if sampled_class.is_none()
        && let Some(session) = session
    {
        ingress::clear_sampled(store.runtime_paths(), &kind, session);
    }
    spend_side_conversation_claim(
        &store,
        agent,
        ingress_owner,
        &event_name,
        &payload,
        &frame.env,
    );
    if let Some(claim) = first_prompt {
        nudge_or_drain(&store, sandbox_connection, through);
        let block = sample_frontend_runtime_env(&frame, &source);
        if claim.spend()
            && let Some(block) = block
        {
            reply = attach_prompt_context_reply(agent, &event_name, &block);
        }
        return emit_reply(&reply);
    }
    if agent.waits_for_hook_reply(&event_name) {
        let receipt = match sandbox_connection {
            Some(connection) => connection.reply(through, frame.event_id, reply_wait()),
            None => hook_drain::drain_through(&store, through, Some(frame.event_id), reply_wait()),
        };
        match receipt {
            Ok(receipt) => {
                if let Some(payload) = receipt.reply {
                    reply = rimz::agents::HookReply::Json(payload);
                }
            }
            Err(error) => debug!(%error, "hooks feed: prompt context was late"),
        }
        let context = attach_context(
            &store,
            agent,
            ingress_owner.kind,
            &event_name,
            &payload,
            reminder.as_ref(),
        );
        if context != rimz::agents::HookReply::Silent {
            reply = context;
        }
        return emit_reply(&reply);
    }
    let context = attach_context(
        &store,
        agent,
        ingress_owner.kind,
        &event_name,
        &payload,
        reminder.as_ref(),
    );
    if context != rimz::agents::HookReply::Silent {
        reply = context;
    }
    nudge_or_drain(&store, sandbox_connection, through);
    emit_reply(&reply)
}

fn nudge_or_drain(store: &Store, sandbox_connection: Option<hook_drain::Connection>, through: u64) {
    if let Some(connection) = sandbox_connection {
        if let Err(error) = connection.nudge(through) {
            debug!(%error, "hooks feed: host drainer nudge failed");
        }
        return;
    }
    if let Err(error) = hook_drain::nudge(store, through) {
        warn!(%error, "hooks feed: drainer unavailable; draining inline");
        if let Err(error) = hook_drain::drain_through(store, through, None, reply_wait()) {
            warn!(%error, "hooks feed: inline drain failed");
        }
    }
}

/// Whether this hook's launch gets the prompt-time Environment block from the frontend. A
/// daemon-owned hook's environment belongs to the daemon, so it says nothing of the launch.
fn runtime_env_launch(agent: &AgentDefinition, owner: rimz::agents::HookIngressOwner) -> bool {
    agent.spec().capabilities.prompt_context
        && owner.kind != rimz::RuntimeOwnerKind::Daemon
        && rimz::utils::env::var(rimz::harness::launch::ENV_RUNTIME_ENV).as_deref() == Ok("1")
}

/// Spends a side conversation's first-prompt claim after its `SessionStart` frame is durable, so
/// the side session's first prompt gets no Environment block. Pre-filters with the adapter's pure
/// predicate so other `SessionStart` events run no adapter decode or provider I/O.
fn spend_side_conversation_claim(
    store: &Store,
    agent: &AgentDefinition,
    owner: rimz::agents::HookIngressOwner,
    event: &str,
    payload: &Value,
    env: &std::collections::BTreeMap<String, String>,
) {
    if event != "SessionStart"
        || !runtime_env_launch(agent, owner)
        || !agent.may_start_side_conversation(event, payload)
    {
        return;
    }
    let Ok(decoded) = agent.decode_hook(event, payload, env) else {
        return;
    };
    let Some(session) = decoded
        .lifecycle()
        .filter(|observation| {
            observation.origin == Some(rimz::agents::SessionOrigin::SideConversation)
        })
        .and_then(|observation| observation.agent_id.as_deref())
    else {
        return;
    };
    if let Some(claim) = rimz::harness::runtime_env::Claim::check(
        store.runtime_paths(),
        agent.spec().kind,
        session,
        owner.pid,
    ) {
        let _ = claim.spend();
    }
}

/// The unspent first-prompt claim of a root agent's prompt, on a launch that gets the block.
fn check_first_prompt_claim(
    store: &Store,
    agent: &AgentDefinition,
    owner: rimz::agents::HookIngressOwner,
    event: &str,
    payload: &Value,
) -> Option<rimz::harness::runtime_env::Claim> {
    if event != "UserPromptSubmit" || !runtime_env_launch(agent, owner) || native_child(payload) {
        return None;
    }
    let session = payload_session(payload).filter(|session| !session.is_empty())?;
    rimz::harness::runtime_env::Claim::check(
        store.runtime_paths(),
        agent.spec().kind,
        session,
        owner.pid,
    )
}

/// The Environment block for the seat the launch environment names, sampling git at the hook's
/// worktree root and the team listing at `scratch::nearest_team_checkout` from the frame's cwd.
fn sample_frontend_runtime_env(frame: &HookIngress, source: &str) -> Option<String> {
    let workspace = WorkspaceResolver::resolve_hook(&frame.cwd, false, &frame.env, &|cwd| {
        sibling_agent_pins(source, cwd)
    })
    .inspect_err(|error| warn!(%error, "hooks feed: no worktree root for the runtime environment"))
    .ok()?;
    let seat = |name| {
        rimz::utils::env::var(name)
            .ok()
            .filter(|value| !value.is_empty())
    };
    let team = seat(rimz::harness::launch::ENV_TEAM);
    let role = seat(rimz::harness::launch::ENV_AGENT_ROLE);
    let profile = seat(rimz::harness::launch::ENV_AGENT_PROFILE);
    rimz::harness::runtime_env::sample(
        &workspace,
        &frame.cwd,
        team.as_deref(),
        role.as_deref(),
        [profile.as_deref()],
    )
}

fn attach_prompt_context_reply(
    agent: &AgentDefinition,
    event: &str,
    block: &str,
) -> rimz::agents::HookReply {
    let mut decoded = HookOutput::new(rimz::agents::ClassifiedHook {
        class: AgentHookClass::Unknown,
        ask_kind: None,
        event_name: event.to_owned(),
    });
    agent.attach_prompt_context(&mut decoded, block);
    decoded.reply().clone()
}

/// Whether `event` is the adapter's hook-context reply event fired for the root agent.
fn root_context_event(agent: &AgentDefinition, event: &str, payload: &Value) -> bool {
    agent
        .spec()
        .capabilities
        .hook_context
        .is_some_and(|reply| reply.event() == event)
        && !native_child(payload)
}

/// A native subagent's payload carries a non-empty `agent_id`.
fn native_child(payload: &Value) -> bool {
    payload
        .get("agent_id")
        .and_then(Value::as_str)
        .is_some_and(|id| !id.is_empty())
}

fn payload_session(payload: &Value) -> Option<&str> {
    payload
        .get("session_id")
        .or_else(|| payload.get("sessionId"))
        .or_else(|| payload.get("conversation_id"))
        .or_else(|| payload.get("conversationId"))
        .and_then(Value::as_str)
}

/// Takes the smart-compaction reminder the host pass armed for this hook's agent, from a carrier
/// that reads the reply. The take is the claim: the caller carries it on the ingress frame for
/// the apply side to record, and [`attach_context`] renders it. A daemon-owned hook's
/// environment belongs to the daemon, so it claims by the payload's session key alone.
fn claim_reminder(
    store: &Store,
    agent: &AgentDefinition,
    owner: rimz::RuntimeOwnerKind,
    event: &str,
    payload: &Value,
) -> Option<rimz::store::event::SoftCompactClaim> {
    if !root_context_event(agent, event, payload) || !agent.reads_hook_reply(payload) {
        return None;
    }
    let launch_id = (owner != rimz::RuntimeOwnerKind::Daemon)
        .then(|| rimz::utils::env::var(rimz::harness::launch::ENV_AGENT_ID).ok())
        .flatten();
    rimz::harness::soft_compact::claim_pending(
        store.runtime_paths(),
        &agent.spec().kind_id(),
        launch_id.as_deref(),
        payload_session(payload),
    )
}

/// The hook-context reply for the root agent's hook-context event: the supervised run's deadline
/// rung it claims and the claimed smart-compaction `reminder`, each its own wrapped block in one
/// reply, the rung first. A daemon-owned hook's reminder names the bare compact command, since the
/// daemon's environment says nothing of this session's tools.
fn attach_context(
    store: &Store,
    agent: &AgentDefinition,
    owner: rimz::RuntimeOwnerKind,
    event: &str,
    payload: &Value,
    reminder: Option<&rimz::store::event::SoftCompactClaim>,
) -> rimz::agents::HookReply {
    use rimz::harness::launch_reminders::wrap_hook_context;

    if !root_context_event(agent, event, payload) {
        return rimz::agents::HookReply::Silent;
    }
    let mut decoded = HookOutput::new(rimz::agents::ClassifiedHook {
        class: AgentHookClass::Unknown,
        ask_kind: None,
        event_name: event.to_owned(),
    });
    let carries_stop = agent
        .spec()
        .capabilities
        .hook_context
        .is_some_and(|reply| reply.carries_stop());
    let mut blocks = Vec::new();
    if let Some(run_id) = rimz::utils::env::var("RIMZ_RUN_ID")
        .ok()
        .and_then(|id| rimz::RunId::parse(&id).ok())
        && let Err(error) = rimz::harness::run::claim_rung(
            store.paths(),
            &run_id,
            jiff::Timestamp::now(),
            |record| rimz::harness::run::result_file::seen(store, record),
            |record, rung, result_file| {
                if matches!(rung, rimz::harness::deadline::Rung::Stop { .. }) && !carries_stop {
                    return false;
                }
                if record
                    .agent_id
                    .as_deref()
                    .zip(payload_session(payload))
                    .is_some_and(|(owner, session)| owner != session)
                {
                    return false;
                }
                let block = wrap_hook_context(&rung.text(result_file));
                let attached = agent.attach_hook_context(&mut decoded, &block);
                if attached {
                    blocks.push(block);
                }
                attached
            },
        )
    {
        warn!(%run_id, %error, "hooks feed: failed to claim deadline context");
    }
    if reminder.is_some() {
        let self_compact_tool = owner != rimz::RuntimeOwnerKind::Daemon
            && rimz::utils::env::var(rimz::harness::launch::ENV_SELF_COMPACT_TOOL).as_deref()
                == Ok("1");
        blocks.push(wrap_hook_context(&rimz::agents::compact_reminder(
            self_compact_tool,
        )));
        agent.attach_hook_context(&mut decoded, &blocks.join("\n\n"));
    }
    decoded.reply().clone()
}

fn emit_reply(reply: &rimz::agents::HookReply) -> Result<()> {
    if let rimz::agents::HookReply::Json(payload) = reply {
        let rendered = serde_json::to_string(payload)?;
        #[expect(clippy::print_stdout, reason = "hook stdout is the decision channel")]
        {
            println!("{rendered}");
        }
    }
    Ok(())
}
