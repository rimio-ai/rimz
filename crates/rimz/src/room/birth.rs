//! Room birth, health recovery, and reset transitions.
//!
//! A birth step whose failure leaves state every reader still accepts, such as the team-notes
//! layout migration, warns and continues; it never refuses birth.

use std::path::PathBuf;
use std::time::{Duration, Instant};

use anyhow::{Context, Result, bail};

use crate::config::Isolation;
use crate::disk::lock::{RoomLock, WorkspaceLock};
use crate::harness::rebirth::{RebirthDisposition, RebirthPlan};
use crate::harness::resume::ResumePlan;
use crate::ids::MuxName;
use crate::mux::{BackgroundViewLaunch, DaemonView, MuxBackend, SessionHealth, SidebarPaneOptions};
use crate::proc::ProcInfo;
use crate::{RuntimePaths, StatePaths, Store};

use super::{RoomBirthSource, RoomContext};

fn birth_session_name(
    recorded: &str,
    dir_name: &str,
    sessions: crate::mux::Result<Vec<String>>,
) -> (String, bool) {
    match sessions {
        Ok(live) if live.iter().any(|name| name == recorded) => (recorded.to_owned(), true),
        Ok(live) => (
            dir_name.to_owned(),
            live.iter().any(|name| name == dir_name),
        ),
        Err(err) => {
            tracing::debug!(session = recorded, error = %err, "could not prove session is absent before birth; using non-destructive sidebar split");
            (recorded.to_owned(), true)
        }
    }
}

fn clear_birth_publications(runtime: &crate::RuntimePaths, pre_existed: bool) -> Result<()> {
    if pre_existed {
        return Ok(());
    }
    let path = runtime.pane_frame_path();
    if let Err(err) = std::fs::remove_file(&path)
        && err.kind() != std::io::ErrorKind::NotFound
    {
        return Err(err)
            .with_context(|| format!("clearing previous room publication {}", path.display()));
    }
    Ok(())
}

/// Selected normal-room recovery state from the CLI's two-phase inspection.
pub enum NormalRebirth {
    /// Existing healthy room: preserve its durable incarnation.
    Live,
    /// Inspection failed best-effort; record a fresh boundary after session ensure.
    Fresh,
    /// Inspected recovery plan plus the user's selected disposition.
    Selected {
        plan: Box<RebirthPlan>,
        disposition: RebirthDisposition,
    },
}

/// What an attended caller permits when health recovery reports a stuck room.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum AttendedRecovery {
    Reset,
    RequireExplicitReset,
}

/// Two real room birth policies.
pub enum RoomBirth {
    Normal {
        cwd: PathBuf,
        rebirth: NormalRebirth,
        /// Health already proved for a session that was live before birth.
        preflight_health: Option<SessionHealth>,
        /// Request the configured background view using this birth's readiness.
        background_view: bool,
        refresh_ms: Option<u16>,
        recovery: AttendedRecovery,
    },
    Supervised {
        cwd: PathBuf,
        recovery: AttendedRecovery,
    },
}

/// Reset details returned for CLI presentation.
#[derive(Debug)]
pub struct RoomResetReport {
    pub teardown: crate::room::teardown::TeardownReport,
    /// Processes a hard reset ended because they still ran inside one of the
    /// room's scoped views.
    pub view_processes_ended: Vec<u32>,
    pub records: crate::store::writer::ResetRecordsOutcome,
}

/// Health retry failed after an attended reset already changed room state.
#[derive(Debug, thiserror::Error)]
#[error("{message}")]
pub struct ResetRecoveryError {
    pub report: RoomResetReport,
    message: String,
}

/// Birth results rendered by the command boundary.
#[derive(Default)]
pub struct BirthOutcome {
    pub resume: ResumePlan,
    pub reset: Option<RoomResetReport>,
    pub skipped: Vec<crate::workspace::record::SkippedSetting>,
}

/// Room admission retained across startup prompts and consumed by birth.
pub struct BirthAdmission {
    session_name: String,
    pre_existed: bool,
    claim: Option<RoomLock>,
    recovery_lock: Option<WorkspaceLock>,
}

