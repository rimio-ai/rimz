use super::worktree_entry::{self, RefusalCommands, cohort_subject};
use super::*;
use super::{Interaction, Notice, context};
use crate::harness::ancestry::LaunchFocus;
use crate::message::dispatch::{DispatchMode, DispatchRequest};
use crate::store::message::DeliveryGate;

pub(super) enum Reconciled {
    Absent,
    Continue,
    ReaddSeat { lane: Option<crate::ids::Lane> },
    Done,
    PromptDispatched,
}

pub(super) enum CohortCheck<'a> {
    Absent,
    Closed {
        channel: Option<crate::ids::LaneName>,
    },
    ReaddSeat {
        lane: Option<crate::ids::Lane>,
        role: &'a str,
    },
    Present {
        focus: Option<(crate::ids::AgentKind, crate::ids::AgentSessionId)>,
        leader: Option<crate::ids::AgentSessionId>,
        members: Vec<crate::ids::AgentSessionId>,
    },
}

pub(super) fn cohort_target(
    workspace: &crate::ResolvedWorkspace,
    config: &crate::config::WorktreeConfig,
    explicit_worktree_name: Option<&str>,
    team: Option<&str>,
    cell_count: usize,
) -> Result<Option<(String, PathBuf)>> {
    if team.is_none() && cell_count < 2 {
        return Ok(None);
    }
    Ok(explicit_worktree_name
        .map(|name| {
            cohort_worktree_path(workspace, config, name).map(|path| (name.to_owned(), path))
        })
        .transpose()?)
}

pub(super) struct ReconcileInputs<'a> {
    pub(super) spec_display: &'a str,
    pub(super) prompt_seat_index: Option<usize>,
    pub(super) allow_readd: bool,
}

pub(super) fn reconcile_inputs<'a>(
    launch: &'a LayoutLaunch,
    leader_run: Option<&LeaderRun>,
    layout: &LayoutSpec,
    qualified_spec: Option<&'a str>,
) -> Result<ReconcileInputs<'a>> {
    let prompt = launch
        .prompt
        .as_deref()
        .filter(|prompt| !prompt.trim().is_empty());
    let leader = crate::harness::spec::prompt_leader(layout);
    let prompt_seat_index = if prompt.is_some() {
        Some(leader?)
    } else {
        leader.ok()
    };
    let spec_display = qualified_spec.or(launch.ask.spec()).unwrap_or("<spec>");
    let workflow_step = leader_run.is_some_and(|run| run.workflow_step.is_some());
    let loop_task = leader_run.is_some_and(|run| run.loop_task.is_some());
    let allow_readd = !workflow_step && !loop_task && launch.loop_fire.is_none();
    Ok(ReconcileInputs {
        spec_display,
        prompt_seat_index,
        allow_readd,
    })
}

pub(super) fn inspect_cohort_launch<'a>(
    agents: &[crate::agents::AgentState],
    path: &Path,
    team: Option<&str>,
    cells: &'a [crate::harness::plan::CohortCell],
    inputs: &ReconcileInputs<'_>,
) -> CohortCheck<'a> {
    if !path.exists() {
        return CohortCheck::Absent;
    }
    match crate::harness::resume::inspect_cohort_relaunch(
        agents,
        path,
        cells,
        team,
        inputs.prompt_seat_index,
    ) {
        crate::harness::resume::CohortRelaunchState::Absent => CohortCheck::Absent,
        crate::harness::resume::CohortRelaunchState::Closed { channel } => {
            CohortCheck::Closed { channel }
        }
        crate::harness::resume::CohortRelaunchState::Present {
            focus,
            leader,
            members,
        } => {
            if inputs.allow_readd
                && let Some(role) = readd_role(
                    inputs.spec_display,
                    team,
                    cells,
                    inputs.prompt_seat_index,
                    leader.as_ref(),
                )
            {
                let lane = members
                    .iter()
                    .filter_map(|id| agents.iter().find(|agent| &agent.agent_id == id))
                    .filter(|agent| agent.lane.is_some())
                    .max_by(|left, right| {
                        left.last_activity
                            .cmp(&right.last_activity)
                            .then_with(|| left.agent_id.cmp(&right.agent_id))
                    })
                    .and_then(|agent| agent.lane.clone());
                return CohortCheck::ReaddSeat { lane, role };
            }
            CohortCheck::Present {
                focus,
                leader,
                members,
            }
        }
    }
}

