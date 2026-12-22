//! Public `rimz agents hibernate` command and hidden idle-producer helper.

use std::io::Write as _;
use std::path::PathBuf;
use std::sync::Arc;

use anyhow::{Context, Result, bail};
use clap::Args;
use rimz::harness::hibernate::{
    self, EnteredStage, HibernateBatchRequest, HibernateOutcome, HibernateTarget, RequestedStage,
};
use rimz::sidebar::produce::hosting::{Hosting, read_hosting};

use super::GlobalFlags;
use crate::cli::render;

#[derive(Debug, Args)]
pub(super) struct HibernateArgs {
    /// Agent to hibernate: @handle, @handle#lane, pet name, or pane id (tmux:%12).
    #[arg(
        value_name = "TARGET",
        required = true,
        conflicts_with = "request_file",
        add = clap_complete::ArgValueCandidates::new(crate::cli::complete::agent_refs)
    )]
    pub(super) reference: Option<String>,
    /// Stop the provider and hold the pane until the agent wakes.
    #[arg(long, conflicts_with = "request_file")]
    pub(super) unload: bool,
    /// Hidden batch request file path spawned by the idle producer.
    #[arg(long, hide = true, value_name = "PATH")]
    pub(super) request_file: Option<PathBuf>,
}

pub(super) fn wake(request: hibernate::WakeHelperRequest) -> Result<()> {
    let ctx = super::Ctx::for_workspace(request.workspace_id.clone(), Some(request.pane_id.mux()))?;
    let backend = rimz::mux::backend_for(request.pane_id.mux());
    // Focus-triggered wake returns immediately once the wake request is dispatched.
    match hibernate::wake_request(
        &ctx.store,
        &request,
        backend.as_ref(),
        &ctx.workspace.session_name,
    )
    .context("waking hibernating agent")?
    {
        hibernate::Woken::NotHibernating
        | hibernate::Woken::Thawed { .. }
        | hibernate::Woken::Resuming { .. } => {}
    }
    Ok(())
}

pub(super) fn dispatch(args: HibernateArgs, globals: &GlobalFlags) -> Result<()> {
    if let Some(request_file) = args.request_file {
        return run(request_file);
    }
    let reference = args
        .reference
        .as_deref()
        .context("missing target agent reference")?;
    let ctx = super::Ctx::open(globals)?;
    let snapshot = ctx.fold_agent_context(ctx.alive_snapshot()?);
    let agent = crate::cli::resolve_agent_one(
        &ctx.store,
        &snapshot,
        reference,
        None,
        &ctx.address_context(),
    )?
    .clone();
    let peers = rimz::address::addressable_agents(&snapshot);
    let handle = rimz::address::agent_handle(&agent, &peers, false);

    let mut read = match read_hosting(&ctx.workspace, &ctx.store, globals.mux) {
        Ok(read) => read,
        Err(mut err) => {
            render::room::print_notices(std::mem::take(&mut err.notices))?;
            return Err(err.into());
        }
    };
    render::room::print_notices(read.take_notices())?;
    let Hosting::Pane {
        pane_id,
        session_name,
    } = read.session_hosting(&agent.kind, &agent.agent_id)
    else {
        bail!("cannot hibernate {handle}: agent has no live pane");
    };
    let backend = rimz::mux::backend_for(pane_id.mux());
    let root_pid_now = || pane_root_pid(backend.as_ref(), &ctx, &session_name, &pane_id);
    let Some(root_pid) = root_pid_now() else {
        bail!(
            "cannot hibernate {handle}: {}",
            hibernate::Hold::NoWrapper.reason()
        );
    };
    let focused = pane_is_focused(backend.as_ref(), &session_name, &pane_id);
    let config = crate::cli::machine_config();
    let refusal = replay_refusal(
        &agent,
        &snapshot.agents,
        &ctx.workspace.project_root,
        &config,
    );
    let stage = if args.unload {
        RequestedStage::Unload
    } else {
        RequestedStage::Auto
    };
    let target = HibernateTarget {
        agent: &agent,
        pane_id: &pane_id,
        root_pid,
        focused,
        project_root: &ctx.workspace.project_root,
        label: &handle,
        replay_refusal: refusal.as_deref(),
    };
    let outcome = hibernate::hibernate_agent(&ctx.store, &target, &config, stage, false, || {
        let _ =
            rimz::hook_drain::drain_through(&ctx.store, 0, None, std::time::Duration::from_secs(5));
        let fresh = ctx.store.runtime_projection(rimz::RuntimeScope::Audit)?;
        let Some(fresh_agent) =
            rimz::store::snapshot::find_agent(&fresh.agents, agent.kind.as_str(), &agent.agent_id)
        else {
            return Ok(None);
        };
        // A pane whose root process changed no longer hosts the wrapper the check read.
        if root_pid_now() != Some(root_pid) {
            return Ok(None);
        }
        let fresh_focused = pane_is_focused(backend.as_ref(), &session_name, &pane_id);
        let mut fresh_agent = fresh_agent.clone();
        rimz::store::agent_context::attach_rest_certificates(
            ctx.runtime(),
            std::slice::from_mut(&mut fresh_agent),
        );
        Ok(Some((fresh_agent, fresh_focused)))
    })
    .with_context(|| format!("hibernating {handle}"))?;

    match outcome {
        HibernateOutcome::Entered(EnteredStage::Swap { reclaimed_bytes }) => {
            writeln!(
                render::out(),
                "{handle}: hibernated (swap, {} reclaimed)",
                render::fmt_bytes(reclaimed_bytes)
            )?;
            Ok(())
        }
        HibernateOutcome::Entered(EnteredStage::Unloaded { reclaimed_bytes }) => {
            writeln!(
                render::out(),
                "{handle}: hibernated (unloaded, {} reclaimed)",
                render::fmt_bytes(reclaimed_bytes)
            )?;
            Ok(())
        }
        HibernateOutcome::Refused(hold) => {
            bail!("cannot hibernate {handle}: {}", hold.reason());
        }
    }
}

