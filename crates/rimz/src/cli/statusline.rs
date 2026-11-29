//! Statusline datasource. A provider's managed statusline command invokes
//! `rimz statusline feed`: it captures the rich JSON on stdin, persists the
//! per-session agent-context sidecar, then passes the JSON unchanged to any
//! wrapped user command and forwards its stdout + exit code so the user's
//! statusline renders exactly as before.
//!
//! Context persistence opens an existing room's Store handle for runtime paths,
//! then uses short sidecar locks and atomic writes. A wrapped command adds one
//! child. A payload whose adapter reports the agent at rest also appends a rest
//! report to hook ingress and nudges a drainer, which decides it in log order
//! with the hooks. No payload waits on a drainer, drains inline, takes the
//! workspace lock, or opens the event log.
//! Main-session prices load only when the adapter needs token pricing.
//!
//! Stdio discipline: stdout is reserved for the wrapped command's output (what
//! Claude renders); diagnostics go to stderr via `tracing`. The wrapped child's
//! stdio is fully piped — never the inherited variant (the hook-stdout CI
//! invariant) — so its stderr can't leak onto the statusline and the parent
//! stays in control.
//!
//! No pane stamping: the sidecar keys on the provider's session/conversation
//! id, and the lifecycle-event `AgentState` already owns the pane binding.
//!
//! The same datasource serves `rimz mod feed`, the report of the mod RimZ
//! installs for a provider (Claude's): one envelope on stdin, a check-in for
//! its session, the session's readings and resting-turn markers merged into
//! its own sidecar, and one child sidecar per child its agent list carries. It
//! forwards nothing and prints nothing; every failure warns on stderr and exits
//! 0, so a report never reaches the session that sent it.

use std::collections::BTreeMap;
use std::io::{self, Read, Write};
use std::process::{Command, Stdio};
use std::sync::Arc;

use anyhow::{Context, Result};
use clap::{Args, Subcommand};
use serde_json::Value;
use tracing::warn;

use super::GlobalFlags;
use rimz::agents::context::{ContextObservation, SubagentObservation};
use rimz::agents::{
    AgentContext, AgentCost, AgentDefinition, PriceBook, StatusLineInvocation, SubagentContext,
    SubagentUsageCursor, definition_by_kind, pricing,
};
use rimz::store::subagent_context::SubagentReporter;
use rimz::workspace::WorkspaceResolver;

#[derive(Debug, Args)]
pub struct StatuslineArgs {
    #[command(subcommand)]
    command: StatuslineSubcmd,
}

#[derive(Debug, Subcommand)]
enum StatuslineSubcmd {
    /// Capture the statusline JSON on stdin, persist the agent-context sidecar,
    /// then pass the JSON through to the wrapped command and forward its output.
    /// With `--subagent` the same datasource serves Claude's `subagentStatusLine`:
    /// the payload's `tasks` array is harvested into one per-child sidecar.
    #[command(hide = true)]
    Feed {
        /// Agent the statusline belongs to (`claude`, `cursor`, `qwen`, `antigravity`).
        #[arg(long)]
        source: String,
        /// Treat the payload as a `subagentStatusLine` render (a `tasks` array)
        /// rather than the session `statusLine` blob.
        #[arg(long)]
        subagent: bool,
    },
}

#[derive(Debug, Args)]
pub struct ModArgs {
    #[command(subcommand)]
    command: ModSubcmd,
}

#[derive(Debug, Subcommand)]
enum ModSubcmd {
    /// Read one report of the RimZ mod on stdin: check its session in, merge
    /// its readings, and write a sidecar for each child its agent list carries.
    #[command(hide = true)]
    Feed {
        /// Agent the mod belongs to (`claude`).
        #[arg(long)]
        source: String,
    },
}

