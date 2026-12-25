use super::*;

use std::collections::HashSet;
use std::time::Duration;

use super::runs_lookup::newest_run_by_ref;
use crate::cli::{render, select};
use rimz::agents::state::session_row;
use rimz::harness::stop_booking::{StopBooking, book_stop};
use rimz::launcher::stop::{self as tree, StopRoom};
pub(in crate::cli) use rimz::launcher::stop::{StopTerms, TabClose, TreeStop};

#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) enum WhenIdle {
    After(Duration),
    Off,
    Reference(String),
}

/// The rest a bare `--when-idle` waits for.
pub(super) const WHEN_IDLE_DEFAULT: &str = rimz::harness::stop_booking::IDLE_REST_DEFAULT;

pub(super) fn parse_when_idle(raw: &str) -> std::result::Result<WhenIdle, String> {
    if raw.starts_with('@') {
        return Ok(WhenIdle::Reference(raw.to_owned()));
    }
    match rimz::harness::stop_booking::parse_idle_rest(raw) {
        Ok(Some(after)) => Ok(WhenIdle::After(after)),
        Ok(None) => Ok(WhenIdle::Off),
        Err(err) => Err(format!(
            "{err}; use `rimz agents stop <ref> --when-idle <duration>`"
        )),
    }
}

pub(super) fn normalize_stop(
    reference: Option<String>,
    when_idle: Option<WhenIdle>,
) -> Result<(String, Option<WhenIdle>)> {
    let usage = || {
        crate::cli::usage::UsageError::new(
            "name one reference: rimz agents stop <ref> --when-idle <duration>".to_owned(),
        )
    };
    match (reference, when_idle) {
        (None, None) => Err(crate::cli::usage::UsageError::new(
            "name one reference: rimz agents stop <ref>".to_owned(),
        )
        .into()),
        (None, Some(WhenIdle::Reference(reference))) => {
            let default = parse_when_idle(WHEN_IDLE_DEFAULT).map_err(anyhow::Error::msg)?;
            Ok((reference, Some(default)))
        }
        (None, _) | (Some(_), Some(WhenIdle::Reference(_))) => Err(usage().into()),
        (Some(reference), when_idle) => Ok((reference, when_idle)),
    }
}

pub(super) fn worktree_name_for_lane<'a>(
    workspace: &rimz::ResolvedWorkspace,
    worktree: &rimz::config::WorktreeConfig,
    lane: Option<&'a rimz::ids::Lane>,
    fallback_path: Option<&'a str>,
) -> Option<&'a str> {
    if let Some(lane) = lane {
        let name =
            rimz::worktree::worktree_name_for_path(workspace, worktree, Path::new(lane.path()))?;
        return lane
            .name()
            .is_none_or(|lane_name| lane_name.as_str() == name)
            .then_some(name);
    }
    rimz::worktree::worktree_name_for_path(workspace, worktree, Path::new(fallback_path?))
}

pub(in crate::cli) fn resume_worktree_name<'a>(
    workspace: &rimz::ResolvedWorkspace,
    agent: &'a AgentState,
) -> Option<&'a str> {
    worktree_name_for_lane(
        workspace,
        &crate::cli::machine_config().agents.worktree,
        agent.lane.as_ref(),
        agent.lane_path(),
    )
}

pub(in crate::cli) fn offers_resume(agent: &AgentState) -> bool {
    !agent.is_provider_subagent()
        && agent.parent_agent_id.is_none()
        && !agent.launch_depth.is_some_and(|depth| depth > 0)
        && rimz::agents::registry::session_resumable(agent.kind.as_str(), &agent.agent_id)
}

pub(super) fn team_seat_command(team: &str, role: &str, worktree: Option<&str>) -> Vec<String> {
    let mut args = vec!["agents".to_owned(), format!("{team}.{role}")];
    if let Some(worktree) = worktree {
        args.extend([
            "-w".to_owned(),
            worktree.to_owned(),
            "--existing".to_owned(),
        ]);
    }
    args
}

fn resume_command(
    reference: &str,
    team_role: Option<(&str, &str)>,
    worktree: Option<&str>,
) -> Vec<String> {
    rimz::address::closed::Reopen::for_row(reference, team_role, worktree).argv()
}

