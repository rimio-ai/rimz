use std::path::Path;
use std::time::{Duration, Instant};

use anyhow::{Context, Result, bail};

use crate::agents::AgentState;
use crate::agents::state::RestartOrder;
use crate::harness::ancestry::LaunchFocus;
use crate::harness::hibernate::{
    WakeCause, hold_request, order_restart, ran_without_report, read_rest_and_wake, wake_pane,
};
use crate::harness::launch::{ExecAction, hibernate_hold_argv};
use crate::harness::resume::ResumePosture;
use crate::ids::PaneId;
use crate::store::hibernate::{Entry, Stage};
use crate::store::writer::{AgentLaunchRequest, AgentLaunchScope};
use crate::{ResolvedWorkspace, Store};

use super::swap;

const OLD_HOLD_WAKES_WITHIN: Duration = Duration::from_secs(3);
const UNPROVED_START_SETTLES: Duration = Duration::from_secs(1);
const AWAIT_POLL: Duration = Duration::from_millis(50);
const PRE_RESTART_DRAIN_WAIT: Duration = Duration::from_millis(500);

pub struct Restart<'a> {
    pub workspace: &'a ResolvedWorkspace,
    pub store: &'a Store,
    pub agent: &'a AgentState,
    pub agents: &'a [AgentState],
    pub pane: &'a PaneId,
    pub cwd: &'a Path,
    pub posture: &'a ResumePosture,
    pub request: &'a AgentLaunchRequest,
    pub focus: LaunchFocus,
}

#[derive(Debug)]
pub enum RestartOutcome {
    Started,
    Unreported { pane: PaneId },
    Refused(Box<Entry>),
}

