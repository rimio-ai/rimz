//! CLI boundary for single-session and place-first lane recovery in a live room.
//!
//! Harness resume policy resolves and qualifies lanes. This module gathers
//! machine facts, preflights providers, applies mux/store actions, and renders
//! their user-facing result.

use std::io::Write;
use std::path::Path;

use anyhow::{Context, Result, bail};
use jiff::Timestamp;
use rimz::agents::{LocalSessionDiscovery, LocalSessionObservation};
use rimz::harness::ancestry::{LaunchFocus, resolve_caller};
use rimz::harness::resume::{
    LaneRestoreConfig, LaneResumeAction, LaneResumeError, LaneResumeRequest, LaneResumeSelector,
    LaneSummary, LaneWorktree, MaterializedRecovery, ResumeContext, ResumeSkip, ResumeSkipReason,
    SingleResumeOptions, plan_lane_resume, plan_recorded_resume, plan_recorded_seat_resume,
    resume_session_present,
};
use rimz::mux::{ResumeTab, SplitPaneOptions, SplitPlacement, SplitTarget};

use super::placement::{self, Placement, PlacementErrors, PlacementRequest};
use super::{GlobalFlags, RoomContext, RoomSizing};

fn validate_recorded_resume(
    agent: &rimz::agents::AgentState,
    audit_rows: &[rimz::agents::AgentState],
    kind: &rimz::ids::AgentKind,
    profile: Option<&str>,
) -> Result<()> {
    let name = agent.name.as_deref().unwrap_or(agent.agent_id.as_str());
    if &agent.kind != kind
        || profile.is_some_and(|profile| agent.profile.as_deref() != Some(profile))
    {
        bail!(
            "session {} belongs to {}:{name} (profile {}); use `rimz agents resume @{name}`",
            agent.agent_id,
            agent.kind,
            agent
                .profile
                .as_deref()
                .map(rimz::config::public_profile_name)
                .unwrap_or("none")
        );
    }
    let holders = rimz::agents::state::LaunchHolders::new(audit_rows);
    if agent.ended_at.is_none() {
        match rimz::store::runtime::agent_liveness(agent) {
            rimz::store::runtime::AgentLiveness::Live { .. } => {
                bail!(
                    "agent `{}:{name}` is still live; `rimz agents focus @{name}` reaches it, \
                     or stop it with `rimz agents stop @{name}`",
                    agent.kind
                );
            }
            rimz::store::runtime::AgentLiveness::ForeignNamespace => {
                bail!(
                    "cannot verify whether `{}:{name}` is stopped from a private PID namespace; \
                     run `rimz agents resume @{name}` from the host room",
                    agent.kind
                );
            }
            rimz::store::runtime::AgentLiveness::Dead
            | rimz::store::runtime::AgentLiveness::Unknown => {}
        }
    } else {
        match rimz::store::runtime::straggler_liveness(audit_rows, &holders, agent) {
            rimz::store::runtime::StragglerLiveness::Live { .. } => {
                bail!(
                    "agent `{}:{name}` ended, but its process is still running; \
                     stop it with `rimz agents stop @{name}` before resuming",
                    agent.kind
                );
            }
            rimz::store::runtime::StragglerLiveness::ForeignNamespace => {
                bail!(
                    "cannot verify whether `{}:{name}` is stopped from a private PID namespace; \
                     run `rimz agents resume @{name}` from the host room",
                    agent.kind
                );
            }
            rimz::store::runtime::StragglerLiveness::None => {}
        }
    }
    refuse_live_same_role_seat(agent, audit_rows, &holders)?;
    if agent.is_provider_subagent() {
        bail!("@{name} is a provider-native subagent and cannot be reopened");
    }
    if agent.is_launched_child() {
        bail!("@{name} is a child session; reopen it with `rimz agents resume @{name}`");
    }
    Ok(())
}

fn refuse_live_same_role_seat(
    agent: &rimz::agents::AgentState,
    audit_rows: &[rimz::agents::AgentState],
    holders: &rimz::agents::state::LaunchHolders<'_>,
) -> Result<()> {
    let (Some(team), Some(role)) = (&agent.team, &agent.role) else {
        return Ok(());
    };
    let Some(instance) = agent.team_instance() else {
        return Ok(());
    };
    let name = agent.name.as_deref().unwrap_or(agent.agent_id.as_str());
    for other in audit_rows {
        if (other.kind == agent.kind && other.agent_id == agent.agent_id)
            || other.is_child_session()
            || other.replaced
            || other.role.as_deref() != Some(role.as_str())
            || other.team_instance().as_ref() != Some(&instance)
        {
            continue;
        }
        let other_name = other.name.as_deref().unwrap_or(other.agent_id.as_str());
        if other.ended_at.is_none() {
            match rimz::store::runtime::agent_liveness(other) {
                rimz::store::runtime::AgentLiveness::Live { .. } => {
                    bail!(
                        "team `{team}` role `{role}` is already live as `{}:{other_name}`; \
                         `rimz agents focus @{other_name}` reaches it, \
                         or stop it with `rimz agents stop @{other_name}`",
                        other.kind
                    );
                }
                rimz::store::runtime::AgentLiveness::ForeignNamespace => {
                    bail!(
                        "cannot verify whether team `{team}` role `{role}` (`{}:{other_name}`) \
                         is stopped from a private PID namespace; \
                         run `rimz agents resume @{name}` from the host room",
                        other.kind
                    );
                }
                rimz::store::runtime::AgentLiveness::Dead
                | rimz::store::runtime::AgentLiveness::Unknown => {}
            }
        } else {
            match rimz::store::runtime::straggler_liveness(audit_rows, holders, other) {
                rimz::store::runtime::StragglerLiveness::Live { .. } => {
                    bail!(
                        "team `{team}` role `{role}` (`{}:{other_name}`) ended, \
                         but its process is still running; \
                         stop it with `rimz agents stop @{other_name}` before resuming",
                        other.kind
                    );
                }
                rimz::store::runtime::StragglerLiveness::ForeignNamespace => {
                    bail!(
                        "cannot verify whether team `{team}` role `{role}` (`{}:{other_name}`) \
                         is stopped from a private PID namespace; \
                         run `rimz agents resume @{name}` from the host room",
                        other.kind
                    );
                }
                rimz::store::runtime::StragglerLiveness::None => {}
            }
        }
    }
    Ok(())
}

enum ResumeSource<'a> {
    Recorded(&'a rimz::agents::AgentState, &'a [rimz::agents::AgentState]),
    Provider(&'a LocalSessionObservation, Option<&'a str>),
}

pub(super) fn resume_provider(
    args: &super::AgentLaunchArgs,
    layout: &super::LayoutSpec,
    team: Option<&str>,
    ctx: &crate::cli::ctx::Ctx,
    globals: &GlobalFlags,
) -> Result<bool> {
    let cell = layout.agent_cells().next().filter(|cell| {
        team.is_none()
            && cell.launch.team.is_none()
            && cell.launch.role.is_none()
            && layout.columns.iter().map(|column| column.rows.len()).sum::<usize>() == 1
    }).context("--resume takes a kind or solo profile, not a team, team role, or multi-cell spec; use --continue to reopen a cohort")?;
    let adapter = rimz::agents::find_definition(&cell.kind)
        .with_context(|| format!("unknown provider {}", cell.kind))?;
    let profile = cell
        .launch
        .profile
        .as_deref()
        .filter(|profile| *profile != cell.kind.as_str());
    let Some(session_id) = args.resume.as_ref().and_then(|id| id.as_deref()) else {
        if adapter.spec().launch.picker.is_some() {
            return Ok(false);
        }
        let alternative = if adapter.spec().launch.resume.is_some() {
            "use --resume=<id> for an exact session, or --continue for a cohort"
        } else {
            "use --continue for a cohort, or launch without --resume"
        };
        bail!("{} has no session picker; {alternative}", cell.kind);
    };
    let projection = ctx.store.runtime_projection(rimz::RuntimeScope::Audit)?;
    if let Some(agent) = projection
        .agents
        .iter()
        .find(|agent| agent.agent_id.as_str() == session_id)
    {
        super::refuse_held_step(&ctx.store, agent)?;
        validate_recorded_resume(agent, &projection.agents, &cell.kind, profile)?;
        if let (Some(team), Some(_)) = (&agent.team, &agent.role) {
            let name = agent.name.as_deref().unwrap_or(agent.agent_id.as_str());
            bail!(
                "@{name} is a member of team `{team}`; reopen it with `rimz agents resume @{name}`"
            );
        }
        return resume_selected(
            ResumeSource::Recorded(agent, &projection.agents),
            args,
            globals,
            ctx,
        )
        .map(|()| true);
    }
    let machine = crate::cli::machine_config();
    let logins = rimz::agents::room_accounts(
        &ctx.store.paths().workspace_record,
        Some(&ctx.workspace.project_root),
        &machine,
    )?;
    let login = logins.login(&cell.kind, &machine.accounts)?;
    let ambient = rimz::agents::ambient_env();
    match login.locate_session(adapter, &session_id.into(), &ambient) {
        rimz::agents::session::LocalSessionLookup::Found(observation) => resume_selected(
            ResumeSource::Provider(&observation, profile),
            args,
            globals,
            ctx,
        ),
        rimz::agents::session::LocalSessionLookup::NotFound => {
            let home = adapter.config_home(&login.env(&ambient));
            bail!(
                "no {} session `{session_id}` found in {}; check the exact id and room account, or use --continue",
                cell.kind,
                provider_home_label(home.as_deref())
            );
        }
        rimz::agents::session::LocalSessionLookup::Unsupported => {
            let alternative = if adapter.spec().launch.picker.is_some() {
                "--resume to choose in its session picker"
            } else {
                "--continue for a cohort"
            };
            bail!(
                "{} cannot look up unrecorded session ids; use `rimz agents resume @<handle>` for a recorded session, or {alternative}",
                cell.kind
            );
        }
    }.map(|()| true)
}