impl BirthAdmission {
    pub(super) fn pre_existed(&self) -> bool {
        self.pre_existed
    }
}

/// Admit before hook detection and every startup prompt but one, without constructing a room
/// context. The exception is the multiplexer question a first attended `rimz start` asks: it
/// runs before admission, since its answer picks the backend that admits the birth.
pub fn admit_birth(source: RoomBirthSource<'_>, mux: MuxName) -> Result<BirthAdmission> {
    let (project_root, session_name) = match source {
        RoomBirthSource::Resolved(workspace) => (&workspace.project_root, &workspace.session_name),
        RoomBirthSource::Recorded(record) => (&record.project_root, &record.session_name),
    };
    let state =
        StatePaths::for_project_root(project_root).context("preparing adapter store paths")?;
    let runtime = RuntimePaths::for_state(&state).context("preparing adapter runtime paths")?;
    runtime
        .ensure_runtime_dirs()
        .context("preparing adapter runtime directories")?;
    let backend = crate::mux::backend_for(mux);
    claim_birth(backend.as_ref(), session_name, &runtime)
}

fn claim_birth(
    backend: &dyn MuxBackend,
    recorded: &str,
    runtime: &RuntimePaths,
) -> Result<BirthAdmission> {
    let sessions = backend.list_sessions();
    let list_succeeded = sessions.is_ok();
    let (session_name, pre_existed) =
        birth_session_name(recorded, runtime.dir_name.as_str(), sessions);
    let mut recovery_lock = None;
    let claim = if !list_succeeded
        || (pre_existed && super::session::has_sidebar(runtime, backend.name(), &session_name))
    {
        None
    } else if pre_existed {
        recovery_lock = Some(WorkspaceLock::acquire(&runtime.lock_path("recovery.lock"))?);
        super::session::claim_listed_room(
            runtime,
            backend.name(),
            &session_name,
            Duration::from_secs(2),
        )?
    } else {
        Some(super::session::claim_room(
            runtime,
            recorded,
            Duration::from_secs(2),
        )?)
    };
    Ok(BirthAdmission {
        session_name,
        pre_existed,
        claim,
        recovery_lock,
    })
}

impl RoomContext {
    fn claim_birth(&self) -> Result<BirthAdmission> {
        claim_birth(
            self.backend.as_ref(),
            &self.workspace.session_name,
            &self.runtime,
        )
    }