pub fn run_mod(args: ModArgs, globals: &GlobalFlags) -> Result<()> {
    let ModSubcmd::Feed { source } = args.command;
    let mut buf = Vec::new();
    if let Err(err) = io::stdin().read_to_end(&mut buf) {
        warn!(source = %source, error = %err, "mod feed: reading stdin failed");
        return Ok(());
    }
    if let Err(err) = persist_mod_report(&source, &buf, globals) {
        warn!(source = %source, error = %err, "mod feed: report capture failed");
    }
    Ok(())
}

/// Check the session in, merge its reading into its own sidecar, and write its
/// children's sidecars. A report the adapter does not act on writes nothing,
/// before the room is resolved.
fn persist_mod_report(source: &str, stdin: &[u8], globals: &GlobalFlags) -> Result<()> {
    let Ok(payload) = serde_json::from_slice::<Value>(stdin) else {
        return Ok(());
    };
    let agent = definition_by_kind(source)?;
    let Some(report) = agent.observe_mod_report(&payload) else {
        return Ok(());
    };
    let workspace = WorkspaceResolver::resolve_participant(".", globals.root.clone())?;
    let runtime = runtime_paths_for_root(&workspace.project_root)?;
    let kind = agent.spec().kind;
    rimz::store::mod_checkin::record(&runtime, kind, &report).context("writing mod check-in")?;
    rimz::store::agent_context::merge_mod_reading(
        &runtime,
        kind,
        &report.session_id,
        report.context.clone(),
        agent.parent_owner_start(),
    )
    .context("merging the mod reading")?;
    write_subagent_sidecars(
        &runtime,
        agent,
        &payload,
        &report.subagents,
        SubagentReporter::Mod,
    )?;
    let _ = rimz::wakeup::wake_store_delta(&runtime, None, None);
    Ok(())
}

pub fn run(args: StatuslineArgs, globals: &GlobalFlags) -> Result<()> {
    match args.command {
        StatuslineSubcmd::Feed { source, subagent } => run_feed(source, subagent, globals),
    }
}

fn run_feed(source: String, subagent: bool, globals: &GlobalFlags) -> Result<()> {
    let login_env = rimz::agents::ambient_env();
    // Read all of stdin once — the rich statusline JSON. Keep the bytes for a
    // verbatim pass-through; a parse failure must never blank the statusline.
    let mut buf = Vec::new();
    io::stdin()
        .read_to_end(&mut buf)
        .context("reading statusline stdin")?;

    // Resolve the pass-through target before any fallible payload work, so a
    // parse error can't strand the user's statusline. The two render commands
    // wrap independently, so each mode reads its own wrapped target.
    let (wrapped, invocation) = definition_by_kind(&source)
        .ok()
        .map(|agent| {
            let wrapped = if subagent {
                agent.wrapped_subagent_status_line_command(&login_env)
            } else {
                agent.wrapped_status_line_command(&login_env)
            };
            (wrapped, agent.status_line_invocation())
        })
        .unwrap_or((None, StatusLineInvocation::Shell));

    // Best-effort context capture. Never fatal, never takes the workspace lock.
    let persisted = if subagent {
        persist_subagent_context(&source, &buf, globals)
    } else {
        persist_context(&source, &buf, globals)
    };
    if let Err(err) = persisted {
        warn!(source = %source, subagent, error = %err, "statusline: context capture failed");
    }

    // Pass-through. Always emit something so the statusline never blanks. With
    // no wrapped command we print nothing, so an agent configured to stack its
    // built-in line keeps that line (or, for `--subagent`, its own child rows).
    match wrapped {
        Some(command) => forward_to_wrapped(&command, invocation, &buf),
        None => Ok(()),
    }
}

/// Parse the payload, normalize it via the agent adapter, and write the sidecar.
/// Opens an existing Store handle for runtime paths. An observation the adapter
/// reports at rest (`ContextObservation::provider_at_rest`) also appends its rest
/// report (`persist_observation`).
fn persist_context(source: &str, stdin: &[u8], globals: &GlobalFlags) -> Result<()> {
    let payload: Value = serde_json::from_slice(stdin).context("parsing statusline payload")?;
    let agent = definition_by_kind(source)?;
    let Some(observation) = agent.observe_context(source, &payload) else {
        // The adapter has no rich-context source (e.g. codex): nothing to store.
        return Ok(());
    };
    let workspace = WorkspaceResolver::resolve_participant(".", globals.root.clone())?;
    let store = store_for_root(&workspace.project_root)?;
    let mut env = rimz::harness::hook_drain::capture_env();
    env.extend(rimz::workspace::pin_env(
        &store.paths().workspace_id,
        &workspace.project_root,
    ));
    persist_observation(&store, agent, &payload, observation, &env)
}