pub(super) fn resume_agent(
    reference: &str,
    bg: bool,
    account: Option<rimz::ids::LoginName>,
    overrides: super::SessionResumeOverrides,
    globals: &GlobalFlags,
) -> Result<()> {
    let ctx = crate::cli::ctx::Ctx::open(globals)?;
    let workspace = &ctx.workspace;
    let store = &ctx.store;
    let snapshot = ctx.alive_snapshot()?;
    let (agent, is_live_in_snapshot) = match super::resolve_live_or_audit(
        store,
        workspace,
        ctx.runtime(),
        &snapshot,
        reference,
        &ctx.address_context(),
    ) {
        Ok(found) => found,
        Err(error) if crate::cli::resolution_missed(&error) => {
            // Provider-native children are deliberately not ordinary addresses.
            // Resolve them only to give this command's child refusal.
            let audit = store.runtime_projection(rimz::RuntimeScope::Audit)?;
            let children: Vec<_> = audit
                .agents
                .iter()
                .filter(|agent| agent.is_provider_subagent())
                .collect();
            let unscoped = crate::cli::CurrentChannel::Unscoped.address_context();
            if let Ok(child) = rimz::address::resolve_agent(reference, None, &unscoped, &children) {
                bail!(
                    "@{} is a provider-native subagent and cannot be reopened",
                    child.name.as_deref().unwrap_or(child.agent_id.as_str())
                );
            }
            return Err(error);
        }
        Err(error) => return Err(error),
    };
    if agent.is_provider_subagent() {
        let name = agent.name.as_deref().unwrap_or(agent.agent_id.as_str());
        bail!("@{name} is a provider-native subagent and cannot be reopened");
    }
    let audit = store.runtime_projection(rimz::RuntimeScope::Audit)?;
    if agent.is_launched_child() {
        return resume_launched_child(
            &ctx,
            &snapshot,
            &audit.agents,
            &agent,
            is_live_in_snapshot,
            bg,
            account,
            overrides,
        );
    }
    super::refuse_held_step(store, &agent)?;
    validate_recorded_resume(&agent, &audit.agents, &agent.kind, None)?;
    let mut launch_overrides = overrides.into_launch_overrides();
    launch_overrides.account = account;
    let args = super::AgentLaunchArgs {
        overrides: launch_overrides,
        cohort: super::CohortLaunchArgs {
            bg,
            ..Default::default()
        },
        ..Default::default()
    };
    resume_selected(
        ResumeSource::Recorded(&agent, &audit.agents),
        &args,
        globals,
        &ctx,
    )
}

#[expect(
    clippy::too_many_arguments,
    reason = "launched-child resume carries room context, snapshot, audit rows, and CLI overrides"
)]
fn resume_launched_child(
    ctx: &crate::cli::ctx::Ctx,
    snapshot: &rimz::store::snapshot::SidebarSnapshot,
    audit_rows: &[rimz::agents::AgentState],
    agent: &rimz::agents::AgentState,
    is_live_in_snapshot: bool,
    bg: bool,
    account: Option<rimz::ids::LoginName>,
    overrides: super::SessionResumeOverrides,
) -> Result<()> {
    let name = agent.name.as_deref().unwrap_or(agent.agent_id.as_str());
    if overrides != super::SessionResumeOverrides::default() {
        bail!(
            "cannot reopen @{name}: launch posture flags do not apply to child sessions; drop them and run `rimz agents resume @{name}`"
        );
    }
    let mut interaction = crate::cli::launch_interaction::LaunchInteraction::take();
    let caller = resolve_caller(&snapshot.agents);
    let focus = LaunchFocus::resolve(bg, caller.as_ref());
    if agent.ended_at.is_some() {
        let holders = rimz::agents::state::LaunchHolders::new(audit_rows);
        match rimz::store::runtime::straggler_liveness(audit_rows, &holders, agent) {
            rimz::store::runtime::StragglerLiveness::Live { .. } => {
                bail!(
                    "agent `{}:{name}` ended, but its process is still running; \
                     stop it with `rimz agents stop @{name}` before resuming",
                    agent.kind
                );
            }
            rimz::store::runtime::StragglerLiveness::ForeignNamespace => {
                bail!(
                    "cannot verify whether `{}:{name}` is stopped from a private PID namespace; \
                     run `rimz agents resume @{name}` from the host room",
                    agent.kind
                );
            }
            rimz::store::runtime::StragglerLiveness::None => {}
        }
    } else {
        let liveness = rimz::store::runtime::agent_liveness(agent);
        if liveness == rimz::store::runtime::AgentLiveness::ForeignNamespace {
            bail!(
                "cannot verify whether `{}:{name}` is stopped from a private PID namespace; \
                 run `rimz agents resume @{name}` from the host room",
                agent.kind
            );
        }
        let live_child = (is_live_in_snapshot && agent.pane.is_some())
            || matches!(liveness, rimz::store::runtime::AgentLiveness::Live { .. });
        if live_child {
            if let Some(account) = account {
                bail!(
                    "agent `{}:{name}` is still live; switch its account with `rimz agents restart @{name} --account {account}`",
                    agent.kind
                );
            }
            if focus.takes_focus() {
                super::show::focus_resolved(ctx, agent)?;
                writeln!(std::io::stdout().lock(), "focused {}:{name}", agent.kind)?;
            } else {
                writeln!(
                    std::io::stdout().lock(),
                    "{}:{name} is already live",
                    agent.kind
                )?;
            }
            interaction.send_receipt(
                &rimz::launcher::answer_channel::LaunchReceipt::AlreadyLive {
                    agent_id: Some(agent.agent_id.as_str().to_owned()),
                },
            );
            return Ok(());
        }
    }
    let outcome = rimz::launcher::child_resume::reopen_child(
        &ctx.workspace,
        &ctx.store,
        agent,
        caller.is_some(),
        account.as_ref(),
        &mut interaction,
    )
    .inspect_err(|err| interaction.send_refusal_if_any(err))?;
    if focus.takes_focus() {
        super::show::focus_resolved(ctx, agent)?;
    }
    let receipt = child_reopen_receipt(agent, outcome, focus, account.as_ref());
    writeln!(std::io::stdout().lock(), "{receipt}")?;
    let channel_receipt = match outcome {
        rimz::launcher::child_resume::ReopenChildOutcome::Reopened => {
            rimz::launcher::answer_channel::LaunchReceipt::Reopened {
                agent_id: Some(agent.agent_id.as_str().to_owned()),
            }
        }
        rimz::launcher::child_resume::ReopenChildOutcome::AlreadyBound => {
            rimz::launcher::answer_channel::LaunchReceipt::AlreadyLive {
                agent_id: Some(agent.agent_id.as_str().to_owned()),
            }
        }
    };
    interaction.send_receipt(&channel_receipt);
    Ok(())
}

fn child_reopen_receipt(
    agent: &rimz::agents::AgentState,
    outcome: rimz::launcher::child_resume::ReopenChildOutcome,
    focus: LaunchFocus,
    account: Option<&rimz::ids::LoginName>,
) -> String {
    let name = agent.name.as_deref().unwrap_or(agent.agent_id.as_str());
    match outcome {
        rimz::launcher::child_resume::ReopenChildOutcome::Reopened => {
            let suffix = crate::cli::launch_interaction::account_receipt_suffix(account);
            format!(
                "reopened {}:{name} ({}){suffix}",
                agent.kind, agent.agent_id
            )
        }
        rimz::launcher::child_resume::ReopenChildOutcome::AlreadyBound if focus.takes_focus() => {
            format!("focused {}:{name}", agent.kind)
        }
        rimz::launcher::child_resume::ReopenChildOutcome::AlreadyBound => {
            format!("{}:{name} is already live", agent.kind)
        }
    }
}

