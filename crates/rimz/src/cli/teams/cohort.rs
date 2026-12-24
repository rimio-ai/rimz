use std::collections::{BTreeMap, HashMap, HashSet};
use std::io::Write;

use anyhow::{Result, bail};

use super::super::{Ctx, GlobalFlags, agents_cmd, render};
use rimz::address::TeamCohort;
use rimz::agents::AgentState;

/// What a drive verb names: one team, optionally in one lane, or a bare
/// `#lane` that selects whichever team's cohort is live there.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum Target<'a> {
    Team {
        team: &'a str,
        lane: Option<&'a str>,
    },
    Lane(&'a str),
}

fn check_missing_cohort_team(target: Target<'_>, ctx: &Ctx, err: anyhow::Error) -> anyhow::Error {
    let Target::Team { team, .. } = target else {
        return err;
    };
    let machine = crate::cli::machine_config();
    let Ok(effective) = rimz::config::effective::load(&machine, &ctx.workspace.project_root) else {
        return err;
    };
    if effective.teams.0.contains_key(team)
        || effective
            .check_team_runnable(team, &machine.agents.commands, None)
            .is_err()
    {
        return err;
    }
    if let Some(detail) = effective.definition_failure_for(team) {
        return rimz::config::effective::EffectiveConfigErr::FailedDefinition(detail).into();
    }
    if let Err(unknown) = super::validate_team_name(team, &effective.teams, &effective.profiles) {
        return unknown;
    }
    err
}

pub(super) fn select<'a>(
    target: Target<'_>,
    current_channel: Option<&rimz::ids::LaneName>,
    agents: &'a [AgentState],
) -> Result<TeamCohort<'a>> {
    select_from_cohorts(target, current_channel, rimz::address::team_cohorts(agents))
}

/// Live team cohorts merged with ended-but-OS-live root straggler members from `audit_agents`.
///
/// Includes both mixed cohorts (unended members alongside live stragglers) and straggler-only
/// cohorts, deduplicating multiple ended stragglers that share one OS process per cohort.
fn cohorts_with_stragglers<'a>(
    live_agents: &'a [AgentState],
    audit_agents: &'a [AgentState],
) -> Vec<TeamCohort<'a>> {
    let mut grouped: BTreeMap<rimz::ids::TeamInstanceId, Vec<&'a AgentState>> = BTreeMap::new();
    let mut seen_keys: HashSet<(&'a rimz::ids::AgentKind, &'a rimz::ids::AgentSessionId)> =
        HashSet::new();
    for cohort in rimz::address::team_cohorts(live_agents) {
        for member in &cohort.members {
            seen_keys.insert((&member.kind, &member.agent_id));
        }
        grouped.insert(cohort.instance, cohort.members);
    }
    let holders = rimz::agents::state::LaunchHolders::new(audit_agents);
    let mut stragglers: Vec<&'a AgentState> = audit_agents
        .iter()
        .filter(|agent| {
            agent.parent_agent_id.is_none()
                && !agent.is_provider_subagent()
                && !seen_keys.contains(&(&agent.kind, &agent.agent_id))
                && rimz::store::runtime::is_live_straggler(audit_agents, &holders, agent)
        })
        .collect();
    stragglers.sort_by(|left, right| {
        right
            .last_activity
            .cmp(&left.last_activity)
            .then_with(|| right.agent_id.cmp(&left.agent_id))
    });
    for straggler in stragglers {
        let Some(instance) = straggler.team_instance() else {
            continue;
        };
        let entry = grouped.entry(instance).or_default();
        let duplicate_process = straggler.runtime_owner.as_ref().is_some_and(|owner| {
            entry.iter().any(|existing| {
                existing.ended_at.is_some()
                    && existing
                        .runtime_owner
                        .as_ref()
                        .is_some_and(|other| rimz::store::runtime::same_owner_process(owner, other))
            })
        });
        if !duplicate_process {
            entry.push(straggler);
        }
    }
    grouped
        .into_iter()
        .map(|(instance, members)| TeamCohort { instance, members })
        .collect()
}