    /// Execute shared room birth ordering for a normal or supervised caller.
    pub fn birth(&mut self, birth: RoomBirth) -> Result<BirthOutcome> {
        let (cwd, refresh_ms, rebirth, preflight_health, background_view, recovery, supervised) =
            match birth {
                RoomBirth::Normal {
                    cwd,
                    rebirth,
                    preflight_health,
                    background_view,
                    refresh_ms,
                    recovery,
                } => (
                    cwd,
                    refresh_ms,
                    Some(rebirth),
                    preflight_health,
                    background_view,
                    recovery,
                    false,
                ),
                RoomBirth::Supervised { cwd, recovery } => {
                    (cwd, None, None, None, false, recovery, true)
                }
            };
        let BirthAdmission {
            session_name,
            pre_existed,
            mut claim,
            recovery_lock,
        } = match self.birth_admission.take() {
            Some(admission) if admission.claim.is_some() => admission,
            // A claimless admission trusted a live sidebar that may have died
            // during the startup prompts, so it is decided again here; its
            // recovery lock is released first, since the new decision takes it.
            stale => {
                drop(stale);
                self.claim_birth()?
            }
        };
        let renamed = session_name != self.workspace.session_name;
        self.workspace.session_name = session_name;
        if matches!(self.birth_owner, super::BirthOwner::Claim) {
            self.claim_owner(pre_existed)?;
            self.birth_owner = super::BirthOwner::Preserve;
        }
        if let Some(logins) = &self.birth_logins {
            self.pin_room_logins(logins)?;
        }
        if self.saves_terminal_path {
            self.record_terminal_path()?;
        }
        if !pre_existed {
            if Isolation::process_in_mount_view() {
                bail!("this pane runs inside a RimZ mount view; start the room from a host shell");
            }
            // Every team-notes reader accepts the legacy layout, so a failed move
            // costs only the dated path and must not keep the room from opening.
            let paths = StatePaths::for_project_root(&self.workspace.project_root)
                .context("preparing team notes paths for birth")?;
            if let Err(error) = crate::harness::team_notes::migrate(&paths) {
                tracing::warn!(
                    workspace = %self.workspace.workspace_id,
                    %error,
                    "team notes stay in the legacy layout",
                );
            }
            crate::sidebar::purge_rebirth_heartbeats(&self.runtime);
            if let Err(err) = crate::mux::width_target::clear(&self.runtime) {
                tracing::debug!(
                    workspace = %self.workspace.workspace_id,
                    error = %err,
                    "clearing room-runtime sidebar width target failed",
                );
            }
            if let Err(err) = crate::sidebar::body_filter::write(&self.runtime, &Default::default())
            {
                tracing::debug!(
                    workspace = %self.workspace.workspace_id,
                    error = %err,
                    "clearing room-runtime sidebar body filter failed",
                );
            }
        }
        clear_birth_publications(&self.runtime, pre_existed)?;
        let hibernation = crate::harness::hibernate::admit(&self.machine_config.agents.hibernate)
            .map_err(crate::blocker::Blocker::from)?;
        self.publish_hibernation_admission(&hibernation)?;

        let judgment = (!supervised || !pre_existed)
            .then(|| {
                super::judgment::judge(
                    &self.machine_config,
                    &self.workspace,
                    self.backend.name(),
                    &hibernation,
                    pre_existed,
                    (!pre_existed).then(|| self.birth_agent_shell()).flatten(),
                )
            })
            .transpose()?;
        if !pre_existed && let Some(judgment) = &judgment {
            self.record_birth_settings(judgment.remote_control_off.clone())?;
        }

        #[cfg(unix)]
        {
            let home = crate::disk::paths::rimz_home();
            let link = home.join("run");
            let target = crate::disk::paths::runtime_rimz_root();
            // A link left by another runtime root (an SSH login without
            // XDG_RUNTIME_DIR) is repointed; anything but a link stays put.
            let linked =
                std::fs::create_dir_all(&home).and_then(|()| match std::fs::read_link(&link) {
                    Ok(current) if current == target => Ok(()),
                    Ok(_) => std::fs::remove_file(&link)
                        .and_then(|()| std::os::unix::fs::symlink(&target, &link)),
                    Err(_) => std::os::unix::fs::symlink(&target, &link),
                });
            if let Err(err) = linked
                && err.kind() != std::io::ErrorKind::AlreadyExists
            {
                tracing::debug!(error = %err, "creating home runtime link failed");
            }
        }
        if renamed {
            let paths = StatePaths::for_project_root(&self.workspace.project_root)
                .context("preparing store paths for birth")?;
            Store::open(paths, self.runtime.clone())
                .context("opening store for birth")?
                .record_workspace(&self.workspace)
                .context("recording the born session name")?;
        }
        if matches!(
            rebirth,
            Some(NormalRebirth::Fresh | NormalRebirth::Selected { .. })
        ) || (supervised && !pre_existed)
        {
            let paths = StatePaths::for_workspace(self.workspace.workspace_id.clone())?;
            crate::harness::rebirth::park_roster(&paths)?;
        }
        // Resumed agents stay pending until confirmation; the lock keeps an
        // attended start on the now-live room from settling them a second time.
        let _recovery = match recovery_lock {
            Some(lock) => Some(lock),
            None if claim.is_some() || matches!(rebirth, Some(NormalRebirth::Selected { .. })) => {
                Some(WorkspaceLock::acquire(
                    &self.runtime.lock_path("recovery.lock"),
                )?)
            }
            None => None,
        };
        self.backend.ensure_session(&self.session_options(&cwd))?;
        if let Some(claim) = &mut claim {
            claim.share()?;
        }
        if supervised && pre_existed {
            self.detected_size = None;
        }

        let background = judgment
            .as_ref()
            .filter(|_| background_view)
            .map(|judgment| self.background_views(&judgment.readiness, refresh_ms));

        let seeded = match rebirth {
            Some(rebirth) => match rebirth {
                NormalRebirth::Live => None,
                NormalRebirth::Fresh => {
                    crate::harness::rebirth::record_boundary(
                        &self.workspace.workspace_id,
                        &self.workspace.session_name,
                    );
                    None
                }
                NormalRebirth::Selected { plan, disposition } => {
                    Some((*plan).settle(disposition, &self.workspace.session_name))
                }
            },
            None => {
                if !pre_existed {
                    crate::harness::rebirth::record_boundary(
                        &self.workspace.workspace_id,
                        &self.workspace.session_name,
                    );
                }
                None
            }
        };

        let resume_tabs = seeded
            .iter()
            .flat_map(|seeded| seeded.tabs())
            .cloned()
            .collect();
        let sidebar = self.sidebar_options_with_resume(&cwd, resume_tabs, refresh_ms);

        self.register_room_keys();

        let background_views: &[DaemonView] = background
            .as_ref()
            .map_or(&[], |(views, _)| views.as_slice());
        let mut birth_sidebar = sidebar.clone();
        birth_sidebar.pristine_birth = !pre_existed;
        let sidebar_launch = crate::sidebar::launch_sidebar_if_needed(
            self.backend.as_ref(),
            &self.runtime,
            &birth_sidebar,
            background_views,
        );

        if let Some((views, bg_sidebar)) = &background {
            self.launch_background_views(views, bg_sidebar, pre_existed);
        }

        let health = self.ensure_healthy(&sidebar, background_views, recovery, preflight_health);
        // Every seeding site has run by now, on a failed health gate too, so
        // the session itself says which resume tabs opened.
        let resume = seeded
            .map(|seeded| {
                let mut outcomes = self
                    .backend
                    .confirm_resume_tabs(&self.workspace.session_name, seeded.tabs())
                    .into_iter();
                seeded.confirm(|_, _| {
                    outcomes
                        .next()
                        .unwrap_or(Err(crate::mux::ResumeTabUnconfirmed::Absent))
                })
            })
            .unwrap_or_default();
        let reset = health?;
        let skipped = if let Some(judgment) = judgment {
            let paths = StatePaths::for_project_root(&self.workspace.project_root)?;
            Store::open(paths, self.runtime.clone())?
                .set_skipped_settings(&self.workspace, judgment.skipped.clone())?;
            judgment.skipped
        } else {
            Vec::new()
        };
        self.publish_hibernation_admission(&hibernation)?;
        self.load_presence();
        // Health recovery can rebirth the session; only its own heartbeat
        // proves the final sidebar's supervisor has taken the room hold. The
        // bound starts here, after that rebirth's sidebar launch.
        if claim.is_some() && sidebar_launch != crate::sidebar::SidebarLaunchOutcome::Failed {
            let sidebar_deadline = Instant::now() + Duration::from_secs(6);
            while !super::session::has_sidebar(
                &self.runtime,
                self.backend.name(),
                &self.workspace.session_name,
            ) {
                if Instant::now() >= sidebar_deadline {
                    tracing::warn!(
                        session = %self.workspace.session_name,
                        "sidebar heartbeat did not arrive before birth handoff deadline; continuing",
                    );
                    break;
                }
                std::thread::sleep(Duration::from_millis(25));
            }
        }
        Ok(BirthOutcome {
            resume,
            reset,
            skipped,
        })
    }

