//! Two-phase previous-incarnation inspection through the shared recovery plan.

use std::collections::{BTreeMap, BTreeSet};
use std::ffi::OsStr;
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use anyhow::{Context, Result};
use jiff::Timestamp;

use crate::Store;
use crate::agents::AgentState;
use crate::config::effective::ProfileScope;
use crate::config::{MachineConfig, ProfilesConfig, TeamsConfig};
use crate::diag::DiagSink;
use crate::diag::record::DiagEvent;
use crate::disk::paths::{RuntimePaths, StatePaths};
use crate::harness::resume::{
    MaterializedRecovery, RecoveryMaterializer, RecoveryPlan, RecoveryTabAgents, ResumePlan,
    ResumeSkipReason, plan_resume_detailed, resume_session_present, split_team_and_flat,
};
use crate::ids::{AgentKind, AgentSessionId, WorkspaceId};
use crate::mux::{MuxBackend, ResumeTab};
use crate::store::event::{LastDeathMarker, SessionDeathAgent, SessionDeathCause};
use crate::store::runtime::{
    AgentLiveness, OWNER_EXIT_BOUND, agent_liveness, audit_projection, await_owner_exits,
};
use crate::store::snapshot::find_agent;
use crate::store::{live_roster, pending_recovery};

#[derive(Debug, thiserror::Error)]
pub enum RebirthErr {
    #[error(transparent)]
    Inspect(#[from] anyhow::Error),
}

/// Failure to remove durably ended replacement seats from pending recovery.
#[derive(Debug, thiserror::Error)]
#[error(transparent)]
pub struct RefillSettlementErr(pending_recovery::PendingRecoveryErr);

/// What a settlement does with root recovery candidates. Only an attended
/// decision declines or drops them; children and live-refilled seats end
/// automatically under every disposition.
#[derive(Clone, Copy, Debug, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub enum RebirthDisposition {
    /// Nobody was asked: every candidate stays pending.
    Defer,
    /// The user declined recovery: every candidate is ended.
    Decline,
    /// Resume what the plan can; the rest stay pending.
    RecoverKeep,
    /// Resume what the plan can; the user dropped the rest.
    RecoverDrop,
}

impl RebirthDisposition {
    pub const fn recovers(self) -> bool {
        matches!(self, Self::RecoverKeep | Self::RecoverDrop)
    }
}

/// A root recovery candidate the plan does not resume and a recovering
/// settlement ends only when the user drops the rest. Children are settled
/// automatically, never listed here.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct UnresumableAgent {
    pub label: String,
    /// The planner's reason, where it gave one.
    pub reason: Option<ResumeSkipReason>,
}

#[derive(Clone, Debug)]
pub struct RebirthPreview {
    death: Option<LastDeathMarker>,
    pane_count: usize,
    labels: Vec<String>,
    candidate_count: usize,
    refilled_count: usize,
    unresumable: Vec<UnresumableAgent>,
    recovery_off: bool,
}

impl RebirthPreview {
    pub fn death(&self) -> Option<&LastDeathMarker> {
        self.death.as_ref()
    }

    pub const fn pane_count(&self) -> usize {
        self.pane_count
    }

    pub fn labels(&self) -> &[String] {
        &self.labels
    }

    /// Lost roots awaiting a decision: neither ended, live, nor already replaced.
    pub const fn candidate_count(&self) -> usize {
        self.candidate_count
    }

    /// Parked seats already held by live replacements, not planned Fresh seeds.
    pub const fn refilled_count(&self) -> usize {
        self.refilled_count
    }

    pub fn unresumable(&self) -> &[UnresumableAgent] {
        &self.unresumable
    }

    /// Whether `--no-resume` or `[resume] on_rebirth = false` switched
    /// recovery off, so the plan resumes nobody.
    pub const fn recovery_off(&self) -> bool {
        self.recovery_off
    }
}

#[derive(Clone, Debug)]
pub struct RebirthPlan {
    paths: StatePaths,
    runtime: RuntimePaths,
    project_root: PathBuf,
    /// Whether this birth ends an incarnation; a live reattach settles only.
    boundary: bool,
    boot_token: Option<String>,
    death: Option<LastDeathMarker>,
    crash_roster: Vec<AgentState>,
    crash_cache: CrashCacheSnapshot,
    candidates: Vec<AgentState>,
    children: Vec<AgentState>,
    /// Lost agents already ended by other means: they only leave the record.
    ended: BTreeSet<(AgentKind, AgentSessionId)>,
    refilled: BTreeSet<(AgentKind, AgentSessionId)>,
    unloaded: BTreeMap<(AgentKind, AgentSessionId), crate::store::hibernate::Entry>,
    planned: RecoveryPlan,
    recovery_off: bool,
}

#[derive(Clone, Debug, Default)]
struct CrashCacheSnapshot {
    entries: Vec<CrashCacheEntry>,
    error: Option<String>,
}

#[derive(Clone, Debug)]
enum CrashCacheEntry {
    Directory(PathBuf),
    File { path: PathBuf, bytes: Vec<u8> },
}

#[derive(Default)]
struct SettlementPlan {
    candidates: Vec<AgentState>,
    children: Vec<AgentState>,
    ended: BTreeSet<(AgentKind, AgentSessionId)>,
    planned: RecoveryPlan,
}

impl RebirthPlan {
    pub(crate) fn is_empty(&self) -> bool {
        self.candidates.is_empty()
            && self.children.is_empty()
            && self.ended.is_empty()
            && self.refilled.is_empty()
    }
    /// Inspect prior state without changing markers, archives, event logs, the
    /// persisted live roster, or the pending-recovery record.
    pub(crate) fn inspect(
        backend: &dyn MuxBackend,
        session_name: &str,
        project_root: &Path,
        machine: &MachineConfig,
        logins: Option<&crate::agents::RoomAccounts>,
        agent_shell: Option<&crate::harness::launch::AgentShellResolution>,
        disabled: bool,
    ) -> std::result::Result<Self, RebirthErr> {
        let paths = StatePaths::for_project_root(project_root).map_err(anyhow::Error::from)?;
        let runtime = RuntimePaths::for_state(&paths).map_err(anyhow::Error::from)?;
        let boot = boot_token();
        let cache_sources = backend.resurrection_cache_paths(session_name);
        inspect_at(
            paths,
            runtime,
            boot,
            cache_sources,
            project_root,
            machine,
            logins,
            agent_shell,
            &crate::agents::ambient_env(),
            disabled,
            OWNER_EXIT_BOUND,
        )
        .map_err(RebirthErr::Inspect)
    }

    /// Plan the parked agents of a session that is already live, as read-only
    /// as [`Self::inspect`]. Materializing the result settles without a
    /// boundary: no session event, roster, or boot-marker write.
    pub(crate) fn inspect_live(
        workspace_id: &WorkspaceId,
        project_root: &Path,
        machine: &MachineConfig,
        disabled: bool,
    ) -> std::result::Result<Self, RebirthErr> {
        let paths = StatePaths::for_workspace(workspace_id.clone()).map_err(anyhow::Error::from)?;
        let runtime =
            RuntimePaths::for_workspace(workspace_id.clone()).map_err(anyhow::Error::from)?;
        Ok(inspect_live_at(
            paths,
            runtime,
            project_root,
            machine,
            &crate::agents::ambient_env(),
            disabled,
        ))
    }

    pub fn preview(&self) -> RebirthPreview {
        let pane_count = self.planned.pane_count();
        let labels = self.planned.labels();
        let resumable = self.planned.resumed_keys();
        let unresumable = self
            .candidates
            .iter()
            .filter_map(|agent| {
                let key = (agent.kind.clone(), agent.agent_id.clone());
                if resumable.contains(&key) {
                    return None;
                }
                Some(match self.planned.skip_for(&key) {
                    Some(skip) => UnresumableAgent {
                        label: skip.label.clone(),
                        reason: Some(skip.reason.clone()),
                    },
                    None => UnresumableAgent {
                        label: agent
                            .name
                            .clone()
                            .unwrap_or_else(|| agent.agent_id.to_string()),
                        reason: self
                            .planned
                            .worktree_gone()
                            .contains(&key)
                            .then_some(ResumeSkipReason::WorktreeGone),
                    },
                })
            })
            .collect();
        RebirthPreview {
            death: self.death.clone(),
            pane_count,
            labels,
            candidate_count: self.candidates.len(),
            refilled_count: self.refilled.len(),
            unresumable,
            recovery_off: self.recovery_off,
        }
    }