fn resume_selected(
    source: ResumeSource<'_>,
    args: &super::AgentLaunchArgs,
    globals: &GlobalFlags,
    ctx: &crate::cli::ctx::Ctx,
) -> Result<()> {
    let workspace = &ctx.workspace;
    let store = &ctx.store;
    let snapshot = ctx.alive_snapshot()?;
    let machine = crate::cli::machine_config();
    let provider_login = match source {
        ResumeSource::Recorded(agent, _) => rimz::harness::resume::relaunch_login(
            agent,
            args.overrides.account.as_ref(),
            true,
            &machine.accounts,
        )?,
        ResumeSource::Provider(observation, _) => rimz::agents::session_login(
            &observation.kind,
            observation.login.as_ref(),
            &machine.accounts,
        )?,
    };
    let (kind, cwd, stored_lane) = match source {
        ResumeSource::Recorded(agent, _) => {
            let name = agent.name.as_deref().unwrap_or(agent.agent_id.as_str());
            let cwd = agent
                .worktree_path
                .as_deref()
                .filter(|path| !path.is_empty())
                .map(Path::new)
                .with_context(|| format!("cannot resume @{name}: no saved working directory"))?;
            if agent.checkout.is_some() {
                rimz::agents::empty_dir::prepare_reentry(store.paths(), cwd)?;
            }
            let lane = agent.lane.clone();
            (&agent.kind, cwd, lane)
        }
        ResumeSource::Provider(observation, _) => {
            (&observation.kind, observation.workspace.as_path(), None)
        }
    };
    let mux = rimz::room::require_live_mux(globals.mux, workspace)?;
    let room =
        RoomContext::from_resolved(workspace, machine.clone(), mux, RoomSizing::OrdinaryTab)?;
    let caller = resolve_caller(&snapshot.agents);
    let focus = LaunchFocus::resolve(args.cohort.bg, caller.as_ref());
    let lane_path = match source {
        ResumeSource::Recorded(agent, _) => agent.lane_path().map(Path::new).unwrap_or(cwd),
        ResumeSource::Provider(..) => cwd,
    };
    let outside_launch_dir = placement::resume_outside_launch_dir(
        stored_lane
            .as_ref()
            .and_then(rimz::ids::Lane::pin_name)
            .as_ref()
            .map(rimz::ids::LaneName::as_str),
        cwd,
        lane_path,
        &workspace.project_root,
        &workspace.worktree_root,
        std::env::current_dir().ok().as_deref(),
    );
    let placement = placement::apply_in_place_downgrade(
        placement::resolve_placement(
            args.cohort.new_tab,
            args.new_pane,
            machine.agents.placement,
            outside_launch_dir,
            true,
            rimz::mux::ambient_pane_id().is_some(),
        )?,
        focus,
        true,
    );
    let login_name = provider_login.name().clone();
    let availability = rimz::harness::plan::LaunchAvailability::read_as(
        ctx.runtime(),
        store.paths(),
        &machine,
        Timestamp::now(),
        |candidate| {
            if candidate == kind {
                rimz::store::writer::LaunchLogin::Pinned(login_name.clone())
            } else {
                rimz::store::writer::LaunchLogin::RoomDefault
            }
        },
    );
    let config = LaneRestoreConfig::load(
        &machine,
        &workspace.project_root,
        move |kind, _login, model| availability.unavailable(kind, model),
    )?;
    let resume_ctx = ResumeContext {
        in_place: placement == Placement::SamePane,
        project_root: Some(&workspace.project_root),
        workspace_id: &workspace.workspace_id,
        rimz_bin: &rimz::proc::rimz_exe(),
        runtime: ctx.runtime(),
        profiles: &config.profiles,
        subagent_profiles: &config.subagent_profiles,
        selection: &config.selection,
        max: machine.resume.max,
        accounts: &machine.accounts,
    };
    let options = SingleResumeOptions {
        overrides: super::resume_overrides(&args.overrides, &config.selection)?,
        login: args.overrides.account.as_ref(),
        isolation: args.overrides.isolation,
        machine_isolation: machine.agents.isolation,
    };
    let (name, session_id, plan, facts, resolved_team) = match source {
        ResumeSource::Recorded(agent, peers) => {
            let (plan, facts, resolved_team) = if agent.team.is_some() && agent.role.is_some() {
                plan_recorded_seat_resume(
                    agent,
                    peers,
                    &config,
                    resume_ctx,
                    &options,
                    Path::is_dir,
                    resume_session_present,
                )
            } else {
                let (plan, facts) = plan_recorded_resume(
                    agent,
                    resume_ctx,
                    &options,
                    Path::is_dir,
                    resume_session_present,
                );
                (plan, facts, None)
            };
            (
                agent
                    .name
                    .as_deref()
                    .unwrap_or(agent.agent_id.as_str())
                    .to_owned(),
                &agent.agent_id,
                plan,
                facts,
                resolved_team,
            )
        }
        ResumeSource::Provider(observation, profile) => {
            let (name, plan, facts) = rimz::harness::resume::plan_provider_resume(
                observation,
                profile,
                &snapshot.agents,
                resume_ctx,
                &options,
            );
            (name, &observation.session_id, plan, facts, None)
        }
    };
    report_posture_warnings(&plan.warnings)?;
    for (kind, agent_id) in &plan.agents_to_end {
        let observation = rimz::agents::AgentLifecycleObservation::new(
            Some(agent_id.clone()),
            rimz::agents::LifecycleSignal::Ended,
        );
        store.append_event(&rimz::EventEnvelope::agent_lifecycle(
            workspace.workspace_id.clone(),
            &workspace.session_name,
            kind.as_str(),
            "rimz.worktree-gone",
            &observation,
        ))?;
    }
    let Some(tab) = plan.tabs.into_iter().next() else {
        let reason = plan
            .skipped
            .first()
            .map_or(ResumeSkipReason::WorktreeGone.label(), |skip| {
                skip.reason.label()
            });
        bail!("cannot resume @{name}: {reason}");
    };
    let adapter = rimz::agents::find_definition(kind.as_str())
        .with_context(|| format!("unknown agent kind `{kind}`"))?;
    if let Some(facts) = &facts {
        rimz::sandbox::preflight_launch(
            facts.isolation,
            kind,
            facts.skills,
            adapter.manual_skill(),
        )?;
    }
    crate::cli::launch_interaction::admit_lsp(&tab.cwd, &machine)?;
    rimz::harness::launch::preflight_agent_kind(&workspace.project_root, kind.as_str(), &tab.cwd)?;
    machine
        .accounts
        .validate_budget_for_login(&provider_login.key())?;
    let account_hint = (args.resume.is_none() && matches!(source, ResumeSource::Recorded(..)))
        .then(|| rimz::harness::resume::account_move_hint(&provider_login, true, &machine.accounts))
        .flatten();
    if let Err(err) = crate::cli::launch_interaction::preflight_hooks(
        provider_login.health(&rimz::agents::ambient_env()),
        || {
            caller
                .as_ref()
                .map(|_| rimz::launcher::trust::Unattended::Agent)
        },
        || {
            let (profile, profiles, relaunch) = match source {
                ResumeSource::Recorded(agent, _) => (
                    agent.profile.as_deref(),
                    None,
                    Some((agent, "resume", args.overrides.account.as_ref())),
                ),
                ResumeSource::Provider(_, profile) => (profile, Some(&config.profiles), None),
            };
            let account = rimz::launcher::trust::non_room_account(
                &store.paths().workspace_record,
                &workspace.project_root,
                &machine,
                &provider_login,
            );
            rimz::config::definitions::hook_trust_fix(
                kind, profile, profiles, account, false, relaunch,
            )
        },
        &mut Default::default(),
        &mut crate::cli::render::err(),
    ) {
        return Err(rimz::harness::resume::with_account_move_hint(
            err,
            account_hint,
        ));
    }
    let repo_root = match source {
        ResumeSource::Recorded(agent, _) if agent.checkout.is_some() => None,
        _ => workspace.at_launch_dir(&tab.cwd)?.cwd_project_root,
    };
    crate::cli::launch_interaction::preflight(
        kind.as_str(),
        &tab.cwd,
        adapter.folder_trust(
            &tab.cwd,
            repo_root.as_deref(),
            &provider_login.env(&rimz::agents::ambient_env()),
        ),
        None,
    )?;
    if let (ResumeSource::Recorded(agent, _), Some(team_def)) = (source, resolved_team.as_ref())
        && let Some(team_name) = agent.team.as_deref()
    {
        rimz::harness::team_notes::register(
            store,
            &tab.cwd,
            team_name,
            team_def,
            rimz::harness::team_notes::Launch::Resume,
        )?;
    }
    let record_tier_fallback = || {
        if let Some(launch) = facts
            .as_ref()
            .and_then(|facts| facts.tier_fallback.as_ref())
        {
            rimz::harness::assist_log::record_tier_fallback(kind, session_id, Some(&name), launch);
        }
    };
    let suffix = crate::cli::launch_interaction::account_receipt_suffix(
        args.overrides
            .account
            .as_ref()
            .map(|_| provider_login.name()),
    );
    let mut interaction = crate::cli::launch_interaction::LaunchInteraction::take();
    let channel_receipt = rimz::launcher::answer_channel::LaunchReceipt::Resumed {
        agent_id: Some(session_id.as_str().to_owned()),
    };
    let receipt = format!("resumed {kind}:{name} ({session_id}){suffix}");
    if placement == Placement::NewTab {
        room.open_resume_tab(tab, focus.takes_focus())?;
        record_tier_fallback();
        writeln!(std::io::stdout().lock(), "{receipt}")?;
        interaction.send_receipt(&channel_receipt);
        return Ok(());
    }
    let batch = store.begin_agent_launch_batch(
        &[],
        rimz::store::writer::AgentLaunchScope {
            session_name: workspace.session_name.clone(),
            cwd: tab.cwd.clone(),
            branch: None,
            description: None,
        },
    )?;
    let sidebar = room.sidebar_options(&tab.cwd);
    placement::execute(
        room.backend(),
        store,
        &batch,
        PlacementRequest {
            placement,
            mux,
            tab_anchor: None,
            cwd: tab.cwd,
            title: tab.label,
            panes: tab.layout,
            sidebar,
            identity_env: tab.env,
            focus,
            errors: PlacementErrors {
                new_tab: "opening resumed agent tab",
                new_pane: "splitting the resumed agent into a new pane",
                same_pane: "resuming the agent in the current pane",
            },
        },
        &mut crate::cli::launch_interaction::CliInteraction,
        |_| {
            record_tier_fallback();
            let _ = writeln!(std::io::stdout().lock(), "{receipt}");
            interaction.send_receipt(&channel_receipt);
        },
    )
}