    fn publish_hibernation_admission(
        &self,
        admission: &crate::harness::hibernate::Admission,
    ) -> Result<()> {
        admission.publish(&self.runtime)?;
        Ok(())
    }

    fn launch_background_views(
        &self,
        views: &[DaemonView],
        sidebar: &SidebarPaneOptions,
        pre_existed: bool,
    ) {
        match StatePaths::for_project_root(&self.workspace.project_root) {
            Ok(state) => match crate::agents::room_account(
                &state.workspace_record,
                &self.machine_config,
                &crate::ids::AgentKind::new_unchecked("codex"),
            )
            .map(|login| login.env(&crate::agents::ambient_env()))
            {
                Ok(login_env) => crate::agents::runtime_control::ensure(
                    "codex",
                    crate::remote_control::room_config_at(
                        &self.machine_config.remote_control,
                        &state.workspace_record,
                    )
                    .enabled_for("codex"),
                    &login_env,
                ),
                Err(err) => {
                    tracing::warn!(workspace = %self.workspace.workspace_id, error = %err, "Codex daemon account unavailable; skipping ensure")
                }
            },
            Err(err) => {
                tracing::warn!(workspace = %self.workspace.workspace_id, error = %err, "Codex daemon state paths unavailable; skipping ensure")
            }
        }
        for view in views {
            let Some(result) = crate::daemon_view::open_background_view_for_birth(
                self.backend.as_ref(),
                sidebar,
                view,
            ) else {
                continue;
            };
            match result {
                Ok(BackgroundViewLaunch::Launched) => tracing::info!(
                    session = %self.workspace.session_name,
                    view = %view.name,
                    "launched background view",
                ),
                Ok(BackgroundViewLaunch::AlreadyRunning) => {
                    tracing::debug!(
                        session = %self.workspace.session_name,
                        view = %view.name,
                        "background view already present; repairing missing managed panes",
                    );
                    crate::daemon_view::repair_daemon_view(self.backend.as_ref(), sidebar, view);
                }
                Ok(BackgroundViewLaunch::Deferred) => tracing::debug!(
                    session = %self.workspace.session_name,
                    view = %view.name,
                    "background view deferred; no attached client",
                ),
                Err(crate::mux::MuxErr::SessionNotFound { session }) => tracing::debug!(
                    session = %session,
                    view = %view.name,
                    "background view deferred; session not addressable yet (pre-attach gate will rebirth it)",
                ),
                Err(err) => tracing::warn!(
                    session = %self.workspace.session_name,
                    view = %view.name,
                    error = %err,
                    "background view launch failed; continuing without it",
                ),
            }
        }
        if pre_existed
            && !views
                .iter()
                .any(|view| view.name == crate::pane::DAEMONS_VIEW_NAME)
        {
            crate::daemon_view::repair_daemon_view(
                self.backend.as_ref(),
                sidebar,
                &crate::daemon_view::empty_daemons_view(),
            );
        }
    }