pub(super) fn stop_agent(
    reference: Option<String>,
    filters: Vec<String>,
    all: bool,
    when_idle: Option<WhenIdle>,
    globals: &GlobalFlags,
) -> Result<()> {
    if select::filter_help(&filters)? {
        return Ok(());
    }
    let references = Vec::from_iter(reference.clone());
    if select::selects(&references, &filters) {
        if when_idle.is_some() {
            return Err(crate::cli::usage::UsageError::new(
                "--when-idle takes one reference: rimz agents stop <ref> --when-idle <duration>"
                    .to_owned(),
            )
            .into());
        }
        let ctx = Ctx::open(globals)?;
        let flags = select::TargetFlags {
            references: &references,
            filters: &filters,
            all,
            room: false,
        };
        return match select::select_targets(&ctx, "stop", flags)? {
            select::Targets::Selected(selected) => stop_selected(&ctx, globals, selected),
            select::Targets::References(_) | select::Targets::Done => Ok(()),
        };
    }
    let (reference, when_idle) = normalize_stop(reference, when_idle)?;
    if let Some(when_idle) = when_idle {
        return request_idle_stop(&reference, when_idle, globals);
    }
    let ctx = Ctx::open(globals)?;
    let (workspace, store) = (&ctx.workspace, &ctx.store);
    let snapshot = ctx.cached_snapshot()?;
    let current_channel = &ctx.address_context();
    if all && reference != "@me" && !rimz::address::is_leader(&reference) {
        let live_result = rimz::address::resolve_many(&snapshot, &reference, None, current_channel);
        let straggler_matches =
            resolve_stragglers_many(&ctx, globals, &reference, current_channel)?;
        let mut selected = match live_result {
            Ok(matches) => matches
                .into_iter()
                .map(|agent| select::Selected {
                    address: rimz::address::paste_address(agent, &snapshot, current_channel),
                    agent: Some((agent.kind.clone(), agent.agent_id.clone())),
                })
                .collect::<Vec<_>>(),
            Err(err)
                if matches!(
                    err,
                    rimz::address::TargetErr::NoMatch { .. }
                        | rimz::address::TargetErr::NoMatchInChannel { .. }
                        | rimz::address::TargetErr::PaneUnbound { .. }
                ) && !straggler_matches.is_empty() =>
            {
                Vec::new()
            }
            Err(err) => return Err(err.into()),
        };
        let mut seen: HashSet<_> = selected
            .iter()
            .filter_map(|item| item.agent.clone())
            .collect();
        let live_peers = rimz::address::addressable_agents(&snapshot);
        for straggler in straggler_matches {
            let key = (straggler.kind.clone(), straggler.agent_id.clone());
            if seen.insert(key.clone()) {
                let mut peers = live_peers.clone();
                peers.push(&straggler);
                selected.push(select::Selected {
                    address: rimz::address::agent_handle(&straggler, &peers, true),
                    agent: Some(key),
                });
            }
        }
        return stop_selected(&ctx, globals, selected);
    }
    let live_agent_result =
        crate::cli::resolve_agent_one(store, &snapshot, &reference, None, current_channel).map_err(
            |mut err| {
                if let Some(ambiguity) = err.downcast_mut::<render::AmbiguousAgents>() {
                    ambiguity.offer_all("stop");
                }
                err
            },
        );
    let live_agent = live_agent_result.as_ref().ok().copied();
    if let Some(live_agent) = live_agent {
        let peers = rimz::address::addressable_agents(&snapshot);
        let label = rimz::address::handle_with_name(
            &rimz::address::paste_address(live_agent, &snapshot, current_channel),
            live_agent.name.as_deref(),
        );
        let error_label = rimz::address::named_handle(live_agent, &peers, true);
        let stop = stop_resolved(&ctx, globals, &snapshot, &[live_agent])?.remove(0);
        return finish_single_stop(workspace, live_agent, &label, &error_label, stop);
    }
    if let Err(live_err) = &live_agent_result
        && crate::cli::resolution_missed(live_err)
        && let Some(ResolvedStraggler {
            agent: straggler,
            read,
        }) = resolve_straggler_one(&ctx, globals, &reference, current_channel, Some("stop"))?
    {
        let mut peers = rimz::address::addressable_agents(&snapshot);
        peers.push(&straggler);
        let label = rimz::address::named_handle(&straggler, &peers, true);
        let terms = StopTerms {
            read,
            ..Default::default()
        };
        let stop = stop_resolved_with(&ctx, globals, &snapshot, &[&straggler], terms)?
            .expect("StopTerms without still_due always runs")
            .remove(0);
        return finish_single_stop(workspace, &straggler, &label, &label, stop);
    }
    if let Some(run) =
        newest_run_by_ref(store, &reference, live_agent)?.filter(|run| run.peer.is_none())
    {
        let label = run.agent_name.as_deref().unwrap_or(run.run_id.as_str());
        let stop = stop_run_agent(&ctx, globals, &run)?;
        let mut out = render::out();
        report_children(&stop, &mut out)?;
        if stop.error().is_some() {
            return stop.into_result(label);
        }
        writeln!(out, "stopped {label} (run)")?;
        return Ok(());
    }
    live_agent_result.map(|_| ())
}