#[allow(clippy::too_many_arguments)]
pub(super) fn reconcile_cohort_launch(
    workspace: &crate::ResolvedWorkspace,
    backend: &dyn crate::mux::MuxBackend,
    store: &crate::Store,
    name: &str,
    path: &Path,
    inputs: &ReconcileInputs<'_>,
    team: Option<&str>,
    cells: &[crate::harness::plan::CohortCell],
    leader_index: Option<usize>,
    prompt: Option<&str>,
    existing: bool,
    focus: LaunchFocus,
    task_step: bool,
    subagent_profile: bool,
    report: Option<bool>,
    call_asks: bool,
    interaction: &mut dyn Interaction,
) -> Result<Reconciled> {
    if !path.exists() {
        return Ok(Reconciled::Absent);
    }
    let projection = store.runtime_projection(crate::RuntimeScope::Audit)?;
    let subject = cohort_subject(inputs.spec_display, team);
    match inspect_cohort_launch(&projection.agents, path, team, cells, inputs) {
        CohortCheck::Absent => Ok(Reconciled::Absent),
        CohortCheck::ReaddSeat { lane, role } => {
            let running = already_running(name, &subject, team);
            interaction.notice(Notice::Reconcile(&format!(
                "{running} without its {role} seat; starting a fresh one"
            )))?;
            Ok(Reconciled::ReaddSeat { lane })
        }
        CohortCheck::Present {
            focus: mut member,
            leader,
            members,
        } => {
            let running = already_running(name, &subject, team);
            if call_asks {
                bail!("{running}; {NO_FRESH_SEAT}");
            }
            // The prompt's seat leads, except on a launch of another role alone.
            let seat = match inputs
                .prompt_seat_index
                .and_then(|index| cells.get(index)?.role.as_deref())
            {
                Some(role) if inputs.prompt_seat_index != leader_index => format!("{role} seat"),
                _ => "leader".to_owned(),
            };
            let peers = projection.agents.iter().collect::<Vec<_>>();
            let leader = leader
                .as_ref()
                .and_then(|id| projection.agents.iter().find(|agent| &agent.agent_id == id));
            if task_step {
                let leader = leader
                    .map(|agent| {
                        format!(
                            ", {seat} {}",
                            crate::address::named_handle(agent, &peers, true)
                        )
                    })
                    .unwrap_or_default();
                bail!(
                    "{running}{leader}; prompt was not delivered; stop the cohort or retry with --takeover"
                );
            }
            if let Some(prompt) = prompt {
                let Some(leader) = leader else {
                    let hints = members
                        .iter()
                        .filter_map(|id| {
                            projection.agents.iter().find(|agent| &agent.agent_id == id)
                        })
                        .map(|member| {
                            crate::address::message_member_hint(
                                &crate::address::agent_handle(member, &peers, true),
                                Some(prompt),
                            )
                        })
                        .collect::<Vec<_>>()
                        .join("; ");
                    bail!("{running}, but its {seat} is not live; message a live member: {hints}");
                };
                let caller = context::resolve_caller(store)?;
                let channel = context::current_channel(workspace, Some(store));
                let target = format!("@{}", leader.agent_id);
                let result = crate::message::dispatch::dispatch(
                    workspace,
                    store,
                    DispatchRequest {
                        about_run: None,
                        selected: Vec::new(),
                        reply_wanted: false,
                        premises: crate::store::message::Premise::NONE,
                        resuming_recipient: None,
                        target: target.clone(),
                        text: prompt.to_owned(),
                        target_scope: leader.lane_name().map(String::from),
                        current_channel: channel.address_context(),
                        sender: context::sender_for(caller.as_ref(), channel.as_deref(), false),
                        caller,
                        automated: false,
                        allow_fanout: false,
                        mux: Some(backend.name()),
                        force: false,
                        auto_compact: None,
                        mode: DispatchMode::Boundary {
                            gate: DeliveryGate::Done,
                            not_before: None,
                            after: Vec::new(),
                            when: Vec::new(),
                        },
                    },
                )?;
                interaction.notice(Notice::Reconcile(&format!(
                    "{running}; prompt sent to its {seat}"
                )))?;
                interaction.notice(Notice::Dispatch {
                    target: &target,
                    result: &result,
                })?;
                member = Some((leader.kind.clone(), leader.launch_key().clone()));
            }
            if focus.takes_focus()
                && let Some((kind, launch)) = member
            {
                let focused =
                    focus_existing(workspace, backend, store, &kind, &launch, interaction);
                if prompt.is_some() {
                    // The prompt is already sent or queued, so a failed focus must
                    // not exit 1 and invite a retry that sends it twice.
                    if let Err(error) = focused {
                        interaction.notice(Notice::Warning(&format!(
                            "warning: could not focus the {seat}'s pane: {error:#}"
                        )))?;
                    }
                    return Ok(Reconciled::PromptDispatched);
                }
                if focused? {
                    interaction.notice(Notice::Reconcile(&format!("{running}; focused it")))?;
                    return Ok(Reconciled::Done);
                }
            }
            if prompt.is_some() {
                return Ok(Reconciled::PromptDispatched);
            }
            interaction.notice(Notice::Reconcile(&running))?;
            Ok(Reconciled::Done)
        }
        CohortCheck::Closed { channel } => {
            let Some(marker) = crate::worktree::read_marker_for_worktree(path)? else {
                return Ok(Reconciled::Continue);
            };
            worktree_entry::enter_marked(
                store,
                path,
                &marker,
                name,
                inputs.spec_display,
                team,
                prompt,
                existing,
                subagent_profile,
                report,
                RefusalCommands::Cohort {
                    channel: channel.as_ref().map(crate::ids::LaneName::as_str),
                },
                interaction,
            )?;
            Ok(Reconciled::Continue)
        }
    }
}

