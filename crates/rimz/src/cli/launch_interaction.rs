//! Terminal decisions and receipts for the shared launcher.

use super::{render, report_unknown_config_keys};
use anyhow::Result;
use rimz::launcher::OpenedLayout as LaunchedLayout;
use rimz::launcher::{self, Interaction, Notice};
use rimz::store::writer::AgentLaunchIdentity;
use std::io::{IsTerminal, Write};
use std::path::{Path, PathBuf};

pub(super) struct CliInteraction;

static ANSWER_CHANNEL: std::sync::Mutex<Option<launcher::answer_channel::AnswerChannel>> =
    std::sync::Mutex::new(None);

pub(super) fn install_answer_channel() {
    let channel = launcher::answer_channel::AnswerChannel::adopt_from_env();
    let mut slot = match ANSWER_CHANNEL.lock() {
        Ok(guard) => guard,
        Err(poisoned) => poisoned.into_inner(),
    };
    *slot = channel;
}

enum LaunchInteractionInner {
    Terminal(CliInteraction),
    Channel(launcher::answer_channel::ChannelInteraction<CliInteraction>),
}

pub(super) struct LaunchInteraction {
    inner: LaunchInteractionInner,
    receipt_sent: bool,
}

impl LaunchInteraction {
    pub(super) fn take() -> Self {
        let channel = match ANSWER_CHANNEL.lock() {
            Ok(mut guard) => guard.take(),
            Err(poisoned) => poisoned.into_inner().take(),
        };
        let inner = match channel {
            Some(channel) => LaunchInteractionInner::Channel(
                launcher::answer_channel::ChannelInteraction::new(channel, CliInteraction),
            ),
            None => LaunchInteractionInner::Terminal(CliInteraction),
        };
        Self {
            inner,
            receipt_sent: false,
        }
    }

    pub(super) fn send_refusal_if_any(&mut self, error: &anyhow::Error) {
        let LaunchInteractionInner::Channel(channel) = &mut self.inner else {
            return;
        };
        let Some(refusal) = error.downcast_ref::<launcher::EntryRefusal>() else {
            return;
        };
        let _ = channel
            .channel_mut()
            .send_refusal(&launcher::answer_channel::LaunchRefusal::from(refusal));
    }

    pub(super) fn send_receipt(&mut self, receipt: &launcher::answer_channel::LaunchReceipt) {
        self.receipt_sent = true;
        let LaunchInteractionInner::Channel(channel) = &mut self.inner else {
            return;
        };
        let _ = channel.channel_mut().send_receipt(receipt);
    }

    pub(super) fn receipt_sent(&self) -> bool {
        self.receipt_sent
    }
}

fn resume_channel_receipt(
    plan: &rimz::harness::plan::CohortResumePlan,
    identities: &[AgentLaunchIdentity],
) -> launcher::answer_channel::LaunchReceipt {
    let has_fresh = plan
        .seeds
        .iter()
        .any(|seed| matches!(seed, rimz::harness::plan::CohortSeed::Fresh));
    if has_fresh {
        let agent_id = (identities.len() == 1).then(|| identities[0].agent_id.as_str().to_owned());
        launcher::answer_channel::LaunchReceipt::StartedFresh { agent_id }
    } else {
        let agent_id = match plan.seeds.as_slice() {
            [rimz::harness::plan::CohortSeed::Resume(agent)] => {
                Some(agent.agent_id.as_str().to_owned())
            }
            _ => None,
        };
        launcher::answer_channel::LaunchReceipt::Resumed { agent_id }
    }
}

impl Interaction for LaunchInteraction {
    fn cross_repo(&mut self, workspace: &rimz::ResolvedWorkspace) -> Result<bool> {
        match &mut self.inner {
            LaunchInteractionInner::Terminal(inner) => inner.cross_repo(workspace),
            LaunchInteractionInner::Channel(inner) => inner.cross_repo(workspace),
        }
    }

    fn unmanaged_checkout(&mut self, name: &str, cwd: &Path) -> Result<bool> {
        match &mut self.inner {
            LaunchInteractionInner::Terminal(inner) => inner.unmanaged_checkout(name, cwd),
            LaunchInteractionInner::Channel(inner) => inner.unmanaged_checkout(name, cwd),
        }
    }

    fn clear_split(&mut self, pane: &rimz::ids::PaneId) -> launcher::SplitClearance {
        match &mut self.inner {
            LaunchInteractionInner::Terminal(inner) => inner.clear_split(pane),
            LaunchInteractionInner::Channel(inner) => inner.clear_split(pane),
        }
    }

