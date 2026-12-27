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

pub enum Rebirth {
    Live,
    Fresh,
    Selected {
        plan: Box<RebirthPlan>,
        disposition: RebirthDisposition,
    },
    Supervised,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum AttendedRecovery {
    Reset,
    RequireExplicitReset,
}

pub struct RoomBirth {
    pub cwd: PathBuf,
    pub rebirth: Rebirth,
    pub recovery: AttendedRecovery,
    pub preflight_health: Option<SessionHealth>,
    pub background_view: bool,
    pub refresh_ms: Option<u16>,
}

impl RoomBirth {
    pub fn supervised(cwd: PathBuf, recovery: AttendedRecovery) -> Self {
        Self {
            cwd,
            rebirth: Rebirth::Supervised,
            recovery,
            preflight_health: None,
            background_view: false,
            refresh_ms: None,
        }
    }
}

#[derive(Debug)]
pub struct RoomResetReport {
    pub teardown: crate::room::teardown::TeardownReport,
    pub view_processes_ended: Vec<u32>,
    pub records: crate::store::writer::ResetRecordsOutcome,
}

#[derive(Debug, thiserror::Error)]
#[error("{message}")]
pub struct ResetRecoveryError {
    pub report: RoomResetReport,
    message: String,
}

struct HealthOutcome {
    reset: Option<RoomResetReport>,
    reborn: bool,
}

fn birth_awaits_sidebar_heartbeat(
    has_claim: bool,
    sidebar_launch: crate::sidebar::SidebarLaunchOutcome,
    health_reborn: bool,
) -> bool {
    has_claim && (sidebar_launch != crate::sidebar::SidebarLaunchOutcome::Failed || health_reborn)
}

#[derive(Default)]
pub struct BirthOutcome {
    pub resume: ResumePlan,
    pub reset: Option<RoomResetReport>,
    pub skipped: Vec<crate::workspace::record::SkippedSetting>,
}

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