pub(super) fn resume_lane(
    scope: Option<String>,
    bg: bool,
    fresh: bool,
    globals: &GlobalFlags,
) -> Result<()> {
    let workspace =
        rimz::workspace::WorkspaceResolver::resolve_participant(".", globals.root.clone())
            .context("resolving current workspace")?;
    let store = crate::cli::require_existing_store(&workspace)?;
    let mux = rimz::room::require_live_mux(globals.mux, &workspace)?;
    let machine_config = crate::cli::machine_config();
    if fresh {
        machine_config.require_readable_core_for_launch()?;
    }
    let room = RoomContext::from_resolved(
        &workspace,
        machine_config.clone(),
        mux,
        RoomSizing::OrdinaryTab,
    )?;
    let backend = room.backend();
    let mut projection = store
        .runtime_projection(rimz::RuntimeScope::Audit)
        .context("reading audit agent rollup")?;
    let caller = resolve_caller(&projection.agents);
    let focus = LaunchFocus::resolve(bg, caller.as_ref());
    let worktrees = local_worktrees(&workspace)?;
    let room_accounts = rimz::agents::room_accounts(
        &store.paths().workspace_record,
        Some(&workspace.project_root),
        &machine_config,
    );
    let mut warned_room_accounts = false;
    let scope = scope.map(|raw| {
        let path = Path::new(&raw);
        if path.is_absolute() {
            rimz::sandbox::map_caller_path(path).display().to_string()
        } else {
            raw
        }
    });
    let selector = lane_selector(scope, workspace.worktree_root == workspace.project_root);
    let scoped = matches!(selector, LaneResumeSelector::Scope(_));
    let rimz_bin = rimz::proc::rimz_exe();
    let mut plan_action =
        |agents: &[rimz::agents::AgentState], worktrees: &[rimz::harness::resume::LaneWorktree]| {
            plan_lane_resume(
                LaneResumeRequest {
                    selector: selector.clone(),
                    fresh,
                    agents,
                    worktrees,
                    current_root: &workspace.worktree_root,
                    project_root: &workspace.project_root,
                    workspace_id: &workspace.workspace_id,
                    max: machine_config.resume.max,
                    rimz_bin: &rimz_bin,
                    runtime: store.runtime_paths(),
                    accounts: &machine_config.accounts,
                },
                Path::is_dir,
                resume_session_present,
                rimz::store::runtime::agent_liveness,
                |path| match &room_accounts {
                    Ok(logins) => discover_lane_sessions(path, &machine_config.accounts, logins),
                    Err(error) => {
                        if !warned_room_accounts {
                            warned_room_accounts = true;
                            let _ = writeln!(
                                std::io::stderr(),
                                "rimz: skipping local session discovery: {error}"
                            );
                        }
                        Vec::new()
                    }
                },
                || {
                    let availability = rimz::harness::plan::LaunchAvailability::read_for(
                        store.runtime_paths(),
                        store.paths(),
                        &machine_config,
                        jiff::Timestamp::now(),
                        agents
                            .iter()
                            .filter(|agent| agent.parent_agent_id.is_none())
                            .map(rimz::agents::AgentState::login_key),
                    );
                    LaneRestoreConfig::load(
                        &machine_config,
                        &workspace.project_root,
                        move |kind, login, model| availability.unavailable_for(kind, login, model),
                    )
                    .map_err(|error| LaneResumeError::RestoreConfig {
                        message: error.to_string(),
                    })
                },
            )
        };
    let mut action = match plan_action(&projection.agents, &worktrees) {
        Ok(action) => action,
        Err(LaneResumeError::Unknown { scope }) if scoped => {
            let lanes =
                rimz::harness::resume::check_lane_scope(&scope, &projection.agents, &worktrees)
                    .err()
                    .unwrap_or_default();
            let lanes = super::list::known_lanes_suffix(&lanes);
            let recorded_session = projection
                .agents
                .iter()
                .any(|agent| agent.agent_id.as_str() == scope);
            if fresh || (!session_id_shaped(&scope) && !recorded_session) {
                bail!(
                    "no lane '{scope}' in this workspace{lanes}; resume one closed session with `rimz agents resume @<handle>` or `@<session-id>`"
                );
            }
            return resume_session_on_lane_miss(
                &scope,
                bg,
                globals,
                &machine_config.accounts,
                room_accounts,
                &lanes,
            );
        }
        Err(error) => return Err(error.into()),
    };

    let mut fresh_seats = Vec::new();
    let mut launch_reservations = None;
    if matches!(
        &action,
        LaneResumeAction::RestoreClosed { plan, .. } if plan.has_fresh_seats()
    ) {
        machine_config.require_readable_core_for_launch()?;
        let launch_caller = caller
            .as_ref()
            .map(|caller| {
                rimz::harness::ancestry::resolve_launch_caller(&projection.agents, caller)
            })
            .transpose()?
            .cloned();
        let (resolved_seats, resolved_reservations) = rimz::launcher::resolve_lane_fresh_seats(
            &workspace,
            &store,
            &machine_config,
            launch_caller.as_ref(),
            &mut action,
            &mut crate::cli::launch_interaction::CliInteraction,
            || {
                let refreshed_projection = store
                    .runtime_projection(rimz::RuntimeScope::Audit)
                    .context("reading audit agent rollup")?;
                let refreshed_worktrees = local_worktrees(&workspace)?;
                let refreshed = plan_action(&refreshed_projection.agents, &refreshed_worktrees)?;
                projection = refreshed_projection;
                Ok(refreshed)
            },
        )?;
        fresh_seats = resolved_seats;
        launch_reservations = resolved_reservations;
    }

    let cwd = match &action {
        LaneResumeAction::SplitClosed { cwd, .. } | LaneResumeAction::RestoreClosed { cwd, .. } => {
            cwd.clone()
        }
        LaneResumeAction::List { .. } | LaneResumeAction::Focus { .. } => {
            workspace.worktree_root.clone()
        }
    };
    let repo_root = if action.agent_kinds_needing_preflight().is_empty() {
        None
    } else {
        workspace.at_launch_dir(&cwd)?.cwd_project_root
    };
    let mut admitted = std::collections::HashSet::new();
    let mut noticed_hook_trust = std::collections::HashSet::new();
    let mut checked_folder_trust = std::collections::HashSet::new();
    let mut preflight_target = |target_cwd: &Path,
                                target_repo_root: Option<&Path>,
                                login: &rimz::agents::ProviderLogin,
                                agent: Option<&rimz::agents::AgentState>|
     -> Result<()> {
        let kind = login.kind();
        if admitted.insert(target_cwd.to_path_buf()) {
            crate::cli::launch_interaction::admit_lsp(target_cwd, &machine_config)?;
        }
        rimz::harness::launch::preflight_agent_kind(
            &workspace.project_root,
            kind.as_str(),
            target_cwd,
        )?;
        machine_config
            .accounts
            .validate_budget_for_login(&login.key())?;
        crate::cli::launch_interaction::preflight_hooks(
            login.health(&rimz::agents::ambient_env()),
            || {
                caller
                    .as_ref()
                    .map(|_| rimz::launcher::trust::Unattended::Agent)
            },
            || {
                let account =
                    rimz::launcher::trust::non_room_account_in(room_accounts.as_ref().ok(), login);
                rimz::config::definitions::hook_trust_fix(
                    kind,
                    agent.and_then(|agent| agent.profile.as_deref()),
                    None,
                    account,
                    false,
                    agent.map(|agent| (agent, "resume", None)),
                )
            },
            &mut noticed_hook_trust,
            &mut crate::cli::render::err(),
        )?;
        if checked_folder_trust.insert((login.key(), target_cwd.to_path_buf())) {
            let adapter = rimz::agents::find_definition(kind.as_str())
                .with_context(|| format!("unknown agent kind `{kind}`"))?;
            crate::cli::launch_interaction::preflight(
                kind.as_str(),
                target_cwd,
                adapter.folder_trust(
                    target_cwd,
                    target_repo_root,
                    &login.env(&rimz::agents::ambient_env()),
                ),
                None,
            )?;
        }
        Ok(())
    };
    let restored_agents = action.agents_needing_preflight(&projection.agents);
    for agent in &restored_agents {
        let login =
            rimz::harness::resume::relaunch_login(agent, None, true, &machine_config.accounts)?;
        let (target_cwd, target_repo_root) = if agent.checkout.is_some() {
            let path = Path::new(
                agent
                    .worktree_path
                    .as_deref()
                    .context("empty-dir agent has no recorded working directory")?,
            );
            rimz::agents::empty_dir::prepare_reentry(store.paths(), path)?;
            (path, None)
        } else {
            (cwd.as_path(), repo_root.as_deref())
        };
        preflight_target(target_cwd, target_repo_root, &login, Some(agent))?;
    }
    if let LaneResumeAction::RestoreClosed { plan, .. } = &mut action {
        for (kind, login_name) in plan.discovered_logins() {
            let login =
                rimz::agents::session_login(kind, login_name.as_ref(), &machine_config.accounts)?;
            preflight_target(&cwd, repo_root.as_deref(), &login, None)?;
        }
        for seat in &fresh_seats {
            let adapter = rimz::agents::find_definition(seat.cell.kind.as_str())
                .with_context(|| format!("unknown agent kind `{}`", seat.cell.kind))?;
            rimz::sandbox::preflight_launch(
                seat.isolation,
                &seat.cell.kind,
                seat.cell.skills.is_some(),
                adapter.manual_skill(),
            )?;
            rimz::harness::plan::ResumeLaunchPosture::from(&seat.cell)
                .validate_fresh_agent_file_lists(&seat.cell.kind)?;
            let seat_repo_root = if seat.cwd == cwd {
                repo_root.clone()
            } else {
                workspace.at_launch_dir(&seat.cwd)?.cwd_project_root
            };
            preflight_target(&seat.cwd, seat_repo_root.as_deref(), &seat.login, None)?;
        }
    }

    match action {
        LaneResumeAction::List { lanes } => render_lane_list(&mut crate::cli::render::out(), lanes),
        LaneResumeAction::Focus {
            lane_label,
            kind,
            launch,
        } => {
            if !focus.takes_focus() {
                writeln!(
                    std::io::stdout().lock(),
                    "lane '{lane_label}' is already live"
                )?;
                return Ok(());
            }
            let runtime = rimz::RuntimePaths::for_project_root(&workspace.project_root)?;
            let mut notices = Vec::new();
            let found = rimz::launcher::agent_pane::find(
                &workspace,
                &store,
                Some(backend.name()),
                &kind,
                &launch,
                &mut notices,
            );
            crate::cli::render::room::print_notices(notices)?;
            let (pane_id, session_name) = match found {
                Ok(pane) => (pane.pane_id, pane.session_name),
                Err(rimz::launcher::agent_pane::FindErr::Nowhere) => {
                    match lane_focus_candidate(&projection.agents, &kind, &launch) {
                        Some(agent) if agent.ended_at.is_some() => {
                            if let Some(found) = super::show::find_straggler_pane_in(
                                &workspace,
                                &store,
                                Some(backend.name()),
                                agent,
                                None,
                            )? {
                                found
                            } else {
                                let holders =
                                    rimz::agents::state::LaunchHolders::new(&projection.agents);
                                let liveness = rimz::store::runtime::straggler_liveness(
                                    &projection.agents,
                                    &holders,
                                    agent,
                                );
                                return Err(lane_straggler_no_pane_error(
                                    &lane_label,
                                    agent,
                                    liveness,
                                ));
                            }
                        }
                        Some(agent)
                            if rimz::store::runtime::agent_liveness(agent)
                                == rimz::store::runtime::AgentLiveness::ForeignNamespace =>
                        {
                            let name = agent.name.as_deref().unwrap_or(agent.agent_id.as_str());
                            bail!(
                                "cannot verify whether `{}:{name}` in lane '{lane_label}' is stopped from a private PID namespace; \
                                 run `rimz agents resume '{lane_label}'` from the host room",
                                agent.kind
                            );
                        }
                        _ => bail!("live lane agent has no bound pane"),
                    }
                }
                Err(err) => bail!("lane '{lane_label}': {err}; nothing was focused"),
            };
            rimz::mux::focus_anchor::execute_action(backend, &runtime, &session_name, pane_id)?;
            writeln!(
                std::io::stdout().lock(),
                "lane '{lane_label}' is already live — focused"
            )?;
            Ok(())
        }
        LaneResumeAction::SplitClosed {
            lane_label,
            cwd,
            channel,
            target_pane_id,
            commands,
            skipped,
            warnings,
            live_labels,
            ..
        } => {
            report_resume_skips(&skipped)?;
            report_posture_warnings(&warnings)?;
            let resumed = commands.len();
            for label in live_labels {
                writeln!(std::io::stdout().lock(), "skipped live {label}")?;
            }
            writeln!(
                std::io::stdout().lock(),
                "resuming {resumed} closed agent{} in '{lane_label}'",
                if resumed == 1 { "" } else { "s" }
            )?;
            let direction = rimz::mux::detect_terminal_size()
                .map(|(cols, rows)| rimz::mux::split_along_longer_edge(cols, rows))
                .unwrap_or_default();
            for pane in commands {
                backend.split_pane(SplitPaneOptions {
                    target: SplitTarget::SessionPane {
                        session_name: workspace.session_name.clone(),
                        pane_id: target_pane_id.clone(),
                    },
                    cwd: Some(cwd.to_string_lossy().into_owned()),
                    command: Some(pane.argv),
                    env: rimz::room::pane_identity_env(
                        &workspace,
                        &cwd,
                        channel.as_ref().map(rimz::ids::LaneName::as_str),
                    ),
                    title: pane.name,
                    close_on_exit: false,
                    placement: SplitPlacement::Rejoin(direction),
                    focus: focus.takes_focus(),
                })?;
            }
            Ok(())
        }
        LaneResumeAction::RestoreClosed {
            lane_label, plan, ..
        } => {
            report_discovery_skips(plan.discovery_skipped())?;
            report_resume_skips(plan.skipped())?;
            report_posture_warnings(plan.warnings())?;
            let MaterializedRecovery {
                resume: plan,
                tab_agents,
            } = plan.materialize(&store, &workspace.session_name)?;
            if let Some(reservations) = launch_reservations.take()
                && let Err(error) = reservations.commit()
            {
                for launch in &plan.team_launches {
                    let _ = store.fail_agent_launch_batch(&launch.batch);
                }
                return Err(anyhow::Error::from(error));
            }
            let count = plan.tabs.iter().map(ResumeTab::pane_count).sum::<usize>();
            writeln!(
                std::io::stdout().lock(),
                "{} {count} agent{} in '{lane_label}'",
                if fresh { "relaunching" } else { "resuming" },
                if count == 1 { "" } else { "s" }
            )?;
            for (index, (tab, agents)) in plan.tabs.into_iter().zip(tab_agents).enumerate() {
                if let Err(error) = room.open_resume_tab(tab, focus.takes_focus() && index == 0) {
                    for launch in plan
                        .team_launches
                        .iter()
                        .filter(|launch| launch.tab >= index)
                    {
                        let _ = store.fail_agent_launch_batch(&launch.batch);
                    }
                    return Err(error.into());
                }
                if let Err(err) = rimz::harness::rebirth::settle_refilled_seats(
                    &store,
                    &workspace.session_name,
                    &agents.refilled,
                ) {
                    let _ = writeln!(
                        std::io::stderr(),
                        "rimz: replaced agents stay pending: {err}"
                    );
                }
                if let Some(launch) = plan.team_launches.iter().find(|launch| launch.tab == index) {
                    rimz::harness::assist_log::record_tier_fallbacks(launch.batch.identities());
                    rimz::harness::assist_log::record_middleware_changes(launch.batch.identities());
                }
            }
            Ok(())
        }
    }
}