    fn notice(&mut self, notice: Notice<'_>) -> Result<()> {
        let receipt = match &notice {
            Notice::ResumeReceipt {
                plan, identities, ..
            } => Some(resume_channel_receipt(plan, identities)),
            _ => None,
        };
        match &mut self.inner {
            LaunchInteractionInner::Terminal(inner) => inner.notice(notice)?,
            LaunchInteractionInner::Channel(inner) => inner.notice(notice)?,
        }
        if let Some(receipt) = receipt {
            self.send_receipt(&receipt);
        }
        Ok(())
    }
}

pub(super) fn declined_exit_error() -> anyhow::Error {
    anyhow::Error::new(render::AlreadyReported).context(super::ExitCodeError {
        code: i32::from(launcher::LaunchOutcome::DECLINED_EXIT_CODE),
        message: "launch declined".to_owned(),
    })
}

pub(super) fn budget_exceeded_exit_error(reason: String) -> anyhow::Error {
    super::ExitCodeError {
        code: rimz::store::run::RunStatus::BudgetExceeded.exit_code(),
        message: reason,
    }
    .into()
}

impl Interaction for CliInteraction {
    fn cross_repo(&mut self, workspace: &rimz::ResolvedWorkspace) -> Result<bool> {
        super::confirm_cross_repo_worktree_with(
            workspace,
            std::io::stdin().is_terminal(),
            super::confirm,
            |line| writeln!(render::err(), "{line}"),
        )
    }
    fn unmanaged_checkout(&mut self, name: &str, cwd: &Path) -> Result<bool> {
        if !std::io::stdin().is_terminal() {
            return launcher::Unattended.unmanaged_checkout(name, cwd);
        }
        super::confirm(&launcher::checkout::unmanaged_checkout_prompt(name, cwd))
    }
    fn notice(&mut self, notice: Notice<'_>) -> Result<()> {
        match notice {
            Notice::Config(config) => report_unknown_config_keys(config)?,
            Notice::RoomReset { session, report } => {
                render::room::print_automatic_reset(session, report)?
            }
            Notice::Dispatch { target, result } => super::send::report_dispatch(
                rimz::message::DeliveryKind::Boundary,
                target,
                &result.outcomes,
                &result.compacted,
            )?,
            Notice::PickerReceipt { kind, lane } => {
                write_picker_receipt(&mut render::out(), kind, lane.routing_name().as_str())?
            }
            Notice::ResumeAnnouncement(plan) => {
                write_resume_announcement(&mut render::out(), plan)?
            }
            Notice::ResumeReceipt {
                plan,
                team,
                lane,
                identities,
                leader_index,
                account,
            } => write_resume_receipt(
                &mut render::out(),
                plan,
                team,
                lane,
                identities,
                leader_index,
                account,
            )?,
            line => {
                if let Some(line) = line.line() {
                    writeln!(render::err(), "{line}")?;
                }
            }
        }
        Ok(())
    }
}

pub(super) fn admit_lsp(checkout: &Path, machine: &rimz::config::MachineConfig) -> Result<()> {
    launcher::lsp_admission::admit(checkout, machine, &mut CliInteraction)
}
/// What a launch prints on stderr when its caller passed `--report` and nobody can receive one:
/// no agent launched it and no fire booked it.
pub(super) const REPORT_WITHOUT_RECIPIENT: &str =
    "note: no agent launched this, so `--report` sends no report";

pub(super) trait LayoutReceipt {
    fn write_receipt(&self, w: &mut impl Write, store: &rimz::Store) -> Result<()>;
    fn write_report_without_recipient(&self, w: &mut impl Write) -> Result<()>;
}

impl LayoutReceipt for LaunchedLayout {
    fn write_receipt(&self, w: &mut impl Write, store: &rimz::Store) -> Result<()> {
        if self.in_place {
            return Ok(());
        }
        let paths = store.paths();
        let lane_label = self.lane.routing_name();
        if self.pick_session {
            return write_picker_receipt(w, self.identities[0].kind.as_str(), lane_label.as_str());
        }
        // The agents are already launched, so an unreadable snapshot only
        // costs the receipt its list handles.
        let snapshot = store.snapshot_cached().ok();
        let handles = receipt_handles(&self.identities, snapshot.as_ref());
        write_launch_receipt(
            w,
            &LaunchReceipt {
                team: self.team.as_ref().map(|(name, team)| (name.as_str(), team)),
                channel: Some(lane_label.as_str()),
                cwd: &self.cwd,
                identities: &self.identities,
                handles: &handles,
                leader_index: self.leader_index,
                terminal_width: render::terminal_columns(100),
                hints: reported_peer(self.peer.as_ref(), paths).is_none(),
                fill: self.fill.as_ref(),
            },
        )?;
        write_peer_receipt(
            w,
            &self.identities,
            self.peer.as_ref(),
            (!self.lane.is_trunk()).then_some(lane_label.as_str()),
            paths,
        )
    }

