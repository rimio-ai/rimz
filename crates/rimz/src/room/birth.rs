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
    has_claim
        && (!matches!(
            sidebar_launch,
            crate::sidebar::SidebarLaunchOutcome::Failed
                | crate::sidebar::SidebarLaunchOutcome::Deferred(_)
        ) || health_reborn)
}

fn deferred_sidebar_warning(deferred_adds: usize) -> Option<String> {
    match deferred_adds {
        0 => None,
        1 => Some(
            "Deferred sidebar add: this room has a tab without a sidebar (no attached client); attach and run `rimz sidebar repair`."
                .to_owned(),
        ),
        n => Some(format!(
            "Deferred {n} sidebar adds: this room has tabs without a sidebar (no attached client); attach and run `rimz sidebar repair`."
        )),
    }
}

#[derive(Default)]
pub struct BirthOutcome {
    pub resume: ResumePlan,
    pub reset: Option<RoomResetReport>,
    pub skipped: Vec<crate::workspace::record::SkippedSetting>,
    pub deferred_sidebar_warning: Option<String>,
}

pub struct BirthAdmission {
    session_name: String,
    pre_existed: bool,
    list_succeeded: bool,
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
    let claim =
        if pre_existed && super::session::has_sidebar(runtime, backend.name(), &session_name) {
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
        list_succeeded,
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
            list_succeeded: _,
            mut claim,
            recovery_lock,
        } = match self.birth_admission.take() {
            Some(admission) if admission.list_succeeded && admission.claim.is_some() => admission,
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
            self.launch_background_views(
                views,
                bg_sidebar,
                pre_existed,
                preserve_live_claude(pre_existed, judgment.as_ref()),
            );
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
        let deferred_sidebar_warning = match sidebar_launch {
            crate::sidebar::SidebarLaunchOutcome::Deferred(adds) if !health.reborn => {
                deferred_sidebar_warning(adds)
            }
            _ => None,
        };
        Ok(BirthOutcome {
            resume,
            reset: health.reset,
            skipped,
            deferred_sidebar_warning,
        })
    }

    fn launch_background_views(
        &self,
        views: &[DaemonView],
        sidebar: &SidebarPaneOptions,
        pre_existed: bool,
        preserve_claude: bool,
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
                    crate::daemon_view::repair_daemon_view_on_birth(
                        self.backend.as_ref(),
                        sidebar,
                        Some(view),
                        preserve_claude,
                    );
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
            crate::daemon_view::repair_daemon_view_on_birth(
                self.backend.as_ref(),
                sidebar,
                None,
                preserve_claude,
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

fn preserve_live_claude(pre_existed: bool, judgment: Option<&super::judgment::Judgment>) -> bool {
    pre_existed
        && judgment.is_some_and(|judgment| {
            matches!(
                judgment
                    .readiness
                    .for_host(crate::remote_control::RemoteControlHost::Claude),
                crate::agents::runtime_control::RuntimeControlReadiness::Blocked(_)
                    | crate::agents::runtime_control::RuntimeControlReadiness::Uninstalled(_)
            )
        })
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
mod tests;