fn finish_single_stop(
    workspace: &rimz::ResolvedWorkspace,
    agent: &AgentState,
    label: &str,
    error_label: &str,
    stop: TreeStop,
) -> Result<()> {
    let mut out = render::out();
    report_children(&stop, &mut out)?;
    if stop.error().is_some() {
        return stop.into_result(error_label);
    }
    let mut receipt = format!("stopped {label} ({})", agent.kind);
    if offers_resume(agent) {
        let name = agent.name.as_deref().unwrap_or(agent.agent_id.as_str());
        let args = resume_command(
            &format!("@{name}"),
            agent.team.as_deref().zip(agent.role.as_deref()),
            resume_worktree_name(workspace, agent),
        );
        let command = crate::cli::usage::shell_command(
            std::iter::once("rimz").chain(args.iter().map(String::as_str)),
        );
        receipt.push_str(&format!("; resume: {command}"));
    }
    writeln!(out, "{receipt}")?;
    Ok(())
}

/// A live straggler resolved from `Audit` or containment-only pane lookup, with any hosting read
/// already taken so the caller can reuse it without listing panes twice.
pub(super) struct ResolvedStraggler {
    pub(super) agent: AgentState,
    pub(super) read: Option<rimz::sidebar::produce::hosting::HostingRead>,
}

/// Live non-provider-subagent stragglers in `Audit`, newest-first and deduplicated by OS process
/// so two ended rows from the same process never collide ambiguously.
fn live_stragglers_in_audit(store: &rimz::Store) -> Result<Vec<AgentState>> {
    let audit = store
        .runtime_projection(rimz::RuntimeScope::Audit)
        .context("reading audit agent rollup")?;
    let stragglers = rimz::store::runtime::live_stragglers(&audit.agents);
    let mut deduped: Vec<AgentState> = Vec::with_capacity(stragglers.len());
    for candidate in stragglers {
        if !deduped
            .iter()
            .any(|existing| rimz::store::runtime::shares_owner_process(candidate, existing))
        {
            deduped.push(candidate.clone());
        }
    }
    Ok(deduped)
}

fn resolve_straggler_pane(
    ctx: &Ctx,
    globals: &GlobalFlags,
    trimmed: &str,
) -> Result<Option<ResolvedStraggler>> {
    let Ok(pane_id) = rimz::ids::PaneId::parse(trimmed) else {
        return Ok(None);
    };
    let read = match rimz::sidebar::produce::hosting::read_hosting(
        &ctx.workspace,
        &ctx.store,
        globals.mux,
    ) {
        Ok(read) => read,
        Err(mut err) => {
            let _ = render::room::print_notices(std::mem::take(&mut err.notices));
            return Err(err.into());
        }
    };
    let holders = rimz::agents::state::LaunchHolders::new(read.agents());
    let owner = match read.pane_owner(&pane_id) {
        Ok(Some(owner))
            if rimz::store::runtime::is_live_straggler(read.agents(), &holders, owner) =>
        {
            Some(owner.clone())
        }
        Ok(_) | Err(_) => None,
    };
    Ok(owner.map(|agent| ResolvedStraggler {
        agent,
        read: Some(read),
    }))
}