/// Write one observation to its sidecar, then append the rest report of one at rest.
/// A report that cannot be appended or nudged warns: the context stays written.
pub(super) fn persist_observation(
    store: &rimz::Store,
    agent: &AgentDefinition,
    payload: &Value,
    mut observation: ContextObservation,
    env: &BTreeMap<String, String>,
) -> Result<()> {
    let runtime = store.runtime_paths();
    let prices = || pricing::cached_book(&runtime.shared_pricing_table_path());
    attach_context_cost(agent, payload, &prices, &mut observation.context);
    rimz::store::agent_context::write(
        runtime,
        agent.spec().kind,
        observation.agent_id.as_str(),
        &observation.context,
        agent.context_owner_start(),
        observation.turn_error_observed,
    )
    .context("writing agent-context sidecar")?;
    if observation.provider_at_rest
        && let Err(error) =
            append_rest_report(store, agent, payload, observation.context.observed_at, env)
    {
        warn!(%error, "statusline: the rest report was not appended");
    }
    // Push the update so the `$`/token figure repaints within a wakeup rather
    // than waiting for the sidebar's next poll tick. Best-effort, like every
    // other wakeup: a send failure never fails the statusline render.
    let _ = rimz::wakeup::wake_store_delta(runtime, None, None);
    Ok(())
}

/// Append the provider's report that it rests, observed at `observed_at`, to hook ingress as a
/// `rimz::agents::PROVIDER_REST_EVENT` frame stamped with that instant, so the drainer decides it
/// in log order against the instant the provider reported. The frame carries the provider's own
/// payload, which its adapter decodes. Inside a scoped sandbox view it reaches the host drainer
/// before appending, as a hook does; with no host drainer the report is dropped, since it never
/// applies inline. It never waits on a drainer, drains inline, or takes the workspace lock.
fn append_rest_report(
    store: &rimz::Store,
    agent: &AgentDefinition,
    payload: &Value,
    observed_at: jiff::Timestamp,
    env: &BTreeMap<String, String>,
) -> Result<()> {
    use rimz::config::Isolation;
    use rimz::harness::hook_drain;
    let host_drainer = if Isolation::in_mount_view(env) {
        Some(hook_drain::Connection::connect(store).context("reaching the host drainer")?)
    } else {
        anyhow::ensure!(
            env.get(Isolation::ENV).map(String::as_str) != Some("scoped")
                || env.contains_key(Isolation::SCOPED_HOST_PATHS_ENV),
            "this sandbox view carries no host paths to reach the host drainer"
        );
        None
    };
    let frame = rimz::store::ingress::HookIngress {
        soft_compact_claim: None,
        boot_id: rimz::proc::boot_id(),
        schema_version: "1".to_owned(),
        event_id: rimz::EventId::new(),
        ts: observed_at,
        source: agent.spec().kind_id(),
        event: Some(rimz::agents::PROVIDER_REST_EVENT.to_owned()),
        payload: payload.to_string(),
        cwd: std::env::current_dir().context("reading the working directory")?,
        hook_pid: std::process::id(),
        env: env.clone(),
    };
    let through = {
        let lock = rimz::disk::lock::SharedAppendLock::acquire(&store.paths().hook_ingress_lock)?;
        rimz::store::ingress::append(store.paths(), &frame, &lock)?
    };
    match host_drainer {
        Some(connection) => connection.nudge(through),
        None => hook_drain::nudge(store, through),
    }
    .context("nudging the hook drainer")
}