fn lane_focus_candidate<'a>(
    agents: &'a [rimz::agents::AgentState],
    kind: &rimz::ids::AgentKind,
    launch: &rimz::ids::AgentSessionId,
) -> Option<&'a rimz::agents::AgentState> {
    let holders = rimz::agents::state::LaunchHolders::new(agents);
    agents
        .iter()
        .filter(|agent| {
            &agent.kind == kind && agent.launch_key() == launch && !holders.replaced(agent)
        })
        .max_by(|left, right| {
            left.ended_at
                .is_none()
                .cmp(&right.ended_at.is_none())
                .then_with(|| left.last_activity.cmp(&right.last_activity))
                .then_with(|| left.agent_id.cmp(&right.agent_id))
        })
}

fn lane_straggler_no_pane_error(
    lane_label: &str,
    agent: &rimz::agents::AgentState,
    liveness: rimz::store::runtime::StragglerLiveness,
) -> anyhow::Error {
    let name = agent.name.as_deref().unwrap_or(agent.agent_id.as_str());
    match liveness {
        rimz::store::runtime::StragglerLiveness::Live { .. } => anyhow::anyhow!(
            "lane '{lane_label}' has `{}:{name}` ended, but its process is still running; \
             stop it with `rimz agents stop @{name}` before resuming",
            agent.kind
        ),
        rimz::store::runtime::StragglerLiveness::ForeignNamespace => anyhow::anyhow!(
            "cannot verify whether `{}:{name}` in lane '{lane_label}' is stopped from a private PID namespace; \
             run `rimz agents resume '{lane_label}'` from the host room",
            agent.kind
        ),
        rimz::store::runtime::StragglerLiveness::None => {
            anyhow::anyhow!("live lane agent has no bound pane")
        }
    }
}