fn select_straggler_one(
    snapshot: &rimz::store::snapshot::SidebarSnapshot,
    reference: &str,
    context: &rimz::address::AddressContext,
    offer_all: Option<&'static str>,
) -> Result<Option<AgentState>> {
    let matches = match rimz::address::resolve_many(snapshot, reference, None, context) {
        Ok(matches) => matches,
        Err(
            rimz::address::TargetErr::NoMatch { .. }
            | rimz::address::TargetErr::NoMatchInChannel { .. },
        ) => {
            if context.channel.is_none() {
                return Ok(None);
            }
            let unscoped = crate::cli::CurrentChannel::Unscoped.address_context();
            match rimz::address::resolve_many(snapshot, reference, None, &unscoped) {
                Ok(matches) => matches,
                Err(
                    rimz::address::TargetErr::NoMatch { .. }
                    | rimz::address::TargetErr::NoMatchInChannel { .. },
                ) => return Ok(None),
                Err(err) => return Err(err.into()),
            }
        }
        Err(err) => return Err(err.into()),
    };
    if matches.len() > 1 {
        let mut ambiguity =
            render::AmbiguousAgents::new(reference, &matches, snapshot, context, true);
        if let Some(verb) = offer_all {
            ambiguity.offer_all(verb);
        }
        return Err(ambiguity.into());
    }
    Ok(matches.first().map(|agent| (*agent).clone()))
}

/// Resolve one live straggler by `@name`/id/role or by `<pane_id>` (via `HostingRead`'s
/// containment-only lookup). Returns `Ok(None)` when no straggler matches. Pass
/// `offer_all: Some("stop")` only for verbs that accept `--all`.
pub(super) fn resolve_straggler_one(
    ctx: &Ctx,
    globals: &GlobalFlags,
    reference: &str,
    context: &rimz::address::AddressContext,
    offer_all: Option<&'static str>,
) -> Result<Option<ResolvedStraggler>> {
    let stragglers = live_stragglers_in_audit(&ctx.store)?;
    if stragglers.is_empty() {
        return Ok(None);
    }
    let trimmed = reference.trim();
    if trimmed.contains(':') {
        return resolve_straggler_pane(ctx, globals, trimmed);
    }
    let snapshot = rimz::store::snapshot::SidebarSnapshot::build_with_agents(
        ctx.workspace.workspace_id.clone(),
        stragglers,
        jiff::Timestamp::now(),
    )
    .with_agent_context(rimz::store::agent_context::read_all(ctx.runtime()));
    Ok(
        select_straggler_one(&snapshot, reference, context, offer_all)?
            .map(|agent| ResolvedStraggler { agent, read: None }),
    )
}

fn resolve_stragglers_many(
    ctx: &Ctx,
    globals: &GlobalFlags,
    reference: &str,
    context: &rimz::address::AddressContext,
) -> Result<Vec<AgentState>> {
    let stragglers = live_stragglers_in_audit(&ctx.store)?;
    if stragglers.is_empty() {
        return Ok(Vec::new());
    }
    let trimmed = reference.trim();
    if trimmed.contains(':') {
        return Ok(resolve_straggler_pane(ctx, globals, trimmed)?
            .map(|found| vec![found.agent])
            .unwrap_or_default());
    }
    let snapshot = rimz::store::snapshot::SidebarSnapshot::build_with_agents(
        ctx.workspace.workspace_id.clone(),
        stragglers,
        jiff::Timestamp::now(),
    )
    .with_agent_context(rimz::store::agent_context::read_all(ctx.runtime()));
    match rimz::address::resolve_many(&snapshot, reference, None, context) {
        Ok(matches) => Ok(matches.into_iter().cloned().collect()),
        Err(
            rimz::address::TargetErr::NoMatch { .. }
            | rimz::address::TargetErr::NoMatchInChannel { .. }
            | rimz::address::TargetErr::PaneUnbound { .. },
        ) => Ok(Vec::new()),
        Err(err) => Err(err.into()),
    }
}

fn reread_straggler_by_key(
    store: &rimz::Store,
    kind: &rimz::ids::AgentKind,
    agent_id: &rimz::ids::AgentSessionId,
) -> Result<Option<AgentState>> {
    let audit = store
        .runtime_projection(rimz::RuntimeScope::Audit)
        .context("reading audit agent rollup")?;
    let holders = rimz::agents::state::LaunchHolders::new(&audit.agents);
    Ok(audit
        .agents
        .iter()
        .find(|row| {
            &row.kind == kind
                && &row.agent_id == agent_id
                && rimz::store::runtime::is_live_straggler(&audit.agents, &holders, row)
        })
        .cloned())
}