    fn ensure_healthy(
        &self,
        sidebar: &SidebarPaneOptions,
        background_views: &[DaemonView],
        recovery: AttendedRecovery,
        preflight_health: Option<SessionHealth>,
    ) -> Result<Option<RoomResetReport>> {
        let health = match preflight_health {
            Some(health) => health,
            None => self.clean_session(sidebar, background_views)?,
        };
        match health {
            SessionHealth::Healthy | SessionHealth::Reborn => return Ok(None),
            SessionHealth::Unresponsive => {
                return Err(super::unresponsive_error(
                    &self.workspace.session_name,
                    super::SessionOwnership::Managed,
                ));
            }
            SessionHealth::Stuck => {}
        }
        if recovery == AttendedRecovery::RequireExplicitReset {
            anyhow::bail!(
                "The '{}' Zellij room is stuck or cannot be inspected safely enough to self-heal \
                 without a destructive reset.\n\
                 No terminal is available to confirm one. Run `rimz reset` to rebuild it cleanly.",
                self.workspace.session_name,
            );
        }
        // A recovery reset rebuilds the room this birth already froze accounts
        // for; unlike `rimz reset`, it must not unfreeze them.
        let reset = self.reset_with(false, Store::reset_records_keeping_logins)?;
        match self.clean_session(sidebar, background_views) {
            Ok(SessionHealth::Healthy | SessionHealth::Reborn) => Ok(Some(reset)),
            Ok(SessionHealth::Stuck | SessionHealth::Unresponsive) => Err(ResetRecoveryError {
                report: reset,
                message: "the room is still stuck after a reset; inspect with `rimz doctor`"
                    .to_owned(),
            }
            .into()),
            Err(err) => Err(ResetRecoveryError {
                report: reset,
                message: err.to_string(),
            }
            .into()),
        }
    }

