use super::worktree_entry::{self, cohort_subject, relaunch_commands};
use super::*;
use super::{ClosedCohort, CohortChoice, Interaction, Notice, Unattended, context};
use crate::harness::ancestry::LaunchFocus;
use crate::message::dispatch::{DispatchMode, DispatchRequest};
use crate::store::message::DeliveryGate;

pub(super) enum Reconciled {
    Absent,
    Continue,
    Done,
    PromptDispatched,
    Resume(PathBuf),
}

#[allow(clippy::too_many_arguments)]
pub(super) fn reconcile_cohort_launch(
    workspace: &crate::ResolvedWorkspace,
    machine_config: &crate::config::MachineConfig,
    root: Option<&Path>,
    mux: Option<crate::ids::MuxName>,
    backend: &dyn crate::mux::MuxBackend,
    store: &crate::Store,
    name: &str,
    path: &Path,
    spec_display: &str,
    team: Option<&str>,
    cells: &[crate::harness::plan::CohortCell],
    leader_index: Option<usize>,
    prompt: Option<&str>,
    fresh: bool,
    focus: LaunchFocus,
    task_step: bool,
    subagent_profile: bool,
    call_asks: bool,
    interaction: &mut dyn Interaction,
) -> Result<Reconciled> {
    if !path.exists() {
        return Ok(Reconciled::Absent);
    }
    let projection = store.runtime_projection(crate::RuntimeScope::Audit)?;
    let subject = cohort_subject(spec_display, team);
    match crate::harness::resume::inspect_cohort_relaunch(
        &projection.agents,
        path,
        cells,
        team,
        leader_index,
    ) {
        crate::harness::resume::CohortRelaunchState::Absent => Ok(Reconciled::Absent),
        crate::harness::resume::CohortRelaunchState::Present {
            focus: mut member,
            leader,
            members,
        } => {
            let running = already_running(name, &subject, team);
            if call_asks {
                bail!("{running}; {NO_FRESH_SEAT}");
            }
            let peers = projection.agents.iter().collect::<Vec<_>>();
            let leader = leader
                .as_ref()
                .and_then(|id| projection.agents.iter().find(|agent| &agent.agent_id == id));
            if task_step {
                let leader = leader
                    .map(|agent| {
                        format!(
                            ", leader {}",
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
                            message_member_hint(
                                &crate::address::agent_handle(member, &peers, true),
                                prompt,
                            )
                        })
                        .collect::<Vec<_>>()
                        .join("; ");
                    bail!("{running}, but its leader is not live; message a live member: {hints}");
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
                    "{running}; prompt sent to its leader"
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
                            "warning: could not focus the leader's pane: {error:#}"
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
        crate::harness::resume::CohortRelaunchState::Closed { channel } => {
            let Some(marker) = crate::worktree::read_marker_for_worktree(path)? else {
                return Ok(Reconciled::Continue);
            };
            if fresh {
                return launch_fresh(name, &subject, interaction);
            }
            let facts = worktree_entry::inspect(store, path, &marker)?;
            let (resume_command, fresh_command) = relaunch_commands(
                name,
                spec_display,
                team,
                channel.as_ref().map(crate::ids::LaneName::as_str),
                prompt,
                None,
                subagent_profile,
            );
            // A task-started workflow step refuses with guidance even when fired from a terminal.
            let mut unattended = Unattended;
            let interaction: &mut dyn Interaction = if task_step {
                &mut unattended
            } else {
                interaction
            };
            match interaction.closed_cohort(ClosedCohort {
                name,
                subject: &subject,
                facts: &facts,
                resume_command: resume_command.as_deref(),
                fresh_command: &fresh_command,
            })? {
                CohortChoice::Fresh => launch_fresh(name, &subject, interaction),
                CohortChoice::Resume => Ok(Reconciled::Resume(path.to_owned())),
                CohortChoice::Recreate => {
                    worktree_entry::remove(
                        workspace,
                        machine_config,
                        root,
                        mux,
                        store,
                        name,
                        path,
                        &subject,
                        interaction,
                    )?;
                    Ok(Reconciled::Continue)
                }
                CohortChoice::Cancel => {
                    worktree_entry::canceled(resume_command.as_deref(), &fresh_command)
                }
            }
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

fn already_running(name: &str, subject: &str, team: Option<&str>) -> String {
    match team {
        Some(team) => format!("{team}#{name} is already running"),
        None => format!("{subject} is already running in worktree `{name}`"),
    }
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

fn launch_fresh(
    name: &str,
    subject: &str,
    interaction: &mut dyn Interaction,
) -> Result<Reconciled> {
    worktree_entry::launch_fresh(name, subject, interaction)?;
    Ok(Reconciled::Continue)
}

fn message_member_hint(handle: &str, prompt: &str) -> String {
    let mut args = vec!["rimz", "message", handle];
    if prompt.starts_with('-') {
        args.push("--");
    }
    args.push(prompt);
    shell_command(args)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn message_member_hint_escapes_hyphen_prompts() {
        assert_eq!(
            message_member_hint("@reviewer#topic", "try again"),
            "rimz message '@reviewer#topic' 'try again'"
        );
        assert_eq!(
            message_member_hint("@reviewer#topic", "--steer"),
            "rimz message '@reviewer#topic' -- --steer"
        );
        assert_eq!(
            message_member_hint("@reviewer#topic", "- Review"),
            "rimz message '@reviewer#topic' -- '- Review'"
        );
    }

    #[test]
    fn running_cohorts_name_a_team_address_or_an_inline_spec_and_worktree() {
        assert_eq!(
            already_running("topic", "`forge`", Some("forge")),
            "forge#topic is already running"
        );
        assert_eq!(
            already_running("topic", "`claude,codex`", None),
            "`claude,codex` is already running in worktree `topic`"
        );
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
}
