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

type CleanHook = Box<dyn Fn(&SidebarPaneOptions) + Send + Sync>;

struct BirthMockMux {
    mux: MuxName,
    sessions: std::sync::Mutex<crate::mux::Result<Vec<String>>>,
    session_queue: std::sync::Mutex<std::collections::VecDeque<crate::mux::Result<Vec<String>>>>,
    open_sidebar_fails: bool,
    open_sidebar_calls: std::sync::Arc<std::sync::atomic::AtomicUsize>,
    reconcile_recovery: crate::mux::SidebarRecovery,
    clean_health: std::sync::Mutex<Vec<SessionHealth>>,
    on_clean: Option<CleanHook>,
    panes: std::sync::Mutex<Vec<crate::pane::PaneRef>>,
    open_bg_launch: BackgroundViewLaunch,
    closed_panes: std::sync::Arc<std::sync::Mutex<Vec<crate::ids::PaneId>>>,
}

impl BirthMockMux {
    fn new(mux: MuxName) -> Self {
        Self {
            mux,
            sessions: std::sync::Mutex::new(Ok(Vec::new())),
            session_queue: std::sync::Mutex::new(std::collections::VecDeque::new()),
            open_sidebar_fails: false,
            open_sidebar_calls: std::sync::Arc::new(std::sync::atomic::AtomicUsize::new(0)),
            reconcile_recovery: crate::mux::SidebarRecovery::default(),
            clean_health: std::sync::Mutex::new(vec![SessionHealth::Healthy]),
            on_clean: None,
            panes: std::sync::Mutex::new(Vec::new()),
            open_bg_launch: BackgroundViewLaunch::Launched,
            closed_panes: std::sync::Arc::new(std::sync::Mutex::new(Vec::new())),
        }
    }
}