    fn write_report_without_recipient(&self, w: &mut impl Write) -> Result<()> {
        if !self.report_without_recipient {
            return Ok(());
        }
        writeln!(w, "{REPORT_WITHOUT_RECIPIENT}")?;
        if let Some((team, _)) = &self.team {
            let lane = self.lane.routing_name();
            writeln!(w, "To block until Done: rimz teams wait {team}#{lane}")?;
        }
        Ok(())
    }
}

fn write_picker_receipt(w: &mut impl Write, kind: &str, lane: &str) -> Result<()> {
    let boundary = if rimz::agents::spec_by_kind(kind)
        .is_some_and(|spec| spec.capabilities.registers_lazily)
    {
        "at the first prompt"
    } else {
        "once a session is picked"
    };
    writeln!(
        w,
        "opened {kind} session picker in #{lane}; the card binds {boundary}"
    )?;
    Ok(())
}

/// The launch-prompt run the peer receipt describes, with the peer's name and
/// response path; `None` when the launch created no such run.
fn reported_peer<'a>(
    run: Option<&'a rimz::store::run::RunRecord>,
    paths: &rimz::StatePaths,
) -> Option<(&'a rimz::store::run::RunRecord, &'a str, PathBuf)> {
    let run = run?;
    let name = run.agent_name.as_deref()?;
    let response = rimz::harness::run::response_path(paths, run)?;
    Some((run, name, response))
}

fn write_peer_receipt(
    w: &mut impl Write,
    identities: &[AgentLaunchIdentity],
    run: Option<&rimz::store::run::RunRecord>,
    channel: Option<&str>,
    paths: &rimz::StatePaths,
) -> Result<()> {
    if let Some((run, name, response)) = reported_peer(run, paths) {
        let response = response.display();
        let no_report = run.report_to == rimz::store::run::ReportTo::Nobody;
        let handle = channel.map_or_else(
            || format!("@{name}"),
            |channel| format!("@{name}#{channel}"),
        );
        if let Some(team) = run.team.as_ref() {
            let instance = &team.instance;
            // A seat launched while its cohort's run is open joins that run, which keeps the
            // launcher and report policy of the launch that opened it.
            let joined = !identities
                .iter()
                .any(|identity| identity.launch_id() == &team.launch_id);
            if joined {
                writeln!(
                    w,
                    "This launch joined {instance}'s open run, and a seat does not report on its own: no TEAM_REPORT will reach you from this launch."
                )?;
                writeln!(w, "To block until Done: rimz teams wait {instance}")?;
            } else if no_report {
                writeln!(
                    w,
                    "@{name} leads {instance}: no TEAM_REPORT will reach you (launch with --report to receive one at Done)."
                )?;
                writeln!(
                    w,
                    "The leader's final response lands at {response}. To block until Done: rimz teams wait {instance}"
                )?;
            } else {
                writeln!(
                    w,
                    "@{name} leads {instance}. Keep working or end your turn: one TEAM_REPORT reaches you when its board reaches Done; stop it after: rimz teams stop {instance}"
                )?;
                writeln!(
                    w,
                    "The leader's final response lands at {response}. To block instead: rimz teams wait {instance}"
                )?;
            }
        } else if no_report {
            writeln!(
                w,
                "Running in its own pane: no AGENT_REPORT will reach you (launch with --report to receive one)."
            )?;
            writeln!(
                w,
                "Its response lands at {response} when this turn settles. To read it: rimz agents wait {handle}"
            )?;
            writeln!(
                w,
                "It stays open after this turn. To follow up: rimz message {handle} '<text>'"
            )?;
        } else {
            writeln!(
                w,
                "Running in its own pane. Keep working or end your turn: one AGENT_REPORT reaches you once every reporting agent you launched has settled, and another after each turn a message of yours opens."
            )?;
            writeln!(
                w,
                "Its response lands at {response} when this turn settles. To check on it: rimz agents wait {handle}"
            )?;
            writeln!(
                w,
                "It stays open after this turn. To follow up: rimz message {handle} '<text>'"
            )?;
        }
    }
    // A team reports through its prompted leader alone, so only that seat's
    // missing hooks cost the launcher its report.
    for identity in identities.iter().filter(|identity| {
        identity.launch.launched_by.is_some()
            && identity.launch.report_to == rimz::agents::ReportTo::Launcher
            && (identity.launch.team.is_none() || identity.prompt.is_some())
    }) {
        if let Some(adapter) = rimz::agents::find_definition(identity.kind.as_str())
            && !rimz::harness::run::peer_can_report(adapter)
        {
            writeln!(
                w,
                "@{} will not report back: {} does not provide the turn hooks needed for reports.",
                identity.name, identity.kind
            )?;
        }
    }
    Ok(())
}