    pub fn birth(&mut self, birth: RoomBirth) -> Result<BirthOutcome> {
        self.detected_size =
            crate::mux::detect_terminal_size().or_else(crate::mux::client_size_from_env);
        let BirthAdmission {
            session_name,
            pre_existed,
            mut claim,
            recovery_lock,
        } = match self.birth_admission.take() {
            Some(admission) if admission.claim.is_some() => admission,
            stale => {
                drop(stale);
                self.claim_birth()?
            }
        };
        let rebirth = match birth.rebirth {
            Rebirth::Supervised if !pre_existed => Rebirth::Fresh,
            rebirth => rebirth,
        };
        let renamed = session_name != self.workspace.session_name;
        self.workspace.session_name = session_name;
        if self.claims_owner {
            self.claim_owner(pre_existed)?;
            self.claims_owner = false;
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
            if let Err(error) = crate::harness::team_notes::migrate(&self.state) {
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

        let judgment = (!matches!(rebirth, Rebirth::Supervised))
            .then(|| {
                super::judgment::judge(
                    &self.machine_config,
                    &self.workspace,
                    self.backend.name(),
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
            self.open_store()
                .context("opening store for birth")?
                .record_workspace(&self.workspace)
                .context("recording the born session name")?;
        }
        if matches!(rebirth, Rebirth::Fresh | Rebirth::Selected { .. }) {
            crate::harness::rebirth::park_roster(&self.state)?;
        }
        let _recovery = match recovery_lock {
            Some(lock) => Some(lock),
            None if claim.is_some() || matches!(rebirth, Rebirth::Selected { .. }) => Some(
                WorkspaceLock::acquire(&self.runtime.lock_path("recovery.lock"))?,
            ),
            None => None,
        };
        self.backend
            .ensure_session(&self.session_options(&birth.cwd))?;
        if let Some(claim) = &mut claim {
            claim.share()?;
        }
        if matches!(rebirth, Rebirth::Supervised) {
            self.detected_size = None;
        }

        let background = judgment
            .as_ref()
            .filter(|_| birth.background_view)
            .map(|judgment| self.background_views(&judgment.readiness, birth.refresh_ms));

        let seeded = match rebirth {
            Rebirth::Live => None,
            Rebirth::Fresh => {
                crate::harness::rebirth::record_boundary(
                    &self.workspace.workspace_id,
                    &self.workspace.session_name,
                );
                None
            }
            Rebirth::Selected { plan, disposition } => {
                Some((*plan).settle(disposition, &self.workspace.session_name))
            }
            Rebirth::Supervised => {
                if let Err(error) = crate::harness::hibernate::release_frozen(&self.state) {
                    tracing::warn!(
                        workspace = %self.workspace.workspace_id,
                        %error,
                        "releasing legacy hibernation entries failed",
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
        let sidebar = self.sidebar_options_with_resume(&birth.cwd, resume_tabs, birth.refresh_ms);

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

        let health = self.ensure_healthy(
            &sidebar,
            background_views,
            birth.recovery,
            birth.preflight_health,
        );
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
        let health = health?;
        let skipped = if let Some(judgment) = judgment {
            self.open_store()?
                .set_skipped_settings(&self.workspace, judgment.skipped.clone())?;
            judgment.skipped
        } else {
            Vec::new()
        };
        self.load_presence();
        if birth_awaits_sidebar_heartbeat(claim.is_some(), sidebar_launch, health.reborn) {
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
            reset: health.reset,
            skipped,
        })
    }

    fn launch_background_views(
        &self,
        views: &[DaemonView],
        sidebar: &SidebarPaneOptions,
        pre_existed: bool,
    ) {
        match crate::agents::room_account(
            &self.state.workspace_record,
            &self.machine_config,
            &crate::ids::AgentKind::new_unchecked("codex"),
        )
        .map(|login| login.env(&crate::agents::ambient_env()))
        {
            Ok(login_env) => crate::agents::runtime_control::ensure(
                "codex",
                crate::remote_control::room_config_at(
                    &self.machine_config.remote_control,
                    &self.state.workspace_record,
                )
                .enabled_for("codex"),
                &login_env,
            ),
            Err(err) => {
                tracing::warn!(workspace = %self.workspace.workspace_id, error = %err, "Codex daemon account unavailable; skipping ensure")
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
    ) -> Result<HealthOutcome> {
        let health = match preflight_health {
            Some(health) => health,
            None => self.clean_session(sidebar, background_views)?,
        };
        match health {
            SessionHealth::Healthy | SessionHealth::Reborn => {
                return Ok(HealthOutcome {
                    reset: None,
                    reborn: health == SessionHealth::Reborn,
                });
            }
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
        let reset = self.reset_with(false, Store::reset_records_keeping_logins)?;
        let message = match self.clean_session(sidebar, background_views) {
            Ok(reborn_health @ (SessionHealth::Healthy | SessionHealth::Reborn)) => {
                return Ok(HealthOutcome {
                    reset: Some(reset),
                    reborn: reborn_health == SessionHealth::Reborn,
                });
            }
            Ok(SessionHealth::Stuck | SessionHealth::Unresponsive) => {
                "the room is still stuck after a reset; inspect with `rimz doctor`".to_owned()
            }
            Err(err) => err.to_string(),
        };
        Err(ResetRecoveryError {
            report: reset,
            message,
        }
        .into())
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
        let teardown = crate::room::teardown::teardown_room(
            self.backend.as_ref(),
            &self.workspace.workspace_id,
            &self.workspace.session_name,
            &self.runtime,
        );
        let units = if end_view_processes {
            self.state.temp_unit_dirs()
        } else {
            Vec::new()
        };
        let (view_processes_ended, records) = end_view_holders_then(
            || crate::mux::recovery::temp_unit_holders(&units),
            |pids| {
                crate::mux::recovery::kill_pids(pids);
            },
            || {
                let store = self.open_store().context("opening store for reset")?;
                store
                    .record_workspace(&self.workspace)
                    .context("recording workspace metadata for reset")?;
                reset_records(&store).context("resetting workspace records")
            },
        )?;
        Ok(RoomResetReport {
            teardown,
            view_processes_ended,
            records,
        })
    }
}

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

    struct BirthMockMux {
        mux: MuxName,
        sessions: std::sync::Mutex<crate::mux::Result<Vec<String>>>,
        open_sidebar_fails: bool,
        clean_health: std::sync::Mutex<Vec<SessionHealth>>,
        on_clean: Option<Box<dyn Fn(&SidebarPaneOptions) + Send + Sync>>,
    }

    impl BirthMockMux {
        fn new(mux: MuxName) -> Self {
            Self {
                mux,
                sessions: std::sync::Mutex::new(Ok(Vec::new())),
                open_sidebar_fails: false,
                clean_health: std::sync::Mutex::new(vec![SessionHealth::Healthy]),
                on_clean: None,
            }
        }
    }

    impl MuxBackend for BirthMockMux {
        fn name(&self) -> MuxName {
            self.mux
        }
        fn list_sessions_within(&self, _timeout: Duration) -> crate::mux::Result<Vec<String>> {
            match &*self.sessions.lock().unwrap() {
                Ok(sessions) => Ok(sessions.clone()),
                Err(crate::mux::MuxErr::Timeout {
                    program,
                    args,
                    timeout,
                }) => Err(crate::mux::MuxErr::Timeout {
                    program: program.clone(),
                    args: args.clone(),
                    timeout: *timeout,
                }),
                Err(_) => Err(crate::mux::MuxErr::NoSessionToAddress),
            }
        }
        fn ensure_session(&self, _opts: &crate::mux::SessionOptions) -> crate::mux::Result<()> {
            Ok(())
        }
        fn open_sidebar(
            &self,
            _opts: &SidebarPaneOptions,
            _background_views: &[DaemonView],
        ) -> crate::mux::Result<()> {
            if self.open_sidebar_fails {
                Err(crate::mux::MuxErr::NoSessionToAddress)
            } else {
                Ok(())
            }
        }
        fn ensure_clean_session(
            &self,
            opts: &SidebarPaneOptions,
            _background_views: &[DaemonView],
        ) -> crate::mux::Result<SessionHealth> {
            if let Some(callback) = &self.on_clean {
                callback(opts);
            }
            let mut queue = self.clean_health.lock().unwrap();
            let health = if queue.len() > 1 {
                queue.remove(0)
            } else {
                queue.first().copied().unwrap_or(SessionHealth::Healthy)
            };
            Ok(health)
        }
        fn list_panes(
            &self,
            _opts: crate::mux::PaneListOptions,
        ) -> crate::mux::Result<crate::mux::PaneListing> {
            Ok(crate::mux::PaneListing {
                authoritative: true,
                panes: Vec::new(),
                views: Vec::new(),
                positions: Vec::new(),
                observed_at_ms: 0,
                session_focus: None,
                client_view: None,
                client_sample_withheld: false,
            })
        }
        fn open_background_view(
            &self,
            _opts: &crate::mux::BackgroundViewOptions,
        ) -> crate::mux::Result<BackgroundViewLaunch> {
            Ok(BackgroundViewLaunch::Launched)
        }
        fn split_pane(
            &self,
            _opts: crate::mux::SplitPaneOptions,
        ) -> crate::mux::Result<Option<crate::ids::PaneId>> {
            unreachable!()
        }
        fn open_tab(&self, _opts: &crate::mux::TabOptions) -> crate::mux::Result<()> {
            unreachable!()
        }
        fn show_view(
            &self,
            _session: &str,
            _name: &str,
        ) -> crate::mux::Result<crate::mux::ViewShown> {
            unreachable!()
        }
        fn attach_command(
            &self,
            _name: &str,
            _config: &crate::config::MultiplexerConfig,
        ) -> crate::mux::CommandSpec {
            unreachable!()
        }
        fn attach_existing_command(&self, _name: &str) -> crate::mux::CommandSpec {
            unreachable!()
        }
        fn attach_readonly_command(&self, _name: &str) -> crate::mux::CommandSpec {
            unreachable!()
        }
        fn detach(&self, _name: &str) -> crate::mux::Result<()> {
            unreachable!()
        }
        fn kill_session(&self, _name: &str) -> crate::mux::Result<()> {
            Ok(())
        }
        fn pane_content_size(
            &self,
            _pane: &crate::ids::PaneId,
            _session: Option<&str>,
            _timeout: Duration,
        ) -> crate::mux::Result<Option<crate::mux::PaneContentSize>> {
            unreachable!()
        }
        fn append_companion_pane(
            &self,
            _opts: crate::mux::SplitPaneOptions,
        ) -> std::result::Result<crate::mux::CompanionPaneAppend, crate::mux::CompanionAppendErr>
        {
            unreachable!()
        }
        fn focus_pane(
            &self,
            _pane: &crate::ids::PaneId,
            _session: Option<&str>,
        ) -> crate::mux::Result<()> {
            unreachable!()
        }
        fn toggle_fullscreen(
            &self,
            _pane: &crate::ids::PaneId,
            _session: Option<&str>,
        ) -> crate::mux::Result<()> {
            unreachable!()
        }
        fn nudge_sidebar_width(
            &self,
            _session: &str,
            _pane: &crate::ids::PaneId,
            _current_cols: u16,
            _target_cols: u16,
        ) -> crate::mux::Result<()> {
            unreachable!()
        }
        fn record_sidebar_width_default(
            &self,
            _session: &str,
            _cols: u16,
        ) -> crate::mux::Result<()> {
            unreachable!()
        }
        fn capture_pane(
            &self,
            _pane: &crate::ids::PaneId,
            _session: &str,
            _lines: Option<u16>,
            _ansi: bool,
        ) -> crate::mux::Result<crate::mux::PaneCapture> {
            unreachable!()
        }
        fn send_keys(
            &self,
            _pane: &crate::ids::PaneId,
            _session: &str,
            _text: &str,
        ) -> crate::mux::Result<()> {
            unreachable!()
        }
        fn send_key(
            &self,
            _pane: &crate::ids::PaneId,
            _session: &str,
            _key: crate::pane::keys::NamedKey,
        ) -> crate::mux::Result<()> {
            unreachable!()
        }
        fn paste_text(
            &self,
            _pane: &crate::ids::PaneId,
            _session: &str,
            _text: &str,
        ) -> crate::mux::Result<()> {
            unreachable!()
        }
        fn reconcile_sidebars(
            &self,
            _opts: &SidebarPaneOptions,
            _live: &dyn crate::mux::SidebarLivenessSource,
            _scope: crate::mux::ReconcileScope,
        ) -> crate::mux::Result<crate::mux::SidebarRecovery> {
            unreachable!()
        }
        fn close_duplicate_sidebars(
            &self,
            _session_name: &str,
            _workspace_id: &crate::ids::WorkspaceId,
            _live: &dyn crate::mux::SidebarLivenessSource,
        ) -> crate::mux::Result<crate::mux::SidebarRecovery> {
            unreachable!()
        }
        fn confirm_resume_tabs(
            &self,
            _session: &str,
            _tabs: &[crate::mux::ResumeTab],
        ) -> Vec<std::result::Result<(), crate::mux::ResumeTabUnconfirmed>> {
            unreachable!()
        }
        fn rename_tab(
            &self,
            _session: &str,
            _anchor: &crate::ids::PaneId,
            _name: &str,
            _intent: crate::mux::tab_name::TabNameIntent,
        ) -> crate::mux::Result<()> {
            unreachable!()
        }
        fn close_pane(&self, _session: &str, _pane: &crate::ids::PaneId) -> crate::mux::Result<()> {
            unreachable!()
        }
        fn close_tab_of_pane(
            &self,
            _session: &str,
            _pane: &crate::ids::PaneId,
        ) -> crate::mux::Result<()> {
            unreachable!()
        }
        fn version(&self) -> crate::mux::Result<String> {
            unreachable!()
        }
    }

    fn test_birth_context(
        dir: &std::path::Path,
        mux: BirthMockMux,
    ) -> (RoomContext, PathBuf, RuntimePaths, String) {
        let project = dir.join("project");
        std::fs::create_dir_all(&project).unwrap();
        let workspace_id = crate::ids::WorkspaceId::from_project_root(&project);
        let state = StatePaths::under(workspace_id.clone(), &dir.join("state")).unwrap();
        state.ensure_dirs().unwrap();
        let runtime = RuntimePaths::under(workspace_id.clone(), &dir.join("runtime")).unwrap();
        runtime.ensure_runtime_dirs().unwrap();
        let session_name = runtime.dir_name.as_str().to_owned();
        let workspace = crate::ResolvedWorkspace {
            workspace_id,
            project_root: project.clone(),
            cwd_project_root: Some(project.clone()),
            root_class: crate::workspace::RootClass::Directory,
            worktree_root: project.clone(),
            worktree_branch: None,
            session_name: session_name.clone(),
            mux_hint: Some(mux.mux),
        };
        let machine_config = std::sync::Arc::new(crate::config::MachineConfig::default());
        let mux_config = crate::config::MultiplexerConfig::from(machine_config.as_ref());
        let width = crate::room::SidebarWidth::from_config(&machine_config.theme);
        let context = RoomContext {
            workspace,
            backend: Box::new(mux),
            machine_config,
            mux_config,
            extra_env: Default::default(),
            width,
            detected_size: None,
            rimz_bin: PathBuf::from("/usr/bin/rimz"),
            state,
            runtime: runtime.clone(),
            claims_owner: false,
            birth_logins: None,
            birth_agent_shell: std::sync::OnceLock::new(),
            agent_shell_persistence: crate::harness::launch::AgentShellPersistence::Room,
            saves_terminal_path: false,
            birth_admission: None,
        };
        (context, project, runtime, session_name)
    }

    #[test]
    fn birth_waits_for_sidebar_heartbeat_after_health_rebirth_when_initial_launch_failed() {
        let dir = tempfile::tempdir().unwrap();
        let project = dir.path().join("project");
        std::fs::create_dir_all(&project).unwrap();
        let workspace_id = crate::ids::WorkspaceId::from_project_root(&project);
        let runtime = RuntimePaths::under(workspace_id, &dir.path().join("runtime")).unwrap();
        let handles: std::sync::Arc<std::sync::Mutex<Vec<std::thread::JoinHandle<()>>>> =
            Default::default();
        let handles_for_cb = std::sync::Arc::clone(&handles);
        let runtime_for_cb = runtime.clone();
        let mut mux = BirthMockMux::new(MuxName::Zellij);
        mux.open_sidebar_fails = true;
        mux.clean_health = std::sync::Mutex::new(vec![SessionHealth::Reborn]);
        mux.on_clean = Some(Box::new(move |opts| {
            let runtime = runtime_for_cb.clone();
            let workspace_id = opts.workspace_id.clone();
            let session_name = opts.session_name.clone();
            let handle = std::thread::spawn(move || {
                std::thread::sleep(Duration::from_millis(150));
                let mut lease = crate::wakeup::heartbeat::HeartbeatLease::default();
                let socket = runtime.sidebar_host_socket_path(MuxName::Zellij, &session_name);
                let heartbeat = crate::wakeup::heartbeat::SidebarHeartbeat::new(
                    workspace_id,
                    crate::ids::SidebarInstanceId::new(),
                    MuxName::Zellij,
                    session_name,
                    socket,
                    None,
                );
                lease.renew(&runtime, &heartbeat).unwrap();
            });
            handles_for_cb.lock().unwrap().push(handle);
        }));

        let (mut context, project, runtime, session_name) = test_birth_context(dir.path(), mux);
        context
            .birth(RoomBirth {
                cwd: project,
                rebirth: Rebirth::Fresh,
                preflight_health: None,
                background_view: false,
                refresh_ms: None,
                recovery: AttendedRecovery::RequireExplicitReset,
            })
            .unwrap();
        let waited_for_heartbeat =
            crate::room::session::has_sidebar(&runtime, MuxName::Zellij, &session_name);
        for handle in handles.lock().unwrap().drain(..) {
            handle.join().unwrap();
        }
        assert!(
            waited_for_heartbeat,
            "birth must wait for the reborn sidebar's heartbeat even when the initial sidebar launch failed"
        );
    }

    #[test]
    fn birth_skips_sidebar_heartbeat_wait_when_launch_failed_without_rebirth() {
        let dir = tempfile::tempdir().unwrap();
        let mut mux = BirthMockMux::new(MuxName::Zellij);
        mux.open_sidebar_fails = true;
        mux.clean_health = std::sync::Mutex::new(vec![SessionHealth::Healthy]);

        let (mut context, project, runtime, session_name) = test_birth_context(dir.path(), mux);
        let started = Instant::now();
        context
            .birth(RoomBirth {
                cwd: project,
                rebirth: Rebirth::Fresh,
                preflight_health: None,
                background_view: false,
                refresh_ms: None,
                recovery: AttendedRecovery::RequireExplicitReset,
            })
            .unwrap();
        assert!(
            started.elapsed() < Duration::from_secs(2),
            "birth must not stall on heartbeat when initial launch failed and health did not rebirth"
        );
        assert!(!crate::room::session::has_sidebar(
            &runtime,
            MuxName::Zellij,
            &session_name
        ));
    }
}