/// The observed child context with the transcript cursor's cost, usage, and
/// model folded in. The cursor's model is the newest request the child made;
/// before its first request the statusline task's own model stands.
fn with_cursor(
    observed: &SubagentContext,
    cursor: Option<&SubagentUsageCursor>,
) -> SubagentContext {
    let mut context = observed.clone();
    context.cost_usd = cursor.and_then(SubagentUsageCursor::display_cost);
    context.usage = cursor.and_then(|cursor| cursor.last_call.clone());
    if let Some(model) = cursor.and_then(|cursor| cursor.model.clone()) {
        context.model = Some(model);
    }
    context
}

/// Runtime paths for an existing room, without opening the event log or taking its lock.
fn runtime_paths_for_root(project_root: &std::path::Path) -> Result<rimz::RuntimePaths> {
    Ok(store_for_root(project_root)?.runtime_paths().clone())
}

/// An existing room's Store handle with its runtime dirs prepared, without opening the event
/// log or taking its lock.
fn store_for_root(project_root: &std::path::Path) -> Result<rimz::Store> {
    let state = rimz::StatePaths::for_project_root(project_root)?;
    let store = super::open_existing_store_at(state)?
        .with_context(|| super::no_room(format_args!("at {}", project_root.display())))?;
    store
        .runtime_paths()
        .ensure_dirs()
        .context("preparing runtime dirs")?;
    Ok(store)
}

fn attach_context_cost(
    agent: &AgentDefinition,
    payload: &Value,
    prices: &dyn Fn() -> Arc<PriceBook>,
    context: &mut AgentContext,
) {
    if let Some(cost) = agent.context_cost(payload, prices) {
        let merged = context.cost.get_or_insert_with(AgentCost::default);
        merged.total_cost_usd = cost.total_cost_usd;
        merged.coverage = cost.coverage;
    }
}

/// Parse a `subagentStatusLine` payload, harvest its `tasks`, and write one
/// per-child sidecar keyed by `(kind, task id)` — the same id the child's
/// `SubagentStart` lifecycle row is keyed under, so the snapshot fold attaches
/// it. This opens an existing Store handle for runtime paths without reading the
/// event log or taking the workspace lock. Nothing to persist (a non-Claude
/// source, or a payload with no attributable task) is success, not an error.
fn persist_subagent_context(source: &str, stdin: &[u8], globals: &GlobalFlags) -> Result<()> {
    let payload: Value =
        serde_json::from_slice(stdin).context("parsing subagent statusline payload")?;
    let agent = definition_by_kind(source)?;
    let observations = agent.observe_subagent_context(&payload);
    if observations.is_empty() {
        return Ok(());
    }
    let workspace = WorkspaceResolver::resolve_participant(".", globals.root.clone())?;
    let runtime = runtime_paths_for_root(&workspace.project_root)?;
    write_subagent_sidecars(
        &runtime,
        agent,
        &payload,
        &observations,
        SubagentReporter::StatusLine,
    )?;
    // Repaint the parent's expanded card within a wakeup rather than on the next
    // poll tick. Best-effort, like every other wakeup.
    let _ = rimz::wakeup::wake_store_delta(&runtime, None, None);
    Ok(())
}

/// One sidecar per observed child, its cost cursor advanced from the child's
/// transcript beside the payload's parent `transcript_path`.
fn write_subagent_sidecars(
    runtime: &rimz::RuntimePaths,
    agent: &AgentDefinition,
    payload: &Value,
    observations: &[SubagentObservation],
    reporter: SubagentReporter,
) -> Result<()> {
    let (prices, book_fingerprint) =
        pricing::cached_book_with_fingerprint(&runtime.shared_pricing_table_path());
    for observation in observations {
        rimz::store::subagent_context::update(
            runtime,
            agent.spec().kind,
            &observation.agent_id,
            reporter,
            |prior| {
                let prior_cursor = prior.and_then(|record| record.usage_cursor.as_ref());
                let cursor = agent
                    .subagent_cost_cursor(
                        payload,
                        &observation.agent_id,
                        prior_cursor,
                        &prices,
                        book_fingerprint.as_deref(),
                    )
                    .or_else(|| prior_cursor.cloned());
                (with_cursor(&observation.context, cursor.as_ref()), cursor)
            },
        )
        .context("writing subagent-context sidecar")?;
    }
    Ok(())
}