struct LaunchReceipt<'a> {
    team: Option<(&'a str, &'a rimz::config::Team)>,
    channel: Option<&'a str>,
    cwd: &'a Path,
    identities: &'a [AgentLaunchIdentity],
    /// Each identity's `rimz agents list` handle, without the `@`.
    handles: &'a [String],
    leader_index: Option<usize>,
    terminal_width: usize,
    /// Off when the peer receipt prints, since it names the same two commands.
    hints: bool,
    fill: Option<&'a rimz::launcher::OpenedFill>,
}

fn write_launch_receipt(w: &mut impl Write, receipt: &LaunchReceipt<'_>) -> Result<()> {
    let team = receipt.team.map(|(name, _)| name);
    let channel = receipt.channel;
    let identities = receipt.identities;
    let members = identities
        .iter()
        .enumerate()
        .map(|(index, identity)| {
            let handle = receipt
                .handles
                .get(index)
                .map_or_else(|| launch_identity_handle(identity), String::as_str);
            (identity, handle)
        })
        .collect::<Vec<_>>();
    let subject = match (team, receipt.fill, members.as_slice()) {
        (Some(team), Some(fill), _) => {
            format!(
                "{} of {} {team} seats",
                identities.len(),
                fill.roster_slots.len()
            )
        }
        (Some(team), None, _) => team.to_owned(),
        (None, _, [(identity, handle)]) => format!(
            "@{}",
            rimz::address::handle_with_name(handle, Some(&identity.name))
        ),
        (None, _, members) => format!("{} agents", members.len()),
    };
    let lane = channel.map_or_else(String::new, |channel| {
        if team.is_some() {
            format!(" in worktree #{channel}")
        } else {
            format!(" in #{channel}")
        }
    });
    let cwd = rimz::utils::path::normalize_path_lexical(receipt.cwd);
    if team.is_some() {
        writeln!(w, "launched {subject}{lane}")?;
        writeln!(w, "  path      {}", cwd.display())?;
        writeln!(
            w,
            "  board     {}",
            rimz::harness::scratch::board_relative_path()
        )?;
    } else {
        writeln!(w, "launched {subject}{lane} ({})", cwd.display())?;
    }
    let leader = receipt.leader_index.and_then(|index| members.get(index));
    let prompt_display = receipt
        .fill
        .and_then(|fill| fill.live_prompt.as_ref())
        .map(|live| (live.prompt.as_str(), live.leader_handle.as_str()))
        .or_else(|| {
            members
                .iter()
                .find_map(|(identity, handle)| Some((identity.prompt.as_deref()?, *handle)))
        });
    if let Some((prompt, handle)) = prompt_display {
        let prompt = prompt.split_whitespace().collect::<Vec<_>>().join(" ");
        let prompt = prompt.replace('\\', "\\\\").replace('"', "\\\"");
        let line = format!("  prompt    → @{handle}  \"{prompt}\"");
        writeln!(
            w,
            "{}",
            render::clip_to_width(&line, receipt.terminal_width)
        )?;
    }
    writeln!(w)?;

    let fresh_row =
        |(identity, handle): (&AgentLaunchIdentity, &str), leader: bool| render::RosterRow {
            handle: rimz::address::handle_with_name(handle, Some(&identity.name)),
            kind: identity.kind.as_str().to_owned(),
            login: identity.launch.login.clone(),
            model: identity.launch.model.clone(),
            tier_note: None,
            tier: identity.launch.tier.as_deref().cloned(),
            leader,
            already_live: false,
        };
    let rows = if let Some(fill) = receipt.fill {
        fill.roster_slots
            .iter()
            .enumerate()
            .map(|(index, slot)| {
                let is_leader = team.is_some() && fill.full_leader_index == Some(index);
                match slot {
                    rimz::launcher::FillRosterSlot::Fresh(fresh_index) => {
                        fresh_row(members[*fresh_index], is_leader)
                    }
                    rimz::launcher::FillRosterSlot::Held {
                        handle,
                        name,
                        kind,
                        login,
                        model,
                        tier,
                    } => render::RosterRow {
                        handle: rimz::address::handle_with_name(handle, name.as_deref()),
                        kind: kind.as_str().to_owned(),
                        login: login.clone(),
                        model: model.clone(),
                        tier_note: None,
                        tier: tier.clone(),
                        leader: is_leader,
                        already_live: true,
                    },
                }
            })
            .collect()
    } else {
        members
            .iter()
            .enumerate()
            .map(|(index, &member)| {
                fresh_row(
                    member,
                    team.is_some() && receipt.leader_index == Some(index),
                )
            })
            .collect()
    };
    let signals = receipt
        .team
        .into_iter()
        .flat_map(|(_, team)| &team.roles)
        .flat_map(|role| {
            role.signals.iter().map(|binding| render::RosterSignal {
                signal: binding.signal.clone(),
                matches: binding.matches.clone(),
                role: role.role.clone(),
            })
        })
        .collect();
    render::Roster::new(rows)
        .signals(signals)
        .signal_width(receipt.terminal_width)
        .indent(2)
        .render(w)?;
    if let Some(live) = receipt.fill.and_then(|fill| fill.live_prompt.as_ref()) {
        super::send::write_boundary_dispatch(w, &live.result.outcomes, &live.result.compacted)?;
    }
    if team.is_some() {
        return Ok(());
    }
    writeln!(w)?;
    if !receipt.hints {
        return Ok(());
    }
    write_launch_hints(
        w,
        None,
        channel,
        members.first().map(|(_, handle)| *handle),
        leader.map(|(_, handle)| *handle),
    )
}