/// Stop the run a stdin line names, as a positional reference falls back to
/// one. `Err(None)` when it names no run either; `Err(Some(_))` when the lookup
/// or the run's cancel failed.
fn stop_run_line(
    ctx: &Ctx,
    globals: &GlobalFlags,
    address: &str,
) -> std::result::Result<TreeStop, Option<anyhow::Error>> {
    let run = newest_run_by_ref(&ctx.store, address, None)
        .map_err(Some)?
        .filter(|run| run.peer.is_none())
        .ok_or(None)?;
    stop_run_agent(ctx, globals, &run).map_err(Some)
}

/// Stop each selected agent in turn, reading it again just before its stop,
/// with one receipt line per agent labelled by its selected address. An agent
/// an earlier tree in the batch already closed is skipped; a stdin line that
/// names no agent falls back to a run, as a positional reference does.
fn stop_selected(
    ctx: &Ctx,
    globals: &GlobalFlags,
    mut selected: Vec<select::Selected>,
) -> Result<()> {
    select::identify(ctx, &ctx.cached_snapshot()?, &mut selected);
    let mut closed = HashSet::new();
    let mut failed = 0;
    let mut out = render::out();
    for target in &selected {
        if target
            .agent
            .as_ref()
            .is_some_and(|key| closed.contains(key))
        {
            continue;
        }
        let snapshot = ctx.cached_snapshot()?;
        let (agent, read) = match select::reread(ctx, &snapshot, target) {
            Ok(agent) => (agent.clone(), None),
            Err(err) => {
                let straggler = match &target.agent {
                    Some((kind, id)) => reread_straggler_by_key(&ctx.store, kind, id)?
                        .map(|agent| ResolvedStraggler { agent, read: None }),
                    None => resolve_straggler_one(
                        ctx,
                        globals,
                        &target.address,
                        &ctx.address_context(),
                        None,
                    )?,
                };
                if let Some(ResolvedStraggler { agent, read }) = straggler {
                    (agent, read)
                } else {
                    let stopped = match target.agent {
                        Some(_) => Err(err),
                        None => stop_run_line(ctx, globals, &target.address)
                            .map_err(|run_err| run_err.unwrap_or(err)),
                    };
                    match stopped {
                        Ok(stop) => {
                            closed.extend(stop.reached().iter().cloned());
                            report_children(&stop, &mut out)?;
                            match stop.error() {
                                None => writeln!(out, "stopped {} (run)", target.address)?,
                                Some(error) => {
                                    writeln!(out, "error {}: {error}", target.address)?;
                                    failed += 1;
                                }
                            }
                        }
                        Err(err) => {
                            writeln!(out, "error {}: {err:#}", target.address)?;
                            failed += 1;
                        }
                    }
                    continue;
                }
            }
        };
        let terms = StopTerms {
            read,
            ..Default::default()
        };
        let stop = stop_resolved_with(ctx, globals, &snapshot, &[&agent], terms)?
            .expect("StopTerms without still_due always runs")
            .remove(0);
        closed.extend(stop.reached().iter().cloned());
        let label = rimz::address::handle_with_name(&target.address, agent.name.as_deref());
        if report_stop(&stop, &mut out, &label)? {
            failed += 1;
        }
    }
    select::batch_result(failed)
}