    fn clean_session(
        &self,
        options: &SidebarPaneOptions,
        background_views: &[DaemonView],
    ) -> Result<SessionHealth> {
        match self.backend.ensure_clean_session(options, background_views) {
            Ok(health) => Ok(health),
            Err(
                err @ (crate::mux::MuxErr::SocketPathTooLong { .. }
                | crate::mux::MuxErr::SocketPathReportedTooLong { .. }
                | crate::mux::MuxErr::Timeout { .. }),
            ) => Err(err.into()),
            Err(err) => {
                tracing::warn!(error = %err, "session health gate failed; attaching as-is");
                Ok(SessionHealth::Healthy)
            }
        }
    }

    /// Tear down mux runtime and reset durable room records. A hard reset
    /// first ends the processes still inside the room's scoped views, and
    /// refuses before any store write when one survives.
    pub fn reset(&self, hard: bool) -> Result<RoomResetReport> {
        self.reset_with(hard, |store| store.reset_records(hard))
    }

    fn reset_with(
        &self,
        end_view_processes: bool,
        reset_records: impl FnOnce(
            &Store,
        )
            -> crate::store::Result<crate::store::writer::ResetRecordsOutcome>,
    ) -> Result<RoomResetReport> {
        let paths = StatePaths::for_project_root(&self.workspace.project_root)
            .context("preparing store paths for reset")?;
        let teardown = crate::room::teardown::teardown_room(
            self.backend.as_ref(),
            &self.workspace.workspace_id,
            &self.workspace.session_name,
            &self.runtime,
        );
        let units = end_view_processes.then(|| paths.temp_unit_dirs());
        let reset_store = || {
            let store =
                Store::open(paths, self.runtime.clone()).context("opening store for reset")?;
            store
                .record_workspace(&self.workspace)
                .context("recording workspace metadata for reset")?;
            reset_records(&store).context("resetting workspace records")
        };
        let (view_processes_ended, records) = if let Some(units) = &units {
            end_view_holders_then(
                || crate::mux::recovery::temp_unit_holders(units),
                |pids| {
                    crate::mux::recovery::kill_pids(pids, crate::mux::recovery::SWEEP_GRACE);
                },
                reset_store,
            )?
        } else {
            (Vec::new(), reset_store()?)
        };
        Ok(RoomResetReport {
            teardown,
            view_processes_ended,
            records,
        })
    }
}