fn select_from_cohorts<'a>(
    target: Target<'_>,
    current_channel: Option<&rimz::ids::LaneName>,
    all_cohorts: Vec<TeamCohort<'a>>,
) -> Result<TeamCohort<'a>> {
    let (team, worktree) = match target {
        Target::Team { team, lane } => (team, lane),
        Target::Lane(lane) => return select_in_lane_from_cohorts(lane, all_cohorts),
    };
    let team_cohorts = all_cohorts
        .into_iter()
        .filter(|cohort| cohort.team() == team)
        .collect::<Vec<_>>();
    let mut cohorts = team_cohorts
        .iter()
        .filter(|cohort| worktree.is_none_or(|worktree| matches_worktree(cohort, worktree)))
        .cloned()
        .collect::<Vec<_>>();
    if cohorts.is_empty() {
        if let Some(worktree) = worktree {
            let lanes = lane_list(&team_cohorts, false);
            if !lanes.is_empty() {
                bail!("no live cohort matching `{team}#{worktree}`; live cohorts are in {lanes}");
            }
            bail!("no live cohort matching `{team}#{worktree}`");
        }
        bail!("no live cohort for team `{team}`; resume one with `rimz teams resume {team}`");
    }
    if worktree.is_none()
        && let Some(index) = current_channel.and_then(|channel| {
            cohorts
                .iter()
                .position(|cohort| cohort.instance.lane() == Some(channel))
        })
    {
        return Ok(cohorts.swap_remove(index));
    }
    if cohorts.len() == 1 {
        return Ok(cohorts.remove(0));
    }
    let lanes = lane_list(&cohorts, false);
    if let Some(worktree) = worktree {
        bail!(
            "`{team}#{worktree}` matches live cohorts in {lanes}; select an exact lane with `{team}#<lane>`"
        );
    }
    bail!("team `{team}` has live cohorts in {lanes}; select one with `{team}#<lane>`")
}

/// The one team cohort live in `lane`, whatever its team.
fn select_in_lane_from_cohorts<'a>(lane: &str, all: Vec<TeamCohort<'a>>) -> Result<TeamCohort<'a>> {
    let mut cohorts = all
        .iter()
        .filter(|cohort| matches_worktree(cohort, lane))
        .cloned()
        .collect::<Vec<_>>();
    match cohorts.len() {
        1 => Ok(cohorts.remove(0)),
        0 if all.is_empty() => bail!("no live team cohort in #{lane}"),
        0 => bail!(
            "no live team cohort in #{lane}; live cohorts: {}",
            lane_list(&all, true)
        ),
        _ => bail!(
            "#{lane} holds live cohorts of several teams: {}; select one with `<team>#{lane}`",
            lane_list(&cohorts, true)
        ),
    }
}