impl MuxBackend for BirthMockMux {
    fn name(&self) -> MuxName {
        self.mux
    }
    fn list_sessions_within(&self, _timeout: Duration) -> crate::mux::Result<Vec<String>> {
        if let Some(next) = self.session_queue.lock().unwrap().pop_front() {
            return next;
        }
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
        self.open_sidebar_calls
            .fetch_add(1, std::sync::atomic::Ordering::SeqCst);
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
            panes: self.panes.lock().unwrap().clone(),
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
        Ok(self.open_bg_launch)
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
    fn show_view(&self, _session: &str, _name: &str) -> crate::mux::Result<crate::mux::ViewShown> {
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
    ) -> std::result::Result<crate::mux::CompanionPaneAppend, crate::mux::CompanionAppendErr> {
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
    fn record_sidebar_width_default(&self, _session: &str, _cols: u16) -> crate::mux::Result<()> {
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
        Ok(self.reconcile_recovery.clone())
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
    fn close_pane(&self, _session: &str, pane: &crate::ids::PaneId) -> crate::mux::Result<()> {
        self.closed_panes.lock().unwrap().push(pane.clone());
        Ok(())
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

#[test]
fn claim_birth_enforces_room_lock_when_list_sessions_fails() {
    let dir = tempfile::tempdir().unwrap();
    let workspace_id = crate::ids::WorkspaceId::from_project_root(&dir.path().join("project"));
    let runtime = RuntimePaths::under(workspace_id.clone(), &dir.path().join("runtime")).unwrap();
    runtime.ensure_runtime_dirs().unwrap();
    let session = "recorded-session";
    let mux = BirthMockMux::new(MuxName::Zellij);
    *mux.sessions.lock().unwrap() = Err(crate::mux::MuxErr::Timeout {
        program: "zellij".to_owned(),
        args: "list-sessions".to_owned(),
        timeout: Duration::from_secs(1),
    });

    let rival_hold = RoomLock::hold(&runtime.room_lock()).unwrap();
    let rival_err = claim_birth(&mux, session, &runtime)
        .err()
        .expect("rival holding room.lock must refuse birth even when list_sessions fails");
    assert!(
        rival_err.to_string().contains("already held"),
        "unexpected refusal error: {rival_err:#}"
    );
    drop(rival_hold);

    let unheld = claim_birth(&mux, session, &runtime).unwrap();
    assert_eq!(unheld.session_name, session);
    assert!(unheld.pre_existed);
    assert!(
        unheld.claim.is_some(),
        "unheld room must acquire room.lock when list_sessions fails"
    );
    assert!(
        unheld.recovery_lock.is_some(),
        "unheld room must acquire recovery.lock when list_sessions fails"
    );
    drop(unheld);

    let shared_hold = RoomLock::hold(&runtime.room_lock()).unwrap();
    let supervisor_hold =
        RoomLock::hold(&runtime.sidebar_supervisor_lock(MuxName::Zellij, session)).unwrap();
    let with_supervisor = claim_birth(&mux, session, &runtime).unwrap();
    assert!(with_supervisor.claim.is_none());
    assert!(with_supervisor.recovery_lock.is_some());
    drop(with_supervisor);
    drop(supervisor_hold);

    let mut lease = crate::wakeup::heartbeat::HeartbeatLease::default();
    let socket = runtime.sidebar_host_socket_path(MuxName::Zellij, session);
    let heartbeat = crate::wakeup::heartbeat::SidebarHeartbeat::new(
        workspace_id,
        crate::ids::SidebarInstanceId::new(),
        MuxName::Zellij,
        session.to_owned(),
        socket,
        None,
    );
    lease.renew(&runtime, &heartbeat).unwrap();
    let with_heartbeat = claim_birth(&mux, session, &runtime).unwrap();
    assert!(with_heartbeat.claim.is_none());
    assert!(with_heartbeat.recovery_lock.is_none());
    drop(shared_hold);
}

#[test]
fn birth_relists_when_admission_list_sessions_failed() {
    let dir = tempfile::tempdir().unwrap();
    let mut mux = BirthMockMux::new(MuxName::Tmux);
    mux.open_sidebar_fails = true;
    let open_calls = std::sync::Arc::clone(&mux.open_sidebar_calls);
    mux.session_queue
        .lock()
        .unwrap()
        .push_back(Err(crate::mux::MuxErr::Timeout {
            program: "tmux".to_owned(),
            args: "list-sessions".to_owned(),
            timeout: Duration::from_secs(1),
        }));
    mux.session_queue.lock().unwrap().push_back(Ok(Vec::new()));

    let (mut context, project, runtime, _session_name) = test_birth_context(dir.path(), mux);
    let admission = context.claim_birth().unwrap();
    assert!(admission.pre_existed);
    assert!(
        admission.claim.is_some(),
        "failed admission listing must still hold room.lock"
    );
    context.birth_admission = Some(admission);

    let stale_frame = runtime.pane_frame_path();
    std::fs::write(&stale_frame, b"{}").unwrap();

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
        !stale_frame.exists(),
        "birth must treat the room as absent after relisting succeeds and clear stale publications"
    );
    assert_eq!(
        open_calls.load(std::sync::atomic::Ordering::SeqCst),
        1,
        "birth must take the pristine open_sidebar path once the retry listing shows the session absent"
    );
}

#[test]
fn background_views_skips_codex_broker_when_config_or_codex_account_is_unresolvable() {
    let dir = tempfile::tempdir().unwrap();
    let mux = BirthMockMux::new(MuxName::Tmux);
    let (mut context, _, _, _) = test_birth_context(dir.path(), mux);
    let disabled = crate::remote_control::ReadinessSnapshot::disabled();

    let (views_valid, _) = context.background_views_with(&disabled, None, true);
    assert!(
        views_valid
            .iter()
            .any(|view| view.name == crate::pane::DAEMONS_VIEW_NAME),
        "resolvable Codex account must schedule rimzd"
    );

    let mut broken = crate::config::MachineConfig::default();
    broken.notices.unreadable_files.insert(
        crate::config::MachineConfig::config_path(),
        "broken TOML".to_owned(),
    );
    context.machine_config = std::sync::Arc::new(broken);
    let (views_broken, _) = context.background_views_with(&disabled, None, true);
    assert!(
        !views_broken
            .iter()
            .any(|view| view.name == crate::pane::DAEMONS_VIEW_NAME),
        "broken config.toml must not schedule a doomed Codex broker at birth"
    );

    context.machine_config = std::sync::Arc::new(crate::config::MachineConfig::default());
    let store = Store::open(context.state.clone(), context.runtime.clone()).unwrap();
    store
        .pin_room_logins(
            &context.workspace,
            &crate::ids::RoomLogins::from([(
                crate::ids::AgentKind::new_unchecked("codex"),
                "missing".parse().unwrap(),
            )]),
        )
        .unwrap();
    let (views_missing_pin, _) = context.background_views_with(&disabled, None, true);
    assert!(
        !views_missing_pin
            .iter()
            .any(|view| view.name == crate::pane::DAEMONS_VIEW_NAME),
        "an unresolvable room Codex account pin must not schedule a doomed Codex broker at birth"
    );
}

#[test]
fn live_birth_with_blocked_claude_preserves_running_claude_host_pane() {
    let dir = tempfile::tempdir().unwrap();
    let project = dir.path().join("project");
    std::fs::create_dir_all(&project).unwrap();
    let workspace_id = crate::ids::WorkspaceId::from_project_root(&project);
    let state = StatePaths::for_project_root(&project).unwrap();
    state.ensure_dirs().unwrap();
    let runtime = RuntimePaths::for_state(&state).unwrap();
    runtime.ensure_runtime_dirs().unwrap();
    let session_name = runtime.dir_name.as_str().to_owned();
    let workspace = crate::ResolvedWorkspace {
        workspace_id: workspace_id.clone(),
        project_root: project.clone(),
        cwd_project_root: Some(project.clone()),
        root_class: crate::workspace::RootClass::Directory,
        worktree_root: project.clone(),
        worktree_branch: None,
        session_name: session_name.clone(),
        mux_hint: Some(MuxName::Tmux),
    };
    let store = Store::open(state.clone(), runtime.clone()).unwrap();
    store
        .pin_room_logins(
            &workspace,
            &crate::ids::RoomLogins::from([
                (
                    crate::ids::AgentKind::new_unchecked("claude"),
                    "gone".parse().unwrap(),
                ),
                (
                    crate::ids::AgentKind::new_unchecked("codex"),
                    "gone".parse().unwrap(),
                ),
            ]),
        )
        .unwrap();

    let claude_pane_id = crate::ids::PaneId::from_parts(MuxName::Tmux, "%9");
    let mut claude_pane = crate::pane::PaneRef::from_id(claude_pane_id.clone());
    claude_pane.session_name = session_name.clone();
    claude_pane.view_name = Some(crate::pane::DAEMONS_VIEW_NAME.to_owned());
    claude_pane.command = Some("claude remote-control --spawn worktree".to_owned());
    claude_pane.spawn_command = Some(
        "rimz daemon host --workspace-id ws -- claude remote-control --spawn worktree".to_owned(),
    );
    claude_pane.title = Some("claude remote-control".to_owned());

    let mut mux = BirthMockMux::new(MuxName::Tmux);
    *mux.sessions.lock().unwrap() = Ok(vec![session_name.clone()]);
    *mux.panes.lock().unwrap() = vec![claude_pane];
    mux.open_bg_launch = BackgroundViewLaunch::AlreadyRunning;
    let closed_panes = std::sync::Arc::clone(&mux.closed_panes);

    let machine_config = std::sync::Arc::new(crate::config::MachineConfig {
        remote_control: toml::from_str("claude = true\n").unwrap(),
        ..Default::default()
    });
    let mux_config = crate::config::MultiplexerConfig::from(machine_config.as_ref());
    let width = crate::room::SidebarWidth::from_config(&machine_config.theme);
    let mut context = RoomContext {
        workspace: workspace.clone(),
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
    let mut lease = crate::wakeup::heartbeat::HeartbeatLease::default();
    let socket = runtime.sidebar_host_socket_path(MuxName::Tmux, &session_name);
    let heartbeat = crate::wakeup::heartbeat::SidebarHeartbeat::new(
        workspace_id,
        crate::ids::SidebarInstanceId::new(),
        MuxName::Tmux,
        session_name,
        socket,
        None,
    );
    lease.renew(&runtime, &heartbeat).unwrap();

    context
        .birth(RoomBirth {
            cwd: project.clone(),
            rebirth: Rebirth::Live,
            preflight_health: Some(SessionHealth::Healthy),
            background_view: true,
            refresh_ms: None,
            recovery: AttendedRecovery::RequireExplicitReset,
        })
        .unwrap();
    assert!(
        closed_panes.lock().unwrap().is_empty(),
        "live room start with blocked Claude must not close the running Claude host pane: {:?}",
        closed_panes.lock().unwrap()
    );

    store
        .set_room_birth_settings(
            &workspace,
            std::collections::BTreeSet::from([crate::ids::AgentKind::new_unchecked("claude")]),
            None,
        )
        .unwrap();
    context
        .birth(RoomBirth {
            cwd: project,
            rebirth: Rebirth::Live,
            preflight_health: Some(SessionHealth::Healthy),
            background_view: true,
            refresh_ms: None,
            recovery: AttendedRecovery::RequireExplicitReset,
        })
        .unwrap();
    assert_eq!(
        *closed_panes.lock().unwrap(),
        vec![claude_pane_id],
        "live room start with waived Claude must still retire the Claude host pane"
    );
}

#[test]
fn birth_defers_missing_sidebar_on_detached_live_room_without_waiting_or_opening() {
    assert!(!birth_awaits_sidebar_heartbeat(
        true,
        crate::sidebar::SidebarLaunchOutcome::Deferred(1),
        false,
    ));
    assert!(birth_awaits_sidebar_heartbeat(
        true,
        crate::sidebar::SidebarLaunchOutcome::Deferred(1),
        true,
    ));
    assert_eq!(
        deferred_sidebar_warning(2).as_deref(),
        Some(
            "Deferred 2 sidebar adds: this room has tabs without a sidebar (no attached client); attach and run `rimz sidebar repair`."
        )
    );

    let dir = tempfile::tempdir().unwrap();
    let project = dir.path().join("project");
    std::fs::create_dir_all(&project).unwrap();
    let workspace_id = crate::ids::WorkspaceId::from_project_root(&project);
    let state = StatePaths::for_project_root(&project).unwrap();
    state.ensure_dirs().unwrap();
    let runtime = RuntimePaths::for_state(&state).unwrap();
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
        mux_hint: Some(MuxName::Zellij),
    };

    let mut mux = BirthMockMux::new(MuxName::Zellij);
    *mux.sessions.lock().unwrap() = Ok(vec![session_name]);
    mux.reconcile_recovery = crate::mux::SidebarRecovery {
        deferred: 1,
        deferred_adds: 1,
        ..Default::default()
    };
    let open_calls = std::sync::Arc::clone(&mux.open_sidebar_calls);

    let machine_config = std::sync::Arc::new(crate::config::MachineConfig::default());
    let mux_config = crate::config::MultiplexerConfig::from(machine_config.as_ref());
    let width = crate::room::SidebarWidth::from_config(&machine_config.theme);
    let mut context = RoomContext {
        workspace,
        backend: Box::new(mux),
        machine_config,
        mux_config,
        extra_env: Default::default(),
        width,
        detected_size: None,
        rimz_bin: std::env::current_exe().unwrap(),
        state,
        runtime,
        claims_owner: false,
        birth_logins: None,
        birth_agent_shell: std::sync::OnceLock::new(),
        agent_shell_persistence: crate::harness::launch::AgentShellPersistence::Room,
        saves_terminal_path: false,
        birth_admission: None,
    };

    let started = Instant::now();
    let outcome = context
        .birth(RoomBirth {
            cwd: project,
            rebirth: Rebirth::Live,
            preflight_health: Some(SessionHealth::Healthy),
            background_view: false,
            refresh_ms: None,
            recovery: AttendedRecovery::RequireExplicitReset,
        })
        .unwrap();

    assert!(
        started.elapsed() < Duration::from_secs(3),
        "deferred sidebar add must not stall on the 6s heartbeat wait"
    );
    assert_eq!(open_calls.load(std::sync::atomic::Ordering::SeqCst), 0);
    assert_eq!(
        outcome.deferred_sidebar_warning.as_deref(),
        Some(
            "Deferred sidebar add: this room has a tab without a sidebar (no attached client); attach and run `rimz sidebar repair`."
        )
    );
}