    /// Distinct checkouts that recovery will launch into, before materialization.
    pub fn checkout_roots(&self) -> std::collections::BTreeSet<&Path> {
        self.planned.checkout_roots()
    }

    /// Commit the boundary, when this birth ends an incarnation, and settle
    /// the candidates as `disposition` says, after the multiplexer session exists.
    /// The caller must park the roster before creating that session. The
    /// resumed agents are marked seeded in the pending record, so even their
    /// pane attachments leave them pending until [`SeededRecovery::confirm`]
    /// learns whether their tab is open.
    pub(crate) fn settle(
        self,
        disposition: RebirthDisposition,
        session_name: &str,
    ) -> SeededRecovery {
        if let Some(boot) = self.boot_token.as_deref() {
            write_boot_marker(&self.paths.boot_marker, boot);
        }

        let store = match Store::open(self.paths.clone(), self.runtime.clone()) {
            Ok(store) => Some(store),
            Err(err) => {
                tracing::warn!(workspace = %self.paths.workspace_id, error = %err, "rebirth store unavailable");
                None
            }
        };
        if let Some(death) = self.death.as_ref() {
            if let Some(store) = store.as_ref() {
                append_session_death(store, &self.paths.workspace_id, session_name, death);
            }
            write_last_death_marker(&self.paths, death);
        }
        if self
            .death
            .as_ref()
            .is_some_and(|death| death.cause == SessionDeathCause::Crash)
            && let Err(err) = archive_crash(
                &self.paths,
                &self.crash_cache,
                &self.crash_roster,
                self.death
                    .as_ref()
                    .map_or(Timestamp::now(), |death| death.at),
            )
        {
            tracing::debug!(workspace = %self.paths.workspace_id, error = %err, "crash archive skipped");
        }

        // Before recovery respawns panes, so no recovered peer's fresh turn is failed.
        if let Some(store) = store.as_ref() {
            for agent in &self.crash_roster {
                if let Err(err) =
                    crate::harness::run::fail_peer_run(store, agent, "peer room session ended")
                {
                    tracing::warn!(workspace = %self.paths.workspace_id, agent_id = %agent.agent_id, error = %err, "rebirth: could not fail peer turn");
                }
            }
            if self.boundary {
                let lost = self
                    .crash_roster
                    .iter()
                    .map(|agent| (agent.kind.clone(), agent.agent_id.clone()))
                    .collect();
                cancel_child_runs(store, &self.paths, &self.crash_roster, &lost);
            }
        }
        let candidates_by_key: BTreeMap<(AgentKind, AgentSessionId), &AgentState> = self
            .candidates
            .iter()
            .map(|agent| ((agent.kind.clone(), agent.agent_id.clone()), agent))
            .collect();
        let rimz_bin = crate::proc::rimz_exe();
        let hold_unloaded = |key: &(AgentKind, AgentSessionId), tab_cwd: &Path| {
            let entry = self.unloaded.get(key)?;
            let agent = candidates_by_key.get(key)?;
            let cwd = agent
                .worktree_path
                .as_deref()
                .filter(|path| !path.is_empty())
                .map(PathBuf::from)
                .unwrap_or_else(|| tab_cwd.to_path_buf());
            let request = crate::harness::launch::HoldUnloadedRequest {
                workspace_id: self.paths.workspace_id.clone(),
                session_name: session_name.to_owned(),
                project_root: self.project_root.clone(),
                kind: agent.kind.clone(),
                agent_id: agent.agent_id.clone(),
                launch_id: Some(
                    agent
                        .launch_id
                        .clone()
                        .unwrap_or_else(|| agent.agent_id.clone()),
                ),
                name: agent.name.clone(),
                handle: crate::agents::pane_title::card_handle(
                    agent.role.as_deref(),
                    agent.name.as_deref(),
                    agent.name_explicit,
                    agent.profile.as_deref(),
                ),
                epoch: (agent.epoch > 0).then_some(agent.epoch),
                cwd: Some(cwd),
                entered_worktree: None,
                close_pane_on_exit: true,
                attach_on_start: true,
                wake_error: entry.wake_error.clone(),
                frozen_at: Some(entry.frozen_at),
                unloaded_at: entry.unloaded_at,
                reclaimed_bytes: entry.reclaimed_bytes,
            };
            Some(
                crate::harness::launch::hold_unloaded_argv(&rimz_bin, &self.runtime, &request)
                    .map_err(anyhow::Error::from),
            )
        };
        let (resume, tab_agents) = match disposition {
            RebirthDisposition::RecoverKeep | RebirthDisposition::RecoverDrop => {
                materialize_recovery(
                    store.as_ref(),
                    &self.paths,
                    session_name,
                    self.planned,
                    (!self.unloaded.is_empty()).then_some(
                        &hold_unloaded
                            as &dyn Fn(
                                &(AgentKind, AgentSessionId),
                                &Path,
                            ) -> Option<Result<Vec<String>>>,
                    ),
                )
            }
            RebirthDisposition::Defer | RebirthDisposition::Decline => {
                (ResumePlan::default(), Vec::new())
            }
        };
        let recovered_unloaded: BTreeSet<(AgentKind, AgentSessionId)> = tab_agents
            .iter()
            .flat_map(|agents| &agents.resumed)
            .filter(|key| self.unloaded.contains_key(*key))
            .cloned()
            .collect();
        let seeded = tab_agents
            .iter()
            .flat_map(|agents| agents.resumed.iter().chain(&agents.refilled))
            .cloned()
            .collect::<BTreeSet<_>>();
        let worktree_gone = resume
            .agents_to_end
            .iter()
            .cloned()
            .collect::<BTreeSet<_>>();
        let dropped_as = match disposition {
            RebirthDisposition::Decline => Some("rimz.recovery-declined"),
            RebirthDisposition::RecoverDrop => Some("rimz.not-resumed"),
            RebirthDisposition::Defer | RebirthDisposition::RecoverKeep => None,
        };
        // A key leaves pending only after its resumed tab is confirmed or its
        // end stamp is durable.
        let mut settled = self.ended;
        let mut declined = 0;
        if let Some(store) = store.as_ref() {
            let children = self
                .children
                .iter()
                .map(|agent| (agent.kind.clone(), agent.agent_id.clone()))
                .filter(|key| !seeded.contains(key))
                .collect();
            cancel_child_runs(store, &self.paths, &self.children, &children);
            let pending = self
                .candidates
                .iter()
                .filter(|_| dropped_as.is_none())
                .map(|agent| (agent.kind.clone(), agent.agent_id.clone()));
            let kept = seeded.iter().cloned().chain(pending).collect();
            cancel_unresumed_step_runs(store, &self.paths, &kept, self.boundary);
            let ended = record_agents_ended(
                store,
                &self.paths.workspace_id,
                session_name,
                &children,
                "rimz.child-not-resumed",
            );
            let sink = DiagSink::for_workspace(self.paths.workspace_id.clone(), session_name, None);
            for (kind, agent_id) in &ended {
                sink.emit(DiagEvent::RecoveryChildEnded {
                    agent_kind: kind.clone(),
                    agent_id: agent_id.clone(),
                });
            }
            settled.extend(ended);
            settled.extend(record_refilled_seats(
                store,
                &self.paths.workspace_id,
                session_name,
                &self.refilled,
            ));
        }
        if let Some(store) = store.as_ref()
            && let Some(event_name) = dropped_as
        {
            settled.extend(record_agents_ended(
                store,
                &self.paths.workspace_id,
                session_name,
                &worktree_gone,
                "rimz.worktree-gone",
            ));
            let rest = self
                .candidates
                .iter()
                .map(|agent| (agent.kind.clone(), agent.agent_id.clone()))
                .filter(|key| !seeded.contains(key) && !worktree_gone.contains(key))
                .collect();
            let dropped = record_agents_ended(
                store,
                &self.paths.workspace_id,
                session_name,
                &rest,
                event_name,
            );
            if disposition == RebirthDisposition::Decline {
                declined = dropped.len();
            }
            settled.extend(dropped);
        }
        let resumed = tab_agents
            .iter()
            .flat_map(|agents| &agents.resumed)
            .cloned()
            .collect();
        if let Err(err) = pending_recovery::seed(&self.paths, &settled, &resumed) {
            tracing::warn!(workspace = %self.paths.workspace_id, error = %err, "rebirth: settled agents stay in the pending-recovery record");
        }
        for (key, entry) in &self.unloaded {
            if !entry.wrapper_pid.is_some_and(|pid| {
                crate::proc::process_liveness(pid, entry.wrapper_start.as_deref())
                    != crate::proc::ProcessLiveness::Dead
            }) {
                crate::harness::hibernate::clear_unload_wake_pending(&self.runtime, &entry.pane_id);
                crate::harness::hibernate::clear_unload_wake_pending_for_session(
                    &self.runtime,
                    &key.0,
                    &key.1,
                );
                crate::harness::hibernate::clear_pane_closing(&self.paths, &entry.pane_id);
            }
        }
        if self.boundary {
            crate::harness::hibernate::clear_dead_unload_wake_pending(&self.runtime);
        }
        if let Err(error) = crate::harness::hibernate::reconcile_keeping_unloaded_at(
            &self.paths,
            &self.paths.workspace_id,
            &recovered_unloaded,
        ) {
            tracing::warn!(workspace = %self.paths.workspace_id, %error, "rebirth hibernation reconcile skipped");
        }
        if self.boundary {
            close_boundary(store.as_ref(), &self.paths, session_name);
        }
        SeededRecovery {
            paths: self.paths,
            runtime: self.runtime,
            death: self.death,
            session_name: session_name.to_owned(),
            resume,
            tab_agents,
            recovered_unloaded,
            declined,
        }
    }
}