/// Cohorts as a reader types them back: `#lane`, or `team#lane` with
/// `with_team`. A cohort whose members carry no lane is spelled `#external`,
/// which `matches_worktree` selects, and says why.
fn lane_list(cohorts: &[TeamCohort<'_>], with_team: bool) -> String {
    cohorts
        .iter()
        .map(|cohort| {
            let team = if with_team { cohort.team() } else { "" };
            let note = if cohort.instance.lane().is_none() {
                " (members with no recorded lane)"
            } else {
                ""
            };
            format!("{team}#{}{note}", cohort.channel())
        })
        .collect::<Vec<_>>()
        .join(", ")
}

/// Whether `worktree` (the text after `#`, or `-w`) selects `cohort`. The
/// lane-less cohort prints as `team#external`, so that text selects it back.
pub(super) fn matches_worktree(cohort: &TeamCohort<'_>, worktree: &str) -> bool {
    if cohort.instance.lane().is_none() && cohort.instance.lane_text() == worktree {
        return true;
    }
    let lane = rimz::address::LaneSelector::parse(Some(worktree));
    lane.name()
        .is_some_and(|name| cohort.instance.lane() == Some(name))
        || cohort
            .members
            .iter()
            .any(|agent| rimz::address::agent_in_lane(agent, &lane))
}

pub(super) fn stop(target: Target<'_>, globals: &GlobalFlags) -> Result<()> {
    let ctx = Ctx::open(globals)?;
    let snapshot = ctx.alive_snapshot()?;
    let audit = ctx.store.runtime_projection(rimz::RuntimeScope::Audit)?;
    let cohorts = cohorts_with_stragglers(&snapshot.agents, &audit.agents);
    let cohort = match select_from_cohorts(target, ctx.channel(), cohorts) {
        Ok(cohort) => cohort,
        Err(err) => return Err(check_missing_cohort_team(target, &ctx, err)),
    };
    let mut peers = rimz::address::addressable_agents(&snapshot);
    for member in &cohort.members {
        if !peers
            .iter()
            .any(|peer| peer.kind == member.kind && peer.agent_id == member.agent_id)
        {
            peers.push(member);
        }
    }
    let stops = agents_cmd::stop_resolved(&ctx, globals, &snapshot, &cohort.members)?;
    let mut out = render::out();
    let members = cohort.members.len();
    let plural = if members == 1 { "" } else { "s" };
    let stopped = stops.iter().filter(|stop| stop.root_stopped()).count();
    if stops.iter().all(|stop| stop.error().is_none()) {
        writeln!(
            out,
            "stopped {} ({members} member{plural})",
            cohort.instance
        )?;
    } else {
        writeln!(
            out,
            "{}: {stopped} of {members} member{plural} stopped",
            cohort.instance
        )?;
    }
    let mut failed = false;
    for (agent, stop) in cohort.members.iter().copied().zip(stops) {
        let label = rimz::address::named_handle(agent, &peers, true);
        failed |= agents_cmd::report_stop(&stop, &mut out, &label)?;
    }
    if failed {
        std::process::exit(1);
    }
    if let Some(checkout) = cohort.board_checkout()
        && let Some(stage) = rimz::harness::scratch::board_stage(&checkout)
        && stage.name != rimz::config::DONE_STAGE
    {
        let target = cohort.instance.to_string();
        let command = super::super::usage::shell_command(["rimz", "teams", "resume", &target]);
        let resume = format!(" Resume: {command} ·");
        let release = super::super::usage::shell_command([
            "rimz", "teams", "flip", &target, "Done", "<note>",
        ]);
        let stage = stage.name;
        writeln!(
            out,
            "board at {stage}; the checkout stays held.{resume} release: {release}"
        )?;
    }
    Ok(())
}

pub(super) fn focus(target: Target<'_>, globals: &GlobalFlags) -> Result<()> {
    let ctx = Ctx::open(globals)?;
    let snapshot = ctx.alive_snapshot()?;
    let audit;
    let cohort = match select(target, ctx.channel(), &snapshot.agents) {
        Ok(cohort) => cohort,
        Err(live_err) => {
            audit = ctx.store.runtime_projection(rimz::RuntimeScope::Audit)?;
            let cohorts = cohorts_with_stragglers(&snapshot.agents, &audit.agents);
            match select_from_cohorts(target, ctx.channel(), cohorts) {
                Ok(cohort) => cohort,
                Err(_) => return Err(check_missing_cohort_team(target, &ctx, live_err)),
            }
        }
    };
    let machine = crate::cli::machine_config();
    let effective = rimz::config::effective::load(&machine, &ctx.workspace.project_root).ok();
    let leader = effective.as_ref().and_then(|effective| {
        let member_profiles = cohort
            .members
            .iter()
            .map(|member| member.profile.as_deref());
        let teams = effective.teams_for_cohort(Some(cohort.team()), member_profiles);
        teams
            .0
            .get(cohort.team())
            .and_then(|team| team.leader.as_deref())
    });
    let attention_scores = snapshot
        .rows()
        .map(|row| (row.id.as_str(), row.attention_score))
        .collect::<HashMap<_, _>>();
    agents_cmd::focus_resolved(
        &ctx,
        cohort.focus_member(leader, &attention_scores, snapshot.now),
    )
}

pub(super) fn restart(target: Target<'_>, globals: &GlobalFlags) -> Result<()> {
    let ctx = Ctx::open(globals)?;
    let snapshot = ctx.alive_snapshot()?;
    let focus = rimz::harness::ancestry::LaunchFocus::resolve(
        false,
        rimz::harness::ancestry::resolve_caller(&snapshot.agents).as_ref(),
    );
    let mut cohort = match select(target, ctx.channel(), &snapshot.agents) {
        Ok(cohort) => cohort,
        Err(err) => return Err(check_missing_cohort_team(target, &ctx, err)),
    };
    let machine = crate::cli::machine_config();
    let effective = rimz::config::effective::load(&machine, &ctx.workspace.project_root)?;
    let member_profiles = cohort
        .members
        .iter()
        .map(|member| member.profile.as_deref());
    let teams = effective.teams_for_cohort(Some(cohort.team()), member_profiles);
    if effective
        .cohort_team(cohort.team(), teams, &machine.agents.commands)?
        .is_none()
    {
        super::validate_team_name(cohort.team(), teams, &effective.profiles)?;
        bail!("team `{}` is no longer configured", cohort.team());
    }
    let peers = rimz::address::addressable_agents(&snapshot);
    cohort
        .members
        .sort_by_key(|agent| agent.launch_ordinal.unwrap_or(u32::MAX));
    let mut failed = false;
    let mut out = render::out();
    writeln!(
        out,
        "restarted {} ({} member{})",
        cohort.instance,
        cohort.members.len(),
        if cohort.members.len() == 1 { "" } else { "s" }
    )?;
    for agent in cohort.members.iter().copied() {
        let label = rimz::address::named_handle(agent, &peers, true);
        match agents_cmd::restart_resolved(
            &ctx,
            agent,
            &peers,
            &snapshot.agents,
            focus,
            Some(rimz::launcher::trust::Unattended::Team),
            || Some(rimz::launcher::trust::Unattended::Team),
            None,
        ) {
            Ok(message) => writeln!(out, "{message}")?,
            Err(err) => {
                failed = true;
                writeln!(out, "error {label}: {err:#}")?;
            }
        }
    }
    if failed {
        std::process::exit(1);
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn agent(id: &str, team: &str, channel: &str) -> AgentState {
        let mut agent = rimz::testkit::agent_state("codex", id, jiff::Timestamp::UNIX_EPOCH);
        agent.team = Some(team.to_owned());
        rimz::testkit::set_lane(&mut agent, channel);
        agent
    }

    /// A seat whose row carries no lane, as one recorded before lanes were
    /// typed reads now.
    fn laneless(id: &str, team: &str) -> AgentState {
        let mut agent = rimz::testkit::agent_state("codex", id, jiff::Timestamp::UNIX_EPOCH);
        agent.team = Some(team.to_owned());
        agent.lane = None;
        agent.channel = None;
        agent
    }

    fn team<'a>(team: &'a str, lane: Option<&'a str>) -> Target<'a> {
        Target::Team { team, lane }
    }

    #[test]
    fn a_laneless_cohort_is_named_external_and_selected_by_that_name() {
        let agents = vec![laneless("coder", "recon"), agent("docs", "recon", "docs")];

        let error = select(team("recon", Some("agent-swap")), None, &agents)
            .expect_err("no cohort in the lane");
        assert_eq!(
            error.to_string(),
            "no live cohort matching `recon#agent-swap`; live cohorts are in \
             #external (members with no recorded lane), #docs"
        );

        let selected =
            select(team("recon", Some("external")), None, &agents).expect("lane-less cohort");
        assert_eq!(selected.members[0].agent_id.as_str(), "coder");
        let selected = select(Target::Lane("external"), None, &agents).expect("lane-less cohort");
        assert_eq!(selected.members[0].agent_id.as_str(), "coder");
    }

    #[test]
    fn a_lane_target_selects_the_one_team_live_there() {
        let agents = vec![
            agent("forge-docs", "forge", "docs"),
            agent("recon-swap", "recon", "agent-swap"),
        ];

        let selected = select(Target::Lane("agent-swap"), None, &agents).expect("one cohort");

        assert_eq!(selected.team(), "recon");
        assert_eq!(selected.members[0].agent_id.as_str(), "recon-swap");
    }

    #[test]
    fn a_lane_target_ignores_the_current_lane() {
        let agents = vec![
            agent("forge-docs", "forge", "docs"),
            agent("recon-swap", "recon", "agent-swap"),
        ];
        let docs = rimz::ids::LaneName::dashed("docs");

        let selected = select(Target::Lane("agent-swap"), Some(&docs), &agents).expect("cohort");

        assert_eq!(selected.team(), "recon");
    }

    #[test]
    fn a_lane_target_refuses_several_teams_and_names_each() {
        let agents = vec![
            agent("forge-swap", "forge", "agent-swap"),
            agent("recon-swap", "recon", "agent-swap"),
        ];

        let error = select(Target::Lane("agent-swap"), None, &agents).expect_err("ambiguous");

        assert_eq!(
            error.to_string(),
            "#agent-swap holds live cohorts of several teams: forge#agent-swap, \
             recon#agent-swap; select one with `<team>#agent-swap`"
        );
    }

    #[test]
    fn a_lane_target_with_no_cohort_lists_the_live_ones() {
        let agents = vec![agent("forge-docs", "forge", "docs")];

        let error = select(Target::Lane("typo"), None, &agents).expect_err("no cohort");
        assert_eq!(
            error.to_string(),
            "no live team cohort in #typo; live cohorts: forge#docs"
        );

        let error = select(Target::Lane("typo"), None, &[]).expect_err("no cohort");
        assert_eq!(error.to_string(), "no live team cohort in #typo");
    }

    #[test]
    fn selection_prefers_the_current_lane() {
        let agents = vec![
            agent("auth", "forge", "auth"),
            agent("docs", "forge", "docs"),
        ];

        let docs = rimz::ids::LaneName::dashed("docs");
        let selected = select(team("forge", None), Some(&docs), &agents).expect("current cohort");

        assert_eq!(selected.channel(), "docs");
    }

    #[test]
    fn selection_lists_ambiguous_lanes_and_the_fix() {
        let agents = vec![
            agent("auth", "forge", "auth"),
            agent("docs", "forge", "docs"),
        ];

        let error = select(team("forge", None), None, &agents).expect_err("ambiguous cohorts");

        assert!(error.to_string().contains("#auth, #docs"));
        assert!(error.to_string().contains("forge#<lane>"));
    }

    #[test]
    fn selection_names_an_unmatched_worktree_and_live_lanes() {
        let agents = vec![
            agent("auth", "forge", "auth"),
            agent("docs", "forge", "docs"),
        ];

        let error = select(team("forge", Some("typo")), None, &agents).expect_err("missing cohort");

        assert!(error.to_string().contains("forge#typo"));
        assert!(error.to_string().contains("#auth, #docs"));
    }

    #[test]
    fn root_selects_only_the_trunk_cohort_and_main_does_not() {
        let external = vec![agent("ext", "forge", "external")];
        let error =
            select(team("forge", Some("root")), None, &external).expect_err("no trunk cohort");
        assert!(
            error
                .to_string()
                .contains("no live cohort matching `forge#root`"),
            "{error}"
        );

        let mut trunk = agent("trunk", "forge", "forge");
        rimz::testkit::set_trunk(&mut trunk);
        let agents = vec![trunk, agent("ext", "forge", "external")];
        let selected = select(team("forge", Some("root")), None, &agents).expect("trunk cohort");
        assert_eq!(selected.members[0].agent_id.as_str(), "trunk");
        assert!(
            select(team("forge", Some("main")), None, &agents).is_err(),
            "main is an ordinary lane, not trunk"
        );
    }

    #[test]
    fn selection_points_to_resume_when_nothing_is_live() {
        let error = select(team("forge", None), None, &[]).expect_err("missing cohort");

        assert!(error.to_string().contains("rimz teams resume forge"));
    }

    #[test]
    fn room_peers_keep_teamless_role_collisions_out_of_rendered_handles() {
        let mut team_member = agent("team-reviewer", "forge", "feat-x");
        team_member.role = Some("reviewer".to_owned());
        team_member.kind_ordinal = Some(1);
        let mut ad_hoc = agent("ad-hoc-reviewer", "", "feat-x");
        ad_hoc.team = None;
        ad_hoc.role = Some("reviewer".to_owned());
        ad_hoc.kind_ordinal = Some(2);
        let snapshot = rimz::store::snapshot::SidebarSnapshot::build_with_agents(
            rimz::WorkspaceId::from_project_root(std::path::Path::new("/repo")),
            vec![team_member, ad_hoc],
            jiff::Timestamp::UNIX_EPOCH,
        );
        let peers = rimz::address::addressable_agents(&snapshot);

        assert_eq!(
            rimz::address::agent_handle(peers[0], &peers, true),
            "@codex-1#feat-x"
        );
    }

    #[cfg(unix)]
    #[test]
    fn cohorts_with_stragglers_merges_mixed_and_straggler_only_cohorts_and_excludes_same_pid_clear()
    {
        let owner = rimz::store::runtime::current_process_owner(
            rimz::pane::RuntimeOwnerKind::Agent,
            "straggler",
        );

        // Mixed cohort: one unended member + one live straggler in `forge#feat`.
        let mut live_reviewer = agent("reviewer-live", "forge", "feat");
        live_reviewer.role = Some("reviewer".to_owned());
        let mut straggler_coder = agent("coder-straggler", "forge", "feat");
        straggler_coder.role = Some("coder".to_owned());
        straggler_coder.ended_at = Some(jiff::Timestamp::UNIX_EPOCH);
        straggler_coder.runtime_owner = Some(owner.clone());

        // Straggler-only cohort in `forge#solo-straggler`.
        let mut lonely_straggler = agent("lonely-coder", "forge", "solo-straggler");
        lonely_straggler.role = Some("coder".to_owned());
        lonely_straggler.ended_at = Some(jiff::Timestamp::UNIX_EPOCH);
        lonely_straggler.runtime_owner = Some(owner.clone());

        // Same-PID `/clear` predecessor in `forge#cleared` must NOT be added as a straggler.
        let mut cleared_old = agent("cleared-old", "forge", "cleared");
        cleared_old.role = Some("coder".to_owned());
        cleared_old.ended_at = Some(jiff::Timestamp::UNIX_EPOCH);
        cleared_old.runtime_owner = Some(owner.clone());
        let mut cleared_new = agent("cleared-new", "forge", "cleared");
        cleared_new.role = Some("coder".to_owned());
        cleared_new.runtime_owner = Some(owner);

        // Test mixed + straggler-only without the same-PID unended row first.
        let live = vec![live_reviewer.clone()];
        let audit = vec![
            live_reviewer.clone(),
            straggler_coder.clone(),
            lonely_straggler.clone(),
        ];
        let cohorts = cohorts_with_stragglers(&live, &audit);
        let feat = select_from_cohorts(team("forge", Some("feat")), None, cohorts.clone())
            .expect("mixed cohort resolves");
        let feat_ids: Vec<_> = feat
            .members
            .iter()
            .map(|member| member.agent_id.as_str())
            .collect();
        assert_eq!(feat_ids, ["reviewer-live", "coder-straggler"]);

        let solo = select_from_cohorts(team("forge", Some("solo-straggler")), None, cohorts)
            .expect("straggler-only cohort resolves");
        assert_eq!(solo.members.len(), 1);
        assert_eq!(solo.members[0].agent_id.as_str(), "lonely-coder");

        // Now with the same-PID unended successor present, cleared_old is excluded.
        let live_cleared = vec![cleared_new.clone()];
        let audit_cleared = vec![cleared_old, cleared_new];
        let cohorts = cohorts_with_stragglers(&live_cleared, &audit_cleared);
        let cleared = select_from_cohorts(team("forge", Some("cleared")), None, cohorts)
            .expect("cleared cohort resolves");
        assert_eq!(cleared.members.len(), 1);
        assert_eq!(cleared.members[0].agent_id.as_str(), "cleared-new");
    }

    #[cfg(unix)]
    #[test]
    fn cohorts_with_stragglers_dedups_same_process_within_an_instance_but_keeps_other_instances() {
        let owner = rimz::store::runtime::current_process_owner(
            rimz::pane::RuntimeOwnerKind::Agent,
            "shared-proc",
        );

        let mut older = agent("older-member", "forge", "feat");
        older.last_activity = jiff::Timestamp::from_second(10).unwrap();
        older.ended_at = Some(jiff::Timestamp::from_second(10).unwrap());
        older.runtime_owner = Some(owner.clone());

        let mut newer = agent("newer-member", "forge", "feat");
        newer.last_activity = jiff::Timestamp::from_second(20).unwrap();
        newer.ended_at = Some(jiff::Timestamp::from_second(20).unwrap());
        newer.runtime_owner = Some(owner.clone());

        let mut other_instance = agent("other-member", "forge", "other");
        other_instance.last_activity = jiff::Timestamp::from_second(5).unwrap();
        other_instance.ended_at = Some(jiff::Timestamp::from_second(5).unwrap());
        other_instance.runtime_owner = Some(owner);

        let audit = vec![older, newer, other_instance];
        let cohorts = cohorts_with_stragglers(&[], &audit);

        let feat = select_from_cohorts(team("forge", Some("feat")), None, cohorts.clone())
            .expect("feat cohort resolves");
        let feat_ids: Vec<_> = feat
            .members
            .iter()
            .map(|member| member.agent_id.as_str())
            .collect();
        assert_eq!(feat_ids, ["newer-member"]);

        let other = select_from_cohorts(team("forge", Some("other")), None, cohorts)
            .expect("other cohort resolves");
        let other_ids: Vec<_> = other
            .members
            .iter()
            .map(|member| member.agent_id.as_str())
            .collect();
        assert_eq!(other_ids, ["other-member"]);
    }
}