/// The pane's root process, the exec wrapper. Zellij learns a pane's pid only from the room's
/// plugin topology cache, which the listing merges when it is given the room.
fn pane_root_pid(
    backend: &dyn rimz::mux::MuxBackend,
    ctx: &super::Ctx,
    session_name: &str,
    pane_id: &rimz::ids::PaneId,
) -> Option<u32> {
    backend
        .list_panes(rimz::mux::PaneListOptions {
            session_name: Some(session_name.to_owned()),
            runtime_paths: Some(ctx.runtime().clone()),
            workspace_id: Some(ctx.workspace.workspace_id.clone()),
            consistency: rimz::mux::PaneReadConsistency::RequireAuthoritative,
            ..Default::default()
        })
        .ok()?
        .panes
        .into_iter()
        .find(|pane| &pane.pane_id == pane_id)?
        .pane_pid
}

/// Why the agent's resume would refuse to replay its recorded launch posture: an unload must
/// not hold an agent that cannot wake.
fn replay_refusal(
    agent: &rimz::agents::AgentState,
    peers: &[rimz::agents::AgentState],
    project_root: &std::path::Path,
    config: &rimz::config::MachineConfig,
) -> Option<String> {
    rimz::launcher::swap::restart_posture(agent, peers, project_root, config)
        .err()
        .map(|error| error.to_string())
}

/// An unreadable client view counts as focused: a manual hibernate never acts on a pane the
/// user may be looking at.
fn pane_is_focused(
    backend: &dyn rimz::mux::MuxBackend,
    session_name: &str,
    pane_id: &rimz::ids::PaneId,
) -> bool {
    backend
        .client_view(rimz::mux::ClientFocusOptions {
            session_name: Some(session_name.to_owned()),
            command_timeout: Some(std::time::Duration::from_millis(250)),
        })
        .ok()
        .is_none_or(|view| {
            view.viewed_panes.contains(pane_id)
                || view.clients.iter().any(|client| &client.pane_id == pane_id)
        })
}

pub(super) fn run(request_file: PathBuf) -> Result<()> {
    let batch = HibernateBatchRequest::take_file(&request_file)
        .context("reading hibernation batch request")?;
    if batch.mux().is_none() {
        return Ok(());
    }
    let config = Arc::new(rimz::config::MachineConfig::load_lenient());
    let ctx = super::Ctx::for_workspace(batch.workspace_id.clone(), batch.mux())?;
    let mut reader = rimz::sidebar::consumer::PublishedSnapshotReader::new(
        ctx.runtime().clone(),
        ctx.workspace.session_name.clone(),
        None,
    );
    let project_root = ctx.workspace.project_root.clone();
    let replay_config = Arc::clone(&config);
    let refresh_config = Arc::clone(&config);
    hibernate::run_batch(
        &ctx.store,
        &project_root,
        &batch,
        &config,
        |agent, peers| replay_refusal(agent, peers, &project_root, &replay_config),
        || reader.read_with_config(ctx.store.paths(), Arc::clone(&refresh_config)),
    )
    .context("hibernating idle agents")
}