/// The handle `rimz agents list` gives each launched agent among the resolver's
/// addressable agents; an identity with no row yet keeps its role, else its pet name.
fn receipt_handles(
    identities: &[AgentLaunchIdentity],
    snapshot: Option<&rimz::store::snapshot::SidebarSnapshot>,
) -> Vec<String> {
    let agents = snapshot
        .map(rimz::address::addressable_agents)
        .unwrap_or_default();
    identities
        .iter()
        .map(|identity| {
            agents
                .iter()
                .find(|agent| agent.agent_id == identity.agent_id && agent.kind == identity.kind)
                .map(|agent| rimz::address::agent_handle(agent, &agents, false))
                .and_then(|handle| handle.strip_prefix('@').map(str::to_owned))
                .unwrap_or_else(|| launch_identity_handle(identity).to_owned())
        })
        .collect()
}

fn launch_identity_handle(identity: &AgentLaunchIdentity) -> &str {
    identity.launch.role.as_deref().unwrap_or(&identity.name)
}

/// The handle of the agent in seed `index` of a resumed cohort: a resumed member's own, or the
/// fresh identity started in that seat.
fn resume_hint_handle<'a>(
    plan: &'a rimz::harness::plan::CohortResumePlan,
    fresh_identities: &'a [AgentLaunchIdentity],
    index: usize,
) -> Option<&'a str> {
    match plan.seeds.get(index)? {
        rimz::harness::plan::CohortSeed::Resume(agent) => agent
            .role
            .as_deref()
            .or(agent.name.as_deref())
            .or_else(|| {
                agent
                    .profile
                    .as_deref()
                    .map(rimz::config::display_profile_name)
            })
            .or(Some(agent.kind.as_str())),
        rimz::harness::plan::CohortSeed::Fresh => {
            let fresh_before = plan.seeds[..index]
                .iter()
                .filter(|seed| matches!(seed, rimz::harness::plan::CohortSeed::Fresh))
                .count();
            fresh_identities
                .get(fresh_before)
                .map(launch_identity_handle)
        }
    }
}