/// End the processes `holders` reports inside the room's scoped views, then
/// run `reset_records`. `kill` only warns about survivors, so a second look
/// decides: a process that is still a holder refuses the reset before
/// `reset_records` runs, leaving the store untouched for a rerun.
fn end_view_holders_then<T>(
    holders: impl Fn() -> Vec<ProcInfo>,
    kill: impl FnOnce(&[u32]),
    reset_records: impl FnOnce() -> Result<T>,
) -> Result<(Vec<u32>, T)> {
    let ended: Vec<u32> = holders().iter().map(|proc| proc.pid).collect();
    if !ended.is_empty() {
        kill(&ended);
        let survivors = holders();
        if !survivors.is_empty() {
            let listed: String = survivors
                .iter()
                .map(|proc| format!("\n  pid {}: {}", proc.pid, proc.cmdline))
                .collect();
            let one = survivors.len() == 1;
            bail!(
                "The session is gone, but {} process{} still run{} inside the room's scoped view \
                 and keep{} its /tmp in use:{listed}\n\
                 Stop {}, then run `rimz reset --hard` again.",
                survivors.len(),
                if one { "" } else { "es" },
                if one { "s" } else { "" },
                if one { "s" } else { "" },
                if one { "it" } else { "them" },
            );
        }
    }
    Ok((ended, reset_records()?))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn holder(pid: u32) -> ProcInfo {
        ProcInfo {
            pid,
            ppid: 1,
            real_uid: 1000,
            cmdline: format!("writer-{pid}"),
        }
    }

    #[test]
    fn hard_reset_ends_view_holders_before_the_record_reset() {
        let live = std::cell::RefCell::new(vec![holder(41), holder(42)]);
        let (ended, ()) = end_view_holders_then(
            || live.borrow().clone(),
            |pids| live.borrow_mut().retain(|proc| !pids.contains(&proc.pid)),
            || {
                assert!(live.borrow().is_empty(), "records reset under a holder");
                Ok(())
            },
        )
        .unwrap();
        assert_eq!(ended, [41, 42]);

        let killed = std::cell::Cell::new(false);
        let (ended, ()) = end_view_holders_then(Vec::new, |_| killed.set(true), || Ok(())).unwrap();
        assert!(ended.is_empty());
        assert!(!killed.get(), "no holder, nothing to signal");
    }

    #[test]
    fn hard_reset_refuses_before_the_record_reset_when_a_holder_survives() {
        let live = std::cell::RefCell::new(vec![holder(41), holder(42)]);
        let records_reset = std::cell::Cell::new(false);
        let err = end_view_holders_then(
            || live.borrow().clone(),
            |pids| {
                assert_eq!(pids, [41, 42]);
                live.borrow_mut().retain(|proc| proc.pid != 41);
            },
            || {
                records_reset.set(true);
                Ok(())
            },
        )
        .unwrap_err();
        assert!(!records_reset.get(), "refusal must precede the store");
        assert_eq!(
            err.to_string(),
            "The session is gone, but 1 process still runs inside the room's scoped view and \
             keeps its /tmp in use:\n  pid 42: writer-42\n\
             Stop it, then run `rimz reset --hard` again."
        );
    }

    #[test]
    fn rebirth_removes_even_fresh_publications_but_live_birth_preserves_them() {
        let dir = tempfile::tempdir().unwrap();
        let workspace = crate::ids::WorkspaceId::from_project_root(dir.path());
        let runtime = crate::RuntimePaths::under(workspace, dir.path()).unwrap();
        runtime.ensure_dirs().unwrap();
        let frame = crate::sidebar::frame::assemble_frame(
            Vec::new(),
            crate::utils::time::unix_now_ms(),
            "room",
        );
        let path = runtime.pane_frame_path();
        std::fs::write(&path, serde_json::to_vec(&frame).unwrap()).unwrap();
        let unrelated = runtime.unread_path();
        std::fs::write(&unrelated, b"{}").unwrap();

        clear_birth_publications(&runtime, true).unwrap();
        assert!(path.exists(), "live birth keeps the publication");
        clear_birth_publications(&runtime, false).unwrap();
        assert!(
            !path.exists(),
            "a prior incarnation cannot supply a pane frame, even at age zero"
        );
        assert!(unrelated.exists(), "other runtime lanes are preserved");
        clear_birth_publications(&runtime, false).unwrap();
    }

    #[test]
    fn birth_keeps_live_recorded_name_and_migrates_dead_name() {
        for (recorded, live, expected, existed) in [
            (
                "rimz-old-123456",
                vec!["rimz-old-123456"],
                "rimz-old-123456",
                true,
            ),
            ("rimz-old-123456", vec![], "repo-abcd", false),
            ("rimz-old-123456", vec!["repo-abcd"], "repo-abcd", true),
            ("repo-abcd", vec![], "repo-abcd", false),
        ] {
            let sessions = Ok(live.into_iter().map(str::to_owned).collect());
            assert_eq!(
                birth_session_name(recorded, "repo-abcd", sessions),
                (expected.to_owned(), existed)
            );
        }
        let failure = Err(crate::mux::MuxErr::Timeout {
            program: "mux".to_owned(),
            args: "list".to_owned(),
            timeout: Duration::from_secs(1),
        });
        assert_eq!(
            birth_session_name("rimz-old-123456", "repo-abcd", failure),
            ("rimz-old-123456".to_owned(), true)
        );
    }
}