pub(super) fn cohort_worktree_path(
    workspace: &crate::ResolvedWorkspace,
    config: &crate::config::WorktreeConfig,
    name: &str,
) -> crate::worktree::Result<PathBuf> {
    crate::worktree::worktree_path(workspace.launch_repo_root(), config, name)
}

/// The requested team role when a one-role launch (`<team>.<role>`, or a bare role qualified in
/// the lane) finds no present holder in a live cohort; `None` for whole-team launches, inline
/// layouts, or a role already held by a present member.
fn readd_role<'a>(
    spec_display: &str,
    team: Option<&str>,
    cells: &'a [crate::harness::plan::CohortCell],
    seat_index: Option<usize>,
    holder: Option<&crate::ids::AgentSessionId>,
) -> Option<&'a str> {
    if team.is_none()
        || crate::harness::plan::names_team(spec_display, team)
        || seat_index != Some(0)
        || holder.is_some()
    {
        return None;
    }
    let [cell] = cells else {
        return None;
    };
    cell.role.as_deref()
}

const ALREADY_RUNNING_SUFFIX: &str = " is already running";
const ALREADY_RUNNING_WORKTREE_MARKER: &str = " is already running in worktree `";

fn already_running(name: &str, subject: &str, team: Option<&str>) -> String {
    match team {
        Some(team) => format!("{team}#{name}{ALREADY_RUNNING_SUFFIX}"),
        None => format!("{subject}{ALREADY_RUNNING_WORKTREE_MARKER}{name}`"),
    }
}

pub fn is_already_running_notice(line: &str) -> bool {
    let trimmed = line.trim();
    trimmed.ends_with(ALREADY_RUNNING_SUFFIX) || trimmed.contains(ALREADY_RUNNING_WORKTREE_MARKER)
}