/// Arm, replace, or withdraw the agent's soft stop; the room host and
/// its helper act on it later.
fn request_idle_stop(reference: &str, when_idle: WhenIdle, globals: &GlobalFlags) -> Result<()> {
    let ctx = Ctx::open(globals)?;
    let snapshot = ctx.cached_snapshot()?;
    let agent = match crate::cli::resolve_agent_one(
        &ctx.store,
        &snapshot,
        reference,
        None,
        &ctx.address_context(),
    ) {
        Ok(agent) => agent,
        Err(err) => {
            if newest_run_by_ref(&ctx.store, reference, None)?.is_some() {
                bail!(
                    "`{reference}` names a run, and --when-idle needs one live agent; stop the run with `rimz agents stop {reference}`"
                );
            }
            return Err(err);
        }
    };
    let peers = rimz::address::addressable_agents(&snapshot);
    let label = rimz::address::named_handle(agent, &peers, true);
    let after = match when_idle {
        WhenIdle::After(after) => Some(after),
        WhenIdle::Off | WhenIdle::Reference(_) => None,
    };
    let booking = book_stop(ctx.store.paths(), &snapshot, agent, after, || {
        crate::cli::send::resolve_caller(&ctx.store)
    })?;
    let mut out = render::out();
    let (after_secs, replaces_after_secs) = match booking {
        StopBooking::Withdrawn => {
            writeln!(out, "withdrew the pending idle stop for {label}")?;
            return Ok(());
        }
        StopBooking::NonePending => {
            writeln!(out, "{label} has no pending idle stop")?;
            return Ok(());
        }
        StopBooking::Booked {
            after_secs,
            replaces_after_secs,
        } => (after_secs, replaces_after_secs),
    };
    let duration = rimz::harness::schedule::arm::duration_label(Duration::from_secs(after_secs));
    let replaced = replaces_after_secs
        .map(|after_secs| {
            format!(
                " (replaces the pending {} request)",
                rimz::harness::schedule::arm::duration_label(Duration::from_secs(after_secs))
            )
        })
        .unwrap_or_default();
    let reader = ctx.address_context();
    let you = super::report::is_me(&ctx.store, &snapshot, &reader, agent);
    let prefix = super::report::rimz_for(&ctx.workspace.project_root);
    // The snapshot `agents show` reads, so both list the holding rows in one order.
    let booked = ctx.published_snapshot();
    let now = booked
        .as_ref()
        .map_or_else(|_| jiff::Timestamp::now(), |booked| booked.now);
    let started = booked.and_then(|booked| {
        let shown = session_row(&booked.agents, agent)
            .ok_or_else(|| anyhow::anyhow!("{label} left the room snapshot"))?;
        let seat = rimz::harness::idle_stop::started::Seat {
            root: &ctx.workspace.project_root,
            reader: &reader,
            you,
            rimz: &prefix,
            stored_ids: false,
        };
        Ok(rimz::harness::idle_stop::started::started(
            &ctx.store, &booked, shown, &seat, now,
        )?)
    });
    let subject = (!you).then_some(label.as_str());
    write_idle_receipt(
        &mut out,
        &mut render::err(),
        subject,
        &duration,
        &replaced,
        started,
        now,
    )
}

/// The `--when-idle` receipt: the booking, then what holds the stop and what the stop
/// reaches, read after the booking was written. `subject` is `None` when the reader is the
/// agent. A failed read warns on `err` and leaves the booking standing.
pub(super) fn write_idle_receipt(
    out: &mut impl Write,
    err: &mut impl Write,
    subject: Option<&str>,
    duration: &str,
    replaced: &str,
    started: Result<rimz::harness::idle_stop::started::Started>,
    now: jiff::Timestamp,
) -> Result<()> {
    let (headings, first_line) = match subject {
        None => (
            [
                "holding your stop",
                "closing with you",
                "still running after you close",
            ],
            format!("you close after {duration} idle{replaced}, once nothing holds you"),
        ),
        Some(subject) => (
            [
                "holding its stop",
                "closing with it",
                "still running after it closes",
            ],
            format!("{subject} closes after {duration} idle{replaced}, once nothing holds it"),
        ),
    };
    writeln!(
        out,
        "stop booked: {first_line}. A prompt from the user withdraws it."
    )?;
    match started {
        Ok(started) => super::report::render_started(
            out,
            &started,
            headings,
            super::report::StartedPlace::Receipt,
            now,
        )?,
        Err(read) => super::report::warn_started_unread(err, "the stop is booked, but ", &read)?,
    }
    Ok(())
}

pub(in crate::cli) fn stop_room<'a>(ctx: &'a Ctx, globals: &GlobalFlags) -> StopRoom<'a> {
    StopRoom {
        workspace: &ctx.workspace,
        store: &ctx.store,
        mux: globals.mux,
    }
}

/// The receipt line of each child a tree stop stopped.
fn report_children(stop: &TreeStop, out: &mut impl Write) -> Result<()> {
    for receipt in stop.child_receipts() {
        writeln!(out, "{receipt}")?;
    }
    Ok(())
}