/// A settlement whose resume tabs are planned but not yet known to be open.
/// Its resumed agents wait in the pending record for [`Self::confirm`].
pub(crate) struct SeededRecovery {
    paths: StatePaths,
    runtime: RuntimePaths,
    death: Option<LastDeathMarker>,
    session_name: String,
    resume: ResumePlan,
    /// The agents each of `resume.tabs` resumes or replaces, by position.
    tab_agents: Vec<RecoveryTabAgents>,
    /// Unloaded entries shielded until their tabs confirm or fail.
    recovered_unloaded: BTreeSet<(AgentKind, AgentSessionId)>,
    declined: usize,
}

impl SeededRecovery {
    pub(crate) const fn declined_count(&self) -> usize {
        self.declined
    }

    /// The tabs whose agents this settlement resumes.
    pub(crate) fn tabs(&self) -> &[ResumeTab] {
        &self.resume.tabs
    }

    /// Finish the settlement tab by tab. `outcome` says whether the tab at a
    /// position is open: a confirmed tab's agents leave the pending record
    /// and count as recovered, while an unconfirmed tab fails its launch
    /// batch, leaves the returned plan with one warning per distinct label and
    /// cause, and keeps its agents pending for a later rebirth or explicit
    /// resume.
    pub(crate) fn confirm<E: std::fmt::Display>(
        self,
        mut outcome: impl FnMut(usize, &ResumeTab) -> std::result::Result<(), E>,
    ) -> ResumePlan {
        let Self {
            paths,
            runtime,
            death,
            session_name,
            mut resume,
            tab_agents,
            recovered_unloaded,
            declined: _,
        } = self;
        let planned = std::mem::take(&mut resume.tabs);
        let mut confirmed = BTreeSet::new();
        let mut unconfirmed = BTreeSet::new();
        let mut refilled = BTreeSet::new();
        let mut warned = BTreeSet::new();
        // Where each planned tab sits in the returned plan, if it is there.
        let mut returned = Vec::with_capacity(planned.len());
        for (index, (tab, agents)) in planned.into_iter().zip(tab_agents).enumerate() {
            match outcome(index, &tab) {
                Ok(()) => {
                    returned.push(Some(resume.tabs.len()));
                    confirmed.extend(agents.resumed);
                    refilled.extend(agents.refilled);
                    resume.tabs.push(tab);
                }
                Err(error) => {
                    unconfirmed.extend(agents.resumed);
                    returned.push(None);
                    let reason = error.to_string();
                    if warned.insert((tab.label.clone(), reason.clone())) {
                        resume.warnings.push(format!(
                            "could not open resumed tab {}: {reason}; its agents stay pending for a later rebirth or explicit resume",
                            tab.label
                        ));
                    }
                }
            }
        }
        let (kept, failed): (Vec<_>, Vec<_>) = std::mem::take(&mut resume.team_launches)
            .into_iter()
            .partition(|launch| returned.get(launch.tab).is_some_and(Option::is_some));
        resume.team_launches = kept
            .into_iter()
            .filter_map(|mut launch| {
                launch.tab = (*returned.get(launch.tab)?)?;
                Some(launch)
            })
            .collect();
        if !failed.is_empty() || !refilled.is_empty() {
            match Store::open(paths.clone(), runtime) {
                Ok(store) => {
                    if let Err(err) = settle_refilled_seats(&store, &session_name, &refilled) {
                        resume
                            .warnings
                            .push(format!("replaced agents stay pending: {err}"));
                    }
                    for launch in &failed {
                        let _ = store.fail_agent_launch_batch(&launch.batch);
                    }
                }
                Err(err) => resume.warnings.push(format!(
                    "could not settle replacement seats or failed launch batches: {err}; replaced agents stay pending"
                )),
            }
        }
        let unconfirmed_unloaded: BTreeSet<(AgentKind, AgentSessionId)> = unconfirmed
            .intersection(&recovered_unloaded)
            .cloned()
            .collect();
        if let Err(error) =
            crate::harness::hibernate::withdraw_dead_unloaded_at(&paths, &unconfirmed_unloaded)
        {
            tracing::warn!(
                workspace = %paths.workspace_id,
                %error,
                "rebirth: could not withdraw unconfirmed unloaded hibernation entries"
            );
        }
        if let Err(err) = pending_recovery::confirm(&paths, &confirmed, &unconfirmed) {
            resume
                .warnings
                .push(format!("resumed agents stay pending: {err}"));
        }
        record_recovery(&paths, death, &session_name, &resume);
        resume
    }
}

fn record_recovery(
    paths: &StatePaths,
    death: Option<LastDeathMarker>,
    session_name: &str,
    resume: &ResumePlan,
) {
    let recovered = resume.tabs.iter().map(ResumeTab::pane_count).sum();
    if recovered > 0 {
        crate::harness::assist_log::append(&crate::harness::assist_log::AssistRecord {
            at: Timestamp::now(),
            assist: crate::harness::assist_log::Assist::AutoResume {
                workspace_id: paths.workspace_id.clone(),
                session_name: session_name.to_owned(),
                cause: death.as_ref().map(|death| death.cause),
                recovered,
                labels: resume.labels().into_iter().map(str::to_owned).collect(),
            },
        });
    }
    match death {
        Some(mut death) => {
            death.recovered = Some(recovered);
            write_last_death_marker(paths, &death);
        }
        None if recovered > 0 => count_later_recovery(paths, recovered),
        None => {}
    }
}

fn cancel_child_runs(
    store: &Store,
    paths: &StatePaths,
    candidates: &[AgentState],
    affected: &BTreeSet<(AgentKind, AgentSessionId)>,
) {
    let runs = match crate::harness::run::list(paths) {
        Ok(runs) => runs,
        Err(err) => {
            tracing::warn!(workspace = %paths.workspace_id, error = %err, "rebirth: could not list unrecovered child runs");
            return;
        }
    };
    for agent in candidates {
        if !affected.contains(&(agent.kind.clone(), agent.agent_id.clone())) {
            continue;
        }
        let Some(run) =
            crate::harness::fleet::newest_run(agent, &runs).filter(|run| !run.status.is_terminal())
        else {
            continue;
        };
        if agent.parent_agent_id.is_none() {
            continue;
        }
        if let Err(err) = crate::harness::run::cancel_and_wake(store, &run.run_id) {
            tracing::warn!(workspace = %paths.workspace_id, run_id = %run.run_id, error = %err, "rebirth: could not cancel unrecovered child run");
            continue;
        }
    }
}