fn lane_selector(scope: Option<String>, at_project_root: bool) -> LaneResumeSelector {
    match (scope, at_project_root) {
        (Some(scope), _) => LaneResumeSelector::Scope(scope),
        (None, true) => LaneResumeSelector::List,
        (None, false) => LaneResumeSelector::Current,
    }
}

pub(super) fn local_worktrees(workspace: &rimz::ResolvedWorkspace) -> Result<Vec<LaneWorktree>> {
    if workspace.root_class != rimz::workspace::RootClass::Repo {
        return Ok(Vec::new());
    }
    rimz::worktree::discover_owned(&workspace.project_root)?
        .into_iter()
        .map(|entry| {
            Ok(LaneWorktree {
                name: entry.marker.name,
                path: rimz::utils::path::normalize_path_lexical(&entry.path),
                branch: entry.branch,
            })
        })
        .collect()
}

/// Sessions under `path` in the room's own account homes, so every discovered
/// session is one the room may resume.
fn discover_lane_sessions(
    path: &Path,
    accounts: &rimz::config::AccountsConfig,
    logins: &rimz::agents::RoomAccounts,
) -> Vec<LocalSessionObservation> {
    let ambient = rimz::agents::ambient_env();
    rimz::agents::all_definitions()
        .filter(|adapter| {
            adapter.spec().capabilities.local_session_discovery
                != LocalSessionDiscovery::Unsupported
        })
        .flat_map(|adapter| {
            let kind = rimz::ids::AgentKind::new_unchecked(adapter.spec().kind);
            match logins.login(&kind, accounts) {
                Ok(login) => login.local_sessions(adapter, &[path], &ambient),
                Err(_) => Vec::new(),
            }
        })
        .filter(|observation| {
            std::fs::metadata(&observation.transcript_path)
                .is_ok_and(|metadata| metadata.is_file() && metadata.len() > 0)
        })
        .collect()
}

fn resume_session_on_lane_miss(
    scope: &str,
    bg: bool,
    globals: &GlobalFlags,
    accounts: &rimz::config::AccountsConfig,
    room_accounts: std::result::Result<rimz::agents::RoomAccounts, rimz::agents::RoomLoginErr>,
    lanes: &str,
) -> Result<()> {
    match resume_agent(
        &format!("@{scope}"),
        bg,
        None,
        super::SessionResumeOverrides::default(),
        globals,
    ) {
        Ok(()) => return Ok(()),
        Err(error) if crate::cli::resolution_missed(&error) => {}
        Err(error) => return Err(error),
    }
    let miss = format!(
        "no lane and no session matched '{scope}' in this workspace{lanes}; resume one closed session with `rimz agents resume @<handle>` or a session-id prefix"
    );
    if scope.len() < 36 {
        bail!(
            "{miss}; a prefix matches only sessions RimZ recorded; the full id also searches the room account's provider homes"
        );
    }
    let logins = room_accounts?;
    let ambient = rimz::agents::ambient_env();
    let session_id = scope.into();
    let mut found = Vec::new();
    let mut searched = Vec::new();
    let mut commands = Vec::new();
    for adapter in rimz::agents::all_definitions() {
        let kind = rimz::ids::AgentKind::new_unchecked(adapter.spec().kind);
        let Ok(login) = logins.login(&kind, accounts) else {
            continue;
        };
        let located = match login.locate_session(adapter, &session_id, &ambient) {
            rimz::agents::session::LocalSessionLookup::Found(_) => true,
            rimz::agents::session::LocalSessionLookup::NotFound => false,
            rimz::agents::session::LocalSessionLookup::Unsupported => continue,
        };
        let home = format!(
            "{kind}: {}",
            provider_home_label(adapter.config_home(&login.env(&ambient)).as_deref())
        );
        if !located {
            searched.push(home);
            continue;
        }
        found.push(home);
        let mut argv = vec!["rimz", "agents", kind.as_str(), "--resume", scope];
        if bg {
            argv.push("--bg");
        }
        commands.push(format!("`{}`", crate::cli::usage::shell_command(argv)));
    }
    if !found.is_empty() {
        bail!(
            "session `{scope}` was found in {}, but RimZ has not recorded it; nothing was launched; run {}; a profile of the same kind may replace the kind name",
            found.join(", "),
            commands.join(" or ")
        );
    }
    if searched.is_empty() {
        bail!("{miss}; no provider homes could be searched");
    }
    bail!("{miss}; searched provider homes: {}", searched.join(", "))
}

fn provider_home_label(home: Option<&Path>) -> String {
    home.map_or_else(
        || "an unresolved provider home".to_owned(),
        |home| home.display().to_string(),
    )
}

fn session_id_shaped(scope: &str) -> bool {
    (8..=36).contains(&scope.len())
        && scope.bytes().enumerate().all(|(index, byte)| match index {
            8 | 13 | 18 | 23 => byte == b'-',
            _ => matches!(byte, b'0'..=b'9' | b'a'..=b'f'),
        })
}

fn report_resume_skips(skips: &[ResumeSkip]) -> Result<()> {
    let mut out = std::io::stderr().lock();
    for skip in skips {
        writeln!(
            out,
            "rimz: not resumed: {} ({})",
            skip.label,
            skip.reason.label()
        )?;
    }
    Ok(())
}

fn report_posture_warnings(warnings: &[String]) -> Result<()> {
    let mut out = std::io::stderr().lock();
    for warning in warnings {
        writeln!(out, "rimz: {warning}")?;
    }
    Ok(())
}

fn report_discovery_skips(skips: &[LocalSessionObservation]) -> Result<()> {
    let mut out = std::io::stderr().lock();
    for observation in skips {
        writeln!(
            out,
            "rimz: not resumed: {} {} (older run)",
            observation.kind, observation.session_id
        )?;
    }
    Ok(())
}