/// `instance` is the team cohort, which gets no `Wait:` line since no command
/// waits on a cohort without a board; `channel` is the lane's label, which the
/// addresses print.
fn write_launch_hints(
    w: &mut impl Write,
    instance: Option<&rimz::ids::TeamInstanceId>,
    channel: Option<&str>,
    fallback_handle: Option<&str>,
    leader: Option<&str>,
) -> Result<()> {
    if let (Some(instance), Some(channel)) = (instance, channel) {
        writeln!(w, "Check: rimz teams show {}#{channel}", instance.team())?;
    }
    let reach_handle = match (instance, leader) {
        (Some(_), Some(_)) => Some("leader"),
        _ => leader.or(fallback_handle),
    };
    if let Some(handle) = reach_handle {
        let lane = channel.map_or_else(String::new, |channel| format!("#{channel}"));
        writeln!(w, "Reach: rimz message @{handle}{lane} '<text>'")?;
        if instance.is_none() {
            writeln!(w, "Wait:  rimz agents wait @{handle}{lane}")?;
        }
    }
    Ok(())
}

fn write_resume_announcement(
    w: &mut impl Write,
    plan: &rimz::harness::plan::CohortResumePlan,
) -> Result<()> {
    write!(w, "resuming {} in {}", plan.spec, plan.lane_label)?;
    if plan.matching_lanes > 1 {
        write!(
            w,
            " (newest of {}; others: run rimz agents resume from the project root)",
            plan.matching_lanes
        )?;
    }
    writeln!(w)?;
    Ok(())
}

fn write_resume_receipt(
    w: &mut impl Write,
    plan: &rimz::harness::plan::CohortResumePlan,
    team: Option<&str>,
    lane: &rimz::ids::Lane,
    fresh_identities: &[AgentLaunchIdentity],
    leader_index: Option<usize>,
    account: Option<&rimz::ids::LoginName>,
) -> Result<()> {
    report_cohort_resume(w, plan, account)?;
    writeln!(w)?;
    let instance =
        team.and_then(|team| rimz::ids::TeamInstanceId::new(team, Some(lane.routing_name())).ok());
    write_launch_hints(
        w,
        instance.as_ref(),
        Some(lane.routing_name().as_str()),
        resume_hint_handle(plan, fresh_identities, 0),
        leader_index.and_then(|index| resume_hint_handle(plan, fresh_identities, index)),
    )
}

/// Explicit-account suffix appended to restart and resume receipts when `--account` was
/// passed, or empty when omitted.
pub(super) fn account_receipt_suffix(account: Option<&rimz::ids::LoginName>) -> String {
    account.map_or_else(String::new, |account| format!("; on account `{account}`"))
}

fn report_cohort_resume(
    w: &mut impl Write,
    plan: &rimz::harness::plan::CohortResumePlan,
    account: Option<&rimz::ids::LoginName>,
) -> Result<()> {
    let suffix = account_receipt_suffix(account);
    let mut fresh = plan.fresh.iter();
    for seed in &plan.seeds {
        match seed {
            rimz::harness::plan::CohortSeed::Resume(agent) => {
                let name = agent.name.as_deref().unwrap_or("unnamed");
                writeln!(
                    w,
                    "resumed {}:{} ({}){suffix}",
                    agent.kind.as_str(),
                    name,
                    agent.agent_id
                )?;
            }
            rimz::harness::plan::CohortSeed::Fresh => {
                let label = fresh.next().map_or("agent", String::as_str);
                writeln!(w, "started fresh {label}{suffix}")?;
            }
        }
    }
    Ok(())
}

pub(super) fn write_wait(wait: &rimz::lsp::admission::Wait) -> Result<()> {
    if let Some(line) = Notice::LspWait(wait).line() {
        writeln!(super::render::err(), "{line}")?;
    }
    Ok(())
}
pub(super) fn preflight_hooks(
    health: Result<(), rimz::agents::BirthLoginErr>,
    unattended: impl FnOnce() -> Option<launcher::trust::Unattended>,
    fix_command: impl FnOnce() -> String,
    noticed: &mut std::collections::HashSet<rimz::ids::LoginKey>,
    out: &mut impl Write,
) -> Result<()> {
    if let Some(notice) =
        launcher::trust::preflight_hooks(health, unattended, fix_command, noticed)?
    {
        writeln!(out, "{notice}")?;
    }
    Ok(())
}

pub(super) fn preflight(
    kind: &str,
    cwd: &Path,
    trust: Option<rimz::agents::FolderTrust>,
    unattended: Option<launcher::trust::Unattended>,
) -> Result<()> {
    if let Some(notice) = launcher::trust::preflight(kind, cwd, trust, unattended)? {
        CliInteraction.notice(Notice::Trust(&notice))?;
    }
    Ok(())
}

#[cfg(test)]
mod tests;