/// The per-agent lines of a stop over several agents; `true` when this agent had a failure.
pub(in crate::cli) fn report_stop(
    stop: &TreeStop,
    out: &mut impl Write,
    label: &str,
) -> Result<bool> {
    report_children(stop, out)?;
    if stop.root_stopped() {
        writeln!(out, "stopped {label}")?;
    }
    let Some(error) = stop.error() else {
        return Ok(false);
    };
    writeln!(out, "error {label}: {error}")?;
    Ok(true)
}

/// [`tree::stop_run`].
pub(super) fn stop_run(store: &rimz::Store, agent: &AgentState) -> Result<Option<RunRecord>> {
    tree::stop_run(store, agent)
}

/// [`tree::stop_resolved`], printing the backend notices its reads gave.
pub(in crate::cli) fn stop_resolved(
    ctx: &Ctx,
    globals: &GlobalFlags,
    snapshot: &rimz::store::snapshot::SidebarSnapshot,
    agents: &[&AgentState],
) -> Result<Vec<TreeStop>> {
    let mut notices = Vec::new();
    let stops = tree::stop_resolved(stop_room(ctx, globals), snapshot, agents, &mut notices);
    // The stop has acted, so a notice stderr cannot take does not fail it.
    let _ = render::room::print_notices(notices);
    stops
}

/// [`tree::stop_resolved_with`], printing the backend notices its reads gave.
pub(in crate::cli) fn stop_resolved_with(
    ctx: &Ctx,
    globals: &GlobalFlags,
    snapshot: &rimz::store::snapshot::SidebarSnapshot,
    agents: &[&AgentState],
    terms: StopTerms<'_>,
) -> Result<Option<Vec<TreeStop>>> {
    let mut notices = Vec::new();
    let stops = tree::stop_resolved_with(
        stop_room(ctx, globals),
        snapshot,
        agents,
        terms,
        &mut notices,
    );
    // The stop has acted, so a notice stderr cannot take does not fail it.
    let _ = render::room::print_notices(notices);
    stops
}

/// [`tree::stop_run_agent`], printing the backend notices its reads gave.
pub(in crate::cli) fn stop_run_agent(
    ctx: &Ctx,
    globals: &GlobalFlags,
    run: &RunRecord,
) -> Result<TreeStop> {
    stop_run_tree(ctx, globals, run, None)
}