/// Spawn the wrapped command with the provider's invocation semantics, feed it
/// the captured JSON on stdin, and forward its stdout plus exit code. Claude
/// uses `sh -c`; Cursor splits direct argv. The command is the user's
/// pre-existing one, so this adds no new trust surface.
fn forward_to_wrapped(
    command: &str,
    invocation: StatusLineInvocation,
    payload: &[u8],
) -> Result<()> {
    let mut command_builder = match invocation {
        StatusLineInvocation::Shell => {
            let mut shell = Command::new("sh");
            shell.arg("-c").arg(command);
            shell
        }
        StatusLineInvocation::DirectArgv => direct_command(command)?,
    };
    let mut child = command_builder
        // Fully piped — never `inherit`. The child's stdout is the only thing
        // Claude renders, so we capture and forward it deliberately; its stderr
        // is diagnostics, routed to our stderr, never onto the statusline.
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .with_context(|| format!("spawning wrapped statusline command `{command}`"))?;

    if let Some(mut stdin) = child.stdin.take() {
        let payload = payload.to_vec();
        // Write on a thread so a large payload can't deadlock against a child
        // that writes to stdout before draining its stdin.
        std::thread::spawn(move || {
            let _ = stdin.write_all(&payload);
        });
    }

    let output = child
        .wait_with_output()
        .context("waiting on wrapped statusline command")?;

    {
        let mut stdout = io::stdout().lock();
        stdout
            .write_all(&output.stdout)
            .context("forwarding wrapped statusline stdout")?;
        stdout.flush().ok();
    }
    // The child's stderr is diagnostics — route it to our stderr, never stdout.
    let _ = io::stderr().lock().write_all(&output.stderr);

    // Forward the child's exit code so a failing statusline surfaces as it would
    // without RimZ in the middle.
    if let Some(code) = output.status.code()
        && code != 0
    {
        std::process::exit(code);
    }
    Ok(())
}

fn direct_command(command: &str) -> Result<Command> {
    let argv = direct_argv(command, std::env::var_os("HOME").as_deref())?;
    let mut command = Command::new(&argv[0]);
    command.args(&argv[1..]);
    Ok(command)
}