fn render_lane_list(out: &mut impl Write, mut lanes: Vec<LaneSummary>) -> Result<()> {
    let had_lanes = !lanes.is_empty();
    lanes.retain(|lane| lane.members > lane.live);
    let Some(first) = lanes.first() else {
        writeln!(
            out,
            "{}",
            if had_lanes {
                "nothing to resume: every lane's agents are live (rimz agents list --all)"
            } else {
                "nothing to resume"
            }
        )?;
        return Ok(());
    };
    let hint = shlex::try_quote(&first.label)?.into_owned();
    let mut table =
        crate::cli::render::Table::new(["LANE", "MEMBERS", "LIVE", "CLOSED", "LAST ACTIVE"])
            .right(&[1, 2, 3, 4]);
    let now = Timestamp::now();
    for lane in lanes {
        table.row([
            crate::cli::render::cell(lane.label),
            crate::cli::render::cell(lane.members.to_string()),
            crate::cli::render::cell(lane.live.to_string()),
            crate::cli::render::cell((lane.members - lane.live).to_string()),
            crate::cli::render::cell(crate::cli::render::rel_age(lane.freshest, now)),
        ]);
    }
    table.render(out)?;
    writeln!(out, "resume one: rimz agents resume {hint}")?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn session_id_shape_accepts_only_lowercase_uuid_prefixes_of_at_least_eight_digits() {
        let cases = [
            ("aaaaaaaa-bbbb-4ccc-8ddd-eeeeeeeeeeee", true),
            ("aaaaaaaa", true),
            ("aaaaaaaa-", true),
            ("aaaaaaaa-bbbb-4ccc-8ddd", true),
            ("aaaaaaa", false),
            ("AAAAAAAA-bbbb-4ccc-8ddd-eeeeeeeeeeee", false),
            ("aaaaaaaabbbb4ccc8dddeeeeeeeeeeee", false),
            ("{aaaaaaaa-bbbb-4ccc-8ddd-eeeeeeeeeeee}", false),
            ("urn:uuid:aaaaaaaa-bbbb-4ccc-8ddd-eeeeeeeeeeee", false),
            ("#aaaaaaaa-bbbb-4ccc-8ddd-eeeeeeeeeeee", false),
            ("saved-session", false),
            ("aaaaaaa-abbbb-4ccc-8ddd-eeeeeeeeeeee", false),
        ];
        assert_eq!(
            cases.map(|(scope, _)| (scope, session_id_shaped(scope))),
            cases
        );
    }

    #[test]
    fn recorded_resume_allows_peers_but_refuses_children() {
        let mut agent = rimz::testkit::agent_state("claude", "saved", Timestamp::UNIX_EPOCH);
        agent.name = Some("peer".into());
        agent.ended_at = Some(Timestamp::UNIX_EPOCH);
        agent.launch_depth = Some(3);
        agent.launched_by = Some(rimz::agents::LaunchedBy {
            kind: rimz::ids::AgentKind::new_unchecked("codex"),
            agent_id: "launcher".into(),
        });
        validate_recorded_resume(&agent, std::slice::from_ref(&agent), &agent.kind, None).unwrap();

        agent.parent_agent_id = Some("parent".into());
        agent.launched_by = None;
        agent.launch_depth = Some(1);
        let error =
            validate_recorded_resume(&agent, std::slice::from_ref(&agent), &agent.kind, None)
                .unwrap_err()
                .to_string();
        assert_eq!(
            error,
            "@peer is a child session; reopen it with `rimz agents resume @peer`"
        );
        assert!(!error.contains("rimz subagents"), "{error}");

        agent.launch_depth = None;
        let error =
            validate_recorded_resume(&agent, std::slice::from_ref(&agent), &agent.kind, None)
                .unwrap_err()
                .to_string();
        assert_eq!(
            error,
            "@peer is a provider-native subagent and cannot be reopened"
        );
        assert!(!error.contains("rimz subagents"), "{error}");
    }

    #[test]
    fn recorded_provider_resume_refuses_mismatched_spec() {
        let mut agent = rimz::testkit::agent_state("claude", "saved", Timestamp::UNIX_EPOCH);
        agent.name = Some("old-handle".into());
        agent.profile = Some("original".into());
        for (kind, profile) in [("codex", None), ("claude", Some("different"))] {
            let error = validate_recorded_resume(
                &agent,
                std::slice::from_ref(&agent),
                &rimz::ids::AgentKind::new_unchecked(kind),
                profile,
            )
            .unwrap_err()
            .to_string();
            assert!(error.contains("rimz agents resume @old-handle"), "{error}");
        }
        agent.profile = Some("~repo-dev".into());
        let error = validate_recorded_resume(
            &agent,
            std::slice::from_ref(&agent),
            &rimz::ids::AgentKind::new_unchecked("claude"),
            Some("different"),
        )
        .unwrap_err()
        .to_string();
        assert!(error.contains("(profile repo-dev)"), "{error}");
        assert!(!error.contains("~repo-dev"), "{error}");
    }

    #[test]
    fn lane_list_only_offers_closed_members_with_a_quoted_hint() {
        let lane = |label: &str, members, live| LaneSummary {
            path: Path::new("/repo").to_owned(),
            label: label.to_owned(),
            members,
            live,
            freshest: Timestamp::UNIX_EPOCH,
        };
        let mut out = Vec::new();
        render_lane_list(&mut out, vec![lane("#live", 1, 1), lane("#docs", 2, 1)]).unwrap();
        let text = String::from_utf8(out).unwrap();
        assert!(!text.contains("#live"), "{text}");
        assert!(text.contains("LAST ACTIVE"), "{text}");
        assert!(text.contains("#docs"));
        assert!(text.ends_with("resume one: rimz agents resume '#docs'\n"));
    }

    #[test]
    fn lane_list_explains_both_empty_states() {
        for (lanes, expected) in [
            (vec![], "nothing to resume\n"),
            (
                vec![LaneSummary {
                    path: Path::new("/repo").to_owned(),
                    label: "#live".to_owned(),
                    members: 1,
                    live: 1,
                    freshest: Timestamp::UNIX_EPOCH,
                }],
                "nothing to resume: every lane's agents are live (rimz agents list --all)\n",
            ),
        ] {
            let mut out = Vec::new();
            render_lane_list(&mut out, lanes).unwrap();
            assert_eq!(String::from_utf8(out).unwrap(), expected);
        }
    }

    #[test]
    fn selector_translation_preserves_cli_precedence() {
        assert_eq!(
            lane_selector(Some("docs".to_owned()), true),
            LaneResumeSelector::Scope("docs".to_owned())
        );
        assert_eq!(lane_selector(None, true), LaneResumeSelector::List);
        assert_eq!(lane_selector(None, false), LaneResumeSelector::Current);
    }

    #[test]
    fn child_reopen_receipt_confirms_explicit_account_only_when_reopened() {
        use rimz::launcher::child_resume::ReopenChildOutcome;

        let mut child = rimz::testkit::agent_state("claude", "child-sess", Timestamp::UNIX_EPOCH);
        child.name = Some("quiet-otter".into());
        let work: rimz::ids::LoginName = "work".parse().unwrap();
        let default = rimz::ids::LoginName::default_login();

        let actual = [
            child_reopen_receipt(
                &child,
                ReopenChildOutcome::Reopened,
                LaunchFocus::Take,
                None,
            ),
            child_reopen_receipt(
                &child,
                ReopenChildOutcome::Reopened,
                LaunchFocus::Take,
                Some(&work),
            ),
            child_reopen_receipt(
                &child,
                ReopenChildOutcome::Reopened,
                LaunchFocus::Keep,
                Some(&default),
            ),
            child_reopen_receipt(
                &child,
                ReopenChildOutcome::AlreadyBound,
                LaunchFocus::Take,
                Some(&work),
            ),
            child_reopen_receipt(
                &child,
                ReopenChildOutcome::AlreadyBound,
                LaunchFocus::Keep,
                Some(&work),
            ),
        ];
        assert_eq!(
            actual,
            [
                "reopened claude:quiet-otter (child-sess)",
                "reopened claude:quiet-otter (child-sess); on account `work`",
                "reopened claude:quiet-otter (child-sess); on account `default`",
                "focused claude:quiet-otter",
                "claude:quiet-otter is already live",
            ]
        );
    }

    #[cfg(any(target_os = "linux", target_os = "macos"))]
    #[test]
    fn validate_recorded_resume_handles_live_straggler_same_pid_clear_and_foreign_ns() {
        let kind = rimz::ids::AgentKind::new_unchecked("claude");
        let current_owner = rimz::store::runtime::current_process_owner(
            rimz::pane::RuntimeOwnerKind::Agent,
            "live-owner",
        );
        let current_start = current_owner
            .process_start
            .clone()
            .expect("current process start token");
        #[cfg(target_os = "linux")]
        let bare_ticks = current_start
            .strip_prefix("ns:")
            .and_then(|rest| rest.split_once(':'))
            .map_or(current_start.as_str(), |(_, ticks)| ticks)
            .to_owned();
        #[cfg(not(target_os = "linux"))]
        let bare_ticks = current_start.clone();

        // 1. Unended live solo agent refuses naming both focus and stop.
        let mut live_solo =
            rimz::testkit::agent_state("claude", "sess-live", Timestamp::UNIX_EPOCH);
        live_solo.name = Some("bright-otter".into());
        live_solo.runtime_owner = Some(current_owner.clone());
        let err =
            validate_recorded_resume(&live_solo, std::slice::from_ref(&live_solo), &kind, None)
                .expect_err("unended live solo must refuse");
        let text = err.to_string();
        assert!(
            text.contains("rimz agents focus @bright-otter")
                && text.contains("rimz agents stop @bright-otter"),
            "{text}"
        );

        // 2. Ended live straggler refuses naming `rimz agents stop @<name>`.
        let mut straggler = live_solo.clone();
        straggler.agent_id = "sess-straggler".into();
        straggler.ended_at = Some(Timestamp::UNIX_EPOCH);
        let err =
            validate_recorded_resume(&straggler, std::slice::from_ref(&straggler), &kind, None)
                .expect_err("ended live straggler must refuse");
        let text = err.to_string();
        assert!(
            text.contains("ended, but its process is still running")
                && text.contains("rimz agents stop @bright-otter"),
            "{text}"
        );

        // 3. Ended same-PID `/clear` predecessor (including bare vs tagged) is allowed to resume.
        let mut bare_predecessor = straggler.clone();
        bare_predecessor.runtime_owner = Some(rimz::pane::RuntimeOwner::new(
            rimz::pane::RuntimeOwnerKind::Agent,
            "bare-old",
            current_owner.pid,
            Some(bare_ticks),
        ));
        let mut unended_successor =
            rimz::testkit::agent_state("claude", "sess-successor", Timestamp::UNIX_EPOCH);
        unended_successor.runtime_owner = Some(current_owner);
        validate_recorded_resume(
            &bare_predecessor,
            &[bare_predecessor.clone(), unended_successor],
            &kind,
            None,
        )
        .expect("same-PID /clear predecessor must not block resume");

        // 4. ForeignNamespace ended unreplaced row fails closed on Linux.
        #[cfg(target_os = "linux")]
        {
            let ns = rimz::proc::pid_namespace_id().expect("Linux PID namespace");
            let foreign_ns = ns.parse::<u64>().unwrap().wrapping_add(1);
            let mut foreign = straggler;
            foreign.runtime_owner = Some(rimz::pane::RuntimeOwner::new(
                rimz::pane::RuntimeOwnerKind::Agent,
                "foreign",
                std::process::id(),
                Some(format!("ns:{foreign_ns}:12345")),
            ));
            let err =
                validate_recorded_resume(&foreign, std::slice::from_ref(&foreign), &kind, None)
                    .expect_err("foreign-ns straggler must fail closed");
            assert!(err.to_string().contains("private PID namespace"), "{err}");
        }
    }

    #[cfg(any(target_os = "linux", target_os = "macos"))]
    #[test]
    fn validate_recorded_resume_handles_team_seats_and_same_role_liveness() {
        let kind = rimz::ids::AgentKind::new_unchecked("claude");
        let current_owner = rimz::store::runtime::current_process_owner(
            rimz::pane::RuntimeOwnerKind::Agent,
            "live-seat-owner",
        );
        let lane_saved: rimz::ids::Lane = serde_json::from_value(serde_json::json!({
            "home": "worktree",
            "path": "/repo/.wt/saved",
            "name": "saved"
        }))
        .unwrap();
        let lane_other: rimz::ids::Lane = serde_json::from_value(serde_json::json!({
            "home": "worktree",
            "path": "/repo/.wt/other",
            "name": "other"
        }))
        .unwrap();

        let mut closed_seat =
            rimz::testkit::agent_state("claude", "sess-closed-seat", Timestamp::UNIX_EPOCH);
        closed_seat.name = Some("coder-pet".into());
        closed_seat.team = Some("forge".into());
        closed_seat.role = Some("coder".into());
        closed_seat.lane = Some(lane_saved.clone());
        closed_seat.ended_at = Some(Timestamp::UNIX_EPOCH);

        validate_recorded_resume(
            &closed_seat,
            std::slice::from_ref(&closed_seat),
            &kind,
            None,
        )
        .expect("closed team seat must pass on single-agent resume");

        let mut live_same_role =
            rimz::testkit::agent_state("claude", "sess-live-coder", Timestamp::UNIX_EPOCH);
        live_same_role.name = Some("fresh-coder".into());
        live_same_role.team = Some("forge".into());
        live_same_role.role = Some("coder".into());
        live_same_role.lane = Some(lane_saved.clone());
        live_same_role.runtime_owner = Some(current_owner.clone());
        let live_err = validate_recorded_resume(
            &closed_seat,
            &[closed_seat.clone(), live_same_role.clone()],
            &kind,
            None,
        )
        .expect_err("live same-role seat in same team instance must refuse")
        .to_string();
        assert!(
            live_err.contains("claude:fresh-coder")
                && live_err.contains("rimz agents focus @fresh-coder"),
            "{live_err}"
        );

        let mut straggler_same_role = live_same_role.clone();
        straggler_same_role.ended_at = Some(Timestamp::UNIX_EPOCH);
        let straggler_err = validate_recorded_resume(
            &closed_seat,
            &[closed_seat.clone(), straggler_same_role],
            &kind,
            None,
        )
        .expect_err("ended straggler same-role seat must refuse")
        .to_string();
        assert!(
            straggler_err.contains("its process is still running")
                && straggler_err.contains("rimz agents stop @fresh-coder"),
            "{straggler_err}"
        );

        let mut live_other_role = live_same_role.clone();
        live_other_role.agent_id = "sess-live-reviewer".into();
        live_other_role.name = Some("live-reviewer".into());
        live_other_role.role = Some("reviewer".into());
        let mut live_other_lane = live_same_role.clone();
        live_other_lane.agent_id = "sess-other-lane-coder".into();
        live_other_lane.name = Some("other-coder".into());
        live_other_lane.lane = Some(lane_other);
        validate_recorded_resume(
            &closed_seat,
            &[closed_seat.clone(), live_other_role, live_other_lane],
            &kind,
            None,
        )
        .expect("different role or different lane must not block closed seat");

        #[cfg(target_os = "linux")]
        {
            let ns = rimz::proc::pid_namespace_id().expect("Linux PID namespace");
            let foreign_ns = ns.parse::<u64>().unwrap().wrapping_add(1);
            let mut foreign_same_role = live_same_role;
            foreign_same_role.runtime_owner = Some(rimz::pane::RuntimeOwner::new(
                rimz::pane::RuntimeOwnerKind::Agent,
                "foreign-seat",
                std::process::id(),
                Some(format!("ns:{foreign_ns}:12345")),
            ));
            let err = validate_recorded_resume(
                &closed_seat,
                &[closed_seat.clone(), foreign_same_role],
                &kind,
                None,
            )
            .expect_err("foreign-ns same-role seat must fail closed");
            assert!(err.to_string().contains("private PID namespace"), "{err}");
        }
    }

    #[test]
    fn lane_straggler_no_pane_error_cites_actionable_recovery() {
        let mut agent =
            rimz::testkit::agent_state("claude", "sess-straggler", Timestamp::UNIX_EPOCH);
        agent.name = Some("calm-fox".into());
        agent.ended_at = Some(Timestamp::UNIX_EPOCH);

        let live_msg = lane_straggler_no_pane_error(
            "#feat",
            &agent,
            rimz::store::runtime::StragglerLiveness::Live { pid: 42 },
        )
        .to_string();
        assert!(
            live_msg.contains("rimz agents stop @calm-fox") && live_msg.contains("still running"),
            "{live_msg}"
        );

        let foreign_msg = lane_straggler_no_pane_error(
            "#feat",
            &agent,
            rimz::store::runtime::StragglerLiveness::ForeignNamespace,
        )
        .to_string();
        assert!(
            foreign_msg.contains("private PID namespace")
                && foreign_msg.contains("rimz agents resume '#feat'"),
            "{foreign_msg}"
        );
    }
}