/// [`tree::stop_run_tree`], printing the backend notices its reads gave.
pub(super) fn stop_run_tree(
    ctx: &Ctx,
    globals: &GlobalFlags,
    run: &RunRecord,
    agent: Option<&AgentState>,
) -> Result<TreeStop> {
    let mut notices = Vec::new();
    let stop = tree::stop_run_tree(stop_room(ctx, globals), run, agent, &mut notices);
    // The stop has acted, so a notice stderr cannot take does not fail it.
    let _ = render::room::print_notices(notices);
    stop
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn straggler_ambiguity_offers_all_only_when_requested() {
        let mut first = rimz::testkit::agent_state("claude", "sess-a", jiff::Timestamp::UNIX_EPOCH);
        first.name = Some("alpha-one".into());
        first.role = Some("coder".into());
        let mut second =
            rimz::testkit::agent_state("claude", "sess-b", jiff::Timestamp::UNIX_EPOCH);
        second.name = Some("beta-two".into());
        second.role = Some("coder".into());
        let snapshot = rimz::store::snapshot::SidebarSnapshot::build_with_agents(
            rimz::ids::WorkspaceId::parse("ws_0123456789abcdef01234567").unwrap(),
            vec![first, second],
            jiff::Timestamp::UNIX_EPOCH,
        );
        let context = crate::cli::CurrentChannel::Unscoped.address_context();

        let stop_err = select_straggler_one(&snapshot, "@coder", &context, Some("stop"))
            .expect_err("ambiguous stop target");
        let stop_rendered = crate::cli::render::format_report_for_test(
            &stop_err,
            &["rimz", "agents", "stop", "@coder"],
        );
        assert!(
            stop_rendered.contains("or stop every match: rimz agents stop @coder --all"),
            "stop ambiguity should offer --all: {stop_rendered}"
        );

        let focus_err = select_straggler_one(&snapshot, "@coder", &context, None)
            .expect_err("ambiguous focus target");
        let focus_rendered = crate::cli::render::format_report_for_test(
            &focus_err,
            &["rimz", "agents", "focus", "@coder"],
        );
        assert!(
            !focus_rendered.contains("--all"),
            "focus ambiguity must not offer --all: {focus_rendered}"
        );
    }

    #[cfg(unix)]
    #[test]
    fn live_stragglers_in_audit_keeps_most_recent_ended_row_per_process() {
        let dir = tempfile::tempdir().unwrap();
        let workspace_id = rimz::ids::WorkspaceId::from_project_root(dir.path());
        let paths = rimz::disk::paths::StatePaths::under(workspace_id.clone(), dir.path()).unwrap();
        let runtime =
            rimz::disk::paths::RuntimePaths::under(workspace_id.clone(), dir.path()).unwrap();
        let store = rimz::Store::open(paths, runtime).unwrap();
        let owner = rimz::store::runtime::current_process_owner(
            rimz::pane::RuntimeOwnerKind::Agent,
            "shared-proc",
        );
        let base = jiff::Timestamp::now();
        let append = |session: &str, signal: rimz::agents::LifecycleSignal, ts: jiff::Timestamp| {
            let mut observation =
                rimz::agents::AgentLifecycleObservation::new(Some(session.into()), signal);
            observation.runtime_owner = Some(owner.clone());
            let mut envelope = rimz::store::event::EventEnvelope::agent_lifecycle(
                workspace_id.clone(),
                "test",
                "claude",
                "test",
                &observation,
            );
            envelope.timestamp = ts;
            store.append_event(&envelope).unwrap();
        };

        let older_ts = base - jiff::SignedDuration::from_secs(20);
        let newer_ts = base - jiff::SignedDuration::from_secs(10);
        append(
            "sess-older",
            rimz::agents::LifecycleSignal::Registered,
            older_ts,
        );
        append("sess-older", rimz::agents::LifecycleSignal::Ended, older_ts);
        append(
            "sess-newer",
            rimz::agents::LifecycleSignal::Registered,
            newer_ts,
        );
        append("sess-newer", rimz::agents::LifecycleSignal::Ended, newer_ts);

        let stragglers = live_stragglers_in_audit(&store).unwrap();
        let ids: Vec<_> = stragglers
            .iter()
            .map(|agent| agent.agent_id.as_str())
            .collect();
        assert_eq!(ids, ["sess-newer"]);
    }

    #[test]
    fn select_straggler_one_returns_pane_unbound_error_and_none_on_no_match() {
        let mut alpha = rimz::testkit::agent_state("claude", "sess-a", jiff::Timestamp::UNIX_EPOCH);
        alpha.name = Some("alpha".into());
        alpha.pane = Some(rimz::pane::PaneRef::from_id(rimz::ids::PaneId::from_parts(
            rimz::ids::MuxName::Tmux,
            "%1",
        )));
        alpha.worktree_path = Some("/repo/feat".to_owned());
        alpha.worktree_branch = Some("feat".to_owned());
        rimz::testkit::set_own_lane(&mut alpha);
        let snapshot = rimz::store::snapshot::SidebarSnapshot::build_with_agents(
            rimz::ids::WorkspaceId::parse("ws_0123456789abcdef01234567").unwrap(),
            vec![alpha],
            jiff::Timestamp::UNIX_EPOCH,
        );
        let feat = crate::cli::CurrentChannel::Named(rimz::ids::LaneName::dashed("feat"))
            .address_context();
        let other = crate::cli::CurrentChannel::Named(rimz::ids::LaneName::dashed("other"))
            .address_context();

        let unbound = select_straggler_one(&snapshot, "tmux:%99", &feat, None)
            .expect_err("unbound pane id must error with PaneUnbound");
        assert_eq!(
            unbound.to_string(),
            "pane `tmux:%99` is not bound to a known agent"
        );
        assert!(matches!(
            unbound.downcast_ref::<rimz::address::TargetErr>(),
            Some(rimz::address::TargetErr::PaneUnbound { .. })
        ));

        assert!(
            select_straggler_one(&snapshot, "@missing", &feat, None)
                .unwrap()
                .is_none()
        );

        let fallback = select_straggler_one(&snapshot, "@alpha", &other, None)
            .unwrap()
            .expect("NoMatchInChannel must retry unscoped");
        assert_eq!(fallback.agent_id.as_str(), "sess-a");
    }
}