/// Cancel each open run of a workflow step whose provider is gone, unless its agent is `kept`:
/// resumed by this rebirth, which carries the run, or left pending recovery, which may resume it
/// yet. The cancel wakes the workflow run, which settles the step. A provider is gone once its pid
/// is dead, or, at a `boundary`, when the run never recorded a pid and no live agent serves its
/// launch: the launch died between publishing the run and `rimz agents exec`.
fn cancel_unresumed_step_runs(
    store: &Store,
    paths: &StatePaths,
    kept: &BTreeSet<(AgentKind, AgentSessionId)>,
    boundary: bool,
) {
    let runs = match crate::harness::run::list(paths) {
        Ok(runs) => runs,
        Err(err) => {
            tracing::warn!(workspace = %paths.workspace_id, error = %err, "rebirth: could not list workflow step runs");
            return;
        }
    };
    let agents = match boundary.then(|| store.runtime_projection(crate::RuntimeScope::Audit)) {
        None => Vec::new(),
        Some(Ok(projection)) => projection.agents,
        Some(Err(err)) => {
            tracing::warn!(workspace = %paths.workspace_id, error = %err, "rebirth: could not read the agents serving workflow step runs");
            return;
        }
    };
    let gone = |run: &crate::store::run::RunRecord| match run.provider_pid {
        Some(pid) => {
            crate::proc::process_liveness(pid, run.provider_process_start.as_deref())
                == crate::proc::ProcessLiveness::Dead
        }
        None => {
            boundary
                && !agents.iter().any(|agent| {
                    run.matches_agent(agent)
                        && matches!(
                            crate::store::runtime::agent_liveness(agent),
                            crate::store::runtime::AgentLiveness::Live { .. }
                                | crate::store::runtime::AgentLiveness::ForeignNamespace
                        )
                })
        }
    };
    for run in runs.iter().filter(|run| {
        run.workflow_step.is_some()
            && !run.status.is_terminal()
            && gone(run)
            && !run
                .agent_id
                .as_ref()
                .is_some_and(|id| kept.contains(&(run.kind.clone(), id.clone())))
    }) {
        if let Err(err) = crate::harness::run::cancel_and_wake(store, &run.run_id) {
            tracing::warn!(workspace = %paths.workspace_id, run_id = %run.run_id, error = %err, "rebirth: could not cancel an unresumed step run");
        }
    }
}

#[expect(
    clippy::too_many_arguments,
    reason = "the boundary inspection's inputs, with the owner-exit bound a test shortens"
)]
fn inspect_at(
    mut paths: StatePaths,
    runtime: RuntimePaths,
    current_boot: Option<String>,
    cache_sources: Option<(PathBuf, Vec<PathBuf>)>,
    project_root: &Path,
    machine: &MachineConfig,
    logins: Option<&crate::agents::RoomAccounts>,
    agent_shell: Option<&crate::harness::launch::AgentShellResolution>,
    ambient: &BTreeMap<String, String>,
    disabled: bool,
    owner_exit_bound: Duration,
) -> Result<RebirthPlan> {
    paths.bind_runtime_checkpoint(&runtime);
    let owners_exited_by = Instant::now() + owner_exit_bound;
    let previous_boot = read_boot_marker(&paths.boot_marker);
    let reboot = boot_changed(previous_boot.as_deref(), current_boot.as_deref());
    let audit = audit_projection(&paths).ok();
    let roster = audit
        .as_ref()
        .map(|projection| recovery_roster(&paths, &projection.agents))
        .unwrap_or_default();
    if audit.is_none() {
        tracing::debug!(workspace = %paths.workspace_id, "rebirth: no readable store, nothing to recover");
    }
    let recover_agents = reboot || !roster.is_empty();
    let death = audit.as_ref().filter(|_| recover_agents).map(|projection| {
        let cause = if reboot {
            SessionDeathCause::Reboot
        } else {
            SessionDeathCause::Crash
        };
        LastDeathMarker {
            cause,
            lost_agents: lost_agent_summaries(&projection.agents, &roster),
            at: Timestamp::now(),
            recovered: None,
        }
    });
    let crash_roster = audit
        .as_ref()
        .map(|projection| lost_agent_roster(&projection.agents, &roster))
        .unwrap_or_default();
    let crash_cache = if death
        .as_ref()
        .is_some_and(|death| death.cause == SessionDeathCause::Crash)
    {
        cache_sources
            .as_ref()
            .map(|(cache_root, sources)| capture_cache_sources(cache_root, sources))
            .unwrap_or_default()
    } else {
        CrashCacheSnapshot::default()
    };

    let mut scope = pending_recovery::read(&paths.pending_recovery);
    tracing::debug!(workspace = %paths.workspace_id, roster = roster.len(), pending = scope.len(), reboot, "rebirth: recovery scope");
    scope.extend(roster.iter().cloned());
    let recovery_off = disabled || !machine.resume.on_rebirth;
    // A provider that dies inside the wait may record its own end meanwhile,
    // so a wait that slept plans from a fresh read of the log.
    let waited = audit.as_ref().is_some_and(|projection| {
        let agents = projection
            .agents
            .iter()
            .filter(|agent| {
                agent.ended_at.is_none()
                    && scope.contains(&(agent.kind.clone(), agent.agent_id.clone()))
            })
            .collect::<Vec<_>>();
        await_owner_exits(&agents, owners_exited_by)
    });
    let refreshed = audit
        .as_ref()
        .filter(|_| waited)
        .and_then(|_| audit_projection(&paths).ok());
    let SettlementPlan {
        candidates,
        children,
        ended,
        planned,
    } = plan_settlement(
        refreshed.as_ref().or(audit.as_ref()),
        &paths,
        &runtime,
        &scope,
        project_root,
        machine,
        logins,
        agent_shell,
        ambient,
        recovery_off,
    );
    let unloaded = snapshot_unloaded(&paths);
    Ok(RebirthPlan {
        paths,
        runtime,
        project_root: project_root.to_path_buf(),
        boundary: true,
        boot_token: current_boot,
        death,
        crash_roster,
        crash_cache,
        candidates,
        children,
        ended,
        refilled: planned.refilled().clone(),
        unloaded,
        planned,
        recovery_off,
    })
}

fn inspect_live_at(
    paths: StatePaths,
    runtime: RuntimePaths,
    project_root: &Path,
    machine: &MachineConfig,
    ambient: &BTreeMap<String, String>,
    disabled: bool,
) -> RebirthPlan {
    // The roster is this session's live set; only parked agents are lost.
    let scope = pending_recovery::read(&paths.pending_recovery);
    inspect_live_scope(
        paths,
        runtime,
        project_root,
        machine,
        ambient,
        disabled,
        scope,
    )
}

fn inspect_live_scope(
    paths: StatePaths,
    runtime: RuntimePaths,
    project_root: &Path,
    machine: &MachineConfig,
    ambient: &BTreeMap<String, String>,
    disabled: bool,
    scope: BTreeSet<(AgentKind, AgentSessionId)>,
) -> RebirthPlan {
    let projection = (!scope.is_empty())
        .then(|| Store::open_existing(paths.clone(), runtime.clone()))
        .flatten()
        .and_then(|store| store.runtime_projection(crate::RuntimeScope::Audit).ok());
    let recovery_off = disabled || !machine.resume.on_rebirth;
    let SettlementPlan {
        candidates,
        children,
        ended,
        planned,
    } = plan_settlement(
        projection.as_ref(),
        &paths,
        &runtime,
        &scope,
        project_root,
        machine,
        None,
        None,
        ambient,
        recovery_off,
    );
    let unloaded = snapshot_unloaded(&paths);
    RebirthPlan {
        paths,
        runtime,
        project_root: project_root.to_path_buf(),
        boundary: false,
        boot_token: None,
        death: None,
        crash_roster: Vec::new(),
        crash_cache: CrashCacheSnapshot::default(),
        candidates,
        children,
        ended,
        refilled: planned.refilled().clone(),
        unloaded,
        planned,
        recovery_off,
    }
}

