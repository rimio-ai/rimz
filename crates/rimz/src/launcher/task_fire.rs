//! Layer-6 loop task fire entry: binds the workflow shell-task start and the strike-out notice
//! sender onto the harness schedule runner, collector, and dead-fire settler.

use std::path::Path;

use anyhow::Result;

use crate::harness::schedule::{
    run_log,
    runner::{TaskFire, TaskFirePlan},
};
use crate::sidebar::notify::{Notification, NotificationKind};

/// Prepare `fire` with the launcher's shell-task runner and strike-out notifier wired in.
pub fn prepare(
    fire: &mut TaskFire<'_>,
    before_launch: &mut dyn FnMut(&Path) -> Result<()>,
) -> Result<TaskFirePlan> {
    fire.prepare(
        before_launch,
        &mut super::workflow_start::start_task_command,
        &mut notify_loop_disabled,
    )
}

/// Collect every finished run of `task` in `root` that still owes its loop report, sending the
/// strike-out notice if a report disables the task.
pub fn collect_task_runs(root: &Path, task: &str) -> bool {
    run_log::collect_task_runs(root, task, &mut notify_loop_disabled)
}

/// Settle every dead open fire mark of the room at `root`, sending the strike-out notice if a
/// settled fire disables its task.
pub fn settle_open_fires(root: &Path) -> usize {
    run_log::settle_open_fires(root, &mut notify_loop_disabled)
}

/// The strike-out notice: run the `loop_disabled` notification handlers, then broadcast the same
/// text as a sidebar toast to the room at `root`. Both are best-effort.
pub fn notify_loop_disabled(name: &str, root: &Path, count: u32) {
    let notification = Notification {
        agents: Vec::new(),
        notification_kind: NotificationKind::LoopDisabled,
        title: format!("RimZ: loop {name} disabled"),
        body: format!(
            "{count} consecutive failed fires; inspect with `rimz loop show {name}`, enable with `rimz loop enable {name}`"
        ),
        unread_count: None,
    };
    let prefs = crate::config::MachineConfig::load_lenient()
        .notifications
        .clone();
    crate::sidebar::notify::spawn_notify_handlers(&prefs, &notification);
    let runtime = match crate::RuntimePaths::for_project_root(root) {
        Ok(runtime) => runtime,
        Err(err) => {
            tracing::debug!(root = %root.display(), error = %err, "notice runtime unavailable");
            return;
        }
    };
    let notification_kind = notification.kind_env().to_owned();
    if let Err(err) = crate::wakeup::broadcast(
        &runtime,
        None,
        crate::wakeup::events::SidebarEvent::Notify {
            title: notification.title,
            body: notification.body,
            panes: Vec::new(),
            recheck_unread: false,
            notification_kind: Some(notification_kind),
        },
    ) {
        tracing::debug!(root = %root.display(), error = %err, "notice broadcast failed");
    }
}
