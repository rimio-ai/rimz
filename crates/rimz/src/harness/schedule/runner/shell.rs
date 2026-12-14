//! A shell fire: the gates in front of the lease, admission, its fire mark, overlap against the
//! task's live run in the checkout, then the run of the built-in script of its one command.

use super::*;

/// A shell fire: the run of its one command.
pub(super) struct Shell {
    pub(super) argv: Vec<String>,
}

impl Fire<'_> {
    /// A command fire starts the run of its one command, behind the ladder: deadline and
    /// memory, the admission lease, then overlap against the task's live run in the checkout.
    pub(super) fn prepare_shell(
        &mut self,
        shell: &mut Shell,
        before_launch: &mut dyn FnMut(&Path) -> Result<()>,
        start_command: &mut dyn FnMut(
            &super::super::shell_task::TaskCommand,
        ) -> Result<crate::ids::WorkflowRunId>,
        notify_disabled: &mut dyn FnMut(&str, &Path, u32),
    ) -> Result<TaskFirePlan> {
        if let Some(plan) = self.before_lease()? {
            return Ok(plan);
        }
        let timeout = self.entry.timeout.clone().with_context(|| {
            format!("loop task `{}` has a command without `timeout`", self.name)
        })?;
        if let Some(plan) = self.admit(before_launch)? {
            return Ok(plan);
        }
        let root = self.entry.resolved_root();
        let state = StatePaths::for_project_root(&root)?;
        // The run lock and the reconcile may have switched the trigger this fire serves; the
        // run's starter, whose evidence its command reads as `RIMZ_LOOP_TRIGGER`, names the one
        // served.
        let trigger = self.effect_prompt(String::new());
        let created_tree = match self.prepare_row_tree()? {
            RowTree::Ready { created } => created,
            RowTree::Refused(reason) => {
                return Ok(TaskFirePlan::Done(
                    self.record_gate(LoopRunResult::LaunchRefused, reason),
                ));
            }
        };
        // Before the fire opens its mark: a failed test leaves the checkout's mark as it is.
        let checkout = self.fire_dir();
        std::fs::metadata(&checkout)
            .with_context(|| format!("task checkout {}", checkout.display()))?;
        if !state.workspace_record.exists() {
            return Ok(TaskFirePlan::Done(self.record_gate(
                LoopRunResult::StartFailed,
                format!(
                    "no room at {}; run `rimz start` there first",
                    root.display()
                ),
            )));
        }
        let (fire, displaced) = self.open_fire(notify_disabled)?;
        #[cfg(feature = "testkit")]
        crate::testkit::rendezvous("RIMZ_TEST_LOOP_AFTER_OPEN_FIRE");
        let blocker = self.live_command_run(&state, &checkout);
        if !matches!(blocker, Ok(None)) {
            self.withdraw(&fire, displaced.clone());
        }
        if let Some(run) = blocker? {
            return self.prepare_overlap(&Blocker::Run(run));
        }
        if created_tree {
            self.stamp_row_tree(&fire);
        }
        let started = start_command(&super::super::shell_task::TaskCommand {
            state,
            checkout,
            command: format!("exec {}", super::super::command_line(&shell.argv)),
            timeout,
            starter: self.starter(&fire, &trigger),
        });
        match started {
            Ok(run) => self.launched(fire, Some(run), Timestamp::now()),
            Err(error) => {
                self.withdraw(&fire, displaced);
                Err(error)
            }
        }
    }

    /// A fire that published no run leaves the checkout's mark as it found it.
    fn withdraw(&self, fire: &FireId, displaced: Option<FireMark>) {
        if let Err(withdraw) = fires::withdraw(fire, displaced) {
            tracing::warn!(task = %self.name, %fire, error = %withdraw, "an unlaunched fire's mark stays open");
        }
    }

    /// The task's run in `checkout` that has not ended, which a new fire there overlaps.
    fn live_command_run(
        &self,
        state: &StatePaths,
        checkout: &Path,
    ) -> Result<Option<crate::ids::WorkflowRunId>> {
        Ok(crate::store::workflow_run::list(state)?
            .into_iter()
            .find(|run| {
                run.ended.is_none()
                    && run.parent_run.is_none()
                    && run.checkout == checkout
                    && run
                        .starter
                        .fire()
                        .is_some_and(|fire| fire.task() == self.task_id)
            })
            .map(|run| run.id))
    }
}