impl Restart<'_> {
    pub fn carry_out(
        &self,
        order: &RestartOrder,
        report: &mut dyn FnMut(String),
    ) -> Result<RestartOutcome> {
        self.refuse_open_swap()?;
        let mut order = order.clone();
        let pane = self.order(&mut order, report)?;
        if let Some(outcome) = self.wait(&mut order, &pane)? {
            return Ok(outcome);
        }
        let pane = self.replace_unwrapped(&order, report)?;
        self.wait(&mut order, &pane)?.with_context(|| {
            format!(
                "the wake of {} in pane {pane} did not carry the restart out",
                swap::handle(self.agent)
            )
        })
    }

    fn refuse_open_swap(&self) -> Result<()> {
        let now = jiff::Timestamp::now();
        let open = self.store.audit_rows()?.iter().any(|row| {
            row.launch_key() == self.agent.launch_key()
                && row.epoch > self.agent.epoch
                && !row.stands()
                && !row.session_over()
                && now.duration_since(row.last_seen).unsigned_abs()
                    < crate::store::writer::SWAP_RESERVATION_OPEN
        });
        if open {
            bail!(
                "restart refused: {} already has a restart or molt starting; wait until it \
                 registers or fails, then retry",
                swap::handle(self.agent)
            );
        }
        Ok(())
    }

    fn drain_ingress(&self) {
        if !crate::config::Isolation::process_in_mount_view() {
            let _ = crate::hook_drain::drain_through(self.store, 0, None, PRE_RESTART_DRAIN_WAIT);
        }
    }

    fn order(&self, order: &mut RestartOrder, report: &mut dyn FnMut(String)) -> Result<PaneId> {
        if self.focus.takes_focus() {
            crate::mux::focus_anchor::execute_action(
                crate::mux::backend_for(self.pane.mux()).as_ref(),
                self.store.runtime_paths(),
                &self.workspace.session_name,
                self.pane.clone(),
            )
            .context("focusing the agent pane for restart")?;
        }
        self.drain_ingress();
        if !order_restart(self.store, self.agent, self.pane, order)? {
            order.ordered_at = jiff::Timestamp::now();
            return self.replace_unwrapped(order, report);
        }
        if let Err(err) = crate::harness::schedule::arm::release_replaced_session(
            &self.workspace.project_root,
            &self.agent.kind,
            &self.agent.agent_id,
            false,
        ) {
            report(format!(
                "warning: the agent's idle stop was not withdrawn: {err}"
            ));
        }
        settle_peer(self.store, self.agent, report);
        Ok(self.pane.clone())
    }

    fn replace_unwrapped(
        &self,
        order: &RestartOrder,
        report: &mut dyn FnMut(String),
    ) -> Result<PaneId> {
        let run = order
            .run
            .as_ref()
            .map(|run| crate::harness::run::load(self.store.paths(), run))
            .transpose()?;
        let batch = swap::reserve_swap(
            self.store,
            self.agent,
            self.request,
            AgentLaunchScope {
                session_name: self.workspace.session_name.clone(),
                cwd: self.cwd.to_path_buf(),
                branch: None,
                description: None,
            },
            "restart",
        )?;
        let identity = batch.single_identity()?;
        let epoch = identity.launch.epoch.unwrap_or(0);
        let mut hold = hold_request(
            self.workspace.workspace_id.clone(),
            &self.workspace.session_name,
            &self.workspace.project_root,
            self.agent,
            self.cwd.to_path_buf(),
        );
        if self.agent.agent_id.is_provisional() {
            hold.agent_id = identity.agent_id.clone();
        }
        hold.epoch = Some(epoch);
        hold.restart = Some(order.clone());
        let argv = hibernate_hold_argv(&crate::proc::rimz_exe(), self.store.runtime_paths(), &hold);
        let invocation = swap::relaunch_request(
            self.agent,
            self.posture,
            ExecAction::Launch {
                prompt: None,
                extra_args: Vec::new(),
            },
            None,
            Some(identity),
        );
        let backend = crate::mux::backend_for(self.pane.mux());
        if let Some(warning) = swap::replace(
            self.workspace,
            self.store,
            backend.as_ref(),
            self.agent,
            self.pane,
            &invocation,
            argv,
            &batch,
            identity,
            self.agents,
            self.cwd,
            self.focus,
            run.as_ref(),
            "restart",
        )? {
            report(warning);
        }
        let pane = self
            .store
            .audit_rows()?
            .iter()
            .filter(|row| row.launch_key() == self.agent.launch_key() && row.epoch >= epoch)
            .find_map(|row| row.pane.as_ref())
            .map(|pane| pane.pane_id.clone())
            .context("the replacement pane is not recorded")?;
        settle_peer(self.store, self.agent, report);
        swap::finish_replacement(
            self.workspace,
            self.store,
            backend.as_ref(),
            self.agent,
            self.pane,
            report,
        );
        Ok(pane)
    }

    fn wait(&self, order: &mut RestartOrder, pane: &PaneId) -> Result<Option<RestartOutcome>> {
        let runtime = self.store.runtime_paths();
        let kind = &self.agent.kind;
        let started = Instant::now();
        let mut resting: Option<Instant> = None;
        let mut waking: Option<Instant> = None;
        let mut unproved: Option<Instant> = None;
        let mut given_again = false;
        let mut give_again = |order: &mut RestartOrder| -> Result<bool> {
            if std::mem::replace(&mut given_again, true) {
                return Ok(false);
            }
            self.drain_ingress();
            Ok(order_restart(self.store, self.agent, pane, order)?)
        };
        loop {
            let (entries, pending) = read_rest_and_wake(self.store.paths(), runtime, pane);
            let entry = entries
                .into_iter()
                .find(|entry| entry.pane_id == *pane && entry.kind == *kind);
            if let Some(entry) = entry {
                waking = None;
                unproved = Some(Instant::now());
                let ours = entry
                    .restart
                    .as_ref()
                    .filter(|standing| standing.ordered_at == order.ordered_at);
                match (entry.stage, ours) {
                    (_, Some(standing)) if standing.tried => {
                        return Ok(Some(RestartOutcome::Refused(Box::new(entry))));
                    }
                    (Stage::Hibernating, None) if entry.restart.is_some() => bail!(
                        "the restart of {} was replaced while it was under way; run it again",
                        swap::handle(self.agent)
                    ),
                    (Stage::Hibernating, None) => {
                        if !give_again(order)? {
                            return Ok(None);
                        }
                    }
                    (Stage::Hibernating, Some(_)) => {
                        let since = *resting.get_or_insert_with(Instant::now);
                        if since.elapsed() >= OLD_HOLD_WAKES_WITHIN {
                            resting = None;
                            let _ = wake_pane(self.store, pane, WakeCause::Restart)?;
                        }
                    }
                    (Stage::Stopping, _) => {}
                }
                if started.elapsed() >= crate::harness::hibernate::stop_wait_timeout() * 2 {
                    bail!(
                        "{} is still stopping in pane {pane}; the restart goes on once it has \
                         stopped",
                        swap::handle(self.agent)
                    );
                }
                std::thread::sleep(AWAIT_POLL);
                continue;
            }
            let since = *waking.get_or_insert_with(Instant::now);
            if let Some(pending) = pending {
                unproved = pending.stamped_at.is_none().then(Instant::now);
                if pending.wrapper_pid.is_some_and(|pid| {
                    crate::proc::process_liveness(pid, pending.wrapper_start.as_deref())
                        == crate::proc::ProcessLiveness::Dead
                }) {
                    bail!(
                        "{} ended while its provider was starting in pane {pane}",
                        swap::handle(self.agent)
                    );
                }
                let carried = pending
                    .restart
                    .as_ref()
                    .is_some_and(|standing| standing.ordered_at == order.ordered_at);
                if pending.stamped_at.is_some() && !carried {
                    if !give_again(order)? {
                        return Ok(None);
                    }
                    continue;
                }
                if pending
                    .stamped_at
                    .is_some_and(|since| ran_without_report(kind, since, jiff::Timestamp::now()))
                {
                    return Ok(Some(RestartOutcome::Started));
                }
            } else {
                if crate::agents::state::agent_end(
                    self.store.audit_rows()?.iter(),
                    kind,
                    self.agent.launch_key(),
                ) == crate::agents::state::AgentEnd::Ended
                    && !crate::harness::hibernate::wrapper_control_socket_live(runtime, pane)
                {
                    bail!(
                        "{} ended while its provider was starting in pane {pane}",
                        swap::handle(self.agent)
                    );
                }
                if unproved.is_none_or(|at| at.elapsed() >= UNPROVED_START_SETTLES) {
                    return Ok(Some(RestartOutcome::Started));
                }
            }
            if since.elapsed() >= swap::swap_bind_wait() {
                return Ok(Some(RestartOutcome::Unreported { pane: pane.clone() }));
            }
            std::thread::sleep(AWAIT_POLL);
        }
    }
}

fn settle_peer(store: &Store, agent: &AgentState, report: &mut dyn FnMut(String)) {
    match crate::harness::run::fail_peer_turn(store, agent, "peer restarted") {
        Ok(Some(_)) => {
            if let Some((_, launcher)) = crate::harness::fleet::report_recipient(agent) {
                crate::harness::orphan_sweep::spawn_digest_helper(
                    store.runtime_paths(),
                    launcher.clone(),
                );
            }
        }
        Ok(None) => {}
        Err(err) => report(format!(
            "warning: could not settle the peer's open turn before restart: {err:#}"
        )),
    }
}

#[cfg(test)]
mod tests;