fn snapshot_unloaded(
    paths: &StatePaths,
) -> BTreeMap<(AgentKind, AgentSessionId), crate::store::hibernate::Entry> {
    crate::store::hibernate::read(paths)
        .into_iter()
        .filter(|entry| entry.stage() == crate::store::hibernate::Stage::Unloaded)
        .map(|entry| ((entry.kind.clone(), entry.agent_id.clone()), entry))
        .collect()
}

/// Lost roots awaiting a decision, non-live children to end, the agents in
/// `scope` already ended, and the plan that resumes the roots it can.
#[expect(
    clippy::too_many_arguments,
    reason = "read-only recovery inputs and pending birth settings"
)]
fn plan_settlement(
    projection: Option<&crate::RuntimeProjection>,
    paths: &StatePaths,
    runtime: &RuntimePaths,
    scope: &BTreeSet<(AgentKind, AgentSessionId)>,
    project_root: &Path,
    machine: &MachineConfig,
    logins: Option<&crate::agents::RoomAccounts>,
    agent_shell: Option<&crate::harness::launch::AgentShellResolution>,
    ambient: &BTreeMap<String, String>,
    recovery_off: bool,
) -> SettlementPlan {
    let Some(projection) = projection else {
        return SettlementPlan::default();
    };
    crate::workspace::record::sync_host_pid_ns_authority(&paths.workspace_record);
    let ended = projection
        .agents
        .iter()
        .filter(|agent| agent.ended_at.is_some())
        .map(|agent| (agent.kind.clone(), agent.agent_id.clone()))
        .filter(|key| scope.contains(key))
        .collect();
    let lost = projection
        .agents
        .iter()
        .filter(|agent| scope.contains(&(agent.kind.clone(), agent.agent_id.clone())))
        .filter(|agent| {
            // Its agent recovers through the session that replaced it.
            if agent.replaced {
                tracing::debug!(kind = %agent.kind, session = %agent.agent_id, "rebirth: not a candidate: replaced");
            }
            !agent.replaced
        })
        .filter(|agent| match agent_liveness(agent) {
            AgentLiveness::Live { pid } => {
                tracing::debug!(kind = %agent.kind, session = %agent.agent_id, pid, ended = agent.ended_at.is_some(), "rebirth: not a candidate: owner live");
                false
            }
            AgentLiveness::ForeignNamespace => {
                tracing::debug!(kind = %agent.kind, session = %agent.agent_id, ended = agent.ended_at.is_some(), "rebirth: not a candidate: owner in foreign pid namespace");
                false
            }
            AgentLiveness::Dead | AgentLiveness::Unknown => true,
        })
        .cloned()
        .collect::<Vec<_>>();
    let (mut candidates, children): (Vec<_>, Vec<_>) = lost
        .iter()
        .filter(|agent| {
            if agent.ended_at.is_some() {
                tracing::debug!(kind = %agent.kind, session = %agent.agent_id, "rebirth: not a candidate: ended");
            }
            agent.ended_at.is_none()
        })
        .cloned()
        .partition(|agent| {
            if agent.parent_agent_id.is_some() {
                tracing::debug!(kind = %agent.kind, session = %agent.agent_id, "rebirth: not a candidate: launched child");
                return false;
            }
            true
        });
    for (kind, session) in scope {
        if !projection
            .agents
            .iter()
            .any(|agent| agent.kind == *kind && agent.agent_id == *session)
        {
            tracing::debug!(%kind, %session, "rebirth: not a candidate: no audit row");
        }
    }
    if recovery_off || candidates.is_empty() {
        let planned = RecoveryPlan::default();
        trace_unplanned(&candidates, &planned, recovery_off);
        return SettlementPlan {
            candidates,
            children,
            ended,
            planned,
        };
    }
    let availability = crate::harness::plan::LaunchAvailability::read_for(
        runtime,
        paths,
        machine,
        Timestamp::now(),
        lost.iter().map(AgentState::login_key),
    );
    let (teams, profiles, subagent_profiles, failed_definitions, warning) =
        effective_teams_and_profiles(machine, project_root);
    let selection = crate::config::Selection::new(&machine.tiers).availability_by_login(
        move |kind, login, model| availability.unavailable_for(kind, login, model),
    );
    let mut planned = plan_recovery(
        projection,
        paths,
        runtime,
        &lost,
        project_root,
        machine,
        &(teams, profiles, subagent_profiles),
        &selection,
        &failed_definitions,
        logins,
        agent_shell,
        ambient,
    );
    if let Some(warning) = warning {
        planned.warnings.insert(0, warning);
    }
    candidates.retain(|agent| {
        !planned
            .refilled()
            .contains(&(agent.kind.clone(), agent.agent_id.clone()))
    });
    trace_unplanned(&candidates, &planned, recovery_off);
    SettlementPlan {
        candidates,
        children,
        ended,
        planned,
    }
}

/// Debug evidence for each candidate the plan neither resumes nor reports as
/// skipped, which a silent start would otherwise drop with nothing printed.
fn trace_unplanned(candidates: &[AgentState], planned: &RecoveryPlan, recovery_off: bool) {
    let resumable = planned.resumed_keys();
    for agent in candidates {
        let key = (agent.kind.clone(), agent.agent_id.clone());
        if resumable.contains(&key) || planned.skip_for(&key).is_some() {
            continue;
        }
        let reason = if recovery_off {
            "recovery off"
        } else if planned.worktree_gone().contains(&key) {
            "worktree gone"
        } else {
            "no resume tab planned"
        };
        tracing::debug!(kind = %agent.kind, session = %agent.agent_id, name = ?agent.name, parent = ?agent.parent_agent_id, worktree = ?agent.worktree_path, reason, "rebirth: candidate not resumed");
    }
}

fn effective_teams_and_profiles(
    machine: &MachineConfig,
    project_root: &Path,
) -> (
    TeamsConfig,
    ProfilesConfig,
    ProfilesConfig,
    BTreeMap<String, String>,
    Option<String>,
) {
    let launch =
        crate::config::effective::load(machine, project_root).map_err(|error| error.to_string());
    match launch {
        Ok(launch) => {
            let failed_definitions = launch.all_failed_definitions();
            (
                launch.teams,
                launch.profiles,
                launch.subagent_profiles,
                failed_definitions,
                None,
            )
        }
        Err(error) => {
            let failed_definitions = machine.failed_definition_details();
            (
                TeamsConfig::default(),
                machine.agents.profiles.clone(),
                machine.subagents.profiles.clone(),
                failed_definitions,
                Some(format!(
                    "effective agent config unavailable: {error}; \
                     recovery ran with machine profiles and no team definitions"
                )),
            )
        }
    }
}