/// Focus the pane the lookup finds for the member `(kind, launch)`, its notices passed to
/// `interaction`; `false` when no listed pane hosts it, or it left its pane during the
/// wake, so nothing is focused.
fn focus_existing(
    workspace: &crate::ResolvedWorkspace,
    backend: &dyn crate::mux::MuxBackend,
    store: &crate::Store,
    kind: &crate::ids::AgentKind,
    launch: &crate::ids::AgentSessionId,
    interaction: &mut dyn Interaction,
) -> Result<bool> {
    let runtime = crate::RuntimePaths::for_project_root(&workspace.project_root)?;
    let mut notices = Vec::new();
    let found = crate::launcher::agent_pane::find(
        workspace,
        store,
        Some(backend.name()),
        kind,
        launch,
        &mut notices,
    );
    for notice in notices {
        interaction.notice(Notice::Warning(&format!("note: {notice}")))?;
    }
    let pane = match found {
        Ok(pane) => pane,
        Err(
            crate::launcher::agent_pane::FindErr::Nowhere
            | crate::launcher::agent_pane::FindErr::Moved { .. },
        ) => return Ok(false),
        Err(err) => bail!("{err}; nothing was focused"),
    };
    crate::mux::focus_anchor::execute_action(
        backend,
        &runtime,
        &workspace.session_name,
        pane.pane_id,
    )?;
    Ok(true)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn message_member_hint_escapes_hyphen_prompts() {
        assert_eq!(
            crate::address::message_member_hint("@reviewer#topic", Some("try again")),
            "rimz message '@reviewer#topic' 'try again'"
        );
        assert_eq!(
            crate::address::message_member_hint("@reviewer#topic", Some("--steer")),
            "rimz message '@reviewer#topic' -- --steer"
        );
        assert_eq!(
            crate::address::message_member_hint("@reviewer#topic", Some("- Review")),
            "rimz message '@reviewer#topic' -- '- Review'"
        );
    }

    #[test]
    fn running_cohorts_name_a_team_address_or_an_inline_spec_and_worktree() {
        let team_msg = already_running("topic", "`forge`", Some("forge"));
        assert_eq!(team_msg, "forge#topic is already running");
        assert!(is_already_running_notice(&team_msg));
        let inline_msg = already_running("topic", "`claude,codex`", None);
        assert_eq!(
            inline_msg,
            "`claude,codex` is already running in worktree `topic`"
        );
        assert!(is_already_running_notice(&inline_msg));
        assert!(!is_already_running_notice(
            "forge#topic is already running without its reviewer seat; starting a fresh one"
        ));
    }

    #[test]
    fn cohort_reconciliation_resolves_worktree_from_current_repo() {
        let project_root = PathBuf::from("/repos/room");
        let workspace = crate::ResolvedWorkspace {
            workspace_id: crate::WorkspaceId::from_project_root(&project_root),
            project_root: project_root.clone(),
            cwd_project_root: Some(PathBuf::from("/repos/current")),
            root_class: crate::workspace::RootClass::Repo,
            worktree_root: project_root,
            worktree_branch: Some("main".to_owned()),
            session_name: "rimz-room".to_owned(),
            mux_hint: None,
        };

        let path = cohort_worktree_path(
            &workspace,
            &crate::config::WorktreeConfig::default(),
            "cross-root",
        )
        .expect("worktree path");

        assert_eq!(
            path,
            PathBuf::from("/repos/current/../current-worktrees/cross-root")
        );
    }

    #[test]
    fn readd_role_admits_only_unheld_single_role_team_launches() {
        use crate::harness::plan::CohortCell;
        use crate::ids::{AgentKind, AgentSessionId};

        let cell = |role: Option<&str>| CohortCell {
            kind: AgentKind::new_unchecked("claude"),
            role: role.map(str::to_owned),
            profile: None,
        };
        let one_role = [cell(Some("coder"))];
        let two_roles = [cell(Some("lead")), cell(Some("coder"))];
        let roleless = [cell(None)];
        let held = AgentSessionId::from("live-coder");

        let cases = [
            (
                "unheld team.role",
                readd_role("forge.coder", Some("forge"), &one_role, Some(0), None),
                Some("coder"),
            ),
            (
                "held team.role",
                readd_role(
                    "forge.coder",
                    Some("forge"),
                    &one_role,
                    Some(0),
                    Some(&held),
                ),
                None,
            ),
            (
                "whole-team two cells",
                readd_role("forge", Some("forge"), &two_roles, Some(0), None),
                None,
            ),
            (
                "whole-team single cell",
                readd_role("solo", Some("solo"), &one_role, Some(0), None),
                None,
            ),
            (
                "whole-team with lane suffix",
                readd_role("solo#topic", Some("solo"), &one_role, Some(0), None),
                None,
            ),
            (
                "whole-team with surrounding whitespace",
                readd_role(" solo ", Some("solo"), &one_role, Some(0), None),
                None,
            ),
            (
                "non-team cell",
                readd_role("claude", None, &one_role, Some(0), None),
                None,
            ),
            (
                "roleless team cell",
                readd_role("peer.first", Some("peer"), &roleless, Some(0), None),
                None,
            ),
            (
                "missing seat_index",
                readd_role("forge.coder", Some("forge"), &one_role, None, None),
                None,
            ),
        ];
        let got: Vec<_> = cases.iter().map(|(label, got, _)| (*label, *got)).collect();
        let expected: Vec<_> = cases
            .iter()
            .map(|(label, _, expected)| (*label, *expected))
            .collect();
        assert_eq!(got, expected);
    }

    #[test]
    fn reconcile_inputs_derives_spec_seat_and_allow_readd_from_one_rule() {
        let one_agent =
            LayoutSpec::single(Cell::agent(crate::ids::AgentKind::new_unchecked("claude")));
        let command_only = LayoutSpec::single(Cell::Command {
            argv: vec!["sh".into()],
        });
        let blank_leader = |workflow_step, loop_task, loop_fire| LeaderRun {
            resume: None,
            reminder_section: None,
            lifecycle: crate::store::run::RunLifecycle::Turn,
            keep: false,
            report_to: ReportTo::Nobody,
            timeout: None,
            retry_of: None,
            cleanup: false,
            subagent: false,
            warn: Vec::new(),
            grace: None,
            loop_task,
            loop_fire,
            loop_on: None,
            loop_booked_by: Vec::new(),
            workflow_step,
            reader: None,
            response_receipt: false,
            launched_at: None,
            completion: RunCompletion::Detached,
        };

        let plain = LayoutLaunch {
            ask: LayoutAsk::fresh(
                crate::harness::seat::SeatRequest::for_profile("builder"),
                LaunchKnobs::default(),
            ),
            ..Default::default()
        };
        let qualified = reconcile_inputs(&plain, None, &one_agent, Some("duo.builder")).unwrap();
        assert_eq!(qualified.spec_display, "duo.builder");
        assert_eq!(qualified.prompt_seat_index, Some(0));
        assert!(qualified.allow_readd);

        let empty = LayoutLaunch::default();
        let fallback = reconcile_inputs(&empty, None, &command_only, None)
            .expect("no prompt permits missing prompt leader");
        assert_eq!(fallback.spec_display, "<spec>");
        assert_eq!(fallback.prompt_seat_index, None);
        assert!(fallback.allow_readd);

        let prompted_cmd = LayoutLaunch {
            prompt: Some("go".into()),
            ..Default::default()
        };
        assert!(
            reconcile_inputs(&prompted_cmd, None, &command_only, None).is_err(),
            "nonblank prompt without a prompt leader must fail"
        );

        let fire = crate::ids::FireId::new(&crate::ids::TaskId::new());
        let with_launch_fire = LayoutLaunch {
            ask: LayoutAsk::fresh(
                crate::harness::seat::SeatRequest::for_profile("duo.builder"),
                LaunchKnobs::default(),
            ),
            loop_fire: Some(fire.clone()),
            ..Default::default()
        };
        assert!(
            !reconcile_inputs(&with_launch_fire, None, &one_agent, None)
                .unwrap()
                .allow_readd
        );

        let wf_leader = blank_leader(
            Some(crate::harness::workflow_run::Pin {
                run: crate::ids::WorkflowRunId::new(),
                step: 1,
                attempt: 1,
            }),
            None,
            None,
        );
        assert!(
            !reconcile_inputs(&plain, Some(&wf_leader), &one_agent, None)
                .unwrap()
                .allow_readd
        );

        let task_leader = blank_leader(None, Some("nightly".into()), None);
        assert!(
            !reconcile_inputs(&plain, Some(&task_leader), &one_agent, None)
                .unwrap()
                .allow_readd
        );

        let fire_only_leader = blank_leader(None, None, Some(fire));
        assert!(
            reconcile_inputs(&plain, Some(&fire_only_leader), &one_agent, None)
                .unwrap()
                .allow_readd
        );
    }
}