fn direct_argv(command: &str, home: Option<&std::ffi::OsStr>) -> Result<Vec<String>> {
    let mut argv = shlex::split(command)
        .with_context(|| format!("parsing wrapped statusline command `{command}`"))?;
    let Some(program) = argv.first_mut() else {
        anyhow::bail!("wrapped statusline command is empty");
    };
    if program == "~" {
        let home = home.context("HOME is not set; cannot expand wrapped statusline program `~`")?;
        *program = home.to_string_lossy().into_owned();
    } else if let Some(rest) = program.strip_prefix("~/") {
        let home = home.context("HOME is not set; cannot expand wrapped statusline program")?;
        *program = std::path::Path::new(home)
            .join(rest)
            .to_string_lossy()
            .into_owned();
    }
    Ok(argv)
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn context_persistence_loads_prices_only_for_pricing_payloads() {
        let dir = tempfile::tempdir().unwrap();
        let workspace =
            WorkspaceResolver::resolve_participant(dir.path(), Some(dir.path().to_owned()))
                .unwrap();
        let paths = rimz::StatePaths::for_project_root(&workspace.project_root).unwrap();
        let runtime = rimz::RuntimePaths::for_state(&paths).unwrap();
        let store = rimz::Store::open(paths, runtime.clone()).unwrap();
        store.record_workspace(&workspace).unwrap();
        let globals = GlobalFlags {
            mux: None,
            zellij: false,
            tmux: false,
            root: Some(workspace.project_root.clone()),
            color: crate::cli::ColorWhen::Never,
        };
        pricing::testkit::seed_cache(
            &runtime,
            r#"{"qwen-test-model":{"input_cost_per_token":0.000001,"output_cost_per_token":0.000002,"cache_read_input_token_cost":0.0000001,"cache_creation_input_token_cost":0.0}}"#,
        );
        let before = pricing::testkit::book_loads();
        persist_context(
            "claude",
            br#"{"session_id":"claude-session","model":{"id":"claude-opus-4-8"}}"#,
            &globals,
        )
        .unwrap();
        let after_claude = pricing::testkit::book_loads();
        assert!(
            rimz::store::agent_context::read_one(&runtime, "claude", "claude-session").is_some()
        );
        persist_context(
            "qwen",
            &serde_json::to_vec(&json!({
                "session_id": "qwen-session",
                "metrics": {
                    "models": {"qwen-test-model": {"tokens": {
                        "prompt": 100, "completion": 20, "cached": 40, "thoughts": 5,
                    }}},
                    "files": {"total_lines_added": 12, "total_lines_removed": 3},
                },
            }))
            .unwrap(),
            &globals,
        )
        .unwrap();
        let after_qwen = pricing::testkit::book_loads();
        let cost = rimz::store::agent_context::read_one(&runtime, "qwen", "qwen-session")
            .unwrap()
            .context
            .cost
            .unwrap();
        assert!((cost.total_cost_usd.unwrap() - 0.000_104).abs() < 1e-15);
        assert_eq!(cost.coverage, rimz::agents::CostCoverage::Session);
        assert_eq!(cost.total_lines_added, Some(12));
        assert_eq!(cost.total_lines_removed, Some(3));
        assert_eq!([after_claude - before, after_qwen - after_claude], [0, 1]);
    }

    #[test]
    fn token_priced_cost_attaches_only_when_the_payload_is_priceable() {
        let prices = PriceBook::from_litellm_json(
            r#"{"copilot-test-model": {"input_cost_per_token": 1e-6, "output_cost_per_token": 2e-6, "cache_read_input_token_cost": 1e-7}}"#,
        );
        let copilot = rimz::agents::definition_by_kind("copilot").unwrap();
        let observe = |payload: &Value| {
            let mut context = copilot.observe_context("copilot", payload).unwrap().context;
            attach_context_cost(copilot, payload, &|| Arc::new(prices.clone()), &mut context);
            context.cost
        };

        let priced = json!({
            "session_id": "copilot-session",
            "model": {"id": "copilot-test-model"},
            "context_window": {
                "total_input_tokens": 2_100,
                "total_output_tokens": 330,
                "total_cache_read_tokens": 1_000,
                "total_reasoning_tokens": 30
            },
            "cost": {"total_lines_added": 5}
        });
        let cost = observe(&priced).unwrap();
        assert!((cost.total_cost_usd.unwrap() - 0.001_86).abs() < 1e-15);
        assert_eq!(
            cost,
            AgentCost {
                total_cost_usd: cost.total_cost_usd,
                coverage: rimz::agents::CostCoverage::Session,
                total_lines_added: Some(5),
                ..AgentCost::default()
            }
        );

        let unknown = json!({
            "session_id": "copilot-session",
            "model": {"id": "unknown"},
            "context_window": {"total_input_tokens": 10}
        });
        assert!(observe(&unknown).is_none());

        let current_usage_only = json!({
            "session_id": "copilot-session",
            "model": {"id": "copilot-test-model"},
            "context_window": {"current_usage": {"input_tokens": 10, "output_tokens": 2}}
        });
        assert!(observe(&current_usage_only).is_none());
    }

    #[test]
    fn qwen_session_cost_merges_with_statusline_file_metrics() {
        let prices = PriceBook::from_litellm_json(
            r#"{"qwen-test-model":{"input_cost_per_token":0.000001,"output_cost_per_token":0.000002,"cache_read_input_token_cost":0.0000001}}"#,
        );
        let priced = json!({
            "session_id": "qwen-session",
            "metrics": {
                "models": {
                    "qwen-test-model": {
                        "tokens": {
                            "prompt": 100,
                            "completion": 20,
                            "total": 120,
                            "cached": 40,
                            "thoughts": 5
                        }
                    }
                },
                "files": {"total_lines_added": 12, "total_lines_removed": 3}
            }
        });
        let mut context = rimz::agents::definition_by_kind("qwen")
            .unwrap()
            .observe_context("qwen", &priced)
            .unwrap()
            .context;
        attach_context_cost(
            rimz::agents::definition_by_kind("qwen").unwrap(),
            &priced,
            &|| Arc::new(prices.clone()),
            &mut context,
        );
        let cost = context.cost.unwrap();
        assert!((cost.total_cost_usd.unwrap() - 0.000_104).abs() < 1e-15);
        assert_eq!(cost.coverage, rimz::agents::CostCoverage::Session);
        assert_eq!(cost.total_lines_added, Some(12));
        assert_eq!(cost.total_lines_removed, Some(3));

        let unknown = json!({
            "session_id": "qwen-session",
            "metrics": {
                "models": {"unknown": {"tokens": {"prompt": 10}}},
                "files": {"total_lines_added": 7}
            }
        });
        let mut context = rimz::agents::definition_by_kind("qwen")
            .unwrap()
            .observe_context("qwen", &unknown)
            .unwrap()
            .context;
        attach_context_cost(
            rimz::agents::definition_by_kind("qwen").unwrap(),
            &unknown,
            &|| Arc::new(prices.clone()),
            &mut context,
        );
        let cost = context.cost.unwrap();
        assert_eq!(cost.total_cost_usd, None);
        assert_eq!(cost.total_lines_added, Some(7));
    }

    #[test]
    fn direct_argv_preserves_quotes_spaces_and_shell_metacharacters() {
        assert_eq!(
            direct_argv(
                r#""/tmp/status line" --label "a b" ';' '$HOME'"#,
                Some(std::ffi::OsStr::new("/home/user")),
            )
            .unwrap(),
            ["/tmp/status line", "--label", "a b", ";", "$HOME"]
        );
    }

    #[test]
    fn direct_argv_rejects_empty_and_malformed_commands() {
        assert!(direct_argv("", None).is_err());
        assert!(direct_argv("\"unterminated", None).is_err());
    }

    #[test]
    fn direct_argv_expands_only_a_leading_program_tilde() {
        let home = std::ffi::OsStr::new("/home/user space");
        assert_eq!(
            direct_argv("~/bin/statusline '~/literal arg'", Some(home)).unwrap(),
            ["/home/user space/bin/statusline", "~/literal arg"]
        );
    }

    #[test]
    fn subagent_statusline_model_stands_until_the_transcript_names_one() {
        let observed_at = jiff::Timestamp::from_second(1_700_000_000).unwrap();
        let observed = SubagentContext {
            usage: None,
            agent_type: Some("Explore".to_owned()),
            model: Some("task-model".to_owned()),
            effort: Some("high".to_owned()),
            description: None,
            cost_usd: None,
            started_at: None,
            observed_at,
        };
        let cursor = |model: Option<&str>| SubagentUsageCursor {
            anchor: None,
            last_call: None,
            transcript_path: "/tmp/parent/subagents/agent-child-1.jsonl".to_owned(),
            offset: 0,
            model: model.map(str::to_owned),
            cost_usd: 0.25,
            unpriced: false,
            book_fingerprint: None,
            last_request: None,
        };

        assert_eq!(
            with_cursor(&observed, None).model.as_deref(),
            Some("task-model")
        );
        let unnamed = with_cursor(&observed, Some(&cursor(None)));
        assert_eq!(unnamed.model.as_deref(), Some("task-model"));
        assert_eq!(unnamed.cost_usd, Some(0.25));
        let named = with_cursor(&observed, Some(&cursor(Some("transcript-model"))));
        assert_eq!(named.model.as_deref(), Some("transcript-model"));
    }
}