#[expect(
    clippy::too_many_arguments,
    reason = "recovery config and pending birth settings"
)]
fn plan_recovery(
    projection: &crate::RuntimeProjection,
    paths: &StatePaths,
    runtime: &RuntimePaths,
    agents: &[AgentState],
    project_root: &Path,
    machine: &MachineConfig,
    teams_and_profiles: &(TeamsConfig, ProfilesConfig, ProfilesConfig),
    selection: &crate::config::Selection,
    failed_definitions: &BTreeMap<String, String>,
    logins: Option<&crate::agents::RoomAccounts>,
    agent_shell: Option<&crate::harness::launch::AgentShellResolution>,
    ambient: &BTreeMap<String, String>,
) -> RecoveryPlan {
    let (teams, profiles, subagent_profiles) = teams_and_profiles;
    let recorded_logins =
        crate::agents::room_accounts(&paths.workspace_record, Some(project_root), machine)
            .unwrap_or_else(crate::agents::RoomAccounts::unavailable);
    let logins = logins.unwrap_or(&recorded_logins);
    let (mut team, mut flat_agents) = split_team_and_flat(
        agents,
        &machine.accounts,
        teams,
        profiles,
        &machine.agents.commands,
        selection,
        Some(project_root),
        &paths.workspace_id,
        Path::is_dir,
        resume_session_present,
        false,
        &projection.agents,
        agent_liveness,
        |name| failed_definitions.get(name).cloned(),
    );
    let mut health: BTreeMap<crate::ids::LoginKey, Option<crate::agents::BirthLoginErr>> =
        BTreeMap::new();
    let mut sandbox = None;
    let agent_shell = agent_shell.cloned().or_else(|| {
        machine.agents.shell.as_deref().map(|shell| {
            crate::harness::launch::resolve_agent_shell(shell, Some(&paths.workspace_record))
        })
    });
    let shell_error = agent_shell.and_then(|shell| shell.path.err().map(|error| error.to_string()));
    let mut unavailable = |login: &crate::agents::ProviderLogin,
                           isolation: crate::config::Isolation,
                           hook_fix: &dyn Fn() -> String| {
        let kind = login.kind();
        if let Some(error) = &shell_error {
            return Some((ResumeSkipReason::ConfigurationUnavailable, error.clone()));
        }
        if machine.accounts.budget(kind).is_some()
            && let Err(error) = crate::config::AccountsConfig::validate_budget_kind(kind)
        {
            return Some((
                ResumeSkipReason::ConfigurationUnavailable,
                error.to_string(),
            ));
        }
        if let Err(error) = machine.accounts.validate_budget_for_login(&login.key()) {
            return Some((
                ResumeSkipReason::ConfigurationUnavailable,
                error.to_string(),
            ));
        }
        let error = health
            .entry(login.key())
            .or_insert_with(|| login.health(ambient).err());
        if let Some(error) = error {
            let message = if let crate::agents::BirthLoginErr::HooksUntrusted {
                kind,
                name,
                choice: Some(choice),
                ..
            } = error
            {
                let hook_fix = hook_fix();
                format!(
                    "{kind} account `{name}` has untrusted RimZ hooks, and only you can trust them; run `{hook_fix}` from your own shell and {choice}."
                )
            } else {
                error.to_string()
            };
            return Some((ResumeSkipReason::AccountUnavailable, message));
        }
        if !isolation.is_scoped() {
            return None;
        }
        sandbox
            .get_or_insert_with(|| {
                crate::sandbox::preflight_launch(
                    isolation,
                    kind,
                    false,
                    crate::agents::ManualSkill::Unsupported,
                )
                .err()
                .map(|error| error.to_string())
            })
            .as_ref()
            .map(|error| (ResumeSkipReason::SandboxUnavailable, error.clone()))
    };
    let mut skipped = Vec::new();
    team.tabs.retain_mut(|planned| {
        let mut fresh_logins = Vec::new();
        let problem = planned
            .layout
            .agent_cells()
            .zip(&planned.cohort.seeds)
            .find_map(|(cell, seed)| {
                let login = match seed {
                    crate::harness::plan::CohortSeed::Resume(agent) => {
                        match crate::harness::resume::relaunch_login(
                            agent,
                            None,
                            true,
                            &machine.accounts,
                        ) {
                            Ok(login) => login,
                            Err(error) => {
                                return Some((
                                    ResumeSkipReason::AccountUnavailable,
                                    error.to_string(),
                                ));
                            }
                        }
                    }
                    crate::harness::plan::CohortSeed::Fresh => {
                        match logins.login(&cell.kind, &machine.accounts) {
                            Ok(login) => {
                                fresh_logins.push(login.name().clone());
                                login
                            }
                            Err(error) => {
                                return Some((
                                    ResumeSkipReason::AccountUnavailable,
                                    error.to_string(),
                                ));
                            }
                        }
                    }
                };
                let override_ = match seed {
                    crate::harness::plan::CohortSeed::Resume(agent) => {
                        crate::harness::plan::effective_resume_isolation(
                            cell.launch.isolation,
                            agent.isolation,
                        )
                    }
                    crate::harness::plan::CohortSeed::Fresh => cell.launch.isolation,
                };
                unavailable(
                    &login,
                    crate::config::Isolation::resolve(
                        override_,
                        cell.isolation_default,
                        machine.agents.isolation,
                    ),
                    &|| match seed {
                        crate::harness::plan::CohortSeed::Resume(agent) => {
                            crate::config::definitions::hook_trust_fix(
                                &agent.kind,
                                agent.profile.as_deref(),
                                None,
                                logins.non_room_account(&login),
                                true,
                                Some((agent, "resume", None)),
                            )
                        }
                        crate::harness::plan::CohortSeed::Fresh => {
                            crate::config::definitions::hook_trust_fix(
                                &cell.kind,
                                cell.launch.profile.as_deref(),
                                None,
                                logins.non_room_account(&login),
                                true,
                                None,
                            )
                        }
                    },
                )
            });
        let Some((reason, message)) = problem else {
            planned.fresh_logins = fresh_logins;
            return true;
        };
        for agent in agents
            .iter()
            .filter(|agent| crate::harness::resume::planned_team_matches_agent(planned, agent))
        {
            team.refilled
                .remove(&(agent.kind.clone(), agent.agent_id.clone()));
            skipped.push((agent.clone(), reason.clone(), message.clone()));
        }
        false
    });
    flat_agents.retain(|agent| {
        if !resume_session_present(agent)
            || !agent.lane_path().map(Path::new).is_some_and(Path::is_dir)
        {
            return true;
        }
        let Ok(login) =
            crate::harness::resume::relaunch_login(agent, None, true, &machine.accounts)
        else {
            return true;
        };
        let (scope, own_profiles) =
            ProfileScope::for_launch(agent.profile_scope, agent.is_launched_child())
                .resolve_launch(agent.profile.as_deref(), profiles, subagent_profiles);
        let fallback = (scope == ProfileScope::Subagents).then_some(profiles);
        let seat_selection = selection.for_login(agent.kind.as_str(), Some(login.name()));
        let posture = crate::harness::resume::resolve_posture_under(
            crate::harness::resume::PostureRequest {
                record: agent.record.as_deref(),
                profile: agent.profile.as_deref(),
                kind: &agent.kind,
                stamped_mode: agent.mode,
                stamped_tier: agent.tier.as_deref(),
            },
            own_profiles,
            fallback,
            &seat_selection,
        );
        let isolation = crate::config::Isolation::resolve(
            crate::harness::plan::effective_resume_isolation(
                posture.launch.isolation,
                agent.isolation,
            ),
            posture.launch.isolation_default,
            machine.agents.isolation,
        );
        let Some((reason, message)) = unavailable(&login, isolation, &|| {
            crate::config::definitions::hook_trust_fix(
                &agent.kind,
                agent.profile.as_deref(),
                None,
                logins.non_room_account(&login),
                false,
                Some((agent, "resume", None)),
            )
        }) else {
            return true;
        };
        skipped.push((agent.clone(), reason, message));
        false
    });
    let team_panes = team
        .tabs
        .iter()
        .map(|planned| planned.cohort.seeds.len())
        .sum::<usize>();
    let runs = crate::harness::run::list(paths).unwrap_or_else(|error| {
        tracing::warn!(workspace = %paths.workspace_id, %error, "rebirth: could not list runs to carry");
        Vec::new()
    });
    // A workflow step's launch resumes with its run, so the workflow run takes it up again.
    let carried = |agent: &AgentState| {
        crate::harness::run::held_step_run(paths, &runs, agent)
            .inspect_err(|error| {
                tracing::warn!(workspace = %paths.workspace_id, agent_id = %agent.agent_id, %error, "rebirth: could not read a step's workflow run");
            })
            .ok()
            .flatten()
            .map(|run| crate::harness::plan::CarriedRun {
                run_id: run.run_id.clone(),
                cleanup: run.self_cleanup,
                result_file: run.result_file.clone(),
            })
    };
    for planned in &mut team.tabs {
        planned.leader_run = planned
            .cohort
            .seeds
            .iter()
            .enumerate()
            .find_map(|(index, seed)| match seed {
                crate::harness::plan::CohortSeed::Resume(agent) => {
                    carried(agent).map(|run| (index, run))
                }
                crate::harness::plan::CohortSeed::Fresh => None,
            });
    }
    let flat = plan_resume_detailed(
        &flat_agents,
        &projection.ended,
        crate::harness::resume::ResumeContext {
            in_place: false,
            project_root: Some(project_root),
            workspace_id: &paths.workspace_id,
            rimz_bin: &crate::proc::rimz_exe(),
            runtime,
            profiles,
            subagent_profiles,
            selection,
            max: machine.resume.max.saturating_sub(team_panes),
            accounts: &machine.accounts,
        },
        Path::is_dir,
        resume_session_present,
        carried,
    );
    let mut plan = RecoveryPlan::new(teams.clone(), team, flat);
    for (agent, reason, message) in skipped {
        plan.skip_agent(&agent, reason, message);
    }
    plan.sort_by_freshness();
    plan
}