#[cfg(test)]
mod tests {
    use clap::Parser as _;

    use crate::cli::agents_cmd::AgentsSubcmd;
    use crate::cli::{Cli, Subcmd};

    #[test]
    fn hibernate_cli_parses_public_target_unload_flag_and_hidden_helper_request() {
        let cli = Cli::try_parse_from(["rimz", "agents", "hibernate", "@otter"]).unwrap();
        let Subcmd::Agents(agents) = cli.subcommand.unwrap() else {
            panic!("expected agents");
        };
        let Some(AgentsSubcmd::Hibernate(args)) = agents.command else {
            panic!("expected hibernate");
        };
        assert_eq!(args.reference.as_deref(), Some("@otter"));
        assert!(!args.unload);
        assert!(args.request_file.is_none());

        let cli =
            Cli::try_parse_from(["rimz", "agents", "hibernate", "@otter", "--unload"]).unwrap();
        let Subcmd::Agents(agents) = cli.subcommand.unwrap() else {
            panic!("expected agents");
        };
        let Some(AgentsSubcmd::Hibernate(args)) = agents.command else {
            panic!("expected hibernate");
        };
        assert_eq!(args.reference.as_deref(), Some("@otter"));
        assert!(args.unload);
        assert!(args.request_file.is_none());

        let cli = Cli::try_parse_from([
            "rimz",
            "agents",
            "hibernate",
            "--request-file",
            "/tmp/batch-01.json",
        ])
        .unwrap();
        let Subcmd::Agents(agents) = cli.subcommand.unwrap() else {
            panic!("expected agents");
        };
        let Some(AgentsSubcmd::Hibernate(args)) = agents.command else {
            panic!("expected hibernate");
        };
        assert!(args.reference.is_none());
        assert!(!args.unload);
        assert_eq!(
            args.request_file.as_deref(),
            Some(std::path::Path::new("/tmp/batch-01.json"))
        );

        let cli = Cli::try_parse_from([
            "rimz",
            "--root",
            "/tmp/room",
            "agents",
            "hibernate",
            "--request-file",
            "/tmp/batch-01.json",
        ])
        .unwrap();
        let Subcmd::Agents(agents) = cli.subcommand.unwrap() else {
            panic!("expected agents");
        };
        let Some(AgentsSubcmd::Hibernate(args)) = agents.command else {
            panic!("expected hibernate");
        };
        assert!(args.reference.is_none());
        assert_eq!(
            args.request_file.as_deref(),
            Some(std::path::Path::new("/tmp/batch-01.json"))
        );

        assert!(Cli::try_parse_from(["rimz", "agents", "hibernate"]).is_err());
        assert!(
            Cli::try_parse_from([
                "rimz",
                "agents",
                "hibernate",
                "@otter",
                "--request-file",
                "/tmp/batch-01.json"
            ])
            .is_err()
        );
        assert!(
            Cli::try_parse_from([
                "rimz",
                "agents",
                "hibernate",
                "--unload",
                "--request-file",
                "/tmp/batch-01.json"
            ])
            .is_err()
        );
        assert!(Cli::try_parse_from(["rimz", "agents", "hibernate", "--request", "{}"]).is_err());
    }
    #[test]
    fn replay_refusal_carries_restarts_refusal_of_a_changed_provider() {
        let dir = tempfile::tempdir().unwrap();
        let mut agent =
            rimz::agents::AgentState::stub("claude", "sess", rimz::agents::AgentStatus::Idle);
        agent.profile = Some("worker".to_owned());
        let mut config = rimz::config::MachineConfig::default();
        for kind in ["codex", "claude"] {
            config.agents.profiles.0.insert(
                "worker".to_owned(),
                toml::from_str(&format!("agent = '{kind}'")).unwrap(),
            );
            let refusal = super::replay_refusal(&agent, &[], dir.path(), &config);
            if kind == "codex" {
                let reason = refusal.expect("a profile that names another provider refuses resume");
                assert!(
                    reason.contains("launch it fresh to change providers"),
                    "{reason}"
                );
            } else {
                assert_eq!(refusal, None);
            }
        }
    }
}