type HoldUnloadedHook<'a> =
    &'a dyn Fn(&(AgentKind, AgentSessionId), &Path) -> Option<Result<Vec<String>>>;

fn materialize_recovery(
    store: Option<&Store>,
    paths: &StatePaths,
    session_name: &str,
    planned: RecoveryPlan,
    hold_unloaded: Option<HoldUnloadedHook<'_>>,
) -> (ResumePlan, Vec<RecoveryTabAgents>) {
    let MaterializedRecovery { resume, tab_agents } = match planned.materialize(
        session_name,
        RecoveryMaterializer::BestEffort {
            store,
            workspace_id: &paths.workspace_id,
            hold_unloaded,
        },
    ) {
        Ok(materialized) => materialized,
        Err(err) => {
            tracing::warn!(workspace = %paths.workspace_id, error = %err, "rebirth recovery materialization skipped");
            MaterializedRecovery {
                resume: ResumePlan::default(),
                tab_agents: Vec::new(),
            }
        }
    };
    (resume, tab_agents)
}

fn record_agents_ended(
    store: &Store,
    workspace_id: &WorkspaceId,
    session_name: &str,
    agents: &BTreeSet<(AgentKind, AgentSessionId)>,
    event_name: &str,
) -> BTreeSet<(AgentKind, AgentSessionId)> {
    let mut ended = BTreeSet::new();
    for (kind, agent_id) in agents {
        let observation = crate::agents::AgentLifecycleObservation::new(
            Some(agent_id.clone()),
            crate::agents::LifecycleSignal::Ended,
        );
        let event = crate::EventEnvelope::agent_lifecycle(
            workspace_id.clone(),
            session_name,
            kind.as_str(),
            event_name,
            &observation,
        );
        match store.append_event(&event) {
            Ok(_) => {
                ended.insert((kind.clone(), agent_id.clone()));
            }
            Err(err) => {
                tracing::warn!(workspace = %workspace_id, kind = %kind, agent_id = %agent_id, error = %err, "rebirth: could not stamp unrecovered agent ended");
            }
        }
    }
    ended
}

/// End `refilled` `rimz.seat-refilled` and take the ended keys out of the
/// pending record. Called once the tab or pane their replacement holds is open.
pub fn settle_refilled_seats(
    store: &Store,
    session_name: &str,
    refilled: &BTreeSet<(AgentKind, AgentSessionId)>,
) -> std::result::Result<(), RefillSettlementErr> {
    if refilled.is_empty() {
        return Ok(());
    }
    let ended = record_refilled_seats(store, &store.paths().workspace_id, session_name, refilled);
    pending_recovery::settle(store.paths(), &ended).map_err(RefillSettlementErr)
}

fn record_refilled_seats(
    store: &Store,
    workspace_id: &WorkspaceId,
    session_name: &str,
    agents: &BTreeSet<(AgentKind, AgentSessionId)>,
) -> BTreeSet<(AgentKind, AgentSessionId)> {
    let ended = record_agents_ended(
        store,
        workspace_id,
        session_name,
        agents,
        "rimz.seat-refilled",
    );
    if ended.is_empty() {
        return ended;
    }
    let sink = DiagSink::for_workspace(workspace_id.clone(), session_name.to_owned(), None);
    for (kind, agent_id) in &ended {
        sink.emit(DiagEvent::RecoverySeatRefilled {
            agent_kind: kind.clone(),
            agent_id: agent_id.clone(),
        });
    }
    ended
}

fn recovery_roster(
    paths: &StatePaths,
    agents: &[AgentState],
) -> BTreeSet<(AgentKind, AgentSessionId)> {
    let Some(roster) = live_roster::read(&paths.live_roster) else {
        tracing::debug!(path = %paths.live_roster.display(), "rebirth: live roster absent or unreadable");
        return BTreeSet::new();
    };
    let audited = agents
        .iter()
        .map(|agent| (agent.kind.clone(), agent.agent_id.clone()))
        .collect::<BTreeSet<_>>();
    let recoverable = roster
        .agents
        .intersection(&audited)
        .cloned()
        .collect::<BTreeSet<_>>();
    tracing::debug!(
        entries = roster.agents.len(),
        audited = recoverable.len(),
        "rebirth: live roster read"
    );
    recoverable
}

fn lost_agent_summaries(
    agents: &[AgentState],
    lost: &BTreeSet<(AgentKind, AgentSessionId)>,
) -> Vec<SessionDeathAgent> {
    lost.iter()
        .map(|(kind, agent_id)| SessionDeathAgent {
            kind: kind.clone(),
            agent_id: agent_id.clone(),
            name: find_agent(agents, kind, agent_id).and_then(|agent| agent.name.clone()),
        })
        .collect()
}

fn lost_agent_roster(
    agents: &[AgentState],
    lost: &BTreeSet<(AgentKind, AgentSessionId)>,
) -> Vec<AgentState> {
    agents
        .iter()
        .filter(|agent| lost.contains(&(agent.kind.clone(), agent.agent_id.clone())))
        .cloned()
        .collect()
}

fn append_session_death(
    store: &Store,
    workspace_id: &WorkspaceId,
    session_name: &str,
    marker: &LastDeathMarker,
) {
    let event = crate::EventEnvelope::session_death(
        workspace_id.clone(),
        session_name,
        marker.cause,
        marker.lost_agents.clone(),
    );
    if let Err(err) = store.append_event(&event) {
        tracing::warn!(workspace = %workspace_id, session = %session_name, error = %err, "session death event skipped");
    }
}

fn write_last_death_marker(paths: &StatePaths, marker: &LastDeathMarker) {
    if let Err(err) = crate::disk::atomic::write_temp_then_rename(&paths.last_death_marker, marker)
    {
        tracing::debug!(path = %paths.last_death_marker.display(), error = %err, "last death marker write skipped");
    }
}

/// Count panes a later settlement resumed in the incident that lost them.
fn count_later_recovery(paths: &StatePaths, recovered: usize) {
    let Some(mut death) = std::fs::read(&paths.last_death_marker)
        .ok()
        .and_then(|bytes| serde_json::from_slice::<LastDeathMarker>(&bytes).ok())
    else {
        return;
    };
    death.recovered = Some(death.recovered.unwrap_or(0) + recovered);
    write_last_death_marker(paths, &death);
}

/// Park the dead incarnation's roster in the pending-recovery record, where
/// its agents wait for a decision. Birth must succeed here before creating a
/// session whose producer can replace the roster.
pub(crate) fn park_roster(paths: &StatePaths) -> Result<()> {
    let roster = live_roster::read(&paths.live_roster)
        .map(|roster| roster.agents)
        .unwrap_or_default();
    if roster.is_empty() {
        return Ok(());
    }
    pending_recovery::park(paths, &roster).with_context(|| format!(
        "cannot park lost agents in {}; restore write access to the record and release any stuck workspace lock, then retry rimz start; the live roster is unchanged",
        paths.pending_recovery.display()
    ))
}

fn close_boundary(store: Option<&Store>, paths: &StatePaths, session_name: &str) {
    if let Some(store) = store {
        let event = crate::EventEnvelope::session_rebirth(paths.workspace_id.clone(), session_name);
        if let Err(err) = store.append_event(&event) {
            tracing::warn!(workspace = %paths.workspace_id, error = %err, "rebirth boundary skipped");
        }
    }
    match std::fs::remove_file(&paths.live_roster) {
        Ok(()) => {}
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => {}
        Err(err) => {
            tracing::debug!(path = %paths.live_roster.display(), error = %err, "live roster clear skipped")
        }
    }
}

/// Record a birth whose roster was parked before the session was created.
pub(crate) fn record_boundary(workspace_id: &WorkspaceId, session_name: &str) {
    let result = (|| -> Result<()> {
        let paths = StatePaths::for_workspace(workspace_id.clone())?;
        let runtime = RuntimePaths::for_workspace(workspace_id.clone())?;
        record_boundary_at(paths, runtime, workspace_id, session_name);
        Ok(())
    })();
    if let Err(err) = result {
        tracing::warn!(workspace = %workspace_id, error = %err, "rebirth boundary skipped");
    }
}

fn record_boundary_at(
    paths: StatePaths,
    runtime: RuntimePaths,
    workspace_id: &WorkspaceId,
    session_name: &str,
) {
    crate::harness::hibernate::clear_dead_unload_wake_pending(&runtime);
    if let Err(error) = crate::harness::hibernate::reconcile_at(&paths, workspace_id) {
        tracing::warn!(workspace = %workspace_id, %error, "rebirth hibernation reconcile skipped");
    }
    let Some(store) = Store::open_existing(paths.clone(), runtime) else {
        tracing::warn!(workspace = %workspace_id, "rebirth store unavailable");
        return;
    };
    if let Ok(projection) = store.runtime_projection(crate::RuntimeScope::Audit) {
        let roster = recovery_roster(&paths, &projection.agents);
        let agents = lost_agent_roster(&projection.agents, &roster);
        cancel_child_runs(&store, &paths, &agents, &roster);
        cancel_unresumed_step_runs(&store, &paths, &roster, true);
    }
    close_boundary(Some(&store), &paths, session_name);
}

fn archive_crash(
    paths: &StatePaths,
    cache: &CrashCacheSnapshot,
    roster: &[AgentState],
    at: Timestamp,
) -> Result<()> {
    let archive = paths.crashes_dir.join(archive_name(at));
    let mux_cache = archive.join("mux-cache");
    std::fs::create_dir_all(&mux_cache)
        .with_context(|| format!("creating crash archive {}", mux_cache.display()))?;
    write_cache_snapshot(cache, &mux_cache)?;
    crate::disk::atomic::write_temp_then_rename(&archive.join("roster.json"), &roster)
        .with_context(|| format!("writing crash roster {}", archive.display()))?;
    Ok(())
}

fn archive_name(at: Timestamp) -> String {
    at.strftime("%Y%m%dT%H%M%SZ").to_string()
}

fn cache_archive_relative(cache_root: &Path, source: &Path) -> PathBuf {
    if let Ok(relative) = source.strip_prefix(cache_root)
        && !relative.as_os_str().is_empty()
    {
        return relative.to_path_buf();
    }
    PathBuf::from(source.file_name().unwrap_or_else(|| OsStr::new("cache")))
}

fn capture_cache_sources(cache_root: &Path, sources: &[PathBuf]) -> CrashCacheSnapshot {
    let mut snapshot = CrashCacheSnapshot::default();
    for source in sources {
        if let Err(err) = capture_cache_path(
            source,
            &cache_archive_relative(cache_root, source),
            &mut snapshot.entries,
        )
        .with_context(|| format!("reading mux cache {}", source.display()))
        {
            snapshot.error = Some(format!("{err:#}"));
            break;
        }
    }
    snapshot
}

fn capture_cache_path(
    source: &Path,
    relative: &Path,
    entries: &mut Vec<CrashCacheEntry>,
) -> std::io::Result<()> {
    let meta = std::fs::symlink_metadata(source)?;
    if meta.file_type().is_symlink() {
        return Ok(());
    }
    if meta.is_dir() {
        entries.push(CrashCacheEntry::Directory(relative.to_path_buf()));
        for entry in std::fs::read_dir(source)? {
            let entry = entry?;
            capture_cache_path(&entry.path(), &relative.join(entry.file_name()), entries)?;
        }
    } else if meta.is_file() {
        entries.push(CrashCacheEntry::File {
            path: relative.to_path_buf(),
            bytes: std::fs::read(source)?,
        });
    }
    Ok(())
}

fn write_cache_snapshot(cache: &CrashCacheSnapshot, mux_cache: &Path) -> Result<()> {
    for entry in &cache.entries {
        match entry {
            CrashCacheEntry::Directory(path) => std::fs::create_dir_all(mux_cache.join(path))
                .with_context(|| format!("archiving mux cache {}", path.display()))?,
            CrashCacheEntry::File { path, bytes } => {
                let destination = mux_cache.join(path);
                if let Some(parent) = destination.parent() {
                    std::fs::create_dir_all(parent)?;
                }
                std::fs::write(&destination, bytes)
                    .with_context(|| format!("archiving mux cache {}", path.display()))?;
            }
        }
    }
    if let Some(error) = cache.error.as_deref() {
        anyhow::bail!("{error}");
    }
    Ok(())
}

#[cfg(target_os = "linux")]
fn boot_token() -> Option<String> {
    std::fs::read_to_string("/proc/sys/kernel/random/boot_id")
        .ok()
        .and_then(|id| tagged_boot_token("uuid", &id))
        .or_else(|| {
            std::fs::read_to_string("/proc/stat")
                .ok()
                .and_then(|stat| parse_proc_btime(&stat))
                .and_then(|btime| tagged_boot_token("btime", &btime))
        })
}

#[cfg(target_os = "macos")]
fn boot_token() -> Option<String> {
    sysctl_value("kern.bootsessionuuid")
        .and_then(|id| tagged_boot_token("uuid", &id))
        .or_else(|| {
            sysctl_value("kern.boottime")
                .and_then(|out| parse_kern_boottime(&out))
                .and_then(|btime| tagged_boot_token("btime", &btime))
        })
}

#[cfg(target_os = "macos")]
fn sysctl_value(name: &str) -> Option<String> {
    crate::child_process::command("sysctl")
        .args(["-n", name])
        .output()
        .ok()
        .filter(|output| output.status.success())
        .and_then(|output| String::from_utf8(output.stdout).ok())
}

#[cfg(not(any(target_os = "linux", target_os = "macos")))]
fn boot_token() -> Option<String> {
    None
}

fn tagged_boot_token(source: &str, value: &str) -> Option<String> {
    non_empty_trimmed(value).map(|value| format!("{source}:{value}"))
}

fn non_empty_trimmed(value: &str) -> Option<String> {
    let trimmed = value.trim();
    (!trimmed.is_empty()).then(|| trimmed.to_owned())
}

#[cfg_attr(not(target_os = "linux"), allow(dead_code))]
fn parse_proc_btime(stat: &str) -> Option<String> {
    stat.lines().find_map(|line| {
        let mut fields = line.split_whitespace();
        if fields.next()? != "btime" {
            return None;
        }
        let epoch = fields.next()?;
        if fields.next().is_some() || !epoch.chars().all(|ch| ch.is_ascii_digit()) {
            return None;
        }
        Some(epoch.to_owned())
    })
}

#[cfg_attr(not(target_os = "macos"), allow(dead_code))]
fn parse_kern_boottime(out: &str) -> Option<String> {
    out.split([',', '{', '}']).find_map(|part| {
        let (key, value) = part.split_once('=')?;
        if key.trim() != "sec" {
            return None;
        }
        let epoch = value.trim();
        if epoch.is_empty() || !epoch.chars().all(|ch| ch.is_ascii_digit()) {
            return None;
        }
        Some(epoch.to_owned())
    })
}

#[derive(serde::Deserialize, serde::Serialize)]
struct BootMarker {
    boot_id: String,
}

fn read_boot_marker(path: &Path) -> Option<String> {
    let bytes = std::fs::read(path).ok()?;
    let marker = serde_json::from_slice::<BootMarker>(&bytes).ok()?;
    non_empty_trimmed(&marker.boot_id)
}

fn write_boot_marker(path: &Path, boot_id: &str) {
    let marker = BootMarker {
        boot_id: boot_id.to_owned(),
    };
    if let Err(err) = crate::disk::atomic::write_temp_then_rename_cache(path, &marker) {
        tracing::debug!(path = %path.display(), error = %err, "boot marker write skipped");
    }
}

fn boot_changed(previous: Option<&str>, current: Option<&str>) -> bool {
    match (previous, current) {
        (Some(previous), Some(current)) => previous != current,
        (None, Some(_)) => true,
        (_, None) => false,
    }
}

#[cfg(test)]
mod tests;
